use super::*;
use crate::capture_view::{radio_listener, radio_mark, recording_radio};
use gpui_base::RadioGroup;
use parakeet_application::DictationResidency;

/// A model preference saved from Settings.
#[derive(Clone)]
pub(super) enum ModelChange {
    Primary(String),
    Meeting(Option<String>),
    Residency(DictationResidency),
}

#[derive(Debug, PartialEq)]
struct MeetingOption {
    id: Option<String>,
    label: String,
    available: bool,
    checked: bool,
}

/// Following dictation, each ready model, and a saved choice that is not ready.
fn meeting_options(selection: &ModelSelection, models: &[ModelInfo]) -> Vec<MeetingOption> {
    let mut options = vec![MeetingOption {
        id: None,
        label: format!("Same as dictation ({})", model_name(&selection.asr)),
        available: true,
        checked: selection.meeting_asr.is_none(),
    }];
    for model in models.iter().filter(|m| m.category == "asr") {
        let checked = selection.meeting_asr.as_ref() == Some(&model.id);
        if model.verified || checked {
            options.push(MeetingOption {
                id: Some(model.id.clone()),
                label: if model.verified {
                    model_name(&model.id).to_owned()
                } else {
                    format!("{} (not ready)", model_name(&model.id))
                },
                available: model.verified,
                checked,
            });
        }
    }
    options
}

fn residency_choice(residency: DictationResidency) -> (&'static str, &'static str) {
    match residency {
        DictationResidency::Always => (
            "Always ready",
            "Loads when the library opens, even with shortcuts off, and stays loaded until you quit.",
        ),
        DictationResidency::TenMinutes => (
            "Keep for 10 minutes",
            "Loads at first use and unloads after 10 minutes without use.",
        ),
        DictationResidency::SaveMemory => (
            "Save memory",
            "Loads at first use and unloads after a minute. The next dictation may take longer.",
        ),
    }
}

fn tradeoff(id: &str) -> &'static str {
    match id {
        "whisper-base.en" => {
            "Fastest and lightest in our short English test, but made more errors than Small or Parakeet."
        }
        "whisper-small.en" => {
            "Made fewer errors than Base in our English tests, but took longer and used more memory."
        }
        "parakeet-tdt-0.6b-v3" => {
            "Supports multiple languages and made the fewest errors in our short English test. It uses more memory than Base."
        }
        "speakrs-community-1-coreml" => {
            "Detects speakers and matches voices. Faster than the CPU version on Apple silicon, with a larger download."
        }
        "speakrs-community-1-cpu" => {
            "The smallest download for speaker detection and voice matching. It takes longer than Core ML."
        }
        "redimnet2-b2" => "Matches familiar voices using verified clips from separate recordings.",
        "nemotron3-fast128" => {
            "Handles overlapping voices and reports progress in shorter sections. Limited to eight speakers. Voice matching requires Community-1."
        }
        "nemotron3-offline" => {
            "Processes longer sections for up to eight speakers. You wait longer for each section and need a separate model for voice matching."
        }
        _ => "",
    }
}

fn selected_roles(model: &ModelInfo) -> Vec<&'static str> {
    let mut roles = Vec::new();
    if model.detail["selected"] == true {
        roles.push(if model.category == "asr" {
            "Dictation"
        } else {
            "Speaker detection"
        });
    }
    if model.category == "asr" && model.detail["selected_for_meetings"] == true {
        roles.push("Meetings");
    }
    if model.detail["selected_for_embeddings"] == true {
        roles.push("Voice matching");
    }
    roles
}

impl Workbench {
    pub(super) fn local_models(&self, cx: &mut Context<Self>) -> Div {
        let mut view = div().flex().flex_col().gap_4();
        if let Some(progress) = self.models.download_progress() {
            view = view.child(format!(
                "Downloading {} · file {}/{} · {:.1} / {} MB",
                model_name(&progress.model),
                progress.file_index,
                progress.total_files,
                progress.downloaded_bytes as f64 / 1_000_000.,
                progress
                    .total_bytes
                    .map(|n| format!("{:.1}", n as f64 / 1_000_000.))
                    .unwrap_or("unknown".into())
            ));
        }
        for (category, title, description) in [
            (
                "asr",
                "Transcription",
                "Dictation also sets the model for files. Meetings follow it until you choose their own.",
            ),
            (
                "diarization",
                "Meeting speakers",
                "Speaker detection marks when each person speaks. Voice matching uses clips you’ve confirmed in Speakers to suggest names for you to review.",
            ),
            ("embedding", "Voice matching", ""),
        ] {
            let mut cards = div().flex().flex_col().gap_3();
            if category == "asr" {
                cards = cards.child(self.transcription_roles(cx));
            }
            for model in self.model_list.iter().filter(|m| m.category == category) {
                cards = cards.child(self.model_card(model, cx));
            }
            view = view.child(settings_group(title, description, cards));
        }
        view
    }

    pub(super) fn change_models(&mut self, change: ModelChange, cx: &mut Context<Self>) {
        let models = self.models.clone();
        let processing = self.processing.clone();
        self.task(
            "Saving model preference",
            async move {
                match change {
                    ModelChange::Primary(id) => {
                        models.select(&id).await?;
                    }
                    ModelChange::Meeting(id) => {
                        models.select_meeting_asr(id.as_deref()).await?;
                    }
                    ModelChange::Residency(residency) => {
                        models.set_dictation_residency(residency).await?;
                    }
                }
                processing.refresh_dictation_residency();
                Ok(Update::Preferences(
                    models.selection().await?,
                    models.list().await?,
                ))
            },
            cx,
        );
    }

    /// Both effective choices, above the cards that change them.
    fn transcription_roles(&self, cx: &mut Context<Self>) -> Div {
        let Some(selection) = &self.model_selection else {
            return caption("Reading model choices…");
        };
        let meetings = match &selection.meeting_asr {
            Some(id) => model_name(id).to_owned(),
            None => format!("Same as dictation ({})", model_name(&selection.asr)),
        };
        settings_panel()
            .gap_2()
            .child(format!(
                "Dictation and files: {}",
                model_name(&selection.asr)
            ))
            .child(format!("Meetings: {meetings}"))
            .when(selection.meeting_asr.is_some(), |panel| {
                panel.child(
                    button("meetings-follow", "Use same as dictation for meetings")
                        .self_start()
                        .disabled(self.busy())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.change_models(ModelChange::Meeting(None), cx);
                        })),
                )
            })
    }

    pub(super) fn meeting_model_section(&self, cx: &mut Context<Self>) -> Div {
        let title = "Meeting transcription model";
        let description = "Used for transcripts made after recording. Choosing a model does not turn on transcription or AI notes.";
        let Some(selection) = &self.model_selection else {
            return settings_group(title, description, caption("Reading model choices…"));
        };
        let options = meeting_options(selection, &self.model_list);
        let count = options.len();
        let unavailable = options.iter().any(|o| o.checked && !o.available);
        let follows_missing = selection.meeting_asr.is_none()
            && !self
                .model_list
                .iter()
                .any(|m| m.id == selection.asr && m.verified);
        let group = RadioGroup::new("meeting-model")
            .aria_label(title)
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .children(options.into_iter().enumerate().map(|(index, option)| {
                let change = ModelChange::Meeting(option.id);
                recording_radio(
                    ("meeting-model", index),
                    option.label.clone(),
                    option.checked,
                )
                .set_position(index + 1, count)
                .disabled(self.busy() || !option.available)
                .child(radio_mark(option.checked))
                .child(option.label)
                .on_change(radio_listener(cx, move |this, _, cx| {
                    this.change_models(change.clone(), cx);
                }))
            }));
        let panel = settings_panel()
            .child(group)
            .when(unavailable || follows_missing, |panel| {
                panel.child(
                    caption(
                        "The chosen model is not ready. Download or verify it, choose another model, or select Save audio only.",
                    )
                    .text_color(rgb(WARNING)),
                )
            })
            .child(
                quiet("meeting-model-library", "Open Local models")
                    .self_start()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.navigate(Area::Settings(SettingsTab::Models), cx);
                    })),
            );
        settings_group(title, description, panel)
    }

    pub(super) fn dictation_model_section(&self, cx: &mut Context<Self>) -> Div {
        let title = "Keep dictation model loaded";
        let description = "A loaded model uses memory and does not open the microphone. A different meeting model can put both in memory for a while.";
        let Some(selection) = &self.model_selection else {
            return settings_group(title, description, caption("Reading model choices…"));
        };
        let choices = [
            DictationResidency::Always,
            DictationResidency::TenMinutes,
            DictationResidency::SaveMemory,
        ];
        let group = RadioGroup::new("dictation-residency")
            .aria_label(title)
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .children(choices.into_iter().enumerate().map(|(index, value)| {
                let checked = selection.dictation_residency == value;
                let (label, detail) = residency_choice(value);
                div()
                    .flex()
                    .flex_col()
                    .child(
                        recording_radio(("dictation-residency", index), label, checked)
                            .set_position(index + 1, choices.len())
                            .disabled(self.busy())
                            .child(radio_mark(checked))
                            .child(label)
                            .on_change(radio_listener(cx, move |this, _, cx| {
                                this.change_models(ModelChange::Residency(value), cx);
                            })),
                    )
                    .child(caption(detail).px_2())
            }));
        let model = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(format!("Model: {}", model_name(&selection.asr)))
            .child(
                quiet("dictation-model-library", "Change in Local models").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.navigate(Area::Settings(SettingsTab::Models), cx);
                    },
                )),
            );
        settings_group(
            title,
            description,
            settings_panel().child(model).child(group),
        )
    }

    fn model_card(&self, m: &ModelInfo, cx: &mut Context<Self>) -> Div {
        let roles = selected_roles(m);
        let matching = m.detail["provides_voice_embeddings"] == true;
        let (status, color) = if m.verified {
            ("Ready offline", SUCCESS)
        } else if m.installed {
            ("Needs verification", WARNING)
        } else if !roles.is_empty() {
            ("Download required", WARNING)
        } else {
            ("Not downloaded", MUTED)
        };
        let size = m
            .bytes
            .map(|b| format!("{:.0} MB", b as f64 / 1_000_000.))
            .unwrap_or("Size not specified".into());
        let mut actions = div().flex().flex_wrap().gap_2();
        let busy = self.busy();
        if !m.installed {
            let id = m.id.clone();
            actions = actions.child(
                primary(format!("install-{id}"), "Download")
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let service = this.models.clone();
                        let id = id.clone();
                        this.task(
                            "Downloading local model",
                            async move {
                                service.install(&id).await?;
                                Ok(Update::Models(service.list().await?))
                            },
                            cx,
                        );
                    })),
            );
        } else {
            if m.verified && m.category != "embedding" && m.detail["selected"] != true {
                let action = if m.category == "asr" {
                    "Use for dictation"
                } else {
                    "Use for speaker detection"
                };
                let change = ModelChange::Primary(m.id.clone());
                actions = actions.child(
                    primary(format!("select-{}", m.id), action)
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change_models(change.clone(), cx);
                        })),
                );
            }
            let explicit = self
                .model_selection
                .as_ref()
                .is_some_and(|s| s.meeting_asr.as_ref() == Some(&m.id));
            if m.verified && m.category == "asr" && !explicit {
                let change = ModelChange::Meeting(Some(m.id.clone()));
                actions = actions.child(
                    button(format!("meeting-{}", m.id), "Use for meetings")
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.change_models(change.clone(), cx);
                        })),
                );
            }
            if m.verified && matching && m.detail["selected_for_embeddings"] != true {
                let id = m.id.clone();
                actions = actions.child(
                    button(format!("embedding-{id}"), "Use for voice matching")
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let service = this.models.clone();
                            let id = id.clone();
                            this.task(
                                "Selecting voice matching model",
                                async move {
                                    service.select_embedding(&id).await?;
                                    Ok(Update::Models(service.list().await?))
                                },
                                cx,
                            );
                        })),
                );
            }
            let id = m.id.clone();
            actions = actions.child(
                button(format!("verify-{id}"), "Verify files")
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let service = this.models.clone();
                        let id = id.clone();
                        this.task(
                            "Verifying model files",
                            async move {
                                service.verify(&id).await?;
                                Ok(Update::Models(service.list().await?))
                            },
                            cx,
                        );
                    })),
            );
            let id = m.id.clone();
            actions = actions.child(
                danger(format!("remove-model-{id}"), "Remove…")
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_action = Some(shell::ConfirmAction::RemoveModel(id.clone()));
                        cx.notify();
                    })),
            );
        }
        settings_panel()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(model_name(&m.id).to_owned()),
                    )
                    .child(caption(size))
                    .child(pill(status, color)),
            )
            .when(!roles.is_empty(), |card| {
                card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(caption("Selected for"))
                        .children(roles.into_iter().map(|role| pill(role, ACCENT))),
                )
            })
            .child(caption(tradeoff(&m.id)))
            .when(self.show_status_details, |card| {
                card.child(caption(format!("Revision {} · {}", m.revision, m.license)))
            })
            .child(actions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn catalog_explains_every_model_and_distinguishes_selected_roles() {
        let root = tempfile::tempdir().unwrap();
        let service = ModelService::new(Arc::new(ModelFiles::new(root.path().to_owned())));
        let models = service.list().await.unwrap();
        for model in &models {
            assert!(!tradeoff(&model.id).is_empty(), "{}", model.id);
            assert!(matches!(model.category.as_str(), "asr" | "diarization" | "embedding"));
            assert!(!model.installed);
        }
        let get = |id: &str| models.iter().find(|m| m.id == id).unwrap();
        assert_eq!(
            selected_roles(get("whisper-base.en")),
            ["Dictation", "Meetings"]
        );
        let mut meetings = get("whisper-small.en").clone();
        meetings.detail["selected_for_meetings"] = serde_json::json!(true);
        assert_eq!(selected_roles(&meetings), ["Meetings"]);
        assert!(selected_roles(get("parakeet-tdt-0.6b-v3")).is_empty());
        assert_eq!(
            selected_roles(get("nemotron3-fast128")),
            ["Speaker detection"]
        );
        let mut redimnet = get("redimnet2-b2").clone();
        assert_eq!(redimnet.category, "embedding");
        assert!(selected_roles(&redimnet).is_empty());
        redimnet.detail["selected_for_embeddings"] = serde_json::json!(true);
        assert_eq!(selected_roles(&redimnet), ["Voice matching"]);
        let mut community = get("speakrs-community-1-coreml").clone();
        assert_eq!(selected_roles(&community), ["Voice matching"]);
        community.detail["selected"] = serde_json::json!(true);
        assert_eq!(
            selected_roles(&community),
            ["Speaker detection", "Voice matching"]
        );
    }

    #[tokio::test]
    async fn meeting_options_follow_by_default_and_keep_an_unready_choice_visible() {
        let root = tempfile::tempdir().unwrap();
        let service = ModelService::new(Arc::new(ModelFiles::new(root.path().to_owned())));
        let mut models = service.list().await.unwrap();
        let mut selection = service.selection().await.unwrap();
        let summary = |options: Vec<MeetingOption>| {
            options
                .into_iter()
                .map(|o| (o.id, o.available, o.checked))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            summary(meeting_options(&selection, &models)),
            [(None, true, true)]
        );
        models
            .iter_mut()
            .find(|m| m.id == "whisper-base.en")
            .unwrap()
            .verified = true;
        selection.meeting_asr = Some("whisper-small.en".into());
        assert_eq!(
            summary(meeting_options(&selection, &models)),
            [
                (None, true, false),
                (Some("whisper-base.en".into()), true, false),
                (Some("whisper-small.en".into()), false, true),
            ]
        );
    }
}
