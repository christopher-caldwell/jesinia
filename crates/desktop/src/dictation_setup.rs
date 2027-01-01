//! What dictation still needs, and the inline setup that offers it. The same
//! decisions disable `Enable dictation` in the window and the status menu.
//! Checks only read state: nothing is requested, granted or downloaded unless
//! the person presses a control.
use super::*;
use crate::settings_view::{SettingsTab, shortcut_label};

/// macOS's `AVAuthorizationStatus` values.
const MICROPHONE_NOT_ASKED: u64 = 0;
const MICROPHONE_ALLOWED: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Permissions {
    microphone: u64,
    accessibility: bool,
    input_monitoring: bool,
}

impl Permissions {
    fn read(value: &serde_json::Value) -> Option<Self> {
        Some(Self {
            microphone: value["microphone_status"].as_u64()?,
            accessibility: value["accessibility"].as_bool()?,
            input_monitoring: value["input_monitoring"].as_bool()?,
        })
    }

    fn microphone_refused(self) -> bool {
        !matches!(self.microphone, MICROPHONE_NOT_ASKED | MICROPHONE_ALLOWED)
    }

    /// The System Settings panes that still need the person's approval.
    fn missing(self) -> Vec<Pane> {
        [
            (self.microphone_refused(), Pane::Microphone),
            (!self.accessibility, Pane::Accessibility),
            (!self.input_monitoring, Pane::InputMonitoring),
        ]
        .into_iter()
        .filter_map(|(missing, pane)| missing.then_some(pane))
        .collect()
    }
}

#[derive(Clone, Copy)]
enum Pane {
    Microphone,
    Accessibility,
    InputMonitoring,
}

impl Pane {
    fn name(self) -> &'static str {
        match self {
            Self::Microphone => "Microphone",
            Self::Accessibility => "Accessibility",
            Self::InputMonitoring => "Input Monitoring",
        }
    }

    fn purpose(self) -> &'static str {
        match self {
            Self::Microphone => "Lets Jesinia hear what you dictate.",
            Self::Accessibility => "Lets Jesinia insert the text where you are typing.",
            Self::InputMonitoring => "Lets Jesinia notice your hold key.",
        }
    }

    fn selector(self) -> &'static str {
        match self {
            Self::Microphone => "setup-open-microphone",
            Self::Accessibility => "setup-open-accessibility",
            Self::InputMonitoring => "setup-open-input-monitoring",
        }
    }

    fn url(self) -> &'static str {
        match self {
            Self::Microphone => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
            }
            Self::Accessibility => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            Self::InputMonitoring => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
            }
        }
    }
}

#[derive(Default)]
pub(super) struct DictationSetup {
    permissions: Option<Result<Permissions, String>>,
    checking: bool,
}

impl Workbench {
    /// Re-reads everything the setup depends on. Safe to call at any time.
    pub(super) fn refresh_dictation_requirements(&mut self, cx: &mut Context<Self>) {
        self.refresh_models(cx);
        if self.dictation_setup.checking || self.update_installing {
            return;
        }
        self.dictation_setup.checking = true;
        // Its own read: it mustn't hold back starting a meeting while it runs.
        let service = self.audio_inspection.clone();
        self.task(
            "Checking dictation requirements",
            async move {
                Ok(Update::DictationRequirements {
                    devices: service.devices().await.map_err(|error| error.to_string()),
                    permissions: service
                        .permissions()
                        .await
                        .map_err(|error| error.to_string()),
                })
            },
            cx,
        );
    }

    pub(super) fn receive_dictation_requirements(
        &mut self,
        devices: Result<serde_json::Value, String>,
        permissions: Result<serde_json::Value, String>,
    ) {
        self.dictation_setup.checking = false;
        self.dictation_setup.permissions = Some(permissions.and_then(|value| {
            Permissions::read(&value).ok_or_else(|| "The answer was incomplete.".into())
        }));
        // A recording-settings refresh already under way will answer itself.
        if !self.capture_setup.refreshing_inputs {
            match devices {
                Ok(devices) => {
                    self.devices = devices;
                    self.capture_setup.input_error = None;
                }
                Err(error) => self.capture_setup.input_error = Some(error),
            }
        }
    }

    pub(super) fn dictation_shortcut_blocker(&self) -> Option<Blocker> {
        if self.shortcuts.is_empty() {
            return Some(Blocker::NoShortcut);
        }
        (!self
            .shortcuts
            .iter()
            .any(|b| b.enabled && !b.key.eq_ignore_ascii_case("escape")))
        .then_some(Blocker::ShortcutsOff)
    }

    /// Dictation prefers the chosen microphone and can use the configured
    /// backup when only it is available, including when no preferred UID was
    /// saved. An input list that hasn't been read blocks nothing; enabling
    /// checks it natively.
    pub(super) fn dictation_microphone_blocker(&self) -> Option<Blocker> {
        let devices = self.devices["devices"]
            .as_array()
            .filter(|_| self.capture_setup.input_error.is_none());
        if devices.is_some_and(Vec::is_empty) {
            return Some(Blocker::NoMicrophoneFound);
        }
        let configured = self.audio_preferences.microphone_uid.is_some()
            || self
                .audio_preferences
                .meeting_backup_microphone_uid
                .is_some();
        if !configured {
            return Some(Blocker::NoMicrophoneChosen);
        }
        let Some(devices) = devices else {
            return None;
        };
        self.audio_preferences
            .dictation_microphone(|uid| {
                devices
                    .iter()
                    .any(|device| device["uid"].as_str() == Some(uid))
            })
            .is_none()
            .then_some(Blocker::DictationMicrophoneUnavailable)
    }

    fn dictation_model(&self) -> Option<&ModelInfo> {
        let selection = self.model_selection.as_ref()?;
        self.model_list
            .iter()
            .find(|model| model.id == selection.asr)
    }

    /// Unknown until the models are read.
    pub(super) fn dictation_model_blocker(&self) -> Option<Blocker> {
        self.dictation_model()
            .filter(|model| !(model.category == "asr" && model.verified))
            .map(|_| Blocker::ModelNotReady)
    }

    fn missing_permissions(&self) -> Vec<Pane> {
        match &self.dictation_setup.permissions {
            Some(Ok(permissions)) => permissions.missing(),
            _ => vec![],
        }
    }

    /// Something is known to be missing, as opposed to dictation being off.
    pub(super) fn dictation_needs_setup(&self) -> bool {
        self.dictation_shortcut_blocker()
            .or_else(|| self.dictation_microphone_blocker())
            .or_else(|| self.dictation_model_blocker())
            .is_some()
            || !self.missing_permissions().is_empty()
    }

    /// Shown above the history while anything is missing or can't be checked.
    pub(super) fn dictation_setup_view(&self, cx: &mut Context<Self>) -> Option<Div> {
        let check_failed = match &self.dictation_setup.permissions {
            Some(Err(error)) => Some(error.clone()),
            _ => None,
        };
        let not_asked = matches!(
            &self.dictation_setup.permissions,
            Some(Ok(permissions)) if permissions.microphone == MICROPHONE_NOT_ASKED
        );
        if !self.dictation_needs_setup() && check_failed.is_none() {
            return not_asked.then(|| {
                div()
                    .debug_selector(|| "setup-microphone-ask".into())
                    .child(supporting(
                        "macOS will ask to use the microphone the first time you dictate.",
                    ))
            });
        }
        let mut steps = vec![];
        if self.dictation_shortcut_blocker().is_some() {
            steps.push(self.setup_shortcut(cx));
        }
        if let Some(blocker) = self.dictation_microphone_blocker() {
            steps.push(self.setup_microphone(blocker, cx));
        }
        if self.dictation_model_blocker().is_some() {
            steps.push(self.setup_model(cx));
        }
        for pane in self.missing_permissions() {
            steps.push(setup_step(
                "setup-permission",
                format!("Allow {}", pane.name()),
                pane.purpose(),
                gated(
                    pane.selector(),
                    button(pane.selector(), "Open System Settings")
                        .accessibility_label(format!("Open {} settings", pane.name()))
                        .on_click(move |_, _, cx| cx.open_url(pane.url())),
                    None,
                )
                .self_start()
                .into_any_element(),
            ));
        }
        if let Some(error) = check_failed {
            let mut detail = div().child(supporting("Choose Check again to retry."));
            if self.show_status_details {
                detail = detail.child(caption(error));
            }
            steps.push(setup_step(
                "setup-check-failed",
                "Couldn’t check permissions".into(),
                "Jesinia can’t tell whether macOS allows dictation.",
                detail.into_any_element(),
            ));
        }
        let checking = (self.dictation_setup.checking || self.capture_setup.refreshing_inputs)
            .then_some(Blocker::CheckingDictationSetup);
        let again = gated(
            "setup-check-again",
            quiet("setup-check-again", "Check again")
                .on_click(cx.listener(|this, _, _, cx| this.refresh_dictation_requirements(cx))),
            checking,
        );
        let footnote = (!self.missing_permissions().is_empty()).then(|| {
            supporting(
                "Turn Jesinia on in System Settings, adding it with + if it isn’t listed. Reopen Jesinia if a change doesn’t take effect.",
            )
        });
        Some(
            div().debug_selector(|| "dictation-setup".into()).child(
                settings_panel()
                    .child(section_header("Set up dictation", again))
                    .child(supporting(
                        "Finish these steps, then choose Enable dictation. Nothing is allowed or downloaded until you choose it.",
                    ))
                    .child(hairlines(div(), steps))
                    .children(footnote),
            ),
        )
    }

    fn setup_shortcut(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.busy_blocker();
        let mut controls = div().flex().flex_wrap().items_center().gap_2();
        for (index, binding) in self
            .shortcuts
            .iter()
            .enumerate()
            .filter(|(_, b)| !b.enabled && !b.key.eq_ignore_ascii_case("escape"))
        {
            let id = binding.id.clone();
            let selector = SharedString::from(format!("setup-turn-on-{index}"));
            controls = controls.child(gated(
                selector.clone(),
                button(selector, format!("Turn on {}", shortcut_label(binding))).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let mut bindings = this.shortcuts.clone();
                        if let Some(binding) = bindings.iter_mut().find(|b| b.id == id) {
                            binding.enabled = true;
                            this.persist_shortcuts(bindings, cx);
                        }
                    }),
                ),
                busy,
            ));
        }
        for (selector, key, name) in [
            ("setup-add-right-control", "right_ctrl", "Right Control"),
            ("setup-add-fn", "fn", "Fn / Globe"),
        ] {
            if !self
                .shortcuts
                .iter()
                .any(|b| b.key.eq_ignore_ascii_case(key))
            {
                controls = controls.child(gated(
                    selector,
                    button(selector, format!("Use {name}")).on_click(
                        cx.listener(move |this, _, _, cx| this.add_shortcut(key, vec![], cx)),
                    ),
                    busy,
                ));
            }
        }
        controls = controls.child(
            quiet("setup-shortcut-settings", "Record another shortcut").on_click(cx.listener(
                |this, _, _, cx| this.navigate(Area::Settings(SettingsTab::Dictation), cx),
            )),
        );
        setup_step(
            "setup-shortcut",
            "Choose a hold key".into(),
            "Hold it while you speak, then release it to insert the text.",
            controls.into_any_element(),
        )
    }

    fn setup_microphone(&self, blocker: Blocker, cx: &mut Context<Self>) -> Div {
        setup_step(
            "setup-microphone",
            "Choose a microphone".into(),
            blocker.reason(),
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(self.microphone_controls(cx))
                .when(blocker == Blocker::DictationMicrophoneUnavailable, |view| {
                    view.child(supporting("Reconnect it, or choose another."))
                })
                .into_any_element(),
        )
    }

    fn setup_model(&self, cx: &mut Context<Self>) -> Div {
        let mut controls = div().flex().flex_col().gap_1();
        if let Some(progress) = self.models.download_progress() {
            controls = controls.child(status_tag(
                format!("Downloading {}", model_name(&progress.model)),
                ACCENT,
            ));
        }
        if let Some(model) = self.dictation_model() {
            controls = controls.child(self.model_card(model, cx));
        }
        setup_step(
            "setup-model",
            "Get the dictation model".into(),
            "Transcription runs on this Mac and needs a downloaded, checked model.",
            controls
                .child(
                    quiet("setup-local-models", "Choose a different model")
                        .self_start()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.navigate(Area::Settings(SettingsTab::Models), cx)
                        })),
                )
                .into_any_element(),
        )
    }
}

fn setup_step(
    selector: &'static str,
    title: String,
    detail: &'static str,
    action: AnyElement,
) -> Div {
    div()
        .debug_selector(move || selector.into())
        .flex()
        .flex_col()
        .gap_2()
        .py_3()
        .child(label(title))
        .child(supporting(detail))
        .child(action)
}
