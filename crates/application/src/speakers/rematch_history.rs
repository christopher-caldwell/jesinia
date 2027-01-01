//! Saved rematch passes. A save keeps only what the pass itself produced, after
//! checking under the writer that the evidence it rested on is unchanged. It
//! writes no transcript, decision, suggestion or voice example.
use super::*;
use crate::recording_work::{RecordingAdmissionError, RecordingWorkLease, RecordingWorkQueries};
use jesinia_domain::recognition::ReviewUnresolved;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The voice model and references a pass compared with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RematchVoice {
    pub model: String,
    pub catalog_revision: String,
    pub space: String,
    pub space_revision: String,
    pub reference_fingerprint: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SavedRematchResult {
    /// A person had already been chosen for this segment.
    Confirmed,
    Suggested {
        /// The previous saved pass did not suggest this person here.
        newly: bool,
        evidence: RematchEvidence,
        score: Option<f64>,
        /// The lead over the next closest person, when there was one.
        margin: Option<f64>,
    },
    Unresolved {
        reason: ReviewUnresolved,
        evidence: RematchEvidence,
        score: Option<f64>,
        margin: Option<f64>,
    },
    Skipped {
        reason: RematchSkip,
    },
}
#[derive(Debug, Clone, PartialEq)]
pub struct SavedRematchOutcome {
    pub segment_id: String,
    /// The confirmed or suggested person. Absent once that person is removed.
    pub profile_id: Option<String>,
    pub result: SavedRematchResult,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedRematchPass {
    pub pass_id: String,
    pub recording_id: String,
    pub completed_at: String,
    pub transcript_revision: i64,
    /// Absent when no segment could be compared.
    pub voice: Option<RematchVoice>,
    pub unplaced_human_decisions: Vec<String>,
    /// Stored beside the pass, one row for each segment.
    #[serde(skip)]
    pub outcomes: Vec<SavedRematchOutcome>,
}
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RematchProfileCounts {
    /// Absent for people removed since the pass.
    pub profile_id: Option<String>,
    pub confirmed: usize,
    pub suggested: usize,
    pub newly_suggested: usize,
}
/// `segments` is the sum of confirmed, compared and skipped. `compared` is the
/// sum of suggested and unresolved, and the denominator for both.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RematchPassCounts {
    pub segments: usize,
    pub confirmed: usize,
    pub compared: usize,
    pub suggested: usize,
    pub newly_suggested: usize,
    pub unresolved: usize,
    pub skipped: usize,
    pub profiles: Vec<RematchProfileCounts>,
}
impl SavedRematchPass {
    pub fn counts(&self) -> RematchPassCounts {
        let mut counts = RematchPassCounts {
            segments: self.outcomes.len(),
            ..Default::default()
        };
        let mut people = BTreeMap::<Option<&str>, RematchProfileCounts>::new();
        for outcome in &self.outcomes {
            let profile = outcome.profile_id.as_deref();
            match &outcome.result {
                SavedRematchResult::Confirmed => {
                    counts.confirmed += 1;
                    people.entry(profile).or_default().confirmed += 1;
                }
                SavedRematchResult::Suggested { newly, .. } => {
                    counts.compared += 1;
                    counts.suggested += 1;
                    counts.newly_suggested += usize::from(*newly);
                    let person = people.entry(profile).or_default();
                    person.suggested += 1;
                    person.newly_suggested += usize::from(*newly);
                }
                SavedRematchResult::Unresolved { .. } => {
                    counts.compared += 1;
                    counts.unresolved += 1;
                }
                SavedRematchResult::Skipped { .. } => counts.skipped += 1,
            }
        }
        counts.profiles = people
            .into_iter()
            .map(|(profile, mut person)| {
                person.profile_id = profile.map(str::to_owned);
                person
            })
            .collect();
        counts
    }
}
#[derive(Debug, Clone, Default)]
pub struct RematchHistory {
    pub latest: Option<SavedRematchPass>,
    pub previous: Option<SavedRematchPass>,
}

/// What a completed pass hands to a save. Only the pass can build it, so editing
/// a report's public rows changes nothing that is saved.
#[derive(Debug, Clone)]
pub(super) struct SealedRematch {
    pub pass: SavedRematchPass,
    /// The latest saved pass when this one began.
    pub follows: Option<String>,
    /// Fingerprint of the records the pass read.
    pub basis: String,
    /// The audio each comparison read, with its content hash.
    pub sources: Vec<(AudioTrack, String)>,
}

#[async_trait]
pub trait RematchHistoryQueries: Send + Sync {
    async fn rematch_pass(&self, id: &str) -> Result<Option<SavedRematchPass>, PersistenceError>;
    /// The recording's newest passes, newest first, at most two.
    async fn latest_rematch_passes(
        &self,
        recording_id: &str,
    ) -> Result<Vec<SavedRematchPass>, PersistenceError>;
}
/// Reads and the one append made on an exclusive unit.
#[async_trait]
pub trait RematchHistoryStore<U: EnrollmentUnit>: Send + Sync {
    async fn held_rematch_pass(
        &self,
        unit: &mut U,
        id: &str,
    ) -> Result<Option<SavedRematchPass>, PersistenceError>;
    async fn held_latest_rematch_pass(
        &self,
        unit: &mut U,
        recording_id: &str,
    ) -> Result<Option<SavedRematchPass>, PersistenceError>;
    async fn held_recording_suggestions(
        &self,
        unit: &mut U,
        recording_id: &str,
    ) -> Result<Vec<SpeakerSuggestion>, PersistenceError>;
    async fn insert_rematch_pass(
        &self,
        unit: &mut U,
        pass: &SavedRematchPass,
    ) -> Result<(), PersistenceError>;
    /// Any retained segment, Current or replaced.
    async fn held_segment(
        &self,
        unit: &mut U,
        id: &str,
    ) -> Result<Option<TranscriptSegment>, PersistenceError>;
}

operation_error!(SaveRematchError,sources{Persistence:PersistenceError=>"persistence",Model:CapabilityError=>"model",Admission:RecordingAdmissionError=>"recording_admission",RecordingWork:RecordingWorkError=>"recording_work_ownership",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found",Conflict=>"conflict"});
operation_error!(LoadRematchHistoryError,sources{Persistence:PersistenceError=>"persistence"},values{});

fn stale(message: &str) -> SaveRematchError {
    SaveRematchError::Conflict(message.into())
}

/// The checked write, erased so the service is not generic over its unit.
#[async_trait]
trait RematchWriter: Send + Sync {
    async fn save_checked(
        &self,
        sealed: &SealedRematch,
        lease: &dyn RecordingWorkLease,
    ) -> Result<SavedRematchPass, SaveRematchError>;
}

#[async_trait]
impl<E> RematchWriter for E
where
    E: EnrollmentTransactions + RecordingEnrollmentStore<E::Unit> + RematchHistoryStore<E::Unit>,
{
    async fn save_checked(
        &self,
        sealed: &SealedRematch,
        lease: &dyn RecordingWorkLease,
    ) -> Result<SavedRematchPass, SaveRematchError> {
        let recording_id = sealed.pass.recording_id.as_str();
        // Returning before commit drops the unit, which saves nothing.
        let mut unit = self.begin_enrollment().await?;
        if let Some(saved) = self
            .held_rematch_pass(&mut unit, &sealed.pass.pass_id)
            .await?
        {
            return Ok(saved);
        }
        let previous = self
            .held_latest_rematch_pass(&mut unit, recording_id)
            .await?;
        if previous.as_ref().map(|pass| &pass.pass_id) != sealed.follows.as_ref() {
            return Err(stale("A newer comparison was saved. Compare again"));
        }
        let records = rematch::Records {
            detail: self
                .held_detail(&mut unit, recording_id)
                .await?
                .ok_or_else(|| SaveRematchError::NotFound(recording_id.into()))?,
            examples: self.held_examples(&mut unit).await?,
            suggestions: self
                .held_recording_suggestions(&mut unit, recording_id)
                .await?,
        };
        if records.fingerprint()? != sealed.basis {
            return Err(stale(
                "The recording or voice evidence changed. Compare again",
            ));
        }
        let mut pass = sealed.pass.clone();
        for outcome in &mut pass.outcomes {
            if let SavedRematchResult::Suggested { newly, .. } = &mut outcome.result {
                *newly = !previous.iter().flat_map(|p| &p.outcomes).any(|before| {
                    before.segment_id == outcome.segment_id
                        && before.profile_id == outcome.profile_id
                        && matches!(before.result, SavedRematchResult::Suggested { .. })
                });
            }
        }
        self.insert_rematch_pass(&mut unit, &pass).await?;
        // Return what was stored, so this and every later read agree.
        let stored = self
            .held_rematch_pass(&mut unit, &pass.pass_id)
            .await?
            .ok_or_else(|| stale("The comparison could not be saved"))?;
        lease.verify().await?;
        unit.commit().await?;
        Ok(stored)
    }
}

#[derive(Clone)]
pub struct RematchHistoryService {
    writer: Arc<dyn RematchWriter>,
    history: Arc<dyn RematchHistoryQueries>,
    models: Arc<dyn LocalModels>,
    admission: RecordingWorkAdmission,
    files: Arc<dyn AudioFileIdentityReader>,
}

impl RematchHistoryService {
    pub fn new<E>(
        store: Arc<E>,
        models: Arc<dyn LocalModels>,
        ownership: Arc<dyn RecordingWorkOwnership>,
        work: Arc<dyn RecordingWorkQueries>,
        files: Arc<dyn AudioFileIdentityReader>,
    ) -> Self
    where
        E: EnrollmentTransactions
            + RecordingEnrollmentStore<E::Unit>
            + RematchHistoryStore<E::Unit>
            + RematchHistoryQueries
            + 'static,
    {
        Self {
            writer: store.clone(),
            history: store,
            models,
            admission: RecordingWorkAdmission::new(ownership, work),
            files,
        }
    }

    /// Saves a completed pass once. Saving the same pass again returns what was
    /// stored; a pass whose evidence or predecessor moved on is refused.
    pub async fn save(&self, report: &RematchReport) -> Result<SavedRematchPass, SaveRematchError> {
        let sealed = &report.sealed;
        if let Some(saved) = self.history.rematch_pass(&sealed.pass.pass_id).await? {
            return Ok(saved);
        }
        let lease = self.admission.admit(&sealed.pass.recording_id).await?;
        if let Some(voice) = &sealed.pass.voice {
            let info = self.models.readiness(&voice.model).await?;
            if self.models.selection().await?.embedding != voice.model
                || !info.installed
                || !info.verified
                || info.revision != voice.catalog_revision
            {
                return Err(stale("The voice model changed. Compare again"));
            }
        }
        for (track, sha256) in &sealed.sources {
            let current = enrollment::source_file(&*self.files, track).await.ok();
            if current.is_none_or(|current| &current.sha256 != sha256) {
                return Err(stale("The audio changed. Compare again"));
            }
        }
        self.writer.save_checked(sealed, &*lease).await
    }

    /// The two newest saved passes of one recording.
    pub async fn load(
        &self,
        recording_id: &str,
    ) -> Result<RematchHistory, LoadRematchHistoryError> {
        let mut passes = self
            .history
            .latest_rematch_passes(recording_id)
            .await?
            .into_iter();
        Ok(RematchHistory {
            latest: passes.next(),
            previous: passes.next(),
        })
    }
}
