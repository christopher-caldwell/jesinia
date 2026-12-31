use super::*;
use jesinia_domain::corrections::resolve;
use jesinia_domain::{AudioTrack, CorrectionBatch, ProcessingRun, Recording};
use serde_json::{Value, json};

/// The microphone starts five seconds into the meeting.
const OFFSET: i64 = 5_000;

fn track(id: &str, kind: TrackKind, offset: i64) -> AudioTrack {
    AudioTrack {
        id: id.into(),
        recording_id: "r".into(),
        kind,
        path: format!("{id}.synthetic"),
        start_offset_ms: Some(offset),
        sample_rate: None,
        duration_ms: Some(600_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: Value::Null,
    }
}

/// A turn of `length` ms at a source-local second.
fn turn(id: &str, track: &str, second: i64, length: i64) -> TranscriptSegment {
    let offset = if track == "mic" { OFFSET } else { 0 };
    let start = second * 1000;
    TranscriptSegment {
        id: id.into(),
        recording_id: "r".into(),
        run_id: "asr".into(),
        track_id: Some(track.into()),
        ordinal: second as usize,
        start_ms: Some(offset + start),
        end_ms: Some(offset + start + length),
        text: format!("words {id}"),
        speaker_claim: None,
        evidence: json!({"local_start_ms":start,"local_end_ms":start + length}),
    }
}

/// Intervals are (source-local start, end, voice) on the named track.
fn detected(id: &str, track: &str, intervals: &[(i64, i64, &str)]) -> ProcessingRun {
    let offset = if track == "mic" { OFFSET } else { 0 };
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
            .map(|(start, end, voice)| json!({
                "start_ms":start + offset,"end_ms":end + offset,
                "speaker":voice,"track_id":track
            }))
            .collect::<Vec<_>>()}),
        error: None,
        configuration: json!({"track":{"id":track},"request":{}}),
    }
}

fn labeled(segment: &str) -> Correction {
    Correction {
        id: format!("label-{segment}"),
        segment_id: segment.into(),
        profile_id: Some("person".into()),
        replacement_text: None,
        action: "assign".into(),
        created_at: "now".into(),
        batch: Some(CorrectionBatch {
            id: "batch".into(),
            size: 3,
            group: None,
        }),
    }
}

fn later(segment: &str, action: &str, profile: Option<&str>) -> Correction {
    Correction {
        id: format!("{segment}-{action}"),
        segment_id: segment.into(),
        profile_id: profile.map(str::to_owned),
        replacement_text: None,
        action: action.into(),
        created_at: "later".into(),
        batch: None,
    }
}

/// Three labeled microphone turns a minute apart, all one detected voice.
fn records() -> RecordingDetail {
    RecordingDetail {
        recording: Recording {
            id: "r".into(),
            source_key: "r".into(),
            source_kind: "synthetic".into(),
            source_title: "Synthetic".into(),
            title_override: None,
            generated_title: None,
            created_at: "now".into(),
            duration_ms: None,
            metadata: Value::Null,
        },
        tracks: vec![
            track("mic", TrackKind::Microphone, OFFSET),
            track("system", TrackKind::System, 0),
        ],
        segments: vec![
            turn("t0", "mic", 0, 4_000),
            turn("t1", "mic", 60, 4_000),
            turn("t2", "mic", 120, 4_000),
        ],
        runs: vec![detected("d", "mic", &[(0, 300_000, "A")])],
        corrections: ["t0", "t1", "t2"].map(labeled).into(),
        attributions: vec![],
        word_attributions: vec![],
        unmapped_corrected_segments: vec![],
        transcript_revision: 1,
    }
}

fn request() -> SelectVoiceSamplesInput {
    SelectVoiceSamplesInput {
        profile_id: "person".into(),
        recording_id: "r".into(),
        track_id: "mic".into(),
        batch_id: "batch".into(),
    }
}

fn people() -> Vec<SpeakerProfile> {
    vec![SpeakerProfile {
        id: "person".into(),
        name: "Synthetic person".into(),
        created_at: "now".into(),
    }]
}

fn select(detail: &RecordingDetail) -> VoiceSampleReview {
    select_records(detail, &[], &people(), &[], request(), &no_screening).unwrap()
}

fn chosen(review: &VoiceSampleReview) -> Vec<&str> {
    review
        .samples
        .iter()
        .map(|sample| sample.segment_id.as_str())
        .collect()
}

fn skipped(review: &VoiceSampleReview) -> Vec<(&str, VoiceSkip)> {
    review
        .skipped
        .iter()
        .map(|(id, reason)| (id.as_str(), *reason))
        .collect()
}

#[test]
fn whole_turns_keep_source_local_times_and_guarded_teaching_evidence() {
    let records = records();
    let review = select(&records);
    assert_eq!(chosen(&review), ["t0", "t1", "t2"]);
    let sample = &review.samples[1];
    assert_eq!(
        (
            sample.clip.interval.start_ms,
            sample.clip.interval.duration_ms
        ),
        (60_000, 4_000)
    );
    assert_eq!(sample.clip.interval.track_id, "mic");
    assert_eq!(sample.correction_id, "label-t1");
    assert_eq!(
        sample.clip,
        records.reviewed_voice_clip(&records.segments[1]).unwrap()
    );
    assert_eq!(review.speaker_run_id.as_deref(), Some("d"));
    assert_eq!(
        review.limits,
        [
            VoiceSampleLimit::SingleSession,
            VoiceSampleLimit::PredictedSingleVoice,
            VoiceSampleLimit::AudioNotScreened
        ]
    );
    assert_eq!(select(&records), review, "the same records choose the same");
}

#[test]
fn interruptions_and_other_speech_exclude_the_whole_turn() {
    let mut detail = records();
    // A fifth of a second from another voice inside the first turn.
    detail.runs = vec![detected(
        "d",
        "mic",
        &[(0, 300_000, "A"), (2_000, 2_200, "B")],
    )];
    // Someone on the other source speaks during the second turn.
    detail.segments.push(turn("remote", "system", 66, 1_000));
    let review = select(&detail);
    assert_eq!(chosen(&review), ["t2"]);
    assert_eq!(
        skipped(&review),
        [
            ("t0", VoiceSkip::OverlappingVoices),
            ("t1", VoiceSkip::CompetingSpeech)
        ]
    );
    // Detected on the other source without a transcript counts too.
    let mut detail = records();
    detail
        .runs
        .push(detected("s", "system", &[(125_500, 126_000, "R")]));
    assert_eq!(
        skipped(&select(&detail)),
        [("t2", VoiceSkip::CompetingSpeech)]
    );
}

#[test]
fn only_still_assigned_current_turns_are_offered() {
    let mut detail = records();
    detail.corrections.push(later("t0", "unknown", None));
    detail.corrections.push(later("t1", "undo", None));
    // Undone and then assigned by hand is no longer the label's turn.
    detail
        .corrections
        .push(later("t1", "assign", Some("person")));
    let gone = detail.segments.pop().unwrap();
    let review =
        select_records(&detail, &[gone], &people(), &[], request(), &no_screening).unwrap();
    assert!(review.samples.is_empty());
    assert_eq!(
        skipped(&review),
        [
            ("t0", VoiceSkip::NoLongerAssigned),
            ("t1", VoiceSkip::NoLongerAssigned),
            ("t2", VoiceSkip::NotCurrent)
        ]
    );
    assert_eq!(
        resolve("t1", &detail.corrections).speaker,
        Some(corrections::SpeakerOverride::Profile("person".into()))
    );
}

#[test]
fn detection_must_be_full_readable_and_cover_the_turn() {
    let reasons = |runs: Vec<ProcessingRun>| {
        let mut detail = records();
        detail.runs = runs;
        let review = select(&detail);
        assert!(review.samples.is_empty());
        review.skipped_counts
    };
    let only = |reason| BTreeMap::from([(reason, 3)]);
    assert_eq!(reasons(vec![]), only(VoiceSkip::NoFullDetection));
    let mut bounded = detected("d", "mic", &[(0, 300_000, "A")]);
    bounded.configuration["request"] = json!({"duration_ms":300_000});
    assert_eq!(reasons(vec![bounded]), only(VoiceSkip::NoFullDetection));
    let damaged = detected("d", "mic", &[(0, 700_000, "A")]);
    assert_eq!(reasons(vec![damaged]), only(VoiceSkip::DamagedDetection));
    let brief = detected(
        "d",
        "mic",
        &[
            (0, 1_000, "A"),
            (60_000, 61_000, "A"),
            (120_000, 121_000, "A"),
        ],
    );
    assert_eq!(reasons(vec![brief]), only(VoiceSkip::PartialCoverage));
}

#[test]
fn saved_examples_are_not_offered_again_and_split_voices_are_reported() {
    let mut detail = records();
    detail.runs = vec![detected(
        "d",
        "mic",
        &[(0, 90_000, "A"), (90_000, 300_000, "B")],
    )];
    let example = VoiceExample {
        id: "e".into(),
        profile_id: "someone".into(),
        recording_id: "r".into(),
        track_id: "mic".into(),
        start_ms: 2_000,
        end_ms: 5_000,
        model: "synthetic".into(),
        revision: "1".into(),
        capture_domain: "microphone".into(),
        vector: vec![1.],
        verified_at: "now".into(),
    };
    let review = select_records(
        &detail,
        &[],
        &people(),
        &[example],
        request(),
        &no_screening,
    )
    .unwrap();
    assert_eq!(chosen(&review), ["t1", "t2"]);
    assert_eq!(skipped(&review), [("t0", VoiceSkip::AlreadyTaught)]);
    assert!(
        review
            .limits
            .contains(&VoiceSampleLimit::SeveralDetectedVoices(2))
    );
}

#[test]
fn a_change_to_anything_read_changes_the_revision() {
    let revision = select(&records()).review_revision;
    let changes: [fn(&mut RecordingDetail); 6] = [
        |d| d.transcript_revision += 1,
        |d| d.segments[0].text = "other".into(),
        |d| d.corrections.push(later("t0", "unknown", None)),
        |d| d.runs = vec![detected("d2", "mic", &[(0, 300_000, "A")])],
        |d| {
            d.runs
                .push(detected("s", "system", &[(400_000, 401_000, "R")]))
        },
        |d| d.tracks[0].modified_unix_ms = Some(1),
    ];
    for change in changes {
        let mut detail = records();
        change(&mut detail);
        assert_ne!(select(&detail).review_revision, revision);
    }
}

#[test]
fn another_persons_source_or_label_is_refused() {
    let refused = |change: fn(&mut RecordingDetail, &mut SelectVoiceSamplesInput)| {
        let mut detail = records();
        let mut input = request();
        change(&mut detail, &mut input);
        select_records(&detail, &[], &people(), &[], input, &no_screening).unwrap_err()
    };
    use SelectVoiceSamplesError::{Invalid, NotFound};
    assert!(matches!(
        refused(|_, i| i.profile_id = "nobody".into()),
        NotFound(_)
    ));
    assert!(matches!(
        refused(|_, i| i.batch_id = "nothing".into()),
        NotFound(_)
    ));
    // The other source's evidence says nothing about this batch.
    assert!(matches!(
        refused(|_, i| i.track_id = "system".into()),
        NotFound(_)
    ));
    assert!(matches!(
        refused(|d, _| d.segments[1].track_id = Some("system".into())),
        NotFound(_)
    ));
    assert!(matches!(
        refused(|d, _| d.corrections[0].profile_id = Some("other".into())),
        Invalid(_)
    ));
    assert!(matches!(
        refused(|d, _| {
            for c in &mut d.corrections {
                c.action = "group".into();
                c.profile_id = None;
                c.batch.as_mut().unwrap().group = Some("Room".into());
            }
        }),
        Invalid(_)
    ));
    assert!(matches!(
        refused(|d, _| d.tracks[0].available = false),
        Invalid(_)
    ));
}
