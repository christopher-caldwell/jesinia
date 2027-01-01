use super::*;
use jesinia_application::storage::content::{
    SetContentProtectionInput,
    audio_workflow::*,
    evidence::ContentWorkEvidence,
    inventory::{ContentInventoryScope, InventoryDependency},
    preview::ContentPreviewBlocker,
    removal::{OwnedAudioBlocker, OwnedAudioScopeInspection},
    removal_review::*,
};
use jesinia_infrastructure::storage::{
    LocalAudioPayloadRelease, LocalAudioRemovalLocking, LocalContentActivity,
    LocalExactOwnedFileInspection, LocalStorageInspection,
};
use std::path::Path;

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
    deletion_scope: Option<ContentInventoryScope>,
    unsupported: bool,
    busy: bool,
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
            },
            panel: None,
            generation: 0,
            close_focus: cx.focus_handle(),
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    /// Holds the panel in its working state without running anything.
    #[cfg(test)]
    pub(super) fn set_busy(&mut self, busy: bool) {
        if let Some(panel) = self.panel.as_mut() {
            panel.busy = busy;
        }
    }

    #[cfg(test)]
    pub(super) fn open_for(&self) -> Option<&str> {
        self.panel.as_ref().map(|panel| panel.recording.as_str())
    }

    pub(super) fn close(&mut self) -> bool {
        self.generation += 1;
        self.panel.take().is_some()
    }
}

#[derive(Clone)]
struct TranscriptActions {
    store: Arc<SqliteStore>,
    scope: LocalStorageInspection,
}

#[derive(Clone, Copy)]
enum TranscriptRequest {
    Status,
    Review,
    Confirm,
    Cancel,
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
        self.recording_menu = None;
        self.recording_audio.close();
        let target = self
            .records
            .iter()
            .chain(self.detail.as_ref().map(|detail| &detail.recording))
            .find(|known| known.id == recording)
            .map(|known| display::deletion_target(&known.created_at, known.duration_ms));
        self.recording_audio.panel = Some(Panel {
            recording,
            title,
            target,
            review_deletion: false,
            snapshot: None,
            review: None,
            transcript_review: None,
            transcript_live: None,
            deletion_scope: None,
            unsupported: false,
            busy: false,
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
            return false;
        }
        if self.area == Area::Dictation {
            self.dictation_search.focus_handle(cx).focus(window, cx);
        } else {
            self.transcript_review.current_focus.focus(window, cx);
        }
        cx.notify();
        true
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
        panel.message = None;
        if let Request::DeleteContent(action, scope) = request {
            if matches!(action, TranscriptRequest::Status)
                && scope == ContentInventoryScope::WholeRecording
            {
                panel.review_deletion = true;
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
        let generation = self.recording_audio.generation;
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
                            transcript_selection,
                            transcript_live,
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
                panel.transcript_live = status;
                panel.message = message;
            }
            Ok(ResultData::TranscriptReview(selection, summary)) => {
                panel.transcript_review = Some((selection, summary));
            }
            Ok(ResultData::RecordingCancelled) => {
                self.recording_audio.close();
                cx.notify();
                return;
            }
            Ok(ResultData::TranscriptMessage(message)) => {
                panel.transcript_review = None;
                panel.transcript_live = None;
                panel.message = Some(message);
            }
            Ok(ResultData::TranscriptUnsupported) => {
                panel.unsupported = true;
                panel.transcript_review = None;
                panel.transcript_live = None;
                panel.message = Some(Blocker::NotVerifiedOwned.explanation());
            }
            Ok(ResultData::ContentDeleted(scope)) => {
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
        review: Option<ContentRemovalIntentSelection>,
        live: Option<(uuid::Uuid, uuid::Uuid, i64)>,
        at_ms: i64,
    ) -> Result<ResultData, String> {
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
        let service = ContentRemovalReviewService::new(self.store.clone(), planner, inspection);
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
        let can_cancel = panel.transcript_review.is_some()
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
            .when(!whole || !can_cancel, |row| {
                row.child(control(
                    "close-transcript-deletion",
                    quiet("close-transcript-deletion", "Close")
                        .track_focus(&self.recording_audio.close_focus)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_recording_audio(window, cx);
                        })),
                ))
            });
        let mut details = div().flex().flex_col().gap_2()
            .child(section_heading(label_text))
            .child(label(panel.title.clone()).whitespace_normal())
            .children(panel.target.clone().map(|target| {
                let selector = format!("deletion-target:{target}");
                div()
                    .debug_selector(move || selector)
                    .child(supporting(target))
            }))
            .child(body(if whole {
                "This permanently deletes the recording, its local audio, all transcript versions, edits and notes. External originals and shared voice profiles stay."
            } else {
                "This permanently deletes all transcript versions, edits and notes. Your audio and recording title stay."
            }));
        if let Some(message) = &panel.message {
            details = details.child(body(message.clone()));
        }
        if let Some((_, summary)) = &panel.transcript_review {
            details = details.child(supporting(format!(
                "Local files: {} · {}",
                summary.proposed_files,
                crate::storage::size_label(summary.proposed_logical_bytes)
            )));
            if whole && summary.proposed_audio_files != summary.proposed_files {
                details = details.child(supporting(format!(
                    "Audio files included: {} · {}",
                    summary.proposed_audio_files,
                    crate::storage::size_label(summary.proposed_audio_logical_bytes)
                )));
            }
        }
        if let Some(live) = &panel.transcript_live {
            details = details.child(body(if live.started_at_ms.is_some() {
                "Deletion was interrupted. Some reviewed files may already be gone. Resume the reviewed deletion."
            } else {
                "The reviewed deletion is pending. Resume or cancel it."
            }));
        }
        if panel.transcript_review.is_some() || panel.transcript_live.is_some() {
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
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.request_recording_audio(
                                Request::DeleteContent(TranscriptRequest::Cancel, scope),
                                cx,
                            )
                        })),
                    blocked,
                ));
            }
            actions = actions.child(confirm);
        } else if !panel.busy || !whole {
            if whole && panel.message.is_some() && !panel.unsupported {
                let id = panel.recording.clone();
                let title = panel.title.clone();
                actions = actions.child(control(
                    "manage-deletion-audio",
                    quiet("manage-deletion-audio", "Manage audio…").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.open_recording_audio(id.clone(), title.clone(), window, cx);
                        },
                    )),
                ));
            }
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
                blocked.or(panel.unsupported.then_some(Blocker::NotVerifiedOwned)),
            ));
        }
        details = details.child(div().h(px(18.)).when(panel.busy, |row| {
            row.child(supporting("Checking local files…"))
        }));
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
            "This recording is protected. Open Manage audio and choose Use saved rules to turn off Keep indefinitely."
        }
        Dependency(InventoryDependency::LinkedEnrollment) => {
            "A voice profile uses audio from this recording. Remove the linked example in People first."
        }
        Dependency(InventoryDependency::UnresolvedEnrollment) => {
            "Jesinia couldn’t verify which voice examples use this recording. Check the examples in People."
        }
        Dependency(InventoryDependency::RunningProcessing) => {
            "This recording is still processing. Cancel processing or wait for it to finish."
        }
        Dependency(InventoryDependency::UnfinishedWorkflow) => {
            "This recording has unfinished work. Finish or cancel it in Processing."
        }
        Dependency(InventoryDependency::UnfinishedAssistance) => {
            "AI work is still pending for this recording. Wait for it to finish."
        }
        Dependency(InventoryDependency::PendingTranscriptDecision) => {
            "A new transcript is waiting for your decision. Open Preview and keep or discard it first."
        }
        Dependency(InventoryDependency::AmbiguousMembership) => {
            "Jesinia couldn’t verify which transcript segments belong to this recording."
        }
        Dependency(InventoryDependency::BoundedDatabaseCoverage) | ManifestLimit => {
            "This recording has more saved items than Jesinia can safely check at once."
        }
        Dependency(InventoryDependency::LiveAudioJournal) => {
            "Audio removal is unfinished. Open Manage audio to resume or cancel it."
        }
        Dependency(InventoryDependency::TerminalJournalRetirement) | AudioJournalCoverage => {
            "Jesinia couldn’t verify the previous audio removal. Check its status in Manage audio."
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
