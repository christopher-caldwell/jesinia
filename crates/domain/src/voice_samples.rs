//! Which turns of one saved label are worth offering for voice verification.
//! Choosing a turn verifies nothing: a person still has to listen.

/// The same bounds guarded teaching accepts for a whole turn.
pub const MIN_SAMPLE_MS: i64 = 3_000;
pub const MAX_SAMPLE_MS: i64 = 30_000;
pub const MAX_SAMPLES: usize = 5;
/// Clips closer together than this likely share noise, position and delivery.
pub const MIN_SAMPLE_GAP_MS: i64 = 30_000;

/// Levels are measured over windows this long.
pub const LEVEL_WINDOW_MS: i64 = 20;
/// The thresholds below are review heuristics, not a measure of speech quality
/// or of whether a voice can be recognized. Levels are relative to full scale
/// with any constant offset removed. About -60 dBFS:
pub const SILENT_RMS: f32 = 0.001;
/// About -44 dBFS. A window at or above this counts as audible.
pub const AUDIBLE_RMS: f32 = 0.006;
pub const MIN_AUDIBLE_MS: i64 = 1_500;
pub const MIN_AUDIBLE_PERCENT: i64 = 30;
/// Decoders may round the last few milliseconds away.
const END_TOLERANCE_MS: i64 = 100;

/// What one pass over the source found inside one clip.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipLevels {
    pub decoded_ms: i64,
    /// False when any decoded sample was not a number.
    pub finite: bool,
    /// Root mean square of each full window.
    pub windows: Vec<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AudioRejection {
    Unreadable,
    /// The source ends before the clip does.
    Truncated,
    Invalid,
    Silent,
    TooQuiet,
    /// Audible only briefly, such as a knock or a single word.
    MostlyQuiet,
    /// Beyond the number of turns screened at once.
    NotScreened,
}

/// Why a measured clip shouldn't be offered. `None` levels mean the source
/// could not be decoded.
pub fn screen_clip(requested_ms: i64, levels: Option<&ClipLevels>) -> Option<AudioRejection> {
    let Some(levels) = levels else {
        return Some(AudioRejection::Unreadable);
    };
    if !levels.finite
        || levels
            .windows
            .iter()
            .any(|level| !level.is_finite() || *level < 0.)
    {
        return Some(AudioRejection::Invalid);
    }
    if levels.decoded_ms + END_TOLERANCE_MS < requested_ms || levels.windows.is_empty() {
        return Some(AudioRejection::Truncated);
    }
    if levels.windows.iter().all(|level| *level < SILENT_RMS) {
        return Some(AudioRejection::Silent);
    }
    let audible = levels
        .windows
        .iter()
        .filter(|level| **level >= AUDIBLE_RMS)
        .count() as i64;
    if audible == 0 {
        return Some(AudioRejection::TooQuiet);
    }
    (audible * LEVEL_WINDOW_MS < MIN_AUDIBLE_MS
        || audible * 100 < levels.windows.len() as i64 * MIN_AUDIBLE_PERCENT)
        .then_some(AudioRejection::MostlyQuiet)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnAssignment {
    /// The label's correction survives and still names the selected person.
    Assigned,
    Changed,
    /// The turn left the Current transcript.
    NotCurrent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnDetection {
    /// No completed speaker detection covers the whole source.
    Unavailable,
    Damaged,
    NoVoice,
    /// One voice over most of the turn and no other voice anywhere in it.
    OneVoice(String),
    PartialCoverage,
    SeveralVoices,
    OverlappingVoices,
}

#[derive(Debug, Clone)]
pub struct VoiceTurn {
    pub segment_id: String,
    pub assignment: TurnAssignment,
    /// Source-local bounds, absent when the turn's times disagree.
    pub span: Option<(i64, i64)>,
    pub detection: TurnDetection,
    /// Other speech was transcribed or detected during the turn.
    pub competing_speech: bool,
    /// A saved voice example already uses some of this audio.
    pub already_taught: bool,
    /// Set by acoustic screening; it only ever removes a turn.
    pub audio: Option<AudioRejection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum VoiceSkip {
    NotCurrent,
    NoLongerAssigned,
    UnreliableTiming,
    NoFullDetection,
    DamagedDetection,
    NoDetectedVoice,
    PartialCoverage,
    SeveralVoices,
    OverlappingVoices,
    CompetingSpeech,
    TooShort,
    TooLong,
    AlreadyTaught,
    Audio(AudioRejection),
    /// Too near a chosen sample to add independent evidence.
    TooCloseToSample,
    /// Enough samples were already chosen.
    SampleLimit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenSample {
    pub segment_id: String,
    pub voice: String,
    pub start_ms: i64,
    pub end_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceSampleSelection {
    /// In source order.
    pub samples: Vec<ChosenSample>,
    pub skipped: Vec<(String, VoiceSkip)>,
}

fn eligible(turn: &VoiceTurn) -> Result<ChosenSample, VoiceSkip> {
    match turn.assignment {
        TurnAssignment::NotCurrent => return Err(VoiceSkip::NotCurrent),
        TurnAssignment::Changed => return Err(VoiceSkip::NoLongerAssigned),
        TurnAssignment::Assigned => {}
    }
    let (start_ms, end_ms) = turn.span.ok_or(VoiceSkip::UnreliableTiming)?;
    let voice = match &turn.detection {
        TurnDetection::Unavailable => return Err(VoiceSkip::NoFullDetection),
        TurnDetection::Damaged => return Err(VoiceSkip::DamagedDetection),
        TurnDetection::NoVoice => return Err(VoiceSkip::NoDetectedVoice),
        TurnDetection::PartialCoverage => return Err(VoiceSkip::PartialCoverage),
        TurnDetection::SeveralVoices => return Err(VoiceSkip::SeveralVoices),
        TurnDetection::OverlappingVoices => return Err(VoiceSkip::OverlappingVoices),
        TurnDetection::OneVoice(voice) => voice.clone(),
    };
    if turn.competing_speech {
        return Err(VoiceSkip::CompetingSpeech);
    }
    if end_ms - start_ms < MIN_SAMPLE_MS {
        return Err(VoiceSkip::TooShort);
    }
    if end_ms - start_ms > MAX_SAMPLE_MS {
        return Err(VoiceSkip::TooLong);
    }
    if turn.already_taught {
        return Err(VoiceSkip::AlreadyTaught);
    }
    if let Some(rejection) = turn.audio {
        return Err(VoiceSkip::Audio(rejection));
    }
    Ok(ChosenSample {
        segment_id: turn.segment_id.clone(),
        voice,
        start_ms,
        end_ms,
    })
}

/// Silence between two clips; negative when they overlap.
fn gap(a: &ChosenSample, b: &ChosenSample) -> i64 {
    (a.start_ms - b.end_ms).max(b.start_ms - a.end_ms)
}

/// Whole eligible turns, spread across the source: the earliest first, then
/// whichever lies furthest from those chosen. Ties go to the longer clip, then
/// the earlier one. The result doesn't depend on the order of `turns`.
pub fn select_voice_samples(turns: &[VoiceTurn]) -> VoiceSampleSelection {
    let mut selection = VoiceSampleSelection::default();
    let mut pool = Vec::new();
    for turn in turns {
        match eligible(turn) {
            Ok(sample) => pool.push(sample),
            Err(reason) => selection.skipped.push((turn.segment_id.clone(), reason)),
        }
    }
    pool.sort_by(|a, b| (a.start_ms, &a.segment_id).cmp(&(b.start_ms, &b.segment_id)));
    while selection.samples.len() < MAX_SAMPLES {
        let nearest = |candidate: &ChosenSample| {
            selection
                .samples
                .iter()
                .map(|chosen| gap(candidate, chosen))
                .min()
        };
        let next = if selection.samples.is_empty() {
            (!pool.is_empty()).then_some(0)
        } else {
            pool.iter()
                .enumerate()
                .filter_map(|(index, candidate)| {
                    let distance = nearest(candidate)?;
                    (distance >= MIN_SAMPLE_GAP_MS).then_some((
                        distance,
                        candidate.end_ms - candidate.start_ms,
                        std::cmp::Reverse(index),
                    ))
                })
                .max()
                .map(|(_, _, std::cmp::Reverse(index))| index)
        };
        let Some(index) = next else {
            break;
        };
        selection.samples.push(pool.remove(index));
    }
    for candidate in pool {
        let near = selection
            .samples
            .iter()
            .any(|chosen| gap(&candidate, chosen) < MIN_SAMPLE_GAP_MS);
        let reason = if near {
            VoiceSkip::TooCloseToSample
        } else {
            VoiceSkip::SampleLimit
        };
        selection.skipped.push((candidate.segment_id, reason));
    }
    selection.samples.sort_by_key(|sample| sample.start_ms);
    selection.skipped.sort();
    selection
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A four second turn starting at the given second.
    fn turn(second: i64) -> VoiceTurn {
        VoiceTurn {
            segment_id: format!("t{second:04}"),
            assignment: TurnAssignment::Assigned,
            span: Some((second * 1000, second * 1000 + 4000)),
            detection: TurnDetection::OneVoice("A".into()),
            competing_speech: false,
            already_taught: false,
            audio: None,
        }
    }

    fn ids(selection: &VoiceSampleSelection) -> Vec<&str> {
        selection
            .samples
            .iter()
            .map(|sample| sample.segment_id.as_str())
            .collect()
    }

    #[test]
    fn samples_spread_over_uneven_clusters() {
        // Ten turns bunched at the start, then three far apart.
        let mut turns: Vec<_> = (0..10).map(|n| turn(n * 5)).collect();
        turns.extend([turn(600), turn(1200), turn(1210)]);
        let selection = select_voice_samples(&turns);
        assert_eq!(ids(&selection), ["t0000", "t0045", "t0600", "t1210"]);
        assert!(
            selection
                .skipped
                .iter()
                .all(|(_, reason)| *reason == VoiceSkip::TooCloseToSample)
        );
        assert_eq!(selection.skipped.len(), turns.len() - 4);
        turns.reverse();
        assert_eq!(select_voice_samples(&turns), selection);
    }

    #[test]
    fn overlapping_and_duplicate_clips_give_one_sample_and_the_set_stays_small() {
        let mut duplicate = turn(0);
        duplicate.segment_id = "copy".into();
        let selection = select_voice_samples(&[turn(0), duplicate, turn(2)]);
        assert_eq!(ids(&selection), ["copy"]);
        let many: Vec<_> = (0..20).map(|n| turn(n * 100)).collect();
        let selection = select_voice_samples(&many);
        assert_eq!(selection.samples.len(), MAX_SAMPLES);
        assert_eq!(
            selection
                .skipped
                .iter()
                .filter(|(_, reason)| *reason == VoiceSkip::SampleLimit)
                .count(),
            15
        );
    }

    type Change = fn(&mut VoiceTurn);

    #[test]
    fn every_ineligible_turn_says_why_and_only_whole_turns_are_offered() {
        use VoiceSkip::*;
        let cases: [(Change, VoiceSkip); 13] = [
            (|t| t.assignment = TurnAssignment::NotCurrent, NotCurrent),
            (|t| t.assignment = TurnAssignment::Changed, NoLongerAssigned),
            (|t| t.span = None, UnreliableTiming),
            (
                |t| t.detection = TurnDetection::Unavailable,
                NoFullDetection,
            ),
            (|t| t.detection = TurnDetection::Damaged, DamagedDetection),
            (|t| t.detection = TurnDetection::NoVoice, NoDetectedVoice),
            (
                |t| t.detection = TurnDetection::PartialCoverage,
                PartialCoverage,
            ),
            (
                |t| t.detection = TurnDetection::SeveralVoices,
                SeveralVoices,
            ),
            (
                |t| t.detection = TurnDetection::OverlappingVoices,
                OverlappingVoices,
            ),
            (|t| t.competing_speech = true, CompetingSpeech),
            (|t| t.span = Some((0, 2999)), TooShort),
            (|t| t.span = Some((0, 30_001)), TooLong),
            (|t| t.already_taught = true, AlreadyTaught),
        ];
        for (change, reason) in cases {
            let mut candidate = turn(0);
            change(&mut candidate);
            let selection = select_voice_samples(&[candidate]);
            assert!(selection.samples.is_empty());
            assert_eq!(selection.skipped, [("t0000".to_string(), reason)]);
        }
        let mut whole = turn(0);
        whole.span = Some((100, 30_100));
        let chosen = &select_voice_samples(&[whole]).samples[0];
        assert_eq!((chosen.start_ms, chosen.end_ms), (100, 30_100));
    }

    fn levels(audible: usize, level: f32, quiet: usize) -> ClipLevels {
        let mut windows = vec![level; audible];
        windows.extend(vec![0.; quiet]);
        ClipLevels {
            decoded_ms: (audible + quiet) as i64 * LEVEL_WINDOW_MS,
            finite: true,
            windows,
        }
    }

    #[test]
    fn levels_reject_silent_quiet_brief_short_and_invalid_clips() {
        use AudioRejection::*;
        let judge = |levels: ClipLevels| screen_clip(4000, Some(&levels));
        assert_eq!(judge(levels(200, 0.1, 0)), None);
        assert_eq!(judge(levels(80, 0.01, 120)), None);
        assert_eq!(judge(levels(200, 0.0005, 0)), Some(Silent));
        assert_eq!(judge(levels(200, 0.003, 0)), Some(TooQuiet));
        // A loud knock, and speech filling too little of a long clip.
        assert_eq!(judge(levels(10, 0.5, 190)), Some(MostlyQuiet));
        assert_eq!(
            screen_clip(30_000, Some(&levels(100, 0.1, 1400))),
            Some(MostlyQuiet)
        );
        assert_eq!(judge(levels(100, 0.1, 0)), Some(Truncated));
        let mut broken = levels(200, 0.1, 0);
        broken.finite = false;
        assert_eq!(judge(broken), Some(Invalid));
        assert_eq!(screen_clip(4000, None), Some(Unreadable));
    }

    #[test]
    fn a_rejected_clip_gives_its_place_to_another_across_time() {
        let mut turns: Vec<_> = (0..8).map(|n| turn(n * 100)).collect();
        let before = select_voice_samples(&turns);
        assert_eq!(ids(&before), ["t0000", "t0100", "t0300", "t0500", "t0700"]);
        turns[3].audio = Some(AudioRejection::Silent);
        let after = select_voice_samples(&turns);
        assert_eq!(after.samples.len(), MAX_SAMPLES);
        assert!(!ids(&after).contains(&"t0300"));
        assert!(
            after
                .skipped
                .contains(&("t0300".into(), VoiceSkip::Audio(AudioRejection::Silent)))
        );
    }
}
