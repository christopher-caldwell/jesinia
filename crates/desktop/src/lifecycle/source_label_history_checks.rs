//! Listing and undoing saved source labels: after saving, after reopening, two
//! batches of one name, newer edits, cancellation and a person since removed.
use super::reader_benchmark::transcript;
use super::source_label_checks::seed;
use super::transcript_review_checks::{bounds, click, context};
use super::*;
use crate::library::RecordingTab;
use gpui::px;
use jesinia_application::speakers::{SpeakerQueries, SpeakerWrites};
use jesinia_application::{LibraryQueries, LibraryWrites};
use jesinia_domain::Correction;
use jesinia_domain::corrections::{SpeakerOverride, resolve};

const ID: &str = "label-checks";

#[test]
fn saved_source_labels_are_undone_only_whole_and_on_confirmation() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        seed(&store, root).await;
        store.import(&transcript("label-other", 3)).await.unwrap();
        store
    });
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
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(6000.)));
    let settle = || {
        until(&cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.detail.is_some() && !view.busy()
            })
        })
    };
    let shows = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds(selector).is_some()
    };
    let choose = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        click(visual, selector);
        visual.run_until_parked();
        settle();
        visual.run_until_parked();
    };
    let open = |visual: &mut VisualTestContext| {
        cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
        settle();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.recording_tab = RecordingTab::Audio;
                view.selected_track = Some("label-mic".into());
                cx.notify();
            })
        });
        visual.run_until_parked();
    };
    let type_name = |visual: &mut VisualTestContext, text: &str| {
        visual.update(|window, cx| {
            let input = view.read(cx).source_label.group_name.clone();
            input.read(cx).focus_handle(cx).focus(window, cx);
        });
        visual.simulate_input(text);
        visual.run_until_parked();
    };
    let save_group = |visual: &mut VisualTestContext, turn: &'static str| {
        choose(visual, "label-source");
        choose(visual, "label-group");
        type_name(visual, "Room");
        choose(visual, "label-chosen");
        choose(visual, turn);
        choose(visual, "label-preview");
        choose(visual, "label-apply");
        choose(visual, "label-confirm");
    };
    let detail = || runtime.block_on(store.detail(ID)).unwrap().unwrap();
    let corrections = || detail().corrections;
    let speaker = |segment: &str| resolve(segment, &corrections()).speaker;
    let listed = || {
        cx.update(|cx| {
            let history = view.read(cx).source_label_history.open.as_ref();
            history
                .and_then(|open| open.batches.clone())
                .unwrap_or_default()
        })
    };
    let room = || Some(SpeakerOverride::Group("Room".into()));

    open(&mut visual);
    assert!(!shows(&mut visual, "label-history-toggle"));

    // The list, with its undo, is there as soon as a label is saved.
    save_group(&mut visual, "label-turn-turn-01");
    assert!(shows(&mut visual, "label-batch-0"));
    assert!(shows(&mut visual, "label-undo-review-0"));
    save_group(&mut visual, "label-turn-turn-05");
    assert!(shows(&mut visual, "label-batch-1"));

    // And after reopening: two labels of one name stay apart.
    open(&mut visual);
    assert!(!shows(&mut visual, "label-history"));
    choose(&mut visual, "label-history-toggle");
    let batches = listed();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].target, batches[1].target);
    assert_ne!(batches[0].batch_id, batches[1].batch_id);
    assert_eq!(batches[0].turns[0].segment_id, "turn-05");
    assert_eq!(batches[1].turns[0].segment_id, "turn-01");

    // Reviewing and cancelling write nothing; leaving withdraws the question.
    choose(&mut visual, "label-undo-review-1");
    assert!(shows(&mut visual, "label-undo-confirmation"));
    choose(&mut visual, "label-undo-cancel");
    assert!(!shows(&mut visual, "label-undo-confirmation"));
    choose(&mut visual, "label-undo-review-1");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(crate::Area::Speakers, cx);
            view.navigate(crate::Area::Library, cx);
        })
    });
    settle();
    assert!(!shows(&mut visual, "label-undo-confirmation"));
    assert_eq!(corrections().len(), 2);

    // An edit made after the review is kept, and the screen has to catch up.
    choose(&mut visual, "label-undo-review-1");
    assert!(
        runtime
            .block_on(store.correct(
                &Correction {
                    id: "newer-edit".into(),
                    segment_id: "turn-01".into(),
                    profile_id: None,
                    replacement_text: Some("newer words".into()),
                    action: "text".into(),
                    created_at: "2026-01-03T00:00:00Z".into(),
                    batch: None,
                },
                1,
                None
            ))
            .unwrap()
    );
    choose(&mut visual, "label-undo-confirm");
    assert_eq!(corrections().len(), 3);
    cx.update(|cx| {
        let open = view.read(cx).source_label_history.open.as_ref().unwrap();
        assert!(open.stale && open.review.is_none());
    });
    choose(&mut visual, "label-history-reload");
    assert!(shows(&mut visual, "blocked:label-undo-review-1"));
    assert!(!shows(&mut visual, "label-undo-confirmation"));

    // The other label is undone once, however often it is confirmed.
    choose(&mut visual, "label-undo-review-0");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.confirm_source_label_undo(cx);
            view.confirm_source_label_undo(cx);
        })
    });
    settle();
    visual.run_until_parked();
    assert_eq!(corrections().len(), 4);
    assert_eq!(speaker("turn-05"), None);
    assert_eq!(speaker("turn-01"), room());
    assert_eq!(
        resolve("turn-01", &corrections()).text.as_deref(),
        Some("newer words")
    );
    assert!(runtime.block_on(store.examples(None)).unwrap().is_empty());
    assert_eq!(listed().len(), 2);
    assert!(!shows(&mut visual, "label-undo-review-0"), "already undone");
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.detail.as_ref().unwrap().corrections.len(), 4);
        assert!(view.last_error.is_none(), "{:?}", view.last_error);
    });

    // A label stays undoable after its person is removed.
    choose(&mut visual, "label-source");
    choose(&mut visual, "label-person");
    choose(&mut visual, "label-person-person");
    choose(&mut visual, "label-chosen");
    choose(&mut visual, "label-turn-turn-10");
    choose(&mut visual, "label-preview");
    choose(&mut visual, "label-apply");
    choose(&mut visual, "label-confirm");
    assert_eq!(
        speaker("turn-10"),
        Some(SpeakerOverride::Profile("person".into()))
    );
    assert!(runtime.block_on(store.delete_profile("person")).unwrap());
    open(&mut visual);
    choose(&mut visual, "label-history-toggle");
    assert_eq!(
        listed()[0].target,
        jesinia_application::source_labels::SourceLabelBatchTarget::Person { name: None }
    );
    choose(&mut visual, "label-undo-review-0");
    // Narrow windows keep the confirmation's controls on screen.
    visual.simulate_resize(gpui::size(px(760.), px(6000.)));
    for selector in [
        "label-history-toggle",
        "label-undo-confirm",
        "label-undo-cancel",
    ] {
        visual.run_until_parked();
        let rect = bounds(&mut visual, selector);
        assert!(rect.right() <= px(760.), "{selector}: {rect:?}");
    }
    choose(&mut visual, "label-undo-confirm");
    assert_eq!(speaker("turn-10"), None);

    // An undo finishing elsewhere leaves the other recording on screen.
    visual.simulate_resize(gpui::size(px(1100.), px(6000.)));
    save_group(&mut visual, "label-turn-turn-12");
    choose(&mut visual, "label-undo-review-0");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.confirm_source_label_undo(cx);
            view.open_recording("label-other".into(), cx);
        })
    });
    settle();
    visual.run_until_parked();
    assert_eq!(speaker("turn-12"), None);
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.detail.as_ref().unwrap().recording.id, "label-other");
        assert!(view.source_label_history.open.is_none());
    });
}
