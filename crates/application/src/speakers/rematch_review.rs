//! The latest saved rematch suggestions as turns a person can review. A
//! suggestion is shown only while the turn would still be compared and would
//! be compared the same way. Rejecting one records the ordinary speaker
//! correction, so it outlasts later passes and teaches nothing.
use super::*;
use std::collections::BTreeMap;

/// One open suggestion. It names no one until a person accepts it elsewhere.
#[derive(Debug, Clone, PartialEq)]
pub struct RematchCandidate {
    pub recording_id: String,
    pub pass_id: String,
    pub segment_id: String,
    pub profile_id: String,
    pub profile_name: String,
    /// The pass before this one did not suggest this person here.
    pub newly: bool,
    pub score: Option<f64>,
    pub margin: Option<f64>,
    pub evidence: RematchEvidence,
    /// The turn's exact audio, to listen to or to teach from once assigned.
    pub clip: ReviewedVoiceClip,
    /// How many corrections the turn had when this was read.
    decisions: usize,
}
impl RematchCandidate {
    /// Whether this is still what was reviewed. Edits to other turns change
    /// the clip's retained evidence but not this.
    fn same_review(&self, other: &Self) -> bool {
        self.recording_id == other.recording_id
            && self.pass_id == other.pass_id
            && self.segment_id == other.segment_id
            && self.profile_id == other.profile_id
            && self.evidence == other.evidence
            && self.decisions == other.decisions
    }
}
#[derive(Debug, Clone)]
pub struct RejectRematchInput {
    /// As it was listed to the reviewer.
    pub candidate: RematchCandidate,
}
/// The correction a rejection saved, which undo takes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RematchRejection {
    pub recording_id: String,
    pub segment_id: String,
    pub correction_id: String,
}
operation_error!(ListRematchCandidatesError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(RejectRematchError,sources{Persistence:PersistenceError=>"persistence",List:ListRematchCandidatesError=>"nested"},values{Conflict=>"conflict"});
operation_error!(UndoRematchRejectionError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found",Conflict=>"conflict"});

fn reread() -> RejectRematchError {
    RejectRematchError::Conflict("This suggestion changed. Review it again".into())
}

/// A candidate with the source whose file must still match it.
type Sourced = (RematchCandidate, AudioTrack);

/// Reads and writes on one exclusive unit, erased so the service is not generic.
#[async_trait]
trait RematchReviewer: Send + Sync {
    async fn read(&self, recording_id: &str) -> Result<Vec<Sourced>, ListRematchCandidatesError>;
    async fn reject_checked(
        &self,
        reviewed: &RematchCandidate,
    ) -> Result<RematchRejection, RejectRematchError>;
    async fn undo_checked(
        &self,
        rejection: &RematchRejection,
    ) -> Result<(), UndoRematchRejectionError>;
}

/// The latest pass's suggestions that the retained records still support.
async fn open_candidates<E>(
    store: &E,
    unit: &mut E::Unit,
    recording_id: &str,
) -> Result<Vec<Sourced>, ListRematchCandidatesError>
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + RematchHistoryStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    let detail = store
        .held_detail(unit, recording_id)
        .await?
        .ok_or_else(|| ListRematchCandidatesError::NotFound(recording_id.into()))?;
    let Some(pass) = store.held_latest_rematch_pass(unit, recording_id).await? else {
        return Ok(vec![]);
    };
    let records = rematch::Records {
        examples: store.held_examples(unit).await?,
        suggestions: store.held_recording_suggestions(unit, recording_id).await?,
        detail,
    };
    let mut replaced = vec![];
    for id in rematch::replaced_decision_ids(&records.detail) {
        replaced.extend(store.held_segment(unit, id).await?);
    }
    let people: BTreeMap<String, String> = store
        .held_profiles(unit)
        .await?
        .into_iter()
        .map(|person| (person.id, person.name))
        .collect();
    let speakers = rematch::source_speakers(&records.detail);

    let mut open = vec![];
    for outcome in &pass.outcomes {
        let SavedRematchResult::Suggested {
            newly,
            evidence,
            score,
            margin,
        } = &outcome.result
        else {
            continue;
        };
        let Some((profile_id, profile_name)) = outcome
            .profile_id
            .as_ref()
            .and_then(|id| people.get_key_value(id))
        else {
            continue;
        };
        let Some(segment) = records
            .detail
            .segments
            .iter()
            .find(|segment| segment.id == outcome.segment_id)
        else {
            continue;
        };
        // The same rules that chose the turn must still choose this audio.
        let Ok(window) = rematch::window(&records, &replaced, &speakers, segment) else {
            continue;
        };
        let unchanged = window.track.id == evidence.track_id
            && window.start_ms == evidence.start_ms
            && window.end_ms == evidence.end_ms
            && window.transcription_run_id == evidence.transcription_run_id
            && window.speaker_run_id == evidence.speaker_run_id
            && window.track.provenance["content_sha256"]
                .as_str()
                .is_none_or(|hash| hash == evidence.source_sha256);
        let domain = capture_domain(&window.track);
        // Removing the person's verified clips withdraws what rested on them.
        let supported = records.examples.iter().any(|example| {
            example.profile_id == *profile_id
                && is_comparable(example, &evidence.model, &evidence.revision, &domain)
        });
        if !unchanged || !supported {
            continue;
        }
        let Ok(clip) = records.detail.reviewed_voice_clip(segment) else {
            continue;
        };
        let decisions = records
            .detail
            .corrections
            .iter()
            .filter(|c| c.segment_id == segment.id)
            .count();
        open.push((
            RematchCandidate {
                recording_id: recording_id.into(),
                pass_id: pass.pass_id.clone(),
                segment_id: segment.id.clone(),
                profile_id: profile_id.clone(),
                profile_name: profile_name.clone(),
                newly: *newly,
                score: *score,
                margin: *margin,
                evidence: evidence.clone(),
                clip,
                decisions,
            },
            window.track,
        ));
    }
    Ok(open)
}

#[async_trait]
impl<E> RematchReviewer for E
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + RematchHistoryStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    async fn read(&self, recording_id: &str) -> Result<Vec<Sourced>, ListRematchCandidatesError> {
        // Dropped without a commit: this only reads.
        let mut unit = self.begin_enrollment().await?;
        open_candidates(self, &mut unit, recording_id).await
    }

    async fn reject_checked(
        &self,
        reviewed: &RematchCandidate,
    ) -> Result<RematchRejection, RejectRematchError> {
        // Returning before commit drops the unit, which saves nothing.
        let mut unit = self.begin_enrollment().await?;
        if !open_candidates(self, &mut unit, &reviewed.recording_id)
            .await?
            .iter()
            .any(|(current, _)| current.same_review(reviewed))
        {
            return Err(reread());
        }
        let history: Vec<Correction> = self
            .held_detail(&mut unit, &reviewed.recording_id)
            .await?
            .ok_or_else(reread)?
            .corrections
            .into_iter()
            .filter(|c| c.segment_id == reviewed.segment_id)
            .collect();
        let correction = Correction {
            id: new_id(),
            segment_id: reviewed.segment_id.clone(),
            profile_id: None,
            replacement_text: history.last().and_then(|c| c.replacement_text.clone()),
            action: "reject".into(),
            created_at: now(),
            batch: None,
        };
        let attributed = profile_after(&history, &correction);
        if !self
            .insert_held_correction(&mut unit, &correction, history.len(), attributed.as_deref())
            .await?
        {
            return Err(reread());
        }
        unit.commit().await?;
        Ok(RematchRejection {
            recording_id: reviewed.recording_id.clone(),
            segment_id: correction.segment_id,
            correction_id: correction.id,
        })
    }

    async fn undo_checked(
        &self,
        rejection: &RematchRejection,
    ) -> Result<(), UndoRematchRejectionError> {
        let changed = || {
            UndoRematchRejectionError::Conflict(
                "This turn was edited after the rejection. Review it before undoing".into(),
            )
        };
        let mut unit = self.begin_enrollment().await?;
        let history: Vec<Correction> = self
            .held_detail(&mut unit, &rejection.recording_id)
            .await?
            .ok_or_else(|| UndoRematchRejectionError::NotFound(rejection.recording_id.clone()))?
            .corrections
            .into_iter()
            .filter(|c| c.segment_id == rejection.segment_id)
            .collect();
        // Only the rejection itself may be taken back, never a later edit.
        if history
            .last()
            .is_none_or(|c| c.id != rejection.correction_id || c.action != "reject")
        {
            return Err(changed());
        }
        let correction = undo_of(&rejection.segment_id, &history).ok_or_else(changed)?;
        let attributed = profile_after(&history, &correction);
        if !self
            .insert_held_correction(&mut unit, &correction, history.len(), attributed.as_deref())
            .await?
        {
            return Err(changed());
        }
        unit.commit().await?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct RematchReviewService {
    reviewer: Arc<dyn RematchReviewer>,
    files: Arc<dyn AudioFileIdentityReader>,
}

impl RematchReviewService {
    pub fn new<E>(store: Arc<E>, files: Arc<dyn AudioFileIdentityReader>) -> Self
    where
        E: EnrollmentTransactions
            + RecordingEnrollmentStore<E::Unit>
            + RematchHistoryStore<E::Unit>
            + ReviewedCorrectionStore<E::Unit>
            + 'static,
    {
        Self {
            reviewer: store,
            files,
        }
    }

    /// Open suggestions from the latest saved pass, in transcript order.
    pub async fn candidates(
        &self,
        recording_id: &str,
    ) -> Result<Vec<RematchCandidate>, ListRematchCandidatesError> {
        let open = self.reviewer.read(recording_id).await?;
        // Files are read after the writer is released, once for each source.
        let mut sources = BTreeMap::<String, Option<String>>::new();
        let mut candidates = vec![];
        for (candidate, track) in open {
            if !sources.contains_key(&track.id) {
                let identity = enrollment::source_file(&*self.files, &track).await.ok();
                sources.insert(track.id.clone(), identity.map(|identity| identity.sha256));
            }
            if sources[&track.id].as_ref() == Some(&candidate.evidence.source_sha256) {
                candidates.push(candidate);
            }
        }
        Ok(candidates)
    }

    /// Marks the turn's speaker Unknown, if the suggestion is still as reviewed.
    pub async fn reject(
        &self,
        input: RejectRematchInput,
    ) -> Result<RematchRejection, RejectRematchError> {
        let reviewed = input.candidate;
        if !self
            .candidates(&reviewed.recording_id)
            .await?
            .iter()
            .any(|current| current.same_review(&reviewed))
        {
            return Err(reread());
        }
        self.reviewer.reject_checked(&reviewed).await
    }

    /// Takes back a rejection that is still the turn's newest edit.
    pub async fn undo_rejection(
        &self,
        rejection: &RematchRejection,
    ) -> Result<(), UndoRematchRejectionError> {
        self.reviewer.undo_checked(rejection).await
    }
}
