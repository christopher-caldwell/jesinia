//! What a person's saved voice examples can and cannot support. These are counts
//! of verified evidence, never an accuracy or confidence estimate.
use jesinia_application::speakers::VoiceExampleSummary;
use jesinia_domain::recognition::MINIMUM_REFERENCE_MS;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct VoiceEvidence {
    pub examples: usize,
    /// Distinct recordings the examples came from.
    pub recordings: usize,
    /// Examples too short to be compared.
    pub short: usize,
    /// Two recordings have usable examples that can be compared together.
    pub comparable_across_recordings: bool,
}

fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

impl VoiceEvidence {
    pub fn of<'a>(examples: impl IntoIterator<Item = &'a VoiceExampleSummary>) -> Self {
        let mut evidence = Self::default();
        let mut recordings = HashSet::new();
        let mut comparable = HashMap::<_, HashSet<&str>>::new();
        for example in examples {
            evidence.examples += 1;
            recordings.insert(example.recording_id.as_str());
            if example.end_ms - example.start_ms < MINIMUM_REFERENCE_MS {
                evidence.short += 1;
            } else {
                comparable
                    .entry((&example.model, &example.revision, &example.capture_domain))
                    .or_default()
                    .insert(example.recording_id.as_str());
            }
        }
        evidence.recordings = recordings.len();
        evidence.comparable_across_recordings = comparable.values().any(|found| found.len() > 1);
        evidence
    }

    /// Every person with at least one example.
    pub fn by_person(examples: &[VoiceExampleSummary]) -> HashMap<String, Self> {
        let mut grouped = HashMap::<&str, Vec<&VoiceExampleSummary>>::new();
        for example in examples {
            grouped
                .entry(example.profile_id.as_str())
                .or_default()
                .push(example);
        }
        grouped
            .into_iter()
            .map(|(person, examples)| (person.to_owned(), Self::of(examples)))
            .collect()
    }

    /// The short form for a list of people.
    pub fn brief(&self) -> String {
        if self.examples == 0 {
            return "No verified examples".into();
        }
        format!(
            "{} · {}",
            counted(self.examples, "example"),
            counted(self.recordings, "recording")
        )
    }

    pub fn summary(&self) -> String {
        if self.examples == 0 {
            return "No verified voice examples yet.".into();
        }
        format!(
            "{} from {}",
            counted(self.examples, "verified voice example"),
            counted(self.recordings, "recording")
        )
    }

    /// Plain statements of what this evidence does not show.
    pub fn limits(&self) -> Vec<String> {
        let mut limits = Vec::new();
        if self.recordings == 1 {
            limits.push(
                "Everything comes from one recording, so this doesn’t show how well the voice is \
                 recognized elsewhere. Add an example from another recording when you can."
                    .to_owned(),
            );
        } else if self.recordings > 1 && !self.comparable_across_recordings {
            limits.push(
                "No two recordings have usable examples from the same kind of audio and voice \
                 model, so they aren’t compared together."
                    .to_owned(),
            );
        }
        if self.short > 0 {
            let verb = if self.short == 1 { "is" } else { "are" };
            limits.push(format!(
                "{} {verb} shorter than {} seconds and can’t be used for matching.",
                counted(self.short, "example"),
                MINIMUM_REFERENCE_MS / 1000
            ));
        }
        limits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(person: &str, recording: &str, domain: &str, length_ms: i64) -> VoiceExampleSummary {
        VoiceExampleSummary {
            id: format!("{person}-{recording}-{domain}-{length_ms}"),
            profile_id: person.into(),
            recording_id: recording.into(),
            track_id: "track".into(),
            start_ms: 0,
            end_ms: length_ms,
            model: "synthetic".into(),
            revision: "1".into(),
            capture_domain: domain.into(),
            verified_at: "2026-01-01".into(),
            vector_dimensions: 2,
        }
    }

    #[test]
    fn no_examples_claim_nothing() {
        let evidence = VoiceEvidence::of([]);
        assert_eq!(evidence, VoiceEvidence::default());
        assert_eq!(evidence.brief(), "No verified examples");
        assert_eq!(evidence.summary(), "No verified voice examples yet.");
        assert!(evidence.limits().is_empty());
    }

    #[test]
    fn several_clips_from_one_recording_stay_one_recording() {
        let clips = [
            clip("a", "one", "system", 4_000),
            clip("a", "one", "system", 5_000),
        ];
        let evidence = VoiceEvidence::of(&clips);
        assert_eq!(evidence.brief(), "2 examples · 1 recording");
        assert_eq!(
            evidence.summary(),
            "2 verified voice examples from 1 recording"
        );
        let limits = evidence.limits();
        assert_eq!(limits.len(), 1);
        assert!(limits[0].contains("one recording"), "{limits:?}");
    }

    #[test]
    fn people_and_recordings_are_counted_separately() {
        let clips = [
            clip("a", "one", "system", 4_000),
            clip("a", "two", "system", 4_000),
            clip("a", "two", "system", 5_000),
            clip("b", "one", "system", 4_000),
        ];
        let people = VoiceEvidence::by_person(&clips);
        assert_eq!(people.len(), 2);
        assert_eq!(people["a"].brief(), "3 examples · 2 recordings");
        assert!(people["a"].limits().is_empty());
        assert_eq!(people["b"].brief(), "1 example · 1 recording");
    }

    #[test]
    fn unlike_or_short_examples_are_not_presented_as_corroboration() {
        let unlike = [
            clip("a", "one", "system", 4_000),
            clip("a", "two", "microphone", 4_000),
        ];
        let limits = VoiceEvidence::of(&unlike).limits();
        assert!(limits[0].contains("aren’t compared together"), "{limits:?}");

        let short = [
            clip("a", "one", "system", 4_000),
            clip("a", "two", "system", 2_999),
        ];
        let limits = VoiceEvidence::of(&short).limits();
        assert_eq!(limits.len(), 2, "{limits:?}");
        assert!(limits[1].starts_with("1 example is shorter than 3 seconds"));
    }
}
