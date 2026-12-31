//! Enter and Command-Return obey the same blocker as their Save buttons.
use super::transcript_review_checks::{bounds, click, context, press};
use super::*;
use crate::{AudioTrack, ImportBundle, Recording};
use gpui::Focusable;
use jesinia_application::LibraryWrites;
use jesinia_domain::TranscriptSegment;
use std::sync::mpsc::{Sender, channel};

const ID: &str = "save-keys";

/// Occupies the only worker, so anything launched stays in flight until release.
fn stall(runtime: &tokio::runtime::Runtime) -> Sender<()> {
    let (release, held) = channel::<()>();
    let (started, running) = channel();
    runtime.spawn(async move {
        started.send(()).unwrap();
        let _ = held.recv();
    });
    running.recv().unwrap();
    release
}

/// A key held down long enough to repeat.
fn repeat(visual: &mut VisualTestContext, key: &str) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke,
        is_held: true,
        prefer_character_input: false,
    });
}

#[test]
fn save_keys_wait_for_the_same_availability_as_the_save_buttons() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap(),
    );
    fixture_library(root, &runtime);
    let pool = runtime.block_on(async {
        let pool = open_existing(&root.join("jesinia.db")).await.unwrap();
        SqliteStore::new(pool.clone())
            .import(&ImportBundle {
                recording: Recording {
                    id: ID.into(),
                    source_key: "fixture:save-keys".into(),
                    source_kind: "meeting".into(),
                    source_title: "Synthetic".into(),
                    title_override: Some("Original title".into()),
                    generated_title: None,
                    created_at: "2026-01-01T12:34:00Z".into(),
                    duration_ms: Some(1000),
                    metadata: serde_json::json!({}),
                },
                tracks: Vec::<AudioTrack>::new(),
                segments: vec![TranscriptSegment {
                    id: "line".into(),
                    recording_id: ID.into(),
                    run_id: format!("import:{ID}"),
                    track_id: None,
                    ordinal: 0,
                    start_ms: Some(0),
                    end_ms: Some(900),
                    text: "Original words".into(),
                    speaker_claim: None,
                    evidence: serde_json::json!({}),
                }],
                original: serde_json::json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
        // Counts every write, including one that repeats the same value.
        sqlx::query("CREATE TABLE title_writes(title TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER count_title_writes AFTER UPDATE OF title_override ON recordings \
             BEGIN INSERT INTO title_writes VALUES (NEW.title_override); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    });
    let rows = |sql: &'static str| -> Vec<String> {
        runtime
            .block_on(sqlx::query_scalar::<_, String>(sql).fetch_all(&pool))
            .unwrap()
    };
    let titles = || rows("SELECT title FROM title_writes");
    let texts = || {
        rows("SELECT json_extract(data, '$.replacement_text') FROM corrections ORDER BY sequence")
    };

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
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(gpui::px(1100.), gpui::px(760.)));
    let settle = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let pending = || cx.update(|cx| view.read(cx).pending);
    let reload = || cx.update(|cx| view.update(cx, |view, cx| view.reload(cx)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.detail.is_some() && !view.busy()
        })
    });

    // Title: whether it is still open and focused, and its draft.
    let title = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let view = view.read(cx);
            (
                view.editing_title && view.title.focus_handle(cx).is_focused(window),
                view.title.read(cx).value().to_string(),
            )
        })
    };
    click(&mut visual, "rename-recording");
    visual.simulate_input("New title");

    // Other work blocks Enter exactly as it disables the button.
    let release = stall(&runtime);
    reload();
    let other = pending();
    assert!(other > 0);
    press(&mut visual, "enter");
    repeat(&mut visual, "enter");
    bounds(&mut visual, "blocked:save-title");
    assert_eq!(pending(), other, "a blocked key started work");
    assert_eq!(title(&mut visual), (true, "New title".into()));
    drop(release);
    settle();
    assert_eq!(titles(), Vec::<String>::new());
    assert_eq!(title(&mut visual), (true, "New title".into()));

    // While the save is in flight, further keys and clicks add nothing.
    let release = stall(&runtime);
    press(&mut visual, "enter");
    assert_eq!(pending(), 1);
    press(&mut visual, "enter");
    repeat(&mut visual, "enter");
    click(&mut visual, "save-title");
    assert_eq!(pending(), 1);
    drop(release);
    settle();
    assert_eq!(titles(), ["New title"]);
    assert!(!cx.update(|cx| view.read(cx).editing_title));

    // Cancelling is not blocked, and writes nothing.
    click(&mut visual, "rename-recording");
    visual.simulate_input("Discarded");
    let release = stall(&runtime);
    reload();
    press(&mut visual, "escape");
    assert!(!cx.update(|cx| view.read(cx).editing_title));
    drop(release);
    settle();
    assert_eq!(titles(), ["New title"]);

    // Transcript: whether it is still open and focused, and its draft.
    let text = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let view = view.read(cx);
            (
                view.editing_segment.is_some()
                    && view.edit_text.focus_handle(cx).is_focused(window),
                view.edit_text.read(cx).value().to_string(),
            )
        })
    };
    // Opens the row editor as its Edit button does.
    let edit = |visual: &mut VisualTestContext, value: &str| {
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.editing_segment = Some("line".into());
                view.edit_text.update(cx, |input, cx| {
                    input.set_value(value.to_owned(), window, cx)
                });
                view.edit_text.focus_handle(cx).focus(window, cx);
                view.reset_reader_rows(false);
                cx.notify();
            })
        });
        bounds(visual, "save-text-line");
    };
    edit(&mut visual, "");
    visual.simulate_input("First line");
    // A plain Return is still a new line.
    press(&mut visual, "enter");
    visual.simulate_input("second line");
    let draft = "First line\nsecond line";
    assert_eq!(text(&mut visual), (true, draft.into()));

    let release = stall(&runtime);
    reload();
    let other = pending();
    assert!(other > 0);
    press(&mut visual, "cmd-enter");
    repeat(&mut visual, "cmd-enter");
    bounds(&mut visual, "blocked:save-text-line");
    assert_eq!(pending(), other, "a blocked key started work");
    assert_eq!(text(&mut visual), (true, draft.into()));
    drop(release);
    settle();
    assert_eq!(texts(), Vec::<String>::new());
    assert_eq!(text(&mut visual), (true, draft.into()));

    let release = stall(&runtime);
    press(&mut visual, "cmd-enter");
    assert_eq!(pending(), 1);
    press(&mut visual, "cmd-enter");
    repeat(&mut visual, "cmd-enter");
    click(&mut visual, "save-text-line");
    assert_eq!(pending(), 1);
    drop(release);
    settle();
    assert_eq!(texts(), [draft]);
    assert!(cx.update(|cx| view.read(cx).editing_segment.is_none()));

    edit(&mut visual, draft);
    visual.simulate_input("Discarded");
    press(&mut visual, "escape");
    settle();
    assert!(cx.update(|cx| view.read(cx).editing_segment.is_none()));
    assert_eq!(texts(), [draft]);
    assert_eq!(titles(), ["New title"]);
}
