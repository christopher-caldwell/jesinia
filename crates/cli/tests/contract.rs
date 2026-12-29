use serde_json::{Value, json};
use std::{path::Path, process::Command};
fn run(root: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_parakeet"))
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
        let pool = parakeet_database::open_existing(&root.join("parakeet.db"))
            .await
            .unwrap();
        let store = Arc::new(parakeet_database::SqliteStore::new(pool.clone()));
        let library = parakeet_application::LibraryService::new(
            store.clone(),
            store,
            Arc::new(parakeet_infrastructure::artifacts::MacParakeetArtifacts),
        );
        let document = parakeet_presentation::Document::new(library.show(id).await.unwrap());
        let index = document.matching("corrected")[0];
        assert_eq!(document.text(index), row["text"]);
        assert_eq!(document.segments[index].id, segment);
        library
            .rename(parakeet_application::RenameRecordingInput {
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
    assert!(xml.contains(
        "speaker=\"Fixture speaker\">Keep &lt;stage&gt; &amp; \"check\"\nNext</turn>"
    ));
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
    assert!(!root.join("parakeet.db.processing-leases").exists());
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
    assert!(!root.join("parakeet.db.processing-leases").exists());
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
    assert!(!root.join("parakeet.db.processing-leases").exists());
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
    use parakeet_application::{LibraryWrites, processing::RunWrites};
    use parakeet_domain::*;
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
    assert!(!root.join("parakeet.db.storage-access.lock").exists());
    let job = "11111111-1111-4111-8111-111111111111";
    let relative = format!("models/work/{job}/request.json");
    std::fs::create_dir_all(root.join(&relative).parent().unwrap()).unwrap();
    std::fs::write(root.join(&relative), b"CLI scratch fixture").unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let store = parakeet_database::SqliteStore::new(
            parakeet_database::open_existing(&root.join("parakeet.db"))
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
    let gate =
        parakeet_infrastructure::cleanup::StorageGate::for_database(&root.join("parakeet.db"))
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
        let request =
            parakeet_presentation::saved_meeting(
                &preferences,
                &json!({"devices": [{"uid": microphone}]}),
                "Test".into(),
                30,
            ).unwrap();
        assert_eq!(request.capture.microphone_uid.as_deref(), microphone);
        assert_eq!(request.capture.system_audio, system);
        assert!(request.transcribe_after_stop && request.analyze_speakers);
    }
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
        let output = Command::new(env!("CARGO_BIN_EXE_parakeet"))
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
