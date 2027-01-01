//! The latest saved rematch suggestions as turns a person can review. A
//! suggestion is shown only while the turn would still be compared and would
//! be compared the same way. Rejecting one records the ordinary speaker
//! correction, so it outlasts later passes and teaches nothing.
use super::assign_teach::assign_held;
use super::eligibility::ExampleAudioSpan;
use super::rematch_confirm::suggestion_changed;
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
    /// The turn's exact audio on its source, for listening. Teaching needs its
    /// own reviewed clip, taken after the turn is assigned.
    pub interval: PlayAudioInput,
    /// How many corrections the turn had when this was read.
    decisions: usize,
}
impl RematchCandidate {
    /// How many corrections this turn had when the candidate was read.
    pub fn decisions(&self) -> usize {
        self.decisions
    }
    /// Whether this is still what was reviewed. Edits to other turns don't
    /// change it.
    fn same_review(&self, other: &Self) -> bool {
        self.recording_id == other.recording_id
            && self.pass_id == other.pass_id
            && self.segment_id == other.segment_id
            && self.profile_id == other.profile_id
            && self.evidence == other.evidence
            && self.decisions == other.decisions
    }
    pub(super) fn matches_displayed(&self, queued: &QueuedRematchCandidate) -> bool {
        self.recording_id == queued.evidence.recording_id
            && self.pass_id == queued.pass_id
            && self.segment_id == queued.segment_id
            && self.profile_id == queued.proposed_profile_id
            && self.evidence == queued.evidence
            && self.interval == queued.interval
            && self.decisions == queued.decisions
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

/// Candidates with the retained records they were checked against, read once.
struct Projection {
    open: Vec<RematchCandidate>,
    detail: RecordingDetail,
}

/// Reads and writes on one exclusive unit, erased so the service is not generic.
#[async_trait]
trait RematchReviewer: Send + Sync {
    /// Every open candidate, or only the one for `segment_id`.
    async fn read(
        &self,
        recording_id: &str,
        segment_id: Option<&str>,
    ) -> Result<Projection, ListRematchCandidatesError>;
    async fn reject_checked(
        &self,
        reviewed: &RematchCandidate,
    ) -> Result<RematchRejection, RejectRematchError>;
    async fn undo_checked(
        &self,
        rejection: &RematchRejection,
    ) -> Result<(), UndoRematchRejectionError>;
    /// Checks the suggestion and names its turn in one unit.
    async fn assign_suggestion(
        &self,
        reviewed: &RematchCandidate,
        profile_id: &str,
    ) -> Result<(ReviewedTurn, String), ConfirmRematchError>;
}

struct CandidateBasis<'a, E: ExampleAudioSpan> {
    pass: &'a SavedRematchPass,
    detail: &'a RecordingDetail,
    suggestions: &'a [SpeakerSuggestion],
    profiles: &'a [SpeakerProfile],
    recording_examples: &'a [E],
    supported_examples: &'a [VoiceExample],
    replaced: &'a [TranscriptSegment],
    speakers: &'a BTreeMap<String, rematch::SourceSpeakers>,
}

/// Current open candidates from one set of retained records. Both the review
/// listing and queued execution use this same candidate semantics.
fn candidates_from_records<E: ExampleAudioSpan>(
    basis: &CandidateBasis<'_, E>,
    segment_id: Option<&str>,
) -> Vec<RematchCandidate> {
    let people: BTreeMap<String, String> = basis
        .profiles
        .iter()
        .map(|person| (person.id.clone(), person.name.clone()))
        .collect();
    let mut open = vec![];
    let requested = basis
        .pass
        .outcomes
        .iter()
        .filter(|outcome| segment_id.is_none_or(|id| outcome.segment_id == id));
    for outcome in requested {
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
        let Some(segment) = basis
            .detail
            .segments
            .iter()
            .find(|segment| segment.id == outcome.segment_id)
        else {
            continue;
        };
        // The same rules that chose the turn must still choose this audio. They
        // also vouch that it is safe to play.
        let Ok(window) = rematch::window(
            basis.detail,
            basis.suggestions,
            basis.recording_examples,
            basis.replaced,
            basis.speakers,
            segment,
        ) else {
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
        let supported = basis.supported_examples.iter().any(|example| {
            example.profile_id == *profile_id
                && is_comparable(example, &evidence.model, &evidence.revision, &domain)
        });
        if !unchanged || !supported {
            continue;
        }
        let decisions = basis
            .detail
            .corrections
            .iter()
            .filter(|correction| correction.segment_id == segment.id)
            .count();
        open.push(RematchCandidate {
            recording_id: basis.detail.recording.id.clone(),
            pass_id: basis.pass.pass_id.clone(),
            segment_id: segment.id.clone(),
            profile_id: profile_id.clone(),
            profile_name: profile_name.clone(),
            newly: *newly,
            score: *score,
            margin: *margin,
            evidence: evidence.clone(),
            interval: PlayAudioInput {
                recording_id: basis.detail.recording.id.clone(),
                track_id: window.track.id,
                start_ms: window.start_ms,
                duration_ms: window.end_ms - window.start_ms,
            },
            decisions,
        });
    }
    open
}

/// The latest pass's suggestions that the retained records still support.
async fn open_candidates<E>(
    store: &E,
    unit: &mut E::Unit,
    recording_id: &str,
    segment_id: Option<&str>,
) -> Result<Projection, ListRematchCandidatesError>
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
        return Ok(Projection {
            open: vec![],
            detail,
        });
    };
    let examples = store.held_examples(unit).await?;
    let suggestions = store.held_recording_suggestions(unit, recording_id).await?;
    let profiles = store.held_profiles(unit).await?;
    let mut replaced = vec![];
    for id in rematch::replaced_decision_ids(&detail) {
        if let Some(segment) = store.held_segment(unit, id).await? {
            replaced.push(segment);
        }
    }
    let speakers = rematch::source_speakers(&detail);
    let basis = CandidateBasis {
        pass: &pass,
        detail: &detail,
        suggestions: &suggestions,
        profiles: &profiles,
        recording_examples: &examples,
        supported_examples: &examples,
        replaced: &replaced,
        speakers: &speakers,
    };
    let open = candidates_from_records(&basis, segment_id);
    Ok(Projection { open, detail })
}

/// Recheck one queued rematch candidate under the caller's held transaction,
/// using the same current-pass, window, speaker, evidence, support and decision
/// rules as the review listing, but loading only the proposed person's examples.
pub(super) async fn queued_candidate_is_current_held<E>(
    store: &E,
    unit: &mut E::Unit,
    recording_id: &str,
    queued: &QueuedRematchCandidate,
) -> Result<bool, PersistenceError>
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + RematchHistoryStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    let Some(detail) = store.held_detail(unit, recording_id).await? else {
        return Ok(false);
    };
    let Some(pass) = store.held_latest_rematch_pass(unit, recording_id).await? else {
        return Ok(false);
    };
    let suggestions = store.held_recording_suggestions(unit, recording_id).await?;
    let profiles = store.held_profiles(unit).await?;
    let recording_examples = store.held_example_audio_links(unit, recording_id).await?;
    let supported_examples = store
        .held_examples_for_profile(unit, &queued.proposed_profile_id)
        .await?;
    let mut replaced = vec![];
    for id in rematch::replaced_decision_ids(&detail) {
        if let Some(segment) = store.held_segment(unit, id).await? {
            replaced.push(segment);
        }
    }
    let speakers = rematch::source_speakers(&detail);
    let basis = CandidateBasis {
        pass: &pass,
        detail: &detail,
        suggestions: &suggestions,
        profiles: &profiles,
        recording_examples: &recording_examples,
        supported_examples: &supported_examples,
        replaced: &replaced,
        speakers: &speakers,
    };
    let open = candidates_from_records(&basis, Some(&queued.segment_id));
    Ok(open
        .iter()
        .any(|candidate| candidate.matches_displayed(queued)))
}

#[async_trait]
impl<E> RematchReviewer for E
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + RematchHistoryStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    async fn read(
        &self,
        recording_id: &str,
        segment_id: Option<&str>,
    ) -> Result<Projection, ListRematchCandidatesError> {
        // Dropped without a commit: this only reads.
        let mut unit = self.begin_enrollment().await?;
        open_candidates(self, &mut unit, recording_id, segment_id).await
    }

    async fn reject_checked(
        &self,
        reviewed: &RematchCandidate,
    ) -> Result<RematchRejection, RejectRematchError> {
        // Returning before commit drops the unit, which saves nothing.
        let mut unit = self.begin_enrollment().await?;
        let current = open_candidates(
            self,
            &mut unit,
            &reviewed.recording_id,
            Some(&reviewed.segment_id),
        )
        .await?;
        if !current
            .open
            .iter()
            .any(|current| current.same_review(reviewed))
        {
            return Err(reread());
        }
        let history: Vec<Correction> = current
            .detail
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

    async fn assign_suggestion(
        &self,
        reviewed: &RematchCandidate,
        profile_id: &str,
    ) -> Result<(ReviewedTurn, String), ConfirmRematchError> {
        // Returning before commit drops the unit, which saves nothing.
        let mut unit = self.begin_enrollment().await?;
        let current = open_candidates(
            self,
            &mut unit,
            &reviewed.recording_id,
            Some(&reviewed.segment_id),
        )
        .await?;
        if !current
            .open
            .iter()
            .any(|current| current.same_review(reviewed))
        {
            return Err(suggestion_changed());
        }
        let turn = current
            .detail
            .reviewed_turn(&reviewed.segment_id)
            .ok_or_else(suggestion_changed)?;
        let correction_id =
            assign_held(self, &mut unit, &current.detail, &turn, profile_id).await?;
        unit.commit().await?;
        Ok((turn, correction_id))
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
        let current = self.reviewer.read(recording_id, None).await?;
        Ok(self.with_unchanged_audio(current).await)
    }

    /// Keeps candidates whose audio file still holds what was compared. Each
    /// source they use is read once, after the writer is released.
    async fn with_unchanged_audio(&self, current: Projection) -> Vec<RematchCandidate> {
        let Projection { mut open, detail } = current;
        let mut sources = BTreeMap::<String, Option<String>>::new();
        for track in &detail.tracks {
            if open
                .iter()
                .any(|candidate| candidate.interval.track_id == track.id)
            {
                let identity = enrollment::source_file(&*self.files, track).await.ok();
                sources.insert(track.id.clone(), identity.map(|identity| identity.sha256));
            }
        }
        open.retain(|candidate| {
            sources
                .get(&candidate.interval.track_id)
                .is_some_and(|hash| hash.as_ref() == Some(&candidate.evidence.source_sha256))
        });
        open
    }

    /// Marks the turn's speaker Unknown, if the suggestion is still as reviewed.
    pub async fn reject(
        &self,
        input: RejectRematchInput,
    ) -> Result<RematchRejection, RejectRematchError> {
        let reviewed = input.candidate;
        // Only this turn and its source are checked before taking the writer
        // again to save.
        let current = self
            .reviewer
            .read(&reviewed.recording_id, Some(&reviewed.segment_id))
            .await?;
        if !self
            .with_unchanged_audio(current)
            .await
            .iter()
            .any(|current| current.same_review(&reviewed))
        {
            return Err(reread());
        }
        self.reviewer.reject_checked(&reviewed).await
    }

    /// Names the turn if the suggestion is still as reviewed. Teaches nothing.
    pub(super) async fn assign_reviewed(
        &self,
        reviewed: &RematchCandidate,
        profile_id: &str,
    ) -> Result<(ReviewedTurn, String), ConfirmRematchError> {
        let current = self
            .reviewer
            .read(&reviewed.recording_id, Some(&reviewed.segment_id))
            .await?;
        if !self
            .with_unchanged_audio(current)
            .await
            .iter()
            .any(|current| current.same_review(reviewed))
        {
            return Err(suggestion_changed());
        }
        self.reviewer.assign_suggestion(reviewed, profile_id).await
    }

    /// Takes back a rejection that is still the turn's newest edit.
    pub async fn undo_rejection(
        &self,
        rejection: &RematchRejection,
    ) -> Result<(), UndoRematchRejectionError> {
        self.reviewer.undo_checked(rejection).await
    }
}
