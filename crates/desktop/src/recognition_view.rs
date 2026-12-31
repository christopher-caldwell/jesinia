//! Opting future meetings into speaker name suggestions, in Recording settings.
//! Suggestions are off until the user turns them on. Nothing here chooses a
//! model or a name.
use super::*;
use crate::availability::Blocker;
use jesinia_application::{
    analysis::RecognitionConfig,
    settings::{
        EnableMeetingRecognitionInput, MeetingRecognitionSettingsService, MeetingRecognitionStatus,
    },
    speakers::REDIMNET2_B2,
};
use jesinia_domain::recognition::{AnalysisModel, MatchPolicy, SuggestionStrictness};

/// How the matching values are chosen in the setup form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Named(SuggestionStrictness),
    Custom,
}

pub(super) struct View {
    service: Arc<MeetingRecognitionSettingsService>,
    /// The last read. It describes one preference revision only.
    status: Option<MeetingRecognitionStatus>,
    read_error: Option<String>,
    error: Option<String>,
    checking: bool,
    /// Something changed while a check was running.
    recheck: bool,
    /// Picked in this window, per model. Otherwise the saved values decide.
    chosen: Vec<(AnalysisModel, Choice)>,
    /// The model and revision the field text belongs to.
    owner: Option<AnalysisModel>,
    /// Field text set aside while another model is selected.
    drafts: Vec<(AnalysisModel, [String; 4])>,
    score: Entity<InputState>,
    margin: Entity<InputState>,
    recordings: Entity<InputState>,
    floor: Entity<InputState>,
}

impl View {
    pub(super) fn new(
        service: Arc<MeetingRecognitionSettingsService>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| {
                let mut state = InputState::new(window, cx);
                state.set_placeholder(placeholder, window, cx);
                state
            })
        };
        Self {
            service,
            status: None,
            read_error: None,
            error: None,
            checking: false,
            recheck: false,
            chosen: Vec::new(),
            owner: None,
            drafts: Vec::new(),
            score: input("-1 to 1"),
            margin: input("0 to 2"),
            recordings: input("Count"),
            floor: input("Optional"),
        }
    }

    #[cfg(test)]
    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Stands in for a voice model update, which fixtures can't install.
    #[cfg(test)]
    pub(super) fn pretend_revision(&mut self, revision: &str) {
        if let Some(status) = &mut self.status {
            status.selected.model.revision = revision.into();
        }
    }

    #[cfg(test)]
    pub(super) fn fields(&self) -> [Entity<InputState>; 4] {
        [&self.score, &self.margin, &self.recordings, &self.floor].map(Clone::clone)
    }
}

/// The explicit values as typed, or what is still wrong with them.
fn chosen_values(
    model: &str,
    score: &str,
    margin: &str,
    recordings: &str,
    floor: &str,
) -> Result<(MatchPolicy, Option<f64>), String> {
    let number = |text: &str, low: f64, high: f64| {
        text.trim()
            .parse::<f64>()
            .ok()
            .filter(|value| (low..=high).contains(value))
    };
    let minimum_score =
        number(score, -1., 1.).ok_or("Enter a minimum similarity from -1 to 1.".to_owned())?;
    let minimum_margin =
        number(margin, 0., 2.).ok_or("Enter a minimum separation from 0 to 2.".to_owned())?;
    let fewest = if model == REDIMNET2_B2 { 2 } else { 1 };
    let minimum_examples = recordings
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|count| *count >= fewest)
        .ok_or(format!(
            "Enter the recordings needed per person: a whole number, {fewest} or more."
        ))?;
    let single = if floor.trim().is_empty() {
        None
    } else {
        Some(number(floor, minimum_score, 1.).ok_or(
            "Leave the one-person minimum empty, or enter a number from the minimum similarity to 1."
                .to_owned(),
        )?)
    };
    Ok((
        MatchPolicy {
            minimum_score,
            minimum_margin,
            minimum_examples,
        },
        single,
    ))
}

/// Name and consequence, in plain words.
fn describe(choice: Choice) -> (&'static str, &'static str, &'static str) {
    match choice {
        Choice::Named(SuggestionStrictness::Cautious) => (
            "recognition-strictness-cautious",
            "Cautious",
            "Suggests a name only for a close match. Expect fewer suggestions and more speakers left unnamed. It can still be wrong.",
        ),
        Choice::Named(SuggestionStrictness::Balanced) => (
            "recognition-strictness-balanced",
            "Balanced",
            "Suggests names more often than Cautious, with more risk of a wrong name.",
        ),
        Choice::Named(SuggestionStrictness::Frequent) => (
            "recognition-strictness-frequent",
            "More suggestions",
            "Suggests names most often. Expect more wrong names, including for people you haven’t verified.",
        ),
        Choice::Custom => (
            "recognition-strictness-custom",
            "Custom",
            "Set the matching numbers yourself.",
        ),
    }
}

fn field_texts(saved: &RecognitionConfig) -> [String; 4] {
    [
        saved.policy.minimum_score.to_string(),
        saved.policy.minimum_margin.to_string(),
        saved.policy.minimum_examples.to_string(),
        saved
            .single_candidate_minimum_score
            .map(|score| score.to_string())
            .unwrap_or_default(),
    ]
}

fn values_text(policy: &MatchPolicy, single: Option<f64>) -> String {
    let single = single.map_or_else(|| "none".into(), |score| score.to_string());
    format!(
        "Minimum similarity {} · minimum separation {} · recordings per person {} · one-person minimum {single}",
        policy.minimum_score, policy.minimum_margin, policy.minimum_examples
    )
}

impl Workbench {
    /// Saved custom values, only for the very model they were chosen for.
    fn custom_recognition_for(&self, model: &AnalysisModel) -> Option<&RecognitionConfig> {
        self.audio_preferences
            .custom_recognition
            .iter()
            .find(|saved| saved.embedding == *model)
    }

    fn recognition_choice(&self, model: &AnalysisModel) -> Choice {
        if let Some((_, chosen)) = self.recognition.chosen.iter().find(|(m, _)| m == model) {
            return *chosen;
        }
        let last = self
            .audio_preferences
            .last_recognition
            .iter()
            .find(|saved| saved.embedding == *model);
        let named = match last {
            Some(saved) => SuggestionStrictness::of(saved),
            None => Some(SuggestionStrictness::default()),
        };
        named
            .filter(|choice| choice.rules(&model.id).is_some())
            .map_or(Choice::Custom, Choice::Named)
    }

    fn recognition_field_inputs(&self) -> [&Entity<InputState>; 4] {
        [
            &self.recognition.score,
            &self.recognition.margin,
            &self.recognition.recordings,
            &self.recognition.floor,
        ]
    }

    fn recognition_field_texts(&self, cx: &App) -> [String; 4] {
        self.recognition_field_inputs()
            .map(|input| input.read(cx).value().to_string())
    }

    /// Makes the field text belong to the selected model and revision, setting
    /// aside the previous model's text and restoring this one's.
    pub(super) fn sync_recognition_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(active) = &self.audio_preferences.meeting_recognition {
            // What is in use replaces any draft once it is turned off.
            let active = &active.embedding;
            self.recognition.drafts.retain(|(model, _)| model != active);
            self.recognition.chosen.retain(|(model, _)| model != active);
            self.recognition.owner = None;
            return;
        }
        let Some(model) = self
            .recognition_status()
            .map(|status| status.selected.model.clone())
        else {
            return;
        };
        if self.recognition.owner.as_ref() == Some(&model) {
            return;
        }
        let shown = self.recognition_field_texts(cx);
        if let Some(previous) = self.recognition.owner.replace(model.clone()) {
            self.recognition.drafts.retain(|(m, _)| *m != previous);
            self.recognition.drafts.push((previous, shown));
        }
        let values = self
            .recognition
            .drafts
            .iter()
            .find(|(m, _)| *m == model)
            .map(|(_, draft)| draft.clone())
            .or_else(|| self.custom_recognition_for(&model).map(field_texts))
            .unwrap_or_default();
        for (input, value) in self.recognition_field_inputs().into_iter().zip(values) {
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
    }

    fn choose_recognition(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let Some(model) = self
            .recognition_status()
            .map(|status| status.selected.model.clone())
        else {
            return;
        };
        self.recognition.chosen.retain(|(m, _)| *m != model);
        self.recognition.chosen.push((model, choice));
        cx.notify();
    }

    /// The status, only while it describes the preferences on screen.
    fn recognition_status(&self) -> Option<&MeetingRecognitionStatus> {
        self.recognition
            .status
            .as_ref()
            .filter(|status| status.preferences.revision == self.audio_preferences.revision)
    }

    /// Rereads the status where it is shown or where recognition is on.
    pub(super) fn recognition_outdated(&mut self, cx: &mut Context<Self>) {
        if self.area == Area::Settings(SettingsTab::Recording)
            || self.audio_preferences.meeting_recognition.is_some()
        {
            self.refresh_recognition(cx);
        }
    }

    fn refresh_recognition(&mut self, cx: &mut Context<Self>) {
        if self.update_installing {
            return;
        }
        if self.recognition.checking {
            self.recognition.recheck = true;
            return;
        }
        self.recognition.checking = true;
        let service = self.recognition.service.clone();
        self.quiet_task(
            async move {
                Ok(Update::RecognitionStatus(
                    service
                        .status()
                        .await
                        .map(Box::new)
                        .map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    pub(super) fn receive_recognition_status(
        &mut self,
        result: Result<Box<MeetingRecognitionStatus>, String>,
        cx: &mut Context<Self>,
    ) {
        self.recognition.checking = false;
        let mut again = std::mem::take(&mut self.recognition.recheck);
        match result {
            Ok(status) => {
                self.recognition.read_error = None;
                let revision = status.preferences.revision;
                if revision > self.audio_preferences.revision {
                    // Saved elsewhere. Show it rather than a form that would be refused.
                    if !self.capture_setup.saving && self.capture_stop.is_none() {
                        self.audio_preferences = status.preferences.clone();
                    }
                } else if revision < self.audio_preferences.revision {
                    again = true;
                }
                self.recognition.status = Some(*status);
            }
            Err(error) => {
                self.recognition.status = None;
                self.recognition.read_error = Some(error);
            }
        }
        if again {
            self.refresh_recognition(cx);
        }
        cx.notify();
    }

    fn recognition_values(
        &self,
        model: &AnalysisModel,
        cx: &App,
    ) -> Result<(MatchPolicy, Option<f64>), String> {
        if let Choice::Named(choice) = self.recognition_choice(model) {
            return choice
                .rules(&model.id)
                .map(|(policy, single)| (policy, Some(single)))
                .ok_or_else(|| "This voice model has no preset values. Choose Custom.".into());
        }
        // Text belonging to another model or revision never counts here.
        let fields = if self.recognition.owner.as_ref() == Some(model) {
            self.recognition_field_texts(cx)
        } else {
            Default::default()
        };
        // Untouched fields stand for the saved values shown above them.
        if fields.iter().all(|field| field.trim().is_empty())
            && let Some(saved) = self.custom_recognition_for(model)
        {
            return Ok((saved.policy.clone(), saved.single_candidate_minimum_score));
        }
        let [score, margin, recordings, floor] = &fields;
        chosen_values(&model.id, score, margin, recordings, floor)
    }

    fn enable_recognition_blocker(&self, cx: &App) -> Option<Blocker> {
        if let Some(blocker) = self
            .shutdown_blocker()
            .or_else(|| self.recording_settings_blocker())
        {
            return Some(blocker);
        }
        if !self.audio_preferences.analyze_meetings_after_stop {
            return Some(Blocker::RecognitionNeedsSpeakers);
        }
        if self.recognition.read_error.is_some() {
            return Some(Blocker::VoiceModelCheckFailed);
        }
        let Some(status) = self.recognition_status() else {
            return Some(Blocker::CheckingVoiceModel);
        };
        if !status.selected.ready {
            return Some(Blocker::VoiceModelNotReady);
        }
        self.recognition_values(&status.selected.model, cx)
            .is_err()
            .then_some(Blocker::IncompleteThresholds)
    }

    /// A saved choice that would make the next meeting fail to start.
    pub(super) fn saved_recognition_blocker(&self) -> Option<Blocker> {
        self.audio_preferences.meeting_recognition.as_ref()?;
        (self.recognition_status()?.saved_ready == Some(false))
            .then_some(Blocker::SavedVoiceModelUnavailable)
    }

    fn enable_recognition(&mut self, cx: &mut Context<Self>) {
        if self.enable_recognition_blocker(cx).is_some() {
            return;
        }
        let Some(status) = self.recognition_status() else {
            return;
        };
        let shown_model = status.selected.model.clone();
        let Ok((policy, single_candidate_minimum_score)) =
            self.recognition_values(&shown_model, cx)
        else {
            return;
        };
        let input = EnableMeetingRecognitionInput {
            shown_revision: self.audio_preferences.revision,
            shown_model,
            policy,
            single_candidate_minimum_score,
        };
        let service = self.recognition.service.clone();
        let settings = self.audio_settings.clone();
        self.change_recognition(
            async move {
                match service.enable(input).await {
                    Ok(saved) => Ok(saved),
                    Err(error) => Err((error.to_string(), settings.get().await.ok())),
                }
            },
            cx,
        );
    }

    fn disable_recognition(&mut self, cx: &mut Context<Self>) {
        if self.recording_settings_blocker().is_some() {
            return;
        }
        let service = self.recognition.service.clone();
        let settings = self.audio_settings.clone();
        self.change_recognition(
            async move {
                match service.disable().await {
                    Ok(saved) => Ok(saved),
                    Err(error) => Err((error.to_string(), settings.get().await.ok())),
                }
            },
            cx,
        );
    }

    fn change_recognition(
        &mut self,
        change: impl Future<Output = Result<AudioPreferences, (String, Option<AudioPreferences>)>>
        + Send
        + 'static,
        cx: &mut Context<Self>,
    ) {
        self.capture_setup.saving = true;
        self.recognition.error = None;
        self.task(
            "Saving recording settings",
            async move { Ok(Update::RecognitionSaved(change.await)) },
            cx,
        );
    }

    pub(super) fn receive_recognition_saved(
        &mut self,
        result: Result<AudioPreferences, (String, Option<AudioPreferences>)>,
        cx: &mut Context<Self>,
    ) {
        self.capture_setup.saving = false;
        match result {
            Ok(saved) => self.audio_preferences = saved,
            Err((error, latest)) => {
                if let Some(latest) = latest {
                    self.audio_preferences = latest;
                }
                self.recognition.error = Some(error);
            }
        }
        // A refused change may mean the model moved, so always read again.
        self.refresh_recognition(cx);
        cx.notify();
    }

    pub(super) fn subscribe_recognition_fields(&mut self, cx: &mut Context<Self>) {
        for input in [
            &self.recognition.score,
            &self.recognition.margin,
            &self.recognition.recordings,
            &self.recognition.floor,
        ] {
            cx.subscribe(input, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }
    }

    pub(super) fn recognition_settings(&self, cx: &mut Context<Self>) -> Div {
        let saved = self.audio_preferences.meeting_recognition.as_ref();
        let mut panel = settings_panel().child(
            div()
                .debug_selector({
                    let on = saved.is_some();
                    move || {
                        if on {
                            "recognition-on"
                        } else {
                            "recognition-off"
                        }
                        .into()
                    }
                })
                .child(label(if saved.is_some() {
                    "On for new meetings"
                } else {
                    "Off"
                })),
        );
        panel = match saved {
            Some(saved) => self.enabled_recognition(panel, saved, cx),
            None => self.recognition_setup(panel, cx),
        };
        if let Some(error) = &self.recognition.read_error {
            panel = panel
                .child(inline_error(
                    "Couldn’t check the voice model",
                    error.clone(),
                ))
                .child(
                    button("recognition-recheck", "Check again")
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_recognition(cx)))
                        .self_start(),
                );
        }
        if let Some(error) = &self.recognition.error {
            panel = panel.child(div().debug_selector(|| "recognition-error".into()).child(
                inline_error("Couldn’t change speaker name suggestions", error.clone()),
            ));
        }
        settings_group(
            "Speaker name suggestions",
            "For new meetings, Jesinia can compare each speaker with voices you verified and suggest a name for you to review. It never assigns a name. Meetings already recorded keep the choice they were recorded with.",
            panel,
        )
    }

    fn enabled_recognition(
        &self,
        panel: Div,
        saved: &RecognitionConfig,
        cx: &mut Context<Self>,
    ) -> Div {
        let choice = SuggestionStrictness::of(saved).map_or(Choice::Custom, Choice::Named);
        let (_, name, consequence) = describe(choice);
        let needed = saved.policy.minimum_examples;
        let recordings = if needed == 1 {
            "recording"
        } else {
            "recordings"
        };
        panel
            .child(supporting(format!(
                "Voice model: {}",
                model_label(&saved.embedding.id, &saved.embedding.revision)
            )))
            .child(label(name))
            .child(supporting(consequence))
            .child(
                div()
                    .debug_selector(move || format!("recognition-needs-{needed}"))
                    .child(supporting(format!(
                        "A person’s name can be suggested only after you have verified their voice in at least {needed} different earlier {recordings}."
                    ))),
            )
            // Raw scores belong to the setup the user tuned by number.
            .when(choice == Choice::Custom, |panel| {
                panel.child(
                    div()
                        .debug_selector(|| "recognition-values".into())
                        .child(caption(values_text(
                            &saved.policy,
                            saved.single_candidate_minimum_score,
                        ))),
                )
            })
            .when_some(self.saved_recognition_blocker(), |panel, blocker| {
                panel
                    .child(status_tag(blocker.reason(), WARNING))
                    .child(supporting(blocker.remedy()))
            })
            .child(caption(
                "To change how often names are suggested or the voice model, turn suggestions off and on again. Your values are kept.",
            ))
            .child(
                gated(
                    "recognition-disable",
                    button("recognition-disable", "Turn off suggestions")
                        .on_click(cx.listener(|this, _, _, cx| this.disable_recognition(cx))),
                    self.recording_settings_blocker(),
                )
                .self_start(),
            )
    }

    fn recognition_setup(&self, mut panel: Div, cx: &mut Context<Self>) -> Div {
        let status = self.recognition_status();
        let model = status.map(|status| status.selected.model.clone());
        if !self.audio_preferences.analyze_meetings_after_stop {
            return panel
                .child(supporting(
                    "Suggestions need speakers to be identified. Choose Transcribe and identify speakers under After recording.",
                ))
                .child(self.enable_recognition_button(cx));
        }
        if let Some(status) = status {
            let shown = model_label(&status.selected.model.id, &status.selected.model.revision);
            panel = panel.child(supporting(format!("Voice model: {shown}")));
            if !status.selected.ready {
                panel = panel
                    .child(status_tag("Voice model not ready", WARNING))
                    .child(supporting(
                        "Download or verify it under Local models, or select another model there for voice examples. Nothing is downloaded from here.",
                    ))
                    .child(
                        quiet("recognition-models", "Local models")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.navigate(Area::Settings(SettingsTab::Models), cx);
                            }))
                            .self_start(),
                    );
            }
        }
        panel = panel.child(supporting(
            "A name can be suggested only for someone whose voice you verified in Speakers, usually in two or more separate recordings. Only clips of 3 seconds or more from the same kind of source (microphone or system audio) count, never from the meeting being analyzed.",
        ));
        let Some(model) = model else {
            return panel.child(self.enable_recognition_button(cx));
        };
        let selected = self.recognition_choice(&model);
        let choices = SuggestionStrictness::ALL
            .into_iter()
            .filter(|choice| choice.rules(&model.id).is_some())
            .map(Choice::Named)
            .chain([Choice::Custom]);
        panel = panel
            .child(label("How often to suggest names"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(choices.map(|option| {
                        let (id, name, _) = describe(option);
                        choice(id, name, option == selected)
                            .debug_selector(move || id.into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.choose_recognition(option, cx)
                            }))
                    })),
            )
            .child(supporting(describe(selected).2));
        if selected == Choice::Custom {
            panel = self.custom_recognition_fields(panel, &model);
        }
        if let Err(problem) = self.recognition_values(&model, cx) {
            panel = panel.child(
                div()
                    .debug_selector(|| "recognition-problem".into())
                    .child(caption(problem).text_color(rgb(WARNING))),
            );
        }
        panel.child(self.enable_recognition_button(cx))
    }

    fn custom_recognition_fields(&self, mut panel: Div, model: &AnalysisModel) -> Div {
        let stack = self.group_width < px(640.);
        let row = |title: &'static str, help: &'static str, input: &Entity<InputState>| {
            setting_row(title, Some(help.into()), field(input).w(px(120.)), stack)
        };
        let fewest = if model.id == REDIMNET2_B2 {
            "at least 2"
        } else {
            "at least 1"
        };
        if let Some(saved) = self.custom_recognition_for(model) {
            panel = panel.child(div().debug_selector(|| "recognition-saved".into()).child(
                supporting(format!(
                    "Your saved values, used while all four fields are empty: {}",
                    values_text(&saved.policy, saved.single_candidate_minimum_score)
                )),
            ));
        }
        // Flat rows inside the settings panel, without a card of their own.
        panel
            .child(
                div()
                    .debug_selector(|| "recognition-score-note".into())
                    .child(caption(
                        "Similarity is a model score, not a probability. These numbers haven’t been calibrated for your voices.",
                    )),
            )
            .child(supporting(format!(
                "Each recording counts once, and this model needs {fewest} per person."
            )))
            .child(
                hairlines(
                    div(),
                    [
                        row(
                            "Minimum similarity",
                            "A lower score is never suggested.",
                            &self.recognition.score,
                        ),
                        row(
                            "Minimum separation",
                            "How far the best person must be ahead of the next one.",
                            &self.recognition.margin,
                        ),
                        row(
                            "Recordings per person",
                            "Separate verified recordings needed before someone can be suggested.",
                            &self.recognition.recordings,
                        ),
                        row(
                            "One-person minimum",
                            "Used when fewer than two people have enough recordings, so there is nobody to be ahead of. Left empty, nobody is suggested then.",
                            &self.recognition.floor,
                        ),
                    ],
                )
                .debug_selector(|| "recognition-fields".into()),
            )
    }

    fn enable_recognition_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        gated(
            "recognition-enable",
            button("recognition-enable", "Turn on suggestions")
                .on_click(cx.listener(|this, _, _, cx| this.enable_recognition(cx))),
            self.enable_recognition_blocker(cx),
        )
        .self_start()
    }
}

/// Enough of the pinned revision to tell two apart.
fn model_label(id: &str, revision: &str) -> String {
    let short: String = revision.chars().take(12).collect();
    format!("{id} · revision {short}")
}

#[cfg(test)]
mod tests {
    use super::chosen_values;

    #[test]
    fn typed_thresholds_are_explicit_and_bounded() {
        let problem = |model: &str, values: [&str; 4]| {
            chosen_values(model, values[0], values[1], values[2], values[3]).err()
        };
        assert!(
            problem("m", ["", "", "", ""])
                .unwrap()
                .contains("similarity")
        );
        for score in ["NaN", "1.1", "-2", "x"] {
            assert!(problem("m", [score, "0.1", "1", ""]).is_some(), "{score}");
        }
        assert!(problem("m", ["0.5", "-0.1", "1", ""]).is_some());
        assert!(problem("m", ["0.5", "0.1", "0", ""]).is_some());
        assert!(problem("m", ["0.5", "0.1", "1.5", ""]).is_some());
        assert!(problem("m", ["0.5", "0.1", "1", "0.4"]).is_some());
        assert!(problem("redimnet2-b2", ["0.5", "0.1", "1", ""]).is_some());
        let (policy, floor) = chosen_values("m", " 0.5 ", "0", "1", " ").unwrap();
        assert_eq!((policy.minimum_score, policy.minimum_examples), (0.5, 1));
        assert_eq!(floor, None);
        assert_eq!(
            chosen_values("redimnet2-b2", "0.5", "0.1", "2", "0.5")
                .unwrap()
                .1,
            Some(0.5)
        );
    }
}
