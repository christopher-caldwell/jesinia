use super::*;
use gpui_base::{Button, Radio, RadioGroup};
use jesinia_presentation::capture_health;
use serde_json::Value;

#[derive(Default)]
pub(super) struct CaptureSetup {
    pub(super) refreshing_inputs: bool,
    pub(super) saving: bool,
    pub(super) input_error: Option<String>,
    pub(super) preference_error: Option<String>,
    pub(super) recording_error: Option<String>,
    pub(super) saved_warning: Option<(String, String)>,
    recent_meetings: Option<Result<Vec<Recording>, String>>,
    pub(super) refreshing_recent: bool,
}

impl CaptureSetup {
    pub(super) fn receive_recent_meetings(&mut self, result: Result<Vec<Recording>, String>) {
        self.refreshing_recent = false;
        self.recent_meetings = Some(result);
    }

    pub(super) fn update_recent_meeting(&mut self, id: &str, recording: Option<&Recording>) {
        let Some(Ok(rows)) = &mut self.recent_meetings else {
            return;
        };
        rows.retain(|row| row.id != id);
        if let Some(recording) = recording
            && recording.source_kind == "meeting"
            && !jesinia_presentation::is_dictation(recording)
        {
            crate::meeting_processing::insert_recording_row(rows, recording.clone(), |row| row);
            rows.truncate(5);
        }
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
                    match service.save(&preferences).await {
                        Ok(saved) => Ok(saved),
                        // Show what is saved now, so the next edit starts from it.
                        Err(error) => Err((error.to_string(), service.get().await.ok())),
                    },
                ))
            },
            cx,
        );
    }

    pub(super) fn refresh_recent_meetings(&mut self, cx: &mut Context<Self>) {
        if self.capture_setup.refreshing_recent || self.update_installing {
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
                    .map(jesinia_presentation::recent_meetings);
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
            devices
                .iter()
                .any(|device| device["uid"].as_str() == Some(uid))
        })?;
        devices
            .iter()
            .find(|device| device["uid"].as_str() == Some(uid))
    }

    pub(super) fn capture_view(&self, cx: &mut Context<Self>) -> Div {
        let sources = self.audio_preferences.meeting_audio_sources;
        let needs_microphone = !self.meeting_input_available();
        let checking = sources.includes_microphone() && self.capture_setup.refreshing_inputs;
        let active = self.capture_stop.is_some();
        let health = self.meeting_health();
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
            if !active
                && sources.includes_microphone()
                && let Some(input) = self.next_meeting_microphone()
                && let Some(name) = input["name"].as_str()
            {
                let role = if input["uid"].as_str()
                    == self
                        .audio_preferences
                        .meeting_backup_microphone_uid
                        .as_deref()
                {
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
            .gap_6()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(page_header(
                        "Record a meeting",
                        div().when(!active || !self.short_window, |actions| {
                            actions.child(self.recording_action(cx))
                        }),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(if needs_microphone && !checking {
                                status_tag(status, WARNING)
                            } else {
                                supporting(status)
                            })
                            .child(
                                quiet("recording-settings-link", "Recording settings").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.navigate(Area::Settings(SettingsTab::Recording), cx);
                                    }),
                                ),
                            ),
                    ),
            )
            .when_some(
                self.saved_recognition_blocker().filter(|_| !active),
                |view, blocker| {
                    view.child(
                        div()
                            .debug_selector(|| "record-recognition-blocked".into())
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(status_tag(blocker.reason(), WARNING))
                            .child(supporting(blocker.remedy())),
                    )
                },
            )
            .when(active, |view| view.child(self.current_recording(&health)))
            .when_some(
                self.capture_setup.recording_error.as_ref(),
                |view, error| view.child(inline_error("No recording saved", error.clone())),
            )
            .when_some(
                self.capture_setup.saved_warning.as_ref(),
                |view, (id, warning)| {
                    let id = id.clone();
                    view.child(
                        settings_panel()
                            .child(label("Recording saved with warnings"))
                            .child(supporting(warning.clone()))
                            .child(self.saved_capture_action(id, cx)),
                    )
                },
            )
            .child(self.recent_meetings(cx))
    }

    fn recent_meetings(&self, cx: &mut Context<Self>) -> Div {
        let mut rows = vec![];
        let meetings = match self.capture_setup.recent_meetings.as_ref() {
            Some(Ok(meetings)) if !meetings.is_empty() => Some(meetings),
            Some(Ok(_)) => {
                rows.push(
                    div()
                        .py_3()
                        .child(supporting("Saved meetings will appear here.")),
                );
                None
            }
            Some(Err(error)) => {
                rows.push(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .py_2()
                        .child(inline_error(
                            "Couldn’t load meetings",
                            format!("Saved recordings are unchanged. {error}"),
                        ))
                        .child(gated(
                            "retry-recent-meetings",
                            button("retry-recent-meetings", "Retry").on_click(
                                cx.listener(|this, _, _, cx| this.refresh_recent_meetings(cx)),
                            ),
                            self.capture_setup
                                .refreshing_recent
                                .then_some(Blocker::LoadingRecentMeetings),
                        )),
                );
                None
            }
            None => {
                rows.push(div().py_3().child(supporting("Loading recent meetings…")));
                None
            }
        };

        if let Some(meetings) = meetings {
            for (index, recording) in meetings.iter().enumerate() {
                let id = recording.id.clone();
                let title = display::title(recording);
                let date = library::date_label(&recording.created_at);
                rows.push(
                    div().py_1().child(
                        quiet(("recent-meeting", index), "")
                            .w_full()
                            .px_2()
                            .py_2()
                            .justify_start()
                            .gap_3()
                            .text_color(rgb(TEXT))
                            .accessibility_label(format!("Open {title}, {date}"))
                            .child(label(title.clone()).min_w_0().flex_1().truncate())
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
            .child(section_header(
                "Recent meetings",
                div().when(meetings.is_some(), |header| {
                    header.child(quiet("view-all-meetings", "View all in Library").on_click(
                        cx.listener(|this, _, window, cx| this.show_meeting_library(window, cx)),
                    ))
                }),
            ))
            .child(hairlines(div(), rows))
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
                        let radio = recording_radio(("recording-source", index), label, selected)
                            .set_position(index + 1, source_choices.len())
                            .child(radio_mark(selected))
                            .child(label)
                            .on_change(radio_listener(cx, move |this, _, cx| {
                                let mut preferences = this.audio_preferences.clone();
                                preferences.meeting_audio_sources = value;
                                this.save_recording_preferences(preferences, cx);
                            }));
                        gated(
                            ("recording-source-gate", index),
                            radio,
                            self.recording_settings_blocker(),
                        )
                    }),
            );

        // Three source names need more room than a picker.
        let stack = self.group_width < px(640.);
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(settings_group(
                "Audio sources",
                "Dictation uses the same microphone.",
                group([
                    setting_row("Sources", None, source_group, stack),
                    self.recording_microphone(
                        self.recording_devices(),
                        self.saved_microphone(),
                        active,
                        cx,
                    ),
                ]),
            ))
            .child(self.after_recording_section(cx))
            .child(self.recognition_settings(cx))
            .child(self.meeting_model_section(cx))
            .when(self.capture_setup.saving, |view| {
                view.child(status_tag("Saving recording settings…", ACCENT))
            })
            .when_some(
                self.capture_setup.preference_error.as_ref(),
                |view, error| {
                    view.child(inline_error(
                        "Couldn’t save recording settings",
                        format!("Your previous settings are still saved. {error}"),
                    ))
                },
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
        let controls = self.microphone_controls(cx);
        let feedback = (!active && !refreshing)
            .then(|| {
                if let Some(error) = self.capture_setup.input_error.as_ref() {
                    Some(format!("Couldn’t check microphones. {error}"))
                } else if devices.is_empty() {
                    Some("Connect a microphone and refresh the list.".into())
                } else if saved_uid.is_some()
                    && selected_mic.is_none()
                    && self.next_meeting_microphone().is_none()
                {
                    Some(
                        "The preferred microphone is unavailable. Connect it or choose a backup."
                            .into(),
                    )
                } else {
                    None
                }
            })
            .flatten();

        div()
            .flex()
            .flex_col()
            .child(setting_row(
                "Preferred microphone",
                None,
                controls,
                stacked(self.group_width),
            ))
            .child(self.backup_microphone_picker(cx))
            .when_some(feedback, |view, message| {
                view.child(status_tag("Microphone needs attention", WARNING))
                    .child(supporting(message).pb_2())
            })
            .when(self.show_status_details, |view| {
                view.child(
                    caption(format!(
                        "Selected input UID: {}",
                        saved_uid.unwrap_or("None")
                    ))
                    .pb_2(),
                )
            })
    }

    /// The preferred microphone picker and its refresh button.
    pub(super) fn microphone_controls(&self, cx: &mut Context<Self>) -> Div {
        let microphone_label = self
            .saved_microphone()
            .and_then(|device| device["name"].as_str())
            .unwrap_or("Choose microphone");
        let picker = picker(
            "microphone-picker",
            "Preferred microphone",
            microphone_label.to_owned(),
        );
        let picker = popup_menu(
            "microphone-picker",
            picker,
            self.microphone_blocker(),
            cx,
            |this, _| {
                let devices: Vec<_> = this
                    .recording_devices()
                    .iter()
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
                let selected = devices.iter().position(|(uid, _)| {
                    this.audio_preferences.microphone_uid.as_ref() == Some(uid)
                });
                (devices, selected)
            },
            |this, uid, _, cx| {
                let mut preferences = this.audio_preferences.clone();
                if preferences.meeting_backup_microphone_uid.as_ref() == Some(&uid) {
                    preferences.meeting_backup_microphone_uid = None;
                }
                preferences.microphone_uid = Some(uid);
                this.save_recording_preferences(preferences, cx);
            },
        );
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(picker)
            .child(gated(
                "refresh-audio-devices",
                quiet("refresh-audio-devices", "Refresh")
                    .accessibility_label("Refresh microphones")
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_recording_inputs(cx))),
                self.microphone_refresh_blocker(),
            ))
    }

    fn backup_microphone_picker(&self, cx: &mut Context<Self>) -> Div {
        let backup = self
            .audio_preferences
            .meeting_backup_microphone_uid
            .as_deref();
        let label = backup.map_or("No backup", |uid| {
            self.recording_devices()
                .iter()
                .find(|device| device["uid"].as_str() == Some(uid))
                .and_then(|device| device["name"].as_str())
                .unwrap_or("Backup unavailable")
        });
        let menu = popup_menu(
            "backup-microphone-picker",
            picker(
                "backup-microphone-picker",
                "Backup microphone",
                label.to_owned(),
            ),
            self.backup_microphone_blocker(),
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
        setting_row(
            "Backup microphone",
            Some("Meetings and dictation use this mic if your preferred mic is unavailable or won’t start.".into()),
            menu,
            stacked(self.group_width),
        )
    }

    fn after_recording_section(&self, cx: &mut Context<Self>) -> Div {
        let selected = AfterRecording::selected(&self.audio_preferences);
        let options = [
            AfterRecording::Save,
            AfterRecording::Transcribe,
            AfterRecording::TranscribeWithSpeakers,
        ];
        settings_group(
            "After recording",
            "Audio is saved first. Transcription runs on this Mac.",
            group([div().py_2().child(
                RadioGroup::new("after-recording")
                    .aria_label("After recording")
                    .axis(Axis::Horizontal)
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(options.into_iter().enumerate().map(|(index, value)| {
                        let label = value.label();
                        let checked = value == selected;
                        let radio =
                            recording_radio(("after-recording-option", index), label, checked)
                                .set_position(index + 1, options.len())
                                .child(radio_mark(checked))
                                .child(label)
                                .on_change(radio_listener(cx, move |this, _, cx| {
                                    let mut preferences = this.audio_preferences.clone();
                                    preferences.set_after_stop(
                                        value != AfterRecording::Save,
                                        value == AfterRecording::TranscribeWithSpeakers,
                                    );
                                    this.save_recording_preferences(preferences, cx);
                                }));
                        gated(
                            ("after-recording-gate", index),
                            radio,
                            self.recording_settings_blocker(),
                        )
                    })),
            )]),
        )
    }

    pub(super) fn meeting_input_available(&self) -> bool {
        !self
            .audio_preferences
            .meeting_audio_sources
            .includes_microphone()
            || if self.devices["devices"].is_array() {
                self.next_meeting_microphone().is_some()
            } else {
                self.audio_preferences.microphone_uid.is_some()
                    || self
                        .audio_preferences
                        .meeting_backup_microphone_uid
                        .is_some()
            }
    }

    pub(super) fn can_start_meeting(&self) -> bool {
        self.meeting_start_blocker().is_none()
    }

    pub(super) fn saved_capture_action(&self, id: String, cx: &mut Context<Self>) -> Button {
        quiet("review-capture-coverage", "Review saved audio").on_click(cx.listener(
            move |this, _, window, cx| {
                this.open(id.clone(), window, cx);
                this.recording_tab = crate::library::RecordingTab::Audio;
            },
        ))
    }

    pub(super) fn meeting_health(&self) -> Value {
        if self.capture_stop.is_some() && self.meeting_progress.is_some() {
            self.capture.status()
        } else {
            Value::Null
        }
    }

    pub(super) fn can_stop_meeting(&self) -> bool {
        self.meeting_stop_blocker().is_none()
    }

    pub(super) fn stop_capture(&mut self, cx: &mut Context<Self>) {
        if self.can_stop_meeting()
            && let Some(stop) = &self.capture_stop
            && !stop.swap(true, Ordering::SeqCst)
        {
            self.status = "Saving recording".into();
            cx.notify();
        }
    }

    fn recording_action(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        if self.capture_stop.is_some() {
            return gated(
                "stop-recording",
                danger("stop-recording", "Stop & save").on_click(
                    cx.listener(|this, _, _, cx| Control::StopMeeting.dispatch(this, cx)),
                ),
                self.meeting_stop_blocker(),
            );
        }

        gated(
            "start-recording",
            primary("start-recording", "Start recording")
                .on_click(cx.listener(|this, _, _, cx| Control::StartMeeting.dispatch(this, cx))),
            self.meeting_start_blocker(),
        )
    }

    fn current_recording(&self, health: &Value) -> Div {
        use crate::activity::MeetingStatus;

        let warnings = capture_health::live_warnings(health);
        let (status, color) = match self.meeting_status() {
            MeetingStatus::Saving => ("Saving or finishing…", ACCENT),
            MeetingStatus::Recording => {
                let status = capture_health::receiving_label(health);
                let color = if status.is_some() && warnings.is_empty() {
                    DANGER
                } else {
                    WARNING
                };
                (
                    status.unwrap_or(if warnings.is_empty() {
                        "Waiting for audio"
                    } else {
                        "No audio arriving"
                    }),
                    color,
                )
            }
            _ => ("Starting…", ACCENT),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header(
                "Current recording",
                status_tag(status, color),
            ))
            .children(
                warnings
                    .into_iter()
                    .map(|warning| supporting(warning).text_color(rgb(WARNING))),
            )
            .when(self.meeting_status() == MeetingStatus::Saving, |view| {
                view.child(
                    div()
                        .debug_selector(|| "saving-notice".into())
                        .child(supporting(
                            "Saving the recorded audio. The recording opens in Library when it is saved.",
                        )),
                )
            })
            // Nothing to report means no empty surface.
            .when_some(self.recording_health(health), |view, rows| {
                view.child(
                    div()
                        .debug_selector(|| "recording-health".into())
                        .child(settings_panel().child(rows)),
                )
            })
    }

    fn recording_health(&self, health: &Value) -> Option<Div> {
        let complete = capture_health::native_finishing(health);
        let uid = health["effective_microphone_uid"]
            .as_str()
            .filter(|_| self.show_status_details)
            .map(|uid| caption(format!("Actual input UID: {uid}")));
        let rows: Vec<_> = [("microphone", "Microphone"), ("system", "System audio")]
            .into_iter()
            .filter_map(|(source, label)| {
                let h = &health[source];
                let requested = if source == "microphone" {
                    !health["requested_microphone_uid"].is_null()
                } else {
                    health["requested_system_audio"] == true
                };
                let stopped = capture_health::terminal_code(health, source).is_some();
                if !requested || (complete && !self.show_status_details) {
                    return None;
                }
                let (status, color) = if complete {
                    ("Finished", MUTED)
                } else if stopped {
                    ("Source stopped", WARNING)
                } else if h["is_receiving"] == true {
                    ("Recording audio", SUCCESS)
                } else if h["first_buffer_ready"] == true {
                    ("Audio interrupted", WARNING)
                } else {
                    ("Waiting for audio", MUTED)
                };
                let name = if source == "microphone" {
                    health["effective_microphone_name"].as_str().or_else(|| {
                        let uid = health["requested_microphone_uid"].as_str()?;
                        self.recording_devices()
                            .iter()
                            .find(|device| device["uid"].as_str() == Some(uid))?["name"]
                            .as_str()
                    })
                } else {
                    None
                };
                let label =
                    name.map_or_else(|| label.to_owned(), |name| format!("{label} ({name})"));
                let seconds = h["written_frames"]
                    .as_f64()
                    .zip(h["sample_rate"].as_f64())
                    .filter(|(frames, rate)| *frames > 0. && *rate > 0.)
                    .map(|(frames, rate)| frames / rate);
                let summary = seconds.map_or_else(
                    || format!("{label} · {status}"),
                    |seconds| format!("{label} · {status} · {seconds:.0}s captured"),
                );
                Some(div().child(caption(summary).text_color(rgb(color))).when(
                    self.show_status_details,
                    |view| {
                        view.child(caption(format!(
                            "{} frames · {} Hz · peak {:.3}",
                            h["written_frames"],
                            h["sample_rate"],
                            h["peak_amplitude"].as_f64().unwrap_or(0.),
                        )))
                    },
                ))
            })
            .collect();
        (uid.is_some() || !rows.is_empty())
            .then(|| div().flex().flex_col().gap_1().children(uid).children(rows))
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
