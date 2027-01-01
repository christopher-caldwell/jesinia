//! Model, meeting assistance and conversation playback controls through the
//! real workbench. Model and assistance states are set directly: nothing is
//! downloaded, sent or played.
use super::availability_checks::{hover_explains, shown};
use super::transcript_review_checks::{bounds, click, context};
use super::*;
use crate::meeting_assistance::ForcedState;
use crate::settings_view::SettingsTab;

/// Opens the workbench on a disposable library with one synthetic meeting.
macro_rules! workbench {
    ($root:ident, $cx:ident, $view:ident, $visual:ident, $meeting:ident) => {
        let fixture = tempfile::tempdir().unwrap();
        let $root = fixture.path().canonicalize().unwrap();
        let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
        let bridge = helper(&$root);
        fixture_library(&$root, &runtime);
        let $meeting = runtime.block_on(async {
            let pool = open_existing(&$root.join("jesinia.db")).await.unwrap();
            recording_audio_fixture::seed(&SqliteStore::new(pool), &$root, "meeting", false, None)
                .await
        });
        let reservation = jesinia_infrastructure::priority::select_reservation(
            Some("local"),
            None,
            false,
            &$root,
        )
        .unwrap();
        let (_events, launch) = prepare_desktop(
            $root.clone(),
            runtime.clone(),
            reservation,
            #[cfg(feature = "performance")]
            None,
            #[cfg(not(feature = "performance"))]
            (),
            bridge.into(),
            None,
            true,
        )
        .unwrap();
        let $cx = context();
        let _release = crate::lifecycle::desktop_tests::release_on_drop(&$cx);
        $cx.update(|cx| launch(cx, false));
        let (window, $view) = $cx.update(|cx| {
            let desktop = cx.global::<Desktop>();
            (desktop.window, desktop.view.clone())
        });
        let mut $visual = VisualTestContext::from_window(window, &$cx);
        // Tall enough that nothing needs scrolling into view.
        $visual.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(2400.)));
    };
}

fn change(cx: &TestAppContext, view: &gpui::Entity<Workbench>, edit: impl FnOnce(&mut Workbench)) {
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            edit(view);
            cx.notify();
        })
    });
    cx.run_until_parked();
}

fn edit_detail(view: &mut Workbench, edit: impl FnOnce(&mut jesinia_application::RecordingDetail)) {
    let detail = view.detail.as_mut().unwrap();
    let mut changed = (**detail).clone();
    edit(&mut changed);
    *detail = crate::reader::Document::new(changed);
}

fn go(cx: &TestAppContext, view: &gpui::Entity<Workbench>, area: Area) {
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(area, cx)));
    until(cx, |_| cx.update(|cx| !view.read(cx).busy()));
}

/// Each control keeps its place, gives the reason and ignores a click.
#[track_caller]
fn blocked(visual: &mut VisualTestContext, controls: &[&'static str], reason: &'static str) {
    for control in controls {
        hover_explains(visual, control, reason);
        click(visual, control);
    }
}

#[test]
fn local_model_controls_say_why_they_are_disabled() {
    workbench!(root, cx, view, visual, _meeting);
    go(&cx, &view, Area::Settings(SettingsTab::Models));
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.model_selection.is_some() && !view.model_list.is_empty()
        })
    });
    // Nothing is downloaded, so dictation has no model to choose.
    blocked(
        &mut visual,
        &["model-picker-Dictation"],
        "reason:NoReadyModel",
    );
    assert!(!shown(&mut visual, "blocked:model-picker-Meetings"));

    let download = bounds(&mut visual, "install-whisper-base.en");
    change(&cx, &view, |view| view.pending += 1);
    assert_eq!(bounds(&mut visual, "install-whisper-base.en"), download);
    blocked(
        &mut visual,
        &["model-picker-Meetings", "install-whisper-base.en"],
        "reason:WorkInProgress",
    );
    assert_eq!(cx.update(|cx| view.read(cx).pending), 1, "nothing started");
    change(&cx, &view, |view| view.pending -= 1);
    assert!(!shown(&mut visual, "blocked:install-whisper-base.en"));

    // Present cards as installed without any weights.
    change(&cx, &view, |view| {
        for model in &mut view.model_list {
            if ["whisper-base.en", "speakrs-community-1-coreml"].contains(&model.id.as_str()) {
                model.installed = true;
                model.verified = true;
                view.expanded_models.insert(model.id.clone());
            }
            if model.id == "speakrs-community-1-coreml" {
                model.category = "diarization".into();
                model.detail["selected"] = false.into();
                model.detail["selected_for_embeddings"] = false.into();
            }
        }
    });
    assert!(!shown(&mut visual, "blocked:model-picker-Dictation"));
    let cards = [
        "verify-whisper-base.en",
        "remove-model-whisper-base.en",
        "select-speakrs-community-1-coreml",
        "embedding-speakrs-community-1-coreml",
    ];
    change(&cx, &view, |view| view.pending += 1);
    blocked(&mut visual, &cards, "reason:WorkInProgress");
    assert!(cx.update(|cx| view.read(cx).confirm_action.is_none()));
    change(&cx, &view, |view| view.pending -= 1);
    // Enabled, removal still only asks for confirmation.
    click(&mut visual, "remove-model-whisper-base.en");
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).confirm_action.is_some()));
}

#[test]
fn meeting_assistance_settings_say_why_they_are_disabled() {
    workbench!(root, cx, view, visual, _meeting);
    go(&cx, &view, Area::Settings(SettingsTab::Privacy));
    let force = |state| change(&cx, &view, |view| view.assistance.force_state(state));
    let editor = ["meeting-provider", "meeting-model-picker"];
    let actions = ["meeting-test-connection", "meeting-allow-sharing"];

    let allow = bounds(&mut visual, "meeting-allow-sharing");
    force(ForcedState::Settings { busy: true });
    assert_eq!(bounds(&mut visual, "meeting-allow-sharing"), allow);
    blocked(&mut visual, &editor, "reason:AssistanceSettingsBusy");
    blocked(&mut visual, &actions, "reason:AssistanceSettingsBusy");
    force(ForcedState::Settings { busy: false });
    for control in ["blocked:meeting-provider", "blocked:meeting-allow-sharing"] {
        assert!(!shown(&mut visual, control));
    }

    force(ForcedState::Cli { compatible: false });
    blocked(
        &mut visual,
        &["meeting-allow-sharing"],
        "reason:CliUnavailable",
    );
    assert!(!shown(&mut visual, "blocked:meeting-test-connection"));
    force(ForcedState::Cli { compatible: true });

    let input = cx.update(|cx| view.read(cx).assistance.model_input());
    let set = |visual: &mut VisualTestContext, value: &'static str| {
        visual.update(|window, cx| {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
            view.update(cx, |_, cx| cx.notify());
        });
        cx.run_until_parked();
    };
    set(&mut visual, "not a model name");
    blocked(&mut visual, &actions, "reason:InvalidModelName");
    set(&mut visual, "");
    assert!(!shown(&mut visual, "blocked:meeting-test-connection"));
    assert!(!cx.update(|cx| view.read(cx).busy()), "nothing started");

    force(ForcedState::Sharing(true));
    force(ForcedState::Settings { busy: true });
    blocked(
        &mut visual,
        &[
            "meeting-disable-sharing",
            "meeting-auto-title",
            "meeting-auto-notes",
        ],
        "reason:AssistanceSettingsBusy",
    );
    assert!(!cx.update(|cx| view.read(cx).busy()), "nothing started");
    force(ForcedState::Settings { busy: false });
    assert!(!shown(&mut visual, "blocked:meeting-auto-title"));
    assert!(!root.join("unexpected-assistance-dispatch").exists());
}

#[test]
fn notes_titles_and_conversation_playback_say_why_they_are_disabled() {
    workbench!(root, cx, view, visual, meeting);
    let open = |cx: &TestAppContext| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.open_recording(meeting.recording.clone(), cx)
            })
        });
        until(cx, |_| {
            cx.update(|cx| view.read(cx).detail.is_some() && !view.read(cx).busy())
        });
    };

    open(&cx);
    let play = bounds(&mut visual, "play-conversation");
    assert!(shown(&mut visual, "conversation-seek"));
    let scrubber = bounds(&mut visual, "conversation-scrubber");
    assert!(
        play.right() <= scrubber.left(),
        "play button is outside the scrubber surface"
    );
    change(&cx, &view, |view| view.conversation.running = true);
    assert_eq!(bounds(&mut visual, "play-conversation").size, play.size);
    click(&mut visual, "play-conversation");
    assert!(!cx.update(|cx| view.read(cx).conversation.running));
    let set_available = |available| {
        change(&cx, &view, |view| {
            edit_detail(view, |detail| detail.tracks[0].available = available)
        })
    };
    set_available(false);
    assert_eq!(bounds(&mut visual, "play-conversation").size, play.size);
    blocked(&mut visual, &["play-conversation"], "reason:AudioMissing");
    assert!(!shown(&mut visual, "conversation-seek"));
    assert!(cx.update(|cx| view.read(cx).playback_abort.is_none()));
    set_available(true);
    assert!(!shown(&mut visual, "blocked:play-conversation"));
    // A recording that never had audio shows no playback at all.
    let tracks = cx.update(|cx| view.read(cx).detail.as_ref().unwrap().tracks.clone());
    change(&cx, &view, |view| {
        edit_detail(view, |detail| detail.tracks.clear())
    });
    assert!(!shown(&mut visual, "play-conversation"));
    change(&cx, &view, |view| {
        edit_detail(view, |detail| detail.tracks = tracks)
    });
    assert!(shown(&mut visual, "conversation-seek"));

    let force = |state| change(&cx, &view, |view| view.assistance.force_state(state));
    force(ForcedState::Sharing(true));
    change(&cx, &view, |view| {
        edit_detail(view, |detail| {
            detail.recording.title_override = None;
            detail.recording.generated_title = Some("Synthetic AI title".into());
        })
    });
    let title = bounds(&mut visual, "generate-meeting-title");
    force(ForcedState::Generating(Some("another".into())));
    assert_eq!(bounds(&mut visual, "generate-meeting-title"), title);
    blocked(
        &mut visual,
        &["generate-meeting-title"],
        "reason:GeneratingElsewhere",
    );
    force(ForcedState::Generating(Some(meeting.recording.clone())));
    hover_explains(
        &mut visual,
        "generate-meeting-title",
        "reason:GeneratingHere",
    );
    force(ForcedState::Generating(None));
    assert!(!shown(&mut visual, "blocked:generate-meeting-title"));

    click(&mut visual, "notes-tab");
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    // Reading the notes reloads the saved preferences.
    force(ForcedState::Sharing(true));
    for (generating, reason) in [
        ("another".to_owned(), "reason:GeneratingElsewhere"),
        (meeting.recording.clone(), "reason:GeneratingHere"),
    ] {
        force(ForcedState::Generating(Some(generating)));
        blocked(&mut visual, &["generate-meeting-notes"], reason);
    }
    force(ForcedState::Generating(None));
    assert!(!shown(&mut visual, "blocked:generate-meeting-notes"));
    force(ForcedState::Template { saving: true });
    blocked(
        &mut visual,
        &["meeting-save-template"],
        "reason:SavingTemplate",
    );
    force(ForcedState::Template { saving: false });
    assert!(!shown(&mut visual, "blocked:meeting-save-template"));
    change(&cx, &view, |view| {
        edit_detail(view, |detail| detail.segments.clear())
    });
    blocked(
        &mut visual,
        &["generate-meeting-notes"],
        "reason:NoTranscript",
    );
    assert!(!cx.update(|cx| view.read(cx).busy()), "nothing started");
    assert!(!root.join("unexpected-assistance-dispatch").exists());
}
