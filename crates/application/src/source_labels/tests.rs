use super::*;
use jesinia_domain::source_labels::SkipReason::{
    DamagedSpeakerEvidence, ExplicitUnknown, ManualAssignment, NoVoiceEvidence, OverlappingVoices,
    SpeakerTurns, UnconfirmedVoice, UnreliableTiming,
};
use jesinia_domain::{AudioTrack, Correction, ProcessingRun, Recording};
use serde_json::{Value, json};

/// The microphone starts five seconds into the meeting.
const OFFSET: i64 = 5000;

fn track(id: &str, kind: TrackKind, offset: i64) -> AudioTrack {
    AudioTrack {
        id: id.into(),
        recording_id: "r".into(),
        kind,
        path: format!("{id}.synthetic"),
        start_offset_ms: Some(offset),
        sample_rate: None,
        duration_ms: Some(60_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: Value::Null,
    }
}

/// A turn given by its source-local second.
fn turn(id: &str, track: &str, second: i64) -> TranscriptSegment {
    let offset = if track == "mic" { OFFSET } else { 0 };
    TranscriptSegment {
        id: id.into(),
        recording_id: "r".into(),
        run_id: "asr".into(),
        track_id: Some(track.into()),
        ordinal: second as usize,
        start_ms: Some(offset + second * 1000),
        end_ms: Some(offset + second * 1000 + 1000),
        text: format!("words {id}"),
        speaker_claim: None,
        evidence: json!({"local_start_ms":second * 1000,"local_end_ms":second * 1000 + 1000}),
    }
}

fn detail(segments: Vec<TranscriptSegment>) -> RecordingDetail {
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
        segments,
        runs: vec![],
        corrections: vec![],
        attributions: vec![],
        word_attributions: vec![],
        unmapped_corrected_segments: vec![],
        transcript_revision: 1,
    }
}

/// Intervals are (meeting start, meeting end, voice).
fn detected(id: &str, track: &str, intervals: &[(i64, i64, &str)]) -> ProcessingRun {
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
                "start_ms":start,"end_ms":end,"speaker":voice,"track_id":track
            }))
            .collect::<Vec<_>>()}),
        error: None,
        configuration: json!({"track":{"id":track},"request":{}}),
    }
}

fn correction(
    segment: &str,
    action: &str,
    profile: Option<&str>,
    text: Option<&str>,
) -> Correction {
    Correction {
        id: format!("{segment}-{action}-{profile:?}-{text:?}"),
        segment_id: segment.into(),
        profile_id: profile.map(str::to_owned),
        replacement_text: text.map(str::to_owned),
        action: action.into(),
        created_at: "now".into(),
        batch: None,
    }
}

fn person(voices: &[&str]) -> SourceLabelTarget {
    SourceLabelTarget::Person {
        profile_id: "person".into(),
        confirmed_voices: voices.iter().map(|voice| voice.to_string()).collect(),
    }
}

fn group() -> SourceLabelTarget {
    SourceLabelTarget::Group {
        label: "Synthetic room".into(),
    }
}

fn request(target: SourceLabelTarget) -> PreviewSourceLabelInput {
    PreviewSourceLabelInput {
        recording_id: "r".into(),
        track_id: "mic".into(),
        target,
        scope: SourceLabelScope::WholeSource,
        exceptions: vec![],
    }
}

fn except(start_ms: i64, end_ms: i64) -> TimeException {
    TimeException { start_ms, end_ms }
}

fn profiles() -> Vec<SpeakerProfile> {
    vec![SpeakerProfile {
        id: "person".into(),
        name: "Synthetic person".into(),
        created_at: "now".into(),
    }]
}

fn preview(
    detail: &RecordingDetail,
    input: PreviewSourceLabelInput,
) -> Result<SourceLabelPreview, PreviewSourceLabelError> {
    preview_records(detail, &profiles(), input)
}

fn proposed(preview: &SourceLabelPreview) -> Vec<&str> {
    preview
        .selection
        .proposed
        .iter()
        .map(|turn| turn.segment_id.as_str())
        .collect()
}

fn skipped(preview: &SourceLabelPreview) -> Vec<(&str, SkipReason)> {
    preview
        .selection
        .skipped
        .iter()
        .map(|turn| (turn.segment_id.as_str(), turn.reason))
        .collect()
}

#[test]
fn exceptions_use_the_meeting_clock_and_half_open_boundaries() {
    let records = detail((0..4).map(|n| turn(&format!("t{n}"), "mic", n)).collect());
    // Turns cover 5–6, 6–7, 7–8 and 8–9 seconds of the meeting.
    let mut input = request(person(&[]));
    input.exceptions = vec![except(7000, 8000)];
    let result = preview(&records, input.clone()).unwrap();
    assert_eq!(proposed(&result), ["t0", "t1", "t3"]);
    assert_eq!(skipped(&result), [("t2", SkipReason::TimeException)]);
    assert_eq!(result.skipped_counts[&SkipReason::TimeException], 1);
    // One millisecond over a boundary reaches the neighbor.
    input.exceptions = vec![except(6999, 8001)];
    assert_eq!(proposed(&preview(&records, input.clone()).unwrap()), ["t0"]);
    // Source-local times are not offset a second time.
    input.exceptions = vec![except(2000, 3000)];
    assert_eq!(
        proposed(&preview(&records, input.clone()).unwrap()).len(),
        4
    );
    for bad in [except(-1, 10), except(10, 10)] {
        input.exceptions = vec![bad];
        assert!(matches!(
            preview(&records, input.clone()),
            Err(PreviewSourceLabelError::Invalid(_))
        ));
    }
}

#[test]
fn another_voice_is_never_folded_into_one_person() {
    let mut records = detail((0..5).map(|n| turn(&format!("t{n}"), "mic", n)).collect());
    records.runs = vec![detected(
        "run",
        "mic",
        &[
            (5000, 6000, "a"),
            // A brief other voice on its own turn.
            (6000, 6200, "b"),
            (7000, 7800, "a"),
            (7800, 8000, "b"),
            (8000, 9000, "a"),
            (8400, 8500, "b"),
        ],
    )];
    let unreviewed = preview(&records, request(person(&[]))).unwrap();
    assert!(proposed(&unreviewed).is_empty());
    assert_eq!(
        skipped(&unreviewed),
        [
            ("t0", UnconfirmedVoice),
            ("t1", UnconfirmedVoice),
            ("t2", SpeakerTurns),
            ("t3", OverlappingVoices),
            ("t4", NoVoiceEvidence),
        ]
    );
    assert_eq!(
        unreviewed.selection.voices,
        BTreeMap::from([("a".into(), 3), ("b".into(), 3)])
    );
    let reviewed = preview(&records, request(person(&["a"]))).unwrap();
    assert_eq!(proposed(&reviewed), ["t0"]);
    assert_eq!(reviewed.selection.proposed[0].voice.as_deref(), Some("a"));
    // A group claims no identity, but turns with several voices stay as they are.
    let mixed = preview(&records, request(group())).unwrap();
    assert_eq!(proposed(&mixed), ["t0", "t1", "t4"]);
    // The reviewer can say a split voice is one person.
    let both = preview(&records, request(person(&["a", "b"]))).unwrap();
    assert_eq!(proposed(&both), ["t0", "t1"]);
    assert!(matches!(
        preview(&records, request(person(&["c"]))),
        Err(PreviewSourceLabelError::Invalid(_))
    ));
}

#[test]
fn manual_decisions_and_unknown_are_protected_and_text_edits_remain() {
    let mut records = detail((0..5).map(|n| turn(&format!("t{n}"), "mic", n)).collect());
    records.corrections = vec![
        correction("t0", "assign", Some("someone"), None),
        correction("t1", "unknown", None, None),
        correction("t2", "text", None, Some("corrected words")),
        correction("t3", "assign", Some("person"), None),
        correction("t4", "assign", Some("someone"), None),
        correction("t4", "undo", None, None),
    ];
    let before = records.corrections.clone();
    for target in [person(&[]), group()] {
        let result = preview(&records, request(target)).unwrap();
        assert_eq!(proposed(&result), ["t2", "t4"]);
        assert_eq!(
            skipped(&result),
            [
                ("t0", ManualAssignment),
                ("t1", ExplicitUnknown),
                ("t3", ManualAssignment),
            ]
        );
    }
    assert_eq!(records.corrections.len(), before.len());
}

#[test]
fn only_the_chosen_original_source_and_current_turns_are_considered() {
    let mut records = detail(vec![
        turn("m0", "mic", 0),
        turn("m1", "mic", 1),
        turn("s0", "system", 5),
    ]);
    records.runs = vec![
        detected("mic-run", "mic", &[(5000, 7000, "a")]),
        detected("system-run", "system", &[(5000, 6000, "b")]),
    ];
    let whole = preview(&records, request(person(&[]))).unwrap();
    assert_eq!(proposed(&whole), ["m0", "m1"]);
    assert_eq!(whole.speaker_run_id.as_deref(), Some("mic-run"));
    assert!(whole.full_source_analysis);
    let mut input = request(person(&[]));
    input.scope = SourceLabelScope::Turns(BTreeSet::from(["m1".into()]));
    assert_eq!(proposed(&preview(&records, input.clone()).unwrap()), ["m1"]);
    for missing in ["s0", "replaced"] {
        input.scope = SourceLabelScope::Turns(BTreeSet::from([missing.into()]));
        assert!(matches!(
            preview(&records, input.clone()),
            Err(PreviewSourceLabelError::Conflict(_))
        ));
    }
    input.scope = SourceLabelScope::Turns(BTreeSet::new());
    assert!(matches!(
        preview(&records, input),
        Err(PreviewSourceLabelError::Invalid(_))
    ));
    records.tracks[0].kind = TrackKind::Playback;
    assert!(matches!(
        preview(&records, request(group())),
        Err(PreviewSourceLabelError::Invalid(_))
    ));
}

#[test]
fn unreliable_timing_and_unreadable_detection_propose_nothing_for_those_turns() {
    let mut untimed = turn("untimed", "mic", 1);
    (untimed.start_ms, untimed.end_ms) = (None, None);
    let mut shifted = turn("shifted", "mic", 2);
    shifted.start_ms = Some(2000);
    let mut records = detail(vec![turn("good", "mic", 0), untimed, shifted]);
    let result = preview(&records, request(person(&[]))).unwrap();
    assert_eq!(proposed(&result), ["good"]);
    assert_eq!(
        skipped(&result),
        [("untimed", UnreliableTiming), ("shifted", UnreliableTiming)]
    );
    assert!(!result.full_source_analysis);
    // Detection that points at another source cannot clear any turn.
    records.runs = vec![detected("run", "mic", &[(5000, 6000, "a")])];
    records.runs[0].result["intervals"][0]["track_id"] = json!("system");
    let damaged = preview(&records, request(person(&[]))).unwrap();
    assert!(proposed(&damaged).is_empty());
    assert_eq!(skipped(&damaged)[0], ("good", DamagedSpeakerEvidence));
    records.runs.clear();
    records.tracks[0].start_offset_ms = None;
    assert!(proposed(&preview(&records, request(group())).unwrap()).is_empty());
}

#[test]
fn the_revision_binds_the_request_and_the_evidence() {
    let mut records = detail(vec![turn("t0", "mic", 0), turn("t1", "mic", 1)]);
    let base = request(person(&[]));
    let revision = |records: &RecordingDetail, input: &PreviewSourceLabelInput| {
        preview(records, input.clone()).unwrap().review_revision
    };
    let first = revision(&records, &base);
    assert_eq!(first, revision(&records, &base));
    let mut excepted = base.clone();
    excepted.exceptions = vec![except(9000, 9100), except(8000, 8100)];
    let ordered = revision(&records, &excepted);
    assert_ne!(first, ordered);
    excepted.exceptions.reverse();
    excepted.exceptions.push(except(8000, 8100));
    assert_eq!(ordered, revision(&records, &excepted));
    let mut scoped = base.clone();
    scoped.scope = SourceLabelScope::Turns(BTreeSet::from(["t0".into(), "t1".into()]));
    assert_ne!(first, revision(&records, &scoped));
    assert_ne!(first, revision(&records, &request(group())));

    let mut changed = records.clone();
    changed.transcript_revision += 1;
    assert_ne!(first, revision(&changed, &base));
    let mut changed = records.clone();
    changed.segments[1].text = "other words".into();
    assert_ne!(first, revision(&changed, &base));
    let mut changed = records.clone();
    changed.tracks[0].available = false;
    assert_ne!(first, revision(&changed, &base));
    let mut changed = records.clone();
    changed.runs = vec![detected("run", "mic", &[])];
    assert_ne!(first, revision(&changed, &base));
    // An assignment that is undone leaves the same labels but a new revision.
    records.corrections = vec![
        correction("t0", "assign", Some("someone"), None),
        correction("t0", "undo", None, None),
    ];
    assert_ne!(first, revision(&records, &base));
}

#[test]
fn unknown_targets_and_empty_labels_are_refused() {
    let records = detail(vec![turn("t0", "mic", 0)]);
    assert!(matches!(
        preview_records(&records, &[], request(person(&[]))),
        Err(PreviewSourceLabelError::NotFound(_))
    ));
    assert!(matches!(
        preview(
            &records,
            request(SourceLabelTarget::Group { label: " ".into() })
        ),
        Err(PreviewSourceLabelError::Invalid(_))
    ));
    let mut elsewhere = request(group());
    elsewhere.track_id = "other".into();
    assert!(matches!(
        preview(&records, elsewhere),
        Err(PreviewSourceLabelError::NotFound(_))
    ));
}

/// Records as (turn, track, second), with two voices on the microphone.
fn shown() -> RecordingDetail {
    let mut records = detail((0..4).map(|n| turn(&format!("t{n}"), "mic", n)).collect());
    records.runs = vec![detected(
        "d",
        "mic",
        &[(5000, 8000, "A"), (8000, 9000, "B")],
    )];
    records
}

#[test]
fn shown_evidence_changes_with_anything_the_reviewer_read() {
    let records = shown();
    let evidence = source_evidence(&records, "mic").unwrap();
    let mut reordered = records.clone();
    reordered.segments.reverse();
    reordered.unmapped_corrected_segments = vec!["elsewhere".into()];
    assert_eq!(source_evidence(&reordered, "mic").unwrap(), evidence);

    let changes: [fn(&mut RecordingDetail); 5] = [
        // Another run reusing the same voice names.
        |d| d.runs = vec![detected("d2", "mic", &[(5000, 9000, "A")])],
        // The same run with other intervals.
        |d| d.runs = vec![detected("d", "mic", &[(5000, 9000, "B")])],
        |d| d.corrections = vec![correction("t0", "unknown", None, None)],
        |d| d.segments[0].text = "other words".into(),
        |d| d.transcript_revision += 1,
    ];
    for change in changes {
        let mut changed = records.clone();
        change(&mut changed);
        assert_ne!(source_evidence(&changed, "mic").unwrap(), evidence);
    }
}

#[test]
fn voice_samples_come_only_from_turns_the_preview_counted() {
    let mut records = shown();
    let sample = |records: &RecordingDetail, input| {
        preview(records, input).unwrap().selection.samples["A"].clone()
    };
    assert_eq!(sample(&records, request(person(&[]))).segment_id, "t0");

    // A left-out turn and an unchosen turn of the same voice are passed over.
    let mut input = request(person(&[]));
    input.exceptions = vec![except(5000, 6000)];
    assert_eq!(sample(&records, input).segment_id, "t1");
    let mut input = request(person(&[]));
    input.scope = SourceLabelScope::Turns(["t2".to_string()].into());
    assert_eq!(sample(&records, input).segment_id, "t2");

    // A turn the reviewer labeled is used only when there is no other.
    records.corrections = vec![correction("t0", "unknown", None, None)];
    assert_eq!(sample(&records, request(person(&[]))).segment_id, "t1");

    // A turn shared with another voice is used only when there is no clean one.
    records.corrections = vec![];
    records.runs = vec![detected(
        "d",
        "mic",
        &[(5000, 9000, "A"), (5200, 5800, "B")],
    )];
    let clean = sample(&records, request(person(&[])));
    assert_eq!((clean.segment_id.as_str(), clean.alone), ("t1", true));
    let mut input = request(person(&[]));
    input.scope = SourceLabelScope::Turns(["t0".to_string()].into());
    let shared = sample(&records, input);
    assert_eq!((shared.segment_id.as_str(), shared.alone), ("t0", false));
}

fn labeled(id: &str, segment: &str, batch: &str, group: Option<&str>) -> Correction {
    Correction {
        id: id.into(),
        segment_id: segment.into(),
        profile_id: group.is_none().then(|| "person".into()),
        replacement_text: None,
        action: if group.is_some() { "group" } else { "assign" }.into(),
        created_at: id.into(),
        batch: Some(jesinia_domain::CorrectionBatch {
            id: batch.into(),
            size: 2,
            group: group.map(str::to_owned),
        }),
    }
}

#[test]
fn saved_batches_are_listed_newest_first_with_what_protects_them() {
    let mut records = shown();
    records.corrections = vec![
        labeled("c0", "t0", "first", Some("Room")),
        labeled("c1", "t1", "first", Some("Room")),
        labeled("c2", "t2", "second", Some("Room")),
        labeled("c3", "t3", "second", Some("Room")),
    ];
    let listed = history::batches(&records, &[], &profiles(), "mic");
    assert_eq!(
        listed.iter().map(|b| &b.batch_id[..]).collect::<Vec<_>>(),
        ["second", "first"]
    );
    assert!(listed.iter().all(|batch| batch.can_undo()));
    assert!(history::batches(&records, &[], &profiles(), "system").is_empty());

    records
        .corrections
        .push(correction("t0", "text", None, Some("edited")));
    records
        .corrections
        .push(correction("t1", "undo", None, None));
    let first = &history::batches(&records, &[], &profiles(), "mic")[1];
    assert_eq!(first.count(BatchTurnState::ChangedSince), 1);
    assert_eq!(first.count(BatchTurnState::Undone), 1);
    assert!(!first.can_undo());

    // Turns that left the Current transcript are still found on their source.
    let replaced: Vec<_> = records.segments.drain(2..).collect();
    let second = &history::batches(&records, &replaced, &profiles(), "mic")[0];
    assert_eq!(second.count(BatchTurnState::NotCurrent), 2);
    assert!(!second.can_undo());

    // A person who is no longer saved has no name to show.
    records.corrections = vec![labeled("c0", "t0", "gone", None)];
    let gone = &history::batches(&records, &[], &[], "mic")[0];
    assert_eq!(gone.target, SourceLabelBatchTarget::Person { name: None });
    assert!(!gone.can_undo(), "one of its two corrections is missing");
}
