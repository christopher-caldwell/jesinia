use super::*;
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
