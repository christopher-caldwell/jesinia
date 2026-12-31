//! The production decision beside evaluation-only alternatives. Alternatives
//! may only reconsider a single voice with partial coverage.
use jesinia_application::{RecordingDetail, attribute_speakers, select_speaker_intervals};
use jesinia_domain::{
    SpeakerInterval, TranscriptSegment,
    corrections::{SpeakerOverride, resolve},
    reconciliation::{SegmentAttribution, SpeakerEvidence},
    word_timing::{WordAttribution, reconcile_words},
};
use serde::Serialize;
use std::collections::BTreeMap;

/// Declared before any evaluation and not fitted to private recordings.
pub const MIN_VOICED_MS: i64 = 1000;
pub const MIN_WORDS: usize = 2;
pub const CUE_MIN_VOICED_MS: i64 = 1500;
pub const CUE_MIN_COVERAGE: f64 = 0.5;
pub const CUE_MAX_INTERNAL_GAP_MS: i64 = 500;
pub const CUE_MAX_EDGE_GAP_MS: i64 = 1000;
pub const CONTROL_MIN_COVERAGE: f64 = 0.5;

/// The only word timing label production word reconciliation accepts.
const ACCEPTED_LABEL: &str = "experimental_whisper_token_estimate";
const PARAKEET_LABEL: &str = "parakeet_tdt_token_estimate";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    /// Production: one voice over at least 80% of the span.
    Current,
    /// Also attribute a partial span when every timed word has that voice.
    WordSupported,
    /// Keep abstaining, and add a separate unconfirmed cue.
    TentativeCue,
    /// Not a candidate. Shows what a lower ratio alone would do.
    ControlRatio50,
}
pub const POLICIES: [Policy; 4] = [
    Policy::Current,
    Policy::WordSupported,
    Policy::TentativeCue,
    Policy::ControlRatio50,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Attribute {
        voice: String,
    },
    /// Never counts as attribution, matching or teaching evidence.
    Tentative {
        voice: String,
    },
    Abstain {
        why: &'static str,
    },
    /// A person already decided. The profile is deliberately not reported.
    HumanNamed,
    HumanUnknown,
    HumanGroup,
}

#[derive(Debug, Serialize)]
pub struct Row {
    pub id: String,
    pub track_id: Option<String>,
    pub reason: SpeakerEvidence,
    pub voices: Vec<String>,
    pub coverage: f64,
    /// Which word timing was available: whisper, parakeet or none.
    pub word_timing: &'static str,
    pub decisions: BTreeMap<Policy, Decision>,
}

/// Attribute through the production path, then ask each alternative.
pub fn evaluate(detail: &mut RecordingDetail) -> Vec<Row> {
    attribute_speakers(detail);
    let intervals = select_speaker_intervals(detail).intervals;
    detail
        .segments
        .iter()
        .zip(&detail.attributions)
        .map(|(segment, attribution)| {
            let (words, word_timing) = words(detail, segment, &intervals);
            let human = resolve(&segment.id, &detail.corrections).speaker;
            let decisions = POLICIES
                .iter()
                .map(|&policy| {
                    let decision = match &human {
                        Some(SpeakerOverride::Profile(_)) => Decision::HumanNamed,
                        Some(SpeakerOverride::Unknown) => Decision::HumanUnknown,
                        Some(SpeakerOverride::Group(_)) => Decision::HumanGroup,
                        None => decide(policy, segment, attribution, &intervals, &words),
                    };
                    (policy, decision)
                })
                .collect();
            Row {
                id: segment.id.clone(),
                track_id: segment.track_id.clone(),
                reason: attribution.speaker_evidence,
                voices: attribution.anonymous_speakers.clone(),
                coverage: attribution.speech_coverage,
                word_timing,
                decisions,
            }
        })
        .collect()
}

/// Production word reconciliation, also reading Parakeet estimates here so the
/// alternative can be measured. Production itself still ignores that label.
fn words(
    detail: &RecordingDetail,
    segment: &TranscriptSegment,
    intervals: &[SpeakerInterval],
) -> (Vec<WordAttribution>, &'static str) {
    let mut copy = segment.clone();
    let mut label = "none";
    if let Some(words) = copy.evidence["words"].as_array_mut() {
        for word in words {
            match word["timing_quality"].as_str() {
                Some(ACCEPTED_LABEL) => label = "whisper",
                Some(PARAKEET_LABEL) => {
                    label = "parakeet";
                    word["timing_quality"] = ACCEPTED_LABEL.into();
                }
                _ => {}
            }
        }
    }
    let words = reconcile_words(std::slice::from_ref(&copy), intervals, &[], &detail.tracks);
    if words.iter().all(|w| w.word.start_ms.is_none()) {
        label = "none";
    }
    (words, label)
}

fn decide(
    policy: Policy,
    segment: &TranscriptSegment,
    attribution: &SegmentAttribution,
    intervals: &[SpeakerInterval],
    words: &[WordAttribution],
) -> Decision {
    let abstain = |why| Decision::Abstain { why };
    let voice = attribution.anonymous_speakers.first().cloned();
    match (attribution.speaker_evidence, voice) {
        (SpeakerEvidence::OneVoice, Some(voice)) => Decision::Attribute { voice },
        (SpeakerEvidence::PartialCoverage, Some(voice)) => {
            if policy == Policy::Current {
                return abstain("coverage_below_80");
            }
            if policy == Policy::ControlRatio50 {
                return if attribution.speech_coverage >= CONTROL_MIN_COVERAGE {
                    Decision::Attribute { voice }
                } else {
                    abstain("coverage_below_floor")
                };
            }
            if segment.evidence["uncertain_speech"] == true {
                return abstain("uncertain_speech");
            }
            let Some(spans) = Spans::new(segment, &voice, intervals) else {
                return abstain("untimed");
            };
            if policy == Policy::WordSupported {
                if spans.voiced_ms < MIN_VOICED_MS {
                    return abstain("under_minimum_voiced_time");
                }
                if words.len() < MIN_WORDS {
                    return abstain("too_few_words_with_timing");
                }
                if words.iter().any(|w| w.word.start_ms.is_none()) {
                    return abstain("word_without_timing");
                }
                let supported = words.iter().all(|w| {
                    w.attribution.speaker_evidence == SpeakerEvidence::OneVoice
                        && w.attribution.anonymous_speakers == [voice.clone()]
                });
                return if supported {
                    Decision::Attribute { voice }
                } else {
                    abstain("word_outside_voice")
                };
            }
            if spans.voiced_ms < CUE_MIN_VOICED_MS {
                abstain("under_minimum_voiced_time")
            } else if attribution.speech_coverage < CUE_MIN_COVERAGE {
                abstain("coverage_below_floor")
            } else if spans.internal_gap_ms > CUE_MAX_INTERNAL_GAP_MS
                || spans.edge_gap_ms > CUE_MAX_EDGE_GAP_MS
            {
                abstain("unvoiced_gap_too_long")
            } else {
                Decision::Tentative { voice }
            }
        }
        (SpeakerEvidence::Untimed, _) => abstain("untimed"),
        (SpeakerEvidence::NotAnalyzed, _) => abstain("not_analyzed"),
        (SpeakerEvidence::NoSpeech, _) => abstain("no_speech"),
        (SpeakerEvidence::SpeakerTurns, _) => abstain("speaker_turns"),
        (SpeakerEvidence::OverlappingVoices, _) => abstain("overlapping_voices"),
        _ => abstain("unresolved"),
    }
}

/// One voice's clipped time within a span, and the longest unvoiced stretches.
struct Spans {
    voiced_ms: i64,
    internal_gap_ms: i64,
    edge_gap_ms: i64,
}
impl Spans {
    fn new(
        segment: &TranscriptSegment,
        voice: &str,
        intervals: &[SpeakerInterval],
    ) -> Option<Self> {
        let (start, end) = (segment.start_ms?, segment.end_ms?);
        let mut pieces: Vec<_> = intervals
            .iter()
            .filter(|i| {
                i.track_id == segment.track_id
                    && i.speaker == voice
                    && i.start_ms < end
                    && i.end_ms > start
            })
            .map(|i| (i.start_ms.max(start), i.end_ms.min(end)))
            .collect();
        pieces.sort_unstable();
        let (first, mut reached) = *pieces.first()?;
        let mut voiced_ms = reached - first;
        let mut internal_gap_ms = 0;
        for &(a, b) in &pieces[1..] {
            internal_gap_ms = internal_gap_ms.max(a - reached);
            voiced_ms += (b - a.max(reached)).max(0);
            reached = reached.max(b);
        }
        Some(Self {
            voiced_ms,
            internal_gap_ms,
            edge_gap_ms: (first - start).max(end - reached),
        })
    }
}
