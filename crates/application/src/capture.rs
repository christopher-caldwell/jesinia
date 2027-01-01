use super::*;
use std::sync::{OnceLock, atomic::AtomicBool};

mod recovery;
pub use recovery::*;
/// Key release time in seconds since system startup, the clock of audio host times.
pub type ReleaseTime = Arc<OnceLock<f64>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum CaptureDuration {
    Timed { maximum_seconds: u64 },
    UserStopped,
    Dictation,
}

impl CaptureDuration {
    pub fn maximum_seconds(self) -> Option<u64> {
        match self {
            Self::Timed { maximum_seconds } => Some(maximum_seconds),
            Self::UserStopped => None,
            Self::Dictation => Some(120),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureStopReason {
    UserStop,
    TimeLimit,
    LowDisk,
    DiskCheckFailed,
    FormatLimit,
    SourcesUnavailable,
    ControllerDisconnected,
    StartupTimeout,
    HeartbeatTimeout,
    StopTimeout,
    HelperFailed,
}

impl CaptureStopReason {
    pub fn is_abnormal(self) -> bool {
        !matches!(self, Self::UserStop | Self::TimeLimit)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CaptureRecordingInput {
    pub microphone_uid: Option<String>,
    /// A configured second input, tried once if `microphone_uid` fails to start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_microphone_uid: Option<String>,
    pub system_audio: bool,
    pub title: String,
    #[serde(default)]
    pub app_fallback_title: bool,
    pub duration: CaptureDuration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_transcription: Option<crate::meeting::MeetingFinalization>,
    /// Present only for dictation; filled before `stop` is raised when the key is released.
    #[serde(skip)]
    pub release: Option<ReleaseTime>,
}
impl CaptureRecordingInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        Recording::validate_title(&self.title)?;
        if let Some(plan) = &self.final_transcription {
            plan.validate()?;
        }
        if self
            .microphone_uid
            .as_ref()
            .is_some_and(|uid| uid.trim().is_empty())
        {
            return Err(ValidationError("microphone UID cannot be empty".into()));
        }
        if let Some(backup) = &self.backup_microphone_uid {
            if backup.trim().is_empty() {
                return Err(ValidationError("microphone UID cannot be empty".into()));
            }
            if self.microphone_uid.is_none() || self.microphone_uid.as_ref() == Some(backup) {
                return Err(ValidationError(
                    "a backup microphone needs a different preferred input".into(),
                ));
            }
        }
        if self.microphone_uid.is_none() && !self.system_audio {
            return Err(ValidationError(
                "select an explicit microphone and/or system audio".into(),
            ));
        }
        if let CaptureDuration::Timed { maximum_seconds } = self.duration
            && !(1..=7200).contains(&maximum_seconds)
        {
            return Err(ValidationError(
                "capture limit must be 1–7200 seconds".into(),
            ));
        }
        if (self.duration == CaptureDuration::Dictation) != self.release.is_some() {
            return Err(ValidationError(
                "dictation duration and release tracking must be used together".into(),
            ));
        }
        Ok(())
    }
}
#[async_trait]
pub trait AudioCapture: Send + Sync {
    fn current_status(&self) -> Value;
    async fn devices(&self) -> Result<Value, CapabilityError>;
    async fn permissions(&self) -> Result<Value, CapabilityError>;
    /// Returns finalized audio with ownership retained until publication.
    async fn record(
        &self,
        request: &CaptureRecordingInput,
        stop: Arc<AtomicBool>,
    ) -> Result<CapturedAudio, CapabilityError>;
}

pub trait CaptureLease: Send + Sync {
    /// A production recorder can prove it created a new, disjoint session.
    fn verify_new_session(&self, _bundle: &ImportBundle) -> Result<bool, CapabilityError> {
        Ok(false)
    }
}

pub struct CapturedAudio {
    pub bundle: ImportBundle,
    pub lease: Box<dyn CaptureLease>,
}

operation_error!(CaptureRecordingError,sources{Invalid:ValidationError=>"invalid_input",Source:CapabilityError=>"source",Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ListAudioDevicesError,sources{Source:CapabilityError=>"source"},values{});
operation_error!(InspectPermissionsError,sources{Source:CapabilityError=>"source"},values{});
pub struct CaptureService {
    capture: Arc<dyn AudioCapture>,
    writes: Arc<dyn LibraryWrites>,
}
impl CaptureService {
    pub fn status(&self) -> Value {
        self.capture.current_status()
    }
    pub fn new(capture: Arc<dyn AudioCapture>, writes: Arc<dyn LibraryWrites>) -> Self {
        Self { capture, writes }
    }
    pub async fn record(
        &self,
        request: CaptureRecordingInput,
        stop: Arc<AtomicBool>,
    ) -> Result<ImportBundle, CaptureRecordingError> {
        request.validate()?;
        let CapturedAudio { mut bundle, lease } =
            self.capture.record(&request, stop.clone()).await?;
        if bundle.recording.metadata.is_object() {
            bundle.recording.metadata["capture_mode"] = json!(if request.release.is_some() {
                "dictation"
            } else {
                "meeting"
            });
            bundle.recording.metadata["app_fallback_title"] = json!(request.app_fallback_title);
        }
        // A dictation capture can end before the key is released. Raising `stop` marks its
        // recording as over while the rest of the work is still ahead.
        if request.release.is_some() {
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if let Some(plan) = &request.final_transcription {
            plan.attach(&mut bundle)?;
        }
        let (bundle, imported) = {
            let writes = self.writes.clone();
            tokio::spawn(async move {
                let imported = writes.publish_capture(&bundle, lease.as_ref()).await?;
                Ok::<_, PersistenceError>((bundle, imported))
            })
            .await
            .map_err(PersistenceError::new)??
        };
        if !imported && request.release.is_none() {
            return Err(PersistenceError::new(std::io::Error::other(format!(
                "capture {} was already imported; inspect the existing recording and its plan",
                bundle.recording.id
            )))
            .into());
        }
        Ok(bundle)
    }
}

// Keep publication owned if the initiating request is dropped while SQLite settles.
async fn publish_owned_capture(
    writes: Arc<dyn LibraryWrites>,
    bundle: ImportBundle,
    lease: impl Send + 'static,
) -> Result<(ImportBundle, bool), PersistenceError> {
    tokio::spawn(async move {
        let _lease = lease;
        let imported = writes.import(&bundle).await?;
        Ok((bundle, imported))
    })
    .await
    .map_err(PersistenceError::new)?
}

pub struct AudioInspectionService {
    capture: Arc<dyn AudioCapture>,
}
impl AudioInspectionService {
    pub fn new(capture: Arc<dyn AudioCapture>) -> Self {
        Self { capture }
    }
    pub async fn devices(&self) -> Result<Value, ListAudioDevicesError> {
        Ok(self.capture.devices().await?)
    }
    pub async fn permissions(&self) -> Result<Value, InspectPermissionsError> {
        Ok(self.capture.permissions().await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_modes_keep_timed_meeting_and_dictation_limits_separate() {
        let mut request = CaptureRecordingInput {
            microphone_uid: Some("fixture".into()),
            backup_microphone_uid: None,
            system_audio: false,
            title: "Fixture".into(),
            app_fallback_title: false,
            duration: CaptureDuration::UserStopped,
            final_transcription: None,
            release: None,
        };
        assert!(request.validate().is_ok());
        assert_eq!(request.duration.maximum_seconds(), None);
        for (backup, valid) in [("other", true), ("fixture", false), (" ", false)] {
            request.backup_microphone_uid = Some(backup.into());
            assert_eq!(request.validate().is_ok(), valid, "{backup:?}");
        }
        request.backup_microphone_uid = Some("other".into());
        request.microphone_uid = None;
        request.system_audio = true;
        assert!(request.validate().is_err());
        request.microphone_uid = Some("fixture".into());
        request.system_audio = false;
        request.duration = CaptureDuration::Dictation;
        request.release = Some(ReleaseTime::default());
        // Dictation has the same one-backup-at-start rule as a meeting.
        assert!(request.validate().is_ok());
        request.backup_microphone_uid = Some("fixture".into());
        assert!(request.validate().is_err());
        request.backup_microphone_uid = None;
        request.release = None;
        request.duration = CaptureDuration::UserStopped;
        for seconds in [0, 1, 7200, 7201] {
            request.duration = CaptureDuration::Timed {
                maximum_seconds: seconds,
            };
            assert_eq!(request.validate().is_ok(), (1..=7200).contains(&seconds));
        }
        request.duration = CaptureDuration::Dictation;
        assert!(request.validate().is_err());
        request.release = Some(ReleaseTime::default());
        assert!(request.validate().is_ok());
        assert_eq!(request.duration.maximum_seconds(), Some(120));
        request.duration = CaptureDuration::UserStopped;
        assert!(request.validate().is_err());
    }
}
