use gpui::{prelude::*, *};
use gpui_base::Button;

pub const BACKGROUND: u32 = 0x1b1d22;
pub const SIDEBAR: u32 = 0x15171c;
pub const PANEL: u32 = 0x22252c;
pub const ELEVATED: u32 = 0x2a2e37;
pub const BORDER: u32 = 0x343944;
pub const TEXT: u32 = 0xeeeef2;
pub const MICROPHONE_TINT: u32 = 0x242932;
pub const PLAYING_TINT: u32 = 0x23394a;
pub const MUTED: u32 = 0xa5abb7;
pub const ACCENT: u32 = 0x91b6ff;
pub const SELECTED: u32 = 0x293b59;
/// Behind selected text in a field: 3:1 against the field, 4.5:1 under `TEXT`.
pub const TEXT_SELECTION: u32 = 0x3a68bc;
pub const SUCCESS: u32 = 0x90d0b1;
pub const WARNING: u32 = 0xe5bc7c;
pub const DANGER: u32 = 0xf1a4ab;

// Layout widths, in logical points.
pub const SETTINGS_WIDTH: f32 = 720.;
pub const TASK_WIDTH: f32 = 760.;
pub const SPEAKERS_WIDTH: f32 = 960.;
pub const PROSE_WIDTH: f32 = 680.;
const LIBRARY_LIST_WIDTH: f32 = 266.;
const SIDEBAR_RAIL_WIDTH: f32 = 44.;
pub const PICKER_WIDTH: f32 = 220.;
pub const TOOLTIP_WIDTH: f32 = 200.;
const STACK_BELOW: f32 = 520.;
/// Below this window height, chrome gives its room to content.
pub const SHORT_BELOW: f32 = 600.;
const GROUP_INSET: f32 = 16.;

/// Outer inset around a page.
pub fn gutter(window: Pixels) -> Pixels {
    px(if compact_nav(window) { 12. } else { 20. })
}
/// The width a page's content gets after navigation, gutters and its own limit.
pub fn content_width(window: Pixels, collapsed: bool, maximum: Option<f32>) -> Pixels {
    let pane = window - sidebar_width(window, collapsed) - gutter(window) * 2.;
    maximum.map_or(pane, |maximum| pane.min(px(maximum)))
}
/// The usable width inside a group on a page.
pub fn group_width(window: Pixels, collapsed: bool, maximum: Option<f32>) -> Pixels {
    content_width(window, collapsed, maximum) - px(GROUP_INSET * 2.)
}
/// Labels move above their controls when a group is too narrow for both.
pub fn stacked(group: Pixels) -> bool {
    group < px(STACK_BELOW)
}

fn button_base(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    let label = label.into();
    Button::new(id)
        .flex_shrink_0()
        .max_w_full()
        .accessibility_label(label.clone())
        .px_3()
        .py_1p5()
        .min_h(px(28.))
        .rounded_md()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .bg(rgb(ELEVATED))
        .border_1()
        .border_color(rgb(BORDER))
        .text_color(rgb(TEXT))
        .cursor_pointer()
        .focus(|s| s.border_color(rgb(ACCENT)))
        .styles(|s| s.disabled(|s| s.opacity(0.4)))
        .when(!label.is_empty(), |button| button.child(label))
}
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button_base(id, label).hover(|s| s.bg(rgb(0x353b46)))
}
pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button_base(id, label)
        .bg(rgb(ACCENT))
        .border_color(rgb(ACCENT))
        .text_color(rgb(0x15223a))
        // The accent ring would disappear into the accent fill.
        .focus(|s| s.border_color(rgb(TEXT)))
        .hover(|s| s.bg(rgb(0xafcbff)))
        .styles(|s| {
            s.disabled(|s| {
                s.bg(rgb(ELEVATED))
                    .border_color(rgb(BORDER))
                    .text_color(rgb(TEXT))
            })
        })
}
pub fn quiet(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button_base(id, label)
        .bg(gpui::transparent_black())
        .border_color(gpui::transparent_black())
        .text_color(rgb(MUTED))
        .hover(|s| s.bg(rgb(ELEVATED)).text_color(rgb(TEXT)))
}
pub fn sidebar_icon_button(id: &'static str, label: &'static str, glyph: &'static str) -> Button {
    quiet(id, "")
        .accessibility_label(label)
        .size(px(32.))
        .px_0()
        .py_0()
        .justify_center()
        .items_center()
        .child(icon(glyph).size(px(18.)).text_color(rgb(MUTED)))
}
/// A selected control retains its active background while hovered.
pub fn choice(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> Button {
    button_base(id, label)
        .bg(if selected {
            rgb(SELECTED).into()
        } else {
            gpui::transparent_black()
        })
        .border_color(gpui::transparent_black())
        .text_color(rgb(if selected { TEXT } else { MUTED }))
        .aria_selected(selected)
        .hover(move |s| {
            s.bg(rgb(if selected { SELECTED } else { ELEVATED }))
                .text_color(rgb(TEXT))
        })
}
pub fn danger(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button(id, label)
        .text_color(rgb(DANGER))
        .border_color(rgb(0x68434d))
}
pub fn pill(text: impl Into<SharedString>, color: u32) -> Div {
    div()
        .flex_shrink_0()
        .px_2()
        .py_0p5()
        .rounded_sm()
        .text_size(px(10.))
        .font_weight(FontWeight::MEDIUM)
        .bg(rgba((color << 8) | 0x16))
        .text_color(rgb(color))
        .child(text.into())
}
pub fn caption(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(11.))
        .text_color(rgb(MUTED))
        .child(text.into())
}
pub fn page_title(title: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(23.))
        .line_height(relative(1.2))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}
/// A title and its main action. The action wraps below a narrow title.
pub fn page_header(title: impl Into<SharedString>, action: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(page_title(title))
        .child(action)
}
pub fn section_heading(title: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}
/// A section heading with its state or action on the same line.
pub fn section_header(title: impl Into<SharedString>, trailing: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .child(section_heading(title))
        .child(trailing)
}
pub fn label(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}
pub fn supporting(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .line_height(relative(1.4))
        .text_color(rgb(MUTED))
        .child(text.into())
}
/// Reading text.
pub fn body(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .line_height(px(20.))
        .whitespace_normal()
        .child(text.into())
}
/// A state said in words, with a shape so it does not rely on color.
pub fn status_tag(text: impl Into<SharedString>, color: u32) -> Div {
    let mark = match color {
        SUCCESS => "✓",
        WARNING => "!",
        DANGER => "✕",
        ACCENT => "●",
        _ => "○",
    };
    div()
        .flex()
        .min_w_0()
        .items_center()
        .gap_1()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .child(div().flex_shrink_0().child(mark))
        .child(div().min_w_0().child(text.into()))
}
/// What failed, then what is safe or what to do next.
pub fn inline_error(summary: impl Into<SharedString>, detail: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(status_tag(summary, DANGER))
        .child(supporting(detail).text_color(rgb(TEXT)))
}
/// Headings and guidance sit above their group.
pub fn settings_group(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    controls: impl IntoElement,
) -> Div {
    let description = description.into();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(section_heading(title))
                .when(!description.is_empty(), |intro| {
                    intro.child(supporting(description))
                }),
        )
        .child(controls)
}
pub fn content_surface() -> Div {
    div()
        .rounded(px(8.))
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(PANEL))
}
/// A padded surface for focused editing and exceptional states.
pub fn settings_panel() -> Div {
    content_surface()
        .px(px(GROUP_INSET))
        .py_3()
        .flex()
        .flex_col()
        .gap_3()
}
/// One surface for related rows, separated by hairlines.
pub fn group(rows: impl IntoIterator<Item = Div>) -> Div {
    hairlines(content_surface().px(px(GROUP_INSET)), rows)
}
/// Flat records separated by hairlines.
pub fn hairlines(container: Div, rows: impl IntoIterator<Item = Div>) -> Div {
    container.flex().flex_col().children(
        rows.into_iter().enumerate().map(|(index, row)| {
            row.when(index > 0, |row| row.border_t_1().border_color(rgb(BORDER)))
        }),
    )
}
/// A label on the left and its control on the right, or stacked when narrow.
pub fn setting_row(
    title: impl Into<SharedString>,
    help: Option<SharedString>,
    control: impl IntoElement,
    stacked: bool,
) -> Div {
    let tall = help.is_some();
    let text = div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .child(label(title))
        .when_some(help, |text, help| text.child(supporting(help)));
    let control = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .min_w_0()
        .child(control);
    let row = div()
        .flex()
        .gap_2()
        .py_2()
        .min_h(px(if tall { 56. } else { 44. }));
    if stacked {
        row.flex_col()
            .items_start()
            .justify_center()
            .child(text)
            .child(control.w_full())
    } else {
        row.items_center()
            .justify_between()
            .gap_4()
            .child(text.flex_1().min_w(px(140.)))
            .child(control.justify_end())
    }
}
/// The closed state of a picker. Its menu is attached by the caller.
pub fn picker(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    value: impl Into<SharedString>,
) -> Button {
    let value = value.into();
    button(id, "")
        .w(px(PICKER_WIDTH))
        .role(Role::ComboBox)
        .accessibility_label(format!("{}, {value}", name.into()))
        .child(
            div()
                .id("picker-value")
                .flex_1()
                .min_w_0()
                .truncate()
                .tooltip(text_tooltip(value.to_string()))
                .child(value),
        )
        .child(
            div()
                .flex_shrink_0()
                .pl_2()
                .text_color(rgb(MUTED))
                .child("▾"),
        )
}
pub fn icon(name: &'static str) -> Svg {
    svg().path(name).size(px(16.)).flex_shrink_0()
}
pub struct Icons;
impl AssetSource for Icons {
    fn load(&self, path: &str) -> anyhow::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "sidebar" => include_bytes!("../assets/icons/sidebar.svg"),
            "wave" => include_bytes!("../assets/icons/wave.svg"),
            "library" => include_bytes!("../assets/icons/library.svg"),
            "mic" => include_bytes!("../assets/icons/mic.svg"),
            "people" => include_bytes!("../assets/icons/people.svg"),
            "keyboard" => include_bytes!("../assets/icons/keyboard.svg"),
            "models" => include_bytes!("../assets/icons/models.svg"),
            "jobs" => include_bytes!("../assets/icons/jobs.svg"),
            "shield" => include_bytes!("../assets/icons/shield.svg"),
            "settings" => include_bytes!("../assets/icons/settings.svg"),
            "search" => include_bytes!("../assets/icons/search.svg"),
            "plus" => include_bytes!("../assets/icons/plus.svg"),
            "play" => include_bytes!("../assets/icons/play.svg"),
            "pause" => include_bytes!("../assets/icons/pause.svg"),
            "file" => include_bytes!("../assets/icons/file.svg"),
            "link" => include_bytes!("../assets/icons/link.svg"),
            "chevron" => include_bytes!("../assets/icons/chevron.svg"),
            "copy" => include_bytes!("../assets/icons/copy.svg"),
            "edit" => include_bytes!("../assets/icons/edit.svg"),
            "check" => include_bytes!("../assets/icons/check.svg"),
            "close" => include_bytes!("../assets/icons/close.svg"),
            _ => return Ok(None),
        };
        Ok(Some(std::borrow::Cow::Borrowed(bytes)))
    }
    fn list(&self, _: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(vec![])
    }
}

pub fn model_name(id: &str) -> &str {
    match id {
        "parakeet-tdt-0.6b-v3" => "Parakeet v3 · Multilingual",
        "whisper-base.en" => "Whisper Base · English",
        "whisper-small.en" => "Whisper Small · English",
        "speakrs-community-1-coreml" => "Community-1 · Core ML",
        "redimnet2-b2" => "ReDimNet2 B2",
        "speakrs-community-1-cpu" => "Community-1 · CPU",
        "nemotron3-fast128" => "Nemotron · Fast",
        "nemotron3-offline" => "Nemotron · Offline",
        "wespeaker-voxceleb-resnet34" => "WeSpeaker · Voice matching",
        "selected-asr" => "Selected transcription model",
        "selected-diarization" => "Selected speaker model",
        _ => id,
    }
}

// Leave at least 480 points for the reader after navigation and the list.
pub fn compact_nav(width: Pixels) -> bool {
    width < px(960.)
}
pub fn sidebar_width(width: Pixels, collapsed: bool) -> Pixels {
    px(if collapsed {
        SIDEBAR_RAIL_WIDTH
    } else if compact_nav(width) {
        76.
    } else {
        196.
    })
}

pub fn library_drawer_width(collapsed: bool) -> Pixels {
    px(if collapsed {
        SIDEBAR_RAIL_WIDTH
    } else {
        LIBRARY_LIST_WIDTH
    })
}

pub fn single_library_pane(width: Pixels, collapsed: bool) -> bool {
    width - sidebar_width(width, collapsed) < px(748.)
}

/// Shared tooltip width, capped to leave a small margin inside the viewport.
pub fn tooltip_max_width(window: &Window) -> Pixels {
    (window.viewport_size().width - px(8.))
        .min(px(TOOLTIP_WIDTH))
        .max(px(1.))
}

struct TextTooltip(String);
impl Render for TextTooltip {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        content_surface()
            .debug_selector(|| "text-tooltip".into())
            .shadow_md()
            .px_2()
            .py_1()
            .max_w(tooltip_max_width(window))
            .whitespace_normal()
            .text_color(rgb(TEXT))
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

pub fn text_tooltip(text: impl Into<String>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |_, cx| cx.new(|_| TextTooltip(text.clone())).into()
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn pages_get_their_width_after_navigation_and_gutters() {
        assert_eq!(gutter(px(959.)), px(12.));
        assert_eq!(gutter(px(960.)), px(20.));
        let settings = Some(SETTINGS_WIDTH);
        assert_eq!(content_width(px(560.), false, settings), px(460.));
        assert_eq!(content_width(px(560.), true, settings), px(492.));
        assert_eq!(content_width(px(1240.), false, settings), px(720.));
        assert_eq!(content_width(px(1240.), false, None), px(1004.));
    }

    #[::core::prelude::v1::test]
    fn rows_stack_below_520_points_of_group_width() {
        assert!(stacked(px(519.)));
        assert!(!stacked(px(520.)));
        for collapsed in [false, true] {
            assert!(stacked(group_width(
                px(560.),
                collapsed,
                Some(SETTINGS_WIDTH)
            )));
            assert!(!stacked(group_width(
                px(850.),
                collapsed,
                Some(SETTINGS_WIDTH)
            )));
        }
    }

    #[::core::prelude::v1::test]
    fn reader_has_room_at_every_supported_width() {
        for width in 560..=1240 {
            let width = px(width as f32);
            for collapsed in [false, true] {
                let nav = sidebar_width(width, collapsed);
                for drawer_collapsed in [false, true] {
                    let list = if single_library_pane(width, collapsed) {
                        px(0.)
                    } else {
                        library_drawer_width(drawer_collapsed)
                    };
                    assert!(width - nav - list >= px(480.));
                }
            }
        }
        assert!(single_library_pane(px(800.), false));
        assert!(!single_library_pane(px(800.), true));
    }
}
