use serde_json::{Value, json};
use std::{path::Path, process::Command};
fn run(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_jesinia"))
        .arg("--data-root")
        .arg(root)
        .args(args)
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
        panic!(
            "invalid stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(data["schema_version"], 1);
    (output.status.code().unwrap(), data)
}

#[test]
fn capture_record_keeps_synchronous_json_and_retains_audio_if_finalization_fails() {
    use jesinia_infrastructure::models::WHISPER_REV;
    use std::{os::unix::fs::PermissionsExt, time::UNIX_EPOCH};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let bridge = tmp.path().join("fixture-bridge");
    let helper = include_str!("../../../scripts/fixtures/meeting-capture.sh");
    std::fs::write(&bridge, helper).unwrap();
    std::fs::set_permissions(&bridge, std::fs::Permissions::from_mode(0o700)).unwrap();
    let capture = |additional: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_jesinia"))
            .arg("--data-root")
            .arg(&root)
            .args(["capture", "record", "--system", "--seconds", "1"])
            .args(additional)
            .env("JESINIA_NATIVE_BRIDGE", &bridge)
            .env("JESINIA_FIXTURE_TIMED_CAPTURE", "1")
            .output()
            .unwrap();
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["schema_version"], 1);
        (output.status.code().unwrap(), result)
    };

    let (code, audio_only) = capture(&[]);
    assert_eq!(code, 0, "{audio_only}");
    let id = audio_only["data"]["recording_id"].as_str().unwrap();
    assert!(audio_only["data"]["finalization"].is_null());
    assert_eq!(
        run(&root, &["meetings", "pending-transcriptions"]).1["data"],
        json!([])
    );
    let detail = run(&root, &["meetings", "show", id]).1;
    assert_eq!(detail["data"]["recording"]["id"], id);
    assert_eq!(
        detail["data"]["recording"]["metadata"]["capture"]["stop_reason"],
        "time_limit"
    );
    let audio = detail["data"]["tracks"][0]["path"].as_str().unwrap();
    assert_eq!(std::fs::metadata(audio).unwrap().len(), 256044);
    assert_eq!(detail["data"]["runs"], json!([]));
    let directory = Path::new(audio).parent().unwrap();
    let manifest = directory.join("manifest.json");
    let original = std::fs::read(&manifest).unwrap();
    let (code, result) = run(&root, &["capture", "recoverable"]);
    assert_eq!(code, 0, "{result}");
    assert_eq!(result["data"]["sessions"], json!([]));
    let (code, result) = run(&root, &["capture", "recover", directory.to_str().unwrap()]);
    assert_eq!(code, 0, "{result}");
    assert_eq!(result["data"]["outcome"], "already_imported");
    assert_eq!(result["data"]["recording_id"], id);
    assert_eq!(std::fs::read(manifest).unwrap(), original);

    assert_eq!(
        run(&root, &["capture", "settings", "--sources", "system"]).0,
        0
    );
    let saved = Command::new(env!("CARGO_BIN_EXE_jesinia"))
        .arg("--data-root")
        .arg(&root)
        .args(["capture", "record", "--saved", "--seconds", "7"])
        .env("JESINIA_NATIVE_BRIDGE", &bridge)
        .env("JESINIA_FIXTURE_TIMED_CAPTURE", "1")
        .output()
        .unwrap();
    assert!(saved.status.success());
    let response: Value = serde_json::from_slice(&saved.stdout).unwrap();
    let saved_id = response["data"]["recording_id"].as_str().unwrap();
    let saved_detail = run(&root, &["meetings", "show", saved_id]).1;
    assert_eq!(
        saved_detail["data"]["recording"]["metadata"]["capture"]["stop_reason"],
        "time_limit"
    );
    let audio = saved_detail["data"]["tracks"][0]["path"].as_str().unwrap();
    let session = Path::new(audio).with_file_name("session.json");
    let options: Value = serde_json::from_slice(&std::fs::read(session).unwrap()).unwrap();
    assert_eq!(
        options["duration"],
        json!({"mode":"timed","maximum_seconds":7})
    );
    assert_eq!(options["maximum_seconds"], 7);

    // Simulate readiness at preflight and loss of the receipt after Stop.
    // The placeholder can never reach the engine.
    let model = "whisper-base.en";
    let filename = "ggml-base.en.bin";
    let directory = root.join("models").join(model);
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join(filename);
    std::fs::write(&path, b"fixture").unwrap();
    let modified = std::fs::metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .to_string();
    let catalog: Value = serde_json::from_str(include_str!(
        "../../infrastructure/src/model-checksums.json"
    ))
    .unwrap();
    for (name, value) in [
        (
            "installed.json",
            json!({"id":model,"revision":WHISPER_REV,"files":catalog[model]["sha256"],"bytes":7,"installed_at":"fixture","upstream":null}),
        ),
        (
            "verified.json",
            json!({"revision":WHISPER_REV,"files":{(filename):{"bytes":7,"modified_unix_ns":modified}}}),
        ),
    ] {
        std::fs::write(directory.join(name), value.to_string()).unwrap();
    }
    std::fs::write(
        &bridge,
        format!("{helper}\nrm \"$directory/../../models/{model}/verified.json\"\n"),
    )
    .unwrap();
    let (code, incomplete) = capture(&["--transcribe"]);
    assert_eq!(code, 1, "{incomplete}");
    assert_eq!(incomplete["error"]["kind"], "incomplete");
    let retained = &incomplete["retained_result"];
    let retained_id = retained["recording_id"].as_str().unwrap();
    assert_ne!(id, retained_id);
    assert_eq!(retained["finalization"]["model_revision"], WHISPER_REV);
    assert_eq!(retained["finalization"]["status"], "failed");
    let pending = run(&root, &["meetings", "pending-transcriptions"]).1;
    assert_eq!(pending["data"], json!([retained["finalization"]]));
    let detail = run(&root, &["meetings", "show", retained_id]).1;
    assert_eq!(detail["data"]["runs"], json!([]));
    let audio = detail["data"]["tracks"][0]["path"].as_str().unwrap();
    assert_eq!(std::fs::metadata(audio).unwrap().len(), 256044);
}

#[test]
fn health_and_import_plan_do_not_initialize_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("absent");
    let (code, result) = run(&root, &["doctor"]);
    assert_eq!(code, 0);
    assert_eq!(result["data"]["database"]["initialized"], false);
    assert!(!root.exists());
    let source = tmp.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("manifest.json"),
        json!({"meeting":{"id":"fixture","title":"Source title","createdAt":"2026-01-01"}})
            .to_string(),
    )
    .unwrap();
    let original = std::fs::read(source.join("manifest.json")).unwrap();
    let (code, result) = run(
        &root,
        &["meetings", "import", source.to_str().unwrap(), "--dry-run"],
    );
    assert_eq!(code, 0);
    assert_eq!(result["data"]["recordings"].as_array().unwrap().len(), 1);
    assert!(!root.exists());
    assert_eq!(
        original,
        std::fs::read(source.join("manifest.json")).unwrap()
    );
}
#[test]
fn json_errors_idempotency_and_durable_title_override() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let (code, error) = run(&root, &["meetings", "show", "missing"]);
    assert_eq!(code, 3);
    assert_eq!(error["error"]["kind"], "not_found");
    let source = tmp.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("manifest.json"),
        json!({"meeting":{"id":"fixture","title":"Source title","createdAt":"2026-01-01"}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(source.join("transcript.json"),json!({"transcriptSegments":[{"startMs":5000,"endMs":6000,"text":"Later"},{"startMs":1000,"endMs":2000,"text":"Earlier"}]}).to_string()).unwrap();
    let (_, r) = run(&root, &["meetings", "import", source.to_str().unwrap()]);
    assert_eq!(r["data"]["imported"], 1);
    let id = r["data"]["recordings"][0].as_str().unwrap();
    assert_eq!(
        run(&root, &["meetings", "rename", id, "My explicit title"]).0,
        0
    );
    let (_, r) = run(&root, &["meetings", "import", source.to_str().unwrap()]);
    assert_eq!(r["data"]["imported"], 0);
    assert_eq!(r["data"]["existing"], 1);
    let (_, r) = run(&root, &["meetings", "show", id]);
    assert_eq!(
        r["data"]["recording"]["title_override"],
        "My explicit title"
    );
    assert_eq!(r["data"]["segments"][0]["text"], "Earlier");
    let segment = r["data"]["segments"][0]["id"].as_str().unwrap();
    assert_eq!(run(&root, &["speakers", "unknown", segment]).0, 0);
    assert_eq!(
        run(&root, &["speakers", "text", segment, "Corrected earlier"]).0,
        0
    );
    let page = run(&root, &["meetings", "reader", id, "--search", "CORRECTED"]).1;
    assert_eq!(page["data"]["total"], 1);
    let row = &page["data"]["rows"][0];
    assert_eq!(row["segment"]["id"], segment);
    assert_eq!(row["segment"]["text"], "Earlier");
    assert_eq!(row["text"], "Corrected earlier");
    assert_eq!(row["correction"]["speaker"], "Unknown");
    let search = run(&root, &["meetings", "list", "--search", "CORRECTED"]).1;
    assert_eq!(search["data"][0]["id"], id);
    let next = run(
        &root,
        &["meetings", "reader", id, "--offset", "1", "--limit", "1"],
    )
    .1;
    assert_eq!(next["data"]["total"], 2);
    assert_eq!(next["data"]["rows"][0]["text"], "Later");
    assert_eq!(run(&root, &["meetings", "reader", id, "--limit", "0"]).0, 2);
    // Open the same library independently, as the desktop reader does.
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        use std::sync::Arc;
        let pool = jesinia_database::open_existing(&root.join("jesinia.db"))
            .await
            .unwrap();
        let store = Arc::new(jesinia_database::SqliteStore::new(pool.clone()));
        let library = jesinia_application::LibraryService::new(
            store.clone(),
            store,
            Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
        );
        let document = jesinia_presentation::Document::new(library.show(id).await.unwrap());
        let index = document.matching("corrected")[0];
        assert_eq!(document.text(index), row["text"]);
        assert_eq!(document.segments[index].id, segment);
        library
            .rename(jesinia_application::RenameRecordingInput {
                id: id.into(),
                title: "Changed in second client".into(),
            })
            .await
            .unwrap();
        pool.close().await;
    });
    assert_eq!(
        run(&root, &["meetings", "recent"]).1["data"][0]["title_override"],
        "Changed in second client"
    );
    let (code, text) = run(&root, &["meetings", "export", id, "--format", "text"]);
    assert_eq!(code, 0);
    assert_eq!(text["data"]["text"], "Corrected earlier\n\nLater");
    let (code, profile) = run(&root, &["speakers", "create", "Fixture speaker"]);
    assert_eq!(code, 0);
    let profile = profile["data"]["id"].as_str().unwrap();
    let later = next["data"]["rows"][0]["segment"]["id"].as_str().unwrap();
    assert_eq!(run(&root, &["speakers", "assign", later, profile]).0, 0);
    let (code, exported) = run(&root, &["meetings", "export", id, "--format", "jsonl"]);
    assert_eq!(code, 0);
    let turns: Vec<Value> = exported["data"]["jsonl"]
        .as_str()
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["start"], "00:01.000");
    assert_eq!(turns[0]["speaker"], "Unknown");
    assert_eq!(turns[0]["text"], "Corrected earlier");
    assert_eq!(turns[1]["speaker"], "Fixture speaker");
    assert_eq!(turns[1]["text"], "Later");
    assert_eq!(run(&root, &["speakers", "undo", segment]).0, 0);
    let search = run(&root, &["meetings", "list", "--search", "CORRECTED"]).1;
    assert_eq!(search["data"], json!([]));
    let restored = run(&root, &["meetings", "reader", id, "--search", "EARLIER"]).1;
    assert_eq!(restored["data"]["rows"][0]["segment"]["id"], segment);
    assert_eq!(
        restored["data"]["rows"][0]["correction"]["speaker"],
        "Unknown"
    );
    assert_eq!(
        run(&root, &["meetings", "export", id, "--format", "text"]).1["data"]["text"],
        "Earlier\n\nLater"
    );
    assert_eq!(
        run(
            &root,
            &["speakers", "text", later, "Keep <stage> & \"check\"\nNext"]
        )
        .0,
        0
    );
    let (code, exported) = run(&root, &["meetings", "export", id, "--format", "xml"]);
    assert_eq!(code, 0);
    let xml = exported["data"]["xml"].as_str().unwrap();
    assert!(xml.starts_with("<transcript>\n<turn start=\"00:01.000\""));
    assert!(xml.contains("speaker=\"Unknown\">Earlier</turn>"));
    assert!(
        xml.contains("speaker=\"Fixture speaker\">Keep &lt;stage&gt; &amp; \"check\"\nNext</turn>")
    );
    assert!(xml.ends_with("</transcript>\n"));
    let (code, error) = run(&root, &["does-not-exist"]);
    assert_eq!(code, 2);
    assert_eq!(error["error"]["kind"], "invalid_arguments");
}

#[test]
fn unverified_personal_labels_cannot_be_scored_as_ground_truth() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("app");
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let suite = temp.path().join("suite.json");
    std::fs::write(&suite,json!({"id":"fixture","dataset":"unverified fixture","split":"diagnostic","labels":"unverified_personal","entries":[{"id":"r","audio":"/not/read","reference":"/not/read"}],"models":["whisper-base.en"],"collar_ms":0,"score_overlap":true}).to_string()).unwrap();
    let (code, error) = run(&root, &["benchmark", "run", suite.to_str().unwrap()]);
    assert_eq!(code, 2);
    assert_eq!(error["error"]["kind"], "invalid_input");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unverified")
    );
}

#[test]
fn audio_settings_inspection_preserves_explicit_device_selection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("app");
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    assert_eq!(
        run(
            &root,
            &[
                "dictation",
                "audio-settings",
                "--microphone-uid",
                "fixture-input",
                "--system",
                "true"
            ]
        )
        .0,
        0
    );
    let (_, read) = run(&root, &["dictation", "audio-settings"]);
    assert_eq!(read["data"]["microphone_uid"], "fixture-input");
    assert_eq!(read["data"]["system_audio"], true);
    let (_, updated) = run(&root, &["dictation", "audio-settings", "--system", "false"]);
    assert_eq!(updated["data"]["microphone_uid"], "fixture-input");
    assert_eq!(updated["data"]["system_audio"], false);
    let (_, cleared) = run(
        &root,
        &["dictation", "audio-settings", "--clear-microphone"],
    );
    assert!(cleared["data"]["microphone_uid"].is_null());
}

#[test]
fn pending_jobs_are_read_only_and_recovery_does_not_initialize_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("library");
    assert_ne!(run(&root, &["jobs", "pending"]).0, 0);
    assert!(!root.exists());
    run(&root, &["db", "create"]);
    run(&root, &["db", "migrate"]);
    assert_eq!(run(&root, &["jobs", "pending"]).1["data"], json!([]));
    assert!(!root.join("jesinia.db.processing-leases").exists());
    let (code, r) = run(&root, &["jobs", "recover"]);
    assert_eq!(code, 0);
    assert_eq!(r["data"]["interrupted"], json!([]));
    assert_eq!(run(&root, &["jobs", "retry", "missing"]).0, 3);
}

#[test]
fn clipboard_recovery_without_a_journal_does_not_initialize_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("absent");
    let (code, result) = run(&root, &["dictation", "recover-clipboard"]);
    assert_eq!(code, 0);
    assert_eq!(result["data"]["restored"], 0);
    assert!(!root.exists());
}

#[test]
fn speaker_word_scoring_uses_verified_evidence_without_initializing_storage() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("absent");
    let reference = tmp.path().join("reference.json");
    let prediction = tmp.path().join("prediction.json");
    let mut truth = json!({"dataset":"synthetic fixture","labels":"synthetic","audio_sha256":"ab".repeat(32),"streams":[{"speaker":"a","text":"one three"},{"speaker":"b","text":"two four"}]});
    let mut hypothesis = json!({"dataset":"synthetic fixture","labels":"model_prediction","audio_sha256":"ab".repeat(32),"streams":[{"speaker":"x","text":"one two"},{"speaker":"y","text":"three four"}]});
    std::fs::write(&reference, serde_json::to_vec(&truth).unwrap()).unwrap();
    std::fs::write(&prediction, serde_json::to_vec(&hypothesis).unwrap()).unwrap();
    let command = [
        "benchmark",
        "score-speakers",
        reference.to_str().unwrap(),
        prediction.to_str().unwrap(),
    ];
    let (code, result) = run(&root, &command);
    assert_eq!(code, 0);
    assert_eq!(result["data"]["score"]["cpwer"], 0.5);
    assert_eq!(result["data"]["score"]["errors"], 2);
    assert_eq!(
        result["data"]["reference_sha256"].as_str().unwrap().len(),
        64
    );
    assert!(!root.exists());
    hypothesis["audio_sha256"] = json!("cd".repeat(32));
    std::fs::write(&prediction, serde_json::to_vec(&hypothesis).unwrap()).unwrap();
    assert_eq!(run(&root, &command).0, 2);
    hypothesis["audio_sha256"] = truth["audio_sha256"].clone();
    std::fs::write(&prediction, serde_json::to_vec(&hypothesis).unwrap()).unwrap();
    truth["labels"] = json!("unverified_personal");
    std::fs::write(&reference, serde_json::to_vec(&truth).unwrap()).unwrap();
    assert_eq!(run(&root, &command).0, 2);
    assert!(!root.exists());
}

#[test]
fn meeting_finalization_commands_keep_provisioning_and_consent_explicit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    let (code, _) = run(&root, &["meetings", "pending-transcriptions"]);
    assert_eq!(code, 1);
    assert!(!root.exists());
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let (code, settings) = run(&root, &["capture", "settings"]);
    assert_eq!(code, 0);
    assert_eq!(settings["data"]["transcribe_meetings_after_stop"], false);
    assert_eq!(
        run(
            &root,
            &["capture", "settings", "--transcribe-after-stop", "true"]
        )
        .0,
        0
    );
    assert_eq!(
        run(&root, &["capture", "settings"]).1["data"]["transcribe_meetings_after_stop"],
        true
    );
    let (code, pending) = run(&root, &["meetings", "pending-transcriptions"]);
    assert_eq!(code, 0);
    assert_eq!(pending["data"], json!([]));
    assert!(!root.join("jesinia.db.processing-leases").exists());
    let (code, missing) = run(&root, &["meetings", "finalize", "missing"]);
    assert_eq!(code, 3);
    assert_eq!(missing["error"]["kind"], "not_found");
    let (code, invalid) = run(
        &root,
        &[
            "capture",
            "record",
            "--system",
            "--seconds",
            "0",
            "--transcribe",
        ],
    );
    assert_eq!(code, 2);
    assert_eq!(invalid["error"]["kind"], "invalid_input");
    let (code, _) = run(
        &root,
        &[
            "capture",
            "record",
            "--system",
            "--seconds",
            "1",
            "--transcribe",
        ],
    );
    assert_ne!(code, 0);
    assert!(!root.join("captures").exists());
    assert!(!root.join("capture.lock").exists());
}

#[test]
fn job_inspection_and_control_keep_read_only_and_mutating_commands_distinct() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    assert_eq!(run(&root, &["jobs", "show", "missing"]).0, 1);
    assert!(!root.exists());
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let (code, data) = run(&root, &["jobs", "show", "missing"]);
    assert_eq!(code, 3);
    assert_eq!(data["error"]["kind"], "not_found");
    assert_eq!(run(&root, &["jobs", "cancel", "missing"]).0, 3);
    assert!(!root.join("jesinia.db.processing-leases").exists());
}

#[test]
fn storage_inspection_is_read_only_and_policy_saves_require_an_explicit_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("absent");
    for args in [
        &["storage", "usage"][..],
        &["storage", "preview"][..],
        &["storage", "policy"][..],
    ] {
        assert_ne!(run(&root, args).0, 0);
        assert!(!root.exists());
    }
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let (code, p) = run(&root, &["storage", "policy"]);
    assert_eq!(code, 0);
    assert_eq!(p["data"]["revision"], 0);
    assert!(p["data"]["policy"]["completed_scratch_after_days"].is_null());
    let (code, p) = run(
        &root,
        &["storage", "preview", "--completed-scratch-days", "30"],
    );
    assert_eq!(code, 0);
    assert_eq!(p["data"]["hypothetical"], true);
    assert_eq!(p["data"]["automatic_cleanup"], false);
    assert_eq!(p["data"]["execution_available"], false);
    assert!(!root.join("models").exists());
    assert_eq!(
        run(
            &root,
            &[
                "storage",
                "set-policy",
                "--completed-scratch-days",
                "30",
                "--expected-revision",
                "0"
            ]
        )
        .0,
        0
    );
    assert_eq!(
        run(
            &root,
            &[
                "storage",
                "set-policy",
                "--keep-all",
                "--expected-revision",
                "0"
            ]
        )
        .0,
        5
    );
    assert_eq!(
        run(
            &root,
            &[
                "storage",
                "set-policy",
                "--completed-scratch-days",
                "0",
                "--expected-revision",
                "1"
            ]
        )
        .0,
        2
    );
    let p = run(&root, &["storage", "policy"]).1;
    assert_eq!(p["data"]["revision"], 1);
    assert_eq!(p["data"]["policy"]["completed_scratch_after_days"], 30);
    assert_eq!(
        run(
            &root,
            &[
                "storage",
                "set-policy",
                "--keep-all",
                "--expected-revision",
                "1"
            ]
        )
        .0,
        0
    );
    assert_eq!(
        run(&root, &["storage", "preview"]).1["data"]["effective_policy"]["completed_scratch_after_days"],
        Value::Null
    );
}

#[test]
fn cleanup_review_is_explicit_bounded_and_read_only_queries_do_not_initialize() {
    use jesinia_application::{LibraryWrites, processing::RunWrites};
    use jesinia_domain::*;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    for args in [
        ["storage", "cleanup", "list"].as_slice(),
        ["storage", "cleanup", "show", "absent"].as_slice(),
    ] {
        assert_ne!(run(&root, args).0, 0);
        assert!(!root.exists());
    }
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    assert!(
        run(&root, &["storage", "cleanup", "list"]).1["data"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(!root.join("models").exists());
    assert!(!root.join("jesinia.db.storage-access.lock").exists());
    let job = "11111111-1111-4111-8111-111111111111";
    let relative = format!("models/work/{job}/request.json");
    std::fs::create_dir_all(root.join(&relative).parent().unwrap()).unwrap();
    std::fs::write(root.join(&relative), b"CLI scratch fixture").unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = jesinia_database::SqliteStore::new(
            jesinia_database::open_existing(&root.join("jesinia.db"))
                .await
                .unwrap(),
        );
        store
            .import(&ImportBundle {
                recording: Recording {
                    id: "r".into(),
                    source_key: "fixture".into(),
                    source_kind: "meeting".into(),
                    source_title: "Fixture".into(),
                    title_override: Some("User title".into()),
                    generated_title: None,
                    created_at: "2020-01-01".into(),
                    duration_ms: None,
                    metadata: json!({}),
                },
                tracks: vec![],
                segments: vec![],
                original: json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
        let mut job = ProcessingRun {
            id: job.into(),
            recording_id: "r".into(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "v1".into(),
            status: "running".into(),
            started_at: "2020-01-01T00:00:00Z".into(),
            completed_at: None,
            configuration: json!({"ownership_protocol":"file-lock-v1"}),
            result: json!({}),
            error: None,
        };
        store.start(&job).await.unwrap();
        job.status = "completed".into();
        job.completed_at = Some("2020-01-02T00:00:00Z".into());
        store.finish(&job, &[]).await.unwrap();
    });
    assert!(run(&root, &["storage", "cleanup", "review"]).1["data"]["review"].is_null());
    assert_eq!(
        run(&root, &["storage", "cleanup", "review", "--limit", "0"]).0,
        2
    );
    let (code, result) = run(
        &root,
        &[
            "storage",
            "cleanup",
            "review",
            "--completed-scratch-days",
            "30",
        ],
    );
    assert_eq!(code, 0);
    let review = &result["data"]["review"];
    let id = review["id"].as_str().unwrap();
    let digest = review["digest"].as_str().unwrap();
    assert_eq!(review["state"], "reviewed");
    assert!(root.join(&relative).exists());
    assert_eq!(
        run(
            &root,
            &["storage", "cleanup", "apply", id, "--review-digest", digest]
        )
        .0,
        4
    );
    assert_eq!(
        run(
            &root,
            &[
                "storage",
                "cleanup",
                "apply",
                id,
                "--review-digest",
                "wrong",
                "--confirm"
            ]
        )
        .0,
        5
    );
    let (code, staged) = run(
        &root,
        &[
            "storage",
            "cleanup",
            "apply",
            id,
            "--review-digest",
            digest,
            "--confirm",
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(staged["data"]["state"], "staged");
    assert_eq!(staged["data"]["reclaimed_bytes"], 0);
    std::fs::write(root.join(&relative), b"conflicting new file").unwrap();
    let (code, failed) = run(&root, &["storage", "cleanup", "restore", id]);
    assert_eq!(code, 1);
    assert_eq!(failed["error"]["kind"], "storage");
    assert_eq!(failed["retained_result"]["id"], id);
    assert_eq!(failed["retained_result"]["state"], "needs_attention");
    std::fs::rename(root.join(&relative), root.join("unrelated-file")).unwrap();
    assert_eq!(
        run(&root, &["storage", "cleanup", "restore", id]).1["data"]["state"],
        "restored"
    );
    assert_eq!(
        std::fs::read(root.join(&relative)).unwrap(),
        b"CLI scratch fixture"
    );
    assert_eq!(run(&root, &["storage", "policy"]).1["data"]["revision"], 0);
}

#[test]
fn benchmark_import_respects_the_same_exclusive_storage_gate_as_library_import() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    // Valid minimal PCM WAV, generated locally; no model install or inference.
    let audio = tmp.path().join("synthetic.wav");
    let mut wave = Vec::new();
    wave.extend_from_slice(b"RIFF");
    wave.extend_from_slice(&32036u32.to_le_bytes());
    wave.extend_from_slice(b"WAVEfmt ");
    wave.extend_from_slice(&16u32.to_le_bytes());
    wave.extend_from_slice(&1u16.to_le_bytes());
    wave.extend_from_slice(&1u16.to_le_bytes());
    wave.extend_from_slice(&16000u32.to_le_bytes());
    wave.extend_from_slice(&32000u32.to_le_bytes());
    wave.extend_from_slice(&2u16.to_le_bytes());
    wave.extend_from_slice(&16u16.to_le_bytes());
    wave.extend_from_slice(b"data");
    wave.extend_from_slice(&32000u32.to_le_bytes());
    wave.extend_from_slice(&[0; 32000]);
    std::fs::write(&audio, wave).unwrap();
    let suite = tmp.path().join("suite.json");
    std::fs::write(&suite,json!({"id":"gate-regression","dataset":"synthetic","split":"test","labels":"synthetic","entries":[{"id":"silence","audio":audio}],"models":["whisper-base.en"],"collar_ms":0,"score_overlap":true}).to_string()).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let gate = jesinia_infrastructure::cleanup::StorageGate::for_database(&root.join("jesinia.db"))
        .unwrap();
    let guard = runtime.block_on(gate.acquire(true)).unwrap();
    assert_ne!(
        run(&root, &["benchmark", "run", suite.to_str().unwrap()]).0,
        0
    );
    assert!(
        run(&root, &["meetings", "list"]).1["data"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    drop(guard);
}
#[test]
fn analysis_is_explicit_and_all_matching_thresholds_are_required() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("absent");
    let (code, _) = run(&root, &["meetings", "analysis", "missing"]);
    assert_ne!(code, 0);
    assert!(!root.exists());
    let (code, error) = run(
        &root,
        &["meetings", "analyze", "missing", "--minimum-score", "0.9"],
    );
    assert_eq!(code, 2);
    assert_eq!(error["error"]["kind"], "invalid_arguments");
    assert!(!root.exists());
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let (code, preferences) = run(&root, &["capture", "settings"]);
    assert_eq!(code, 0);
    assert_eq!(preferences["data"]["analyze_meetings_after_stop"], false);
    let (code, preferences) = run(
        &root,
        &["capture", "settings", "--analyze-after-stop", "true"],
    );
    assert_eq!(code, 0);
    assert_eq!(preferences["data"]["transcribe_meetings_after_stop"], true);
    assert_eq!(preferences["data"]["analyze_meetings_after_stop"], true);
    let (code, preferences) = run(
        &root,
        &["capture", "settings", "--transcribe-after-stop", "false"],
    );
    assert_eq!(code, 0);
    assert_eq!(preferences["data"]["analyze_meetings_after_stop"], false);
}

#[test]
fn saved_capture_uses_shared_settings_and_requires_explicit_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert_eq!(run(root, &["db", "create"]).0, 0);
    assert_eq!(run(root, &["db", "migrate"]).0, 0);
    for args in [
        &["capture", "record", "--saved"][..],
        &["dictation", "listen", "--saved"],
        &["capture", "record", "--saved", "--system"],
        &["capture", "settings", "--sources", "other"],
    ] {
        assert_eq!(run(root, args).0, 2);
    }
    assert!(!root.join("captures").exists());
    assert_eq!(
        run(
            root,
            &["dictation", "audio-settings", "--microphone-uid", "fixture"]
        )
        .0,
        0
    );
    let (status, settings) = run(
        root,
        &["capture", "settings", "--backup-microphone-uid", "backup"],
    );
    assert_eq!(status, 0);
    assert_eq!(settings["data"]["meeting_backup_microphone_uid"], "backup");
    for (sources, microphone, system) in [
        ("system", None, true),
        ("microphone", Some("fixture"), false),
        ("microphone_and_system", Some("fixture"), true),
    ] {
        assert_eq!(
            run(
                root,
                &[
                    "capture",
                    "settings",
                    "--sources",
                    sources,
                    "--analyze-after-stop",
                    "true"
                ]
            )
            .0,
            0
        );
        let settings = run(root, &["capture", "settings"]).1;
        assert_eq!(settings["data"]["meeting_audio_sources"], sources);
        let preferences = serde_json::from_value(settings["data"].clone()).unwrap();
        let request = jesinia_presentation::saved_meeting(
            &preferences,
            &serde_json::json!({"devices":[{"uid":"fixture"}]}),
            "Test".into(),
            jesinia_application::capture::CaptureDuration::Timed {
                maximum_seconds: 30,
            },
        )
        .unwrap();
        assert_eq!(request.capture.microphone_uid.as_deref(), microphone);
        assert_eq!(request.capture.system_audio, system);
        assert!(request.transcribe_after_stop && request.analyze_speakers);
    }
    let (status, settings) = run(root, &["capture", "settings", "--clear-backup-microphone"]);
    assert_eq!(status, 0);
    assert!(
        settings["data"]
            .get("meeting_backup_microphone_uid")
            .is_none()
    );
}

#[test]
fn shortcut_replacement_and_prompt_drafts_round_trip_without_execution() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert_eq!(run(root, &["db", "create"]).0, 0);
    assert_eq!(run(root, &["db", "migrate"]).0, 0);
    let file = root.join("input.json");
    let path = file.to_str().unwrap();
    let bindings = json!([{"id":"one","key":"f6","modifiers":["cmd"],"enabled":true}]);
    std::fs::write(&file, bindings.to_string()).unwrap();
    assert_eq!(run(root, &["shortcuts", "set", path]).0, 0);
    assert_eq!(run(root, &["shortcuts", "list"]).1["data"], bindings);
    std::fs::write(&file, "[]").unwrap();
    assert_eq!(run(root, &["shortcuts", "set", path]).0, 0);
    assert_eq!(run(root, &["shortcuts", "list"]).1["data"], json!([]));
    let draft = json!({"id":"draft","bundle_id":"test.fixture","application_name":"Fixture",
        "enabled":false,"prompt":"Sample","executable":"/nonexistent/fixture","arguments":[],
        "route":"local","authorized":true,"timeout_seconds":5});
    std::fs::write(&file, draft.to_string()).unwrap();
    assert_eq!(run(root, &["prompts", "put", path]).0, 0);
    assert_eq!(
        run(root, &["prompts", "list"]).1["data"][0]["authorized"],
        false
    );
    assert_eq!(
        run(
            root,
            &["prompts", "test", "test.fixture", "sample", "--dry-run"]
        )
        .0,
        0
    );
    assert_eq!(run(root, &["prompts", "revoke", "draft"]).0, 0);
}

#[test]
fn single_key_holds_and_modified_digits_share_validation_and_persistence() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    assert_eq!(run(root, &["db", "create"]).0, 0);
    assert_eq!(run(root, &["db", "migrate"]).0, 0);
    let path = root.join("shortcuts.json");
    let save = |data: &Value| {
        std::fs::write(&path, data.to_string()).unwrap();
        run(root, &["shortcuts", "set", path.to_str().unwrap()]).0
    };
    let valid = json!([
        {"id":"a","key":"fn","modifiers":[],"enabled":true},
        {"id":"b","key":"right_ctrl","modifiers":[],"enabled":true},
        {"id":"c","key":"1","modifiers":["ctrl"],"enabled":true},
        {"id":"d","key":"d","modifiers":["ctrl"],"enabled":true},
        {"id":"e","key":"right_alt","modifiers":[],"enabled":true},
        {"id":"f","key":"f20","modifiers":[],"enabled":true},
        {"id":"g","key":"left","modifiers":["alt"],"enabled":true}
    ]);
    assert_eq!(save(&valid), 0);
    for (key, mods) in [
        ("d", json!([])),
        ("d", json!(["shift"])),
        ("left", json!([])),
        ("right_cmd", json!(["ctrl"])),
        ("escape", json!([])),
        ("Escape", json!(["ctrl"])),
        ("esc", json!([])),
        ("1", json!([])),
        ("fn", json!(["ctrl"])),
        ("right_ctrl", json!(["alt"])),
    ] {
        assert_eq!(
            save(&json!([{"id":"bad","key":key,"modifiers":mods,"enabled":true}])),
            2
        );
    }
    let saved = run(root, &["shortcuts", "list"]).1;
    assert_eq!(
        saved["data"].as_array().unwrap().len(),
        valid.as_array().unwrap().len()
    );
    for item in valid.as_array().unwrap() {
        assert!(saved["data"].as_array().unwrap().contains(item));
    }
}

#[test]
fn dictation_preload_defaults_on_and_preserves_existing_model_choices() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let models = root.join("models");
    std::fs::create_dir(&models).unwrap();
    std::fs::write(
        models.join("selection.json"),
        r#"{"asr":"whisper-small.en","diarization":"nemotron3-offline"}"#,
    )
    .unwrap();
    let read = || run(root, &["models", "selected"]).1["data"].clone();
    assert_eq!(read()["dictation_preload"], true);
    for (mode, expected) in [("off", false), ("on", true)] {
        assert_eq!(run(root, &["models", "dictation-preload", mode]).0, 0);
        let selection = read();
        assert_eq!(selection["dictation_preload"], expected);
        assert_eq!(selection["asr"], "whisper-small.en");
        assert_eq!(selection["diarization"], "nemotron3-offline");
        assert!(!models.join("whisper-small.en").exists());
    }
}

#[cfg(unix)]
#[test]
fn meeting_assistance_uses_the_installed_cli_and_shared_settings_and_history() {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("app");
    let home = tmp.path().join("home");
    let bin = home.join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let executable = bin.join("codex");
    std::fs::write(&executable, r#"#!/bin/sh
case "$*" in
    *--help*) printf '%s\n' '--ignore-user-config --ignore-rules --ephemeral --skip-git-repo-check --sandbox --json --strict-config --output-schema --model'; exit 0;;
esac
[ -z "${CODEX_THREAD_ID:-}" ] || exit 41
case "$*" in *--model*) exit 42;; esac
data="$(cat)"
case "$data" in
   *"example"*) reply='{\"status\":\"ready\"}';;
   *transcript*Unknown\ speaker*Corrected\ transcript*) reply='{\"summary\":\"A test summary\",\"decisions\":[],\"action_items\":[],\"notes\":[]}';;
   *) exit 43;;
esac
printf '%s\n' '{"type":"thread.started"}' '{"type":"turn.started"}' "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"$reply\"}}" '{"type":"turn.completed"}'
"#).unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let source = tmp.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("manifest.json"),
        r#"{"meeting":{"id":"fixture","title":"Release Planning","createdAt":"2026-01-01"}}"#,
    )
    .unwrap();
    std::fs::write(source.join("transcript.json"), r#"{"transcriptSegments":[{"startMs":0,"endMs":1000,"text":"Corrected transcript from the synthetic meeting."}]}"#).unwrap();
    let (_, imported) = run(&root, &["meetings", "import", source.to_str().unwrap()]);
    let id = imported["data"]["recordings"][0].as_str().unwrap();
    let invoke = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_jesinia"))
            .arg("--data-root")
            .arg(&root)
            .args(args)
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("CODEX_THREAD_ID", "synthetic-parent-session")
            .output()
            .unwrap();
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.success(), result)
    };
    let (ok, error) = invoke(&["meetings", "notes", "generate", id]);
    assert!(!ok);
    assert_eq!(error["error"]["kind"], "assistance_disabled");
    assert!(invoke(&["meetings", "assistance", "test", "--provider", "codex"]).0);
    assert!(
        !invoke(&[
            "meetings",
            "assistance",
            "configure",
            "--provider",
            "codex",
            "--expected-revision",
            "0"
        ])
        .0
    );
    let (ok, configured) = invoke(&[
        "meetings",
        "assistance",
        "configure",
        "--provider",
        "codex",
        "--expected-revision",
        "0",
        "--allow-transcript-sharing",
    ]);
    assert!(ok, "{configured}");
    assert_eq!(configured["data"]["revision"], 1);
    let (ok, notes) = invoke(&["meetings", "notes", "generate", id]);
    assert!(ok, "{notes}");
    assert_eq!(notes["data"]["notes"]["summary"], "A test summary");
    assert_eq!(
        invoke(&["meetings", "notes", "history", id]).1["data"]["revisions"][0]["stale"],
        false
    );
    assert!(
        invoke(&["meetings", "notes", "export", id]).1["data"]["text"]
            .as_str()
            .unwrap()
            .contains("A test summary")
    );
    assert_eq!(
        invoke(&["meetings", "generate-title", id]).1["data"]["outcome"],
        "preserved_title"
    );
    assert!(
        invoke(&[
            "meetings",
            "assistance",
            "disable",
            "--expected-revision",
            "1"
        ])
        .0
    );
    assert!(!invoke(&["meetings", "notes", "generate", id]).0);
    assert!(invoke(&["meetings", "notes", "export", id]).0);
}

#[test]
fn parakeet_is_downloadable_but_not_implicitly_installed_or_selected() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let id = "parakeet-tdt-0.6b-v3";
    let (status, listed) = run(root, &["models", "list"]);
    assert_eq!(status, 0);
    let model = listed["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == id)
        .unwrap();
    assert_eq!(model["category"], "asr");
    assert_eq!(model["bytes"], 660_024_212);
    assert_eq!(model["installed"], false);
    assert_eq!(model["verified"], false);
    assert_eq!(model["detail"]["required_files"], 3);
    assert_ne!(run(root, &["models", "select", id]).0, 0);
    assert_eq!(
        run(root, &["models", "selected"]).1["data"]["asr"],
        "whisper-base.en"
    );
    assert!(!root.join("models").join(id).exists());
}

#[test]
fn meeting_model_and_residency_preferences_work_without_weights() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let selected = || run(root, &["models", "selected"]).1["data"].clone();
    assert_eq!(selected()["meeting_asr"], Value::Null);
    assert_eq!(selected()["effective_meeting_asr"], "whisper-base.en");
    for mode in ["ten-minutes", "save-memory", "always"] {
        assert_eq!(run(root, &["models", "dictation-residency", mode]).0, 0);
        assert_eq!(selected()["dictation_residency"], mode);
        assert_eq!(selected()["dictation_preload"], mode == "always");
    }
    // An unavailable model is refused and nothing changes.
    for model in ["whisper-small.en", "nemotron3-offline", "unknown"] {
        assert_ne!(run(root, &["models", "meeting-asr", model]).0, 0);
        assert_eq!(selected()["meeting_asr"], Value::Null);
    }
    // A saved but unavailable choice is reported, then cleared without weights.
    std::fs::write(
        root.join("models/selection.json"),
        r#"{"asr":"whisper-base.en","meeting_asr":"whisper-small.en","diarization":"nemotron3-offline"}"#,
    )
    .unwrap();
    assert_eq!(selected()["effective_meeting_asr"], "whisper-small.en");
    let listed = run(root, &["models", "list"]).1["data"].clone();
    let small = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "whisper-small.en")
        .unwrap();
    assert_eq!(small["detail"]["selected_for_meetings"], true);
    assert_eq!(small["detail"]["selected"], false);
    assert_eq!(run(root, &["models", "meeting-asr", "follow"]).0, 0);
    assert_eq!(selected()["meeting_asr"], Value::Null);
    assert_eq!(selected()["diarization"], "nemotron3-offline");
}

mod interrupted_capture_fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/fixtures/interrupted_capture.rs"
    ));
}

#[test]
fn capture_session_commands_report_busy_and_idempotent_recovery() {
    use jesinia_application::capture::CaptureRecoveryFiles;
    use jesinia_infrastructure::native::NativeBridge;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    assert_eq!(run(root, &["db", "create"]).0, 0);
    assert_eq!(run(root, &["db", "migrate"]).0, 0);
    let action = |args: &[&str]| {
        let mut command = vec!["capture"];
        command.extend_from_slice(args);
        run(root, &command)
    };
    let check = |args: &[&str]| {
        let (code, response) = action(args);
        assert_eq!(code, 0, "{args:?}: {response}");
        response["data"].clone()
    };
    let error = |args: &[&str], kind: &str, exit: i32| {
        let (code, response) = action(args);
        assert_eq!(code, exit, "{args:?}: {response}");
        assert_eq!(response["error"]["kind"], kind);
    };

    assert_eq!(
        check(&["recoverable"]),
        json!({"capture_busy":false,"sessions":[]})
    );
    assert!(!root.join("capture.lock").exists());
    let (id, directory) = interrupted_capture_fixture::seed(root);
    let session = id.as_str();
    let original = std::fs::read(directory.join("system-raw.caf")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let bridge = NativeBridge::new(root.join("unused-helper"), root.into());
    let lease = runtime
        .block_on(bridge.exclusive_access())
        .unwrap()
        .unwrap();
    assert_eq!(
        check(&["recoverable"]),
        json!({"capture_busy":true,"sessions":[]})
    );
    assert_eq!(
        check(&["recoverable", "--dismissed"]),
        json!({"capture_busy":true,"sessions":[]})
    );
    error(&["inspect", session], "capture_active", 1);
    error(&["recover", "--session-id", session], "capture_active", 1);
    error(&["dismiss", session], "capture_active", 1);
    drop(lease);

    let list = check(&["recoverable"]);
    assert_eq!(list["sessions"][0]["session_id"], session);
    let detail = check(&["inspect", session]);
    assert_eq!(detail["dismissed"], false);
    assert_eq!(detail["session"]["coverage"], "partial");
    assert_eq!(detail["session"]["stop_reason"], "helper_failed");
    assert_eq!(detail["session"]["sources"][0]["kind"], "microphone");
    assert!(detail["session"]["sources"][0]["retained_bytes"].is_null());
    assert!(detail["session"]["sources"][1]["reported_offset_ms"].is_null());
    assert_eq!(run(root, &["meetings", "list"]).1["data"], json!([]));
    error(&["recover"], "invalid_arguments", 2);
    error(
        &[
            "recover",
            directory.to_str().unwrap(),
            "--session-id",
            session,
        ],
        "invalid_arguments",
        2,
    );
    error(&["recover", "--session-id", "bad-id"], "invalid_input", 2);
    assert!(check(&["inspect", "00000000-0000-4000-8000-000000000000"]).is_null());

    for changed in [true, false] {
        assert_eq!(
            check(&["dismiss", session]),
            json!({
                "session_id":session, "dismissed":true, "changed":changed
            })
        );
    }
    assert_eq!(check(&["recoverable"])["sessions"], json!([]));
    assert_eq!(
        check(&["recoverable", "--dismissed"])["sessions"][0]["session_id"],
        session
    );
    assert_eq!(check(&["inspect", session])["dismissed"], true);
    error(
        &["recover", "--session-id", session],
        "session_dismissed",
        1,
    );
    for changed in [true, false] {
        assert_eq!(
            check(&["restore", session]),
            json!({
                "session_id":session, "dismissed":false, "changed":changed
            })
        );
    }
    let recording_id = id.recording_id();
    for outcome in ["imported", "already_imported"] {
        assert_eq!(
            check(&["recover", "--session-id", session]),
            json!({
                "outcome":outcome, "session_id":session, "recording_id":recording_id
            })
        );
    }
    assert_eq!(
        check(&["recover", directory.to_str().unwrap()]),
        json!({
            "outcome":"already_imported", "recording_id":recording_id
        })
    );
    assert_eq!(check(&["recoverable"])["sessions"], json!([]));
    assert!(check(&["inspect", session]).is_null());
    error(&["dismiss", session], "session_imported", 1);
    let (_, detail) = run(root, &["meetings", "show", &recording_id]);
    assert_eq!(detail["data"]["runs"], json!([]));
    assert!(detail["data"]["recording"]["duration_ms"].is_null());
    assert_eq!(
        detail["data"]["recording"]["metadata"]["state"],
        "recovered_partial"
    );
    let plan: jesinia_application::meeting::MeetingFinalization = serde_json::from_value(
        detail["data"]["recording"]["metadata"]["meeting_finalization"].clone(),
    )
    .unwrap();
    assert!(!plan.background_dispatch);
    assert_eq!(plan.attempts, 0);
    assert_eq!(plan.model_revision, "pinned-revision");
    // Simulate the deliberate-removal transaction on this disposable library.
    let retired = std::process::Command::new("/usr/bin/sqlite3")
        .arg(root.join("jesinia.db"))
        .arg(format!(
            "BEGIN; INSERT INTO capture_recovery_exclusions VALUES ('{recording_id}', 'removed'); DELETE FROM recordings WHERE id = '{recording_id}'; COMMIT;"
        ))
        .output()
        .unwrap();
    assert!(retired.status.success(), "{:?}", retired.stderr);
    assert_eq!(check(&["recoverable"])["sessions"], json!([]));
    assert_eq!(
        check(&["recoverable", "--dismissed"])["sessions"],
        json!([])
    );
    assert!(check(&["inspect", session]).is_null());
    error(&["restore", session], "session_removed", 1);
    error(&["recover", "--session-id", session], "session_removed", 1);
    assert_eq!(
        std::fs::read(directory.join("system-raw.caf")).unwrap(),
        original
    );
}

mod transcript_contract {
    use super::*;
    use jesinia_application::{
        LibraryQueries, LibraryWrites, RecordingListEntryQueries, jobs::OWNERSHIP_PROTOCOL,
        processing_control::CONTROL_PROTOCOL, transcripts::*,
    };
    use jesinia_database::{SqliteStore, open_existing, open_read_only};
    use jesinia_domain::*;

    const RECORDING: &str = "decision-fixture";

    fn command(root: &Path, args: &[&str]) -> (i32, Value) {
        let mut full = vec!["meetings", "transcript"];
        full.extend_from_slice(args);
        run(root, &full)
    }

    fn success((code, value): (i32, Value)) -> Value {
        assert_eq!(code, 0, "{value}");
        value["data"].clone()
    }

    fn conflict((code, value): (i32, Value), kind: &str) -> Value {
        assert_eq!(code, 5, "{value}");
        assert_eq!(value["error"]["kind"], kind);
        value["error"]["details"].clone()
    }

    fn decide(root: &Path, action: &str, candidate: &str, revision: &Value) -> (i32, Value) {
        command(
            root,
            &[
                action,
                RECORDING,
                candidate,
                "--expected-revision",
                &revision.to_string(),
            ],
        )
    }

    fn restore(root: &Path, revision: &Value) -> (i32, Value) {
        command(
            root,
            &[
                "restore-original",
                RECORDING,
                "--expected-revision",
                &revision.to_string(),
            ],
        )
    }

    fn segment(run_id: &str, track: Option<&str>, ordinal: usize, text: &str) -> TranscriptSegment {
        TranscriptSegment {
            id: format!("{run_id}:{ordinal}"),
            recording_id: RECORDING.into(),
            run_id: run_id.into(),
            track_id: track.map(str::to_owned),
            ordinal,
            start_ms: Some(ordinal as i64 * 100),
            end_ms: Some(ordinal as i64 * 100 + 80),
            text: text.into(),
            speaker_claim: None,
            evidence: json!({"fixture":true}),
        }
    }

    async fn import(root: &Path, original: bool) -> SqliteStore {
        assert_eq!(run(root, &["db", "create"]).0, 0);
        assert_eq!(run(root, &["db", "migrate"]).0, 0);
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        let segments = if original {
            vec![segment(
                &format!("import:{RECORDING}"),
                None,
                0,
                "Original fixture words",
            )]
        } else {
            vec![]
        };
        let tracks = [
            ("mic", TrackKind::Microphone),
            ("system", TrackKind::System),
        ]
        .into_iter()
        .map(|(id, kind)| AudioTrack {
            id: id.into(),
            recording_id: RECORDING.into(),
            kind,
            path: root.join(id).display().to_string(),
            start_offset_ms: Some(0),
            sample_rate: Some(16000),
            duration_ms: Some(60000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: json!({}),
        })
        .collect();
        store
            .import(&ImportBundle {
                recording: Recording {
                    id: RECORDING.into(),
                    source_key: "test:decision".into(),
                    source_kind: "meeting".into(),
                    source_title: "Fixture title".into(),
                    title_override: Some("Maintained title".into()),
                    generated_title: None,
                    created_at: "2026-01-01T00:00:00Z".into(),
                    duration_ms: Some(60000),
                    metadata: json!({}),
                },
                tracks,
                segments,
                original: json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
        store
    }

    async fn stage(
        store: &SqliteStore,
        model: &str,
        tracks: &[&str],
        rows_per_track: usize,
    ) -> String {
        let revision = store
            .transcript_selection(RECORDING)
            .await
            .unwrap()
            .unwrap()
            .revision;
        let candidate = store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: RECORDING.into(),
                expected_revision: revision,
                model: model.into(),
                model_revision: "fixture-v1".into(),
                track_ids: tracks.iter().map(|id| (*id).into()).collect(),
            })
            .await
            .unwrap();
        for track_id in tracks {
            let owner = CandidateRunOwner {
                candidate_id: candidate.id.clone(),
                track_id: (*track_id).into(),
            };
            let run_id = format!("{model}-{track_id}");
            let mut run = store.start_candidate_run(&owner, &ProcessingRun {
                id: run_id.clone(),
                recording_id: RECORDING.into(),
                kind: "transcription".into(),
                model: model.into(),
                model_revision: "fixture-v1".into(),
                status: "running".into(),
                started_at: "2026-01-01T00:00:00Z".into(),
                completed_at: None,
                configuration: json!({
                    "track":{"id":track_id},
                    "request":{"recording_id":RECORDING,"track_id":track_id,"model":model,
                        "start_ms":0,"duration_ms":null,"word_timestamps":false},
                    "ownership_protocol": OWNERSHIP_PROTOCOL,"control_protocol": CONTROL_PROTOCOL,
                    "meeting_analysis_id":"saved-fixture-analysis"
                }),
                result: json!({}),
                error: None,
            }, None).await.unwrap();
            run.status = "completed".into();
            run.completed_at = Some("2026-01-01T00:00:01Z".into());
            run.result = json!({"raw":"engine-private-diagnostic"});
            let segments = (0..rows_per_track)
                .map(|ordinal| {
                    segment(
                        &run_id,
                        Some(track_id),
                        ordinal,
                        &format!("{model} {track_id} words"),
                    )
                })
                .collect::<Vec<_>>();
            assert!(matches!(
                store
                    .finish_candidate_run(&owner, &run, &segments)
                    .await
                    .unwrap(),
                CandidateSettlement::Staged(_)
            ));
        }
        candidate.id
    }

    #[tokio::test]
    async fn transcript_decisions_round_trip_through_the_binary() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let store = import(root, true).await;
        let original_id = format!("import:{RECORDING}:0");
        success(run(root, &["speakers", "unknown", &original_id]));
        success(run(
            root,
            &["speakers", "text", &original_id, "Corrected anchor"],
        ));
        let a = stage(&store, "rejected-A", &["mic"], 1).await;
        let inspect = || success(command(root, &["inspect", RECORDING]));
        let staged = inspect();
        let revision = &staged["selection"]["revision"];
        assert!(staged["selection"]["correction_sequence"].as_i64().unwrap() >= 2);
        assert_eq!(staged["selection"]["current"], "has_segments");
        assert_eq!(staged["original"]["applicable_correction_targets"], 1);
        assert_eq!(
            staged["preview"]["candidate"]["sources"][0]["run_id"],
            "rejected-A-mic"
        );
        assert_eq!(
            staged["preview"]["blockers"],
            json!([{"kind":"partial_recording"}])
        );
        assert_eq!(
            staged["preview"]["impact"]["newly_unresolved_correction_targets"],
            json!([original_id])
        );
        assert_eq!(
            conflict(decide(root, "accept", &a, revision), "ineligible_preview")["state"],
            "ineligible"
        );
        conflict(restore(root, revision), "preview_pending");
        conflict(
            decide(root, "discard", "different-preview", revision),
            "candidate_changed",
        );
        let rejected = success(decide(root, "discard", &a, revision));
        assert_eq!(rejected["resulting_revision"], *revision);

        let b = stage(&store, "accepted-B", &["mic", "system"], 1).await;
        assert_ne!(a, b);
        assert_eq!(success(decide(root, "discard", &a, revision)), rejected);
        conflict(decide(root, "accept", &a, revision), "already_decided");
        assert_eq!(inspect()["preview"]["candidate"]["id"], b);
        let second_source = success(command(
            root,
            &["inspect", RECORDING, "--offset", "1", "--limit", "1"],
        ));
        assert_eq!(
            second_source["preview"]["attempts"][0]["segments"],
            json!([])
        );
        assert_eq!(
            second_source["preview"]["attempts"][1]["segments"][0]["id"],
            "accepted-B-system:0"
        );
        assert_eq!(
            success(run(root, &["meetings", "list", "--search", "accepted-B"])),
            json!([])
        );
        let published = success(decide(root, "accept", &b, revision));
        assert_eq!(published["decision"], "accept");
        assert_eq!(published["analysis_id"], "saved-fixture-analysis");
        assert_eq!(
            published["run_ids"],
            json!(["accepted-B-mic", "accepted-B-system"])
        );
        let after_accept = &published["resulting_revision"];
        let retained = success(command(root, &["history", RECORDING, &original_id]));
        assert_eq!(retained["segment_id"], original_id);
        assert_eq!(retained["resolved"]["text"], "Corrected anchor");
        assert_eq!(retained["total_events"], 2);
        assert_eq!(
            inspect()["retained_correction_targets"],
            json!([original_id])
        );
        assert_eq!(
            conflict(restore(root, revision), "revision_conflict")["actual_revision"],
            *after_accept
        );
        let shown = success(run(root, &["meetings", "show", RECORDING]));
        assert_eq!(shown["recording"]["title_override"], "Maintained title");
        assert_eq!(shown["segments"].as_array().unwrap().len(), 2);
        let accepted_reader = success(run(
            root,
            &["meetings", "reader", RECORDING, "--search", "accepted-B"],
        ));
        assert_eq!(accepted_reader["total"], 2);
        for (row, segment) in accepted_reader["rows"]
            .as_array()
            .unwrap()
            .iter()
            .zip(shown["segments"].as_array().unwrap())
        {
            assert_eq!(&row["segment"], segment);
        }
        assert_eq!(
            success(run(
                root,
                &["meetings", "export", RECORDING, "--format", "text"]
            ))["text"],
            "accepted-B mic words\n\naccepted-B system words"
        );
        assert_eq!(
            success(run(root, &["meetings", "list", "--search", "accepted-B"]))[0]["id"],
            RECORDING
        );
        assert!(
            store
                .recording_list_entry(RECORDING, Some("accepted-B"))
                .await
                .unwrap()
                .unwrap()
                .matches_search
        );
        assert_eq!(
            success(run(
                root,
                &["meetings", "list", "--search", "Corrected anchor"]
            )),
            json!([])
        );

        let spare = stage(&store, "spare-C", &["mic", "system"], 1).await;
        success(run(root, &["speakers", "unknown", "accepted-B-mic:0"]));
        let changed = inspect();
        let newer_revision = &changed["selection"]["revision"];
        let impact = &changed["preview"]["impact"];
        assert_eq!(impact["already_unresolved_correction_count"], 1);
        assert_eq!(
            impact["already_unresolved_correction_targets"],
            json!([original_id])
        );
        let later_targets = success(command(
            root,
            &[
                "inspect",
                RECORDING,
                "--correction-offset",
                "1",
                "--limit",
                "1",
            ],
        ));
        assert_eq!(
            later_targets["preview"]["impact"]["unresolved_correction_targets"],
            json!([original_id])
        );
        assert_eq!(
            later_targets["preview"]["impact"]["unresolved_correction_count"],
            2
        );
        assert_eq!(
            impact["newly_unresolved_correction_targets"],
            json!(["accepted-B-mic:0"])
        );
        assert_eq!(impact["unresolved_correction_count"], 2);
        assert_eq!(
            conflict(
                decide(root, "accept", &spare, after_accept),
                "revision_conflict"
            )["actual_revision"],
            *newer_revision
        );
        assert_eq!(
            conflict(
                decide(root, "accept", &spare, newer_revision),
                "ineligible_preview"
            )["state"],
            "stale"
        );
        success(decide(root, "discard", &spare, newer_revision));
        let restored = success(restore(root, newer_revision));
        assert_eq!(restored["changed"], true);
        let restored_revision = &restored["revision"];
        assert_eq!(success(restore(root, restored_revision))["changed"], false);
        assert_eq!(success(decide(root, "accept", &b, revision)), published);
        conflict(
            decide(root, "accept", &b, restored_revision),
            "already_decided",
        );
        assert_eq!(inspect()["restore"], "already_selected");

        let reopened = SqliteStore::new(open_read_only(&root.join("jesinia.db")).await.unwrap());
        let current = reopened.detail(RECORDING).await.unwrap().unwrap();
        assert_eq!(current.segments[0].id, original_id);
        assert_eq!(current.corrections.len(), 3);
        for (search, matches) in [("Corrected anchor", true), ("accepted-B", false)] {
            let scoped = reopened
                .recording_list_entry(RECORDING, Some(search))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(scoped.matches_search, matches);
            let listed = success(run(root, &["meetings", "list", "--search", search]));
            assert_eq!(!listed.as_array().unwrap().is_empty(), matches);
        }
        let raw = success(run(root, &["meetings", "show", RECORDING]));
        assert_eq!(raw["segments"], json!(current.segments));
        let reader = success(run(
            root,
            &[
                "meetings",
                "reader",
                RECORDING,
                "--search",
                "Corrected anchor",
            ],
        ));
        assert_eq!(reader["rows"][0]["segment"]["id"], original_id);
        assert_eq!(reader["rows"][0]["correction"]["speaker"], "Unknown");
        assert_eq!(reader["rows"][0]["text"], "Corrected anchor");
        let exported = success(run(
            root,
            &["meetings", "export", RECORDING, "--format", "text"],
        ));
        assert_eq!(exported["text"], "Corrected anchor");
    }

    #[tokio::test]
    async fn transcript_inspection_pages_preview_and_uses_typed_errors_without_provisioning() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("library");
        assert_ne!(command(&root, &["inspect", RECORDING]).0, 0);
        assert!(!root.exists());
        let help = Command::new(env!("CARGO_BIN_EXE_jesinia"))
            .args(["meetings", "transcript", "--help"])
            .output()
            .unwrap();
        assert!(help.status.success());
        let help = String::from_utf8(help.stdout).unwrap();
        for action in ["inspect", "accept", "discard", "restore-original"] {
            assert!(help.contains(action));
        }
        let reminder = Command::new(env!("CARGO_BIN_EXE_jesinia"))
            .args(["meetings", "restore-transcription", "--help"])
            .output()
            .unwrap();
        assert!(reminder.status.success());
        assert!(
            String::from_utf8(reminder.stdout)
                .unwrap()
                .contains("dismissed")
        );
        let store = import(&root, false).await;
        let (code, missing) = command(&root, &["inspect", "missing"]);
        assert_eq!(code, 3);
        assert_eq!(missing["error"]["kind"], "not_found");
        assert_eq!(command(&root, &["accept", RECORDING, "id"]).0, 2);
        assert_eq!(
            command(&root, &["inspect", RECORDING, "--limit", "501"]).0,
            2
        );
        let empty = success(command(&root, &["inspect", RECORDING]));
        assert_eq!(empty["selection"]["original"], "absent");
        conflict(
            restore(&root, &empty["selection"]["revision"]),
            "original_absent",
        );

        // Retain a long Preview over an empty Original by making it partial.
        let id = stage(&store, "long-preview", &["mic"], 1127).await;
        let first = success(command(&root, &["inspect", RECORDING]));
        assert_eq!(first["current"]["segment_count"], 0);
        assert_eq!(first["original"]["segment_count"], 0);
        let preview = &first["preview"];
        assert_eq!(preview["candidate"]["id"], id);
        assert_eq!(
            preview["page"],
            json!({"offset":0,"limit":40,"next_offset":40})
        );
        assert_eq!(
            preview["attempts"][0]["segments"].as_array().unwrap().len(),
            40
        );
        assert_eq!(preview["impact"]["segment_count"], 1127);
        assert!(!first.to_string().contains("engine-private-diagnostic"));
        let tail = success(command(
            &root,
            &["inspect", RECORDING, "--offset", "1126", "--limit", "5"],
        ));
        assert_eq!(
            tail["preview"]["attempts"][0]["segments"][0]["id"],
            "long-preview-mic:1126"
        );
        assert!(tail["preview"]["page"]["next_offset"].is_null());
        let past = success(command(&root, &["inspect", RECORDING, "--offset", "1127"]));
        assert_eq!(past["preview"]["attempts"][0]["segments"], json!([]));
        assert_eq!(past["preview"]["impact"]["segment_count"], 1127);
    }
}

#[path = "fixtures/content_retention.rs"]
mod content_retention;

#[tokio::test]
async fn speaker_enrollment_respects_recording_ownership_before_source_lookup() {
    use jesinia_application::recording_work::{RecordingWorkAccess, RecordingWorkOwnership};
    use jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership;

    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    assert_eq!(run(root, &["db", "create"]).0, 0);
    assert_eq!(run(root, &["db", "migrate"]).0, 0);

    let ownership = LocalRecordingWorkOwnership::new(&root.join("jesinia.db"));
    let guard = ownership
        .try_acquire("fixture-recording", RecordingWorkAccess::Exclusive)
        .await
        .unwrap()
        .unwrap();
    let enrollment = |recording| {
        run(
            root,
            &[
                "speakers",
                "enroll",
                "fixture-person",
                recording,
                "--track",
                "fixture-track",
                "--start-ms",
                "0",
                "--end-ms",
                "4000",
                "--confirmed",
            ],
        )
    };
    let (status, blocked) = enrollment("fixture-recording");
    assert_ne!(status, 0);
    assert_eq!(blocked["error"]["kind"], "content_removal_in_progress");
    assert_eq!(
        enrollment("other-recording").1["error"]["kind"],
        "not_found"
    );
    drop(guard);
    assert_eq!(
        enrollment("fixture-recording").1["error"]["kind"],
        "not_found"
    );
    assert_eq!(run(root, &["speakers", "examples"]).1["data"], json!([]));
}

#[path = "../../../scripts/fixtures/recording_audio.rs"]
mod recording_audio_fixture;

#[tokio::test]
async fn recording_audio_commands_remove_only_owned_audio_and_recover_after_reopen() {
    use jesinia_application::{
        LibraryQueries, storage::content::audio_workflow::AudioReviewSelection,
    };
    use recording_audio_fixture::{WORDS, seed, stop_after_first_move};
    use std::sync::Arc;

    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap().join("app");
    let foreign = scratch.path().join("fixture-external.caf");
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let store = Arc::new(jesinia_database::SqliteStore::new(
        jesinia_database::open_existing(&root.join("jesinia.db"))
            .await
            .unwrap(),
    ));
    let meeting = seed(&store, &root, "meeting", true, None).await;
    let dictation = seed(&store, &root, "dictation", false, None).await;
    let external = seed(&store, &root, "meeting", false, Some(&foreign)).await;
    let audio = |args: &[&str]| {
        let mut arguments = vec!["storage", "audio"];
        arguments.extend_from_slice(args);
        run(&root, &arguments)
    };
    let ok = |(status, envelope): (i32, Value)| {
        assert_eq!(status, 0, "{envelope}");
        envelope["data"].clone()
    };
    let review = |id: &str| {
        let result = ok(audio(&["review", id]));
        assert_eq!(result["state"], "reviewed", "{result}");
        assert!(!result.to_string().contains(root.to_str().unwrap()));
        serde_json::from_value::<AudioReviewSelection>(result["selection"].clone()).unwrap()
    };
    let action = |verb: &str, selection: &AudioReviewSelection, confirm: bool| {
        let policy = selection.revision.policy.to_string();
        let evidence = selection.revision.evidence.to_string();
        let mut args = vec![
            verb,
            &selection.plan_id,
            "--review-digest",
            &selection.digest,
            "--expected-policy-revision",
            &policy,
            "--expected-evidence-revision",
            &evidence,
        ];
        if confirm {
            args.push("--confirm");
        }
        audio(&args)
    };

    let denied = ok(audio(&["review", &external.recording]));
    assert_eq!(denied["state"], "blocked");
    assert!(denied.to_string().contains("external_audio"));
    assert_eq!(std::fs::read(&foreign).unwrap(), b"synthetic audio file 0");
    let cancelled = review(&meeting.recording);
    assert_eq!(action("confirm", &cancelled, false).0, 2);
    assert_eq!(
        ok(action("cancel", &cancelled, false))["phase"],
        "cancelled"
    );
    assert!(meeting.files.iter().all(|file| file.is_file()));
    assert_eq!(action("confirm", &cancelled, true).0, 5);

    let stale = review(&meeting.recording);
    let status = ok(audio(&["status", &meeting.recording]));
    let revision = status["protection"]["revision"]
        .as_u64()
        .unwrap()
        .to_string();
    let protection = ok(audio(&[
        "protect",
        &meeting.recording,
        "--keep-indefinitely",
        "true",
        "--expected-revision",
        &revision,
    ]));
    assert_eq!(protection["keep_indefinitely"], true);
    assert_eq!(
        ok(audio(&["review", &meeting.recording]))["blockers"][0]["reason"],
        "recording_protected"
    );
    assert_eq!(action("confirm", &stale, true).0, 5);
    let revision = protection["revision"].as_u64().unwrap().to_string();
    ok(audio(&[
        "protect",
        &meeting.recording,
        "--keep-indefinitely",
        "false",
        "--expected-revision",
        &revision,
    ]));

    let interrupted = review(&meeting.recording);
    stop_after_first_move(store.clone(), &root, &interrupted).await;
    let pending = ok(audio(&["pending"]));
    assert_eq!(pending["intents"][0]["plan_id"], interrupted.plan_id);
    let status = ok(audio(&["status", &meeting.recording]));
    assert_eq!(status["operation"]["staged_tracks"], 1);
    assert_eq!(status["operation"]["can_restore"], true);
    assert_eq!(status["operation"]["can_resume"], false);
    assert_eq!(
        ok(action("restore", &interrupted, false))["phase"],
        "restored"
    );
    assert!(meeting.files.iter().all(|file| file.is_file()));
    let approved = review(&meeting.recording);
    let removed = ok(action("confirm", &approved, true));
    assert_eq!(removed["phase"], "removed");
    assert_eq!(removed["verified_unlinks"], 2);
    assert!(meeting.files.iter().all(|file| !file.exists()));
    assert_eq!(ok(action("confirm", &approved, true))["phase"], "removed");

    let interrupted = review(&dictation.recording);
    stop_after_first_move(store.clone(), &root, &interrupted).await;
    let status = ok(audio(&["status", &dictation.recording]));
    assert_eq!(status["operation"]["can_resume"], true);
    // Simulate disconnect after committing locator settlement. Changing
    // protection now must leave the still-staged payload on disk.
    use jesinia_application::storage::content::removal::{
        ApprovedAudioRemoval, AudioLocatorSettlementService,
    };
    use jesinia_infrastructure::storage::LocalAudioRemovalLocking;
    AudioLocatorSettlementService::new(
        store.clone(),
        Arc::new(LocalAudioRemovalLocking::new(
            root.clone(),
            root.join("jesinia.db"),
        )),
    )
    .settle(
        ApprovedAudioRemoval {
            plan_id: interrupted.plan_id.clone(),
            reviewed_digest: interrupted.digest.clone(),
        },
        chrono::Utc::now().timestamp_millis(),
    )
    .await
    .unwrap();
    let status = ok(audio(&["status", &dictation.recording]));
    let revision = status["protection"]["revision"]
        .as_u64()
        .unwrap()
        .to_string();
    let protection = ok(audio(&[
        "protect",
        &dictation.recording,
        "--keep-indefinitely",
        "true",
        "--expected-revision",
        &revision,
    ]));
    let (code, refused) = action("resume", &interrupted, true);
    assert_eq!(code, 1, "{refused}");
    assert_eq!(refused["error"]["kind"], "incomplete");
    assert_eq!(refused["error"]["details"]["phase"], "releasing");
    assert_eq!(refused["error"]["details"]["verified_unlinks"], 0);
    assert!(
        root.join(".owned-audio-recovery")
            .join(&interrupted.plan_id)
            .join("files/0")
            .is_file()
    );
    assert_eq!(action("restore", &interrupted, false).0, 5);
    let revision = protection["revision"].as_u64().unwrap().to_string();
    ok(audio(&[
        "protect",
        &dictation.recording,
        "--keep-indefinitely",
        "false",
        "--expected-revision",
        &revision,
    ]));
    assert_eq!(
        ok(action("resume", &interrupted, true))["verified_unlinks"],
        1
    );
    assert!(!dictation.files[0].exists());
    assert!(
        ok(audio(&["pending"]))["intents"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    for fixture in [&meeting, &dictation] {
        let status = ok(audio(&["status", &fixture.recording]));
        assert_eq!(status["operation"]["phase"], "removed");
        let detail = store.detail(&fixture.recording).await.unwrap().unwrap();
        assert!(
            detail
                .tracks
                .iter()
                .all(|track| track.intentional_removal_plan_id().is_some())
        );
        let found = ok(run(
            &root,
            &[
                "meetings",
                "reader",
                &fixture.recording,
                "--search",
                "retained audio",
            ],
        ));
        assert!(found.to_string().contains(WORDS), "{found}");
        // Locator validation rejects this before any player can access audio.
        let (code, playback) = run(
            &root,
            &[
                "meetings",
                "play",
                &fixture.recording,
                "--track",
                &detail.tracks[0].id,
            ],
        );
        assert_ne!(code, 0, "{playback}");
        assert_eq!(playback["error"]["kind"], "source");
        let (code, planned) = run(&root, &["meetings", "play", &fixture.recording, "--plan"]);
        assert_ne!(code, 0, "{planned}");
        assert_eq!(planned["error"]["kind"], "source");
        let export = ok(run(&root, &["meetings", "export", &fixture.recording]));
        assert!(export.to_string().contains(WORDS), "{export}");
    }
    assert!(external.files[0].is_file());
}

#[path = "../../../scripts/fixtures/conversation_playback.rs"]
mod conversation_playback_fixture;

#[tokio::test]
async fn conversation_playback_imports_read_only_and_sends_aligned_audio_offline() {
    use conversation_playback_fixture::{legacy_db, load_native, native_folder, sink, tone};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("library");
    let sources = tmp.path().join("sources");
    let legacy = legacy_db(&sources);
    let original_db = std::fs::read(&legacy).unwrap();
    let original_wav = std::fs::read(sources.join("legacy.wav")).unwrap();
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let ok = |(status, envelope): (i32, Value)| {
        assert_eq!(status, 0, "{envelope}");
        envelope["data"].clone()
    };
    let import_legacy = || {
        ok(run(
            &root,
            &["meetings", "import-source-db", legacy.to_str().unwrap()],
        ))
    };
    assert_eq!(import_legacy()["imported"], 2);
    assert_eq!(import_legacy()["existing"], 2);
    let imported = jesinia_domain::stable_id("recording", "macparakeet:meeting:text-id-is-16xxx");
    let missing = jesinia_domain::stable_id("recording", "macparakeet:meeting:missing-recording");
    let reader = || ok(run(&root, &["meetings", "reader", &imported]));
    let rows = reader();
    assert_eq!(
        rows["rows"][0]["speaker_provenance"]["kind"],
        "imported_unverified"
    );
    assert_eq!(
        rows["rows"][0]["speaker_provenance"]["label"],
        "Original label"
    );
    assert_eq!(
        rows["rows"][0]["timing_confidence"],
        "imported_recording_clock"
    );
    assert_eq!(rows["rows"][1]["timing_confidence"], "unavailable");
    let segment = rows["rows"][0]["segment"]["id"].as_str().unwrap();
    let store = jesinia_database::SqliteStore::new(
        jesinia_database::open_existing(&root.join("jesinia.db"))
            .await
            .unwrap(),
    );
    use jesinia_application::speakers::{SpeakerQueries, SpeakerWrites};
    assert!(
        store
            .correct(
                &jesinia_domain::Correction {
                    id: "manual-unknown-import".into(),
                    segment_id: segment.into(),
                    profile_id: None,
                    replacement_text: None,
                    action: "unknown".into(),
                    created_at: jesinia_application::now(),
                    batch: None,
                },
                0,
                None
            )
            .await
            .unwrap()
    );
    assert_eq!(
        reader()["rows"][0]["speaker_provenance"]["kind"],
        "manual_unknown"
    );
    assert!(store.examples(None).await.unwrap().is_empty());
    assert_ne!(run(&root, &["meetings", "play", &missing, "--plan"]).0, 0);
    assert_eq!(std::fs::read(&legacy).unwrap(), original_db);
    assert_eq!(
        std::fs::read(sources.join("legacy.wav")).unwrap(),
        original_wav
    );

    let helper = sink(tmp.path());
    let playing = |id: &str, args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_jesinia"))
            .args([
                "--data-root",
                root.to_str().unwrap(),
                "meetings",
                "play",
                id,
            ])
            .args(args)
            .env("JESINIA_NATIVE_BRIDGE", &helper)
            .output()
            .unwrap();
        ok((
            output.status.code().unwrap(),
            serde_json::from_slice(&output.stdout).unwrap(),
        ))
    };
    let legacy_played = playing(&imported, &["--segment", segment, "--duration-ms", "200"]);
    assert_eq!(legacy_played["plan"]["mode"], "saved_mix");
    assert_eq!(legacy_played["start_ms"], 100);

    let sidecars = native_folder(&sources, 600, 450, 850, 12);
    let manifest = sidecars.directory.join("manifest.json");
    let mut legacy_manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    legacy_manifest["schema"] = json!("com.macparakeet.artifacts");
    let saved_manifest = serde_json::to_vec(&legacy_manifest).unwrap();
    std::fs::write(&manifest, &saved_manifest).unwrap();
    let import_sidecars = || {
        ok(run(
            &root,
            &["meetings", "import", sidecars.directory.to_str().unwrap()],
        ))
    };
    assert_eq!(import_sidecars()["imported"], 1);
    assert_eq!(import_sidecars()["existing"], 1);
    assert_eq!(std::fs::read(&manifest).unwrap(), saved_manifest);
    let legacy_sources = jesinia_domain::stable_id(
        "recording",
        &format!(
            "macparakeet:meeting:{}",
            legacy_manifest["meeting"]["id"].as_str().unwrap()
        ),
    );
    assert_eq!(
        playing(&legacy_sources, &[])["plan"]["mode"],
        "aligned_sources"
    );

    let native = native_folder(&root, 600, 450, 850, 12);
    assert!(load_native(&store, &native).await);
    let plan = ok(run(
        &root,
        &["meetings", "play", &native.recording, "--plan"],
    ));
    assert_eq!(plan["mode"], "aligned_sources");
    assert_eq!(plan["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(plan["duration_ms"], 1300);
    assert!(!plan.to_string().contains(root.to_str().unwrap()));
    playing(&native.recording, &[]);

    let samples = || {
        std::fs::read(tmp.path().join("heard.pcm"))
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .collect::<Vec<_>>()
    };
    let signal = |data: &[f32], start_ms: usize, end_ms: usize, frequency: f64| {
        let window = &data[start_ms * 48..end_ms * 48];
        let (s, c) = window
            .iter()
            .enumerate()
            .fold((0., 0.), |(s, c), (i, value)| {
                let angle = i as f64 * std::f64::consts::TAU * frequency / 48_000.;
                (
                    s + f64::from(*value) * angle.sin(),
                    c + f64::from(*value) * angle.cos(),
                )
            });
        (s * s + c * c).sqrt() / window.len() as f64
    };
    let full = samples();
    assert_eq!(full.len(), 1300 * 48);
    assert!(full[..4800].iter().all(|sample| *sample == 0.));
    assert!(signal(&full, 150, 250, 440.) > 0.1 && signal(&full, 150, 250, 880.) < 0.01);
    assert!(signal(&full, 500, 600, 440.) > 0.1 && signal(&full, 500, 600, 880.) > 0.1);
    assert!(signal(&full, 1150, 1250, 440.) < 0.01 && signal(&full, 1150, 1250, 880.) > 0.1);

    playing(
        &native.recording,
        &["--start-ms", "525", "--duration-ms", "125"],
    );
    let seek = samples();
    assert_eq!(seek.len(), 125 * 48);
    assert!(signal(&seek, 10, 110, 440.) > 0.1 && signal(&seek, 10, 110, 880.) > 0.1);
    assert!(
        seek[480..5760]
            .iter()
            .zip(&full[535 * 48..645 * 48])
            .all(|(a, b)| (a - b).abs() < 0.005)
    );

    let long = native_folder(&root, 200, 45_000, 200, 0);
    assert!(load_native(&store, &long).await);
    playing(&long.recording, &[]);
    let delayed = samples();
    assert_eq!(delayed.len(), 45200 * 48);
    assert!(
        delayed[300 * 48..45000 * 48]
            .iter()
            .all(|sample| *sample == 0.)
    );
    assert!(signal(&delayed, 45025, 45175, 880.) > 0.1);
    playing(
        &long.recording,
        &["--start-ms", "44900", "--duration-ms", "220"],
    );
    let gap = samples();
    assert!(gap[..4800].iter().all(|sample| *sample == 0.));
    assert!(signal(&gap, 105, 205, 880.) > 0.1);

    std::fs::rename(
        native.directory.join("system-raw.caf"),
        native.directory.join("system-save.caf"),
    )
    .unwrap();
    let fallback = playing(&native.recording, &[]);
    assert_eq!(fallback["plan"]["mode"], "single_source");
    assert_eq!(
        fallback["plan"]["omitted"][0]["reason"],
        "missing_or_changed"
    );
    assert!(signal(&samples(), 450, 550, 440.) > 0.1);
    let unaligned = native_folder(&root, 600, 450, 850, 7);
    let alignment_path = unaligned.directory.join("meeting-recording-metadata.json");
    let mut metadata: Value =
        serde_json::from_slice(&std::fs::read(&alignment_path).unwrap()).unwrap();
    metadata["sourceAlignment"]["microphone"]["startOffsetMs"] = Value::Null;
    std::fs::write(alignment_path, metadata.to_string()).unwrap();
    std::fs::remove_file(unaligned.directory.join("system-raw.caf")).unwrap();
    assert!(load_native(&store, &unaligned).await);
    assert_eq!(
        playing(&unaligned.recording, &[])["plan"]["clock"],
        "source_local"
    );
    assert!(signal(&samples(), 25, 125, 440.) > 0.1);
    // A valid saved mix replaces its constituents. This fixture has no 440 Hz
    // tone in its mix, so duplicate source playback is directly detectable.
    let mixed_folder = native_folder(&root, 600, 450, 850, 0);
    tone(
        &mixed_folder.directory.join("meeting-playback.m4a"),
        48_000,
        1300,
        880.,
    );
    assert!(load_native(&store, &mixed_folder).await);
    assert_eq!(
        playing(&mixed_folder.recording, &[])["plan"]["mode"],
        "saved_mix"
    );
    assert!(signal(&samples(), 500, 600, 440.) < 0.01);
}

#[tokio::test]
async fn delete_transcript_cli_keeps_playable_native_audio_and_replays_receipt() {
    use conversation_playback_fixture::{load_native, native_folder, sink};
    use jesinia_application::LibraryWrites;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let store = jesinia_database::SqliteStore::new(
        jesinia_database::open_existing(&root.join("jesinia.db"))
            .await
            .unwrap(),
    );
    std::fs::write(root.join("capture.lock"), []).unwrap();
    let native = native_folder(&root, 700, 400, 700, 6);
    assert!(load_native(&store, &native).await);
    assert!(
        store
            .rename(&native.recording, "Saved title after deletion")
            .await
            .unwrap()
    );
    let helper = sink(&root);
    let id = native.recording.as_str();
    let cli = |args: &[&str]| {
        let mut command = vec!["storage", "delete-transcript"];
        command.extend_from_slice(args);
        run(&root, &command)
    };
    let ok = |(code, envelope): (i32, Value)| {
        assert_eq!(code, 0, "{envelope}");
        envelope["data"].clone()
    };
    let attempt = |id: &str, review: &Value, action, confirmed| {
        let revision = review["review"]["revision"].as_i64().unwrap().to_string();
        let mut args = vec![
            action,
            id,
            "--review-id",
            review["review"]["id"].as_str().unwrap(),
            "--operation-id",
            review["operation_id"].as_str().unwrap(),
            "--expected-revision",
            &revision,
        ];
        if confirmed {
            args.push("--confirm");
        }
        cli(&args)
    };
    let before = std::fs::read(native.directory.join("microphone-raw.caf")).unwrap();
    let cancelled = ok(cli(&["review", id]));
    assert_eq!(cancelled["status"], "reviewed", "{cancelled}");
    assert_ne!(attempt(id, &cancelled, "confirm", false).0, 0);
    ok(attempt(id, &cancelled, "cancel", false));
    assert_ne!(attempt(id, &cancelled, "confirm", true).0, 0);
    assert!(native.directory.join("transcript.json").exists());
    let review = ok(cli(&["review", id]));
    assert_eq!(review["status"], "reviewed", "{review}");
    let receipt = ok(attempt(id, &review, "confirm", true));
    assert_eq!(receipt["status"], "deleted");
    assert_eq!(ok(attempt(id, &review, "confirm", true)), receipt);
    assert!(!native.directory.join("transcript.json").exists());
    assert_eq!(
        std::fs::read(native.directory.join("microphone-raw.caf")).unwrap(),
        before
    );
    let show = ok(run(&root, &["meetings", "show", id]));
    assert_eq!(
        show["recording"]["title_override"],
        "Saved title after deletion"
    );
    assert_eq!(show["segments"], json!([]));
    let exported = ok(run(&root, &["meetings", "export", id, "--format", "text"]));
    assert!(!exported.to_string().contains("Conversation turn"));
    let search = ok(run(
        &root,
        &["meetings", "list", "--search", "Conversation turn"],
    ));
    assert_eq!(search, json!([]));
    let session = native.directory.file_name().unwrap().to_str().unwrap();
    let recovered = ok(run(&root, &["capture", "recover", "--session-id", session]));
    assert_eq!(recovered["outcome"], "already_imported");
    assert!(!native.directory.join("transcript.json").exists());
    let playback = Command::new(env!("CARGO_BIN_EXE_jesinia"))
        .arg("--data-root")
        .arg(&root)
        .args(["meetings", "play", id])
        .env("JESINIA_NATIVE_BRIDGE", helper)
        .output()
        .unwrap();
    assert!(
        playback.status.success(),
        "{}",
        String::from_utf8_lossy(&playback.stdout)
    );
    assert!(std::fs::metadata(root.join("heard.pcm")).unwrap().len() > 0);
    let dictation = recording_audio_fixture::seed(&store, &root, "dictation", false, None).await;
    let id = dictation.recording.as_str();
    let selection = ok(cli(&["review", id]));
    assert_eq!(selection["status"], "reviewed", "{selection}");
    let receipt = ok(attempt(id, &selection, "confirm", true));
    assert_eq!(receipt["status"], "deleted");
    let history = ok(run(&root, &["dictation", "history"]));
    assert_eq!(history[0]["recording_id"], id);
    assert_eq!(history[0]["raw"], "");
    assert_eq!(history[0]["status"], "transcript_deleted");
    assert!(dictation.files[0].exists());
}

/// Disposable native captures for the Finder metadata checks.
struct FinderLibrary {
    _temp: tempfile::TempDir,
    root: std::path::PathBuf,
    store: std::sync::Arc<jesinia_database::SqliteStore>,
}

struct FinderCapture {
    id: String,
    folder: std::path::PathBuf,
    audio: Vec<std::path::PathBuf>,
}

impl FinderLibrary {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("library");
        std::fs::create_dir(&root).unwrap();
        assert_eq!(run(&root, &["db", "create"]).0, 0);
        assert_eq!(run(&root, &["db", "migrate"]).0, 0);
        std::fs::write(root.join("capture.lock"), []).unwrap();
        let pool = jesinia_database::open_existing(&root.join("jesinia.db"))
            .await
            .unwrap();
        Self {
            _temp: temp,
            root,
            store: std::sync::Arc::new(jesinia_database::SqliteStore::new(pool)),
        }
    }

    async fn capture(&self, two_tracks: bool) -> FinderCapture {
        let fixture =
            recording_audio_fixture::seed(&self.store, &self.root, "meeting", two_tracks, None)
                .await;
        let folder = fixture.files[0].parent().unwrap().to_path_buf();
        let session = folder.file_name().unwrap().to_str().unwrap();
        let request = serde_json::json!({"id": session, "title": "Synthetic",
            "created_at": "2026-01-01T00:00:00Z", "microphone_uid": "fixture-mic",
            "system_audio": two_tracks, "dictation": false});
        std::fs::write(folder.join("session.json"), request.to_string()).unwrap();
        FinderCapture {
            id: fixture.recording,
            folder,
            audio: fixture.files,
        }
    }

    fn review(&self, kind: &str, id: &str) -> Value {
        let (code, envelope) = run(&self.root, &["storage", kind, "review", id]);
        assert_eq!(code, 0, "{envelope}");
        envelope["data"].clone()
    }

    /// `confirm` or `cancel` an earlier review, returning the exit code.
    fn decide(&self, kind: &str, verb: &str, id: &str, review: &Value) -> (i32, Value) {
        let mut args = vec![
            "storage",
            kind,
            verb,
            id,
            "--review-id",
            review["review"]["id"].as_str().unwrap(),
            "--operation-id",
            review["operation_id"].as_str().unwrap(),
            "--expected-revision",
            "0",
        ];
        if verb == "confirm" {
            args.push("--confirm");
        }
        run(&self.root, &args)
    }

    /// Whether the folder resolver and capture inventory see unknown names.
    async fn unrecognized(&self, id: &str) -> (bool, bool) {
        use jesinia_application::{
            recording_folder::RecordingFolderService,
            storage::content::{
                capture_inventory::CaptureSourceInventoryService, inventory::ContentInventoryScope,
            },
        };
        use jesinia_infrastructure::native::{LocalCaptureSourceInspection, LocalRecordingFolders};
        let folders = RecordingFolderService::new(
            self.store.clone(),
            self.store.clone(),
            self.store.clone(),
            std::sync::Arc::new(LocalRecordingFolders::new(self.root.clone())),
        );
        let inventory = CaptureSourceInventoryService::new(
            self.store.clone(),
            std::sync::Arc::new(LocalCaptureSourceInspection::new(self.root.clone())),
        );
        let resolved = folders.resolve(id).await.unwrap();
        let inspected = inventory
            .inspect(id, ContentInventoryScope::WholeRecording)
            .await
            .unwrap();
        (
            resolved.folder.unrecognized_entries,
            inspected.capture.unattributed_entries,
        )
    }
}

/// Identity, size, link count and modification time, without following links.
fn file_stamp(path: &std::path::Path) -> (u64, u64, u64, i64, i64) {
    use std::os::unix::fs::MetadataExt;
    let info = std::fs::symlink_metadata(path).unwrap();
    (
        info.ino(),
        info.len(),
        info.nlink(),
        info.mtime(),
        info.mtime_nsec(),
    )
}

#[tokio::test]
async fn finder_metadata_survives_transcript_and_recording_deletion() {
    use jesinia_application::LibraryQueries;
    let library = FinderLibrary::new().await;
    let words = library.capture(true).await;
    let whole = library.capture(true).await;
    let unrelated = library.capture(false).await;
    for capture in [&words, &whole, &unrelated] {
        std::fs::write(capture.folder.join(".DS_Store"), b"view settings").unwrap();
    }

    for (kind, capture) in [("delete-transcript", &words), ("delete-recording", &whole)] {
        let metadata = capture.folder.join(".DS_Store");
        let before = file_stamp(&metadata);
        let review = library.review(kind, &capture.id);
        assert_eq!(review["status"], "reviewed", "{review}");
        let (code, receipt) = library.decide(kind, "confirm", &capture.id, &review);
        assert_eq!(code, 0, "{receipt}");
        assert_eq!(receipt["data"]["status"], "deleted", "{receipt}");
        assert_eq!(file_stamp(&metadata), before, "{kind}");
        assert_eq!(std::fs::read(&metadata).unwrap(), b"view settings");
    }

    // Deleting a transcript keeps its audio; deleting a recording removes it.
    let kept = library.store.detail(&words.id).await.unwrap().unwrap();
    assert!(kept.segments.is_empty());
    assert!(words.audio.iter().all(|file| file.exists()));
    // Both erase the reviewed capture sidecar; that is unchanged.
    assert!(!words.folder.join("session.json").exists());
    assert!(library.store.detail(&whole.id).await.unwrap().is_none());
    assert!(whole.audio.iter().all(|file| !file.exists()));
    assert!(!whole.folder.join("session.json").exists());
    assert!(unrelated.audio.iter().all(|file| file.exists()));
    assert!(unrelated.folder.join("session.json").exists());
}

#[tokio::test]
async fn only_an_ordinary_exact_finder_file_is_ignored() {
    use std::os::unix::fs::symlink;
    let library = FinderLibrary::new().await;
    let capture = library.capture(false).await;
    let outside = library.root.parent().unwrap().join("outside");
    std::fs::write(&outside, b"outside bytes").unwrap();
    let at = |name: &str| capture.folder.join(name);
    let clear = || {
        for entry in std::fs::read_dir(&capture.folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            if name == "session.json" || name.ends_with(".caf") {
                continue;
            }
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                std::fs::remove_dir(path).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
    };

    for case in [
        "ordinary",
        ".ds_store",
        ".DS_STORE",
        "._.DS_Store",
        ".DS_Store ",
        "notes.txt",
        "beside an unknown name",
        "symbolic link",
        "dangling link",
        "hard link",
        "directory",
        "named pipe",
    ] {
        clear();
        match case {
            "ordinary" => std::fs::write(at(".DS_Store"), b"view settings").unwrap(),
            "beside an unknown name" => {
                std::fs::write(at(".DS_Store"), b"view settings").unwrap();
                std::fs::write(at("notes.txt"), b"unknown").unwrap();
            }
            "symbolic link" => symlink(&outside, at(".DS_Store")).unwrap(),
            "dangling link" => symlink(outside.with_extension("gone"), at(".DS_Store")).unwrap(),
            "hard link" => std::fs::hard_link(&outside, at(".DS_Store")).unwrap(),
            "directory" => std::fs::create_dir(at(".DS_Store")).unwrap(),
            "named pipe" => assert!(
                Command::new("/usr/bin/mkfifo")
                    .arg(at(".DS_Store"))
                    .status()
                    .unwrap()
                    .success()
            ),
            name => std::fs::write(at(name), b"unknown").unwrap(),
        }
        let inert = case == "ordinary";
        assert_eq!(
            library.unrecognized(&capture.id).await,
            (!inert, !inert),
            "{case}"
        );
        for kind in ["delete-transcript", "delete-recording"] {
            let review = library.review(kind, &capture.id);
            let expected = if inert { "reviewed" } else { "blocked" };
            assert_eq!(review["status"], expected, "{case} {kind}: {review}");
            if inert {
                assert_eq!(library.decide(kind, "cancel", &capture.id, &review).0, 0);
            }
        }
        assert_eq!(std::fs::read(&outside).unwrap(), b"outside bytes", "{case}");
    }
}

#[tokio::test]
async fn later_unsafe_changes_stop_a_reviewed_deletion() {
    use jesinia_application::LibraryQueries;
    use std::os::unix::fs::symlink;
    let library = FinderLibrary::new().await;
    for kind in ["delete-transcript", "delete-recording"] {
        for change in [
            // Leaves the folder's own times alone.
            "gains a link",
            "becomes a link",
            "unknown name appears",
            // Not unsafe, but the folder changed after the review.
            "first appears",
        ] {
            let capture = library.capture(false).await;
            let metadata = capture.folder.join(".DS_Store");
            if change != "first appears" {
                std::fs::write(&metadata, b"view settings").unwrap();
            }
            let review = library.review(kind, &capture.id);
            assert_eq!(review["status"], "reviewed", "{change}: {review}");
            let extra = library.root.parent().unwrap().join(&capture.id);
            match change {
                "gains a link" => std::fs::hard_link(&metadata, &extra).unwrap(),
                "becomes a link" => {
                    std::fs::write(&extra, b"outside").unwrap();
                    std::fs::remove_file(&metadata).unwrap();
                    symlink(&extra, &metadata).unwrap();
                }
                "unknown name appears" => {
                    std::fs::write(capture.folder.join("notes.txt"), b"unknown").unwrap()
                }
                _ => std::fs::write(&metadata, b"view settings").unwrap(),
            }
            let (code, refused) = library.decide(kind, "confirm", &capture.id, &review);
            let applied = code == 0 && refused["data"]["status"] == "deleted";
            assert!(!applied, "{kind} {change}: {refused}");
            let detail = library.store.detail(&capture.id).await.unwrap().unwrap();
            assert_eq!(detail.tracks.len(), 1);
            assert!(capture.audio[0].exists() && capture.folder.join("session.json").exists());
            assert_eq!(library.decide(kind, "cancel", &capture.id, &review).0, 0);
        }
    }

    // Finder rewriting its own file changes nothing that was reviewed.
    let capture = library.capture(false).await;
    let metadata = capture.folder.join(".DS_Store");
    std::fs::write(&metadata, b"view settings").unwrap();
    let review = library.review("delete-recording", &capture.id);
    std::fs::write(&metadata, b"different view settings").unwrap();
    let (code, receipt) = library.decide("delete-recording", "confirm", &capture.id, &review);
    assert_eq!(code, 0, "{receipt}");
    assert_eq!(
        std::fs::read(&metadata).unwrap(),
        b"different view settings"
    );
}

#[tokio::test]
async fn delete_recording_cli_retires_both_orders_of_individual_removal() {
    use jesinia_application::LibraryQueries;
    use recording_audio_fixture::seed;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let database = root.join("jesinia.db");
    let store = jesinia_database::SqliteStore::new(
        jesinia_database::open_existing(&database).await.unwrap(),
    );
    std::fs::write(root.join("capture.lock"), []).unwrap();
    let meeting = seed(&store, &root, "meeting", false, None).await;
    let dictation = seed(&store, &root, "dictation", false, None).await;
    let unrelated = seed(&store, &root, "meeting", false, None).await;
    let external_file = root.join("fixture-external-audio.caf");
    let external = seed(&store, &root, "meeting", false, Some(&external_file)).await;
    let external_bytes = std::fs::read(&external_file).unwrap();
    let ok = |(code, envelope): (i32, Value)| {
        assert_eq!(code, 0, "{envelope}");
        envelope["data"].clone()
    };
    let invoke = |kind: &str, args: &[&str]| {
        let mut cmd = vec!["storage", kind];
        cmd.extend_from_slice(args);
        run(&root, &cmd)
    };
    let deletion = |kind: &str, verb: &str, id: &str, review: &Value, revision: &str| {
        let mut args = vec![
            verb,
            id,
            "--review-id",
            review["review"]["id"].as_str().unwrap(),
            "--operation-id",
            review["operation_id"].as_str().unwrap(),
            "--expected-revision",
            revision,
        ];
        if verb == "confirm" {
            args.push("--confirm");
        }
        invoke(kind, &args)
    };
    let transcript = |id: &str| {
        let review = ok(invoke("delete-transcript", &["review", id]));
        assert_eq!(review["status"], "reviewed", "{review}");
        let done = ok(deletion("delete-transcript", "confirm", id, &review, "0"));
        assert_eq!(done["status"], "deleted");
    };
    let audio = |id: &str| {
        let review = ok(invoke("audio", &["review", id]));
        assert_eq!(review["state"], "reviewed", "{review}");
        let selection = &review["selection"];
        let plan = selection["plan_id"].as_str().unwrap();
        let policy = selection["revision"]["policy"]
            .as_u64()
            .unwrap()
            .to_string();
        let evidence = selection["revision"]["evidence"]
            .as_u64()
            .unwrap()
            .to_string();
        let done = ok(invoke(
            "audio",
            &[
                "confirm",
                plan,
                "--review-digest",
                selection["digest"].as_str().unwrap(),
                "--expected-policy-revision",
                &policy,
                "--expected-evidence-revision",
                &evidence,
                "--confirm",
            ],
        ));
        assert_eq!(done["phase"], "removed", "{done}");
        plan.to_owned()
    };

    assert_eq!(
        ok(invoke("delete-recording", &["review", &external.recording]))["status"],
        "blocked"
    );
    let protected = ok(invoke(
        "audio",
        &[
            "protect",
            &meeting.recording,
            "--keep-indefinitely",
            "true",
            "--expected-revision",
            "0",
        ],
    ));
    assert_eq!(
        ok(invoke("delete-recording", &["review", &meeting.recording]))["status"],
        "blocked"
    );
    let revision = protected["revision"].as_u64().unwrap().to_string();
    ok(invoke(
        "audio",
        &[
            "protect",
            &meeting.recording,
            "--keep-indefinitely",
            "false",
            "--expected-revision",
            &revision,
        ],
    ));
    transcript(&meeting.recording);
    let a_plan = audio(&meeting.recording);
    let b_plan = audio(&dictation.recording);
    transcript(&dictation.recording);

    for (fixture, audio_plan) in [(&meeting, a_plan), (&dictation, b_plan)] {
        let id = fixture.recording.as_str();
        let review = ok(invoke("delete-recording", &["review", id]));
        assert_eq!(review["status"], "reviewed", "{review}");
        assert_ne!(
            deletion("delete-recording", "confirm", id, &review, "1").0,
            0
        );
        assert!(store.detail(id).await.unwrap().is_some());
        ok(run(
            &root,
            &["meetings", "rename", id, "Changed after the review"],
        ));
        assert_ne!(
            deletion("delete-recording", "confirm", id, &review, "0").0,
            0
        );
        assert!(store.detail(id).await.unwrap().is_some());
        ok(deletion("delete-recording", "cancel", id, &review, "0"));
        assert_ne!(
            deletion("delete-recording", "confirm", id, &review, "0").0,
            0
        );
        let review = ok(invoke("delete-recording", &["review", id]));
        let receipt = ok(deletion("delete-recording", "confirm", id, &review, "0"));
        assert_eq!(receipt["status"], "deleted");
        assert_eq!(receipt["scope"], "whole_recording");
        assert_eq!(
            receipt,
            ok(deletion("delete-recording", "confirm", id, &review, "0"))
        );
        assert_ne!(invoke("audio", &["show", &audio_plan]).0, 0);
        assert_ne!(run(&root, &["meetings", "show", id]).0, 0);
        assert_ne!(run(&root, &["meetings", "export", id]).0, 0);
        let session = fixture.files[0]
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap();
        assert_ne!(
            run(&root, &["capture", "recover", "--session-id", session]).0,
            0
        );
    }
    assert_eq!(ok(run(&root, &["dictation", "history"])), json!([]));
    assert!(store.detail(&unrelated.recording).await.unwrap().is_some());
    assert!(unrelated.files[0].exists());
    assert_eq!(std::fs::read(&external_file).unwrap(), external_bytes);
    assert!(store.detail(&external.recording).await.unwrap().is_some());
}

#[tokio::test]
async fn automatic_retention_cli_requires_opt_in_and_retires_only_due_content() {
    use conversation_playback_fixture::sink;
    use jesinia_application::storage::content::audio_workflow::AudioReviewSelection;
    use recording_audio_fixture::{WORDS, seed_retention, stop_after_first_move};
    use std::sync::Arc;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    assert_eq!(run(&root, &["db", "create"]).0, 0);
    assert_eq!(run(&root, &["db", "migrate"]).0, 0);
    let database = root.join("jesinia.db");
    let store = Arc::new(jesinia_database::SqliteStore::new(
        jesinia_database::open_existing(&database).await.unwrap(),
    ));
    std::fs::write(root.join("capture.lock"), []).unwrap();
    let meeting = seed_retention(&store, &root, "meeting").await;
    let dictation = seed_retention(&store, &root, "dictation").await;
    let failed = seed_retention(&store, &root, "failed-dictation").await;
    let protected = seed_retention(&store, &root, "meeting").await;
    let video = seed_retention(&store, &root, "youtube").await;
    // Automatic expiry erases an owned snapshot only with its transcript.
    let snapshot =
        |source: &recording_audio_fixture::AudioFixture| source.files[0].with_file_name(SNAPSHOT);
    for source in [&meeting, &dictation, &protected] {
        let folder = source.files[0].parent().unwrap();
        std::fs::write(snapshot(source), snapshot_bytes(folder, "")).unwrap();
    }
    let manual = seed_retention(&store, &root, "youtube").await;
    let ok = |(code, payload): (i32, Value)| {
        assert_eq!(code, 0, "{payload}");
        payload["data"].clone()
    };
    let automatic = |args: &[&str]| {
        let mut command = vec!["storage", "content", "automatic"];
        command.extend_from_slice(args);
        run(&root, &command)
    };
    assert_eq!(ok(automatic(&["run"]))["examined"], 0);
    let manual_plan = ok(run(
        &root,
        &["storage", "audio", "review", &manual.recording],
    ));
    let manual_plan: AudioReviewSelection =
        serde_json::from_value(manual_plan["selection"].clone()).unwrap();
    stop_after_first_move(store.clone(), &root, &manual_plan).await;
    let rules = root.join("retention-fixture.json");
    std::fs::write(&rules, json!({
        "defaults":{"audio":{"rule":"after_successful_outcome"},"transcript":{"rule":"keep_indefinitely"}},
        "meeting":{"audio":{"rule":"keep_indefinitely"},"transcript":{"rule":"after_age","days":1}},
        "dictation":{"audio":{"rule":"keep_indefinitely"},"transcript":{"rule":"after_age","days":1}}
    }).to_string()).unwrap();
    ok(run(
        &root,
        &[
            "storage",
            "content",
            "set-policy",
            "--expected-revision",
            "0",
            "--policy-file",
            rules.to_str().unwrap(),
        ],
    ));
    assert_eq!(ok(automatic(&["run"]))["examined"], 0);
    let preview = || ok(run(&root, &["storage", "content", "preview"]));
    let enable = |preview: &Value| {
        let policy = preview["revision"]["policy"].as_u64().unwrap().to_string();
        let evidence = preview["revision"]["evidence"]
            .as_u64()
            .unwrap()
            .to_string();
        automatic(&[
            "enable",
            "--policy-revision",
            &policy,
            "--evidence-revision",
            &evidence,
            "--confirm",
        ])
    };
    let stale = preview();
    let revision = stale["revision"]["policy"].as_u64().unwrap().to_string();
    ok(run(
        &root,
        &[
            "storage",
            "audio",
            "protect",
            &protected.recording,
            "--keep-indefinitely",
            "true",
            "--expected-revision",
            &revision,
        ],
    ));
    assert_ne!(enable(&stale).0, 0);
    for source in [&meeting, &dictation, &failed, &protected, &video] {
        assert!(source.files[0].exists());
    }
    assert_eq!(ok(enable(&preview()))["enabled"], true);
    let first = ok(automatic(&["run"]));
    assert_eq!(first["examined"], 4, "{first}");
    let next = first["next"].as_str().unwrap();
    let last = ok(automatic(&["run", "--after", next]));
    assert_eq!(last["examined"], 2, "{last}");
    assert_eq!(
        ok(run(
            &root,
            &["storage", "audio", "show", &manual_plan.plan_id]
        ))["phase"],
        "staging"
    );
    for (fixture, removed) in [
        (&meeting, true),
        (&dictation, true),
        (&failed, false),
        (&protected, false),
        (&video, false),
    ] {
        let detail = ok(run(&root, &["meetings", "show", &fixture.recording]));
        assert_eq!(
            detail["segments"].as_array().unwrap().is_empty(),
            removed,
            "{first} {last}"
        );
    }
    assert!(!snapshot(&meeting).exists(), "{first} {last}");
    assert!(!snapshot(&dictation).exists(), "{first} {last}");
    assert!(snapshot(&protected).exists(), "{first} {last}");
    assert!(!video.files[0].exists(), "{first} {last}");
    for fixture in [&meeting, &dictation, &failed, &protected] {
        assert!(fixture.files[0].exists());
    }
    let searchable = ok(run(&root, &["meetings", "list", "--search", WORDS]));
    assert!(
        searchable
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == video.recording)
    );
    let bridge = sink(&root);
    let playback = Command::new(env!("CARGO_BIN_EXE_jesinia"))
        .arg("--data-root")
        .arg(&root)
        .args([
            "meetings",
            "play",
            &dictation.recording,
            "--duration-ms",
            "500",
        ])
        .env("JESINIA_NATIVE_BRIDGE", bridge)
        .output()
        .unwrap();
    assert!(
        playback.status.success(),
        "{}",
        String::from_utf8_lossy(&playback.stdout)
    );
    assert!(std::fs::metadata(root.join("heard.pcm")).unwrap().len() > 0);
    // Return through a new CLI process and explicitly delete the meeting
    // after automatic text expiry. Dictation audio and YouTube Current survive.
    let review = ok(run(
        &root,
        &["storage", "delete-recording", "review", &meeting.recording],
    ));
    assert_eq!(review["status"], "reviewed", "{review}");
    let confirm = [
        "storage",
        "delete-recording",
        "confirm",
        &meeting.recording,
        "--review-id",
        review["review"]["id"].as_str().unwrap(),
        "--operation-id",
        review["operation_id"].as_str().unwrap(),
        "--expected-revision",
        "0",
        "--confirm",
    ];
    let receipt = ok(run(&root, &confirm));
    assert_eq!(receipt["status"], "deleted");
    assert_eq!(ok(run(&root, &confirm)), receipt);
    assert!(!meeting.files[0].exists());
    assert!(dictation.files[0].exists());
    assert!(protected.files[0].exists());
    assert_ne!(run(&root, &["meetings", "show", &meeting.recording]).0, 0);
    ok(automatic(&["disable"]));
    assert_eq!(ok(automatic(&["run"]))["examined"], 0);
}

/// Line 1 as the future writer must write it, followed by synthetic lines.
fn snapshot_bytes(folder: &std::path::Path, body: &str) -> Vec<u8> {
    use jesinia_application::{
        capture::CaptureSessionId, transcript_snapshot::transcript_snapshot_header,
    };
    let session = folder.file_name().unwrap().to_str().unwrap();
    let session = CaptureSessionId::parse(session).unwrap();
    format!("{}{body}", transcript_snapshot_header(&session)).into_bytes()
}

const SNAPSHOT: &str = "current-transcript.jsonl";
const SNAPSHOT_TEMP: &str = "current-transcript.jsonl.tmp";

#[tokio::test]
async fn owned_transcript_snapshots_are_removed_with_their_transcript() {
    use jesinia_application::LibraryQueries;
    let library = FinderLibrary::new().await;
    let words = library.capture(true).await;
    let whole = library.capture(true).await;
    let unrelated = library.capture(false).await;
    // Longer than the capture sidecar read limit, and cut off mid-line.
    let long = format!(
        "{}{{\"text\":\"half",
        "{\"text\":\"word\"}\n".repeat(90_000)
    );
    let write = |folder: &std::path::Path, name: &str| {
        std::fs::write(folder.join(name), snapshot_bytes(folder, &long)).unwrap();
    };
    for capture in [&words, &whole, &unrelated] {
        write(&capture.folder, SNAPSHOT);
        write(&capture.folder, SNAPSHOT_TEMP);
        assert_eq!(library.unrecognized(&capture.id).await, (false, false));
    }
    let gone = |folder: &std::path::Path| {
        !folder.join(SNAPSHOT).exists() && !folder.join(SNAPSHOT_TEMP).exists()
    };
    let delete = |kind: &str, id: &str| {
        let review = library.review(kind, id);
        assert_eq!(review["status"], "reviewed", "{review}");
        let (code, receipt) = library.decide(kind, "confirm", id, &review);
        assert_eq!(code, 0, "{receipt}");
        assert_eq!(receipt["data"]["status"], "deleted", "{receipt}");
        // A repeated confirmation returns the same receipt.
        assert_eq!(library.decide(kind, "confirm", id, &review).1, receipt);
    };

    delete("delete-transcript", &words.id);
    assert!(gone(&words.folder));
    assert!(words.audio.iter().all(|file| file.exists()));
    assert!(!words.folder.join("session.json").exists());
    let kept = library.store.detail(&words.id).await.unwrap().unwrap();
    assert!(kept.segments.is_empty());

    // The sidecars are gone now. The header alone still proves ownership.
    write(&words.folder, SNAPSHOT);
    delete("delete-recording", &words.id);
    assert!(gone(&words.folder));
    delete("delete-recording", &whole.id);
    assert!(gone(&whole.folder));
    assert!(whole.audio.iter().all(|file| !file.exists()));

    assert!(!gone(&unrelated.folder));
    assert_eq!(
        std::fs::read(unrelated.folder.join(SNAPSHOT)).unwrap(),
        snapshot_bytes(&unrelated.folder, &long)
    );
}

#[tokio::test]
async fn a_reserved_snapshot_name_alone_never_authorizes_removal() {
    use std::os::unix::fs::symlink;
    let library = FinderLibrary::new().await;
    let capture = library.capture(false).await;
    let other = library.capture(false).await;
    let outside = library.root.parent().unwrap().join("outside");
    let owned = snapshot_bytes(&capture.folder, "{\"text\":\"word\"}\n");
    for name in [SNAPSHOT, SNAPSHOT_TEMP] {
        let path = capture.folder.join(name);
        for case in [
            "user file",
            "another recording",
            "newer version",
            "zeroed",
            "symbolic link",
            "hard link",
            "directory",
        ] {
            std::fs::write(&outside, &owned).unwrap();
            match case {
                "user file" => std::fs::write(&path, b"my own notes\n").unwrap(),
                "another recording" => {
                    std::fs::write(&path, snapshot_bytes(&other.folder, "")).unwrap()
                }
                "newer version" => std::fs::write(
                    &path,
                    String::from_utf8(owned.clone())
                        .unwrap()
                        .replace("\"version\":1", "\"version\":2"),
                )
                .unwrap(),
                "zeroed" => std::fs::write(&path, [0; 64]).unwrap(),
                "symbolic link" => symlink(&outside, &path).unwrap(),
                "hard link" => std::fs::hard_link(&outside, &path).unwrap(),
                _ => std::fs::create_dir(&path).unwrap(),
            }
            let before = file_stamp(&path);
            assert_eq!(
                library.unrecognized(&capture.id).await,
                (true, true),
                "{name} {case}"
            );
            for kind in ["delete-transcript", "delete-recording"] {
                let review = library.review(kind, &capture.id);
                assert_eq!(review["status"], "blocked", "{name} {case}: {review}");
            }
            assert_eq!(file_stamp(&path), before, "{name} {case}");
            assert_eq!(std::fs::read(&outside).unwrap(), owned, "{name} {case}");
            if case == "directory" {
                std::fs::remove_dir(&path).unwrap();
            } else {
                std::fs::remove_file(&path).unwrap();
            }
        }
    }
    // An empty or half-written published file is never something we leave.
    std::fs::write(capture.folder.join(SNAPSHOT), []).unwrap();
    assert_eq!(library.unrecognized(&capture.id).await, (true, true));
}

#[tokio::test]
async fn a_temporary_snapshot_cut_off_before_its_header_is_left_alone() {
    let library = FinderLibrary::new().await;
    for kind in ["delete-transcript", "delete-recording"] {
        for written in [0, 1, 40] {
            let capture = library.capture(false).await;
            let temporary = capture.folder.join(SNAPSHOT_TEMP);
            let header = snapshot_bytes(&capture.folder, "");
            std::fs::write(&temporary, &header[..written]).unwrap();
            std::fs::write(capture.folder.join(SNAPSHOT), &header).unwrap();
            assert_eq!(library.unrecognized(&capture.id).await, (false, false));
            let before = file_stamp(&temporary);
            let review = library.review(kind, &capture.id);
            assert_eq!(review["status"], "reviewed", "{written}: {review}");
            let (code, receipt) = library.decide(kind, "confirm", &capture.id, &review);
            assert_eq!(code, 0, "{receipt}");
            assert_eq!(receipt["data"]["status"], "deleted", "{receipt}");
            assert!(!capture.folder.join(SNAPSHOT).exists());
            assert_eq!(file_stamp(&temporary), before, "{kind} {written}");
        }
    }
}

#[tokio::test]
async fn a_snapshot_changed_after_review_stops_the_reviewed_deletion() {
    let library = FinderLibrary::new().await;
    for kind in ["delete-transcript", "delete-recording"] {
        for change in [
            "appears",
            "grows",
            "is replaced",
            "is removed",
            "temporary file gets content",
        ] {
            let capture = library.capture(false).await;
            let published = capture.folder.join(SNAPSHOT);
            let temporary = capture.folder.join(SNAPSHOT_TEMP);
            let owned = snapshot_bytes(&capture.folder, "{\"text\":\"first\"}\n");
            match change {
                "appears" => {}
                "temporary file gets content" => std::fs::write(&temporary, []).unwrap(),
                _ => std::fs::write(&published, &owned).unwrap(),
            }
            let review = library.review(kind, &capture.id);
            assert_eq!(review["status"], "reviewed", "{change}: {review}");
            match change {
                "appears" => std::fs::write(&published, &owned).unwrap(),
                // In place, so only the file's own evidence moves.
                "grows" => std::io::Write::write_all(
                    &mut std::fs::OpenOptions::new()
                        .append(true)
                        .open(&published)
                        .unwrap(),
                    b"{\"text\":\"later\"}\n",
                )
                .unwrap(),
                "is replaced" => {
                    std::fs::remove_file(&published).unwrap();
                    std::fs::write(&published, b"my own notes\n").unwrap();
                }
                "is removed" => std::fs::remove_file(&published).unwrap(),
                _ => std::fs::write(&temporary, &owned).unwrap(),
            }
            let current = (
                std::fs::read(&published).ok(),
                std::fs::read(&temporary).ok(),
            );
            let (code, refused) = library.decide(kind, "confirm", &capture.id, &review);
            let applied = code == 0 && refused["data"]["status"] == "deleted";
            assert!(!applied, "{kind} {change}: {refused}");
            assert_eq!(
                current,
                (
                    std::fs::read(&published).ok(),
                    std::fs::read(&temporary).ok()
                )
            );
            assert!(capture.audio[0].exists() && capture.folder.join("session.json").exists());
            assert_eq!(library.decide(kind, "cancel", &capture.id, &review).0, 0);
            // A fresh review sees the folder as it now is.
            let again = library.review(kind, &capture.id);
            let expected = if change == "is replaced" {
                "blocked"
            } else {
                "reviewed"
            };
            assert_eq!(again["status"], expected, "{kind} {change}: {again}");
            if expected == "reviewed" {
                assert_eq!(library.decide(kind, "cancel", &capture.id, &again).0, 0);
            }
        }
    }
}

#[tokio::test]
async fn a_published_transcript_snapshot_is_removed_by_later_deletion() {
    use jesinia_application::{
        capture::CaptureSessionId, recording_folder::FolderIdentity, transcript_snapshot::*,
    };
    use std::os::unix::fs::MetadataExt;
    let library = FinderLibrary::new().await;
    let writer =
        jesinia_infrastructure::native::LocalTranscriptSnapshots::new(library.root.clone());
    for kind in ["delete-transcript", "delete-recording"] {
        let capture = library.capture(true).await;
        let info = std::fs::metadata(&capture.folder).unwrap();
        let name = capture.folder.file_name().unwrap().to_str().unwrap();
        let target = TranscriptSnapshotTarget {
            session: CaptureSessionId::parse(name).unwrap(),
            folder: FolderIdentity {
                device: info.dev(),
                inode: info.ino(),
            },
        };
        // Twice, so the second replaces the first.
        for body in ["{\"text\":\"one\"}\n", "{\"text\":\"two\"}\n"] {
            let staged = writer.stage(target.clone(), body.into()).await.unwrap();
            staged.publish().await.unwrap();
        }
        assert_eq!(library.unrecognized(&capture.id).await, (false, false));
        let review = library.review(kind, &capture.id);
        assert_eq!(review["status"], "reviewed", "{review}");
        let (code, receipt) = library.decide(kind, "confirm", &capture.id, &review);
        assert_eq!(code, 0, "{receipt}");
        assert_eq!(receipt["data"]["status"], "deleted", "{receipt}");
        assert!(!capture.folder.join(SNAPSHOT).exists());
        assert!(!capture.folder.join(SNAPSHOT_TEMP).exists());
        for audio in &capture.audio {
            assert_eq!(audio.exists(), kind == "delete-transcript");
        }
    }
}

fn snapshot_access(
    library: &FinderLibrary,
    files: std::sync::Arc<dyn jesinia_application::transcript_snapshot::TranscriptSnapshotFiles>,
) -> jesinia_application::transcript_snapshot::PrepareRecordingFolderService {
    use jesinia_application::{
        LibraryService, recording_folder::RecordingFolderService,
        transcript_snapshot::PrepareRecordingFolderService,
    };
    use jesinia_infrastructure::{
        artifacts::MacParakeetArtifacts, native::LocalRecordingFolders,
        recording_work::LocalRecordingWorkOwnership,
    };
    use std::sync::Arc;
    let store = &library.store;
    PrepareRecordingFolderService::new(
        Arc::new(RecordingFolderService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            Arc::new(LocalRecordingFolders::new(library.root.clone())),
        )),
        LibraryService::new(store.clone(), store.clone(), Arc::new(MacParakeetArtifacts)),
        store.clone(),
        store.clone(),
        files,
        Arc::new(LocalRecordingWorkOwnership::new(
            &library.root.join("jesinia.db"),
        )),
    )
}

#[tokio::test]
async fn explicit_folder_access_snapshots_corrected_current() {
    use jesinia_application::{
        LibraryQueries, speakers::SpeakerWrites, transcript_snapshot::FolderTranscript,
    };
    use jesinia_infrastructure::native::LocalTranscriptSnapshots;
    use std::{fs, sync::Arc};
    let library = FinderLibrary::new().await;
    let capture = library.capture(false).await;
    let path = capture.folder.join(SNAPSHOT);
    let sidecar = capture.folder.join("session.json");
    let original = fs::read(&sidecar).unwrap();
    let audio = fs::read(&capture.audio[0]).unwrap();
    let detail = library.store.detail(&capture.id).await.unwrap().unwrap();
    use jesinia_application::{RecordingSource, capture::CaptureRecoveryFiles, transcripts::*};
    use jesinia_infrastructure::{artifacts::MacParakeetArtifacts, native::NativeBridge};
    let mut preview_run = detail.runs[0].clone();
    preview_run.id = jesinia_application::new_id();
    preview_run.status = "running".into();
    preview_run.completed_at = None;
    let configuration = preview_run.configuration.as_object_mut().unwrap();
    configuration.remove(TRANSCRIPT_CANDIDATE_KEY);
    configuration.remove("transcript_initialization");
    let track = detail.tracks[0].id.clone();
    let selection = library
        .store
        .transcript_selection(&capture.id)
        .await
        .unwrap()
        .unwrap();
    let candidate = library
        .store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: capture.id.clone(),
            expected_revision: selection.revision,
            track_ids: vec![track.clone()],
            model: preview_run.model.clone(),
            model_revision: preview_run.model_revision.clone(),
        })
        .await
        .unwrap();
    let owner = CandidateRunOwner {
        candidate_id: candidate.id,
        track_id: track,
    };
    let mut preview_run = library
        .store
        .start_candidate_run(&owner, &preview_run, None)
        .await
        .unwrap();
    preview_run.status = "completed".into();
    preview_run.completed_at = Some("2026-01-01T00:00:01Z".into());
    let mut preview = detail.segments[0].clone();
    preview.id = jesinia_application::new_id();
    preview.run_id = preview_run.id.clone();
    preview.text = "Preview-only text".into();
    library
        .store
        .finish_candidate_run(&owner, &preview_run, &[preview])
        .await
        .unwrap();
    let legacy_sidecar = capture.folder.join("transcript.json");
    let legacy_bytes =
        br#"{"transcriptSegments":[{"text":"Original sidecar text","startMs":0,"endMs":500}]}"#;
    fs::write(&legacy_sidecar, legacy_bytes).unwrap();
    let imported_before = MacParakeetArtifacts
        .discover(&capture.folder)
        .await
        .unwrap();
    assert_eq!(
        imported_before.recordings[0].segments[0].text,
        "Original sidecar text"
    );
    let bridge = NativeBridge::new(library.root.join("unused-helper"), library.root.clone());
    let recovery = bridge.read_access().await.unwrap().unwrap();
    let session = bridge.session_id_for_directory(&capture.folder).unwrap();
    let recovered_before = recovery.inspect(&session).unwrap().unwrap();

    assert!(!path.exists());
    assert!(
        library
            .store
            .correct(
                &jesinia_domain::Correction {
                    batch: None,
                    id: jesinia_application::new_id(),
                    segment_id: detail.segments[0].id.clone(),
                    action: "unknown".into(),
                    profile_id: None,
                    replacement_text: Some("Corrected synthetic turn".into()),
                    created_at: "2026-01-01T00:00:01Z".into(),
                },
                0,
                None
            )
            .await
            .unwrap()
    );
    assert!(!path.exists());
    let service = snapshot_access(
        &library,
        Arc::new(LocalTranscriptSnapshots::new(library.root.clone())),
    );
    let prepared = service.prepare(&capture.id).await.unwrap();
    assert_eq!(prepared.transcript, FolderTranscript::Snapshot);
    assert_eq!(prepared.recording.folder.path, capture.folder);
    let snapshot = fs::read_to_string(path).unwrap();
    let lines: Vec<Value> = snapshot
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[1]["title"], "Saved meeting title");
    assert_eq!(lines[1]["recorded_at"], "2026-01-01T00:00:00Z");
    assert_eq!(lines[1]["correction_sequence"], 1);
    assert_eq!(lines[2]["text"], "Corrected synthetic turn");
    assert_eq!(lines[2]["speaker"], "Unknown");
    assert!(!snapshot.contains(library.root.to_str().unwrap()));
    assert!(!snapshot.contains("Preview-only text"));
    assert!(!snapshot.contains("Original sidecar text"));
    assert_eq!(fs::read(&legacy_sidecar).unwrap(), legacy_bytes);
    let imported_after = MacParakeetArtifacts
        .discover(&capture.folder)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(imported_before).unwrap(),
        serde_json::to_value(imported_after).unwrap()
    );
    assert_eq!(
        serde_json::to_value(recovered_before).unwrap(),
        serde_json::to_value(recovery.inspect(&session).unwrap().unwrap()).unwrap(),
    );
    assert!(
        library
            .store
            .correct(
                &jesinia_domain::Correction {
                    batch: None,
                    id: jesinia_application::new_id(),
                    segment_id: detail.segments[0].id.clone(),
                    action: "text".into(),
                    profile_id: None,
                    replacement_text: Some(" ".into()),
                    created_at: "2026-01-01T00:00:02Z".into(),
                },
                1,
                None
            )
            .await
            .unwrap()
    );
    assert_eq!(
        service.prepare(&capture.id).await.unwrap().transcript,
        FolderTranscript::NoText
    );
    let marker = fs::read_to_string(capture.folder.join(SNAPSHOT)).unwrap();
    assert_eq!(marker.lines().count(), 2);
    assert!(marker.contains(r#""no_text""#));
    assert!(!marker.contains("Corrected synthetic turn"));

    assert_eq!(fs::read(sidecar).unwrap(), original);
    assert_eq!(fs::read(&capture.audio[0]).unwrap(), audio);
}

struct GatedSnapshot {
    native: jesinia_infrastructure::native::LocalTranscriptSnapshots,
    staged: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl jesinia_application::transcript_snapshot::TranscriptSnapshotFiles for GatedSnapshot {
    async fn stage(
        &self,
        target: jesinia_application::transcript_snapshot::TranscriptSnapshotTarget,
        body: Vec<u8>,
    ) -> Result<
        Box<dyn jesinia_application::transcript_snapshot::StagedTranscriptSnapshot>,
        jesinia_application::transcript_snapshot::TranscriptSnapshotFileError,
    > {
        let staged = self.native.stage(target, body).await?;
        self.staged.notify_one();
        self.resume.notified().await;
        Ok(staged)
    }
}

#[tokio::test]
async fn snapshot_access_holds_removal_out_and_rejects_stale_or_cancelled_work() {
    use jesinia_application::{
        LibraryQueries, LibraryWrites,
        recording_work::{RecordingWorkAccess, RecordingWorkOwnership},
        speakers::SpeakerWrites,
        transcript_snapshot::PrepareRecordingFolderError,
    };
    use jesinia_infrastructure::{
        native::LocalTranscriptSnapshots, recording_work::LocalRecordingWorkOwnership,
    };
    use std::sync::Arc;
    for change in ["rename", "correction", "cancel"] {
        let library = FinderLibrary::new().await;
        let capture = library.capture(false).await;
        let files = Arc::new(GatedSnapshot {
            native: LocalTranscriptSnapshots::new(library.root.clone()),
            staged: Default::default(),
            resume: Default::default(),
        });
        let service = snapshot_access(&library, files.clone());
        let id = capture.id.clone();
        let request = tokio::spawn(async move { service.prepare(&id).await });
        tokio::time::timeout(std::time::Duration::from_secs(5), files.staged.notified())
            .await
            .unwrap();
        let owner = LocalRecordingWorkOwnership::new(&library.root.join("jesinia.db"));
        assert!(
            owner
                .try_acquire(&capture.id, RecordingWorkAccess::Exclusive)
                .await
                .unwrap()
                .is_none()
        );
        if change == "cancel" {
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());
            assert!(
                owner
                    .try_acquire(&capture.id, RecordingWorkAccess::Exclusive)
                    .await
                    .unwrap()
                    .is_none()
            );
            files.resume.notify_one();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while owner
                    .try_acquire(&capture.id, RecordingWorkAccess::Exclusive)
                    .await
                    .unwrap()
                    .is_none()
                {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        } else {
            if change == "rename" {
                assert!(
                    library
                        .store
                        .rename(&capture.id, "Changed during staging")
                        .await
                        .unwrap()
                );
            } else {
                let detail = library.store.detail(&capture.id).await.unwrap().unwrap();
                assert!(
                    library
                        .store
                        .correct(
                            &jesinia_domain::Correction {
                                batch: None,
                                id: jesinia_application::new_id(),
                                segment_id: detail.segments[0].id.clone(),
                                action: "unknown".into(),
                                profile_id: None,
                                replacement_text: None,
                                created_at: "2026-01-01T00:00:01Z".into(),
                            },
                            0,
                            None
                        )
                        .await
                        .unwrap()
                );
            }
            files.resume.notify_one();
            assert!(matches!(
                request.await.unwrap(),
                Err(PrepareRecordingFolderError::Changed)
            ));
        }
        assert!(!capture.folder.join(SNAPSHOT).exists());
        assert!(!capture.folder.join(SNAPSHOT_TEMP).exists());
    }
}

#[tokio::test]
async fn snapshot_access_refuses_an_interrupted_prepared_deletion() {
    use jesinia_application::{
        recording_work::RecordingAdmissionError,
        storage::content::{
            inventory::ContentInventoryScope, removal::OwnedAudioScopeInspection, removal_review::*,
        },
        transcript_snapshot::PrepareRecordingFolderError,
    };
    use jesinia_infrastructure::{
        native::LocalTranscriptSnapshots,
        storage::{LocalExactOwnedFileInspection, LocalStorageInspection},
    };
    use std::sync::Arc;
    let library = FinderLibrary::new().await;
    let capture = library.capture(false).await;
    let database = library.root.join("jesinia.db");
    let review = library.review("delete-transcript", &capture.id);
    let scope = LocalStorageInspection {
        root: library.root.clone(),
        database: database.clone(),
    }
    .owned_audio_scope()
    .await
    .unwrap();
    let ownership = Arc::new(LocalExactOwnedFileInspection {
        root: library.root.clone(),
        database,
    });
    let removal = ContentRemovalReviewService::new(
        library.store.clone(),
        ContentRemovalReviewPlanner::new(library.store.clone(), ownership.clone()),
        ownership,
    );
    let selection = content_deletion_selection(
        capture.id.clone(),
        scope,
        review["review"]["id"].as_str().unwrap().parse().unwrap(),
        review["operation_id"].as_str().unwrap().parse().unwrap(),
        0,
        ContentInventoryScope::TranscriptOnly,
    );
    let at_ms = chrono::Utc::now().timestamp_millis();
    let result = removal
        .confirm(ConfirmContentRemovalInput {
            selection: selection.clone(),
            at_ms,
        })
        .await
        .unwrap();
    assert!(matches!(
        result,
        ConfirmContentRemovalOutcome::Authorized(_)
    ));
    let result = removal
        .prepare_execution(PrepareContentRemovalInput { selection, at_ms })
        .await
        .unwrap();
    assert!(matches!(result, PrepareContentRemovalOutcome::Prepared(_)));
    drop(removal);
    let service = snapshot_access(
        &library,
        Arc::new(LocalTranscriptSnapshots::new(library.root.clone())),
    );
    assert!(matches!(
        service.prepare(&capture.id).await,
        Err(PrepareRecordingFolderError::Admission(
            RecordingAdmissionError::Blocked
        ))
    ));
    assert!(!capture.folder.join(SNAPSHOT).exists());
    assert!(!capture.folder.join(SNAPSHOT_TEMP).exists());
    assert!(capture.audio[0].exists());
}

#[path = "fixtures/review_commands.rs"]
mod review_commands;
