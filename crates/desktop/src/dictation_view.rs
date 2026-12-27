use super::*;

fn outcome(status: &str, has_text: bool, failure: &str) -> (&'static str, u32, &'static str) {
    let failure = failure.to_ascii_lowercase();
    match status {
        "inserted" => ("Inserted", SUCCESS, ""),
        "cancelled" => ("Cancelled", MUTED, ""),
        _ if !has_text => (
            "No text",
            WARNING,
            "Check your microphone and try speaking again.",
        ),
        _ if (failure.contains("could not be verified") && !failure.contains("key release"))
            || failure.contains("may have occurred")
            || failure.contains("inspect original target")
            || failure.contains("delivery was in progress") =>
        {
            (
                "Check the app",
                WARNING,
                "Check whether the text appeared before pasting again.",
            )
        }
        _ if failure.contains("uncertain speech") || failure.contains("incomplete") => (
            "Review text",
            WARNING,
            "Some speech may be missing. Check the text before copying.",
        ),
        _ if failure.contains("transformation failed") => (
            "Original saved",
            WARNING,
            "The writing assistant couldn’t finish. You can copy the original words.",
        ),
        _ => (
            "Not inserted",
            WARNING,
            "Copy the text and paste it where you want it.",
        ),
    }
}

impl Workbench {
    pub(super) fn dictation_view(&self, cx: &mut Context<Self>) -> Div {
        let mut view = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.dictation_header(cx));
        if let Ok(live) = self.dictation_state.lock() {
            let message = match live["state"].as_str() {
                Some("failed") => Some(
                    "Dictation stopped. Check your microphone and local model, then try again.",
                ),
                Some("starting") => Some("Starting the microphone…"),
                Some("listening") => Some("Listening… Release the key when you’re done."),
                Some("transcribing") => Some("Transcribing…"),
                Some("cancelled") if live["reason"].is_string() && live["reason"] != "escape" => {
                    Some("Click in a text field and try again.")
                }
                _ => None,
            };
            if let Some(message) = message {
                view = view.child(caption(message));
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
                let app = display::app_name(&receipt.target.bundle_id);
                (query.is_empty()
                    || app.to_lowercase().contains(&query)
                    || receipt.raw.to_lowercase().contains(&query))
                .then_some((receipt, app))
            })
            .collect::<Vec<_>>();
        view =
            view.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .bg(rgb(SIDEBAR))
                            .rounded_md()
                            .pl_3()
                            .child(icon("search").text_color(rgb(MUTED)))
                            .child(field(&self.dictation_search).flex_1())
                            .when(!query.is_empty(), |v| {
                                v.child(quiet("clear-dictation-query", "Clear").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.dictation_search.update(cx, |input, cx| {
                                            input.set_value("", window, cx)
                                        });
                                    }),
                                ))
                            }),
                    )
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
            view = view.child(content_surface().p_4().child(caption(if query.is_empty() {
                "Your dictations will appear here. You can open a recording or copy the text."
            } else {
                "No matching dictations. Try another word or app."
            })));
        }
        let mut previous_day = String::new();
        for (index, (receipt, app)) in matches.iter().take(self.history_limit).enumerate() {
            let (day, time) = display::day_time(&receipt.created_at);
            if day != previous_day {
                view = view.child(section_heading(day.clone()).mt_2());
                previous_day = day;
            }
            let has_text = !receipt.raw.is_empty();
            let (label, color, hint) = outcome(
                &receipt.status,
                has_text,
                receipt.failure.as_deref().unwrap_or_default(),
            );
            let id = receipt.recording_id.clone();
            let mut row = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .truncate()
                        .max_w(px(170.))
                        .child(app.clone()),
                )
                .child(caption(time).mr_1())
                .child(pill(label, color))
                .child(div().flex_1())
                .child(
                    quiet(("open-dictation", index), "Open recording")
                        .px_2()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open(id.clone(), window, cx)
                        })),
                );
            if has_text {
                let raw = receipt.raw.clone();
                row = row.child(
                    button(
                        ("copy-retained", index),
                        if receipt.enhanced.is_some() {
                            "Copy original"
                        } else {
                            "Copy text"
                        },
                    )
                    .px_2()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(raw.clone()));
                        this.status = "Text copied".into();
                        cx.notify();
                    })),
                );
            }
            let mut card = content_surface()
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(row);
            if has_text {
                card = card.child(
                    div()
                        .text_size(px(14.))
                        .line_height(relative(1.4))
                        .whitespace_normal()
                        .child(receipt.raw.clone()),
                );
            }
            if !hint.is_empty() {
                card = card.child(caption(hint));
            }
            if self.show_status_details {
                card = card.child(caption(receipt.target.bundle_id.clone()));
                if let Some(error) = &receipt.failure {
                    card = card.child(caption(dictation_error(error)));
                }
                if let Some(report) = &receipt.insertion {
                    card = card.child(caption(format!(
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
            view = view.child(card);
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
        if self.show_status_details {
            view = view.child(
                quiet(
                    "recover-clipboard",
                    "Restore clipboard after an interrupted paste",
                )
                .self_start()
                .on_click(cx.listener(|this, _, _, cx| {
                    let service = this.insertion_recovery.clone();
                    this.task(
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
                true,
                "Clipboard paste requires the original app"
            )
            .0,
            "Not inserted"
        );
        assert_eq!(
            outcome(
                "retained_after_failure",
                true,
                "Paste could not be verified"
            )
            .0,
            "Check the app"
        );
        assert_eq!(outcome("retained_after_failure", false, "").0, "No text");
        assert_eq!(outcome("inserted", true, "").0, "Inserted");
    }
}
