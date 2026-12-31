//! Which turns of one audio source a reviewed label may cover.
//!
//! A source is where sound was captured, never who spoke. A label for a person
//! says one person spoke the proposed turns. A label for a group names a mixed
//! source and claims no identity.
//!
//! Every time here is on the meeting clock, in milliseconds, the clock that
//! transcript turns carry. Source offsets were applied when the turns and
//! speaker intervals were recorded and are not applied again.
use crate::{ValidationError, corrections::SpeakerOverride};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceLabelTarget {
    Person {
        profile_id: String,
        /// Detected voices the reviewer says are this person. Needed when the
        /// turns in scope contain more than one.
        confirmed_voices: BTreeSet<String>,
    },
    Group {
        label: String,
    },
}

/// A half-open interval the label must not reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TimeException {
    pub start_ms: i64,
    pub end_ms: i64,
}

/// What is known about one turn of the source.
#[derive(Debug, Clone)]
pub struct SourceTurn {
    pub segment_id: String,
    /// None when the turn has no reliable time on this source.
    pub span: Option<(i64, i64)>,
    /// Detected voices during the turn, or None when this source's speaker
    /// detection cannot be read against its timeline.
    pub voices: Option<BTreeSet<String>>,
    /// Two of those voices are active at once.
    pub overlapping: bool,
    /// The person's own decision, which a source label never replaces.
    pub speaker: Option<SpeakerOverride>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    UnreliableTiming,
    TimeException,
    ExplicitUnknown,
    ManualAssignment,
    DamagedSpeakerEvidence,
    OverlappingVoices,
    SpeakerTurns,
    /// The turn's voice was not confirmed as this person.
    UnconfirmedVoice,
    /// The source has several voices and none was detected for this turn.
    NoVoiceEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedTurn {
    pub segment_id: String,
    /// The detected voice, absent when none was detected for the turn.
    pub voice: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedTurn {
    pub segment_id: String,
    pub reason: SkipReason,
}

/// A turn to listen to before confirming a voice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceSample {
    pub segment_id: String,
    /// No other voice was detected in the turn.
    pub alone: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLabelSelection {
    pub proposed: Vec<ProposedTurn>,
    pub skipped: Vec<SkippedTurn>,
    /// Detected voices among the reliably timed turns outside every exception,
    /// with the number of those turns each appears in.
    pub voices: BTreeMap<String, usize>,
    /// One sample of each of those voices, taken from the same turns. A turn
    /// with that voice alone and no label of the reviewer's is preferred.
    pub samples: BTreeMap<String, VoiceSample>,
}

/// Decide each turn in scope. `turns` holds only turns of the one source.
pub fn select_turns(
    turns: &[SourceTurn],
    target: &SourceLabelTarget,
    exceptions: &[TimeException],
) -> Result<SourceLabelSelection, ValidationError> {
    if exceptions
        .iter()
        .any(|exception| exception.start_ms < 0 || exception.end_ms <= exception.start_ms)
    {
        return Err(ValidationError(
            "a time exception needs increasing nonnegative meeting times".into(),
        ));
    }
    let excepted = |(start, end): (i64, i64)| {
        exceptions
            .iter()
            .any(|exception| start < exception.end_ms && end > exception.start_ms)
    };
    let mut voices = BTreeMap::<String, usize>::new();
    let mut samples = BTreeMap::<String, ((bool, bool), VoiceSample)>::new();
    for turn in turns {
        if turn.span.is_some_and(|span| !excepted(span)) {
            for voice in turn.voices.iter().flatten() {
                *voices.entry(voice.clone()).or_default() += 1;
                let alone =
                    !turn.overlapping && turn.voices.as_ref().is_some_and(|all| all.len() == 1);
                // Lower is better; the earliest turn wins a tie.
                let rank = (!alone, turn.speaker.is_some());
                if samples.get(voice).is_none_or(|(best, _)| rank < *best) {
                    let sample = VoiceSample {
                        segment_id: turn.segment_id.clone(),
                        alone,
                    };
                    samples.insert(voice.clone(), (rank, sample));
                }
            }
        }
    }
    let confirmed = match target {
        SourceLabelTarget::Person {
            confirmed_voices, ..
        } => {
            if confirmed_voices
                .iter()
                .any(|voice| !voices.contains_key(voice))
            {
                return Err(ValidationError(
                    "a confirmed voice is not among the turns in scope".into(),
                ));
            }
            Some(confirmed_voices)
        }
        SourceLabelTarget::Group { label } => {
            if label.trim().is_empty()
                || label.chars().count() > 500
                || label.chars().any(char::is_control)
            {
                return Err(ValidationError(
                    "a group label must contain 1–500 characters on one line".into(),
                ));
            }
            None
        }
    };
    let several = voices.len() > 1;
    let decide = |turn: &SourceTurn| -> Result<Option<String>, SkipReason> {
        let span = turn.span.ok_or(SkipReason::UnreliableTiming)?;
        if excepted(span) {
            return Err(SkipReason::TimeException);
        }
        match turn.speaker {
            Some(SpeakerOverride::Unknown) => return Err(SkipReason::ExplicitUnknown),
            Some(SpeakerOverride::Profile(_) | SpeakerOverride::Group(_)) => {
                return Err(SkipReason::ManualAssignment);
            }
            None => {}
        }
        let detected = turn
            .voices
            .as_ref()
            .ok_or(SkipReason::DamagedSpeakerEvidence)?;
        if detected.len() > 1 {
            return Err(if turn.overlapping {
                SkipReason::OverlappingVoices
            } else {
                SkipReason::SpeakerTurns
            });
        }
        let voice = detected.first().cloned();
        if let Some(confirmed) = confirmed {
            match &voice {
                Some(voice) if (several || !confirmed.is_empty()) && !confirmed.contains(voice) => {
                    return Err(SkipReason::UnconfirmedVoice);
                }
                None if several => return Err(SkipReason::NoVoiceEvidence),
                _ => {}
            }
        }
        Ok(voice)
    };
    let mut selection = SourceLabelSelection::default();
    for turn in turns {
        let segment_id = turn.segment_id.clone();
        match decide(turn) {
            Ok(voice) => selection.proposed.push(ProposedTurn { segment_id, voice }),
            Err(reason) => selection.skipped.push(SkippedTurn { segment_id, reason }),
        }
    }
    selection.voices = voices;
    selection.samples = samples
        .into_iter()
        .map(|(voice, (_, sample))| (voice, sample))
        .collect();
    Ok(selection)
}
