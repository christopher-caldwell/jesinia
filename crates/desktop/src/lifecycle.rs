use super::{DictationCaptureEvent, Quit, Workbench};
use gpui::{AnyWindowHandle, App, Context, Entity, Global, PromptButton, PromptLevel};
use jesinia_infrastructure::native::MeetingCaptureProgress;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::mpsc;

pub(super) enum AppEvent {
    #[cfg(target_os = "macos")]
    Hide,
    Control(Control),
    DictationActivityChanged(Option<DictationCaptureEvent>),
    RestoreDictation,
    MeetingProgress(Arc<AtomicBool>, MeetingCaptureProgress),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Show,
    EnableDictation,
    DisableDictation,
    StartMeeting,
    StopMeeting,
    Quit,
}

impl Control {
    pub(super) fn dispatch(self, view: &mut Workbench, cx: &mut Context<Workbench>) {
        match self {
            Self::Show => Desktop::show(cx),
            Self::EnableDictation => view.start_dictation(cx),
            Self::DisableDictation => view.stop_dictation(cx),
            Self::StartMeeting => view.start_capture(cx),
            Self::StopMeeting => view.stop_capture(cx),
            Self::Quit => view.request_quit(cx),
        }
    }
}

/// The application owns one workbench and retains the same GPUI window across
/// native order-out and reopen. The window remains available to background tasks.
pub(super) struct Desktop {
    view: Entity<Workbench>,
    window: AnyWindowHandle,
    #[cfg(target_os = "macos")]
    status_item: Option<super::native_lifecycle::StatusItem>,
}
impl Global for Desktop {}

impl Desktop {
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn test_handles(&self) -> (AnyWindowHandle, Entity<Workbench>) {
        (self.window, self.view.clone())
    }

    pub(super) fn register(
        view: Entity<Workbench>,
        window: AnyWindowHandle,
        events: mpsc::UnboundedSender<AppEvent>,
        mut requests: mpsc::UnboundedReceiver<AppEvent>,
        #[cfg_attr(not(target_os = "macos"), allow(unused_variables))] native_status: bool,
        cx: &mut App,
    ) {
        #[cfg(target_os = "macos")]
        let status_item = native_status.then(|| {
            let item = super::native_lifecycle::StatusItem::new();
            item.refresh(view.read(cx).activity());
            cx.observe(&view, |view, cx| {
                if let Some(item) = &cx.global::<Self>().status_item {
                    item.refresh(view.read(cx).activity());
                }
            })
            .detach();
            item
        });
        cx.set_global(Self {
            view,
            window,
            #[cfg(target_os = "macos")]
            status_item,
        });
        cx.on_action(move |_: &Quit, _| {
            let _ = events.send(AppEvent::Control(Control::Quit));
        });
        cx.spawn(async move |cx| {
            while let Some(request) = requests.recv().await {
                match request {
                    #[cfg(target_os = "macos")]
                    AppEvent::Hide => {
                        let native = cx.update(|cx| {
                            let desktop = cx.global::<Self>();
                            let view = desktop.view.read(cx);
                            if view.update_installing || view.quit.in_progress() {
                                return None;
                            }
                            desktop
                                .window
                                .update(cx, |_, window, _| {
                                    super::native_lifecycle::native_window(window)
                                })
                                .ok()
                                .flatten()
                        });
                        // AppKit may call GPUI back synchronously when ordering out.
                        if let Some(window) = native {
                            window.orderOut(None);
                        }
                    }
                    AppEvent::Control(Control::Show) => cx.update(Self::show),
                    AppEvent::Control(control) => cx.update(|cx| {
                        let view = cx.global::<Self>().view.clone();
                        view.update(cx, |view, cx| control.dispatch(view, cx));
                    }),
                    AppEvent::RestoreDictation => cx.update(|cx| {
                        let view = cx.global::<Self>().view.clone();
                        view.update(cx, Workbench::restore_dictation);
                    }),
                    AppEvent::DictationActivityChanged(transition) => cx.update(|cx| {
                        let view = cx.global::<Self>().view.clone();
                        view.update(cx, |this, cx| {
                            if let Some(transition) = transition
                                && this.dictation_stop.is_some()
                            {
                                this.dictation_capture_activity_changed(transition, cx);
                            }
                            cx.notify();
                        });
                    }),
                    AppEvent::MeetingProgress(token, progress) => cx.update(|cx| {
                        let view = cx.global::<Self>().view.clone();
                        view.update(cx, |view, cx| {
                            if view
                                .capture_stop
                                .as_ref()
                                .is_some_and(|active| Arc::ptr_eq(active, &token))
                            {
                                view.meeting_progress = Some(progress);
                                cx.notify();
                            }
                        });
                    }),
                }
            }
        })
        .detach();
    }

    fn show(cx: &mut App) {
        let window = cx.global::<Self>().window;
        cx.activate(true);
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
}

#[derive(Default, PartialEq, Eq)]
enum QuitPhase {
    #[default]
    Idle,
    Confirming,
    Draining,
    ReportingFailure,
    Exiting,
}

#[derive(Default)]
pub(super) struct QuitFlow {
    phase: QuitPhase,
    failure: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum QuitStep {
    Ignore,
    Confirm,
    Drain,
}

#[derive(Debug, PartialEq, Eq)]
enum Settlement {
    Wait,
    Exit,
    Failed(String),
}

impl QuitFlow {
    pub(super) fn in_progress(&self) -> bool {
        self.phase != QuitPhase::Idle
    }

    pub(super) fn draining(&self) -> bool {
        matches!(self.phase, QuitPhase::Draining | QuitPhase::Exiting)
    }

    fn request(&mut self, capture: bool, installing: bool) -> QuitStep {
        if self.in_progress() || installing {
            return QuitStep::Ignore;
        }
        if capture {
            self.phase = QuitPhase::Confirming;
            QuitStep::Confirm
        } else {
            self.phase = QuitPhase::Draining;
            QuitStep::Drain
        }
    }

    fn confirm(&mut self, confirmed: bool) -> bool {
        if !confirmed {
            *self = Self::default();
            return false;
        }
        self.phase = QuitPhase::Draining;
        true
    }

    pub(super) fn track_failure(&mut self, error: String) {
        if matches!(self.phase, QuitPhase::Confirming | QuitPhase::Draining) {
            self.failure.get_or_insert(error);
        }
    }

    fn settle(
        &mut self,
        capture: bool,
        listener: bool,
        meeting_worker: bool,
        speaker_queue: bool,
    ) -> Settlement {
        if self.phase != QuitPhase::Draining {
            return Settlement::Wait;
        }
        if capture || listener || meeting_worker || speaker_queue {
            return Settlement::Wait;
        }
        if let Some(error) = self.failure.take() {
            self.phase = QuitPhase::ReportingFailure;
            return Settlement::Failed(error);
        }
        self.phase = QuitPhase::Exiting;
        Settlement::Exit
    }
}

impl Workbench {
    fn request_quit(&mut self, cx: &mut Context<Self>) {
        match self
            .quit
            .request(self.capture_stop.is_some(), self.update_installing)
        {
            QuitStep::Ignore => {}
            QuitStep::Drain => self.drain_for_quit(cx),
            QuitStep::Confirm => {
                Desktop::show(cx);
                let answer = self.main_window.update(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Warning,
                        "Finish recording before quitting?",
                        Some("Jesinia will wait for the recording to save before quitting."),
                        &[
                            PromptButton::cancel("Cancel"),
                            PromptButton::ok("Stop and Save"),
                        ],
                        cx,
                    )
                });
                cx.notify();
                cx.spawn(async move |view, cx| {
                    let confirmed = match answer {
                        Ok(answer) => answer.await == Ok(1),
                        Err(_) => false,
                    };
                    let _ = view.update(cx, |this, cx| {
                        if this.quit.confirm(confirmed) {
                            this.drain_for_quit(cx);
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    fn drain_for_quit(&mut self, cx: &mut Context<Self>) {
        self.meeting_work.close_admission();
        self.stop_bulk_deletion(cx);
        self.stop_capture(cx);
        self.dictation_shutdown.store(true, Ordering::SeqCst);
        self.cancel_rematches_for_quit(cx);
        self.begin_speaker_queue_shutdown(cx);
        self.finish_quit(cx);
        cx.notify();
    }

    pub(super) fn finish_quit(&mut self, cx: &mut Context<Self>) {
        match self.quit.settle(
            self.capture_stop.is_some(),
            self.dictation_stop.is_some(),
            self.meeting_work.open
                || self.capture_recovery.mutation_pending()
                || self.transcript_review.writing
                || self.bulk_deletion.deleting(),
            !self.queue_shutdown_complete,
        ) {
            Settlement::Wait => {}
            Settlement::Exit => {
                #[cfg(target_os = "macos")]
                super::native_lifecycle::approve_termination();
                cx.quit();
            }
            Settlement::Failed(error) => {
                self.last_error = Some(error.clone());
                Desktop::show(cx);
                let answer = self.main_window.update(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Critical,
                        "Jesinia stayed open",
                        Some(&error),
                        &["OK"],
                        cx,
                    )
                });
                cx.spawn(async move |view, cx| {
                    if let Ok(answer) = answer {
                        let _ = answer.await;
                    }
                    let _ = view.update(cx, |this, cx| {
                        this.quit = QuitFlow::default();
                        this.restore_meeting_worker(cx);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_quit_can_cancel_and_only_exits_after_both_workers_settle() {
        let mut flow = QuitFlow::default();
        assert_eq!(flow.request(true, false), QuitStep::Confirm);
        assert_eq!(flow.request(true, false), QuitStep::Ignore);
        assert!(!flow.confirm(false));
        assert_eq!(flow.request(true, false), QuitStep::Confirm);
        assert!(flow.confirm(true));
        assert_eq!(flow.settle(true, true, false, false), Settlement::Wait);
        assert_eq!(flow.settle(false, true, false, false), Settlement::Wait);
        assert_eq!(flow.settle(false, false, true, false), Settlement::Wait);
        assert_eq!(flow.settle(false, false, false, true), Settlement::Wait);
        assert_eq!(flow.settle(false, false, false, false), Settlement::Exit);
        assert_eq!(flow.request(false, false), QuitStep::Ignore);
    }

    #[test]
    fn failure_during_prompt_or_save_keeps_the_app_open() {
        for during_prompt in [true, false] {
            let mut flow = QuitFlow::default();
            assert_eq!(flow.request(true, false), QuitStep::Confirm);
            if during_prompt {
                flow.track_failure("capture could not be saved".into());
                assert_eq!(flow.settle(false, false, false, false), Settlement::Wait);
            }
            assert!(flow.confirm(true));
            if !during_prompt {
                flow.track_failure("capture could not be saved".into());
            }
            assert_eq!(
                flow.settle(false, false, false, false),
                Settlement::Failed("capture could not be saved".into())
            );
            assert_eq!(flow.request(false, false), QuitStep::Ignore);
        }
    }

    #[test]
    fn explicit_quit_waits_for_listener_and_does_not_interrupt_install() {
        let mut flow = QuitFlow::default();
        assert_eq!(flow.request(false, true), QuitStep::Ignore);
        assert_eq!(flow.request(false, false), QuitStep::Drain);
        assert_eq!(flow.settle(false, true, false, false), Settlement::Wait);
        assert_eq!(flow.settle(false, false, false, false), Settlement::Exit);
    }
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) mod desktop_tests;
