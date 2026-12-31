use super::until;
use crate::{Workbench, library::RecordingTab};
use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, point, px, size};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};

pub(crate) fn context() -> TestAppContext {
    TestAppContext::build_with_text_system(
        gpui::TestDispatcher::new(0),
        None,
        Arc::new(gpui_apple::AppleTextSystem::new()),
    )
}

pub(crate) fn bounds(visual: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"))
}

pub(crate) fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let rect = bounds(visual, selector);
    let viewport = visual.update(|window, _| window.viewport_size());
    assert!(
        Bounds::new(point(px(0.), px(0.)), viewport).contains(&rect.center()),
        "{selector} is outside the viewport: {rect:?} in {viewport:?}"
    );
    visual.simulate_click(rect.center(), Modifiers::none());
}

pub(crate) fn press(visual: &mut VisualTestContext, key: &str) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    visual.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    visual.simulate_event(gpui::KeyUpEvent { keystroke });
}

/// Opens the recording actions menu, when it isn't already open.
#[track_caller]
pub(crate) fn open_actions(visual: &mut VisualTestContext, control: &'static str) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    if visual.debug_bounds("recording-actions-menu").is_none() {
        click(visual, "recording-actions");
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    assert!(
        visual.debug_bounds(control).is_some(),
        "missing {control} in the recording actions menu"
    );
}

/// Dismisses the recording actions menu with the keyboard.
#[track_caller]
pub(crate) fn close_actions(visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    if visual.debug_bounds("recording-actions-menu").is_some() {
        press(visual, "escape");
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    assert!(visual.debug_bounds("recording-actions-menu").is_none());
}

pub(crate) fn compact(
    visual: &mut VisualTestContext,
    view: &Entity<Workbench>,
    width: f32,
    collapsed: bool,
    navigation: f32,
) {
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.sidebar_collapsed = collapsed;
            cx.notify();
        })
    });
    visual.simulate_resize(size(px(width), px(420.)));
    assert_eq!(
        bounds(visual, "desktop-navigation").size.width,
        px(navigation)
    );
}

pub(crate) fn capture(
    visual: &mut VisualTestContext,
    name: &str,
    controls: &[&'static str],
    body: Option<(&'static str, &'static str)>,
) {
    let viewport = visual.update(|window, _| window.viewport_size());
    for selector in controls {
        let rect = bounds(visual, selector);
        assert!(
            rect.origin.x >= px(0.)
                && rect.origin.y >= px(0.)
                && rect.right() <= viewport.width + px(1.)
                && rect.bottom() <= viewport.height + px(1.),
            "{name}: {selector} has bounds {rect:?} in {viewport:?}"
        );
    }
    if let Some((body, evidence)) = body {
        let scroll = bounds(visual, body);
        let row = bounds(visual, evidence);
        assert!(
            scroll.size.height >= px(72.)
                && row.bottom() > scroll.top()
                && row.top() < scroll.bottom(),
            "{name}: {evidence} {row:?} cannot be read in {body} {scroll:?}"
        );
    }
    if let Some(directory) = std::env::var_os("JESINIA_TEST_RENDERS") {
        let path = PathBuf::from(directory).join(format!("{name}.svg"));
        let width = f32::from(viewport.width);
        let height = f32::from(viewport.height);
        let mut diagram = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" width="{width}" height="{height}"><title>{name}</title><rect width="100%" height="100%" fill="#141e2e"/>"##
        );
        let selectors = controls
            .iter()
            .copied()
            .chain(body.into_iter().flat_map(|(scroll, row)| [scroll, row]));
        for selector in selectors {
            use std::fmt::Write as _;

            let rect = bounds(visual, selector);
            let x = f32::from(rect.left());
            let y = f32::from(rect.top());
            let width = f32::from(rect.size.width);
            let height = f32::from(rect.size.height);
            write!(
                diagram,
                r##"<rect x="{x}" y="{y}" width="{width}" height="{height}" fill="none" stroke="#8ab4f8"/><text x="{x}" y="{}" fill="white" font-size="10" font-family="monospace">{selector}</text>"##,
                y + 12.
            )
            .unwrap();
        }
        diagram.push_str("</svg>");
        std::fs::write(&path, diagram)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    }
}

pub(super) fn current_matches_cli(
    visual: &mut VisualTestContext,
    view: &Entity<Workbench>,
    root: &Path,
    recording: &str,
    accepted: bool,
) {
    let cx = visual.cx.clone();
    let (rows, notes, title) = cx.update(|cx| {
        let view = view.read(cx);
        let detail = view.detail.as_ref().unwrap();
        let rows = detail.segments.iter().enumerate().map(|(index, segment)| {
            json!({"id": segment.id, "text": detail.text(index), "speaker": detail.row_corrections[index].speaker})
        }).collect::<Vec<_>>();
        (rows, json!(view.assistance.notes_for_test().unwrap()), detail.recording.title().to_owned())
    });
    assert_eq!(title, "Fixture title override");
    assert_eq!(rows.len(), if accepted { 1003 } else { 1 });
    if accepted {
        assert_eq!(rows[1002]["id"], "model-b-1002");
    } else {
        assert_eq!(rows[0]["text"], "Corrected original");
        assert_eq!(rows[0]["speaker"], "Unknown");
    }
    assert_eq!(notes["revisions"][0]["stale"], accepted);
    assert_eq!(notes["automatic"], json!([]));

    let expected_text = rows
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n\n");
    bounds(visual, "export-transcript");
    assert!(visual.debug_bounds("copy-transcript").is_none());
    let (runtime, library) = cx.update(|cx| {
        let view = view.read(cx);
        (view.runtime.clone(), view.library.clone())
    });
    assert_eq!(
        runtime.block_on(library.export_text(recording)).unwrap(),
        expected_text
    );

    click(visual, "notes-tab");
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        visual.debug_bounds("stale-meeting-notes").is_some(),
        accepted,
        "the visible Notes tab should reflect freshness against Current"
    );

    let cli = std::env::var_os("JESINIA_TEST_CLI");
    let run_cli = |args: &[&str]| -> Option<Value> {
        let output = Command::new(cli.as_ref()?)
            .arg("--data-root")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(envelope["schema_version"], 1);
        Some(envelope["data"].clone())
    };
    for offset in if accepted { &[0, 1000][..] } else { &[0][..] } {
        if let Some(reader) = run_cli(&[
            "meetings",
            "reader",
            recording,
            "--offset",
            &offset.to_string(),
        ]) {
            assert_eq!(reader["total"], rows.len());
            let observed = reader["rows"].as_array().unwrap().iter().map(|row| {
                json!({"id":row["segment"]["id"],"text":row["text"],"speaker":row["correction"]["speaker"]})
            }).collect::<Vec<_>>();
            assert_eq!(observed, rows[*offset..rows.len().min(offset + 40)]);
        }
    }
    if let Some(export) = run_cli(&["meetings", "export", recording, "--format", "text"]) {
        assert_eq!(export["text"], expected_text);
        assert_eq!(
            run_cli(&["meetings", "notes", "history", recording]).unwrap(),
            notes
        );
        assert_eq!(
            run_cli(&["meetings", "show", recording]).unwrap()["recording"]["title_override"],
            title
        );
    }
    for (term, found) in [
        ("Corrected original", !accepted),
        ("model-b words 1002", accepted),
        ("Synthetic meeting text", false),
    ] {
        visual.simulate_keystrokes("cmd-f");
        visual.simulate_input(term);
        until(&cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.recording_tab == RecordingTab::Transcript
                    && view.transcript_query == term
                    && view.reader_matches.len() == usize::from(found)
            })
        });
        visual.simulate_keystrokes("escape");
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.search
                    .update(cx, |input, cx| input.set_value(term, window, cx));
                view.reload(cx);
            })
        });
        until(&cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                !view.busy() && view.records.iter().any(|row| row.id == recording) == found
            })
        });
        if let Some(reader) = run_cli(&["meetings", "reader", recording, "--search", term]) {
            assert_eq!(reader["total"], usize::from(found));
            let list = run_cli(&["meetings", "list", "--search", term]).unwrap();
            assert_eq!(
                list.as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["id"] == recording),
                found
            );
        }
    }
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.search
                .update(cx, |input, cx| input.set_value("", window, cx));
            view.reload(cx);
        })
    });
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
}
