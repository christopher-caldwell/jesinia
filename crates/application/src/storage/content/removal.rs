//! Evidence for an explicit, recording-wide audio removal review.
use super::{audio::*, evidence::*, preview::*};
use crate::{CapabilityError, PersistenceError, new_id};
use async_trait::async_trait;
use parakeet_domain::ValidationError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, sync::Arc};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedAudioScope {
    pub canonical_root: String,
    pub root_identity: AudioPhysicalKey,
    pub canonical_database: String,
    pub database_identity: AudioPhysicalKey,
}

#[async_trait]
pub trait OwnedAudioScopeInspection: Send + Sync {
    async fn owned_audio_scope(&self) -> Result<OwnedAudioScope, CapabilityError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRemovalIntent {
    ManualRemoveRecordingAudio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewedOwnedAudioTrack {
    pub track_id: String,
    pub saved_path: String,
    pub identity: AudioPhysicalKey,
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub modified_ns: i128,
    pub changed_ns: i128,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRemovalEvidence {
    pub id: String,
    pub intent: AudioRemovalIntent,
    pub scope: OwnedAudioScope,
    pub recording_id: String,
    pub revision: ContentFactsRevision,
    pub reviewed_at_ms: i64,
    pub work: ContentWorkEvidence,
    pub current_revision: Option<i64>,
    /// Exact run scope for the successful idle observation. Both activity
    /// probes and the database dependency read must clear before persistence.
    pub processing_run_ids: Vec<String>,
    /// All saved tracks in the recording, each exclusively owned and referenced.
    pub tracks: Vec<ReviewedOwnedAudioTrack>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRemovalPlan {
    pub evidence: AudioRemovalEvidence,
    pub digest: String,
    pub state: AudioRemovalPlanState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AudioRemovalPlanState {
    Reviewed,
    Restored { at_ms: i64 },
    Settled { at_ms: i64 },
    Cancelled { at_ms: i64 },
    Reserved,
    CompetingIntent,
}

impl AudioRemovalEvidence {
    pub fn computed_digest(&self) -> Result<String, serde_json::Error> {
        let mut digest = Sha256::new();
        digest.update(b"parakeet owned audio review v1\0");
        digest.update(serde_json::to_vec(self)?);
        Ok(format!("{:x}", digest.finalize()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum OwnedAudioBlocker {
    RecordingProtected,
    UnverifiedWork,
    TrackInventoryIncomplete,
    Content { blocker: ContentPreviewBlocker },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioRemovalTrackReport {
    pub reference: ContentAudioReference,
    /// None when recording-level protections prevented filesystem inspection.
    /// A verified track here does not authorize removing it separately.
    pub observation: Option<AudioTrackObservation>,
    pub blockers: BTreeSet<ContentPreviewBlocker>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockedAudioRemoval {
    pub recording_id: String,
    pub intent: AudioRemovalIntent,
    pub revision: ContentFactsRevision,
    pub work: ContentWorkEvidence,
    pub blockers: Vec<OwnedAudioBlocker>,
    pub tracks: Vec<AudioRemovalTrackReport>,
}

#[derive(Debug)]
pub enum ReviewOwnedAudioOutcome {
    Reviewed(AudioRemovalPlan),
    Blocked(BlockedAudioRemoval),
}

#[derive(Debug)]
pub enum AudioRemovalFreshness {
    MatchesObservation,
    Restored,
    Settled,
    Cancelled,
    Reserved,
    CompetingIntent,
    ScopeChanged,
    StaleRevision {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
    Blocked(BlockedAudioRemoval),
    ChangedTargets,
}

#[async_trait]
pub trait AudioRemovalPlanQueries: Send + Sync {
    async fn audio_removal_plan(
        &self,
        id: &str,
    ) -> Result<Option<AudioRemovalPlan>, PersistenceError>;
}

#[derive(Debug)]
pub enum InsertAudioRemovalPlan {
    Inserted,
    Reserved,
    Stale(ContentFactsRevision),
}

#[async_trait]
pub trait AudioRemovalPlanWrites: Send + Sync {
    async fn insert_audio_removal_plan(
        &self,
        plan: &AudioRemovalPlan,
    ) -> Result<InsertAudioRemovalPlan, PersistenceError>;

    async fn cancel_audio_removal_plan(
        &self,
        id: &str,
        at_ms: i64,
    ) -> Result<Option<AudioRemovalPlan>, PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum ReviewOwnedAudioError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Inspection(#[from] CapabilityError),
    #[error("recording was not found")]
    NotFound,
    #[error("an audio removal intent has already been committed for the recording")]
    Reserved,
    #[error("selected storage root or library changed during review")]
    ScopeChanged,
    #[error("content settings or recording evidence changed during review")]
    Stale {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ReadAudioRemovalPlanError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("audio removal plan was not found")]
    NotFound,
}

#[derive(Debug, thiserror::Error)]
pub enum CancelAudioRemovalPlanError {
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("audio removal plan was not found")]
    NotFound,
    #[error("an audio removal intent has already been committed for the recording")]
    Reserved,
}

#[derive(Debug, thiserror::Error)]
pub enum CheckAudioRemovalPlanError {
    #[error(transparent)]
    Read(#[from] ReadAudioRemovalPlanError),
    #[error(transparent)]
    Observation(#[from] ReviewOwnedAudioError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
}

pub struct AudioRemovalReviewService {
    observer: AudioRemovalObserver,
    activity: Arc<dyn ContentActivityInspection>,
    scope: Arc<dyn OwnedAudioScopeInspection>,
    queries: Arc<dyn AudioRemovalPlanQueries>,
    writes: Arc<dyn AudioRemovalPlanWrites>,
}

struct AudioRemovalObserver {
    facts: Arc<dyn RecordingContentFactsQueries>,
    audio: ContentAudioService,
    dependencies: Arc<dyn ContentPreviewQueries>,
}

#[derive(Clone, Copy)]
enum ObservationActivity<'a> {
    Probe(&'a dyn ContentActivityInspection),
    Locked(&'a [String]),
}

struct ReviewObservation {
    report: BlockedAudioRemoval,
    // Populated only after complete and exclusive proof for every track.
    files: Option<Vec<ReviewedOwnedAudioTrack>>,
    processing_run_ids: Vec<String>,
    current_revision: Option<i64>,
}

impl AudioRemovalReviewService {
    pub fn new(
        facts: Arc<dyn RecordingContentFactsQueries>,
        audio: ContentAudioService,
        dependencies: Arc<dyn ContentPreviewQueries>,
        activity: Arc<dyn ContentActivityInspection>,
        scope: Arc<dyn OwnedAudioScopeInspection>,
        queries: Arc<dyn AudioRemovalPlanQueries>,
        writes: Arc<dyn AudioRemovalPlanWrites>,
    ) -> Self {
        Self {
            observer: AudioRemovalObserver {
                facts,
                audio,
                dependencies,
            },
            activity,
            scope,
            queries,
            writes,
        }
    }

    pub async fn review(
        &self,
        recording_id: &str,
        now_ms: i64,
    ) -> Result<ReviewOwnedAudioOutcome, ReviewOwnedAudioError> {
        self.review_in_mode(
            recording_id,
            now_ms,
            ContentAudioInspectionMode::ManualRecordingReview,
        )
        .await
    }

    pub(super) async fn review_in_mode(
        &self,
        recording_id: &str,
        now_ms: i64,
        mode: ContentAudioInspectionMode,
    ) -> Result<ReviewOwnedAudioOutcome, ReviewOwnedAudioError> {
        if recording_id.trim().is_empty() || now_ms < 0 {
            return Err(
                ValidationError("a recording ID and valid Unix clock are required".into()).into(),
            );
        }
        let scope = self.scope.owned_audio_scope().await?;
        let observed = self
            .observer
            .observe(
                recording_id,
                now_ms,
                None,
                ObservationActivity::Probe(&*self.activity),
                mode,
            )
            .await?;
        if self.scope.owned_audio_scope().await? != scope {
            return Err(ReviewOwnedAudioError::ScopeChanged);
        }
        let Some(tracks) = observed.files else {
            return Ok(ReviewOwnedAudioOutcome::Blocked(observed.report));
        };
        let evidence = AudioRemovalEvidence {
            id: new_id(),
            intent: observed.report.intent,
            scope,
            recording_id: observed.report.recording_id,
            revision: observed.report.revision,
            reviewed_at_ms: now_ms,
            work: observed.report.work,
            current_revision: observed.current_revision,
            processing_run_ids: observed.processing_run_ids,
            tracks,
        };
        let plan = AudioRemovalPlan {
            digest: evidence.computed_digest().map_err(PersistenceError::new)?,
            evidence,
            state: AudioRemovalPlanState::Reviewed,
        };
        match self.writes.insert_audio_removal_plan(&plan).await? {
            InsertAudioRemovalPlan::Inserted => Ok(ReviewOwnedAudioOutcome::Reviewed(plan)),
            InsertAudioRemovalPlan::Reserved => Err(ReviewOwnedAudioError::Reserved),
            InsertAudioRemovalPlan::Stale(actual) => Err(ReviewOwnedAudioError::Stale {
                expected: plan.evidence.revision,
                actual,
            }),
        }
    }

    pub async fn show(&self, id: &str) -> Result<AudioRemovalPlan, ReadAudioRemovalPlanError> {
        validate_plan_id(id)?;
        self.queries
            .audio_removal_plan(id)
            .await?
            .ok_or(ReadAudioRemovalPlanError::NotFound)
    }

    pub async fn cancel(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<AudioRemovalPlan, CancelAudioRemovalPlanError> {
        validate_plan_id(id)?;
        if now_ms < 0 {
            return Err(ValidationError("a valid Unix clock is required".into()).into());
        }
        let plan = self
            .writes
            .cancel_audio_removal_plan(id, now_ms)
            .await?
            .ok_or(CancelAudioRemovalPlanError::NotFound)?;
        if matches!(
            plan.state,
            AudioRemovalPlanState::Reserved
                | AudioRemovalPlanState::CompetingIntent
                | AudioRemovalPlanState::Settled { .. }
        ) {
            return Err(CancelAudioRemovalPlanError::Reserved);
        }
        Ok(plan)
    }

    /// Advisory comparison only. Execution must acquire its own locks and
    /// revalidate under them before staging, even after a matching observation.
    pub async fn check(
        &self,
        id: &str,
    ) -> Result<AudioRemovalFreshness, CheckAudioRemovalPlanError> {
        let plan = self.show(id).await?;
        if let Some(closed) = closed_review(plan.state) {
            return Ok(closed);
        }
        let evidence = plan.evidence;
        if self
            .scope
            .owned_audio_scope()
            .await
            .map_err(ReviewOwnedAudioError::from)?
            != evidence.scope
        {
            return Ok(AudioRemovalFreshness::ScopeChanged);
        }
        let observed = match self
            .observer
            .observe(
                &evidence.recording_id,
                evidence.reviewed_at_ms,
                Some(evidence.revision),
                ObservationActivity::Probe(&*self.activity),
                ContentAudioInspectionMode::ManualRecordingReview,
            )
            .await
        {
            Ok(observed) => observed,
            Err(ReviewOwnedAudioError::Stale { expected, actual }) => {
                return Ok(AudioRemovalFreshness::StaleRevision { expected, actual });
            }
            Err(error) => return Err(error.into()),
        };
        if self
            .scope
            .owned_audio_scope()
            .await
            .map_err(ReviewOwnedAudioError::from)?
            != evidence.scope
        {
            return Ok(AudioRemovalFreshness::ScopeChanged);
        }
        if let Some(closed) = closed_review(self.show(id).await?.state) {
            return Ok(closed);
        }
        let actual = self.observer.audio.current_revision().await?;
        if actual != evidence.revision {
            return Ok(AudioRemovalFreshness::StaleRevision {
                expected: evidence.revision,
                actual,
            });
        }
        let Some(files) = observed.files else {
            return Ok(AudioRemovalFreshness::Blocked(observed.report));
        };
        Ok(
            if files == evidence.tracks
                && observed.report.work == evidence.work
                && observed.current_revision == evidence.current_revision
                && observed.processing_run_ids == evidence.processing_run_ids
            {
                AudioRemovalFreshness::MatchesObservation
            } else {
                AudioRemovalFreshness::ChangedTargets
            },
        )
    }
}

impl AudioRemovalObserver {
    async fn observe(
        &self,
        id: &str,
        now_ms: i64,
        expected: Option<ContentFactsRevision>,
        activity: ObservationActivity<'_>,
        mode: ContentAudioInspectionMode,
    ) -> Result<ReviewObservation, ReviewOwnedAudioError> {
        let mut snapshot = match self.facts.recording_content_facts(id, expected).await? {
            ReadContentFactsSnapshot::Observed(snapshot) => snapshot,
            ReadContentFactsSnapshot::Stale { expected, actual } => {
                return Err(ReviewOwnedAudioError::Stale { expected, actual });
            }
        };
        let Some(recording) = snapshot.recordings.pop() else {
            return Err(ReviewOwnedAudioError::NotFound);
        };
        let facts = recording.evaluate(&snapshot.saved_policy, now_ms);
        if facts.recording_id != id || !snapshot.recordings.is_empty() || snapshot.has_more {
            return Err(incomplete("audio review received a mismatched recording"));
        }
        let revision = snapshot.revision;
        let ids = vec![id.to_owned()];
        let inventory = self
            .audio
            .inventory(&ids, revision)
            .await
            .map_err(audio_error)?;
        let mut report = BlockedAudioRemoval {
            recording_id: id.to_owned(),
            intent: AudioRemovalIntent::ManualRemoveRecordingAudio,
            revision,
            work: facts.work,
            blockers: Vec::new(),
            tracks: inventory
                .targets
                .iter()
                .map(|track| AudioRemovalTrackReport {
                    reference: track.reference.clone(),
                    observation: None,
                    blockers: BTreeSet::new(),
                })
                .collect(),
        };
        report
            .tracks
            .sort_by(|a, b| a.reference.track_id.cmp(&b.reference.track_id));
        if facts.protected {
            report.blockers.push(OwnedAudioBlocker::RecordingProtected);
        }
        if !matches!(
            report.work,
            ContentWorkEvidence::VerifiedTranscription { .. }
                | ContentWorkEvidence::ConfirmedDelivery { .. }
                | ContentWorkEvidence::TranscriptIntentionallyDeleted
        ) {
            report.blockers.push(OwnedAudioBlocker::UnverifiedWork);
        }
        if !inventory.truncated_recordings.is_empty() {
            report
                .blockers
                .push(OwnedAudioBlocker::TrackInventoryIncomplete);
        }
        let mut common = BTreeSet::new();
        if inventory.targets.is_empty() {
            common.insert(ContentPreviewBlocker::NoSavedAudio);
        }

        let subjects = [ContentDependencySubject {
            recording_id: id.into(),
            inspect_transcript: false,
        }];
        let dep = match self
            .dependencies
            .content_dependencies(&subjects, revision)
            .await?
        {
            ReadContentDependencies::Observed(mut rows)
                if rows.len() == 1 && rows[0].recording_id == id =>
            {
                rows.pop()
                    .ok_or_else(|| incomplete("missing audio review dependencies"))?
            }
            ReadContentDependencies::Observed(_) => {
                return Err(incomplete("mismatched audio review dependencies"));
            }
            ReadContentDependencies::Stale(actual) => {
                return Err(ReviewOwnedAudioError::Stale {
                    expected: revision,
                    actual,
                });
            }
        };
        common.extend(common_dependency_blockers(&dep));
        if dep.unfinished_assistance {
            common.insert(ContentPreviewBlocker::UnfinishedAssistance);
        }
        let mut run_ids = dep.processing_run_ids;
        run_ids.sort_unstable();
        let mut files = None;
        if report.blockers.is_empty() && common.is_empty() {
            let subject = ContentActivitySubject {
                recording_id: id.into(),
                processing_run_ids: run_ids.clone(),
            };
            activity.verify(&subject, &mut common).await?;
            if common.is_empty() {
                let page = self
                    .audio
                    .inspect_inventory(ids, revision, now_ms, inventory, mode)
                    .await
                    .map_err(audio_error)?;
                activity.verify(&subject, &mut common).await?;
                files = assess_recording(&page, &mut report, &mut common)?;
            }
        }
        let actual = self.audio.current_revision().await?;
        if actual != revision {
            return Err(ReviewOwnedAudioError::Stale {
                expected: revision,
                actual,
            });
        }
        report.blockers.extend(
            common
                .into_iter()
                .map(|blocker| OwnedAudioBlocker::Content { blocker }),
        );
        Ok(ReviewObservation {
            report,
            files,
            current_revision: facts.current_revision,
            processing_run_ids: run_ids,
        })
    }
}

impl ObservationActivity<'_> {
    async fn verify(
        self,
        subject: &ContentActivitySubject,
        blockers: &mut BTreeSet<ContentPreviewBlocker>,
    ) -> Result<(), ReviewOwnedAudioError> {
        match self {
            Self::Probe(probe) => {
                let activity = probe
                    .observe_content_activity(std::slice::from_ref(subject), true)
                    .await?;
                blockers.extend(common_activity_blockers(&activity, &subject.recording_id));
                blockers.extend(playback_blocker(&activity));
            }
            Self::Locked(held_runs) => {
                if held_runs != subject.processing_run_ids {
                    blockers.insert(ContentPreviewBlocker::ProcessingEvidenceIncomplete);
                }
            }
        }
        Ok(())
    }
}

fn closed_review(state: AudioRemovalPlanState) -> Option<AudioRemovalFreshness> {
    match state {
        AudioRemovalPlanState::Reviewed => None,
        AudioRemovalPlanState::Settled { .. } => Some(AudioRemovalFreshness::Settled),
        AudioRemovalPlanState::Restored { .. } => Some(AudioRemovalFreshness::Restored),
        AudioRemovalPlanState::Cancelled { .. } => Some(AudioRemovalFreshness::Cancelled),
        AudioRemovalPlanState::Reserved => Some(AudioRemovalFreshness::Reserved),
        AudioRemovalPlanState::CompetingIntent => Some(AudioRemovalFreshness::CompetingIntent),
    }
}

mod journal;
pub use journal::*;
mod recovery;
mod release;
mod restoration;
mod settlement;
pub use recovery::*;
pub use release::*;
pub use restoration::*;
pub use settlement::*;
mod staging;
pub use staging::*;
mod locked;
pub use locked::*;

fn assess_recording(
    page: &ContentAudioPage,
    report: &mut BlockedAudioRemoval,
    common: &mut BTreeSet<ContentPreviewBlocker>,
) -> Result<Option<Vec<ReviewedOwnedAudioTrack>>, ReviewOwnedAudioError> {
    if !page.references_complete() {
        common.insert(ContentPreviewBlocker::AudioReferencesIncomplete);
    }
    if page.inspection.tracks.len() != report.tracks.len() {
        return Err(incomplete("audio review lost track observations"));
    }
    let mut files = Vec::new();
    for (track, output) in page.inspection.tracks.iter().zip(&mut report.tracks) {
        if track.reference != output.reference {
            return Err(incomplete("audio review received a mismatched track"));
        }
        let file_stat = match track.observation {
            AudioTrackObservation::Present { file, .. } => page
                .inspection
                .files
                .iter()
                .find(|row| row.identity == file),
            _ => None,
        };
        let assessed = assess_audio_track(page, track, file_stat, common.is_empty());
        output.observation = Some(track.observation.clone());
        output.blockers = assessed.blockers;
        if assessed.candidate.is_some()
            && let Some(file) = file_stat
            && let (Some(path), Some(sha256)) = (&track.reference.path, &file.sha256)
            && file.canonical_path == *path
            && file.references.first().is_some_and(|sample| {
                sample.reference == track.reference && sample.locator == AudioLocatorKind::Direct
            })
        {
            files.push(ReviewedOwnedAudioTrack {
                track_id: track.reference.track_id.clone(),
                saved_path: path.clone(),
                identity: file.identity,
                logical_bytes: file.logical_bytes,
                allocated_bytes: file.allocated_bytes,
                modified_ns: file.modified_ns,
                changed_ns: file.changed_ns,
                sha256: sha256.clone(),
            });
        } else if output.blockers.is_empty() && common.is_empty() {
            output
                .blockers
                .insert(ContentPreviewBlocker::AudioReferencesIncomplete);
        }
    }
    let ready = common.is_empty() && !files.is_empty() && files.len() == report.tracks.len();
    Ok(ready.then_some(files))
}

fn validate_plan_id(id: &str) -> Result<(), ValidationError> {
    if uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
        Ok(())
    } else {
        Err(ValidationError(
            "an exact audio removal plan ID is required".into(),
        ))
    }
}

fn incomplete(message: &str) -> ReviewOwnedAudioError {
    PersistenceError::new(std::io::Error::other(message)).into()
}

fn audio_error(error: ReadContentAudioError) -> ReviewOwnedAudioError {
    match error {
        ReadContentAudioError::Invalid(error) => error.into(),
        ReadContentAudioError::Persistence(error) => error.into(),
        ReadContentAudioError::Inspection(error) => error.into(),
        ReadContentAudioError::Stale { expected, actual } => {
            ReviewOwnedAudioError::Stale { expected, actual }
        }
    }
}
