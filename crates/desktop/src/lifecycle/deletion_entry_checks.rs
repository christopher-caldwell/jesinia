//! Delete recording… from the recording actions menu and the Library row menu, on
//! synthetic recordings.
use super::availability_checks::shown;
use super::transcript_review_checks::{bounds, click, context, open_actions, press};
use super::*;
use gpui::{Modifiers, MouseButton};
use jesinia_application::{
    LibraryQueries,
    storage::content::{ContentRetentionWrites, SetContentProtectionInput},
};

fn right_click(visual: &mut VisualTestContext, row: &'static str) {
    let at = bounds(visual, row).center();
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
}

#[test]
fn direct_deletion_entries_bind_their_recording_and_keep_the_review() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, open, other) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let open = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let other = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        (store, open, other)
    });
    let row = |id: &str| -> &'static str { format!("recording-row:{id}").leak() };
    let other_row = row(&other.recording);
    let exists = |id: &str| runtime.block_on(store.detail(id)).unwrap().is_some();
    let protect = |keep, expected_revision| {
        runtime
            .block_on(store.set_content_protection(&SetContentProtectionInput {
                recording_id: other.recording.clone(),
                keep_indefinitely: keep,
                expected_revision,
            }))
            .unwrap();
    };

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
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let open_first = || {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.open_recording(open.recording.clone(), cx)
            })
        });
        until(&cx, |_| {
            cx.update(|cx| view.read(cx).detail.is_some() && !view.read(cx).busy())
        });
    };
    let selected = || {
        cx.update(|cx| {
            view.read(cx)
                .detail
                .as_ref()
                .map(|detail| detail.recording.id.clone())
        })
    };
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    open_first();

    // The menu neither selects its row nor deletes, and can be dismissed.
    right_click(&mut visual, other_row);
    assert!(shown(&mut visual, "recording-menu"));
    press(&mut visual, "escape");
    assert!(!shown(&mut visual, "recording-menu"));
    right_click(&mut visual, other_row);
    click(&mut visual, "desktop-navigation");
    assert!(!shown(&mut visual, "recording-menu"));
    assert_eq!(selected(), Some(open.recording.clone()));
    assert_eq!(target(), None);
    open_first();

    // The row's recording, not the open one, goes straight to its review.
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert_eq!(target(), Some(other.recording.clone()));
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    assert!(!shown(&mut visual, "review-transcript-deletion"));
    assert!(exists(&other.recording) && other.files[0].is_file());
    click(&mut visual, "cancel-transcript-deletion");
    wait();
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(exists(&other.recording) && other.files[0].is_file());
    assert_eq!(target(), None);
    assert_eq!(selected(), Some(open.recording.clone()));

    // Protection blocks the direct entry too.
    protect(true, 0);
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "review-transcript-deletion"));
    assert!(shown(&mut visual, "manage-deletion-audio"));
    assert!(exists(&other.recording) && other.files[0].is_file());
    click(&mut visual, "close-transcript-deletion");
    protect(false, 1);

    // A change after the review stops its confirmation.
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    wait();
    protect(true, 2);
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(exists(&other.recording) && other.files[0].is_file());
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    click(&mut visual, "close-transcript-deletion");
    protect(false, 3);

    // Leaving before the check returns drops it without starting a review.
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    open_first();
    wait();
    assert_eq!(target(), None);
    assert_eq!(selected(), Some(open.recording.clone()));

    // Deleting another row keeps the open recording selected.
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    wait();
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(!exists(&other.recording) && !other.files[0].exists());
    assert_eq!(selected(), Some(open.recording.clone()));
    assert!(exists(&open.recording) && open.files[0].is_file());
    assert!(!shown(&mut visual, other_row));

    // Actions deletes the open recording through the same single confirmation.
    open_actions(&mut visual, "delete-recording");
    click(&mut visual, "delete-recording");
    wait();
    assert_eq!(target(), Some(open.recording.clone()));
    assert!(exists(&open.recording));
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(!exists(&open.recording) && !open.files[0].exists());
    assert_eq!(selected(), None);
    assert!(!shown(&mut visual, row(&open.recording)));
}

#[test]
fn deletion_review_tells_same_title_same_minute_recordings_apart() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let starts = ["2026-01-02T14:03:05Z", "2026-01-02T14:03:41Z"];
    let ids = runtime.block_on(async {
        let pool = open_existing(&database).await.unwrap();
        let store = SqliteStore::new(pool.clone());
        let mut ids = Vec::new();
        for (start, duration) in starts.into_iter().zip([11_000_i64, 13_000]) {
            let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
            sqlx::query("UPDATE recordings SET created_at = ?, duration_ms = ? WHERE id = ?")
                .bind(start)
                .bind(duration)
                .bind(&seeded.recording)
                .execute(&pool)
                .await
                .unwrap();
            ids.push(seeded.recording);
        }
        ids
    });
    let expected: Vec<&'static str> = starts
        .into_iter()
        .zip(["0:11", "0:13"])
        .map(|(start, duration)| {
            let started = chrono::DateTime::parse_from_rfc3339(start)
                .unwrap()
                .with_timezone(&chrono::Local)
                .format("%b %-d, %Y at %-I:%M:%S %p");
            &*format!("deletion-target:{started} · Duration {duration}").leak()
        })
        .collect();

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
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ids[0].clone(), cx)));
    until(&cx, |_| {
        cx.update(|cx| view.read(cx).detail.is_some() && !view.read(cx).busy())
    });

    // The unselected row first, then the open one.
    for (index, other) in [(1, 0), (0, 1)] {
        right_click(&mut visual, format!("recording-row:{}", ids[index]).leak());
        click(&mut visual, "context-delete-recording");
        wait();
        assert!(shown(&mut visual, "confirm-transcript-deletion"));
        assert!(shown(&mut visual, expected[index]));
        assert!(!shown(&mut visual, expected[other]));
        click(&mut visual, "cancel-transcript-deletion");
        wait();
        assert!(!shown(&mut visual, "close-transcript-deletion"));
    }
}
