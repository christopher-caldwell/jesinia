use super::*;
use jesinia_application::{
    jobs::ProcessingOwnership,
    storage::content::{
        SetContentProtectionInput,
        audio_workflow::*,
        evidence::ContentWorkEvidence,
        inventory::{ContentInventoryScope, InventoryDependency},
        preview::ContentPreviewBlocker,
        removal::{OwnedAudioBlocker, OwnedAudioScope, OwnedAudioScopeInspection},
        removal_review::*,
    },
    transcripts::{CandidateDecision, TranscriptCandidateQueries, TranscriptDecisionQueries},
};
use jesinia_infrastructure::storage::{
    LocalAudioPayloadRelease, LocalAudioRemovalLocking, LocalContentActivity,
    LocalExactOwnedFileInspection, LocalStorageInspection,
};
use std::{
    path::Path,
    sync::atomic::{AtomicU8, Ordering},
    time::{Duration, Instant},
};

const RECORDING_DELETION_STOP_TIMEOUT: Duration = Duration::from_secs(60);
const DELETION_CANCELLABLE: u8 = 0;
const DELETION_CANCELLED: u8 = 1;
const DELETION_COMMITTING: u8 = 2;

pub(super) type Service = RecordingAudioWorkflow<SqliteStore>;

pub(super) fn service(store: &Arc<SqliteStore>, root: &Path, database: &Path) -> Arc<Service> {
    Arc::new(RecordingAudioWorkflow::new(
        store.clone(),
        Arc::new(LocalStorageInspection {
            root: root.into(),
            database: database.into(),
        }),
        Arc::new(LocalContentActivity {
            root: root.into(),
            database: database.into(),
        }),
        Arc::new(LocalAudioRemovalLocking::new(root.into(), database.into())),
        Arc::new(LocalAudioPayloadRelease),
    ))
}

pub(super) struct View {
    service: Arc<Service>,
    panel: Option<Panel>,
    transcript: TranscriptActions,
    generation: u64,
    close_focus: FocusHandle,
    deletion_stop_timeout: Duration,
    /// Test hook to hold execution after the atomic commit transition.
    #[cfg(test)]
    deletion_commit_gate: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    deletion_repaint_signals: u64,
}

struct Panel {
    recording: String,
    title: String,
    /// Start and duration, so equal titles can't be confused.
    target: Option<String>,
    /// Opened by Delete recording…, which goes straight to the review.
    review_deletion: bool,
    snapshot: Option<RecordingAudioStatus>,
    review: Option<RecordingAudioReview>,
    transcript_review: Option<(ContentRemovalIntentSelection, ContentRemovalManifestSummary)>,
    transcript_live: Option<LiveTranscriptDeletion>,
    /// The exact whole-recording review that the one red confirmation accepts.
    deletion_review: Option<Box<RecordingDeletionReview>>,
    /// Cancellable waiting and the atomic commit boundary for automatic deletion.
    deletion_control: Option<Arc<AtomicU8>>,
    deletion_scope: Option<ContentInventoryScope>,
    unsupported: bool,
    busy: bool,
    busy_note: Option<String>,
    message: Option<String>,
}

impl View {
    #[cfg(test)]
    pub(super) fn message(&self) -> Option<&str> {
        self.panel.as_ref()?.message.as_deref()
    }

    pub(super) fn new(
        service: Arc<Service>,
        store: Arc<SqliteStore>,
        root: &Path,
        database: &Path,
        processing: Arc<dyn ProcessingOwnership>,
        cx: &App,
    ) -> Self {
        Self {
            service,
            transcript: TranscriptActions {
                store,
                scope: LocalStorageInspection {
                    root: root.into(),
                    database: database.into(),
                },
                processing,
            },
            panel: None,
            generation: 0,
            close_focus: cx.focus_handle(),
            deletion_stop_timeout: RECORDING_DELETION_STOP_TIMEOUT,
            #[cfg(test)]
            deletion_commit_gate: None,
            #[cfg(test)]
            deletion_repaint_signals: 0,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    pub(super) fn deletion_in_progress(&self) -> bool {
        self.panel
            .as_ref()
            .and_then(|panel| panel.deletion_control.as_ref())
            .is_some()
    }

    pub(super) fn is_committing(&self) -> bool {
        self.panel
            .as_ref()
            .and_then(|panel| panel.deletion_control.as_ref())
            .is_some_and(|control| control.load(Ordering::SeqCst) == DELETION_COMMITTING)
    }

    /// Holds the panel in its working state without running anything.
    #[cfg(test)]
    pub(super) fn set_busy(&mut self, busy: bool) {
        if let Some(panel) = self.panel.as_mut() {
            panel.busy = busy;
        }
    }

    #[cfg(test)]
    pub(super) fn set_deletion_stop_timeout(&mut self, timeout: Duration) {
        self.deletion_stop_timeout = timeout;
    }

    #[cfg(test)]
    pub(super) fn set_deletion_commit_gate(&mut self, gate: Arc<tokio::sync::Semaphore>) {
        self.deletion_commit_gate = Some(gate);
    }

    #[cfg(test)]
    pub(super) fn note_deletion_repaint(&mut self) {
        self.deletion_repaint_signals += 1;
    }

    #[cfg(test)]
    pub(super) fn deletion_repaint_signals(&self) -> u64 {
        self.deletion_repaint_signals
    }

    #[cfg(test)]
    pub(super) fn open_for(&self) -> Option<&str> {
        self.panel.as_ref().map(|panel| panel.recording.as_str())
    }

    pub(super) fn close(&mut self) -> bool {
        if let Some(panel) = self.panel.as_ref()
            && let Some(control) = &panel.deletion_control
            && let Err(actual) = control.compare_exchange(
                DELETION_CANCELLABLE,
                DELETION_CANCELLED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            && actual == DELETION_COMMITTING
        {
            return false;
        }
        self.generation += 1;
        self.panel.take().is_some()
    }
}

#[derive(Clone)]
struct TranscriptActions {
    store: Arc<SqliteStore>,
    scope: LocalStorageInspection,
    processing: Arc<dyn ProcessingOwnership>,
}

#[derive(Clone, Copy)]
enum TranscriptRequest {
    Status,
    Review,
    Confirm,
    Cancel,
}

struct TranscriptActionState {
    review: Option<ContentRemovalIntentSelection>,
    live: Option<(uuid::Uuid, uuid::Uuid, i64)>,
    deletion_review: Option<Box<RecordingDeletionReview>>,
    control: Arc<AtomicU8>,
    stop_timeout: Duration,
    commit_signal: Option<tokio::sync::oneshot::Sender<()>>,
    #[cfg(test)]
    commit_gate: Option<Arc<tokio::sync::Semaphore>>,
}

enum Request {
    Read,
    Review,
    Protect { keep: bool, revision: u64 },
    Cancel(AudioReviewSelection),
    Confirm(AudioReviewSelection),
    Resume(AudioReviewSelection),
    Restore(AudioReviewSelection),
    DeleteContent(TranscriptRequest, ContentInventoryScope),
}

enum ResultData {
    Status(RecordingAudioStatus),
    Review(RecordingAudioReview),
    Operation(RecordingAudioOperation),
    TranscriptStatus(Option<LiveTranscriptDeletion>, Option<String>),
    TranscriptReview(ContentRemovalIntentSelection, ContentRemovalManifestSummary),
    RecordingDeletionReviewed(Box<RecordingDeletionReview>),
    RecordingDeletionMessage {
        message: String,
        live: Option<LiveTranscriptDeletion>,
    },
    RecordingDeletionCancelled,
    TranscriptMessage(String),
    RecordingCancelled,
    /// Confirmation would refuse, so no review is offered.
    TranscriptUnsupported,
    ContentDeleted(ContentInventoryScope),
}

pub(super) struct Change {
    generation: u64,
    recording: String,
    refresh_reader: bool,
    result: Result<ResultData, String>,
}

impl Workbench {
    pub(super) fn open_recording_audio(
        &mut self,
        recording: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_recording_audio(recording, title, window, cx);
        self.request_recording_audio(Request::Read, cx);
    }

    /// The reviewed whole-recording deletion, without the management panel
    /// first. Nothing is removed until its confirmation is chosen.
    pub(super) fn open_recording_deletion(
        &mut self,
        recording: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.deletion_entry_blocker().is_some() {
            return;
        }
        self.show_recording_audio(recording, title, window, cx);
        // An unfinished deletion is offered for resuming instead of a new review.
        self.request_recording_audio(
            Request::DeleteContent(
                TranscriptRequest::Status,
                ContentInventoryScope::WholeRecording,
            ),
            cx,
        );
    }

    pub(super) fn deletion_entry_blocker(&self) -> Option<Blocker> {
        if self.update_installing {
            Some(Blocker::InstallingUpdate)
        } else if self.quit.in_progress() {
            Some(Blocker::Quitting)
        } else {
            None
        }
    }

    fn show_recording_audio(
        &mut self,
        recording: String,
        title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.recording_audio.is_committing() {
            return;
        }
        self.recording_menu = None;
        let was_open = self.recording_audio.is_open();
        let closed = self.recording_audio.close();
        if was_open && !closed {
            return;
        }
        let target = self
            .records
            .iter()
            .chain(self.detail.as_ref().map(|detail| &detail.recording))
            .find(|known| known.id == recording)
            .map(|known| {
                let target = display::deletion_target(&known.created_at, known.duration_ms);
                // A duplicate import can share even the exact timestamp and duration.
                let duplicate = self.records.iter().any(|other| {
                    other.id != known.id
                        && other.created_at == known.created_at
                        && other.duration_ms == known.duration_ms
                        && display::title(other) == display::title(known)
                });
                if duplicate
                    && let Some(row) = self.records.iter().position(|row| row.id == recording)
                {
                    format!("{target} · Row {} in the current list", row + 1)
                } else {
                    target
                }
            });
        self.recording_audio.panel = Some(Panel {
            recording,
            title,
            target,
            review_deletion: false,
            snapshot: None,
            review: None,
            transcript_review: None,
            transcript_live: None,
            deletion_review: None,
            deletion_control: None,
            deletion_scope: None,
            unsupported: false,
            busy: false,
            busy_note: None,
            message: None,
        });
        self.recording_audio.close_focus.focus(window, cx);
    }

    pub(super) fn close_recording_audio(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.recording_audio.close() {
            return self.recording_audio.is_committing();
        }
        if self.area == Area::Dictation {
            self.dictation_search.focus_handle(cx).focus(window, cx);
        } else {
            self.transcript_review.current_focus.focus(window, cx);
        }
        cx.notify();
        true
    }

    fn cancel_recording_deletion(&mut self, cx: &mut Context<Self>) {
        if let Some(panel) = self.recording_audio.panel.as_ref()
            && let Some(control) = &panel.deletion_control
        {
            let _ = control.compare_exchange(
                DELETION_CANCELLABLE,
                DELETION_CANCELLED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
        cx.notify();
    }

    fn request_recording_audio(&mut self, request: Request, cx: &mut Context<Self>) {
        let Some(panel) = self
            .recording_audio
            .panel
            .as_mut()
            .filter(|panel| !panel.busy)
        else {
            return;
        };
        panel.busy = true;
        panel.busy_note = None;
        panel.deletion_control = None;
        panel.message = None;
        let mut confirm_review = None;
        let mut deletion_control = None;
        let mut commit_signal = None;
        let mut commit_repaint = None;
        let mut deletion_confirmed = false;
        if let Request::DeleteContent(action, scope) = request {
            if matches!(action, TranscriptRequest::Confirm) {
                deletion_confirmed = true;
            }
            if matches!(action, TranscriptRequest::Status)
                && scope == ContentInventoryScope::WholeRecording
            {
                panel.review_deletion = true;
            }
            if scope == ContentInventoryScope::WholeRecording
                && matches!(action, TranscriptRequest::Confirm)
            {
                let resumed = panel.deletion_review.is_none();
                if let Some(review) = panel.deletion_review.as_ref() {
                    panel.busy_note = Some(recording_deletion_waiting_note(review).into());
                } else {
                    panel.busy_note = Some("Resuming the reviewed deletion…".into());
                }
                let control = if resumed {
                    Arc::new(AtomicU8::new(DELETION_COMMITTING))
                } else {
                    let (signal, receiver) = tokio::sync::oneshot::channel();
                    commit_signal = Some(signal);
                    commit_repaint = Some(receiver);
                    Arc::new(AtomicU8::new(DELETION_CANCELLABLE))
                };
                panel.deletion_control = Some(control.clone());
                deletion_control = Some(control);
                confirm_review = panel.deletion_review.take();
            } else if scope == ContentInventoryScope::WholeRecording
                && matches!(
                    action,
                    TranscriptRequest::Status | TranscriptRequest::Review
                )
            {
                panel.busy_note = Some("Checking the recording and its related work…".into());
            }
            panel.unsupported = false;
            panel.deletion_scope = Some(scope);
        }
        let transcript_selection = panel
            .transcript_review
            .as_ref()
            .map(|(selection, _)| selection.clone());
        let transcript_live = panel
            .transcript_live
            .as_ref()
            .map(|live| (live.review_id, live.operation_id, live.review_revision));
        let transcript = self.recording_audio.transcript.clone();
        let recording = panel.recording.clone();
        let service = self.recording_audio.service.clone();
        let control =
            deletion_control.unwrap_or_else(|| Arc::new(AtomicU8::new(DELETION_CANCELLABLE)));
        let stop_timeout = self.recording_audio.deletion_stop_timeout;
        #[cfg(test)]
        let commit_gate = self.recording_audio.deletion_commit_gate.clone();
        let generation = self.recording_audio.generation;
        if deletion_confirmed {
            self.cancel_rematch_for_deleted(&recording);
        }
        let refresh_reader = matches!(
            request,
            Request::Confirm(_) | Request::Resume(_) | Request::Restore(_)
        );
        self.task(
            "Checking recording audio",
            async move {
                let at = chrono::Utc::now().timestamp_millis();
                if let Request::DeleteContent(request, scope) = request {
                    let result = transcript
                        .request(
                            &recording,
                            (request, scope),
                            TranscriptActionState {
                                review: transcript_selection,
                                live: transcript_live,
                                deletion_review: confirm_review,
                                control,
                                stop_timeout,
                                commit_signal,
                                #[cfg(test)]
                                commit_gate,
                            },
                            at,
                        )
                        .await;
                    let refresh_reader = matches!(
                        result,
                        Ok(ResultData::ContentDeleted(
                            ContentInventoryScope::TranscriptOnly
                        ))
                    );
                    return Ok(Update::RecordingAudio(Box::new(Change {
                        generation,
                        recording,
                        refresh_reader,
                        result,
                    })));
                }
                let result = match request {
                    Request::DeleteContent(..) => unreachable!(),
                    Request::Read => service.status(&recording).await.map(ResultData::Status),
                    Request::Review => service.review(&recording, at).await.map(ResultData::Review),
                    Request::Protect { keep, revision } => match service
                        .set_protection(SetContentProtectionInput {
                            recording_id: recording.clone(),
                            keep_indefinitely: keep,
                            expected_revision: revision,
                        })
                        .await
                    {
                        Ok(_) => service.status(&recording).await.map(ResultData::Status),
                        Err(error) => Err(error),
                    },
                    Request::Cancel(selection) => service
                        .cancel(selection, at)
                        .await
                        .map(ResultData::Operation),
                    Request::Confirm(selection) => service
                        .confirm(selection, at)
                        .await
                        .map(ResultData::Operation),
                    Request::Resume(selection) => service
                        .resume(selection, at)
                        .await
                        .map(ResultData::Operation),
                    Request::Restore(selection) => service
                        .restore(selection, at)
                        .await
                        .map(ResultData::Operation),
                };
                Ok(Update::RecordingAudio(Box::new(Change {
                    generation,
                    recording,
                    refresh_reader,
                    result: result.map_err(|error| audio_error(&error)),
                })))
            },
            cx,
        );
        if let Some(receiver) = commit_repaint {
            cx.spawn(async move |this, cx| {
                if receiver.await.is_ok() {
                    let _ = this.update(cx, |view, cx| {
                        if view.recording_audio.generation != generation {
                            return;
                        }
                        #[cfg(test)]
                        view.recording_audio.note_deletion_repaint();
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn clear_dictation_notice(&mut self, recording: &str, cx: &mut Context<Self>) {
        let cleared = if let Ok(mut state) = self.dictation_state.lock()
            && state["receipt"]["recording_id"].as_str() == Some(recording)
        {
            *state = serde_json::json!({"state":"waiting"});
            true
        } else {
            false
        };
        if cleared {
            self.refresh_dictation_overlay(cx);
        }
    }

    pub(super) fn clear_deleted_transcript(&mut self, id: &str, cx: &mut Context<Self>) {
        self.cancel_rematch_for_deleted(id);
        self.clear_dictation_notice(id, cx);
        if let Some(detail) = self
            .detail
            .as_ref()
            .filter(|detail| detail.recording.id == id)
        {
            let mut recording = detail.recording.clone();
            recording.generated_title = None;
            let cleared = RecordingDetail {
                recording,
                tracks: detail.tracks.clone(),
                segments: vec![],
                runs: vec![],
                corrections: vec![],
                attributions: vec![],
                word_attributions: vec![],
                unmapped_corrected_segments: vec![],
                transcript_revision: 0,
            };
            self.editing_segment = None;
            self.assistance.change_recording();
            self.transcript_review.change_recording();
            self.dismiss_transcript_overlay();
            self.receive_detail(reader::Document::new(cleared));
        }
        for receipt in self
            .dictations
            .iter_mut()
            .filter(|receipt| receipt.recording_id == id)
        {
            receipt.raw.clear();
            receipt.enhanced = None;
            receipt.failure = None;
            receipt.status = "transcript_deleted".into();
        }
    }

    pub(super) fn reload_dictation_history(&mut self, cx: &mut Context<Self>) {
        let history = self.dictation_history.clone();
        self.task(
            "Refreshing dictations",
            async move { Ok(Update::Dictations(history.list().await?)) },
            cx,
        );
    }

    pub(super) fn close_reader_of(&mut self, id: &str) {
        if self.requested_recording.as_deref() != Some(id) {
            return;
        }
        self.unbind_speaker_queue_recording(id);
        self.requested_recording = None;
        self.source_label.close();
        self.source_label_history.close();
        self.voice_samples.close();
        self.detail = None;
        self.editing_segment = None;
        self.editing_title = false;
        self.transcript_review.change_recording();
        self.assistance.change_recording();
        self.advance_navigation();
        self.library_list_only = true;
        self.refresh_reader_matches();
    }

    /// Drops a wholly deleted recording from what is shown.
    pub(super) fn forget_deleted_recording(&mut self, id: &str, cx: &mut Context<Self>) {
        self.cancel_rematch_for_deleted(id);
        self.clear_dictation_notice(id, cx);
        self.records.retain(|recording| recording.id != id);
        self.dictations.retain(|receipt| receipt.recording_id != id);
        self.close_reader_of(id);
        self.meeting_recording_changed(id.to_owned(), cx);
    }

    pub(super) fn apply_recording_audio(&mut self, change: Change, cx: &mut Context<Self>) {
        if matches!(
            change.result,
            Ok(ResultData::ContentDeleted(
                ContentInventoryScope::TranscriptOnly
            ))
        ) {
            self.clear_deleted_transcript(&change.recording, cx);
            self.reload_dictation_history(cx);
        }
        if matches!(
            change.result,
            Ok(ResultData::ContentDeleted(
                ContentInventoryScope::WholeRecording
            ))
        ) {
            self.forget_deleted_recording(&change.recording, cx);
            self.reload(cx);
            if change.generation == self.recording_audio.generation {
                if let Some(panel) = self.recording_audio.panel.as_mut() {
                    panel.deletion_control = None;
                }
                self.recording_audio.close();
                self.status = "Recording deleted".into();
            }
            cx.notify();
            return;
        }
        if change.refresh_reader {
            self.meeting_recording_changed(change.recording.clone(), cx);
        }
        if change.generation != self.recording_audio.generation {
            return;
        }
        let Some(panel) = self.recording_audio.panel.as_mut() else {
            return;
        };
        panel.busy = false;
        panel.busy_note = None;
        panel.deletion_control = None;
        match change.result {
            Ok(ResultData::Status(status)) => {
                panel.snapshot = Some(status);
                panel.review = None;
            }
            Ok(ResultData::Review(review)) => panel.review = Some(review),
            Ok(ResultData::Operation(operation)) => {
                panel.review = None;
                if let Some(status) = panel.snapshot.as_mut() {
                    status.operation = Some(operation);
                }
            }
            Ok(ResultData::TranscriptStatus(status, message)) => {
                // A failed confirmation needs a fresh review.
                if status.is_some() || message.is_some() {
                    panel.transcript_review = None;
                }
                panel.deletion_review = None;
                panel.transcript_live = status;
                panel.message = message;
            }
            Ok(ResultData::TranscriptReview(selection, summary)) => {
                panel.deletion_review = None;
                panel.transcript_review = Some((selection, summary));
            }
            Ok(ResultData::RecordingDeletionReviewed(review)) => {
                panel.deletion_review = Some(review);
                panel.transcript_review = None;
                panel.transcript_live = None;
                panel.message = None;
                panel.unsupported = false;
            }
            Ok(ResultData::RecordingDeletionMessage { message, live }) => {
                panel.deletion_review = None;
                panel.transcript_review = None;
                panel.transcript_live = live;
                panel.message = Some(message);
                panel.unsupported = false;
            }
            Ok(ResultData::RecordingDeletionCancelled) => {
                panel.deletion_review = None;
                panel.transcript_review = None;
                panel.transcript_live = None;
                panel.message = Some("Deletion cancelled. Nothing was deleted.".into());
                panel.unsupported = false;
            }
            Ok(ResultData::RecordingCancelled) => {
                self.recording_audio.close();
                cx.notify();
                return;
            }
            Ok(ResultData::TranscriptMessage(message)) => {
                panel.deletion_review = None;
                panel.transcript_review = None;
                panel.transcript_live = None;
                panel.message = Some(message);
            }
            Ok(ResultData::TranscriptUnsupported) => {
                panel.unsupported = true;
                panel.deletion_review = None;
                panel.transcript_review = None;
                panel.transcript_live = None;
                panel.message = Some(Blocker::NotVerifiedOwned.explanation());
            }
            Ok(ResultData::ContentDeleted(scope)) => {
                panel.deletion_review = None;
                panel.transcript_review = None;
                panel.transcript_live = None;
                panel.message = Some(
                    if scope == ContentInventoryScope::WholeRecording {
                        "Recording deleted."
                    } else {
                        "Transcript deleted. The recording and audio are still available."
                    }
                    .into(),
                );
            }
            Err(message) => {
                panel.review = None;
                panel.deletion_review = None;
                panel.message = Some(message);
            }
        }
        let review = std::mem::take(&mut panel.review_deletion)
            && panel.transcript_live.is_none()
            && panel.message.is_none();
        if review {
            self.request_recording_audio(
                Request::DeleteContent(
                    TranscriptRequest::Review,
                    ContentInventoryScope::WholeRecording,
                ),
                cx,
            );
        }
        cx.notify();
    }

    pub(super) fn recording_audio_panel(&self, cx: &mut Context<Self>) -> Div {
        let Some(panel) = &self.recording_audio.panel else {
            return div();
        };
        if let Some(scope) = panel.deletion_scope {
            return self.transcript_deletion_panel(panel, scope, cx);
        }
        let blocked = panel.busy.then_some(Blocker::RecordingAudioBusy);
        // Deleting waits for an open audio removal review to be settled.
        let deletion_blocked = blocked.or(match panel.review {
            Some(RecordingAudioReview::Reviewed(_)) => Some(Blocker::AudioReviewOpen),
            Some(RecordingAudioReview::Blocked { .. }) => Some(Blocker::AudioReviewBlocked),
            None => None,
        });
        let mut toolbar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(control(
                "close-recording-audio",
                quiet("close-recording-audio", "Close")
                    .track_focus(&self.recording_audio.close_focus)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_recording_audio(window, cx);
                    })),
            ));
        let mut details = div()
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            .child(section_heading("Recording audio"))
            .child(label(panel.title.clone()).whitespace_normal());
        if panel.busy {
            details = details.child(supporting("Checking the saved recording and local audio…"));
        }
        if let Some(message) = &panel.message {
            details = details.child(body(message.clone()));
        }
        if let Some(status) = &panel.snapshot {
            let protected = status.protection.keep_indefinitely;
            let operation = status.operation.as_ref();
            let live = operation.is_some_and(|operation| {
                matches!(
                    operation.phase,
                    RecordingAudioPhase::Staging
                        | RecordingAudioPhase::Restoring
                        | RecordingAudioPhase::Releasing
                )
            });
            let removed =
                operation.is_some_and(|operation| operation.phase == RecordingAudioPhase::Removed);
            let revision = status.protection.revision;
            details = details.child(supporting(if protected {
                "Protected indefinitely"
            } else {
                "Uses saved retention rules."
            }));
            if panel.review.is_none() && panel.message.is_none() && (!live || protected) {
                toolbar = toolbar.child(gated(
                    "protect-recording-audio",
                    quiet(
                        "protect-recording-audio",
                        if protected {
                            "Use saved rules"
                        } else {
                            "Keep indefinitely"
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.request_recording_audio(
                            Request::Protect {
                                keep: !protected,
                                revision,
                            },
                            cx,
                        );
                    })),
                    blocked,
                ));
            }
            if panel.review.is_none() && !live && !removed && !protected && panel.message.is_none()
            {
                toolbar = toolbar.child(gated(
                    "review-recording-audio",
                    button("review-recording-audio", "Review removal…").on_click(cx.listener(
                        |this, _, _, cx| this.request_recording_audio(Request::Review, cx),
                    )),
                    blocked,
                ));
            }
            if let Some(operation) = operation {
                details = details.child(body(phase_label(operation.phase)));
                if matches!(
                    operation.phase,
                    RecordingAudioPhase::Staging | RecordingAudioPhase::Restoring
                ) {
                    details = details.child(supporting(format!(
                        "{} of {} tracks have staging receipts.",
                        operation.staged_tracks,
                        operation.review.tracks.len()
                    )));
                }
                if matches!(
                    operation.phase,
                    RecordingAudioPhase::Releasing | RecordingAudioPhase::Removed
                ) {
                    details = details.child(supporting(format!("{} verified releases · {} files found absent after an interrupted release.", operation.verified_unlinks, operation.absent_after_intent)));
                }
                if let Some(stop) = operation.stop {
                    details = details.child(body(stop.to_string()));
                }
                if operation.can_restore {
                    let selection = operation.review.selection.clone();
                    toolbar = toolbar.child(gated(
                        "restore-recording-audio",
                        button("restore-recording-audio", "Restore audio").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.request_recording_audio(
                                    Request::Restore(selection.clone()),
                                    cx,
                                )
                            },
                        )),
                        blocked,
                    ));
                }
                if operation.can_resume {
                    let selection = operation.review.selection.clone();
                    toolbar = toolbar.child(gated(
                        "resume-recording-audio",
                        danger("resume-recording-audio", "Resume removal").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.request_recording_audio(Request::Resume(selection.clone()), cx)
                            },
                        )),
                        blocked,
                    ));
                }
            }
        }

        match panel.review.as_ref() {
            Some(RecordingAudioReview::Reviewed(review)) => {
                let confirm = review.selection.clone();
                let cancel = confirm.clone();
                let total = review
                    .tracks
                    .iter()
                    .map(|track| u128::from(track.logical_bytes))
                    .sum::<u128>();
                details = details.child(body(format!("Permanently remove {} owned audio files ({} bytes)? Playback will be unavailable. The transcript, notes, edits and recording details stay in the library.", review.tracks.len(), total)));
                for (index, track) in review.tracks.iter().enumerate() {
                    details = details.child(caption(format!(
                        "Track {} · {} bytes · {} bytes allocated",
                        index + 1,
                        track.logical_bytes,
                        track.allocated_bytes
                    )));
                }
                toolbar = toolbar
                    .child(gated(
                        "cancel-recording-audio-review",
                        quiet("cancel-recording-audio-review", "Cancel review").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.request_recording_audio(Request::Cancel(cancel.clone()), cx)
                            }),
                        ),
                        blocked,
                    ))
                    .child(gated(
                        "confirm-recording-audio",
                        danger("confirm-recording-audio", "Remove audio").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.request_recording_audio(Request::Confirm(confirm.clone()), cx)
                            },
                        )),
                        blocked,
                    ));
            }
            Some(RecordingAudioReview::Blocked {
                blockers,
                tracks,
                work,
                ..
            }) => {
                details = details.child(body("Audio removal is blocked. No files moved."));
                for reason in blockers {
                    details = details.child(supporting(blocker_label(reason, work)));
                }
                for (index, track) in tracks
                    .iter()
                    .enumerate()
                    .filter(|(_, track)| !track.blockers.is_empty())
                {
                    let reasons = track
                        .blockers
                        .iter()
                        .map(content_blocker_label)
                        .collect::<Vec<_>>()
                        .join(", ");
                    details = details.child(caption(format!("Track {} · {reasons}", index + 1)));
                }
            }
            None => {}
        }
        toolbar = toolbar.child(gated(
            "open-transcript-deletion",
            quiet("open-transcript-deletion", "Delete transcript…").on_click(cx.listener(
                |this, _, _, cx| {
                    this.request_recording_audio(
                        Request::DeleteContent(
                            TranscriptRequest::Status,
                            ContentInventoryScope::TranscriptOnly,
                        ),
                        cx,
                    )
                },
            )),
            deletion_blocked,
        ));
        toolbar = toolbar.child(gated(
            "open-recording-deletion",
            quiet("open-recording-deletion", "Delete recording…").on_click(cx.listener(
                |this, _, _, cx| {
                    this.request_recording_audio(
                        Request::DeleteContent(
                            TranscriptRequest::Status,
                            ContentInventoryScope::WholeRecording,
                        ),
                        cx,
                    );
                },
            )),
            deletion_blocked,
        ));
        toolbar = toolbar.child(gated(
            "refresh-recording-audio",
            quiet("refresh-recording-audio", "Refresh").on_click(
                cx.listener(|this, _, _, cx| this.request_recording_audio(Request::Read, cx)),
            ),
            blocked,
        ));
        div()
            .min_w_0()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .p_3()
            .gap_2()
            .child(toolbar)
            .child(
                div()
                    .id("recording-audio-details")
                    .min_h_0()
                    .flex_1()
                    .overflow_y_scroll()
                    .child(details),
            )
    }
}

/// Wraps a control that is never disabled.
pub(super) fn control(id: &'static str, button: Button) -> Div {
    div().debug_selector(move || id.into()).child(button)
}

fn phase_label(phase: RecordingAudioPhase) -> &'static str {
    match phase {
        RecordingAudioPhase::Reviewed => "Review ready.",
        RecordingAudioPhase::Cancelled => "Review cancelled. No audio moved.",
        RecordingAudioPhase::Staging => "Removal was interrupted before playback was cleared.",
        RecordingAudioPhase::Restoring => "Audio restoration was interrupted.",
        RecordingAudioPhase::Restored => "Audio restored. Review again to remove it.",
        RecordingAudioPhase::Releasing => "Playback is unavailable. Audio release is incomplete.",
        RecordingAudioPhase::Removed => {
            "Audio removed. The transcript and recording details are still available."
        }
    }
}

fn blocker_label(blocker: &OwnedAudioBlocker, work: &ContentWorkEvidence) -> &'static str {
    match blocker {
        OwnedAudioBlocker::RecordingProtected => "The recording is protected indefinitely.",
        OwnedAudioBlocker::UnverifiedWork => match work {
            ContentWorkEvidence::PendingPreview => {
                "Resolve the transcript Preview before removing audio."
            }
            ContentWorkEvidence::IncompleteCapture => "The capture is incomplete.",
            ContentWorkEvidence::ActiveWork | ContentWorkEvidence::RecoverableWork => {
                "Finish or resolve processing before removing audio."
            }
            ContentWorkEvidence::MissingDelivery
            | ContentWorkEvidence::AmbiguousDelivery
            | ContentWorkEvidence::FailedDelivery
            | ContentWorkEvidence::UnverifiedDelivery => {
                "Dictation delivery has no verified success receipt."
            }
            _ => "The library could not verify a complete Current transcript.",
        },
        OwnedAudioBlocker::TrackInventoryIncomplete => {
            "The full audio scope could not be verified."
        }
        OwnedAudioBlocker::Content { blocker } => content_blocker_label(blocker),
    }
}

fn content_blocker_label(blocker: &ContentPreviewBlocker) -> &'static str {
    use ContentPreviewBlocker::*;
    match blocker {
        ConfirmedEnrollment | UncertainEnrollment => {
            "Audio supports a saved voice example or enrollment could not be ruled out."
        }
        ActiveProcessing => "A processing job is active.",
        ActivePlayback => "Audio is playing. Stop playback and retry.",
        ActiveModels => "A local model is busy.",
        ActiveStorageOperation => "Another storage operation is active.",
        ExternalAudio => "An external original must be retained.",
        SharedAudio | MultipleHardLinks => "Another file name or recording shares this audio.",
        MissingAudio | NoSavedAudio => "Some audio is missing or unavailable.",
        AudioReferencesIncomplete | AudioLocatorUncertain => {
            "Ownership or all saved references could not be verified."
        }
        _ => "Some recording dependencies could not be cleared.",
    }
}

fn audio_error(error: &AudioWorkflowError) -> String {
    match error {
        AudioWorkflowError::ReviewMismatch | AudioWorkflowError::ScopeChanged
        | AudioWorkflowError::StateChanged | AudioWorkflowError::IntentRequired
        | AudioWorkflowError::Start(_) | AudioWorkflowError::Cancel(_) | AudioWorkflowError::SetProtection(_) =>
            "Couldn’t complete this request. Refresh the recording’s audio status before trying again.".into(),
        _ => "Couldn’t read or verify audio for this recording. Refresh to try again.".into(),
    }
}

impl TranscriptActions {
    async fn request(
        &self,
        recording: &str,
        (request, kind): (TranscriptRequest, ContentInventoryScope),
        state: TranscriptActionState,
        at_ms: i64,
    ) -> Result<ResultData, String> {
        let TranscriptActionState {
            review,
            live,
            deletion_review,
            control,
            stop_timeout,
            mut commit_signal,
            #[cfg(test)]
            commit_gate,
        } = state;
        let scope = self
            .scope
            .owned_audio_scope()
            .await
            .map_err(|_| "The selected library is unavailable.".to_string())?;
        let inspection = Arc::new(LocalExactOwnedFileInspection {
            root: scope.canonical_root.as_str().into(),
            database: scope.canonical_database.as_str().into(),
        });
        let planner = ContentRemovalReviewPlanner::new(self.store.clone(), inspection.clone());
        let service = ContentRemovalReviewService::new(
            self.store.clone(),
            planner.clone(),
            inspection.clone(),
        );
        match request {
            TranscriptRequest::Status => {
                let live = service
                    .live_content_deletion(recording, &scope, kind)
                    .await
                    .map_err(|error| error.to_string())?;
                // An unfinished deletion stays resumable.
                if live.is_none()
                    && service
                        .cannot_delete(recording)
                        .await
                        .map_err(|error| error.to_string())?
                {
                    return Ok(ResultData::TranscriptUnsupported);
                }
                Ok(ResultData::TranscriptStatus(live, None))
            }
            TranscriptRequest::Review if kind == ContentInventoryScope::WholeRecording => {
                let deletion = RecordingDeletionService::new(
                    ContentRemovalReviewService::new(self.store.clone(), planner, inspection),
                    self.processing.clone(),
                );
                match deletion
                    .review(ReviewRecordingDeletionInput {
                        recording_id: recording.into(),
                        library: scope,
                        at_ms,
                    })
                    .await
                {
                    Ok(RecordingDeletionReviewOutcome::Ready(review)) => {
                        Ok(ResultData::RecordingDeletionReviewed(review))
                    }
                    Ok(RecordingDeletionReviewOutcome::Blocked { report }) => {
                        Ok(ResultData::RecordingDeletionMessage {
                            message: transcript_blockers(&report),
                            live: None,
                        })
                    }
                    Err(RecordingDeletionError::Unsupported) => {
                        Ok(ResultData::TranscriptUnsupported)
                    }
                    Err(error) => Ok(ResultData::RecordingDeletionMessage {
                        message: recording_deletion_review_error(&error),
                        live: None,
                    }),
                }
            }
            TranscriptRequest::Review => {
                let selection = content_deletion_selection(
                    recording.into(),
                    scope,
                    uuid::Uuid::new_v4(),
                    uuid::Uuid::new_v4(),
                    0,
                    kind,
                );
                match service
                    .save(SaveContentRemovalReviewInput {
                        selection: selection.review.clone(),
                        markers: ReviewMarkerProvision::ProvisionStorageMarker,
                        at_ms,
                    })
                    .await
                    .map_err(|error| error.to_string())?
                {
                    SaveContentRemovalReviewOutcome::Saved(receipt) => {
                        Ok(ResultData::TranscriptReview(selection, receipt.summary))
                    }
                    SaveContentRemovalReviewOutcome::Blocked(report) => {
                        Ok(ResultData::TranscriptMessage(transcript_blockers(&report)))
                    }
                }
            }
            TranscriptRequest::Confirm
                if kind == ContentInventoryScope::WholeRecording && deletion_review.is_some() =>
            {
                let Some(reviewed) = deletion_review else {
                    return Err("Review this deletion before confirming.".into());
                };
                let preview_candidate = reviewed.planned_preview_id().map(str::to_owned);
                let deletion = RecordingDeletionService::new(
                    ContentRemovalReviewService::new(self.store.clone(), planner, inspection),
                    self.processing.clone(),
                );
                let started = Instant::now();
                let mut delay = Duration::from_millis(100);
                loop {
                    if control.load(Ordering::SeqCst) != DELETION_CANCELLABLE {
                        return Ok(ResultData::RecordingDeletionCancelled);
                    }
                    let at = chrono::Utc::now().timestamp_millis();
                    match deletion.prepare(&reviewed, at).await {
                        Ok(RecordingDeletionPrepareOutcome::Waiting(_)) => {
                            if control.load(Ordering::SeqCst) != DELETION_CANCELLABLE {
                                return Ok(ResultData::RecordingDeletionCancelled);
                            }
                            if started.elapsed() >= stop_timeout {
                                let result = self
                                    .recording_deletion_recovery(
                                        recording,
                                        &scope,
                                        &service,
                                        preview_candidate.as_deref(),
                                        "Related work didn’t stop in time. Nothing was deleted. Check again after it finishes.",
                                        "Related work didn’t stop in time. Nothing else was deleted. Check again after it finishes.",
                                    )
                                    .await;
                                if control.load(Ordering::SeqCst) != DELETION_CANCELLABLE {
                                    return Ok(ResultData::RecordingDeletionCancelled);
                                }
                                return Ok(result);
                            }
                            let remaining = stop_timeout.saturating_sub(started.elapsed());
                            let sleep_until = Instant::now() + delay.min(remaining);
                            loop {
                                if control.load(Ordering::SeqCst) != DELETION_CANCELLABLE {
                                    return Ok(ResultData::RecordingDeletionCancelled);
                                }
                                let now = Instant::now();
                                if now >= sleep_until {
                                    break;
                                }
                                let step = (sleep_until - now).min(Duration::from_millis(100));
                                tokio::time::sleep(step).await;
                            }
                            delay = (delay * 2).min(Duration::from_millis(1000));
                        }
                        Ok(RecordingDeletionPrepareOutcome::Ready) => {
                            if control
                                .compare_exchange(
                                    DELETION_CANCELLABLE,
                                    DELETION_COMMITTING,
                                    Ordering::SeqCst,
                                    Ordering::SeqCst,
                                )
                                .is_err()
                            {
                                return Ok(ResultData::RecordingDeletionCancelled);
                            }
                            if let Some(signal) = commit_signal.take() {
                                let _ = signal.send(());
                            }
                            #[cfg(test)]
                            if let Some(gate) = &commit_gate {
                                tokio::time::timeout(Duration::from_secs(10), gate.acquire())
                                    .await
                                    .expect("test did not release deletion commit")
                                    .unwrap()
                                    .forget();
                            }
                            let mut commit_delay = Duration::from_millis(100);
                            loop {
                                let at = chrono::Utc::now().timestamp_millis();
                                match deletion.execute_confirmed(&reviewed, at).await {
                                    Ok(RecordingDeletionOutcome::Deleted(_)) => {
                                        return Ok(ResultData::ContentDeleted(kind));
                                    }
                                    Ok(RecordingDeletionOutcome::Stopping(_)) => {
                                        if started.elapsed() >= stop_timeout {
                                            return Ok(self
                                                .recording_deletion_recovery(
                                                    recording,
                                                    &scope,
                                                    &service,
                                                    preview_candidate.as_deref(),
                                                    "Deletion didn’t finish. Check again before retrying.",
                                                    "Deletion didn’t finish. Check again before retrying.",
                                                )
                                                .await);
                                        }
                                        let remaining =
                                            stop_timeout.saturating_sub(started.elapsed());
                                        tokio::time::sleep(commit_delay.min(remaining)).await;
                                        commit_delay =
                                            (commit_delay * 2).min(Duration::from_millis(1000));
                                    }
                                    Ok(RecordingDeletionOutcome::Blocked { report }) => {
                                        return Ok(self
                                            .recording_deletion_blocked(
                                                recording,
                                                &scope,
                                                &service,
                                                report,
                                                preview_candidate.as_deref(),
                                            )
                                            .await);
                                    }
                                    Err(error) => {
                                        return Ok(self
                                            .recording_deletion_failed(
                                                recording,
                                                &scope,
                                                &service,
                                                preview_candidate.as_deref(),
                                                error,
                                            )
                                            .await);
                                    }
                                }
                            }
                        }
                        Ok(RecordingDeletionPrepareOutcome::Blocked { report }) => {
                            if control.load(Ordering::SeqCst) != DELETION_CANCELLABLE {
                                return Ok(ResultData::RecordingDeletionCancelled);
                            }
                            return Ok(self
                                .recording_deletion_blocked(
                                    recording,
                                    &scope,
                                    &service,
                                    report,
                                    preview_candidate.as_deref(),
                                )
                                .await);
                        }
                        Err(error) => {
                            if control.load(Ordering::SeqCst) != DELETION_CANCELLABLE {
                                return Ok(ResultData::RecordingDeletionCancelled);
                            }
                            return Ok(self
                                .recording_deletion_failed(
                                    recording,
                                    &scope,
                                    &service,
                                    preview_candidate.as_deref(),
                                    error,
                                )
                                .await);
                        }
                    }
                }
            }
            TranscriptRequest::Confirm | TranscriptRequest::Cancel => {
                let selection = review
                    .or_else(|| {
                        live.map(|(review_id, operation_id, revision)| {
                            content_deletion_selection(
                                recording.into(),
                                scope.clone(),
                                review_id,
                                operation_id,
                                revision,
                                kind,
                            )
                        })
                    })
                    .ok_or_else(|| "Review this deletion before confirming.".to_string())?;
                match request {
                    TranscriptRequest::Confirm if kind == ContentInventoryScope::WholeRecording => {
                        let started = Instant::now();
                        let mut delay = Duration::from_millis(100);
                        loop {
                            let at = chrono::Utc::now().timestamp_millis();
                            match service.delete_content(selection.clone(), at).await {
                                Ok(DeleteTranscriptOutcome::Deleted(_)) => {
                                    return Ok(ResultData::ContentDeleted(kind));
                                }
                                Ok(DeleteTranscriptOutcome::Blocked { review }) => {
                                    return Ok(ResultData::TranscriptMessage(transcript_blockers(
                                        &review,
                                    )));
                                }
                                Err(error) if deletion_busy_error(&error) => {
                                    if started.elapsed() >= stop_timeout {
                                        let status = service
                                            .live_content_deletion(recording, &scope, kind)
                                            .await
                                            .ok()
                                            .flatten();
                                        return Ok(ResultData::TranscriptStatus(
                                            status,
                                            Some(
                                                "Deletion is waiting for other recording work. Resume the reviewed deletion to finish it, or cancel it."
                                                    .into(),
                                            ),
                                        ));
                                    }
                                    let remaining = stop_timeout.saturating_sub(started.elapsed());
                                    tokio::time::sleep(delay.min(remaining)).await;
                                    delay = (delay * 2).min(Duration::from_millis(1000));
                                }
                                Err(error) => {
                                    let status = service
                                        .live_content_deletion(recording, &scope, kind)
                                        .await
                                        .map_err(|_| error.to_string())?;
                                    return Ok(ResultData::TranscriptStatus(
                                        status,
                                        Some(error.to_string()),
                                    ));
                                }
                            }
                        }
                    }
                    TranscriptRequest::Confirm => {
                        match service.delete_content(selection, at_ms).await {
                            Ok(DeleteTranscriptOutcome::Deleted(_)) => {
                                Ok(ResultData::ContentDeleted(kind))
                            }
                            Ok(DeleteTranscriptOutcome::Blocked { review }) => {
                                Ok(ResultData::TranscriptMessage(transcript_blockers(&review)))
                            }
                            Err(error) => {
                                let status = service
                                    .live_content_deletion(recording, &scope, kind)
                                    .await
                                    .map_err(|_| error.to_string())?;
                                Ok(ResultData::TranscriptStatus(
                                    status,
                                    Some(error.to_string()),
                                ))
                            }
                        }
                    }
                    TranscriptRequest::Cancel => service
                        .cancel_transcript_deletion(selection, at_ms)
                        .await
                        .map(|_| {
                            if kind == ContentInventoryScope::WholeRecording {
                                ResultData::RecordingCancelled
                            } else {
                                ResultData::TranscriptMessage("Deletion cancelled.".into())
                            }
                        })
                        .map_err(|error| error.to_string()),
                    _ => unreachable!(),
                }
            }
        }
    }

    async fn recording_deletion_blocked(
        &self,
        recording: &str,
        scope: &OwnedAudioScope,
        service: &ContentRemovalReviewService<SqliteStore>,
        report: Box<ContentRemovalReviewReport>,
        preview_candidate: Option<&str>,
    ) -> ResultData {
        let (preview_note, _) = self.preview_change_note(recording, preview_candidate).await;
        let live = service
            .live_content_deletion(recording, scope, ContentInventoryScope::WholeRecording)
            .await
            .ok()
            .flatten();
        let blockers = transcript_blockers(&report);
        let message = match preview_note {
            Some(note) => format!("{note} {blockers}"),
            None => blockers,
        };
        ResultData::RecordingDeletionMessage { message, live }
    }

    async fn recording_deletion_failed(
        &self,
        recording: &str,
        scope: &OwnedAudioScope,
        service: &ContentRemovalReviewService<SqliteStore>,
        preview_candidate: Option<&str>,
        error: RecordingDeletionError,
    ) -> ResultData {
        let (preview_note, preview_discarded) =
            self.preview_change_note(recording, preview_candidate).await;
        let live = service
            .live_content_deletion(recording, scope, ContentInventoryScope::WholeRecording)
            .await
            .ok()
            .flatten();
        let mut message = String::new();
        if let Some(note) = preview_note {
            message.push_str(note);
            message.push(' ');
        }
        match error {
            RecordingDeletionError::StaleConfirmation => {
                message.push_str(if live.is_some() {
                    "The recording or its related work changed after review. Resume the reviewed deletion or cancel it."
                } else if preview_discarded {
                    "The recording or its related work changed after review. Nothing else was deleted. Check again to review the current recording."
                } else {
                    "The recording or its related work changed after review. Nothing was deleted. Check again to review the current recording."
                });
            }
            RecordingDeletionError::ActiveWorkNotStoppable => {
                message.push_str(if preview_discarded {
                    "Related processing is active and couldn’t be stopped safely. Nothing else was deleted."
                } else {
                    "Related processing is active and couldn’t be stopped safely. Nothing was deleted."
                });
            }
            RecordingDeletionError::NotFound => {
                message.push_str("The recording is no longer in the library.");
            }
            RecordingDeletionError::Unsupported => {
                message.push_str("This recording can’t be deleted through this workflow.");
            }
            _ => {
                message.push_str(if live.is_some() {
                    "Deletion may be incomplete. Resume the reviewed deletion to finish it, or cancel it."
                } else {
                    "Deletion didn’t finish. Check again before retrying."
                });
            }
        }
        ResultData::RecordingDeletionMessage { message, live }
    }

    async fn recording_deletion_recovery(
        &self,
        recording: &str,
        scope: &OwnedAudioScope,
        service: &ContentRemovalReviewService<SqliteStore>,
        preview_candidate: Option<&str>,
        fallback_without_preview: &str,
        fallback_after_preview: &str,
    ) -> ResultData {
        let (preview_note, preview_discarded) =
            self.preview_change_note(recording, preview_candidate).await;
        let live = service
            .live_content_deletion(recording, scope, ContentInventoryScope::WholeRecording)
            .await
            .ok()
            .flatten();
        let mut message = String::new();
        if let Some(note) = preview_note {
            message.push_str(note);
            message.push(' ');
        }
        if live.is_some() {
            message.push_str(
                "Deletion is waiting for other recording work. Resume the reviewed deletion to finish it, or cancel it.",
            );
        } else if preview_discarded {
            message.push_str(fallback_after_preview);
        } else {
            message.push_str(fallback_without_preview);
        }
        ResultData::RecordingDeletionMessage { message, live }
    }

    /// Evidence only: a missing candidate could have been accepted elsewhere.
    async fn preview_change_note(
        &self,
        recording: &str,
        planned_candidate: Option<&str>,
    ) -> (Option<&'static str>, bool) {
        let Some(planned_candidate) = planned_candidate else {
            return (None, false);
        };
        if let Ok(Some(receipt)) = TranscriptDecisionQueries::candidate_decision(
            &*self.store,
            recording,
            planned_candidate,
        )
        .await
        {
            return if receipt.decision == CandidateDecision::Discard {
                (
                    Some("The pending transcript preview was already discarded."),
                    true,
                )
            } else {
                (
                    Some("The pending transcript preview is no longer pending."),
                    false,
                )
            };
        }
        match self.store.transcript_candidate(recording).await {
            Ok(Some(candidate)) if candidate.id == planned_candidate => (None, false),
            Ok(Some(_)) => (
                Some("The pending transcript preview changed during deletion."),
                false,
            ),
            Ok(None) => (
                Some("The pending transcript preview is no longer pending."),
                false,
            ),
            Err(_) => (
                Some("The pending transcript preview may have changed during deletion."),
                false,
            ),
        }
    }
}

fn deletion_busy_error(error: &DeleteTranscriptError) -> bool {
    matches!(
        error,
        DeleteTranscriptError::Busy
            | DeleteTranscriptError::Intent(ContentRemovalIntentError::RecordingWorkBusy)
    )
}

fn recording_deletion_waiting_note(review: &RecordingDeletionReview) -> &'static str {
    if review.stops_running_runs > 0 {
        "Waiting for related work to stop. Deletion has not started."
    } else {
        "Checking the files before deletion. Deletion has not started."
    }
}

fn recording_deletion_review_error(error: &RecordingDeletionError) -> String {
    match error {
        RecordingDeletionError::NotFound => "The recording is no longer in the library.".into(),
        RecordingDeletionError::Unsupported => {
            "This recording can’t be deleted through this workflow.".into()
        }
        RecordingDeletionError::StaleConfirmation
        | RecordingDeletionError::ActiveWorkNotStoppable => {
            "The recording or its related work changed. Check again before deleting it.".into()
        }
        _ => "Couldn’t review this deletion. Check again before trying.".into(),
    }
}

impl Workbench {
    fn transcript_deletion_panel(
        &self,
        panel: &Panel,
        scope: ContentInventoryScope,
        cx: &mut Context<Self>,
    ) -> Div {
        let whole = scope == ContentInventoryScope::WholeRecording;
        let label_text = if whole {
            "Delete recording"
        } else {
            "Delete transcript"
        };
        let blocked = panel.busy.then_some(Blocker::RecordingAudioBusy);
        let new_deletion = panel.deletion_review.is_some();
        let deletion_phase = panel
            .deletion_control
            .as_ref()
            .map(|control| control.load(Ordering::SeqCst));
        let deletion_cancellable = panel.busy && deletion_phase == Some(DELETION_CANCELLABLE);
        let deletion_cancelling = panel.busy && deletion_phase == Some(DELETION_CANCELLED);
        let deletion_committing = panel.busy && deletion_phase == Some(DELETION_COMMITTING);
        let can_cancel = panel.transcript_review.is_some()
            || new_deletion
            || panel
                .transcript_live
                .as_ref()
                .is_some_and(|live| live.started_at_ms.is_none());
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2()
            .when(
                (!whole || !can_cancel) && !deletion_cancelling && !deletion_committing,
                |row| {
                    row.child(control(
                        "close-transcript-deletion",
                        quiet("close-transcript-deletion", "Close")
                            .track_focus(&self.recording_audio.close_focus)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_recording_audio(window, cx);
                            })),
                    ))
                },
            );
        let heading = match (panel.unsupported, whole) {
            (false, _) => label_text,
            (true, true) => "Can’t delete this recording",
            (true, false) => "Can’t delete this transcript",
        };
        let mut details = div().flex().flex_col().gap_2()
            .child(section_heading(heading))
            .child(label(panel.title.clone()).whitespace_normal())
            .children(panel.target.clone().map(|target| {
                let selector = format!("deletion-target:{target}");
                div()
                    .debug_selector(move || selector)
                    .child(supporting(target))
            }))
            .when(!panel.unsupported, |details| details.child(body(if whole {
                "This permanently deletes the recording, local audio, transcripts, edits and notes. External originals and shared voice profiles stay."
            } else {
                "This permanently deletes all transcript versions, edits and notes. Your audio and recording title stay."
            })));
        if let Some(message) = &panel.message {
            details = details.child(body(message.clone()));
        }
        let summary = panel
            .transcript_review
            .as_ref()
            .map(|(_, summary)| summary)
            .or_else(|| {
                panel
                    .deletion_review
                    .as_ref()
                    .and_then(|review| review.report.manifest.as_ref())
            });
        if let Some(summary) = summary {
            details = details.child(supporting(format!(
                "Local files: {} · {}",
                summary.proposed_files,
                crate::storage::size_label(summary.proposed_logical_bytes)
            )));
        }
        if let Some(review) = &panel.deletion_review {
            if review.pending_speaker_choices > 0 {
                details = details.child(supporting(
                    "Pending speaker choices will stop and won’t restart if you cancel deletion.",
                ));
            }
            let jobs = review.stops_running_runs;
            if jobs > 0 {
                details = details.child(
                    supporting(format!(
                        "Stops {jobs} related processing {}.",
                        if jobs == 1 { "job" } else { "jobs" }
                    ))
                    .debug_selector(|| "deletion-stops-work".into()),
                );
            }
            if review.discards_preview {
                details = details.child(
                    supporting("Discards the pending transcript preview.")
                        .debug_selector(|| "deletion-discards-preview".into()),
                );
            }
        }
        if let Some(live) = &panel.transcript_live {
            details = details.child(body(if live.started_at_ms.is_some() {
                "Deletion was interrupted. Some reviewed files may already be gone. Resume the reviewed deletion."
            } else {
                "The reviewed deletion is pending. Resume or cancel it."
            }));
        }
        if deletion_cancellable {
            actions = actions.child(control(
                "cancel-transcript-deletion",
                quiet("cancel-transcript-deletion", "Cancel deletion")
                    .when(whole, |button| {
                        button.track_focus(&self.recording_audio.close_focus)
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cancel_recording_deletion(cx);
                    })),
            ));
        } else if deletion_cancelling || deletion_committing {
            // Dismissal and cancellation are unavailable once final removal commits.
        } else if panel.transcript_review.is_some()
            || panel.transcript_live.is_some()
            || panel.deletion_review.is_some()
        {
            let confirm = gated(
                "confirm-transcript-deletion",
                danger(
                    "confirm-transcript-deletion",
                    if panel.transcript_live.is_some() {
                        "Resume deletion"
                    } else {
                        label_text
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.request_recording_audio(
                        Request::DeleteContent(TranscriptRequest::Confirm, scope),
                        cx,
                    )
                })),
                blocked,
            );
            if can_cancel {
                actions = actions.child(gated(
                    "cancel-transcript-deletion",
                    quiet("cancel-transcript-deletion", "Cancel")
                        .when(whole, |button| {
                            button.track_focus(&self.recording_audio.close_focus)
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if new_deletion {
                                this.close_recording_audio(window, cx);
                            } else {
                                this.request_recording_audio(
                                    Request::DeleteContent(TranscriptRequest::Cancel, scope),
                                    cx,
                                );
                            }
                        })),
                    blocked,
                ));
            }
            actions = actions.child(confirm);
        } else if !panel.unsupported && (!whole || !panel.busy) {
            actions = actions.child(gated(
                "review-transcript-deletion",
                button(
                    "review-transcript-deletion",
                    if whole || panel.message.is_some() {
                        "Check again"
                    } else {
                        "Check transcript"
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.request_recording_audio(
                        Request::DeleteContent(TranscriptRequest::Review, scope),
                        cx,
                    )
                })),
                blocked,
            ));
        }
        let busy_text = if deletion_committing {
            "Deleting the recording…"
        } else if deletion_cancelling {
            "Cancelling deletion…"
        } else {
            panel
                .busy_note
                .as_deref()
                .unwrap_or("Checking local files…")
        };
        details = details.child(
            div()
                .min_h(px(18.))
                .w_full()
                .min_w_0()
                .when(panel.busy, |row| {
                    row.child(
                        supporting(busy_text.to_owned())
                            .whitespace_normal()
                            .debug_selector(move || {
                                if deletion_committing {
                                    "deletion-committing-status".into()
                                } else if deletion_cancelling {
                                    "deletion-cancelling-status".into()
                                } else {
                                    "deletion-busy-status".into()
                                }
                            }),
                    )
                }),
        );
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .p_3()
            .child(
                settings_panel()
                    .w_full()
                    .max_w(px(540.))
                    .max_h_full()
                    .min_h_0()
                    .child(
                        div()
                            .id("transcript-deletion-details")
                            .overflow_y_scroll()
                            .min_h_0()
                            .child(details),
                    )
                    .child(actions.flex_shrink_0()),
            )
    }
}

fn transcript_blockers(report: &ContentRemovalReviewReport) -> String {
    let mut reasons = Vec::new();
    for blocker in &report.blockers {
        let text = blocker_text(blocker);
        if !reasons.contains(&text) {
            reasons.push(text);
        }
    }
    if reasons.is_empty() {
        return "The recording changed. Check again before deleting it.".into();
    }
    reasons.join(" ")
}

pub(super) fn blocker_text(blocker: &ContentRemovalReviewBlocker) -> &'static str {
    use ContentRemovalReviewBlocker::*;
    match blocker {
        OwnershipBusy => "Stop playback and wait for recording work to finish.",
        AliasedFiles | ConflictingNames | IncompleteAliasProof => {
            "Some local copies are shared or could not be attributed safely."
        }
        Dependency(InventoryDependency::RecordingProtection) => {
            "This recording is protected indefinitely. Turn off Keep indefinitely before deleting it."
        }
        Dependency(InventoryDependency::LinkedEnrollment) => {
            "A voice profile uses audio from this recording. Remove the linked voice example before deleting it."
        }
        Dependency(InventoryDependency::UnresolvedEnrollment) => {
            "Jesinia couldn’t verify which voice examples use this recording. Check the saved voice examples."
        }
        Dependency(InventoryDependency::RunningProcessing) => {
            "This recording has processing that can’t be stopped safely. Wait for it to finish, then check again."
        }
        Dependency(InventoryDependency::UnfinishedWorkflow) => {
            "This recording has unfinished work. Finish or cancel it, then check again."
        }
        Dependency(InventoryDependency::UnfinishedAssistance) => {
            "AI work is still pending for this recording. Wait for it to finish."
        }
        Dependency(InventoryDependency::PendingTranscriptDecision) => {
            "A transcript preview is still waiting for a decision. Check again once it is resolved."
        }
        Dependency(InventoryDependency::AmbiguousMembership) => {
            "Jesinia couldn’t verify which transcript segments belong to this recording."
        }
        Dependency(InventoryDependency::BoundedDatabaseCoverage) | ManifestLimit => {
            "This recording has more saved items than Jesinia can safely check at once."
        }
        Dependency(InventoryDependency::LiveAudioJournal) => {
            "An earlier audio removal is unfinished. Resume or cancel it before deleting the recording."
        }
        Dependency(InventoryDependency::TerminalJournalRetirement) | AudioJournalCoverage => {
            "Jesinia couldn’t verify the previous audio removal. Check its status before deleting the recording."
        }
        ScopeChanged | StaleDatabase | ChangedFilesOrReferences => {
            "The recording or its files changed. Check again before deleting."
        }
        DatabaseBinding(_) => {
            "Jesinia couldn’t verify that this recording belongs to the open library."
        }
        OwnershipUncertain => {
            "Jesinia couldn’t verify that the recording is free to delete. Stop playback and check again."
        }
        FileInspectionFailed => {
            "Jesinia couldn’t read all the local files. Check that the library is available."
        }
        SourceCoverage(_) => "Jesinia couldn’t verify the source recording and its recovery files.",
        ProcessingCoverage => {
            "Jesinia couldn’t verify saved processing results for this recording."
        }
        ScratchCoverage => "Jesinia couldn’t verify temporary files for this recording.",
    }
}
