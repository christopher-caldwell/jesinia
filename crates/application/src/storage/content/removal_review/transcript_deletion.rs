//! Execute a prepared content review for an app-owned capture.
use super::{
    authorization::{match_intent, validate_intent},
    manifest::{ManifestNameEvidence, SavedTranscriptManifest},
    persistence::validate_time,
    *,
};
use crate::{
    recording_work::{RecordingWorkAccess, RecordingWorkError, RecordingWorkLease},
    storage::content::{exact_files::aliases::AliasTargets, exact_review::ContentReviewFreshness},
};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize)]
pub struct TranscriptDeletionReceipt {
    pub operation_id: Uuid,
    pub review_id: Uuid,
    pub recording_id: String,
    pub review_revision: i64,
    pub scope: ContentInventoryScope,
    #[serde(skip)]
    pub library_identity: String,
    pub started_at_ms: i64,
    pub completed_at_ms: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct LiveTranscriptDeletion {
    pub operation_id: Uuid,
    pub review_id: Uuid,
    pub review_revision: i64,
    pub state: String,
    pub started_at_ms: Option<i64>,
}

#[async_trait]
pub trait TranscriptDeletionStore: ContentRemovalExecutionStore {
    async fn check_transcript_approval(
        &self,
        _unit: &mut Self::Unit,
        _operation: Uuid,
    ) -> Result<bool, PersistenceError> {
        Ok(true)
    }

    async fn transcript_deletion_in(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
    ) -> Result<Option<TranscriptDeletionReceipt>, PersistenceError>;

    async fn start_transcript_deletion(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
        at_ms: i64,
        library_identity: &str,
    ) -> Result<bool, PersistenceError>;

    async fn settle_transcript_deletion(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
        cleanup: &BTreeSet<String>,
        at_ms: i64,
    ) -> Result<bool, PersistenceError>;

    async fn live_transcript_deletion(
        &self,
        recording: &str,
        scope: ContentInventoryScope,
    ) -> Result<Option<LiveTranscriptDeletion>, PersistenceError>;

    /// Exact receipt by operation ID, including completed whole-recording
    /// deletions whose recording and review rows are already gone.
    async fn transcript_deletion_receipt(
        &self,
        _operation: Uuid,
    ) -> Result<Option<TranscriptDeletionReceipt>, PersistenceError> {
        Ok(None)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DeleteTranscriptError {
    #[error(transparent)]
    Intent(#[from] ContentRemovalIntentError),
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error("could not read or commit transcript deletion")]
    Persistence(#[from] PersistenceError),
    #[error("Deletion requires a native capture with exact ownership evidence")]
    Unsupported,
    #[error("the saved transcript review cannot be decoded")]
    InvalidManifest(#[source] serde_json::Error),
    #[error("recording or file evidence changed; inspect the operation before retrying")]
    Stale,
    #[error("recording or audio storage is busy or changed; retry when idle")]
    Busy,
    #[error("a reviewed file could not be verified or removed; deletion may be incomplete")]
    Files(#[source] CapabilityError),
    #[error("transcript deletion worker stopped; check the operation before retrying")]
    Worker(#[source] tokio::task::JoinError),
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DeleteTranscriptOutcome {
    Deleted(TranscriptDeletionReceipt),
    Blocked {
        review: Box<ContentRemovalReviewReport>,
    },
}

impl<S: TranscriptDeletionStore + 'static> ContentRemovalReviewService<S> {
    pub async fn live_content_deletion(
        &self,
        recording: &str,
        library: &OwnedAudioScope,
        scope: ContentInventoryScope,
    ) -> Result<Option<LiveTranscriptDeletion>, DeleteTranscriptError> {
        validate_recording_id(recording)?;
        self.verify_library(library)
            .await
            .map_err(ContentRemovalIntentError::from)?;
        Ok(self
            .store
            .live_transcript_deletion(recording, scope)
            .await?)
    }

    pub async fn live_transcript_deletion(
        &self,
        recording: &str,
        library: &OwnedAudioScope,
    ) -> Result<Option<LiveTranscriptDeletion>, DeleteTranscriptError> {
        self.live_content_deletion(recording, library, ContentInventoryScope::TranscriptOnly)
            .await
    }

    pub async fn delete_transcript(
        &self,
        selected: ContentRemovalIntentSelection,
        at_ms: i64,
    ) -> Result<DeleteTranscriptOutcome, DeleteTranscriptError> {
        if selected.review.key.scope != ContentInventoryScope::TranscriptOnly {
            return Err(DeleteTranscriptError::Unsupported);
        }
        self.delete_content(selected, at_ms).await
    }

    /// Whether confirmation would refuse this recording as not a native
    /// capture. A missing or unreadable record is left to the review to report.
    pub async fn cannot_delete(&self, recording: &str) -> Result<bool, PersistenceError> {
        let Some(exact) = self
            .planner
            .queries
            .exact_content_review(recording, ContentInventoryScope::WholeRecording)
            .await?
        else {
            return Ok(false);
        };
        Ok(self
            .planner
            .queries
            .exact_file_inputs(&exact.stamp)
            .await?
            .is_some_and(|snapshot| !deletable(&snapshot.capture())))
    }

    /// Whether exclusive work on the recording is unavailable right now. The
    /// lease is released at once, so deletion must still acquire its own.
    pub(super) async fn in_use(&self, recording: &str) -> Result<bool, RecordingWorkError> {
        Ok(self
            .ownership
            .try_acquire(recording, RecordingWorkAccess::Exclusive)
            .await?
            .is_none())
    }

    pub async fn delete_content(
        &self,
        selected: ContentRemovalIntentSelection,
        at_ms: i64,
    ) -> Result<DeleteTranscriptOutcome, DeleteTranscriptError> {
        validate_intent(&selected)?;
        validate_time(at_ms)?;
        let worker = Self::new(
            self.store.clone(),
            self.planner.clone(),
            self.ownership.clone(),
        );
        tokio::spawn(async move { worker.delete_content_inner(selected, at_ms).await })
            .await
            .map_err(DeleteTranscriptError::Worker)?
    }

    async fn delete_content_inner(
        &self,
        selected: ContentRemovalIntentSelection,
        at_ms: i64,
    ) -> Result<DeleteTranscriptOutcome, DeleteTranscriptError> {
        use DeleteTranscriptError::*;
        let library = &selected.review.library;
        self.verify_library(library)
            .await
            .map_err(ContentRemovalIntentError::from)?;
        let operation = selected.operation_id;
        let mut unit = self.store.begin_content_review_write().await?;
        let existing = self
            .store
            .transcript_deletion_in(&mut unit, operation)
            .await?;
        if let Some(receipt) = &existing {
            match_receipt(receipt, &selected)?;
            if receipt.completed_at_ms.is_some() {
                return Ok(DeleteTranscriptOutcome::Deleted(receipt.clone()));
            }
        }
        drop(unit);

        // Unsupported sources must stop before reserving or freezing anything.
        let review = self
            .store
            .saved_content_review_evidence(selected.review.key.id)
            .await?
            .ok_or(ContentRemovalIntentError::MissingEvidence)?;
        let digest: [u8; 32] = Sha256::digest(&review.payload).into();
        if review.format_version != ContentReviewManifest::FORMAT_VERSION || digest != review.digest
        {
            return Err(Stale);
        }
        let manifest: SavedTranscriptManifest =
            serde_json::from_slice(&review.payload).map_err(InvalidManifest)?;
        drop(review);
        if manifest.format != "parakeet:content-removal-review:v1"
            || &manifest.library != library
            || manifest.stamp.scope() != selected.review.key.scope
            || manifest.stamp.recording_id() != selected.review.key.recording_id
        {
            return Err(Stale);
        }
        let snapshot = self
            .planner
            .queries
            .exact_file_inputs(&manifest.stamp)
            .await?
            .ok_or(Stale)?;
        let capture = snapshot.capture();
        if !deletable(&capture) {
            return Err(Unsupported);
        }
        drop(snapshot);

        let mut names = Vec::new();
        let mut absent = Vec::new();
        let mut cleanup = BTreeSet::new();
        let mut alias_keys = Vec::new();
        for (path, name) in manifest.names {
            for claim in &name.claims {
                if let ExactAliasRole::ScratchOriginal(_) | ExactAliasRole::ScratchStaging(_) =
                    claim.role
                {
                    cleanup.insert(claim.ledger_id.clone().ok_or(Stale)?);
                }
            }
            if name.preserved {
                continue;
            }
            let (index, present) = match name.evidence {
                ManifestNameEvidence::Verified {
                    parent,
                    file,
                    bytes,
                    modified_ns,
                    changed_ns,
                    sha256,
                } => {
                    let index = names.len();
                    names.push(VerifiedOwnedName {
                        relative_path: path,
                        parent,
                        file,
                        bytes,
                        modified_ns,
                        changed_ns,
                        sha256,
                    });
                    (index, true)
                }
                ManifestNameEvidence::Absent {
                    existing_parent,
                    missing_component,
                } => {
                    let index = absent.len();
                    absent.push(AbsentOwnedName {
                        relative_path: path,
                        existing_parent,
                        missing_component,
                    });
                    (index, false)
                }
            };
            alias_keys.push((index, present, name.claims));
        }
        if cleanup.len() != manifest.database.retire_scratch_reviews {
            return Err(Unsupported);
        }
        if existing.is_none() {
            if let ConfirmContentRemovalOutcome::Blocked(review) = self
                .confirm(ConfirmContentRemovalInput {
                    selection: selected.clone(),
                    at_ms,
                })
                .await?
            {
                return Ok(DeleteTranscriptOutcome::Blocked { review });
            }
            if let PrepareContentRemovalOutcome::Blocked(review) = self
                .prepare_execution(PrepareContentRemovalInput {
                    selection: selected.clone(),
                    at_ms,
                })
                .await?
            {
                return Ok(DeleteTranscriptOutcome::Blocked { review });
            }
        }

        let lease = self
            .ownership
            .try_acquire(
                manifest.stamp.recording_id(),
                RecordingWorkAccess::Exclusive,
            )
            .await
            .map_err(|_| Busy)?
            .ok_or(Busy)?;
        let access = self
            .planner
            .inspection
            .acquire(library)
            .await
            .map_err(|_| Busy)?;

        let mut targets = AliasTargets::new(library, &capture, selected.review.key.scope);
        for (index, present, claims) in alias_keys {
            for claim in claims {
                targets.add(&[ExactAliasCandidate {
                    role: claim.role,
                    name: if present {
                        ExactAliasName::Present(&names[index])
                    } else {
                        ExactAliasName::Absent(&absent[index])
                    },
                    ledger_id: claim.ledger_id.as_deref(),
                }]);
            }
        }
        if existing.is_some() {
            let source = access
                .capture(
                    capture.clone(),
                    selected.review.key.scope,
                    ExactFilePass::RecheckNames,
                )
                .await
                .map_err(Files)?;
            if source.status != CaptureInventoryStatus::Observed || source.incomplete {
                return Err(Stale);
            }
        }
        // The marker commits before any irreversible file operation. On a
        // retry, a reviewed name may already be absent; we never claim an
        // individual unlink when absence is all we can observe.
        access
            .verify_transcript_files(&names, existing.is_some())
            .await
            .map_err(Files)?;
        let mut started = existing.is_some();
        loop {
            let mut snapshot = self
                .planner
                .queries
                .exact_file_inputs(&manifest.stamp)
                .await?
                .ok_or(Stale)?;
            let (aliases, ..) = targets
                .scan(
                    snapshot.as_mut(),
                    access.as_ref(),
                    manifest.stamp.recording_id(),
                )
                .await
                .map_err(|_| Stale)?;
            if !aliases.clear() {
                return Err(Stale);
            }
            let mut witness = snapshot.finish().await?.ok_or(Stale)?;
            let mut unit = self.store.begin_content_review_write().await?;
            self.check_transcript_writer(
                &mut unit,
                &selected,
                &manifest.stamp,
                lease.as_ref(),
                access.as_ref(),
            )
            .await?;
            if !witness.unchanged().await? {
                return Err(Stale);
            }
            if !started {
                if !self
                    .store
                    .start_transcript_deletion(
                        &mut unit,
                        operation,
                        at_ms,
                        &library_identity(library),
                    )
                    .await?
                {
                    return Err(Stale);
                }
                self.store.commit_content_review_write(unit).await?;
                started = true;
                continue;
            }
            // No content hashing under the writer. The native action checks
            // the exact parent, inode, link count and content metadata again.
            drop(targets);
            access
                .erase_transcript_files(names, absent)
                .await
                .map_err(Files)?;
            if !self
                .store
                .settle_transcript_deletion(&mut unit, operation, &cleanup, at_ms)
                .await?
            {
                return Err(Stale);
            }
            let receipt = self
                .store
                .transcript_deletion_in(&mut unit, operation)
                .await?
                .ok_or(Stale)?;
            self.store.commit_content_review_write(unit).await?;
            return Ok(DeleteTranscriptOutcome::Deleted(receipt));
        }
    }

    async fn check_transcript_writer(
        &self,
        unit: &mut S::Unit,
        selected: &ContentRemovalIntentSelection,
        stamp: &ContentReviewStamp,
        lease: &dyn RecordingWorkLease,
        access: &dyn ExactOwnedFileAccess,
    ) -> Result<(), DeleteTranscriptError> {
        use DeleteTranscriptError::*;
        lease.verify().await.map_err(|_| Busy)?;
        if !access.verify_scope_held().await.map_err(Files)? {
            return Err(Busy);
        }
        let intent = self
            .store
            .content_removal_intent_in(unit, selected.operation_id)
            .await?
            .ok_or(Stale)?;
        let status = match_intent(intent, selected)?;
        if !self
            .store
            .check_transcript_approval(unit, selected.operation_id)
            .await?
            || status.phase() != ContentRemovalIntentPhase::Prepared
            || !matches!(self.store.revalidate_content_review(unit, stamp).await?,
                ContentReviewFreshness::Unchanged(review) if &review.stamp == stamp)
        {
            return Err(Stale);
        }
        Ok(())
    }
}

fn match_receipt(
    receipt: &TranscriptDeletionReceipt,
    selected: &ContentRemovalIntentSelection,
) -> Result<(), DeleteTranscriptError> {
    if receipt.operation_id != selected.operation_id
        || receipt.review_id != selected.review.key.id
        || receipt.recording_id != selected.review.key.recording_id
        || receipt.scope != selected.review.key.scope
        || receipt.review_revision != selected.expected_revision
        || receipt.library_identity != library_identity(&selected.review.library)
    {
        return Err(ContentRemovalIntentError::OperationConflict.into());
    }
    Ok(())
}

pub(super) fn library_identity(scope: &OwnedAudioScope) -> String {
    format!(
        "{}:{}:{}:{}",
        scope.root_identity.device,
        scope.root_identity.inode,
        scope.database_identity.device,
        scope.database_identity.inode
    )
}

pub fn transcript_deletion_selection(
    recording_id: String,
    library: OwnedAudioScope,
    review_id: Uuid,
    operation_id: Uuid,
    expected_revision: i64,
) -> ContentRemovalIntentSelection {
    content_deletion_selection(
        recording_id,
        library,
        review_id,
        operation_id,
        expected_revision,
        ContentInventoryScope::TranscriptOnly,
    )
}

pub fn content_deletion_selection(
    recording_id: String,
    library: OwnedAudioScope,
    review_id: Uuid,
    operation_id: Uuid,
    expected_revision: i64,
    scope: ContentInventoryScope,
) -> ContentRemovalIntentSelection {
    ContentRemovalIntentSelection {
        operation_id,
        review: ContentRemovalReviewSelection {
            library,
            key: ContentRemovalReviewKey {
                id: review_id,
                recording_id,
                scope,
            },
        },
        expected_revision,
    }
}

impl<S: TranscriptDeletionStore + 'static> ContentRemovalReviewService<S> {
    pub async fn cancel_transcript_deletion(
        &self,
        selection: ContentRemovalIntentSelection,
        at_ms: i64,
    ) -> Result<ContentRemovalReviewReceipt, DeleteTranscriptError> {
        match self.intent_status(&selection).await {
            Ok(status) => match status.phase() {
                ContentRemovalIntentPhase::Pending => {
                    self.withdraw(WithdrawContentRemovalInput {
                        receipt: status.receipt,
                        library: selection.review.library.clone(),
                        at_ms,
                    })
                    .await?;
                }
                ContentRemovalIntentPhase::Prepared => {
                    let execution = status.execution.ok_or(DeleteTranscriptError::Stale)?;
                    self.abort_prepared_execution(AbortContentRemovalExecutionInput {
                        receipt: ContentRemovalExecutionReceipt {
                            authorization: status.receipt,
                            prepared_at_ms: execution.prepared_at_ms,
                        },
                        library: selection.review.library.clone(),
                        at_ms,
                    })
                    .await?;
                }
                ContentRemovalIntentPhase::Aborted | ContentRemovalIntentPhase::Withdrawn => {}
            },
            Err(ContentRemovalIntentError::IntentNotFound) => {}
            Err(error) => return Err(error.into()),
        }
        self.cancel(CancelContentRemovalReviewInput {
            selection: selection.review,
            expected_revision: selection.expected_revision,
            at_ms,
        })
        .await
        .map_err(ContentRemovalIntentError::from)
        .map_err(DeleteTranscriptError::from)
    }
}

fn deletable(capture: &ExactCaptureInput) -> bool {
    capture.anchor.native.is_some() && !capture.anchor.conflicting && !capture.anchor.external
}
