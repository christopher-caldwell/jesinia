//! Complete-conversation playback selection and its recording-clock contract.
use super::*;
use std::collections::BTreeMap;
use tokio::sync::watch;

const MAX_PLAYBACK_TRACKS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackMode {
    SavedMix,
    AlignedSources,
    SingleSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackClock {
    Recording,
    SourceLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackExclusion {
    MissingOrChanged,
    UnknownAlignment,
    UnknownDuration,
    DuplicateFile,
    ConflictingAlignment,
    MixReplacesSource,
    MixNotSelected,
}

#[derive(Debug, Clone, Serialize)]
pub struct OmittedPlaybackTrack {
    pub track_id: String,
    pub kind: TrackKind,
    pub reason: PlaybackExclusion,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaybackTrack {
    pub track_id: String,
    pub kind: TrackKind,
    pub offset_ms: i64,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationPlan {
    pub recording_id: String,
    pub mode: PlaybackMode,
    pub clock: PlaybackClock,
    pub duration_ms: i64,
    pub tracks: Vec<PlaybackTrack>,
    pub omitted: Vec<OmittedPlaybackTrack>,
    #[serde(skip)]
    sources: Vec<AudioTrack>,
    #[serde(skip)]
    files: Vec<PlaybackFile>,
}

impl ConversationPlan {
    pub fn progress_at(&self, position_ms: i64) -> PlaybackProgress {
        PlaybackProgress {
            position_ms,
            duration_ms: self.duration_ms,
            clock: Some(self.clock),
            mode: Some(self.mode),
            incomplete_sources: self.mode != PlaybackMode::SavedMix
                && self.omitted.iter().any(|track| {
                    track.kind != TrackKind::Playback
                        && matches!(
                            track.reason,
                            PlaybackExclusion::MissingOrChanged
                                | PlaybackExclusion::UnknownAlignment
                                | PlaybackExclusion::UnknownDuration
                                | PlaybackExclusion::ConflictingAlignment
                        )
                }),
        }
    }

    pub fn sources(&self) -> impl Iterator<Item = (&PlaybackTrack, &AudioTrack, &PlaybackFile)> {
        self.tracks
            .iter()
            .zip(&self.sources)
            .zip(&self.files)
            .map(|((track, source), file)| (track, source, file))
    }
}

/// Metadata for a currently readable file. The key is used only to avoid
/// scheduling two aliases of one underlying file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackFile {
    pub identity: Option<(u64, u64)>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlaybackProgress {
    pub position_ms: i64,
    pub duration_ms: i64,
    pub clock: Option<PlaybackClock>,
    pub mode: Option<PlaybackMode>,
    pub incomplete_sources: bool,
}

#[derive(Debug, Clone)]
pub struct PlayConversationInput {
    pub recording_id: String,
    pub position: ConversationStart,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub enum ConversationStart {
    Time(i64),
    Segment(String),
}

#[derive(Debug, Serialize)]
pub struct PlayedConversation {
    pub plan: ConversationPlan,
    pub start_ms: i64,
    pub played_duration_ms: i64,
}

impl PlaybackService {
    pub async fn conversation_plan(
        &self,
        recording_id: &str,
    ) -> Result<ConversationPlan, PlayAudioError> {
        let detail = self.conversation_detail(recording_id).await?;
        self.plan_from_detail(&detail).await
    }

    pub async fn play_conversation(
        &self,
        input: PlayConversationInput,
        progress: Option<watch::Sender<PlaybackProgress>>,
    ) -> Result<PlayedConversation, PlayAudioError> {
        let detail = self.conversation_detail(&input.recording_id).await?;
        let plan = self.plan_from_detail(&detail).await?;
        let start = match input.position {
            ConversationStart::Time(ms) => ms,
            ConversationStart::Segment(id) => {
                let segment = detail
                    .segments
                    .iter()
                    .find(|segment| segment.id == id)
                    .ok_or(PlayAudioError::NotFound(id))?;
                if plan.clock != PlaybackClock::Recording {
                    return Err(PlayAudioError::Unavailable(
                        "This source has no reliable recording clock".into(),
                    ));
                }
                recording_interval(segment)
                    .map(|(start, _)| start)
                    .ok_or_else(|| {
                        PlayAudioError::Unavailable(
                            "This turn has no reliable recording time".into(),
                        )
                    })?
            }
        };
        if !(0..plan.duration_ms).contains(&start)
            || input.duration_ms.is_some_and(|duration| duration <= 0)
        {
            return Err(ValidationError(
                "Choose a position before the end of the audio and a positive duration".into(),
            )
            .into());
        }
        let duration = input
            .duration_ms
            .unwrap_or(i64::MAX)
            .min(plan.duration_ms - start);
        self.player
            .play_conversation(&plan, start, duration, progress)
            .await?;
        Ok(PlayedConversation {
            plan,
            start_ms: start,
            played_duration_ms: duration,
        })
    }

    async fn conversation_detail(
        &self,
        recording_id: &str,
    ) -> Result<RecordingDetail, PlayAudioError> {
        self.queries
            .detail(recording_id)
            .await?
            .ok_or_else(|| PlayAudioError::NotFound(recording_id.into()))
    }

    async fn plan_from_detail(
        &self,
        detail: &RecordingDetail,
    ) -> Result<ConversationPlan, PlayAudioError> {
        if detail
            .tracks
            .iter()
            .any(|track| track.intentional_removal_plan_id().is_some())
        {
            return Err(PlayAudioError::Unavailable(
                "Audio was intentionally removed".into(),
            ));
        }
        if detail.tracks.len() > MAX_PLAYBACK_TRACKS {
            return Err(PlayAudioError::Unavailable(
                "This recording has too many sources for conversation playback".into(),
            ));
        }
        let mut ready = Vec::new();
        let mut omitted = Vec::new();
        let mut seen = BTreeMap::new();
        let mut ordered: Vec<_> = detail.tracks.iter().collect();
        ordered.sort_by_key(|track| (track.kind != TrackKind::Playback, &track.id));
        for track in ordered {
            let mut omit = |reason| {
                omitted.push(OmittedPlaybackTrack {
                    track_id: track.id.clone(),
                    kind: track.kind.clone(),
                    reason,
                })
            };
            if track.recording_id != detail.recording.id
                || !track.available
                || track.path.is_empty()
            {
                omit(PlaybackExclusion::MissingOrChanged);
                continue;
            }
            let Some(file) = self.player.playback_file(track).await else {
                omit(PlaybackExclusion::MissingOrChanged);
                continue;
            };
            let Some(duration) = file
                .duration_ms
                .filter(|duration| *duration > 0 && *duration <= i64::MAX / 96)
            else {
                omit(PlaybackExclusion::UnknownDuration);
                continue;
            };
            let offset = track.meeting_offset_ms().filter(|offset| {
                *offset >= 0
                    && offset
                        .checked_add(duration)
                        .is_some_and(|end| end <= i64::MAX / 96)
            });
            // Deduplicate constituents. A retained mix is considered separately
            // and must not make a usable original disappear if it is rejected.
            if track.kind != TrackKind::Playback {
                let key = (
                    file.identity,
                    file.identity.is_none().then_some(track.path.as_str()),
                );
                let index: usize = *seen.entry(key).or_insert(ready.len());
                if index < ready.len() {
                    let (_, primary_offset, primary_duration, _) = &mut ready[index];
                    if *primary_offset != offset || *primary_duration != duration {
                        *primary_offset = None;
                        omit(PlaybackExclusion::ConflictingAlignment);
                    } else {
                        omit(PlaybackExclusion::DuplicateFile);
                    }
                    continue;
                }
            }
            ready.push((track, offset, duration, file));
        }

        let known_end = ready
            .iter()
            .filter(|(track, _, _, _)| track.kind != TrackKind::Playback)
            .filter_map(|(_, offset, duration, _)| Some((*offset)? + duration))
            .max()
            .unwrap_or(0);
        let mix = ready.iter().position(|(track, offset, duration, _)| {
            track.kind == TrackKind::Playback
                && *offset == Some(0)
                && duration.saturating_add(1) >= known_end
        });
        let aligned = ready
            .iter()
            .filter(|(track, offset, _, _)| track.kind != TrackKind::Playback && offset.is_some())
            .count();
        let (mode, clock, selection) = if let Some(index) = mix {
            (
                PlaybackMode::SavedMix,
                PlaybackClock::Recording,
                Some(index),
            )
        } else if aligned > 0 {
            let mode = if aligned > 1 {
                PlaybackMode::AlignedSources
            } else {
                PlaybackMode::SingleSource
            };
            (mode, PlaybackClock::Recording, None)
        } else if let Some(index) = ready
            .iter()
            .position(|(track, _, _, _)| track.kind != TrackKind::Playback)
        {
            (
                PlaybackMode::SingleSource,
                PlaybackClock::SourceLocal,
                Some(index),
            )
        } else {
            return Err(PlayAudioError::Unavailable(
                "No playable source with a verified duration is available".into(),
            ));
        };

        let mut plan = ConversationPlan {
            recording_id: detail.recording.id.clone(),
            mode,
            clock,
            duration_ms: 0,
            tracks: Vec::new(),
            omitted,
            sources: Vec::new(),
            files: Vec::new(),
        };
        for (index, (track, offset, duration_ms, file)) in ready.into_iter().enumerate() {
            let include = selection.map_or(
                track.kind != TrackKind::Playback && offset.is_some(),
                |selected| selected == index,
            );
            if include {
                let offset_ms = offset.unwrap_or(0);
                plan.duration_ms = plan.duration_ms.max(offset_ms + duration_ms);
                plan.tracks.push(PlaybackTrack {
                    track_id: track.id.clone(),
                    kind: track.kind.clone(),
                    offset_ms,
                    duration_ms,
                });
                plan.sources.push(track.clone());
                plan.files.push(file);
            } else {
                let reason = if track.kind == TrackKind::Playback {
                    PlaybackExclusion::MixNotSelected
                } else if mode == PlaybackMode::SavedMix {
                    PlaybackExclusion::MixReplacesSource
                } else {
                    PlaybackExclusion::UnknownAlignment
                };
                plan.omitted.push(OmittedPlaybackTrack {
                    track_id: track.id.clone(),
                    kind: track.kind.clone(),
                    reason,
                });
            }
        }
        Ok(plan)
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReaderSpeaker<'a> {
    ManualProfile {
        profile_id: &'a str,
    },
    ManualUnknown,
    /// A mixed source the person labeled. Not a person or a detected voice.
    ManualGroup {
        label: &'a str,
    },
    ImportedUnverified {
        label: &'a str,
    },
    AnonymousModel,
    Unknown,
}

/// Normalized interval on the recording clock. Source-local-only evidence does
/// not place a row on that clock.
pub fn recording_interval(segment: &TranscriptSegment) -> Option<(i64, i64)> {
    let (start, end) = segment.start_ms.zip(segment.end_ms)?;
    (start >= 0
        && end > start
        && segment.evidence["timing_space"] != "track_local_only"
        && segment.evidence["timing_space"] != "unknown")
        .then_some((start, end))
}
