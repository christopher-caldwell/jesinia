use super::*;
use crate::capture_view::{radio_listener, radio_mark, recording_radio};
use gpui_base::RadioGroup;
use jesinia_application::DictationResidency;

/// A model preference saved from Settings.
#[derive(Clone)]
pub(super) enum ModelChange {
    Primary(String),
    Meeting(Option<String>),
    Residency(DictationResidency),
}

#[derive(Debug, PartialEq)]
struct ModelOption {
    id: Option<String>,
    label: String,
    available: bool,
    checked: bool,
}

/// Following dictation, each ready model, and a saved choice that is not ready.
fn meeting_options(selection: &ModelSelection, models: &[ModelInfo]) -> Vec<ModelOption> {
    let mut options = vec![ModelOption {
        id: None,
        label: format!("Same as dictation ({})", model_name(&selection.asr)),
        available: true,
        checked: selection.meeting_asr.is_none(),
    }];
    for model in models.iter().filter(|m| m.category == "asr") {
        let checked = selection.meeting_asr.as_ref() == Some(&model.id);
        if model.verified || checked {
            options.push(ModelOption {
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

fn picker_options(
    selection: &ModelSelection,
    models: &[ModelInfo],
    meetings: bool,
) -> Vec<ModelOption> {
    let mut options = meeting_options(selection, models);
    options.retain(|o| o.available && (meetings || o.id.is_some()));
    if !meetings {
        for option in &mut options {
            option.checked = option.id.as_ref() == Some(&selection.asr);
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

fn guidance(id: &str) -> (&'static str, &'static str) {
    match id {
        "whisper-base.en" => (
            "For quick English notes. Uses the least memory, but made more errors than Small in our tests.",
            "Choose Base if you keep dictation ready all day or run several demanding apps at once. It used about 160 MiB while idle on our test Mac. For longer drafts where corrections slow you down, try Small or Parakeet.",
        ),
        "whisper-small.en" => (
            "For English drafts and interviews. More accurate than Base in our tests, but slower to return text.",
            "Choose Small when you can wait a little longer for an English transcript. It used about 490 MiB while idle on our test Mac. You can use it just for meetings and keep Base ready for quick dictation.",
        ),
        "parakeet-tdt-0.6b-v3" => (
            "For multilingual meetings and dictation. Fewest errors in our short English test, but the largest download.",
            "Choose Parakeet if you work in several supported languages or often correct short phrases. Across 55 short English clips it missed or changed fewer words than either Whisper model. It also provides word timing for matching speech to speakers. Accuracy varies with language, noise and overlapping voices.",
        ),
        "speakrs-community-1-coreml" => (
            "For frequent meetings on Apple silicon. Finds speaker changes and matches familiar voices faster than the CPU version.",
            "Choose this for both speaker detection and name suggestions if you have room for the larger download. It uses Apple’s Core ML to process the recording. Matching relies on examples you’ve confirmed, and you can review each suggested name.",
        ),
        "speakrs-community-1-cpu" => (
            "A smaller speaker detection download with built-in voice matching.",
            "Choose this if you want speaker labels and voice matching without the larger Core ML download. It runs on the CPU. You can also pair it with Nemotron to suggest names for the speakers Nemotron finds.",
        ),
        "redimnet2-b2" => (
            "Local voice matching for familiar people across meetings.",
            "Use this to compare voices against confirmed clips from separate recordings. Suggestions require examples from at least two other recordings. Previously verified clips can be rebuilt for this model from the Speakers view.",
        ),
        "nemotron3-fast128" => (
            "For conversations with frequent interruptions. Detects overlapping voices in short sections for up to eight speakers.",
            "Choose Fast if you want to see progress sooner while a saved meeting is processed. It labels when people speak, including when they talk over one another. For names, choose a voice matching model.",
        ),
        "nemotron3-offline" => (
            "For longer recorded discussions with up to eight speakers. Analyzes more audio at once, so progress updates take longer.",
            "Choose Offline when you can wait for larger sections to finish after recording. It separates speakers by time. Pair it with a voice matching model to suggest names from confirmed clips.",
        ),
        _ => ("", ""),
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
        let mut view = div().flex().flex_col().gap_6();
        if let Some(progress) = self.models.download_progress() {
            view = view.child(
                settings_panel()
                    .gap_1()
                    .child(status_tag(
                        format!("Downloading {}", model_name(&progress.model)),
                        ACCENT,
                    ))
                    .child(supporting(format!(
                        "File {}/{} · {:.1} / {} MB",
                        progress.file_index,
                        progress.total_files,
                        progress.downloaded_bytes as f64 / 1_000_000.,
                        progress
                            .total_bytes
                            .map(|n| format!("{:.1}", n as f64 / 1_000_000.))
                            .unwrap_or("unknown".into())
                    ))),
            );
        }
        view = view.child(self.model_pickers(cx));
        for (category, title, description) in [
            ("asr", "Transcription models", ""),
            (
                "diarization",
                "Meeting speakers",
                "Speaker detection marks when each person speaks. Voice matching compares speakers with clips you’ve confirmed to suggest names for review.",
            ),
            ("embedding", "Voice matching", ""),
        ] {
            let rows = self
                .model_list
                .iter()
                .filter(|m| m.category == category)
                .map(|model| self.model_card(model, cx))
                .collect::<Vec<_>>();
            view = view.child(settings_group(title, description, group(rows)));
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

    fn model_pickers(&self, cx: &mut Context<Self>) -> Div {
        let Some(selection) = &self.model_selection else {
            return supporting("Reading model choices…");
        };
        let stack = stacked(self.group_width);
        settings_group(
            "Model selection",
            "YouTube uses the Meetings model. Imported audio files use the Dictation model.",
            group([
                setting_row(
                    "Meetings",
                    None,
                    self.model_picker(selection, true, cx),
                    stack,
                ),
                setting_row(
                    "Dictation",
                    None,
                    self.model_picker(selection, false, cx),
                    stack,
                ),
            ]),
        )
    }

    fn model_picker(
        &self,
        selection: &ModelSelection,
        meetings: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (title, id) = if meetings {
            ("Meetings", selection.meeting_asr_id())
        } else {
            ("Dictation", selection.asr.as_str())
        };
        let follows = meetings && selection.meeting_asr.is_none();
        let ready = self.model_list.iter().any(|m| m.id == id && m.verified);
        let name = model_name(id).split(" · ").next().unwrap_or(id);
        let current = match (ready, follows) {
            (true, true) => format!("Same as dictation ({name})"),
            (true, false) => name.to_owned(),
            (false, true) => "Same as dictation (not ready)".to_owned(),
            (false, false) => format!("{name} (not ready)"),
        };
        let selector = if meetings {
            "model-picker-Meetings"
        } else {
            "model-picker-Dictation"
        };
        // Meetings can always follow dictation; dictation needs a ready model.
        let blocker = self.busy_blocker().or_else(|| {
            (!meetings
                && !self
                    .model_list
                    .iter()
                    .any(|m| m.category == "asr" && m.verified))
            .then_some(Blocker::NoReadyModel)
        });
        popup_menu(
            selector,
            picker(selector, title, current),
            blocker,
            cx,
            move |this, _| {
                let Some(selection) = &this.model_selection else {
                    return (vec![], None);
                };
                let options = picker_options(selection, &this.model_list, meetings);
                let selected = options.iter().position(|o| o.checked);
                let items = options
                    .into_iter()
                    .map(|option| (option.id, option.label))
                    .collect();
                (items, selected)
            },
            move |this, id, _, cx| {
                let change = if meetings {
                    ModelChange::Meeting(id)
                } else if let Some(id) = id {
                    ModelChange::Primary(id)
                } else {
                    return;
                };
                this.change_models(change, cx);
            },
        )
    }

    pub(super) fn meeting_model_section(&self, cx: &mut Context<Self>) -> Div {
        let title = "Meeting transcription model";
        let description = "Used for transcripts made after recording. Choosing a model does not turn on transcription or AI notes.";
        let Some(selection) = &self.model_selection else {
            return settings_group(title, description, supporting("Reading model choices…"));
        };
        let options = meeting_options(selection, &self.model_list);
        let count = options.len();
        let unavailable = options.iter().any(|o| o.checked && !o.available);
        let follows_missing = selection.meeting_asr.is_none()
            && !self
                .model_list
                .iter()
                .any(|m| m.id == selection.asr && m.verified);
        let radios = RadioGroup::new("meeting-model")
            .aria_label(title)
            .axis(Axis::Horizontal)
            .flex()
            .flex_wrap()
            .gap_1()
            .children(options.into_iter().enumerate().map(|(index, option)| {
                let change = ModelChange::Meeting(option.id);
                let blocker = (!option.available)
                    .then_some(Blocker::ModelNotReady)
                    .or_else(|| self.busy_blocker());
                let radio = recording_radio(
                    ("meeting-model", index),
                    option.label.clone(),
                    option.checked,
                )
                .set_position(index + 1, count)
                .child(radio_mark(option.checked))
                .child(option.label)
                .on_change(radio_listener(cx, move |this, _, cx| {
                    this.change_models(change.clone(), cx);
                }));
                gated(("meeting-model-gate", index), radio, blocker)
            }));
        let mut rows = vec![div().py_2().child(radios)];
        if unavailable || follows_missing {
            rows.push(
                div()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(status_tag("Model not ready", WARNING))
                    .child(supporting(
                        "Download or verify it, choose another model, or select Save audio only.",
                    )),
            );
        }
        settings_group(title, description, group(rows)).child(
            quiet("meeting-model-library", "Open Local models")
                .self_start()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.navigate(Area::Settings(SettingsTab::Models), cx);
                })),
        )
    }

    pub(super) fn dictation_model_section(&self, cx: &mut Context<Self>) -> Div {
        let title = "Keep dictation model loaded";
        let description = "A loaded model uses memory and does not open the microphone. A different meeting model can put both in memory for a while.";
        let Some(selection) = &self.model_selection else {
            return settings_group(title, description, supporting("Reading model choices…"));
        };
        let choices = [
            DictationResidency::Always,
            DictationResidency::TenMinutes,
            DictationResidency::SaveMemory,
        ];
        let radios = RadioGroup::new("dictation-residency")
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
                    .child(gated(
                        ("dictation-residency-gate", index),
                        recording_radio(("dictation-residency", index), label, checked)
                            .set_position(index + 1, choices.len())
                            .child(radio_mark(checked))
                            .child(label)
                            .on_change(radio_listener(cx, move |this, _, cx| {
                                this.change_models(ModelChange::Residency(value), cx);
                            })),
                        self.busy_blocker(),
                    ))
                    // Lines up with the text beside the radio mark.
                    .child(supporting(detail).pl(px(30.)).pr_2())
            }));
        let model = setting_row(
            "Model",
            Some(model_name(&selection.asr).into()),
            quiet("dictation-model-library", "Change in Local models").on_click(cx.listener(
                |this, _, _, cx| {
                    this.navigate(Area::Settings(SettingsTab::Models), cx);
                },
            )),
            stacked(self.group_width),
        );
        settings_group(
            title,
            description,
            group([model, div().py_2().child(radios)]),
        )
    }

    pub(super) fn model_card(&self, m: &ModelInfo, cx: &mut Context<Self>) -> Div {
        let roles = selected_roles(m);
        let matching = m.detail["provides_voice_embeddings"] == true;
        let expanded = self.expanded_models.contains(&m.id);
        let (summary, detail) = guidance(&m.id);
        let size = m
            .bytes
            .map(|b| format!("{:.0} MB", b as f64 / 1_000_000.))
            .unwrap_or("Size not specified".into());
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        let mut side = div()
            .flex()
            .flex_col()
            .items_end()
            .flex_shrink_0()
            .gap_2()
            .child(supporting(size));
        let blocked = self.busy_blocker();
        if !m.installed {
            let id = m.id.clone();
            let selector = SharedString::from(format!("install-{id}"));
            side = side.child(gated(
                selector.clone(),
                primary(selector, "Download").on_click(cx.listener(move |this, _, _, cx| {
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
                blocked,
            ));
        } else {
            if m.verified {
                side = side.child(status_tag("Installed", SUCCESS));
            }
            if expanded && m.verified && m.category == "diarization" && m.detail["selected"] != true
            {
                let change = ModelChange::Primary(m.id.clone());
                let selector = SharedString::from(format!("select-{}", m.id));
                actions = actions.child(gated(
                    selector.clone(),
                    button(selector, "Use for speaker detection").on_click(
                        cx.listener(move |this, _, _, cx| this.change_models(change.clone(), cx)),
                    ),
                    blocked,
                ));
            }
            if expanded && m.verified && matching && m.detail["selected_for_embeddings"] != true {
                let id = m.id.clone();
                let selector = SharedString::from(format!("embedding-{id}"));
                actions = actions.child(gated(
                    selector.clone(),
                    button(selector, "Use for voice matching").on_click(cx.listener(
                        move |this, _, _, cx| {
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
                        },
                    )),
                    blocked,
                ));
            }
            let id = m.id.clone();
            let selector = SharedString::from(format!("verify-{id}"));
            let check = button(selector.clone(), "Check download").on_click(cx.listener(
                move |this, _, _, cx| {
                    let service = this.models.clone();
                    let id = id.clone();
                    this.task(
                        "Checking downloaded model",
                        async move {
                            service.verify(&id).await?;
                            Ok(Update::Models(service.list().await?))
                        },
                        cx,
                    );
                },
            ));
            let check = gated(selector, check, blocked);
            if m.verified {
                actions = actions.child(check);
            } else {
                side = side.child(check);
            }
            let id = m.id.clone();
            let selector = SharedString::from(format!("remove-model-{id}"));
            actions = actions.child(gated(
                selector.clone(),
                danger(selector, "Remove…").on_click(cx.listener(move |this, _, _, cx| {
                    this.confirm_action = Some(shell::ConfirmAction::RemoveModel(id.clone()));
                    cx.notify();
                })),
                blocked,
            ));
        }
        let id = m.id.clone();
        let more = quiet(
            format!("details-{id}"),
            if expanded { "Less ▴" } else { "Details ▾" },
        )
        .px_1()
        .text_color(rgb(ACCENT))
        .accessibility_label(format!(
            "{} details for {}",
            if expanded { "Hide" } else { "Show" },
            model_name(&id)
        ))
        .on_click(cx.listener(move |this, _, _, cx| {
            if !this.expanded_models.remove(&id) {
                this.expanded_models.insert(id.clone());
            }
            cx.notify();
        }));
        let title = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child(label(model_name(&m.id).to_owned()))
            .children(
                roles
                    .iter()
                    .map(|role| pill(*role, if m.verified { ACCENT } else { WARNING })),
            )
            .child(more);
        let body = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(title)
            .child(supporting(summary));
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_2()
            .py_3()
            .child(div().flex().gap_4().justify_between().child(body).child(side))
            .when(!m.verified && m.installed, |row| {
                row.child(status_tag("Not verified", WARNING))
                    .child(supporting("Check this download before use. If the check fails, remove the model and download it again."))
            })
            .when(expanded, |row| {
                row.child(div().text_size(px(13.)).line_height(relative(1.45)).child(detail))
                    .when(m.installed, |row| row.child(supporting("Use Check download if the model stops working. It checks for missing or damaged files on this Mac.")))
                    .child(caption(m.license.clone()))
                    .when(self.show_status_details, |row| row.child(caption(format!("Revision {}", m.revision))))
                    .when(m.installed, |row| row.child(actions))
            })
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
            let (summary, detail) = guidance(&model.id);
            assert!(!summary.is_empty() && !detail.is_empty(), "{}", model.id);
            assert!(matches!(
                model.category.as_str(),
                "asr" | "diarization" | "embedding"
            ));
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
        let summary = |options: Vec<ModelOption>| {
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
        let dictation = picker_options(&selection, &models, false);
        assert_eq!(
            summary(dictation),
            [(Some("whisper-base.en".into()), true, true)]
        );
        let follow = picker_options(&selection, &models, true);
        assert!(follow[0].checked && !follow[1].checked);
        selection.meeting_asr = Some(selection.asr.clone());
        let pinned = picker_options(&selection, &models, true);
        assert!(!pinned[0].checked && pinned[1].checked);
        selection.meeting_asr = Some("whisper-small.en".into());
        assert!(
            picker_options(&selection, &models, true)
                .iter()
                .all(|o| !o.checked)
        );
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
