//! Multiple selection in the Library list, on synthetic recordings that share a
//! title.
use super::availability_checks::shown;
use super::transcript_review_checks::{bounds, click, context, press};
use super::*;
use crate::library::LibraryFilter;
use gpui::{Modifiers, MouseButton};

#[test]
fn library_selection_stays_explicit_and_never_grows_on_its_own() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&database).await.unwrap());
        for mode in ["meeting", "meeting", "meeting", "meeting", "youtube"] {
            recording_audio_fixture::seed(&store, &root, mode, false, None).await;
        }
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
    right_click(&mut visual, &ids[1]);
    click(&mut visual, "context-delete-recording");
    wait();
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    let remaining = [ids[0].as_str(), &ids[2], &ids[3], &ids[4]];
    assert_eq!(
        listed().iter().map(|row| &row.0).collect::<Vec<_>>(),
        remaining
    );
    assert_eq!(selected(), [ids[2].clone(), ids[3].clone()]);
    press(&mut visual, "escape");

    // Filtering drops hidden rows for good, and new or reordered rows never join.
    let meetings = meetings
        .into_iter()
        .filter(|id| *id != ids[1])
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
    plain(&mut visual, &ids[0]);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.library_list_only = true;
            cx.notify();
        })
    });
    command(&mut visual, &ids[2]);
    assert!(shown(&mut visual, "selection-count:2"));
    assert!(!shown(&mut visual, "selection-summary"));
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    assert!(shown(&mut visual, "selection-summary"));
    click(&mut visual, "clear-selection");
    assert!(selected().is_empty());

    // Leaving the Library ends the selection.
    command(&mut visual, &ids[2]);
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
