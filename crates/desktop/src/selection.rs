//! Multiple selection in the Library list, by stable recording identity. It only
//! ever holds rows the list shows and never grows on its own. Single-recording
//! actions are hidden while it holds anything.
use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Selection {
    ids: BTreeSet<String>,
    /// Where a Shift range starts.
    anchor: Option<String>,
}

impl Selection {
    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
    }
}

impl Workbench {
    /// The selected recordings that the list shows, in its order. Anything that
    /// acts on several recordings must take them from here.
    pub(super) fn selected_recordings(&self) -> Vec<&Recording> {
        self.visible_recordings()
            .into_iter()
            .filter(|recording| self.selection.contains(&recording.id))
            .collect()
    }

    pub(super) fn click_recording(
        &mut self,
        id: String,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !(modifiers.secondary() || modifiers.shift) {
            self.open(id.clone(), window, cx);
            self.selection.anchor = Some(id);
            return;
        }
        let visible = self
            .visible_recordings()
            .iter()
            .map(|recording| recording.id.clone())
            .collect::<Vec<_>>();
        let position = |id: &str| visible.iter().position(|row| row == id);
        let Some(clicked) = position(&id) else {
            return;
        };
        let open = self
            .requested_recording
            .clone()
            .filter(|open| position(open).is_some());
        if modifiers.shift {
            let anchor = self.selection.anchor.clone().or(open);
            let start = anchor.as_deref().and_then(position).unwrap_or(clicked);
            self.selection.ids = visible[start.min(clicked)..=start.max(clicked)]
                .iter()
                .cloned()
                .collect();
            self.selection.anchor = Some(visible[start].clone());
        } else {
            // The open recording is highlighted, so it starts out selected.
            if self.selection.is_empty() {
                self.selection.ids.extend(open);
            }
            if !self.selection.ids.remove(&id) {
                self.selection.ids.insert(id.clone());
            }
            self.selection.anchor = Some(id);
        }
        self.prune_selection();
        if !self.selection.is_empty() {
            // A question about one recording can't stay up over several.
            self.dismiss_transcript_overlay();
            self.source_label.dismiss_confirmation();
            self.source_label_history.dismiss_review();
            self.confirm_action = None;
        }
        cx.notify();
    }

    /// Selecting only the open recording is ordinary single selection.
    pub(super) fn prune_selection(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let visible = self
            .selected_recordings()
            .iter()
            .map(|recording| recording.id.clone())
            .collect::<BTreeSet<_>>();
        self.selection.ids = visible;
        let only_open = self.selection.ids.len() == 1
            && self
                .requested_recording
                .as_ref()
                .is_some_and(|open| self.selection.ids.contains(open));
        if only_open {
            self.selection.ids.clear();
        }
    }

    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if self.selection.is_empty() {
            return false;
        }
        self.selection = Default::default();
        cx.notify();
        true
    }

    /// Fixed height, so selecting never moves a row under the pointer.
    /// A `single` pane has no summary beside it, so the footer offers review.
    pub(super) fn list_footer(
        &self,
        shown: usize,
        collapsed: bool,
        single: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = self.selected_recordings().len();
        let footer = div()
            .debug_selector(|| "library-footer".into())
            .h(px(34.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px(px(if collapsed { 4. } else { 16. }))
            .border_t_1()
            .border_color(rgb(BORDER));
        if self.selection.is_empty() {
            let noun = if shown == 1 {
                "recording"
            } else {
                "recordings"
            };
            return footer.child(caption(format!("{shown} {noun}")));
        }
        let text = if collapsed {
            selected.to_string()
        } else {
            format!("{selected} of {shown} selected")
        };
        let selector = format!("selection-count:{selected}");
        footer
            .child(div().debug_selector(move || selector).child(caption(text)))
            .when(single && !collapsed, |footer| {
                footer.child(self.review_deletion_button("review-bulk-deletion-narrow", cx))
            })
            .when(!collapsed, |footer| {
                footer.child(
                    div().debug_selector(|| "clear-selection".into()).child(
                        quiet("clear-selection", "Clear")
                            .accessibility_label("Clear selection")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.clear_selection(cx);
                            })),
                    ),
                )
            })
    }

    /// Stands in for the reader, naming exactly what is selected.
    pub(super) fn selection_summary(&self, back: bool, cx: &mut Context<Self>) -> Div {
        let selected = self.selected_recordings();
        let noun = if selected.len() == 1 {
            "recording"
        } else {
            "recordings"
        };
        let mut rows = div()
            .id("selection-summary-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2();
        for recording in &selected {
            let selector = format!("selected:{}", recording.id);
            rows = rows.child(
                div()
                    .debug_selector(move || selector)
                    .flex_shrink_0()
                    .child(label(display::title(recording)).truncate())
                    .child(caption(display::deletion_target(
                        &recording.created_at,
                        recording.duration_ms,
                    ))),
            );
        }
        div()
            .debug_selector(|| "selection-summary".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .when(back, |view| {
                view.child(self.back_to_library("‹ Back", cx).self_start())
            })
            .child(section_heading(format!(
                "{} {noun} selected",
                selected.len()
            )))
            .child(supporting(
                "Actions for one recording are hidden while several are selected. Click one recording, or press Escape.",
            ))
            .child(
                div()
                    .flex()
                    .child(self.review_deletion_button("review-bulk-deletion", cx)),
            )
            .child(rows)
    }
}
