//! Speaker name suggestions through the real Recording settings and Record
//! screens. Model files and the capture helper are synthetic: nothing here
//! loads a model, records audio or measures a match.
use super::availability_checks::{hover_explains, shown};
use super::transcript_review_checks::{click, context};
use super::*;
use crate::SettingsTab;
use crate::availability::Blocker;
use gpui::{Entity, px};
use jesinia_application::settings::{AudioPreferencesQueries, AudioPreferencesWrites};
use jesinia_application::{LibraryQueries, LocalModels};

const SPEAKRS: &str = "speakrs-community-1-cpu";

/// Small files with the receipts a verified install leaves behind.
fn model_fixture(root: &Path, runtime: &tokio::runtime::Runtime, id: &str) {
    let models = root.join("models");
    let revision = runtime
        .block_on(jesinia_infrastructure::models::ModelFiles::new(models.clone()).list())
        .unwrap()
        .into_iter()
        .find(|model| model.id == id)
        .unwrap()
        .revision;
    let catalog: serde_json::Value = serde_json::from_str(include_str!(
        "../../../infrastructure/src/model-checksums.json"
    ))
    .unwrap();
    let directory = models.join(id);
    let mut fingerprints = serde_json::Map::new();
    for name in catalog[id]["sha256"].as_object().unwrap().keys() {
        let file = directory.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, b"model fixture").unwrap();
        let metadata = file.metadata().unwrap();
        let modified = metadata
            .modified()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        fingerprints.insert(
            name.clone(),
            serde_json::json!({"bytes":metadata.len(),"modified_unix_ns":modified.as_nanos().to_string()}),
        );
    }
    fs::write(
        directory.join("installed.json"),
        serde_json::json!({
            "id":id, "revision":revision, "files":catalog[id]["sha256"],
            "bytes":1, "installed_at":"fixture", "upstream":null
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        directory.join("verified.json"),
        serde_json::json!({"revision":revision,"files":fingerprints}).to_string(),
    )
    .unwrap();
}

fn selected_models(root: &Path) {
    fs::create_dir_all(root.join("models")).unwrap();
    fs::write(
        root.join("models/selection.json"),
        serde_json::json!({
            "asr":"whisper-base.en", "diarization":SPEAKRS, "embedding":SPEAKRS,
            "dictation_residency":"save-memory"
        })
        .to_string(),
    )
    .unwrap();
}

fn settled(cx: &TestAppContext, view: &Entity<Workbench>) {
    cx.run_until_parked();
    until(cx, |_| cx.update(|cx| !view.read(cx).busy()));
    cx.run_until_parked();
}

fn failure(cx: &TestAppContext, view: &Entity<Workbench>) -> String {
    cx.update(|cx| {
        view.read(cx)
            .recognition
            .error()
            .unwrap_or_default()
            .to_owned()
    })
}

fn go(cx: &TestAppContext, view: &Entity<Workbench>, area: Area) {
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(area, cx)));
    settled(cx, view);
}

fn type_values(
    cx: &TestAppContext,
    view: &Entity<Workbench>,
    visual: &mut VisualTestContext,
    values: [&'static str; 4],
) {
    let fields = cx.update(|cx| view.read(cx).recognition.fields());
    for (field, value) in fields.into_iter().zip(values) {
        visual.update(|window, cx| {
            field.update(cx, |state, cx| state.set_value(value, window, cx));
        });
    }
    cx.update(|cx| view.update(cx, |_, cx| cx.notify()));
    cx.run_until_parked();
}

#[test]
fn speaker_name_suggestions_are_set_up_recorded_and_turned_off() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    selected_models(&root);
    let store = runtime
        .block_on(async { open_existing(&root.join("jesinia.db")).await })
        .map(SqliteStore::new)
        .unwrap();
    let saved = || runtime.block_on(store.audio_preferences()).unwrap();

    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
            .unwrap();
    let (_events, launch) = prepare_desktop(
        root.clone(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        bridge.into(),
        None,
        false,
    )
    .unwrap();
    let cx = context();
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(3200.)));
    settled(&cx, &view);
    let recording = Area::Settings(SettingsTab::Recording);

    // Off by default, and it needs speakers to be identified first.
    go(&cx, &view, recording);
    assert!(shown(&mut visual, "recognition-off"));
    hover_explains(
        &mut visual,
        "recognition-enable",
        "reason:RecognitionNeedsSpeakers",
    );
    click(&mut visual, "recognition-enable");
    settled(&cx, &view);
    assert_eq!(saved().meeting_recognition, None);

    let mut next = saved();
    next.set_after_stop(true, true);
    runtime
        .block_on(store.save_audio_preferences(&next))
        .unwrap()
        .expect("preferences were saved");
    // Speakers on, but no model yet.
    go(&cx, &view, Area::Library);
    go(&cx, &view, recording);
    hover_explains(
        &mut visual,
        "recognition-enable",
        "reason:VoiceModelNotReady",
    );

    model_fixture(&root, &runtime, "whisper-base.en");
    model_fixture(&root, &runtime, SPEAKRS);
    go(&cx, &view, Area::Library);
    go(&cx, &view, recording);
    // Nothing is filled in for the user.
    assert!(shown(&mut visual, "recognition-problem"));
    hover_explains(
        &mut visual,
        "recognition-enable",
        "reason:IncompleteThresholds",
    );
    type_values(&cx, &view, &mut visual, ["0.8", "0.1", "1", "0.5"]);
    hover_explains(
        &mut visual,
        "recognition-enable",
        "reason:IncompleteThresholds",
    );
    type_values(&cx, &view, &mut visual, ["0.8", "0.1", "1", ""]);
    assert!(!shown(&mut visual, "recognition-problem"));

    // Preferences saved elsewhere since this form was shown are not overwritten.
    let mut elsewhere = saved();
    elsewhere.meeting_audio_sources = MeetingAudioSources::Microphone;
    runtime
        .block_on(store.save_audio_preferences(&elsewhere))
        .unwrap()
        .expect("preferences were saved");
    click(&mut visual, "recognition-enable");
    settled(&cx, &view);
    assert!(shown(&mut visual, "recognition-error"));
    assert!(failure(&cx, &view).contains("settings changed"));
    assert_eq!(saved().meeting_recognition, None);
    cx.update(|cx| assert_eq!(view.read(cx).audio_preferences, saved()));

    // Nor is a model substituted for the one shown.
    let selection = fs::read_to_string(root.join("models/selection.json")).unwrap();
    fs::write(
        root.join("models/selection.json"),
        selection.replace(
            &format!("\"embedding\":\"{SPEAKRS}\""),
            "\"embedding\":\"redimnet2-b2\"",
        ),
    )
    .unwrap();
    click(&mut visual, "recognition-enable");
    settled(&cx, &view);
    assert!(failure(&cx, &view).contains("voice model changed"));
    assert_eq!(saved().meeting_recognition, None);
    fs::write(root.join("models/selection.json"), selection).unwrap();
    go(&cx, &view, Area::Library);
    go(&cx, &view, recording);

    click(&mut visual, "recognition-enable");
    settled(&cx, &view);
    let config = saved().meeting_recognition.expect("suggestions are on");
    assert_eq!(config.embedding.id, SPEAKRS);
    assert_eq!(config.policy.minimum_score, 0.8);
    assert_eq!(config.single_candidate_minimum_score, None);
    assert!(shown(&mut visual, "recognition-on"));
    assert!(!shown(&mut visual, "recognition-error"));

    // A meeting recorded now keeps the choice.
    go(&cx, &view, Area::Capture);
    assert_eq!(read(&cx).start_meeting, None);
    window_action(&cx, Control::StartMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    window_action(&cx, Control::StopMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Idle);
    settled(&cx, &view);
    let plans = || {
        runtime
            .block_on(store.list(None))
            .unwrap()
            .into_iter()
            .map(|recording| recording.metadata.to_string())
            .filter(|metadata| metadata.contains(&config.embedding.revision))
            .filter(|metadata| metadata.contains("\"minimum_score\":0.8"))
            .count()
    };
    assert_eq!(plans(), 1);

    // A missing saved model is explained by Record, and can still be turned off.
    fs::remove_dir_all(root.join("models").join(SPEAKRS)).unwrap();
    go(&cx, &view, Area::Library);
    go(&cx, &view, Area::Capture);
    assert_eq!(
        read(&cx).start_meeting,
        Some(Blocker::SavedVoiceModelUnavailable)
    );
    assert!(shown(&mut visual, "record-recognition-blocked"));
    hover_explains(
        &mut visual,
        "start-recording",
        "reason:SavedVoiceModelUnavailable",
    );
    go(&cx, &view, recording);
    click(&mut visual, "recognition-disable");
    settled(&cx, &view);
    assert_eq!(saved().meeting_recognition, None);
    assert!(shown(&mut visual, "recognition-off"));
    assert_eq!(read(&cx).start_meeting, None);
    // The recorded meeting's plan is unchanged.
    assert_eq!(plans(), 1);
}
