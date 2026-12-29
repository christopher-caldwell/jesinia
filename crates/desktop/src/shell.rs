use super::*;

#[derive(Clone)]
pub enum ConfirmAction {
    StageCleanup { id: String, digest: String },
    DeleteProfile(String),
    RemoveModel(String),
    RemoveExample { id: String, profile: String },
    TeachVoice(TeachSpeakerTurnInput),
}

#[cfg(target_os = "macos")]
const SIDEBAR_KEY: &str = "ParakeetSidebarCollapsed";

pub(super) fn saved_sidebar_state() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_foundation::NSUserDefaults::standardUserDefaults()
            .boolForKey(&objc2_foundation::NSString::from_str(SIDEBAR_KEY))
    }
    #[cfg(not(target_os = "macos"))]
    false
}

impl Workbench {
    pub(super) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        #[cfg(target_os = "macos")]
        objc2_foundation::NSUserDefaults::standardUserDefaults().setBool_forKey(
            self.sidebar_collapsed,
            &objc2_foundation::NSString::from_str(SIDEBAR_KEY),
        );
        cx.notify();
    }

    pub(super) fn load_meeting_plans(&mut self, cx: &mut Context<Self>) {
        let service = self.meeting.clone();
        self.task(
            "Checking unfinished meeting transcripts",
            async move { Ok(Update::MeetingPlans(service.pending_recordings().await?)) },
            cx,
        );
    }
    pub(super) fn busy(&self) -> bool {
        self.pending > usize::from(self.dictation_stop.is_some())
    }
    pub(super) fn navigate(&mut self, area: Area, cx: &mut Context<Self>) {
        if matches!(self.confirm_action, Some(ConfirmAction::TeachVoice(_))) {
            self.confirm_action = None;
        }
        self.area = area;
        if area == Area::Library {
            self.library_list_only = true;
        }
        if area != Area::Settings(SettingsTab::Dictation) {
            self.recording_shortcut = None;
            self.held_modifier = None;
        }
        match area {
            Area::Settings(SettingsTab::Storage) => self.preview_storage(None, cx),
            Area::Jobs => {
                let service = self.recovery.clone();
                self.task(
                    "Inspecting pending jobs",
                    async move { Ok(Update::Jobs(service.pending().await?)) },
                    cx,
                );
            }
            Area::Capture => {
                self.refresh_recent_meetings(cx);
                if self
                    .audio_preferences
                    .meeting_audio_sources
                    .includes_microphone()
                {
                    self.refresh_recording_inputs(cx);
                }
            }
            Area::Settings(SettingsTab::Recording) => {
                self.refresh_recording_inputs(cx);
                self.refresh_models(cx);
            }
            Area::Speakers => {
                self.refresh_profiles(cx);
                if let Some(d) = &self.detail {
                    let id = d.recording.id.clone();
                    let service = self.speakers.clone();
                    self.task(
                        "Preparing clean enrollment candidates",
                        async move {
                            Ok(Update::Candidates(
                                id.clone(),
                                service.candidates(&id).await?,
                            ))
                        },
                        cx,
                    );
                }
            }
            Area::Dictation => {
                let service = self.dictation_history.clone();
                self.task(
                    "Reading retained dictations",
                    async move { Ok(Update::Dictations(service.list().await?)) },
                    cx,
                );
            }
            Area::Settings(SettingsTab::Models) => self.refresh_models(cx),
            Area::Settings(SettingsTab::Privacy | SettingsTab::Dictation) => {
                if area == Area::Settings(SettingsTab::Privacy) {
                    self.refresh_assistance_settings(cx);
                } else {
                    self.refresh_models(cx);
                }
                let service = self.settings.clone();
                self.task(
                    "Reading settings",
                    async move {
                        Ok(Update::Settings(
                            service.shortcuts().await?,
                            service.prompts().await?,
                        ))
                    },
                    cx,
                );
            }
            _ => {}
        }
        cx.notify();
    }
    pub(super) fn sidebar(&self, width: Pixels, cx: &mut Context<Self>) -> Div {
        let collapsed = self.sidebar_collapsed;
        let compact = compact_nav(width) && !collapsed;
        let full = !collapsed && !compact;
        let label = if collapsed {
            "Expand sidebar"
        } else {
            "Collapse sidebar"
        };
        let toggle = div()
            .id("sidebar-hint")
            .tooltip(sidebar_hint(format!("{label} (⌘B)")))
            .child(
                sidebar_icon_button("toggle-sidebar", label, "sidebar")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            );
        let mut nav = div()
            .w(sidebar_width(width, collapsed))
            .flex_shrink_0()
            .h_full()
            .bg(rgb(SIDEBAR))
            .border_r_1()
            .border_color(rgb(BORDER))
            .px(px(if full { 10. } else { 5. }))
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .mb_1()
                    .when(full, |header| {
                        header.child(section_heading("Parakeet Local").flex_1().pl_2())
                    })
                    .child(toggle),
            );
        for (i, (area, label, glyph, shortcut)) in [
            (Area::Library, "Library", "library", "⌘1"),
            (Area::Capture, "Record a meeting", "mic", "⌘2"),
            (Area::Dictation, "Dictation", "keyboard", "⌘3"),
            (Area::Speakers, "Speakers", "people", "⌘4"),
            (Area::Jobs, "Processing", "jobs", ""),
            (
                Area::Settings(SettingsTab::Recording),
                "Settings",
                "settings",
                "⌘,",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let is_settings = matches!(area, Area::Settings(_));
            let active =
                self.area == area || (is_settings && matches!(self.area, Area::Settings(_)));
            let item = choice(("nav", i), "", active)
                .accessibility_label(label)
                .w_full()
                .when(is_settings, |view| view.mt_2())
                .when(collapsed, |v| {
                    v.h(px(32.)).px_0().py_0().justify_center().items_center()
                })
                .when(compact, |view| {
                    view.h(px(50.))
                        .px_0()
                        .flex_col()
                        .justify_center()
                        .items_center()
                        .gap_1()
                        .text_size(px(10.))
                })
                .when(full, |view| {
                    view.h(px(32.))
                        .px_2()
                        .justify_start()
                        .gap_2()
                        .text_size(px(12.))
                })
                .child(icon(glyph).text_color(rgb(if active { ACCENT } else { MUTED })))
                .when(compact, |view| {
                    view.child(if area == Area::Capture {
                        "Record"
                    } else {
                        label
                    })
                })
                .when(full, |view| {
                    view.child(div().flex_1().child(label))
                        .child(caption(shortcut).text_size(px(10.)))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !is_settings || !matches!(this.area, Area::Settings(_)) {
                        this.navigate(area, cx);
                    }
                }));
            nav = if collapsed {
                let hint = format!("{label} {shortcut}").trim_end().to_string();
                nav.child(
                    div()
                        .id(("nav-tooltip", i))
                        .tooltip(sidebar_hint(hint))
                        .child(item),
                )
            } else {
                nav.child(item)
            };
        }
        if !full {
            return nav;
        }
        nav.child(
            div()
                .mt_auto()
                .pt_5()
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .child(div().size(px(6.)).rounded_full().bg(rgb(SUCCESS)))
                .child(caption("Local audio processing")),
        )
    }
    pub(super) fn status_bar(&self, cx: &mut Context<Self>) -> Div {
        let jobs = self
            .pending
            .saturating_sub(usize::from(self.dictation_stop.is_some()));
        let working = jobs > 0;
        let color = if self.last_error.is_some() {
            DANGER
        } else if working {
            ACCENT
        } else {
            SUCCESS
        };
        let message = if self.last_error.is_some() {
            "Needs attention".to_owned()
        } else if !working
            && self.dictation_stop.is_some()
            && matches!(
                self.status.as_str(),
                "Ready" | "Listening for configured hold shortcuts"
            )
        {
            "Dictation is on".to_owned()
        } else if self.status.starts_with("Failed:")
            || self.status.starts_with("Background task failed:")
        {
            "Ready".to_owned()
        } else if working && self.status == "Ready" {
            "Working in the background".to_string()
        } else {
            self.status.clone()
        };
        let mut status = div()
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(SIDEBAR))
            .px_4()
            .py_1()
            .flex()
            .flex_col()
            .gap_1()
            .when(self.playback_abort.is_some(), |status| {
                status.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(icon("wave").text_color(rgb(ACCENT)))
                        .child(caption(self.playback_label.clone()).flex_1())
                        .child(
                            button("stop-playback", "Stop playback")
                                .on_click(cx.listener(|this, _, _, cx| this.stop_playback(cx))),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(6.)).rounded_full().bg(rgb(color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .truncate()
                            .child(message),
                    )
                    .when(working, |row| {
                        row.child(pill(format!("{} active", jobs), ACCENT))
                    })
                    .child(
                        quiet(
                            "activity-details",
                            if self.show_status_details {
                                "Hide details"
                            } else {
                                "Details"
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_status_details = !this.show_status_details;
                            cx.notify();
                        })),
                    ),
            );
        if self.show_status_details {
            status = status.child(
                div()
                    .id("activity-detail-body")
                    .max_h(px(140.))
                    .overflow_y_scroll()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(caption(format!(
                        "{} background tasks · render peak {:.2} ms · heartbeat max {:.0} ms",
                        self.pending, self.render_peak_ms, self.heartbeat_max_ms
                    )))
                    .child(
                        self.last_error
                            .clone()
                            .unwrap_or_else(|| self.status.clone()),
                    ),
            );
        }
        status
    }
    pub(super) fn error_banner(&self, cx: &mut Context<Self>) -> Div {
        let error = self.last_error.as_deref().unwrap_or_default();
        let summary = display::problem(error);
        div()
            .flex_shrink_0()
            .bg(rgb(0x34262c))
            .border_b_1()
            .border_color(rgb(0x67434a))
            .px_5()
            .py_3()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_color(rgb(DANGER))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("The action couldn’t be completed"),
                    )
                    .child(caption(summary)),
            )
            .child(
                quiet("error-details", "Details").on_click(cx.listener(|this, _, _, cx| {
                    this.show_status_details = true;
                    cx.notify();
                })),
            )
            .child(
                quiet("dismiss-error", "Dismiss").on_click(cx.listener(|this, _, _, cx| {
                    this.last_error = None;
                    this.show_status_details = false;
                    cx.notify();
                })),
            )
    }
    pub(super) fn confirmation(&self, cx: &mut Context<Self>) -> Div {
        let label = match &self.confirm_action {
            Some(ConfirmAction::StageCleanup {..}) => "Move the reviewed files to recovery? You can restore them here. This doesn’t free disk space yet.".into(),
            Some(ConfirmAction::DeleteProfile(id)) => format!(
                "Delete {} and their verified voice examples? This cannot be undone.",
                self.profiles
                    .iter()
                    .find(|p| &p.id == id)
                    .map(|p| p.name.as_str())
                    .unwrap_or("this person")
            ),
            Some(ConfirmAction::RemoveExample { .. }) => "Remove this verified voice example? Future recognition will no longer use it. This cannot be undone.".into(),
            Some(ConfirmAction::RemoveModel(id)) => {
                format!("Remove the downloaded files for {}? You can download them again later.",model_name(id))
            }
            Some(ConfirmAction::TeachVoice(input)) => {
                let name = self.profiles.iter()
                    .find(|person| person.id == input.profile_id)
                    .map(|person| person.name.as_str())
                    .unwrap_or("the assigned speaker");
                format!(
                    "Listen to this {:.1}-second clip. Save it only if you hear {name} speaking alone.",
                    input.clip.duration_ms as f64 / 1000.
                )
            }
            None => String::new(),
        };
        div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .px_5()
            .py_3()
            .flex()
            .items_center()
            .gap_3()
            .child(div().flex_1().min_w_0().whitespace_normal().child(label))
            .children(match &self.confirm_action {
                Some(ConfirmAction::TeachVoice(input)) => {
                    let clip = input.clip.clone();
                    Some(button("play-teaching-clip", "Play clip")
                        .flex_shrink_0()
                        .disabled(self.busy())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let playback = this.playback.clone();
                            let clip = clip.clone();
                            this.playback_task(
                                "Playing the voice example",
                                async move {
                                    playback.play(clip).await?;
                                    Ok(Update::Message("Playback finished".into()))
                                },
                                cx,
                            );
                        })))
                }
                _ => None,
            })
            .child(
                quiet("cancel-delete", "Cancel")
                    .flex_shrink_0()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_action = None;
                        cx.notify();
                    })),
            )
            .child(
                match self.confirm_action {
                    Some(ConfirmAction::TeachVoice(_)) => {
                        primary("confirm-delete", "Save verified voice example")
                    }
                    Some(ConfirmAction::StageCleanup { .. }) => {
                        danger("confirm-delete", "Move reviewed files")
                    }
                    _ => danger("confirm-delete", "Confirm removal"),
                }
                .flex_shrink_0()
                .disabled(
                    if matches!(
                        self.confirm_action,
                        Some(ConfirmAction::StageCleanup { .. })
                    ) {
                        self.storage_busy
                    } else {
                        self.busy()
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    match this.confirm_action.take() {
                        Some(ConfirmAction::StageCleanup { id, digest }) => {
                            this.run_cleanup(id, Some(digest), cx)
                        }
                        Some(ConfirmAction::DeleteProfile(id)) => {
                            let service = this.speakers.clone();
                            this.task(
                                "Deleting local voice profile",
                                async move {
                                    service.delete(&id).await?;
                                    Ok(Update::Profiles(service.profiles().await?))
                                },
                                cx,
                            );
                        }
                        Some(ConfirmAction::RemoveExample { id, profile }) => {
                            let service = this.speakers.clone();
                            this.task(
                                "Removing voice example",
                                async move {
                                    service.remove_example(&id).await?;
                                    Ok(Update::Examples(
                                        profile.clone(),
                                        service.examples(Some(&profile)).await?,
                                    ))
                                },
                                cx,
                            );
                        }
                        Some(ConfirmAction::RemoveModel(id)) => {
                            let service = this.models.clone();
                            this.task(
                                "Removing downloaded model files",
                                async move {
                                    service.remove(&id).await?;
                                    Ok(Update::Models(service.list().await?))
                                },
                                cx,
                            );
                        }
                    Some(ConfirmAction::TeachVoice(mut input))
                        if this.area == Area::Library
                            && this.requested_recording.as_deref()
                            == Some(input.clip.recording_id.as_str())
                    => {
                        input.confirmed = true;
                        let service = this.speakers.clone();
                        this.task(
                            "Saving the verified voice example",
                            async move {
                                service.teach_turn(input).await?;
                                Ok(Update::Message("Verified voice example saved".into()))
                            },
                            cx,
                        );
                    }
                    Some(ConfirmAction::TeachVoice(_)) | None => {}
                    }
                    cx.notify();
                })),
            )
    }
    pub(super) fn receive_detail(&mut self, d: reader::Document) {
        if self.requested_recording.as_deref() != Some(d.recording.id.as_str()) {
            return;
        }
        self.selected_track = self
            .selected_track
            .clone()
            .filter(|id| d.tracks.iter().any(|t| t.id == *id))
            .or_else(|| {
                d.tracks
                    .iter()
                    .find(|t| t.available && t.kind != TrackKind::Playback)
                    .map(|t| t.id.clone())
            });
        if let Some(row) = self.records.iter_mut().find(|r| r.id == d.recording.id) {
            *row = d.recording.clone();
        }
        self.reader_matches = d.matching(&self.transcript_query);
        self.paragraph_matches = d.matching_paragraphs(&self.transcript_query);
        self.reset_paragraph_rows();
        self.segment_page = self
            .segment_page
            .min(self.reader_matches.len().saturating_sub(1) / 40);
        self.detail = Some(d);
        self.reset_reader_rows(false);
    }
    pub(super) fn subscribe_search(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.dictation_search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.history_limit = 10;
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&self.search, |this, _, event, cx| match event {
            InputEvent::PressEnter { .. } => this.reload(cx),
            InputEvent::Change => {
                this.search_generation += 1;
                let generation = this.search_generation;
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(220))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if generation == this.search_generation {
                            this.reload(cx);
                        }
                    });
                })
                .detach();
            }
            _ => {}
        })
        .detach();
        cx.subscribe(&self.transcript_find, |this, _, event, cx| {
            if matches!(event, InputEvent::Change | InputEvent::PressEnter { .. }) {
                this.transcript_query = this.transcript_find.read(cx).value().to_string();
                this.refresh_reader_matches();
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&self.edit_text, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) && this.editing_segment.is_some() {
                this.reset_reader_rows(false);
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&self.title, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && this.editing_title {
                this.save_title(cx);
            }
        })
        .detach();
    }
}
