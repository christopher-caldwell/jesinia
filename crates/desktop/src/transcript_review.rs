use super::*;
use crate::library::{RecordingTab, time_label, track_name};
use jesinia_application::transcripts::*;

const PAGE_SIZE: u32 = 40;

pub(super) struct TranscriptReview {
    pub(super) service: Arc<TranscriptDecisionService>,
    generation: u64,
    offset: u32,
    pub(super) loading: bool,
    pub(super) writing: bool,
    pub(super) actions_open: bool,
    /// The actions that don't fit the row, shown over the reader.
    pub(super) overflow_open: bool,
    actions_focus: FocusHandle,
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
            overflow_open: false,
            actions_focus: cx.focus_handle(),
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
        self.overflow_open = false;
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

const ACTION_HEIGHT: f32 = 30.;
const ACTION_GAP: f32 = 4.;
const TOGGLE_WIDTH: f32 = 96.;
const MORE_WIDTH: f32 = 80.;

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
        // More must not return over the tabs once the question is answered.
        state.overflow_open = false;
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
        self.transcript_review.overflow_open = false;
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
                        this.transcript_review.confirmation_origin = Some(origin.clone());
                        this.confirm_action =
                            Some(shell::ConfirmAction::Transcript(request.clone()));
                        this.transcript_review.confirmation_focus.focus(window, cx);
                        cx.notify();
                    }
                }));
        gated(id, button, blocker)
    }

    /// Escape closes More first, then the actions, and returns to the toggle.
    pub(super) fn close_recording_actions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = &mut self.transcript_review;
        if self.area != Area::Library || !state.actions_open {
            return false;
        }
        if state.overflow_open {
            state.overflow_open = false;
        } else {
            state.actions_open = false;
        }
        state.actions_focus.focus(window, cx);
        cx.notify();
        true
    }

    /// The Actions toggle and, once open, what fits beside it. The rest sits
    /// behind More, over the reader, so playback never moves.
    pub(super) fn transcript_actions(&self, shown: bool, cx: &mut Context<Self>) -> Div {
        let row = div()
            .debug_selector(|| "recording-actions-row".into())
            .relative()
            .h(px(if self.short_window {
                28.
            } else {
                ACTION_HEIGHT
            }))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(ACTION_GAP));
        if !shown {
            return row;
        }
        let state = &self.transcript_review;
        let open = state.actions_open;
        let toggle = button(
            "recording-actions",
            if open { "Actions ‹" } else { "Actions ›" },
        )
        .accessibility_label(if open { "Hide actions" } else { "Show actions" })
        .track_focus(&state.actions_focus)
        .w(px(TOGGLE_WIDTH))
        .justify_center()
        .text_color(rgb(ACCENT))
        .border_color(rgb(ACCENT))
        .on_click(cx.listener(|this, _, window, cx| {
            let state = &mut this.transcript_review;
            // Escape works straight after a click too.
            state.actions_focus.focus(window, cx);
            state.actions_open = !state.actions_open;
            state.overflow_open = false;
            if state.actions_open {
                this.check_recording_folder(cx);
            }
            cx.notify();
        }));
        let row = row.child(transcript_control("recording-actions", toggle));
        if !open {
            return row;
        }

        let mut actions = self.recording_actions(cx);
        let padding = if self.short_window { 24. } else { 40. };
        let room = f32::from(self.group_width) - padding - TOGGLE_WIDTH - ACTION_GAP;
        let total = actions
            .iter()
            .map(|(width, _)| width + ACTION_GAP)
            .sum::<f32>()
            - ACTION_GAP;
        let mut fitting = actions.len();
        if total > room {
            let mut used = MORE_WIDTH;
            fitting = actions
                .iter()
                .take_while(|(width, _)| {
                    used += width + ACTION_GAP;
                    used <= room
                })
                .count();
        }
        let rest = actions.split_off(fitting);
        let slot =
            |(width, action): (f32, AnyElement)| div().w(px(width)).flex_shrink_0().child(action);
        let row = row.children(actions.into_iter().map(slot));
        if rest.is_empty() {
            return row;
        }
        let more = button("more-actions", "More…")
            .accessibility_label("More recording actions")
            .w(px(MORE_WIDTH))
            .justify_center()
            .on_click(cx.listener(|this, _, _, cx| {
                this.transcript_review.overflow_open = !this.transcript_review.overflow_open;
                cx.notify();
            }));
        // A dialog or a question takes over; the list returns with it gone.
        let listed =
            state.overflow_open && self.confirm_action.is_none() && !self.recording_audio.is_open();
        row.child(transcript_control("more-actions", more))
            .when(listed, |row| {
                row.child(deferred(
                    div()
                        .debug_selector(|| "more-actions-list".into())
                        .absolute()
                        .top(px(ACTION_HEIGHT + 4.))
                        .left(px(TOGGLE_WIDTH + ACTION_GAP))
                        .occlude()
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .bg(rgb(PANEL))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .rounded_md()
                        .shadow_lg()
                        .children(rest.into_iter().map(slot)),
                ))
            })
    }

    /// Each action with the width it keeps, most important first.
    fn recording_actions(&self, cx: &mut Context<Self>) -> Vec<(f32, AnyElement)> {
        let state = &self.transcript_review;
        let mut actions = self.recording_folder_buttons(cx);
        if state.inspection.as_ref().is_some_and(|inspection| {
            matches!(
                inspection.restore,
                RestoreOriginalReadiness::Ready | RestoreOriginalReadiness::PreviewPending
            )
        }) {
            actions.push((
                130.,
                self.transcript_decision_button(Decision::Restore, cx)
                    .into_any_element(),
            ));
        }
        if let Some(detail) = &self.detail {
            let recording = detail.recording.id.clone();
            let title = display::title(&detail.recording);
            let manage = quiet("recording-audio-actions", "Manage audio and transcript…").on_click(
                cx.listener(move |this, _, window, cx| {
                    this.transcript_review.overflow_open = false;
                    this.open_recording_audio(recording.clone(), title.clone(), window, cx);
                }),
            );
            actions.push((
                210.,
                transcript_control("recording-audio-actions", manage).into_any_element(),
            ));
        }
        let reload = quiet("refresh-transcript-options", "Reload saved transcript").on_click(
            cx.listener(|this, _, _, cx| {
                if let Some(id) = this.requested_recording.clone() {
                    this.meeting_recording_changed(id, cx);
                }
            }),
        );
        actions.push((
            170.,
            div()
                .id("refresh-transcript-hint")
                .tooltip(text_tooltip(
                    "Reload changes saved by processing or another window",
                ))
                .child(gated(
                    "refresh-transcript-options",
                    reload,
                    self.transcript_io_blocker(),
                ))
                .into_any_element(),
        ));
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
                actions.push((160., review.into_any_element()));
            }
        }
        // Last, so it sits apart from the everyday actions.
        if let Some(detail) = &self.detail {
            let recording = detail.recording.id.clone();
            let title = display::title(&detail.recording);
            let delete = quiet("delete-recording", "Delete recording…")
                .text_color(rgb(WARNING))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.transcript_review.overflow_open = false;
                    this.open_recording_deletion(recording.clone(), title.clone(), window, cx);
                }));
            actions.push((
                140.,
                gated("delete-recording", delete, self.deletion_entry_blocker()).into_any_element(),
            ));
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
