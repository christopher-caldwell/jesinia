//! Reading-only grouping of the saved transcript.
use crate::Document;
use parakeet_application::PlayAudioInput;
use parakeet_domain::{AudioTrack, corrections::SpeakerOverride};
use std::{collections::HashMap, rc::Rc};

const PAUSE_MS: i64 = 3_000;
const PARAGRAPH_TARGET: usize = 400;
const PARAGRAPH_LIMIT: usize = 800;

#[derive(Debug, PartialEq, Eq)]
pub enum ReadingVoice {
    SourceOnly,
    Unknown,
    Anonymous(String),
    Profile(String),
}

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

    pub fn playback(&self, doc: &Document) -> Option<PlayAudioInput> {
        let track = self.track(doc).filter(|track| track.available)?;
        let start = doc.segments[self.first].start_ms?;
        let end = doc.segments[self.last].end_ms?;
        let offset = track.meeting_offset_ms()?;
        let start_ms = start.checked_sub(offset)?;
        let mut duration_ms = end.checked_sub(start)?.min(30_000);
        if let Some(duration) = track.duration_ms {
            duration_ms = duration_ms.min(duration.checked_sub(start_ms)?);
        }
        (start_ms >= 0 && duration_ms > 0).then(|| PlayAudioInput {
            recording_id: doc.recording.id.clone(),
            track_id: track.id.clone(),
            start_ms,
            duration_ms,
        })
    }
}

impl Document {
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
            let voice = match &self.row_corrections[index].speaker {
                Some(SpeakerOverride::Profile(id)) => ReadingVoice::Profile(id.clone()),
                Some(SpeakerOverride::Unknown) => ReadingVoice::Unknown,
                None => match attribution {
                    Some(a)
                        if a.state == "anonymous_model_attribution"
                            && !a.overlapping_speech
                            && a.anonymous_speakers.len() == 1 =>
                    {
                        ReadingVoice::Anonymous(a.anonymous_speakers[0].clone())
                    }
                    Some(a) if a.state == "ambiguous" || !a.anonymous_speakers.is_empty() => {
                        ReadingVoice::Unknown
                    }
                    _ => ReadingVoice::SourceOnly,
                },
            };
            let text = self.text(index).trim();
            let chars = text.chars().count();
            let mut starts_block = true;
            if let Some(previous) = paragraphs.last_mut() {
                let gap = self.segments[previous.last]
                    .end_ms
                    .zip(segment.start_ms)
                    .zip(segment.end_ms)
                    .and_then(|((previous_end, start), end)| {
                        (start >= 0 && end > start)
                            .then(|| start.checked_sub(previous_end))
                            .flatten()
                    });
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
