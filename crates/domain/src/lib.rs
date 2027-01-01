use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub mod corrections;
pub mod evaluation;
pub mod gestures;
pub mod meeting_assistance;
pub mod recognition;
pub mod source_labels;
pub mod speaker_wer;
pub mod transcript_cleanup;
pub mod voice_samples;
pub mod word_timing;

pub fn stable_id(namespace: &str, key: &str) -> String {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("parakeet:{namespace}:{key}").as_bytes(),
    )
    .to_string()
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ValidationError(pub String);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Recording {
    pub id: String,
    pub source_key: String,
    pub source_kind: String,
    pub source_title: String,
    pub title_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_title: Option<String>,
    pub created_at: String,
    pub duration_ms: Option<i64>,
    pub metadata: Value,
}
impl Recording {
    pub fn title(&self) -> &str {
        self.title_override
            .as_deref()
            .or(self.generated_title.as_deref())
            .unwrap_or(&self.source_title)
    }
    pub fn validate_title(title: &str) -> Result<(), ValidationError> {
        if title.trim().is_empty() || title.chars().count() > 500 || title.contains('\0') {
            return Err(ValidationError(
                "title must contain 1–500 characters and no NUL".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrackKind {
    Microphone,
    System,
    Playback,
    File,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AudioTrack {
    pub id: String,
    pub recording_id: String,
    pub kind: TrackKind,
    pub path: String,
    /// None means alignment is unknown, not simultaneous with meeting start.
    pub start_offset_ms: Option<i64>,
    pub sample_rate: Option<u32>,
    pub duration_ms: Option<i64>,
    pub available: bool,
    pub size_bytes: Option<u64>,
    pub modified_unix_ms: Option<u64>,
    pub provenance: Value,
}

impl AudioTrack {
    pub fn intentional_removal_plan_id(&self) -> Option<&str> {
        if self.available || !self.path.is_empty() {
            return None;
        }
        self.provenance["intentional_removal_plan_id"].as_str()
    }

    pub fn timeline_integrity(&self) -> &'static str {
        if self.start_offset_ms.is_none() {
            return "unknown_origin";
        }
        if self.start_offset_ms.is_some_and(|offset| offset < 0)
            || self
                .start_offset_ms
                .and_then(|offset| {
                    offset.checked_add(self.duration_ms.unwrap_or(7_200_000).max(7_200_000))
                })
                .is_none()
        {
            return "invalid_origin";
        }
        if self.provenance["unmapped_capture_gaps"] == true {
            return "unknown_capture_gaps";
        }
        let alignment = &self.provenance["alignment"];
        let expected = alignment["timelineFrameCount"]
            .as_f64()
            .or_else(|| alignment["writtenFrameCount"].as_f64())
            .zip(alignment["sampleRate"].as_f64())
            .filter(|(_, r)| *r > 0.)
            .map(|(f, r)| f * 1000. / r);
        if let (Some(expected), Some(actual)) = (expected, self.duration_ms)
            && (expected - actual as f64).abs() > 2000.
        {
            return "inconsistent_duration";
        }
        "known_origin"
    }
    pub fn meeting_offset_ms(&self) -> Option<i64> {
        if self.timeline_integrity() == "known_origin" {
            self.start_offset_ms
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TranscriptSegment {
    pub id: String,
    pub recording_id: String,
    pub run_id: String,
    pub track_id: Option<String>,
    pub ordinal: usize,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub text: String,
    /// An imported label or anonymous model cluster is evidence, never a confirmed person.
    pub speaker_claim: Option<String>,
    pub evidence: Value,
}
impl TranscriptSegment {
    pub fn validate(&self) -> Result<(), ValidationError> {
        match (self.start_ms, self.end_ms) {
            (Some(s), Some(e)) if s >= 0 && e >= s => Ok(()),
            (None, None) => Ok(()),
            _ => Err(ValidationError(
                "segment timing must be a nonnegative interval or entirely untimed".into(),
            )),
        }
    }
}
/// Stable audio ordering; equal timestamps use track identity and original ordinal.
/// Untimed text is retained after timed text without manufactured timestamps.
pub fn order_segments(segments: &mut [TranscriptSegment]) {
    segments.sort_by(|a, b| {
        a.start_ms
            .unwrap_or(i64::MAX)
            .cmp(&b.start_ms.unwrap_or(i64::MAX))
            .then(a.track_id.cmp(&b.track_id))
            .then(a.ordinal.cmp(&b.ordinal))
            .then(a.id.cmp(&b.id))
    });
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportBundle {
    pub recording: Recording,
    pub tracks: Vec<AudioTrack>,
    pub segments: Vec<TranscriptSegment>,
    pub original: Value,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerInterval {
    pub start_ms: i64,
    pub end_ms: i64,
    pub speaker: String,
    pub track_id: Option<String>,
}
impl SpeakerInterval {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.start_ms < 0 || self.end_ms <= self.start_ms || self.speaker.is_empty() {
            return Err(ValidationError(
                "speaker interval requires increasing nonnegative times and a speaker".into(),
            ));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessingRun {
    pub id: String,
    pub recording_id: String,
    pub kind: String,
    pub model: String,
    pub model_revision: String,
    pub status: String,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub configuration: Value,
    pub result: Value,
    pub error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerProfile {
    pub id: String,
    pub name: String,
    pub created_at: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VoiceExample {
    pub id: String,
    pub profile_id: String,
    pub recording_id: String,
    pub track_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub model: String,
    pub revision: String,
    pub capture_domain: String,
    pub vector: Vec<f32>,
    pub verified_at: String,
}
/// Corrections saved together by one reviewed action, so they can be undone
/// together. It lives inside each correction and is deleted with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrectionBatch {
    pub id: String,
    /// How many corrections the action saved.
    pub size: usize,
    /// The label of a mixed source, on `group` corrections only. It names no
    /// person and no detected voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Correction {
    pub id: String,
    pub segment_id: String,
    pub profile_id: Option<String>,
    pub replacement_text: Option<String>,
    pub action: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<CorrectionBatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptProfile {
    pub id: String,
    pub bundle_id: String,
    pub application_name: String,
    pub enabled: bool,
    pub prompt: String,
    pub executable: String,
    pub arguments: Vec<String>,
    /// "local" and "remote" are explicit user declarations, never inferred from
    /// executable names. "configured" reuses the authorized provider/model.
    pub route: String,
    pub authorized: bool,
    pub timeout_seconds: u64,
    /// The meeting provider and model shown when this app was authorized.
    /// Changing the meeting destination never silently redirects dictation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorized_route: Option<crate::meeting_assistance::MeetingRoute>,
}
impl PromptProfile {
    /// Reuse the already-authorized provider/model instead of a per-app CLI.
    pub const CONFIGURED_PROVIDER_ROUTE: &'static str = "configured";
    pub const MAX_CUSTOM_INSTRUCTIONS_CHARS: usize = 4000;

    pub fn uses_configured_provider(&self) -> bool {
        self.route == Self::CONFIGURED_PROVIDER_ROUTE
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.bundle_id.trim().is_empty()
            || !["local", "remote", Self::CONFIGURED_PROVIDER_ROUTE].contains(&self.route.as_str())
            || self.timeout_seconds == 0
            || self.timeout_seconds > 600
        {
            return Err(ValidationError(
                "profile needs a bundle ID, an explicit configured/local/remote route, and 1–600 second timeout"
                    .into(),
            ));
        }
        if let Some(route) = &self.authorized_route {
            route.validate()?;
        }
        if self.uses_configured_provider() && self.authorized && self.authorized_route.is_none() {
            return Err(ValidationError(
                "configured app rewriting needs the provider and model shown when it was authorized"
                    .into(),
            ));
        }
        if self.uses_configured_provider() {
            let instructions = self.prompt.trim();
            if instructions.is_empty()
                || self.prompt.chars().count() > Self::MAX_CUSTOM_INSTRUCTIONS_CHARS
                || self.prompt.chars().any(|character| {
                    (character.is_control() && !matches!(character, '\n' | '\t'))
                        || matches!(character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                })
            {
                return Err(ValidationError(
                    "custom instructions must be 1–4,000 characters of plain text".into(),
                ));
            }
        } else if !self.executable.starts_with('/') {
            return Err(ValidationError(
                "AI executable must be an absolute path".into(),
            ));
        }
        Ok(())
    }
    pub fn permits(&self, bundle_id: &str) -> bool {
        self.enabled && self.authorized && self.bundle_id == bundle_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn segment(id: &str, start: Option<i64>, track: &str, ordinal: usize) -> TranscriptSegment {
        TranscriptSegment {
            id: id.into(),
            recording_id: "r".into(),
            run_id: "run".into(),
            track_id: Some(track.into()),
            ordinal,
            start_ms: start,
            end_ms: start.map(|s| s + 50),
            text: "again again".into(),
            speaker_claim: None,
            evidence: Value::Null,
        }
    }
    #[test]
    fn chronological_overlap_and_untimed_are_preserved() {
        let mut s = vec![
            segment("late", Some(800), "b", 0),
            segment("untimed", None, "a", 1),
            segment("overlap", Some(10), "b", 1),
            segment("early", Some(10), "a", 0),
        ];
        order_segments(&mut s);
        assert_eq!(
            s.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
            vec!["early", "overlap", "late", "untimed"]
        );
        assert_eq!(s[0].text, "again again");
    }
    #[test]
    fn title_override_wins() {
        let r = Recording {
            id: "r".into(),
            source_key: "s".into(),
            source_kind: "youtube".into(),
            source_title: "video".into(),
            title_override: Some("mine".into()),
            generated_title: None,
            created_at: "".into(),
            duration_ms: None,
            metadata: Value::Null,
        };
        assert_eq!(r.title(), "mine");
        assert!(Recording::validate_title(" ").is_err());
    }
    #[test]
    fn dictation_prefers_primary_and_falls_back_to_its_configured_backup() {
        let available = |devices: &'static [&'static str]| move |uid: &str| devices.contains(&uid);
        let prefs = AudioPreferences {
            microphone_uid: Some("primary".into()),
            meeting_backup_microphone_uid: Some("backup".into()),
            ..Default::default()
        };
        assert_eq!(
            prefs.dictation_microphone(available(&["backup", "primary"])),
            Some("primary")
        );
        assert_eq!(
            prefs.dictation_microphone(available(&["backup"])),
            Some("backup")
        );
        assert_eq!(prefs.dictation_microphone(available(&[])), None);
        assert_eq!(prefs.dictation_backup_microphone("primary"), Some("backup"));
        assert_eq!(prefs.dictation_backup_microphone("other"), None);
        let primary_without_backup = AudioPreferences {
            microphone_uid: Some("primary".into()),
            meeting_backup_microphone_uid: None,
            ..Default::default()
        };
        assert_eq!(
            primary_without_backup.dictation_backup_microphone("primary"),
            None
        );
        let unchosen = AudioPreferences {
            microphone_uid: None,
            meeting_backup_microphone_uid: Some("backup".into()),
            ..Default::default()
        };
        assert_eq!(
            unchosen.dictation_microphone(available(&["backup"])),
            Some("backup")
        );
        assert_eq!(unchosen.dictation_backup_microphone("backup"), None);
        unchosen.validate().unwrap();
        assert_eq!(
            unchosen.dictation_capture_microphones(),
            Some(("backup".into(), None))
        );
        assert_eq!(
            prefs.dictation_capture_microphones(),
            Some(("primary".into(), Some("backup".into())))
        );
        let primary_only = AudioPreferences {
            microphone_uid: Some("primary".into()),
            meeting_backup_microphone_uid: None,
            ..Default::default()
        };
        assert_eq!(
            primary_only.dictation_capture_microphones(),
            Some(("primary".into(), None))
        );
        assert_eq!(
            AudioPreferences::default().dictation_capture_microphones(),
            None
        );
    }
    #[test]
    fn configured_dictation_app_profiles_validate_custom_instructions_without_a_cli() {
        let profile = PromptProfile {
            id: "p".into(),
            bundle_id: "com.example.mail".into(),
            application_name: "Mail".into(),
            enabled: true,
            prompt: "Keep it short.\nKeep names.".into(),
            executable: String::new(),
            arguments: vec![],
            route: PromptProfile::CONFIGURED_PROVIDER_ROUTE.into(),
            authorized: true,
            timeout_seconds: 60,
            authorized_route: Some(crate::meeting_assistance::MeetingRoute {
                provider: crate::meeting_assistance::MeetingProvider::Claude,
                model: "sonnet".into(),
            }),
        };
        assert!(profile.uses_configured_provider());
        profile.validate().unwrap();
        assert!(profile.permits("com.example.mail"));
        let mut unbound = profile.clone();
        unbound.authorized_route = None;
        assert!(unbound.validate().is_err());
        unbound.authorized = false;
        unbound.validate().unwrap();
        let mut invalid = profile.clone();
        invalid.prompt.clear();
        assert!(invalid.validate().is_err());
        let mut invalid = profile.clone();
        invalid.prompt = "a".repeat(PromptProfile::MAX_CUSTOM_INSTRUCTIONS_CHARS + 1);
        assert!(invalid.validate().is_err());
        let mut invalid = profile.clone();
        invalid.prompt = "line\0break".into();
        assert!(invalid.validate().is_err());
        let mut legacy = profile;
        legacy.route = "remote".into();
        assert!(!legacy.uses_configured_provider());
        assert!(legacy.validate().is_err());
        legacy.executable = "/absolute/cli".into();
        legacy.validate().unwrap();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MeetingAudioSources {
    #[default]
    MicrophoneAndSystem,
    Microphone,
    System,
}
impl MeetingAudioSources {
    pub fn includes_microphone(self) -> bool {
        self != Self::System
    }

    pub fn includes_system(self) -> bool {
        self != Self::Microphone
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AudioPreferences {
    /// The saved version these values were read from. A save made from an
    /// older version is refused.
    #[serde(default, skip_serializing_if = "is_unsaved")]
    pub revision: u64,
    pub microphone_uid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_backup_microphone_uid: Option<String>,
    pub system_audio: bool,
    #[serde(default)]
    pub meeting_audio_sources: MeetingAudioSources,
    #[serde(default)]
    pub transcribe_meetings_after_stop: bool,
    #[serde(default)]
    pub analyze_meetings_after_stop: bool,
    /// Voice recognition opted into for future meetings; absent is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_recognition: Option<recognition::RecognitionConfig>,
    /// What recognition last used, per voice model and revision, before it was
    /// turned off. It only fills the form and never turns recognition on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_recognition: Vec<recognition::RecognitionConfig>,
    /// The last values per model and revision that were not a named choice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_recognition: Vec<recognition::RecognitionConfig>,
}
/// One entry per embedding space: scores never carry between them.
fn keep(saved: &mut Vec<recognition::RecognitionConfig>, config: recognition::RecognitionConfig) {
    saved.retain(|earlier| earlier.embedding != config.embedding);
    saved.push(config);
}
fn is_unsaved(revision: &u64) -> bool {
    *revision == 0
}
impl AudioPreferences {
    /// Sets what follows Stop. Recognition needs speaker analysis, so turning
    /// analysis off discards it rather than leaving it to return later.
    pub fn set_after_stop(&mut self, transcribe: bool, analyze: bool) {
        self.transcribe_meetings_after_stop = transcribe;
        self.analyze_meetings_after_stop = analyze;
        if !analyze {
            self.turn_recognition_off();
        }
    }

    /// Turns recognition off, keeping its values for a later explicit opt-in.
    pub fn turn_recognition_off(&mut self) {
        let Some(config) = self.meeting_recognition.take() else {
            return;
        };
        if recognition::SuggestionStrictness::of(&config).is_none() {
            keep(&mut self.custom_recognition, config.clone());
        }
        keep(&mut self.last_recognition, config);
    }

    /// Resolve a meeting input from the devices visible at start. Keep the
    /// resolved UID for the entire recording.
    pub fn meeting_microphone(&self, available: impl FnMut(&str) -> bool) -> Option<&str> {
        self.configured_microphone(available)
    }

    /// Resolve the input dictation can use now. The preferred microphone wins
    /// when present; the configured backup is used when only it is available.
    pub fn dictation_microphone(&self, available: impl FnMut(&str) -> bool) -> Option<&str> {
        self.configured_microphone(available)
    }

    /// The configured backup to try if dictation's preferred input fails to
    /// start. It belongs only to the saved preferred microphone.
    pub fn dictation_backup_microphone(&self, preferred: &str) -> Option<&str> {
        (self.microphone_uid.as_deref() == Some(preferred))
            .then_some(self.meeting_backup_microphone_uid.as_deref())
            .flatten()
            .filter(|backup| *backup != preferred)
    }

    /// Resolve the capture pair from one saved preference snapshot. A missing
    /// preferred UID uses the configured backup as the input; a configured
    /// preferred input keeps the backup as its startup fallback.
    pub fn dictation_capture_microphones(&self) -> Option<(String, Option<String>)> {
        match (
            self.microphone_uid.as_deref(),
            self.meeting_backup_microphone_uid.as_deref(),
        ) {
            (Some(primary), Some(backup)) if primary != backup => {
                Some((primary.to_owned(), Some(backup.to_owned())))
            }
            (Some(primary), _) => Some((primary.to_owned(), None)),
            (None, Some(backup)) => Some((backup.to_owned(), None)),
            (None, None) => None,
        }
    }

    fn configured_microphone(&self, mut available: impl FnMut(&str) -> bool) -> Option<&str> {
        [
            self.microphone_uid.as_deref(),
            self.meeting_backup_microphone_uid.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|uid| available(uid))
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if [
            self.microphone_uid.as_ref(),
            self.meeting_backup_microphone_uid.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|uid| uid.trim().is_empty())
        {
            return Err(ValidationError("microphone UID cannot be blank".into()));
        }
        if self.meeting_backup_microphone_uid.is_some()
            && self.meeting_backup_microphone_uid == self.microphone_uid
        {
            return Err(ValidationError(
                "Choose a different microphone for meeting backup".into(),
            ));
        }
        if self.analyze_meetings_after_stop && !self.transcribe_meetings_after_stop {
            return Err(ValidationError(
                "speaker analysis after Stop requires local transcription".into(),
            ));
        }
        if let Some(recognition) = &self.meeting_recognition {
            if !self.analyze_meetings_after_stop {
                return Err(ValidationError(
                    "voice recognition requires speaker analysis after Stop".into(),
                ));
            }
            recognition.validate()?;
        }
        Ok(())
    }
}

pub mod reconciliation;

pub mod cluster_edits;

pub mod storage;
