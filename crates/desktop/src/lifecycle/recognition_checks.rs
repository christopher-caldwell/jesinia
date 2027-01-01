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
use jesinia_application::{
    LibraryQueries, LocalModels,
    audio_locations::AudioFileIdentityReader,
    processing::{EmbeddingOutput, EmbeddingRequest, VoiceEmbeddings},
    speakers::{SpeakerQueries, SpeakerWrites},
};
use jesinia_domain::recognition::{
    AnalysisModel, MatchPolicy, RecognitionConfig, SuggestionStrictness,
};
use jesinia_domain::{SpeakerProfile, VoiceExample};

pub(super) const SPEAKRS: &str = "speakrs-community-1-cpu";

/// Small files with the receipts a verified install leaves behind.
pub(super) fn model_fixture(root: &Path, runtime: &tokio::runtime::Runtime, id: &str) {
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

pub(super) fn selected_models(root: &Path) {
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

/// The real model service reads this catalog and selection, not the voice test
/// doubles. Selected, installed and verified embedding facts are therefore
/// synthetic files on disk.
pub(super) fn configure_verified_embedding(root: &Path, runtime: &tokio::runtime::Runtime) {
    selected_models(root);
    model_fixture(root, runtime, SPEAKRS);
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
    let _release = release_on_drop(&cx);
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
    // Custom values start empty.
    assert!(!shown(&mut visual, "recognition-fields"));
    click(&mut visual, "recognition-strictness-custom");
    settled(&cx, &view);
    assert!(shown(&mut visual, "recognition-fields"));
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

/// Launches the desktop with `embedding` selected on a library whose saved
/// preferences were first adjusted by `prepare`, on Recording settings.
fn recording_settings_check(
    embedding: &str,
    prepare: impl FnOnce(&mut jesinia_domain::AudioPreferences),
    check: impl FnOnce(
        &TestAppContext,
        &Entity<Workbench>,
        &mut VisualTestContext,
        &dyn Fn() -> jesinia_domain::AudioPreferences,
        &Path,
    ),
) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    selected_models(&root);
    select_embedding(&root, embedding);
    model_fixture(&root, &runtime, "whisper-base.en");
    model_fixture(&root, &runtime, SPEAKRS);
    let store = runtime
        .block_on(async { open_existing(&root.join("jesinia.db")).await })
        .map(SqliteStore::new)
        .unwrap();
    let saved = || runtime.block_on(store.audio_preferences()).unwrap();
    let mut preferences = saved();
    preferences.set_after_stop(true, true);
    prepare(&mut preferences);
    runtime
        .block_on(store.save_audio_preferences(&preferences))
        .unwrap()
        .expect("preferences were saved");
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
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(3200.)));
    settled(&cx, &view);
    go(&cx, &view, Area::Settings(SettingsTab::Recording));
    check(&cx, &view, &mut visual, &saved, &root);
}

fn select_embedding(root: &Path, id: &str) {
    let path = root.join("models/selection.json");
    let mut selection: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    selection["embedding"] = id.into();
    fs::write(path, selection.to_string()).unwrap();
}

fn press(
    cx: &TestAppContext,
    view: &Entity<Workbench>,
    visual: &mut VisualTestContext,
    button: &'static str,
) {
    click(visual, button);
    settled(cx, view);
}

fn field_values(cx: &TestAppContext, view: &Entity<Workbench>) -> [String; 4] {
    let fields = cx.update(|cx| view.read(cx).recognition.fields());
    fields.map(|field| cx.update(|cx| field.read(cx).value().to_string()))
}

/// The pinned revision of the fixture's voice model.
fn speakrs_revision() -> String {
    let empty = tempfile::tempdir().unwrap();
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(jesinia_infrastructure::models::ModelFiles::new(empty.path().into()).list())
        .unwrap()
        .into_iter()
        .find(|model| model.id == SPEAKRS)
        .unwrap()
        .revision
}

fn custom_config(revision: String, floor: Option<f64>, examples: usize) -> RecognitionConfig {
    RecognitionConfig::new(
        AnalysisModel {
            id: SPEAKRS.into(),
            revision,
        },
        MatchPolicy {
            minimum_score: 0.81,
            minimum_margin: 0.12,
            minimum_examples: examples,
        },
        floor,
    )
}

const SAVED_FIELDS: [&str; 4] = ["0.81", "0.12", "4", "0.83"];
const BLANK_FIELDS: [&str; 4] = ["", "", "", ""];

#[test]
fn one_action_opts_in_and_custom_values_survive_toggles() {
    recording_settings_check(
        SPEAKRS,
        |_| {},
        |cx, view, visual, saved, _| {
            let named = |choice: SuggestionStrictness| {
                let config = saved().meeting_recognition.expect("suggestions are on");
                assert_eq!(SuggestionStrictness::of(&config), Some(choice));
            };
            // Ready to use, and still off until asked.
            assert_eq!(saved().meeting_recognition, None);
            assert!(!shown(visual, "recognition-fields"));
            assert!(!shown(visual, "recognition-problem"));
            // This model offers no more permissive choice.
            assert!(!shown(visual, "recognition-strictness-frequent"));
            assert!(!shown(visual, "recognition-score-note"));
            press(cx, view, visual, "recognition-enable");
            named(SuggestionStrictness::Cautious);
            // The enabled summary is plain: a recording count, no raw scores.
            assert!(shown(visual, "recognition-needs-2"));
            assert!(!shown(visual, "recognition-values"));

            press(cx, view, visual, "recognition-disable");
            assert_eq!(saved().meeting_recognition, None);
            assert!(saved().custom_recognition.is_empty());
            press(cx, view, visual, "recognition-strictness-balanced");
            press(cx, view, visual, "recognition-enable");
            named(SuggestionStrictness::Balanced);
            assert!(!shown(visual, "recognition-values"));
            press(cx, view, visual, "recognition-disable");

            // Blank custom fields are refused.
            press(cx, view, visual, "recognition-strictness-custom");
            assert!(shown(visual, "recognition-problem"));
            assert!(shown(visual, "recognition-score-note"));
            press(cx, view, visual, "recognition-enable");
            assert_eq!(saved().meeting_recognition, None);
            type_values(cx, view, visual, ["0.8", "0.1", "3", ""]);
            press(cx, view, visual, "recognition-enable");
            let custom = saved().meeting_recognition.expect("suggestions are on");
            assert_eq!(custom.policy.minimum_score, 0.8);
            assert_eq!(custom.policy.minimum_examples, 3);
            assert_eq!(custom.single_candidate_minimum_score, None);
            assert!(shown(visual, "recognition-needs-3"));
            assert!(shown(visual, "recognition-values"));

            // Off and on again gives back exactly those values.
            press(cx, view, visual, "recognition-disable");
            assert_eq!(
                saved().custom_recognition.as_slice(),
                std::slice::from_ref(&custom)
            );
            assert!(shown(visual, "recognition-saved"));
            press(cx, view, visual, "recognition-enable");
            assert_eq!(saved().meeting_recognition, Some(custom.clone()));

            // A named choice in between does not replace them.
            press(cx, view, visual, "recognition-disable");
            press(cx, view, visual, "recognition-strictness-cautious");
            press(cx, view, visual, "recognition-enable");
            named(SuggestionStrictness::Cautious);
            press(cx, view, visual, "recognition-disable");
            assert_eq!(
                saved().custom_recognition.as_slice(),
                std::slice::from_ref(&custom)
            );
            press(cx, view, visual, "recognition-strictness-custom");
            press(cx, view, visual, "recognition-enable");
            assert_eq!(saved().meeting_recognition, Some(custom));
        },
    );
}

#[test]
fn an_active_custom_setup_from_before_re_enables_unchanged() {
    // No floor and one recording: values no named choice would use.
    let legacy = custom_config(speakrs_revision(), None, 1);
    let active = legacy.clone();
    recording_settings_check(
        SPEAKRS,
        |preferences| preferences.meeting_recognition = Some(active),
        move |cx, view, visual, saved, _| {
            press(cx, view, visual, "recognition-disable");
            assert!(shown(visual, "recognition-fields"));
            assert_eq!(field_values(cx, view), ["0.81", "0.12", "1", ""]);
            press(cx, view, visual, "recognition-enable");
            assert_eq!(saved().meeting_recognition, Some(legacy));
        },
    );
}

#[test]
fn field_values_stay_with_their_model_across_restart_and_switching() {
    let config = custom_config(speakrs_revision(), Some(0.83), 4);
    let earlier = config.clone();
    recording_settings_check(
        "redimnet2-b2",
        |preferences| {
            preferences.last_recognition = vec![earlier.clone()];
            preferences.custom_recognition = vec![earlier];
        },
        move |cx, view, visual, saved, root| {
            let switch = |id: &str| {
                select_embedding(root, id);
                go(cx, view, Area::Library);
                go(cx, view, Area::Settings(SettingsTab::Recording));
            };
            // Started with another model: none of the saved scores appear.
            assert!(shown(visual, "recognition-off"));
            assert!(!shown(visual, "recognition-fields"));
            assert_eq!(field_values(cx, view), BLANK_FIELDS);
            press(cx, view, visual, "recognition-strictness-custom");
            assert!(!shown(visual, "recognition-saved"));
            assert!(shown(visual, "recognition-problem"));
            type_values(cx, view, visual, ["0.7", "0.2", "2", ""]);

            switch(SPEAKRS);
            assert!(shown(visual, "recognition-saved"));
            assert_eq!(field_values(cx, view), SAVED_FIELDS);
            switch("redimnet2-b2");
            assert!(shown(visual, "recognition-fields"));
            assert_eq!(field_values(cx, view), ["0.7", "0.2", "2", ""]);
            switch(SPEAKRS);
            assert!(shown(visual, "recognition-fields"));
            assert_eq!(field_values(cx, view), SAVED_FIELDS);
            assert_eq!(saved().meeting_recognition, None);
            press(cx, view, visual, "recognition-enable");
            assert_eq!(saved().meeting_recognition, Some(config));
        },
    );
}

#[test]
fn a_new_revision_of_a_model_does_not_inherit_its_scores() {
    let config = custom_config(speakrs_revision(), Some(0.83), 4);
    let current = config.clone();
    let older = custom_config("older-revision".into(), Some(0.83), 4);
    recording_settings_check(
        SPEAKRS,
        |preferences| {
            preferences.last_recognition = vec![older.clone(), current.clone()];
            preferences.custom_recognition = vec![older, current];
        },
        move |cx, view, visual, saved, _| {
            assert!(shown(visual, "recognition-fields"));
            assert_eq!(field_values(cx, view), SAVED_FIELDS);
            type_values(cx, view, visual, ["0.9", "0.3", "5", ""]);

            cx.update(|cx| {
                view.update(cx, |view, cx| {
                    view.recognition.pretend_revision("newer-revision");
                    cx.notify();
                })
            });
            cx.run_until_parked();
            assert!(shown(visual, "recognition-off"));
            assert_eq!(field_values(cx, view), BLANK_FIELDS);
            press(cx, view, visual, "recognition-strictness-custom");
            assert!(!shown(visual, "recognition-saved"));
            assert!(shown(visual, "recognition-problem"));

            // The real revision returns with the text it had.
            go(cx, view, Area::Library);
            go(cx, view, Area::Settings(SettingsTab::Recording));
            assert!(shown(visual, "recognition-fields"));
            assert_eq!(field_values(cx, view), ["0.9", "0.3", "5", ""]);
            type_values(cx, view, visual, BLANK_FIELDS);
            press(cx, view, visual, "recognition-enable");
            assert_eq!(saved().meeting_recognition, Some(config));
        },
    );
}

/// Synthetic inference: one voice speaking alone for eight seconds, transcribed
/// as this many lines.
struct OneVoice(usize);

#[async_trait::async_trait]
impl crate::SpeechProcessing for OneVoice {
    async fn process(
        &self,
        request: &crate::RunProcessingInput,
        track: &crate::AudioTrack,
        run: &crate::ProcessingRun,
    ) -> Result<crate::EngineOutput, crate::CapabilityError> {
        let hash = jesinia_infrastructure::audio::LocalAudioIdentity
            .identify(Path::new(&track.path))
            .await?
            .sha256;
        let offset = track.start_offset_ms.unwrap();
        let transcript = request.model.starts_with("whisper");
        let spans: &[(i64, i64)] = match self.0 {
            1 => &[(500, 7500)],
            _ => &[(500, 3500), (4000, 7500)],
        };
        Ok(crate::EngineOutput {
            segments: spans
                .iter()
                .enumerate()
                .filter(|_| transcript)
                .map(|(line, &(start, end))| crate::TranscriptSegment {
                    id: format!("{}-s{line}", run.id),
                    recording_id: run.recording_id.clone(),
                    run_id: run.id.clone(),
                    track_id: Some(track.id.clone()),
                    ordinal: line,
                    start_ms: Some(offset + start),
                    end_ms: Some(offset + end),
                    text: "Synthetic words".into(),
                    speaker_claim: None,
                    evidence: serde_json::json!({"local_start_ms":start,"local_end_ms":end}),
                })
                .collect(),
            intervals: (!transcript)
                .then(|| crate::SpeakerInterval {
                    start_ms: offset,
                    end_ms: offset + 8000,
                    speaker: "anonymous-0".into(),
                    track_id: Some(track.id.clone()),
                })
                .into_iter()
                .collect(),
            raw: serde_json::json!({"synthetic":true}),
            metrics: serde_json::json!({"source_sha256":hash}),
        })
    }
}

#[async_trait::async_trait]
impl VoiceEmbeddings for OneVoice {
    async fn embed(&self, _: &EmbeddingRequest) -> Result<EmbeddingOutput, crate::CapabilityError> {
        Ok(EmbeddingOutput {
            model: "fixture-space".into(),
            revision: "1".into(),
            vector: vec![1., 0.],
            metrics: serde_json::json!({"synthetic":true}),
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Expect {
    Name,
    NoFloor,
    NoEvidence,
    Restart,
    SpeakerReview,
}

/// Turns suggestions on, records, lets the meeting process itself, then reads
/// the result on the transcript. One person has one verified clip from an
/// earlier recording, captured from `reference_source`.
fn from_settings_to_suggestion(floor: &'static str, reference_source: &str, expect: Expect) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    // Ten seconds of audio in place of the shared one-second fixture.
    let mut wav = fs::read(root.join("fixture.wav")).unwrap()[..44].to_vec();
    wav[4..8].copy_from_slice(&320_036u32.to_le_bytes());
    wav[40..44].copy_from_slice(&320_000u32.to_le_bytes());
    wav.resize(44 + 320_000, 0);
    fs::write(root.join("fixture.wav"), wav).unwrap();
    let script = fs::read_to_string(&bridge).unwrap().replace(
        r#""writtenFrameCount":16000,"timelineFrameCount":16000,"droppedBuffers""#,
        r#""writtenFrameCount":160000,"timelineFrameCount":160000,"droppedBuffers""#,
    );
    fs::write(&bridge, script).unwrap();

    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    selected_models(&root);
    model_fixture(&root, &runtime, "whisper-base.en");
    model_fixture(&root, &runtime, SPEAKRS);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        let mut preferences = store.audio_preferences().await.unwrap();
        preferences.set_after_stop(true, true);
        store
            .save_audio_preferences(&preferences)
            .await
            .unwrap()
            .expect("preferences were saved");
        let reference = recording_audio_fixture::seed(&store, &root, "earlier", false, None)
            .await
            .recording;
        let earlier = store.detail(&reference).await.unwrap().unwrap();
        store
            .create_profile(&SpeakerProfile {
                id: "alex".into(),
                name: "Alex Fixture".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        store
            .create_profile(&SpeakerProfile {
                id: "sam".into(),
                name: "Sam Fixture".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        store
            .enroll(&VoiceExample {
                id: "reference".into(),
                profile_id: "alex".into(),
                recording_id: reference,
                track_id: earlier.tracks[0].id.clone(),
                start_ms: 0,
                end_ms: 5000,
                model: "fixture-space".into(),
                revision: "1".into(),
                capture_domain: reference_source.into(),
                vector: vec![1., 0.],
                verified_at: "2026-01-01T00:00:00Z".into(),
            })
            .await
            .unwrap();
        store
    });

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
        crate::DesktopCapture {
            bridge,
            speech: Some(Arc::new(OneVoice(if expect == Expect::SpeakerReview {
                2
            } else {
                1
            }))),
            voices: Some(Arc::new(OneVoice(1))),
        },
        None,
        false,
    )
    .unwrap();
    let cx = context();
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(3200.)));
    settled(&cx, &view);

    go(&cx, &view, Area::Settings(SettingsTab::Recording));
    click(&mut visual, "recognition-strictness-custom");
    settled(&cx, &view);
    type_values(&cx, &view, &mut visual, ["0.8", "0.1", "1", floor]);
    click(&mut visual, "recognition-enable");
    settled(&cx, &view);
    go(&cx, &view, Area::Capture);
    window_action(&cx, Control::StartMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    window_action(&cx, Control::StopMeeting);

    // Nothing else is asked of the user: processing compares the voice.
    let comparisons = || runtime.block_on(store.suggestions(None)).unwrap();
    until(&cx, |state| {
        state.meeting == MeetingStatus::Idle && !comparisons().is_empty()
    });
    // The comparison is saved before processing reports that it finished, and
    // that report reads the meeting again. A read landing later would withdraw
    // the restart offer while it is being clicked.
    until(&cx, |_| cx.update(|cx| view.read(cx).meeting_work_idle()));
    settled(&cx, &view);
    let suggestion = comparisons().remove(0);
    let meeting = suggestion.recording_id.clone();
    assert_eq!(
        (
            suggestion.decision.suggested_profile.as_deref(),
            suggestion.decision.reason.as_str()
        ),
        match expect {
            Expect::Name | Expect::Restart | Expect::SpeakerReview => {
                (Some("alex"), "meets_single_candidate_floor")
            }
            Expect::NoFloor => (None, "unknown_single_candidate_without_floor"),
            Expect::NoEvidence => (None, "unknown_no_compatible_references"),
        }
    );
    let detail = || runtime.block_on(store.detail(&meeting)).unwrap().unwrap();
    // Comparing named, assigned and enrolled nobody.
    assert!(detail().corrections.is_empty());
    assert_eq!(runtime.block_on(store.examples(None)).unwrap().len(), 1);

    visual.update(|window, cx| {
        view.update(cx, |view, cx| view.open(meeting.clone(), window, cx));
    });
    settled(&cx, &view);
    assert!(shown(&mut visual, "suggestion-summary"));
    assert!(shown(&mut visual, "review-suggestion-0"));

    if expect == Expect::SpeakerReview {
        speaker_review_round_trip(&cx, &view, &mut visual, &suggestion.id);
        assert!(detail().corrections.is_empty());
        return;
    }

    if expect == Expect::Restart {
        use jesinia_application::analysis::{MeetingAnalysis, MeetingAnalysisWrites};
        let saved = || -> MeetingAnalysis {
            serde_json::from_value(detail().recording.metadata["meeting_analysis"].clone()).unwrap()
        };
        let original = saved();
        let service = cx.update(|cx| view.read(cx).meeting.clone());
        let offer = || {
            runtime
                .block_on(service.recognition_restart_offer(&meeting))
                .unwrap()
        };
        assert!(offer().is_none());
        // Emulate interruption after the first persisted comparison.
        let mut stopped = original.clone();
        stopped.status = "interrupted".into();
        assert!(
            runtime
                .block_on(store.replace_analysis(Some(&original), &stopped))
                .unwrap()
        );
        assert!(offer().is_none());
        let earlier_id = runtime.block_on(store.examples(None)).unwrap()[0]
            .recording_id
            .clone();
        assert!(runtime.block_on(store.remove_example("reference")).unwrap());
        assert_eq!(offer().unwrap().analysis_id, stopped.id);
        visual.update(|window, cx| {
            view.update(cx, |view, cx| view.open(meeting.clone(), window, cx));
        });
        settled(&cx, &view);
        until(&cx, |_| shown(&mut visual, "restart-review"));
        // A delayed completion from a previously open recording must not
        // retire this meeting's review or displace its document.
        let mut earlier = offer().unwrap();
        earlier.recording_id = earlier_id;
        cx.update(|cx| {
            view.update(cx, |v, cx| {
                v.receive_restarted(earlier, Ok(()), Err("old read failed".into()), cx);
            })
        });
        settled(&cx, &view);
        assert!(shown(&mut visual, "restart-review"));
        assert!(!shown(&mut visual, "restart-unrefreshed"));
        click(&mut visual, "restart-review");
        click(&mut visual, "restart-cancel");
        assert_eq!(saved().id, stopped.id);
        assert_eq!(comparisons().len(), 1);
        click(&mut visual, "restart-review");
        go(&cx, &view, Area::Capture);
        cx.update(|cx| view.update(cx, |v, cx| v.confirm_restart(cx)));
        settled(&cx, &view);
        assert_eq!(saved().id, stopped.id);
        go(&cx, &view, Area::Library);
        until(&cx, |_| shown(&mut visual, "restart-review"));
        click(&mut visual, "restart-review");
        cx.update(|cx| view.update(cx, |v, _| v.recognition_restart.fail_next_reread()));
        click(&mut visual, "restart-confirm");
        cx.update(|cx| view.update(cx, |v, cx| v.confirm_restart(cx)));
        settled(&cx, &view);
        let fresh = saved();
        assert_ne!(fresh.id, stopped.id);
        assert_eq!(fresh.status, "completed");
        assert_eq!(comparisons().len(), 2);
        assert!(offer().is_none());
        assert!(detail().corrections.is_empty());
        assert!(runtime.block_on(store.examples(None)).unwrap().is_empty());
        assert!(comparisons().iter().any(|s| s.id == suggestion.id));
        assert!(
            comparisons()
                .iter()
                .any(|s| s.id != suggestion.id && s.decision.suggested_profile.is_none())
        );
        until(&cx, |_| {
            cx.update(|cx| {
                view.read(cx)
                    .detail
                    .as_ref()
                    .unwrap()
                    .analysis
                    .as_ref()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .id
                    == fresh.id
            })
        });
        assert!(!shown(&mut visual, "restart-review"));
        return;
    }
    click(&mut visual, "review-suggestion-0");
    settled(&cx, &view);
    assert!(shown(&mut visual, "comparison-review"));
    cx.update(|cx| {
        let review = view.read(cx).suggestion_review.as_ref().unwrap();
        assert_eq!(review.suggestion.id, suggestion.id);
    });
    if expect != Expect::Name {
        assert!(!shown(&mut visual, "accept-comparison"));
        click(&mut visual, "back-to-recording");
        settled(&cx, &view);
        assert!(shown(&mut visual, "suggestion-summary"));
        return;
    }
    assert!(shown(&mut visual, "accept-comparison"));
    late_replies_change_nothing(&cx, &view, &runtime, &suggestion.id);
    settled(&cx, &view);
    // Back to the real result before going on.
    visual.update(|window, cx| {
        view.update(cx, |view, cx| view.open(meeting.clone(), window, cx));
    });
    settled(&cx, &view);
    click(&mut visual, "review-suggestion-0");
    settled(&cx, &view);

    // An explicit Unknown is the user's decision, and the suggestion can't undo it.
    let segment = detail().segments[0].id.clone();
    let speakers = cx.update(|cx| view.read(cx).speakers.clone());
    runtime
        .block_on(
            speakers.correct(jesinia_application::speakers::CorrectSegmentInput {
                segment_id: segment.clone(),
                profile_id: None,
                text: None,
                action: "unknown".into(),
            }),
        )
        .unwrap();
    click(&mut visual, "back-to-recording");
    settled(&cx, &view);
    go(&cx, &view, Area::Library);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| view.open(meeting.clone(), window, cx));
    });
    settled(&cx, &view);
    click(&mut visual, "review-suggestion-0");
    settled(&cx, &view);
    assert!(shown(&mut visual, "comparison-review"));
    assert!(!shown(&mut visual, "accept-comparison"));
    assert_eq!(detail().corrections.len(), 1);

    // Undoing that choice offers the suggestion again; only a click applies it.
    runtime.block_on(speakers.undo(&segment)).unwrap();
    click(&mut visual, "back-to-recording");
    settled(&cx, &view);
    visual.update(|window, cx| {
        view.update(cx, |view, cx| view.open(meeting.clone(), window, cx));
    });
    settled(&cx, &view);
    click(&mut visual, "review-suggestion-0");
    settled(&cx, &view);
    click(&mut visual, "accept-comparison");
    settled(&cx, &view);
    let corrections = detail().corrections;
    let last = corrections.last().unwrap();
    assert_eq!(
        (last.action.as_str(), last.profile_id.as_deref()),
        ("assign", Some("alex"))
    );
    assert_eq!(runtime.block_on(store.examples(None)).unwrap().len(), 1);
    decision_lifecycle(
        &cx,
        &view,
        &mut visual,
        &runtime,
        &store,
        &meeting,
        &segment,
    );
}

/// From a queued row to the full comparison and back, deciding nothing.
fn speaker_review_round_trip(
    cx: &TestAppContext,
    view: &Entity<Workbench>,
    visual: &mut VisualTestContext,
    suggestion: &str,
) {
    let leak = |text: String| -> &'static str { Box::leak(text.into_boxed_str()) };
    let press = |visual: &mut VisualTestContext, button: &'static str| {
        click(visual, button);
        settled(cx, view);
    };
    press(visual, "speaker-review-view");
    press(visual, "review-filter-suggested");
    let ids: Vec<String> = cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.speaker_review.rows.as_slice(), [0, 1]);
        let detail = view.detail.as_ref().unwrap();
        detail.segments.iter().map(|s| s.id.clone()).collect()
    });
    press(visual, leak(format!("review-identify-{}", ids[1])));
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx))
        })
    });

    press(visual, leak(format!("review-suggested-{}", ids[0])));
    assert!(shown(visual, "comparison-review"));
    cx.update(|cx| {
        let review = view.read(cx).suggestion_review.as_ref().unwrap();
        assert_eq!(review.suggestion.id, suggestion);
        assert_eq!(review.eligible_segments.len(), 2);
    });

    press(visual, "back-to-recording");
    assert!(shown(visual, "speaker-review"));
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(
            view.speaker_review.filter,
            crate::speaker_review::ReviewFilter::Suggested
        );
        assert_eq!(view.speaker_review.rows.as_slice(), [0, 1]);
        assert_eq!(view.editing_segment.as_ref(), Some(&ids[1]));
        assert_eq!(view.edit_text.read(cx).value().to_string(), "Unsaved draft");
    });
}

/// Every decision from an already confirmed result, through the card and the
/// review page, with transcript edits in between. Nothing here enrolls a voice.
#[allow(clippy::too_many_arguments)]
fn decision_lifecycle(
    cx: &TestAppContext,
    view: &Entity<Workbench>,
    visual: &mut VisualTestContext,
    runtime: &tokio::runtime::Runtime,
    store: &SqliteStore,
    meeting: &str,
    segment: &str,
) {
    use jesinia_application::speakers::{CorrectSegmentInput, SuggestionOutcome as Outcome};
    use jesinia_domain::corrections::{SpeakerOverride, resolve};
    let speakers = cx.update(|cx| view.read(cx).speakers.clone());
    let speaker = || {
        let detail = runtime.block_on(store.detail(meeting)).unwrap().unwrap();
        resolve(segment, &detail.corrections).speaker
    };
    let decisions = || {
        runtime
            .block_on(store.suggestions(Some(meeting)))
            .unwrap()
            .remove(0)
            .resolutions
            .len()
    };
    // Opens the meeting afresh and returns what its card says.
    let reopen = |visual: &mut VisualTestContext| {
        go(cx, view, Area::Library);
        visual.update(|window, cx| {
            view.update(cx, |view, cx| view.open(meeting.into(), window, cx));
        });
        settled(cx, view);
        cx.update(|cx| view.read(cx).suggestion_summary.outcomes())
    };
    let review = |visual: &mut VisualTestContext| {
        click(visual, "review-suggestion-0");
        settled(cx, view);
    };
    let press = |visual: &mut VisualTestContext, button: &'static str| {
        click(visual, button);
        settled(cx, view);
    };
    let shown_outcome = || {
        cx.update(|cx| {
            view.read(cx)
                .suggestion_review
                .as_ref()
                .map(|review| review.outcome.clone())
        })
    };
    let applied = |id: &str, replaced, can_undo| Outcome::Applied {
        profile_id: id.into(),
        replaced,
        can_undo,
    };
    let is = |id: &str| Some(SpeakerOverride::Profile(id.into()));

    // Confirmed, and still so after reopening.
    assert_eq!(shown_outcome(), Some(applied("alex", false, true)));
    assert_eq!(reopen(visual), [applied("alex", false, true)]);

    // A newer manual edit wins and has to be undone before the decision.
    runtime
        .block_on(speakers.correct(CorrectSegmentInput {
            segment_id: segment.into(),
            profile_id: None,
            text: None,
            action: "unknown".into(),
        }))
        .unwrap();
    assert_eq!(
        reopen(visual),
        [Outcome::Changed {
            profile_id: "alex".into(),
            speaker: Some(SpeakerOverride::Unknown),
            can_undo: false,
        }]
    );
    review(visual);
    assert!(!shown(visual, "undo-comparison"));
    assert_eq!(speaker(), Some(SpeakerOverride::Unknown));

    // With the assignment itself undone in the transcript, the decision can
    // still be undone, and doing so edits nothing.
    runtime.block_on(speakers.undo(segment)).unwrap();
    assert_eq!(reopen(visual), [applied("alex", false, true)]);
    runtime.block_on(speakers.undo(segment)).unwrap();
    assert_eq!(
        reopen(visual),
        [Outcome::Changed {
            profile_id: "alex".into(),
            speaker: None,
            can_undo: true,
        }]
    );
    review(visual);
    let edits = || {
        let detail = runtime.block_on(store.detail(meeting)).unwrap().unwrap();
        detail.corrections.len()
    };
    let before = edits();
    press(visual, "undo-comparison");
    assert_eq!(shown_outcome(), Some(Outcome::Open));
    assert_eq!(edits(), before);

    // Assign someone else, reopen, undo.
    let before_replace = cx.update(|cx| view.read(cx).suggestion_review.clone().unwrap());
    press(visual, "comparison-person-sam");
    press(visual, "replace-comparison");
    assert_eq!(speaker(), is("sam"));
    // A comparison read that returned pre-commit history cannot roll back
    // the saved speaker, even when it has the latest navigation token.
    cx.update(|cx| {
        view.update(cx, |v, cx| {
            let late = v.next_review_request();
            v.receive_review(late, false, Ok(Box::new(before_replace)), cx);
            assert_eq!(
                v.suggestion_review.as_ref().unwrap().outcome,
                applied("sam", true, true)
            );
        })
    });
    settled(cx, view);
    assert_eq!(reopen(visual), [applied("sam", true, true)]);
    review(visual);
    press(visual, "undo-comparison");
    assert_eq!(speaker(), None);
    assert_eq!(reopen(visual), [Outcome::Open]);

    // Reject, reopen, undo. The transcript is never touched.
    review(visual);
    let before = edits();
    press(visual, "reject-comparison");
    assert_eq!(reopen(visual), [Outcome::Rejected]);
    review(visual);
    press(visual, "undo-comparison");
    assert_eq!(edits(), before);

    // A decision against evidence that moved on is refused and reread.
    runtime
        .block_on(speakers.correct(CorrectSegmentInput {
            segment_id: segment.into(),
            profile_id: Some("sam".into()),
            text: None,
            action: "assign".into(),
        }))
        .unwrap();
    let saved = decisions();
    press(visual, "accept-comparison");
    assert_eq!(decisions(), saved);
    assert_eq!(speaker(), is("sam"));
    assert!(!shown(visual, "accept-comparison"));
    cx.update(|cx| assert!(view.read(cx).last_error.is_some()));
    runtime.block_on(speakers.undo(segment)).unwrap();
    reopen(visual);
    review(visual);

    // Saved, but the reread fails: the old decision must not stay on screen.
    let saved = decisions();
    cx.update(|cx| view.update(cx, |view, _| view.suggestion_summary.fail_next_reread()));
    press(visual, "accept-comparison");
    assert_eq!(decisions(), saved + 1);
    assert_eq!(speaker(), is("alex"));
    assert_eq!(shown_outcome(), None);
    assert!(shown(visual, "review-unrefreshed"));
    assert!(!shown(visual, "accept-comparison"));
    press(visual, "back-to-recording-unread");
    assert!(shown(visual, "suggestions-unrefreshed"));
    assert!(!shown(visual, "review-suggestion-0"));
    // Leaving and returning is not a refresh of the transcript.
    go(cx, view, Area::Jobs);
    go(cx, view, Area::Library);
    assert!(shown(visual, "suggestions-unrefreshed"));
    press(visual, "suggestions-unrefreshed-refresh");
    assert!(!shown(visual, "suggestions-unrefreshed"));
    assert_eq!(
        cx.update(|cx| view.read(cx).suggestion_summary.outcomes()),
        [applied("alex", false, true)]
    );
    assert_eq!(runtime.block_on(store.examples(None)).unwrap().len(), 1);
}

/// Delivers replies by hand, in the order a slow read could.
fn late_replies_change_nothing(
    cx: &TestAppContext,
    view: &Entity<Workbench>,
    runtime: &tokio::runtime::Runtime,
    id: &str,
) {
    let speakers = cx.update(|cx| view.read(cx).speakers.clone());
    let older = runtime.block_on(speakers.review_suggestion(id)).unwrap();
    let mut newer = older.clone();
    newer.suggestion.id = "newer".into();
    let shown_review = |view: &Workbench| {
        view.suggestion_review
            .as_ref()
            .map(|review| review.suggestion.id.clone())
    };
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            // B was asked for after A, and A answers last.
            let first = view.next_review_request();
            let second = view.next_review_request();
            view.receive_review(second, false, Ok(Box::new(newer.clone())), cx);
            view.receive_review(first, false, Ok(Box::new(older.clone())), cx);
            assert_eq!(shown_review(view).as_deref(), Some("newer"));

            // A late saved decision keeps its write without taking the page.
            let saving = view.next_review_request();
            view.next_review_request();
            view.receive_review(saving, true, Ok(Box::new(older.clone())), cx);
            assert_eq!(shown_review(view).as_deref(), Some("newer"));
            assert!(
                view.suggestions
                    .iter()
                    .any(|row| row.id == older.suggestion.id)
            );

            // Back, then a reply for the page that was left.
            let left = view.next_review_request();
            view.navigate(Area::Library, cx);
            view.receive_review(left, false, Ok(Box::new(older.clone())), cx);
            assert_eq!(shown_review(view).as_deref(), Some("newer"));

            // The analysis was replaced while its result was being read.
            let replaced = view.next_review_request();
            let plan = view.detail.as_mut().unwrap().analysis.as_mut().unwrap();
            let current = std::mem::replace(&mut plan.as_mut().unwrap().id, "restarted".into());
            view.receive_review(replaced, false, Ok(Box::new(older.clone())), cx);
            assert_eq!(shown_review(view).as_deref(), Some("newer"));
            let plan = view.detail.as_mut().unwrap().analysis.as_mut().unwrap();
            plan.as_mut().unwrap().id = current;

            // A summary read that a refresh superseded, successful or not.
            let (superseded, ..) = view.suggestion_summary.latest();
            view.suggestion_summary_outdated();
            view.receive_suggestion_summary(superseded, Ok((vec![older.clone()], vec![])));
            view.receive_suggestion_summary(superseded, Err("late failure".into()));
            let (_, results, error) = view.suggestion_summary.latest();
            assert_eq!((results, error), (0, None));
            cx.notify();
        })
    });
}

#[test]
fn one_person_above_the_explicit_floor_is_suggested_and_only_confirmed_by_hand() {
    from_settings_to_suggestion("0.9", "microphone", Expect::Name);
}

#[test]
fn one_person_without_a_floor_is_not_named() {
    from_settings_to_suggestion("", "microphone", Expect::NoFloor);
}

#[test]
fn a_reference_from_another_kind_of_source_is_not_compared() {
    from_settings_to_suggestion("0.9", "system", Expect::NoEvidence);
}

#[test]
fn changed_references_require_a_reviewed_restart() {
    from_settings_to_suggestion("0.9", "microphone", Expect::Restart);
}

#[test]
fn speaker_review_opens_the_full_comparison_and_returns_in_place() {
    from_settings_to_suggestion("0.9", "microphone", Expect::SpeakerReview);
}
