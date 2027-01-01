//! Source-scoped anonymous labels and the reason a row has no single voice.
use crate::Document;
use jesinia_application::playback::ReaderSpeaker;
use jesinia_domain::{TrackKind, reconciliation::SpeakerEvidence};

/// Render zero-based cluster numbers consistently across transcript views.
pub fn speaker_number(leaf: &str) -> Option<usize> {
    [
        "SPEAKER_",
        "speaker_",
        "anonymous-",
        "anonymous_",
        "Anonymous-",
        "spk-",
    ]
    .into_iter()
    .find_map(|prefix| leaf.strip_prefix(prefix))
    .and_then(|number| number.parse::<usize>().ok())
    .and_then(|number| number.checked_add(1))
}

impl Document {
    /// Speaker numbers restart on every source, so the label names the source.
    pub fn anonymous_speaker_label(&self, track_id: Option<&str>, speaker: &str) -> String {
        let leaf = speaker.rsplit(':').next().unwrap_or(speaker);
        let voice = if speaker.starts_with("manual:") {
            format!("edited voice {}", leaf.chars().take(8).collect::<String>())
        } else {
            speaker_number(leaf)
                .map(|n| format!("speaker {n}"))
                .unwrap_or_else(|| format!("speaker {leaf}"))
        };
        format!("{} {voice}", self.source_name(track_id))
    }

    pub fn source_name(&self, track_id: Option<&str>) -> String {
        let Some(track) = self.tracks.iter().find(|t| Some(t.id.as_str()) == track_id) else {
            return "Unresolved source".into();
        };
        let name = match track.kind {
            TrackKind::Microphone => "Microphone",
            TrackKind::System => "System audio",
            TrackKind::File => "Audio file",
            TrackKind::Playback => "Playback mix",
        };
        let same = self.tracks.iter().filter(|t| t.kind == track.kind);
        if same.clone().count() < 2 {
            return name.into();
        }
        let number = same.take_while(|t| t.id != track.id).count() + 1;
        format!("{name} {number}")
    }

    /// Whether the standing decision named a person whose profile has since been
    /// removed. Storage clears the reference, which otherwise reads as Unknown.
    pub fn speaker_profile_removed(&self, index: usize) -> bool {
        jesinia_domain::corrections::surviving(&self.segments[index].id, &self.corrections)
            .find(|revision| {
                matches!(
                    revision.action.as_str(),
                    "assign" | "unknown" | "reject" | "group"
                )
            })
            .is_some_and(|revision| revision.action == "assign" && revision.profile_id.is_none())
    }

    /// Whether the evidence itself is doubtful: uncertain words, or voices that
    /// overlap, take turns or only partly cover the speech.
    pub fn speaker_uncertain(&self, index: usize) -> bool {
        self.segments[index].evidence["uncertain_speech"] == true
            || self.row_attributions[index].is_some_and(|i| {
                let attribution = &self.attributions[i];
                attribution.overlapping_speech
                    || matches!(
                        attribution.speaker_evidence,
                        SpeakerEvidence::PartialCoverage
                            | SpeakerEvidence::SpeakerTurns
                            | SpeakerEvidence::OverlappingVoices
                    )
            })
    }

    /// Model evidence behind an unresolved row. A human decision, including an
    /// explicit Unknown, replaces it.
    pub fn speaker_explanation(&self, index: usize) -> Option<String> {
        self.explain(index, true)
    }

    fn explain(&self, index: usize, coverage_percent: bool) -> Option<String> {
        if self.row_corrections[index].speaker.is_some() {
            return None;
        }
        let attribution = &self.attributions[self.row_attributions[index]?];
        let unlabeled = matches!(self.speaker_provenance(index), ReaderSpeaker::Unknown);
        // Without any speaker detection, a reason on every row would only be noise.
        let detected = || {
            self.attributions.iter().any(|a| {
                !matches!(
                    a.speaker_evidence,
                    SpeakerEvidence::Untimed | SpeakerEvidence::NotAnalyzed
                )
            })
        };
        let voices = || {
            let track = self.segments[index].track_id.as_deref();
            attribution
                .anonymous_speakers
                .iter()
                .map(|speaker| self.anonymous_speaker_label(track, speaker))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let reason = match attribution.speaker_evidence {
            SpeakerEvidence::Untimed if unlabeled && detected() => {
                "No reliable time to compare with speaker detection".into()
            }
            SpeakerEvidence::NotAnalyzed if unlabeled && detected() => {
                "Speaker detection hasn't covered this whole source".into()
            }
            SpeakerEvidence::NoSpeech if unlabeled => {
                "Speaker detection marked no voice at this time".into()
            }
            SpeakerEvidence::PartialCoverage => {
                let percent = if coverage_percent {
                    format!(" ({}%)", (attribution.speech_coverage * 100.).floor())
                } else {
                    String::new()
                };
                format!(
                    "Speaker detection marked {} for only part of this speech{percent}",
                    voices()
                )
            }
            SpeakerEvidence::SpeakerTurns => format!("Speaker turns detected: {}", voices()),
            SpeakerEvidence::OverlappingVoices => {
                format!("Voices here, some overlapping: {}", voices())
            }
            _ => return None,
        };
        Some(format!("{reason} · identity unresolved"))
    }

    /// The short, plain-language form of [`Self::speaker_explanation`], shown
    /// beside a segment. It is present exactly when the explanation is.
    pub fn speaker_notice(&self, index: usize) -> Option<&'static str> {
        self.speaker_explanation(index)?;
        let attribution = &self.attributions[self.row_attributions[index]?];
        if attribution.overlapping_speech {
            return Some("Not sure who spoke. Voices may overlap here.");
        }
        Some(match attribution.speaker_evidence {
            SpeakerEvidence::PartialCoverage => {
                "Not sure who spoke. A voice was picked out for only part of this."
            }
            SpeakerEvidence::SpeakerTurns => "More than one voice may speak here.",
            SpeakerEvidence::OverlappingVoices => "Not sure who spoke. Voices may overlap here.",
            SpeakerEvidence::NoSpeech => "Not sure who spoke. No voice was picked out here.",
            SpeakerEvidence::Untimed => "Not sure who spoke. There is no reliable timing to check.",
            _ => "Not sure who spoke. This part hasn't been fully checked for voices.",
        })
    }

    /// The evidence behind a notice, for an explicit disclosure.
    pub fn speaker_evidence_details(&self, index: usize) -> Vec<String> {
        // The time-overlap line below is the one place the percentage appears.
        let Some(explanation) = self.explain(index, false) else {
            return vec![];
        };
        let mut details = vec![explanation];
        if let Some(attribution) = self.row_attributions[index].map(|i| &self.attributions[i])
            && matches!(
                attribution.speaker_evidence,
                SpeakerEvidence::PartialCoverage
                    | SpeakerEvidence::SpeakerTurns
                    | SpeakerEvidence::OverlappingVoices
            )
        {
            details.push(format!(
                "Time overlap: detected voice intervals cover {}% of this segment's time. This measures time only. It is not voice similarity or confidence in who spoke.",
                (attribution.speech_coverage * 100.).floor()
            ));
        }
        details.push(
            match self.timing_confidence(index) {
                "recording_clock" => "Timing: placed on the recording's clock.",
                "imported_recording_clock" => "Timing: imported recording clock.",
                "source_local_only" => "Timing: known only within this audio source.",
                _ => "Timing: no reliable time for this segment.",
            }
            .into(),
        );
        details
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jesinia_application::RecordingDetail;
    use jesinia_domain::reconciliation::reconcile;
    use serde_json::{Value, json};

    fn document(corrections: Value) -> Document {
        let track = |id: &str, kind: &str| {
            json!({"id":id,"recording_id":"r","kind":kind,"path":"fixture","start_offset_ms":0,
                "sample_rate":16000,"duration_ms":10000,"available":true,"size_bytes":null,
                "modified_unix_ms":null,"provenance":{}})
        };
        let segment = |id: &str, track: &str, start: Value, end: Value| {
            json!({"id":id,"recording_id":"r","run_id":"asr","track_id":track,"ordinal":0,
                "start_ms":start,"end_ms":end,"text":"words","speaker_claim":null,"evidence":{}})
        };
        let mut detail: RecordingDetail = serde_json::from_value(json!({
            "recording":{"id":"r","source_key":"k","source_kind":"meeting","source_title":"t",
                "title_override":null,"generated_title":null,"created_at":"","duration_ms":null,"metadata":{}},
            "tracks":[track("mic","microphone"),track("sys","system")],
            "segments":[
                segment("mic-one","mic",json!(0),json!(1000)),
                segment("sys-one","sys",json!(0),json!(1000)),
                segment("turns","mic",json!(2000),json!(3000)),
                segment("overlap","mic",json!(4000),json!(5000)),
                segment("partial","mic",json!(6000),json!(7000)),
                segment("silent","mic",json!(8000),json!(9000)),
                segment("untimed","mic",Value::Null,Value::Null),
            ],
            "runs":[],"corrections":corrections,"attributions":[],"word_attributions":[],
            "unmapped_corrected_segments":[]
        }))
        .unwrap();
        let voices = [
            ("mic", 0, 1000, 0),
            ("sys", 0, 1000, 0),
            ("mic", 2000, 2500, 0),
            ("mic", 2500, 3000, 1),
            ("mic", 4000, 4800, 0),
            ("mic", 4400, 5000, 1),
            ("mic", 6000, 6450, 0),
        ];
        let intervals =
            voices.map(
                |(track, start_ms, end_ms, n)| jesinia_domain::SpeakerInterval {
                    start_ms,
                    end_ms,
                    speaker: format!("{track}:SPEAKER_0{n}"),
                    track_id: Some(track.into()),
                },
            );
        detail.attributions = reconcile(&detail.segments, &intervals);
        Document::new(detail)
    }

    #[test]
    fn each_source_and_each_reason_reads_differently() {
        let doc = document(json!([]));
        let label = |track, n| doc.anonymous_speaker_label(Some(track), n);
        assert_eq!(label("mic", "mic:SPEAKER_00"), "Microphone speaker 1");
        assert_eq!(label("sys", "sys:SPEAKER_00"), "System audio speaker 1");
        assert_eq!(doc.speaker_explanation(0), None);
        assert_eq!(doc.speaker_explanation(1), None);
        let pair = "Microphone speaker 1, Microphone speaker 2";
        let expected = [
            format!("Speaker turns detected: {pair}"),
            format!("Voices here, some overlapping: {pair}"),
            "Speaker detection marked Microphone speaker 1 for only part of this speech (45%)"
                .into(),
            "Speaker detection marked no voice at this time".into(),
            "No reliable time to compare with speaker detection".into(),
        ];
        for (row, reason) in (2..).zip(expected) {
            assert_eq!(
                doc.speaker_explanation(row),
                Some(format!("{reason} · identity unresolved"))
            );
        }
    }

    #[test]
    fn notices_stay_plain_and_details_explain_coverage_as_time_overlap() {
        let doc = document(json!([]));
        for row in [0, 1] {
            assert_eq!(doc.speaker_notice(row), None);
            assert!(doc.speaker_evidence_details(row).is_empty());
        }
        for row in 2..7 {
            let notice = doc.speaker_notice(row).unwrap();
            for technical in ["%", "similar", "confiden", "identity", "Microphone speaker"] {
                assert!(!notice.contains(technical), "{notice}");
            }
        }
        assert!(doc.speaker_notice(3).unwrap().contains("overlap"));
        assert!(doc.speaker_notice(4).unwrap().contains("only part"));
        let partial = doc.speaker_evidence_details(4);
        assert!(!partial[0].contains('%'), "{partial:?}");
        assert_eq!(partial.concat().matches('%').count(), 1, "{partial:?}");
        assert!(doc.speaker_explanation(4).unwrap().contains("(45%)"));
        assert!(partial[1].starts_with("Time overlap:"), "{partial:?}");
        assert!(partial[1].contains("45% of this segment's time"));
        assert!(partial[1].contains("not voice similarity or confidence"));
        assert_eq!(partial[2], "Timing: placed on the recording's clock.");
        assert_eq!(doc.speaker_evidence_details(5).len(), 2);
        assert_eq!(
            doc.speaker_evidence_details(6)[1],
            "Timing: no reliable time for this segment."
        );
    }

    #[test]
    fn a_removed_profile_is_not_an_explicit_unknown() {
        let correction = |id: &str, segment: &str, action: &str, profile: Value| {
            json!({"id":id,"segment_id":segment,"profile_id":profile,"replacement_text":null,
                "action":action,"created_at":"2020-01-01T00:00:00Z"})
        };
        let doc = document(json!([
            correction("a", "turns", "assign", Value::Null),
            correction("b", "overlap", "unknown", Value::Null),
            correction("c", "partial", "assign", json!("person")),
            correction("d", "silent", "assign", Value::Null),
            correction("e", "silent", "unknown", Value::Null),
        ]));
        let removed: Vec<_> = (2..6).map(|row| doc.speaker_profile_removed(row)).collect();
        assert_eq!(removed, [true, false, false, false]);
    }

    #[test]
    fn only_doubtful_evidence_is_uncertain() {
        let doc = document(json!([]));
        let uncertain: Vec<_> = (0..7).map(|row| doc.speaker_uncertain(row)).collect();
        assert_eq!(uncertain, [false, false, true, true, true, false, false]);
    }

    #[test]
    fn human_decisions_including_unknown_replace_model_reasons() {
        let correction = |id: &str, action: &str, profile: Value| {
            json!({"id":id,"segment_id":id,"profile_id":profile,"replacement_text":null,
                "action":action,"created_at":"2020-01-01T00:00:00Z"})
        };
        let doc = document(json!([
            correction("turns", "unknown", Value::Null),
            correction("overlap", "assign", json!("person")),
        ]));
        for row in [2, 3] {
            assert!(doc.row_corrections[row].speaker.is_some());
            assert_eq!(doc.speaker_explanation(row), None);
            assert_eq!(doc.speaker_notice(row), None);
            assert!(doc.speaker_evidence_details(row).is_empty());
        }
    }

    #[test]
    fn a_group_label_is_a_human_decision_that_is_neither_person_nor_unknown() {
        let doc = document(json!([{
            "id":"turns","segment_id":"turns","profile_id":null,"replacement_text":null,
            "action":"group","created_at":"2020-01-01T00:00:00Z",
            "batch":{"id":"batch","size":1,"group":"Room"}
        }]));
        assert_eq!(
            serde_json::to_value(doc.speaker_provenance(2)).unwrap(),
            json!({"kind":"manual_group","label":"Room"})
        );
        assert_eq!(doc.speaker_explanation(2), None);
    }
}
