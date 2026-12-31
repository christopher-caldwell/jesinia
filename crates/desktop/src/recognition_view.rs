//! Opting future meetings into speaker name suggestions, in Recording settings.
//! Nothing here chooses a threshold, a model or a name.
use super::*;
use crate::availability::Blocker;
use jesinia_application::{
    analysis::RecognitionConfig,
    settings::{
        EnableMeetingRecognitionInput, MeetingRecognitionSettingsService, MeetingRecognitionStatus,
    },
    speakers::REDIMNET2_B2,
};
use jesinia_domain::recognition::MatchPolicy;

pub(super) struct View {
    service: Arc<MeetingRecognitionSettingsService>,
    /// The last read. It describes one preference revision only.
    status: Option<MeetingRecognitionStatus>,
    read_error: Option<String>,
    error: Option<String>,
    checking: bool,
    /// Something changed while a check was running.
    recheck: bool,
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

impl Workbench {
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
        model: &str,
        cx: &App,
    ) -> Result<(MatchPolicy, Option<f64>), String> {
        let text = |input: &Entity<InputState>| input.read(cx).value().to_string();
        chosen_values(
            model,
            &text(&self.recognition.score),
            &text(&self.recognition.margin),
            &text(&self.recognition.recordings),
            &text(&self.recognition.floor),
        )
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
        self.recognition_values(&status.selected.model.id, cx)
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
            self.recognition_values(&shown_model.id, cx)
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
        let policy = &saved.policy;
        let single = saved.single_candidate_minimum_score.map_or_else(
            || "none, so nothing is suggested when only one person has enough recordings".into(),
            |score| score.to_string(),
        );
        panel
            .child(supporting(format!(
                "Voice model: {}",
                model_label(&saved.embedding.id, &saved.embedding.revision)
            )))
            .child(supporting(format!(
                "Minimum similarity {} · minimum separation {} · recordings per person {}",
                policy.minimum_score, policy.minimum_margin, policy.minimum_examples
            )))
            .child(supporting(format!("One-person minimum: {single}")))
            .when_some(self.saved_recognition_blocker(), |panel, blocker| {
                panel
                    .child(status_tag(blocker.reason(), WARNING))
                    .child(supporting(blocker.remedy()))
            })
            .child(caption(
                "To change these values or the voice model, turn suggestions off and on again.",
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
        let model = status.map(|status| status.selected.model.id.clone());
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
        let fewest = if model.as_deref() == Some(REDIMNET2_B2) {
            "at least 2"
        } else {
            "at least 1"
        };
        let stack = self.group_width < px(640.);
        let row = |title: &'static str, help: &'static str, input: &Entity<InputState>| {
            setting_row(title, Some(help.into()), field(input).w(px(120.)), stack)
        };
        panel = panel
            .child(supporting(format!(
                "A voice counts only if you verified it, it lasts 3 seconds or more, it comes from the same kind of source (microphone or system audio) and the same voice model, and it isn’t from the meeting being analyzed. Each recording counts once, and this model needs {fewest} per person."
            )))
            .child(label("Matching thresholds (advanced)"))
            .child(supporting(
                "Jesinia has no recommended values. Similarity is a model score, not a probability, and no value has been calibrated for your voices.",
            ))
            .child(group([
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
            ]));
        if let Some(model) = &model
            && let Err(problem) = self.recognition_values(model, cx)
        {
            panel = panel.child(
                div()
                    .debug_selector(|| "recognition-problem".into())
                    .child(caption(problem).text_color(rgb(WARNING))),
            );
        }
        panel.child(self.enable_recognition_button(cx))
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
