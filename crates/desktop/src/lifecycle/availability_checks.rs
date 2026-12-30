//! The recording and dictation controls through the real workbench: what is
//! disabled, why, and that hovering says so. The helper is simulated.
use super::transcript_review_checks::{bounds, click, context};
use super::*;
use crate::availability::Blocker;
use crate::settings_view::SettingsTab;
use gpui::{Modifiers, point, px};

/// Draws, then returns whether the selector is on screen.
fn shown(visual: &mut VisualTestContext, selector: &'static str) -> bool {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.debug_bounds(selector).is_some()
}

#[track_caller]
fn hover_explains(visual: &mut VisualTestContext, control: &'static str, reason: &'static str) {
    let rect = bounds(visual, control);
    for position in [point(px(1.), px(1.)), rect.center()] {
        visual.simulate_mouse_move(position, None, Modifiers::none());
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
    }
    assert!(shown(visual, reason), "{control} did not show {reason}");
}

#[test]
fn recording_and_dictation_controls_say_why_they_are_disabled() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap();
    let (_events, launch) = prepare_desktop(
        root.to_path_buf(),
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
    visual.simulate_resize(gpui::size(px(1100.), px(900.)));
    let idle = |cx: &TestAppContext| {
        until(cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                !view.busy() && view.devices["devices"].is_array()
            })
        })
    };
    let change = |cx: &TestAppContext, edit: &dyn Fn(&mut Workbench)| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                edit(view);
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    let go = |cx: &TestAppContext, area| {
        cx.update(|cx| view.update(cx, |view, cx| view.navigate(area, cx)));
        cx.run_until_parked();
    };

    // Meeting: the header button, the status menu state and the tooltip agree.
    go(&cx, Area::Capture);
    idle(&cx);
    assert_eq!(read(&cx).start_meeting, None);
    assert!(!shown(&mut visual, "blocked:start-recording"));
    let button = bounds(&mut visual, "start-recording");

    change(&cx, &|view| {
        view.devices = serde_json::json!({"devices": []});
    });
    assert_eq!(read(&cx).start_meeting, Some(Blocker::NoMicrophoneFound));
    assert_eq!(bounds(&mut visual, "start-recording"), button);
    hover_explains(&mut visual, "start-recording", "reason:NoMicrophoneFound");
    click(&mut visual, "start-recording");
    cx.run_until_parked();
    assert_eq!(read(&cx).meeting, MeetingStatus::Idle);
    assert!(!root.join("meetings").exists());

    change(&cx, &|view| {
        view.devices = serde_json::json!({"devices":[{"uid":"other-mic","name":"Other"}]});
    });
    assert_eq!(
        read(&cx).start_meeting,
        Some(Blocker::ChosenMicrophoneUnavailable)
    );
    change(&cx, &|view| view.capture_setup.refreshing_inputs = true);
    assert_eq!(read(&cx).start_meeting, Some(Blocker::CheckingMicrophones));
    hover_explains(&mut visual, "start-recording", "reason:CheckingMicrophones");

    change(&cx, &|view| {
        view.capture_setup.refreshing_inputs = false;
        view.devices =
            serde_json::json!({"devices":[{"uid":"fixture-mic","name":"Fixture microphone"}]});
    });
    assert_eq!(read(&cx).start_meeting, None);
    assert!(!shown(&mut visual, "reason:CheckingMicrophones"));
    click(&mut visual, "start-recording");
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    assert_eq!(read(&cx).stop_meeting, None);
    assert!(!shown(&mut visual, "blocked:stop-recording"));

    // Recording settings are fixed while the meeting runs.
    go(&cx, Area::Settings(SettingsTab::Recording));
    hover_explains(
        &mut visual,
        "recording-source-gate-0",
        "reason:RecordingMeeting",
    );
    hover_explains(&mut visual, "microphone-picker", "reason:RecordingMeeting");
    hover_explains(
        &mut visual,
        "refresh-audio-devices",
        "reason:RecordingMeeting",
    );

    go(&cx, Area::Capture);
    click(&mut visual, "stop-recording");
    assert_eq!(read(&cx).stop_meeting, Some(Blocker::SavingMeeting));
    hover_explains(&mut visual, "stop-recording", "reason:SavingMeeting");
    until(&cx, |state| state.meeting == MeetingStatus::Idle);
    idle(&cx);

    // Dictation: each real cause has its own words, updated in place.
    go(&cx, Area::Dictation);
    assert_eq!(read(&cx).enable_dictation, None);
    let button = bounds(&mut visual, "start-listening");
    let saved = cx.update(|cx| view.read(cx).shortcuts.clone());
    change(&cx, &|view| view.shortcuts.clear());
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::NoShortcut));
    assert_eq!(bounds(&mut visual, "start-listening"), button);
    hover_explains(&mut visual, "start-listening", "reason:NoShortcut");
    click(&mut visual, "start-listening");
    cx.run_until_parked();
    assert!(!read(&cx).has_listener);
    assert!(!root.join("listeners").exists());

    let mut off = saved.clone();
    off[0].enabled = false;
    change(&cx, &|view| view.shortcuts = off.clone());
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::ShortcutsOff));
    assert!(!shown(&mut visual, "reason:NoShortcut"));
    hover_explains(&mut visual, "start-listening", "reason:ShortcutsOff");

    change(&cx, &|view| {
        view.shortcuts = saved.clone();
        view.recording_shortcut = Some(Instant::now());
    });
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::RecordingShortcut));
    hover_explains(&mut visual, "start-listening", "reason:RecordingShortcut");
    change(&cx, &|view| view.recording_shortcut = None);
    assert_eq!(read(&cx).enable_dictation, None);
    assert!(!shown(&mut visual, "blocked:start-listening"));

    // Shortcut editing waits for other work and says so.
    go(&cx, Area::Settings(SettingsTab::Dictation));
    change(&cx, &|view| view.pending += 1);
    hover_explains(&mut visual, "toggle-binding-0", "reason:WorkInProgress");
    change(&cx, &|view| view.pending -= 1);
    assert!(!shown(&mut visual, "blocked:toggle-binding-0"));

    // Shutdown states reach the status menu even though the window is replaced.
    change(&cx, &|view| view.update_installing = true);
    let activity = read(&cx);
    assert_eq!(activity.start_meeting, Some(Blocker::InstallingUpdate));
    assert_eq!(activity.enable_dictation, Some(Blocker::InstallingUpdate));
    assert_eq!(activity.quit, Some(Blocker::InstallingUpdate));
    change(&cx, &|view| view.update_installing = false);
}
