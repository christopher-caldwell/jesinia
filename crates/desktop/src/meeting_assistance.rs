use super::*;
use jesinia_application::meeting::AutomaticMeetingEvent;
use jesinia_application::meeting_assistance::{
    GenerateMeetingNotesInput, MeetingAssistanceHistory, MeetingAssistanceService,
    MeetingProviderStatus, MeetingTitleResult, can_generate_title,
};
use jesinia_domain::meeting_assistance::{
    MeetingAssistancePreferences, MeetingProvider, MeetingRoute, NotesTemplate,
};
use std::collections::BTreeSet;

pub(super) struct MeetingAssistanceView {
    pub service: Arc<MeetingAssistanceService>,
    saved: MeetingAssistancePreferences,
    provider: MeetingProvider,
    model: Entity<InputState>,
    other_model: String,
    /// Shows the model input after the person picks Custom or types in it.
    custom_model: bool,
    providers: Vec<MeetingProviderStatus>,
    settings_busy: bool,
    settings_error: Option<String>,
    connection: Option<(MeetingRoute, Connection)>,
    history: Option<(String, MeetingAssistanceHistory)>,
    reader_generation: u64,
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

#[derive(Debug, PartialEq)]
enum Connection {
    Testing,
    Ready,
    Failed(String),
}

#[cfg(all(test, target_os = "macos"))]
pub(super) enum ForcedState {
    Settings { busy: bool },
    Sharing(bool),
    Cli { compatible: bool },
    Generating(Option<String>),
    Template { saving: bool },
}

fn settings_blocker(state: &MeetingAssistanceView) -> Option<Blocker> {
    state
        .settings_busy
        .then_some(Blocker::AssistanceSettingsBusy)
}

fn route_label(route: &MeetingRoute) -> String {
    format!("{} · {}", route.provider, route.model_label())
}

/// A saved alias the CLI did not list still needs the input.
fn shows_custom_model(chosen: bool, model: &str, discovered: &[String]) -> bool {
    chosen || (!model.is_empty() && !discovered.iter().any(|item| item == model))
}

#[derive(Clone)]
enum ModelPick {
    Default,
    Discovered(String),
    Custom,
}

fn connection_status<'a>(
    check: Option<&'a (MeetingRoute, Connection)>,
    route: &MeetingRoute,
    cli: Option<&'a MeetingProviderStatus>,
) -> (&'static str, u32, &'a str) {
    let result = check
        .filter(|(tested, _)| tested == route)
        .map(|(_, status)| status);
    match result {
        Some(Connection::Testing) => ("Testing…", ACCENT, "Sending sample text only."),
        Some(Connection::Failed(error)) => (
            "Connection failed",
            DANGER,
            display::capability_detail(error),
        ),
        _ if route.validate().is_err() => (
            "Invalid model",
            DANGER,
            "Enter a model name or leave it blank for the CLI default.",
        ),
        _ => match cli {
            Some(cli) if !cli.compatible => (
                "CLI unavailable",
                DANGER,
                display::capability_detail(&cli.detail),
            ),
            _ if result == Some(&Connection::Ready) => {
                ("Ready", SUCCESS, "Connection test passed.")
            }
            Some(_) => (
                "Not tested",
                MUTED,
                "Test the connection to verify sign-in and model access.",
            ),
            None => (
                "Not tested",
                MUTED,
                "CLI availability has not been confirmed.",
            ),
        },
    }
}

pub(super) enum Change {
    Settings(Result<(MeetingAssistancePreferences, Vec<MeetingProviderStatus>), String>),
    Saved(Result<MeetingAssistancePreferences, String>),
    Connection(Result<(), String>),
    Reader {
        recording_id: String,
        generation: u64,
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
        result: Result<MeetingTitleResult, String>,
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
            other_model: String::new(),
            custom_model: false,
            providers: vec![],
            settings_busy: false,
            settings_error: None,
            connection: None,
            history: None,
            reader_generation: 0,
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

    fn select_model(&mut self, model: String, window: &mut Window, cx: &mut Context<Workbench>) {
        self.custom_model = false;
        self.model
            .update(cx, |input, cx| input.set_value(model, window, cx));
        cx.notify();
    }

    pub(super) fn invalidate_notes_read(&mut self) {
        self.reader_generation += 1;
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn notes_for_test(&self) -> Option<&MeetingAssistanceHistory> {
        self.history.as_ref().map(|(_, history)| history)
    }

    /// Puts the view in states that otherwise need a running CLI. Nothing runs.
    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn force_state(&mut self, state: ForcedState) {
        match state {
            ForcedState::Settings { busy } => self.settings_busy = busy,
            ForcedState::Sharing(authorized) => {
                self.saved.authorized = authorized;
                self.saved.route = authorized.then(|| MeetingRoute {
                    provider: MeetingProvider::Claude,
                    model: "saved-alias".into(),
                });
            }
            ForcedState::Cli { compatible } => {
                for provider in &mut self.providers {
                    provider.compatible = compatible;
                }
            }
            ForcedState::Generating(recording) => self.generating = recording,
            ForcedState::Template { saving } => {
                self.template_editor = Some(String::new());
                self.template_saving = saving;
            }
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    pub(super) fn model_input(&self) -> Entity<InputState> {
        self.model.clone()
    }

    pub fn change_recording(&mut self) {
        self.invalidate_notes_read();
        self.history = None;
        self.reader_message = None;
        self.revision = None;
        self.template_editor = None;
    }

    /// The saved meeting destination that per-app dictation consent may bind to.
    pub(super) fn rewrite_route(&self) -> Option<MeetingRoute> {
        self.saved
            .authorized
            .then(|| self.saved.route.clone())
            .flatten()
    }

    pub fn editing_template(&self) -> bool {
        self.template_editor.is_some()
    }
}

impl Workbench {
    pub(super) fn subscribe_assistance_model(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.assistance.model, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                // Only typing emits a change. Keep the input open while editing.
                this.assistance.custom_model = true;
                cx.notify();
            }
        })
        .detach();
    }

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
        self.assistance.settings_error = None;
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
        let destination = state
            .saved
            .route
            .as_ref()
            .filter(|_| state.saved.authorized);
        let sharing = if destination.is_some() {
            status_tag("Sharing on", ACCENT)
        } else {
            status_tag("Sharing off", MUTED)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header("Meeting titles & notes", sharing))
            .child(supporting(
                "When sharing is on, the saved CLI can send corrected meeting transcripts to its provider for titles and notes.",
            ))
            .when_some(state.settings_error.clone(), |view, error| {
                view.child(inline_error(
                    "Couldn’t update meeting assistance",
                    format!("Your saved destination is unchanged. {error}"),
                ))
            })
            .child(self.saved_meeting_destination(destination, cx))
            .child(self.meeting_destination_editor(cx))
    }

    /// What applies now. Automatic actions belong to this destination.
    fn saved_meeting_destination(
        &self,
        destination: Option<&MeetingRoute>,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.assistance;
        let stack = stacked(self.group_width);
        let value = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(label(match destination {
                Some(route) => route_label(route),
                None => "No meeting transcripts are sent".into(),
            }))
            .when(state.saved.authorized, |view| {
                view.child(gated(
                    "meeting-disable-sharing",
                    button("meeting-disable-sharing", "Turn off sharing").on_click(cx.listener(
                        |this, _, _, cx| {
                            let mut next = this.assistance.saved.clone();
                            next.authorized = false;
                            next.automatic_titles = false;
                            next.automatic_notes = false;
                            this.save_assistance(next, cx);
                        },
                    )),
                    settings_blocker(state),
                ))
            });
        let mut rows = vec![setting_row("Saved destination", None, value, stack)];
        if state.saved.authorized {
            let titles = state.saved.automatic_titles;
            let notes = state.saved.automatic_notes;
            let toggle = |id: &'static str, name: &str, on: bool| {
                choice(id, if on { "On" } else { "Off" }, on)
                    .accessibility_label(format!("{name}, {}", if on { "on" } else { "off" }))
                    .border_color(rgb(BORDER))
            };
            rows.push(setting_row(
                "Automatic titles",
                Some("After all planned sources and requested speaker analysis finish.".into()),
                gated(
                    "meeting-auto-title",
                    toggle("meeting-auto-title", "Automatic titles", titles).on_click(cx.listener(
                        |this, _, _, cx| {
                            let mut next = this.assistance.saved.clone();
                            next.automatic_titles = !next.automatic_titles;
                            this.save_assistance(next, cx);
                        },
                    )),
                    settings_blocker(state),
                ),
                stack,
            ));
            rows.push(setting_row(
                "Automatic notes",
                None,
                gated(
                    "meeting-auto-notes",
                    toggle("meeting-auto-notes", "Automatic notes", notes).on_click(cx.listener(
                        |this, _, _, cx| {
                            let mut next = this.assistance.saved.clone();
                            next.automatic_notes = !next.automatic_notes;
                            this.save_assistance(next, cx);
                        },
                    )),
                    settings_blocker(state),
                ),
                stack,
            ));
        }
        group(rows)
    }

    /// The pending choice. Changing or testing it never grants consent.
    fn meeting_destination_editor(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.assistance;
        let stack = stacked(self.group_width);
        let draft = state.route(cx);
        let valid_draft = draft.validate().is_ok();
        let current_route = state.saved.authorized && state.saved.route.as_ref() == Some(&draft);
        let cli = state
            .providers
            .iter()
            .find(|item| item.provider == state.provider);
        let models = cli
            .map(|status| status.models.as_slice())
            .unwrap_or_default();
        let custom = shows_custom_model(state.custom_model, &draft.model, models);

        let provider = popup_menu(
            "meeting-provider",
            picker("meeting-provider", "Provider", state.provider.label()),
            settings_blocker(state),
            cx,
            |this, _| {
                let items = MeetingProvider::ALL
                    .into_iter()
                    .map(|provider| (provider, provider.label().to_string()))
                    .collect();
                let selected = MeetingProvider::ALL
                    .into_iter()
                    .position(|provider| provider == this.assistance.provider);
                (items, selected)
            },
            |this, provider, window, cx| {
                let state = &mut this.assistance;
                if state.provider != provider {
                    let previous = state.route(cx).model;
                    let next = std::mem::replace(&mut state.other_model, previous);
                    state.provider = provider;
                    state.select_model(next, window, cx);
                }
            },
        );
        let model_value = if custom {
            "Custom".to_owned()
        } else if draft.model.is_empty() {
            "CLI default".to_owned()
        } else {
            draft.model.clone()
        };
        let model = popup_menu(
            "meeting-model-picker",
            picker("meeting-model-picker", "Model", model_value),
            settings_blocker(state),
            cx,
            |this, cx| {
                let state = &this.assistance;
                let current = state.route(cx).model;
                let discovered = state
                    .providers
                    .iter()
                    .find(|item| item.provider == state.provider)
                    .map(|status| status.models.clone())
                    .unwrap_or_default();
                let mut items = vec![(ModelPick::Default, "CLI default".to_owned())];
                items.extend(
                    discovered
                        .iter()
                        .map(|model| (ModelPick::Discovered(model.clone()), model.clone())),
                );
                items.push((ModelPick::Custom, "Custom…".to_owned()));
                let selected = if shows_custom_model(state.custom_model, &current, &discovered) {
                    Some(items.len() - 1)
                } else if current.is_empty() {
                    Some(0)
                } else {
                    discovered
                        .iter()
                        .position(|model| *model == current)
                        .map(|position| position + 1)
                };
                (items, selected)
            },
            |this, pick, window, cx| match pick {
                ModelPick::Default => this.assistance.select_model(String::new(), window, cx),
                ModelPick::Discovered(model) => this.assistance.select_model(model, window, cx),
                ModelPick::Custom => {
                    this.assistance.custom_model = true;
                    this.assistance.model.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }
            },
        );

        let (status, color, detail) = connection_status(state.connection.as_ref(), &draft, cli);
        let test_blocker =
            settings_blocker(state).or_else(|| (!valid_draft).then_some(Blocker::InvalidModelName));
        let share_blocker = test_blocker.or_else(|| {
            cli.is_some_and(|cli| !cli.compatible)
                .then_some(Blocker::CliUnavailable)
        });
        let testing = matches!(state.connection, Some((_, Connection::Testing)));
        let test = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(status_tag(status, color))
            .child(gated(
                "meeting-test-connection",
                button(
                    "meeting-test-connection",
                    if testing {
                        "Testing…"
                    } else if color == DANGER {
                        "Retry"
                    } else {
                        "Test"
                    },
                )
                .accessibility_label("Test connection")
                .on_click(cx.listener(|this, _, _, cx| {
                    let route = this.assistance.route(cx);
                    let service = this.assistance.service.clone();
                    this.assistance.settings_busy = true;
                    this.assistance.connection = Some((route.clone(), Connection::Testing));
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
                test_blocker,
            ));

        let mut rows = vec![
            setting_row("Provider", None, provider, stack),
            setting_row("Model", None, model, stack),
        ];
        if custom {
            rows.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .py_2()
                    .child(label("Model name or alias"))
                    .child(field(&state.model))
                    .child(supporting("Leave blank to use the CLI default.")),
            );
        }
        rows.push(
            div()
                .flex()
                .flex_col()
                .pb_2()
                .child(setting_row(
                    format!("Connection for {}", draft.provider.label()),
                    Some("Testing sends sample text only.".into()),
                    test,
                    stack,
                ))
                .when(color == DANGER, |view| {
                    view.child(supporting(detail.to_owned()).text_color(rgb(DANGER)))
                }),
        );
        if !current_route {
            let pending = if state.saved.authorized {
                status_tag("Unsaved changes", WARNING)
            } else {
                status_tag("Not saved", MUTED)
            };
            rows.push(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .py_2()
                    .min_h(px(44.))
                    .child(pending)
                    .child(gated(
                        "meeting-allow-sharing",
                        primary("meeting-allow-sharing", "Allow sharing & save").on_click(
                            cx.listener(|this, _, _, cx| {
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
                            }),
                        ),
                        share_blocker,
                    )),
            );
        }
        group(rows)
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
                if !self.quit.draining() {
                    self.meeting_recording_changed(id.clone(), cx);
                    if self.area == Area::Library
                        && self.requested_recording.as_deref() == Some(&id)
                        && self.recording_tab == library::RecordingTab::Notes
                    {
                        self.refresh_meeting_notes(id, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn refresh_meeting_notes(&mut self, id: String, cx: &mut Context<Self>) {
        self.assistance.invalidate_notes_read();
        let generation = self.assistance.reader_generation;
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
                    generation,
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
            let blocker = if active {
                Some(Blocker::GeneratingHere)
            } else {
                self.assistance
                    .generating
                    .is_some()
                    .then_some(Blocker::GeneratingElsewhere)
            };
            view = view.child(gated(
                "generate-meeting-title",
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
                .on_click(
                    cx.listener(move |this, _, _, cx| this.generate_meeting_title(id.clone(), cx)),
                ),
                blocker,
            ));
        }
        view
    }

    fn generate_meeting_title(&mut self, recording_id: String, cx: &mut Context<Self>) {
        let service = self.assistance.service.clone();
        self.assistance.generating = Some(recording_id.clone());
        self.task(
            "Generating meeting title",
            async move {
                let result = service
                    .generate_title(&recording_id)
                    .await
                    .map_err(|error| error.to_string());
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
            let blocker = if detail.segments.is_empty() {
                Some(Blocker::NoTranscript)
            } else if automatic || state.generating.as_ref() == Some(id) {
                Some(Blocker::GeneratingHere)
            } else {
                state
                    .generating
                    .is_some()
                    .then_some(Blocker::GeneratingElsewhere)
            };
            header = header.child(gated(
                "generate-meeting-notes",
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
                .on_click(
                    cx.listener(move |this, _, _, cx| this.start_notes(recording_id.clone(), cx)),
                ),
                blocker,
            ));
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
                |view, (_, message)| view.child(supporting(message.clone())),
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
                            .child(gated(
                                "meeting-save-template",
                                button("meeting-save-template", "Save template").on_click(
                                    cx.listener(move |this, _, _, cx| {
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
                                    }),
                                ),
                                state.template_saving.then_some(Blocker::SavingTemplate),
                            ))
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
                .max_w(px(PROSE_WIDTH))
                .child(section_heading("Saved versions"))
                .child(revisions),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .max_w(px(PROSE_WIDTH))
                .gap_2()
                .pt_3()
                .border_t_1()
                .border_color(rgb(BORDER))
                .child(caption(format!(
                    "{}{}",
                    route_label(&note.route),
                    note.template
                        .as_ref()
                        .map(|t| format!(" · {}", t.name))
                        .unwrap_or_default()
                )))
                .when(revision.stale, |view| {
                    view.child(
                        status_tag("Transcript changed", WARNING)
                            .debug_selector(|| "stale-meeting-notes".into()),
                    )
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
                .child(section_heading("Summary").pt_3())
                .child(body(note.notes.summary.clone()))
                .child(section_heading("Decisions").pt_3())
                .when(note.notes.decisions.is_empty(), |view| {
                    view.child(caption("No decisions recorded."))
                })
                .children(
                    note.notes
                        .decisions
                        .iter()
                        .map(|decision| body(format!("• {decision}"))),
                )
                .child(section_heading("Action items").pt_3())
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
                    body(format!("• {}{owner}{due}", item.task))
                }))
                .children(note.notes.notes.iter().map(|section| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .pt_3()
                        .child(section_heading(section.heading.clone()))
                        .child(body(section.body.clone()))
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
                Err(error) => state.settings_error = Some(error),
            },
            Change::Saved(result) => {
                state.settings_busy = false;
                match result {
                    Ok(saved) => {
                        state.saved = saved;
                        state.settings_error = None;
                    }
                    Err(error) => state.settings_error = Some(error),
                }
            }
            Change::Connection(result) => {
                state.settings_busy = false;
                if let Some((_, status)) = &mut state.connection {
                    *status = result.map_or_else(Connection::Failed, |()| Connection::Ready);
                }
            }
            Change::Reader {
                recording_id,
                generation,
                result,
            } if self.requested_recording.as_deref() == Some(&recording_id)
                && state.reader_generation == generation =>
            {
                match result {
                    Ok((history, templates, saved)) => {
                        state.history = Some((recording_id, history));
                        state.templates = templates;
                        if saved.revision >= state.saved.revision {
                            state.saved = saved;
                        }
                    }
                    Err(error) => state.reader_message = Some((recording_id, error)),
                }
            }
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
                    Ok(outcome) => {
                        self.meeting_recording_changed(recording_id, cx);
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

#[cfg(test)]
mod tests {
    use super::{
        Connection, DANGER, MeetingProvider, MeetingProviderStatus, MeetingRoute, SUCCESS,
        connection_status, shows_custom_model,
    };

    #[test]
    fn the_model_input_opens_for_custom_choices_and_saved_aliases() {
        let discovered = ["listed".to_owned()];
        assert!(!shows_custom_model(false, "", &discovered));
        assert!(!shows_custom_model(false, "listed", &discovered));
        assert!(shows_custom_model(false, "saved-alias", &discovered));
        assert!(shows_custom_model(false, "saved-alias", &[]));
        assert!(shows_custom_model(true, "", &discovered));
        assert!(shows_custom_model(true, "listed", &discovered));
    }

    #[test]
    fn only_the_tested_provider_and_model_show_ready() {
        let mut draft = MeetingRoute {
            provider: MeetingProvider::Codex,
            model: String::new(),
        };
        let cli = MeetingProviderStatus {
            provider: draft.provider,
            compatible: true,
            models: vec![],
            detail: "Available".into(),
        };
        let check = (draft.clone(), Connection::Ready);
        assert_eq!(connection_status(None, &draft, Some(&cli)).0, "Not tested");
        assert_eq!(
            connection_status(Some(&check), &draft, Some(&cli)),
            ("Ready", SUCCESS, "Connection test passed.")
        );
        draft.model = "other".into();
        assert_eq!(
            connection_status(Some(&check), &draft, Some(&cli)).0,
            "Not tested"
        );
        draft.model.clear();
        draft.provider = MeetingProvider::Claude;
        assert_eq!(
            connection_status(Some(&check), &draft, None).0,
            "Not tested"
        );
    }

    #[test]
    fn a_failed_test_replaces_cli_availability_with_the_reason() {
        let route = MeetingRoute {
            provider: MeetingProvider::Codex,
            model: String::new(),
        };
        let cli = MeetingProviderStatus {
            provider: route.provider,
            compatible: true,
            models: vec![],
            detail: "Available".into(),
        };
        let check = (
            route.clone(),
            Connection::Failed("capability operation failed: Isolation failed".into()),
        );
        assert_eq!(
            connection_status(Some(&check), &route, Some(&cli)),
            ("Connection failed", DANGER, "Isolation failed")
        );
    }
}
