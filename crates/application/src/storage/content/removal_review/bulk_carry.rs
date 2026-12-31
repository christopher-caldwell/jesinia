//! Carries one approved bulk item across the earlier deletions of its own set.
//! A saved review mixes the recording's evidence with every file reference in
//! the library, so each deletion stales the rest. This proves the recording's
//! own evidence identical and every library change accounted for by a completed
//! deletion, then saves a new exact review for the ordinary confirmation.
use super::manifest::ReviewProof;
use super::*;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Why an approval can't be carried. Nothing is confirmed or erased, and the
/// recording has to be reviewed and shown again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CarryRefusal {
    /// The set wasn't fully reviewed, or has no such recording.
    NotApproved,
    /// The approved receipt is missing, cancelled or different.
    ReceiptChanged,
    /// The record, its pending work or its availability changed.
    Recording(BulkDeletionBlocker),
    /// The fresh full review blocks deletion.
    Blocked(Vec<ContentRemovalReviewBlocker>),
    /// The recording's database content or deletion impact differs.
    ContentChanged,
    /// Its own files, names or folder differ.
    FilesChanged,
    /// Saved references elsewhere in the library changed, and no completed
    /// deletion in this set accounts for it.
    LibraryChanged,
    Failed(String),
}

impl<S: TranscriptDeletionStore + 'static> BulkDeletionReviewService<S> {
    /// Call right before deleting one approved recording. `review_id` must be
    /// new. The returned selection confirms that new review under the item's
    /// operation ID. The caller cancels it if it doesn't go on to delete.
    pub async fn carry_approval(
        &self,
        approval: &BulkDeletionReview,
        recording: &str,
        review_id: Uuid,
        at_ms: i64,
    ) -> Result<ContentRemovalIntentSelection, CarryRefusal> {
        let (item, _, _) = approval
            .approved(recording)
            .ok_or(CarryRefusal::NotApproved)?;
        let selected = content_deletion_selection(
            recording.into(),
            approval.library().clone(),
            review_id,
            item.request().operation_id,
            0,
            ContentInventoryScope::WholeRecording,
        );
        validate_intent(&selected).map_err(failed)?;
        self.prove(approval, recording, at_ms, Some(selected.review.clone()))
            .await?;
        Ok(selected)
    }

    /// Proves one approved recording still matches its approval, saving the
    /// fresh review only when `save_as` names a new one.
    pub(super) async fn prove(
        &self,
        approval: &BulkDeletionReview,
        recording: &str,
        at_ms: i64,
        save_as: Option<ContentRemovalReviewSelection>,
    ) -> Result<(), CarryRefusal> {
        use CarryRefusal::*;
        let (item, receipt, proof) = approval
            .fully_reviewed()
            .then(|| approval.approved(recording))
            .flatten()
            .ok_or(NotApproved)?;
        let request = item.request();
        let library = approval.library();
        validate_time(at_ms).map_err(failed)?;
        self.removal.verify_library(library).await.map_err(failed)?;
        self.available(&request.selected, library)
            .await
            .map_err(Recording)?;
        let original = selection(request, library);
        if self.removal.receipt(&original).await.ok().as_ref() != Some(receipt) {
            return Err(ReceiptChanged);
        }
        let gone = self.deleted_names(approval, recording).await?;

        let planning = ReviewContentRemovalInput {
            recording_id: recording.into(),
            scope: ContentInventoryScope::WholeRecording,
            library: library.clone(),
        };
        let worker = ContentRemovalReviewService::new(
            self.removal.store.clone(),
            self.removal.planner.clone(),
            self.removal.ownership.clone(),
        );
        let approved = proof.clone();
        let receipt = receipt.clone();
        let outcome = self
            .removal
            .planner
            .with_review(planning, move |held| {
                Box::pin(async move {
                    equivalent(&approved, &held.manifest().proof(), &gone)?;
                    if held.summary() != &receipt.summary {
                        return Err(FilesChanged);
                    }
                    let Some(carried) = save_as else {
                        return Ok(());
                    };
                    save_carried(&worker, held, &original, &receipt, &carried, at_ms).await
                })
            })
            .await
            .map_err(failed)?;
        match outcome {
            ContentRemovalReviewOutcome::Blocked(report) => Err(Blocked(report.blockers)),
            ContentRemovalReviewOutcome::Reviewed { continuation, .. } => continuation,
        }
    }

    /// Names whose disappearance the completed deletions in this set explain:
    /// each one's reviewed names and capture folder.
    async fn deleted_names(
        &self,
        approval: &BulkDeletionReview,
        recording: &str,
    ) -> Result<Vec<PathBuf>, CarryRefusal> {
        let root = Path::new(&approval.library().canonical_root);
        let identity = library_identity(approval.library());
        let mut gone = Vec::new();
        for item in approval.items() {
            let id = &item.request().selected.id;
            let Some((_, _, proof)) = approval.approved(id).filter(|_| id != recording) else {
                continue;
            };
            let mut unit = self
                .removal
                .store
                .begin_content_review_write()
                .await
                .map_err(failed)?;
            let deletion = self
                .removal
                .store
                .transcript_deletion_in(&mut unit, item.request().operation_id)
                .await
                .map_err(failed)?;
            drop(unit);
            let completed = deletion.is_some_and(|deletion| {
                deletion.completed_at_ms.is_some()
                    && &deletion.recording_id == id
                    && deletion.scope == ContentInventoryScope::WholeRecording
                    && deletion.library_identity == identity
            });
            if !completed {
                continue;
            }
            let manifest: SavedNames = serde_json::from_slice(&proof.payload).map_err(failed)?;
            for name in manifest.names.keys() {
                let name = Path::new(name);
                if let Ok(inside) = name.strip_prefix("captures")
                    && let Some(session) = inside.components().next()
                {
                    gone.push(root.join("captures").join(session));
                }
                gone.push(root.join(name));
            }
        }
        Ok(gone)
    }
}

#[derive(serde::Deserialize)]
struct SavedNames {
    names: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
}

fn equivalent(
    approved: &ReviewProof,
    fresh: &ReviewProof,
    gone: &[PathBuf],
) -> Result<(), CarryRefusal> {
    use CarryRefusal::*;
    // Everything saved about the recording: identity, database stamp and
    // impact, and every name with its identity, claims and treatment. Only the
    // combined file digest is compared in its two parts below.
    let content = |proof: &ReviewProof| {
        let mut value: serde_json::Value =
            serde_json::from_slice(&proof.payload).map_err(failed)?;
        let fields = value.as_object_mut().ok_or(ContentChanged)?;
        fields
            .remove("file_and_alias_binding")
            .ok_or(ContentChanged)?;
        let names = fields.remove("names").ok_or(ContentChanged)?;
        Ok::<_, CarryRefusal>((value, names))
    };
    let (before, after) = (content(approved)?, content(fresh)?);
    if before.0 != after.0 {
        return Err(ContentChanged);
    }
    if before.1 != after.1 || approved.target != fresh.target {
        return Err(FilesChanged);
    }
    // References may only disappear, and only with a deleted recording.
    let unchanged = fresh
        .references
        .iter()
        .all(|(key, stamp)| approved.references.get(key) == Some(stamp));
    let explained = approved
        .references
        .keys()
        .filter(|key| !fresh.references.contains_key(*key))
        .all(|(_, _, path)| {
            path.as_deref()
                .is_some_and(|path| gone.iter().any(|name| Path::new(path).starts_with(name)))
        });
    if !unchanged || !explained {
        return Err(LibraryChanged);
    }
    Ok(())
}

/// Saves the proved review only while the approved receipt is still live.
async fn save_carried<S: TranscriptDeletionStore + 'static>(
    worker: &ContentRemovalReviewService<S>,
    held: GuardedContentRemovalReview<'_>,
    original: &ContentRemovalReviewSelection,
    approved: &ContentRemovalReviewReceipt,
    carried: &ContentRemovalReviewSelection,
    at_ms: i64,
) -> Result<(), CarryRefusal> {
    use CarryRefusal::*;
    let manifest = held.manifest();
    let store = &worker.store;
    let mut unit = store.begin_content_review_write().await.map_err(failed)?;
    worker
        .verify_library(&carried.library)
        .await
        .map_err(failed)?;
    verify_held(&held).await.map_err(failed)?;
    let saved = store
        .content_removal_review_in(&mut unit, original.key.id)
        .await
        .map_err(failed)?
        .ok_or(ReceiptChanged)?;
    if match_request(saved, original).ok().as_ref() != Some(approved) {
        return Err(ReceiptChanged);
    }
    if store
        .content_removal_review_in(&mut unit, carried.key.id)
        .await
        .map_err(failed)?
        .is_some()
    {
        return Err(Failed("the new review ID is already in use".into()));
    }
    match store
        .revalidate_content_review(&mut unit, manifest.database_stamp())
        .await
        .map_err(failed)?
    {
        ContentReviewFreshness::Unchanged(review) if review.stamp == *manifest.database_stamp() => {
        }
        _ => return Err(ContentChanged),
    }
    store
        .insert_content_removal_review(&mut unit, carried.key.id, manifest, held.summary(), at_ms)
        .await
        .map_err(failed)?;
    verify_held(&held).await.map_err(failed)?;
    store
        .commit_content_review_write(unit)
        .await
        .map_err(failed)
}

fn failed(error: impl std::fmt::Display) -> CarryRefusal {
    CarryRefusal::Failed(error.to_string())
}
