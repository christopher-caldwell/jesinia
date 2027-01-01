use super::*;
use crate::transcript_review::transcript_control;
use jesinia_application::transcripts::*;
use jesinia_domain::corrections::{CorrectionEventState, SpeakerOverride};

const TARGET_PAGE_SIZE: usize = 20;

#[derive(Default)]
pub(super) struct RetainedEdits {
    generation: u64,
    panel: Option<RetainedPanel>,
}

struct RetainedPanel {
    scope: RetainedCorrectionScope,
    selection: TranscriptSelection,
    target_offset: usize,
    selected_id: Option<String>,
    loading: bool,
    history: Option<RetainedCorrectionHistory>,
    error: Option<&'static str>,
}

impl RetainedEdits {
    pub(super) fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    pub(super) fn close(&mut self) -> bool {
        self.generation += 1;
        self.panel.take().is_some()
    }

    pub(super) fn reconcile(&mut self, inspection: &TranscriptInspection) -> bool {
        if self.panel.as_ref().is_some_and(|panel| {
            panel.selection != inspection.selection || targets(inspection, &panel.scope).is_none()
        }) {
            return self.close();
        }
        false
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn history_for_test(&self) -> Option<&RetainedCorrectionHistory> {
        self.panel.as_ref()?.history.as_ref()
    }
}

fn targets<'a>(
    inspection: &'a TranscriptInspection,
    scope: &RetainedCorrectionScope,
) -> Option<&'a [String]> {
    match scope {
        RetainedCorrectionScope::OutsideCurrent => Some(&inspection.retained_correction_targets),
        RetainedCorrectionScope::BeforeAccept { candidate_id } => inspection
            .preview
            .as_ref()
            .filter(|preview| &preview.candidate.id == candidate_id)
            .map(|preview| {
                preview
                    .impact
                    .newly_unresolved_correction_targets
                    .as_slice()
            }),
        RetainedCorrectionScope::BeforeRestore
            if inspection.restore == RestoreOriginalReadiness::Ready =>
        {
            Some(&inspection.original.newly_unresolved_correction_targets)
        }
        RetainedCorrectionScope::BeforeRestore => None,
    }
}

impl Workbench {
    pub(super) fn retained_review_button(
        &self,
        scope: RetainedCorrectionScope,
        control: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let review = &self.transcript_review;
        let inspection = review.inspection.as_ref()?;
        if targets(inspection, &scope)?.is_empty() {
            return None;
        }
        let selection = inspection.selection;
        let navigation = self.navigation_generation;
        let id = self.requested_recording.clone()?;
        let title = match scope {
            RetainedCorrectionScope::OutsideCurrent => "Review saved edits",
            _ => "Review affected edits",
        };
        let in_menu = matches!(control, "review-restore-edits" | "review-retained-edits");
        Some(
            gated(
                control,
                quiet(control, title)
                    .when(in_menu, |button| button.w_full().justify_start())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let state = &mut this.transcript_review;
                        if this.navigation_generation != navigation
                            || this.requested_recording.as_ref() != Some(&id)
                            || state.loading
                            || state.writing
                            || !state.inspection.as_ref().is_some_and(|latest| {
                                selection == latest.selection
                                    && targets(latest, &scope).is_some_and(|ids| !ids.is_empty())
                            })
                        {
                            return;
                        }
                        state.actions_open = false;
                        state.retained.close();
                        state.retained.panel = Some(RetainedPanel {
                            scope: scope.clone(),
                            selection,
                            target_offset: 0,
                            selected_id: None,
                            loading: false,
                            history: None,
                            error: None,
                        });
                        state.review_origin = state
                            .confirmation_origin
                            .take()
                            .or_else(|| window.focused(cx));
                        state.review_close_focus.focus(window, cx);
                        this.clear_transcript_confirmation();
                        cx.notify();
                    })),
                self.transcript_io_blocker(),
            )
            .when(in_menu, |row| row.w_full()),
        )
    }

    pub(super) fn read_retained_history(
        &mut self,
        segment_id: String,
        offset: u32,
        cx: &mut Context<Self>,
    ) {
        let Some(recording_id) = self.requested_recording.clone() else {
            return;
        };
        let state = &mut self.transcript_review;
        let Some(panel) = &mut state.retained.panel else {
            return;
        };
        if state.loading
            || state.writing
            || self.update_installing
            || self.quit.draining()
            || !state.inspection.as_ref().is_some_and(|inspection| {
                inspection.selection == panel.selection
                    && targets(inspection, &panel.scope)
                        .is_some_and(|ids| ids.binary_search(&segment_id).is_ok())
            })
        {
            return;
        }
        panel.selected_id = Some(segment_id.clone());
        panel.loading = true;
        panel.history = None;
        panel.error = None;
        state.retained.generation += 1;
        let generation = state.retained.generation;
        let service = state.service.clone();
        let input = RetainedCorrectionInput {
            recording_id: recording_id.clone(),
            segment_id,
            selection: panel.selection,
            scope: panel.scope.clone(),
            offset,
        };
        let task = self
            .runtime
            .spawn(async move { service.retained_correction_history(input).await });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                let review = &mut this.transcript_review;
                if this.requested_recording.as_ref() != Some(&recording_id)
                    || review.retained.generation != generation
                {
                    return;
                }
                let Some(panel) = &mut review.retained.panel else {
                    return;
                };
                panel.loading = false;
                match result {
                    Ok(Ok(history)) => panel.history = Some(history),
                    Ok(Err(ReadRetainedCorrectionError::SelectionChanged)) => {
                        review.retained.close();
                        review.feedback = Some(
                            "The transcript changed. Review the refreshed edits before deciding."
                                .into(),
                        );
                        this.meeting_recording_changed(recording_id, cx);
                    }
                    Ok(Err(ReadRetainedCorrectionError::NotFound)) => {
                        panel.error = Some("This exact segment’s saved history is unavailable.");
                    }
                    _ => {
                        panel.error = Some(
                            "Couldn’t open this saved history. Return to the edit list to try again.",
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn page_retained_targets(
        &mut self,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.transcript_review.retained;
        let Some(panel) = &mut state.panel else {
            return;
        };
        state.generation += 1;
        panel.target_offset = offset;
        panel.selected_id = None;
        panel.history = None;
        panel.loading = false;
        panel.error = None;
        self.transcript_review.review_close_focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn retained_edits_view(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.transcript_review;
        let Some(panel) = &state.retained.panel else {
            return div();
        };
        let Some(inspection) = state.inspection.as_ref() else {
            return div();
        };
        let Some(ids) = targets(inspection, &panel.scope) else {
            return div();
        };
        let title = match panel.scope {
            RetainedCorrectionScope::OutsideCurrent => "Saved edits outside Current",
            RetainedCorrectionScope::BeforeAccept { .. } => "Edits that Accept would displace",
            RetainedCorrectionScope::BeforeRestore => "Edits that Restore would displace",
        };
        let mut heading = div()
            .flex_shrink_0()
            .px_3()
            .py_1()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(section_heading(title).flex_1())
            .child(transcript_control(
                "close-retained-edits",
                quiet("close-retained-edits", "Close review")
                    .track_focus(&state.review_close_focus)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_retained_review(window, cx);
                    })),
            ));
        let page = panel.history.as_ref().map_or(0, |history| history.offset);
        let body_id = match &panel.selected_id {
            Some(target) => format!("retained-history-{target}-{page}"),
            None => format!("retained-targets-{}", panel.target_offset),
        };
        let mut body = div()
            .id(body_id)
            .debug_selector(|| "retained-edits-body".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap_2();
        if panel.selected_id.is_some() {
            let target_offset = panel.target_offset;
            let mut toolbar = div()
                .flex()
                .flex_shrink_0()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_3()
                .child(transcript_control(
                    "retained-edit-list",
                    quiet("retained-edit-list", "Back to edits").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.page_retained_targets(target_offset, window, cx)
                        },
                    )),
                ));
            if let Some(history) = &panel.history {
                toolbar = toolbar.child(self.retained_history_pager(history, cx));
                body = body.child(self.retained_history_view(history));
            } else if let Some(error) = panel.error {
                body = body.child(caption(error).text_color(rgb(WARNING)));
            } else {
                body = body.child(caption("Reading saved edit history…"));
            }
            return div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .flex_col()
                .child(heading)
                .child(toolbar)
                .child(body);
        }
        let start = panel.target_offset;
        let end = (start + TARGET_PAGE_SIZE).min(ids.len());
        let previous = quiet("previous-edit-targets", "Previous").on_click(cx.listener(
            move |this, _, window, cx| {
                this.page_retained_targets(start.saturating_sub(TARGET_PAGE_SIZE), window, cx)
            },
        ));
        let next = quiet("next-edit-targets", "Next").on_click(
            cx.listener(move |this, _, window, cx| this.page_retained_targets(end, window, cx)),
        );
        heading = heading.child(
            div()
                .flex()
                .flex_wrap()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .child(caption(format!(
                    "{}–{} of {} segments",
                    start + 1,
                    end,
                    ids.len()
                )))
                .when(ids.len() > TARGET_PAGE_SIZE, |row| {
                    row.child(gated(
                        "previous-edit-targets",
                        previous,
                        (start == 0).then_some(Blocker::FirstPage),
                    ))
                    .child(gated(
                        "next-edit-targets",
                        next,
                        (end >= ids.len()).then_some(Blocker::LastPage),
                    ))
                }),
        );
        for (index, id) in ids.iter().enumerate().skip(start).take(TARGET_PAGE_SIZE) {
            let history_only = panel.scope == RetainedCorrectionScope::OutsideCurrent
                && inspection
                    .current
                    .unresolved_correction_targets
                    .binary_search(id)
                    .is_err();
            let id = id.clone();
            body = body.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        caption(id.clone())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .id(("retained-segment", index))
                            .tooltip(text_tooltip(id.clone())),
                    )
                    .when(history_only, |row| row.child(caption("History only")))
                    .child(
                        div()
                            .debug_selector(move || format!("retained-target-{index}"))
                            .child(gated(
                                ("retained-target", index),
                                quiet(("retained-target", index), "View history")
                                    .accessibility_label(format!("View saved edits for {id}"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.transcript_review.review_close_focus.focus(window, cx);
                                        this.read_retained_history(id.clone(), 0, cx)
                                    })),
                                self.transcript_io_blocker(),
                            )),
                    ),
            );
        }
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .child(heading)
            .child(body)
    }

    fn retained_history_pager(
        &self,
        history: &RetainedCorrectionHistory,
        cx: &mut Context<Self>,
    ) -> Div {
        let target_id = history.segment_id.clone();
        let previous_id = target_id.clone();
        let offset = history.offset;
        let next_offset = offset.saturating_add(RETAINED_CORRECTION_PAGE_SIZE);
        let previous = quiet("previous-edit-events", "Previous").on_click(cx.listener(
            move |this, _, window, cx| {
                this.transcript_review.review_close_focus.focus(window, cx);
                this.read_retained_history(
                    previous_id.clone(),
                    offset.saturating_sub(RETAINED_CORRECTION_PAGE_SIZE),
                    cx,
                )
            },
        ));
        let next =
            quiet("next-edit-events", "Next").on_click(cx.listener(move |this, _, window, cx| {
                this.transcript_review.review_close_focus.focus(window, cx);
                this.read_retained_history(target_id.clone(), next_offset, cx)
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(caption(format!(
                "{}–{} of {} edits · Newest first",
                offset + 1,
                offset as usize + history.events.len(),
                history.total_events
            )))
            .when(
                history.total_events > RETAINED_CORRECTION_PAGE_SIZE as usize,
                |row| {
                    row.child(gated(
                        "previous-edit-events",
                        previous,
                        (offset == 0).then_some(Blocker::FirstPage),
                    ))
                    .child(gated(
                        "next-edit-events",
                        next,
                        (next_offset as usize >= history.total_events).then_some(Blocker::LastPage),
                    ))
                },
            )
    }

    fn retained_history_view(&self, history: &RetainedCorrectionHistory) -> Div {
        let speaker = match &history.resolved.speaker {
            Some(SpeakerOverride::Profile(_)) => history
                .speaker_name
                .clone()
                .unwrap_or_else(|| "Saved profile".into()),
            Some(SpeakerOverride::Group(name)) => format!("Group: {name}"),
            Some(SpeakerOverride::Unknown) => "Unknown · saved override".into(),
            None => "No saved speaker override".into(),
        };
        let mut view = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                caption(format!(
                    "{} · {}",
                    library::time_label(history.start_ms),
                    history.segment_id
                ))
                .whitespace_normal(),
            )
            .child(label("Original target text"))
            .child(
                div()
                    .debug_selector(|| "retained-original-text".into())
                    .whitespace_normal()
                    .child(history.original_text.clone()),
            )
            .when_some(history.original_speaker_claim.clone(), |view, claim| {
                view.child(caption(format!("Source speaker label: {claim}")))
            })
            .child(label("Saved correction"))
            .child(
                div().whitespace_normal().child(
                    history
                        .resolved
                        .text
                        .clone()
                        .unwrap_or_else(|| "No saved text override".into()),
                ),
            )
            .child(caption(speaker))
            .child(section_heading("Edit history"));
        for (index, event) in history.events.iter().enumerate() {
            let action = match event.correction.action.as_str() {
                "undo" => "Undo".into(),
                "unknown" | "reject" => "Marked speaker Unknown".into(),
                "assign" => format!(
                    "Assigned speaker: {}",
                    event
                        .speaker_name
                        .as_deref()
                        .unwrap_or("profile unavailable")
                ),
                "group" => format!(
                    "Labeled as group: {}",
                    event
                        .correction
                        .batch
                        .as_ref()
                        .and_then(|batch| batch.group.as_deref())
                        .unwrap_or("label unavailable")
                ),
                "text" => "Edited text".into(),
                _ => "Saved correction".into(),
            };
            view = view.child(
                div()
                    .debug_selector(move || format!("retained-history-event-{index}"))
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .py_1()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label(action))
                    .child(caption(format!(
                        "{}{}",
                        display::when(&event.correction.created_at),
                        if event.effect == CorrectionEventState::Undone {
                            " · Undone"
                        } else {
                            ""
                        }
                    )))
                    .when(
                        event.correction.action != "undo"
                            && event.correction.replacement_text.is_some(),
                        |row| {
                            row.child(
                                div().whitespace_normal().child(
                                    event
                                        .correction
                                        .replacement_text
                                        .clone()
                                        .unwrap_or_default(),
                                ),
                            )
                        },
                    ),
            );
        }
        view
    }
}
