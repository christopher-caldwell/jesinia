use gpui::{prelude::*, *};
use gpui_base::Button;

pub const BACKGROUND: u32 = 0x1b1d22;
pub const SIDEBAR: u32 = 0x15171c;
pub const PANEL: u32 = 0x22252c;
pub const ELEVATED: u32 = 0x2a2e37;
pub const BORDER: u32 = 0x343944;
pub const TEXT: u32 = 0xeeeef2;
pub const MICROPHONE_TINT: u32 = 0x242932;
pub const MUTED: u32 = 0xa5abb7;
pub const ACCENT: u32 = 0x91b6ff;
pub const SELECTED: u32 = 0x293b59;
pub const SUCCESS: u32 = 0x90d0b1;
pub const WARNING: u32 = 0xe5bc7c;
pub const DANGER: u32 = 0xf1a4ab;

pub const PROSE_WIDTH: f32 = 680.;
const LIBRARY_LIST_WIDTH: f32 = 266.;
const SIDEBAR_RAIL_WIDTH: f32 = 44.;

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
        .child(label)
}
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button_base(id, label).hover(|s| s.bg(rgb(0x353b46)))
}
pub fn primary(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    button_base(id, label)
        .bg(rgb(ACCENT))
        .border_color(rgb(ACCENT))
        .text_color(rgb(0x15223a))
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
        .text_size(px(24.))
        .line_height(relative(1.15))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}
pub fn page_header(title: &'static str, action: impl IntoElement) -> Div {
    div()
        .flex()
        .items_end()
        .justify_between()
        .gap_3()
        .child(page_title(title))
        .child(action)
}
pub fn section_heading(title: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}
/// Settings headings and guidance always sit above their controls.
pub fn settings_panel() -> Div {
    content_surface().p_3().flex().flex_col().gap_3()
}
pub fn settings_group(
    title: &'static str,
    description: impl Into<SharedString>,
    controls: Div,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(settings_intro(title, description))
        .child(controls)
}

pub fn settings_intro(title: &'static str, description: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(section_heading(title))
        .child(caption(description))
}
pub fn content_surface() -> Div {
    div()
        .rounded_lg()
        .border_1()
        .border_color(rgb(BORDER))
        .bg(rgb(PANEL))
}
pub fn workspace_width() -> Pixels {
    px(920.)
}
pub fn section(title: impl Into<SharedString>, description: impl Into<SharedString>) -> Div {
    div()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap_1()
        .mb_3()
        .child(
            div()
                .text_size(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .child(caption(description))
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
        "speakrs-community-1-cpu" => "Community-1 · CPU",
        "redimnet2-b2" => "ReDimNet2 B2",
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

struct SidebarHint(String);
impl Render for SidebarHint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        content_surface()
            .shadow_md()
            .px_2()
            .py_1()
            .text_color(rgb(TEXT))
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

pub fn sidebar_hint(text: String) -> impl Fn(&mut Window, &mut App) -> AnyView {
    move |_, cx| cx.new(|_| SidebarHint(text.clone())).into()
}

pub fn text_tooltip(text: impl Into<String>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    sidebar_hint(text.into())
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn reader_has_room_at_every_supported_width() {
        for width in 560..=1240 {
            let width = px(width as f32);
            for collapsed in [false, true] {
                let nav = sidebar_width(width, collapsed);
                let list = if single_library_pane(width, collapsed) {
                    px(0.)
                } else {
                    px(266.)
                };
                assert!(width - nav - list >= px(480.));
            }
        }
        assert!(single_library_pane(px(800.), false));
        assert!(!single_library_pane(px(800.), true));
    }
}
