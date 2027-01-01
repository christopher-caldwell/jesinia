use super::{recording_audio_fixture, run};
use jesinia_database::{SqliteStore, open_existing};
use serde_json::{Value, json};
use std::path::Path;

fn ok(root: &Path, args: &[&str]) -> Value {
    let (code, output) = run(root, args);
    assert_eq!(code, 0, "{args:?}: {output}");
    assert_eq!(output["ok"], true, "{args:?}: {output}");
    output["data"].clone()
}

async fn library(root: &Path) -> SqliteStore {
    ok(root, &["db", "create"]);
    ok(root, &["db", "migrate"]);
    SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap())
}

#[tokio::test]
async fn cli_people_settings_and_saved_rematch_use_existing_library_operations() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store = library(root).await;
    let native = recording_audio_fixture::seed(&store, root, "meeting", false, None).await;
    let person = ok(root, &["speakers", "create", "Fixture person"]);
    let profile = person["id"].as_str().unwrap();
    assert_eq!(
        ok(root, &["speakers", "me", "show"])["profile_id"],
        Value::Null
    );
    ok(root, &["speakers", "me", "mark", profile]);
    assert_eq!(ok(root, &["speakers", "me", "show"])["profile_id"], profile);
    assert_eq!(
        ok(root, &["speakers", "example-counts"]),
        json!([{"profile_id":profile,"examples":0,"recordings":0}])
    );
    ok(root, &["speakers", "me", "clear", profile]);
    assert_eq!(
        ok(root, &["speakers", "me", "show"])["profile_id"],
        Value::Null
    );

    let recognition = ok(root, &["speakers", "recognition", "status"]);
    let revision = recognition["revision"].as_u64().unwrap() + 1;
    let shown = &recognition["selected"]["model"];
    let (status, result) = run(
        root,
        &[
            "speakers",
            "recognition",
            "enable",
            "--expected-revision",
            &revision.to_string(),
            "--model",
            shown["id"].as_str().unwrap(),
            "--model-revision",
            shown["revision"].as_str().unwrap(),
            "--preset",
            "cautious",
        ],
    );
    assert_eq!(status, 5, "{result}");
    assert_eq!(result["error"]["kind"], "conflict");
    assert_eq!(
        ok(
            root,
            &[
                "speakers",
                "recognition",
                "restart-offer",
                &native.recording
            ]
        ),
        Value::Null
    );
    ok(root, &["speakers", "recognition", "disable"]);

    let rematch = |action: &str| ok(root, &["speakers", "rematch", action, &native.recording]);
    let pass = rematch("run");
    assert_eq!(pass["counts"]["skipped"], 1);
    assert_eq!(pass["outcomes"][0]["result"]["outcome"], "skipped");
    let saved = rematch("history");
    assert_eq!(saved["latest"], pass);
    assert_eq!(rematch("candidates"), json!([]));
    let newer = rematch("run");
    assert_ne!(pass["pass_id"], newer["pass_id"]);
    assert_eq!(rematch("history")["previous"], pass);
}

#[tokio::test]
async fn cli_source_labels_keep_confirmation_bound_to_the_preview() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store = library(root).await;
    let native = recording_audio_fixture::seed(&store, root, "meeting", false, None).await;
    let detail = ok(root, &["meetings", "show", &native.recording]);
    let track = detail["tracks"][0]["id"].as_str().unwrap();
    let segment = detail["segments"][0]["id"].as_str().unwrap();
    let path = root.join("label-request.json");
    let request = json!({
        "recording_id": native.recording, "track_id": track,
        "target": {"group": {"label": "Fixture group"}},
        "scope": "whole_source", "exceptions": [],
    });
    std::fs::write(&path, request.to_string()).unwrap();
    let path = path.to_str().unwrap();
    let preview = ok(root, &["speakers", "source-label", "preview", path]);
    let revision = preview["review_revision"].as_str().unwrap();
    let apply = |revision: &str| {
        run(
            root,
            &[
                "speakers",
                "source-label",
                "apply",
                path,
                "--review-revision",
                revision,
                "--confirm",
            ],
        )
    };
    assert_eq!(apply("wrong-revision").0, 5);
    assert_eq!(
        ok(
            root,
            &[
                "speakers",
                "source-label",
                "history",
                &native.recording,
                track
            ]
        ),
        json!([])
    );
    let (code, applied) = apply(revision);
    assert_eq!(code, 0, "{applied}");
    assert_eq!(applied["data"]["turns"][0]["segment_id"], segment);
    let batch = applied["data"]["batch_id"].as_str().unwrap();
    let history = ok(
        root,
        &[
            "speakers",
            "source-label",
            "history",
            &native.recording,
            track,
        ],
    );
    assert_eq!(history[0]["batch_id"], batch);
    let undo = ok(
        root,
        &[
            "speakers",
            "source-label",
            "review-undo",
            &native.recording,
            batch,
        ],
    );
    ok(
        root,
        &[
            "speakers",
            "source-label",
            "undo",
            &native.recording,
            batch,
            "--review-revision",
            undo["review_revision"].as_str().unwrap(),
            "--confirm",
        ],
    );
    assert_eq!(ok(root, &["speakers", "examples"]), json!([]));

    let person = ok(root, &["speakers", "create", "Fixture person"]);
    let profile = person["id"].as_str().unwrap();
    let mut request = request;
    request["target"] = json!({"person": {"profile_id": profile, "confirmed_voices": []}});
    std::fs::write(path, request.to_string()).unwrap();
    let preview = ok(root, &["speakers", "source-label", "preview", path]);
    let (code, applied) = apply(preview["review_revision"].as_str().unwrap());
    assert_eq!(code, 0, "{applied}");
    let batch = applied["data"]["batch_id"].as_str().unwrap();
    let screened = ok(
        root,
        &[
            "speakers",
            "voice-samples",
            "screen",
            &native.recording,
            track,
            batch,
            profile,
        ],
    );
    assert_eq!(screened["samples"], json!([]));
    assert_eq!(screened["skipped"][0]["segment_id"], segment);
    let (code, stale) = run(
        root,
        &[
            "speakers",
            "voice-samples",
            "audition",
            &native.recording,
            track,
            batch,
            profile,
            segment,
            "--review-revision",
            "stale",
        ],
    );
    assert_eq!(code, 5, "{stale}");
    assert_eq!(stale["error"]["kind"], "conflict");
    assert_eq!(ok(root, &["speakers", "examples"]), json!([]));
}

#[cfg(target_os = "macos")]
fn terminal(root: &Path, args: &[&str], answer: &str) -> Value {
    use std::io::{Read as _, Write as _};
    use std::process::{Command, Stdio};

    let mut child = Command::new("/usr/bin/script")
        .args([
            "-q",
            "/dev/null",
            env!("CARGO_BIN_EXE_jesinia"),
            "--data-root",
        ])
        .arg(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut output = Vec::new();
    let mut byte = [0];
    while stdout.read(&mut byte).unwrap() != 0 {
        output.push(byte[0]);
        if output.ends_with(b"Type yes to confirm: ") {
            writeln!(input, "{answer}").unwrap();
            input.flush().unwrap();
            stdout.read_to_end(&mut output).unwrap();
            break;
        }
    }
    child.wait().unwrap();
    let transcript = String::from_utf8_lossy(&output);
    let response: Value = transcript
        .lines()
        .rev()
        .find_map(|line| {
            let envelope = line
                .find(r#"{"data":"#)
                .or_else(|| line.find(r#"{"error":"#))?;
            serde_json::from_str(&line[envelope..]).ok()
        })
        .unwrap_or_else(|| panic!("{args:?}: missing response in {transcript}"));
    assert_eq!(response["ok"], true, "{args:?}: {response} ({transcript})");
    response["data"].clone()
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn cli_teaching_folder_and_bulk_deletion_use_exact_terminal_reviews() {
    let library = super::FinderLibrary::new().await;
    let root = library.root.as_path();
    let first = library.capture(true).await;
    let second = library.capture(false).await;
    let person = ok(root, &["speakers", "create", "Fixture voice"]);
    let profile = person["id"].as_str().unwrap();
    let detail = ok(root, &["meetings", "show", &first.id]);
    let rows = detail["segments"].as_array().unwrap();
    let one = rows[0]["id"].as_str().unwrap();
    let two = rows[1]["id"].as_str().unwrap();
    let teach = ["speakers", "teach", &first.id, profile, one, two];
    assert_eq!(run(root, &teach).0, 4);
    assert_eq!(terminal(root, &teach, "no")["cancelled"], true);
    let taught = terminal(root, &teach, "yes");
    assert_eq!(taught["rows"][0]["outcome"]["status"], "named");
    assert_eq!(taught["rows"][1]["outcome"]["status"], "named");
    assert_eq!(
        taught["rows"][0]["outcome"]["teaching"]["status"],
        "skipped"
    );
    assert_eq!(ok(root, &["speakers", "examples"]), json!([]));
    let folder = ok(root, &["meetings", "prepare-folder", &first.id]);
    assert_eq!(
        folder["path"],
        first.audio[0].parent().unwrap().to_str().unwrap()
    );
    assert_eq!(folder["transcript"], "snapshot");

    let reviewed = ok(
        root,
        &[
            "storage",
            "bulk-delete",
            "--review-only",
            &first.id,
            &second.id,
        ],
    );
    assert_eq!(reviewed["committed"], false);
    assert_eq!(reviewed["items"][0]["state"]["status"], "ready");
    assert_eq!(reviewed["items"][1]["state"]["status"], "ready");
    let delete = ["storage", "bulk-delete", &first.id, &second.id];
    assert_eq!(run(root, &delete).0, 4);
    assert_eq!(terminal(root, &delete, "no")["cancelled"], true);
    assert!(first.audio[0].exists() && second.audio[0].exists());
    let result = terminal(root, &delete, "yes");
    assert_eq!(result["items"][0]["outcome"]["status"], "deleted");
    assert_eq!(result["items"][1]["outcome"]["status"], "deleted");
    assert!(!first.audio[0].exists() && !second.audio[0].exists());
}
