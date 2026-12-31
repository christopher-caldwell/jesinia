//! Renaming from the Library, through the real button, keys and pointer, plus
//! the rendered pixels of the title field's selection.
use super::transcript_review_checks::{bounds, click, context, press};
use super::*;
use crate::{AudioTrack, ImportBundle, Recording, ui};
use gpui::{Focusable, Modifiers, MouseButton, point, px};
use jesinia_application::{LibraryQueries, LibraryWrites};

const ID: &str = "rename-fixture";
const ORIGINAL: &str = "Réunion d’équipe 🎙 café";

#[test]
fn rename_selects_the_title_and_keeps_edits_until_saved_or_cancelled() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store
            .import(&ImportBundle {
                recording: Recording {
                    id: ID.into(),
                    source_key: "fixture:rename".into(),
                    source_kind: "meeting".into(),
                    source_title: "Synthetic".into(),
                    title_override: Some(ORIGINAL.into()),
                    generated_title: None,
                    created_at: "2026-01-01T12:34:00Z".into(),
                    duration_ms: Some(1000),
                    metadata: serde_json::json!({}),
                },
                tracks: Vec::<AudioTrack>::new(),
                segments: vec![],
                original: serde_json::json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
        store
    });
    let saved = || {
        runtime
            .block_on(store.detail(ID))
            .unwrap()
            .unwrap()
            .recording
            .title_override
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
    visual.simulate_resize(gpui::size(px(1100.), px(760.)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.detail.is_some() && !view.busy()
        })
    });

    // Value, selected text, and whether the field and Rename hold focus.
    let state = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let view = view.read(cx);
            let input = view.title.read(cx);
            let value = input.value().to_string();
            (
                view.editing_title,
                value[input.selected_range()].to_owned(),
                value,
                view.title.focus_handle(cx).is_focused(window),
                view.rename_focus.is_focused(window),
            )
        })
    };
    let editing =
        |selected: &str, value: &str| (true, selected.to_owned(), value.to_owned(), true, false);
    let closed = |visual: &mut VisualTestContext| {
        let (editing, _, _, field, rename) = state(visual);
        assert_eq!((editing, field, rename), (false, false, true));
    };

    // The pointer entry point selects everything; typing replaces it.
    click(&mut visual, "rename-recording");
    assert_eq!(state(&mut visual), editing(ORIGINAL, ORIGINAL));
    visual.simulate_input("Discarded 名前");
    assert_eq!(state(&mut visual), editing("", "Discarded 名前"));
    click(&mut visual, "cancel-title");
    closed(&mut visual);
    assert_eq!(saved().as_deref(), Some(ORIGINAL));

    // Focus is back on Rename, so the keyboard reopens it with a fresh copy.
    press(&mut visual, "enter");
    assert_eq!(state(&mut visual), editing(ORIGINAL, ORIGINAL));
    press(&mut visual, "right");
    assert_eq!(state(&mut visual), editing("", ORIGINAL));
    for _ in 0..4 {
        press(&mut visual, "shift-left");
    }
    assert_eq!(state(&mut visual), editing("café", ORIGINAL));

    // Neither a redraw nor a background refresh reselects or overwrites.
    visual.simulate_input("thé");
    press(&mut visual, "shift-left");
    let edited = "Réunion d’équipe 🎙 thé";
    cx.update(|cx| view.update(cx, |view, cx| view.meeting_recording_changed(ID.into(), cx)));
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    bounds(&mut visual, "title-field");
    assert_eq!(state(&mut visual), editing("é", edited));

    press(&mut visual, "cmd-a");
    assert_eq!(state(&mut visual), editing(edited, edited));

    // An ordinary drag selects part of the text.
    let field = bounds(&mut visual, "title-field");
    let at = |x: f32| point(field.left() + px(x), field.center().y);
    visual.simulate_mouse_down(at(10.), MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_move(at(90.), MouseButton::Left, Modifiers::none());
    visual.simulate_mouse_up(at(90.), MouseButton::Left, Modifiers::none());
    let (_, dragged, value, focused, _) = state(&mut visual);
    assert!(focused && value == edited);
    assert!(
        !dragged.is_empty() && dragged.len() < edited.len() && edited.starts_with(&dragged),
        "{dragged:?}"
    );

    press(&mut visual, "escape");
    closed(&mut visual);
    assert_eq!(saved().as_deref(), Some(ORIGINAL));

    // Enter saves the replacement, which persists.
    click(&mut visual, "rename-recording");
    visual.simulate_input("Überprüfung ✓ 会議 🎧");
    press(&mut visual, "enter");
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            !view.editing_title && !view.busy()
        })
    });
    closed(&mut visual);
    assert_eq!(saved().as_deref(), Some("Überprüfung ✓ 会議 🎧"));
    click(&mut visual, "rename-recording");
    assert_eq!(
        state(&mut visual),
        editing("Überprüfung ✓ 会議 🎧", "Überprüfung ✓ 会議 🎧")
    );
    // The header dates the recording, whatever it is now called.
    let recorded = crate::display::recorded_at("2026-01-01T12:34:00Z");
    assert!(
        recorded.contains("2026 at ") && recorded.ends_with('M'),
        "{recorded}"
    );
    assert_ne!(saved().as_deref(), Some(ORIGINAL));
    click(&mut visual, "cancel-title");
    bounds(&mut visual, format!("recorded-at:{recorded}").leak());
}

struct TitleField(gpui::Entity<gpui_base::input::InputState>);
impl gpui::Render for TitleField {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::{ParentElement, Styled};
        gpui::div()
            .size_full()
            .p(px(10.))
            .bg(gpui::rgb(ui::BACKGROUND))
            .text_color(gpui::rgb(ui::TEXT))
            .text_size(px(16.))
            .child(crate::field(&self.0))
    }
}

/// Renders the focused, fully selected field with the Metal headless renderer
/// and returns its pixels.
fn render_selected(configure: bool) -> Vec<[u8; 3]> {
    let mut cx = gpui::HeadlessAppContext::with_platform(
        Arc::new(gpui_apple::AppleTextSystem::new()),
        Arc::new(()),
        || {
            Ok(Some(Box::new(
                gpui_apple::metal_renderer::MetalHeadlessRenderer::new(),
            )))
        },
    );
    cx.update(|cx| {
        gpui_base::init(cx);
        let theme = gpui_base::Theme::global_mut(cx);
        theme.appearance = gpui_base::ThemeAppearance::Dark;
        theme.tokens.colors = gpui_base::ColorTokens::dark();
    });
    let window = cx
        .open_window(gpui::size(px(320.), px(60.)), |window, cx| {
            let input = if configure {
                crate::name_input(window, cx, "Recording title")
            } else {
                crate::input(window, cx, "", "Recording title")
            };
            input.update(cx, |input, cx| {
                input.set_value("Selected title WWW", window, cx)
            });
            gpui::AppContext::new(cx, |_| TitleField(input))
        })
        .unwrap();
    cx.update_window(window.into(), |root, window, cx| {
        window.activate_window();
        let input = root.downcast::<TitleField>().unwrap().read(cx).0.clone();
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window.into(), |_, window, cx| {
        assert!(window.is_window_active());
        window.draw(cx).clear(cx);
    })
    .unwrap();
    let image = cx.capture_screenshot(window.into()).unwrap();
    image.pixels().map(|p| [p[0], p[1], p[2]]).collect()
}

fn luminance(color: [u8; 3]) -> f64 {
    let channel = |value: u8| {
        let value = f64::from(value) / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color[0]) + 0.7152 * channel(color[1]) + 0.0722 * channel(color[2])
}

fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn rgb_of(color: u32) -> [u8; 3] {
    let [_, r, g, b] = color.to_be_bytes();
    [r, g, b]
}

#[test]
fn rendered_title_selection_is_visible_and_its_text_readable() {
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 3);
    let count = |pixels: &[[u8; 3]], color| pixels.iter().filter(|p| near(**p, color)).count();
    let selection = rgb_of(ui::TEXT_SELECTION);
    let surface = rgb_of(ui::SIDEBAR);
    let text = rgb_of(ui::TEXT);

    let pixels = render_selected(true);
    let highlighted = count(&pixels, selection);
    let glyphs = pixels
        .iter()
        .filter(|p| contrast(**p, selection) >= 4.0 && luminance(**p) > luminance(selection))
        .count();
    let without = count(&render_selected(false), selection);
    eprintln!(
        "title selection: {highlighted} highlight pixels, {glyphs} glyph pixels, \
         {without} without the style; highlight/field {:.2}:1, text/highlight {:.2}:1",
        contrast(selection, surface),
        contrast(text, selection)
    );
    // The highlight covers the line, glyphs stay legible on it, and it comes
    // from the title field's style rather than the palette.
    assert!(highlighted > 1000, "{highlighted}");
    assert!(glyphs > 100, "{glyphs}");
    assert_eq!(without, 0);
    assert!(contrast(selection, surface) >= 3.0);
    assert!(contrast(text, selection) >= 4.5);
}
