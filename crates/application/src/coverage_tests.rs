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
