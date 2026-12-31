//! Labeled synthetic spans. `truth` is the one voice that spoke all of a span,
//! or `None` when a correct system must not attribute it.
use crate::policy::{Decision, POLICIES, Policy, Row, evaluate};
use jesinia_application::RecordingDetail;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const A: &str = "mic:SPEAKER_00";
const B: &str = "mic:SPEAKER_01";

pub struct Case {
    pub id: &'static str,
    pub truth: Option<&'static str>,
    span: Option<(i64, i64)>,
    voices: &'static [(i64, i64, &'static str)],
    /// Another source's voices, which must never attribute this span.
    other: &'static [(i64, i64)],
    words: &'static [(i64, i64)],
    label: &'static str,
    uncertain: bool,
    correction: Option<&'static str>,
}

fn case(
    id: &'static str,
    truth: Option<&'static str>,
    voices: &'static [(i64, i64, &'static str)],
    words: &'static [(i64, i64)],
) -> Case {
    Case {
        id,
        truth,
        span: Some((0, 4000)),
        voices,
        other: &[],
        words,
        label: "experimental_whisper_token_estimate",
        uncertain: false,
        correction: None,
    }
}

const EARLY: &[(i64, i64, &str)] = &[(0, 2400, A)];
const EARLY_WORDS: &[(i64, i64)] = &[(100, 700), (900, 1500), (1700, 2300)];
const ALL_WORDS: &[(i64, i64)] = &[(100, 700), (900, 1500), (2700, 3300), (3400, 3900)];

pub fn cases() -> Vec<Case> {
    let a = Some(A);
    vec![
        case("clean_single_voice", a, &[(0, 4000, A)], ALL_WORDS),
        case("trailing_silence", a, EARLY, EARLY_WORDS),
        case(
            "leading_silence",
            a,
            &[(1600, 4000, A)],
            &[(1700, 2300), (2500, 3100), (3300, 3900)],
        ),
        // The same intervals with different truths: intervals alone cannot tell.
        case("missed_speech_same_voice", a, EARLY, ALL_WORDS),
        case("missed_speech_other_voice", None, EARLY, ALL_WORDS),
        case(
            "word_estimates_squeezed_into_voice",
            None,
            EARLY,
            EARLY_WORDS,
        ),
        case(
            "long_internal_gap",
            None,
            &[(0, 1200, A), (2800, 4000, A)],
            &[(100, 700), (1600, 2200), (3000, 3600)],
        ),
        case(
            "short_internal_pause",
            a,
            &[(0, 1500, A), (1900, 3000, A)],
            &[(100, 700), (800, 1400), (2000, 2900)],
        ),
        case(
            "weak_fragments",
            None,
            &[
                (0, 200, A),
                (1200, 1400, A),
                (2400, 2600, A),
                (3600, 3800, A),
            ],
            &[(0, 200), (1200, 1400)],
        ),
        Case {
            span: Some((0, 1500)),
            ..case(
                "short_partial_span",
                a,
                &[(0, 900, A)],
                &[(0, 400), (450, 850)],
            )
        },
        Case {
            span: Some((0, 40)),
            ..case("tiny_fully_voiced_span", a, &[(0, 40, A)], &[])
        },
        Case {
            span: Some((1000, 1000)),
            ..case("zero_duration_span", a, &[(0, 4000, A)], &[])
        },
        Case {
            span: None,
            ..case("untimed_span", a, &[(0, 4000, A)], &[])
        },
        case(
            "unmarked_interjection_in_strong_span",
            None,
            &[(0, 3400, A)],
            ALL_WORDS,
        ),
        case(
            "split_turns",
            None,
            &[(0, 2000, A), (2000, 4000, B)],
            ALL_WORDS,
        ),
        case(
            "brief_second_voice",
            None,
            &[(0, 3800, A), (3800, 4000, B)],
            ALL_WORDS,
        ),
        case(
            "overlapping_voices",
            None,
            &[(0, 3000, A), (2500, 4000, B)],
            ALL_WORDS,
        ),
        Case {
            other: &[(0, 4000)],
            ..case("voice_only_on_other_source", None, &[], ALL_WORDS)
        },
        Case {
            other: &[(2400, 4000)],
            ..case("other_source_beside_partial_voice", a, EARLY, EARLY_WORDS)
        },
        case("no_marked_voice", None, &[], ALL_WORDS),
        Case {
            uncertain: true,
            ..case("uncertain_speech_partial", None, EARLY, EARLY_WORDS)
        },
        Case {
            label: "parakeet_tdt_token_estimate",
            ..case("parakeet_trailing_silence", a, EARLY, EARLY_WORDS)
        },
        Case {
            correction: Some("unknown"),
            ..case("manual_unknown", None, EARLY, EARLY_WORDS)
        },
        Case {
            correction: Some("assign"),
            ..case("manual_person", None, EARLY, EARLY_WORDS)
        },
        Case {
            correction: Some("edit"),
            ..case("text_correction_only", a, EARLY, EARLY_WORDS)
        },
    ]
}

impl Case {
    /// A recording with one completed full-source run, as the library reads it.
    pub fn detail(&self) -> RecordingDetail {
        let track = |id: &str, kind: &str| {
            json!({"id":id,"recording_id":"r","kind":kind,"path":"synthetic","start_offset_ms":0,
                "sample_rate":16000,"duration_ms":10000,"available":true,"size_bytes":null,
                "modified_unix_ms":null,"provenance":{}})
        };
        let interval = |track: &str, start: i64, end: i64, speaker: &str| json!({"start_ms":start,"end_ms":end,"speaker":speaker,"track_id":track});
        let run = |track: &str, intervals: Vec<Value>| {
            json!({"id":format!("diarize-{track}"),"recording_id":"r","kind":"diarization",
                "model":"synthetic","model_revision":"1","status":"completed","started_at":"",
                "completed_at":null,"configuration":{"track":{"id":track},"request":{}},
                "result":{"intervals":intervals},"error":null})
        };
        let words: Vec<_> = self
            .words
            .iter()
            .enumerate()
            .map(|(n, &(a, b))| {
                json!({"text":format!("w{n}"),"local_start_ms":a,"local_end_ms":b,
                    "start_ms":a,"end_ms":b,"timing_quality":self.label})
            })
            .collect();
        let text = (0..words.len())
            .map(|n| format!("w{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        let corrections = self.correction.map(|action| {
            json!({"id":"c","segment_id":self.id,"action":action,"created_at":"",
                "profile_id":(action == "assign").then_some("synthetic-person"),
                "replacement_text":(action == "edit").then_some("changed")})
        });
        serde_json::from_value(json!({
            "recording":{"id":"r","source_key":"synthetic","source_kind":"meeting",
                "source_title":"synthetic","title_override":null,"created_at":"",
                "duration_ms":null,"metadata":{}},
            "tracks":[track("mic","microphone"),track("sys","system")],
            "segments":[{"id":self.id,"recording_id":"r","run_id":"asr","track_id":"mic",
                "ordinal":0,"start_ms":self.span.map(|s| s.0),"end_ms":self.span.map(|s| s.1),
                "text":text,"speaker_claim":null,
                "evidence":{"word_timing_version":1,"words":words,"uncertain_speech":self.uncertain}}],
            "runs":[
                run("mic", self.voices.iter().map(|&(a, b, v)| interval("mic", a, b, v)).collect()),
                run("sys", self.other.iter().map(|&(a, b)| interval("sys", a, b, "sys:SPEAKER_00")).collect()),
            ],
            "corrections":corrections.into_iter().collect::<Vec<_>>(),
            "attributions":[],"unmapped_corrected_segments":[]
        }))
        .expect("synthetic case matches the domain types")
    }
}

/// Anonymous segment attribution only. Human decisions are outside every
/// model denominator, and cues never count as attribution.
#[derive(Debug, Default, Serialize, PartialEq, Eq)]
pub struct Score {
    pub attributable_spans: usize,
    pub correct_attributions: usize,
    pub wrong_voice_attributions: usize,
    pub missed_attributions: usize,
    pub must_abstain_spans: usize,
    pub false_attributions: usize,
    pub correct_abstentions: usize,
    pub cues_on_attributable_spans: usize,
    pub cues_with_wrong_voice: usize,
    pub cues_on_must_abstain_spans: usize,
    pub human_decisions_preserved: usize,
    pub improved_over_current: Vec<&'static str>,
    pub regressed_from_current: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Labeled {
    pub truth: Option<&'static str>,
    #[serde(flatten)]
    pub row: Row,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub kind: &'static str,
    pub identity_accuracy: &'static str,
    pub scores: BTreeMap<Policy, Score>,
    pub rows: Vec<Labeled>,
}

/// An attribution or abstention is right; a cue changes neither.
fn right(truth: Option<&str>, decision: &Decision) -> bool {
    match decision {
        Decision::Attribute { voice } => truth == Some(voice.as_str()),
        _ => truth.is_none(),
    }
}

pub fn report() -> Report {
    let mut scores: BTreeMap<_, _> = POLICIES.map(|p| (p, Score::default())).into();
    let mut rows = vec![];
    for case in cases() {
        let row = evaluate(&mut case.detail()).remove(0);
        let current = &row.decisions[&Policy::Current];
        for (policy, decision) in &row.decisions {
            let score = scores.get_mut(policy).expect("every policy has a score");
            if matches!(decision, Decision::HumanNamed | Decision::HumanUnknown) {
                score.human_decisions_preserved += 1;
                continue;
            }
            match case.truth {
                Some(truth) => {
                    score.attributable_spans += 1;
                    match decision {
                        Decision::Attribute { voice } if voice == truth => {
                            score.correct_attributions += 1
                        }
                        Decision::Attribute { .. } => score.wrong_voice_attributions += 1,
                        Decision::Tentative { voice } => {
                            score.missed_attributions += 1;
                            score.cues_on_attributable_spans += 1;
                            score.cues_with_wrong_voice += usize::from(voice != truth);
                        }
                        _ => score.missed_attributions += 1,
                    }
                }
                None => {
                    score.must_abstain_spans += 1;
                    match decision {
                        Decision::Attribute { .. } => score.false_attributions += 1,
                        other => {
                            score.correct_abstentions += 1;
                            score.cues_on_must_abstain_spans +=
                                usize::from(matches!(other, Decision::Tentative { .. }));
                        }
                    }
                }
            }
            match (right(case.truth, current), right(case.truth, decision)) {
                (false, true) => score.improved_over_current.push(case.id),
                (true, false) => score.regressed_from_current.push(case.id),
                _ => {}
            }
        }
        rows.push(Labeled {
            truth: case.truth,
            row,
        });
    }
    Report {
        kind: "synthetic_labeled_segment_attribution",
        identity_accuracy: "not_measured",
        scores,
        rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jesinia_application::attribute_speakers;
    use jesinia_domain::reconciliation::SpeakerEvidence;

    #[test]
    fn declared_policies_have_these_synthetic_counts() {
        let scores = report().scores;
        let counts = |p| {
            let s: &Score = &scores[&p];
            [
                s.correct_attributions,
                s.attributable_spans,
                s.false_attributions,
                s.must_abstain_spans,
                s.cues_on_attributable_spans,
                s.cues_on_must_abstain_spans,
                s.human_decisions_preserved,
            ]
        };
        assert_eq!(counts(Policy::Current), [2, 12, 1, 11, 0, 0, 2]);
        assert_eq!(counts(Policy::WordSupported), [8, 12, 2, 11, 0, 0, 2]);
        assert_eq!(counts(Policy::TentativeCue), [2, 12, 1, 11, 1, 0, 2]);
        assert_eq!(counts(Policy::ControlRatio50), [10, 12, 5, 11, 0, 0, 2]);
        assert_eq!(
            scores[&Policy::WordSupported].regressed_from_current,
            ["word_estimates_squeezed_into_voice"]
        );
    }

    #[test]
    fn alternatives_only_reconsider_a_single_partial_voice() {
        for row in report().rows {
            let current = &row.row.decisions[&Policy::Current];
            for decision in row.row.decisions.values() {
                if row.row.reason != SpeakerEvidence::PartialCoverage {
                    assert_eq!(decision, current, "{}", row.row.id);
                }
                if let Decision::Attribute { voice } | Decision::Tentative { voice } = decision {
                    assert_eq!(
                        row.row.voices,
                        std::slice::from_ref(voice),
                        "{}",
                        row.row.id
                    );
                }
            }
            assert!(
                !matches!(
                    row.row.decisions[&Policy::TentativeCue],
                    Decision::Attribute { .. }
                ) || matches!(current, Decision::Attribute { .. }),
                "a cue was promoted for {}",
                row.row.id
            );
        }
    }

    #[test]
    fn current_policy_is_the_production_attribution() {
        for case in cases().iter().filter(|c| c.correction.is_none()) {
            let mut detail = case.detail();
            attribute_speakers(&mut detail);
            let production = detail.attributions[0].state == "anonymous_model_attribution";
            let row = evaluate(&mut case.detail()).remove(0);
            assert_eq!(
                matches!(row.decisions[&Policy::Current], Decision::Attribute { .. }),
                production,
                "{}",
                case.id
            );
        }
    }

    #[test]
    fn production_still_treats_parakeet_word_estimates_as_untimed() {
        let case = cases()
            .into_iter()
            .find(|c| c.id == "parakeet_trailing_silence")
            .unwrap();
        let mut detail = case.detail();
        attribute_speakers(&mut detail);
        assert!(
            detail
                .word_attributions
                .iter()
                .all(|w| w.word.start_ms.is_none())
        );
        assert_eq!(evaluate(&mut case.detail())[0].word_timing, "parakeet");
    }
}
