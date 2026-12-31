use super::*;
use jesinia_domain::{
    gestures::Shortcut,
    recognition::{AnalysisModel, MatchPolicy, RecognitionConfig},
};
operation_error!(ListPromptsError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(SavePromptError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{});
operation_error!(RevokePromptError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(ListShortcutsError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(SaveShortcutsError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{Conflict=>"conflict"});
operation_error!(TransformTextError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ReadAudioPreferencesError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(SaveAudioPreferencesError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{Stale=>"conflict"});
const STALE_PREFERENCES: &str =
    "Recording settings changed since they were loaded. Reload them and try again";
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
        self.writes.save_prompt(&profile).await?;
        Ok(profile)
    }
    pub async fn shortcuts(&self) -> Result<Vec<Shortcut>, ListShortcutsError> {
        Ok(self.queries.shortcuts().await?)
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
                match self.transformer.transform(profile, raw).await {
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
    pub policy: MatchPolicy,
    pub single_candidate_minimum_score: Option<f64>,
}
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
    /// Binds the choice to the voice model selected now. Installs nothing.
    pub async fn enable(
        &self,
        input: EnableMeetingRecognitionInput,
    ) -> Result<AudioPreferences, EnableMeetingRecognitionError> {
        let mut preferences = self.queries.audio_preferences().await?;
        if !preferences.analyze_meetings_after_stop {
            return Err(EnableMeetingRecognitionError::Conflict(
                "Choose to transcribe and identify speakers after recording first".into(),
            ));
        }
        let selected = self.models.selection().await?.embedding;
        let model = self.models.readiness(&selected).await?;
        if !model.installed || !model.verified || model.detail["provides_voice_embeddings"] != true
        {
            return Err(EnableMeetingRecognitionError::Conflict(format!(
                "Install and verify a voice model, and select it for voice examples; {selected} is not ready"
            )));
        }
        preferences.meeting_recognition = Some(RecognitionConfig::new(
            AnalysisModel {
                id: model.id,
                revision: model.revision,
            },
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
            preferences.meeting_recognition = None;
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
