//! Reading-only grouping of the saved transcript.
use crate::Document;
use jesinia_application::playback::{ReaderSpeaker, recording_interval};
use jesinia_domain::AudioTrack;
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

const PAUSE_MS: i64 = 3_000;
const PARAGRAPH_TARGET: usize = 400;
const PARAGRAPH_LIMIT: usize = 800;

#[derive(Debug, PartialEq, Eq)]
pub enum ReadingVoice {
    SourceOnly,
    Unknown,
    Anonymous(String),
    Profile(String),
    ImportedUnverified(String),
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

    pub fn contains_segment(&self, row: usize) -> bool {
        (self.first..=self.last).contains(&row)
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
