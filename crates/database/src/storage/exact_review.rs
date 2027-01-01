//! Read and stamp scoped evidence on one SQLx connection.
use super::*;
use futures_util::TryStreamExt;
use jesinia_application::{
    cleanup::{CleanupReview, CleanupState, MAX_FILES},
    storage::content::{
        audio::MAX_AUDIO_TRACKS_PER_RECORDING,
        exact_review::*,
        inventory::{ContentInventoryDepth, ContentInventoryScope, InventorySource},
        removal::AudioRemovalEvidence,
    },
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[async_trait::async_trait]
impl ExactContentReviewQueries for SqliteStore {
    async fn exact_content_review(
        &self,
        id: &str,
        scope: ContentInventoryScope,
    ) -> Result<Option<ExactContentReview>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let review = read_exact(&mut tx, id, scope).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(review)
    }
}

#[async_trait::async_trait]
impl ExactContentReviewStore<content_removal::SqliteAudioRemovalUnit> for SqliteStore {
    async fn revalidate_content_review(
        &self,
        unit: &mut content_removal::SqliteAudioRemovalUnit,
        expected: &ContentReviewStamp,
    ) -> Result<ContentReviewFreshness, PersistenceError> {
        let review = read_exact(
            &mut unit.transaction,
            expected.recording_id(),
            expected.scope(),
        )
        .await?;
        Ok(match review {
            Some(current) if current.stamp == *expected => {
                ContentReviewFreshness::Unchanged(Box::new(current))
            }
            Some(_) => ContentReviewFreshness::Changed,
            None => ContentReviewFreshness::Missing,
        })
    }
}

struct ReviewRow {
    header: String,
    body: Option<String>,
    invalid: bool,
}

struct ReviewEvidence {
    stamp: Sha256,
    bindings: ContentReviewBindings,
}

impl ReviewEvidence {
    fn feed(&mut self, bytes: impl AsRef<[u8]>) {
        let bytes = bytes.as_ref();
        self.stamp.update((bytes.len() as u64).to_le_bytes());
        self.stamp.update(bytes);
    }

    fn issue(&mut self, issue: ContentBindingIssue) {
        *self.bindings.issues.entry(issue).or_default() += 1;
    }
}

/// A query's tag, row markers, and nullable field framing define the v1
/// encoding. SQL files define stable order and preserve original JSON bytes.
macro_rules! scan {
    ($evidence:ident, $connection:ident, $path:literal, $issue:ident $(, $id:ident)?) => {{
        let mut rows = sqlx::query_file_as!(ReviewRow, $path $(, $id)?).fetch(&mut *$connection);
        $evidence.feed($path);
        while let Some(row) = rows.try_next().await.map_err(PersistenceError::new)? {
            $evidence.feed([1]);
            $evidence.feed(row.header);
            match row.body {
                Some(body) => {
                    $evidence.feed([1]);
                    $evidence.feed(body);
                }
                None => $evidence.feed([0]),
            }
            $evidence.feed([u8::from(row.invalid)]);
            if row.invalid {
                $evidence.issue(ContentBindingIssue::$issue);
            }
            if matches!(ContentBindingIssue::$issue, ContentBindingIssue::VoiceExample) {
                $evidence.bindings.linked_voice_examples += 1;
            }
        }
        $evidence.feed([0]);
    }};
}

pub(super) async fn read_exact(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
    scope: ContentInventoryScope,
) -> Result<Option<ExactContentReview>, PersistenceError> {
    let Some(snapshot) =
        content_inventory::read_inventory(connection, id, ContentInventoryDepth::Complete).await?
    else {
        return Ok(None);
    };
    let mut evidence = ReviewEvidence {
        stamp: Sha256::new(),
        bindings: ContentReviewBindings::default(),
    };
    evidence.feed(b"parakeet:content-database-review:v1");
    evidence.feed(id);
    evidence.feed([match scope {
        ContentInventoryScope::TranscriptOnly => 1,
        ContentInventoryScope::WholeRecording => 2,
    }]);
    // Only the actual uncertainty from library-wide legacy examples belongs
    // here. Unrelated recording edits can advance the global generation.
    evidence.feed([u8::from(snapshot.unresolved_enrollment)]);
    if capture_inventory::read_capture_anchor(connection, id)
        .await?
        .is_some_and(|anchor| anchor.conflicting || (anchor.native.is_some() && anchor.external))
    {
        evidence.issue(ContentBindingIssue::RecordingSource);
    }
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_recording.sql",
        RecordingSource,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_workflows.sql",
        WorkflowCheckpoint,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_protection.sql",
        TranscriptMembership,
        id
    );
    // Manual erasure uses scoped protection. Global policy saves must
    // not strand a confirmed operation after some files are gone.
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_track.sql",
        Track,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_run.sql",
        ProcessingRun,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_segment.sql",
        TranscriptSegment,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_correction.sql",
        Correction,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_state.sql",
        TranscriptMembership,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_member.sql",
        TranscriptMembership,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_candidate.sql",
        CandidateSource,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_candidate_source.sql",
        CandidateSource,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_decision.sql",
        CandidateDecision,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_suggestion.sql",
        SpeakerSuggestion,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_resolution.sql",
        SuggestionResolution,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_notes.sql",
        NotesRevision,
        id
    );
    // Preserve the v1 review stamp for recordings with no cleanup versions.
    if snapshot.derived.cleanup_versions > 0 {
        scan!(
            evidence,
            connection,
            "src/storage/exact_review_cleanup_version.sql",
            CleanupVersion,
            id
        );
    }
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_assistance.sql",
        NotesRevision,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_dictation.sql",
        DictationReceipt,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_enrollment.sql",
        VoiceExample,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_enrollment_track.sql",
        VoiceExample,
        id
    );
    audio_plans(connection, id, &mut evidence).await?;
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_audio_intent.sql",
        AudioJournal,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_audio_entry.sql",
        AudioJournal,
        id
    );
    scan!(
        evidence,
        connection,
        "src/storage/exact_review_audio_release.sql",
        AudioJournal,
        id
    );
    cleanup_reviews(connection, id, &mut evidence).await?;

    // Bind the exact inventory and diagnostic classification to the stamp.
    // The broad retention generation is recorded in the report for diagnosis.
    let mut scoped = snapshot.clone();
    scoped.observed_revision.evidence = 0;
    scoped.observed_revision.policy = 0;
    evidence.feed(encode(&scoped)?);
    evidence.feed(encode(&evidence.bindings)?);
    let mut review = ExactContentReview::from_snapshot(
        snapshot,
        scope,
        evidence.stamp.finalize().into(),
        evidence.bindings,
    );
    if review.treatment.source_title == ContentTreatment::ClassifySourceTitle
        && matches!(
            review.inventory.snapshot.recording.source,
            InventorySource::NativeCapture | InventorySource::ArtifactFolder
        )
        && sqlx::query_file_scalar!("src/storage/exact_review_native_source_title.sql", id)
            .fetch_one(connection)
            .await
            .map_err(PersistenceError::new)?
    {
        // The source title and both envelopes already enter the exact stamp.
        review.treatment.source_title = ContentTreatment::Preserve;
    }
    Ok(Some(review))
}

async fn audio_plans(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
    evidence: &mut ReviewEvidence,
) -> Result<(), PersistenceError> {
    let mut rows =
        sqlx::query_file!("src/storage/exact_review_audio_plan.sql", id).fetch(connection);
    evidence.feed(b"audio plans");
    while let Some(row) = rows.try_next().await.map_err(PersistenceError::new)? {
        evidence.feed([1]);
        evidence.feed(&row.id);
        evidence.feed(&row.recording_id);
        evidence.feed(&row.digest);
        evidence.feed(encode(&row.cancelled_at_ms)?);
        evidence.feed(&row.evidence);
        let valid = row.evidence.len() <= 524288
            && decode::<AudioRemovalEvidence>(&row.evidence).is_ok_and(|plan| {
                plan.id == row.id
                    && plan.recording_id == row.recording_id
                    && !plan.tracks.is_empty()
                    && plan.tracks.len() <= MAX_AUDIO_TRACKS_PER_RECORDING
                    && plan
                        .tracks
                        .iter()
                        .map(|track| track.track_id.as_str())
                        .collect::<BTreeSet<_>>()
                        .len()
                        == plan.tracks.len()
                    && plan
                        .computed_digest()
                        .is_ok_and(|digest| digest == row.digest)
                    && (!row.has_intent || row.entries == plan.tracks.len() as i64)
                    && (row.released_at_ms.is_none() || row.complete_releases == row.entries)
            });
        if !valid {
            evidence.issue(ContentBindingIssue::AudioPlan);
        }
    }
    evidence.feed([0]);
    Ok(())
}

async fn cleanup_reviews(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
    evidence: &mut ReviewEvidence,
) -> Result<(), PersistenceError> {
    let mut rows = sqlx::query_file!("src/storage/exact_review_cleanup.sql", id).fetch(connection);
    evidence.feed(b"scratch reviews");
    while let Some(row) = rows.try_next().await.map_err(PersistenceError::new)? {
        evidence.feed([1]);
        evidence.feed(&row.id);
        evidence.feed(&row.updated_at);
        evidence.feed(&row.data);
        evidence.feed(row.bound_count.to_le_bytes());
        evidence.feed(row.foreign_count.to_le_bytes());
        evidence.feed(row.unknown_count.to_le_bytes());
        evidence.feed([u8::from(row.opaque)]);
        if row.bound_count > 0 {
            evidence.bindings.scratch_reviews += 1;
            if row.foreign_count > 0 {
                evidence.issue(ContentBindingIssue::MixedScratchReview);
            }
        }
        let review = (!row.opaque)
            .then(|| decode::<CleanupReview>(&row.data).ok())
            .flatten();
        if let Some(review) = &review
            && row.bound_count > 0
        {
            match review.state {
                CleanupState::Restored => evidence.bindings.restored_scratch_reviews += 1,
                CleanupState::Reviewed => {}
                _ => evidence.issue(ContentBindingIssue::LiveScratchRecovery),
            }
        }
        if row.unknown_count > 0
            || review.is_none_or(|review| !valid_cleanup(&review, &row.id, &row.updated_at))
        {
            evidence.issue(ContentBindingIssue::UnresolvedScratchReview);
        }
    }
    evidence.feed([0]);
    Ok(())
}

pub(super) fn valid_cleanup(review: &CleanupReview, id: &str, updated_at: &str) -> bool {
    let mut paths = BTreeSet::new();
    review.id == id
        && review.updated_at == updated_at
        && uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
        && !review.scope.root.is_empty()
        && !review.scope.database.is_empty()
        && !review.files.is_empty()
        && review.files.len() <= MAX_FILES
        && review
            .computed_digest()
            .is_ok_and(|digest| digest == review.digest)
        && review.files.iter().all(|file| {
            let mut components = file.relative_path.split('/');
            uuid::Uuid::parse_str(&file.run_id).is_ok_and(|uuid| uuid.to_string() == file.run_id)
                && components.next() == Some("models")
                && components.next() == Some("work")
                && components.next() == Some(file.run_id.as_str())
                && components.clone().next().is_some()
                && components.all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0'))
                && paths.insert(&file.relative_path)
        })
}
