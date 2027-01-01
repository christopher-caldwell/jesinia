//! Scoped file evidence for an explicit content review. No transfer capability.
use super::{
    artifact_inventory::{ArtifactNameState, LedgerNamePair, LedgerPhase},
    audio::{AudioPhysicalKey, ContentAudioInventory},
    capture_inventory::{
        CaptureArtifactKind, CaptureArtifactReview, CaptureInventoryAnchor, CaptureInventoryStatus,
    },
    exact_review::{ContentReviewStamp, ExactContentReviewQueries},
    inventory::ContentInventoryScope,
    processing_inventory::{ProcessingArtifactKind, ProcessingArtifactRun},
    removal::{AudioRemovalJournal, OwnedAudioLibraryBinding, OwnedAudioScope},
};
use crate::{CapabilityError, PersistenceError, cleanup::CleanupReview};
use async_trait::async_trait;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
pub(super) mod aliases;
use aliases::AliasTargets;

pub(super) const MAX_REVIEW_NAMES: usize = 16_384;
pub(super) const MAX_REVIEW_PATH_BYTES: usize = 8 * 1024 * 1024;
pub use aliases::{ExactAliasReport, ExactReferenceKind, ExactReferenceName, ExactSavedReference};

pub struct ExactCaptureInput {
    pub anchor: CaptureInventoryAnchor,
    pub audio: ContentAudioInventory,
    pub locators_proven: bool,
    pub managed_metadata: Option<serde_json::Value>,
}

pub struct ExactJournalPage {
    /// None is a durable journal whose structure could not be validated.
    pub journals: Vec<Option<AudioRemovalJournal>>,
    pub next: Option<i64>,
}

pub struct ExactProcessingInput {
    pub run: ProcessingArtifactRun,
    /// Exact original names handled by the stricter cleanup ledger route.
    /// None means ambiguous legacy evidence prevents proving the claim set.
    pub cleanup_claims: Option<BTreeSet<String>>,
}

pub struct ExactScratchInput {
    pub review: CleanupReview,
    pub attribution: ScratchAttribution,
}

#[derive(Debug, Clone, Copy)]
pub enum ScratchAttribution {
    Scoped,
    Mixed,
    Conflicting,
    Unresolved,
}

pub struct ExactFilePage<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

#[async_trait]
pub trait ExactFileInputs: Send {
    fn capture(&self) -> Arc<ExactCaptureInput>;
    fn active_processing(&self) -> bool;
    fn scratch_binding_uncertain(&self) -> bool;
    async fn processing(
        &mut self,
        after: Option<&str>,
    ) -> Result<ExactFilePage<ExactProcessingInput>, PersistenceError>;
    async fn scratch(
        &mut self,
        after: Option<&str>,
    ) -> Result<ExactFilePage<Option<ExactScratchInput>>, PersistenceError>;
    async fn journals(&mut self, after: i64) -> Result<ExactJournalPage, PersistenceError>;
    async fn references(
        &mut self,
        kind: ExactReferenceKind,
        after: Option<&str>,
    ) -> Result<ExactFilePage<ExactSavedReference>, PersistenceError>;
    /// End the snapshot and keep a witness to commits since the observation.
    /// None means a commit already invalidated the observation.
    async fn finish(
        self: Box<Self>,
    ) -> Result<Option<Box<dyn ExactFileFreshness>>, PersistenceError>;
}

#[async_trait]
pub trait ExactFileFreshness: Send + Sync {
    /// Checks the snapshot's connection without reopening its read transaction.
    async fn unchanged(&mut self) -> Result<bool, PersistenceError>;
}

#[async_trait]
pub trait ExactFileReviewQueries: ExactContentReviewQueries + OwnedAudioLibraryBinding {
    /// The starting review, capture anchors, and journal pages are read from
    /// one consistent read-only snapshot. None denotes stale or missing input.
    async fn exact_file_inputs(
        &self,
        expected: &ContentReviewStamp,
    ) -> Result<Option<Box<dyn ExactFileInputs>>, PersistenceError>;
}

/// Internal adapter result, deliberately without Debug or Serialize.
/// Later composition can consume exact page bindings without exposing them.
#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedOwnedName {
    pub relative_path: String,
    pub parent: AudioPhysicalKey,
    pub file: AudioPhysicalKey,
    pub bytes: u64,
    pub modified_ns: i128,
    pub changed_ns: i128,
    pub sha256: String,
}

pub struct ExactNameObservation {
    pub state: ArtifactNameState,
    pub metadata_stamp: [u8; 32],
    pub verified: Option<VerifiedOwnedName>,
    pub absent: Option<AbsentOwnedName>,
}

#[derive(Clone)]
pub struct AbsentOwnedName {
    pub relative_path: String,
    pub existing_parent: AudioPhysicalKey,
    pub missing_component: usize,
}

/// Private view of attributable names for a later alias scan, bound to the
/// selected snapshot and held capabilities for this inspection.
pub enum ExactAliasName<'a> {
    Present(&'a VerifiedOwnedName),
    Absent(&'a AbsentOwnedName),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExactAliasRole {
    Capture(CaptureArtifactKind, CaptureArtifactReview),
    Processing(ProcessingArtifactKind),
    OwnedAudioOriginal(LedgerPhase),
    OwnedAudioStaging(LedgerPhase),
    ScratchOriginal(LedgerPhase),
    ScratchStaging(LedgerPhase),
}

impl ExactAliasRole {
    pub(super) fn preserved_for(self, scope: ContentInventoryScope) -> bool {
        scope == ContentInventoryScope::TranscriptOnly
            && matches!(
                self,
                Self::Capture(
                    _,
                    CaptureArtifactReview::PreserveSourceAudio
                        | CaptureArtifactReview::PreserveSourceMetadata
                ) | Self::OwnedAudioOriginal(_)
                    | Self::OwnedAudioStaging(_)
            )
    }
}

pub struct ExactAliasCandidate<'a> {
    pub role: ExactAliasRole,
    pub name: ExactAliasName<'a>,
    pub ledger_id: Option<&'a str>,
}

#[async_trait]
pub trait ExactAliasObserver: Send {
    /// Consume one bounded group while both the read snapshot and ownership
    /// guards are held. All observations are provisional until inspect returns.
    /// Implementations use the supplied snapshot for additional database reads.
    async fn observe(
        &mut self,
        snapshot: &mut dyn ExactFileInputs,
        names: &[ExactAliasCandidate<'_>],
    ) -> Result<(), CapabilityError>;
}

pub struct ExactProcessingObservation {
    pub namespace_stamp: [u8; 32],
    pub names: Vec<(ProcessingArtifactKind, ExactNameObservation)>,
    pub missing: bool,
    pub unresolved: bool,
    pub unattributed: u64,
}

pub struct ExactScratchObservation {
    pub namespace_stamp: [u8; 32],
    pub phase: LedgerPhase,
    pub entries: Vec<ExactRecoveryObservation>,
    pub unresolved: bool,
    pub mixed: bool,
}

pub struct ExactCaptureObservation {
    pub status: CaptureInventoryStatus,
    pub names: Vec<(
        CaptureArtifactKind,
        CaptureArtifactReview,
        ExactNameObservation,
    )>,
    pub incomplete: bool,
    pub session_stamp: [u8; 32],
}

pub struct ExactRecoveryObservation {
    pub phase: LedgerPhase,
    pub original: ExactNameObservation,
    pub staged: ExactNameObservation,
    pub consistent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExactFilePass {
    VerifyContent,
    RecheckNames,
}

#[derive(Debug, thiserror::Error)]
pub enum ExactFileGuardError {
    #[error("selected physical library changed")]
    ScopeChanged,
    #[error("another worker holds a required storage, capture, model or playback guard")]
    Busy,
    #[error("an existing ownership marker is missing or unsafe")]
    UncertainOwnership,
    #[error("anchored content inspection failed")]
    Files,
}

#[async_trait]
pub trait ExactOwnedFileInspection: Send + Sync {
    async fn acquire(
        &self,
        expected: &OwnedAudioScope,
    ) -> Result<Box<dyn ExactOwnedFileAccess>, ExactFileGuardError>;
}

#[async_trait]
pub trait ExactOwnedFileAccess: Send + Sync {
    async fn capture(
        &self,
        input: Arc<ExactCaptureInput>,
        scope: ContentInventoryScope,
        pass: ExactFilePass,
    ) -> Result<ExactCaptureObservation, CapabilityError>;

    async fn journal(
        &self,
        journal: AudioRemovalJournal,
        input: Arc<ExactCaptureInput>,
        pass: ExactFilePass,
    ) -> Result<Vec<ExactRecoveryObservation>, CapabilityError>;

    async fn processing(
        &self,
        input: ExactProcessingInput,
        pass: ExactFilePass,
    ) -> Result<ExactProcessingObservation, CapabilityError>;

    async fn scratch(
        &self,
        input: ExactScratchInput,
        pass: ExactFilePass,
    ) -> Result<ExactScratchObservation, CapabilityError>;

    async fn verify_scope_held(&self) -> Result<bool, CapabilityError>;

    /// The default is read-only for review adapters without erasure support.
    async fn verify_transcript_files(
        &self,
        _names: &[VerifiedOwnedName],
        _may_be_absent: bool,
    ) -> Result<(), CapabilityError> {
        Err(CapabilityError::message(
            "transcript file erasure is unavailable",
        ))
    }

    async fn erase_transcript_files(
        &self,
        _names: Vec<VerifiedOwnedName>,
        _absent: Vec<AbsentOwnedName>,
    ) -> Result<(), CapabilityError> {
        Err(CapabilityError::message(
            "transcript file erasure is unavailable",
        ))
    }

    /// Metadata only. The result is positional, with None for unresolved names.
    async fn reference_names(
        &self,
        kind: ExactReferenceKind,
        references: &[ExactSavedReference],
    ) -> Result<Vec<Option<ExactReferenceName>>, CapabilityError>;
}

#[derive(Debug, Serialize)]
pub struct ExactCaptureNameReport {
    pub kind: CaptureArtifactKind,
    pub treatment: CaptureArtifactReview,
    pub state: ArtifactNameState,
}

#[derive(Debug, Default, Serialize)]
pub struct ExactRecoveryPhaseReport {
    pub entries: u64,
    pub original: BTreeMap<ArtifactNameState, u64>,
    pub staged: BTreeMap<ArtifactNameState, u64>,
    pub pairs: BTreeMap<LedgerNamePair, u64>,
    pub inconsistent_entries: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct ExactProcessingReport {
    pub runs: u64,
    pub absent_run_directories: u64,
    pub unresolved_runs: u64,
    pub unattributed_entries: u64,
    pub names: BTreeMap<ProcessingArtifactKind, BTreeMap<ArtifactNameState, u64>>,
}

/// Private content binding to both scope selectors. This is evidence only.
pub struct ExactOwnedFileBinding {
    digest: [u8; 32],
    /// The same evidence before the library-wide references were mixed in.
    target: [u8; 32],
    references: Arc<ReferenceEvidence>,
}

/// Every saved reference seen, by kind, owner and path, with its file stamp.
pub(super) type ReferenceEvidence = BTreeMap<(u8, String, Option<String>), Option<[u8; 32]>>;

impl ExactOwnedFileBinding {
    pub fn matches(&self, other: &Self) -> bool {
        self.digest == other.digest
    }

    pub(super) fn bytes(&self) -> &[u8; 32] {
        &self.digest
    }

    pub(super) fn target(&self) -> &[u8; 32] {
        &self.target
    }

    pub(super) fn references(&self) -> Arc<ReferenceEvidence> {
        self.references.clone()
    }
}

#[derive(Serialize)]
pub struct ExactOwnedFileReview {
    pub scope: ContentInventoryScope,
    pub capture_status: CaptureInventoryStatus,
    pub capture_names: Vec<ExactCaptureNameReport>,
    pub incomplete_capture: bool,
    pub recovery: BTreeMap<LedgerPhase, ExactRecoveryPhaseReport>,
    pub unresolved_journals: u64,
    pub processing: ExactProcessingReport,
    pub scratch: BTreeMap<LedgerPhase, ExactRecoveryPhaseReport>,
    pub scratch_reviews: u64,
    pub unresolved_scratch_reviews: u64,
    pub mixed_scratch_reviews: u64,
    pub live_journals: u64,
    pub terminal_journals: u64,
    pub aliases: ExactAliasReport,
    /// Observational only. The scoped report and alias blockers still apply.
    #[serde(skip)]
    pub binding: ExactOwnedFileBinding,
}

#[derive(Debug, thiserror::Error)]
pub enum InspectExactFilesError {
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Guard(#[from] ExactFileGuardError),
    #[error("reviewed database evidence changed")]
    Stale,
    #[error("a scoped processing run is active")]
    ActiveProcessing,
    #[error("a reviewed file name or its guarded scope changed")]
    Changed,
    #[error("anchored content inspection failed")]
    Files,
}

pub struct ExactOwnedFileReviewService {
    queries: Arc<dyn ExactFileReviewQueries>,
    inspection: Arc<dyn ExactOwnedFileInspection>,
}

pub(super) struct HeldExactFileReview {
    pub report: ExactOwnedFileReview,
    pub access: Box<dyn ExactOwnedFileAccess>,
    pub freshness: Box<dyn ExactFileFreshness>,
}

impl ExactOwnedFileReviewService {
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
        expected: &ContentReviewStamp,
        library: &OwnedAudioScope,
    ) -> Result<ExactOwnedFileReview, InspectExactFilesError> {
        Ok(self.inspect_guarded(expected, library, None).await?.report)
    }

    pub async fn inspect_with_alias_observer(
        &self,
        expected: &ContentReviewStamp,
        library: &OwnedAudioScope,
        observer: &mut dyn ExactAliasObserver,
    ) -> Result<ExactOwnedFileReview, InspectExactFilesError> {
        Ok(self
            .inspect_guarded(expected, library, Some(observer))
            .await?
            .report)
    }

    pub(super) async fn inspect_guarded(
        &self,
        expected: &ContentReviewStamp,
        library: &OwnedAudioScope,
        observer: Option<&mut dyn ExactAliasObserver>,
    ) -> Result<HeldExactFileReview, InspectExactFilesError> {
        self.inspect_guarded_mode(expected, library, observer, None)
            .await
    }

    /// Stable original audio and references for a deletion review while
    /// planned processing runs may still own changing scratch files. Those
    /// runs are counted for coverage but their scratch names are deferred to
    /// the final guarded review after they stop.
    pub(super) async fn inspect_deletion_stable(
        &self,
        expected: &ContentReviewStamp,
        library: &OwnedAudioScope,
        observer: Option<&mut dyn ExactAliasObserver>,
        planned_runs: &BTreeSet<String>,
    ) -> Result<HeldExactFileReview, InspectExactFilesError> {
        self.inspect_guarded_mode(expected, library, observer, Some(planned_runs))
            .await
    }

    async fn inspect_guarded_mode(
        &self,
        expected: &ContentReviewStamp,
        library: &OwnedAudioScope,
        mut observer: Option<&mut dyn ExactAliasObserver>,
        planned_runs: Option<&BTreeSet<String>>,
    ) -> Result<HeldExactFileReview, InspectExactFilesError> {
        use InspectExactFilesError::*;
        if !self.queries.matches_audio_removal_library(library).await? {
            return Err(ExactFileGuardError::ScopeChanged.into());
        }
        let access = self.inspection.acquire(library).await?;
        let mut snapshot = self
            .queries
            .exact_file_inputs(expected)
            .await?
            .ok_or(Stale)?;
        if planned_runs.is_none() && snapshot.active_processing() {
            return Err(ActiveProcessing);
        }
        let input = snapshot.capture();
        let scope = expected.scope();
        let mut targets = AliasTargets::new(library, &input, scope);
        let mut reference_pass = None;
        let mut first = PassEvidence::new(scope, expected, library)?;
        let mut second = PassEvidence::new(scope, expected, library)?;
        let stable_active = planned_runs.is_some();
        for (pass, observed) in [
            (ExactFilePass::VerifyContent, &mut first),
            (ExactFilePass::RecheckNames, &mut second),
        ] {
            if pass == ExactFilePass::RecheckNames {
                if !stable_active {
                    if snapshot.finish().await?.is_none() {
                        return Err(Stale);
                    }
                    snapshot = self
                        .queries
                        .exact_file_inputs(expected)
                        .await?
                        .ok_or(Stale)?;
                }
                let references = targets
                    .scan(snapshot.as_mut(), access.as_ref(), expected.recording_id())
                    .await?;
                if reference_pass.as_ref() != Some(&references) {
                    return Err(Changed);
                }
            }
            let capture = access
                .capture(input.clone(), scope, pass)
                .await
                .map_err(|_| Files)?;
            visit_names(
                &mut observer,
                snapshot.as_mut(),
                (pass, &mut targets, None),
                capture.names.iter().map(|(kind, treatment, name)| {
                    (ExactAliasRole::Capture(*kind, *treatment), name)
                }),
            )
            .await?;
            observed.capture(capture);
            let mut after = 0;
            loop {
                let page = snapshot.journals(after).await?;
                for journal in page.journals {
                    let Some(journal) = journal else {
                        observed.report.unresolved_journals += 1;
                        continue;
                    };
                    observed.journal_header(&journal);
                    let id = journal.evidence.id.clone();
                    let entries = access
                        .journal(journal, input.clone(), pass)
                        .await
                        .map_err(|_| Files)?;
                    visit_names(
                        &mut observer,
                        snapshot.as_mut(),
                        (pass, &mut targets, Some(&id)),
                        pair_names(&entries, false),
                    )
                    .await?;
                    for entry in entries {
                        observed.recovery(entry, false);
                    }
                }
                let Some(next) = page.next else { break };
                after = next;
            }
            let mut after = None;
            loop {
                let page = snapshot.processing(after.as_deref()).await?;
                for run in page.items {
                    if planned_runs.is_some_and(|planned| planned.contains(&run.run.id)) {
                        if pass == ExactFilePass::VerifyContent {
                            observed.skipped_processing();
                        }
                        continue;
                    }
                    if run.run.active {
                        return Err(ActiveProcessing);
                    }
                    observed.frame_id(&run.run.id);
                    let work = access.processing(run, pass).await.map_err(|_| Files)?;
                    visit_names(
                        &mut observer,
                        snapshot.as_mut(),
                        (pass, &mut targets, None),
                        work.names
                            .iter()
                            .map(|(kind, name)| (ExactAliasRole::Processing(*kind), name)),
                    )
                    .await?;
                    observed.processing(work);
                }
                let Some(next) = page.next else { break };
                after = Some(next);
            }
            let mut after = None;
            loop {
                let page = snapshot.scratch(after.as_deref()).await?;
                for ledger in page.items {
                    let Some(ledger) = ledger else {
                        observed.report.unresolved_scratch_reviews += 1;
                        continue;
                    };
                    let id = ledger.review.id.clone();
                    observed.report.scratch_reviews += 1;
                    observed.frame_id(&id);
                    let scratch = access.scratch(ledger, pass).await.map_err(|_| Files)?;
                    observed.names.update(scratch.namespace_stamp);
                    observed.content.update(scratch.namespace_stamp);
                    observed.report.mixed_scratch_reviews += u64::from(scratch.mixed);
                    observed.report.unresolved_scratch_reviews += u64::from(scratch.unresolved);
                    if !scratch.unresolved {
                        visit_names(
                            &mut observer,
                            snapshot.as_mut(),
                            (pass, &mut targets, Some(&id)),
                            pair_names(&scratch.entries, true),
                        )
                        .await?;
                    }
                    for entry in scratch.entries {
                        observed.recovery(entry, true);
                    }
                }
                let Some(next) = page.next else { break };
                after = Some(next);
            }
            if pass == ExactFilePass::VerifyContent {
                reference_pass = Some(
                    targets
                        .scan(snapshot.as_mut(), access.as_ref(), expected.recording_id())
                        .await?,
                );
            }
        }
        let freshness = snapshot.finish().await?;
        if !stable_active && freshness.is_none() {
            return Err(Stale);
        }
        if first.names.finalize() != second.names.finalize()
            || !access.verify_scope_held().await.map_err(|_| Files)?
            || !self.queries.matches_audio_removal_library(library).await?
        {
            return Err(Changed);
        }
        let target = first.content.clone().finalize().into();
        let mut references = ReferenceEvidence::new();
        if let Some((aliases, stamp, seen)) = reference_pass {
            first.content.update(stamp);
            first.report.aliases = aliases;
            references = seen;
        }
        first.report.binding = ExactOwnedFileBinding {
            digest: first.content.finalize().into(),
            target,
            references: Arc::new(references),
        };
        Ok(HeldExactFileReview {
            report: first.report,
            access,
            freshness,
        })
    }
}

struct PassEvidence {
    names: Sha256,
    content: Sha256,
    report: ExactOwnedFileReview,
}

impl PassEvidence {
    fn new(
        scope: ContentInventoryScope,
        expected: &ContentReviewStamp,
        library: &OwnedAudioScope,
    ) -> Result<Self, PersistenceError> {
        let mut content = Sha256::new();
        content.update(b"parakeet:exact-owned-names:v3");
        frame(
            &mut content,
            &serde_json::to_vec(&(expected, library)).map_err(PersistenceError::new)?,
        );
        Ok(Self {
            names: Sha256::new(),
            content,
            report: ExactOwnedFileReview {
                scope,
                capture_status: CaptureInventoryStatus::Uncertain,
                capture_names: Vec::new(),
                incomplete_capture: true,
                recovery: BTreeMap::new(),
                unresolved_journals: 0,
                processing: ExactProcessingReport::default(),
                scratch: BTreeMap::new(),
                scratch_reviews: 0,
                unresolved_scratch_reviews: 0,
                mixed_scratch_reviews: 0,
                live_journals: 0,
                terminal_journals: 0,
                aliases: ExactAliasReport::default(),
                binding: ExactOwnedFileBinding {
                    digest: [0; 32],
                    target: [0; 32],
                    references: Arc::default(),
                },
            },
        })
    }

    fn capture(&mut self, observed: ExactCaptureObservation) {
        self.names.update(observed.session_stamp);
        self.content.update(observed.session_stamp);
        self.report.capture_status = observed.status;
        self.report.incomplete_capture = observed.incomplete;
        for (kind, treatment, name) in observed.names {
            self.report.capture_names.push(ExactCaptureNameReport {
                kind,
                treatment,
                state: name.state,
            });
            self.name(name);
        }
    }

    fn journal_header(&mut self, journal: &AudioRemovalJournal) {
        self.frame_id(&journal.evidence.id);
        if journal.restored_at_ms.is_some() || journal.released_at_ms.is_some() {
            self.report.terminal_journals += 1;
        } else {
            self.report.live_journals += 1;
        }
    }

    fn frame_id(&mut self, id: &str) {
        frame(&mut self.names, id.as_bytes());
        frame(&mut self.content, id.as_bytes());
    }

    fn skipped_processing(&mut self) {
        self.report.processing.runs += 1;
    }

    fn processing(&mut self, observed: ExactProcessingObservation) {
        self.names.update(observed.namespace_stamp);
        self.content.update(observed.namespace_stamp);
        self.report.processing.runs += 1;
        self.report.processing.absent_run_directories += u64::from(observed.missing);
        self.report.processing.unresolved_runs += u64::from(observed.unresolved);
        self.report.processing.unattributed_entries += observed.unattributed;
        for (kind, name) in observed.names {
            *self
                .report
                .processing
                .names
                .entry(kind)
                .or_default()
                .entry(name.state)
                .or_default() += 1;
            self.name(name);
        }
    }

    fn recovery(&mut self, observed: ExactRecoveryObservation, scratch: bool) {
        let reports = if scratch {
            &mut self.report.scratch
        } else {
            &mut self.report.recovery
        };
        let phase = reports.entry(observed.phase).or_default();
        let original = observed.original.state;
        let staged = observed.staged.state;
        phase.entries += 1;
        *phase.original.entry(original).or_default() += 1;
        *phase.staged.entry(staged).or_default() += 1;
        *phase.pairs.entry(pair(original, staged)).or_default() += 1;
        phase.inconsistent_entries += u64::from(!observed.consistent);
        self.name(observed.original);
        self.name(observed.staged);
    }

    fn name(&mut self, name: ExactNameObservation) {
        self.names.update(name.metadata_stamp);
        self.content.update(name.metadata_stamp);
        if let Some(file) = name.verified {
            self.content.update([1]);
            frame(&mut self.content, file.relative_path.as_bytes());
            for number in [
                file.parent.device,
                file.parent.inode,
                file.file.device,
                file.file.inode,
                file.bytes,
            ] {
                self.content.update(number.to_le_bytes());
            }
            self.content.update(file.modified_ns.to_le_bytes());
            self.content.update(file.changed_ns.to_le_bytes());
            frame(&mut self.content, file.sha256.as_bytes());
        } else {
            self.content.update([0]);
        }
    }
}

async fn visit_names<'a>(
    observer: &mut Option<&mut dyn ExactAliasObserver>,
    snapshot: &mut dyn ExactFileInputs,
    (pass, targets, ledger): (ExactFilePass, &mut AliasTargets<'_>, Option<&str>),
    names: impl Iterator<Item = (ExactAliasRole, &'a ExactNameObservation)>,
) -> Result<(), InspectExactFilesError> {
    if pass == ExactFilePass::VerifyContent {
        let candidates = names
            .filter_map(|(role, name)| {
                let name = name
                    .verified
                    .as_ref()
                    .map(ExactAliasName::Present)
                    .or_else(|| name.absent.as_ref().map(ExactAliasName::Absent))?;
                Some(ExactAliasCandidate {
                    role,
                    name,
                    ledger_id: ledger,
                })
            })
            .collect::<Vec<_>>();
        targets.add(&candidates);
        if !candidates.is_empty()
            && let Some(observer) = observer.as_deref_mut()
        {
            observer
                .observe(snapshot, &candidates)
                .await
                .map_err(|_| InspectExactFilesError::Files)?;
        }
    }
    Ok(())
}

fn pair_names(
    entries: &[ExactRecoveryObservation],
    scratch: bool,
) -> impl Iterator<Item = (ExactAliasRole, &ExactNameObservation)> {
    entries
        .iter()
        .filter(|entry| {
            matches!(
                pair(entry.original.state, entry.staged.state),
                LedgerNamePair::OriginalOnly
                    | LedgerNamePair::StagedOnly
                    | LedgerNamePair::BothAbsent
            )
        })
        .flat_map(move |entry| {
            let (original, staged) = if scratch {
                (
                    ExactAliasRole::ScratchOriginal(entry.phase),
                    ExactAliasRole::ScratchStaging(entry.phase),
                )
            } else {
                (
                    ExactAliasRole::OwnedAudioOriginal(entry.phase),
                    ExactAliasRole::OwnedAudioStaging(entry.phase),
                )
            };
            [(original, &entry.original), (staged, &entry.staged)]
        })
}

fn frame(digest: &mut Sha256, bytes: &[u8]) {
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

fn pair(original: ArtifactNameState, staged: ArtifactNameState) -> LedgerNamePair {
    use ArtifactNameState::*;
    match (original, staged) {
        (Verified, Absent) => LedgerNamePair::OriginalOnly,
        (Absent, Verified) => LedgerNamePair::StagedOnly,
        (Absent, Absent) => LedgerNamePair::BothAbsent,
        (
            Verified | PresentUnverified | Conflict | SymbolicLink | Shared | Changed,
            Verified | PresentUnverified | Conflict | SymbolicLink | Shared | Changed,
        ) => LedgerNamePair::BothOccupied,
        _ => LedgerNamePair::Unresolved,
    }
}
