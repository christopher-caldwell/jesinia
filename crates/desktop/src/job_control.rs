use super::*;
use crate::activity::MeetingStatus;
use crate::{library::time_label, processing_activity::WAITING};
impl Workbench {
    pub(super) fn monitor_jobs(&mut self, cx: &mut Context<Self>) {
        if self.job_monitor_running {
            return;
        }
        self.job_monitor_running = true;
        let service = self.recovery.clone();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let mut first = true;
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(500))
                    .await;
                let keep = this.update(cx, |this, _| {
                    if first {
                        first = false;
                        return true;
                    }
                    if !this.busy()
                        && this.meeting_work.active.is_none()
                        && this.pending_jobs.is_empty()
                    {
                        this.job_monitor_running = false;
                        false
                    } else {
                        true
                    }
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
                let service = service.clone();
                let result = runtime.spawn(async move { service.pending().await }).await;
                let Ok(Ok(jobs)) = result else {
                    let _ = this.update(cx, |this, cx| {
                        this.job_monitor_running = false;
                        this.last_error = Some(
                            "Unable to refresh processing progress; choose Refresh to try again"
                                .into(),
                        );
                        cx.notify();
                    });
                    break;
                };
                if this
                    .update(cx, |this, cx| {
                        if serde_json::to_value(&jobs).ok()
                            == serde_json::to_value(&this.pending_jobs).ok()
                        {
                            return;
                        }
                        let ended = this.requested_recording.clone().filter(|id| {
                            this.pending_jobs.iter().any(|run| {
                                &run.recording_id == id && !jobs.iter().any(|job| job.id == run.id)
                            })
                        });
                        let meetings: std::collections::BTreeSet<_> = this
                            .pending_jobs
                            .iter()
                            .filter(|run| {
                                run.configuration["meeting_finalization_id"].is_string()
                                    && !jobs.iter().any(|job| job.id == run.id)
                            })
                            .map(|run| run.recording_id.clone())
                            .collect();
                        this.pending_jobs = jobs;
                        if let Some(id) = ended
                            && !meetings.contains(&id)
                        {
                            this.refresh_meeting_reader(&id, cx);
                        }
                        for id in meetings {
                            this.meeting_recording_changed(id, cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }
    pub(super) fn processing_page(&self, cx: &mut Context<Self>) -> Div {
        let actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                button("refresh-jobs", "Refresh").on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_capture_recovery(cx);
                    let service = this.recovery.clone();
                    this.task(
                        "Reading pending jobs",
                        async move { Ok(Update::Jobs(service.pending().await?)) },
                        cx,
                    );
                })),
            )
            .child(
                button("recover-jobs", "Check for interrupted work").on_click(cx.listener(
                    |this, _, _, cx| {
                        let service = this.recovery.clone();
                        this.task(
                            "Checking for interrupted work",
                            async move {
                                let report = service.recover().await?;
                                Ok(Update::Recovered(report, service.pending().await?))
                            },
                            cx,
                        );
                    },
                )),
            );
        let mut view = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_header("Processing", actions))
            .child(self.interrupted_captures(cx));
        let recordings = self.processing_recordings();
        if !recordings.is_empty() {
            let count = recordings.len();
            view = view.child(
                div()
                    .debug_selector(move || format!("processing-count:{count}"))
                    .child(status_tag(format!("{count} in progress"), ACCENT)),
            );
        }
        for run in &self.pending_jobs {
            view = view.child(self.processing_job(run, cx));
        }
        // Work with neither a saved run nor a meeting card still shows its stage.
        for id in &recordings {
            if self.meeting_plans.iter().any(|(row, _)| row.id == *id) {
                continue;
            }
            if let Some(work) = self.recording_work(id).filter(|work| work.runs.is_empty()) {
                view = view.child(self.pending_work_card(id, work.stage, cx));
            }
        }
        // A capture being saved has no recording to name yet.
        if self.meeting_status() == MeetingStatus::Saving {
            view = view.child(
                div()
                    .debug_selector(|| "processing-saving".into())
                    .child(supporting("Saving the meeting recording…")),
            );
        } else if recordings.is_empty()
            && self.pending_jobs.is_empty()
            && self.meeting_plans.is_empty()
        {
            view = view.child(
                div()
                    .debug_selector(|| "processing-idle".into())
                    .child(supporting(
                        "No work in progress. You can retry a transcript from its recording.",
                    )),
            );
        }
        if !self.meeting_plans.is_empty() {
            view = view.child(section_heading("Unfinished meeting transcripts").pt_3());
        }
        for (recording, plan) in &self.meeting_plans {
            view = view.child(self.meeting_card(recording, plan, true, cx));
        }
        view
    }
    fn pending_work_card(&self, id: &str, stage: String, cx: &mut Context<Self>) -> Div {
        let selector = format!("processing-stage:{id}:{stage}");
        let target = id.to_owned();
        settings_panel()
            .gap_2()
            .child(label(self.recording_title(id)).min_w_0())
            .child(
                div()
                    .debug_selector(move || selector)
                    .child(status_tag(stage, ACCENT)),
            )
            .child(
                quiet(format!("open-work-{id}"), "Open recording")
                    .self_start()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open(target.clone(), window, cx)
                    })),
            )
    }
    pub(super) fn processing_job(&self, run: &ProcessingRun, cx: &mut Context<Self>) -> Div {
        let p = &run.result["progress"];
        let requested = run.configuration["cancellation_requested_at"].is_string();
        let stage = if requested {
            "Stopping".to_owned()
        } else {
            display::label(p["stage"].as_str().unwrap_or("preparing"))
        };
        let id = run.id.clone();
        let recording_id = run.recording_id.clone();
        let plan = run.configuration["meeting_finalization_id"].clone();
        let title = self
            .records
            .iter()
            .find(|r| r.id == run.recording_id)
            .map(display::title)
            .unwrap_or_else(|| "Recording".into());
        let cancel = gated(
            format!("cancel-job-{}", run.id),
            button(
                format!("cancel-job-{}", run.id),
                if requested {
                    "Cancellation requested"
                } else {
                    "Cancel processing"
                },
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.cancel_processing_run(id.clone(), recording_id.clone(), plan.clone(), cx);
            })),
            requested.then_some(Blocker::CancellationPending),
        );
        let progress = format!(
            "{} of {} processed · {} sections saved{}",
            time_label(p["audio_completed_ms"].as_i64()),
            time_label(p["audio_total_ms"].as_i64()),
            p["completed_chunks"].as_u64().unwrap_or(0),
            p["current_chunk_percent"]
                .as_u64()
                .map(|n| format!(" · current section {n}%"))
                .unwrap_or_default()
        );
        let column = || {
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .flex_grow(1.)
                .flex_basis(px(250.))
                .gap_1()
        };
        settings_panel()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        column()
                            .child(label(title).whitespace_normal())
                            .child(caption(format!(
                                "{} · Started {}",
                                display::label(&run.kind),
                                display::when(&run.started_at)
                            ))),
                    )
                    .child(
                        column()
                            .child(status_tag(
                                format!("{stage} · {}", model_name(&run.model)),
                                if requested { WARNING } else { ACCENT },
                            ))
                            .child(supporting(progress).whitespace_normal()),
                    )
                    .child(cancel),
            )
            .when(self.show_status_details, |row| {
                row.child(caption(format!("Run {}", run.id)))
            })
            .when(
                requested && run.configuration["cancellation_mode"] == "at_engine_boundary",
                |row| row.child(supporting("Processing will stop after the current step.")),
            )
    }
    pub(super) fn cancel_processing_run(
        &mut self,
        id: String,
        recording_id: String,
        plan: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        let service = self.job_control.clone();
        self.task(
            "Requesting cancellation",
            async move {
                let run = service.show(&id).await?;
                if run.recording_id != recording_id
                    || run.configuration["meeting_finalization_id"] != plan
                {
                    return Ok(Update::Message(
                        "This processing run has changed. Refresh before retrying.".into(),
                    ));
                }
                let r = service.cancel(&id).await?;
                Ok(Update::Message(if r.requested {
                    "Cancellation requested. Source audio and saved work are retained.".into()
                } else {
                    format!("Processing · {}", display::label(&r.status))
                }))
            },
            cx,
        );
    }
}

use jesinia_application::meeting::MeetingFinalization;

#[derive(Clone, Copy)]
enum MeetingAction {
    Dismiss,
    Restore,
}

fn missing_capture(recording: &Recording, plan: &MeetingFinalization) -> Option<&'static str> {
    if plan.completed.len() + 1 != plan.track_ids.len()
        || plan.status != "failed"
        || !plan
            .failures
            .iter()
            .any(|f| f.message.contains("source track unavailable or changed"))
    {
        return None;
    }
    let capture = &recording.metadata["capture"];
    let empty =
        |name: &str| capture["sourceAlignment"][name]["writtenFrameCount"].as_u64() == Some(0);
    if capture["requestedSystemAudio"] == true && empty("system") {
        return Some(
            if capture["errors"].as_array().is_some_and(|errors| {
                errors
                    .iter()
                    .any(|e| e.as_str().is_some_and(|v| v.contains("declined TCCs")))
            }) {
                "macOS blocked system audio. No system sound was recorded. Allow screen and system audio recording in System Settings before your next meeting."
            } else {
                "No system audio was recorded. Retrying can’t recover missing sound."
            },
        );
    }
    if capture["requestedMicrophoneUID"].is_string() && empty("microphone") {
        return Some(
            "No microphone audio was recorded. Check the microphone before your next meeting.",
        );
    }
    None
}

impl Workbench {
    fn meeting_action(&mut self, id: String, action: MeetingAction, cx: &mut Context<Self>) {
        let service = self.meeting.clone();
        let label = match action {
            MeetingAction::Dismiss => "Removing the reminder from Processing",
            MeetingAction::Restore => "Returning the meeting to Processing",
        };
        self.task(
            label,
            async move {
                service
                    .set_dismissed(&id, matches!(action, MeetingAction::Dismiss))
                    .await?;
                Ok(Update::MeetingReminderChanged(id))
            },
            cx,
        );
    }

    pub(super) fn meeting_card(
        &self,
        recording: &Recording,
        plan: &MeetingFinalization,
        in_queue: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = &recording.id;
        let dismissed = plan.dismissed_at.is_some();
        let unfinished = plan.needs_attention(recording);
        let work = self.recording_work(id);
        // Saved work that has not started can still be dismissed.
        let waiting = work.as_ref().is_some_and(|work| work.stage == WAITING)
            && self.meeting_work.waiting.contains(id);
        let running = work.is_some();
        let missing = missing_capture(recording, plan);
        let mut card = settings_panel()
            .gap_2()
            .child(label(if in_queue {
                display::title(recording)
            } else {
                "Meeting transcript".into()
            }))
            .child(supporting(format!(
                "{} · {} of {} sources processed · {}",
                if in_queue
                    && recording.title_override.is_none()
                    && display::generated_title(&recording.source_title).is_some()
                {
                    display::day_time(&recording.created_at).0
                } else {
                    display::when(&recording.created_at)
                },
                plan.completed.len(),
                plan.track_ids.len(),
                model_name(&plan.model)
            )));
        // Without a saved run yet, the card is where the actual stage shows.
        let stage = work
            .as_ref()
            .filter(|work| work.runs.is_empty())
            .map(|work| work.stage.clone());
        let note: String = if !unfinished {
            "Transcription complete.".into()
        } else if waiting {
            "Waiting to start…".into()
        } else if let Some(stage) = stage {
            stage
        } else if running {
            "Processing this recording…".into()
        } else if let Some(reason) = missing {
            reason.into()
        } else if plan.status == "completed" {
            "Transcription finished. Speaker analysis is unfinished.".into()
        } else if plan.status == "failed" {
            "Transcription stopped. Retrying keeps completed work.".into()
        } else {
            "Continue from the last saved step.".into()
        };
        let selector = format!("meeting-stage:{id}:{note}");
        card = card.child(
            div()
                .debug_selector(move || {
                    if waiting {
                        "meeting-waiting".into()
                    } else {
                        selector
                    }
                })
                .child(status_tag(
                    note,
                    if !unfinished {
                        SUCCESS
                    } else if running {
                        ACCENT
                    } else {
                        WARNING
                    },
                )),
        );
        for failure in &plan.failures {
            if self.show_status_details {
                card = card.child(caption(failure.message.clone()));
            } else if missing.is_none() {
                let message = if failure
                    .message
                    .contains("source track unavailable or changed")
                {
                    "An audio file is missing or has changed. Check Audio & sources before retrying.".into()
                } else {
                    display::problem(&failure.message)
                };
                card = card.child(supporting(message));
            }
        }
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        if in_queue {
            let target = id.clone();
            actions = actions.child(
                button(format!("open-finalization-{}", plan.id), "Open recording").on_click(
                    cx.listener(move |this, _, window, cx| this.open(target.clone(), window, cx)),
                ),
            );
            let target = id.clone();
            actions = actions.child(
                quiet(format!("sources-{}", plan.id), "Audio & sources").on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.open(target.clone(), window, cx);
                        this.recording_tab = library::RecordingTab::Audio;
                    },
                )),
            );
        }
        if unfinished && (!running || waiting) {
            if missing.is_none() && !waiting {
                let target = id.clone();
                let label = match plan.status.as_str() {
                    "completed" => "Continue speaker analysis",
                    "failed" => "Retry transcription",
                    _ => "Resume transcription",
                };
                actions = actions.child(gated(
                    format!("resume-{}", plan.id),
                    primary(format!("resume-{}", plan.id), label).on_click(
                        cx.listener(move |this, _, _, cx| this.resume_meeting(target.clone(), cx)),
                    ),
                    self.shutdown_blocker(),
                ));
            }
            let target = id.clone();
            let (label, action) = if dismissed {
                ("Restore to Processing", MeetingAction::Restore)
            } else {
                ("Dismiss", MeetingAction::Dismiss)
            };
            actions = actions.child(gated(
                format!("dismiss-{}", plan.id),
                quiet(format!("dismiss-{}", plan.id), label).on_click(cx.listener(
                    move |this, _, _, cx| this.meeting_action(target.clone(), action, cx),
                )),
                self.busy_blocker(),
            ));
            card = card.child(actions).child(caption(if dismissed {
                "Dismissed from Processing. The recording and any saved text stay in Library."
            } else { "Dismiss removes this reminder only. Restore it from the recording’s Processing tab in Library." }));
        } else if in_queue {
            card = card.child(actions);
        }
        card
    }
}
