//! Side-effect-free speaker action eligibility from retained snapshots. It
//! reads no persistence, filesystem, model or queue and returns the same policy
//! for naming, reassignment, suggestion confirmation and selected groups.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

/// Why an action cannot safely name and teach its selected turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EligibilityReason {
    /// The local voice model is not ready for teaching.
    MissingSetup,
    /// No chosen person, or that person is absent from the profiles snapshot.
    MissingProfile,
    /// No available original audio source, or its source cannot be used.
    MissingAudio,
    UnreliableTiming,
    TooShort,
    TooLong,
    DamagedDetection,
    SeveralVoices,
    OverlappingSpeech,
    OtherSourceUnverifiable,
    VoiceUnconfirmed,
    VerifiedForSomeoneElse,
    NotCurrent,
    AssignmentChanged,
    TurnChanged,
    NotContiguous,
    EmptySelection,
    DuplicateTurn,
}

impl EligibilityReason {
    /// Short plain-language explanation suitable for a disabled control.
    pub fn explanation(self) -> &'static str {
        match self {
            Self::MissingSetup => {
                "Voice teaching isn't ready yet. Download and check a voice model first."
            }
            Self::MissingProfile => "Choose a person before naming this speech.",
            Self::MissingAudio => "This speech has no available original audio.",
            Self::UnreliableTiming => "This speech doesn't have a reliable time in the audio.",
            Self::TooShort => {
                "This speech is under 3 seconds. Select nearby short pieces by the same person \
                 to teach them together."
            }
            Self::TooLong => "This speech is over 30 seconds. Choose a shorter section.",
            Self::DamagedDetection => {
                "The speaker information for this audio is damaged. Analyze the speakers again."
            }
            Self::SeveralVoices | Self::OverlappingSpeech => {
                "More than one person is speaking here. Choose a clearer section."
            }
            Self::OtherSourceUnverifiable => {
                "The other audio can't be checked for another voice, so this can't be taught \
                 safely."
            }
            Self::VoiceUnconfirmed => {
                "The audio doesn't clearly show one person speaking. Choose a clearer section."
            }
            Self::VerifiedForSomeoneElse => "This audio is already saved as someone else's voice.",
            Self::NotCurrent => "This speech is no longer in the current transcript.",
            Self::AssignmentChanged => "The person for this speech changed.",
            Self::TurnChanged => "This speech or its audio changed.",
            Self::NotContiguous => "These pieces aren't one continuous stretch of speech.",
            Self::EmptySelection => "Select at least one piece of speech.",
            Self::DuplicateTurn => "The same speech was selected more than once.",
        }
    }
}

impl From<TeachingSkip> for EligibilityReason {
    fn from(skip: TeachingSkip) -> Self {
        match skip {
            TeachingSkip::NoAudioSource => Self::MissingAudio,
            TeachingSkip::UnreliableTiming => Self::UnreliableTiming,
            TeachingSkip::TooShort => Self::TooShort,
            TeachingSkip::TooLong => Self::TooLong,
            TeachingSkip::DamagedDetection => Self::DamagedDetection,
            TeachingSkip::SeveralVoices => Self::SeveralVoices,
            TeachingSkip::OverlappingSpeech => Self::OverlappingSpeech,
            TeachingSkip::OtherSourceUnverifiable => Self::OtherSourceUnverifiable,
            TeachingSkip::VerifiedForSomeoneElse => Self::VerifiedForSomeoneElse,
            TeachingSkip::NotCurrent => Self::NotCurrent,
            TeachingSkip::AssignmentChanged => Self::AssignmentChanged,
            TeachingSkip::TurnChanged => Self::TurnChanged,
            TeachingSkip::NotContiguous => Self::NotContiguous,
            TeachingSkip::VoiceUnconfirmed => Self::VoiceUnconfirmed,
        }
    }
}

/// The outcome of checking whether a speaker decision can be named and taught.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakerEligibility {
    Allowed,
    Blocked(EligibilityReason),
}

impl SpeakerEligibility {
    pub fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }

    pub fn reason(self) -> Option<EligibilityReason> {
        match self {
            Self::Allowed => None,
            Self::Blocked(reason) => Some(reason),
        }
    }

    pub fn explanation(self) -> Option<&'static str> {
        self.reason().map(EligibilityReason::explanation)
    }
}

fn blocked(reason: EligibilityReason) -> SpeakerEligibility {
    SpeakerEligibility::Blocked(reason)
}

/// Explicit setup facts already available to the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EligibilitySetup {
    /// The local voice model is installed and verified for teaching.
    pub voice_model_ready: bool,
}

/// Lightweight metadata for one saved voice example on a recording. It carries
/// no vector. Contributors are the transcript turns whose corrections created
/// this linked example; independent examples have none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExampleAudioLink {
    pub id: String,
    pub profile_id: String,
    pub recording_id: String,
    pub track_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub contributors: Vec<String>,
}

/// Audio span facts shared by full saved examples and lightweight links.
pub(super) trait ExampleAudioSpan {
    fn profile_id(&self) -> &str;
    fn recording_id(&self) -> &str;
    fn track_id(&self) -> &str;
    fn start_ms(&self) -> i64;
    fn end_ms(&self) -> i64;
    /// Whether assigning these turns to `profile_id` guarantees retirement.
    fn retired_by(&self, _profile_id: &str, _segment_ids: &[&str]) -> bool {
        false
    }
}

impl ExampleAudioSpan for VoiceExample {
    fn profile_id(&self) -> &str {
        &self.profile_id
    }
    fn recording_id(&self) -> &str {
        &self.recording_id
    }
    fn track_id(&self) -> &str {
        &self.track_id
    }
    fn start_ms(&self) -> i64 {
        self.start_ms
    }
    fn end_ms(&self) -> i64 {
        self.end_ms
    }
}

impl ExampleAudioSpan for ExampleAudioLink {
    fn profile_id(&self) -> &str {
        &self.profile_id
    }
    fn recording_id(&self) -> &str {
        &self.recording_id
    }
    fn track_id(&self) -> &str {
        &self.track_id
    }
    fn start_ms(&self) -> i64 {
        self.start_ms
    }
    fn end_ms(&self) -> i64 {
        self.end_ms
    }
    fn retired_by(&self, profile_id: &str, segment_ids: &[&str]) -> bool {
        self.profile_id != profile_id
            && self
                .contributors
                .iter()
                .any(|contributor| segment_ids.contains(&contributor.as_str()))
    }
}

/// Facts already loaded by the caller. Checking them is synchronous and does
/// not touch a port, read a file, invoke a model or change any state.
#[derive(Debug, Clone, Copy)]
pub struct EligibilitySnapshot<'a> {
    pub detail: &'a RecordingDetail,
    pub profiles: &'a [SpeakerProfile],
    pub examples: &'a [ExampleAudioLink],
    pub setup: EligibilitySetup,
}

impl<'a> EligibilitySnapshot<'a> {
    pub fn new(
        detail: &'a RecordingDetail,
        profiles: &'a [SpeakerProfile],
        examples: &'a [ExampleAudioLink],
        setup: EligibilitySetup,
    ) -> Self {
        Self {
            detail,
            profiles,
            examples,
            setup,
        }
    }

    fn has_profile(&self, profile_id: &str) -> bool {
        self.profiles.iter().any(|profile| profile.id == profile_id)
    }

    fn audio_ready(&self, segment: &TranscriptSegment) -> bool {
        segment
            .track_id
            .as_ref()
            .and_then(|id| {
                self.detail
                    .tracks
                    .iter()
                    .find(|track| &track.id == id && track.recording_id == self.detail.recording.id)
            })
            .is_some_and(|track| {
                track.available && !track.path.is_empty() && track.kind != TrackKind::Playback
            })
    }

    /// Shared single-turn decision for naming, reassignment and suggestion
    /// confirmation. All three actions must agree on the same snapshot.
    fn single(&self, profile_id: &str, segment_id: &str) -> SpeakerEligibility {
        if !self.setup.voice_model_ready {
            return blocked(EligibilityReason::MissingSetup);
        }
        if !self.has_profile(profile_id) {
            return blocked(EligibilityReason::MissingProfile);
        }
        let Some(segment) = self
            .detail
            .segments
            .iter()
            .find(|segment| segment.id == segment_id)
        else {
            return blocked(EligibilityReason::NotCurrent);
        };
        if segment.recording_id != self.detail.recording.id {
            return blocked(EligibilityReason::NotCurrent);
        }
        if !self.audio_ready(segment) {
            return blocked(EligibilityReason::MissingAudio);
        }
        let clip = match self.detail.voice_clip(segment) {
            Ok(clip) => clip,
            Err(refusal) => {
                let skip: TeachingSkip = refusal.into();
                return blocked(skip.into());
            }
        };
        if let Some(skip) = unsafe_to_teach(
            self.detail,
            &clip.interval,
            segment_id,
            profile_id,
            self.examples,
        ) {
            return blocked(skip.into());
        }
        SpeakerEligibility::Allowed
    }

    /// Eligibility to name one turn and teach its voice.
    pub fn naming(&self, profile_id: &str, segment_id: &str) -> SpeakerEligibility {
        self.single(profile_id, segment_id)
    }

    /// Eligibility to change the person on one turn and teach its voice.
    pub fn reassignment(&self, profile_id: &str, segment_id: &str) -> SpeakerEligibility {
        self.single(profile_id, segment_id)
    }

    /// Eligibility to confirm a suggested person on its turn and teach its
    /// voice. Suggestion revision and coverage remain the caller's checks.
    pub fn suggestion_confirmation(
        &self,
        profile_id: &str,
        segment_id: &str,
    ) -> SpeakerEligibility {
        self.single(profile_id, segment_id)
    }

    /// Exact teaching clips for one selected group, in transcript order. Each
    /// item is either one individually teachable turn or a joined short run.
    pub(super) fn selected_group_items(
        &self,
        profile_id: &str,
        segment_ids: &[String],
    ) -> Result<Vec<SelectedGroupClip>, EligibilityReason> {
        if !self.setup.voice_model_ready {
            return Err(EligibilityReason::MissingSetup);
        }
        if !self.has_profile(profile_id) {
            return Err(EligibilityReason::MissingProfile);
        }
        if segment_ids.is_empty() {
            return Err(EligibilityReason::EmptySelection);
        }
        let unique: BTreeSet<&str> = segment_ids.iter().map(String::as_str).collect();
        if unique.len() != segment_ids.len() {
            return Err(EligibilityReason::DuplicateTurn);
        }
        let mut positions = Vec::with_capacity(segment_ids.len());
        for id in segment_ids {
            let Some(position) = self
                .detail
                .segments
                .iter()
                .position(|segment| &segment.id == id)
            else {
                return Err(EligibilityReason::NotCurrent);
            };
            positions.push(position);
        }
        positions.sort_unstable();
        let mut items: BTreeMap<usize, SelectedGroupClip> = BTreeMap::new();
        let mut short = vec![];
        for &position in &positions {
            let segment = &self.detail.segments[position];
            match self.single(profile_id, &segment.id) {
                SpeakerEligibility::Allowed => {
                    let clip = self
                        .detail
                        .voice_clip(segment)
                        .map_err(|refusal| EligibilityReason::from(TeachingSkip::from(refusal)))?;
                    let end_ms = clip
                        .interval
                        .start_ms
                        .checked_add(clip.interval.duration_ms)
                        .ok_or(EligibilityReason::UnreliableTiming)?;
                    items.insert(
                        position,
                        SelectedGroupClip {
                            segment_ids: vec![segment.id.clone()],
                            track_id: clip.interval.track_id,
                            start_ms: clip.interval.start_ms,
                            end_ms,
                            joined: false,
                        },
                    );
                }
                SpeakerEligibility::Blocked(EligibilityReason::TooShort) => short.push(position),
                SpeakerEligibility::Blocked(reason) => return Err(reason),
            }
        }
        let groups = super::join_teach::partition_short_groups(
            short.clone(),
            |position| Some(*position),
            |group| {
                super::join_teach::joined_interval_for_positions(
                    self.detail,
                    group,
                    profile_id,
                    self.examples,
                )
                .map(|_| ())
            },
        );
        let covered: BTreeSet<usize> = groups.iter().flatten().copied().collect();
        let uncovered: Vec<usize> = short
            .iter()
            .copied()
            .filter(|position| !covered.contains(position))
            .collect();
        if !uncovered.is_empty() {
            let reason = super::join_teach::joined_interval_for_positions(
                self.detail,
                &uncovered,
                profile_id,
                self.examples,
            )
            .err()
            .map(EligibilityReason::from)
            .unwrap_or(EligibilityReason::TooShort);
            return Err(reason);
        }
        for group in groups {
            let (start_ms, end_ms) = super::join_teach::joined_interval_for_positions(
                self.detail,
                &group,
                profile_id,
                self.examples,
            )
            .map_err(EligibilityReason::from)?;
            let first = &self.detail.segments[group[0]];
            let track_id = first
                .track_id
                .clone()
                .ok_or(EligibilityReason::MissingAudio)?;
            let segment_ids = group
                .iter()
                .map(|position| self.detail.segments[*position].id.clone())
                .collect();
            items.insert(
                group[0],
                SelectedGroupClip {
                    segment_ids,
                    track_id,
                    start_ms,
                    end_ms,
                    joined: true,
                },
            );
        }
        Ok(items.into_values().collect())
    }

    /// Eligibility for all picked turns as one action. Every selected turn must
    /// be teachable individually or as a valid joined run of short turns; a
    /// blocked selection reports a reason and names nothing.
    pub fn selected_group(&self, profile_id: &str, segment_ids: &[String]) -> SpeakerEligibility {
        match self.selected_group_items(profile_id, segment_ids) {
            Ok(_) => SpeakerEligibility::Allowed,
            Err(reason) => blocked(reason),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SelectedGroupClip {
    pub segment_ids: Vec<String>,
    pub track_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub joined: bool,
}

#[cfg(test)]
#[path = "eligibility_tests.rs"]
mod tests;
