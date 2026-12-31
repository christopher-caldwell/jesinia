//! Reviews deleting exactly the selected recordings. The reviewed set is fixed
//! when asked for, and anything that changes the selection closes it. Nothing is
//! confirmed or deleted here.
use super::*;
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
    cancel: Arc<BulkDeletionCancellation>,
    outcome: Option<Reviewed>,
}

pub(super) struct Change {
    generation: u64,
    result: Option<Reviewed>,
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
    pub(super) fn bulk_review_blocker(&self) -> Option<Blocker> {
        self.deletion_entry_blocker().or(self
            .bulk_deletion
            .running
            .then_some(Blocker::DeletionReviewFinishing))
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
            self.bulk_review_blocker(),
        )
    }

    fn open_bulk_deletion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected: Vec<Recording> = self.selected_recordings().into_iter().cloned().collect();
        if selected.is_empty()
            || self.bulk_deletion.is_open()
            || self.bulk_review_blocker().is_some()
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
            outcome: None,
        });
        view.close_focus.focus(window, cx);
        let generation = view.generation;
        let work = review(view.store.clone(), view.scope.clone(), selected, cancel);
        self.task(
            "Reviewing deletion",
            async move {
                Ok(Update::BulkDeletion(Box::new(Change {
                    generation,
                    result: Some(work.await),
                })))
            },
            cx,
        );
        cx.notify();
    }

    pub(super) fn close_bulk_deletion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.bulk_deletion.is_open() {
            return false;
        }
        self.discard_bulk_deletion(cx);
        self.transcript_review.current_focus.focus(window, cx);
        cx.notify();
        true
    }

    /// Closes the page, stops its review and retires the receipts it saved.
    fn discard_bulk_deletion(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.bulk_deletion.open.take() else {
            return;
        };
        self.bulk_deletion.generation += 1;
        open.cancel.cancel();
        if let Some(outcome) = open.outcome {
            self.retire_bulk_review(outcome, cx);
        }
    }

    fn retire_bulk_review(&mut self, outcome: Reviewed, cx: &mut Context<Self>) {
        let Ok((service, review)) = outcome else {
            return;
        };
        let generation = self.bulk_deletion.generation;
        self.task(
            "Closing deletion review",
            async move {
                let at = chrono::Utc::now().timestamp_millis();
                // A receipt that can't be cancelled is unconfirmed and inert.
                service.cancel(&review, at).await;
                Ok(Update::BulkDeletion(Box::new(Change {
                    generation,
                    result: None,
                })))
            },
            cx,
        );
    }

    /// A review only stands for exactly what is selected and listed now.
    pub(super) fn sync_bulk_deletion(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.bulk_deletion.open else {
            return;
        };
        if self.area == Area::Library
            && !self.recording_audio.is_open()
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

    pub(super) fn apply_bulk_deletion(&mut self, change: Change, cx: &mut Context<Self>) {
        let Some(outcome) = change.result else {
            self.status = "Deletion review closed".into();
            cx.notify();
            return;
        };
        self.bulk_deletion.running = false;
        match self.bulk_deletion.open.as_mut() {
            Some(open) if change.generation == self.bulk_deletion.generation => {
                open.outcome = Some(outcome);
                self.status = "Deletion review ready".into();
                self.sync_bulk_deletion(cx);
            }
            _ => self.retire_bulk_review(outcome, cx),
        }
        cx.notify();
    }

    pub(super) fn bulk_deletion_panel(&self, cx: &mut Context<Self>) -> Div {
        let Some(open) = &self.bulk_deletion.open else {
            return div();
        };
        let count = open.selected.len();
        let noun = if count == 1 {
            "recording"
        } else {
            "recordings"
        };
        let reviewed = match &open.outcome {
            Some(Ok((_, review))) => Some(review),
            _ => None,
        };
        let status = match &open.outcome {
            None => format!("Checking {count} {noun}…"),
            Some(Err(error)) => format!("The review failed. {error}"),
            Some(Ok((_, review))) => outcome_summary(review),
        };
        let close = if open.outcome.is_none() {
            "Cancel review"
        } else {
            "Close"
        };
        let actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(recording_audio::control(
                "close-bulk-deletion",
                quiet("close-bulk-deletion", close)
                    .track_focus(&self.bulk_deletion.close_focus)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_bulk_deletion(window, cx);
                    })),
            ));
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
            let state = reviewed.and_then(|review| review.items().get(index));
            list = list.child(item(index, recording, state.map(BulkDeletionItem::state)));
        }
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
            .child(section_heading(format!(
                "Review deletion of {count} {noun}"
            )))
            .child(body(
                "Deleting would permanently remove each recording listed here: its owned audio, Original, Current, Preview, saved edits, notes, title and local receipts. Shared profiles, unrelated recordings and external originals stay.",
            ))
            .child(supporting("Nothing is deleted from this screen."))
            .child(label(status).whitespace_normal())
            .child(list)
    }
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

fn item(index: usize, recording: &Recording, state: Option<&BulkDeletionState>) -> Div {
    let row = format!("bulk-item:{}", recording.id);
    let mut view = div()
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
        )));
    match state {
        None => view = view.child(supporting("Whole recording · not checked yet")),
        Some(BulkDeletionState::Ready(receipt)) => {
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
            view = view.child(
                div()
                    .debug_selector(move || selector)
                    .child(supporting(text)),
            );
        }
        Some(BulkDeletionState::Blocked(blocker)) => {
            let selector = format!("bulk-blocked:{}", recording.id);
            view = view.child(
                div()
                    .debug_selector(move || selector)
                    .text_color(rgb(WARNING))
                    .child(supporting(format!("Blocked. {}", remedy(blocker)))),
            );
        }
    }
    view
}

/// Why one recording is blocked and what clears it.
fn remedy(blocker: &BulkDeletionBlocker) -> String {
    use BulkDeletionBlocker::*;
    match blocker {
        NotFound => "It’s no longer in the library. Select again.".into(),
        Changed => "It changed after you selected it. Review again.".into(),
        Unsupported => {
            "Only recordings made in Jesinia can be deleted. Leave it out of the selection.".into()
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
        Review(blockers) => {
            let mut reasons = Vec::new();
            for blocker in blockers {
                let reason = recording_audio::blocker_text(blocker);
                if !reasons.contains(&reason) {
                    reasons.push(reason);
                }
            }
            reasons.join(" ")
        }
        ReviewCancelled | ReviewReused | NotReviewed => "It wasn’t reviewed. Review again.".into(),
        Failed(_) => "It couldn’t be checked. Review again.".into(),
    }
}
