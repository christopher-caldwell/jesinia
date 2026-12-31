use super::*;

#[derive(Clone)]
pub(super) enum ConfirmAction {
    Transcript(transcript_review::RequestedDecision),
    StageCleanup { id: String, digest: String },
    DeleteProfile(String),
    RemoveModel(String),
    RemoveExample { id: String, profile: String },
    TeachVoice(Box<TeachSpeakerTurnInput>),
}

#[cfg(target_os = "macos")]
const SIDEBAR_KEY: &str = "JesiniaSidebarCollapsed";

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

    pub(super) fn busy(&self) -> bool {
        self.pending > usize::from(self.dictation_stop.is_some())
    }
    pub(super) fn navigate(&mut self, area: Area, cx: &mut Context<Self>) {
        if area != Area::Library {
            self.stop_bulk_deletion(cx);
        }
        self.recording_audio.close();
        self.selection = Default::default();
        // Voice examples or files may have changed while elsewhere.
        self.rematch_candidates_stale();
        self.advance_navigation();
        self.cancel_example_jump();
        self.revealed_segment = None;
        self.source_label.dismiss_confirmation();
        self.source_label_history.dismiss_review();
        self.leave_voice_audition(cx);
        self.dismiss_transcript_overlay();
        if matches!(self.confirm_action, Some(ConfirmAction::TeachVoice(_))) {
            self.confirm_action = None;
        }
        if self.area == Area::Jobs && area != Area::Jobs {
            self.leave_capture_recovery();
        }
        self.area = area;
        if area == Area::Library {
            self.library_list_only = true;
            self.suggestion_summary_outdated();
        }
        if area != Area::Settings(SettingsTab::Dictation) {
            self.recording_shortcut = None;
            self.held_modifier = None;
        }
        match area {
            Area::Settings(SettingsTab::Storage) => self.enter_storage(cx),
            Area::Jobs => {
                self.refresh_capture_recovery(cx);
                let service = self.recovery.clone();
                self.task(
                    "Inspecting pending jobs",
                    async move { Ok(Update::Jobs(service.pending().await?)) },
                    cx,
                );
            }
            Area::Capture => {
                self.refresh_recent_meetings(cx);
                self.recognition_outdated(cx);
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
                self.recognition_outdated(cx);
            }
            Area::Speakers => {
                self.refresh_profiles(cx);
                self.refresh_models(cx);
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
                self.refresh_dictation_requirements(cx);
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
                    self.refresh_dictation_requirements(cx);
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
            .tooltip(text_tooltip(format!("{label} (⌘B)")))
            .child(
                sidebar_icon_button("toggle-sidebar", label, "sidebar")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            );
        let mut nav = div()
            .debug_selector(|| "desktop-navigation".into())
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
                        header.child(section_heading("Jesinia").flex_1().pl_2())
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
                        .tooltip(text_tooltip(hint))
                        .child(item),
                )
            } else {
                nav.child(item)
            };
        }
        nav
    }
    pub(super) fn status_bar(&self, cx: &mut Context<Self>) -> Div {
        let activity = self.activity();
        let processing = self.processing_summary();
        let jobs = self.activity_count();
        let working = jobs > 0;
        let color =
            if (activity.capture_attention || activity.recovery_attention) && !activity.failed {
                WARNING
            } else if activity.needs_attention() {
                DANGER
            } else if working {
                ACCENT
            } else {
                SUCCESS
            };
        let message = if activity.meeting.active() && activity.capture_attention {
            "Recording needs attention".to_owned()
        } else if activity.meeting.active() {
            activity.meeting.label().to_owned()
        } else if activity.meeting == crate::activity::MeetingStatus::Failed {
            "No recording saved".to_owned()
        } else if activity.capture_attention {
            "Recording saved with warnings".to_owned()
        } else if activity.recovery_attention && !activity.failed {
            "Review interrupted captures".to_owned()
        } else if activity.needs_attention() {
            "Needs attention".to_owned()
        } else if matches!(
            activity.dictation,
            crate::activity::DictationStatus::Recording | crate::activity::DictationStatus::Saving
        ) {
            activity.dictation_label().to_owned()
        } else if let Some(processing) = &processing {
            processing.clone()
        } else if !working && activity.has_listener {
            activity.dictation_label().to_owned()
        } else if working && self.status == "Ready" {
            "Working in the background".to_owned()
        } else {
            self.status.clone()
        };
        // Details never add an idle claim or an unrelated task label to live work.
        let detail_status = if processing.is_some() || activity.meeting.active() {
            message.clone()
        } else {
            self.status.clone()
        };
        let status_line = (self.last_error.is_none()
            && !detail_status.trim().is_empty()
            && detail_status.trim() != message.trim())
        .then_some(detail_status);
        let error = self.last_error.as_deref();
        let recovery = self.error_recovery();
        let diagnostic = error.and_then(display::detail);
        let processing_rows: Vec<_> = self
            .processing_recordings()
            .into_iter()
            .filter_map(|id| {
                let stage = self.recording_work(id)?.stage;
                Some((self.recording_title(id), stage))
            })
            .collect();
        let warnings = jesinia_presentation::capture_health::live_warnings(&self.meeting_health());
        let has_details = self.metrics_path.is_some()
            || !processing_rows.is_empty()
            || !warnings.is_empty()
            || self.capture_setup.saved_warning.is_some()
            || recovery.is_some()
            || diagnostic.is_some()
            || status_line.is_some();
        // The error banner already offers Details while this row is collapsed.
        let offer_details = has_details
            && (self.show_status_details
                || activity.capture_attention
                || (recovery.is_none() && diagnostic.is_none()));
        // A short window has one status row, so playback's stop action joins it.
        let short = self.short_window;
        let playing = self.playback_abort.is_some();
        let message = if short && playing {
            format!("{message} · {}", self.playback_label)
        } else {
            message
        };
        let stop = || {
            div().debug_selector(|| "stop-playback".into()).child(
                button("stop-playback", "Stop playback")
                    .on_click(cx.listener(|this, _, _, cx| this.stop_playback(cx))),
            )
        };
        let mut status = div()
            .flex_shrink_0()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(SIDEBAR))
            .px_4()
            .map(|status| {
                if short {
                    status.py_0()
                } else {
                    status.py_1().gap_1()
                }
            })
            .flex()
            .flex_col()
            .when(playing && !short, |status| {
                status.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .py_1()
                        .child(icon("wave").text_color(rgb(ACCENT)))
                        .child(caption(self.playback_label.clone()).flex_1())
                        .child(stop()),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(6.)).rounded_full().bg(rgb(color)))
                    .child(
                        // The line truncates, so hovering gives the whole status.
                        div()
                            .id("activity-message")
                            .debug_selector(|| "activity-message".into())
                            .flex_1()
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .truncate()
                            .tooltip(text_tooltip(message.clone()))
                            .child(message),
                    )
                    .when(playing && short, |row| row.child(stop()))
                    .when(
                        activity.stop_meeting.is_none() && (short || self.area != Area::Capture),
                        |row| {
                            row.child(
                                div()
                                    .debug_selector(|| "activity-stop-meeting".into())
                                    .child(
                                        button("activity-stop-meeting", "Stop & save").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                Control::StopMeeting.dispatch(this, cx)
                                            }),
                                        ),
                                    ),
                            )
                        },
                    )
                    .when(self.capture_recovery.needs_attention(), |row| {
                        let count = self.capture_recovery.count();
                        let label = if count == 0 {
                            "Capture recovery".into()
                        } else {
                            format!("{count} interrupted")
                        };
                        row.child(
                            quiet("interrupted-capture-attention", label)
                                .accessibility_label("Review interrupted captures")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.navigate(Area::Jobs, cx)),
                                ),
                        )
                    })
                    .when(working, |row| {
                        row.child(
                            div()
                                .debug_selector(move || format!("activity-count-{jobs}"))
                                .child(pill(format!("{jobs} active"), ACCENT)),
                        )
                    })
                    .when(offer_details, |row| {
                        row.child(
                            quiet(
                                "activity-details",
                                if self.show_status_details {
                                    "Hide details"
                                } else if activity.capture_attention {
                                    "Recording details"
                                } else {
                                    "Details"
                                },
                            )
                            .debug_selector(|| "activity-details".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_status_details = !this.show_status_details;
                                cx.notify();
                            })),
                        )
                    }),
            );
        if self.show_status_details && has_details {
            status = status.child(
                div()
                    .id("activity-detail-body")
                    .debug_selector(|| "activity-detail-body".into())
                    .max_h(px(if short { 44. } else { 140. }))
                    .overflow_y_scroll()
                    .map(|body| {
                        if short {
                            body.py_1()
                        } else {
                            body.py_2().gap_2()
                        }
                    })
                    .flex()
                    .flex_col()
                    // Developer measurements appear only when diagnostics were requested.
                    .when(self.metrics_path.is_some(), |body| {
                        body.child(caption(format!(
                            "render peak {:.2} ms · heartbeat max {:.0} ms",
                            self.render_peak_ms, self.heartbeat_max_ms
                        )))
                    })
                    .children(
                        processing_rows
                            .into_iter()
                            .map(|(title, stage)| caption(format!("{title} · {stage}"))),
                    )
                    .children(warnings.into_iter().map(supporting))
                    .when_some(
                        self.capture_setup.saved_warning.as_ref(),
                        |body, (id, warning)| {
                            body.child(supporting(warning.clone()))
                                .when(self.area != Area::Capture, |body| {
                                    body.child(self.saved_capture_action(id.clone(), cx))
                                })
                        },
                    )
                    .when_some(recovery, |body, text| {
                        body.child(supporting(text).debug_selector(|| "error-recovery".into()))
                    })
                    .when_some(diagnostic, |body, text| {
                        body.child(
                            supporting(text)
                                .whitespace_normal()
                                .debug_selector(|| "error-diagnostic".into()),
                        )
                    })
                    .when_some(status_line, |body, text| body.child(text)),
            );
        }
        status
    }
    pub(super) fn error_banner(&self, cx: &mut Context<Self>) -> Div {
        let error = self.last_error.as_deref().unwrap_or_default();
        let summary = display::problem(error);
        let has_details = display::detail(error).is_some() || self.error_recovery().is_some();
        let short = self.short_window;
        div()
            .flex_shrink_0()
            .bg(rgb(0x34262c))
            .border_b_1()
            .border_color(rgb(0x67434a))
            .map(|banner| {
                if short {
                    banner.px_3().py_1().gap_1()
                } else {
                    banner.px_5().py_3().flex_wrap().gap_3()
                }
            })
            .flex()
            .items_center()
            .child(
                div()
                    .id("error-text")
                    .debug_selector(|| "error-text".into())
                    .flex_1()
                    .map(|text| {
                        if short {
                            text.min_w_0().max_h(px(56.)).overflow_y_scroll()
                        } else {
                            text.min_w(px(220.)).gap_1()
                        }
                    })
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_color(rgb(DANGER))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("✕ The action couldn’t be completed"),
                    )
                    .child(supporting(summary).text_color(rgb(TEXT))),
            )
            .when(has_details, |banner| {
                banner.child(
                    quiet("error-details", "Details")
                        .debug_selector(|| "error-details".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_status_details = true;
                            cx.notify();
                        })),
                )
            })
            .child(
                quiet("dismiss-error", "Dismiss")
                    .debug_selector(|| "dismiss-error".into())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.last_error = None;
                        this.show_status_details = false;
                        cx.notify();
                    })),
            )
    }
    pub(super) fn confirmation(&self, cx: &mut Context<Self>) -> Div {
        let label = match &self.confirm_action {
            Some(ConfirmAction::Transcript(request)) => request.confirmation(),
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
                    "Listen to this {} clip. Save it only if you hear {name} speaking alone.",
                    clock::format(input.clip.interval.duration_ms)
                )
            }
            None => String::new(),
        };
        let confirm_label = match &self.confirm_action {
            Some(ConfirmAction::Transcript(request)) => request.action.label(),
            Some(ConfirmAction::StageCleanup { .. }) => "Move reviewed files",
            Some(ConfirmAction::TeachVoice(_)) => "Save verified voice example",
            _ => "Confirm removal",
        };
        let short = self.short_window;
        div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(BORDER))
            .map(|banner| {
                if short {
                    banner.px_3().py_1().gap_1()
                } else {
                    banner.px_5().py_3().flex_wrap().gap_3()
                }
            })
            .flex()
            .items_center()
            .child(
                div()
                    .id("confirmation-text")
                    .flex_1()
                    .map(|text| {
                        if short {
                            text.min_w_0().max_h(px(56.)).overflow_y_scroll()
                        } else {
                            text.min_w(px(220.))
                        }
                    })
                    .whitespace_normal()
                    .child(label),
            )
            .children(match &self.confirm_action {
                Some(ConfirmAction::Transcript(request)) => {
                    request.review_scope().and_then(|scope| {
                        self.retained_review_button(scope, "review-confirmation-edits", cx)
                    })
                }
                _ => None,
            })
            .children(match &self.confirm_action {
                Some(ConfirmAction::TeachVoice(input)) => {
                    let input = input.clone();
                    Some(gated(
                        "play-teaching-clip",
                        button("play-teaching-clip", "Play clip")
                            .flex_shrink_0()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let playback = this.playback.clone();
                                let speakers = this.speakers.clone();
                                let input = input.clone();
                                this.playback_task(
                                    "Playing the voice example",
                                    async move {
                                        speakers.audition_teach_turn(*input, &playback).await?;
                                        Ok(Update::Message("Playback finished".into()))
                                    },
                                    cx,
                                );
                            })),
                        self.busy_blocker(),
                    ))
                }
                _ => None,
            })
            .child(
                transcript_review::transcript_control(
                    "cancel-delete",
                    quiet("cancel-delete", "Cancel")
                        .flex_shrink_0()
                        .when(
                            matches!(self.confirm_action, Some(ConfirmAction::Transcript(_))),
                            |button| button.track_focus(&self.transcript_review.confirmation_focus),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            if !this.cancel_transcript_confirmation(window, cx) {
                                this.confirm_action = None;
                                cx.notify();
                            }
                        })),
                )
                .flex_shrink_0(),
            )
            .child(
                gated(
                    "confirm-delete",
                    if matches!(self.confirm_action, Some(ConfirmAction::TeachVoice(_))) {
                        primary("confirm-delete", confirm_label)
                    } else {
                        danger("confirm-delete", confirm_label)
                    }
                    .flex_shrink_0()
                    .on_click(cx.listener(|this, _, _, cx| {
                        match this.confirm_action.take() {
                            Some(ConfirmAction::Transcript(request)) => {
                                this.transcript_review.confirmation_origin = None;
                                this.confirm_transcript_decision(request, cx)
                            }
                            Some(ConfirmAction::StageCleanup { id, digest }) => {
                                this.run_cleanup(id, Some(digest), cx)
                            }
                            Some(ConfirmAction::DeleteProfile(id)) => {
                                let service = this.speakers.clone();
                                this.task(
                                    "Deleting local voice profile",
                                    async move {
                                        service.delete(&id).await?;
                                        Ok(Update::PeopleChanged(None, service.profiles().await?))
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
                                        Ok(Update::ExamplesChanged(profile))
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
                                if this.requested_recording.as_deref()
                                    == Some(input.clip.interval.recording_id.as_str()) =>
                            {
                                input.confirmed = true;
                                let service = this.speakers.clone();
                                this.task(
                                    "Saving the verified voice example",
                                    async move {
                                        service.teach_turn(*input).await?;
                                        Ok(Update::VoiceTaught)
                                    },
                                    cx,
                                );
                            }
                            Some(ConfirmAction::TeachVoice(_)) | None => {}
                        }
                        cx.notify();
                    })),
                    if matches!(
                        self.confirm_action,
                        Some(ConfirmAction::StageCleanup { .. })
                    ) {
                        self.storage_busy.then_some(Blocker::StorageBusy)
                    } else {
                        self.busy_blocker()
                    },
                )
                .flex_shrink_0(),
            )
    }
    pub(super) fn receive_detail(&mut self, d: reader::Document) {
        if self.requested_recording.as_deref() != Some(d.recording.id.as_str()) {
            return;
        }
        self.meeting_work.reader_revision += 1;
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
        let row = self.reader_list.logical_scroll_top().item_ix;
        let anchor = self.reader_anchor();
        let paragraph_row = self.paragraph_list.logical_scroll_top().item_ix;
        let paragraph_anchor = self.paragraph_anchor();
        let review_anchor = self.review_anchor();
        self.reader_matches = d.matching(&self.transcript_query);
        self.paragraph_matches = d.matching_paragraphs(&self.transcript_query);
        self.source_label.detail_changed(&d);
        self.voice_samples.detail_changed(&d);
        self.source_label_history.detail_changed(&d);
        self.detail = Some(d);
        self.reset_reader_rows(false);
        self.restore_reader_anchor(anchor, row);
        self.reset_paragraph_rows(false);
        self.restore_paragraph_anchor(paragraph_anchor, paragraph_row);
        self.refresh_review_rows(review_anchor);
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
                // A deletion review must see the new search before its rows.
                cx.notify();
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
                this.remeasure_editing_row();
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
