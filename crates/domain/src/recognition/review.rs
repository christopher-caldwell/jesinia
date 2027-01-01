//! An explicitly requested comparison of one voice for review, usable from the
//! first meeting. Automatic recognition and the typed-policy comparison are
//! separate paths with their own rules.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The vector space of both speakrs builds. Their revisions stay apart.
pub const WESPEAKER_SPACE: &str = "wespeaker-voxceleb-resnet34";

/// The vector space and revision a runtime voice model reports when it runs from
/// this catalog revision. Output labeled otherwise comes from other weights or
/// another pipeline. Changing how a model embeds changes its revision here.
pub fn embedding_identity(
    runtime_model: &str,
    catalog_revision: &str,
) -> Option<(&'static str, String)> {
    let (space, pipeline) = match runtime_model {
        "speakrs-community-1-coreml" => (WESPEAKER_SPACE, "speakrs-0.7.0:masked-window-v1:coreml"),
        "speakrs-community-1-cpu" => (WESPEAKER_SPACE, "speakrs-0.7.0:masked-window-v1:cpu"),
        REDIMNET2_B2 => (REDIMNET2_B2, "onnx-cpu:waveform16k-v1"),
        _ => return None,
    };
    Some((space, format!("{catalog_revision}:{pipeline}")))
}

/// Speech to compare. The caller vouches that it holds one voice without overlap.
#[derive(Debug, Clone, Copy)]
pub struct ReviewCandidate<'a> {
    pub recording_id: &'a str,
    pub track_id: &'a str,
    pub capture_domain: &'a str,
    /// Times on the candidate's own source.
    pub start_ms: i64,
    pub end_ms: i64,
    /// The embedding's vector space and revision.
    pub model: &'a str,
    pub revision: &'a str,
    pub vector: &'a [f32],
}
/// Why no name is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewUnresolved {
    /// This voice model has no review rules.
    UnsupportedModel,
    /// Nobody has a verified clip for this model, revision and kind of source.
    NoCompatibleReferences,
    /// Verified clips exist, but none may be used for this speech.
    ReferencesExcluded,
    /// The closest person has too few separate recordings.
    NotEnoughRecordings,
    BelowScore,
    /// The closest two people are not far enough apart.
    Ambiguous,
    Tied,
}
/// How many otherwise compatible clips were set aside, and why.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ExcludedReferences {
    /// The speech being compared, by time or by an identical vector.
    pub self_match: usize,
    /// On another source of this recording that can't be placed in time.
    pub unaligned: usize,
    /// From this recording, for a model that needs independent recordings.
    pub same_recording: usize,
    /// The same speech verified as two different people.
    pub conflicting: usize,
    /// A repeat of evidence already counted.
    pub duplicate: usize,
}
#[derive(Debug, Clone)]
pub struct ReviewComparison {
    /// A name is suggested exactly when `unresolved` is `None`.
    pub decision: IdentityDecision,
    pub unresolved: Option<ReviewUnresolved>,
    pub excluded: ExcludedReferences,
    /// The rules applied; absent for an unsupported model.
    pub policy: Option<MatchPolicy>,
    pub single_candidate_minimum_score: Option<f64>,
}

/// Cautious score, separation and lone-candidate guards. A reviewed WeSpeaker
/// comparison accepts one recording, including this one. ReDimNet2 keeps its
/// two independent recordings.
fn review_rules(space: &str) -> Option<(MatchPolicy, f64, ReferenceScoring)> {
    let (runtime, recordings, scoring) = match space {
        WESPEAKER_SPACE => ("speakrs-community-1-cpu", 1, ReferenceScoring::Mean),
        REDIMNET2_B2 => (REDIMNET2_B2, 2, ReferenceScoring::StrongestIndependent),
        _ => return None,
    };
    let (mut policy, single) = SuggestionStrictness::Cautious.rules(runtime)?;
    policy.minimum_examples = recordings;
    Some((policy, single, scoring))
}

/// Whether two spans of one recording share time, or `None` when they are on
/// different sources and either can't be placed on the meeting clock.
fn overlaps(
    first: (&str, i64, i64),
    second: (&str, i64, i64),
    offsets: &BTreeMap<String, i64>,
) -> Option<bool> {
    let (a, b) = if first.0 == second.0 {
        (0, 0)
    } else {
        (*offsets.get(first.0)?, *offsets.get(second.0)?)
    };
    Some(
        first.1.saturating_add(a) < second.2.saturating_add(b)
            && first.2.saturating_add(a) > second.1.saturating_add(b),
    )
}

fn span(example: &VoiceExample) -> (&str, i64, i64) {
    (&example.track_id, example.start_ms, example.end_ms)
}

/// Whether two clips hold some of the same speech, as far as their own
/// recording can show. The offsets place only the reviewed recording's sources,
/// so elsewhere just one source's own times are compared.
fn share_speech(
    one: &VoiceExample,
    other: &VoiceExample,
    reviewed_recording: &str,
    meeting_offsets: &BTreeMap<String, i64>,
) -> bool {
    let unplaced = BTreeMap::new();
    let offsets = if one.recording_id == reviewed_recording {
        meeting_offsets
    } else {
        &unplaced
    };
    one.recording_id == other.recording_id
        && overlaps(span(one), span(other), offsets) == Some(true)
}

/// Compares without changing anything. `meeting_offsets` holds the meeting
/// position of each source of the candidate's recording whose timing is known.
pub fn compare_for_review(
    candidate: ReviewCandidate<'_>,
    meeting_offsets: &BTreeMap<String, i64>,
    examples: &[VoiceExample],
) -> Result<ReviewComparison, ValidationError> {
    let length = candidate.end_ms.saturating_sub(candidate.start_ms);
    if candidate.start_ms < 0 || !(MINIMUM_REFERENCE_MS..=30_000).contains(&length) {
        return Err(ValidationError(
            "comparison needs a 3–30 second clean sample".into(),
        ));
    }
    if cosine(candidate.vector, candidate.vector).is_none() {
        return Err(ValidationError(
            "embedding must be finite, nonempty and nonzero".into(),
        ));
    }
    let mut excluded = ExcludedReferences::default();
    let Some((policy, single, scoring)) = review_rules(candidate.model) else {
        return Ok(ReviewComparison {
            decision: IdentityDecision {
                suggested_profile: None,
                candidates: vec![],
                reason: "unknown_unsupported_model".into(),
                reference_scoring: ReferenceScoring::Mean,
            },
            unresolved: Some(ReviewUnresolved::UnsupportedModel),
            excluded,
            policy: None,
            single_candidate_minimum_score: None,
        });
    };
    let mut compatible: Vec<_> = examples
        .iter()
        .filter(|e| {
            is_comparable(
                e,
                candidate.model,
                candidate.revision,
                candidate.capture_domain,
            )
        })
        .collect();
    // Longest first, as scoring does, so the same clips win in any input order.
    let length = |e: &VoiceExample| e.end_ms.saturating_sub(e.start_ms);
    compatible.sort_by(|a, b| length(b).cmp(&length(a)).then_with(|| a.id.cmp(&b.id)));
    // Speech that two people are said to have spoken is evidence for neither.
    let conflicting: BTreeSet<&str> = compatible
        .iter()
        .filter(|one| {
            compatible.iter().any(|other| {
                one.profile_id != other.profile_id
                    && (one.vector == other.vector
                        || share_speech(one, other, candidate.recording_id, meeting_offsets))
            })
        })
        .map(|example| example.id.as_str())
        .collect();
    let mut usable: Vec<VoiceExample> = vec![];
    let here = (candidate.track_id, candidate.start_ms, candidate.end_ms);
    for example in compatible {
        if example.vector == candidate.vector {
            excluded.self_match += 1;
            continue;
        }
        if example.recording_id == candidate.recording_id {
            if scoring == ReferenceScoring::StrongestIndependent {
                excluded.same_recording += 1;
                continue;
            }
            match overlaps(here, span(example), meeting_offsets) {
                None => {
                    excluded.unaligned += 1;
                    continue;
                }
                Some(true) => {
                    excluded.self_match += 1;
                    continue;
                }
                Some(false) => {}
            }
        }
        if conflicting.contains(example.id.as_str()) {
            excluded.conflicting += 1;
        } else if usable.iter().any(|kept| {
            kept.profile_id == example.profile_id
                && (kept.vector == example.vector
                    || share_speech(example, kept, candidate.recording_id, meeting_offsets))
        }) {
            excluded.duplicate += 1;
        } else {
            usable.push(example.clone());
        }
    }
    // A second clip of the same person adds evidence but no competing
    // identity. Keep the lone-person guard across repeated review passes.
    // Pinned scoring only applies this floor when no runner-up qualifies.
    let single = if candidate.model == WESPEAKER_SPACE {
        single.max(0.80)
    } else {
        single
    };
    let mut decision = suggest_pinned(
        candidate.vector,
        candidate.model,
        candidate.revision,
        candidate.capture_domain,
        &usable,
        PinnedRules {
            policy: &policy,
            scoring,
            single_candidate_minimum_score: Some(single),
        },
    )?;
    let unresolved = match (&decision.suggested_profile, decision.candidates.as_slice()) {
        (Some(_), _) => None,
        (None, []) if excluded == ExcludedReferences::default() => {
            Some(ReviewUnresolved::NoCompatibleReferences)
        }
        (None, []) => Some(ReviewUnresolved::ReferencesExcluded),
        (None, [best, second, ..]) if best.score == second.score => Some(ReviewUnresolved::Tied),
        (None, [best, ..]) if best.examples < policy.minimum_examples => {
            Some(ReviewUnresolved::NotEnoughRecordings)
        }
        (None, [best, second, ..]) if best.score - second.score < policy.minimum_margin => {
            Some(ReviewUnresolved::Ambiguous)
        }
        (None, _) => Some(ReviewUnresolved::BelowScore),
    };
    if unresolved == Some(ReviewUnresolved::ReferencesExcluded) {
        decision.reason = "unknown_references_excluded".into();
    }
    Ok(ReviewComparison {
        decision,
        unresolved,
        excluded,
        policy: Some(policy),
        single_candidate_minimum_score: Some(single),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A verified 4-second clip whose vector points along one person's axis.
    fn clip(person: &str, axis: usize, recording: &str, start_ms: i64) -> VoiceExample {
        let mut vector = vec![0.; 4];
        vector[axis] = 1.;
        VoiceExample {
            id: format!("{person}-{recording}-{start_ms}"),
            profile_id: person.into(),
            recording_id: recording.into(),
            track_id: "system".into(),
            start_ms,
            end_ms: start_ms + 4000,
            model: WESPEAKER_SPACE.into(),
            revision: "1".into(),
            capture_domain: "system".into(),
            vector,
            verified_at: "2026-01-01T00:00:00Z".into(),
        }
    }
    /// A voice with these similarities to the first two axes.
    fn voice(first: f32, second: f32) -> [f32; 4] {
        [
            first,
            second,
            (1. - first * first - second * second).sqrt(),
            0.,
        ]
    }
    /// Compares speech at 20–28 s of the system source of meeting "now".
    fn compare(vector: [f32; 4], examples: &[VoiceExample]) -> ReviewComparison {
        compare_in(WESPEAKER_SPACE, vector, &BTreeMap::new(), examples)
    }
    fn compare_in(
        model: &str,
        vector: [f32; 4],
        offsets: &BTreeMap<String, i64>,
        examples: &[VoiceExample],
    ) -> ReviewComparison {
        let candidate = ReviewCandidate {
            recording_id: "now",
            track_id: "system",
            capture_domain: "system",
            start_ms: 20_000,
            end_ms: 28_000,
            model,
            revision: "1",
            vector: &vector,
        };
        compare_for_review(candidate, offsets, examples).unwrap()
    }
    fn named(result: &ReviewComparison) -> Option<&str> {
        assert_eq!(
            result.decision.suggested_profile.is_none(),
            result.unresolved.is_some()
        );
        result.decision.suggested_profile.as_deref()
    }

    #[test]
    fn review_names_from_the_first_meeting_without_counting_clips_as_recordings() {
        let clips = [
            clip("alex", 0, "now", 0),
            clip("alex", 0, "now", 5000),
            clip("alex", 0, "now", 40_000),
        ];
        let mut distinct = clips.clone();
        for (n, example) in distinct.iter_mut().enumerate() {
            example.vector[3] = n as f32 * 0.01;
        }
        let result = compare(voice(0.9, 0.), &distinct);
        assert_eq!(named(&result), Some("alex"));
        assert_eq!(result.decision.candidates[0].examples, 1);
        assert_eq!(result.policy.unwrap().minimum_examples, 1);
        // Identical vectors are one piece of evidence.
        assert_eq!(compare(voice(0.9, 0.), &clips).excluded.duplicate, 2);
    }

    fn perturbed(mut example: VoiceExample, id: &str, tilt: f32) -> VoiceExample {
        example.id = id.into();
        example.vector[3] = tilt;
        example
    }

    #[test]
    fn review_counts_overlapping_speech_once_in_any_input_order() {
        let first = clip("alex", 0, "earlier", 0);
        let distinct = perturbed(clip("alex", 0, "another", 0), "distinct", 0.4);
        // The same interval embedded again, then a window that partly repeats it.
        for start in [0, 2000] {
            let again = perturbed(clip("alex", 0, "earlier", start), "zz-again", 0.9);
            let without = compare(voice(0.9, 0.), &[first.clone(), distinct.clone()]);
            for examples in [
                [first.clone(), again.clone(), distinct.clone()],
                [distinct.clone(), again.clone(), first.clone()],
                [again.clone(), distinct.clone(), first.clone()],
            ] {
                let result = compare(voice(0.9, 0.), &examples);
                assert_eq!(result.excluded.duplicate, 1);
                assert_eq!(result.decision.candidates[0].examples, 2);
                assert_eq!(
                    result.decision.candidates[0].score,
                    without.decision.candidates[0].score
                );
            }
        }
        // Clips that only touch are separate speech.
        let next = perturbed(clip("alex", 0, "earlier", 4000), "next", 0.2);
        let result = compare(voice(0.9, 0.), &[first, next]);
        assert_eq!(result.excluded.duplicate, 0);
    }

    #[test]
    fn review_places_sources_only_within_the_reviewed_meeting() {
        let offsets = BTreeMap::from([("system".into(), 0), ("backup".into(), 1000)]);
        let pair = |recording: &str, person: &str, axis| {
            let first = clip("alex", 0, recording, 0);
            let mut second = perturbed(clip(person, axis, recording, 0), "second", 0.3);
            second.track_id = "backup".into();
            compare_in(WESPEAKER_SPACE, voice(0.9, 0.), &offsets, &[first, second]).excluded
        };
        assert_eq!(pair("now", "alex", 0).duplicate, 1);
        assert_eq!(pair("now", "sam", 1).conflicting, 2);
        // Another recording's sources are not on this meeting's clock.
        assert_eq!(pair("earlier", "alex", 0), ExcludedReferences::default());
        assert_eq!(pair("earlier", "sam", 1), ExcludedReferences::default());
    }

    #[test]
    fn review_never_matches_speech_with_itself() {
        let overlapping = [clip("alex", 0, "now", 17_000)];
        let result = compare(voice(0.9, 0.), &overlapping);
        assert_eq!(
            result.unresolved,
            Some(ReviewUnresolved::ReferencesExcluded)
        );
        assert_eq!(result.excluded.self_match, 1);
        assert!(result.decision.candidates.is_empty());
        // The same audio under another recording, as after a second import.
        let mut copy = clip("alex", 0, "imported-again", 0);
        copy.vector = voice(0.9, 0.).to_vec();
        let result = compare(voice(0.9, 0.), &[copy]);
        assert_eq!(result.excluded.self_match, 1);
        assert_eq!(named(&result), None);
        // A clip that ends where the speech starts does not overlap it.
        let adjacent = [clip("alex", 0, "now", 16_000)];
        assert_eq!(named(&compare(voice(0.9, 0.), &adjacent)), Some("alex"));
    }

    #[test]
    fn review_uses_another_source_of_this_meeting_only_when_it_can_be_placed() {
        let mut other = clip("alex", 0, "now", 0);
        other.track_id = "backup".into();
        let examples = [other];
        let unknown = compare(voice(0.9, 0.), &examples);
        assert_eq!(
            unknown.unresolved,
            Some(ReviewUnresolved::ReferencesExcluded)
        );
        assert_eq!(unknown.excluded.unaligned, 1);
        let placed = |backup| {
            compare_in(
                WESPEAKER_SPACE,
                voice(0.9, 0.),
                &BTreeMap::from([("system".into(), 0), ("backup".into(), backup)]),
                &examples,
            )
        };
        assert_eq!(placed(22_000).excluded.self_match, 1);
        assert_eq!(named(&placed(100)), Some("alex"));
    }

    #[test]
    fn review_ignores_other_domains_revisions_and_models() {
        let mut microphone = clip("alex", 0, "earlier", 0);
        microphone.capture_domain = "microphone".into();
        let mut revision = clip("alex", 0, "earlier", 5000);
        revision.revision = "2".into();
        let mut model = clip("alex", 0, "earlier", 10_000);
        model.model = REDIMNET2_B2.into();
        let mut unverified = clip("alex", 0, "earlier", 15_000);
        unverified.verified_at.clear();
        let result = compare(voice(0.9, 0.), &[microphone, revision, model, unverified]);
        assert_eq!(
            result.unresolved,
            Some(ReviewUnresolved::NoCompatibleReferences)
        );
        let unsupported = compare_in("another-model", voice(0.9, 0.), &BTreeMap::new(), &[]);
        assert_eq!(
            unsupported.unresolved,
            Some(ReviewUnresolved::UnsupportedModel)
        );
    }

    #[test]
    fn review_guards_one_person_ambiguity_ties_and_a_stranger_mid_call() {
        let alex = clip("alex", 0, "now", 0);
        let sam = clip("sam", 1, "now", 5000);
        let one = [alex.clone()];
        let two = [alex, sam];
        // Local Core ML comparison of synthetic voices gave 0.716 for a
        // caller and 0.919 for returning speech. These are not probabilities.
        for refs in [&one[..], &[one[0].clone(), one[0].clone()][..]] {
            assert_eq!(
                compare(voice(0.716, 0.), refs).unresolved,
                Some(ReviewUnresolved::BelowScore)
            );
            assert_eq!(named(&compare(voice(0.919, 0.), refs)), Some("alex"));
        }
        // After a verified return in the second meeting, the caller
        // averaged 0.763 across two distinct references for the same person.
        let extra = perturbed(clip("alex", 0, "second", 0), "return", 0.02);
        let repeated = [one[0].clone(), extra];
        assert_eq!(
            compare(voice(0.763, 0.), &repeated).unresolved,
            Some(ReviewUnresolved::BelowScore)
        );
        assert_eq!(named(&compare(voice(0.919, 0.), &repeated)), Some("alex"));
        assert_eq!(
            compare(voice(0.68, 0.), &one).unresolved,
            Some(ReviewUnresolved::BelowScore)
        );
        assert_eq!(named(&compare(voice(0.71, 0.30), &two)), Some("alex"));
        assert_eq!(
            compare(voice(0.70, 0.66), &two).unresolved,
            Some(ReviewUnresolved::Ambiguous)
        );
        assert_eq!(
            compare(voice(0.70, 0.70), &two).unresolved,
            Some(ReviewUnresolved::Tied)
        );
        // The recorded unfamiliar score, alone and against weaker people.
        for (examples, weaker) in [(&one[..], 0.), (&two[..], 0.), (&two[..], 0.45)] {
            let result = compare(voice(0.558, weaker), examples);
            assert_eq!(result.unresolved, Some(ReviewUnresolved::BelowScore));
        }
    }

    #[test]
    fn review_sets_aside_speech_verified_as_two_people() {
        let alex = clip("alex", 0, "earlier", 0);
        let sam = clip("sam", 1, "earlier", 2000);
        let result = compare(voice(0.9, 0.), &[alex, sam]);
        assert_eq!(result.excluded.conflicting, 2);
        assert_eq!(
            result.unresolved,
            Some(ReviewUnresolved::ReferencesExcluded)
        );
    }

    #[test]
    fn a_later_review_uses_newly_verified_and_cross_meeting_clips() {
        let speech = voice(0.9, 0.);
        let mut examples = vec![];
        assert_eq!(
            compare(speech, &examples).unresolved,
            Some(ReviewUnresolved::NoCompatibleReferences)
        );
        examples.push(clip("alex", 0, "earlier", 0));
        assert_eq!(named(&compare(speech, &examples)), Some("alex"));
    }

    #[test]
    fn review_keeps_redimnet_independent_recordings() {
        let redimnet = |recording: &str, start: i64, tilt: f32| {
            let mut example = clip("alex", 0, recording, start);
            example.model = REDIMNET2_B2.into();
            example.vector[3] = tilt;
            example
        };
        let run = |examples: &[VoiceExample]| {
            compare_in(REDIMNET2_B2, voice(0.9, 0.), &BTreeMap::new(), examples)
        };
        let here = run(&[redimnet("now", 0, 0.)]);
        assert_eq!(here.unresolved, Some(ReviewUnresolved::ReferencesExcluded));
        assert_eq!(here.excluded.same_recording, 1);
        let mut examples = vec![redimnet("earlier", 0, 0.), redimnet("earlier", 5000, 0.1)];
        assert_eq!(
            run(&examples).unresolved,
            Some(ReviewUnresolved::NotEnoughRecordings)
        );
        examples.push(redimnet("another", 0, 0.2));
        assert_eq!(named(&run(&examples)), Some("alex"));
    }
}
