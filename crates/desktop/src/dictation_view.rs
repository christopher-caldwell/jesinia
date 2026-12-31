use super::*;

#[derive(Debug, PartialEq)]
enum OutcomeHint {
    None,
    Inline(&'static str),
    Tooltip(&'static str),
}

fn outcome(
    status: &str,
    verification: Option<&str>,
    has_text: bool,
    failure: &str,
) -> (&'static str, u32, OutcomeHint) {
    let failure = failure.to_ascii_lowercase();
    match status {
        "inserted" if verification == Some("value_readback") => {
            ("Inserted", SUCCESS, OutcomeHint::None)
        }
        "insertion_unverified" if verification == Some("paste_dispatched") => (
            "Paste shortcut sent",
            ACCENT,
            OutcomeHint::Tooltip("Jesinia couldn’t verify the text in the editor."),
        ),
        "inserted" | "insertion_unverified" => (
            "Insertion unverified",
            WARNING,
            OutcomeHint::Inline("Check whether the text appeared before pasting again."),
        ),
        "cancelled" => ("Cancelled", MUTED, OutcomeHint::None),
        "transcript_deleted" => ("Transcript deleted", MUTED, OutcomeHint::None),
        _ if !has_text => (
            "No text",
            WARNING,
            OutcomeHint::Inline("Check your microphone and try speaking again."),
        ),
        _ if (failure.contains("could not be verified") && !failure.contains("key release"))
            || failure.contains("may have occurred")
            || failure.contains("inspect original target")
            || failure.contains("delivery was in progress") =>
        {
            (
                "Check the app",
                WARNING,
                OutcomeHint::Inline("Check whether the text appeared before pasting again."),
            )
        }
        _ if failure.contains("uncertain speech") || failure.contains("incomplete") => (
            "Review text",
            WARNING,
            OutcomeHint::Inline("Some speech may be missing. Check the text before copying."),
        ),
        _ if failure.contains("transformation failed") => (
            "Original saved",
            WARNING,
            OutcomeHint::Inline(
                "The writing assistant couldn’t finish. You can copy the original words.",
            ),
        ),
        _ => (
            "Not inserted",
            WARNING,
            OutcomeHint::Inline("Copy the text and paste it where you want it."),
        ),
    }
}

impl Workbench {
    pub(super) fn recover_interrupted_paste(&mut self, cx: &mut Context<Self>) {
        let service = self.insertion_recovery.clone();
        self.task(
            "Restoring clipboard",
            async move {
                let report = service.recover().await?;
                Ok(Update::Message(
                    if report.restored > 0 {
                        "Clipboard restored"
                    } else if report.discarded > 0 {
                        "Your clipboard has changed. Its current contents were kept."
                    } else {
                        "There was no interrupted paste to recover."
                    }
                    .into(),
                ))
            },
            cx,
        );
    }

    pub(super) fn dictation_view(&self, cx: &mut Context<Self>) -> Div {
        let mut view = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.dictation_header(cx))
            .children(self.dictation_setup_view(cx))
            .child(
                quiet(
                    "recover-clipboard",
                    "Restore clipboard after an interrupted paste",
                )
                .self_start()
                .on_click(cx.listener(|this, _, _, cx| this.recover_interrupted_paste(cx))),
            );
        if let Ok(live) = self.dictation_state.lock() {
            let message = match live["state"].as_str() {
                Some("failed") => Some((
                    "Dictation stopped. Check your microphone and local model, then try again.",
                    DANGER,
                )),
                Some("starting") => Some(("Starting the microphone…", ACCENT)),
                Some("listening") => Some(("Listening… Release the key when you’re done.", ACCENT)),
                Some("transcribing") => Some(("Transcribing…", ACCENT)),
                Some("cancelled") if live["reason"].is_string() && live["reason"] != "escape" => {
                    Some(("Click in a text field and try again.", WARNING))
                }
                _ => None,
            };
            if let Some((message, color)) = message {
                view = view.child(status_tag(message, color));
                if self.show_status_details
                    && let Some(error) =
                        live["message"].as_str().or_else(|| live["reason"].as_str())
                {
                    view = view.child(caption(dictation_error(error)));
                }
            }
        }
        let query = self.dictation_search.read(cx).value().trim().to_lowercase();
        let matches = self
            .dictations
            .iter()
            .filter_map(|receipt| {
                let app = if receipt.status == "transcript_deleted" {
                    "Dictation".to_owned()
                } else {
                    display::app_name(&receipt.target.bundle_id)
                };
                (query.is_empty()
                    || app.to_lowercase().contains(&query)
                    || receipt.raw.to_lowercase().contains(&query))
                .then_some((receipt, app))
            })
            .collect::<Vec<_>>();
        view = view.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(icon("search").text_color(rgb(MUTED)))
                .child(field(&self.dictation_search).flex_1())
                .when(!query.is_empty(), |v| {
                    v.child(
                        quiet("clear-dictation-query", "Clear").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.dictation_search
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                            },
                        )),
                    )
                })
                .child(quiet("refresh-dictations", "Refresh").on_click(cx.listener(
                    |this, _, _, cx| {
                        let service = this.dictation_history.clone();
                        this.task(
                            "Refreshing dictations",
                            async move { Ok(Update::Dictations(service.list().await?)) },
                            cx,
                        );
                    },
                ))),
        );
        if matches.is_empty() {
            view = view.child(div().py_3().child(supporting(if query.is_empty() {
                "Your dictations will appear here. You can open a recording or copy the text."
            } else {
                "No matching dictations. Try another word or app."
            })));
        }
        let mut days: Vec<(String, Vec<Div>)> = vec![];
        for (index, (receipt, app)) in matches.iter().take(self.history_limit).enumerate() {
            let (day, time) = display::day_time(&receipt.created_at);
            let has_text = !receipt.raw.is_empty();
            let (label_text, color, hint) = outcome(
                &receipt.status,
                receipt.insertion.as_ref().map(|r| r.verification.as_str()),
                has_text,
                receipt.failure.as_deref().unwrap_or_default(),
            );
            let tag = status_tag(label_text, color);
            let tag = match hint {
                OutcomeHint::Tooltip(text) => tag
                    .id(("dictation-status", index))
                    .role(Role::Label)
                    .aria_label(label_text)
                    .aria_description(text)
                    .tooltip(text_tooltip(text))
                    .into_any_element(),
                _ => tag.into_any_element(),
            };
            let id = receipt.recording_id.clone();
            let audio_recording = id.clone();
            let audio_title = format!("{} · {}", app, time);
            let mut actions = div().flex().flex_wrap().items_center().gap_1().child(
                quiet(("open-dictation", index), "Open recording").on_click(
                    cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)),
                ),
            );
            actions = actions.child(
                div()
                    .debug_selector(move || format!("dictation-audio-actions-{index}"))
                    .child(
                        quiet(
                            ("dictation-audio-actions", index),
                            "Manage audio and transcript…",
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.open_recording_audio(
                                    audio_recording.clone(),
                                    audio_title.clone(),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    ),
            );
            if has_text {
                let raw = receipt.raw.clone();
                actions = actions.child(
                    button(
                        ("copy-retained", index),
                        if receipt.enhanced.is_some() {
                            "Copy original"
                        } else {
                            "Copy text"
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()));
                        this.status = "Text copied".into();
                        cx.notify();
                    })),
                );
            }
            let heading = div()
                .flex()
                .items_center()
                .flex_wrap()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(label(app.clone()).truncate().max_w(px(200.)))
                        .child(caption(time))
                        .child(tag),
                )
                .child(actions);
            let mut entry = div().py_3().flex().flex_col().gap_1().child(heading);
            if has_text {
                entry = entry.child(body(receipt.raw.clone()));
            }
            if let OutcomeHint::Inline(text) = hint {
                entry = entry.child(supporting(text));
            }
            if self.show_status_details {
                entry = entry.child(caption(receipt.target.bundle_id.clone()));
                if let Some(error) = &receipt.failure {
                    entry = entry.child(caption(dictation_error(error)));
                }
                if let Some(report) = &receipt.insertion {
                    entry = entry.child(caption(format!(
                        "{} · {} · Clipboard {}",
                        display::label(&report.method),
                        display::label(&report.verification),
                        report
                            .clipboard_status
                            .as_deref()
                            .unwrap_or("unchanged")
                            .replace('_', " ")
                    )));
                }
            }
            match days.last_mut() {
                Some((previous, entries)) if *previous == day => entries.push(entry),
                _ => days.push((day, vec![entry])),
            }
        }
        for (day, entries) in days {
            view = view.child(
                div()
                    .flex()
                    .flex_col()
                    .pt_3()
                    .child(section_heading(day))
                    .child(hairlines(div(), entries)),
            );
        }
        if matches.len() > self.history_limit {
            view = view.child(
                button("older-dictations", "Show more")
                    .self_start()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.history_limit += 10;
                        cx.notify();
                    })),
            );
        }
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn outcomes_preserve_uncertainty() {
        assert_eq!(
            outcome(
                "retained_after_failure",
                None,
                true,
                "Clipboard paste requires the original app"
            )
            .0,
            "Not inserted"
        );
        assert_eq!(
            outcome(
                "retained_after_failure",
                None,
                true,
                "Paste could not be verified"
            )
            .0,
            "Check the app"
        );
        assert_eq!(
            outcome("retained_after_failure", None, false, "").0,
            "No text"
        );
        assert_eq!(
            outcome("inserted", Some("value_readback"), true, "").0,
            "Inserted"
        );
        for verification in [None, Some("accessibility_acknowledged")] {
            assert_eq!(
                outcome("inserted", verification, true, "").0,
                "Insertion unverified"
            );
        }
        assert_eq!(
            outcome("insertion_unverified", Some("paste_dispatched"), true, ""),
            (
                "Paste shortcut sent",
                ACCENT,
                OutcomeHint::Tooltip("Jesinia couldn’t verify the text in the editor.")
            )
        );
    }
}
