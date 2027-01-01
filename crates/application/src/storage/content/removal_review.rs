//! Read-side planning across SQLite evidence and the held owned-file inspection.
mod authorization;
mod bulk_carry;
mod bulk_deletion;
mod bulk_execution;
mod execution;
mod manifest;
mod persistence;
mod recording_deletion;
mod transcript_deletion;
pub use authorization::*;
pub use bulk_carry::*;
pub use bulk_deletion::*;
pub use bulk_execution::*;
pub use execution::*;
pub use persistence::*;
pub use recording_deletion::*;
pub use transcript_deletion::*;

use super::{
    artifact_inventory::LedgerPhase,
    capture_inventory::CaptureInventoryStatus,
    exact_files::*,
    exact_review::{
        ContentBindingIssue, ContentReviewStamp, ContentReviewTreatment, ContentTreatment,
        ExactContentReview,
    },
    inventory::*,
    removal::OwnedAudioScope,
    validate_recording_id,
};
use crate::storage::content::exact_review::ContentReviewFreshness;
use crate::{CapabilityError, PersistenceError};
use jesinia_domain::ValidationError;
use manifest::{ConfirmedFileBinding, ManifestNames};
use serde::Serialize;
use std::{future::Future, pin::Pin, sync::Arc};

pub use manifest::ContentReviewManifest;

#[derive(Clone)]
pub struct ReviewContentRemovalInput {
    pub recording_id: String,
    pub scope: ContentInventoryScope,
    pub library: OwnedAudioScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", content = "detail", rename_all = "snake_case")]
pub enum ContentRemovalReviewBlocker {
    Dependency(InventoryDependency),
    DatabaseBinding(ContentBindingIssue),
    ScopeChanged,
    OwnershipBusy,
    OwnershipUncertain,
    StaleDatabase,
    ChangedFilesOrReferences,
    FileInspectionFailed,
    SourceCoverage(CaptureInventoryStatus),
    ProcessingCoverage,
    ScratchCoverage,
    AudioJournalCoverage,
    AliasedFiles,
    IncompleteAliasProof,
    ManifestLimit,
    ConflictingNames,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentDatabaseRemoval {
    ClearTranscriptAndRebuildSourceEnvelopes,
    RemoveRecordingAndLocalCopies,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentRemovalFence {
    SourceReimport,
    CaptureRecovery,
    TranscriptRestorationAndWorkReplay,
    AutomaticAssistanceReplay,
}

#[derive(Debug, Serialize)]
pub struct ContentRemovalDatabaseImpact {
    pub operation: ContentDatabaseRemoval,
    pub treatment: ContentReviewTreatment,
    pub source: InventorySource,
    pub transcript: TranscriptCopies,
    pub runs: RunCopies,
    pub derived: DerivedCopies,
    pub recognized_import_transcript: bool,
    pub track_rows: u64,
    pub external_locators: u64,
    pub retire_scratch_reviews: u64,
    pub retire_terminal_audio_intents: u64,
    pub retire_audio_reviews: u64,
    pub fences: Vec<ContentRemovalFence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentRemovalOutsideScope {
    UnattributedPlaybackDeliveryAndClipboard,
    ExplicitExportsAndBackups,
    DatabaseSidecars,
}

#[derive(Serialize)]
pub struct ContentRemovalReviewReport {
    pub scope: ContentInventoryScope,
    pub blockers: Vec<ContentRemovalReviewBlocker>,
    pub database: ContentRemovalDatabaseImpact,
    pub preserve_shared: Vec<SharedContentToPreserve>,
    pub outside_scope: Vec<ContentRemovalOutsideScope>,
    pub files: Option<ExactOwnedFileReview>,
    pub manifest: Option<ContentRemovalManifestSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct ContentRemovalManifestSummary {
    pub proposed_files: u64,
    pub proposed_logical_bytes: u64,
    pub preserved_owned_files: u64,
    pub preserved_logical_bytes: u64,
    pub anchored_absences: u64,
    #[serde(default)]
    pub proposed_audio_files: u64,
    #[serde(default)]
    pub proposed_audio_logical_bytes: u64,
}

pub enum ContentRemovalReviewOutcome<T> {
    Blocked(ContentRemovalReviewReport),
    Reviewed {
        report: ContentRemovalReviewReport,
        continuation: T,
    },
}

impl<T> ContentRemovalReviewOutcome<T> {
    pub fn into_report(self) -> ContentRemovalReviewReport {
        match self {
            Self::Blocked(report) | Self::Reviewed { report, .. } => report,
        }
    }
}

/// Borrowed from the worker that owns the complete review and the live guards.
/// The writer in a later slice must revalidate the database stamp in its own unit.
pub struct GuardedContentRemovalReview<'a> {
    manifest: &'a ContentReviewManifest,
    summary: &'a ContentRemovalManifestSummary,
    access: &'a dyn ExactOwnedFileAccess,
    freshness: &'a mut dyn ExactFileFreshness,
}

impl GuardedContentRemovalReview<'_> {
    pub fn manifest(&self) -> &ContentReviewManifest {
        self.manifest
    }

    pub fn summary(&self) -> &ContentRemovalManifestSummary {
        self.summary
    }

    pub async fn scope_is_held(&self) -> Result<bool, CapabilityError> {
        self.access.verify_scope_held().await
    }

    /// Call on the checked writer to close the gap after the alias database pass.
    pub async fn alias_snapshot_unchanged(&mut self) -> Result<bool, PersistenceError> {
        self.freshness.unchanged().await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ReviewContentRemovalError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error("recording not found")]
    NotFound,
    #[error("selected database changed")]
    ScopeChanged,
    #[error("could not read exact recording evidence")]
    Persistence(#[from] PersistenceError),
    #[error("could not complete the guarded review")]
    Worker(#[from] CapabilityError),
}

#[derive(Clone)]
pub struct ContentRemovalReviewPlanner {
    queries: Arc<dyn ExactFileReviewQueries>,
    inspection: Arc<dyn ExactOwnedFileInspection>,
}

impl ContentRemovalReviewPlanner {
    pub fn new(
        queries: Arc<dyn ExactFileReviewQueries>,
        inspection: Arc<dyn ExactOwnedFileInspection>,
    ) -> Self {
        Self {
            queries,
            inspection,
        }
    }

    pub async fn inspect(
        &self,
        input: ReviewContentRemovalInput,
    ) -> Result<ContentRemovalReviewReport, ReviewContentRemovalError> {
        Ok(self
            .with_review(input, |_| Box::pin(async {}))
            .await?
            .into_report())
    }

    /// Read-only preflight for a single-recording deletion that will stop
    /// related processing and discard a pending preview after confirmation.
    /// Planned processing scratch is excluded from the stable file binding and
    /// accounted for separately before the durable guarded save.
    pub(super) async fn inspect_deletion_preflight(
        &self,
        input: ReviewContentRemovalInput,
        inspect_files: bool,
        planned_runs: &std::collections::BTreeSet<String>,
    ) -> Result<ContentRemovalReviewOutcome<Option<ConfirmedFileBinding>>, ReviewContentRemovalError>
    {
        let worker = self.clone();
        let planned_runs = planned_runs.clone();
        tokio::spawn(async move {
            worker
                .deletion_preflight(input, inspect_files, &planned_runs)
                .await
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn deletion_preflight(
        &self,
        input: ReviewContentRemovalInput,
        inspect_files: bool,
        planned_runs: &std::collections::BTreeSet<String>,
    ) -> Result<ContentRemovalReviewOutcome<Option<ConfirmedFileBinding>>, ReviewContentRemovalError>
    {
        if !self
            .queries
            .matches_audio_removal_library(&input.library)
            .await?
        {
            return Err(ReviewContentRemovalError::ScopeChanged);
        }
        let exact = self
            .queries
            .exact_content_review(&input.recording_id, input.scope)
            .await?
            .ok_or(ReviewContentRemovalError::NotFound)?;
        if exact.stamp.recording_id() != input.recording_id
            || exact.stamp.scope() != input.scope
            || exact.inventory.scope != input.scope
            || exact.inventory.snapshot.recording_id != input.recording_id
        {
            return Err(ReviewContentRemovalError::ScopeChanged);
        }
        let mut report = database_report(&exact);
        report.blockers.retain(|blocker| {
            !matches!(
                blocker,
                ContentRemovalReviewBlocker::Dependency(
                    InventoryDependency::RunningProcessing
                        | InventoryDependency::PendingTranscriptDecision
                )
            )
        });
        if !report.blockers.is_empty() {
            return Ok(ContentRemovalReviewOutcome::Blocked(report));
        }
        if !inspect_files {
            return Ok(ContentRemovalReviewOutcome::Reviewed {
                report,
                continuation: None,
            });
        }
        let mut names = ManifestNames::new(input.scope);
        let files = ExactOwnedFileReviewService::new(self.queries.clone(), self.inspection.clone());
        let stable_runs = !planned_runs.is_empty();
        let inspected = if stable_runs {
            files
                .inspect_deletion_stable(
                    &exact.stamp,
                    &input.library,
                    Some(&mut names),
                    planned_runs,
                )
                .await
        } else {
            files
                .inspect_guarded(&exact.stamp, &input.library, Some(&mut names))
                .await
        };
        let held = match inspected {
            Ok(held) => held,
            Err(InspectExactFilesError::Persistence(error)) => return Err(error.into()),
            Err(error) => {
                report.blockers.push(file_error(error));
                return Ok(ContentRemovalReviewOutcome::Blocked(report));
            }
        };
        check_files(&exact, &held.report, &mut report.blockers);
        if let Some(blocker) = names.blocker() {
            report.blockers.push(blocker);
        }
        if !report.blockers.is_empty() {
            report.files = Some(held.report);
            return Ok(ContentRemovalReviewOutcome::Blocked(report));
        }
        if !held.access.verify_scope_held().await? {
            report
                .blockers
                .push(ContentRemovalReviewBlocker::ChangedFilesOrReferences);
            report.files = Some(held.report);
            return Ok(ContentRemovalReviewOutcome::Blocked(report));
        }
        let stable_files =
            ConfirmedFileBinding::new(names.names_snapshot(), held.report.binding.references());
        let (_manifest, summary) = names
            .bind(
                exact.stamp,
                input.library,
                &held.report.binding,
                &report.database,
            )
            .map_err(CapabilityError::new)?;
        report.files = Some(held.report);
        report.manifest = Some(summary);
        Ok(ContentRemovalReviewOutcome::Reviewed {
            report,
            continuation: Some(stable_files),
        })
    }

    /// Runs the continuation only after the exact passes agree and all blockers
    /// clear. The worker retains ownership through the continuation even when
    /// the caller stops awaiting it.
    pub async fn with_review<T, F>(
        &self,
        input: ReviewContentRemovalInput,
        next: F,
    ) -> Result<ContentRemovalReviewOutcome<T>, ReviewContentRemovalError>
    where
        T: Send + 'static,
        F: for<'a> FnOnce(
                GuardedContentRemovalReview<'a>,
            ) -> Pin<Box<dyn Future<Output = T> + Send + 'a>>
            + Send
            + 'static,
    {
        validate_recording_id(&input.recording_id)?;
        let planner = self.clone();
        tokio::spawn(async move { planner.review(input, next).await })
            .await
            .map_err(CapabilityError::new)?
    }

    async fn review<T, F>(
        &self,
        input: ReviewContentRemovalInput,
        next: F,
    ) -> Result<ContentRemovalReviewOutcome<T>, ReviewContentRemovalError>
    where
        F: for<'a> FnOnce(
            GuardedContentRemovalReview<'a>,
        ) -> Pin<Box<dyn Future<Output = T> + Send + 'a>>,
    {
        if !self
            .queries
            .matches_audio_removal_library(&input.library)
            .await?
        {
            return Err(ReviewContentRemovalError::ScopeChanged);
        }
        let exact = self
            .queries
            .exact_content_review(&input.recording_id, input.scope)
            .await?
            .ok_or(ReviewContentRemovalError::NotFound)?;
        if exact.stamp.recording_id() != input.recording_id
            || exact.stamp.scope() != input.scope
            || exact.inventory.scope != input.scope
            || exact.inventory.snapshot.recording_id != input.recording_id
        {
            return Err(ReviewContentRemovalError::ScopeChanged);
        }
        let mut report = database_report(&exact);
        if !report.blockers.is_empty() {
            return Ok(ContentRemovalReviewOutcome::Blocked(report));
        }
        let mut names = ManifestNames::new(input.scope);
        let files = ExactOwnedFileReviewService::new(self.queries.clone(), self.inspection.clone());
        let mut held = match files
            .inspect_guarded(&exact.stamp, &input.library, Some(&mut names))
            .await
        {
            Ok(held) => held,
            Err(InspectExactFilesError::Persistence(error)) => return Err(error.into()),
            Err(error) => {
                report.blockers.push(file_error(error));
                return Ok(ContentRemovalReviewOutcome::Blocked(report));
            }
        };
        check_files(&exact, &held.report, &mut report.blockers);
        if let Some(blocker) = names.blocker() {
            report.blockers.push(blocker);
        }
        if !report.blockers.is_empty() {
            report.files = Some(held.report);
            return Ok(ContentRemovalReviewOutcome::Blocked(report));
        }

        let (manifest, summary) = names
            .bind(
                exact.stamp,
                input.library,
                &held.report.binding,
                &report.database,
            )
            .map_err(CapabilityError::new)?;
        report.files = Some(held.report);
        if !held.access.verify_scope_held().await? {
            report
                .blockers
                .push(ContentRemovalReviewBlocker::ChangedFilesOrReferences);
            return Ok(ContentRemovalReviewOutcome::Blocked(report));
        }
        let continuation = next(GuardedContentRemovalReview {
            manifest: &manifest,
            summary: &summary,
            access: held.access.as_ref(),
            freshness: held.freshness.as_mut(),
        })
        .await;
        report.manifest = Some(summary);
        Ok(ContentRemovalReviewOutcome::Reviewed {
            report,
            continuation,
        })
    }
}

fn database_report(exact: &ExactContentReview) -> ContentRemovalReviewReport {
    use ContentDatabaseRemoval::*;
    use ContentRemovalFence::*;
    use ContentRemovalReviewBlocker::*;
    let inventory = &exact.inventory;
    let snapshot = &inventory.snapshot;
    let whole = inventory.scope == ContentInventoryScope::WholeRecording;
    let mut treatment = exact.treatment.clone();
    if whole && snapshot.tracks.tracks > 0 {
        // These are the local locator rows, including references to external originals.
        treatment.source_locators = ContentTreatment::ReviewForRemoval;
    }
    if treatment.source_title == ContentTreatment::ClassifySourceTitle {
        treatment.source_title = match snapshot.recording.source {
            InventorySource::ExternalFile | InventorySource::DownloadedMedia => {
                ContentTreatment::Preserve
            }
            _ => ContentTreatment::ReplaceWithNeutralTitle,
        };
    }
    let mut blockers: Vec<_> = inventory
        .dependencies
        .iter()
        .copied()
        // Terminal retirement is an explicit obligation of the later writer.
        .filter(|dependency| *dependency != InventoryDependency::TerminalJournalRetirement)
        .map(Dependency)
        .collect();
    let bounded = Dependency(InventoryDependency::BoundedDatabaseCoverage);
    if snapshot.count_lookahead.is_some() && !blockers.contains(&bounded) {
        blockers.push(bounded);
    }
    blockers.extend(exact.bindings.issues.keys().copied().map(DatabaseBinding));
    ContentRemovalReviewReport {
        scope: inventory.scope,
        blockers,
        database: ContentRemovalDatabaseImpact {
            operation: if whole {
                RemoveRecordingAndLocalCopies
            } else {
                ClearTranscriptAndRebuildSourceEnvelopes
            },
            treatment,
            source: snapshot.recording.source,
            transcript: snapshot.transcript.clone(),
            runs: snapshot.runs.clone(),
            derived: snapshot.derived.clone(),
            recognized_import_transcript: snapshot.recording.recognized_transcript_envelope,
            track_rows: snapshot.tracks.tracks,
            external_locators: snapshot.tracks.external_locators,
            retire_scratch_reviews: exact.bindings.scratch_reviews,
            retire_terminal_audio_intents: if whole {
                snapshot.audio_journals.restored_intents + snapshot.audio_journals.released_intents
            } else {
                0
            },
            // Reviewed audio plans may remain usable for corresponding
            // audio-only actions. Their scoped evidence is still stamped.
            retire_audio_reviews: if whole {
                snapshot.audio_journals.reviewed_plans
            } else {
                0
            },
            fences: vec![
                SourceReimport,
                CaptureRecovery,
                TranscriptRestorationAndWorkReplay,
                AutomaticAssistanceReplay,
            ],
        },
        preserve_shared: inventory.preserve_shared.clone(),
        outside_scope: vec![
            ContentRemovalOutsideScope::UnattributedPlaybackDeliveryAndClipboard,
            ContentRemovalOutsideScope::ExplicitExportsAndBackups,
            ContentRemovalOutsideScope::DatabaseSidecars,
        ],
        files: None,
        manifest: None,
    }
}

fn check_files(
    exact: &ExactContentReview,
    files: &ExactOwnedFileReview,
    blockers: &mut Vec<ContentRemovalReviewBlocker>,
) {
    use ContentRemovalReviewBlocker::*;
    let snapshot = &exact.inventory.snapshot;
    let external = files.capture_status == CaptureInventoryStatus::External
        && matches!(
            snapshot.recording.source,
            InventorySource::LegacyCatalog
                | InventorySource::ArtifactFolder
                | InventorySource::ExternalFile
        )
        && snapshot.tracks.saved_locators == snapshot.tracks.external_locators;
    if !(external
        || files.capture_status == CaptureInventoryStatus::Observed && !files.incomplete_capture)
    {
        blockers.push(SourceCoverage(files.capture_status));
    }
    if files.processing.runs != snapshot.runs.runs
        || files.processing.unresolved_runs > 0
        || files.processing.unattributed_entries > 0
    {
        blockers.push(ProcessingCoverage);
    }
    if files.scratch_reviews != exact.bindings.scratch_reviews
        || files.unresolved_scratch_reviews > 0
        || files.mixed_scratch_reviews > 0
        || files.scratch.iter().any(|(phase, evidence)| {
            !matches!(phase, LedgerPhase::Reviewed | LedgerPhase::Restored)
                || evidence.inconsistent_entries > 0
        })
    {
        blockers.push(ScratchCoverage);
    }
    if files.unresolved_journals > 0
        || files.live_journals > 0
        || files.terminal_journals
            != snapshot.audio_journals.restored_intents + snapshot.audio_journals.released_intents
        || files
            .recovery
            .values()
            .map(|evidence| evidence.entries)
            .sum::<u64>()
            != snapshot.audio_journals.recovery_entries
        || files
            .recovery
            .values()
            .any(|evidence| evidence.inconsistent_entries > 0)
    {
        blockers.push(AudioJournalCoverage);
    }
    if files.aliases.conflicting_references > 0 {
        blockers.push(AliasedFiles);
    }
    if !files.aliases.coverage_complete() {
        blockers.push(IncompleteAliasProof);
    }
}

fn file_error(error: InspectExactFilesError) -> ContentRemovalReviewBlocker {
    use ContentRemovalReviewBlocker::*;
    match error {
        InspectExactFilesError::Guard(ExactFileGuardError::ScopeChanged) => ScopeChanged,
        InspectExactFilesError::Guard(ExactFileGuardError::Busy) => OwnershipBusy,
        InspectExactFilesError::Guard(ExactFileGuardError::UncertainOwnership) => {
            OwnershipUncertain
        }
        InspectExactFilesError::Stale => StaleDatabase,
        InspectExactFilesError::ActiveProcessing => {
            Dependency(InventoryDependency::RunningProcessing)
        }
        InspectExactFilesError::Changed => ChangedFilesOrReferences,
        _ => FileInspectionFailed,
    }
}
