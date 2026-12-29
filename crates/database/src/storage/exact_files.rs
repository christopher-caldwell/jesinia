use super::*;
use futures_util::TryStreamExt;
use parakeet_application::storage::content::{
    artifact_inventory::{ArtifactLedger, ArtifactLedgerCursor},
    audio::ContentAudioInventory,
    exact_files::*,
    exact_review::{ContentBindingIssue, ContentReviewStamp},
    processing_inventory::{PROCESSING_INVENTORY_BATCH, ProcessingConfigurationEvidence},
};
use sqlx::{TransactionManager, sqlite::SqliteTransactionManager};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

struct ReadExactFiles {
    tx: ExactReadTransaction,
    recording_id: String,
    capture: Arc<ExactCaptureInput>,
    active_processing: bool,
    audio_blocked: bool,
    has_scratch: bool,
    unresolved_scratch: bool,
    processing_unproven: bool,
}

/// Own a read snapshot and retain the same connection after it ends.
/// SQLite data_version is comparable only on the same connection and remains
/// frozen while the snapshot is open. The drop path also handles cancellation.
struct ExactReadTransaction(sqlx::pool::PoolConnection<sqlx::Sqlite>);

impl std::ops::Deref for ExactReadTransaction {
    type Target = sqlx::SqliteConnection;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for ExactReadTransaction {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ExactReadTransaction {
    fn drop(&mut self) {
        SqliteTransactionManager::start_rollback(&mut self.0);
    }
}

async fn data_version(db: &mut sqlx::SqliteConnection) -> Result<i64, PersistenceError> {
    sqlx::query_file_scalar!("src/storage/exact_alias_data_version.sql")
        .fetch_one(db)
        .await
        .map_err(PersistenceError::new)
}

const MAX_RUN_CLAIMS: usize = 512;

struct ExactFilesFreshness {
    connection: ExactReadTransaction,
    version: i64,
}

#[async_trait::async_trait]
impl ExactFileFreshness for ExactFilesFreshness {
    async fn unchanged(&mut self) -> Result<bool, PersistenceError> {
        Ok(self.version == data_version(&mut self.connection).await?)
    }
}

#[async_trait::async_trait]
impl ExactFileReviewQueries for SqliteStore {
    async fn exact_file_inputs(
        &self,
        expected: &ContentReviewStamp,
    ) -> Result<Option<Box<dyn ExactFileInputs>>, PersistenceError> {
        let mut tx =
            ExactReadTransaction(self.pool.acquire().await.map_err(PersistenceError::new)?);
        SqliteTransactionManager::begin(&mut tx, None)
            .await
            .map_err(PersistenceError::new)?;
        let recording_id = expected.recording_id();
        let observed = exact_review::read_exact(&mut tx, recording_id, expected.scope()).await?;
        let Some(observed) = observed.filter(|review| review.stamp == *expected) else {
            return Ok(None);
        };
        let Some(anchor) = capture_inventory::read_capture_anchor(&mut tx, recording_id).await?
        else {
            return Ok(None);
        };
        let (targets, truncated) = content_audio::read_locators(&mut tx, recording_id).await?;
        let managed_metadata = if targets
            .first()
            .is_some_and(|track| track.source_kind == "youtube")
        {
            sqlx::query_file_scalar!("src/storage/exact_managed_metadata.sql", recording_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(PersistenceError::new)?
                .flatten()
                .and_then(|data| serde_json::from_str(&data).ok())
        } else {
            None
        };
        let truncated_recordings = if truncated {
            vec![recording_id.into()]
        } else {
            Vec::new()
        };
        Ok(Some(Box::new(ReadExactFiles {
            tx,
            recording_id: recording_id.into(),
            active_processing: observed.inventory.snapshot.runs.activity_recorded,
            has_scratch: observed.bindings.scratch_reviews != 0,
            unresolved_scratch: observed
                .bindings
                .issues
                .contains_key(&ContentBindingIssue::UnresolvedScratchReview),
            processing_unproven: observed
                .bindings
                .issues
                .contains_key(&ContentBindingIssue::ProcessingRun),
            audio_blocked: [
                ContentBindingIssue::AudioPlan,
                ContentBindingIssue::AudioJournal,
            ]
            .iter()
            .any(|issue| observed.bindings.issues.contains_key(issue)),
            capture: Arc::new(ExactCaptureInput {
                anchor,
                managed_metadata,
                locators_proven: !observed
                    .bindings
                    .issues
                    .contains_key(&ContentBindingIssue::Track),
                audio: ContentAudioInventory {
                    targets,
                    truncated_recordings,
                },
            }),
        })))
    }
}

#[async_trait::async_trait]
impl ExactFileInputs for ReadExactFiles {
    async fn finish(
        mut self: Box<Self>,
    ) -> Result<Option<Box<dyn ExactFileFreshness>>, PersistenceError> {
        let version = data_version(&mut self.tx).await?;
        SqliteTransactionManager::rollback(&mut self.tx)
            .await
            .map_err(PersistenceError::new)?;
        let mut freshness = ExactFilesFreshness {
            connection: self.tx,
            version,
        };
        if !freshness.unchanged().await? {
            return Ok(None);
        }
        Ok(Some(Box::new(freshness)))
    }

    async fn references(
        &mut self,
        kind: ExactReferenceKind,
        after: Option<&str>,
    ) -> Result<ExactFilePage<ExactSavedReference>, PersistenceError> {
        exact_file_references::read(&mut self.tx, kind, after, &self.recording_id).await
    }

    fn capture(&self) -> Arc<ExactCaptureInput> {
        self.capture.clone()
    }

    fn active_processing(&self) -> bool {
        self.active_processing
    }

    fn scratch_binding_uncertain(&self) -> bool {
        self.unresolved_scratch
    }

    async fn processing(
        &mut self,
        after: Option<&str>,
    ) -> Result<ExactFilePage<ExactProcessingInput>, PersistenceError> {
        let runs =
            processing_inventory::read_processing_runs(&mut self.tx, &self.recording_id, after)
                .await?;
        let next = (runs.len() == PROCESSING_INVENTORY_BATCH)
            .then(|| runs.last().expect("full run page").id.clone());
        let mut claims = if self.has_scratch && !self.unresolved_scratch {
            let ids = runs
                .iter()
                .map(|run| run.id.as_str())
                .collect::<BTreeSet<_>>();
            claims(&mut self.tx, ids).await?
        } else {
            BTreeMap::new()
        };
        let items = runs
            .into_iter()
            .map(|mut run| {
                let cleanup_claims = if self.unresolved_scratch {
                    None
                } else {
                    claims
                        .remove(&run.id)
                        .unwrap_or_else(|| Some(BTreeSet::new()))
                };
                if self.processing_unproven {
                    run.configuration = ProcessingConfigurationEvidence::Conflicting;
                }
                ExactProcessingInput {
                    run,
                    cleanup_claims,
                }
            })
            .collect();
        Ok(ExactFilePage { items, next })
    }

    async fn scratch(
        &mut self,
        after: Option<&str>,
    ) -> Result<ExactFilePage<Option<ExactScratchInput>>, PersistenceError> {
        if !self.has_scratch && !self.unresolved_scratch {
            return Ok(ExactFilePage {
                items: Vec::new(),
                next: None,
            });
        }
        let page =
            artifact_inventory::read_cleanup_ledger_page(&mut self.tx, &self.recording_id, after)
                .await?;
        let next = match page.next {
            Some(ArtifactLedgerCursor::Cleanup(next)) => next,
            _ => None,
        };
        let mut conflicts = BTreeSet::new();
        if !self.unresolved_scratch {
            let names = page
                .ledgers
                .iter()
                .filter_map(|item| match item {
                    ArtifactLedger::Cleanup(ledger)
                        if ledger.review.files.len() == ledger.matching_ordinals.len() =>
                    {
                        Some(&ledger.review.files)
                    }
                    _ => None,
                })
                .flatten()
                .map(|file| file.relative_path.as_str())
                .collect::<BTreeSet<_>>();
            conflicts = scratch_conflicts(&mut self.tx, names).await?;
        }
        let mut items = Vec::with_capacity(page.ledgers.len());
        for item in page.ledgers {
            let ArtifactLedger::Cleanup(ledger) = item else {
                items.push(None);
                continue;
            };
            let attribution = if ledger.review.files.len() != ledger.matching_ordinals.len() {
                ScratchAttribution::Mixed
            } else if self.unresolved_scratch {
                ScratchAttribution::Unresolved
            } else if ledger
                .review
                .files
                .iter()
                .any(|file| conflicts.contains(&file.relative_path))
            {
                ScratchAttribution::Conflicting
            } else {
                ScratchAttribution::Scoped
            };
            items.push(Some(ExactScratchInput {
                review: ledger.review,
                attribution,
            }));
        }
        Ok(ExactFilePage { items, next })
    }

    async fn journals(&mut self, after: i64) -> Result<ExactJournalPage, PersistenceError> {
        let page =
            artifact_inventory::read_audio_ledger_page(&mut self.tx, &self.recording_id, after)
                .await?;
        let journals = page
            .ledgers
            .into_iter()
            .map(|ledger| match ledger {
                ArtifactLedger::Audio(journal)
                    if !self.audio_blocked && journal.has_consistent_recovery_sequence() =>
                {
                    Some(*journal)
                }
                _ => None,
            })
            .collect();
        let next = match page.next {
            Some(ArtifactLedgerCursor::Audio(next)) => Some(next),
            _ => None,
        };
        Ok(ExactJournalPage { journals, next })
    }
}

async fn claims(
    connection: &mut sqlx::SqliteConnection,
    ids: BTreeSet<&str>,
) -> Result<BTreeMap<String, Option<BTreeSet<String>>>, PersistenceError> {
    let mut claimed = BTreeMap::new();
    if ids.is_empty() {
        return Ok(claimed);
    }
    let ids = encode(&ids)?;
    let mut rows =
        sqlx::query_file!("src/storage/exact_file_run_claims.sql", ids).fetch(connection);
    while let Some(row) = rows.try_next().await.map_err(PersistenceError::new)? {
        let run_claims = claimed
            .entry(row.run_id)
            .or_insert_with(|| Some(BTreeSet::new()));
        if let Some(paths) = run_claims {
            match row.path {
                Some(path) if paths.len() < MAX_RUN_CLAIMS || paths.contains(&path) => {
                    paths.insert(path);
                }
                _ => *run_claims = None,
            }
        }
    }
    Ok(claimed)
}

async fn scratch_conflicts(
    connection: &mut sqlx::SqliteConnection,
    names: BTreeSet<&str>,
) -> Result<BTreeSet<String>, PersistenceError> {
    if names.is_empty() {
        return Ok(BTreeSet::new());
    }
    let names = encode(&names)?;
    let mut rows =
        sqlx::query_file!("src/storage/exact_file_scratch_conflict.sql", names).fetch(connection);
    let mut owners = BTreeMap::new();
    while let Some(row) = rows.try_next().await.map_err(PersistenceError::new)? {
        let owner = owners
            .entry(row.path)
            .or_insert_with(|| Some(row.review_id.clone()));
        if owner.as_ref().is_some_and(|first| first != &row.review_id) {
            *owner = None;
        }
    }
    // Each queried name occurs in its scoped ledger in this same snapshot.
    // A second distinct review claims the same name even if it is off-page or mixed.
    Ok(owners
        .into_iter()
        .filter_map(|(path, owner)| owner.is_none().then_some(path))
        .collect())
}
