//! Side-effect-free speaker action eligibility from retained snapshots. It
//! reads no persistence, filesystem, model or queue and returns the same policy
//! for naming, reassignment, suggestion confirmation and selected groups.
use super::*;
use std::collections::BTreeSet;

/// Why an action cannot safely name and teach its selected turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EligibilityReason {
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
            Self::MissingProfile => "Choose a person before naming this turn.",
            Self::MissingAudio => "This turn has no available original audio.",
            Self::UnreliableTiming => "This turn has no reliable source timing.",
            Self::TooShort => "This turn is shorter than 3 seconds.",
            Self::TooLong => "This turn is longer than 30 seconds.",
            Self::DamagedDetection => "Speaker detection for this source is damaged.",
            Self::SeveralVoices => {
                "More than one person is speaking here. Choose a clearer section."
            }
            Self::OverlappingSpeech => "Other speech overlaps this turn.",
            Self::OtherSourceUnverifiable => {
                "Speaker detection for another source is damaged or can't be placed in time, \
                 so overlapping speech can't be ruled out."
            }
            Self::VoiceUnconfirmed => {
                "Speaker detection doesn't show one voice through these turns."
            }
            Self::VerifiedForSomeoneElse => {
                "This audio is already a verified example of someone else."
            }
            Self::NotCurrent => "This turn is no longer in the current transcript.",
            Self::AssignmentChanged => "The speaker of this turn changed.",
            Self::TurnChanged => "This turn or its audio source changed.",
            Self::NotContiguous => "These turns are not one uninterrupted stretch of speech.",
            Self::EmptySelection => "Select at least one turn.",
            Self::DuplicateTurn => "The same turn was selected more than once.",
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

/// Facts already loaded by the caller. Checking them is synchronous and does
/// not touch a port, read a file, invoke a model or change any state.
#[derive(Debug, Clone, Copy)]
pub struct EligibilitySnapshot<'a> {
    pub detail: &'a RecordingDetail,
    pub profiles: &'a [SpeakerProfile],
    pub examples: &'a [VoiceExample],
}

impl<'a> EligibilitySnapshot<'a> {
    pub fn new(
        detail: &'a RecordingDetail,
        profiles: &'a [SpeakerProfile],
        examples: &'a [VoiceExample],
    ) -> Self {
        Self {
            detail,
            profiles,
            examples,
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

    /// Eligibility for all picked turns as one action. Every selected turn must
    /// be teachable individually or as a valid joined run of short turns; a
    /// blocked selection reports a reason and names nothing.
    pub fn selected_group(&self, profile_id: &str, segment_ids: &[String]) -> SpeakerEligibility {
        if !self.has_profile(profile_id) {
            return blocked(EligibilityReason::MissingProfile);
        }
        if segment_ids.is_empty() {
            return blocked(EligibilityReason::EmptySelection);
        }
        let unique: BTreeSet<&str> = segment_ids.iter().map(String::as_str).collect();
        if unique.len() != segment_ids.len() {
            return blocked(EligibilityReason::DuplicateTurn);
        }
        let mut positions = Vec::with_capacity(segment_ids.len());
        for id in segment_ids {
            let Some(position) = self
                .detail
                .segments
                .iter()
                .position(|segment| &segment.id == id)
            else {
                return blocked(EligibilityReason::NotCurrent);
            };
            positions.push(position);
        }
        positions.sort_unstable();
        let mut short = vec![];
        for &position in &positions {
            match self.single(profile_id, &self.detail.segments[position].id) {
                SpeakerEligibility::Allowed => {}
                SpeakerEligibility::Blocked(EligibilityReason::TooShort) => short.push(position),
                SpeakerEligibility::Blocked(reason) => return blocked(reason),
            }
        }
        let mut start = 0;
        while start < short.len() {
            let mut end = start + 1;
            while end < short.len() && short[end] == short[end - 1] + 1 {
                end += 1;
            }
            if let Err(skip) = super::join_teach::joined_interval_for_positions(
                self.detail,
                &short[start..end],
                profile_id,
                self.examples,
            ) {
                return blocked(skip.into());
            }
            start = end;
        }
        SpeakerEligibility::Allowed
    }
}

#[cfg(test)]
#[path = "eligibility_tests.rs"]
mod tests;
