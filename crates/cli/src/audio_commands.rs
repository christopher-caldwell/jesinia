use super::{
    content_commands::{ContentFailure, open},
    value,
};
use clap::{Args, Subcommand};
use parakeet_application::storage::content::{
    SetContentProtectionError, SetContentProtectionInput,
    audio_workflow::*,
    evidence::ContentFactsRevision,
    removal::{
        AcquireAudioRemovalLocksError, ReadAudioRemovalPlanError, RevalidateAudioRemovalError,
        ReviewOwnedAudioError, StageOwnedAudioError,
    },
};
use parakeet_infrastructure::storage::{
    LocalAudioPayloadRelease, LocalAudioRemovalLocking, LocalContentActivity,
    LocalStorageInspection,
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

#[derive(Subcommand)]
pub(super) enum AudioCommand {
    /// Show recording protection and any active or completed removal.
    Status { recording: String },
    /// Review exact owned audio without moving it.
    Review { recording: String },
    /// Read a saved review or operation receipt after reopening.
    Show { plan_id: String },
    /// List interrupted operations that still need attention.
    Pending {
        #[arg(long)]
        after_plan_id: Option<String>,
    },
    /// Cancel before any intent or file movement.
    Cancel {
        #[command(flatten)]
        review: Review,
    },
    /// Remove only the audio described by this exact review.
    Confirm {
        #[command(flatten)]
        review: Review,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Finish an approved interrupted removal when staging is complete.
    Resume {
        #[command(flatten)]
        review: Review,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Put interrupted staged audio back before its locators have been cleared.
    Restore {
        #[command(flatten)]
        review: Review,
    },
    /// Keep this recording indefinitely or return it to the saved rules.
    Protect {
        recording: String,
        #[arg(long, action = clap::ArgAction::Set, required = true)]
        keep_indefinitely: bool,
        #[arg(long)]
        expected_revision: u64,
    },
}

#[derive(Args)]
pub(super) struct Review {
    plan_id: String,
    #[arg(long)]
    review_digest: String,
    #[arg(long)]
    expected_policy_revision: u64,
    #[arg(long)]
    expected_evidence_revision: u64,
}

impl From<Review> for AudioReviewSelection {
    fn from(review: Review) -> Self {
        Self {
            plan_id: review.plan_id,
            digest: review.review_digest,
            revision: ContentFactsRevision {
                policy: review.expected_policy_revision,
                evidence: review.expected_evidence_revision,
            },
        }
    }
}

impl AudioCommand {
    pub(super) async fn execute(self, root: &Path, database: &Path) -> anyhow::Result<Value> {
        let writable = !matches!(
            self,
            Self::Status { .. } | Self::Show { .. } | Self::Pending { .. }
        );
        let store = open(database, writable).await?;
        let service = RecordingAudioWorkflow::new(
            store,
            Arc::new(LocalStorageInspection {
                root: root.into(),
                database: database.into(),
            }),
            Arc::new(LocalContentActivity {
                root: root.into(),
                database: database.into(),
            }),
            Arc::new(LocalAudioRemovalLocking::new(root.into(), database.into())),
            Arc::new(LocalAudioPayloadRelease),
        );
        let at = chrono::Utc::now().timestamp_millis();
        let operation = match self {
            Self::Status { recording } => {
                return value(service.status(&recording).await.map_err(failure)?);
            }
            Self::Review { recording } => {
                return value(service.review(&recording, at).await.map_err(failure)?);
            }
            Self::Show { plan_id } => {
                return value(service.operation(&plan_id).await.map_err(failure)?);
            }
            Self::Pending { after_plan_id } => {
                return value(
                    service
                        .discover(after_plan_id.as_deref(), 40)
                        .await
                        .map_err(failure)?,
                );
            }
            Self::Protect {
                recording,
                keep_indefinitely,
                expected_revision,
            } => {
                return value(
                    service
                        .set_protection(SetContentProtectionInput {
                            recording_id: recording,
                            keep_indefinitely,
                            expected_revision,
                        })
                        .await
                        .map_err(failure)?,
                );
            }
            Self::Cancel { review } => service.cancel(review.into(), at).await,
            Self::Confirm {
                review,
                confirm: true,
            } => service.confirm(review.into(), at).await,
            Self::Resume {
                review,
                confirm: true,
            } => service.resume(review.into(), at).await,
            Self::Restore { review } => service.restore(review.into(), at).await,
            Self::Confirm { .. } | Self::Resume { .. } => {
                return Err(ContentFailure {
                    kind: "confirmation_required",
                    message: "Explicit confirmation is required.",
                    details: None,
                }
                .into());
            }
        }
        .map_err(failure)?;
        if operation.stop.is_some() {
            return Err(ContentFailure {
                kind: "incomplete",
                message: "Audio removal requires attention. Read the operation status before continuing.",
                details: Some(json!(operation)),
            }.into());
        }
        value(operation)
    }
}

fn failure(error: AudioWorkflowError) -> ContentFailure {
    use AudioWorkflowError::*;
    use RevalidateAudioRemovalError as Revalidate;
    let (kind, message) = match error {
        ReviewMismatch
        | ScopeChanged
        | StateChanged
        | IntentRequired
        | Cancel(_)
        | Start(StageOwnedAudioError::Intent(_))
        | Start(StageOwnedAudioError::Revalidate(
            Revalidate::Cancelled
            | Revalidate::Reserved
            | Revalidate::Settled
            | Revalidate::Restored
            | Revalidate::ScopeChanged
            | Revalidate::DigestMismatch
            | Revalidate::Changed,
        ))
        | Review(ReviewOwnedAudioError::Reserved)
        | SetProtection(SetContentProtectionError::Conflict(_)) => (
            "conflict",
            "The audio review or operation changed. Read its current status.",
        ),
        Review(ReviewOwnedAudioError::Stale { .. })
        | Start(StageOwnedAudioError::Revalidate(Revalidate::StaleRevision { .. })) => (
            "revision_conflict",
            "Audio evidence or protection changed. Review the recording again.",
        ),
        Start(StageOwnedAudioError::Revalidate(Revalidate::Acquire(
            AcquireAudioRemovalLocksError::Busy(_),
        ))) => (
            "busy",
            "Another local operation is using audio storage. Try again when it finishes.",
        ),
        Start(StageOwnedAudioError::Revalidate(Revalidate::Blocked(_))) => (
            "blocked",
            "The exact audio is no longer eligible. Review the recording again.",
        ),
        Review(ReviewOwnedAudioError::NotFound)
        | ReadPlan(ReadAudioRemovalPlanError::NotFound)
        | SetProtection(SetContentProtectionError::NotFound(_))
        | Protection(
            parakeet_application::storage::content::ReadContentProtectionError::NotFound(_),
        ) => ("not_found", "The recording or audio review was not found."),
        ReadPlan(ReadAudioRemovalPlanError::Invalid(_))
        | Review(ReviewOwnedAudioError::Invalid(_))
        | SetProtection(SetContentProtectionError::Invalid(_)) => (
            "invalid_input",
            "The recording, review ID, or revision is invalid.",
        ),
        _ => (
            "storage",
            "Could not verify or change audio in the selected library.",
        ),
    };
    ContentFailure {
        kind,
        message,
        details: None,
    }
}
