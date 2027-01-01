use super::*;
use jesinia_domain::{
    gestures::Shortcut,
    meeting_assistance::MeetingRoute,
    recognition::{AnalysisModel, MatchPolicy, RecognitionConfig},
};
operation_error!(ListPromptsError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(SavePromptError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{Conflict=>"conflict"});
operation_error!(RevokePromptError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(ListShortcutsError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(SaveShortcutsError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{Conflict=>"conflict"});
operation_error!(TransformTextError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ReadAudioPreferencesError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(SaveAudioPreferencesError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{Stale=>"conflict"});
const STALE_PREFERENCES: &str =
    "Recording settings changed since they were loaded. Reload them and try again";
/// Product wording for per-app dictation rewriting.
pub const DICTATION_REWRITE_DESCRIPTION: &str =
    "Rewrite your dictation in targeted apps using custom instructions";
#[derive(Debug, Clone)]
pub struct TransformTextInput {
    pub bundle_id: String,
    pub raw: String,
    pub dry_run: bool,
}
#[async_trait]
pub trait SettingsQueries: Send + Sync {
    async fn prompts(&self) -> Result<Vec<PromptProfile>, PersistenceError>;
    async fn shortcuts(&self) -> Result<Vec<Shortcut>, PersistenceError>;
    async fn read_audio_preferences(&self) -> Result<AudioPreferences, PersistenceError>;
    /// The already-authorized meeting provider/model, reused only by an
    /// explicitly authorized per-app dictation rewrite.
    async fn configured_rewrite_route(&self) -> Result<Option<MeetingRoute>, PersistenceError>;
}
#[async_trait]
pub trait SettingsWrites: Send + Sync {
    async fn save_prompt(&self, profile: &PromptProfile) -> Result<(), PersistenceError>;
    async fn replace_shortcuts(&self, bindings: &[Shortcut]) -> Result<(), PersistenceError>;
}
#[async_trait]
pub trait TextTransformation: Send + Sync {
    async fn transform(
        &self,
        profile: &PromptProfile,
        raw: &str,
    ) -> Result<String, CapabilityError>;

    /// Rewrite through the configured provider/model instead of a per-app CLI.
    async fn transform_configured(
        &self,
        _route: &MeetingRoute,
        _instructions: &str,
        _raw: &str,
    ) -> Result<String, CapabilityError> {
        Err(CapabilityError::message(
            "Rewriting through the configured provider is unavailable.",
        ))
    }
}

/// Per-app dictation rewrite input from the app picker and instruction field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictationAppInput {
    pub id: Option<String>,
    pub bundle_id: String,
    pub application_name: String,
    pub instructions: String,
    /// Explicit consent to send this app's dictation to the configured provider.
    pub authorized: bool,
    /// The provider and model shown at authorization time. Stored with the
    /// consent so a later meeting destination change cannot redirect dictation.
    pub route: Option<MeetingRoute>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct TransformResult {
    pub raw: String,
    pub enhanced: Option<String>,
    pub route: Option<String>,
    pub profile_id: Option<String>,
    pub failure: Option<String>,
}
pub struct SettingsService {
    queries: Arc<dyn SettingsQueries>,
    writes: Arc<dyn SettingsWrites>,
    transformer: Arc<dyn TextTransformation>,
}
impl SettingsService {
    pub fn new(
        queries: Arc<dyn SettingsQueries>,
        writes: Arc<dyn SettingsWrites>,
        transformer: Arc<dyn TextTransformation>,
    ) -> Self {
        Self {
            queries,
            writes,
            transformer,
        }
    }
    pub async fn prompts(&self) -> Result<Vec<PromptProfile>, ListPromptsError> {
        Ok(self.queries.prompts().await?)
    }
    pub async fn save_prompt(&self, profile: &PromptProfile) -> Result<(), SavePromptError> {
        profile.validate()?;
        self.writes.save_prompt(profile).await?;
        Ok(())
    }
    pub async fn configured_rewrite_route(&self) -> Result<Option<MeetingRoute>, PersistenceError> {
        self.queries.configured_rewrite_route().await
    }
    /// Save one per-app dictation rewrite. The app comes from the platform app
    /// picker; instructions are custom, and the configured provider/model is
    /// reused without exposing per-app CLI fields.
    pub async fn save_dictation_app(
        &self,
        input: DictationAppInput,
    ) -> Result<PromptProfile, SavePromptError> {
        let DictationAppInput {
            id,
            bundle_id,
            application_name,
            instructions,
            authorized,
            route,
        } = input;
        let bundle_id = bundle_id.trim();
        let application_name = application_name.trim();
        if bundle_id.is_empty()
            || application_name.is_empty()
            || bundle_id
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
            || application_name.chars().count() > 200
            || application_name.chars().any(char::is_control)
        {
            return Err(ValidationError(
                "Choose an application before saving its dictation rewrite.".into(),
            )
            .into());
        }
        let id = id.unwrap_or_else(crate::new_id);
        let profiles = self.queries.prompts().await?;
        if profiles
            .iter()
            .any(|profile| profile.id != id && profile.bundle_id == bundle_id)
        {
            return Err(SavePromptError::Conflict(
                "This app already has a dictation rewrite setting. Edit that app instead.".into(),
            ));
        }
        if let Some(route) = &route {
            route.validate()?;
        }
        let authorized_route = if authorized {
            let Some(current) = self.queries.configured_rewrite_route().await? else {
                return Err(ValidationError(
                    "Choose and authorize a provider and model for meeting writing assistance before allowing dictation rewriting.".into(),
                )
                .into());
            };
            let Some(shown) = route else {
                return Err(ValidationError(
                    "Review the meeting provider and model before authorizing dictation rewriting for this app.".into(),
                )
                .into());
            };
            if current != shown {
                return Err(SavePromptError::Conflict(
                    "The meeting writing destination changed. Review the provider and model and authorize this app again.".into(),
                ));
            }
            Some(shown)
        } else {
            route
        };
        let profile = PromptProfile {
            id,
            bundle_id: bundle_id.to_owned(),
            application_name: application_name.to_owned(),
            enabled: authorized,
            prompt: instructions.trim().to_owned(),
            executable: String::new(),
            arguments: vec![],
            route: PromptProfile::CONFIGURED_PROVIDER_ROUTE.into(),
            authorized,
            timeout_seconds: 60,
            authorized_route,
        };
        profile.validate()?;
        self.writes.save_prompt(&profile).await?;
        Ok(profile)
    }
    pub async fn revoke(&self, id: &str) -> Result<PromptProfile, RevokePromptError> {
        let mut profile = self
            .queries
            .prompts()
            .await?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| RevokePromptError::NotFound(id.into()))?;
        profile.authorized = false;
        profile.enabled = false;
        profile.authorized_route = None;
        self.writes.save_prompt(&profile).await?;
        Ok(profile)
    }
    pub async fn shortcuts(&self) -> Result<Vec<Shortcut>, ListShortcutsError> {
        Ok(self.queries.shortcuts().await?)
    }
    pub async fn audio_preferences(&self) -> Result<AudioPreferences, PersistenceError> {
        self.queries.read_audio_preferences().await
    }
    pub async fn save_shortcuts(&self, bindings: &[Shortcut]) -> Result<(), SaveShortcutsError> {
        Self::validate_shortcuts(bindings)?;
        self.writes.replace_shortcuts(bindings).await?;
        Ok(())
    }
    pub(crate) fn validate_shortcuts(bindings: &[Shortcut]) -> Result<(), SaveShortcutsError> {
        let mut ids = std::collections::BTreeSet::new();
        for (i, a) in bindings.iter().enumerate() {
            a.validate()?;
            if a.id.is_empty() || a.key.is_empty() || !ids.insert(&a.id) {
                return Err(
                    ValidationError("shortcuts need unique nonempty IDs and keys".into()).into(),
                );
            }
            for b in bindings.iter().skip(i + 1) {
                if a.conflicts(b) {
                    return Err(SaveShortcutsError::Conflict(b.id.clone()));
                }
            }
        }
        Ok(())
    }

    pub async fn transform(
        &self,
        input: TransformTextInput,
    ) -> Result<TransformResult, TransformTextError> {
        let bundle_id = input.bundle_id.as_str();
        let raw = input.raw.as_str();
        let dry_run = input.dry_run;
        let profiles = self.queries.prompts().await?;
        let matches: Vec<_> = profiles.iter().filter(|p| p.permits(bundle_id)).collect();
        if matches.len() > 1 {
            return Err(ValidationError(
                "multiple authorized profiles for the same application".into(),
            )
            .into());
        }
        let mut result = TransformResult {
            raw: raw.into(),
            enhanced: None,
            route: None,
            profile_id: None,
            failure: None,
        };
        if let Some(profile) = matches.first() {
            profile.validate()?;
            result.route = Some(profile.route.clone());
            result.profile_id = Some(profile.id.clone());
            if !dry_run {
                let transformed = if profile.uses_configured_provider() {
                    match self.queries.configured_rewrite_route().await? {
                        Some(route) => {
                            route.validate()?;
                            if profile.authorized_route.as_ref() != Some(&route) {
                                Err(CapabilityError::message(
                                    "The meeting writing destination changed since this app was authorized. Review the provider and model and authorize rewriting for this app again.",
                                ))
                            } else {
                                self.transformer
                                    .transform_configured(&route, &profile.prompt, raw)
                                    .await
                            }
                        }
                        None => Err(CapabilityError::message(
                            "Choose and authorize a provider and model for meeting writing assistance before rewriting dictation, or turn off rewriting for this app.",
                        )),
                    }
                } else {
                    self.transformer.transform(profile, raw).await
                };
                match transformed {
                    Ok(s) if !s.trim().is_empty() => result.enhanced = Some(s),
                    Ok(_) => result.failure = Some("transformation returned empty text".into()),
                    Err(e) => result.failure = Some(e.to_string()),
                }
            }
        }
        Ok(result)
    }
}
#[async_trait]
pub trait AudioPreferencesQueries: Send + Sync {
    async fn audio_preferences(&self) -> Result<AudioPreferences, PersistenceError>;
}
#[async_trait]
pub trait AudioPreferencesWrites: Send + Sync {
    /// Atomically replaces the preferences only while the saved revision is
    /// still `preferences.revision`. Returns what was saved, with its new
    /// revision, or `None` when another save came first.
    async fn save_audio_preferences(
        &self,
        preferences: &AudioPreferences,
    ) -> Result<Option<AudioPreferences>, PersistenceError>;
}
/// Explicit values the user chose. Nothing here has a default.
#[derive(Debug, Clone)]
pub struct EnableMeetingRecognitionInput {
    /// The preference revision the user was looking at.
    pub shown_revision: u64,
    /// The voice model the user was told recognition would use.
    pub shown_model: AnalysisModel,
    pub policy: MatchPolicy,
    pub single_candidate_minimum_score: Option<f64>,
}
/// The voice model selected for voice examples, and whether it can be used.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceModel {
    pub model: AnalysisModel,
    pub ready: bool,
}
#[derive(Debug, Clone)]
pub struct MeetingRecognitionStatus {
    /// The preferences this status describes.
    pub preferences: AudioPreferences,
    pub selected: VoiceModel,
    /// While recognition is on, whether its saved model can still be used.
    /// That model need not be the selected one.
    pub saved_ready: Option<bool>,
}
operation_error!(ReadMeetingRecognitionError,sources{Persistence:PersistenceError=>"persistence",Capability:CapabilityError=>"model"},values{});
operation_error!(EnableMeetingRecognitionError,sources{Persistence:PersistenceError=>"persistence",Capability:CapabilityError=>"model",Invalid:ValidationError=>"invalid_input"},values{Conflict=>"conflict"});
/// Opts future meetings into suggestion-only voice recognition.
pub struct MeetingRecognitionSettingsService {
    queries: Arc<dyn AudioPreferencesQueries>,
    writes: Arc<dyn AudioPreferencesWrites>,
    models: Arc<dyn LocalModels>,
}
impl MeetingRecognitionSettingsService {
    pub fn new(
        queries: Arc<dyn AudioPreferencesQueries>,
        writes: Arc<dyn AudioPreferencesWrites>,
        models: Arc<dyn LocalModels>,
    ) -> Self {
        Self {
            queries,
            writes,
            models,
        }
    }
    async fn voice_model(&self, id: &str) -> Result<VoiceModel, CapabilityError> {
        let info = self.models.readiness(id).await?;
        Ok(VoiceModel {
            ready: info.installed
                && info.verified
                && info.detail["provides_voice_embeddings"] == true,
            model: AnalysisModel {
                id: info.id,
                revision: info.revision,
            },
        })
    }
    /// Reads what a recognition control needs to show. Changes and installs
    /// nothing.
    pub async fn status(&self) -> Result<MeetingRecognitionStatus, ReadMeetingRecognitionError> {
        let preferences = self.queries.audio_preferences().await?;
        let selected = self.models.selection().await?.embedding;
        let selected = self.voice_model(&selected).await?;
        let saved_ready = match &preferences.meeting_recognition {
            Some(saved) => Some(
                self.voice_model(&saved.embedding.id)
                    .await
                    .is_ok_and(|model| model.ready && model.model == saved.embedding),
            ),
            None => None,
        };
        Ok(MeetingRecognitionStatus {
            preferences,
            selected,
            saved_ready,
        })
    }
    /// Turns recognition on with the model and preferences the user was shown,
    /// and refuses if either has changed. Installs nothing.
    pub async fn enable(
        &self,
        input: EnableMeetingRecognitionInput,
    ) -> Result<AudioPreferences, EnableMeetingRecognitionError> {
        let mut preferences = self.queries.audio_preferences().await?;
        if preferences.revision != input.shown_revision {
            return Err(EnableMeetingRecognitionError::Conflict(
                STALE_PREFERENCES.into(),
            ));
        }
        if !preferences.analyze_meetings_after_stop {
            return Err(EnableMeetingRecognitionError::Conflict(
                "Choose to transcribe and identify speakers after recording first".into(),
            ));
        }
        let selected = self.models.selection().await?.embedding;
        let selected_model = self.voice_model(&selected).await?;
        if selected_model.model != input.shown_model {
            return Err(EnableMeetingRecognitionError::Conflict(
                "The selected voice model changed since it was shown. Check it and try again"
                    .into(),
            ));
        }
        if !selected_model.ready {
            return Err(EnableMeetingRecognitionError::Conflict(format!(
                "Install and verify a voice model, and select it for voice examples; {selected} is not ready"
            )));
        }
        preferences.meeting_recognition = Some(RecognitionConfig::new(
            input.shown_model,
            input.policy,
            input.single_candidate_minimum_score,
        ));
        preferences.validate()?;
        // Saved against the version read before the model check, so nothing
        // changed in the meantime is overwritten.
        self.writes
            .save_audio_preferences(&preferences)
            .await?
            .ok_or_else(|| EnableMeetingRecognitionError::Conflict(STALE_PREFERENCES.into()))
    }
    /// Turns recognition off for future meetings. Saved plans keep their choice.
    /// Turning off is applied to the latest preferences, whatever changed.
    pub async fn disable(&self) -> Result<AudioPreferences, SaveAudioPreferencesError> {
        for _ in 0..8 {
            let mut preferences = self
                .queries
                .audio_preferences()
                .await
                .map_err(SaveAudioPreferencesError::Persistence)?;
            preferences.turn_recognition_off();
            if let Some(saved) = self.writes.save_audio_preferences(&preferences).await? {
                return Ok(saved);
            }
        }
        Err(SaveAudioPreferencesError::Stale(STALE_PREFERENCES.into()))
    }
}
pub struct AudioSettingsService {
    queries: Arc<dyn AudioPreferencesQueries>,
    writes: Arc<dyn AudioPreferencesWrites>,
}
impl AudioSettingsService {
    pub fn new(
        queries: Arc<dyn AudioPreferencesQueries>,
        writes: Arc<dyn AudioPreferencesWrites>,
    ) -> Self {
        Self { queries, writes }
    }
    pub async fn get(&self) -> Result<AudioPreferences, ReadAudioPreferencesError> {
        Ok(self.queries.audio_preferences().await?)
    }
    /// Saves edits of the preferences read at `p.revision` and returns the
    /// saved state. Stale edits are refused and change nothing.
    pub async fn save(
        &self,
        p: &AudioPreferences,
    ) -> Result<AudioPreferences, SaveAudioPreferencesError> {
        p.validate()?;
        self.writes
            .save_audio_preferences(p)
            .await?
            .ok_or_else(|| SaveAudioPreferencesError::Stale(STALE_PREFERENCES.into()))
    }
}

/// Saved intent for this library. Live listener state comes from the shortcut owner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListenerStartupPreferences {
    pub restore_listener: bool,
    pub listener_requested: bool,
}

impl ListenerStartupPreferences {
    pub fn should_restore(self) -> bool {
        self.restore_listener && self.listener_requested
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginRegistration {
    Unavailable,
    NotRegistered,
    Enabled,
    RequiresApproval,
    Unknown,
}

pub trait LoginItem: Send + Sync {
    fn status(&self) -> LoginRegistration;
    fn set_registered(&self, enabled: bool) -> Result<(), CapabilityError>;
}
