use super::*;
use jesinia_application::recording_folder::RecordingFolderService;
use jesinia_application::recording_work::RecordingWorkOwnership;
use jesinia_application::source_labels::*;
use jesinia_application::storage::content::{
    inventory::ContentInventoryScope, removal::OwnedAudioScopeInspection, removal_review::*,
};
use jesinia_application::transcript_snapshot::{FolderTranscript, PrepareRecordingFolderService};
use jesinia_infrastructure::native::{LocalRecordingFolders, LocalTranscriptSnapshots};
use jesinia_infrastructure::storage::{LocalExactOwnedFileInspection, LocalStorageInspection};
use std::path::Path;
use tokio::io::AsyncReadExt;

#[derive(Subcommand)]
pub(crate) enum SourceLabelCommand {
    /// Read a preview request from JSON. The result includes its revision.
    Preview {
        request: PathBuf,
    },
    /// Apply the exact preview request at its reviewed revision.
    Apply {
        request: PathBuf,
        #[arg(long)]
        review_revision: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
    History {
        recording: String,
        track: String,
    },
    ReviewUndo {
        recording: String,
        batch: String,
    },
    Undo {
        recording: String,
        batch: String,
        #[arg(long)]
        review_revision: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
}

async fn source_request(path: &Path) -> anyhow::Result<PreviewSourceLabelInput> {
    const MAX_BYTES: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    tokio::fs::File::open(path)
        .await?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ValidationError("The label request exceeds 1 MiB.".into()).into());
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| ValidationError(format!("Invalid source label request: {e}")).into())
}

impl SourceLabelCommand {
    pub(crate) fn writes(&self) -> bool {
        matches!(self, Self::Apply { .. } | Self::Undo { .. })
    }

    pub(crate) async fn execute(
        self,
        store: Arc<SqliteStore>,
        library: &LibraryService,
    ) -> anyhow::Result<Value> {
        let service = SourceLabelService::new(store.clone(), store.clone(), store);
        match self {
            Self::Preview { request } => {
                value(service.preview(source_request(&request).await?).await?)
            }
            Self::Apply {
                request,
                review_revision,
                confirm,
            } => value(
                service
                    .apply(ApplySourceLabelInput {
                        request: source_request(&request).await?,
                        review_revision,
                        confirmed: confirm,
                    })
                    .await?,
            ),
            Self::History { recording, track } => {
                let detail = library.show(&recording).await?;
                let batches = service
                    .batches(&recording, &track, &source_evidence(&detail, &track)?)
                    .await?;
                Ok(json!(batches.into_iter().map(|batch| {
                    let target = match batch.target {
                        SourceLabelBatchTarget::Person { name } => json!({"kind": "person", "name": name}),
                        SourceLabelBatchTarget::Group { label } => json!({"kind": "group", "label": label}),
                    };
                    json!({"batch_id": batch.batch_id, "target": target, "created_at": batch.created_at, "size": batch.size,
                        "turns": batch.turns.into_iter().map(|turn| {
                            let state = match turn.state {
                                BatchTurnState::Labeled => "labeled",
                                BatchTurnState::ChangedSince => "changed_since",
                                BatchTurnState::Undone => "undone",
                                BatchTurnState::NotCurrent => "not_current",
                            };
                            json!({"segment_id": turn.segment_id, "start_ms": turn.start_ms, "end_ms": turn.end_ms, "text": turn.text, "state": state})
                        }).collect::<Vec<_>>(),
                    })
                }).collect::<Vec<_>>()))
            }
            Self::ReviewUndo { recording, batch } => {
                value(service.review_undo(&recording, &batch).await?)
            }
            Self::Undo {
                recording,
                batch,
                review_revision,
                confirm,
            } => value(
                service
                    .undo(UndoSourceLabelInput {
                        recording_id: recording,
                        batch_id: batch,
                        review_revision,
                        confirmed: confirm,
                    })
                    .await?,
            ),
        }
    }
}

pub(crate) async fn prepare_folder(
    root: PathBuf,
    store: Arc<SqliteStore>,
    library: &LibraryService,
    ownership: Arc<dyn RecordingWorkOwnership>,
    recording: &str,
) -> anyhow::Result<Value> {
    let folders = RecordingFolderService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        Arc::new(LocalRecordingFolders::new(root.clone())),
    );
    let service = PrepareRecordingFolderService::new(
        Arc::new(folders),
        library.clone(),
        store.clone(),
        store,
        Arc::new(LocalTranscriptSnapshots::new(root)),
        ownership,
    );
    let result = service.prepare(recording).await?;
    let snapshot = match result.transcript {
        FolderTranscript::Snapshot => "snapshot",
        FolderTranscript::NoCurrent => "no_current",
        FolderTranscript::NoText => "no_text",
    };
    Ok(
        json!({"recording_id": result.recording.recording_id, "path": result.recording.folder.path, "transcript": snapshot}),
    )
}

#[derive(Args)]
pub(crate) struct BulkDelete {
    #[arg(required = true, num_args = 1..)]
    recordings: Vec<String>,
    /// Return a review and retire its receipts without deleting.
    #[arg(long)]
    review_only: bool,
}

#[derive(Debug)]
pub(crate) struct IncompleteBulk(pub Value);

impl std::fmt::Display for IncompleteBulk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Bulk deletion stopped before the full set was deleted.")
    }
}

impl std::error::Error for IncompleteBulk {}

impl BulkDelete {
    pub(crate) async fn execute(
        self,
        root: &Path,
        database: &Path,
        store: Arc<SqliteStore>,
        library: Arc<LibraryService>,
    ) -> anyhow::Result<Value> {
        if !self.review_only
            && (!std::io::stdin().is_terminal() || !std::io::stderr().is_terminal())
        {
            return Err(ReviewRefused(
                "confirmation_required",
                "Bulk deletion requires an interactive terminal.".into(),
            )
            .into());
        }
        let scope = LocalStorageInspection {
            root: root.into(),
            database: database.into(),
        }
        .owned_audio_scope()
        .await?;
        let inspection = Arc::new(LocalExactOwnedFileInspection {
            root: scope.canonical_root.as_str().into(),
            database: scope.canonical_database.as_str().into(),
        });
        let planner = ContentRemovalReviewPlanner::new(store.clone(), inspection.clone());
        let removal = ContentRemovalReviewService::new(store.clone(), planner, inspection);
        let service = BulkDeletionReviewService::new(store, removal);
        let mut requests = Vec::with_capacity(self.recordings.len());
        for id in self.recordings {
            requests.push(BulkDeletionRequest {
                selected: library.show(&id).await?.recording,
                review_id: uuid::Uuid::new_v4(),
                operation_id: uuid::Uuid::new_v4(),
            });
        }
        let cancel = BulkDeletionCancellation::default();
        let review = cancellable(
            || cancel.cancel(),
            service.review(requests, scope, now_ms(), &cancel),
        )
        .await??;
        let rows: Vec<_> = review
            .items()
            .iter()
            .map(|item| {
                let request = item.request();
                let state = match item.state() {
                    BulkDeletionState::Ready(receipt) => {
                        json!({"status": "ready", "review": receipt})
                    }
                    BulkDeletionState::Blocked(blocker) => {
                        json!({"status": "blocked", "reason": format!("{blocker:?}")})
                    }
                };
                json!({
                    "recording_id": request.selected.id,
                    "title": request.selected.title(),
                    "started_at": request.selected.created_at,
                    "duration_ms": request.selected.duration_ms,
                    "state": state,
                })
            })
            .collect();
        let approved = review.fully_reviewed() && !self.review_only;
        let answer = if approved {
            confirm(
                "Permanently delete all reviewed recordings and owned files",
                json!(rows),
            )
            .await
        } else {
            Ok(false)
        };
        if !matches!(answer, Ok(true)) {
            let retired = service.cancel(&review, now_ms()).await;
            answer?;
            return Ok(
                json!({"committed": false, "cancelled": review.cancelled() || approved, "items": rows,
                    "retirement": retired.iter().map(|outcome| match outcome {
                        BulkDeletionRetirement::Cancelled => json!({"status": "cancelled"}),
                        BulkDeletionRetirement::NothingSaved => json!({"status": "nothing_saved"}),
                        BulkDeletionRetirement::Left(reason) => json!({"status": "left", "reason": reason}),
                    }).collect::<Vec<_>>(),
                }),
            );
        }
        let confirmation = BulkDeletionConfirmation {
            confirmed: true,
            library: review.library().clone(),
            shown: review
                .items()
                .iter()
                .map(|item| item.request().clone())
                .collect(),
        };
        let report = cancellable(
            || cancel.cancel(),
            service.execute(review, confirmation, now_ms(), &cancel),
        )
        .await??;
        let completed = report
            .items
            .iter()
            .all(|item| matches!(item.outcome, BulkDeletionOutcome::Completed(_)));
        let items: Vec<_> = report.items.into_iter().map(|item| {
            let outcome = match item.outcome {
                BulkDeletionOutcome::Completed(receipt) => json!({"status": "deleted", "receipt": receipt}),
                BulkDeletionOutcome::Failed(reason) => json!({"status": "failed", "reason": format!("{reason:?}")}),
                BulkDeletionOutcome::NeedsRecovery { selection, failure } => json!({
                    "status": "needs_recovery", "reason": format!("{failure:?}"),
                    "operation_id": selection.operation_id, "review_id": selection.review.key.id,
                    "expected_revision": selection.expected_revision, "scope": ContentInventoryScope::WholeRecording,
                }),
                BulkDeletionOutcome::Untouched => json!({"status": "untouched"}),
            };
            json!({"recording_id": item.recording_id, "outcome": outcome})
        }).collect();
        let data = json!({"confirmed": true, "cancelled": report.cancelled, "items": items, "unretired": report.unretired});
        if !completed {
            return Err(IncompleteBulk(data).into());
        }
        Ok(data)
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
