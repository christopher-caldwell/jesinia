use super::*;
use std::{collections::HashMap, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CaptureSessionId(String);

impl CaptureSessionId {
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        uuid::Uuid::parse_str(value)
            .ok()
            .filter(|id| id.get_version_num() == 4 && id.to_string() == value)
            .map(|_| Self(value.into()))
            .ok_or_else(|| {
                ValidationError("expected a canonical native capture session UUID".into())
            })
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn source_key(&self) -> String {
        format!("parakeet:capture:{}", self.0)
    }

    pub fn recording_id(&self) -> String {
        stable_id("recording", &self.source_key())
    }
}

impl TryFrom<String> for CaptureSessionId {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<CaptureSessionId> for String {
    fn from(value: CaptureSessionId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    Meeting,
    Dictation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureCoverage {
    Unverified,
    Partial,
}

#[derive(Debug, Clone, Serialize)]
pub struct CaptureSourceFacts {
    pub kind: TrackKind,
    pub retained_bytes: Option<u64>,
    pub reported_offset_ms: Option<i64>,
    pub reported_duration_ms: Option<i64>,
    pub reported_readable: Option<bool>,
    pub terminal_code: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InterruptedCapture {
    pub session_id: CaptureSessionId,
    pub directory: PathBuf,
    pub title: String,
    pub created_at: String,
    pub mode: CaptureMode,
    pub has_manifest: bool,
    pub has_frozen_plan: bool,
    pub coverage: CaptureCoverage,
    pub stop_reason: Option<CaptureStopReason>,
    pub sources: Vec<CaptureSourceFacts>,
}

#[derive(Debug, Serialize)]
pub struct CaptureDiscovery {
    /// The global lease is held, so there is no stable capture snapshot yet.
    pub capture_busy: bool,
    pub sessions: Vec<InterruptedCapture>,
}

#[derive(Debug, Serialize)]
pub struct InspectedCapture {
    pub session: InterruptedCapture,
    pub dismissed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureExclusion {
    Imported,
    Dismissed,
    Removed,
}

#[async_trait]
pub trait CaptureRecoveryQueries: Send + Sync {
    /// Returns only excluded identities among the supplied native sessions.
    async fn exclusions(
        &self,
        ids: &[CaptureSessionId],
    ) -> Result<HashMap<CaptureSessionId, CaptureExclusion>, PersistenceError>;
}

#[async_trait]
pub trait CaptureRecoveryWrites: Send + Sync {
    /// Returns whether the exclusion changed. Imported and permanently removed identities
    /// cannot transition through this operation.
    async fn set_dismissed(
        &self,
        id: &CaptureSessionId,
        dismissed: bool,
    ) -> Result<bool, PersistenceError>;
}

#[async_trait]
pub trait CaptureRecoveryFiles: Send + Sync {
    async fn read_access(&self) -> Result<Option<Box<dyn CaptureRecoveryAccess>>, CapabilityError>;
    async fn exclusive_access(
        &self,
    ) -> Result<Option<Box<dyn CaptureRecoveryAccess>>, CapabilityError>;

    /// A momentary availability check. No lease escapes into maintenance.
    async fn maintenance_available(&self) -> Result<bool, CapabilityError> {
        Ok(self.read_access().await?.is_some())
    }

    /// Compatibility for the existing path-based CLI. Resolve only a direct
    /// child of this library's captures directory.
    fn session_id_for_directory(
        &self,
        directory: &Path,
    ) -> Result<CaptureSessionId, CapabilityError>;
}

#[async_trait]
pub trait CaptureRecoveryAccess: Send + Sync {
    fn session_ids(&self) -> Result<Vec<CaptureSessionId>, CapabilityError>;
    fn inspect(&self, id: &CaptureSessionId)
    -> Result<Option<InterruptedCapture>, CapabilityError>;
    /// Prepare from retained evidence. The caller holds exclusive access until import settles.
    async fn prepare(&self, id: &CaptureSessionId) -> Result<ImportBundle, CapabilityError>;
}

operation_error!(ListRecoverableCapturesError,sources{Source:CapabilityError=>"source",Persistence:PersistenceError=>"persistence"},values{});
operation_error!(InspectInterruptedCaptureError,sources{Source:CapabilityError=>"source",Persistence:PersistenceError=>"persistence"},values{Busy=>"capture_active"});
operation_error!(RecoverCaptureError,sources{Source:CapabilityError=>"source",Persistence:PersistenceError=>"persistence"},values{Busy=>"capture_active",NotFound=>"session_not_found",Dismissed=>"session_dismissed",Removed=>"session_removed",Conflict=>"session_changed"});
operation_error!(SetCaptureDismissalError,sources{Source:CapabilityError=>"source",Persistence:PersistenceError=>"persistence"},values{Busy=>"capture_active",NotFound=>"session_not_found",Imported=>"session_imported",Removed=>"session_removed"});

#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum RecoveredCapture {
    Imported { bundle: Box<ImportBundle> },
    AlreadyImported { recording_id: String },
}

pub struct CaptureRecoveryService {
    files: Arc<dyn CaptureRecoveryFiles>,
    queries: Arc<dyn CaptureRecoveryQueries>,
    exclusions: Arc<dyn CaptureRecoveryWrites>,
    library: Arc<dyn LibraryWrites>,
}

impl CaptureRecoveryService {
    pub fn new(
        files: Arc<dyn CaptureRecoveryFiles>,
        queries: Arc<dyn CaptureRecoveryQueries>,
        exclusions: Arc<dyn CaptureRecoveryWrites>,
        library: Arc<dyn LibraryWrites>,
    ) -> Self {
        Self {
            files,
            queries,
            exclusions,
            library,
        }
    }

    pub async fn discover(&self) -> Result<CaptureDiscovery, ListRecoverableCapturesError> {
        self.discover_with_exclusion(None).await
    }

    pub async fn discover_dismissed(
        &self,
    ) -> Result<CaptureDiscovery, ListRecoverableCapturesError> {
        self.discover_with_exclusion(Some(CaptureExclusion::Dismissed))
            .await
    }

    async fn discover_with_exclusion(
        &self,
        exclusion: Option<CaptureExclusion>,
    ) -> Result<CaptureDiscovery, ListRecoverableCapturesError> {
        let Some(access) = self.files.read_access().await? else {
            return Ok(CaptureDiscovery {
                capture_busy: true,
                sessions: vec![],
            });
        };
        let ids = access.session_ids()?;
        let excluded = self.queries.exclusions(&ids).await?;
        let mut sessions = Vec::new();
        for id in ids
            .iter()
            .filter(|id| excluded.get(*id).copied() == exclusion)
        {
            if let Some(session) = access.inspect(id)? {
                sessions.push(session);
            }
        }
        Ok(CaptureDiscovery {
            capture_busy: false,
            sessions,
        })
    }

    pub async fn inspect(
        &self,
        id: &CaptureSessionId,
    ) -> Result<Option<InspectedCapture>, InspectInterruptedCaptureError> {
        let access =
            self.files
                .read_access()
                .await?
                .ok_or(InspectInterruptedCaptureError::Busy(
                    "capture is active or another recovery operation owns the lease".into(),
                ))?;
        let state = self.exclusion(id).await?;
        if matches!(
            state,
            Some(CaptureExclusion::Imported | CaptureExclusion::Removed)
        ) {
            return Ok(None);
        }
        Ok(access.inspect(id)?.map(|session| InspectedCapture {
            session,
            dismissed: state == Some(CaptureExclusion::Dismissed),
        }))
    }

    pub async fn set_dismissed(
        &self,
        id: &CaptureSessionId,
        dismissed: bool,
    ) -> Result<bool, SetCaptureDismissalError> {
        let access = self
            .files
            .exclusive_access()
            .await?
            .ok_or(SetCaptureDismissalError::Busy(
                "capture is active or another recovery operation owns the lease".into(),
            ))?;
        match self.exclusion(id).await? {
            Some(CaptureExclusion::Imported) => {
                return Err(SetCaptureDismissalError::Imported(
                    "this capture was already imported".into(),
                ));
            }
            Some(CaptureExclusion::Removed) => {
                return Err(SetCaptureDismissalError::Removed(
                    "this capture was deliberately removed".into(),
                ));
            }
            _ => {}
        }
        access
            .inspect(id)?
            .ok_or(SetCaptureDismissalError::NotFound(
                "no trusted recoverable session with this ID".into(),
            ))?;
        let writes = self.exclusions.clone();
        let id = id.clone();
        Ok(tokio::spawn(async move {
            let _access = access;
            writes.set_dismissed(&id, dismissed).await
        })
        .await
        .map_err(PersistenceError::new)??)
    }

    pub async fn recover_directory(
        &self,
        directory: &Path,
    ) -> Result<RecoveredCapture, RecoverCaptureError> {
        self.recover(&self.files.session_id_for_directory(directory)?)
            .await
    }

    pub async fn recover(
        &self,
        id: &CaptureSessionId,
    ) -> Result<RecoveredCapture, RecoverCaptureError> {
        let access = self
            .files
            .exclusive_access()
            .await?
            .ok_or(RecoverCaptureError::Busy(
                "capture is active or another recovery operation owns the lease".into(),
            ))?;
        if let Some(result) = self.recovery_exclusion(id).await? {
            return Ok(result);
        }
        access.inspect(id)?.ok_or(RecoverCaptureError::NotFound(
            "no trusted recoverable session with this ID".into(),
        ))?;
        let mut bundle = access.prepare(id).await?;
        if bundle.recording.id != id.recording_id()
            || bundle.recording.source_key != id.source_key()
        {
            return Err(RecoverCaptureError::Conflict(
                "capture identity or eligibility changed before import".into(),
            ));
        }
        if let Some(value) = bundle
            .recording
            .metadata
            .get("requested_final_transcription")
            .filter(|v| !v.is_null())
        {
            let mut plan: crate::meeting::MeetingFinalization =
                serde_json::from_value(value.clone()).map_err(CapabilityError::new)?;
            plan.background_dispatch = false;
            plan.attach(&mut bundle).map_err(CapabilityError::new)?;
        }
        if let Some(result) = self.recovery_exclusion(id).await? {
            return Ok(result);
        }
        let (bundle, imported) =
            publish_owned_capture(self.library.clone(), bundle, access).await?;
        if imported {
            return Ok(RecoveredCapture::Imported {
                bundle: Box::new(bundle),
            });
        }
        self.recovery_exclusion(id)
            .await?
            .ok_or(RecoverCaptureError::Conflict(
                "capture identity or eligibility changed before import".into(),
            ))
    }

    async fn exclusion(
        &self,
        id: &CaptureSessionId,
    ) -> Result<Option<CaptureExclusion>, PersistenceError> {
        Ok(self
            .queries
            .exclusions(std::slice::from_ref(id))
            .await?
            .remove(id))
    }

    async fn recovery_exclusion(
        &self,
        id: &CaptureSessionId,
    ) -> Result<Option<RecoveredCapture>, RecoverCaptureError> {
        match self.exclusion(id).await? {
            None => Ok(None),
            Some(CaptureExclusion::Imported) => Ok(Some(RecoveredCapture::AlreadyImported {
                recording_id: id.recording_id(),
            })),
            Some(CaptureExclusion::Dismissed) => Err(RecoverCaptureError::Dismissed(
                "restore the dismissed session before recovering it".into(),
            )),
            Some(CaptureExclusion::Removed) => Err(RecoverCaptureError::Removed(
                "this capture was deliberately removed".into(),
            )),
        }
    }
}
