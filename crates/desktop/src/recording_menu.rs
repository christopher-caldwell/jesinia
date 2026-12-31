//! The Library row's context menu. It names one recording, fixed when the menu
//! opens, and never changes the selection.
use super::*;

pub(super) struct Menu {
    recording: String,
    position: Point<Pixels>,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
}

impl Workbench {
    pub(super) fn open_recording_menu(
        &mut self,
        recording: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = match self.recording_menu.take() {
            Some(open) => open.previous,
            None => window.focused(cx),
        };
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.recording_menu = Some(Menu {
            recording,
            position,
            focus,
            previous,
        });
        cx.notify();
    }

    pub(super) fn close_recording_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = self.recording_menu.take() else {
            return false;
        };
        if let Some(previous) = menu.previous {
            previous.focus(window, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn recording_context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.recording_menu.as_ref()?;
        // A recording that left the list takes its menu with it.
        let record = self
            .records
            .iter()
            .find(|record| record.id == menu.recording)
            .filter(|_| self.area == Area::Library && !self.recording_audio.is_open())?;
        let id = record.id.clone();
        let title = display::title(record);
        // With several rows selected, say that only this one is meant.
        let label = if self.selection.is_empty() {
            "Delete recording…"
        } else {
            "Delete this recording only…"
        };
        let delete = quiet("context-delete-recording", label)
            .accessibility_label(format!("Delete recording {title}…"))
            .track_focus(&menu.focus)
            .text_color(rgb(WARNING))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_recording_deletion(id.clone(), title.clone(), window, cx);
            }));
        Some(
            deferred(
                anchored()
                    .position(menu.position)
                    .snap_to_window_with_margin(px(8.))
                    .child(
                        div()
                            .debug_selector(|| "recording-menu".into())
                            .occlude()
                            .p_1()
                            .flex()
                            .flex_col()
                            .bg(rgb(PANEL))
                            .border_1()
                            .border_color(rgb(BORDER))
                            .rounded_md()
                            .shadow_lg()
                            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                                this.close_recording_menu(window, cx);
                            }))
                            .child(gated(
                                "context-delete-recording",
                                delete,
                                self.deletion_entry_blocker(),
                            )),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}
