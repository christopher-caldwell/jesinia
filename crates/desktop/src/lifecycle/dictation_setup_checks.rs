//! The inline Dictation setup through the real workbench, from an empty
//! library to ready, broken and repaired. The helper and model are simulated:
//! no permission, device or download here is real.
use super::availability_checks::{hover_explains, shown};
use super::transcript_review_checks::{bounds, click, context};
use super::*;
use crate::availability::Blocker;
use gpui::{Entity, px};
use jesinia_application::settings::{
    AudioPreferencesQueries, AudioPreferencesWrites, SettingsQueries, SettingsWrites,
};

const STEPS: [&str; 5] = [
    "dictation-setup",
    "setup-shortcut",
    "setup-microphone",
    "setup-model",
    "setup-permission",
];

/// Which of the setup panel and its steps are on screen.
fn steps(visual: &mut VisualTestContext) -> Vec<&'static str> {
    STEPS
        .into_iter()
        .filter(|step| shown(visual, step))
        .collect()
}

fn settled(cx: &TestAppContext, view: &Entity<Workbench>) {
    cx.run_until_parked();
    until(cx, |_| cx.update(|cx| !view.read(cx).busy()));
    cx.run_until_parked();
}

fn change(cx: &TestAppContext, view: &Entity<Workbench>, edit: impl FnOnce(&mut Workbench)) {
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            edit(view);
            cx.notify();
        })
    });
    cx.run_until_parked();
}

fn label(cx: &TestAppContext) -> &'static str {
    read(cx).dictation_label()
}

fn check_again(cx: &TestAppContext, view: &Entity<Workbench>, visual: &mut VisualTestContext) {
    click(visual, "setup-check-again");
    settled(cx, view);
}

#[test]
fn dictation_setup_leads_from_first_launch_to_ready_and_back() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    // A new library with one earlier dictation: no shortcut, microphone or model.
    let store = runtime.block_on(async {
        let database = root.join("jesinia.db");
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let store = SqliteStore::new(open_existing(&database).await.unwrap());
        recording_audio_fixture::seed(&store, &root, "dictation", false, None).await;
        store
    });
    fs::write(root.join("denied-all"), []).unwrap();
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
            .unwrap();
    let (events, launch) = prepare_desktop(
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
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(2400.)));
    settled(&cx, &view);

    // Setup is what a new person sees, with the earlier history still there.
    // The status is right before the page has been opened.
    assert_eq!(label(&cx), "Dictation: Not set up");
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(Area::Dictation, cx)));
    settled(&cx, &view);
    assert_eq!(steps(&mut visual), STEPS);
    assert_eq!(label(&cx), "Dictation: Not set up");
    assert_eq!(read(&cx).dictation, DictationStatus::Off);
    assert!(shown(&mut visual, "dictation-audio-actions-0"));
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::NoShortcut));
    hover_explains(&mut visual, "start-listening", "reason:NoShortcut");
    menu_action(&cx, &events, Control::EnableDictation);
    cx.run_until_parked();
    assert!(!read(&cx).has_listener);

    // Looking changes nothing and fetches nothing.
    assert!(!root.join("models").exists());
    assert!(!root.join("listeners").exists());

    // Each refused permission has its own explicit way to System Settings.
    for (button, pane) in [
        ("setup-open-microphone", "Privacy_Microphone"),
        ("setup-open-accessibility", "Privacy_Accessibility"),
        ("setup-open-input-monitoring", "Privacy_ListenEvent"),
    ] {
        click(&mut visual, button);
        assert!(cx.opened_url().unwrap().ends_with(pane), "{button}");
    }

    // A hold key: added, then turned off, turned on again and removed.
    click(&mut visual, "setup-add-right-control");
    settled(&cx, &view);
    assert!(!shown(&mut visual, "setup-shortcut"));
    assert_eq!(runtime.block_on(store.shortcuts()).unwrap().len(), 1);
    assert!(!root.join("listeners").exists());
    assert_eq!(
        read(&cx).enable_dictation,
        Some(Blocker::NoMicrophoneChosen)
    );
    hover_explains(&mut visual, "start-listening", "reason:NoMicrophoneChosen");

    change(&cx, &view, |view| view.shortcuts[0].enabled = false);
    assert!(shown(&mut visual, "setup-shortcut"));
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::ShortcutsOff));
    hover_explains(&mut visual, "start-listening", "reason:ShortcutsOff");
    click(&mut visual, "setup-turn-on-0");
    settled(&cx, &view);
    assert!(!shown(&mut visual, "setup-shortcut"));
    assert!(runtime.block_on(store.shortcuts()).unwrap()[0].enabled);
    change(&cx, &view, |view| view.shortcuts.clear());
    assert!(shown(&mut visual, "setup-shortcut"));
    click(&mut visual, "setup-add-right-control");
    settled(&cx, &view);

    // The microphone: unchosen, gone, none at all, then back. Choosing happens
    // in a native menu, so the saved choice is set directly.
    assert!(shown(&mut visual, "microphone-picker"));
    let mut chosen = runtime.block_on(store.audio_preferences()).unwrap();
    chosen.microphone_uid = Some("fixture-mic".into());
    let chosen = runtime
        .block_on(store.save_audio_preferences(&chosen))
        .unwrap()
        .unwrap();
    change(&cx, &view, |view| view.audio_preferences = chosen);
    assert!(!shown(&mut visual, "setup-microphone"));
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::ModelNotReady));
    hover_explains(&mut visual, "start-listening", "reason:ModelNotReady");
    // A configured backup keeps dictation ready when the preferred input is gone.
    let mut with_backup = cx.update(|cx| view.read(cx).audio_preferences.clone());
    with_backup.meeting_backup_microphone_uid = Some("fixture-backup".into());
    let saved = runtime
        .block_on(store.save_audio_preferences(&with_backup))
        .unwrap()
        .unwrap();
    change(&cx, &view, |view| view.audio_preferences = saved.clone());
    change(&cx, &view, |view| {
        view.devices =
            serde_json::json!({"devices":[{"uid":"fixture-backup","name":"Fixture backup"}]});
    });
    // Disconnected primary: preferred UID is saved, device is absent.
    assert!(!shown(&mut visual, "setup-microphone"));
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::ModelNotReady));
    // Missing primary UID: only the configured backup is selected.
    let mut backup_only = saved.clone();
    backup_only.microphone_uid = None;
    change(&cx, &view, |view| {
        view.audio_preferences = backup_only.clone();
    });
    assert!(!shown(&mut visual, "setup-microphone"));
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::ModelNotReady));
    change(&cx, &view, |view| {
        view.devices =
            serde_json::json!({"devices":[{"uid":"other-mic","name":"Other microphone"}]});
    });
    assert!(shown(&mut visual, "setup-microphone"));
    assert_eq!(
        read(&cx).enable_dictation,
        Some(Blocker::DictationMicrophoneUnavailable)
    );
    change(&cx, &view, |view| {
        view.devices =
            serde_json::json!({"devices":[{"uid":"fixture-backup","name":"Fixture backup"}]});
        view.audio_preferences = saved.clone();
    });
    assert!(!shown(&mut visual, "setup-microphone"));
    change(&cx, &view, |view| {
        view.devices =
            serde_json::json!({"devices":[{"uid":"other-mic","name":"Other microphone"}]});
    });
    assert!(shown(&mut visual, "setup-microphone"));
    assert_eq!(
        read(&cx).enable_dictation,
        Some(Blocker::DictationMicrophoneUnavailable)
    );
    change(&cx, &view, |view| {
        view.devices =
            serde_json::json!({"devices":[{"uid":"fixture-mic","name":"Fixture microphone"}]});
    });
    assert!(!shown(&mut visual, "setup-microphone"));
    fs::write(root.join("missing-mic"), []).unwrap();
    check_again(&cx, &view, &mut visual);
    assert!(shown(&mut visual, "setup-microphone"));
    assert_eq!(
        read(&cx).enable_dictation,
        Some(Blocker::DictationMicrophoneUnavailable)
    );
    hover_explains(
        &mut visual,
        "start-listening",
        "reason:DictationMicrophoneUnavailable",
    );
    change(&cx, &view, |view| {
        view.devices = serde_json::json!({"devices": []});
    });
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::NoMicrophoneFound));
    fs::remove_file(root.join("missing-mic")).unwrap();
    check_again(&cx, &view, &mut visual);
    assert!(!shown(&mut visual, "setup-microphone"));

    // The model. These files stand in for a download the person asked for.
    assert!(shown(&mut visual, "setup-model"));
    assert!(!root.join("models/whisper-base.en").exists());
    verified_model_fixture(&root);
    check_again(&cx, &view, &mut visual);
    assert_eq!(steps(&mut visual), ["dictation-setup", "setup-permission"]);
    // Permissions don't stop Enable, which is how macOS learns of the app.
    assert_eq!(read(&cx).enable_dictation, None);
    assert_eq!(label(&cx), "Dictation: Not set up");
    // Backup-only, including a missing primary UID, enables dictation.
    let mut backup_only = saved.clone();
    backup_only.microphone_uid = None;
    change(&cx, &view, |view| {
        view.audio_preferences = backup_only;
        view.devices =
            serde_json::json!({"devices":[{"uid":"fixture-backup","name":"Fixture backup"}]});
    });
    assert!(!shown(&mut visual, "setup-microphone"));
    assert_eq!(read(&cx).enable_dictation, None);
    change(&cx, &view, |view| {
        view.audio_preferences = saved.clone();
        view.devices =
            serde_json::json!({"devices":[{"uid":"fixture-mic","name":"Fixture microphone"}]});
    });
    assert_eq!(read(&cx).enable_dictation, None);

    // A failed permission check says so instead of claiming all is well.
    fs::remove_file(root.join("denied-all")).unwrap();
    fs::write(root.join("fail-permissions"), []).unwrap();
    check_again(&cx, &view, &mut visual);
    assert!(shown(&mut visual, "setup-check-failed"));
    fs::remove_file(root.join("fail-permissions")).unwrap();
    change(&cx, &view, |view| {
        view.capture_setup.refreshing_inputs = true
    });
    hover_explains(
        &mut visual,
        "setup-check-again",
        "reason:CheckingDictationSetup",
    );
    change(&cx, &view, |view| {
        view.capture_setup.refreshing_inputs = false
    });

    // Ready and simply off.
    check_again(&cx, &view, &mut visual);
    assert!(steps(&mut visual).is_empty());
    assert_eq!(label(&cx), "Dictation: Off");
    assert!(!root.join("listeners").exists());

    // Not yet asked for the microphone is a note, not a missing step.
    fs::write(root.join("revoked-microphone"), []).unwrap();
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(Area::Dictation, cx)));
    settled(&cx, &view);
    assert!(steps(&mut visual).is_empty());
    assert!(shown(&mut visual, "setup-microphone-ask"));
    assert_eq!(label(&cx), "Dictation: Off");
    fs::remove_file(root.join("revoked-microphone")).unwrap();

    // Coming back from System Settings re-reads what changed there.
    fs::write(root.join("revoked-monitoring"), []).unwrap();
    visual.deactivate_window();
    visual.update(|window, _| window.activate_window());
    settled(&cx, &view);
    assert_eq!(steps(&mut visual), ["dictation-setup", "setup-permission"]);
    assert!(shown(&mut visual, "setup-open-input-monitoring"));
    assert!(!shown(&mut visual, "setup-open-accessibility"));
    fs::remove_file(root.join("revoked-monitoring")).unwrap();
    check_again(&cx, &view, &mut visual);
    assert!(steps(&mut visual).is_empty());

    // Enabling and disabling stay explicit, and the history stays put.
    click(&mut visual, "start-listening");
    until(&cx, |state| state.dictation == DictationStatus::Listening);
    assert!(steps(&mut visual).is_empty());
    assert!(shown(&mut visual, "dictation-audio-actions-0"));
    menu_action(&cx, &events, Control::DisableDictation);
    until(&cx, |state| state.dictation == DictationStatus::Off);
    settled(&cx, &view);
    assert_eq!(label(&cx), "Dictation: Off");

    // Removing the key later brings the setup back, menu and view agreeing.
    change(&cx, &view, |view| view.shortcuts.clear());
    assert_eq!(label(&cx), "Dictation: Not set up");
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::NoShortcut));
    assert!(shown(&mut visual, "dictation-setup"));
    assert!(shown(&mut visual, "dictation-audio-actions-0"));
    bounds(&mut visual, "setup-add-right-control");
}

#[test]
fn backup_only_dictation_enables_and_silently_restores_without_primary_uid() {
    use crate::startup::{listener_preferences, save_listener_preferences};
    use jesinia_application::settings::ListenerStartupPreferences;
    use jesinia_domain::gestures::Shortcut;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let store = runtime.block_on(async {
        let database = root.join("jesinia.db");
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let store = SqliteStore::new(open_existing(&database).await.unwrap());
        store
            .save_audio_preferences(&jesinia_domain::AudioPreferences {
                microphone_uid: None,
                meeting_backup_microphone_uid: Some("fixture-mic".into()),
                meeting_audio_sources: jesinia_domain::MeetingAudioSources::Microphone,
                ..Default::default()
            })
            .await
            .unwrap()
            .unwrap();
        store
            .replace_shortcuts(&[Shortcut {
                id: "fixture".into(),
                key: "right_ctrl".into(),
                modifiers: vec![],
                enabled: true,
            }])
            .await
            .unwrap();
        store
    });
    verified_model_fixture(&root);
    fs::create_dir_all(root.join("clipboard-recovery")).unwrap();
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
            .unwrap();
    let (events, launch) = prepare_desktop(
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
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Off
            && activity.enable_dictation.is_none()
            && !activity.has_listener
    });

    // Enable uses the backup as the saved microphone even though no primary UID exists.
    menu_action(&cx, &events, Control::EnableDictation);
    cx.run_until_parked();
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Listening && activity.has_listener
    });
    assert_eq!(
        fs::read_to_string(root.join("listeners")).unwrap(),
        "start\n"
    );
    menu_action(&cx, &events, Control::DisableDictation);
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Off && !activity.has_listener
    });

    // Silent restore resolves the same backup-only selection.
    let saved = ListenerStartupPreferences {
        restore_listener: true,
        listener_requested: true,
    };
    save_listener_preferences(&root, saved).unwrap();
    cx.update(|cx| {
        let view = cx.global::<Desktop>().view.clone();
        view.update(cx, |view, _| {
            view.listener_preferences = listener_preferences(&root).unwrap();
        });
    });
    events.send(AppEvent::RestoreDictation).unwrap();
    cx.run_until_parked();
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Listening && activity.has_listener
    });
    assert_eq!(
        fs::read_to_string(root.join("silent-listeners")).unwrap(),
        "start\n"
    );
    menu_action(&cx, &events, Control::DisableDictation);
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Off && !activity.has_listener
    });

    // A saved backup change after the screen was loaded refuses the stale start.
    let mut changed = runtime.block_on(store.audio_preferences()).unwrap();
    changed.meeting_backup_microphone_uid = None;
    runtime
        .block_on(store.save_audio_preferences(&changed))
        .unwrap()
        .unwrap();
    let before = fs::read_to_string(root.join("listeners")).unwrap();
    menu_action(&cx, &events, Control::EnableDictation);
    cx.run_until_parked();
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Failed && !activity.has_listener
    });
    assert_eq!(fs::read_to_string(root.join("listeners")).unwrap(), before);
    assert!(
        cx.update(|cx| {
            cx.global::<Desktop>()
                .view
                .read(cx)
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("Recording settings changed"))
        }),
        "stale backup settings should refuse the listener start"
    );
}
