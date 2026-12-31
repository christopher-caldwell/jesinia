use super::*;
use std::sync::Arc;
fn run(id: &str, configuration: Value) -> ProcessingRun {
    ProcessingRun {
        id: id.into(),
        recording_id: "r".into(),
        kind: "diarization".into(),
        model: "m".into(),
        model_revision: "1".into(),
        status: "completed".into(),
        started_at: "t".into(),
        completed_at: None,
        configuration,
        result: Value::Null,
        error: None,
    }
}
#[test]
fn bounded_runs_and_their_edits_do_not_cover_the_full_source() {
    let runs = [
        run("legacy", json!({"track":{"id":"t"}})),
        run("full", json!({"request":{"start_ms":0,"duration_ms":null}})),
        run(
            "late",
            json!({"request":{"start_ms":5000,"duration_ms":null}}),
        ),
        run(
            "window",
            json!({"request":{"start_ms":0,"duration_ms":1000}}),
        ),
        run("full-edit", json!({"human_edit_source_run":"full"})),
        run("window-edit", json!({"human_edit_source_run":"window"})),
        run(
            "window-undo",
            json!({"human_edit_source_run":"window-edit"}),
        ),
        run("orphan-edit", json!({"human_edit_source_run":"missing"})),
        run("loop", json!({"human_edit_source_run":"loop"})),
    ];
    let full = runs
        .iter()
        .filter(|r| covers_full_source(r, &runs))
        .map(|r| r.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(full, ["legacy", "full", "full-edit"]);
}
#[test]
fn silence_is_only_claimed_for_fully_analyzed_sources() {
    use jesinia_domain::reconciliation::SpeakerEvidence;
    let segment = |id: &str, track: &str, start: i64| {
        json!({"id":id,"recording_id":"r","run_id":"asr","track_id":track,"ordinal":0,
            "start_ms":start,"end_ms":start + 1000,"text":"words","speaker_claim":null,"evidence":{}})
    };
    let diarization = |id: &str, track: &str, duration: Value| {
        let mut r = run(
            id,
            json!({"track":{"id":track},"request":{"start_ms":0,"duration_ms":duration}}),
        );
        r.result = json!({"intervals":[{"start_ms":0,"end_ms":1000,
            "speaker":format!("{track}:SPEAKER_00"),"track_id":track}]});
        r
    };
    let mut detail: RecordingDetail = serde_json::from_value(json!({
        "recording":{"id":"r","source_key":"k","source_kind":"meeting","source_title":"t",
            "title_override":null,"generated_title":null,"created_at":"","duration_ms":null,"metadata":{}},
        "tracks":[],"runs":[],"corrections":[],"attributions":[],"word_attributions":[],
        "unmapped_corrected_segments":[],
        "segments":[segment("full-voice","full",0),segment("full-silent","full",5000),
            segment("window-voice","window",0),segment("window-outside","window",5000),
            segment("none","none",0)]
    }))
    .unwrap();
    detail.runs = vec![
        diarization("a", "full", Value::Null),
        diarization("b", "window", json!(1000)),
    ];
    attribute_speakers(&mut detail);
    let evidence = detail
        .attributions
        .iter()
        .map(|a| a.speaker_evidence)
        .collect::<Vec<_>>();
    use SpeakerEvidence::*;
    assert_eq!(
        evidence,
        [OneVoice, NoSpeech, OneVoice, NotAnalyzed, NotAnalyzed]
    );
}
#[test]
fn one_run_selection_skips_stale_runs_and_marks_bounded_ones() {
    let diarization = |id: &str, track: &str, duration: Value, transcript: Option<&str>| {
        let mut r = run(
            id,
            json!({"track":{"id":track},"request":{"start_ms":0,"duration_ms":duration},
                "attribution_transcription_run_id":transcript}),
        );
        r.result = json!({"intervals":[]});
        r
    };
    let mut detail: RecordingDetail = serde_json::from_value(json!({
        "recording":{"id":"r","source_key":"k","source_kind":"meeting","source_title":"t",
            "title_override":null,"generated_title":null,"created_at":"","duration_ms":null,"metadata":{}},
        "tracks":[],"runs":[],"corrections":[],"attributions":[],"word_attributions":[],
        "unmapped_corrected_segments":[],
        "segments":[{"id":"s","recording_id":"r","run_id":"asr","track_id":"a","ordinal":0,
            "start_ms":0,"end_ms":1000,"text":"words","speaker_claim":null,"evidence":{}}]
    }))
    .unwrap();
    detail.runs = vec![
        diarization("full", "a", Value::Null, Some("asr")),
        diarization("bounded", "a", json!(1000), Some("asr")),
        diarization("stale", "a", Value::Null, Some("replaced")),
        diarization("only-bounded", "b", json!(1000), None),
    ];
    let chosen = |only: Option<&[String]>| {
        current_speaker_runs(&detail, only)
            .into_values()
            .map(|selected| (selected.run.id.clone(), selected.full))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        chosen(None),
        [("full".into(), true), ("only-bounded".into(), false)]
    );
    // An analysis may preview its own unpublished transcript, but naming a run
    // never turns bounded analysis into full analysis.
    assert_eq!(chosen(Some(&["stale".into()])), [("stale".into(), true)]);
    assert_eq!(
        chosen(Some(&["bounded".into()])),
        [("bounded".into(), false)]
    );
}

struct DetailStore(RecordingDetail);
#[async_trait::async_trait]
impl LibraryQueries for DetailStore {
    async fn list(&self, _: Option<&str>) -> Result<Vec<Recording>, PersistenceError> {
        Ok(vec![])
    }
    async fn detail(&self, id: &str) -> Result<Option<RecordingDetail>, PersistenceError> {
        Ok((self.0.recording.id == id).then(|| self.0.clone()))
    }
}

#[derive(Default)]
struct PlaybackSpy(std::sync::Mutex<Vec<(String, i64, i64)>>);
#[async_trait::async_trait]
impl AudioPlayback for PlaybackSpy {
    async fn play(
        &self,
        track: &AudioTrack,
        start_ms: i64,
        duration_ms: i64,
    ) -> Result<(), CapabilityError> {
        self.0
            .lock()
            .unwrap()
            .push((track.id.clone(), start_ms, duration_ms));
        Ok(())
    }
    async fn play_from(&self, _: &AudioTrack, _: i64) -> Result<(), CapabilityError> {
        unreachable!("segment playback uses one exact interval")
    }
}

fn playback_detail(tracks: Value, segments: Value) -> RecordingDetail {
    serde_json::from_value(json!({
        "recording": {
            "id": "r", "source_key": "fixture", "source_kind": "meeting",
            "source_title": "Fixture", "title_override": null, "generated_title": null,
            "created_at": "2026-01-01", "duration_ms": 120000, "metadata": {}
        },
        "tracks": tracks, "segments": segments, "runs": [], "corrections": [],
        "attributions": [], "word_attributions": [], "unmapped_corrected_segments": []
    }))
    .unwrap()
}

fn playback_track(
    id: &str,
    kind: &str,
    offset: Option<i64>,
    available: bool,
    path: &str,
    provenance: Value,
) -> Value {
    json!({
        "id": id, "recording_id": "r", "kind": kind, "path": path,
        "start_offset_ms": offset, "sample_rate": 16000, "duration_ms": 10000,
        "available": available, "size_bytes": null, "modified_unix_ms": null,
        "provenance": provenance
    })
}

fn playback_segment(
    id: &str,
    track: Option<&str>,
    start_ms: Value,
    end_ms: Value,
    evidence: Value,
) -> Value {
    json!({
        "id": id, "recording_id": "r", "run_id": "asr", "track_id": track,
        "ordinal": 0, "start_ms": start_ms, "end_ms": end_ms, "text": id,
        "speaker_claim": null, "evidence": evidence
    })
}

#[tokio::test]
async fn segment_playback_uses_exact_source_bounds_and_offset_without_training_limits() {
    let detail = playback_detail(
        json!([
            {
                "id": "mic", "recording_id": "r", "kind": "microphone",
                "path": "mic.synthetic", "start_offset_ms": 1500, "sample_rate": 16000,
                "duration_ms": 120000, "available": true, "size_bytes": null,
                "modified_unix_ms": null, "provenance": {}
            }
        ]),
        json!([
            playback_segment("offset", Some("mic"), json!(4000), json!(5500), json!({})),
            playback_segment(
                "local-only",
                Some("mic"),
                json!(9000),
                json!(12000),
                json!({
                    "timing_space": "track_local_only",
                    "local_start_ms": 8000,
                    "local_end_ms": 11000
                })
            ),
            playback_segment("long", Some("mic"), json!(10000), json!(50000), json!({})),
            playback_segment("short", Some("mic"), json!(50000), json!(50250), json!({}))
        ]),
    );
    let spy = Arc::new(PlaybackSpy::default());
    let service = PlaybackService::new(Arc::new(DetailStore(detail)), spy.clone());

    let offset = service
        .play_segment(PlaySegmentInput {
            recording_id: "r".into(),
            segment_id: "offset".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        (
            offset.track_id.as_str(),
            offset.local_start_ms,
            offset.played_duration_ms,
            offset.truncated_to_30_seconds
        ),
        ("mic", 2500, 1500, false)
    );

    let local = service
        .play_segment(PlaySegmentInput {
            recording_id: "r".into(),
            segment_id: "local-only".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        (local.local_start_ms, local.played_duration_ms),
        (8000, 3000)
    );

    // Neither the 3-second teaching minimum nor the 30-second clip bound cuts
    // a review segment: the whole exact interval reaches playback.
    let long = service
        .play_segment(PlaySegmentInput {
            recording_id: "r".into(),
            segment_id: "long".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        (
            long.local_start_ms,
            long.played_duration_ms,
            long.truncated_to_30_seconds
        ),
        (8500, 40000, false)
    );
    let short = service
        .play_segment(PlaySegmentInput {
            recording_id: "r".into(),
            segment_id: "short".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        (short.local_start_ms, short.played_duration_ms),
        (48500, 250)
    );

    assert_eq!(
        *spy.0.lock().unwrap(),
        vec![
            ("mic".into(), 2500, 1500),
            ("mic".into(), 8000, 3000),
            ("mic".into(), 8500, 40000),
            ("mic".into(), 48500, 250),
        ]
    );

    // An inconsistent local/meeting pair is refused before playback.
    let mismatched = playback_detail(
        json!([{
            "id": "mic", "recording_id": "r", "kind": "microphone",
            "path": "mic.synthetic", "start_offset_ms": 1500, "sample_rate": 16000,
            "duration_ms": 120000, "available": true, "size_bytes": null,
            "modified_unix_ms": null, "provenance": {}
        }]),
        json!([playback_segment(
            "mismatch",
            Some("mic"),
            json!(4000),
            json!(5500),
            json!({"local_start_ms": 2000, "local_end_ms": 3500})
        )]),
    );
    let spy = Arc::new(PlaybackSpy::default());
    let service = PlaybackService::new(Arc::new(DetailStore(mismatched)), spy.clone());
    assert!(matches!(
        service
            .play_segment(PlaySegmentInput {
                recording_id: "r".into(),
                segment_id: "mismatch".into(),
            })
            .await,
        Err(PlaySegmentError::Unlinked(_))
    ));
    assert!(spy.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn segment_playback_explains_absent_audio_and_unresolved_timing_before_output() {
    let detail = playback_detail(
        json!([
            playback_track(
                "mic",
                "microphone",
                Some(1000),
                true,
                "mic.synthetic",
                json!({})
            ),
            playback_track(
                "missing",
                "microphone",
                Some(1000),
                false,
                "missing.synthetic",
                json!({})
            ),
            playback_track(
                "gone",
                "microphone",
                Some(1000),
                false,
                "",
                json!({"intentional_removal_plan_id": "plan"})
            ),
            playback_track(
                "unaligned",
                "microphone",
                None,
                true,
                "unaligned.synthetic",
                json!({})
            ),
            playback_track(
                "playback",
                "playback",
                Some(1000),
                true,
                "mix.synthetic",
                json!({})
            )
        ]),
        json!([
            playback_segment(
                "missing",
                Some("missing"),
                json!(1000),
                json!(2000),
                json!({})
            ),
            playback_segment("gone", Some("gone"), json!(1000), json!(2000), json!({})),
            playback_segment("unlinked", None, json!(1000), json!(2000), json!({})),
            playback_segment("untimed", Some("mic"), Value::Null, Value::Null, json!({})),
            playback_segment(
                "unaligned",
                Some("unaligned"),
                json!(1000),
                json!(2000),
                json!({})
            ),
            playback_segment(
                "mismatch",
                Some("mic"),
                json!(3000),
                json!(4000),
                json!({"local_start_ms": 1000, "local_end_ms": 2000})
            ),
            playback_segment("beyond", Some("mic"), json!(12000), json!(13000), json!({})),
            playback_segment(
                "playback",
                Some("playback"),
                json!(1000),
                json!(2000),
                json!({})
            )
        ]),
    );
    let spy = Arc::new(PlaybackSpy::default());
    let service = Arc::new(PlaybackService::new(
        Arc::new(DetailStore(detail)),
        spy.clone(),
    ));
    let play = |segment: &str| {
        let service = service.clone();
        let segment = segment.to_owned();
        async move {
            service
                .play_segment(PlaySegmentInput {
                    recording_id: "r".into(),
                    segment_id: segment,
                })
                .await
        }
    };
    let unavailable = |result: Result<PlayedSegment, PlaySegmentError>, text: &str| {
        assert!(
            matches!(
                &result,
                Err(PlaySegmentError::Playback(PlayAudioError::Unavailable(reason)))
                    if reason.contains(text)
            ),
            "{result:?}"
        );
    };
    unavailable(play("missing").await, "unavailable");
    unavailable(play("gone").await, "intentionally removed");
    for segment in [
        "unlinked",
        "untimed",
        "unaligned",
        "mismatch",
        "beyond",
        "playback",
    ] {
        assert!(
            matches!(play(segment).await, Err(PlaySegmentError::Unlinked(_))),
            "{segment}"
        );
    }
    assert!(matches!(
        service
            .play_segment(PlaySegmentInput {
                recording_id: "other".into(),
                segment_id: "untimed".into(),
            })
            .await,
        Err(PlaySegmentError::NotFound(_))
    ));
    assert!(spy.0.lock().unwrap().is_empty());
}

#[test]
fn segment_bounds_stop_at_the_source_end_only_for_rounding_overrun() {
    let detail = playback_detail(
        json!([playback_track(
            "mic",
            "microphone",
            Some(1000),
            true,
            "mic.synthetic",
            json!({})
        )]),
        json!([
            playback_segment(
                "rounded",
                Some("mic"),
                json!(10000),
                json!(11100),
                json!({})
            ),
            playback_segment("beyond", Some("mic"), json!(10000), json!(11101), json!({})),
            playback_segment("after", Some("mic"), json!(11000), json!(11050), json!({}))
        ]),
    );
    let bounds = |index: usize| segment_source_bounds(&detail.segments[index], &detail.tracks[0]);
    assert_eq!(bounds(0), Ok((9000, 10000)));
    assert!(bounds(1).is_err());
    assert!(bounds(2).is_err());
}
