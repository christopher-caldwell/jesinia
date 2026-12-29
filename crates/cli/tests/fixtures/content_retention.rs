use super::run;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
#[path = "content_recordings.rs"]
mod content_recordings;
use content_recordings::{PRIVATE_TEXT, Seed, policy};
use parakeet_application::storage::content::{
    audio::ContentAudioService, evidence::*, preview::ContentPreviewService,
};
use parakeet_database::{SqliteStore, open_existing, open_read_only};
use parakeet_domain::storage::content::*;
use parakeet_infrastructure::storage::{LocalContentActivity, LocalStorageInspection};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

const NOW: i64 = 1_798_416_000_000;
const A: &str = "8f174101-6819-4a71-848f-b763460461ce";
const B: &str = "8f174101-6819-4a71-848f-b763460461cf";
const PRIVATE_PATH: &str = "synthetic-private-storage-root";

fn command(root: &Path, args: &[&str]) -> (i32, Value) {
    let mut full = vec!["storage", "content"];
    full.extend_from_slice(args);
    run(root, &full)
}

fn success((code, response): (i32, Value)) -> Value {
    assert_eq!(code, 0, "{response}");
    assert_eq!(response["ok"], true);
    let output = response.to_string();
    assert!(!output.contains(PRIVATE_PATH), "{output}");
    assert!(!output.contains(PRIVATE_TEXT), "{output}");
    response["data"].clone()
}

fn failure((code, response): (i32, Value), expected: i32, kind: &str) -> Value {
    assert_eq!(code, expected, "{response}");
    assert_eq!(response["ok"], false);
    assert_eq!(response["error"]["kind"], kind);
    assert!(response.get("data").is_none(), "{response}");
    assert!(response["retained_result"].is_null(), "{response}");
    let output = response.to_string();
    assert!(!output.contains(PRIVATE_PATH), "{output}");
    assert!(!output.contains(PRIVATE_TEXT), "{output}");
    response["error"].clone()
}

struct Library {
    directory: tempfile::TempDir,
    root: PathBuf,
    database: PathBuf,
    store: Arc<SqliteStore>,
}

impl Library {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap().join(PRIVATE_PATH);
        assert_eq!(run(&root, &["db", "create"]).0, 0);
        assert_eq!(run(&root, &["db", "migrate"]).0, 0);
        let database = root.join("parakeet.db");
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        Self {
            directory,
            root,
            database,
            store,
        }
    }

    fn file(&self, name: &str, policy: &ContentRetentionPolicy) -> PathBuf {
        let path = self.directory.path().join(name);
        fs::write(&path, serde_json::to_vec(policy).unwrap()).unwrap();
        path
    }

    async fn seed(&self, session: &str, alias: Option<&Path>) -> Seed {
        content_recordings::seed(&self.store, &self.root, session, alias).await
    }

    async fn enroll(&self, seed: &Seed) {
        content_recordings::enroll(&self.store, seed).await
    }

    async fn service_page(&self, selection: ContentPolicySelection) -> Value {
        let store = Arc::new(SqliteStore::new(
            open_read_only(&self.database).await.unwrap(),
        ));
        let service = ContentPreviewService::new(
            ContentFactsService::new(store.clone()),
            ContentAudioService::new(
                store.clone(),
                Arc::new(LocalStorageInspection {
                    root: self.root.clone(),
                    database: self.database.clone(),
                }),
            ),
            store,
            Arc::new(LocalContentActivity {
                root: self.root.clone(),
                database: self.database.clone(),
            }),
        );
        let page = service
            .page(ContentFactsPageInput {
                selection,
                now_ms: NOW,
                limit: 40,
                after: None,
                expected_revision: None,
            })
            .await
            .unwrap();
        assert!(page.next.is_none());
        let mut json = serde_json::to_value(page).unwrap();
        json.as_object_mut().unwrap().remove("next");
        json["next_cursor"] = Value::Null;
        json
    }
}

#[tokio::test]
async fn content_commands_are_discoverable_bounded_and_revision_checked() {
    let directory = tempfile::tempdir().unwrap();
    let absent = directory.path().join(PRIVATE_PATH);
    for args in [&["policy"][..], &["preview"][..]] {
        failure(command(&absent, args), 1, "persistence");
        assert!(!absent.exists());
    }
    assert_eq!(run(&absent, &["db", "create"]).0, 0);
    let before = fs::read(absent.join("parakeet.db")).unwrap();
    failure(command(&absent, &["preview"]), 1, "persistence");
    assert_eq!(fs::read(absent.join("parakeet.db")).unwrap(), before);

    let help = Command::new(env!("CARGO_BIN_EXE_parakeet"))
        .args(["storage", "content", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    for name in ["policy", "preview", "set-policy"] {
        assert!(help.contains(name), "{help}");
    }

    let library = Library::new().await;
    let initial = success(command(&library.root, &["policy"]));
    assert_eq!(initial["revision"], 0);
    assert_eq!(initial["policy"], json!(ContentRetentionPolicy::default()));
    let scratch = success(run(&library.root, &["storage", "policy"]));
    let mut overrides = policy();
    overrides.meeting.audio = Some(AudioRetentionRule::KeepIndefinitely);
    overrides.dictation.transcript = Some(TranscriptRetentionRule::KeepIndefinitely);
    let path = library.file("policy.json", &overrides);
    let path = path.to_str().unwrap();
    let hypothetical = success(command(&library.root, &["preview", "--policy-file", path]));
    assert_eq!(hypothetical["effective_policy"], json!(overrides));
    assert_eq!(success(command(&library.root, &["policy"])), initial);
    let saved = success(command(
        &library.root,
        &[
            "set-policy",
            "--policy-file",
            path,
            "--expected-revision",
            "0",
        ],
    ));
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["policy"], json!(overrides));
    assert_eq!(
        saved["policy"]["meeting"]["audio"]["rule"],
        "keep_indefinitely"
    );
    assert!(saved["policy"]["meeting"]["transcript"].is_null());
    assert!(saved["policy"]["dictation"]["audio"].is_null());
    assert_eq!(
        saved["policy"]["dictation"]["transcript"]["rule"],
        "keep_indefinitely"
    );
    failure(
        command(
            &library.root,
            &[
                "set-policy",
                "--policy-file",
                path,
                "--expected-revision",
                "0",
            ],
        ),
        5,
        "conflict",
    );
    let invalid = library.directory.path().join("bad-shape.json");
    for malformed in [
        json!({"defaults":{"audio":{"rule":"after_age","days":0},"transcript":{"rule":"keep_indefinitely"}},"meeting":{},"dictation":{}}),
        json!({"defaults":{"audio":{"rule":"keep_indefinitely"},"transcript":{"rule":"after_successful_outcome"}},"meeting":{},"dictation":{}}),
        json!({"defaults":{"audio":{"rule":"keep_indefinitely"},"transcript":{"rule":"keep_indefinitely"}},"meeting":{"typo":null},"dictation":{}}),
    ] {
        fs::write(&invalid, malformed.to_string()).unwrap();
        failure(
            command(
                &library.root,
                &[
                    "set-policy",
                    "--policy-file",
                    invalid.to_str().unwrap(),
                    "--expected-revision",
                    "1",
                ],
            ),
            2,
            "invalid_input",
        );
    }
    assert_eq!(success(command(&library.root, &["policy"])), saved);
    assert_eq!(success(run(&library.root, &["storage", "policy"])), scratch);
    assert!(!library.root.join("models").exists());
}

#[tokio::test]
async fn content_preview_matches_shared_service_and_reports_dependencies() {
    let library = Library::new().await;
    let seed = library.seed(A, None).await;
    let clock = NOW.to_string();
    let policy_path = library.file("hypothetical.json", &policy());
    let policy_path = policy_path.to_str().unwrap();
    let preview = |options: &[&str]| {
        let mut args = vec!["preview", "--at-ms", &clock];
        args.extend_from_slice(options);
        success(command(&library.root, &args))
    };

    let keep = preview(&[]);
    assert_eq!(keep["totals"]["audio_candidate_files"], 0);
    assert_eq!(keep["totals"]["transcript_candidate_recordings"], 0);
    let hypothetical = preview(&["--policy-file", policy_path]);
    assert_eq!(
        hypothetical,
        library
            .service_page(ContentPolicySelection::Hypothetical { policy: policy() })
            .await,
    );
    let metadata = fs::metadata(&seed.path).unwrap();
    assert_eq!(
        hypothetical["totals"],
        json!({
            "audio_candidate_files": 1,
            "audio_logical_bytes": metadata.len(),
            "audio_allocated_bytes": metadata.blocks() * 512,
            "transcript_candidate_recordings": 1,
            "transcript_current_logical_bytes": PRIVATE_TEXT.len(),
        })
    );
    assert_eq!(
        hypothetical["coverage"],
        json!({
            "more_recordings":false, "incomplete_audio":false,
            "incomplete_transcript":false, "estimate_overflow":false,
        })
    );
    assert_eq!(hypothetical["recordings"][0]["recording_id"], seed.id);
    assert_eq!(success(command(&library.root, &["policy"]))["revision"], 0);
    assert!(!library.root.join("playback").exists());
    assert!(!library.root.join("models").exists());

    success(command(
        &library.root,
        &[
            "set-policy",
            "--policy-file",
            policy_path,
            "--expected-revision",
            "0",
        ],
    ));
    let saved = preview(&[]);
    assert_eq!(
        saved,
        library.service_page(ContentPolicySelection::Saved).await
    );
    assert_eq!(saved["totals"], hypothetical["totals"]);

    let playback_dir = library.root.join("playback");
    fs::create_dir(&playback_dir).unwrap();
    let playback = fs::File::create(playback_dir.join(".source-use.lock")).unwrap();
    playback.lock_shared().unwrap();
    let playing = preview(&[]);
    assert_eq!(
        playing,
        library.service_page(ContentPolicySelection::Saved).await
    );
    assert_eq!(
        playing["recordings"][0]["audio"]["blockers"],
        json!(["active_playback"])
    );
    assert_eq!(playing["totals"]["audio_candidate_files"], 0);
    assert_eq!(playing["totals"]["transcript_candidate_recordings"], 1);
    drop(playback);

    library.enroll(&seed).await;
    let enrolled = preview(&[]);
    assert_eq!(
        enrolled,
        library.service_page(ContentPolicySelection::Saved).await
    );
    for kind in ["audio", "transcript"] {
        assert_eq!(
            enrolled["recordings"][0][kind]["blockers"],
            json!(["confirmed_enrollment"])
        );
    }
    assert_eq!(enrolled["totals"]["audio_candidate_files"], 0);
    assert_eq!(enrolled["totals"]["transcript_candidate_recordings"], 0);
}

#[tokio::test]
async fn content_preview_cursor_rejects_tampering_staleness_and_cross_page_aliases() {
    let library = Library::new().await;
    let source = library.seed(A, None).await;
    let alias = library.seed(B, Some(&source.path)).await;
    let clock = NOW.to_string();
    let policy_path = library.file("policy.json", &policy());
    let policy_path = policy_path.to_str().unwrap();
    let first_page = || {
        success(command(
            &library.root,
            &[
                "preview",
                "--limit",
                "1",
                "--at-ms",
                &clock,
                "--policy-file",
                policy_path,
            ],
        ))
    };
    let resume = |cursor: &str| command(&library.root, &["preview", "--cursor", cursor]);

    let first = first_page();
    assert_eq!(first["coverage"]["more_recordings"], true);
    assert_eq!(first["coverage"]["incomplete_transcript"], false);
    let cursor = first["next_cursor"].as_str().unwrap();
    assert_eq!(run(&library.root, &["db", "migrate"]).0, 0);
    let second = success(resume(cursor));
    assert_eq!(second["coverage"]["more_recordings"], false);
    assert!(second["next_cursor"].is_null());
    assert_eq!(second["evaluated_at_ms"], NOW);
    for key in ["revision", "selection", "effective_policy"] {
        assert_eq!(first[key], second[key]);
    }
    let mut expected = [&source, &alias];
    expected.sort_by_key(|seed| &seed.id);
    for (page, seed) in [&first, &second].into_iter().zip(expected) {
        assert_eq!(page["recordings"][0]["recording_id"], seed.id);
        assert_eq!(page["totals"]["audio_candidate_files"], 0);
        assert_eq!(page["totals"]["transcript_candidate_recordings"], 1);
        assert!(
            page["recordings"][0]["audio"]["tracks"][0]["blockers"]
                .as_array()
                .unwrap()
                .contains(&json!("shared_audio")),
            "{page}"
        );
    }
    failure(resume("malformed"), 2, "invalid_input");
    failure(resume(&"A".repeat(9000)), 2, "invalid_input");
    failure(
        command(
            &library.root,
            &["preview", "--cursor", cursor, "--limit", "2"],
        ),
        2,
        "invalid_arguments",
    );
    failure(
        command(&library.root, &["preview", "--limit", "41"]),
        2,
        "invalid_arguments",
    );
    let (payload, tag) = cursor.split_once('.').unwrap();
    let decoded: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
    for (field, change) in [
        ("/facts/now_ms", json!(NOW + 1)),
        ("/facts/after_recording_id", json!("tampered-id")),
        ("/facts/revision/policy", json!(99)),
        ("/facts/selection", json!({"mode":"saved"})),
        ("/limit", json!(2)),
        ("/version", json!(2)),
    ] {
        let mut changed = decoded.clone();
        *changed.pointer_mut(field).unwrap() = change;
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&changed).unwrap());
        failure(resume(&format!("{payload}.{tag}")), 2, "invalid_input");
    }
    let other = Library::new().await;
    failure(
        command(&other.root, &["preview", "--cursor", cursor]),
        2,
        "invalid_input",
    );
    failure(
        run(
            &other.root,
            &[
                "--database",
                library.database.to_str().unwrap(),
                "storage",
                "content",
                "preview",
                "--cursor",
                cursor,
            ],
        ),
        2,
        "invalid_input",
    );

    success(command(
        &library.root,
        &[
            "set-policy",
            "--policy-file",
            policy_path,
            "--expected-revision",
            "0",
        ],
    ));
    let stale = failure(resume(cursor), 5, "revision_conflict");
    assert_eq!(stale["details"]["expected_revision"], first["revision"]);
    assert_eq!(stale["details"]["actual_revision"]["policy"], 1);
    let fresh = first_page();
    fs::remove_file(&alias.path).unwrap();
    symlink(alias.path.with_file_name("unavailable.caf"), &alias.path).unwrap();
    let incomplete = success(command(&library.root, &["preview", "--at-ms", &clock]));
    assert_eq!(incomplete["coverage"]["more_recordings"], false);
    assert_eq!(incomplete["coverage"]["incomplete_audio"], true);
    assert_eq!(incomplete["coverage"]["incomplete_transcript"], false);
    assert_eq!(incomplete["totals"]["audio_candidate_files"], 0);
    library.enroll(&source).await;
    let stale = failure(
        resume(fresh["next_cursor"].as_str().unwrap()),
        5,
        "revision_conflict",
    );
    assert_eq!(stale["details"]["expected_revision"], fresh["revision"]);
    assert_eq!(stale["details"]["actual_revision"]["policy"], 1);
    assert_ne!(stale["details"]["actual_revision"], fresh["revision"]);
}
