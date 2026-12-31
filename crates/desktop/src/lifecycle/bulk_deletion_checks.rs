//! Review deletion… for a selection of synthetic recordings that share a title.
use super::availability_checks::shown;
use super::transcript_review_checks::{bounds, click, context, press};
use super::*;
use crate::{Blocker, library::LibraryFilter};
use gpui::Modifiers;
use jesinia_application::{
    LibraryWrites,
    storage::content::{ContentRetentionWrites, SetContentProtectionInput},
};
use sqlx::Connection;

#[test]
fn bulk_deletion_review_stays_bound_to_the_selection_and_deletes_nothing() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, pool, seeds) = runtime.block_on(async {
        let pool = open_existing(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(pool.clone()));
        let mut seeds = Vec::new();
        for _ in 0..3 {
            seeds.push(recording_audio_fixture::seed(&store, &root, "meeting", false, None).await);
        }
        (store, pool, seeds)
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

    let ids = cx.update(|cx| {
        view.read(cx)
            .records
            .iter()
            .map(|row| row.id.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(ids.len(), 3);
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
    // (saved, not cancelled, confirmed or started)
    let receipts = || -> (i64, i64, i64) {
        runtime.block_on(async {
            sqlx::query_as(
                "SELECT (SELECT count(*) FROM content_removal_reviews),
                (SELECT count(*) FROM content_removal_reviews WHERE cancelled_at_ms IS NULL),
                (SELECT count(*) FROM content_removal_intents)
                    + (SELECT count(*) FROM transcript_deletions)",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        })
    };
    let intact = || seeds.iter().all(|seed| seed.files[0].is_file());
    let pick = |visual: &mut VisualTestContext, id: &str, modifiers: Modifiers| {
        let at = bounds(visual, named("recording-row", id)).center();
        visual.simulate_click(at, modifiers);
        visual.run_until_parked();
        wait();
    };
    let select = |visual: &mut VisualTestContext, rows: &[usize]| {
        pick(visual, &ids[rows[0]], Modifiers::none());
        for row in &rows[1..] {
            pick(visual, &ids[*row], Modifiers::command());
        }
        assert_eq!(selected().len(), rows.len());
    };
    let review = |visual: &mut VisualTestContext| {
        click(visual, "review-bulk-deletion");
        wait();
    };

    // Wide: the exact selection, in list order, with nothing deleted.
    select(&mut visual, &[2, 0]);
    review(&mut visual);
    assert!(shown(&mut visual, "bulk-deletion"));
    assert!(!shown(&mut visual, named("recording-row", &ids[0])));
    let first = bounds(&mut visual, named("bulk-item", &ids[0]));
    assert!(first.origin.y < bounds(&mut visual, named("bulk-item", &ids[2])).origin.y);
    assert!(!shown(&mut visual, named("bulk-item", &ids[1])));
    for row in [0, 2] {
        assert!(shown(&mut visual, named("bulk-ready", &ids[row])));
    }
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert_eq!(receipts(), (2, 2, 0));
    press(&mut visual, "escape");
    wait();
    assert!(!shown(&mut visual, "bulk-deletion"));
    assert_eq!(selected(), [ids[0].clone(), ids[2].clone()]);
    assert_eq!(receipts(), (2, 0, 0));
    assert!(intact());

    // One protected row is reported beside the ready ones.
    runtime
        .block_on(store.set_content_protection(&SetContentProtectionInput {
            recording_id: ids[1].clone(),
            keep_indefinitely: true,
            expected_revision: 0,
        }))
        .unwrap();
    select(&mut visual, &[0, 1, 2]);
    review(&mut visual);
    assert!(shown(&mut visual, named("bulk-blocked", &ids[1])));
    assert!(!shown(&mut visual, named("bulk-ready", &ids[1])));
    assert!(!shown(&mut visual, "confirm-bulk-deletion"));
    for row in [0, 2] {
        assert!(shown(&mut visual, named("bulk-ready", &ids[row])));
    }
    click(&mut visual, "close-bulk-deletion");
    wait();
    assert!(!shown(&mut visual, "bulk-deletion"));
    assert_eq!(selected().len(), 3);
    assert_eq!(receipts().1, 0);

    // A refresh that changes a reviewed record closes the review.
    select(&mut visual, &[0, 2]);
    review(&mut visual);
    assert_eq!(receipts().1, 2);
    runtime
        .block_on(store.rename(&ids[2], "renamed elsewhere"))
        .unwrap();
    cx.update(|cx| view.update(cx, |view, cx| view.reload(cx)));
    wait();
    assert!(!shown(&mut visual, "bulk-deletion"));
    assert_eq!(receipts().1, 0);

    // Late results. Holding the database's writer keeps a review unfinished.
    let changes: [&str; 4] = ["escape", "filter", "selection", "navigation"];
    for change in changes {
        select(&mut visual, &[0, 2]);
        let mut writer = runtime.block_on(async {
            let mut writer =
                sqlx::SqliteConnection::connect(&format!("sqlite://{}", database.display()))
                    .await
                    .unwrap();
            sqlx::query("BEGIN IMMEDIATE")
                .execute(&mut writer)
                .await
                .unwrap();
            writer
        });
        click(&mut visual, "review-bulk-deletion");
        assert!(shown(&mut visual, "bulk-deletion"));
        assert!(!shown(&mut visual, named("bulk-ready", &ids[0])));
        match change {
            "escape" => press(&mut visual, "escape"),
            "filter" => cx.update(|cx| {
                view.update(cx, |view, cx| {
                    view.library_filter = LibraryFilter::Media;
                    cx.notify();
                })
            }),
            "selection" => cx.update(|cx| {
                view.update(cx, |view, cx| {
                    view.clear_selection(cx);
                })
            }),
            _ => cx.update(|cx| view.update(cx, |view, cx| view.navigate(Area::Speakers, cx))),
        }
        visual.run_until_parked();
        assert!(!shown(&mut visual, "bulk-deletion"), "{change}");
        cx.update(|cx| {
            assert_eq!(
                view.read(cx).bulk_review_blocker(cx),
                Some(Blocker::DeletionReviewFinishing),
                "{change}"
            );
        });
        // No second review starts while that one finishes.
        if change == "escape" {
            assert!(shown(&mut visual, "blocked:review-bulk-deletion"));
            click(&mut visual, "review-bulk-deletion");
            assert!(!shown(&mut visual, "bulk-deletion"));
        }
        runtime.block_on(async {
            sqlx::query("ROLLBACK").execute(&mut writer).await.unwrap();
        });
        wait();
        assert!(!shown(&mut visual, "bulk-deletion"), "{change}");
        cx.update(|cx| assert_eq!(view.read(cx).bulk_review_blocker(cx), None));
        assert_eq!(receipts().1, 0, "{change}");
        assert!(intact());
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.library_filter = LibraryFilter::All;
                view.navigate(Area::Library, cx);
            })
        });
        wait();
    }

    // Narrow: review starts from the list and fits the window.
    let width = 560.;
    visual.simulate_resize(gpui::size(gpui::px(width), gpui::px(700.)));
    let list = || {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.library_list_only = true;
                cx.notify();
            })
        })
    };
    list();
    pick(&mut visual, &ids[0], Modifiers::none());
    list();
    pick(&mut visual, &ids[2], Modifiers::command());
    assert!(!shown(&mut visual, "review-bulk-deletion"));
    click(&mut visual, "review-bulk-deletion-narrow");
    wait();
    for selector in [
        "close-bulk-deletion",
        "bulk-deletion-items",
        named("bulk-ready", &ids[0]),
        named("bulk-ready", &ids[2]),
    ] {
        let bounds = bounds(&mut visual, selector);
        assert!(bounds.right() <= gpui::px(width), "{selector}: {bounds:?}");
    }
    click(&mut visual, "close-bulk-deletion");
    wait();
    assert_eq!(selected().len(), 2);
    assert!(shown(&mut visual, "review-bulk-deletion-narrow"));
    assert_eq!((receipts().1, receipts().2), (0, 0));
    assert!(intact());
}
