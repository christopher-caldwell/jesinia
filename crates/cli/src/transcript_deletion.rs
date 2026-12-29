use super::{
    content_commands::{ContentFailure, open},
    value,
};
use clap::{Args, Subcommand};
use parakeet_application::storage::content::{
    inventory::ContentInventoryScope, removal::OwnedAudioScopeInspection, removal_review::*,
};
use parakeet_infrastructure::storage::{LocalExactOwnedFileInspection, LocalStorageInspection};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use uuid::Uuid;

#[derive(Subcommand)]
pub(super) enum Command {
    /// Review the exact local files and recording content covered by this action.
    Review { recording: String },
    /// Find a pending operation to finish after reopening.
    Status { recording: String },
    /// Cancel the exact review before irreversible deletion begins.
    Cancel {
        #[command(flatten)]
        selection: Selection,
    },
    /// Permanently delete the content covered by the exact review.
    Confirm {
        #[command(flatten)]
        selection: Selection,
        #[arg(long, required = true)]
        confirm: bool,
    },
}

#[derive(Args)]
pub(super) struct Selection {
    recording: String,
    #[arg(long)]
    review_id: Uuid,
    #[arg(long)]
    operation_id: Uuid,
    #[arg(long)]
    expected_revision: i64,
}

impl Command {
    pub(super) async fn execute(
        self,
        root: &Path,
        database: &Path,
        kind: ContentInventoryScope,
    ) -> anyhow::Result<Value> {
        let store = open(database, !matches!(self, Self::Status { .. })).await?;
        let scope = LocalStorageInspection {
            root: root.into(),
            database: database.into(),
        }
        .owned_audio_scope()
        .await
        .map_err(|_| {
            failure(
                "conflict",
                "The selected library changed or is unavailable.",
            )
        })?;
        let inspection = Arc::new(LocalExactOwnedFileInspection {
            root: scope.canonical_root.as_str().into(),
            database: scope.canonical_database.as_str().into(),
        });
        let planner = ContentRemovalReviewPlanner::new(store.clone(), inspection.clone());
        let service = ContentRemovalReviewService::new(store, planner, inspection);
        let now = chrono::Utc::now().timestamp_millis();

        let (selection, confirm) = match self {
            Self::Status { recording } => {
                return value(
                    service
                        .live_content_deletion(&recording, &scope, kind)
                        .await
                        .map_err(deletion_failure)?,
                );
            }
            Self::Review { recording } => {
                let whole = kind == ContentInventoryScope::WholeRecording;
                let mut deletes = vec![
                    "original",
                    "current",
                    "preview",
                    "saved_edits",
                    "derived_text",
                ];
                let preserves = if whole {
                    deletes.extend(["recording", "owned_audio", "user_title", "local_receipts"]);
                    vec![
                        "unrelated_recordings",
                        "external_originals",
                        "shared_settings",
                        "speaker_profiles",
                    ]
                } else {
                    vec!["recording", "audio", "user_title"]
                };
                let selection = content_deletion_selection(
                    recording,
                    scope,
                    Uuid::new_v4(),
                    Uuid::new_v4(),
                    0,
                    kind,
                );
                return match service
                    .save(SaveContentRemovalReviewInput {
                        selection: selection.review,
                        markers: ReviewMarkerProvision::ProvisionStorageMarker,
                        at_ms: now,
                    })
                    .await
                    .map_err(|_| failure("conflict", "Could not save a fresh deletion review."))?
                {
                    SaveContentRemovalReviewOutcome::Saved(review) => value(json!({
                        "status": "reviewed", "operation_id": selection.operation_id, "review": review,
                        "deletes": deletes,
                        "preserves": preserves,
                    })),
                    SaveContentRemovalReviewOutcome::Blocked(report) => {
                        value(json!({"status":"blocked","review":report}))
                    }
                };
            }
            Self::Cancel { selection } => (selection, false),
            Self::Confirm {
                selection,
                confirm: true,
            } => (selection, true),
            Self::Confirm { confirm: false, .. } => {
                return Err(failure(
                    "invalid_input",
                    "Repeat the exact review selection with --confirm.",
                )
                .into());
            }
        };
        let selected = content_deletion_selection(
            selection.recording,
            scope,
            selection.review_id,
            selection.operation_id,
            selection.expected_revision,
            kind,
        );
        if confirm {
            value(
                service
                    .delete_content(selected, now)
                    .await
                    .map_err(deletion_failure)?,
            )
        } else {
            value(
                service
                    .cancel_transcript_deletion(selected, now)
                    .await
                    .map_err(deletion_failure)?,
            )
        }
    }
}

fn failure(kind: &'static str, message: &'static str) -> ContentFailure {
    ContentFailure {
        kind,
        message,
        details: None,
    }
}

fn deletion_failure(error: DeleteTranscriptError) -> ContentFailure {
    match error {
        DeleteTranscriptError::Unsupported => failure(
            "unsupported",
            "Deletion requires a native recording with exact ownership evidence.",
        ),
        DeleteTranscriptError::Files(_) | DeleteTranscriptError::Worker(_) => failure(
            "incomplete",
            "Deletion may be incomplete. Run status and retry the same confirmed operation.",
        ),
        DeleteTranscriptError::Persistence(_) => failure(
            "persistence",
            "Deletion could not be committed. Run status before retrying.",
        ),
        _ => failure(
            "conflict",
            "The recording, review or ownership changed. Run status before retrying.",
        ),
    }
}
