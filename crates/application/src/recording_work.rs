//! Cross-process admission for work that must exclude content removal preparation.
use crate::CapabilityError;
use async_trait::async_trait;

#[derive(Debug, thiserror::Error)]
#[error("recording work ownership failed: {0}")]
pub struct RecordingWorkError(#[from] CapabilityError);

#[derive(Clone, Copy)]
pub enum RecordingWorkAccess {
    Shared,
    Exclusive,
}

#[async_trait]
pub trait RecordingWorkLease: Send + Sync {
    /// Recheck that the selected database and lease names still identify the held files.
    async fn verify(&self) -> Result<(), RecordingWorkError>;
}

#[async_trait]
pub trait RecordingWorkOwnership: Send + Sync {
    /// Acquire without waiting. None means an incompatible owner holds the recording.
    async fn try_acquire(
        &self,
        recording_id: &str,
        access: RecordingWorkAccess,
    ) -> Result<Option<Box<dyn RecordingWorkLease>>, RecordingWorkError>;
}

#[async_trait]
pub trait RecordingWorkQueries: Send + Sync {
    /// Read the durable removal fence after acquiring shared recording ownership.
    async fn recording_work_blocked(
        &self,
        recording_id: &str,
    ) -> Result<bool, crate::PersistenceError>;
}

#[derive(Debug, thiserror::Error)]
pub enum RecordingAdmissionError {
    #[error("Content removal is preparing or already prepared for this recording.")]
    Blocked,
    #[error(transparent)]
    Ownership(#[from] RecordingWorkError),
    #[error(transparent)]
    Persistence(#[from] crate::PersistenceError),
}

#[derive(Clone)]
pub(crate) struct RecordingWorkAdmission {
    ownership: std::sync::Arc<dyn RecordingWorkOwnership>,
    queries: std::sync::Arc<dyn RecordingWorkQueries>,
}

impl RecordingWorkAdmission {
    pub(crate) fn new(
        ownership: std::sync::Arc<dyn RecordingWorkOwnership>,
        queries: std::sync::Arc<dyn RecordingWorkQueries>,
    ) -> Self {
        Self { ownership, queries }
    }

    pub(crate) async fn admit(
        &self,
        recording_id: &str,
    ) -> Result<std::sync::Arc<dyn RecordingWorkLease>, RecordingAdmissionError> {
        let lease = self
            .ownership
            .try_acquire(recording_id, RecordingWorkAccess::Shared)
            .await?
            .ok_or(RecordingAdmissionError::Blocked)?;
        if self.queries.recording_work_blocked(recording_id).await? {
            return Err(RecordingAdmissionError::Blocked);
        }
        lease.verify().await?;
        Ok(lease.into())
    }
}

/// Keep recording ownership when an already dispatched operation outlives its waiter.
pub(crate) async fn finish_recording_work<T, F>(
    lease: std::sync::Arc<dyn RecordingWorkLease>,
    work: impl FnOnce(std::sync::Arc<dyn RecordingWorkLease>) -> F + Send + 'static,
) -> Result<T, tokio::task::JoinError>
where
    T: Send + 'static,
    F: std::future::Future<Output = T> + Send + 'static,
{
    tokio::spawn(async move {
        let result = work(lease.clone()).await;
        drop(lease);
        result
    })
    .await
}
