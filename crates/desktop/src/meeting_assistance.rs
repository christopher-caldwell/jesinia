use super::*;
use parakeet_application::meeting::AutomaticMeetingEvent;
use parakeet_application::meeting_assistance::{
    GenerateMeetingNotesInput, MeetingAssistanceHistory, MeetingAssistanceService,
    MeetingProviderStatus, MeetingTitleResult, can_generate_title,
};
use parakeet_domain::meeting_assistance::{
    MeetingAssistancePreferences, MeetingProvider, MeetingRoute, NotesTemplate,
};
use std::collections::BTreeSet;

pub(super) struct MeetingAssistanceView {
    pub service: Arc<MeetingAssistanceService>,
    saved: MeetingAssistancePreferences,
    provider: MeetingProvider,
    model: Entity<InputState>,
    providers: Vec<MeetingProviderStatus>,
    settings_busy: bool,
    settings_message: Option<String>,
    history: Option<(String, MeetingAssistanceHistory)>,
    reader_message: Option<(String, String)>,
    generating: Option<String>,
    automatic: BTreeSet<String>,
    revision: Option<String>,
    templates: Vec<NotesTemplate>,
    template: Option<String>,
    template_editor: Option<String>,
    template_saving: bool,
    template_name: Entity<InputState>,
    template_text: Entity<TextareaState>,
}

pub(super) enum Change {
    Settings(Result<(MeetingAssistancePreferences, Vec<MeetingProviderStatus>), String>),
    Saved(Result<MeetingAssistancePreferences, String>),
    Connection(Result<(), String>),
    Reader {
        recording_id: String,
        result: Result<
            (
                MeetingAssistanceHistory,
                Vec<NotesTemplate>,
                MeetingAssistancePreferences,
            ),
            String,
        >,
    },
    NotesSaved {
        recording_id: String,
        result: Result<(), String>,
    },
    TemplateSaved(Result<NotesTemplate, String>),
    Title {
        recording_id: String,
        result: Result<(MeetingTitleResult, Box<reader::Document>), String>,
    },
}

impl MeetingAssistanceView {
    pub fn new(
        service: Arc<MeetingAssistanceService>,
        saved: MeetingAssistancePreferences,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let provider = saved
            .route
            .as_ref()
            .map(|route| route.provider)
            .unwrap_or(MeetingProvider::Claude);
        let model = saved
            .route
            .as_ref()
            .map(|route| route.model.as_str())
            .unwrap_or("");
        let model = input(window, cx, model, "Use CLI default");
        let template_name = input(window, cx, "", "Template name");
        let template_text = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).auto_grow(3, 7);
            state.set_placeholder("Instructions for the notes", window, cx);
            state
        });
        Self {
            service,
            saved,
            provider,
            model,
            providers: vec![],
            settings_busy: false,
            settings_message: None,
            history: None,
            reader_message: None,
            generating: None,
            automatic: BTreeSet::new(),
            revision: None,
            templates: vec![],
            template: None,
            template_editor: None,
            template_saving: false,
            template_name,
            template_text,
        }
    }

    fn route(&self, cx: &App) -> MeetingRoute {
        MeetingRoute {
            provider: self.provider,
            model: self.model.read(cx).value().trim().into(),
        }
    }

    pub fn change_recording(&mut self) {
        self.history = None;
        self.reader_message = None;
        self.revision = None;
        self.template_editor = None;
    }
}

impl Workbench {
    pub(super) fn refresh_assistance_settings(&mut self, cx: &mut Context<Self>) {
        let service = self.assistance.service.clone();
        self.task(
            "Checking meeting assistance",
            async move {
                let (preferences, providers) =
                    tokio::join!(service.preferences(), service.provider_status());
                Ok(Update::Assistance(Box::new(Change::Settings(
                    preferences
                        .map(|p| (p, providers))
                        .map_err(|e| e.to_string()),
                ))))
            },
            cx,
        );
    }

    fn save_assistance(
        &mut self,
        preferences: MeetingAssistancePreferences,
        cx: &mut Context<Self>,
    ) {
        self.assistance.settings_busy = true;
        self.assistance.settings_message = None;
        let service = self.assistance.service.clone();
        self.task(
            "Saving meeting assistance settings",
            async move {
                Ok(Update::Assistance(Box::new(Change::Saved(
                    service
                        .save_preferences(preferences)
                        .await
                        .map_err(|e| e.to_string()),
                ))))
            },
            cx,
        );
    }

    pub(super) fn meeting_assistance_settings(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.assistance;
        let draft = state.route(cx);
        let valid_draft = draft.validate().is_ok();
        let current_route = state.saved.authorized && state.saved.route.as_ref() == Some(&draft);
        let cli = state
            .providers
            .iter()
            .find(|item| item.provider == state.provider);
        let current = match (state.saved.authorized, state.saved.route.as_ref()) {
            (true, Some(route)) => {
                format!(
                    "Sharing is on with {} · {}",
                    route.provider,
                    route.model_label()
                )
            }
            _ => "Sharing is off".into(),
        };
        let mut controls = settings_panel()
            .child(caption(current))
            .child(
                div().flex().flex_wrap().gap_2().children(
                    MeetingProvider::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(index, provider)| {
                            choice(
                                ("meeting-cli", index),
                                provider.label(),
                                state.provider == provider,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.assistance.provider = provider;
                                    this.assistance.settings_message = None;
                                    cx.notify();
                                },
                            ))
                        }),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(section_heading("Model"))
                    .child(field(&state.model)),
            )
            .when_some(cli, |view, cli| view.child(caption(cli.detail.clone())));
        let mut buttons = div().flex().flex_wrap().gap_2().child(
            button("meeting-test-connection", "Test connection")
                .disabled(!valid_draft || state.settings_busy)
                .on_click(cx.listener(|this, _, _, cx| {
                    let route = this.assistance.route(cx);
                    let service = this.assistance.service.clone();
                    this.assistance.settings_busy = true;
                    this.assistance.settings_message = None;
                    this.task(
                        "Sending a synthetic connection test",
                        async move {
                            Ok(Update::Assistance(Box::new(Change::Connection(
                                service
                                    .test_connection(route)
                                    .await
                                    .map_err(|e| e.to_string()),
                            ))))
                        },
                        cx,
                    );
                })),
        );
        if !current_route {
            buttons = buttons.child(
                primary("meeting-allow-sharing", "Allow sharing & save")
                    .disabled(
                        !valid_draft
                            || state.settings_busy
                            || cli.is_some_and(|cli| !cli.compatible),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.save_assistance(
                            MeetingAssistancePreferences {
                                authorized: true,
                                route: Some(this.assistance.route(cx)),
                                automatic_titles: false,
                                automatic_notes: false,
                                revision: this.assistance.saved.revision,
                            },
                            cx,
                        );
                    })),
            );
        }
        if state.saved.authorized {
            buttons = buttons.child(
                quiet("meeting-disable-sharing", "Turn off sharing")
                    .disabled(state.settings_busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let mut next = this.assistance.saved.clone();
                        next.authorized = false;
                        next.automatic_titles = false;
                        next.automatic_notes = false;
                        this.save_assistance(next, cx);
                    })),
            );
        }
        controls = controls.child(buttons).child(caption("The connection test sends sample text to the chosen provider. Sign in to the installed CLI in Terminal first."));
        if state.saved.authorized {
            let titles = state.saved.automatic_titles;
            let notes = state.saved.automatic_notes;
            controls = controls
                .child(section_heading("After meeting finalization"))
                .child(caption(
                    "Runs once when all planned sources and any requested speaker analysis finish.",
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            choice(
                                "meeting-auto-title",
                                if titles {
                                    "Automatic titles · On"
                                } else {
                                    "Automatic titles · Off"
                                },
                                titles,
                            )
                            .disabled(state.settings_busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut next = this.assistance.saved.clone();
                                next.automatic_titles = !next.automatic_titles;
                                this.save_assistance(next, cx);
                            })),
                        )
                        .child(
                            choice(
                                "meeting-auto-notes",
                                if notes {
                                    "Automatic notes · On"
                                } else {
                                    "Automatic notes · Off"
                                },
                                notes,
                            )
                            .disabled(state.settings_busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                let mut next = this.assistance.saved.clone();
                                next.automatic_notes = !next.automatic_notes;
                                this.save_assistance(next, cx);
                            })),
                        ),
                );
        }
        controls = controls.when_some(state.settings_message.clone(), |view, message| {
            view.child(caption(message))
        });
        settings_group(
            "Meeting assistance",
            "Allow the chosen CLI to send corrected meeting transcripts to its provider. Set up titles and notes separately from dictation.",
            controls,
        )
    }

    pub(super) fn receive_automatic_assistance(
        &mut self,
        event: AutomaticMeetingEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            AutomaticMeetingEvent::Started(id) => {
                self.assistance.automatic.insert(id);
            }
            AutomaticMeetingEvent::Finished(id) => {
                self.assistance.automatic.remove(&id);
                self.reload(cx);
                if self.requested_recording.as_deref() == Some(&id) {
                    if self.recording_tab == library::RecordingTab::Notes {
                        self.refresh_meeting_notes(id.clone(), cx);
                    }
                    let library = self.library.clone();
                    self.task(
                        "Refreshing the meeting",
                        async move { Ok(Update::detail(library.show(&id).await?)) },
                        cx,
                    );
                }
            }
        }
        cx.notify();
    }

    pub(super) fn refresh_meeting_notes(&mut self, id: String, cx: &mut Context<Self>) {
        let service = self.assistance.service.clone();
        self.task(
            "Reading saved meeting notes",
            async move {
                let result = async {
                    Ok::<_, anyhow::Error>((
                        service.history(&id).await?,
                        service.templates().await?,
                        service.preferences().await?,
                    ))
                }
                .await
                .map_err(|e| e.to_string());
                Ok(Update::Assistance(Box::new(Change::Reader {
                    recording_id: id,
                    result,
                })))
            },
            cx,
        );
    }

    pub(super) fn generated_title_control(
        &self,
        detail: &RecordingDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let record = &detail.recording;
        let mut view = div().flex().flex_wrap().items_center().gap_2();
        if record.generated_title.is_some() && record.title_override.is_none() {
            view = view.child(caption("AI title"));
        }
        if self.assistance.saved.authorized
            && can_generate_title(record)
            && !detail.segments.is_empty()
        {
            let id = record.id.clone();
            let active = self.assistance.generating.as_ref() == Some(&id)
                || self.assistance.automatic.contains(&id);
            view = view.child(
                quiet(
                    "generate-meeting-title",
                    if active {
                        "Generating…"
                    } else if record.generated_title.is_some() {
                        "Regenerate title"
                    } else {
                        "Generate title"
                    },
                )
                .disabled(active || self.assistance.generating.is_some())
                .on_click(
                    cx.listener(move |this, _, _, cx| this.generate_meeting_title(id.clone(), cx)),
                ),
            );
        }
        view
    }

    fn generate_meeting_title(&mut self, recording_id: String, cx: &mut Context<Self>) {
        let service = self.assistance.service.clone();
        let library = self.library.clone();
        self.assistance.generating = Some(recording_id.clone());
        self.task(
            "Generating meeting title",
            async move {
                let result = async {
                    let outcome = service.generate_title(&recording_id).await?;
                    Ok::<_, anyhow::Error>((
                        outcome,
                        Box::new(reader::Document::new(library.show(&recording_id).await?)),
                    ))
                }
                .await
                .map_err(|e| e.to_string());
                Ok(Update::Assistance(Box::new(Change::Title {
                    recording_id,
                    result,
                })))
            },
            cx,
        );
    }

    fn start_notes(&mut self, recording_id: String, cx: &mut Context<Self>) {
        let service = self.assistance.service.clone();
        let template_id = self.assistance.template.clone();
        self.assistance.generating = Some(recording_id.clone());
        self.assistance.reader_message = None;
        self.task(
            "Generating meeting notes",
            async move {
                let result = service
                    .generate_notes(GenerateMeetingNotesInput {
                        recording_id: recording_id.clone(),
                        template_id,
                    })
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string());
                Ok(Update::Assistance(Box::new(Change::NotesSaved {
                    recording_id,
                    result,
                })))
            },
            cx,
        );
    }

    fn edit_meeting_template(
        &mut self,
        template: Option<&NotesTemplate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.assistance;
        state.template_editor = Some(template.map(|t| t.id.clone()).unwrap_or_default());
        state.template_name.update(cx, |field, cx| {
            field.set_value(
                template.map(|t| t.name.as_str()).unwrap_or_default(),
                window,
                cx,
            )
        });
        state.template_text.update(cx, |field, cx| {
            field.set_value(
                template
                    .map(|t| t.instructions.as_str())
                    .unwrap_or_default(),
                window,
                cx,
            )
        });
        state.template_name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn meeting_notes_view(
        &self,
        detail: &RecordingDetail,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = &self.assistance;
        let id = &detail.recording.id;
        let history = state
            .history
            .as_ref()
            .filter(|(recording_id, _)| recording_id == id)
            .map(|(_, history)| history);
        let latest = history.and_then(|history| history.revisions.first());
        let automatic = state.automatic.contains(id);
        let mut header = div().flex().flex_wrap().items_center().gap_2();
        if state.saved.authorized {
            let recording_id = id.clone();
            header = header.child(
                primary(
                    "generate-meeting-notes",
                    if automatic || state.generating.as_ref() == Some(id) {
                        "Generating…"
                    } else if latest.is_some() {
                        "Regenerate notes"
                    } else {
                        "Generate notes"
                    },
                )
                .disabled(automatic || state.generating.is_some() || detail.segments.is_empty())
                .on_click(
                    cx.listener(move |this, _, _, cx| this.start_notes(recording_id.clone(), cx)),
                ),
            );
        } else {
            header = header.child(
                quiet("meeting-notes-privacy", "Set up meeting assistance").on_click(cx.listener(
                    |this, _, _, cx| this.navigate(Area::Settings(SettingsTab::Privacy), cx),
                )),
            );
        }
        let refresh_id = id.clone();
        header = header.child(
            quiet("refresh-meeting-notes", "Refresh").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.refresh_meeting_notes(refresh_id.clone(), cx);
                },
            )),
        );
        let selected = state
            .templates
            .iter()
            .find(|template| Some(&template.id) == state.template.as_ref());
        let mut selector = div().flex().flex_wrap().items_center().gap_1().child(
            choice("meeting-default-template", "Default", selected.is_none()).on_click(
                cx.listener(|this, _, _, cx| {
                    this.assistance.template = None;
                    cx.notify();
                }),
            ),
        );
        for (index, template) in state.templates.iter().enumerate() {
            let template_id = template.id.clone();
            selector = selector.child(
                choice(
                    ("meeting-note-template", index),
                    template.name.clone(),
                    state.template.as_ref() == Some(&template_id),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.assistance.template = Some(template_id.clone());
                    cx.notify();
                })),
            );
        }
        selector = selector.child(quiet("meeting-create-template", "New template").on_click(
            cx.listener(|this, _, window, cx| this.edit_meeting_template(None, window, cx)),
        ));
        if let Some(selected) = selected.cloned() {
            selector = selector.child(quiet("meeting-edit-template", "Edit template").on_click(
                cx.listener(move |this, _, window, cx| {
                    this.edit_meeting_template(Some(&selected), window, cx)
                }),
            ));
        }
        let mut view = div()
            .id("meeting-notes")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(header)
            .when(!state.saved.authorized, |view| {
                view.child(caption(
                    "To generate notes, allow transcript sharing for this library.",
                ))
            })
            .when(detail.segments.is_empty(), |view| {
                view.child(caption("Transcribe this meeting to generate notes."))
            })
            .when_some(
                state
                    .reader_message
                    .as_ref()
                    .filter(|(recording_id, _)| recording_id == id),
                |view, (_, message)| view.child(caption(message.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(section_heading("Template"))
                    .child(selector),
            );
        if let Some(template_id) = state.template_editor.clone() {
            view = view.child(
                settings_panel()
                    .child(field(&state.template_name))
                    .child(
                        div()
                            .bg(rgb(SIDEBAR))
                            .p_2()
                            .child(Textarea::new(&state.template_text)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                button("meeting-save-template", "Save template")
                                    .disabled(state.template_saving)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.assistance.template_saving = true;
                                        let service = this.assistance.service.clone();
                                        let template = NotesTemplate {
                                            id: template_id.clone(),
                                            name: this
                                                .assistance
                                                .template_name
                                                .read(cx)
                                                .value()
                                                .to_string(),
                                            instructions: this
                                                .assistance
                                                .template_text
                                                .read(cx)
                                                .value()
                                                .to_string(),
                                        };
                                        this.task(
                                            "Saving the notes template",
                                            async move {
                                                Ok(Update::Assistance(Box::new(
                                                    Change::TemplateSaved(
                                                        service
                                                            .save_template(template)
                                                            .await
                                                            .map_err(|e| e.to_string()),
                                                    ),
                                                )))
                                            },
                                            cx,
                                        );
                                    })),
                            )
                            .child(quiet("meeting-cancel-template", "Cancel").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.assistance.template_editor = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }
        let Some(history) = history else {
            return view;
        };
        for attempt in &history.automatic {
            let Some(outcome) = attempt.outcome.as_deref() else {
                if automatic {
                    continue;
                }
                view = view.child(caption(format!(
                    "Automatic {} did not report a result. Review the saved version or try again.",
                    attempt.kind
                )));
                continue;
            };
            if !matches!(
                outcome,
                "Title saved." | "Existing title kept." | "Notes saved."
            ) {
                view = view.child(caption(format!("Automatic {} · {outcome}", attempt.kind)));
            }
        }
        let Some(latest) = latest else {
            return view.child(caption("No notes have been saved for this meeting."));
        };
        let revision = history
            .revisions
            .iter()
            .find(|revision| Some(&revision.saved.id) == state.revision.as_ref())
            .unwrap_or(latest);
        let note = &revision.saved;
        let text = note.notes.markdown();
        let copy = note.notes.plain_text();
        let mut revisions = div().flex().flex_wrap().gap_1();
        for (index, option) in history.revisions.iter().enumerate() {
            let key = option.saved.id.clone();
            revisions = revisions.child(
                choice(
                    ("meeting-note-revision", index),
                    format!(
                        "{} · {}",
                        if index == 0 { "Latest" } else { "Saved" },
                        display::when(&option.saved.created_at)
                    ),
                    note.id == key,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.assistance.revision = Some(key.clone());
                    cx.notify();
                })),
            );
        }
        view.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(section_heading("Saved versions"))
                .child(revisions),
        )
        .child(
            settings_panel()
                .child(caption(format!(
                    "{} · {}{}",
                    note.route.provider,
                    note.route.model_label(),
                    note.template
                        .as_ref()
                        .map(|t| format!(" · {}", t.name))
                        .unwrap_or_default()
                )))
                .when(revision.stale, |view| {
                    view.child(pill("Transcript changed", WARNING).self_start())
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button("meeting-notes-copy", "Copy notes").on_click(cx.listener(
                                move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                                },
                            )),
                        )
                        .child(quiet("meeting-notes-export", "Export Markdown…").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.export_meeting_notes(text.clone(), cx);
                            }),
                        )),
                )
                .child(section_heading("Summary"))
                .child(note.notes.summary.clone())
                .child(section_heading("Decisions"))
                .when(note.notes.decisions.is_empty(), |view| {
                    view.child(caption("No decisions recorded."))
                })
                .children(
                    note.notes
                        .decisions
                        .iter()
                        .map(|decision| div().child(format!("• {decision}"))),
                )
                .child(section_heading("Action items"))
                .when(note.notes.action_items.is_empty(), |view| {
                    view.child(caption("No action items recorded."))
                })
                .children(note.notes.action_items.iter().map(|item| {
                    let owner = item
                        .owner
                        .as_ref()
                        .map(|owner| format!(" · {owner}"))
                        .unwrap_or_default();
                    let due = item
                        .due
                        .as_ref()
                        .map(|due| format!(" · Due {due}"))
                        .unwrap_or_default();
                    div().child(format!("• {}{owner}{due}", item.task))
                }))
                .children(note.notes.notes.iter().map(|section| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(section_heading(section.heading.clone()))
                        .child(section.body.clone())
                })),
        )
    }

    fn export_meeting_notes(&mut self, markdown: String, cx: &mut Context<Self>) {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let prompt = cx.prompt_for_new_path(&home, Some("Meeting notes.md"));
        self.task(
            "Exporting meeting notes",
            async move {
                if let Some(path) = prompt.await?? {
                    use tokio::io::AsyncWriteExt;
                    let mut file = tokio::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .await?;
                    file.write_all(markdown.as_bytes()).await?;
                    file.flush().await?;
                    Ok(Update::Message("Meeting notes exported".into()))
                } else {
                    Ok(Update::Message("Export cancelled".into()))
                }
            },
            cx,
        );
    }

    pub(super) fn receive_assistance(&mut self, change: Change, cx: &mut Context<Self>) {
        let state = &mut self.assistance;
        match change {
            Change::Settings(result) => match result {
                Ok((saved, providers)) => {
                    if saved.revision >= state.saved.revision {
                        state.saved = saved;
                    }
                    state.providers = providers;
                }
                Err(error) => state.settings_message = Some(error),
            },
            Change::Saved(result) => {
                state.settings_busy = false;
                match result {
                    Ok(saved) => {
                        state.saved = saved;
                        state.settings_message = Some("Settings saved.".into());
                    }
                    Err(error) => state.settings_message = Some(error),
                }
            }
            Change::Connection(result) => {
                state.settings_busy = false;
                state.settings_message = Some(
                    result
                        .map(|_| "Connection test passed.".into())
                        .unwrap_or_else(|error| error),
                );
            }
            Change::Reader {
                recording_id,
                result,
            } if self.requested_recording.as_deref() == Some(&recording_id) => match result {
                Ok((history, templates, saved)) => {
                    state.history = Some((recording_id, history));
                    state.templates = templates;
                    if saved.revision >= state.saved.revision {
                        state.saved = saved;
                    }
                }
                Err(error) => state.reader_message = Some((recording_id, error)),
            },
            Change::Reader { .. } => {}
            Change::NotesSaved {
                recording_id,
                result,
            } => {
                state.generating = None;
                if self.requested_recording.as_deref() == Some(&recording_id) {
                    state.reader_message = Some((
                        recording_id.clone(),
                        result
                            .map(|_| "Notes saved.".into())
                            .unwrap_or_else(|error| error),
                    ));
                    state.revision = None;
                    self.refresh_meeting_notes(recording_id, cx);
                }
            }
            Change::TemplateSaved(result) => {
                state.template_saving = false;
                match result {
                    Ok(template) => {
                        state.template = Some(template.id);
                        state.template_editor = None;
                        if let Some(id) = self.requested_recording.clone() {
                            self.refresh_meeting_notes(id, cx);
                        }
                    }
                    Err(error) => {
                        if let Some(id) = self.requested_recording.clone() {
                            state.reader_message = Some((id, error));
                        }
                    }
                }
            }
            Change::Title {
                recording_id,
                result,
            } => {
                state.generating = None;
                match result {
                    Ok((outcome, document)) => {
                        if let Some(row) =
                            self.records.iter_mut().find(|row| row.id == recording_id)
                        {
                            *row = document.recording.clone();
                        }
                        self.receive_detail(*document);
                        self.reload(cx);
                        self.status = match outcome {
                            MeetingTitleResult::Generated { .. } => "Meeting title saved",
                            MeetingTitleResult::PreservedTitle => "Existing title kept",
                        }
                        .into();
                    }
                    Err(error) => {
                        self.status = "Could not generate a title".into();
                        self.last_error = Some(error);
                    }
                }
            }
        }
    }
}
