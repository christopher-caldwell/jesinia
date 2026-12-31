use super::{Action, CaptureCoverage, Workbench, source_details};
use crate::{Area, Desktop, DesktopCapture, library, prepare_desktop};
use gpui::{AppContext, TestAppContext, VisualTestContext};
use gpui::{Context, Entity};
use jesinia_application::{LibraryQueries, capture::CaptureRecoveryFiles};
use jesinia_application::{
    meeting::worker::MeetingDiscoveryQueries,
    settings::{AudioPreferencesWrites, SettingsWrites},
};
use jesinia_database::SqliteStore;
use jesinia_database::{create_empty, migrate, open_existing};
use jesinia_domain::{AudioPreferences, MeetingAudioSources, gestures::Shortcut};
use jesinia_infrastructure::native::NativeBridge;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;

mod fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/fixtures/interrupted_capture.rs"
    ));
}

#[track_caller]
fn wait(cx: &TestAppContext, view: &Entity<Workbench>, ready: impl Fn(&Workbench) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        cx.run_until_parked();
        if cx.update(|cx| ready(view.read(cx))) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "capture recovery view did not settle"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn interrupted_capture_startup_busy_review_and_scoped_import() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let runtime = Arc::new(Runtime::new().unwrap());
    let database = root.join("jesinia.db");
    let pool = runtime.block_on(async {
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        open_existing(&database).await.unwrap()
    });
    let store = SqliteStore::new(pool.clone());
    let (id, directory) = fixture::seed(root);
    let (removed, removed_directory) = fixture::seed(root);
    let before = std::fs::read(directory.join("system-raw.caf")).unwrap();
    runtime.block_on(async {
        store.save_audio_preferences(&AudioPreferences {
            meeting_audio_sources: MeetingAudioSources::System,
            microphone_uid: Some("fixture-mic".into()),
            ..Default::default()
        }).await.unwrap().expect("preferences were saved");
        store.replace_shortcuts(&[Shortcut {
            id: "fixture-shortcut".into(),
            key: "right_ctrl".into(),
            enabled: true,
            modifiers: vec![],
        }]).await.unwrap();
        sqlx::query("INSERT INTO capture_recovery_exclusions VALUES (?1, 'removed')")
            .bind(removed.recording_id()).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO recordings (id, source_key, source_kind, source_title, created_at, metadata, original)
             VALUES ('selected', 'fixture:selected', 'meeting', 'Existing title', '2020-01-01', '{}', '{}'),
                    ('unrelated', 'fixture:unrelated', 'meeting', 'Unrelated', '2020-01-01', '{}', '{}')"
        ).execute(&pool).await.unwrap();
    });
    let launch = |cx: &TestAppContext| {
        let (events, launch) = prepare_desktop(
            root.into(),
            runtime.clone(),
            jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
                .unwrap(),
            #[cfg(feature = "performance")]
            None,
            #[cfg(not(feature = "performance"))]
            (),
            DesktopCapture {
                bridge: root.join("unused-helper"),
                speech: None,
                voices: None,
            },
            None,
            true,
        )
        .unwrap();
        cx.update(|cx| launch(cx, false));
        (
            events,
            cx.update(|cx| cx.global::<Desktop>().test_handles()),
        )
    };
    let active = |view: &Workbench| view.capture_recovery.discovery_busy;
    let bridge = NativeBridge::new(root.join("unused-helper"), root.into());
    let lease = runtime
        .block_on(bridge.exclusive_access())
        .unwrap()
        .unwrap();
    // A live owner hides even trusted fixture sessions. Startup remains ready.
    {
        let cx = TestAppContext::single();
        let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
        let (_events, (_, view)) = launch(&cx);
        wait(&cx, &view, active);
        cx.update(|cx| {
            let state = view.read(cx);
            assert_eq!(state.capture_recovery.count(), 0);
            assert!(state.activity().start_meeting.is_none());
            assert!(!state.activity().recovery_attention);
        });
    }
    drop(lease);

    let cx = TestAppContext::single();
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    let (_events, (window, view)) = launch(&cx);
    wait(&cx, &view, |view| view.capture_recovery.count() == 1);
    cx.update(|cx| {
        let state = view.read(cx);
        assert!(state.area == Area::Library);
        assert!(state.activity().recovery_attention);
        assert!(state.activity().start_meeting.is_none());
        // This library has no dictation model or microphone; recovery isn't why.
        assert!(state.dictation_shortcut_blocker().is_none());
        assert!(state.dictation_stop.is_none());
    });
    assert!(
        runtime
            .block_on(store.detail(&id.recording_id()))
            .unwrap()
            .is_none()
    );

    let change = |action: fn(&mut Workbench, &mut Context<Workbench>)| {
        cx.update(|cx| view.update(cx, action));
    };
    let fire = |action| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.capture_recovery_action(id.clone(), action, cx)
            })
        })
    };
    let settled = |view: &Workbench| {
        view.capture_recovery.working.is_none() && view.capture_recovery.reading.is_none()
    };
    change(|view, cx| view.open_recording("selected".into(), cx));
    wait(&cx, &view, |view| view.detail.is_some());
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.editing_title = true;
            view.recording_tab = library::RecordingTab::Audio;
            let _ = cx.update_window(window, |_, window, cx| {
                view.title.update(cx, |input, cx| {
                    input.set_value("Unsaved fixture draft", window, cx)
                });
            });
            view.navigate(Area::Jobs, cx);
        })
    });
    wait(&cx, &view, settled);

    let lease = runtime
        .block_on(bridge.exclusive_access())
        .unwrap()
        .unwrap();
    fire(Action::Inspect);
    wait(&cx, &view, |view| settled(view) && active(view));
    cx.update(|cx| {
        let state = &view.read(cx).capture_recovery;
        assert!(state.selected.is_none());
        assert!(
            state
                .feedback
                .as_ref()
                .unwrap()
                .0
                .contains("Wait for capture")
        );
    });
    drop(lease);
    cx.run_until_parked();
    assert!(cx.update(|cx| active(view.read(cx))));
    change(Workbench::refresh_capture_recovery);
    wait(&cx, &view, |view| {
        settled(view) && view.capture_recovery.count() == 1
    });

    fire(Action::Inspect);
    wait(&cx, &view, |view| view.capture_recovery.selected.is_some());
    fire(Action::Dismiss);
    wait(&cx, &view, |view| {
        settled(view) && view.capture_recovery.count() == 0
    });
    change(|view, cx| {
        view.capture_recovery.show_dismissed = true;
        view.refresh_capture_recovery(cx);
    });
    wait(&cx, &view, settled);
    fire(Action::Inspect);
    wait(&cx, &view, |view| {
        view.capture_recovery
            .selected
            .as_ref()
            .is_some_and(|detail| detail.dismissed)
    });
    fire(Action::Restore);
    wait(&cx, &view, |view| {
        settled(view) && view.capture_recovery.count() == 1
    });
    change(|view, cx| {
        view.capture_recovery.show_dismissed = false;
        view.refresh_capture_recovery(cx);
    });
    wait(&cx, &view, |view| settled(view) && view.pending == 0);

    let mut visual = VisualTestContext::from_window(window, &cx);
    fn click(visual: &mut VisualTestContext, selector: &'static str) {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let target = visual.debug_bounds(selector).unwrap();
        visual.simulate_click(target.center(), gpui::Modifiers::none());
    }
    click(&mut visual, "inspect-interrupted-capture");
    wait(&cx, &view, |view| view.capture_recovery.selected.is_some());
    cx.update(|cx| {
        let detail = &view
            .read(cx)
            .capture_recovery
            .selected
            .as_ref()
            .unwrap()
            .session;
        assert_eq!(detail.coverage, CaptureCoverage::Partial);
        assert!(!detail.has_manifest);
        assert!(source_details(&detail.sources[0]).contains("no retained audio"));
        assert!(source_details(&detail.sources[1]).contains("offset unknown"));
    });
    click(&mut visual, "review-recover-capture");
    assert!(cx.update(|cx| view.read(cx).capture_recovery.confirming));
    assert!(
        runtime
            .block_on(store.detail(&id.recording_id()))
            .unwrap()
            .is_none()
    );
    // Any whole-library read now fails. Recovery must use the affected ID.
    runtime.block_on(async {
        sqlx::query(
            "UPDATE recordings SET source_title = CAST(X'FF' AS TEXT) WHERE id = 'unrelated'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(store.list(None).await.is_err());
    });
    click(&mut visual, "confirm-recover-capture");
    wait(&cx, &view, |view| {
        settled(view)
            && view
                .meeting_plans
                .iter()
                .any(|(row, _)| row.id == id.recording_id())
    });
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.capture_recovery.count(), 0);
        assert!(view.area == Area::Jobs);
        assert_eq!(view.requested_recording.as_deref(), Some("selected"));
        assert_eq!(
            view.title.read(cx).value().as_ref(),
            "Unsaved fixture draft"
        );
        assert!(view.editing_title);
        assert!(view.recording_tab == library::RecordingTab::Audio);
        assert!(view.last_error.is_none(), "{:?}", view.last_error);
        assert!(view.records.iter().any(|row| row.id == id.recording_id()));
    });
    runtime.block_on(async {
        let detail = store.detail(&id.recording_id()).await.unwrap().unwrap();
        assert_eq!(detail.recording.duration_ms, None);
        assert!(detail.runs.is_empty());
        assert!(
            detail
                .tracks
                .iter()
                .all(|track| track.start_offset_ms.is_none())
        );
        assert!(store.unstarted_page(None).await.unwrap().is_empty());
        assert!(
            store
                .detail(&removed.recording_id())
                .await
                .unwrap()
                .is_none()
        );
    });
    assert_eq!(
        std::fs::read(directory.join("system-raw.caf")).unwrap(),
        before
    );
    assert!(removed_directory.join("system-raw.caf").exists());
}

#[test]
fn capture_discovery_retries_missed_work_and_skips_saved_hidden_holds() {
    use crate::{Control, UiDictationObserver};
    use gpui::WindowVisibility;
    use jesinia_application::dictation::DictationObserver;
    use serde_json::json;
    use std::sync::{atomic::AtomicBool, mpsc};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    );
    let (session, _) = fixture::seed(root);
    let database = root.join("jesinia.db");
    runtime.block_on(async {
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let store = SqliteStore::new(open_existing(&database).await.unwrap());
        store
            .save_audio_preferences(&AudioPreferences {
                meeting_audio_sources: MeetingAudioSources::System,
                ..Default::default()
            })
            .await
            .unwrap()
            .expect("preferences were saved");
    });
    let (events, launch) = prepare_desktop(
        root.into(),
        runtime.clone(),
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap(),
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        DesktopCapture {
            bridge: root.join("unavailable-helper"),
            speech: None,
            voices: None,
        },
        None,
        true,
    )
    .unwrap();

    // Park the sole runtime worker after preparation. Startup posts discovery,
    // but the simulated hold can cancel the pass before it reads any files.
    let (resume, parked) = mpsc::channel();
    let (ready, worker_parked) = mpsc::channel();
    let gate = runtime.spawn(async move {
        ready.send(()).unwrap();
        parked.recv_timeout(Duration::from_secs(8)).unwrap();
    });
    worker_parked.recv_timeout(Duration::from_secs(8)).unwrap();
    let cx = TestAppContext::single();
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, owner) = cx.update(|cx| cx.global::<Desktop>().test_handles());
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    let observer = cx.update(|cx| {
        owner.update(cx, |view, _| {
            assert_eq!(view.capture_recovery.discovery_passes, 1);
            assert!(view.capture_recovery.reading.is_some());
            view.dictation_stop = Some(Arc::new(AtomicBool::new(false)));
            UiDictationObserver {
                state: view.dictation_state.clone(),
                busy: view.dictation_busy.clone(),
                events,
            }
        })
    });
    let notify = |event| {
        observer.event(event);
        cx.run_until_parked();
    };
    notify(json!({"state":"starting"}));
    cx.update(|cx| {
        let state = &owner.read(cx).capture_recovery;
        assert!(state.capture_active && state.read_requested);
    });
    // Exercise ordered start and receipt notifications before the cancelled
    // task's join result has been delivered to the workbench.
    notify(json!({"state":"inserted","receipt":{"recording_id":"saved-first"}}));
    resume.send(()).unwrap();
    runtime.block_on(gate).unwrap();
    wait(&cx, &owner, |view| view.capture_recovery.count() == 1);
    let assert_settled = |passes| {
        cx.update(|cx| {
            let state = &owner.read(cx).capture_recovery;
            assert_eq!(state.count(), 1);
            assert_eq!(state.discovery_passes, passes);
            assert!(!state.capture_active && !state.discovery_busy && !state.read_requested);
            assert!(state.reading.is_none());
            assert!(state.needs_attention());
            assert_eq!(
                state.active.as_ref().unwrap().as_ref().unwrap().sessions[0].session_id,
                session
            );
        })
    };
    assert_settled(2);

    for status in ["inserted", "retained_after_failure", "cancelled"] {
        notify(json!({"state":"starting"}));
        notify(json!({"state":"transcribing"}));
        if status == "cancelled" {
            notify(json!({"state":"cancelled","reason":"fixture cancel request"}));
        }
        cx.update(|cx| {
            let view = owner.read(cx);
            assert!(view.capture_recovery.capture_active);
            assert!(view.activity().recovery_attention);
            assert_eq!(view.capture_recovery.count(), 1);
        });
        notify(json!({"state":status,"receipt":{"recording_id":"saved-later"}}));
        assert_settled(2);
    }

    // Retry a missed snapshot that got a busy result, while preserving the
    // last settled count throughout the busy interval.
    let bridge = NativeBridge::new(root.join("unused"), root.into());
    let lease = runtime
        .block_on(bridge.exclusive_access())
        .unwrap()
        .unwrap();
    cx.update(|cx| owner.update(cx, Workbench::refresh_capture_recovery));
    wait(&cx, &owner, |view| view.capture_recovery.discovery_busy);
    assert_eq!(cx.update(|cx| owner.read(cx).capture_recovery.count()), 1);
    drop(lease);
    notify(json!({"state":"starting"}));
    notify(json!({"state":"inserted","receipt":{"recording_id":"saved-after-busy"}}));
    wait(&cx, &owner, |view| !view.capture_recovery.discovery_busy);
    assert_settled(4);

    // The native launch failure takes the real meeting failure path. Newly
    // retained evidence is discovered even though a settled snapshot exists.
    let (interrupted, _) = fixture::seed(root);
    cx.update(|cx| owner.update(cx, |view, cx| Control::StartMeeting.dispatch(view, cx)));
    wait(&cx, &owner, |view| view.capture_recovery.count() == 2);
    cx.update(|cx| {
        let view = owner.read(cx);
        let state = &view.capture_recovery;
        assert!(!state.capture_active && !state.discovery_busy);
        assert_eq!(state.discovery_passes, 5);
        assert!(view.capture_setup.recording_error.is_some());
        assert!(
            state
                .active
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .sessions
                .iter()
                .any(|row| row.session_id == interrupted)
        );
    });
}
