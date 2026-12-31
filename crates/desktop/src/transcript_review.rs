use super::*;
use crate::library::{RecordingTab, time_label, track_name};
use gpui_base::ElementExt as _;
use jesinia_application::transcripts::*;
use std::{cell::Cell, rc::Rc};

const PAGE_SIZE: u32 = 40;

pub(super) struct TranscriptReview {
    pub(super) service: Arc<TranscriptDecisionService>,
    generation: u64,
    offset: u32,
    pub(super) loading: bool,
    pub(super) writing: bool,
    pub(super) actions_open: bool,
    actions_focus: FocusHandle,
    actions_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(super) inspection: Option<TranscriptInspection>,
    pub(super) feedback: Option<String>,
    pub(super) retained: retained_edits::RetainedEdits,
    pub(super) current_focus: FocusHandle,
    pub(super) confirmation_focus: FocusHandle,
    decision_focus: [FocusHandle; 3],
    pub(super) review_close_focus: FocusHandle,
    pub(super) confirmation_origin: Option<FocusHandle>,
    pub(super) review_origin: Option<FocusHandle>,
    read_error: bool,
}

impl TranscriptReview {
    pub(super) fn new(
        service: Arc<TranscriptDecisionService>,
        cx: &mut Context<Workbench>,
    ) -> Self {
        Self {
            service,
            generation: 0,
            offset: 0,
            loading: false,
            writing: false,
            actions_open: false,
            actions_focus: cx.focus_handle(),
            actions_bounds: Rc::new(Cell::new(Bounds::default())),
            inspection: None,
            feedback: None,
            retained: retained_edits::RetainedEdits::default(),
            current_focus: cx.focus_handle(),
            confirmation_focus: cx.focus_handle(),
            decision_focus: std::array::from_fn(|_| cx.focus_handle()),
            review_close_focus: cx.focus_handle(),
            confirmation_origin: None,
            review_origin: None,
            read_error: false,
        }
    }

    pub(super) fn change_recording(&mut self) {
        self.generation += 1;
        self.offset = 0;
        self.loading = false;
        self.actions_open = false;
        self.inspection = None;
        self.feedback = None;
        self.retained.close();
        self.confirmation_origin = None;
        self.review_origin = None;
        self.read_error = false;
    }

    pub(super) fn has_preview(&self) -> bool {
        self.inspection
            .as_ref()
            .is_some_and(|state| state.preview.is_some())
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn page_for_test(&self) -> Option<(u32, &TranscriptInspection)> {
        self.inspection
            .as_ref()
            .filter(|_| !self.loading)
            .map(|inspection| (self.offset, inspection))
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn feedback_for_test(&self) -> Option<&str> {
        self.feedback.as_deref()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Accept,
    Discard,
    Restore,
}

impl Decision {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Accept => "Accept Preview",
            Self::Discard => "Discard Preview",
            Self::Restore => "Restore Original",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RequestedDecision {
    recording_id: String,
    candidate_id: Option<String>,
    revision: i64,
    navigation: u64,
    pub(super) action: Decision,
    displaced: usize,
}

impl RequestedDecision {
    pub(super) fn confirmation(&self) -> String {
        let action = match self.action {
            Decision::Accept => "Use Preview as the Current transcript?",
            Decision::Discard => "Discard this Preview? The Current transcript stays selected.",
            Decision::Restore => "Use Original as the Current transcript?",
        };
        match self.displaced {
            0 => action.into(),
            1 => format!(
                "{action} One corrected segment will fall outside Current. Its saved edits are kept."
            ),
            n => format!(
                "{action} {n} corrected segments will fall outside Current. Their saved edits are kept."
            ),
        }
    }

    pub(super) fn review_scope(&self) -> Option<RetainedCorrectionScope> {
        if self.displaced == 0 {
            return None;
        }
        match self.action {
            Decision::Accept => self
                .candidate_id
                .clone()
                .map(|candidate_id| RetainedCorrectionScope::BeforeAccept { candidate_id }),
            Decision::Restore => Some(RetainedCorrectionScope::BeforeRestore),
            Decision::Discard => None,
        }
    }

    async fn commit(&self, service: &TranscriptDecisionService) -> Result<&'static str, String> {
        if let Some(candidate_id) = &self.candidate_id {
            let receipt = service
                .decide_candidate(DecideCandidateInput {
                    recording_id: self.recording_id.clone(),
                    candidate_id: candidate_id.clone(),
                    expected_revision: self.revision,
                    decision: if self.action == Decision::Accept {
                        CandidateDecision::Accept
                    } else {
                        CandidateDecision::Discard
                    },
                })
                .await
                .map_err(candidate_error)?;
            return Ok(match receipt.decision {
                CandidateDecision::Accept => "Preview accepted. Current transcript updated.",
                CandidateDecision::Discard => "Preview discarded. Current transcript kept.",
            });
        }
        let result = service
            .restore_original(RestoreOriginalInput {
                recording_id: self.recording_id.clone(),
                expected_revision: self.revision,
            })
            .await
            .map_err(restore_error)?;
        Ok(if result.changed {
            "Original restored as Current."
        } else {
            "Original is already Current."
        })
    }
}

fn candidate_error(error: DecideCandidateError) -> String {
    match error {
        DecideCandidateError::RevisionConflict { .. } => "Current or its corrections changed. Review the refreshed transcript before deciding.",
        DecideCandidateError::CandidateChanged | DecideCandidateError::AlreadyDecided => "The Preview changed or was already decided. Review the refreshed transcript options.",
        DecideCandidateError::Ineligible(_) => "This Preview can’t be accepted now. Review its refreshed status.",
        DecideCandidateError::NotFound => "This recording is no longer in the library.",
        DecideCandidateError::Persistence(_) => "Couldn’t confirm the decision. Check the refreshed transcript options before trying again.",
    }.into()
}

fn restore_error(error: RestoreOriginalError) -> String {
    match error {
        RestoreOriginalError::RevisionConflict { .. } => "Current or its corrections changed. Review the refreshed transcript before restoring.",
        RestoreOriginalError::PreviewPending => "Resolve the pending Preview before restoring Original.",
        RestoreOriginalError::OriginalAbsent => "This recording has no saved Original transcript.",
        RestoreOriginalError::NotFound => "This recording is no longer in the library.",
        RestoreOriginalError::Persistence(_) => "Couldn’t confirm the restore. Check the refreshed transcript options before trying again.",
    }.into()
}

/// Compare page ownership and attempt state before continuing at a nonzero offset.
fn same_preview(before: &TranscriptInspection, after: &TranscriptInspection) -> bool {
    match (&before.preview, &after.preview) {
        (Some(before_preview), Some(after_preview)) => {
            before.selection.revision == after.selection.revision
                && before_preview.candidate.id == after_preview.candidate.id
                && before_preview
                    .candidate
                    .sources
                    .iter()
                    .map(|source| (&source.track_id, &source.run_id, &source.status))
                    .eq(after_preview
                        .candidate
                        .sources
                        .iter()
                        .map(|source| (&source.track_id, &source.run_id, &source.status)))
        }
        _ => false,
    }
}

impl Workbench {
    pub(super) fn refresh_transcript_review(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.requested_recording.as_deref() == Some(id) {
            self.read_transcript_page(self.transcript_review.offset, cx);
        }
    }

    pub(super) fn read_transcript_page(&mut self, offset: u32, cx: &mut Context<Self>) {
        if self.update_installing || self.quit.draining() || self.transcript_review.writing {
            return;
        }
        let Some(id) = self.requested_recording.clone() else {
            return;
        };
        let state = &mut self.transcript_review;
        state.loading = true;
        state.generation += 1;
        let generation = state.generation;
        let service = state.service.clone();
        let task = self.runtime.spawn({
            let id = id.clone();
            async move {
                service
                    .inspect_page(
                        &id,
                        PreviewPage {
                            offset,
                            limit: PAGE_SIZE,
                        },
                    )
                    .await
            }
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                let state = &mut this.transcript_review;
                if this.requested_recording.as_deref() != Some(&id)
                    || generation != state.generation
                {
                    return;
                }
                match result {
                    Ok(Ok(inspection)) => {
                        if state.retained.reconcile(&inspection) {
                            state.feedback = Some("The transcript changed. Review the refreshed edits before deciding.".into());
                        }
                        if offset > 0
                            && inspection.preview.is_some()
                            && !state
                                .inspection
                                .as_ref()
                                .is_some_and(|before| same_preview(before, &inspection))
                        {
                            this.read_transcript_page(0, cx);
                            return;
                        }
                        state.offset = offset;
                        state.loading = false;
                        state.read_error = false;
                        state.inspection = Some(inspection);
                        if !state.has_preview() && this.recording_tab == RecordingTab::Preview {
                            this.recording_tab = RecordingTab::Transcript;
                        }
                    }
                    _ => {
                        state.loading = false;
                        state.inspection = None;
                        state.retained.close();
                        state.offset = 0;
                        state.read_error = true;
                        if this.recording_tab == RecordingTab::Preview {
                            this.recording_tab = RecordingTab::Transcript;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn proposed_transcript_decision(
        &self,
        action: Decision,
    ) -> Option<RequestedDecision> {
        self.transcript_decision(action).ok()
    }

    /// Why saved transcripts can't be read or changed just now.
    pub(super) fn transcript_io_blocker(&self) -> Option<Blocker> {
        if self.transcript_review.writing {
            Some(Blocker::SavingDecision)
        } else if self.transcript_review.loading {
            Some(Blocker::LoadingTranscript)
        } else {
            None
        }
    }

    /// The decision this action would make, or what stands in its way.
    fn transcript_decision(&self, action: Decision) -> Result<RequestedDecision, Blocker> {
        let state = &self.transcript_review;
        if let Some(blocker) = self
            .shutdown_blocker()
            .or_else(|| self.transcript_io_blocker())
        {
            return Err(blocker);
        }
        if state.retained.is_open() {
            return Err(Blocker::ReviewingSavedEdits);
        }
        if self.editing_title || self.editing_segment.is_some() {
            return Err(Blocker::UnsavedEdit);
        }
        if self.area != Area::Library {
            return Err(Blocker::NoRecordingOpen);
        }
        let detail = self
            .detail
            .as_ref()
            .filter(|detail| self.requested_recording.as_ref() == Some(&detail.recording.id))
            .ok_or(Blocker::LoadingTranscript)?;
        let inspection = state.inspection.as_ref().ok_or(if state.read_error {
            Blocker::TranscriptCheckFailed
        } else {
            Blocker::LoadingTranscript
        })?;
        let (candidate_id, displaced) = match action {
            Decision::Accept | Decision::Discard => {
                let preview = inspection.preview.as_ref().ok_or(Blocker::NoPreview)?;
                if action == Decision::Accept {
                    match preview.candidate.state {
                        CandidateState::Ready => {}
                        CandidateState::Staging => return Err(Blocker::PreviewUnfinished),
                        CandidateState::Ineligible => return Err(Blocker::PreviewIncomplete),
                        CandidateState::Stale => return Err(Blocker::PreviewStale),
                    }
                }
                (
                    Some(preview.candidate.id.clone()),
                    if action == Decision::Accept {
                        preview.impact.newly_unresolved_correction_targets.len()
                    } else {
                        0
                    },
                )
            }
            Decision::Restore if inspection.restore == RestoreOriginalReadiness::Ready => (
                None,
                inspection
                    .original
                    .newly_unresolved_correction_targets
                    .len(),
            ),
            Decision::Restore => {
                return Err(match inspection.restore {
                    RestoreOriginalReadiness::PreviewPending => Blocker::PreviewWaiting,
                    RestoreOriginalReadiness::OriginalAbsent => Blocker::NoOriginal,
                    _ => Blocker::OriginalSelected,
                });
            }
        };
        Ok(RequestedDecision {
            recording_id: detail.recording.id.clone(),
            candidate_id,
            revision: inspection.selection.revision,
            navigation: self.navigation_generation,
            action,
            displaced,
        })
    }

    pub(super) fn confirm_transcript_decision(
        &mut self,
        request: RequestedDecision,
        cx: &mut Context<Self>,
    ) {
        if self.proposed_transcript_decision(request.action).as_ref() != Some(&request)
            || self.busy()
        {
            if self.requested_recording.as_deref() == Some(&request.recording_id)
                && self.navigation_generation == request.navigation
            {
                self.transcript_review.feedback = Some(
                    "Transcript options changed. Review the current options before deciding."
                        .into(),
                );
                self.read_transcript_page(0, cx);
            }
            cx.notify();
            return;
        }
        let state = &mut self.transcript_review;
        state.writing = true;
        // Actions must not return over the tabs once the question is answered.
        state.actions_open = false;
        state.retained.close();
        state.feedback = None;
        state.generation += 1;
        self.meeting_work.reader_revision += 1;
        self.assistance.invalidate_notes_read();
        let service = state.service.clone();
        let task = self.runtime.spawn({
            let request = request.clone();
            async move { request.commit(&service).await }
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.transcript_review.writing = false;
                if this.requested_recording.as_deref() == Some(&request.recording_id) {
                    if this.navigation_generation == request.navigation {
                        if matches!(result, Ok(Ok(_))) && this.recording_tab == RecordingTab::Preview {
                            this.recording_tab = RecordingTab::Transcript;
                        }
                        this.transcript_review.feedback = Some(match result {
                            Ok(Ok(message)) => message.into(),
                            Ok(Err(message)) => message,
                            Err(_) => "Couldn’t confirm the outcome. Check the refreshed transcript options.".into(),
                        });
                    }
                    this.transcript_review.offset = 0;
                    if this.detail.as_ref().is_some_and(|detail| {
                        jesinia_application::meeting_assistance::is_meeting(&detail.recording)
                    }) && !this.quit.draining() && !this.update_installing {
                        this.refresh_meeting_notes(request.recording_id.clone(), cx);
                    }
                } else if let Some(id) = this.requested_recording.clone()
                    && this.transcript_review.inspection.is_none()
                {
                    this.refresh_transcript_review(&id, cx);
                }
                this.meeting_recording_changed(request.recording_id, cx);
                this.finish_quit(cx);
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(super) fn dismiss_transcript_overlay(&mut self) {
        self.clear_transcript_confirmation();
        self.transcript_review.actions_open = false;
        self.transcript_review.retained.close();
        self.transcript_review.review_origin = None;
    }

    pub(super) fn clear_transcript_confirmation(&mut self) {
        if matches!(
            self.confirm_action,
            Some(shell::ConfirmAction::Transcript(_))
        ) {
            self.confirm_action = None;
            self.transcript_review.confirmation_origin = None;
        }
    }

    pub(super) fn cancel_transcript_confirmation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(
            self.confirm_action,
            Some(shell::ConfirmAction::Transcript(_))
        ) {
            return false;
        }
        let origin = self.transcript_review.confirmation_origin.take();
        self.clear_transcript_confirmation();
        origin
            .as_ref()
            .unwrap_or(&self.transcript_review.current_focus)
            .focus(window, cx);
        cx.notify();
        true
    }

    pub(super) fn close_retained_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.transcript_review.retained.close() {
            return false;
        }
        let origin = self.transcript_review.review_origin.take();
        origin
            .as_ref()
            .unwrap_or(&self.transcript_review.current_focus)
            .focus(window, cx);
        cx.notify();
        true
    }

    fn transcript_decision_button(
        &self,
        action: Decision,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let decision = self.transcript_decision(action);
        let blocker = decision
            .as_ref()
            .err()
            .copied()
            .or_else(|| self.busy_blocker());
        let request = decision.ok();
        let (id, button, focus) = match action {
            Decision::Accept => (
                "accept-preview",
                primary("accept-preview", action.label()),
                0,
            ),
            Decision::Discard => (
                "discard-preview",
                quiet("discard-preview", action.label()),
                1,
            ),
            Decision::Restore => (
                "restore-original",
                quiet("restore-original", action.label()),
                2,
            ),
        };
        let origin = self.transcript_review.decision_focus[focus].clone();
        let button =
            button
                .track_focus(&origin)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(request) = &request
                        && this.proposed_transcript_decision(action).as_ref() == Some(request)
                    {
                        this.transcript_review.actions_open = false;
                        this.transcript_review.confirmation_origin = Some(origin.clone());
                        this.confirm_action =
                            Some(shell::ConfirmAction::Transcript(request.clone()));
                        this.transcript_review.confirmation_focus.focus(window, cx);
                        cx.notify();
                    }
                }));
        gated(id, button, blocker)
    }

    /// Escape closes the actions menu and returns to its trigger.
    pub(super) fn close_recording_actions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = &mut self.transcript_review;
        if self.area != Area::Library || !state.actions_open {
            return false;
        }
        state.actions_open = false;
        state.actions_focus.focus(window, cx);
        cx.notify();
        true
    }

    /// One menu in the header, immediately after Export. Opening it lays the
    /// list over the reader without moving playback or the tabs.
    pub(super) fn transcript_actions_menu(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.transcript_review;
        let open = state.actions_open;
        let bounds = state.actions_bounds.clone();
        let toggle = quiet("recording-actions", "Actions")
            .accessibility_label(if open {
                "Hide recording actions"
            } else {
                "Show recording actions"
            })
            .track_focus(&state.actions_focus)
            .when(open, |button| {
                button.bg(rgb(ELEVATED)).text_color(rgb(TEXT))
            })
            .on_click(cx.listener(|this, _, window, cx| {
                let state = &mut this.transcript_review;
                // Escape works straight after a click too.
                state.actions_focus.focus(window, cx);
                state.actions_open = !state.actions_open;
                if state.actions_open {
                    this.check_recording_folder(cx);
                }
                cx.notify();
            }));
        let control = transcript_control("recording-actions", toggle)
            .on_prepaint(move |rect, _, _| bounds.set(rect));
        let listed = open
            && self.confirm_action.is_none()
            && !self.recording_audio.is_open()
            && !state.retained.is_open();
        div().child(control).when(listed, |slot| {
            let origin = state.actions_bounds.get();
            slot.child(
                deferred(
                    anchored()
                        .anchor(Anchor::TopRight)
                        .position(point(origin.right(), origin.bottom() + px(2.)))
                        .snap_to_window_with_margin(px(8.))
                        .child(
                            div()
                                .debug_selector(|| "recording-actions-menu".into())
                                .occlude()
                                .w(px(280.))
                                .p_1()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .bg(rgb(PANEL))
                                .border_1()
                                .border_color(rgb(BORDER))
                                .rounded_md()
                                .shadow_lg()
                                .on_mouse_down_out(cx.listener(
                                    |this, event: &MouseDownEvent, _, cx| {
                                        let trigger = this.transcript_review.actions_bounds.get();
                                        if !trigger.contains(&event.position) {
                                            this.transcript_review.actions_open = false;
                                            cx.notify();
                                        }
                                    },
                                ))
                                .children(self.recording_actions(cx)),
                        ),
                )
                .with_priority(2),
            )
        })
    }

    /// Each action, most important first, in the header menu.
    fn recording_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let state = &self.transcript_review;
        let mut actions = self.recording_folder_buttons(cx);
        if state.inspection.as_ref().is_some_and(|inspection| {
            matches!(
                inspection.restore,
                RestoreOriginalReadiness::Ready | RestoreOriginalReadiness::PreviewPending
            )
        }) {
            actions.push(
                self.transcript_decision_button(Decision::Restore, cx)
                    .into_any_element(),
            );
        }
        if let Some(detail) = &self.detail {
            let recording = detail.recording.id.clone();
            let title = display::title(&detail.recording);
            let manage = quiet("recording-audio-actions", "Manage audio and transcript…")
                .w_full()
                .justify_start()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.transcript_review.actions_open = false;
                    this.open_recording_audio(recording.clone(), title.clone(), window, cx);
                }));
            actions.push(
                transcript_control("recording-audio-actions", manage)
                    .w_full()
                    .into_any_element(),
            );
        }
        let reload = quiet("refresh-transcript-options", "Reload saved transcript")
            .w_full()
            .justify_start()
            .on_click(cx.listener(|this, _, _, cx| {
                this.transcript_review.actions_open = false;
                if let Some(id) = this.requested_recording.clone() {
                    this.meeting_recording_changed(id, cx);
                }
            }));
        actions.push(
            div()
                .id("refresh-transcript-hint")
                .w_full()
                .tooltip(text_tooltip(
                    "Reload changes saved by processing or another window",
                ))
                .child(
                    gated(
                        "refresh-transcript-options",
                        reload,
                        self.transcript_io_blocker(),
                    )
                    .w_full(),
                )
                .into_any_element(),
        );
        for (scope, control) in [
            (
                RetainedCorrectionScope::BeforeRestore,
                "review-restore-edits",
            ),
            (
                RetainedCorrectionScope::OutsideCurrent,
                "review-retained-edits",
            ),
        ] {
            if let Some(review) = self.retained_review_button(scope, control, cx) {
                actions.push(review.into_any_element());
            }
        }
        // Last, so it sits apart from the everyday actions.
        if let Some(detail) = &self.detail {
            let recording = detail.recording.id.clone();
            let title = display::title(&detail.recording);
            let delete = quiet("delete-recording", "Delete recording…")
                .w_full()
                .justify_start()
                .text_color(rgb(DANGER))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.transcript_review.actions_open = false;
                    this.open_recording_deletion(recording.clone(), title.clone(), window, cx);
                }));
            actions.push(
                gated("delete-recording", delete, self.deletion_entry_blocker())
                    .w_full()
                    .into_any_element(),
            );
        }
        actions
    }

    pub(super) fn transcript_actions_feedback(&self) -> Option<Div> {
        let state = &self.transcript_review;
        if state.feedback.is_none() && !state.read_error {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(state.feedback.clone().map(caption))
                .when(state.read_error, |panel| {
                    panel.child(
                        caption("Couldn’t check transcript options. Choose Reload saved transcript to try again.")
                            .text_color(rgb(WARNING)),
                    )
                }),
        )
    }

    pub(super) fn transcript_preview_view(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.transcript_review;
        let view = div().flex_1().min_h_0().min_w_0().flex().flex_col();
        let Some(preview) = state
            .inspection
            .as_ref()
            .and_then(|inspection| inspection.preview.as_ref())
        else {
            return view.child(caption("Checking Preview…").px_3().py_2());
        };
        let page_rows = preview
            .attempts
            .iter()
            .map(|attempt| attempt.segments.len())
            .sum::<usize>();
        let start = state.offset as usize;
        let end = start + page_rows;
        let total = preview.impact.segment_count;
        let toolbar = div()
            .flex()
            .flex_wrap()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .px_3()
            .py_1()
            .child(self.transcript_decision_button(Decision::Accept, cx))
            .child(self.transcript_decision_button(Decision::Discard, cx))
            .when(total > PAGE_SIZE as usize, |row| {
                let offset = state.offset;
                let previous = quiet("previous-preview", "Previous").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.read_transcript_page(offset.saturating_sub(PAGE_SIZE), cx);
                    },
                ));
                let next =
                    quiet("next-preview", "Next").on_click(cx.listener(move |this, _, _, cx| {
                        this.read_transcript_page(offset.saturating_add(PAGE_SIZE), cx);
                    }));
                let io = self.transcript_io_blocker();
                row.child(gated(
                    "previous-preview",
                    previous,
                    io.or_else(|| (offset == 0).then_some(Blocker::FirstPage)),
                ))
                .child(gated(
                    "next-preview",
                    next,
                    io.or_else(|| (end >= total).then_some(Blocker::LastPage)),
                ))
            })
            .child(caption(if state.writing {
                "Saving decision…".into()
            } else if state.loading {
                "Loading Preview…".into()
            } else if total == 0 {
                "No preview text yet".into()
            } else {
                format!("{}–{} of {}", start + 1, end, total)
            }));
        let mut content = div()
            .id(("transcript-preview-page", state.offset as usize))
            .debug_selector(|| "preview-body".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .child(section_heading("Temporary Preview"))
            .children(self.retained_review_button(
                RetainedCorrectionScope::BeforeAccept {
                    candidate_id: preview.candidate.id.clone(),
                },
                "review-preview-edits",
                cx,
            ))
            .child(caption(format!(
                "{} · Current stays selected until you accept Preview.",
                model_name(&preview.candidate.model)
            )))
            .when_some(
                impact_hint(preview.impact.newly_unresolved_correction_targets.len()),
                |body, text| body.child(caption(text).text_color(rgb(WARNING))),
            )
            .when(
                self.editing_title || self.editing_segment.is_some(),
                |body| {
                    body.child(caption(
                        "Save or cancel your edit before changing the transcript.",
                    ))
                },
            );
        let source_name = |id: &str| {
            self.detail
                .as_ref()
                .and_then(|detail| detail.tracks.iter().find(|track| track.id == id))
                .map(|track| track_name(&track.kind))
                .unwrap_or("Source")
        };
        for (index, blocker) in preview.blockers.iter().enumerate() {
            let message = match blocker {
                PreviewBlocker::RevisionChanged => "Current or its corrections changed after this Preview was started. Discard it before starting again.".into(),
                PreviewBlocker::SourceInventoryChanged => "The available sources changed. Discard this Preview and check the sources.".into(),
                PreviewBlocker::PartialRecording => "This Preview covers only part of the recording.".into(),
                PreviewBlocker::SourcePending(track_id) => format!("{} needs a completed transcript.", source_name(track_id)),
                PreviewBlocker::SourceIneligible(track_id) => format!("{} needs usable text from the full source.", source_name(track_id)),
            };
            content = content.child(
                caption(message)
                    .debug_selector(move || format!("preview-blocker-{index}"))
                    .text_color(rgb(WARNING)),
            );
        }
        for (index, segment) in preview
            .attempts
            .iter()
            .flat_map(|attempt| &attempt.segments)
            .enumerate()
        {
            content = content.child(
                div()
                    .debug_selector(move || format!("preview-segment-{}", start + index))
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(caption(format!(
                        "{} · {}",
                        segment.track_id.as_deref().map_or("Source", source_name),
                        time_label(segment.start_ms)
                    )))
                    .child(
                        div()
                            .min_w_0()
                            .whitespace_normal()
                            .child(segment.text.clone()),
                    ),
            );
        }
        view.child(toolbar).child(content)
    }
}

fn impact_hint(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("One corrected segment falls outside the proposed transcript.".into()),
        n => Some(format!(
            "{n} corrected segments fall outside the proposed transcript."
        )),
    }
}

pub(super) fn transcript_control(id: &'static str, button: Button) -> Div {
    div().debug_selector(move || id.into()).child(button)
}
