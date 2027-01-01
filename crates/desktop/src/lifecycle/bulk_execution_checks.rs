//! Delete N recordings on the reviewed page, on synthetic recordings that share
//! a title. A held database writer keeps a confirmed set from starting.
use super::availability_checks::shown;
use super::transcript_review_checks::{bounds, click, context, press};
use super::*;
use crate::Blocker;
use gpui::Modifiers;
use sqlx::Connection;

#[test]
fn confirmed_bulk_deletion_is_bound_to_what_was_reviewed_and_reports_each_recording() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (pool, seeds) = runtime.block_on(async {
        let pool = open_existing(&database).await.unwrap();
        let store = SqliteStore::new(pool.clone());
        let mut seeds = Vec::new();
        for _ in 0..5 {
            seeds.push(recording_audio_fixture::seed(&store, &root, "meeting", false, None).await);
        }
        (pool, seeds)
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

    let listed = || {
        cx.update(|cx| {
            view.read(cx)
                .records
                .iter()
                .map(|row| row.id.clone())
                .collect::<Vec<_>>()
        })
    };
    let ids = listed();
    assert_eq!(ids.len(), 5);
    let file = |id: &str| {
        seeds
            .iter()
            .find(|seed| seed.recording == id)
            .unwrap()
            .files[0]
            .clone()
    };
    let named = |prefix: &str, id: &str| -> &'static str { format!("{prefix}:{id}").leak() };
    let selected = || {
        cx.update(|cx| {
            view.read(cx)
                .selected_recordings()
                .iter()
                .map(|recording| recording.id.clone())
                .collect::<Vec<_>>()
        })
    };
    let status = || cx.update(|cx| view.read(cx).status.clone());
    let opened = || {
        cx.update(|cx| {
            view.read(cx)
                .detail
                .as_ref()
                .map(|detail| detail.recording.id.clone())
        })
    };
    // (live receipts, deletions)
    let saved = || -> (i64, i64) {
        runtime.block_on(async {
            sqlx::query_as(
                "SELECT (SELECT count(*) FROM content_removal_reviews WHERE cancelled_at_ms IS NULL),
                (SELECT count(*) FROM transcript_deletions)",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        })
    };
    let lock = || {
        runtime.block_on(async {
            let mut writer =
                sqlx::SqliteConnection::connect(&format!("sqlite://{}", database.display()))
                    .await
                    .unwrap();
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut writer)
                .await
                .unwrap();
            writer
        })
    };
    let unlock = |mut writer: sqlx::SqliteConnection| {
        runtime.block_on(async {
            sqlx::query("ROLLBACK").execute(&mut writer).await.unwrap();
        });
    };
    let pick = |visual: &mut VisualTestContext, id: &str, modifiers: Modifiers| {
        let at = bounds(visual, named("recording-row", id)).center();
        visual.simulate_click(at, modifiers);
        visual.run_until_parked();
        wait();
    };
    let select = |visual: &mut VisualTestContext, rows: &[&String]| {
        pick(visual, rows[0], Modifiers::none());
        for row in &rows[1..] {
            pick(visual, row, Modifiers::command());
        }
        assert_eq!(selected().len(), rows.len());
    };
    let review = |visual: &mut VisualTestContext, rows: &[&String]| {
        select(visual, rows);
        click(visual, "review-bulk-deletion");
        wait();
        assert!(shown(visual, "confirm-bulk-deletion"));
    };
    let untouched = |visual: &mut VisualTestContext, rows: &[&String]| {
        for row in rows {
            assert!(shown(visual, named("bulk-untouched", row)));
            assert!(file(row).is_file());
        }
        assert_eq!(saved(), (0, 0));
    };
    let first_two = [&ids[0], &ids[1]];

    // Escape after confirming, before anything starts, stops all of it.
    review(&mut visual, &first_two);
    let writer = lock();
    click(&mut visual, "confirm-bulk-deletion");
    assert!(!shown(&mut visual, "confirm-bulk-deletion"));
    press(&mut visual, "escape");
    assert!(shown(&mut visual, "bulk-deletion"));
    unlock(writer);
    wait();
    untouched(&mut visual, &first_two);
    assert!(shown(
        &mut visual,
        "bulk-result:Deleted 0 of 2 recordings. The rest were stopped."
    ));
    click(&mut visual, "close-bulk-deletion");
    assert_eq!(selected(), [ids[0].clone(), ids[1].clone()]);

    // So does leaving the page. The outcome is there on return.
    review(&mut visual, &first_two);
    let writer = lock();
    click(&mut visual, "confirm-bulk-deletion");
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(Area::Speakers, cx)));
    visual.run_until_parked();
    assert!(!shown(&mut visual, "bulk-deletion"));
    unlock(writer);
    wait();
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(Area::Library, cx)));
    wait();
    untouched(&mut visual, &first_two);
    click(&mut visual, "close-bulk-deletion");

    // A search still waiting to run takes the confirmation away.
    let search = |text: &str| {
        cx.update(|cx| {
            let search = view.read(cx).search.clone();
            window
                .update(cx, |_, window, cx| {
                    search.update(cx, |input, cx| input.set_value(text, window, cx))
                })
                .unwrap();
        });
    };
    // The receipts are retired in the background, so the held writer shows the
    // page is gone before either that or the rows catch up.
    review(&mut visual, &first_two);
    assert_eq!(saved(), (2, 0));
    let writer = lock();
    search("nothing-matches");
    visual.run_until_parked();
    assert!(!shown(&mut visual, "bulk-deletion"));
    assert_eq!(listed().len(), 5, "the rows have not caught up");
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).bulk_review_blocker(cx),
            Some(Blocker::SearchPending)
        )
    });
    assert_eq!(saved(), (2, 0), "retirement cannot have written yet");
    unlock(writer);
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy()) && saved() == (0, 0)
    });
    assert!(file(&ids[0]).is_file() && file(&ids[1]).is_file());
    search("");
    wait();

    // Cancelling a review late does not replace newer status.
    review(&mut visual, &first_two);
    let writer = lock();
    click(&mut visual, "close-bulk-deletion");
    cx.update(|cx| view.update(cx, |view, _| view.status = "Newer work".into()));
    unlock(writer);
    wait();
    assert_eq!(status(), "Newer work");
    assert_eq!(saved(), (0, 0));

    // The second deletion fails after it is reserved; the third never starts.
    let three = [&ids[0], &ids[1], &ids[2]];
    review(&mut visual, &three);
    runtime
        .block_on(
            sqlx::query(
                "CREATE TRIGGER synthetic_stop BEFORE INSERT ON transcript_deletions
                WHEN (SELECT count(*) FROM transcript_deletions) > 0
                BEGIN SELECT RAISE(ABORT, 'synthetic'); END",
            )
            .execute(&pool),
        )
        .unwrap();
    click(&mut visual, "confirm-bulk-deletion");
    wait();
    assert!(shown(&mut visual, named("bulk-completed", &ids[0])));
    assert!(shown(&mut visual, named("bulk-recovery", &ids[1])));
    assert!(shown(&mut visual, named("bulk-untouched", &ids[2])));
    assert!(shown(
        &mut visual,
        "bulk-result:Deleted 1 of 3 recordings. Stopped at the first problem."
    ));
    assert!(!file(&ids[0]).exists() && file(&ids[1]).is_file() && file(&ids[2]).is_file());
    assert!(!listed().contains(&ids[0]));
    assert_eq!(listed().len(), 4);
    assert_eq!(opened(), None, "the deleted recording was open");
    assert_eq!(selected(), [ids[1].clone(), ids[2].clone()]);
    runtime
        .block_on(sqlx::query("DROP TRIGGER synthetic_stop").execute(&pool))
        .unwrap();

    // Recovery is one recording, and only when asked.
    click(&mut visual, "recover-bulk-deletion");
    wait();
    assert!(!shown(&mut visual, "bulk-deletion"));
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).recording_audio.open_for(),
            Some(ids[1].as_str())
        )
    });
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    click(&mut visual, "cancel-transcript-deletion");
    wait();
    assert!(!shown(&mut visual, "close-transcript-deletion"));
    assert!(file(&ids[1]).is_file());

    // Narrow: confirm two, and leave the others alone.
    visual.simulate_resize(gpui::size(gpui::px(560.), gpui::px(700.)));
    let list = || {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.library_list_only = true;
                cx.notify();
            })
        })
    };
    press(&mut visual, "escape");
    list();
    pick(&mut visual, &ids[1], Modifiers::none());
    list();
    pick(&mut visual, &ids[3], Modifiers::command());
    click(&mut visual, "review-bulk-deletion-narrow");
    wait();
    let button = bounds(&mut visual, "confirm-bulk-deletion");
    assert!(button.right() <= gpui::px(560.) && button.bottom() <= gpui::px(700.));
    click(&mut visual, "confirm-bulk-deletion");
    wait();
    for id in [&ids[1], &ids[3]] {
        assert!(shown(&mut visual, named("bulk-completed", id)));
        assert!(!file(id).exists());
    }
    assert!(shown(&mut visual, "bulk-result:Deleted 2 of 2 recordings."));
    assert_eq!(listed(), [ids[2].clone(), ids[4].clone()]);
    assert!(file(&ids[2]).is_file() && file(&ids[4]).is_file());
    click(&mut visual, "close-bulk-deletion");
    assert!(!shown(&mut visual, "bulk-deletion"));
    assert!(selected().is_empty());
}
