use super::*;
use parakeet_application::storage::content::{
    artifact_inventory::*, evidence::ContentFactsRevision,
};

#[async_trait::async_trait]
impl ArtifactLedgerQueries for SqliteStore {
    async fn artifact_ledger_page(
        &self,
        recording: &str,
        cursor: ArtifactLedgerCursor,
        expected: ContentFactsRevision,
    ) -> Result<Option<ArtifactLedgerPage>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        if content_audio::revision(&mut tx).await? != expected {
            return Ok(None);
        }
        let page = match cursor {
            ArtifactLedgerCursor::Cleanup(after) => {
                read_cleanup_ledger_page(&mut tx, recording, after.as_deref()).await?
            }
            ArtifactLedgerCursor::Audio(after) => {
                read_audio_ledger_page(&mut tx, recording, after).await?
            }
        };
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(Some(page))
    }
}

pub(super) fn unresolved_journal(error: &PersistenceError) -> bool {
    std::error::Error::source(error).is_some_and(|source| {
        source.is::<content_removal_journal::InvalidAudioJournal>()
            || source.is::<serde_json::Error>()
    })
}

pub(super) async fn read_audio_ledger_page(
    connection: &mut sqlx::SqliteConnection,
    recording: &str,
    after: i64,
) -> Result<ArtifactLedgerPage, PersistenceError> {
    let limit = ARTIFACT_LEDGER_BATCH as i64;
    let mut ledgers = Vec::new();
    let rows = sqlx::query_file!(
        "src/storage/artifact_inventory_audio.sql",
        recording,
        after,
        limit
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(PersistenceError::new)?;
    let next = if rows.len() == ARTIFACT_LEDGER_BATCH {
        rows.last()
            .map(|row| ArtifactLedgerCursor::Audio(row.position))
    } else {
        None
    };
    for row in rows {
        let journal = if row.bounded {
            match content_removal_journal::load_journal(connection, &row.id).await {
                Ok(journal) => journal,
                Err(error) if unresolved_journal(&error) => None,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        ledgers.push(match journal {
            Some(journal) => ArtifactLedger::Audio(Box::new(journal)),
            None => ArtifactLedger::UnresolvedAudio,
        });
    }
    Ok(ArtifactLedgerPage { ledgers, next })
}

pub(super) async fn read_cleanup_ledger_page(
    connection: &mut sqlx::SqliteConnection,
    recording: &str,
    after: Option<&str>,
) -> Result<ArtifactLedgerPage, PersistenceError> {
    let limit = ARTIFACT_LEDGER_BATCH as i64;
    let mut ledgers = Vec::new();
    let rows = sqlx::query_file!(
        "src/storage/artifact_inventory_cleanup.sql",
        recording,
        after,
        limit
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(PersistenceError::new)?;
    let next = if rows.len() == ARTIFACT_LEDGER_BATCH {
        rows.last()
            .map(|row| ArtifactLedgerCursor::Cleanup(Some(row.id.clone())))
    } else {
        None
    };
    for row in rows {
        if let (Some(review), Some(ordinals)) = (row.review, row.ordinals) {
            let decoded = decode::<parakeet_application::cleanup::CleanupReview>(&review)
                .and_then(|review| Ok((review, decode::<Vec<usize>>(&ordinals)?)));
            match decoded {
                Ok((review, matching_ordinals)) if review.id == row.id => {
                    ledgers.push(ArtifactLedger::Cleanup(Box::new(ScopedCleanupLedger {
                        review,
                        matching_ordinals,
                    })));
                }
                _ => ledgers.push(ArtifactLedger::UnresolvedCleanup),
            }
        } else if row.unresolved {
            ledgers.push(ArtifactLedger::UnresolvedCleanup);
        }
    }
    Ok(ArtifactLedgerPage { ledgers, next })
}
