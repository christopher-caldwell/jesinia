use crate::{ValidationError, VoiceExample};
use serde::{Deserialize, Serialize};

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
/// Compatible verified references, longest first.
fn eligible_references<'a>(
    examples: &'a [VoiceExample],
    model: &str,
    revision: &str,
    capture_domain: &str,
) -> Vec<&'a VoiceExample> {
    let mut eligible: Vec<_> = examples
        .iter()
        .filter(|e| {
            e.model == model
                && e.revision == revision
                && e.capture_domain == capture_domain
                && !e.verified_at.is_empty()
                && e.start_ms >= 0
                && e.end_ms - e.start_ms >= 3000
        })
        .collect();
    eligible.sort_by(|a, b| {
        (b.end_ms - b.start_ms)
            .cmp(&(a.end_ms - a.start_ms))
            .then(a.id.cmp(&b.id))
    });
    eligible
}
/// Keeps the longest compatible reference for each person and recording, so a
/// mean over the result counts only independent recordings.
pub fn one_reference_per_recording(
    examples: &[VoiceExample],
    model: &str,
    revision: &str,
    capture_domain: &str,
) -> Vec<VoiceExample> {
    let mut seen = std::collections::BTreeSet::new();
    eligible_references(examples, model, revision, capture_domain)
        .into_iter()
        .filter(|e| seen.insert((&e.profile_id, &e.recording_id)))
        .cloned()
        .collect()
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
    policy.validate()?;
    if cosine(vector, vector).is_none() {
        return Err(ValidationError(
            "embedding must be finite, nonempty and nonzero".into(),
        ));
    }
    let mut grouped = std::collections::BTreeMap::<String, Vec<(&str, f64)>>::new();
    let eligible = eligible_references(examples, model, revision, capture_domain);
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
            let (score, examples) = match reference_scoring {
                ReferenceScoring::Mean => (
                    scores.iter().map(|(_, score)| score).sum::<f64>() / scores.len() as f64,
                    scores.len(),
                ),
                ReferenceScoring::StrongestIndependent => (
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
    let best = candidates.first();
    let margin = best
        .map(|b| b.score - candidates.get(1).map(|c| c.score).unwrap_or(-1.))
        .unwrap_or(0.);
    let minimum_examples = match reference_scoring {
        ReferenceScoring::Mean => policy.minimum_examples,
        ReferenceScoring::StrongestIndependent => policy.minimum_examples.max(2),
    };
    let accepted = best
        .filter(|b| {
            b.score >= policy.minimum_score
                && b.examples >= minimum_examples
                && margin >= policy.minimum_margin
        })
        .map(|b| b.profile_id.clone());
    Ok(IdentityDecision {
        reason: if accepted.is_some() {
            "meets_explicit_policy"
        } else {
            "unknown_insufficient_or_ambiguous_evidence"
        }
        .into(),
        suggested_profile: accepted,
        candidates,
        reference_scoring,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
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
    fn invalid_vectors_are_rejected() {
        assert!(cosine(&[f32::NAN], &[1.]).is_none());
        assert!(cosine(&[0.], &[0.]).is_none());
    }
}
