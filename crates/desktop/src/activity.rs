//! Refresh activity feedback while work is active; leave an idle library asleep.
use super::*;

impl Workbench {
    pub(super) fn start_heartbeat(&mut self, cx: &mut Context<Self>) {
        if self.heartbeat_running || (self.pending == 0 && self.metrics_path.is_none()) {
            return;
        }
        self.heartbeat_running = true;
        // A deliberately sleeping reader is not a stalled 100 ms heartbeat.
        self.heartbeat_last = Instant::now();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let result = this.update(cx, |this, cx| {
                    if this.pending == 0 && this.metrics_path.is_none() {
                        this.heartbeat_running = false;
                        return None;
                    }
                    this.heartbeat_ticks += 1;
                    this.heartbeat_max_ms = this
                        .heartbeat_max_ms
                        .max(this.heartbeat_last.elapsed().as_secs_f64() * 1000.);
                    this.heartbeat_last = Instant::now();
                    if this.dictation_stop.is_some() || this.dictation_overlay.is_some() {
                        this.refresh_dictation_overlay(cx);
                    }
                    // Idle dictation updates its overlay independently. The catalog
                    // only needs periodic repaints while a download is progressing.
                    // Dictation setup shows a download too.
                    let models = this.area == Area::Settings(SettingsTab::Models);
                    let downloads = models
                        || this.area == Area::Dictation
                        || !this.window_processing.is_empty();
                    let refresh = (downloads && this.models.download_progress().is_some())
                        || (!models && this.dictation_stop.is_some());
                    if this.capture_stop.is_some()
                        || refresh
                        || this.recording_audio.deletion_in_progress()
                    {
                        cx.notify();
                    }
                    let metrics = this.metrics_path.as_ref().map(|path| {
                        (
                            path.clone(),
                            serde_json::json!({
                                "max_100ms_heartbeat_interval_ms":this.heartbeat_max_ms,
                                "render_construction_peak_ms":this.render_peak_ms,
                                "render_count":this.render_count,
                                "background_jobs":this.pending,
                                "active_work":this.activity_count(),
                                "activity_refresh_ticks":this.heartbeat_ticks,
                            }),
                        )
                    });
                    Some((this.runtime.clone(), metrics))
                });
                let Ok(Some((runtime, metrics))) = result else {
                    break;
                };
                if let Some((path, metrics)) = metrics {
                    // At most one diagnostics write is in flight, even on a slow disk.
                    let _ = runtime
                        .spawn(async move {
                            let _ = tokio::fs::write(path, metrics.to_string()).await;
                        })
                        .await;
                }
            }
        })
        .detach();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MeetingStatus {
    Idle,
    Starting,
    Recording,
    Saving,
    Failed,
}

impl MeetingStatus {
    pub(super) fn active(self) -> bool {
        matches!(self, Self::Starting | Self::Recording | Self::Saving)
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Idle => "Meeting: Idle",
            Self::Starting => "Meeting: Starting…",
            Self::Recording => "Meeting: Recording",
            Self::Saving => "Meeting: Saving…",
            Self::Failed => "Meeting: Needs attention",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DictationStatus {
    Off,
    Starting,
    Listening,
    Recording,
    Saving,
    Stopping,
    Failed,
}

impl DictationStatus {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Off => "Dictation: Off",
            Self::Starting => "Dictation: Starting…",
            Self::Listening => "Dictation: Listening",
            Self::Recording => "Dictation: Recording",
            Self::Saving => "Dictation: Transcribing and saving…",
            Self::Stopping => "Dictation: Stopping listener…",
            Self::Failed => "Dictation: Needs attention",
        }
    }
}

/// Menu-safe state. Recording titles, text, paths and error details stay in the workbench.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Activity {
    pub(super) meeting: MeetingStatus,
    pub(super) dictation: DictationStatus,
    pub(super) has_listener: bool,
    /// Off because something is missing, not only switched off.
    pub(super) dictation_needs_setup: bool,
    pub(super) failed: bool,
    pub(super) capture_attention: bool,
    pub(super) recovery_attention: bool,
    /// Each command carries what blocks it, so menus can say why.
    pub(super) enable_dictation: Option<Blocker>,
    pub(super) disable_dictation: Option<Blocker>,
    pub(super) start_meeting: Option<Blocker>,
    pub(super) stop_meeting: Option<Blocker>,
    pub(super) quit: Option<Blocker>,
}

impl Activity {
    pub(super) fn dictation_setup_incomplete(self) -> bool {
        self.dictation == DictationStatus::Off && self.dictation_needs_setup
    }

    pub(super) fn dictation_label(self) -> &'static str {
        if self.dictation_setup_incomplete() {
            "Dictation: Not set up"
        } else {
            self.dictation.label()
        }
    }

    /// Yellow marks incomplete setup separately from a ready listener that is off.
    pub(super) fn dictation_status_color(self) -> u32 {
        if self.dictation_setup_incomplete() {
            WARNING
        } else if matches!(
            self.dictation,
            DictationStatus::Listening | DictationStatus::Recording | DictationStatus::Saving
        ) {
            SUCCESS
        } else {
            MUTED
        }
    }

    pub(super) fn needs_attention(self) -> bool {
        self.capture_attention
            || self.recovery_attention
            || self.failed
            || self.meeting == MeetingStatus::Failed
            || self.dictation == DictationStatus::Failed
    }

    #[cfg(target_os = "macos")]
    pub(super) fn status_title(self) -> &'static str {
        match (self.meeting, self.dictation) {
            (MeetingStatus::Recording, _) | (_, DictationStatus::Recording) => "Recording",
            (MeetingStatus::Saving, _) | (_, DictationStatus::Saving) => "Saving",
            (MeetingStatus::Starting, _) | (_, DictationStatus::Starting) => "Starting",
            _ if self.needs_attention() => "Attention",
            (_, DictationStatus::Listening) => "Listening",
            (_, DictationStatus::Stopping) => "Stopping",
            _ => "",
        }
    }
}

impl Workbench {
    pub(super) fn meeting_status(&self) -> MeetingStatus {
        match (self.capture_stop.as_deref(), self.meeting_progress) {
            (Some(stop), progress)
                if stop.load(Ordering::SeqCst)
                    || progress == Some(MeetingCaptureProgress::Saving)
                    || jesinia_presentation::capture_health::native_finishing(
                        &self.meeting_health(),
                    ) =>
            {
                MeetingStatus::Saving
            }
            (Some(_), Some(MeetingCaptureProgress::Recording)) => MeetingStatus::Recording,
            (Some(_), _) => MeetingStatus::Starting,
            (None, _) if self.capture_setup.recording_error.is_some() => MeetingStatus::Failed,
            (None, _) => MeetingStatus::Idle,
        }
    }

    pub(super) fn activity(&self) -> Activity {
        let has_listener = self.dictation_stop.is_some();
        let state = self.dictation_state.lock().ok();
        let name = state.as_ref().and_then(|state| state["state"].as_str());
        let dictation = match name {
            Some(
                "failed" | "listener_failed" | "retained_after_failure" | "insertion_unverified",
            ) => DictationStatus::Failed,
            _ if !has_listener => DictationStatus::Off,
            _ if !self.can_disable_dictation() => DictationStatus::Stopping,
            Some("listener_starting" | "starting") => DictationStatus::Starting,
            Some("listening") => DictationStatus::Recording,
            Some("transcribing") => DictationStatus::Saving,
            _ => DictationStatus::Listening,
        };
        Activity {
            meeting: self.meeting_status(),
            dictation,
            has_listener,
            dictation_needs_setup: self.dictation_needs_setup(),
            failed: self.last_error.is_some(),
            recovery_attention: self.capture_recovery.needs_attention(),
            capture_attention: self.capture_setup.saved_warning.is_some()
                || !jesinia_presentation::capture_health::live_warnings(&self.meeting_health())
                    .is_empty(),
            enable_dictation: self.dictation_enable_blocker(),
            disable_dictation: self.dictation_disable_blocker(),
            start_meeting: self.meeting_start_blocker(),
            stop_meeting: self.meeting_stop_blocker(),
            quit: self.shutdown_blocker(),
        }
    }
}

#[cfg(test)]
mod tests {
    // A glob import would bring `gpui::test` through `main`, shadowing `#[test]`.
    use super::{Activity, DictationStatus, MeetingStatus};
    use crate::ui::{MUTED, SUCCESS, WARNING};

    fn activity(dictation: DictationStatus, needs_setup: bool) -> Activity {
        Activity {
            meeting: MeetingStatus::Idle,
            dictation,
            has_listener: false,
            dictation_needs_setup: needs_setup,
            failed: false,
            capture_attention: false,
            recovery_attention: false,
            enable_dictation: None,
            disable_dictation: None,
            start_meeting: None,
            stop_meeting: None,
            quit: None,
        }
    }

    #[::core::prelude::v1::test]
    fn incomplete_dictation_setup_is_yellow_and_ready_off_is_muted() {
        let incomplete = activity(DictationStatus::Off, true);
        assert_eq!(incomplete.dictation_status_color(), WARNING);
        assert_eq!(incomplete.dictation_label(), "Dictation: Not set up");
        let off = activity(DictationStatus::Off, false);
        assert_eq!(off.dictation_status_color(), MUTED);
        assert_eq!(off.dictation_label(), "Dictation: Off");
        assert_eq!(
            activity(DictationStatus::Listening, false).dictation_status_color(),
            SUCCESS
        );
        assert_eq!(
            activity(DictationStatus::Failed, false).dictation_status_color(),
            MUTED
        );
    }
}
