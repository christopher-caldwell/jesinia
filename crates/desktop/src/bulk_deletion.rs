//! Reviews and, on one explicit confirmation, deletes exactly the selected
//! recordings. The reviewed set is fixed when asked for, and until it is
//! confirmed anything that changes the selection or search closes it.
use super::*;
use crate::library::LibraryFilter;
use jesinia_application::storage::content::{
    inventory::ContentInventoryScope, removal::OwnedAudioScopeInspection, removal_review::*,
};
use jesinia_infrastructure::storage::{LocalExactOwnedFileInspection, LocalStorageInspection};
use std::{path::Path, sync::Arc};

type Service = BulkDeletionReviewService<SqliteStore>;
type Reviewed = Result<(Arc<Service>, BulkDeletionReview), String>;

pub(super) struct View {
    store: Arc<SqliteStore>,
    scope: LocalStorageInspection,
    open: Option<Open>,
    /// A review is still finishing, even if its page was closed.
    running: bool,
    generation: u64,
    close_focus: FocusHandle,
}

struct Open {
    /// As listed when the review was asked for, in list order.
    selected: Vec<Recording>,
    /// Stops the review, or the deletions not yet started.
    cancel: Arc<BulkDeletionCancellation>,
    phase: Phase,
}

enum Phase {
    Reviewing,
    Reviewed(Reviewed),
    /// Confirmed. The filter and search it was confirmed under.
    Deleting(LibraryFilter, String),
    Deleted(Result<BulkDeletionReport, String>),
}

pub(super) enum Change {
    Reviewed {
        generation: u64,
        result: Reviewed,
    },
    Deleted(Result<BulkDeletionReport, String>),
    /// Unused receipts were cancelled. Nothing is said about it.
    Retired,
}

impl View {
    pub(super) fn new(store: Arc<SqliteStore>, root: &Path, database: &Path, cx: &App) -> Self {
        Self {
            store,
            scope: LocalStorageInspection {
                root: root.into(),
                database: database.into(),
            },
            open: None,
            running: false,
            generation: 0,
            close_focus: cx.focus_handle(),
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn deleting(&self) -> bool {
        matches!(
            self.open,
            Some(Open {
                phase: Phase::Deleting(..),
                ..
            })
        )
    }
}

async fn review(
    store: Arc<SqliteStore>,
    scope: LocalStorageInspection,
    selected: Vec<Recording>,
    cancel: Arc<BulkDeletionCancellation>,
) -> Reviewed {
    let library = scope
        .owned_audio_scope()
        .await
        .map_err(|_| "The selected library is unavailable.".to_string())?;
    let inspection = Arc::new(LocalExactOwnedFileInspection {
        root: library.canonical_root.as_str().into(),
        database: library.canonical_database.as_str().into(),
    });
    let planner = ContentRemovalReviewPlanner::new(store.clone(), inspection.clone());
    let removal = ContentRemovalReviewService::new(store.clone(), planner, inspection);
    let service = Arc::new(Service::new(store, removal));
    let requests = selected
        .into_iter()
        .map(|selected| BulkDeletionRequest {
            selected,
            review_id: uuid::Uuid::new_v4(),
            operation_id: uuid::Uuid::new_v4(),
        })
        .collect();
    let at = chrono::Utc::now().timestamp_millis();
    let review = service
        .review(requests, library, at, &cancel)
        .await
        .map_err(|error| error.to_string())?;
    Ok((service, review))
}

impl Workbench {
    pub(super) fn bulk_review_blocker(&self, cx: &App) -> Option<Blocker> {
        self.deletion_entry_blocker()
            .or(self
                .bulk_deletion
                .running
                .then_some(Blocker::DeletionReviewFinishing))
            .or((!self.search_settled(cx)).then_some(Blocker::SearchPending))
    }

    /// Whether the listed rows are those of the search as typed. False while a
    /// search is waiting, running or failed.
    fn search_settled(&self, cx: &App) -> bool {
        self.search.read(cx).value().as_ref() == self.listed_query
    }

    /// The entry point, for the narrow list or the wide summary.
    pub(super) fn review_deletion_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        gated(
            id,
            quiet(id, "Review deletion…")
                .text_color(rgb(WARNING))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_bulk_deletion(window, cx);
                })),
            self.bulk_review_blocker(cx),
        )
    }

    fn open_bulk_deletion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected: Vec<Recording> = self.selected_recordings().into_iter().cloned().collect();
        if selected.is_empty()
            || self.bulk_deletion.is_open()
            || self.bulk_review_blocker(cx).is_some()
        {
            return;
        }
        self.recording_menu = None;
        let view = &mut self.bulk_deletion;
        view.generation += 1;
        view.running = true;
        let cancel = Arc::new(BulkDeletionCancellation::default());
        view.open = Some(Open {
            selected: selected.clone(),
            cancel: cancel.clone(),
            phase: Phase::Reviewing,
        });
        view.close_focus.focus(window, cx);
        let generation = view.generation;
        let work = review(view.store.clone(), view.scope.clone(), selected, cancel);
        self.task(
            "Reviewing deletion",
            async move {
                Ok(Update::BulkDeletion(Box::new(Change::Reviewed {
                    generation,
                    result: work.await,
                })))
            },
            cx,
        );
        cx.notify();
    }

    /// Closes the page, or while deleting only stops what hasn't started.
    pub(super) fn close_bulk_deletion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.bulk_deletion.is_open() || self.area != Area::Library {
            return false;
        }
        if self.bulk_deletion.deleting() {
            self.stop_bulk_deletion(cx);
        } else {
            self.discard_bulk_deletion(cx);
            self.transcript_review.current_focus.focus(window, cx);
            cx.notify();
        }
        true
    }

    pub(super) fn stop_bulk_deletion(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = &self.bulk_deletion.open
            && self.bulk_deletion.deleting()
        {
            open.cancel.cancel();
            cx.notify();
        }
    }

    /// Closes the page, stops its review and retires the receipts it saved.
    fn discard_bulk_deletion(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.bulk_deletion.open.take() else {
            return;
        };
        self.bulk_deletion.generation += 1;
        open.cancel.cancel();
        if let Phase::Reviewed(outcome) = open.phase {
            self.retire_bulk_review(outcome, cx);
        }
    }

    fn retire_bulk_review(&mut self, outcome: Reviewed, cx: &mut Context<Self>) {
        let Ok((service, review)) = outcome else {
            return;
        };
        self.quiet_task(
            async move {
                let at = chrono::Utc::now().timestamp_millis();
                // A receipt that can't be cancelled is unconfirmed and inert.
                service.cancel(&review, at).await;
                Ok(Update::BulkDeletion(Box::new(Change::Retired)))
            },
            cx,
        );
    }

    /// Before confirmation a review only stands for exactly what is selected,
    /// listed and searched for now. After it, moving away from that stops the
    /// deletions not yet started; rows leaving as they are deleted do not.
    pub(super) fn sync_bulk_deletion(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.bulk_deletion.open else {
            return;
        };
        let here = self.area == Area::Library && !self.recording_audio.is_open();
        match &open.phase {
            Phase::Deleting(filter, search) => {
                if !here
                    || self.library_filter != *filter
                    || self.search.read(cx).value().as_ref() != search
                {
                    open.cancel.cancel();
                }
            }
            Phase::Deleted(_) => {}
            Phase::Reviewing | Phase::Reviewed(_) => {
                if here
                    && self.search_settled(cx)
                    && self
                        .selected_recordings()
                        .into_iter()
                        .eq(open.selected.iter())
                {
                    return;
                }
                self.discard_bulk_deletion(cx);
                self.status = "The selection changed, so the deletion review closed".into();
                cx.notify();
            }
        }
    }

    /// The one confirmation. It takes the review, so it dispatches once.
    fn confirm_bulk_deletion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_bulk_deletion(cx);
        if self.deletion_entry_blocker().is_some() {
            return;
        }
        let deleting = Phase::Deleting(
            self.library_filter,
            self.search.read(cx).value().to_string(),
        );
        let Some(open) = self.bulk_deletion.open.as_mut() else {
            return;
        };
        if !matches!(&open.phase, Phase::Reviewed(Ok((_, review))) if review.fully_reviewed()) {
            return;
        }
        let Phase::Reviewed(Ok((service, review))) = std::mem::replace(&mut open.phase, deleting)
        else {
            return;
        };
        // What the page shows, under the IDs that were reviewed.
        let confirmation = BulkDeletionConfirmation {
            confirmed: true,
            library: review.library().clone(),
            shown: open
                .selected
                .iter()
                .zip(review.items())
                .map(|(shown, item)| BulkDeletionRequest {
                    selected: shown.clone(),
                    ..item.request().clone()
                })
                .collect(),
        };
        let cancel = open.cancel.clone();
        self.bulk_deletion.close_focus.focus(window, cx);
        let work = async move {
            let at = chrono::Utc::now().timestamp_millis();
            service.execute(review, confirmation, at, &cancel).await
        };
        self.task(
            "Deleting recordings",
            async move {
                let result = match tokio::spawn(work).await {
                    Ok(result) => result.map_err(|refusal| refusal_text(&refusal)),
                    Err(_) => Err("Deletion stopped unexpectedly. Some recordings may be deleted or unfinished. Check each one.".into()),
                };
                Ok(Update::BulkDeletion(Box::new(Change::Deleted(result))))
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn apply_bulk_deletion(&mut self, change: Change, cx: &mut Context<Self>) {
        match change {
            Change::Retired => {}
            Change::Reviewed { generation, result } => {
                self.bulk_deletion.running = false;
                match self.bulk_deletion.open.as_mut() {
                    Some(open) if generation == self.bulk_deletion.generation => {
                        open.phase = Phase::Reviewed(result);
                        self.status = "Deletion review ready".into();
                        self.sync_bulk_deletion(cx);
                    }
                    _ => self.retire_bulk_review(result, cx),
                }
            }
            Change::Deleted(result) => self.finish_bulk_deletion(result, cx),
        }
        cx.notify();
    }

    fn finish_bulk_deletion(
        &mut self,
        result: Result<BulkDeletionReport, String>,
        cx: &mut Context<Self>,
    ) {
        let mut ids = Vec::new();
        for item in result.iter().flat_map(|report| &report.items) {
            match item.outcome {
                BulkDeletionOutcome::Completed(_) => {
                    self.forget_deleted_recording(&item.recording_id, cx);
                }
                // Its files may be partly gone, so it isn't left open.
                BulkDeletionOutcome::NeedsRecovery { .. } => {
                    self.close_reader_of(&item.recording_id);
                    ids.push(item.recording_id.clone());
                }
                BulkDeletionOutcome::Failed(_) | BulkDeletionOutcome::Untouched => {}
            }
        }
        for id in ids {
            self.meeting_recording_changed(id, cx);
        }
        if let Some(open) = self.bulk_deletion.open.as_mut() {
            open.phase = Phase::Deleted(result);
        }
        self.reload(cx);
        self.finish_quit(cx);
    }

    pub(super) fn bulk_deletion_panel(&self, cx: &mut Context<Self>) -> Div {
        let Some(open) = &self.bulk_deletion.open else {
            return div();
        };
        let count = open.selected.len();
        let noun = plural(count);
        let reviewed = match &open.phase {
            Phase::Reviewed(Ok((_, review))) => Some(review),
            _ => None,
        };
        let report = match &open.phase {
            Phase::Deleted(Ok(report)) => Some(report),
            _ => None,
        };
        let stopping = open.cancel.is_cancelled();
        let status = match &open.phase {
            Phase::Reviewing => format!("Checking {count} {noun}…"),
            Phase::Reviewed(Err(error)) => format!("The review failed. {error}"),
            Phase::Reviewed(Ok((_, review))) => outcome_summary(review),
            Phase::Deleting(..) if stopping => {
                "Stopping. A deletion already started will finish.".into()
            }
            Phase::Deleting(..) => format!(
                "Deleting {count} {noun}, one at a time. Leaving this page or changing the list stops those not yet started."
            ),
            Phase::Deleted(Ok(report)) => report_summary(report),
            Phase::Deleted(Err(error)) => format!("Nothing further was deleted. {error}"),
        };
        let close = match &open.phase {
            Phase::Reviewing => "Cancel review",
            Phase::Deleting(..) => "Stop remaining",
            _ => "Close",
        };
        let close = quiet("close-bulk-deletion", close)
            .track_focus(&self.bulk_deletion.close_focus)
            .on_click(cx.listener(|this, _, window, cx| {
                this.close_bulk_deletion(window, cx);
            }));
        let actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(recording_audio::control("close-bulk-deletion", close));
        let mut list = div()
            .id("bulk-deletion-items")
            .debug_selector(|| "bulk-deletion-items".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3();
        for (index, recording) in open.selected.iter().enumerate() {
            let line = if let Some(report) = report {
                report
                    .items
                    .get(index)
                    .map(|result| self.outcome_line(recording, &result.outcome, cx))
            } else {
                reviewed
                    .and_then(|review| review.items().get(index))
                    .map(|item| review_line(recording, item.state()))
            };
            list = list.child(item(index, recording, line));
        }
        let confirm = reviewed
            .is_some_and(|review| review.fully_reviewed())
            .then(|| {
                let text = format!("Delete {count} {noun}");
                div().flex().flex_shrink_0().child(gated(
                    "confirm-bulk-deletion",
                    danger("confirm-bulk-deletion", text).on_click(
                        cx.listener(|this, _, window, cx| this.confirm_bulk_deletion(window, cx)),
                    ),
                    self.deletion_entry_blocker(),
                ))
            });
        let before = matches!(open.phase, Phase::Reviewing | Phase::Reviewed(_));
        div()
            .debug_selector(|| "bulk-deletion".into())
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(actions)
            .child(section_heading(if before {
                format!("Review deletion of {count} {noun}")
            } else {
                format!("Deletion of {count} {noun}")
            }))
            .when(before, |view| {
                view.child(body(
                    "Deleting permanently removes each recording listed here: its owned audio, Original, Current, Preview, saved edits, notes, title and local receipts. Shared profiles, unrelated recordings and external originals stay.",
                ))
            })
            .child(
                div()
                    .debug_selector({
                        let selector = report.map(|report| {
                            format!(
                                "bulk-result:{}",
                                report_summary(report)
                            )
                        });
                        move || selector.unwrap_or_else(|| "bulk-status".into())
                    })
                    .child(label(status).whitespace_normal()),
            )
            .child(list)
            .children(confirm)
    }

    fn outcome_line(
        &self,
        recording: &Recording,
        outcome: &BulkDeletionOutcome,
        cx: &mut Context<Self>,
    ) -> Div {
        let (kind, text) = match outcome {
            BulkDeletionOutcome::Completed(_) => ("completed", "Deleted.".into()),
            BulkDeletionOutcome::Failed(failure) => {
                ("failed", format!("Not deleted. {}", failure_text(failure)))
            }
            BulkDeletionOutcome::NeedsRecovery { .. } => (
                "recovery",
                "Unfinished. Some of its files may already be gone. Resume or cancel this deletion on its own."
                    .into(),
            ),
            BulkDeletionOutcome::Untouched => {
                ("untouched", "Not started. It was left as it is.".into())
            }
        };
        let selector = format!("bulk-{kind}:{}", recording.id);
        let mut line = div()
            .debug_selector(move || selector)
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .child(supporting(text));
        if kind == "recovery" {
            let id = recording.id.clone();
            let title = display::title(recording);
            line = line.child(recording_audio::control(
                "recover-bulk-deletion",
                button("recover-bulk-deletion", "Open this deletion…").on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.discard_bulk_deletion(cx);
                        this.open_recording_deletion(id.clone(), title.clone(), window, cx);
                    },
                )),
            ));
        }
        line
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        "recording"
    } else {
        "recordings"
    }
}

fn report_summary(report: &BulkDeletionReport) -> String {
    let deleted = report
        .items
        .iter()
        .filter(|item| matches!(item.outcome, BulkDeletionOutcome::Completed(_)))
        .count();
    let count = report.items.len();
    let mut text = format!("Deleted {deleted} of {count} {}.", plural(count));
    let problem = report.items.iter().any(|item| {
        matches!(
            item.outcome,
            BulkDeletionOutcome::Failed(_) | BulkDeletionOutcome::NeedsRecovery { .. }
        )
    });
    if report.cancelled {
        text += " The rest were stopped.";
    } else if problem || deleted < count {
        text += " Stopped at the first problem.";
    }
    text
}

fn failure_text(failure: &BulkDeletionFailure) -> String {
    match failure {
        BulkDeletionFailure::Approval(CarryRefusal::Recording(blocker)) => remedy(blocker),
        BulkDeletionFailure::Approval(CarryRefusal::Blocked(blockers))
        | BulkDeletionFailure::Blocked(blockers) => reasons(blockers),
        BulkDeletionFailure::Approval(_) => {
            "It, or something else in the library, changed after the review. Review again.".into()
        }
        BulkDeletionFailure::Deletion(_) => "The deletion was refused. Review again.".into(),
    }
}

fn refusal_text(refusal: &BulkExecutionRefusal) -> String {
    match refusal {
        BulkExecutionRefusal::Library(_) => "The library couldn’t be verified.".into(),
        // The named recording is only where a change was noticed.
        _ => {
            "The reviewed recordings or the library changed after the review. Review again.".into()
        }
    }
}

fn reasons(blockers: &[ContentRemovalReviewBlocker]) -> String {
    let mut reasons = Vec::new();
    for blocker in blockers {
        let reason = recording_audio::blocker_text(blocker);
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    }
    reasons.join(" ")
}

fn outcome_summary(review: &BulkDeletionReview) -> String {
    let receipts = review.items().iter().filter_map(|item| match item.state() {
        BulkDeletionState::Ready(receipt) => Some(&receipt.summary),
        BulkDeletionState::Blocked(_) => None,
    });
    let count = review.items().len();
    let (mut ready, mut files, mut bytes) = (0, 0, 0u64);
    for summary in receipts {
        ready += 1;
        files += summary.proposed_files;
        bytes = bytes.saturating_add(summary.proposed_logical_bytes);
    }
    let size = storage::size_label(bytes);
    if review.fully_reviewed() {
        format!("Ready: {count} of {count}. {files} owned files, {size}.")
    } else {
        format!(
            "Blocked: {} of {count}. This set can’t be deleted as it is. Clear what blocks it or change the selection, then review again.",
            count - ready
        )
    }
}

fn item(index: usize, recording: &Recording, line: Option<Div>) -> Div {
    let row = format!("bulk-item:{}", recording.id);
    div()
        .debug_selector(move || row)
        .flex_shrink_0()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_1()
        .child(label(format!("{}. {}", index + 1, display::title(recording))).whitespace_normal())
        .child(caption(display::deletion_target(
            &recording.created_at,
            recording.duration_ms,
        )))
        .child(line.unwrap_or_else(|| supporting("Whole recording")))
}

fn review_line(recording: &Recording, state: &BulkDeletionState) -> Div {
    match state {
        BulkDeletionState::Ready(receipt) => {
            let summary = &receipt.summary;
            let mut text = format!(
                "Ready · Whole recording · {} owned files, {} ({} audio, {})",
                summary.proposed_files,
                storage::size_label(summary.proposed_logical_bytes),
                summary.proposed_audio_files,
                storage::size_label(summary.proposed_audio_logical_bytes),
            );
            if summary.preserved_owned_files > 0 {
                text += &format!(
                    " · {} files kept, {}",
                    summary.preserved_owned_files,
                    storage::size_label(summary.preserved_logical_bytes)
                );
            }
            let selector = format!("bulk-ready:{}", recording.id);
            div()
                .debug_selector(move || selector)
                .child(supporting(text))
        }
        BulkDeletionState::Blocked(blocker) => {
            let selector = format!("bulk-blocked:{}", recording.id);
            div()
                .debug_selector(move || selector)
                .text_color(rgb(WARNING))
                .child(supporting(format!("Blocked. {}", remedy(blocker))))
        }
    }
}

/// Why one recording is blocked and what clears it.
fn remedy(blocker: &BulkDeletionBlocker) -> String {
    use BulkDeletionBlocker::*;
    match blocker {
        NotFound => "It’s no longer in the library. Select again.".into(),
        Changed => "It changed after you selected it. Review again.".into(),
        Unsupported => {
            "Jesinia can delete only recordings it can verify it owns. Leave it out of the selection.".into()
        }
        ActiveWork => {
            "It’s in use. Stop playback, wait for its processing to finish, then review again."
                .into()
        }
        UnfinishedDeletion { scope, .. } => match scope {
            ContentInventoryScope::WholeRecording => {
                "An earlier deletion is unfinished. Open this recording alone and choose Delete recording… to resume or cancel it."
            }
            ContentInventoryScope::TranscriptOnly => {
                "An earlier transcript deletion is unfinished. Open this recording alone and resume or cancel it."
            }
        }
        .into(),
        Review(blockers) => reasons(blockers),
        ReviewCancelled | ReviewReused | NotReviewed => "It wasn’t reviewed. Review again.".into(),
        Failed(_) => "It couldn’t be checked. Review again.".into(),
    }
}
