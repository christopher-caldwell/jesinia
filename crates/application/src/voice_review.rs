//! Choosing clips from one person's saved source label for a later listen and
//! explicit verification. This only reads: no example is created or changed,
//! and it is separate from automatic candidate selection and recognition.
use crate::source_labels::LabeledSegmentQueries;
use crate::speakers::{ReviewedVoiceClip, SpeakerQueries};
use crate::{LibraryQueries, PersistenceError, RecordingDetail};
use jesinia_domain::reconciliation::{self, SpeakerEvidence};
use jesinia_domain::voice_samples::{
    AudioRejection, TurnAssignment, TurnDetection, VoiceSkip, VoiceTurn, select_voice_samples,
};
use jesinia_domain::{
    Correction, SpeakerInterval, SpeakerProfile, TrackKind, TranscriptSegment, ValidationError,
    VoiceExample, corrections,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// An explicitly chosen person, saved batch and original source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectVoiceSamplesInput {
    pub profile_id: String,
    pub recording_id: String,
    pub track_id: String,
    pub batch_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VoiceSampleCandidate {
    pub segment_id: String,
    /// The label correction that put this person on the turn.
    pub correction_id: String,
    /// The anonymous voice speaker detection predicts, not an identity.
    pub voice: String,
    /// What guarded teaching rechecks before it would accept the turn.
    pub clip: ReviewedVoiceClip,
}

/// What the samples can't show, however good they sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceSampleLimit {
    /// One recording: one session, room and microphone position.
    SingleSession,
    /// One voice per turn is a model's prediction, not a person's check.
    PredictedSingleVoice,
    /// The samples carry this many different detected voices.
    SeveralDetectedVoices(usize),
    /// Loudness, silence and noise have not been examined.
    AudioNotScreened,
    /// Only levels were checked: noise, clipping, music and other voices can
    /// pass.
    LevelScreeningOnly,
    /// Some turns carry no time, so speech during a sample could be missed.
    UntimedSpeech,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VoiceSampleReview {
    pub request: SelectVoiceSamplesInput,
    /// The person's saved name when this was read. A reviewer confirms this
    /// name, so renaming the person changes the revision.
    pub person_name: String,
    /// Changes when anything this selection read changes.
    pub review_revision: String,
    pub speaker_run_id: Option<String>,
    /// In source order.
    pub samples: Vec<VoiceSampleCandidate>,
    pub skipped: Vec<(String, VoiceSkip)>,
    pub skipped_counts: BTreeMap<VoiceSkip, usize>,
    pub limits: Vec<VoiceSampleLimit>,
}

operation_error!(SelectVoiceSamplesError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found"});

#[derive(Clone)]
pub struct VoiceSampleService {
    library: Arc<dyn LibraryQueries>,
    speakers: Arc<dyn SpeakerQueries>,
    labeled: Arc<dyn LabeledSegmentQueries>,
}

impl VoiceSampleService {
    pub fn new(
        library: Arc<dyn LibraryQueries>,
        speakers: Arc<dyn SpeakerQueries>,
        labeled: Arc<dyn LabeledSegmentQueries>,
    ) -> Self {
        Self {
            library,
            speakers,
            labeled,
        }
    }

    pub async fn select(
        &self,
        input: SelectVoiceSamplesInput,
    ) -> Result<VoiceSampleReview, SelectVoiceSamplesError> {
        let detail = self
            .library
            .detail(&input.recording_id)
            .await?
            .ok_or_else(|| SelectVoiceSamplesError::NotFound(input.recording_id.clone()))?;
        let labeled = self
            .labeled
            .batch_labeled_segments(&input.recording_id)
            .await?;
        let profiles = self.speakers.profiles().await?;
        let examples = self.speakers.examples(None).await?;
        select_records(
            &detail,
            &labeled,
            &profiles,
            &examples,
            input,
            &no_screening,
        )
    }
}

fn no_screening(_: &str) -> Option<AudioRejection> {
    None
}

fn overlaps(a: (i64, i64), b: (i64, i64)) -> bool {
    a.0 < b.1 && a.1 > b.0
}

fn meeting(segment: &TranscriptSegment) -> Option<(i64, i64)> {
    segment.start_ms.zip(segment.end_ms)
}

/// What speaker detection shows about the other original sources.
#[derive(Default)]
pub(crate) struct OtherVoices {
    /// Meeting-clock times of the voices detected.
    pub spans: Vec<(i64, i64)>,
    /// Detection for one of them is damaged or can't be placed in time, so it
    /// can't show that speech elsewhere is alone.
    pub unverifiable: bool,
}

pub(crate) fn other_source_voices(detail: &RecordingDetail, track_id: &str) -> OtherVoices {
    let mut voices = OtherVoices::default();
    for (id, run) in crate::current_speaker_runs(detail, None) {
        let Some(other) = detail.tracks.iter().find(|other| {
            other.id == id && other.id != track_id && other.kind != TrackKind::Playback
        }) else {
            continue;
        };
        match run.teaching_intervals(other) {
            Some(intervals) => voices
                .spans
                .extend(intervals.iter().map(|i| (i.start_ms, i.end_ms))),
            None => voices.unverifiable = true,
        }
    }
    voices
}

/// Whether other speech was transcribed or detected during the turn.
pub(crate) fn competing_speech(
    detail: &RecordingDetail,
    segment: &TranscriptSegment,
    other_voices: &[(i64, i64)],
) -> bool {
    meeting(segment).is_some_and(|span| {
        detail.segments.iter().any(|other| {
            other.id != segment.id && meeting(other).is_some_and(|other| overlaps(span, other))
        }) || other_voices.iter().any(|other| overlaps(span, *other))
    })
}

fn select_records(
    detail: &RecordingDetail,
    labeled: &[TranscriptSegment],
    profiles: &[SpeakerProfile],
    examples: &[VoiceExample],
    input: SelectVoiceSamplesInput,
    screened: &dyn Fn(&str) -> Option<AudioRejection>,
) -> Result<VoiceSampleReview, SelectVoiceSamplesError> {
    use corrections::SpeakerOverride;

    let missing = |id: &str| SelectVoiceSamplesError::NotFound(id.into());
    let person_name = profiles
        .iter()
        .find(|profile| profile.id == input.profile_id)
        .ok_or_else(|| missing(&input.profile_id))?
        .name
        .clone();
    let track = detail
        .tracks
        .iter()
        .find(|track| track.id == input.track_id && track.recording_id == input.recording_id)
        .ok_or_else(|| missing(&input.track_id))?;
    if track.kind == TrackKind::Playback || !track.available {
        return Err(ValidationError("choose an available original audio source".into()).into());
    }
    let members: Vec<&Correction> = detail
        .corrections
        .iter()
        .filter(|c| c.batch.as_ref().is_some_and(|b| b.id == input.batch_id))
        .collect();
    if members.is_empty() {
        return Err(missing(&input.batch_id));
    }
    if members.iter().any(|c| {
        c.action != "assign"
            || c.batch.as_ref().is_none_or(|batch| batch.group.is_some())
            || c.profile_id.as_ref() != Some(&input.profile_id)
    }) {
        return Err(ValidationError("choose a label saved for this person".into()).into());
    }

    let run = crate::current_speaker_runs(detail, None).remove(&track.id);
    // Detection bounded to part of a source can't vouch for one voice.
    let intervals: Option<Result<&[SpeakerInterval], ()>> = run
        .as_ref()
        .filter(|run| run.full)
        .map(|run| run.teaching_intervals(track).ok_or(()));
    let other_voices = other_source_voices(detail, &track.id).spans;

    let mut turns = Vec::with_capacity(members.len());
    let mut correction_ids = BTreeMap::new();
    for member in &members {
        let id = member.segment_id.as_str();
        let current = detail.segments.iter().find(|segment| segment.id == id);
        let segment = current
            .or_else(|| labeled.iter().find(|segment| segment.id == id))
            .ok_or_else(|| missing(id))?;
        if segment.recording_id != input.recording_id
            || segment.track_id.as_ref() != Some(&track.id)
        {
            return Err(missing(&input.batch_id));
        }
        correction_ids.insert(id, member.id.clone());
        let assignment = if current.is_none() {
            TurnAssignment::NotCurrent
        } else if corrections::surviving(id, &detail.corrections).any(|c| c.id == member.id)
            && corrections::resolve(id, &detail.corrections).speaker
                == Some(SpeakerOverride::Profile(input.profile_id.clone()))
        {
            TurnAssignment::Assigned
        } else {
            TurnAssignment::Changed
        };
        let span = current.and_then(|segment| crate::reliable_local_bounds(segment, track));
        let detection = match intervals {
            None => TurnDetection::Unavailable,
            Some(Err(())) => TurnDetection::Damaged,
            Some(Ok(intervals)) => {
                let evidence =
                    reconciliation::reconcile(std::slice::from_ref(segment), intervals).remove(0);
                match evidence.speaker_evidence {
                    SpeakerEvidence::OneVoice => {
                        TurnDetection::OneVoice(evidence.anonymous_speakers[0].clone())
                    }
                    SpeakerEvidence::PartialCoverage => TurnDetection::PartialCoverage,
                    SpeakerEvidence::SpeakerTurns => TurnDetection::SeveralVoices,
                    SpeakerEvidence::OverlappingVoices => TurnDetection::OverlappingVoices,
                    _ => TurnDetection::NoVoice,
                }
            }
        };
        let competing_speech = competing_speech(detail, segment, &other_voices);
        let already_taught = span.is_some_and(|span| {
            examples.iter().any(|example| {
                example.recording_id == input.recording_id
                    && example.track_id == track.id
                    && overlaps(span, (example.start_ms, example.end_ms))
            })
        });
        turns.push(VoiceTurn {
            segment_id: id.into(),
            assignment,
            span,
            detection,
            competing_speech,
            already_taught,
            audio: screened(id),
        });
    }

    let selection = select_voice_samples(&turns);
    let mut samples = Vec::with_capacity(selection.samples.len());
    for chosen in selection.samples {
        let segment = detail
            .segments
            .iter()
            .find(|segment| segment.id == chosen.segment_id)
            .ok_or_else(|| missing(&chosen.segment_id))?;
        samples.push(VoiceSampleCandidate {
            correction_id: correction_ids[chosen.segment_id.as_str()].clone(),
            segment_id: chosen.segment_id,
            voice: chosen.voice,
            clip: detail.reviewed_voice_clip(segment)?,
        });
    }
    let mut skipped_counts = BTreeMap::new();
    for (_, reason) in &selection.skipped {
        *skipped_counts.entry(*reason).or_default() += 1;
    }
    let mut limits = vec![
        VoiceSampleLimit::SingleSession,
        VoiceSampleLimit::PredictedSingleVoice,
        VoiceSampleLimit::AudioNotScreened,
    ];
    let voices: BTreeSet<&str> = samples.iter().map(|s| s.voice.as_str()).collect();
    if voices.len() > 1 {
        limits.push(VoiceSampleLimit::SeveralDetectedVoices(voices.len()));
    }
    if detail.segments.iter().any(|s| meeting(s).is_none()) {
        limits.push(VoiceSampleLimit::UntimedSpeech);
    }
    Ok(VoiceSampleReview {
        review_revision: revision(detail, examples, &input, &person_name)?,
        person_name,
        speaker_run_id: run.map(|run| run.run.id.clone()),
        request: input,
        samples,
        skipped: selection.skipped,
        skipped_counts,
        limits,
    })
}

fn revision(
    detail: &RecordingDetail,
    examples: &[VoiceExample],
    input: &SelectVoiceSamplesInput,
    person_name: &str,
) -> Result<String, PersistenceError> {
    use sha2::{Digest, Sha256};

    let mut segments: Vec<_> = detail.segments.iter().collect();
    segments.sort_by(|a, b| a.id.cmp(&b.id));
    let mut runs: Vec<_> = detail
        .runs
        .iter()
        .filter(|run| run.kind == "diarization")
        .collect();
    runs.sort_by(|a, b| a.id.cmp(&b.id));
    let mut used: Vec<_> = examples
        .iter()
        .filter(|example| example.recording_id == input.recording_id)
        .map(|e| (&e.id, &e.track_id, e.start_ms, e.end_ms))
        .collect();
    used.sort();
    let evidence = serde_json::to_vec(&(
        "voice-samples-v2",
        person_name,
        (
            &input.profile_id,
            &input.recording_id,
            &input.track_id,
            &input.batch_id,
        ),
        detail.transcript_revision,
        &detail.tracks,
        segments,
        runs,
        &detail.corrections,
        used,
    ))
    .map_err(PersistenceError::new)?;
    Ok(format!("{:x}", Sha256::digest(evidence)))
}

mod audition;
mod screening;
pub use audition::*;
pub use screening::*;

#[cfg(test)]
mod tests;
