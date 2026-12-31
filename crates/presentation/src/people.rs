//! What a person's saved voice examples can and cannot support. These are counts
//! of verified evidence, never an accuracy or confidence estimate.
use jesinia_application::speakers::VoiceExampleSummary;
use jesinia_domain::recognition::{MINIMUM_REFERENCE_MS, REDIMNET2_B2, WESPEAKER_SPACE};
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
    /// Recordings with an example long enough to be compared.
    usable_recordings: usize,
    /// A usable example that can be compared within its own recording.
    same_recording_use: bool,
    /// A usable example of a model that needs two recordings.
    needs_two_recordings: bool,
}

fn counted(count: usize, noun: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{plural}")
}

/// The short form for a list of people.
pub fn brief(examples: usize, recordings: usize) -> String {
    if examples == 0 {
        return "No verified examples".into();
    }
    format!(
        "{} · {}",
        counted(examples, "example"),
        counted(recordings, "recording")
    )
}

impl VoiceEvidence {
    pub fn of<'a>(examples: impl IntoIterator<Item = &'a VoiceExampleSummary>) -> Self {
        let mut evidence = Self::default();
        let mut recordings = HashSet::new();
        let mut usable = HashSet::new();
        let mut comparable = HashMap::<_, HashSet<&str>>::new();
        for example in examples {
            evidence.examples += 1;
            recordings.insert(example.recording_id.as_str());
            if example.end_ms - example.start_ms < MINIMUM_REFERENCE_MS {
                evidence.short += 1;
            } else {
                usable.insert(example.recording_id.as_str());
                evidence.same_recording_use |= example.model == WESPEAKER_SPACE;
                evidence.needs_two_recordings |= example.model == REDIMNET2_B2;
                comparable
                    .entry((&example.model, &example.revision, &example.capture_domain))
                    .or_default()
                    .insert(example.recording_id.as_str());
            }
        }
        evidence.recordings = recordings.len();
        evidence.usable_recordings = usable.len();
        evidence.comparable_across_recordings = comparable.values().any(|found| found.len() > 1);
        evidence
    }

    /// Usable examples from several recordings that never compare together.
    fn unlike(&self) -> bool {
        self.usable_recordings > 1 && !self.comparable_across_recordings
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

    /// What is wrong with some of the saved clips.
    pub fn limits(&self) -> Vec<String> {
        let mut limits = Vec::new();
        if self.unlike() {
            limits.push(
                "Clips from different meetings differ in audio source or voice model, so they \
                 aren’t compared together."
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

    /// Where these clips can be used and what to do next. It promises no match.
    pub fn next_step(&self) -> String {
        if self.examples == 0 {
            return format!(
                "Add a clear clip of at least {} seconds where only they speak.",
                MINIMUM_REFERENCE_MS / 1000
            );
        }
        if self.usable_recordings == 0 {
            return "Add a longer, clear clip where only they speak.".into();
        }
        if self.comparable_across_recordings {
            let used = if self.same_recording_use {
                "You can look for this voice in the same meeting and in others. "
            } else if self.needs_two_recordings {
                "You can look for this voice in other meetings. "
            } else {
                ""
            };
            return format!("{used}Listen before you confirm a suggestion.");
        }
        let used = if self.same_recording_use {
            "You can look for this voice in the same meeting. "
        } else if self.needs_two_recordings {
            "Matching needs examples from two different meetings. "
        } else {
            ""
        };
        let how = if self.unlike() {
            "with the same kind of audio"
        } else {
            "when you can"
        };
        format!("{used}Add a clear example from another meeting {how}.")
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

    fn of_model(model: &str, clips: &[(&str, &str, i64)]) -> VoiceEvidence {
        let clips: Vec<_> = clips
            .iter()
            .map(|(recording, domain, length)| VoiceExampleSummary {
                model: model.into(),
                ..clip("a", recording, domain, *length)
            })
            .collect();
        VoiceEvidence::of(&clips)
    }

    #[test]
    fn no_examples_claim_nothing() {
        let evidence = VoiceEvidence::of([]);
        assert_eq!(evidence, VoiceEvidence::default());
        assert_eq!(brief(0, 0), "No verified examples");
        assert_eq!(evidence.summary(), "No verified voice examples yet.");
        assert!(evidence.limits().is_empty());
        assert_eq!(
            evidence.next_step(),
            "Add a clear clip of at least 3 seconds where only they speak."
        );
    }

    #[test]
    fn several_clips_from_one_recording_stay_one_recording() {
        let clips = [("one", "system", 4_000), ("one", "system", 5_000)];
        let evidence = of_model(WESPEAKER_SPACE, &clips);
        assert_eq!(brief(2, 1), "2 examples · 1 recording");
        assert_eq!((evidence.examples, evidence.recordings), (2, 1));
        assert_eq!(
            evidence.summary(),
            "2 verified voice examples from 1 recording"
        );
        assert!(evidence.limits().is_empty());
        assert_eq!(
            evidence.next_step(),
            "You can look for this voice in the same meeting. Add a clear example from another \
             meeting when you can."
        );
    }

    #[test]
    fn a_model_needing_two_recordings_claims_no_use_in_the_first() {
        let one = of_model(REDIMNET2_B2, &[("one", "system", 4_000)]);
        assert_eq!(
            one.next_step(),
            "Matching needs examples from two different meetings. Add a \
             clear example from another meeting when you can."
        );
        let two = [("one", "system", 4_000), ("two", "system", 4_000)];
        assert_eq!(
            of_model(REDIMNET2_B2, &two).next_step(),
            "You can look for this voice in other meetings. Listen before you confirm a \
             suggestion."
        );
    }

    #[test]
    fn distinct_recordings_are_counted_once() {
        let clips = [
            ("one", "system", 4_000),
            ("two", "system", 4_000),
            ("two", "system", 5_000),
        ];
        let evidence = of_model(WESPEAKER_SPACE, &clips);
        assert_eq!((evidence.examples, evidence.recordings), (3, 2));
        assert!(evidence.limits().is_empty());
        assert_eq!(
            evidence.next_step(),
            "You can look for this voice in the same meeting and in others. Listen before you \
             confirm a suggestion."
        );
        assert_eq!(brief(3, 2), "3 examples · 2 recordings");
        assert_eq!(brief(1, 1), "1 example · 1 recording");
    }

    #[test]
    fn unlike_examples_are_not_presented_as_corroboration() {
        let clips = [("one", "system", 4_000), ("two", "microphone", 4_000)];
        let evidence = of_model(WESPEAKER_SPACE, &clips);
        let limits = evidence.limits();
        assert_eq!(limits.len(), 1, "{limits:?}");
        assert!(limits[0].contains("aren’t compared together"), "{limits:?}");
        assert_eq!(
            evidence.next_step(),
            "You can look for this voice in the same meeting. Add a clear example from another \
             meeting with the same kind of audio."
        );
    }

    #[test]
    fn short_clips_are_warned_about_and_support_nothing() {
        // The second meeting's clip is too short, so nothing is called unlike.
        let clips = [("one", "system", 4_000), ("two", "system", 2_999)];
        let evidence = of_model(WESPEAKER_SPACE, &clips);
        let limits = evidence.limits();
        assert_eq!(limits.len(), 1, "{limits:?}");
        assert!(limits[0].starts_with("1 example is shorter than 3 seconds"));
        assert!(evidence.next_step().contains("when you can"));

        let unusable = of_model(WESPEAKER_SPACE, &[("one", "system", 2_999)]);
        assert_eq!(unusable.limits().len(), 1);
        assert_eq!(
            unusable.next_step(),
            "Add a longer, clear clip where only they speak."
        );
    }
}
