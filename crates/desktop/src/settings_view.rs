use super::*;
use gpui_base::Tabs;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsTab {
    Recording,
    Dictation,
    Models,
    Privacy,
    Storage,
}

impl Workbench {
    pub(super) fn settings_header(&self, tab: SettingsTab, cx: &mut Context<Self>) -> Div {
        let tabs = [
            (SettingsTab::Recording, "Recording"),
            (SettingsTab::Dictation, "Dictation"),
            (SettingsTab::Models, "Local models"),
            (SettingsTab::Privacy, "Privacy & AI"),
            (SettingsTab::Storage, "Storage"),
        ];
        div()
            .flex()
            .flex_col()
            .gap_3()
            .mb_2()
            .child(page_title("Settings"))
            .child(
                Tabs::new("settings-tabs")
                    .aria_label("Settings")
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .pb_2()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .children(tabs.into_iter().enumerate().map(|(index, (page, label))| {
                        choice(("settings-tab", index), label, page == tab)
                            .role(Role::Tab)
                            .aria_position_in_set(index + 1)
                            .aria_size_of_set(tabs.len())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.area != Area::Settings(page) {
                                    this.navigate(Area::Settings(page), cx);
                                }
                            }))
                    })),
            )
    }

    fn dictation_action(&self, cx: &mut Context<Self>) -> gpui_base::Button {
        if let Some(stop) = &self.dictation_stop {
            let stopping = stop.load(Ordering::SeqCst);
            button(
                "stop-listening",
                if stopping {
                    "Stopping…"
                } else {
                    "Disable dictation"
                },
            )
            .disabled(stopping)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(stop) = &this.dictation_stop {
                    stop.store(true, Ordering::SeqCst);
                }
                cx.notify();
            }))
        } else {
            primary("start-listening", "Enable dictation")
                .disabled(
                    self.recording_shortcut.is_some() || !self.shortcuts.iter().any(|b| b.enabled),
                )
                .on_click(cx.listener(|this, _, _, cx| this.start_dictation(cx)))
        }
    }

    pub(super) fn dictation_header(&self, cx: &mut Context<Self>) -> Div {
        let action = self.dictation_action(cx);
        div().flex().flex_col().gap_2().mb_2()
            .child(page_header("Dictation", action))
            .when_some(self.last_error.as_deref().filter(|e| e.contains("Privacy & Security")), |view, error| {
                let mut links = div().flex().flex_wrap().gap_2();
                for (name, pane) in [("Accessibility", "Privacy_Accessibility"), ("Input Monitoring", "Privacy_ListenEvent")] {
                    if error.contains(name) {
                        links = links.child(button(pane, format!("Open {name}")).on_click(move |_, _, cx| {
                            cx.open_url(&format!("x-apple.systempreferences:com.apple.preference.security?{pane}"));
                        }));
                    }
                }
                view.child(links)
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(caption(self.shortcut_hint()))
                    .child(
                        quiet("dictation-settings-link", "Dictation settings").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.navigate(Area::Settings(SettingsTab::Dictation), cx);
                            }),
                        ),
                    ),
            )
    }

    fn shortcut_hint(&self) -> String {
        let shortcuts = self
            .shortcuts
            .iter()
            .filter(|b| b.enabled)
            .map(shortcut_label)
            .collect::<Vec<_>>();
        if shortcuts.is_empty() {
            "Choose a hold key in Dictation settings.".into()
        } else if self.dictation_stop.is_some() {
            format!(
                "Hold {} to speak. Release to insert.",
                shortcuts.join(" or ")
            )
        } else {
            format!("Enable dictation to use {}.", shortcuts.join(" or "))
        }
    }

    pub(super) fn add_shortcut(
        &mut self,
        key: &str,
        modifiers: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.recording_shortcut = None;
        self.held_modifier = None;
        let binding = gestures::Shortcut {
            id: new_id(),
            key: key.to_lowercase(),
            modifiers,
            enabled: true,
        };
        if let Err(error) = binding.validate() {
            self.last_error = Some(error.to_string());
            cx.notify();
            return;
        }
        let mut bindings = self.shortcuts.clone();
        if let Some(existing) = bindings.iter_mut().find(|b| {
            let mut active = (*b).clone();
            active.enabled = true;
            active.conflicts(&binding)
        }) {
            if existing.enabled {
                self.status = format!("{} is already enabled", shortcut_label(&binding));
                cx.notify();
                return;
            }
            existing.enabled = true;
        } else {
            bindings.push(binding);
        }
        self.persist_shortcuts(bindings, cx);
    }

    pub(super) fn record_modifier(
        &mut self,
        event: &ModifiersChangedEvent,
        cx: &mut Context<Self>,
    ) {
        // GPUI combines left and right Control. Read only the current AppKit
        // flags event while the shortcut recorder has focus.
        #[cfg(target_os = "macos")]
        {
            use objc2_app_kit::{NSApplication, NSEventType};
            let Some(mtm) = objc2::MainThreadMarker::new() else {
                return;
            };
            let Some(native) = NSApplication::sharedApplication(mtm).currentEvent() else {
                return;
            };
            if native.r#type() != NSEventType::FlagsChanged {
                return;
            }
            let key = match native.keyCode() {
                54 => "right_cmd",
                60 => "right_shift",
                61 => "right_alt",
                62 => "right_ctrl",
                63 => "fn",
                _ => {
                    self.held_modifier = None;
                    cx.notify();
                    return;
                }
            };
            let count = [
                event.shift,
                event.alt,
                event.platform,
                event.control,
                event.function,
            ]
            .into_iter()
            .filter(|active| *active)
            .count();
            if count > 1 {
                self.held_modifier = None;
            } else if count == 1 {
                self.held_modifier = Some(key);
            } else if self.held_modifier.take() == Some(key) {
                self.add_shortcut(key, vec![], cx);
            }
            cx.notify();
        }
    }

    pub(super) fn dictation_settings(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.busy();
        let mut shortcuts = settings_panel();
        for (index, binding) in self.shortcuts.iter().enumerate() {
            let toggle = binding.id.clone();
            let remove = binding.id.clone();
            shortcuts = shortcuts.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .when(index > 0, |v| {
                        v.border_t_1().border_color(rgb(BORDER)).pt_3()
                    })
                    .child(div().flex_1().child(shortcut_label(binding)))
                    .child(pill(
                        if !binding.enabled {
                            "Off"
                        } else if self.dictation_stop.is_some() {
                            "Active"
                        } else {
                            "Saved"
                        },
                        if binding.enabled && self.dictation_stop.is_some() {
                            SUCCESS
                        } else {
                            MUTED
                        },
                    ))
                    .child(
                        button(
                            ("toggle-binding", index),
                            if binding.enabled { "Disable" } else { "Enable" },
                        )
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let mut bindings = this.shortcuts.clone();
                            if let Some(b) = bindings.iter_mut().find(|b| b.id == toggle) {
                                b.enabled = !b.enabled;
                                this.persist_shortcuts(bindings, cx);
                            }
                        })),
                    )
                    .child(
                        quiet(("remove-binding", index), "Remove")
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.persist_shortcuts(
                                    this.shortcuts
                                        .iter()
                                        .filter(|b| b.id != remove)
                                        .cloned()
                                        .collect(),
                                    cx,
                                );
                            })),
                    ),
            );
        }
        let mut controls = div().flex().items_center().flex_wrap().gap_2();
        if self.recording_shortcut.is_some() {
            controls = controls
                .child(pill(
                    match self.held_modifier {
                        Some("fn") => "Release Fn to save",
                        Some("right_ctrl") => "Release Right Control to save",
                        Some("right_cmd") => "Release Right Command to save",
                        Some("right_alt") => "Release Right Option to save",
                        Some(_) => "Release Right Shift to save",
                        None => "Press a shortcut…",
                    },
                    ACCENT,
                ))
                .child(quiet("cancel-binding", "Cancel").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.recording_shortcut = None;
                        this.held_modifier = None;
                        cx.notify();
                    },
                )));
        } else {
            for (key, label) in [("right_ctrl", "Right Control"), ("fn", "Fn / Globe")] {
                if !self
                    .shortcuts
                    .iter()
                    .any(|b| b.key.eq_ignore_ascii_case(key) && b.enabled)
                {
                    controls = controls.child(button(key, label).disabled(busy).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.add_shortcut(key, vec![], cx);
                        }),
                    ));
                }
            }
            controls = controls.child(
                primary("record-shortcut", "Record shortcut")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.held_modifier = None;
                        let started = Instant::now();
                        this.recording_shortcut = Some(started);
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(std::time::Duration::from_secs(10)).await;
                            let _ = this.update(cx, |this, cx| {
                                if this.recording_shortcut == Some(started) {
                                    this.recording_shortcut = None;
                                    this.held_modifier = None;
                                    this.last_error = Some("No shortcut received in 10 seconds. Choose a key directly or try a different combination.".into());
                                    cx.notify();
                                }
                            });
                        }).detach();
                        cx.notify();
                    })),
            );
        }
        let guidance = if self.recording_shortcut.is_some() {
            "Press your shortcut, then release it. Escape cancels."
        } else {
            "Choose a right-side modifier, F1–F20, or a combination like Control + D. Some keyboards handle Fn internally."
        };
        if self.shortcuts.is_empty() {
            shortcuts = shortcuts.child(caption("Add a shortcut below to enable dictation."));
        }
        shortcuts =
            shortcuts
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .items_center()
                        .child(self.dictation_action(cx))
                        .child(quiet("go-to-dictation", "Open Dictation").on_click(
                            cx.listener(|this, _, _, cx| this.navigate(Area::Dictation, cx)),
                        ))
                        .child(
                            quiet("dictation-microphone-link", "Microphone settings").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.navigate(Area::Settings(SettingsTab::Recording), cx)
                                }),
                            ),
                        ),
                )
                .when(self.dictation_stop.is_some(), |v| {
                    v.child(caption(
                        "Changing shortcuts stops dictation. Enable it again after editing.",
                    ))
                });
        div().flex().flex_col().gap_5()
            .child(settings_group("Hold to dictate", "Hold a key while you speak, then release it to insert the text.", shortcuts))
            .child(settings_group("Add a shortcut", guidance, settings_panel().child(controls)))
            .when_some(self.dictation_preload, |view, enabled| {
                let description = if enabled {
                    "Dictation starts faster while listening, but uses more memory."
                } else {
                    "The model can unload after a minute of inactivity. The next dictation may take longer."
                };
                let row = div().flex().items_center().justify_between()
                    .child(pill(if enabled {"On"} else {"Off"}, if enabled {SUCCESS} else {MUTED}))
                    .child(button("toggle-preload", if enabled { "Turn off" } else { "Turn on" })
                        .disabled(self.busy())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let models = this.models.clone();
                            this.task("Saving dictation preference", async move {
                                use parakeet_application::DictationResidency as Residency;
                                let residency = if enabled { Residency::SaveMemory } else { Residency::Always };
                                Ok(Update::DictationPreload(models.set_dictation_residency(residency).await?.dictation_residency == Residency::Always))
                            }, cx);
                        })));
                view.child(settings_group("Keep dictation model loaded", description, settings_panel().child(row)))
            })
    }
}

fn shortcut_label(binding: &gestures::Shortcut) -> String {
    let mut parts = binding
        .modifiers
        .iter()
        .map(|m| {
            match m.as_str() {
                "ctrl" => "Control",
                "cmd" => "Command",
                "shift" => "Shift",
                "alt" => "Option",
                other => other,
            }
            .to_owned()
        })
        .collect::<Vec<_>>();
    parts.push(match binding.key.to_ascii_lowercase().as_str() {
        "fn" => "Fn / Globe".into(),
        "right_ctrl" => "Right Control".into(),
        "right_cmd" => "Right Command".into(),
        "right_shift" => "Right Shift".into(),
        "right_alt" => "Right Option".into(),
        "space" => "Space".into(),
        "pageup" => "Page Up".into(),
        "pagedown" => "Page Down".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "escape" => "Escape".into(),
        other => other.to_uppercase(),
    });
    parts.join(" + ")
}
