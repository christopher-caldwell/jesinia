//! Reading-only grouping of the saved transcript.
use crate::Document;
use jesinia_application::playback::{ReaderSpeaker, recording_interval};
use jesinia_domain::AudioTrack;
use std::{
    collections::{HashMap, HashSet},
    ops::RangeInclusive,
    rc::Rc,
};

const PAUSE_MS: i64 = 3_000;
const PARAGRAPH_TARGET: usize = 400;
const PARAGRAPH_LIMIT: usize = 800;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadingVoice {
    SourceOnly,
    Unknown,
    Anonymous(String),
    Profile(String),
    ImportedUnverified(String),
    Group(String),
}

#[derive(Debug)]
pub struct Paragraph {
    pub first: usize,
    last: usize,
    source: Option<usize>,
    pub voice: ReadingVoice,
    pub starts_block: bool,
    pub uncertain: bool,
    pub text: String,
    folded: String,
    chars: usize,
}

impl Paragraph {
    pub fn track<'a>(&self, doc: &'a Document) -> Option<&'a AudioTrack> {
        self.source.map(|index| &doc.tracks[index])
    }

    pub fn segment_range(&self) -> RangeInclusive<usize> {
        self.first..=self.last
    }

    pub fn contains_segment(&self, row: usize) -> bool {
        self.segment_range().contains(&row)
    }
}

impl Document {
    pub fn paragraph_at_segment(&self, row: usize) -> Option<usize> {
        let index = self
            .paragraphs
            .partition_point(|paragraph| paragraph.first <= row);
        index
            .checked_sub(1)
            .filter(|&index| self.paragraphs[index].contains_segment(row))
    }

    pub fn matching_paragraphs(&self, query: &str) -> Rc<Vec<usize>> {
        let query = query.to_lowercase();
        Rc::new(
            self.paragraphs
                .iter()
                .enumerate()
                .filter_map(|(index, paragraph)| {
                    (query.is_empty() || paragraph.folded.contains(&query)).then_some(index)
                })
                .collect(),
        )
    }

    pub(crate) fn prepare_paragraphs(&self) -> Vec<Paragraph> {
        let sources: HashMap<_, _> = self
            .tracks
            .iter()
            .enumerate()
            .map(|(index, track)| (track.id.as_str(), index))
            .collect();
        // Reconciliation emits an Unknown row even for plain transcription.
        let sources_with_speakers: HashSet<_> = self
            .segments
            .iter()
            .zip(&self.row_attributions)
            .filter_map(|(segment, attribution)| {
                let track = segment.track_id.as_deref()?;
                let attribution = &self.attributions[(*attribution)?];
                (!attribution.anonymous_speakers.is_empty()).then_some(track)
            })
            .collect();
        let mut paragraphs: Vec<Paragraph> = Vec::new();
        for (index, segment) in self.segments.iter().enumerate() {
            let source = segment
                .track_id
                .as_deref()
                .and_then(|id| sources.get(id))
                .copied();
            let attribution = self.row_attributions[index].map(|index| &self.attributions[index]);
            let uncertain = segment.evidence["uncertain_speech"] == true
                || attribution
                    .is_some_and(|a| a.overlapping_speech || a.possible_cross_source_duplicate);
            let voice = match self.speaker_provenance(index) {
                ReaderSpeaker::ManualProfile { profile_id } => {
                    ReadingVoice::Profile(profile_id.into())
                }
                ReaderSpeaker::ManualUnknown => ReadingVoice::Unknown,
                ReaderSpeaker::ManualGroup { label } => ReadingVoice::Group(label.into()),
                ReaderSpeaker::ImportedUnverified { label } => {
                    ReadingVoice::ImportedUnverified(label.into())
                }
                ReaderSpeaker::AnonymousModel => match attribution {
                    Some(a) if !a.overlapping_speech && a.anonymous_speakers.len() == 1 => {
                        ReadingVoice::Anonymous(a.anonymous_speakers[0].clone())
                    }
                    _ => ReadingVoice::Unknown,
                },
                ReaderSpeaker::Unknown
                    if segment
                        .track_id
                        .as_deref()
                        .is_some_and(|track| sources_with_speakers.contains(track))
                        || attribution.is_some_and(|a| a.state == "ambiguous") =>
                {
                    ReadingVoice::Unknown
                }
                ReaderSpeaker::Unknown => ReadingVoice::SourceOnly,
            };
            let text = self.text(index).trim();
            let chars = text.chars().count();
            let mut starts_block = true;
            if let Some(previous) = paragraphs.last_mut() {
                let gap = recording_interval(&self.segments[previous.last])
                    .zip(recording_interval(segment))
                    .map(|((_, previous_end), (start, _))| start - previous_end);
                let continues = source.is_some()
                    && source == previous.source
                    && voice == previous.voice
                    && !uncertain
                    && !previous.uncertain
                    && gap.is_some_and(|gap| (0..=PAUSE_MS).contains(&gap));
                if continues {
                    starts_block = false;
                    let sentence_end = previous
                        .text
                        .trim_end_matches(['"', '”', '\'', ')'])
                        .ends_with(['.', '?', '!']);
                    if previous.chars + chars <= PARAGRAPH_LIMIT
                        && !(previous.chars >= PARAGRAPH_TARGET && sentence_end)
                    {
                        if !previous.text.is_empty() && !text.is_empty() {
                            previous.text.push(' ');
                        }
                        previous.text.push_str(text);
                        previous.chars += chars;
                        previous.last = index;
                        continue;
                    }
                }
            }
            paragraphs.push(Paragraph {
                first: index,
                last: index,
                source,
                voice,
                starts_block,
                uncertain,
                text: text.to_owned(),
                folded: String::new(),
                chars,
            });
        }
        for paragraph in &mut paragraphs {
            paragraph.folded = paragraph.text.to_lowercase();
        }
        paragraphs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jesinia_application::RecordingDetail;
    use jesinia_domain::{
        Correction, SpeakerInterval,
        reconciliation::{SegmentAttribution, SpeakerEvidence},
    };
    use serde_json::{Value, json};

    fn track(id: &str, kind: &str) -> Value {
        json!({
            "id": id, "recording_id": "r", "kind": kind, "path": "fixture",
            "start_offset_ms": 0, "sample_rate": 16000, "duration_ms": 60000,
            "available": true, "size_bytes": null, "modified_unix_ms": null,
            "provenance": {}
        })
    }

    fn segment(
        id: &str,
        track: Option<&str>,
        ordinal: usize,
        start: i64,
        end: i64,
        text: &str,
        evidence: Value,
    ) -> Value {
        json!({
            "id": id, "recording_id": "r", "run_id": "run", "track_id": track,
            "ordinal": ordinal, "start_ms": start, "end_ms": end, "text": text,
            "speaker_claim": null, "evidence": evidence
        })
    }

    fn detail(tracks: Value, segments: Value) -> RecordingDetail {
        serde_json::from_value(json!({
            "recording": {
                "id": "r", "source_key": "fixture", "source_kind": "meeting",
                "source_title": "Fixture", "title_override": null,
                "created_at": "2026-01-01", "duration_ms": 60000, "metadata": {}
            },
            "tracks": tracks, "segments": segments, "runs": [], "corrections": [],
            "attributions": [], "word_attributions": [],
            "unmapped_corrected_segments": []
        }))
        .unwrap()
    }

    fn attribution(
        id: &str,
        state: &str,
        speaker_evidence: SpeakerEvidence,
        speakers: &[&str],
        overlapping_speech: bool,
    ) -> SegmentAttribution {
        SegmentAttribution {
            segment_id: id.into(),
            state: state.into(),
            speaker_evidence,
            anonymous_speakers: speakers.iter().map(|s| (*s).into()).collect(),
            speech_coverage: 1.,
            overlapping_speech,
            overlapping_source_audio: false,
            possible_cross_source_duplicate: false,
        }
    }

    fn interval(track: &str, start_ms: i64, end_ms: i64, n: u8) -> SpeakerInterval {
        SpeakerInterval {
            start_ms,
            end_ms,
            speaker: format!("{track}:SPEAKER_0{n}"),
            track_id: Some(track.into()),
        }
    }

    #[test]
    fn groups_uninterrupted_speech_and_breaks_on_source_or_voice_changes() {
        let mut raw = detail(
            json!([track("system", "system"), track("mic", "microphone")]),
            json!([
                segment(
                    "first",
                    Some("system"),
                    0,
                    0,
                    1000,
                    "First sentence.",
                    json!({})
                ),
                segment(
                    "second",
                    Some("system"),
                    1,
                    1500,
                    2500,
                    "Second sentence.",
                    json!({})
                ),
                segment(
                    "third",
                    Some("mic"),
                    2,
                    2600,
                    3600,
                    "Microphone speech.",
                    json!({})
                ),
            ]),
        );
        raw.attributions = vec![
            attribution(
                "first",
                "anonymous_model_attribution",
                SpeakerEvidence::OneVoice,
                &["system:SPEAKER_00"],
                false,
            ),
            attribution(
                "second",
                "anonymous_model_attribution",
                SpeakerEvidence::OneVoice,
                &["system:SPEAKER_00"],
                false,
            ),
            attribution(
                "third",
                "anonymous_model_attribution",
                SpeakerEvidence::OneVoice,
                &["mic:SPEAKER_00"],
                false,
            ),
        ];
        let document = Document::new(raw.clone());
        assert_eq!(document.paragraphs.len(), 2);
        assert_eq!(
            document.paragraphs[0].voice,
            ReadingVoice::Anonymous("system:SPEAKER_00".into())
        );
        assert_eq!(
            document.paragraphs[0].text,
            "First sentence. Second sentence."
        );
        assert_eq!(document.paragraphs[0].segment_range(), 0..=1);
        assert_eq!(document.paragraphs[1].first, 2);
        assert_eq!(
            document.paragraphs[1].voice,
            ReadingVoice::Anonymous("mic:SPEAKER_00".into())
        );
        assert_eq!(
            document.paragraphs[1].track(&document).unwrap().kind,
            jesinia_domain::TrackKind::Microphone
        );
        assert_eq!(document.paragraph_at_segment(0), Some(0));
        assert_eq!(document.paragraph_at_segment(1), Some(0));
        assert_eq!(document.paragraph_at_segment(2), Some(1));
        assert_eq!(document.paragraph_at_segment(3), None);
        assert!(document.paragraphs[0].starts_block);
        assert!(document.paragraphs[1].starts_block);

        // A different anonymous voice on the same source starts a paragraph.
        raw.attributions[1] = attribution(
            "second",
            "anonymous_model_attribution",
            SpeakerEvidence::OneVoice,
            &["system:SPEAKER_01"],
            false,
        );
        let document = Document::new(raw);
        assert_eq!(document.paragraphs.len(), 3);
        assert_eq!(
            document.paragraphs[0].voice,
            ReadingVoice::Anonymous("system:SPEAKER_00".into())
        );
        assert_eq!(document.paragraphs[1].first, 1);
        assert_eq!(
            document.paragraphs[1].voice,
            ReadingVoice::Anonymous("system:SPEAKER_01".into())
        );
        assert_eq!(document.paragraphs[2].first, 2);
    }

    #[test]
    fn pauses_uncertain_speech_and_length_bounds_split_grouped_blocks() {
        let mut raw = detail(
            json!([track("mic", "microphone")]),
            json!([
                segment("one", Some("mic"), 0, 0, 1000, "First line.", json!({})),
                segment(
                    "paused",
                    Some("mic"),
                    1,
                    4001,
                    5000,
                    "After a long pause.",
                    json!({})
                ),
                segment(
                    "uncertain",
                    Some("mic"),
                    2,
                    5100,
                    6000,
                    "Maybe speech.",
                    json!({"uncertain_speech": true})
                ),
                segment(
                    "clear",
                    Some("mic"),
                    3,
                    6100,
                    7000,
                    "Clear again.",
                    json!({})
                ),
            ]),
        );
        raw.attributions = vec![
            attribution("one", "unknown", SpeakerEvidence::NoSpeech, &[], false),
            attribution("paused", "unknown", SpeakerEvidence::NoSpeech, &[], false),
            attribution(
                "uncertain",
                "unknown",
                SpeakerEvidence::UncertainSpeech,
                &[],
                false,
            ),
            attribution("clear", "unknown", SpeakerEvidence::NoSpeech, &[], false),
        ];
        let document = Document::new(raw.clone());
        assert_eq!(document.paragraphs.len(), 4);
        assert_eq!(document.paragraphs[0].text, "First line.");
        assert_eq!(document.paragraphs[1].text, "After a long pause.");
        assert_eq!(document.paragraphs[2].text, "Maybe speech.");
        assert!(document.paragraphs[2].uncertain);
        assert_eq!(document.paragraphs[3].text, "Clear again.");
        assert!(!document.paragraphs[3].uncertain);

        // Overlapping speech is uncertain even when the text itself is clear.
        raw.segments = serde_json::from_value(json!([
            segment(
                "first",
                Some("mic"),
                0,
                0,
                1000,
                "One clear line.",
                json!({})
            ),
            segment(
                "second",
                Some("mic"),
                1,
                1000,
                2000,
                "Two overlapping.",
                json!({})
            ),
        ]))
        .unwrap();
        raw.attributions = vec![
            attribution("first", "unknown", SpeakerEvidence::NoSpeech, &[], false),
            attribution(
                "second",
                "ambiguous",
                SpeakerEvidence::OverlappingVoices,
                &["mic:SPEAKER_00", "mic:SPEAKER_01"],
                true,
            ),
        ];
        let document = Document::new(raw);
        assert_eq!(document.paragraphs.len(), 2);
        assert!(document.paragraphs[1].uncertain);
        assert_eq!(document.paragraphs[1].voice, ReadingVoice::Unknown);

        // Past the target, a sentence boundary opens a new group without
        // repeating the speaker header; past the limit even mid-sentence.
        let first = format!("{}.", "a".repeat(PARAGRAPH_TARGET - 1));
        let second = "b".repeat(PARAGRAPH_LIMIT);
        let raw = detail(
            json!([track("mic", "microphone")]),
            json!([
                segment("long", Some("mic"), 0, 0, 1000, &first, json!({})),
                segment(
                    "next",
                    Some("mic"),
                    1,
                    1100,
                    2000,
                    "Next sentence.",
                    json!({})
                ),
                segment("huge", Some("mic"), 2, 2100, 3000, &second, json!({})),
                segment("tail", Some("mic"), 3, 3100, 4000, "Tail.", json!({})),
            ]),
        );
        let document = Document::new(raw);
        assert_eq!(document.paragraphs.len(), 4);
        assert!(document.paragraphs[0].text.ends_with('.'));
        assert_eq!(document.paragraphs[1].text, "Next sentence.");
        assert!(!document.paragraphs[1].starts_block);
        assert_eq!(document.paragraphs[2].text, second);
        assert!(!document.paragraphs[2].starts_block);
        assert_eq!(document.paragraphs[3].text, "Tail.");
        assert!(!document.paragraphs[3].starts_block);
    }

    #[test]
    fn fallback_distinguishes_source_only_unknown_and_imported_labels() {
        let mut raw = detail(
            json!([track("system", "system")]),
            json!([
                segment("one", Some("system"), 0, 0, 1000, "No analysis.", json!({})),
                segment(
                    "two",
                    Some("system"),
                    1,
                    1000,
                    2000,
                    "No analysis either.",
                    json!({})
                ),
            ]),
        );
        // Reconciliation marks an untouched source as Unknown without speakers.
        raw.attributions = jesinia_domain::reconciliation::reconcile(&raw.segments, &[]);
        let document = Document::new(raw.clone());
        assert_eq!(document.paragraphs.len(), 1);
        assert_eq!(document.paragraphs[0].voice, ReadingVoice::SourceOnly);

        // Once the source has a detected voice elsewhere, a row without one is
        // explicitly Unknown rather than claiming the whole source has no speaker.
        raw.attributions = jesinia_domain::reconciliation::reconcile(
            &raw.segments,
            &[interval("system", 0, 1000, 0)],
        );
        let document = Document::new(raw.clone());
        assert_eq!(document.paragraphs.len(), 2);
        assert_eq!(
            document.paragraphs[0].voice,
            ReadingVoice::Anonymous("system:SPEAKER_00".into())
        );
        assert_eq!(document.paragraphs[1].voice, ReadingVoice::Unknown);

        // Imported names stay claims, and human decisions stay separate.
        let mut imported: RecordingDetail = serde_json::from_value(json!({
            "recording": {
                "id": "r", "source_key": "fixture", "source_kind": "meeting",
                "source_title": "Fixture", "title_override": null,
                "created_at": "2026-01-01", "duration_ms": 60000, "metadata": {}
            },
            "tracks": [track("system", "system")],
            "segments": [
                {"id":"imported","recording_id":"r","run_id":"import:fixture","track_id":"system","ordinal":0,"start_ms":0,"end_ms":1000,"text":"Imported line.","speaker_claim":"Guest","evidence":{}},
                {"id":"unknown","recording_id":"r","run_id":"run","track_id":"system","ordinal":1,"start_ms":4500,"end_ms":5000,"text":"Reviewed unknown.","speaker_claim":null,"evidence":{}},
                {"id":"profile","recording_id":"r","run_id":"run","track_id":"system","ordinal":2,"start_ms":9000,"end_ms":9500,"text":"Confirmed name.","speaker_claim":null,"evidence":{}},
                {"id":"group","recording_id":"r","run_id":"run","track_id":"system","ordinal":3,"start_ms":13000,"end_ms":13500,"text":"Mixed room.","speaker_claim":null,"evidence":{}},
            ],
            "runs": [], "attributions": [], "word_attributions": [],
            "unmapped_corrected_segments": [],
            "corrections": [
                {"id":"c2","segment_id":"unknown","profile_id":null,"replacement_text":null,"action":"unknown","created_at":"fixture"},
                {"id":"c3","segment_id":"profile","profile_id":"person","replacement_text":null,"action":"assign","created_at":"fixture"},
                {"id":"c4","segment_id":"group","profile_id":null,"replacement_text":null,"action":"group","created_at":"fixture","batch":{"id":"b","size":1,"group":"Room"}},
            ]
        }))
        .unwrap();
        imported.attributions = jesinia_domain::reconciliation::reconcile(&imported.segments, &[]);
        let document = Document::new(imported);
        assert_eq!(document.paragraphs.len(), 4);
        assert_eq!(
            document.paragraphs[0].voice,
            ReadingVoice::ImportedUnverified("Guest".into())
        );
        assert_eq!(document.paragraphs[1].voice, ReadingVoice::Unknown);
        assert_eq!(
            document.paragraphs[2].voice,
            ReadingVoice::Profile("person".into())
        );
        assert_eq!(
            document.paragraphs[3].voice,
            ReadingVoice::Group("Room".into())
        );
    }

    #[test]
    fn paragraph_search_uses_corrected_text_and_maps_global_rows() {
        let mut raw = detail(
            json!([track("mic", "microphone")]),
            json!([
                segment(
                    "one",
                    Some("mic"),
                    0,
                    0,
                    1000,
                    "Original wording.",
                    json!({})
                ),
                segment("two", Some("mic"), 1, 1400, 2000, "Second line.", json!({})),
                segment(
                    "three",
                    Some("mic"),
                    2,
                    10000,
                    11000,
                    "Far later line.",
                    json!({})
                ),
            ]),
        );
        raw.corrections = vec![Correction {
            id: "c1".into(),
            segment_id: "one".into(),
            profile_id: None,
            replacement_text: Some("Corrected wording.".into()),
            action: "text".into(),
            created_at: "fixture".into(),
            batch: None,
        }];
        let document = Document::new(raw);
        assert_eq!(document.paragraphs.len(), 2);
        assert_eq!(
            document.paragraphs[0].text,
            "Corrected wording. Second line."
        );
        assert_eq!(&*document.matching_paragraphs("CORRECTED"), &[0]);
        assert!(document.matching_paragraphs("original").is_empty());
        assert_eq!(&*document.matching_paragraphs("far later"), &[1]);
        assert_eq!(&*document.matching_paragraphs(""), &[0, 1]);
    }
}
