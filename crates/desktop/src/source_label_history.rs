//! The labels saved from one source, and reviewed undo of a whole batch. The
//! list and every review are read from the retained records on screen.
use super::*;
use jesinia_application::source_labels::*;

const PAGE: usize = 20;

pub(super) struct View {
    service: Arc<SourceLabelService>,
    pub(super) open: Option<Open>,
    /// Advance when a list or a review still on its way is no longer wanted.
    list_generation: u64,
    review_generation: u64,
    /// A confirmed undo is being written; no other may be submitted.
    undoing: bool,
}

pub(super) struct Open {
    recording: String,
    track: String,
    /// [`source_evidence`] of the records on screen.
    evidence: String,
    /// The records on screen have not been listed yet.
    outdated: bool,
    loading: bool,
    pub(super) batches: Option<Vec<SourceLabelBatchSummary>>,
    pub(super) review: Option<Review>,
    error: Option<String>,
    /// The retained records moved on from what is shown.
    pub(super) stale: bool,
    page: usize,
}

pub(super) struct Review {
    batch_id: String,
    revision: String,
}

pub(super) struct Failure {
    stale: bool,
    message: String,
}

impl From<ReviewSourceLabelUndoError> for Failure {
    fn from(error: ReviewSourceLabelUndoError) -> Self {
        Self {
            stale: matches!(error, ReviewSourceLabelUndoError::Conflict(_)),
            message: error.to_string(),
        }
    }
}

pub(super) enum Change {
    Listed(u64, Result<Vec<SourceLabelBatchSummary>, Failure>),
    Reviewed(u64, Result<SourceLabelUndoReview, Failure>),
    Undone {
        generation: u64,
        recording: String,
        title: String,
        result: Result<usize, Failure>,
    },
}

impl View {
    pub(super) fn new(service: Arc<SourceLabelService>) -> Self {
        Self {
            service,
            open: None,
            list_generation: 0,
            review_generation: 0,
            undoing: false,
        }
    }

    pub(super) fn close(&mut self) {
        self.list_generation += 1;
        self.review_generation += 1;
        self.open = None;
    }

    pub(super) fn dismiss_review(&mut self) {
        self.review_generation += 1;
        if let Some(open) = self.open.as_mut() {
            open.review = None;
        }
    }

    /// Show this source's labels once `refresh_source_label_history` runs.
    pub(super) fn open_for(&mut self, recording: String, track: String) {
        self.close();
        self.open = Some(Open {
            recording,
            track,
            evidence: String::new(),
            outdated: true,
            loading: false,
            batches: None,
            review: None,
            error: None,
            stale: false,
            page: 0,
        });
    }

    fn is_open_for(&self, recording: &str, track: &str) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.recording == recording && open.track == track)
    }

    /// Nothing listed from older records stays on screen.
    pub(super) fn detail_changed(&mut self, detail: &RecordingDetail) {
        let Some(open) = self.open.as_mut() else {
            return;
        };
        if open.recording != detail.recording.id
            || !detail.tracks.iter().any(|track| track.id == open.track)
        {
            self.close();
            return;
        }
        let evidence = source_evidence(detail, &open.track).unwrap_or_default();
        if open.evidence == evidence && !open.stale {
            return;
        }
        open.evidence = evidence;
        self.outdate();
    }

    /// The list must be read again.
    pub(super) fn outdate(&mut self) {
        self.list_generation += 1;
        self.dismiss_review();
        if let Some(open) = self.open.as_mut() {
            open.outdated = true;
            open.loading = false;
            open.batches = None;
            open.stale = false;
            open.error = None;
        }
    }
}

fn target_label(target: &SourceLabelBatchTarget) -> String {
    match target {
        SourceLabelBatchTarget::Person { name: Some(name) } => format!("Person: {name}"),
        SourceLabelBatchTarget::Person { name: None } => "A person no longer saved".into(),
        SourceLabelBatchTarget::Group { label } => format!("Group: {label}"),
    }
}

/// Why the batch can't be undone together.
fn protection(batch: &SourceLabelBatchSummary) -> Option<String> {
    if batch.can_undo() {
        return None;
    }
    let size = batch.size;
    let undone = batch.count(BatchTurnState::Undone);
    if undone == size {
        return Some("Already undone.".into());
    }
    let mut reasons = Vec::new();
    for (count, text) in [
        (
            batch.count(BatchTurnState::ChangedSince),
            "edited since and kept",
        ),
        (undone, "already undone"),
        (
            batch.count(BatchTurnState::NotCurrent),
            "no longer in the Current transcript",
        ),
        (size.saturating_sub(batch.turns.len()), "no longer retained"),
    ] {
        if count > 0 {
            reasons.push(format!("{count} of {size} turns {text}"));
        }
    }
    Some(format!(
        "Can’t undo together: {}. Undo the remaining lines one at a time in the Transcript.",
        reasons.join("; ")
    ))
}

fn turn_time(turn: &SourceLabelBatchTurn) -> String {
    turn.start_ms
        .zip(turn.end_ms)
        .map(|(start, end)| clock::range(start, end))
        .unwrap_or_else(|| "No time".into())
}

fn span(batch: &SourceLabelBatchSummary) -> String {
    let start = batch.turns.iter().filter_map(|turn| turn.start_ms).min();
    let end = batch.turns.iter().filter_map(|turn| turn.end_ms).max();
    start
        .zip(end)
        .map(|(start, end)| format!(" · {}", clock::range(start, end)))
        .unwrap_or_default()
}

impl Workbench {
    pub(super) fn toggle_source_label_history(&mut self, track: String, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let recording = detail.recording.id.clone();
        if self.source_label_history.is_open_for(&recording, &track) {
            self.source_label_history.close();
            self.close_voice_samples(cx);
        } else {
            self.close_voice_samples(cx);
            self.source_label_history.open_for(recording, track);
            self.refresh_source_label_history(cx);
        }
        cx.notify();
    }

    /// Read the open list if the records on screen haven't been listed.
    pub(super) fn refresh_source_label_history(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let history = &mut self.source_label_history;
        let Some(open) = history.open.as_mut() else {
            return;
        };
        if open.recording != detail.recording.id || !open.outdated || open.loading {
            return;
        }
        open.evidence = source_evidence(detail, &open.track).unwrap_or_default();
        open.outdated = false;
        open.loading = true;
        let (recording, track, evidence) = (
            open.recording.clone(),
            open.track.clone(),
            open.evidence.clone(),
        );
        history.list_generation += 1;
        let generation = history.list_generation;
        let service = history.service.clone();
        self.task(
            "Reading saved source labels",
            async move {
                Ok(Update::SourceLabelHistory(Box::new(Change::Listed(
                    generation,
                    service
                        .batches(&recording, &track, &evidence)
                        .await
                        .map_err(Failure::from),
                ))))
            },
            cx,
        );
    }

    fn review_source_label_undo(&mut self, batch_id: String, cx: &mut Context<Self>) {
        let history = &mut self.source_label_history;
        history.dismiss_review();
        let Some(open) = history.open.as_mut() else {
            return;
        };
        open.error = None;
        open.page = 0;
        let (recording, track, evidence) = (
            open.recording.clone(),
            open.track.clone(),
            open.evidence.clone(),
        );
        let generation = history.review_generation;
        let service = history.service.clone();
        self.task(
            "Reviewing source label undo",
            async move {
                Ok(Update::SourceLabelHistory(Box::new(Change::Reviewed(
                    generation,
                    service
                        .review_undo_shown(&recording, &track, &batch_id, &evidence)
                        .await
                        .map_err(Failure::from),
                ))))
            },
            cx,
        );
    }

    pub(super) fn confirm_source_label_undo(&mut self, cx: &mut Context<Self>) {
        let title = self
            .detail
            .as_ref()
            .map(|detail| display::title(&detail.recording))
            .unwrap_or_default();
        let history = &mut self.source_label_history;
        if history.undoing {
            return;
        }
        let Some((recording, review)) = history
            .open
            .as_ref()
            .and_then(|open| Some((open.recording.clone(), open.review.as_ref()?)))
        else {
            return;
        };
        let input = UndoSourceLabelInput {
            recording_id: recording.clone(),
            batch_id: review.batch_id.clone(),
            review_revision: review.revision.clone(),
            confirmed: true,
        };
        history.undoing = true;
        let generation = history.review_generation;
        let service = history.service.clone();
        self.task(
            "Undoing source label",
            async move {
                Ok(Update::SourceLabelHistory(Box::new(Change::Undone {
                    generation,
                    recording,
                    title,
                    result: service
                        .undo(input)
                        .await
                        .map(|batch| batch.turns.len())
                        .map_err(|error| Failure {
                            stale: matches!(
                                error,
                                UndoSourceLabelError::Conflict(_)
                                    | UndoSourceLabelError::Review(
                                        ReviewSourceLabelUndoError::Conflict(_)
                                    )
                            ),
                            message: error.to_string(),
                        }),
                })))
            },
            cx,
        );
    }

    /// Returns true when the status it set should stay.
    pub(super) fn apply_source_label_history(
        &mut self,
        change: Change,
        cx: &mut Context<Self>,
    ) -> bool {
        let history = &mut self.source_label_history;
        match change {
            Change::Listed(generation, result) => {
                if generation == history.list_generation
                    && let Some(open) = history.open.as_mut()
                {
                    open.loading = false;
                    match result {
                        Ok(batches) => open.batches = Some(batches),
                        Err(failure) => {
                            open.stale = failure.stale;
                            open.error = Some(failure.message);
                        }
                    }
                }
                false
            }
            Change::Reviewed(generation, result) => {
                if generation == history.review_generation
                    && let Some(open) = history.open.as_mut()
                {
                    match result {
                        Ok(review) => {
                            open.review = Some(Review {
                                batch_id: review.batch.batch_id,
                                revision: review.review_revision,
                            })
                        }
                        Err(failure) => {
                            open.stale = failure.stale;
                            open.error = Some(failure.message);
                        }
                    }
                }
                false
            }
            Change::Undone {
                generation,
                recording,
                title,
                result,
            } => {
                history.undoing = false;
                match result {
                    Ok(count) => {
                        if history
                            .open
                            .as_ref()
                            .is_some_and(|open| open.recording == recording)
                        {
                            history.outdate();
                        }
                        self.source_label.saved = None;
                        self.status = format!("Undid the label on {count} turns in {title}");
                        // Only the recording on screen is read again.
                        if self.requested_recording.as_ref() == Some(&recording) {
                            self.reload_labeled_recording(recording, cx);
                        }
                    }
                    Err(failure) => {
                        let current = generation == history.review_generation;
                        match history.open.as_mut().filter(|_| current) {
                            Some(open) => {
                                open.review = None;
                                open.stale = failure.stale;
                                open.error = Some(failure.message);
                            }
                            None => {
                                self.last_error = Some(format!(
                                    "The label in {title} wasn’t undone: {}",
                                    failure.message
                                ));
                            }
                        }
                        self.status = "The source label wasn’t undone".into();
                    }
                }
                true
            }
        }
    }

    pub(super) fn source_label_history_panel(
        &self,
        detail: &reader::Document,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let open = self.source_label_history.open.as_ref().filter(|open| {
            open.recording == detail.recording.id
                && self.selected_track.as_ref() == Some(&open.track)
        })?;
        let mut panel = div()
            .debug_selector(|| "label-history".into())
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Saved source labels"),
            );
        if self.source_label_history.undoing {
            return Some(panel.child(caption("Undoing…")));
        }
        if let Some(error) = &open.error {
            panel = panel.child(inline_error("Nothing was changed.", error.clone()));
        }
        if open.stale {
            panel = panel.child(div().flex().flex_wrap().child(gated(
                "label-history-reload",
                button("label-history-reload", "Reload recording").on_click(cx.listener(
                    |this, _, _, cx| {
                        let id = this.detail.as_ref().map(|d| d.recording.id.clone());
                        if let Some(id) = id {
                            this.reload_labeled_recording(id, cx);
                        }
                    },
                )),
                self.busy_blocker(),
            )));
        } else if !open.loading && open.batches.is_none() {
            panel = panel.child(div().flex().flex_wrap().child(gated(
                "label-history-refresh",
                button("label-history-refresh", "Refresh list").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.source_label_history.outdate();
                        this.refresh_source_label_history(cx);
                        cx.notify();
                    },
                )),
                self.busy_blocker(),
            )));
        }
        if open.loading {
            return Some(panel.child(caption("Reading…")));
        }
        let Some(batches) = &open.batches else {
            return Some(panel);
        };
        if batches.is_empty() {
            panel = panel.child(supporting("No source labels are saved on this source."));
        }
        for (number, batch) in batches.iter().enumerate() {
            let selector = format!("label-batch-{number}");
            let mut card = div()
                .debug_selector(move || selector.clone())
                .flex()
                .flex_col()
                .gap_1()
                .py_2()
                .min_w_0()
                .border_t_1()
                .border_color(rgb(BORDER))
                .child(label(target_label(&batch.target)).whitespace_normal())
                .child(caption(format!(
                    "Saved {} · {} turns{}",
                    display::when(&batch.created_at),
                    batch.size,
                    span(batch)
                )));
            if matches!(batch.target, SourceLabelBatchTarget::Person { name: None }) {
                card = card.child(
                    caption("Undo still works: each turn goes back to its earlier label.")
                        .whitespace_normal(),
                );
            }
            let reason = protection(batch);
            if let Some(reason) = &reason {
                card = card.child(supporting(reason.clone()).whitespace_normal());
            }
            let reviewed = open
                .review
                .as_ref()
                .is_some_and(|review| review.batch_id == batch.batch_id);
            if reviewed {
                card = card.child(self.source_label_undo_confirmation(open, batch, cx));
            } else if batch.count(BatchTurnState::Undone) < batch.size {
                let id = batch.batch_id.clone();
                let selector = format!("label-undo-review-{number}");
                let blocker = reason
                    .is_some()
                    .then_some(Blocker::BatchNotWhole)
                    .or_else(|| self.busy_blocker());
                card = card.child(div().flex().flex_wrap().child(gated(
                    selector.clone(),
                    button(selector, "Review undo…").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.review_source_label_undo(id.clone(), cx);
                            cx.notify();
                        },
                    )),
                    blocker,
                )));
            }
            if let SourceLabelBatchTarget::Person { name: Some(name) } = &batch.target {
                let showing = self.voice_samples.is_open_for(&batch.batch_id);
                let (id, track, name) = (batch.batch_id.clone(), open.track.clone(), name.clone());
                let selector = format!("label-voice-{number}");
                card = card.child(
                    div().flex().flex_wrap().child(gated(
                        selector.clone(),
                        button(
                            selector,
                            if showing {
                                "Close voice samples"
                            } else {
                                "Review voice samples"
                            },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_voice_samples(track.clone(), id.clone(), name.clone(), cx);
                            cx.notify();
                        })),
                        (!showing).then(|| self.busy_blocker()).flatten(),
                    )),
                );
                if showing {
                    card = card.children(self.voice_sample_panel(detail, cx));
                }
            }
            panel = panel.child(card);
        }
        Some(panel)
    }

    fn source_label_undo_confirmation(
        &self,
        open: &Open,
        batch: &SourceLabelBatchSummary,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = batch.turns.len();
        let page = open.page.min(count.saturating_sub(1) / PAGE);
        let mut view = div()
            .debug_selector(|| "label-undo-confirmation".into())
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(rgb(ACCENT))
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            .child(label(format!("Undo this label on {count} turns?")))
            .child(
                caption(
                    "Each turn goes back to the label it had before this one. Voice examples don’t change.",
                )
                .whitespace_normal(),
            );
        for turn in batch.turns.iter().skip(page * PAGE).take(PAGE) {
            view = view.child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(caption(turn_time(turn)))
                    .child(supporting(turn.text.clone()).whitespace_normal()),
            );
        }
        if count > PAGE {
            let step = |id: &'static str, text, to: usize, blocker, cx: &mut Context<Self>| {
                gated(
                    id,
                    button(id, text).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(open) = this.source_label_history.open.as_mut() {
                            open.page = to;
                        }
                        cx.notify();
                    })),
                    blocker,
                )
            };
            view = view.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(step(
                        "label-undo-previous",
                        "Previous",
                        page.saturating_sub(1),
                        (page == 0).then_some(Blocker::FirstPage),
                        cx,
                    ))
                    .child(caption(format!(
                        "{}–{} of {count}",
                        page * PAGE + 1,
                        ((page + 1) * PAGE).min(count)
                    )))
                    .child(step(
                        "label-undo-next",
                        "Next",
                        page + 1,
                        ((page + 1) * PAGE >= count).then_some(Blocker::LastPage),
                        cx,
                    )),
            );
        }
        view.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(gated(
                    "label-undo-confirm",
                    primary("label-undo-confirm", format!("Undo {count} labels"))
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_source_label_undo(cx))),
                    self.busy_blocker(),
                ))
                .child(div().debug_selector(|| "label-undo-cancel".into()).child(
                    button("label-undo-cancel", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.source_label_history.dismiss_review();
                            cx.notify();
                        },
                    )),
                )),
        )
    }
}
