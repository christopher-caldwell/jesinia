use super::{
    content_commands::{ContentFailure, open},
    value,
};
use clap::Subcommand;
use parakeet_application::storage::content::{
    audio_workflow::RecordingAudioWorkflow,
    automatic::{AutomaticRetentionError, AutomaticRetentionService},
    evidence::ContentFactsRevision,
    removal_review::{ContentRemovalReviewPlanner, ContentRemovalReviewService},
};
use parakeet_infrastructure::{
    executables::native_helper,
    native::NativeBridge,
    storage::{
        LocalAudioPayloadRelease, LocalAudioRemovalLocking, LocalContentActivity,
        LocalExactOwnedFileInspection, LocalStorageInspection,
    },
};
use serde_json::Value;
use std::{path::Path, sync::Arc};

#[derive(Subcommand)]
pub(super) enum Command {
    /// Show active or preview-only mode.
    Status,
    /// Activate the saved rules after a current saved preview.
    Enable {
        #[arg(long)]
        policy_revision: u64,
        #[arg(long)]
        evidence_revision: u64,
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Stop automatic removals.
    Disable,
    /// Run one bounded page under the saved active rules.
    Run {
        #[arg(long)]
        after: Option<String>,
    },
}

impl Command {
    pub(super) async fn execute(self, root: &Path, database: &Path) -> anyhow::Result<Value> {
        let store = open(database, !matches!(self, Self::Status)).await?;
        let scope = Arc::new(LocalStorageInspection {
            root: root.into(),
            database: database.into(),
        });
        let audio = Arc::new(RecordingAudioWorkflow::new(
            store.clone(),
            scope.clone(),
            Arc::new(LocalContentActivity {
                root: root.into(),
                database: database.into(),
            }),
            Arc::new(LocalAudioRemovalLocking::new(root.into(), database.into())),
            Arc::new(LocalAudioPayloadRelease),
        ));
        let scope_root = root.canonicalize().unwrap_or_else(|_| root.into());
        let scope_database = database.canonicalize().unwrap_or_else(|_| database.into());
        let inspection = Arc::new(LocalExactOwnedFileInspection {
            root: scope_root,
            database: scope_database,
        });
        let content = ContentRemovalReviewService::new(
            store.clone(),
            ContentRemovalReviewPlanner::new(store.clone(), inspection.for_automatic_retention()),
            inspection.clone(),
        );
        let capture = Arc::new(NativeBridge::new(
            native_helper("parakeet-bridge", "PARAKEET_NATIVE_BRIDGE"),
            root.into(),
        ));
        let service = Arc::new(AutomaticRetentionService::new(
            store, audio, content, scope, capture, inspection,
        ));
        match self {
            Self::Status => value(service.status().await.map_err(failure)?),
            Self::Enable { policy_revision, evidence_revision, confirm: true } => value(service.enable(ContentFactsRevision {
                policy: policy_revision, evidence: evidence_revision,
            }).await.map_err(failure)?),
            Self::Enable { confirm: false, .. } => Err(ContentFailure {
                kind: "invalid_input",
                message: "Preview the saved rules and explicitly confirm enabling automatic retention.",
                details: None,
            }.into()),
            Self::Disable => value(service.disable().await.map_err(failure)?),
            Self::Run { after } => value(service.run_batch(after.as_deref()).await.map_err(failure)?),
        }
    }
}

fn failure(error: AutomaticRetentionError) -> ContentFailure {
    let (kind, message) = match error {
        AutomaticRetentionError::AllKeep => (
            "invalid_input",
            "All effective rules currently keep content indefinitely.",
        ),
        AutomaticRetentionError::StalePreview => (
            "conflict",
            "The saved rules or library changed. Preview the saved rules again.",
        ),
        AutomaticRetentionError::Persistence(_) | AutomaticRetentionError::Worker(_) => (
            "persistence",
            "Could not read or change automatic retention in the selected library.",
        ),
    };
    ContentFailure {
        kind,
        message,
        details: None,
    }
}
