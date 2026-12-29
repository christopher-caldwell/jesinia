use super::*;
#[cfg(target_os = "macos")]
use gpui_base::ElementExt as _;
use gpui_base::{Button, Radio, RadioGroup};
use serde_json::Value;

#[derive(Default)]
pub(super) struct CaptureSetup {
    pub(super) refreshing_inputs: bool,
    pub(super) saving: bool,
    pub(super) input_error: Option<String>,
    pub(super) preference_error: Option<String>,
    pub(super) recording_error: Option<String>,
    recent_meetings: Option<Result<Vec<Recording>, String>>,
    refreshing_recent: bool,
}

impl CaptureSetup {
    pub(super) fn receive_recent_meetings(&mut self, result: Result<Vec<Recording>, String>) {
        self.refreshing_recent = false;
        self.recent_meetings = Some(result);
    }
}

fn source_label(sources: MeetingAudioSources) -> &'static str {
    match sources {
        MeetingAudioSources::MicrophoneAndSystem => "Microphone + system",
        MeetingAudioSources::Microphone => "Microphone only",
        MeetingAudioSources::System => "System audio only",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AfterRecording {
    Save,
    Transcribe,
    TranscribeWithSpeakers,
}

impl AfterRecording {
    fn selected(preferences: &AudioPreferences) -> Self {
        if preferences.analyze_meetings_after_stop {
            Self::TranscribeWithSpeakers
        } else if preferences.transcribe_meetings_after_stop {
            Self::Transcribe
        } else {
            Self::Save
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Save => "Save audio only",
            Self::Transcribe => "Transcribe",
            Self::TranscribeWithSpeakers => "Transcribe with speakers",
        }
    }
}

impl Workbench {
    pub(super) fn refresh_recording_inputs(&mut self, cx: &mut Context<Self>) {
        if self.capture_setup.refreshing_inputs {
            return;
        }
        self.capture_setup.refreshing_inputs = true;
        let service = self.audio_inspection.clone();
        self.task(
            "Checking microphones",
            async move {
                Ok(Update::Devices(
                    service.devices().await.map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    fn save_recording_preferences(
        &mut self,
        preferences: AudioPreferences,
        cx: &mut Context<Self>,
    ) {
        if self.capture_setup.saving || self.capture_stop.is_some() {
            return;
        }
        self.capture_setup.saving = true;
        self.capture_setup.preference_error = None;
        let service = self.audio_settings.clone();
        self.task(
            "Saving recording settings",
            async move {
                Ok(Update::AudioPreferencesSaved(
                    service
                        .save(&preferences)
                        .await
                        .map(|()| preferences)
                        .map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    pub(super) fn refresh_recent_meetings(&mut self, cx: &mut Context<Self>) {
        if self.capture_setup.refreshing_recent {
            return;
        }
        self.capture_setup.refreshing_recent = true;
        let library = self.library.clone();
        self.task(
            "Loading recent meetings",
            async move {
                let result = library
                    .list(None)
                    .await
                    .map(parakeet_presentation::recent_meetings);
                Ok(Update::RecentMeetings(
                    result.map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    fn recording_devices(&self) -> &[Value] {
        self.devices["devices"]
            .as_array()
            .map_or(&[][..], Vec::as_slice)
    }

    fn saved_microphone(&self) -> Option<&Value> {
        let uid = self.audio_preferences.microphone_uid.as_deref()?;
        self.recording_devices()
            .iter()
            .find(|device| device["uid"].as_str() == Some(uid))
    }

    fn next_meeting_microphone(&self) -> Option<&Value> {
        let devices = self.recording_devices();
        let uid = self.audio_preferences.meeting_microphone(|uid| {
            devices.iter().any(|device| device["uid"].as_str() == Some(uid))
        })?;
        devices.iter().find(|device| device["uid"].as_str() == Some(uid))
    }

    pub(super) fn capture_view(&self, cx: &mut Context<Self>) -> Div {
        let sources = self.audio_preferences.meeting_audio_sources;
        let needs_microphone = sources.includes_microphone() && self.next_meeting_microphone().is_none();
        let checking = sources.includes_microphone() && self.capture_setup.refreshing_inputs;
        let active = self.capture_stop.is_some();
        let health = self.capture.status();
        let status = if self.capture_setup.saving {
            "Saving recording settings…".to_owned()
        } else if checking {
            "Checking microphone…".to_owned()
        } else if needs_microphone {
            "Choose an available microphone in Recording settings.".to_owned()
        } else {
            let capture = format!(
                "{} · {}",
                source_label(sources),
                AfterRecording::selected(&self.audio_preferences).label()
            );
            if !active && sources.includes_microphone()
                && let Some(input) = self.next_meeting_microphone()
                && let Some(name) = input["name"].as_str()
            {
                let role = if input["uid"].as_str()
                    == self.audio_preferences.meeting_backup_microphone_uid.as_deref() {
                    "Backup mic"
                } else {
                    "Mic"
                };
                format!("{capture} · {role}: {name}")
            } else {
                capture
            }
        };

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(page_header(
                        "Record a meeting",
                        self.recording_action(&health, needs_microphone || checking, cx),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(caption(status))
                            .child(
                                quiet("recording-settings-link", "Recording settings").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.navigate(Area::Settings(SettingsTab::Recording), cx);
                                    }),
                                ),
                            ),
                    ),
            )
            .when(active, |view| view.child(self.current_recording(&health)))
            .when_some(
                self.capture_setup.recording_error.as_ref(),
                |view, error| view.child(caption(error.clone()).text_color(rgb(WARNING))),
            )
            .child(self.recent_meetings(cx))
    }

    fn recent_meetings(&self, cx: &mut Context<Self>) -> Div {
        let mut rows = content_surface().flex().flex_col().p_1();
        let meetings = match self.capture_setup.recent_meetings.as_ref() {
            Some(Ok(meetings)) if !meetings.is_empty() => Some(meetings),
            Some(Ok(_)) => {
                rows = rows.child(caption("Saved meetings will appear here.").p_3());
                None
            }
            Some(Err(error)) => {
                rows = rows.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .child(caption(format!("Couldn’t load meetings. {error}")))
                        .child(
                            button("retry-recent-meetings", "Retry")
                                .disabled(self.capture_setup.refreshing_recent)
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.refresh_recent_meetings(cx)),
                                ),
                        ),
                );
                None
            }
            None => {
                rows = rows.child(caption("Loading recent meetings…").p_3());
                None
            }
        };

        if let Some(meetings) = meetings {
            for (index, recording) in meetings.iter().enumerate() {
                let id = recording.id.clone();
                let title = display::title(recording);
                let date = library::date_label(&recording.created_at);
                let title_style = div().min_w_0().flex_1().truncate().child(title.clone());
                rows = rows.child(
                    div()
                        .when(index != 0, |row| row.border_t_1().border_color(rgb(BORDER)))
                        .child(
                            quiet(("recent-meeting", index), "")
                                .w_full()
                                .px_3()
                                .py_2()
                                .justify_start()
                                .gap_3()
                                .text_color(rgb(TEXT))
                                .accessibility_label(format!("Open {title}, {date}"))
                                .child(title_style)
                                .child(caption(date).flex_shrink_0())
                                .when_some(recording.duration_ms, |row, duration| {
                                    row.child(
                                        caption(library::time_label(Some(duration)))
                                            .w(px(46.))
                                            .text_right(),
                                    )
                                })
                                .child(icon("chevron").text_color(rgb(MUTED)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.show_meeting_library(window, cx);
                                    this.open(id.clone(), window, cx);
                                })),
                        ),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(section_heading("Recent meetings"))
                    .when(meetings.is_some(), |header| {
                        header.child(quiet("view-all-meetings", "View all in Library").on_click(
                            cx.listener(|this, _, window, cx| {
                                this.show_meeting_library(window, cx)
                            }),
                        ))
                    }),
            )
            .child(rows)
    }

    fn show_meeting_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.library_filter = library::LibraryFilter::Meetings;
        if !self.search.read(cx).value().is_empty() {
            self.search
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.reload(cx);
        }
        self.navigate(Area::Library, cx);
    }

    pub(super) fn recording_settings(&self, cx: &mut Context<Self>) -> Div {
        let sources = self.audio_preferences.meeting_audio_sources;
        let active = self.capture_stop.is_some();
        let source_choices = [
            MeetingAudioSources::MicrophoneAndSystem,
            MeetingAudioSources::Microphone,
            MeetingAudioSources::System,
        ];
        let source_group = RadioGroup::new("recording-sources")
            .aria_label("Audio sources")
            .axis(Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_1()
            .children(
                source_choices
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| {
                        let selected = sources == value;
                        let label = source_label(value);
                        recording_radio(("recording-source", index), label, selected)
                            .set_position(index + 1, source_choices.len())
                            .disabled(active || self.capture_setup.saving)
                            .child(radio_mark(selected))
                            .child(label)
                            .on_change(radio_listener(cx, move |this, _, cx| {
                                let mut preferences = this.audio_preferences.clone();
                                preferences.meeting_audio_sources = value;
                                this.save_recording_preferences(preferences, cx);
                            }))
                    }),
            );

        div()
            .flex()
            .flex_col()
            .gap_5()
            .child(settings_group(
                "Audio sources",
                "Dictation uses the same microphone.",
                settings_panel()
                    .child(source_group)
                    .child(self.recording_microphone(
                        self.recording_devices(),
                        self.saved_microphone(),
                        active,
                        cx,
                    ))
                    .child(self.backup_microphone_picker(active, cx)),
            ))
            .child(self.after_recording_section(active, cx))
            .child(self.meeting_model_section(cx))
            .when(self.capture_setup.saving, |view| {
                view.child(caption("Saving recording settings…"))
            })
            .when_some(
                self.capture_setup.preference_error.as_ref(),
                |view, error| view.child(caption(error.clone()).text_color(rgb(WARNING))),
            )
    }

    fn recording_microphone(
        &self,
        devices: &[Value],
        selected_mic: Option<&Value>,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let saved_uid = self.audio_preferences.microphone_uid.as_deref();
        let refreshing = self.capture_setup.refreshing_inputs;
        let microphone_label = selected_mic
            .and_then(|device| device["name"].as_str())
            .unwrap_or("Choose microphone");
        let can_choose =
            !active && !refreshing && !self.capture_setup.saving && !devices.is_empty();

        let picker = button("microphone-picker", "")
            .w(px(232.))
            .accessibility_label(format!("Microphone, {microphone_label}"))
            .role(Role::ComboBox)
            .disabled(!cfg!(target_os = "macos") || !can_choose)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pr_2()
                    .truncate()
                    .child(microphone_label.to_owned()),
            )
            .child(div().flex_shrink_0().text_color(rgb(MUTED)).child("▾"));
        let picker = self.with_microphone_menu(picker, cx);

        div()
            .pt_3()
            .border_t_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .w(px(86.))
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Microphone"),
                    )
                    .child(picker)
                    .child(
                        quiet("refresh-audio-devices", "Refresh")
                            .disabled(active || refreshing)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.refresh_recording_inputs(cx)),
                            ),
                    ),
            )
            .when(!active && !refreshing, |view| {
                let feedback = if let Some(error) = self.capture_setup.input_error.as_ref() {
                    Some(format!("Couldn’t check microphones. {error}"))
                } else if devices.is_empty() {
                    Some("Connect a microphone and refresh the list.".into())
                } else if saved_uid.is_some() && selected_mic.is_none() {
                    Some(if self.next_meeting_microphone().is_some() {
                        "The preferred microphone is unavailable. Meetings will start with the backup."
                    } else {
                        "The preferred microphone is unavailable. Choose an input to continue."
                    }.into())
                } else {
                    None
                };
                view.when_some(feedback, |view, message| view.child(caption(message)))
            })
            .when(self.show_status_details, |view| {
                view.child(caption(format!(
                    "Selected input UID: {}",
                    saved_uid.unwrap_or("None")
                )))
            })
    }

    #[cfg(target_os = "macos")]
    fn with_microphone_menu(&self, picker: Button, cx: &Context<Self>) -> Button {
        use std::{cell::Cell, rc::Rc};

        let bounds = Rc::new(Cell::new(Bounds::default()));
        let anchor_bounds = bounds.clone();
        picker
            .on_prepaint(move |painted, _, _| anchor_bounds.set(painted))
            .on_click(cx.listener(move |this, _, window, cx| {
                let Some(anchor) = native_popup::PopupAnchor::below(window, bounds.get()) else {
                    return;
                };
                let devices: Vec<_> = this.devices["devices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|device| {
                        let uid = device["uid"].as_str()?.to_owned();
                        let name = device["name"].as_str().unwrap_or("Unknown input");
                        let label = if device["is_default"] == true {
                            format!("{name} (macOS default)")
                        } else {
                            name.to_owned()
                        };
                        Some((uid, label))
                    })
                    .collect();
                if devices.is_empty() {
                    return;
                }
                let selected = devices.iter().position(|(uid, _)| {
                    this.audio_preferences.microphone_uid.as_ref() == Some(uid)
                });

                // AppKit handles a nested menu event loop. Open it after the current GPUI update.
                cx.spawn(async move |this, cx| {
                    let choice =
                        anchor.select(devices.iter().map(|(_, label)| label.clone()), selected);
                    if let Some(index) = choice
                        && Some(index) != selected
                        && let Some((uid, _)) = devices.get(index)
                    {
                        let _ = this.update(cx, |this, cx| {
                            let mut preferences = this.audio_preferences.clone();
                            preferences.microphone_uid = Some(uid.clone());
                            if preferences.meeting_backup_microphone_uid.as_ref() == Some(uid) {
                                preferences.meeting_backup_microphone_uid = None;
                            }
                            this.save_recording_preferences(preferences, cx);
                        });
                    }
                })
                .detach();
            }))
    }

    #[cfg(not(target_os = "macos"))]
    fn with_microphone_menu(&self, picker: Button, _: &Context<Self>) -> Button {
        picker
    }

    fn backup_microphone_picker(&self, active: bool, cx: &mut Context<Self>) -> Div {
        let backup = self.audio_preferences.meeting_backup_microphone_uid.as_deref();
        let label = backup.map_or("No backup", |uid| {
            self.recording_devices().iter().find(|device| device["uid"].as_str() == Some(uid))
                .and_then(|device| device["name"].as_str()).unwrap_or("Backup unavailable")
        });
        let menu = popup_menu(
            button("backup-microphone-picker", format!("Backup microphone · {label}"))
                .role(Role::ComboBox)
                .disabled(!cfg!(target_os = "macos") || active || self.capture_setup.refreshing_inputs || self.capture_setup.saving),
            cx,
            |this, _| {
                let current = &this.audio_preferences.meeting_backup_microphone_uid;
                let primary = this.audio_preferences.microphone_uid.as_deref();
                let mut devices = vec![(None, "No backup".to_owned())];
                devices.extend(this.recording_devices().iter().filter_map(|device| {
                    let uid = device["uid"].as_str()?;
                    let label = device["name"].as_str().unwrap_or("Unknown input");
                    (Some(uid) != primary).then(|| (Some(uid.to_owned()), label.to_owned()))
                }));
                let selected = devices.iter().position(|(uid, _)| uid == current);
                (devices, selected)
            },
            |this, uid, _, cx| {
                let mut preferences = this.audio_preferences.clone();
                preferences.meeting_backup_microphone_uid = uid;
                this.save_recording_preferences(preferences, cx);
            },
        );
        div()
            .child(menu)
            .child(caption("Used at meeting start if the preferred microphone is unavailable."))
    }

    fn after_recording_section(&self, active: bool, cx: &mut Context<Self>) -> Div {
        let selected = AfterRecording::selected(&self.audio_preferences);
        let options = [
            AfterRecording::Save,
            AfterRecording::Transcribe,
            AfterRecording::TranscribeWithSpeakers,
        ];
        settings_group(
            "After recording",
            "Audio is saved first. Transcription runs on this Mac.",
            settings_panel().child(
                RadioGroup::new("after-recording")
                    .aria_label("After recording")
                    .axis(Axis::Horizontal)
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(options.into_iter().enumerate().map(|(index, value)| {
                        let label = value.label();
                        let checked = value == selected;
                        recording_radio(("after-recording-option", index), label, checked)
                            .set_position(index + 1, options.len())
                            .disabled(active || self.capture_setup.saving)
                            .child(radio_mark(checked))
                            .child(label)
                            .on_change(radio_listener(cx, move |this, _, cx| {
                                let mut preferences = this.audio_preferences.clone();
                                preferences.transcribe_meetings_after_stop =
                                    value != AfterRecording::Save;
                                preferences.analyze_meetings_after_stop =
                                    value == AfterRecording::TranscribeWithSpeakers;
                                this.save_recording_preferences(preferences, cx);
                            }))
                    })),
            ),
        )
    }

    fn recording_action(
        &self,
        health: &Value,
        unavailable: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        if let Some(stop) = &self.capture_stop {
            return danger("stop-recording", "Stop & save")
                .disabled(stop.load(Ordering::SeqCst) || health["state"] == "completed")
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(stop) = &this.capture_stop {
                        stop.store(true, Ordering::SeqCst);
                        this.status = "Saving recording".into();
                        cx.notify();
                    }
                }));
        }

        primary("start-recording", "Start recording")
            .disabled(unavailable || self.capture_setup.saving)
            .on_click(cx.listener(|this, _, _, cx| {
                this.capture_setup.recording_error = None;
                this.start_capture(cx);
            }))
    }

    fn current_recording(&self, health: &Value) -> Div {
        let stopping = self
            .capture_stop
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::SeqCst));
        let (status, color) = match health["state"].as_str() {
            Some("completed") => ("Audio saved · finishing up", ACCENT),
            _ if stopping => ("Saving recording…", ACCENT),
            Some("recording") => ("Recording", DANGER),
            Some("waiting_or_stalled") => ("Waiting for audio", WARNING),
            Some("source_failed" | "failed") => ("Audio source interrupted", WARNING),
            _ => ("Starting…", ACCENT),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading("Current recording"))
            .child(
                content_surface()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_color(rgb(color))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(status),
                    )
                    .child(self.recording_health(health)),
            )
    }

    fn recording_health(&self, health: &Value) -> Div {
        let complete = health["state"] == "completed";
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when_some(health["message"].as_str(), |view, message| {
                view.child(caption(message.to_owned()).text_color(rgb(WARNING)))
            })
            .when(self.show_status_details, |view| {
                view.when_some(health["effective_microphone_uid"].as_str(), |view, uid| {
                    view.child(caption(format!("Actual input UID: {uid}")))
                })
            })
            .children(
                [("microphone", "Microphone"), ("system", "System audio")]
                    .into_iter()
                    .filter_map(|(source, label)| {
                        let h = &health[source];
                        let requested = if source == "microphone" {
                            !health["requested_microphone_uid"].is_null()
                        } else {
                            health["requested_system_audio"] == true
                        };
                        if !requested || (complete && !self.show_status_details) {
                            return None;
                        }
                        let failure = &health["source_failures"][source];
                        let (status, color) = if failure.is_object() {
                            ("Audio unavailable", WARNING)
                        } else if complete {
                            ("Finished", MUTED)
                        } else if h["is_receiving"] == true {
                            ("Recording audio", SUCCESS)
                        } else if h["first_buffer_ready"] == true {
                            ("Audio interrupted", WARNING)
                        } else {
                            ("Waiting for audio", MUTED)
                        };
                        Some(
                            div()
                                .child(
                                    caption(format!("{label} · {status}")).text_color(rgb(color)),
                                )
                                .when_some(failure["message"].as_str(), |view, message| {
                                    view.child(caption(message.to_owned()))
                                })
                                .when(self.show_status_details && h.is_object(), |view| {
                                    view.child(caption(format!(
                                        "{} frames · {} Hz · peak {:.3}",
                                        h["written_frames"],
                                        h["sample_rate"],
                                        h["peak_amplitude"].as_f64().unwrap_or(0.),
                                    )))
                                }),
                        )
                    }),
            )
    }
}

pub(super) fn recording_radio(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Radio {
    Radio::new(id)
        .accessibility_label(label)
        .checked(selected)
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_1p5()
        .min_h(px(28.))
        .border_1()
        .border_color(transparent_black())
        .rounded_md()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .focus(|view| view.border_color(rgb(ACCENT)))
        .hover(move |view| view.bg(rgb(if selected { SELECTED } else { ELEVATED })))
        .styles(|styles| {
            styles
                .checked(|view| view.bg(rgb(SELECTED)))
                .disabled(|view| view.opacity(0.55))
        })
}

pub(super) fn radio_mark(selected: bool) -> Div {
    div()
        .size(px(13.))
        .flex_shrink_0()
        .rounded_full()
        .border_1()
        .border_color(rgb(if selected { ACCENT } else { MUTED }))
        .flex()
        .items_center()
        .justify_center()
        .when(selected, |view| {
            view.child(div().size(px(5.)).rounded_full().bg(rgb(ACCENT)))
        })
}

pub(super) fn radio_listener(
    cx: &Context<Workbench>,
    handler: impl Fn(&mut Workbench, &mut Window, &mut Context<Workbench>) + 'static,
) -> impl Fn(bool, &ClickEvent, &mut Window, &mut App) + 'static {
    let listener = cx.listener(move |this, _: &ClickEvent, window, cx| handler(this, window, cx));
    move |_, event, window, cx| listener(event, window, cx)
}
