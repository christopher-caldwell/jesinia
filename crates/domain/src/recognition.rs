use crate::{ValidationError, VoiceExample};
use serde::{Deserialize, Serialize};

mod review;
pub use review::*;

pub fn cosine(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.len() != b.len() || a.is_empty() || a.iter().chain(b).any(|x| !x.is_finite()) {
        return None;
    }
    let dot: f64 = a.iter().zip(b).map(|(x, y)| *x as f64 * *y as f64).sum();
    let an: f64 = a.iter().map(|x| (*x as f64).powi(2)).sum();
    let bn: f64 = b.iter().map(|x| (*x as f64).powi(2)).sum();
    if an <= 0. || bn <= 0. {
        None
    } else {
        Some((dot / (an * bn).sqrt()).clamp(-1., 1.))
    }
}
/// The embedding model that compares only its own strongest independent clips.
pub const REDIMNET2_B2: &str = "redimnet2-b2";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchPolicy {
    pub minimum_score: f64,
    pub minimum_margin: f64,
    pub minimum_examples: usize,
}
impl MatchPolicy {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !self.minimum_score.is_finite()
            || !(-1.0..=1.0).contains(&self.minimum_score)
            || !self.minimum_margin.is_finite()
            || !(0.0..=2.0).contains(&self.minimum_margin)
            || self.minimum_examples == 0
        {
            return Err(ValidationError("invalid matching policy".into()));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityCandidate {
    pub profile_id: String,
    pub score: f64,
    pub examples: usize,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceScoring {
    #[default]
    Mean,
    StrongestIndependent,
}
impl ReferenceScoring {
    fn is_mean(&self) -> bool {
        *self == Self::Mean
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdentityDecision {
    pub suggested_profile: Option<String>,
    pub candidates: Vec<IdentityCandidate>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "ReferenceScoring::is_mean")]
    pub reference_scoring: ReferenceScoring,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnalysisModel {
    pub id: String,
    pub revision: String,
}
/// Explicit opt-in identity comparison for a new meeting plan. Absent means off.
///
/// Version 1 compares only verified references from the same capture domain and
/// the same embedding space, never from the recording under analysis, and counts
/// each recording as one unit of evidence.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RecognitionConfig {
    pub version: u32,
    pub embedding: AnalysisModel,
    pub scoring: ReferenceScoring,
    pub policy: MatchPolicy,
    /// Explicit floor, waived only when two people meet the evidence minimum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub single_candidate_minimum_score: Option<f64>,
}
impl RecognitionConfig {
    pub const VERSION: u32 = 1;
    /// A current-version configuration using the model's own scoring method.
    /// Call `validate` before relying on it.
    pub fn new(
        embedding: AnalysisModel,
        policy: MatchPolicy,
        single_candidate_minimum_score: Option<f64>,
    ) -> Self {
        Self {
            version: Self::VERSION,
            scoring: Self::method(&embedding.id).0,
            embedding,
            policy,
            single_candidate_minimum_score,
        }
    }
    /// Each model keeps its existing scoring method and evidence minimum.
    fn method(model: &str) -> (ReferenceScoring, usize) {
        if model == REDIMNET2_B2 {
            (ReferenceScoring::StrongestIndependent, 2)
        } else {
            (ReferenceScoring::Mean, 1)
        }
    }
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.version != Self::VERSION {
            return Err(ValidationError(format!(
                "unsupported recognition configuration version {}",
                self.version
            )));
        }
        if self.embedding.id.trim().is_empty() || self.embedding.revision.trim().is_empty() {
            return Err(ValidationError(
                "recognition requires a pinned embedding model and revision".into(),
            ));
        }
        let (scoring, minimum_examples) = Self::method(&self.embedding.id);
        if self.scoring != scoring {
            return Err(ValidationError(format!(
                "recognition scoring does not match embedding model {}",
                self.embedding.id
            )));
        }
        self.rules().validate()?;
        if self.policy.minimum_examples < minimum_examples {
            return Err(ValidationError(format!(
                "embedding model {} requires at least {minimum_examples} independent references",
                self.embedding.id
            )));
        }
        Ok(())
    }
    pub fn rules(&self) -> PinnedRules<'_> {
        PinnedRules {
            policy: &self.policy,
            scoring: self.scoring,
            single_candidate_minimum_score: self.single_candidate_minimum_score,
        }
    }
}
/// Shorter references are never compared.
pub const MINIMUM_REFERENCE_MS: i64 = 3000;
/// Named starting points for opting in to suggestions, most careful first. Each
/// value is a cut-off on a model's similarity score. None is a probability, and
/// none is calibrated for any person or microphone. See
/// `docs/speaker-recognition.md` for the evidence behind them.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SuggestionStrictness {
    /// The initial choice.
    #[default]
    Cautious,
    Balanced,
    Frequent,
}
impl SuggestionStrictness {
    pub const ALL: [Self; 3] = [Self::Cautious, Self::Balanced, Self::Frequent];
    /// The matching policy and lone-candidate floor for a model, or `None` where
    /// the model has no such choice. Every choice needs two recordings per person.
    pub fn rules(self, model: &str) -> Option<(MatchPolicy, f64)> {
        use SuggestionStrictness::{Balanced, Cautious, Frequent};
        // Minimum score, separation and lone-candidate floor. WeSpeaker has no
        // `Frequent`: its minimum score must stay above 0.558, a recorded
        // unfamiliar speaker, which leaves no useful step below `Balanced`.
        let (minimum_score, minimum_margin, single) = match (model, self) {
            (REDIMNET2_B2, Cautious) => (0.60, 0.10, 0.65),
            (REDIMNET2_B2, Balanced) => (0.55, 0.05, 0.60),
            (REDIMNET2_B2, Frequent) => (0.525, 0.05, 0.55),
            ("speakrs-community-1-coreml" | "speakrs-community-1-cpu", Cautious) => {
                (0.65, 0.10, 0.70)
            }
            ("speakrs-community-1-coreml" | "speakrs-community-1-cpu", Balanced) => {
                (0.575, 0.075, 0.625)
            }
            _ => return None,
        };
        let policy = MatchPolicy {
            minimum_score,
            minimum_margin,
            minimum_examples: 2,
        };
        Some((policy, single))
    }
    /// The choice a configuration is exactly, or `None` for values of its own.
    pub fn of(config: &RecognitionConfig) -> Option<Self> {
        Self::ALL.into_iter().find(|choice| {
            choice
                .rules(&config.embedding.id)
                .is_some_and(|(policy, single)| {
                    policy == config.policy && config.single_candidate_minimum_score == Some(single)
                })
        })
    }
}
/// Whether a reference can count as evidence for this embedding space and domain.
pub fn is_comparable(
    reference: &VoiceExample,
    model: &str,
    revision: &str,
    capture_domain: &str,
) -> bool {
    reference.model == model
        && reference.revision == revision
        && reference.capture_domain == capture_domain
        && !reference.verified_at.is_empty()
        && reference.start_ms >= 0
        && reference.end_ms - reference.start_ms >= MINIMUM_REFERENCE_MS
}
/// Suggestions never modify verified examples. Different model versions or capture domains are excluded.
pub fn suggest(
    vector: &[f32],
    model: &str,
    revision: &str,
    capture_domain: &str,
    examples: &[VoiceExample],
    policy: &MatchPolicy,
) -> Result<IdentityDecision, ValidationError> {
    suggest_with_scoring(
        vector,
        model,
        revision,
        capture_domain,
        examples,
        policy,
        ReferenceScoring::Mean,
    )
}

pub fn suggest_with_scoring(
    vector: &[f32],
    model: &str,
    revision: &str,
    capture_domain: &str,
    examples: &[VoiceExample],
    policy: &MatchPolicy,
    reference_scoring: ReferenceScoring,
) -> Result<IdentityDecision, ValidationError> {
    let weighting = match reference_scoring {
        ReferenceScoring::Mean => Weighting::Clips,
        ReferenceScoring::StrongestIndependent => Weighting::Strongest,
    };
    score(
        vector,
        model,
        revision,
        capture_domain,
        examples,
        policy,
        weighting,
        Gate::Manual,
    )
}
/// The explicit rules of an opted-in comparison.
#[derive(Debug, Clone, Copy)]
pub struct PinnedRules<'a> {
    pub policy: &'a MatchPolicy,
    pub scoring: ReferenceScoring,
    /// Score required unless two people meet the evidence minimum. Without it,
    /// the only supported person is never suggested.
    pub single_candidate_minimum_score: Option<f64>,
}
impl PinnedRules<'_> {
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.policy.validate()?;
        if self.single_candidate_minimum_score.is_some_and(|floor| {
            !(-1.0..=1.0).contains(&floor) || floor < self.policy.minimum_score
        }) {
            return Err(ValidationError(
                "single-candidate score floor must be a cosine no lower than the minimum score"
                    .into(),
            ));
        }
        Ok(())
    }
}
/// Compares under pinned rules. With mean scoring each recording is one unit of
/// evidence: clips are averaged within a person's recording, then those means
/// are weighted equally. Unless two people meet the evidence minimum, the leader
/// must also reach the single-candidate floor. Margin is measured only against
/// real competitors, and ties are Unknown.
pub fn suggest_pinned(
    vector: &[f32],
    model: &str,
    revision: &str,
    capture_domain: &str,
    examples: &[VoiceExample],
    rules: PinnedRules<'_>,
) -> Result<IdentityDecision, ValidationError> {
    rules.validate()?;
    let weighting = match rules.scoring {
        ReferenceScoring::Mean => Weighting::Recordings,
        ReferenceScoring::StrongestIndependent => Weighting::Strongest,
    };
    score(
        vector,
        model,
        revision,
        capture_domain,
        examples,
        rules.policy,
        weighting,
        Gate::Pinned {
            single_candidate_minimum_score: rules.single_candidate_minimum_score,
        },
    )
}
#[derive(Clone, Copy)]
enum Gate {
    Manual,
    Pinned {
        single_candidate_minimum_score: Option<f64>,
    },
}
#[derive(Clone, Copy)]
enum Weighting {
    Clips,
    Recordings,
    Strongest,
}
/// Summed in value order, so equal sets of scores give bit-equal means and tie.
fn mean(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values.iter().sum::<f64>() / values.len() as f64
}
#[allow(clippy::too_many_arguments)]
fn score(
    vector: &[f32],
    model: &str,
    revision: &str,
    capture_domain: &str,
    examples: &[VoiceExample],
    policy: &MatchPolicy,
    weighting: Weighting,
    gate: Gate,
) -> Result<IdentityDecision, ValidationError> {
    policy.validate()?;
    if cosine(vector, vector).is_none() {
        return Err(ValidationError(
            "embedding must be finite, nonempty and nonzero".into(),
        ));
    }
    let mut grouped = std::collections::BTreeMap::<String, Vec<(&str, f64)>>::new();
    let mut eligible: Vec<_> = examples
        .iter()
        .filter(|e| is_comparable(e, model, revision, capture_domain))
        .collect();
    eligible.sort_by(|a, b| {
        (b.end_ms - b.start_ms)
            .cmp(&(a.end_ms - a.start_ms))
            .then(a.id.cmp(&b.id))
    });
    let mut admitted: Vec<&VoiceExample> = vec![];
    for e in eligible {
        if admitted.iter().any(|previous| {
            previous.profile_id == e.profile_id
                && previous.recording_id == e.recording_id
                && previous.track_id == e.track_id
                && previous.start_ms < e.end_ms
                && previous.end_ms > e.start_ms
        }) {
            continue;
        }
        admitted.push(e);
        if let Some(score) = cosine(vector, &e.vector) {
            grouped
                .entry(e.profile_id.clone())
                .or_default()
                .push((&e.recording_id, score));
        }
    }
    let mut candidates: Vec<_> = grouped
        .into_iter()
        .map(|(profile_id, scores)| {
            let (score, examples) = match weighting {
                Weighting::Clips => (
                    scores.iter().map(|(_, score)| score).sum::<f64>() / scores.len() as f64,
                    scores.len(),
                ),
                Weighting::Recordings => {
                    let mut recordings = std::collections::BTreeMap::<&str, Vec<f64>>::new();
                    for (recording, score) in scores {
                        recordings.entry(recording).or_default().push(score);
                    }
                    let count = recordings.len();
                    (mean(recordings.into_values().map(mean).collect()), count)
                }
                Weighting::Strongest => (
                    scores.iter().map(|(_, score)| *score).fold(-1.0, f64::max),
                    scores
                        .iter()
                        .map(|(recording, _)| recording)
                        .collect::<std::collections::BTreeSet<_>>()
                        .len(),
                ),
            };
            IdentityCandidate {
                profile_id,
                score,
                examples,
            }
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.profile_id.cmp(&b.profile_id))
    });
    let (minimum_examples, reference_scoring) = match weighting {
        Weighting::Clips | Weighting::Recordings => {
            (policy.minimum_examples, ReferenceScoring::Mean)
        }
        Weighting::Strongest => (
            policy.minimum_examples.max(2),
            ReferenceScoring::StrongestIndependent,
        ),
    };
    let qualifies = |candidate: &IdentityCandidate, floor: f64| {
        candidate.score >= floor && candidate.examples >= minimum_examples
    };
    // Only manual comparison measures a lone candidate against -1.
    let separated = |best: &IdentityCandidate, absent: Option<f64>| {
        candidates
            .get(1)
            .map(|c| c.score)
            .or(absent)
            .is_none_or(|runner_up| best.score - runner_up >= policy.minimum_margin)
    };
    let (accepted, reason) = match gate {
        Gate::Manual => match candidates.first() {
            Some(best) if qualifies(best, policy.minimum_score) && separated(best, Some(-1.)) => {
                (Some(best), "meets_explicit_policy")
            }
            _ => (None, "unknown_insufficient_or_ambiguous_evidence"),
        },
        Gate::Pinned {
            single_candidate_minimum_score,
        } => {
            // Only people with enough independent evidence can waive the floor.
            // Everyone else still competes for the lead and the margin.
            let supported = candidates
                .iter()
                .filter(|c| c.examples >= minimum_examples)
                .count();
            match candidates.as_slice() {
                [] => (None, "unknown_no_compatible_references"),
                [best, second, ..] if best.score == second.score => {
                    (None, "unknown_tied_candidates")
                }
                [best, ..] => {
                    let (floor, met, unmet) = if supported >= 2 {
                        (
                            Some(policy.minimum_score),
                            "meets_explicit_policy",
                            "unknown_insufficient_or_ambiguous_evidence",
                        )
                    } else {
                        (
                            single_candidate_minimum_score,
                            "meets_single_candidate_floor",
                            "unknown_single_candidate_below_floor_or_evidence",
                        )
                    };
                    match floor {
                        _ if best.examples < minimum_examples || !separated(best, None) => {
                            (None, "unknown_insufficient_or_ambiguous_evidence")
                        }
                        None => (None, "unknown_single_candidate_without_floor"),
                        Some(floor) if qualifies(best, floor) => (Some(best), met),
                        Some(_) => (None, unmet),
                    }
                }
            }
        }
    };
    let suggested_profile = accepted.map(|candidate| candidate.profile_id.clone());
    Ok(IdentityDecision {
        reason: reason.into(),
        suggested_profile,
        candidates,
        reference_scoring,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn e(id: &str, domain: &str) -> VoiceExample {
        VoiceExample {
            id: id.into(),
            profile_id: id.into(),
            recording_id: "r".into(),
            track_id: "t".into(),
            start_ms: 0,
            end_ms: 5000,
            model: "m".into(),
            revision: "1".into(),
            capture_domain: domain.into(),
            vector: vec![1., 0.],
            verified_at: "now".into(),
        }
    }
    #[test]
    fn unknown_on_ambiguous_and_incompatible() {
        let p = MatchPolicy {
            minimum_score: 0.9,
            minimum_margin: 0.1,
            minimum_examples: 1,
        };
        let es = vec![e("a", "system"), e("b", "system")];
        assert!(
            suggest(&[1., 0.], "m", "1", "system", &es, &p)
                .unwrap()
                .suggested_profile
                .is_none()
        );
        assert!(
            suggest(&[1., 0.], "m", "2", "system", &es, &p)
                .unwrap()
                .candidates
                .is_empty()
        );
        assert!(
            suggest(&[1., 0.], "m", "1", "microphone", &es, &p)
                .unwrap()
                .candidates
                .is_empty()
        );
    }
    #[test]
    fn overlapping_references_do_not_inflate_evidence_count() {
        let mut first = e("person", "system");
        let mut duplicate = first.clone();
        duplicate.id = "duplicate".into();
        duplicate.start_ms = 1000;
        duplicate.end_ms = 6000;
        first.id = "first".into();
        let decision = suggest(
            &[1., 0.],
            "m",
            "1",
            "system",
            &[first, duplicate],
            &MatchPolicy {
                minimum_score: 0.9,
                minimum_margin: 0.1,
                minimum_examples: 2,
            },
        )
        .unwrap();
        assert!(decision.suggested_profile.is_none());
        assert_eq!(decision.candidates[0].examples, 1);
    }
    #[test]
    fn strongest_match_requires_two_compatible_recordings() {
        let first = e("person", "system");
        let mut second = first.clone();
        second.id = "second".into();
        second.track_id = "another-track".into();
        second.vector = vec![0., 1.];
        let mut incompatible = second.clone();
        incompatible.recording_id = "elsewhere".into();
        incompatible.capture_domain = "microphone".into();
        let policy = MatchPolicy {
            minimum_score: 0.8,
            minimum_margin: 0.1,
            minimum_examples: 1,
        };
        let evaluate = |examples: &[VoiceExample]| {
            suggest_with_scoring(
                &[1., 0.],
                "m",
                "1",
                "system",
                examples,
                &policy,
                ReferenceScoring::StrongestIndependent,
            )
            .unwrap()
        };
        let same_recording = evaluate(&[first.clone(), second.clone(), incompatible]);
        assert_eq!(same_recording.candidates[0].examples, 1);
        assert_eq!(same_recording.candidates[0].score, 1.);
        assert!(same_recording.suggested_profile.is_none());
        second.recording_id = "second-meeting".into();
        let independent = evaluate(&[first.clone(), second.clone()]);
        assert_eq!(independent.candidates[0].examples, 2);
        assert_eq!(independent.suggested_profile.as_deref(), Some("person"));
        assert!(
            suggest(&[1., 0.], "m", "1", "system", &[first, second], &policy)
                .unwrap()
                .suggested_profile
                .is_none()
        );
    }
    #[test]
    fn recording_mean_keeps_every_clip_and_weights_recordings_equally() {
        let clip = |id: &str, recording: &str, start: i64, length: i64, vector: [f32; 2]| {
            let mut clip = e("person", "system");
            clip.id = id.into();
            clip.recording_id = recording.into();
            clip.start_ms = start;
            clip.end_ms = start + length;
            clip.vector = vector.into();
            clip
        };
        // Cosines against [1, 0]: 0, 0.6 and 1, with the longest scoring lowest.
        let meeting = [
            clip("long", "first", 0, 20_000, [0., 1.]),
            clip("middle", "first", 30_000, 8_000, [0.6, 0.8]),
            clip("short", "first", 50_000, 3_000, [1., 0.]),
        ];
        let policy = MatchPolicy {
            minimum_score: 0.5,
            minimum_margin: 0.1,
            minimum_examples: 2,
        };
        let evaluate = |examples: &[VoiceExample]| {
            pinned(examples, &policy, ReferenceScoring::Mean, Some(0.5))
        };
        let close = |score: f64, expected: f64| assert!((score - expected).abs() < 1e-6);

        let one = evaluate(&meeting);
        close(one.candidates[0].score, 1.6 / 3.);
        assert_eq!(one.candidates[0].examples, 1);
        assert!(one.suggested_profile.is_none());
        assert_eq!(one.reference_scoring, ReferenceScoring::Mean);

        let mut two = meeting.to_vec();
        two.push(clip("other", "second", 0, 4_000, [1., 0.]));
        let decision = evaluate(&two);
        close(decision.candidates[0].score, (1.6 / 3. + 1.) / 2.);
        assert_eq!(decision.candidates[0].examples, 2);
        assert_eq!(decision.suggested_profile.as_deref(), Some("person"));

        // Overlapping, short, unverified and incompatible clips change nothing.
        let mut noisy = two.clone();
        noisy.push(clip("overlap", "first", 1_000, 5_000, [-1., 0.]));
        for (n, spoil) in [
            (|c| c.model = "other".into()) as fn(&mut VoiceExample),
            |c| c.revision = "2".into(),
            |c| c.capture_domain = "microphone".into(),
            |c| c.verified_at = String::new(),
            |c| c.end_ms = c.start_ms + 2_999,
            |c| c.vector = vec![1.],
        ]
        .into_iter()
        .enumerate()
        {
            let mut bad = clip(&format!("bad-{n}"), "third", 0, 5_000, [-1., 0.]);
            spoil(&mut bad);
            noisy.push(bad);
        }
        assert_eq!(json!(evaluate(&noisy)), json!(decision));

        // Manual mean scoring still weights and counts clips.
        let manual = suggest(&[1., 0.], "m", "1", "system", &two, &policy).unwrap();
        close(manual.candidates[0].score, 2.6 / 4.);
        assert_eq!(manual.candidates[0].examples, 4);
    }
    fn pinned(
        examples: &[VoiceExample],
        policy: &MatchPolicy,
        scoring: ReferenceScoring,
        single_candidate_minimum_score: Option<f64>,
    ) -> IdentityDecision {
        let rules = PinnedRules {
            policy,
            scoring,
            single_candidate_minimum_score,
        };
        suggest_pinned(&[1., 0.], "m", "1", "system", examples, rules).unwrap()
    }
    fn reference(profile: &str, recording: &str, vector: [f32; 2]) -> VoiceExample {
        let mut reference = e(profile, "system");
        reference.id = format!("{profile}-{recording}-{vector:?}");
        reference.recording_id = recording.into();
        reference.vector = vector.into();
        reference
    }
    const LOOSE: MatchPolicy = MatchPolicy {
        minimum_score: 0.2,
        minimum_margin: 0.,
        minimum_examples: 1,
    };

    #[test]
    fn lone_pinned_candidate_needs_its_own_floor_and_evidence() {
        let one = [reference("a", "first", [0.6, 0.8])];
        for scoring in [
            ReferenceScoring::Mean,
            ReferenceScoring::StrongestIndependent,
        ] {
            let mut examples = one.to_vec();
            examples.push(reference("a", "second", [0.6, 0.8]));
            let without = pinned(&examples, &LOOSE, scoring, None);
            assert!(without.suggested_profile.is_none());
            assert_eq!(without.reason, "unknown_single_candidate_without_floor");
            let score = without.candidates[0].score;

            let at = pinned(&examples, &LOOSE, scoring, Some(score));
            assert_eq!(at.suggested_profile.as_deref(), Some("a"));
            assert_eq!(at.reason, "meets_single_candidate_floor");
            // A weak stranger can pass the ordinary minimum and still abstain.
            let above = pinned(&examples, &LOOSE, scoring, Some(score.next_up()));
            assert!(above.suggested_profile.is_none());
            assert_eq!(
                above.reason,
                "unknown_single_candidate_below_floor_or_evidence"
            );
        }
        // One recording is below the stronger model's minimum, whatever the policy says.
        let strongest = pinned(
            &one,
            &LOOSE,
            ReferenceScoring::StrongestIndependent,
            Some(0.2),
        );
        assert!(strongest.suggested_profile.is_none());

        let nobody = pinned(&[], &LOOSE, ReferenceScoring::Mean, Some(0.2));
        assert!(nobody.suggested_profile.is_none());
        assert!(nobody.candidates.is_empty());
        assert_eq!(nobody.reason, "unknown_no_compatible_references");

        // Manual comparison keeps measuring a lone candidate against -1.
        let manual = suggest(&[1., 0.], "m", "1", "system", &one, &LOOSE).unwrap();
        assert_eq!(manual.suggested_profile.as_deref(), Some("a"));
        assert_eq!(manual.reason, "meets_explicit_policy");
    }
    #[test]
    fn pinned_competitors_keep_the_margin_and_never_break_ties() {
        // The same scores in another order must still tie exactly.
        let vectors = [[1., 0.], [0.6, 0.8], [0.28, 0.96]];
        let mut tied = vec![];
        for (n, vector) in vectors.into_iter().enumerate() {
            tied.push(reference("a", &format!("a{n}"), vector));
            tied.push(reference("b", &format!("b{}", 2 - n), vector));
        }
        for scoring in [
            ReferenceScoring::Mean,
            ReferenceScoring::StrongestIndependent,
        ] {
            let decision = pinned(&tied, &LOOSE, scoring, Some(0.2));
            assert!(decision.suggested_profile.is_none());
            assert_eq!(decision.reason, "unknown_tied_candidates");
        }
    }
    #[test]
    fn only_two_supported_people_waive_the_single_candidate_floor() {
        let policy = MatchPolicy {
            minimum_score: 0.5,
            minimum_margin: 0.1,
            minimum_examples: 2,
        };
        for scoring in [
            ReferenceScoring::Mean,
            ReferenceScoring::StrongestIndependent,
        ] {
            let leader = [
                reference("a", "first", [0.6, 0.8]),
                reference("a", "second", [0.6, 0.8]),
            ];
            let with = |others: &[VoiceExample]| [&leader[..], others].concat();
            let under = reference("b", "first", [0.28, 0.96]);
            let one_supported = with(std::slice::from_ref(&under));
            let score = pinned(&leader, &policy, scoring, None).candidates[0].score;

            // An under-supported person changes nothing about the floor.
            for examples in [&leader[..], &one_supported] {
                for floor in [None, Some(1.)] {
                    let decision = pinned(examples, &policy, scoring, floor);
                    assert!(decision.suggested_profile.is_none(), "{floor:?}");
                }
                let decision = pinned(examples, &policy, scoring, Some(score));
                assert_eq!(decision.suggested_profile.as_deref(), Some("a"));
                assert_eq!(decision.reason, "meets_single_candidate_floor");
            }

            // The second person reaches the evidence minimum, below the score
            // cutoff, and the floor no longer applies.
            let both = with(&[under.clone(), reference("b", "second", [0.28, 0.96])]);
            for floor in [None, Some(1.)] {
                let decision = pinned(&both, &policy, scoring, floor);
                assert_eq!(decision.suggested_profile.as_deref(), Some("a"));
                assert_eq!(decision.reason, "meets_explicit_policy");
            }

            // An under-supported person still vetoes: close, tied or leading.
            for (vector, margin, reason) in [
                (
                    [0.28, 0.96],
                    0.4,
                    "unknown_insufficient_or_ambiguous_evidence",
                ),
                ([0.6, 0.8], 0., "unknown_tied_candidates"),
                ([1., 0.], 0., "unknown_insufficient_or_ambiguous_evidence"),
            ] {
                let policy = MatchPolicy {
                    minimum_margin: margin,
                    ..policy.clone()
                };
                let examples = with(&[reference("b", "first", vector)]);
                let decision = pinned(&examples, &policy, scoring, Some(0.5));
                assert!(decision.suggested_profile.is_none(), "{vector:?}");
                assert_eq!(decision.reason, reason);
            }

            // Margin applies between supported people, inclusive at the boundary.
            let gap = pinned(&both, &policy, scoring, None);
            let gap = gap.candidates[0].score - gap.candidates[1].score;
            for (margin, suggested) in [(gap, true), (gap.next_up(), false)] {
                let policy = MatchPolicy {
                    minimum_margin: margin,
                    ..policy.clone()
                };
                let decision = pinned(&both, &policy, scoring, None);
                assert_eq!(decision.suggested_profile.is_some(), suggested);
            }
        }
    }
    #[test]
    fn single_candidate_floor_must_be_a_cosine_no_weaker_than_the_minimum() {
        let valid = |floor| {
            PinnedRules {
                policy: &LOOSE,
                scoring: ReferenceScoring::Mean,
                single_candidate_minimum_score: floor,
            }
            .validate()
            .is_ok()
        };
        for floor in [None, Some(0.2), Some(1.)] {
            assert!(valid(floor), "{floor:?}");
        }
        for floor in [f64::NAN, f64::INFINITY, -1.1, 1.1, 0.2_f64.next_down()] {
            assert!(!valid(Some(floor)), "{floor}");
        }
    }
    #[test]
    fn invalid_vectors_are_rejected() {
        assert!(cosine(&[f32::NAN], &[1.]).is_none());
        assert!(cosine(&[0.], &[0.]).is_none());
    }

    const MODELS: [&str; 3] = [
        REDIMNET2_B2,
        "speakrs-community-1-coreml",
        "speakrs-community-1-cpu",
    ];
    /// Unit references on separate axes, so each score is chosen independently.
    fn references(model: &str, people: &[&str], recordings: usize) -> Vec<VoiceExample> {
        people
            .iter()
            .enumerate()
            .flat_map(|(axis, person)| {
                (0..recordings).map(move |recording| {
                    let mut vector = vec![0.; 3];
                    vector[axis] = 1.;
                    let mut example = e(person, "system");
                    example.id = format!("{person}-{recording}");
                    example.recording_id = format!("recording-{recording}");
                    example.model = model.into();
                    example.vector = vector;
                    example
                })
            })
            .collect()
    }
    /// The suggestion for a voice with these similarities to the first two people.
    fn suggested(
        model: &str,
        choice: SuggestionStrictness,
        examples: &[VoiceExample],
        first: f32,
        second: f32,
    ) -> Option<String> {
        let (policy, single) = choice.rules(model).unwrap();
        let probe = [first, second, (1. - first * first - second * second).sqrt()];
        let rules = PinnedRules {
            policy: &policy,
            scoring: if model == REDIMNET2_B2 {
                ReferenceScoring::StrongestIndependent
            } else {
                ReferenceScoring::Mean
            },
            single_candidate_minimum_score: Some(single),
        };
        suggest_pinned(&probe, model, "1", "system", examples, rules)
            .unwrap()
            .suggested_profile
    }
    #[test]
    fn strictness_choices_are_valid_guarded_and_ordered() {
        assert_eq!(
            SuggestionStrictness::default(),
            SuggestionStrictness::Cautious
        );
        for model in MODELS {
            let rules: Vec<_> = offered(model)
                .map(|choice| (choice, choice.rules(model).unwrap()))
                .collect();
            for (choice, (policy, single)) in &rules {
                assert!(*single > policy.minimum_score && policy.minimum_margin > 0.);
                assert_eq!(policy.minimum_examples, 2);
                let config = RecognitionConfig::new(
                    AnalysisModel {
                        id: model.into(),
                        revision: "1".into(),
                    },
                    policy.clone(),
                    Some(*single),
                );
                config.validate().unwrap();
                assert_eq!(SuggestionStrictness::of(&config), Some(*choice));
                let mut own = config;
                own.single_candidate_minimum_score = None;
                assert_eq!(SuggestionStrictness::of(&own), None);
            }
            for pair in rules.windows(2) {
                let ((_, (strict, strict_single)), (_, (loose, loose_single))) =
                    (&pair[0], &pair[1]);
                assert!(strict.minimum_score > loose.minimum_score);
                assert!(strict.minimum_margin >= loose.minimum_margin);
                assert!(strict_single > loose_single);
            }
        }
        assert!(SuggestionStrictness::Cautious.rules("unchecked").is_none());
    }
    #[test]
    fn strictness_choices_hold_at_their_boundaries_and_leave_ambiguity_unknown() {
        for model in MODELS {
            let one = references(model, &["alex"], 2);
            let two = references(model, &["alex", "sam"], 2);
            let single_recording = references(model, &["alex"], 1);
            for choice in offered(model) {
                let (_, floor) = choice.rules(model).unwrap();
                let floor = floor as f32;
                let name = Some("alex".to_owned());
                assert_eq!(suggested(model, choice, &one, floor + 0.002, 0.), name);
                assert_eq!(suggested(model, choice, &one, floor - 0.002, 0.), None);
                assert_eq!(suggested(model, choice, &two, 0.70, 0.30), name);
                assert_eq!(suggested(model, choice, &two, 0.70, 0.68), None);
                assert_eq!(suggested(model, choice, &single_recording, 0.99, 0.), None);
            }
        }
    }
    #[test]
    fn strictness_choices_against_recorded_public_scores() {
        // Scores from the public desktop replay: a familiar and an unfamiliar
        // speaker for each model. These are not a calibration.
        for model in ["speakrs-community-1-coreml", "speakrs-community-1-cpu"] {
            assert_eq!(
                offered(model).collect::<Vec<_>>(),
                [
                    SuggestionStrictness::Cautious,
                    SuggestionStrictness::Balanced
                ]
            );
            let one = references(model, &["alex"], 2);
            let two = references(model, &["alex", "sam"], 2);
            assert!(suggested(model, SuggestionStrictness::Cautious, &one, 0.777, 0.).is_some());
            for choice in offered(model) {
                assert!(suggested(model, choice, &one, 0.558, 0.).is_none());
                for weaker in [0., 0.30, 0.45] {
                    assert!(suggested(model, choice, &two, 0.558, weaker).is_none());
                }
            }
        }
        let one = references(REDIMNET2_B2, &["alex"], 2);
        for choice in offered(REDIMNET2_B2) {
            assert!(suggested(REDIMNET2_B2, choice, &one, 0.663, 0.).is_some());
            assert!(suggested(REDIMNET2_B2, choice, &one, 0.049, 0.).is_none());
        }
    }
    fn offered(model: &str) -> impl Iterator<Item = SuggestionStrictness> + '_ {
        SuggestionStrictness::ALL
            .into_iter()
            .filter(move |choice| choice.rules(model).is_some())
    }
}
