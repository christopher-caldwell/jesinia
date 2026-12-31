//! Multiple selection in the Library list, on synthetic recordings that share a
//! title.
use super::availability_checks::shown;
use super::transcript_review_checks::{bounds, click, context, open_actions, press};
use super::*;
use crate::library::LibraryFilter;
use gpui::{Modifiers, MouseButton};

#[test]
fn library_selection_stays_explicit_and_never_grows_on_its_own() {
    selection_scenario(4);
}

/// Imported media lands among the rows the menu and deletion checks use.
#[test]
fn library_selection_holds_with_imported_media_beside_meetings() {
    selection_scenario(1);
}

/// Rows share a title and length. Their dates fix the listed order, with the
/// imported recording at `media_at`; IDs alone would order them at random.
fn selection_scenario(media_at: usize) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (pool, fixtures) = runtime.block_on(async {
        let pool = open_existing(&database).await.unwrap();
        let store = SqliteStore::new(pool.clone());
        let mut fixtures = Vec::new();
        for position in 0..5 {
            let mode = if position == media_at {
                "youtube"
            } else {
                "meeting"
            };
            let seeded = recording_audio_fixture::seed(&store, &root, mode, false, None).await;
            sqlx::query("UPDATE recordings SET created_at = ? WHERE id = ?")
                .bind(format!("2026-01-0{}T00:00:00Z", 9 - position))
                .bind(&seeded.recording)
                .execute(&pool)
                .await
                .unwrap();
            fixtures.push(seeded);
        }
        (pool, fixtures)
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
                .map(|row| (row.id.clone(), row.source_kind.clone()))
                .collect::<Vec<_>>()
        })
    };
    let records = listed();
    assert_eq!(records.len(), 5);
    let ids = records.iter().map(|row| row.0.clone()).collect::<Vec<_>>();
    assert!(
        ids.iter()
            .eq(fixtures.iter().map(|seeded| &seeded.recording))
    );
    assert_eq!(records[media_at].1, "youtube");
    let meetings = records
        .iter()
        .filter(|row| row.1 == "meeting")
        .map(|row| row.0.clone())
        .collect::<Vec<_>>();
    let media = records
        .iter()
        .find(|row| row.1 == "youtube")
        .unwrap()
        .0
        .clone();
    let row = |id: &str| -> &'static str { format!("recording-row:{id}").leak() };
    let selected = || {
        cx.update(|cx| {
            view.read(cx)
                .selected_recordings()
                .iter()
                .map(|recording| recording.id.clone())
                .collect::<Vec<_>>()
        })
    };
    let reader = || {
        cx.update(|cx| {
            view.read(cx)
                .detail
                .as_ref()
                .map(|detail| detail.recording.id.clone())
        })
    };
    let pick = |visual: &mut VisualTestContext, id: &str, modifiers: Modifiers| {
        let at = bounds(visual, row(id)).center();
        visual.simulate_click(at, modifiers);
        visual.run_until_parked();
        wait();
    };
    let plain = |visual: &mut VisualTestContext, id: &str| pick(visual, id, Modifiers::none());
    let command = |visual: &mut VisualTestContext, id: &str| pick(visual, id, Modifiers::command());
    let shift = |visual: &mut VisualTestContext, id: &str| pick(visual, id, Modifiers::shift());

    // Command-click adds to the open recording and hides its actions.
    plain(&mut visual, &ids[0]);
    assert_eq!(reader(), Some(ids[0].clone()));
    assert!(selected().is_empty());
    let before = bounds(&mut visual, row(&ids[2]));
    command(&mut visual, &ids[2]);
    assert_eq!(selected(), [ids[0].clone(), ids[2].clone()]);
    assert_eq!(bounds(&mut visual, row(&ids[2])), before);
    assert_eq!(reader(), Some(ids[0].clone()));
    assert!(shown(&mut visual, "selection-summary"));
    assert!(shown(&mut visual, "selection-count:2"));
    assert!(!shown(&mut visual, "recording-actions"));
    assert!(!shown(&mut visual, "rename-recording"));
    command(&mut visual, &ids[2]);
    assert!(selected().is_empty());
    assert!(shown(&mut visual, "recording-actions"));

    // Shift takes the displayed range from the same starting row.
    plain(&mut visual, &ids[1]);
    shift(&mut visual, &ids[3]);
    assert_eq!(selected(), ids[1..4]);
    shift(&mut visual, &ids[0]);
    assert_eq!(selected(), ids[0..2]);
    press(&mut visual, "escape");
    assert!(selected().is_empty());
    assert_eq!(reader(), Some(ids[1].clone()));

    // With the reader's text hidden, Find goes to the Library search.
    command(&mut visual, &ids[3]);
    visual.simulate_keystrokes("cmd-f");
    visual.update(|window, cx| {
        assert!(view.read(cx).search.focus_handle(cx).is_focused(window));
    });
    press(&mut visual, "escape");
    assert!(selected().is_empty());

    // A plain click returns to one recording.
    command(&mut visual, &ids[3]);
    plain(&mut visual, &ids[3]);
    assert!(selected().is_empty());
    assert_eq!(reader(), Some(ids[3].clone()));

    // Escape dismisses what is on top first. Single deletion names one row.
    command(&mut visual, &ids[1]);
    command(&mut visual, &ids[2]);
    let three = selected();
    assert_eq!(three.len(), 3);
    let right_click = |visual: &mut VisualTestContext, id: &str| {
        let at = bounds(visual, row(id)).center();
        visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    };
    right_click(&mut visual, &ids[1]);
    press(&mut visual, "escape");
    assert!(!shown(&mut visual, "recording-menu"));
    assert_eq!(selected(), three);
    right_click(&mut visual, &ids[1]);
    click(&mut visual, "context-delete-recording");
    wait();
    press(&mut visual, "escape");
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert_eq!(selected(), three);
    // What SQLite and the disk retain for one recording.
    let retained = |id: &str| {
        let rows: i64 = runtime
            .block_on(
                sqlx::query_scalar("SELECT count(*) FROM recordings WHERE id = ?")
                    .bind(id)
                    .fetch_one(&pool),
            )
            .unwrap();
        let file = &fixtures
            .iter()
            .find(|seeded| seeded.recording == id)
            .unwrap()
            .files[0];
        (rows, file.exists())
    };
    let delete = |visual: &mut VisualTestContext, id: &str| {
        right_click(visual, id);
        click(visual, "context-delete-recording");
        wait();
        click(visual, "confirm-transcript-deletion");
        wait();
    };

    // Every way in explains why imported media can't be deleted, before any
    // confirmation, and nothing of it changes.
    let count = |sql: &'static str, id: &str| -> i64 {
        runtime
            .block_on(sqlx::query_scalar(sql).bind(id).fetch_one(&pool))
            .unwrap()
    };
    let stored = |id: &str| {
        [
            "SELECT count(*) FROM tracks WHERE recording_id = ?",
            "SELECT count(*) FROM transcript_member_segments WHERE recording_id = ?",
        ]
        .map(|sql| count(sql, id))
    };
    let reviews = || {
        count(
            "SELECT count(*) FROM content_removal_reviews WHERE recording_id = ?",
            &media,
        )
    };
    let kept_rows = stored(&media);
    assert!(kept_rows.iter().all(|rows| *rows > 0), "{kept_rows:?}");
    let refused = |visual: &mut VisualTestContext| {
        wait();
        cx.update(|cx| {
            assert_eq!(
                view.read(cx).recording_audio.message(),
                Some(
                    "Jesinia can delete only recordings it can verify it owns. \
                     This one stays in your library as it is."
                )
            );
        });
        assert!(!shown(visual, "confirm-transcript-deletion"));
        assert!(shown(visual, "blocked:review-transcript-deletion"));
        assert_eq!(listed(), records);
        assert_eq!(retained(&media), (1, true));
        assert_eq!(stored(&media), kept_rows);
        assert_eq!(reviews(), 0);
    };
    right_click(&mut visual, &media);
    click(&mut visual, "context-delete-recording");
    refused(&mut visual);
    click(&mut visual, "close-transcript-deletion");
    assert_eq!(selected(), three);

    // The open recording's Actions and management lead to the same answer.
    plain(&mut visual, &media);
    open_actions(&mut visual, "delete-recording");
    click(&mut visual, "delete-recording");
    refused(&mut visual);
    click(&mut visual, "close-transcript-deletion");
    for entry in ["open-recording-deletion", "open-transcript-deletion"] {
        // Actions stays open across the panel; More does not.
        if !shown(&mut visual, "recording-audio-actions") {
            if !shown(&mut visual, "more-actions") {
                click(&mut visual, "recording-actions");
            }
            if !shown(&mut visual, "recording-audio-actions") {
                click(&mut visual, "more-actions");
            }
        }
        click(&mut visual, "recording-audio-actions");
        wait();
        click(&mut visual, entry);
        refused(&mut visual);
        click(&mut visual, "close-transcript-deletion");
    }
    plain(&mut visual, &ids[1]);
    command(&mut visual, &ids[0]);
    command(&mut visual, &ids[2]);
    let mut three = selected();
    three.sort_by_key(|id| ids.iter().position(|listed| listed == id));
    assert_eq!(three, ids[0..3]);

    let target = three.iter().find(|id| **id != media).unwrap().clone();
    // A recording made in Jesinia is still reviewed and deleted.
    delete(&mut visual, &target);
    assert_eq!(stored(&target), [0, 0]);
    assert_eq!(stored(&media), kept_rows);
    let remaining = ids.iter().filter(|id| **id != target).collect::<Vec<_>>();
    assert_eq!(
        listed().iter().map(|row| &row.0).collect::<Vec<_>>(),
        remaining
    );
    assert_eq!(retained(&target), (0, false));
    assert_eq!(retained(&media), (1, true));
    assert_eq!(
        selected(),
        three
            .iter()
            .filter(|id| **id != target)
            .cloned()
            .collect::<Vec<_>>()
    );
    press(&mut visual, "escape");

    // Filtering drops hidden rows for good, and new or reordered rows never join.
    let meetings = meetings
        .into_iter()
        .filter(|id| *id != target)
        .collect::<Vec<_>>();
    plain(&mut visual, &media);
    command(&mut visual, &meetings[0]);
    command(&mut visual, &meetings[1]);
    assert_eq!(selected().len(), 3);
    let filter = |filter| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.library_filter = filter;
                cx.notify();
            })
        });
    };
    filter(LibraryFilter::Meetings);
    assert!(shown(&mut visual, "selection-count:2"));
    filter(LibraryFilter::All);
    assert!(shown(&mut visual, "selection-count:2"));
    assert!(!selected().contains(&media));
    let kept = selected();
    let extra = cx.update(|cx| {
        view.update(cx, |view, cx| {
            let mut extra = view.records[0].clone();
            extra.id = "arrived-later".into();
            view.records.insert(1, extra.clone());
            view.records.reverse();
            cx.notify();
            extra.id
        })
    });
    assert!(shown(&mut visual, "selection-count:2"));
    let mut reordered = kept.clone();
    reordered.reverse();
    assert_eq!(selected(), reordered);
    assert!(!selected().contains(&extra));
    // A search that matches nothing empties the selection.
    cx.update(|cx| {
        let search = view.read(cx).search.clone();
        window
            .update(cx, |_, window, cx| {
                search.update(cx, |input, cx| {
                    input.set_value("nothing-matches", window, cx)
                })
            })
            .unwrap();
        view.update(cx, |view, cx| view.reload(cx));
    });
    wait();
    assert!(!shown(&mut visual, "selection-summary"));
    assert!(selected().is_empty());
    cx.update(|cx| {
        let search = view.read(cx).search.clone();
        window
            .update(cx, |_, window, cx| {
                search.update(cx, |input, cx| input.set_value("", window, cx))
            })
            .unwrap();
        view.update(cx, |view, cx| view.reload(cx));
    });
    wait();
    assert!(selected().is_empty());

    // Narrow: the list holds the selection, and widening shows the summary.
    visual.simulate_resize(gpui::size(gpui::px(560.), gpui::px(700.)));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.library_list_only = true;
            cx.notify();
        })
    });
    plain(&mut visual, remaining[0]);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.library_list_only = true;
            cx.notify();
        })
    });
    command(&mut visual, remaining[1]);
    assert!(shown(&mut visual, "selection-count:2"));
    assert!(!shown(&mut visual, "selection-summary"));
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    assert!(shown(&mut visual, "selection-summary"));
    click(&mut visual, "clear-selection");
    assert!(selected().is_empty());

    // Leaving the Library ends the selection.
    command(&mut visual, remaining[1]);
    assert!(!selected().is_empty());
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(Area::Speakers, cx);
            view.navigate(Area::Library, cx);
        })
    });
    wait();
    assert!(selected().is_empty());
}
