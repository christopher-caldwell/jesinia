use super::*;

#[cfg(all(test, target_os = "macos"))]
mod tests;

type Snapshot = Result<CaptureDiscovery, String>;

pub(super) struct CaptureRecoveryView {
    service: Arc<CaptureRecoveryService>,
    priority: Arc<CaptureDiscoveryPriority>,
    active: Option<Snapshot>,
    dismissed: Option<Snapshot>,
    show_dismissed: bool,
    revision: u64,
    read_requested: bool,
    reading: Option<tokio::task::AbortHandle>,
    working: Option<Action>,
    capture_active: bool,
    discovery_busy: bool,
    #[cfg(test)]
    discovery_passes: usize,
    dictation_active: bool,
    selected: Option<InspectedCapture>,
    confirming: bool,
    feedback: Option<(String, bool)>,
}

#[derive(Clone, Copy)]
pub(super) enum DictationCaptureEvent {
    Started,
    Saved,
    Failed,
}

#[derive(Clone, Copy)]
enum Action {
    Inspect,
    Recover,
    Dismiss,
    Restore,
}

enum Outcome {
    Inspected(Option<InspectedCapture>),
    Recovered(String, bool),
    Dismissal(bool, bool),
}

impl CaptureRecoveryView {
    pub(super) fn new(
        service: Arc<CaptureRecoveryService>,
        priority: Arc<CaptureDiscoveryPriority>,
    ) -> Self {
        Self {
            service,
            priority,
            active: None,
            dismissed: None,
            show_dismissed: false,
            revision: 0,
            read_requested: false,
            reading: None,
            working: None,
            capture_active: false,
            discovery_busy: false,
            #[cfg(test)]
            discovery_passes: 0,
            dictation_active: false,
            selected: None,
            confirming: false,
            feedback: None,
        }
    }

    pub(super) fn count(&self) -> usize {
        self.active
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map_or(0, |snapshot| snapshot.sessions.len())
    }

    pub(super) fn needs_attention(&self) -> bool {
        self.count() > 0 || self.active.as_ref().is_some_and(Result::is_err)
    }

    pub(super) fn mutation_pending(&self) -> bool {
        self.working
            .is_some_and(|action| !matches!(action, Action::Inspect))
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.confirming = false;
    }
}

impl Workbench {
    pub(super) fn refresh_capture_recovery(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.capture_recovery;
        state.revision += 1;
        state.read_requested = true;
        state.clear_selection();
        if self.area != Area::Jobs {
            state.show_dismissed = false;
            state.dismissed = None;
        }
        self.read_capture_recovery(cx);
        cx.notify();
    }

    pub(super) fn leave_capture_recovery(&mut self) {
        let state = &mut self.capture_recovery;
        state.clear_selection();
        state.show_dismissed = false;
        state.dismissed = None;
    }

    pub(super) fn dictation_capture_activity_changed(
        &mut self,
        event: DictationCaptureEvent,
        cx: &mut Context<Self>,
    ) {
        self.capture_recovery.dictation_active = matches!(event, DictationCaptureEvent::Started);
        self.local_capture_activity_changed(matches!(event, DictationCaptureEvent::Failed), cx);
    }

    pub(super) fn dictation_capture_listener_stopped(&mut self, cx: &mut Context<Self>) {
        if self.capture_recovery.dictation_active {
            self.dictation_capture_activity_changed(DictationCaptureEvent::Failed, cx);
        }
    }

    pub(super) fn local_capture_activity_changed(&mut self, failed: bool, cx: &mut Context<Self>) {
        let state = &mut self.capture_recovery;
        let active = self.capture_stop.is_some() || state.dictation_active;
        let changed = state.capture_active != active;
        state.capture_active = active;
        if changed && active {
            if let Some(reading) = &state.reading {
                reading.abort();
                state.read_requested = true;
            }
            state.revision += 1;
            state.clear_selection();
        }
        let discover =
            failed || (changed && !active && (state.discovery_busy || state.active.is_none()));
        if changed && !active {
            self.wake_automatic_retention();
        }
        if discover {
            self.refresh_capture_recovery(cx);
        } else if changed {
            self.read_capture_recovery(cx);
            cx.notify();
        }
    }

    fn read_capture_recovery(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.capture_recovery;
        if !state.read_requested
            || state.reading.is_some()
            || state.working.is_some()
            || state.capture_active
            || self.quit.draining()
            || self.update_installing
        {
            return;
        }
        state.read_requested = false;
        let revision = state.revision;
        let show_dismissed = state.show_dismissed;
        let service = state.service.clone();
        let Some(task) = state.priority.spawn(&self.runtime, async move {
            let active = service.discover().await.map_err(|error| error.to_string());
            let dismissed = if show_dismissed {
                Some(
                    service
                        .discover_dismissed()
                        .await
                        .map_err(|error| error.to_string()),
                )
            } else {
                None
            };
            (active, dismissed)
        }) else {
            state.discovery_busy = true;
            return;
        };
        state.reading = Some(task.abort_handle());
        #[cfg(test)]
        {
            state.discovery_passes += 1;
        }
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                let state = &mut this.capture_recovery;
                state.reading = None;
                if state.revision != revision {
                    this.read_capture_recovery(cx);
                } else {
                    match result {
                        Ok((active, dismissed)) => {
                            let busy = settle_snapshot(&mut state.active, active);
                            let dismissed_busy = state.show_dismissed
                                && dismissed.is_some_and(|snapshot| {
                                    settle_snapshot(&mut state.dismissed, snapshot)
                                });
                            state.discovery_busy = busy || dismissed_busy;
                        }
                        Err(error) if error.is_cancelled() => state.discovery_busy = true,
                        Err(error) => {
                            let error = error.to_string();
                            state.discovery_busy = false;
                            state.active = Some(Err(error.clone()));
                            state.dismissed = state.show_dismissed.then_some(Err(error));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn capture_recovery_action(
        &mut self,
        id: CaptureSessionId,
        action: Action,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.capture_recovery;
        if self.area != Area::Jobs
            || state.working.is_some()
            || state.reading.is_some()
            || state.capture_active
            || state.discovery_busy
            || self.quit.in_progress()
            || self.update_installing
        {
            return;
        }
        let selected = state
            .selected
            .as_ref()
            .filter(|detail| detail.session.session_id == id);
        let valid = match action {
            Action::Inspect => {
                let snapshot = if state.show_dismissed {
                    &state.dismissed
                } else {
                    &state.active
                };
                snapshot.as_ref().is_some_and(|result| {
                    result.as_ref().is_ok_and(|snapshot| {
                        snapshot
                            .sessions
                            .iter()
                            .any(|session| session.session_id == id)
                    })
                })
            }
            Action::Recover => state.confirming && selected.is_some_and(|detail| !detail.dismissed),
            Action::Dismiss => selected.is_some_and(|detail| !detail.dismissed),
            Action::Restore => selected.is_some_and(|detail| detail.dismissed),
        };
        if !valid {
            return;
        }
        state.working = Some(action);
        state.clear_selection();
        state.feedback = None;
        let service = state.service.clone();
        let revision = state.revision;
        let navigation = self.navigation_generation;
        let task = self.runtime.spawn(async move {
            match action {
                Action::Inspect => service
                    .inspect(&id)
                    .await
                    .map(Outcome::Inspected)
                    .map_err(|error| (error.kind(), error.to_string())),
                Action::Recover => service
                    .recover(&id)
                    .await
                    .map(|outcome| match outcome {
                        RecoveredCapture::Imported { bundle } => {
                            Outcome::Recovered(bundle.recording.id, true)
                        }
                        RecoveredCapture::AlreadyImported { recording_id } => {
                            Outcome::Recovered(recording_id, false)
                        }
                    })
                    .map_err(|error| (error.kind(), error.to_string())),
                Action::Dismiss | Action::Restore => {
                    let dismiss = matches!(action, Action::Dismiss);
                    service
                        .set_dismissed(&id, dismiss)
                        .await
                        .map(|changed| Outcome::Dismissal(dismiss, changed))
                        .map_err(|error| (error.kind(), error.to_string()))
                }
            }
        });
        cx.spawn(async move |view, cx| {
            let result = task.await.unwrap_or_else(|error| Err(("task", error.to_string())));
            let _ = view.update(cx, |this, cx| {
                let state = &mut this.capture_recovery;
                state.working = None;
                if matches!(action, Action::Inspect)
                    && (this.area != Area::Jobs
                        || this.navigation_generation != navigation
                        || state.revision != revision)
                {
                    if state.revision != revision {
                        this.read_capture_recovery(cx);
                    }
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Outcome::Inspected(Some(detail))) => {
                        if state.show_dismissed == detail.dismissed {
                            state.selected = Some(detail);
                        } else {
                            state.feedback = Some(("The session’s dismissal changed. Choose Refresh.".into(), true));
                            this.refresh_capture_recovery(cx);
                        }
                    }
                    Ok(Outcome::Inspected(None)) => {
                        state.feedback = Some(("This session is no longer available for recovery.".into(), true));
                        this.refresh_capture_recovery(cx);
                    }
                    Ok(Outcome::Recovered(id, imported)) => {
                        state.feedback = Some((if imported {
                            "Retained audio saved to the library."
                        } else {
                            "This capture is already in the library."
                        }.into(), false));
                        this.meeting_recording_changed(id, cx);
                        this.refresh_capture_recovery(cx);
                    }
                    Ok(Outcome::Dismissal(dismissed, changed)) => {
                        state.feedback = Some((match (dismissed, changed) {
                            (true, true) => "Capture dismissed. Find it under Show dismissed.",
                            (true, false) => "This capture was already dismissed.",
                            (false, true) => "Capture restored to Interrupted captures.",
                            (false, false) => "This capture was already restored.",
                        }.into(), false));
                        this.refresh_capture_recovery(cx);
                    }
                    Err((kind, error)) => {
                        let next = match kind {
                            "capture_active" => "Wait for capture or recovery to finish, then choose Refresh.",
                            "session_dismissed" => "Open Show dismissed and restore the session first.",
                            "session_removed" | "session_imported" | "session_not_found" | "session_changed" => "Choose Refresh to see eligible captures.",
                            _ => "Check the selected library and retained audio, then choose Refresh and try again.",
                        };
                        state.feedback = Some((format!("Interrupted capture: {error}. {next}"), true));
                        this.refresh_capture_recovery(cx);
                    }
                }
                this.finish_quit(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn interrupted_captures(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.capture_recovery;
        let snapshot = if state.show_dismissed {
            &state.dismissed
        } else {
            &state.active
        };
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(section_heading("Interrupted captures").flex_1())
                    .child(
                        quiet(
                            "toggle-dismissed-captures",
                            if state.show_dismissed {
                                "Back to interrupted"
                            } else {
                                "Show dismissed"
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.capture_recovery.show_dismissed =
                                !this.capture_recovery.show_dismissed;
                            this.capture_recovery.feedback = None;
                            this.refresh_capture_recovery(cx);
                        })),
                    ),
            );
        if let Some((message, failed)) = &state.feedback {
            section = section.child(
                supporting(message.clone()).when(*failed, |text| text.text_color(rgb(WARNING))),
            );
        }
        if let Some(action) = state.working {
            let label = match action {
                Action::Inspect => "Checking retained capture evidence…",
                Action::Recover => "Validating and importing retained audio…",
                Action::Dismiss | Action::Restore => "Updating capture dismissal…",
            };
            return section.child(supporting(label));
        }
        if state.reading.is_some() {
            return section.child(supporting("Checking for interrupted captures…"));
        }
        if state.capture_active {
            return section.child(supporting(
                "A local recording or dictation is in progress. Capture recovery is paused.",
            ));
        }
        if state.discovery_busy {
            return section.child(supporting(
                "Capture or recovery was busy at the last check. Choose Refresh after it finishes.",
            ));
        }
        match snapshot {
            None => section.child(supporting("Choose Refresh to check for interrupted captures.")),
            Some(Err(error)) => section.child(supporting(format!(
                "Couldn’t check interrupted captures. Check the selected library and choose Refresh. {error}"
            )).text_color(rgb(WARNING))),
            Some(Ok(snapshot)) if snapshot.sessions.is_empty() => section.child(supporting(
                if state.show_dismissed { "No dismissed captures." } else { "No interrupted captures." }
            )),
            Some(Ok(snapshot)) => section
                .child(caption(format!("{} {}",
                    snapshot.sessions.len(),
                    if state.show_dismissed { "dismissed" } else { "available to inspect" })))
                .children(snapshot.sessions.iter().map(|session| self.interrupted_capture_row(session, cx))),
        }
    }

    fn interrupted_capture_row(&self, session: &InterruptedCapture, cx: &mut Context<Self>) -> Div {
        let id = session.session_id.clone();
        let selected = self
            .capture_recovery
            .selected
            .as_ref()
            .filter(|detail| detail.session.session_id == id);
        let facts = selected.map_or(session, |detail| &detail.session);
        let mode = match facts.mode {
            CaptureMode::Meeting => "Meeting",
            CaptureMode::Dictation => "Dictation",
        };
        let coverage = match facts.coverage {
            CaptureCoverage::Unverified => "Coverage unverified",
            CaptureCoverage::Partial => "Partial coverage",
        };
        let inspect = id.clone();
        let mut row = div()
            .flex()
            .flex_col()
            .gap_1()
            .py_2()
            .border_t_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(facts.title.clone()))
                    .child(
                        div()
                            .debug_selector(|| "inspect-interrupted-capture".into())
                            .child(
                                quiet(format!("inspect-capture-{}", id.as_str()), "Inspect")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.capture_recovery_action(
                                            inspect.clone(),
                                            Action::Inspect,
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            .child(caption(format!(
                "{mode} · {} · {coverage}",
                facts.created_at
            )));
        let Some(detail) = selected else { return row };
        let stop = facts
            .stop_reason
            .and_then(parakeet_presentation::capture_health::stop_explanation);
        row = row
            .when_some(stop, |row, stop| row.child(supporting(stop)))
            .when(!facts.has_manifest, |row| {
                row.child(supporting(
                    "Capture did not produce a final manifest. Recording duration is unknown.",
                ))
            })
            .when(facts.has_frozen_plan, |row| {
                row.child(supporting(
                    "A saved transcription plan will be available for manual use.",
                ))
            })
            .children(
                facts
                    .sources
                    .iter()
                    .map(|source| supporting(source_details(source))),
            );

        let change = id.clone();
        if detail.dismissed {
            return row.child(button("restore-interrupted-capture", "Restore").on_click(
                cx.listener(move |this, _, _, cx| {
                    this.capture_recovery_action(change.clone(), Action::Restore, cx);
                }),
            ));
        }
        if self.capture_recovery.confirming {
            return row.child(supporting("Import the retained audio into this library? Coverage and timing may be incomplete."))
                .child(div().flex().flex_wrap().gap_2()
                    .child(div().debug_selector(|| "confirm-recover-capture".into()).child(
                        primary("confirm-recover-capture", "Recover audio")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.capture_recovery_action(id.clone(), Action::Recover, cx);
                            }))))
                    .child(quiet("cancel-recover-capture", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.capture_recovery.confirming = false;
                        cx.notify();
                    }))));
        }
        row.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "review-recover-capture".into())
                        .child(
                            button("review-recover-capture", "Recover…").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if this.capture_recovery.selected.as_ref().is_some_and(
                                        |detail| {
                                            detail.session.session_id == id && !detail.dismissed
                                        },
                                    ) {
                                        this.capture_recovery.confirming = true;
                                        cx.notify();
                                    }
                                },
                            )),
                        ),
                )
                .child(
                    quiet("dismiss-interrupted-capture", "Dismiss").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.capture_recovery_action(change.clone(), Action::Dismiss, cx);
                        },
                    )),
                ),
        )
    }
}

// A busy response is an observation about the lease. The last settled rows
// and their attention indicator still describe the last available evidence.
fn settle_snapshot(previous: &mut Option<Snapshot>, snapshot: Snapshot) -> bool {
    let busy = snapshot
        .as_ref()
        .is_ok_and(|snapshot| snapshot.capture_busy);
    if !busy {
        *previous = Some(snapshot);
    }
    busy
}

fn source_details(source: &CaptureSourceFacts) -> String {
    let kind = match source.kind {
        TrackKind::Microphone => "Microphone",
        TrackKind::System => "System audio",
        _ => "Audio",
    };
    let coverage = match (source.retained_bytes, source.reported_readable) {
        (_, Some(false)) => "reported unreadable".into(),
        (Some(bytes), _) => format!("{bytes} bytes retained"),
        (None, _) => "no retained audio".into(),
    };
    let offset = source
        .reported_offset_ms
        .map_or("offset unknown".into(), |ms| {
            format!("reported offset {ms} ms")
        });
    let duration = source
        .reported_duration_ms
        .map_or("source duration unknown".into(), |ms| {
            format!("reported duration {ms} ms")
        });
    let terminal = source
        .terminal_code
        .as_deref()
        .map_or(String::new(), |code| {
            format!(" · {}", code.replace('_', " "))
        });
    format!("{kind} · {coverage} · {offset} · {duration}{terminal}")
}
