use crate::{PersistenceError, now};
use async_trait::async_trait;
use parakeet_domain::{ValidationError, storage::content::ContentRetentionPolicy};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRetentionPolicySnapshot {
    pub policy: ContentRetentionPolicy,
    /// Library-wide revision shared with per-recording protection.
    pub revision: u64,
    pub policy_updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentProtectionSnapshot {
    pub recording_id: String,
    pub keep_indefinitely: bool,
    pub revision: u64,
}

#[async_trait]
pub trait ContentRetentionQueries: Send + Sync {
    async fn content_retention_policy(
        &self,
    ) -> Result<ContentRetentionPolicySnapshot, PersistenceError>;

    async fn content_protection(
        &self,
        recording_id: &str,
    ) -> Result<Option<ContentProtectionSnapshot>, PersistenceError>;
}

pub enum SetContentProtectionOutcome {
    Saved(ContentProtectionSnapshot),
    Conflict,
    RecordingNotFound,
}

#[async_trait]
pub trait ContentRetentionWrites: Send + Sync {
    async fn save_content_retention_policy(
        &self,
        policy: &ContentRetentionPolicy,
        expected_revision: u64,
        expected_evidence_revision: Option<u64>,
        at: &str,
    ) -> Result<Option<ContentRetentionPolicySnapshot>, PersistenceError>;

    async fn set_content_protection(
        &self,
        input: &SetContentProtectionInput,
    ) -> Result<SetContentProtectionOutcome, PersistenceError>;
}

operation_error!(ReadContentRetentionPolicyError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ReadContentProtectionError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found"});
operation_error!(SaveContentRetentionPolicyError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{Conflict=>"conflict"});
operation_error!(SetContentProtectionError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{Conflict=>"conflict",NotFound=>"not_found"});

#[derive(Debug, Clone)]
pub struct SaveContentRetentionPolicyInput {
    pub policy: ContentRetentionPolicy,
    pub expected_revision: u64,
}

#[derive(Debug, Clone)]
pub struct SetContentProtectionInput {
    pub recording_id: String,
    pub keep_indefinitely: bool,
    pub expected_revision: u64,
}

pub struct ContentRetentionService {
    queries: Arc<dyn ContentRetentionQueries>,
    writes: Arc<dyn ContentRetentionWrites>,
}

impl ContentRetentionService {
    pub fn new(
        queries: Arc<dyn ContentRetentionQueries>,
        writes: Arc<dyn ContentRetentionWrites>,
    ) -> Self {
        Self { queries, writes }
    }

    pub async fn policy(
        &self,
    ) -> Result<ContentRetentionPolicySnapshot, ReadContentRetentionPolicyError> {
        Ok(self.queries.content_retention_policy().await?)
    }

    pub async fn protection(
        &self,
        recording_id: &str,
    ) -> Result<ContentProtectionSnapshot, ReadContentProtectionError> {
        validate_recording_id(recording_id)?;
        self.queries
            .content_protection(recording_id)
            .await?
            .ok_or_else(|| ReadContentProtectionError::NotFound("recording was not found".into()))
    }

    pub async fn save_policy(
        &self,
        input: SaveContentRetentionPolicyInput,
    ) -> Result<ContentRetentionPolicySnapshot, SaveContentRetentionPolicyError> {
        self.save(input, None).await
    }

    pub async fn save_previewed_policy(
        &self,
        policy: ContentRetentionPolicy,
        revision: evidence::ContentFactsRevision,
    ) -> Result<ContentRetentionPolicySnapshot, SaveContentRetentionPolicyError> {
        self.save(
            SaveContentRetentionPolicyInput {
                policy,
                expected_revision: revision.policy,
            },
            Some(revision.evidence),
        )
        .await
    }

    async fn save(
        &self,
        input: SaveContentRetentionPolicyInput,
        expected_evidence_revision: Option<u64>,
    ) -> Result<ContentRetentionPolicySnapshot, SaveContentRetentionPolicyError> {
        validate_revision(input.expected_revision)?;
        self.writes
            .save_content_retention_policy(
                &input.policy,
                input.expected_revision,
                expected_evidence_revision,
                &now(),
            )
            .await?
            .ok_or_else(|| {
                SaveContentRetentionPolicyError::Conflict(
                    "content retention settings or preview evidence changed; refresh before saving"
                        .into(),
                )
            })
    }

    pub async fn set_protection(
        &self,
        input: SetContentProtectionInput,
    ) -> Result<ContentProtectionSnapshot, SetContentProtectionError> {
        validate_recording_id(&input.recording_id)?;
        validate_revision(input.expected_revision)?;
        match self.writes.set_content_protection(&input).await? {
            SetContentProtectionOutcome::Saved(snapshot) => Ok(snapshot),
            SetContentProtectionOutcome::Conflict => Err(SetContentProtectionError::Conflict(
                "content retention settings changed; refresh before saving".into(),
            )),
            SetContentProtectionOutcome::RecordingNotFound => Err(
                SetContentProtectionError::NotFound("recording was not found".into()),
            ),
        }
    }
}

fn validate_revision(revision: u64) -> Result<(), ValidationError> {
    if revision >= i64::MAX as u64 {
        return Err(ValidationError(
            "content retention revision is out of range".into(),
        ));
    }
    Ok(())
}

fn validate_recording_id(recording_id: &str) -> Result<(), ValidationError> {
    if recording_id.trim().is_empty() {
        return Err(ValidationError("recording ID is required".into()));
    }
    Ok(())
}

pub mod artifact_inventory;
pub mod audio;
pub mod audio_workflow;
pub mod automatic;
pub mod capture_inventory;
pub mod evidence;
pub mod exact_files;
pub mod exact_review;
pub mod inventory;
pub mod preview;
pub mod processing_inventory;
pub mod removal;
pub mod removal_review;
