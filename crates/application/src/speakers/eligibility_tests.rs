use super::*;
use jesinia_domain::{AudioTrack, ProcessingRun, Recording};
use serde_json::{Value, json};

const OFFSET: i64 = 2_800;

fn track(
    id: &str,
    kind: TrackKind,
    offset: Option<i64>,
    available: bool,
    path: &str,
) -> AudioTrack {
    AudioTrack {
        id: id.into(),
        recording_id: "r".into(),
        kind,
        path: path.into(),
        start_offset_ms: offset,
        sample_rate: Some(48_000),
        duration_ms: Some(60_000),
        available,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: json!({}),
    }
}

fn turn_at(
    id: &str,
    track: &str,
    offset: i64,
    local_start: i64,
    local_end: i64,
    ordinal: usize,
) -> TranscriptSegment {
    TranscriptSegment {
        id: id.into(),
        recording_id: "r".into(),
        run_id: "asr".into(),
        track_id: Some(track.into()),
        ordinal,
        start_ms: Some(local_start + offset),
        end_ms: Some(local_end + offset),
        text: format!("words {id}"),
        speaker_claim: None,
        evidence: json!({"local_start_ms":local_start,"local_end_ms":local_end}),
    }
}

fn turn(id: &str, local_start: i64, local_end: i64, ordinal: usize) -> TranscriptSegment {
    turn_at(id, "track", OFFSET, local_start, local_end, ordinal)
}

fn detected(id: &str, track: &str, offset: i64, intervals: &[(i64, i64, &str)]) -> ProcessingRun {
    ProcessingRun {
        id: id.into(),
        recording_id: "r".into(),
        kind: "diarization".into(),
        model: "synthetic".into(),
        model_revision: "1".into(),
        started_at: "now".into(),
        completed_at: Some("now".into()),
        status: "completed".into(),
        result: json!({"intervals": intervals
            .iter()
            .map(|(start, end, speaker)| json!({
                "start_ms":start + offset,"end_ms":end + offset,
                "speaker":speaker,"track_id":track
            }))
            .collect::<Vec<_>>()}),
        error: None,
        configuration: json!({"track":{"id":track},"request":{}}),
    }
}

fn damaged_detection(id: &str, track: &str) -> ProcessingRun {
    let mut run = detected(id, track, OFFSET, &[]);
    run.result = json!("damaged");
    run
}

fn full_detection() -> ProcessingRun {
    detected("detection", "track", OFFSET, &[(0, 60_000, "A")])
}

fn detail(
    tracks: Vec<AudioTrack>,
    segments: Vec<TranscriptSegment>,
    runs: Vec<ProcessingRun>,
) -> RecordingDetail {
    RecordingDetail {
        recording: Recording {
            id: "r".into(),
            source_key: "r".into(),
            source_kind: "synthetic".into(),
            source_title: "Synthetic".into(),
            title_override: None,
            generated_title: None,
            created_at: "now".into(),
            duration_ms: Some(60_000),
            metadata: Value::Null,
        },
        tracks,
        segments,
        runs,
        corrections: vec![],
        attributions: vec![],
        word_attributions: vec![],
        unmapped_corrected_segments: vec![],
        transcript_revision: 0,
    }
}

fn profiles() -> Vec<SpeakerProfile> {
    vec![SpeakerProfile {
        id: "person".into(),
        name: "Synthetic person".into(),
        created_at: "now".into(),
    }]
}

/// One valid 4-second turn on an aligned source.
fn single_scene() -> (RecordingDetail, Vec<SpeakerProfile>, Vec<VoiceExample>) {
    (
        detail(
            vec![track(
                "track",
                TrackKind::System,
                Some(OFFSET),
                true,
                "track.synthetic",
            )],
            vec![turn("turn", 1000, 5000, 0)],
            vec![full_detection()],
        ),
        profiles(),
        vec![],
    )
}

fn assert_single_parity(
    detail: &RecordingDetail,
    profiles: &[SpeakerProfile],
    examples: &[VoiceExample],
    expected: SpeakerEligibility,
) {
    let snapshot = EligibilitySnapshot::new(detail, profiles, examples);
    for actual in [
        snapshot.naming("person", "turn"),
        snapshot.reassignment("person", "turn"),
        snapshot.suggestion_confirmation("person", "turn"),
    ] {
        assert_eq!(actual, expected);
    }
}

#[test]
fn single_actions_have_parity_across_typed_blockers() {
    let (detail, profiles, examples) = single_scene();
    assert_single_parity(&detail, &profiles, &examples, SpeakerEligibility::Allowed);

    let (mut detail, profiles, examples) = single_scene();
    detail.runs = vec![damaged_detection("track", "track")];
    assert_single_parity(
        &detail,
        &profiles,
        &examples,
        SpeakerEligibility::Blocked(EligibilityReason::DamagedDetection),
    );

    let (mut detail, profiles, examples) = single_scene();
    detail.runs = vec![detected(
        "detection",
        "track",
        OFFSET,
        &[(0, 60_000, "A"), (1_500, 2_500, "B")],
    )];
    assert_single_parity(
        &detail,
        &profiles,
        &examples,
        SpeakerEligibility::Blocked(EligibilityReason::SeveralVoices),
    );

    let (mut detail, profiles, examples) = single_scene();
    detail.segments.push(turn("other", 2_000, 2_500, 1));
    assert_single_parity(
        &detail,
        &profiles,
        &examples,
        SpeakerEligibility::Blocked(EligibilityReason::OverlappingSpeech),
    );

    let (mut detail, profiles, examples) = single_scene();
    detail.segments[0].start_ms = None;
    detail.segments[0].end_ms = None;
    assert_single_parity(
        &detail,
        &profiles,
        &examples,
        SpeakerEligibility::Blocked(EligibilityReason::UnreliableTiming),
    );

    let (detail, profiles, mut examples) = single_scene();
    examples.push(VoiceExample {
        id: "already-taught".into(),
        profile_id: "other".into(),
        recording_id: "r".into(),
        track_id: "track".into(),
        start_ms: 2000,
        end_ms: 3000,
        model: "synthetic".into(),
        revision: "1".into(),
        capture_domain: "system".into(),
        vector: vec![1.],
        verified_at: "now".into(),
    });
    assert_single_parity(
        &detail,
        &profiles,
        &examples,
        SpeakerEligibility::Blocked(EligibilityReason::VerifiedForSomeoneElse),
    );
}

#[test]
fn missing_setup_and_audio_have_typed_reasons() {
    let (detail, _, examples) = single_scene();
    let snapshot = EligibilitySnapshot::new(&detail, &[], &examples);
    assert_eq!(
        snapshot.naming("person", "turn"),
        SpeakerEligibility::Blocked(EligibilityReason::MissingProfile)
    );
    assert_eq!(
        snapshot.selected_group("person", &["turn".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::MissingProfile)
    );

    for missing_audio in [
        track(
            "track",
            TrackKind::System,
            Some(OFFSET),
            false,
            "track.synthetic",
        ),
        track("track", TrackKind::System, Some(OFFSET), true, ""),
        track(
            "track",
            TrackKind::Playback,
            Some(OFFSET),
            true,
            "track.synthetic",
        ),
    ] {
        let (mut detail, profiles, examples) = single_scene();
        detail.tracks = vec![missing_audio];
        assert_single_parity(
            &detail,
            &profiles,
            &examples,
            SpeakerEligibility::Blocked(EligibilityReason::MissingAudio),
        );
    }

    let (mut detail, profiles, examples) = single_scene();
    detail.segments.clear();
    assert_single_parity(
        &detail,
        &profiles,
        &examples,
        SpeakerEligibility::Blocked(EligibilityReason::NotCurrent),
    );
}

#[test]
fn damaged_other_source_blocks_single_and_selected_group_actions() {
    let (mut detail, profiles, examples) = single_scene();
    detail.tracks.push(track(
        "second",
        TrackKind::Microphone,
        Some(OFFSET),
        true,
        "second.synthetic",
    ));
    detail
        .runs
        .push(damaged_detection("second-detection", "second"));
    assert_single_parity(
        &detail,
        &profiles,
        &examples,
        SpeakerEligibility::Blocked(EligibilityReason::OtherSourceUnverifiable),
    );

    let (mut detail, profiles, examples) = short_pair_scene();
    detail.tracks.push(track(
        "second",
        TrackKind::Microphone,
        Some(OFFSET),
        true,
        "second.synthetic",
    ));
    detail
        .runs
        .push(damaged_detection("second-detection", "second"));
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &["a".into(), "b".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::OtherSourceUnverifiable)
    );
}

/// Two 2-second turns half a second apart on the same aligned source.
fn short_pair_scene() -> (RecordingDetail, Vec<SpeakerProfile>, Vec<VoiceExample>) {
    (
        detail(
            vec![track(
                "track",
                TrackKind::System,
                Some(OFFSET),
                true,
                "track.synthetic",
            )],
            vec![turn("a", 1000, 3000, 0), turn("b", 3500, 5500, 1)],
            vec![full_detection()],
        ),
        profiles(),
        vec![],
    )
}

#[test]
fn selected_groups_allow_valid_joined_short_clips() {
    let (mut detail, profiles, examples) = short_pair_scene();
    // A full valid run may leave an undetected pause between same-speaker turns.
    detail.runs = vec![detected(
        "detection",
        "track",
        OFFSET,
        &[(1000, 3000, "A"), (3500, 5500, "A")],
    )];
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.naming("person", "a"),
        SpeakerEligibility::Blocked(EligibilityReason::TooShort)
    );
    assert_eq!(
        snapshot.selected_group("person", &["b".into(), "a".into()]),
        SpeakerEligibility::Allowed
    );

    // A valid long turn and a valid joined short run may be selected together.
    let (mut detail, profiles, examples) = short_pair_scene();
    detail.segments.insert(0, turn("long", 32_000, 36_000, 0));
    detail.segments[1].ordinal = 1;
    detail.segments[2].ordinal = 2;
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &["a".into(), "b".into(), "long".into()]),
        SpeakerEligibility::Allowed
    );
}

#[test]
fn intervening_speech_blocks_selected_group() {
    let (mut detail, profiles, examples) = short_pair_scene();
    detail.segments.push(turn("between", 3100, 3400, 2));
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &["a".into(), "b".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::OverlappingSpeech)
    );

    let (mut detail, profiles, examples) = short_pair_scene();
    detail.tracks.push(track(
        "second",
        TrackKind::Microphone,
        Some(OFFSET),
        true,
        "second.synthetic",
    ));
    detail.runs.push(detected(
        "second-detection",
        "second",
        OFFSET,
        &[(3100, 3400, "R")],
    ));
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &["a".into(), "b".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::OverlappingSpeech)
    );
}

#[test]
fn invalid_selected_groups_block_the_whole_selection_with_reasons() {
    let (detail, profiles, examples) = short_pair_scene();
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &[]),
        SpeakerEligibility::Blocked(EligibilityReason::EmptySelection)
    );
    assert_eq!(
        snapshot.selected_group("person", &["a".into(), "a".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::DuplicateTurn)
    );
    assert_eq!(
        snapshot.selected_group("person", &["missing".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::NotCurrent)
    );
    assert_eq!(
        snapshot.selected_group("person", &["a".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::TooShort)
    );

    let (mut detail, profiles, examples) = short_pair_scene();
    detail.segments[1] = turn("b", 4200, 6200, 1);
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &["a".into(), "b".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::NotContiguous)
    );

    let (mut detail, profiles, examples) = short_pair_scene();
    detail.segments[1] = turn("b", 2500, 4500, 1);
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &["a".into(), "b".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::OverlappingSpeech)
    );

    let (mut detail, profiles, examples) = short_pair_scene();
    detail.runs = vec![damaged_detection("track", "track")];
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &["a".into(), "b".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::DamagedDetection)
    );

    // A valid turn does not make a blocked selection apply part of its picks.
    let (mut detail, profiles, examples) = short_pair_scene();
    detail.segments[0] = turn("long", 1000, 5000, 0);
    detail.segments[1] = turn("b", 5500, 7000, 1);
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &["long".into(), "b".into()]),
        SpeakerEligibility::Blocked(EligibilityReason::TooShort)
    );

    // A run of short turns lasting over 30 seconds is one invalid group.
    let (mut detail, profiles, examples) = short_pair_scene();
    detail.segments = (0..11)
        .map(|i| {
            let start = 1000 + i as i64 * 2900;
            turn(&format!("turn-{i:02}"), start, start + 2900, i)
        })
        .collect();
    let ids: Vec<String> = (0..11).map(|i| format!("turn-{i:02}")).collect();
    let snapshot = EligibilitySnapshot::new(&detail, &profiles, &examples);
    assert_eq!(
        snapshot.selected_group("person", &ids),
        SpeakerEligibility::Blocked(EligibilityReason::TooLong)
    );
}
