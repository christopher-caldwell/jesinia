//! One person names the voice on one turn. The name is saved first and on its
//! own; teaching from that turn's audio follows only when it is safe, and can be
//! retried without naming the turn again. Nothing earlier is learned from.
use super::eligibility::ExampleAudioSpan;
use super::*;
use crate::voice_review::{competing_speech, other_source_voices};
use jesinia_domain::corrections::{resolve, speaker_decision};

/// One turn as the person was shown it. Saving a name requires that the turn,
/// its source and its own edit history are still the same.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewedTurn {
    segment: TranscriptSegment,
    source: Option<AudioTrack>,
    history: Vec<String>,
}

impl ReviewedTurn {
    pub(super) fn source(&self) -> Option<&AudioTrack> {
        self.source.as_ref()
    }
    /// The turn's transcript position and timing as it was shown.
    pub(super) fn segment(&self) -> &TranscriptSegment {
        &self.segment
    }
    /// The words, timing and source are as they were shown.
    pub(super) fn still_shows(
        &self,
        detail: &RecordingDetail,
        segment: &TranscriptSegment,
    ) -> bool {
        *segment == self.segment && source_of(detail, segment) == self.source.as_ref()
    }
    pub fn recording_id(&self) -> &str {
        &self.segment.recording_id
    }
    pub fn segment_id(&self) -> &str {
        &self.segment.id
    }
}

fn turn_history(detail: &RecordingDetail, segment_id: &str) -> Vec<String> {
    detail
        .corrections
        .iter()
        .filter(|correction| correction.segment_id == segment_id)
        .map(|correction| correction.id.clone())
        .collect()
}

fn source_of<'a>(
    detail: &'a RecordingDetail,
    segment: &TranscriptSegment,
) -> Option<&'a AudioTrack> {
    detail
        .tracks
        .iter()
        .find(|track| Some(&track.id) == segment.track_id.as_ref())
}

impl RecordingDetail {
    /// Any Current turn can be named, including one that can't teach.
    pub fn reviewed_turn(&self, segment_id: &str) -> Option<ReviewedTurn> {
        let segment = self
            .segments
            .iter()
            .find(|segment| segment.id == segment_id)?;
        Some(ReviewedTurn {
            segment: segment.clone(),
            source: source_of(self, segment).cloned(),
            history: turn_history(self, segment_id),
        })
    }
}

#[derive(Debug, Clone)]
pub struct AssignAndTeachInput {
    pub turn: ReviewedTurn,
    pub profile_id: String,
    /// The person confirms who is speaking and that naming them also teaches
    /// their voice from this turn.
    pub confirmed: bool,
}

/// The name is saved whenever this is returned.
#[derive(Debug, Clone)]
pub struct AssignAndTeachResult {
    pub correction_id: String,
    pub teaching: TeachingOutcome,
}

#[derive(Debug, Clone)]
pub enum TeachingOutcome {
    Saved(VoiceExampleSummary),
    /// This person already has an example of exactly this audio.
    AlreadyPresent(VoiceExampleSummary),
    /// This turn can't safely teach as it stands.
    Skipped(TeachingSkip),
    /// Teaching didn't finish. Pass `retry` to `retry_teaching`.
    Retryable {
        retry: Box<TeachingRetry>,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeachingSkip {
    NoAudioSource,
    UnreliableTiming,
    TooShort,
    TooLong,
    DamagedDetection,
    SeveralVoices,
    OverlappingSpeech,
    /// Another source's speaker detection can't rule out overlap.
    OtherSourceUnverifiable,
    /// Someone else's verified example uses some of this audio.
    VerifiedForSomeoneElse,
    NotCurrent,
    AssignmentChanged,
    /// The turn's words, timing or source changed after it was named.
    TurnChanged,
    /// Turns taken together are not one uninterrupted stretch.
    NotContiguous,
    /// Speaker detection can't show one voice through turns taken together.
    VoiceUnconfirmed,
}

impl TeachingSkip {
    pub fn explanation(self) -> &'static str {
        match self {
            Self::NoAudioSource => "This turn has no available original audio.",
            Self::UnreliableTiming => "This turn has no reliable source timing.",
            Self::TooShort => "This turn is shorter than 3 seconds.",
            Self::TooLong => "This turn is longer than 30 seconds.",
            Self::DamagedDetection => "Speaker detection for this source is damaged.",
            Self::SeveralVoices => "More than one voice was detected in this turn.",
            Self::OverlappingSpeech => "Other speech overlaps this turn.",
            Self::OtherSourceUnverifiable => {
                "Speaker detection for another source is damaged or can't be placed in time, \
                 so overlapping speech can't be ruled out."
            }
            Self::VerifiedForSomeoneElse => {
                "This audio is already a verified example of someone else."
            }
            Self::NotCurrent => "This turn is no longer in the current transcript.",
            Self::AssignmentChanged => "The speaker of this turn changed.",
            Self::TurnChanged => "This turn or its audio source changed.",
            Self::NotContiguous => "These turns are not one uninterrupted stretch of speech.",
            Self::VoiceUnconfirmed => {
                "Speaker detection doesn't show one voice through these turns."
            }
        }
    }
}

/// Teaching still owed to one saved decision. Only naming a turn makes one.
#[derive(Debug, Clone, PartialEq)]
pub struct TeachingRetry {
    turn: ReviewedTurn,
    profile_id: String,
    decision_id: String,
    /// Every turn of the join this one belongs to, or none.
    group: Vec<join_teach::Member>,
}

impl TeachingRetry {
    /// Whether retrying this example covers the given saved speaker decision.
    pub fn covers_decision(&self, id: &str) -> bool {
        self.decision_id == id || self.group.iter().any(|member| member.decision_id == id)
    }

    pub(super) fn joined(
        member: &join_teach::Member,
        profile_id: &str,
        group: &[join_teach::Member],
    ) -> Self {
        Self {
            turn: member.turn.clone(),
            profile_id: profile_id.into(),
            decision_id: member.decision_id.clone(),
            group: group.to_vec(),
        }
    }

    pub(super) fn group(&self) -> (&[join_teach::Member], &join_teach::Member, &str) {
        let member = self
            .group
            .iter()
            .find(|member| member.turn.segment_id() == self.turn.segment_id())
            .unwrap_or(&self.group[0]);
        (&self.group, member, &self.profile_id)
    }
}

impl TeachingOutcome {
    /// A join's outcome as reported on one of its turns: its retry is that
    /// turn's own.
    pub(super) fn for_member(&self, member: &join_teach::Member) -> Self {
        match self {
            Self::Retryable { retry, reason } => Self::Retryable {
                retry: Box::new(TeachingRetry::joined(
                    member,
                    &retry.profile_id,
                    &retry.group,
                )),
                reason: reason.clone(),
            },
            other => other.clone(),
        }
    }
}

operation_error!(AssignSpeakerError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found",Conflict=>"conflict",ConfirmationRequired=>"confirmation_required"});

/// Audio that teaching from a single named turn must leave alone, beyond what
/// makes a clip invalid.
pub(super) fn unsafe_to_teach<E: ExampleAudioSpan>(
    detail: &RecordingDetail,
    clip: &PlayAudioInput,
    segment_id: &str,
    profile_id: &str,
    examples: &[E],
) -> Option<TeachingSkip> {
    let segment = detail
        .segments
        .iter()
        .find(|segment| segment.id == segment_id)?;
    let others = other_source_voices(detail, &clip.track_id);
    if competing_speech(detail, segment, &others.spans) {
        return Some(TeachingSkip::OverlappingSpeech);
    }
    if others.unverifiable {
        return Some(TeachingSkip::OtherSourceUnverifiable);
    }
    let end_ms = clip.start_ms + clip.duration_ms;
    examples
        .iter()
        .any(|example| {
            example.profile_id() != profile_id
                && !example.retired_by(profile_id, &[segment_id])
                && example.recording_id() == clip.recording_id.as_str()
                && example.track_id() == clip.track_id.as_str()
                && example.start_ms() < end_ms
                && example.end_ms() > clip.start_ms
        })
        .then_some(TeachingSkip::VerifiedForSomeoneElse)
}

/// Checks and saves one assignment on a held unit. The caller commits.
pub(super) async fn assign_held<E>(
    store: &E,
    unit: &mut E::Unit,
    detail: &RecordingDetail,
    turn: &ReviewedTurn,
    profile_id: &str,
) -> Result<String, AssignSpeakerError>
where
    E: EnrollmentTransactions + ReviewedCorrectionStore<E::Unit>,
{
    if detail.reviewed_turn(turn.segment_id()).as_ref() != Some(turn) {
        return Err(turn_changed());
    }
    if !store
        .held_profiles(unit)
        .await?
        .iter()
        .any(|profile| profile.id == profile_id)
    {
        return Err(AssignSpeakerError::NotFound(profile_id.into()));
    }
    let previous = detail
        .corrections
        .iter()
        .rfind(|correction| correction.segment_id == turn.segment_id());
    let correction = Correction {
        id: new_id(),
        segment_id: turn.segment_id().into(),
        profile_id: Some(profile_id.into()),
        replacement_text: previous.and_then(|c| c.replacement_text.clone()),
        action: "assign".into(),
        created_at: now(),
        batch: None,
    };
    if !store
        .insert_held_correction(unit, &correction, turn.history.len(), Some(profile_id))
        .await?
    {
        return Err(turn_changed());
    }
    Ok(correction.id)
}

fn turn_changed() -> AssignSpeakerError {
    AssignSpeakerError::Conflict("This turn changed after it was shown. Review it again".into())
}

/// Whether `decision_id` is still the surviving speaker decision for
/// `profile_id`, with no later speaker decision on the turn even one later
/// undone or naming the same person. Text edits and decisions on other turns
/// leave it standing.
pub(super) fn decision_still_stands(
    detail: &RecordingDetail,
    segment_id: &str,
    decision_id: &str,
    profile_id: &str,
) -> bool {
    if speaker_decision(segment_id, &detail.corrections).map(|decision| decision.id.as_str())
        != Some(decision_id)
        || resolve(segment_id, &detail.corrections).speaker
            != Some(SpeakerOverride::Profile(profile_id.to_owned()))
    {
        return false;
    }
    let Some(position) = detail
        .corrections
        .iter()
        .position(|correction| correction.segment_id == segment_id && correction.id == decision_id)
    else {
        return false;
    };
    !detail.corrections[position + 1..]
        .iter()
        .filter(|correction| correction.segment_id == segment_id)
        .any(|correction| {
            matches!(
                correction.action.as_str(),
                "assign" | "unknown" | "reject" | "group"
            )
        })
}

/// The assignment, checked and saved by one writer.
#[async_trait]
pub(super) trait AssignmentWriter: Send + Sync {
    async fn assign_checked(
        &self,
        turn: &ReviewedTurn,
        profile_id: &str,
    ) -> Result<String, AssignSpeakerError>;
}

#[async_trait]
impl<E> AssignmentWriter for E
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    async fn assign_checked(
        &self,
        turn: &ReviewedTurn,
        profile_id: &str,
    ) -> Result<String, AssignSpeakerError> {
        let mut unit = self.begin_enrollment().await?;
        let detail = self
            .held_detail(&mut unit, turn.recording_id())
            .await?
            .ok_or_else(|| AssignSpeakerError::NotFound(turn.recording_id().into()))?;
        let correction_id = assign_held(self, &mut unit, &detail, turn, profile_id).await?;
        unit.commit().await?;
        Ok(correction_id)
    }
}

impl SpeakerService {
    /// Name one reviewed turn and, when safe, teach that voice from it. An
    /// error means nothing was saved.
    pub async fn assign_and_teach(
        &self,
        input: AssignAndTeachInput,
    ) -> Result<AssignAndTeachResult, AssignSpeakerError> {
        if !input.confirmed {
            return Err(AssignSpeakerError::ConfirmationRequired(
                "Confirm who is speaking before naming and teaching this voice".into(),
            ));
        }
        let decision_id = self
            .assignments
            .assign_checked(&input.turn, &input.profile_id)
            .await?;
        Ok(self
            .teach_named(input.turn, input.profile_id, decision_id)
            .await)
    }

    /// The first teaching attempt for an assignment that was just saved.
    pub(super) async fn teach_named(
        &self,
        turn: ReviewedTurn,
        profile_id: String,
        decision_id: String,
    ) -> AssignAndTeachResult {
        let teaching = self
            .retry_teaching(&TeachingRetry {
                turn,
                profile_id,
                decision_id: decision_id.clone(),
                group: vec![],
            })
            .await;
        AssignAndTeachResult {
            correction_id: decision_id,
            teaching,
        }
    }

    /// Teach from a turn already named, without naming it again. It applies only
    /// while that same decision stands and the turn and source are unchanged.
    pub async fn retry_teaching(&self, retry: &TeachingRetry) -> TeachingOutcome {
        // A retry for joined turns tries the whole join again.
        if !retry.group.is_empty() {
            return self.retry_joined(retry).await;
        }
        let failed = |reason: String| TeachingOutcome::Retryable {
            retry: Box::new(retry.clone()),
            reason,
        };
        let detail = match self.library.detail(retry.turn.recording_id()).await {
            Ok(Some(detail)) => detail,
            Ok(None) => return TeachingOutcome::Skipped(TeachingSkip::NotCurrent),
            Err(error) => return failed(error.to_string()),
        };
        let segment_id = retry.turn.segment_id();
        let Some(segment) = detail.segments.iter().find(|s| s.id == segment_id) else {
            return TeachingOutcome::Skipped(TeachingSkip::NotCurrent);
        };
        if !decision_still_stands(&detail, segment_id, &retry.decision_id, &retry.profile_id) {
            return TeachingOutcome::Skipped(TeachingSkip::AssignmentChanged);
        }
        if !retry.turn.still_shows(&detail, segment) {
            return TeachingOutcome::Skipped(TeachingSkip::TurnChanged);
        }
        let clip = match detail.voice_clip(segment) {
            Ok(clip) => clip,
            Err(refusal) => return TeachingOutcome::Skipped(refusal.into()),
        };
        let examples = match self.queries.examples(None).await {
            Ok(examples) => examples,
            Err(error) => return failed(error.to_string()),
        };
        if let Some(skip) = unsafe_to_teach(
            &detail,
            &clip.interval,
            segment_id,
            &retry.profile_id,
            &examples,
        ) {
            return TeachingOutcome::Skipped(skip);
        }
        match self
            .teach_isolated(TeachSpeakerTurnInput {
                segment_id: segment_id.into(),
                profile_id: retry.profile_id.clone(),
                clip,
                confirmed: true,
            })
            .await
        {
            Ok((example, false)) => TeachingOutcome::Saved(example),
            Ok((example, true)) => TeachingOutcome::AlreadyPresent(example),
            Err(error) => failed(error.to_string()),
        }
    }
}
