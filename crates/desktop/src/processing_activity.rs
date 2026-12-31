//! One answer to "what is being processed?" for the status bar, the reader and
//! the activity count. A recording counts once however many observers see it:
//! its durable run, the window task that started it and the meeting worker.
use super::*;
use std::collections::BTreeSet;

/// Processing this window started for one recording, until its task settles.
pub(super) struct WindowProcessing {
    token: u64,
    recording_id: String,
    phase: &'static str,
    /// Set while the task may still be downloading this model.
    download: Option<String>,
}

pub(super) const WAITING: &str = "Waiting to start";

/// Where one recording's processing currently stands.
pub(super) struct RecordingWork<'a> {
    /// Durable runs, which carry measured progress and cancellation.
    pub(super) runs: Vec<&'a ProcessingRun>,
    pub(super) stage: String,
}

impl Workbench {
    pub(super) fn processing_task(
        &mut self,
        recording_id: String,
        phase: &'static str,
        download: Option<String>,
        future: impl Future<Output = anyhow::Result<Update>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.update_installing {
            return;
        }
        self.window_processing_token += 1;
        let token = self.window_processing_token;
        self.window_processing.push(WindowProcessing {
            token,
            recording_id,
            phase,
            download,
        });
        self.launch(phase, Box::pin(future), WorkKind::Processing(token), cx);
    }

    pub(super) fn processing_task_settled(&mut self, token: u64) {
        self.window_processing.retain(|task| task.token != token);
    }

    pub(super) fn processing_recordings(&self) -> BTreeSet<&str> {
        self.pending_jobs
            .iter()
            .filter(|run| run.status == "running")
            .map(|run| run.recording_id.as_str())
            .chain(
                self.window_processing
                    .iter()
                    .map(|task| task.recording_id.as_str()),
            )
            .chain(self.meeting_work.active.as_deref())
            .chain(self.meeting_work.queued.as_deref())
            .chain(self.meeting_work.waiting.iter().map(String::as_str))
            .chain(self.meeting_work.saved.iter().map(String::as_str))
            .collect()
    }

    pub(super) fn recording_work(&self, recording_id: &str) -> Option<RecordingWork<'_>> {
        let runs: Vec<_> = self
            .pending_jobs
            .iter()
            .filter(|run| run.recording_id == recording_id && run.status == "running")
            .collect();
        let stage = if let Some(run) = runs.first() {
            run_stage(run)
        } else if let Some(task) = self
            .window_processing
            .iter()
            .find(|task| task.recording_id == recording_id)
        {
            self.task_stage(task)
        } else if self.meeting_work.active.as_deref() == Some(recording_id) {
            "Preparing transcription".into()
        } else if self.meeting_work.queued.as_deref() == Some(recording_id)
            || self.meeting_work.waiting.contains(recording_id)
            || self.meeting_work.saved.contains(recording_id)
        {
            WAITING.into()
        } else {
            return None;
        };
        Some(RecordingWork { runs, stage })
    }

    fn task_stage(&self, task: &WindowProcessing) -> String {
        let progress = task.download.as_ref().and_then(|model| {
            self.models
                .download_progress()
                .filter(|progress| &progress.model == model)
        });
        let Some(progress) = progress else {
            return task.phase.into();
        };
        let percent = progress
            .total_bytes
            .filter(|total| *total > 0)
            .map(|total| format!(" · {}%", progress.downloaded_bytes.min(total) * 100 / total))
            .unwrap_or_default();
        format!(
            "Downloading the model · file {} of {}{percent}",
            progress.file_index, progress.total_files
        )
    }

    /// Meeting capture and each recording count once. The dictation listener is
    /// not work.
    pub(super) fn activity_count(&self) -> usize {
        let tracked = usize::from(self.dictation_stop.is_some())
            + usize::from(self.capture_stop.is_some())
            + self.window_processing.len();
        self.processing_recordings().len()
            + usize::from(self.capture_stop.is_some())
            + self.pending.saturating_sub(tracked)
    }

    /// A short description of current processing, if any.
    pub(super) fn processing_summary(&self) -> Option<String> {
        let recordings = self.processing_recordings();
        let mut ids = recordings.iter();
        let first = ids.next()?;
        if ids.next().is_some() {
            return Some(format!("Processing {} recordings", recordings.len()));
        }
        Some(format!(
            "Processing {} · {}",
            self.recording_title(first),
            self.recording_work(first)?.stage
        ))
    }

    pub(super) fn recording_title(&self, id: &str) -> String {
        self.records
            .iter()
            .chain(
                self.detail
                    .iter()
                    .map(|detail| &detail.recording)
                    .filter(|recording| recording.id == id),
            )
            .find(|recording| recording.id == id)
            .map(display::title)
            .unwrap_or_else(|| "a recording".into())
    }
}

/// The last stage the worker reported, with measured progress when it has one.
pub(super) fn run_stage(run: &ProcessingRun) -> String {
    if run.configuration["cancellation_requested_at"].is_string() {
        return "Cancelling".into();
    }
    let progress = &run.result["progress"];
    let stage = display::label(progress["stage"].as_str().unwrap_or("preparing"));
    let completed = progress["audio_completed_ms"].as_i64().unwrap_or(0);
    match progress["audio_total_ms"].as_i64() {
        Some(total) if total > 0 && completed > 0 => {
            format!("{stage} · {}% of audio", completed.min(total) * 100 / total)
        }
        _ => stage,
    }
}

/// How the newest transcription attempt ended without finishing, if it did.
pub(super) fn unfinished_transcription(runs: &[ProcessingRun]) -> Option<&'static str> {
    let run = runs.iter().rev().find(|run| run.kind == "transcription")?;
    match run.status.as_str() {
        "failed" => Some("Transcription didn’t finish"),
        "interrupted" if run.configuration["cancellation_requested_at"].is_string() => {
            Some("Transcription cancelled")
        }
        "interrupted" => Some("Transcription was interrupted"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`, which would pull in GPUI's `test` attribute.
    use super::{ProcessingRun, run_stage, unfinished_transcription};
    use serde_json::{Value, json};

    fn run(status: &str, configuration: Value, result: Value) -> ProcessingRun {
        ProcessingRun {
            id: "run".into(),
            recording_id: "recording".into(),
            kind: "transcription".into(),
            model: "model".into(),
            model_revision: "revision".into(),
            status: status.into(),
            started_at: String::new(),
            completed_at: None,
            configuration,
            result,
            error: None,
        }
    }

    #[test]
    fn newest_attempt_separates_failed_cancelled_interrupted_and_empty() {
        let empty = run("completed", json!({}), json!({}));
        let failed = run("failed", json!({}), json!({}));
        let cancelled = run(
            "interrupted",
            json!({"cancellation_requested_at": "then"}),
            json!({}),
        );
        let interrupted = run("interrupted", json!({}), json!({}));
        assert_eq!(unfinished_transcription(&[]), None);
        assert_eq!(
            unfinished_transcription(&[failed.clone(), empty.clone()]),
            None
        );
        assert_eq!(
            unfinished_transcription(&[empty.clone(), failed]),
            Some("Transcription didn’t finish")
        );
        assert_eq!(
            unfinished_transcription(&[empty, cancelled]),
            Some("Transcription cancelled")
        );
        assert_eq!(
            unfinished_transcription(&[interrupted]),
            Some("Transcription was interrupted")
        );
    }

    #[test]
    fn stage_shows_only_measured_progress() {
        let progress = |completed: i64, total: Value| {
            run(
                "running",
                json!({}),
                json!({"progress":{"stage":"transcribing","audio_completed_ms":completed,"audio_total_ms":total}}),
            )
        };
        assert_eq!(
            run_stage(&progress(30, json!(120))),
            "Transcribing · 25% of audio"
        );
        assert_eq!(run_stage(&progress(0, json!(120))), "Transcribing");
        assert_eq!(run_stage(&progress(30, Value::Null)), "Transcribing");
        assert_eq!(
            run_stage(&run("running", json!({}), json!({}))),
            "Preparing"
        );
        assert_eq!(
            run_stage(&run(
                "running",
                json!({"cancellation_requested_at": "then"}),
                json!({})
            )),
            "Cancelling"
        );
    }
}
