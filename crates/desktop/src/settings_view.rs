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
            .mb_3()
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

    pub(super) fn privacy_settings(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(self.meeting_assistance_settings(cx))
            .child(self.writing_assistance(cx))
            .when(self.editing_prompt, |view| {
                view.child(self.writing_assistance_editor(cx))
            })
    }

    fn edit_prompt(
        &mut self,
        profile: Option<PromptProfile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = |value: fn(&PromptProfile) -> &String| {
            profile.as_ref().map(value).cloned().unwrap_or_default()
        };
        self.profile_prompt.update(cx, |state, cx| {
            state.set_value(text(|p| &p.prompt), window, cx)
        });
        self.editing_prompt = true;
        self.prompt_id = profile.as_ref().map(|p| p.id.clone());
        self.prompt_route = profile
            .as_ref()
            .map(|p| p.route.clone())
            .unwrap_or_else(|| "remote".into());
        let arguments = profile.as_ref().map_or_else(
            || "[]".into(),
            |p| serde_json::to_string(&p.arguments).unwrap_or_default(),
        );
        for (entity, value) in [
            (&self.profile_bundle, text(|p| &p.bundle_id)),
            (&self.profile_name, text(|p| &p.application_name)),
            (&self.profile_executable, text(|p| &p.executable)),
            (&self.profile_arguments, arguments),
        ] {
            entity.update(cx, |state, cx| state.set_value(value, window, cx));
        }
        cx.notify();
    }

    fn writing_assistance(&self, cx: &mut Context<Self>) -> Div {
        let stack = stacked(self.group_width);
        let rows = self.prompts.iter().enumerate().map(|(index, profile)| {
            let edit = profile.clone();
            let revoke = profile.clone();
            let state = if profile.authorized && profile.enabled {
                "On"
            } else if profile.authorized {
                "Off"
            } else {
                "Not authorized"
            };
            let actions = div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    button(("edit-prompt", index), "Edit")
                        .accessibility_label(format!("Edit {}", profile.application_name))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_prompt(Some(edit.clone()), window, cx)
                        })),
                )
                .child(
                    quiet(("revoke-prompt", index), "Revoke")
                        .accessibility_label(format!("Revoke {}", profile.application_name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let mut p = revoke.clone();
                            p.authorized = false;
                            p.enabled = false;
                            let service = this.settings.clone();
                            this.task(
                                "Revoking AI route",
                                async move {
                                    service.save_prompt(&p).await?;
                                    Ok(Update::Settings(
                                        service.shortcuts().await?,
                                        service.prompts().await?,
                                    ))
                                },
                                cx,
                            );
                        })),
                );
            setting_row(
                profile.application_name.clone(),
                Some(format!("{} route · {state}", display::label(&profile.route)).into()),
                actions,
                stack,
            )
        });
        let list = if self.prompts.is_empty() {
            group([supporting("No apps are set up for rewriting.").py_3()])
        } else {
            group(rows)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header(
                "Writing assistance",
                button("new-prompt", "Add app")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.edit_prompt(None, window, cx)
                    })),
            ))
            .child(supporting(
                "Transcription and speaker detection run on this Mac. Choose how to rewrite dictation for each app. Your original words are saved.",
            ))
            .child(list)
            .child(supporting(
                "Check the instructions and provider before allowing a tool to send text off this Mac.",
            ))
    }

    fn writing_assistance_editor(&self, cx: &mut Context<Self>) -> Div {
        let labeled = |title: &'static str, control: Div| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label(title))
                .child(control)
        };
        let routes = div().flex().flex_wrap().gap_1().children(
            [("remote", "Remote"), ("local", "Local")]
                .into_iter()
                .enumerate()
                .map(|(index, (route, title))| {
                    choice(("prompt-route", index), title, self.prompt_route == route).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.prompt_route = route.into();
                            cx.notify();
                        }),
                    )
                }),
        );
        let editor = settings_panel()
            .child(labeled("Application bundle identifier", field(&self.profile_bundle)))
            .child(labeled("Application name", field(&self.profile_name)))
            .child(labeled(
                "Your transformation prompt",
                div()
                    .p_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(SIDEBAR))
                    .child(Textarea::new(&self.profile_prompt)),
            ))
            .child(labeled(
                "AI CLI executable (absolute path)",
                field(&self.profile_executable),
            ))
            .child(labeled(
                "CLI arguments (JSON array, no shell expansion)",
                field(&self.profile_arguments),
            ))
            .child(labeled("Route", routes))
            .child(supporting(
                "Declare local only if you have verified that the CLI runs inference on this device. A remote route may send your transcript to its provider.",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        primary("authorize-prompt", "Authorize this route & save").on_click(
                            cx.listener(|this, _, _, cx| this.save_prompt(true, cx)),
                        ),
                    )
                    .child(button("save-prompt-draft", "Save disabled draft").on_click(
                        cx.listener(|this, _, _, cx| this.save_prompt(false, cx)),
                    ))
                    .child(quiet("close-prompt", "Close").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.editing_prompt = false;
                            cx.notify();
                        },
                    ))),
            );
        settings_group(
            "App settings",
            "Review how this app should handle your dictation.",
            editor,
        )
    }

    pub(super) fn can_disable_dictation(&self) -> bool {
        self.dictation_disable_blocker().is_none()
    }

    pub(super) fn stop_dictation(&mut self, cx: &mut Context<Self>) {
        if self.can_disable_dictation()
            && let Some(stop) = &self.dictation_stop
        {
            stop.store(true, Ordering::SeqCst);
        }
        if !self.quit.in_progress() && !self.update_installing {
            self.set_listener_request(false, cx);
            cx.notify();
        }
    }

    fn save_listener_startup(
        &mut self,
        preferences: jesinia_application::settings::ListenerStartupPreferences,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.listener_preferences == preferences {
            return true;
        }
        match startup::save_listener_preferences(&self.startup_root, preferences) {
            Ok(()) => {
                self.listener_preferences = preferences;
                cx.notify();
                true
            }
            Err(error) => {
                self.last_error = Some(format!(
                    "Could not save the listener startup preference. {error}"
                ));
                cx.notify();
                false
            }
        }
    }

    pub(super) fn set_listener_request(&mut self, requested: bool, cx: &mut Context<Self>) -> bool {
        let mut preferences = self.listener_preferences;
        preferences.listener_requested = requested;
        self.save_listener_startup(preferences, cx)
    }

    fn change_login(&mut self, requested: Option<bool>, cx: &mut Context<Self>) {
        let Some(login) = self.login_settings.clone() else {
            return;
        };
        if self.login_update_pending || self.quit.in_progress() || self.update_installing {
            return;
        }
        self.login_update_pending = true;
        let root = self.startup_root.clone();
        self.task(
            "Checking login registration",
            async move {
                let result = tokio::task::spawn_blocking(move || {
                    let result = requested.map_or(Ok(()), |requested| {
                        login
                            .set(&root, requested)
                            .map_err(|error| format!("{error:#}"))
                    });
                    (login.snapshot(), result)
                })
                .await;
                let (snapshot, result) = match result {
                    Ok(result) => result,
                    Err(error) => (
                        startup::LoginSnapshot {
                            requested_root: Err(anyhow::anyhow!(
                                "Could not read login preferences"
                            )),
                            registration: jesinia_application::settings::LoginRegistration::Unknown,
                        },
                        Err(format!("Could not check login registration. {error}")),
                    ),
                };
                Ok(Update::LoginChanged(snapshot, result))
            },
            cx,
        );
    }

    fn startup_settings(&self, cx: &mut Context<Self>) -> Div {
        use jesinia_application::settings::LoginRegistration;
        let stack = stacked(self.group_width);
        let restore = self.listener_preferences.restore_listener;
        let requested = self.listener_preferences.listener_requested;
        let closing = self.shutdown_blocker();
        let mut rows = vec![setting_row(
            "Restore previously enabled dictation",
            Some(if requested {
                "This library’s last listener request was Enable.".into()
            } else {
                "This library has no saved Enable request.".into()
            }),
            div()
                .flex()
                .gap_2()
                .flex_wrap()
                .child(gated(
                    "restore-listener",
                    button(
                        "restore-listener",
                        if restore {
                            "Turn restoration off"
                        } else {
                            "Turn restoration on"
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let mut preferences = this.listener_preferences;
                        preferences.restore_listener = !preferences.restore_listener;
                        this.save_listener_startup(preferences, cx);
                    })),
                    closing,
                ))
                .when(requested && self.dictation_stop.is_none(), |actions| {
                    actions.child(gated(
                        "clear-listener-request",
                        quiet("clear-listener-request", "Clear enable request").on_click(
                            cx.listener(|this, _, _, cx| {
                                Control::DisableDictation.dispatch(this, cx)
                            }),
                        ),
                        closing,
                    ))
                }),
            stack,
        )];
        if let Some(snapshot) = &self.login_snapshot {
            let observed = match snapshot.registration {
                LoginRegistration::Unavailable => "Unavailable",
                LoginRegistration::NotRegistered => "Not registered",
                LoginRegistration::Enabled => "Registered",
                LoginRegistration::RequiresApproval => "Needs approval in System Settings",
                LoginRegistration::Unknown => "Unavailable or unknown",
            };
            let request = match &snapshot.requested_root {
                Ok(Some(root)) => format!("On for {}", root.display()),
                Ok(None) => "Off".into(),
                Err(_) => "Unreadable".into(),
            };
            let login_blocker = self.login_blocker();
            rows.push(setting_row(
                "Launch at login",
                Some(format!("Saved request: {request} · macOS: {observed}").into()),
                div()
                    .flex()
                    .gap_2()
                    .flex_wrap()
                    .child(gated(
                        "login-on",
                        button("login-on", "Use this library at login").on_click(
                            cx.listener(|this, _, _, cx| this.change_login(Some(true), cx)),
                        ),
                        login_blocker,
                    ))
                    .child(gated(
                        "login-off",
                        quiet("login-off", "Turn off").on_click(
                            cx.listener(|this, _, _, cx| this.change_login(Some(false), cx)),
                        ),
                        login_blocker,
                    ))
                    .child(gated(
                        "login-refresh",
                        quiet("login-refresh", "Refresh status")
                            .on_click(cx.listener(|this, _, _, cx| this.change_login(None, cx))),
                        login_blocker,
                    )),
                stack,
            ));
        }
        settings_group(
            "Startup",
            "Choose whether macOS opens Jesinia at login and whether this library restores dictation on restart.",
            group(rows),
        )
    }

    fn dictation_action(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        if self.dictation_stop.is_some() {
            let blocker = self.dictation_disable_blocker();
            gated(
                "stop-listening",
                button(
                    "stop-listening",
                    if blocker.is_some() {
                        "Stopping…"
                    } else {
                        "Disable dictation"
                    },
                )
                .on_click(
                    cx.listener(|this, _, _, cx| Control::DisableDictation.dispatch(this, cx)),
                ),
                blocker,
            )
        } else {
            gated(
                "start-listening",
                primary("start-listening", "Enable dictation").on_click(
                    cx.listener(|this, _, _, cx| Control::EnableDictation.dispatch(this, cx)),
                ),
                self.dictation_enable_blocker(),
            )
        }
    }

    pub(super) fn dictation_header(&self, cx: &mut Context<Self>) -> Div {
        let action = self.dictation_action(cx);
        use crate::activity::DictationStatus;
        let activity = self.activity();
        let status = activity.dictation;
        div().flex().flex_col().gap_2()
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
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(status_tag(activity.dictation_label(), if matches!(status, DictationStatus::Listening | DictationStatus::Recording | DictationStatus::Saving) { SUCCESS } else { MUTED }))
                            .child(supporting(self.shortcut_hint())),
                    )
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
        use crate::activity::DictationStatus::*;
        if self.activity().dictation == Off && self.dictation_needs_setup() {
            "Finish the setup below to use dictation.".into()
        } else if shortcuts.is_empty() {
            "Choose a hold key in Dictation settings.".into()
        } else {
            match self.activity().dictation {
                Listening | Recording | Saving => {
                    format!(
                        "Hold {} to speak. Release to insert.",
                        shortcuts.join(" or ")
                    )
                }
                Starting | Stopping => String::new(),
                Failed => "Review the listener error before trying again.".into(),
                Off => format!("Enable dictation to use {}.", shortcuts.join(" or ")),
            }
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
        let busy = self.busy_blocker();
        let stack = stacked(self.group_width);
        let listening = self.dictation_stop.is_some();
        // A saved binding only works while the listener runs.
        let mut shortcuts = vec![setting_row(
            "Dictation listener",
            Some(self.activity().dictation_label().into()),
            self.dictation_action(cx),
            stack,
        )];
        for (index, binding) in self.shortcuts.iter().enumerate() {
            let toggle = binding.id.clone();
            let remove = binding.id.clone();
            let name = shortcut_label(binding);
            let actions = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(if !binding.enabled {
                    status_tag("Off", MUTED)
                } else if listening {
                    status_tag("Active", SUCCESS)
                } else {
                    status_tag("Saved", MUTED)
                })
                .child(gated(
                    ("toggle-binding", index),
                    button(
                        ("toggle-binding", index),
                        if binding.enabled { "Disable" } else { "Enable" },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let mut bindings = this.shortcuts.clone();
                        if let Some(b) = bindings.iter_mut().find(|b| b.id == toggle) {
                            b.enabled = !b.enabled;
                            this.persist_shortcuts(bindings, cx);
                        }
                    })),
                    busy,
                ))
                .child(gated(
                    ("remove-binding", index),
                    quiet(("remove-binding", index), "Remove").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.persist_shortcuts(
                                this.shortcuts
                                    .iter()
                                    .filter(|b| b.id != remove)
                                    .cloned()
                                    .collect(),
                                cx,
                            );
                        },
                    )),
                    busy,
                ));
            shortcuts.push(setting_row(name, None, actions, stack));
        }
        if self.shortcuts.is_empty() {
            shortcuts.push(
                div()
                    .py_3()
                    .child(supporting("Add a shortcut below to enable dictation.")),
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
                    controls = controls.child(gated(
                        key,
                        button(key, label).on_click(cx.listener(move |this, _, _, cx| {
                            this.add_shortcut(key, vec![], cx);
                        })),
                        busy,
                    ));
                }
            }
            controls = controls.child(gated(
                "record-shortcut",
                primary("record-shortcut", "Record shortcut")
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
                busy,
            ));
        }
        let guidance = if self.recording_shortcut.is_some() {
            "Press your shortcut, then release it. Escape cancels."
        } else {
            "Choose a right-side modifier, F1–F20, or a combination like Control + D. Some keyboards handle Fn internally."
        };
        let links = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(
                quiet("go-to-dictation", "Open Dictation")
                    .on_click(cx.listener(|this, _, _, cx| this.navigate(Area::Dictation, cx))),
            )
            .child(
                quiet("dictation-microphone-link", "Microphone settings").on_click(cx.listener(
                    |this, _, _, cx| this.navigate(Area::Settings(SettingsTab::Recording), cx),
                )),
            );
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(
                settings_group(
                    "Hold to dictate",
                    "Hold a key while you speak, then release it to insert the text.",
                    group(shortcuts),
                )
                .when(listening, |view| {
                    view.child(supporting(
                        "Changing shortcuts stops dictation. Enable it again after editing.",
                    ))
                })
                .child(links),
            )
            .child(settings_group(
                "Add a shortcut",
                guidance,
                group([div().py_2().child(controls)]),
            ))
            .child(self.startup_settings(cx))
            .child(self.dictation_model_section(cx))
    }
}

pub(super) fn shortcut_label(binding: &gestures::Shortcut) -> String {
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
