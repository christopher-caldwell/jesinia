use super::*;
use parakeet_application::storage::content::{
    audio::ContentAudioQueries, evidence::ContentFactsRevision, removal::*,
};
use std::os::unix::fs::MetadataExt;

#[async_trait::async_trait]
impl AudioRemovalPlanQueries for SqliteStore {
    async fn audio_removal_plan(
        &self,
        id: &str,
    ) -> Result<Option<AudioRemovalPlan>, PersistenceError> {
        let mut connection = self.pool.acquire().await.map_err(PersistenceError::new)?;
        load_plan(&mut connection, id).await
    }
}

async fn load_plan(
    connection: &mut sqlx::SqliteConnection,
    id: &str,
) -> Result<Option<AudioRemovalPlan>, PersistenceError> {
    let row = sqlx::query_file!("src/storage/show_owned_audio_removal_plan.sql", id)
        .fetch_optional(connection)
        .await
        .map_err(PersistenceError::new)?;
    let Some(row) = row else { return Ok(None) };
    let evidence: AudioRemovalEvidence = decode(&row.evidence)?;
    if evidence.id != id
        || evidence.recording_id != row.recording_id
        || evidence.computed_digest().map_err(PersistenceError::new)? != row.digest
    {
        return Err(PersistenceError::new(std::io::Error::other(
            "invalid saved audio removal review evidence",
        )));
    }
    let state = if let Some(at_ms) = row.settled_at_ms {
        AudioRemovalPlanState::Settled { at_ms }
    } else {
        match (
            row.restored_at_ms,
            row.cancelled_at_ms,
            row.reserved_plan_id,
        ) {
            (Some(at_ms), _, _) => AudioRemovalPlanState::Restored { at_ms },
            (None, Some(at_ms), _) => AudioRemovalPlanState::Cancelled { at_ms },
            (None, None, Some(reserved)) if reserved == id => AudioRemovalPlanState::Reserved,
            (None, None, Some(_)) => AudioRemovalPlanState::CompetingIntent,
            (None, None, None) => AudioRemovalPlanState::Reviewed,
        }
    };
    Ok(Some(AudioRemovalPlan {
        evidence,
        digest: row.digest,
        state,
    }))
}

#[async_trait::async_trait]
impl AudioRemovalPlanWrites for SqliteStore {
    async fn insert_audio_removal_plan(
        &self,
        plan: &AudioRemovalPlan,
    ) -> Result<InsertAudioRemovalPlan, PersistenceError> {
        let evidence = &plan.evidence;
        if plan.state != AudioRemovalPlanState::Reviewed
            || !self.matches_audio_removal_library(&evidence.scope).await?
        {
            return Err(PersistenceError::new(std::io::Error::other(
                "audio removal review library mismatch",
            )));
        }
        let data = encode(evidence)?;
        let policy = i64::try_from(evidence.revision.policy).map_err(PersistenceError::new)?;
        let generation =
            i64::try_from(evidence.revision.evidence).map_err(PersistenceError::new)?;
        let inserted = sqlx::query_file_scalar!(
            "src/storage/insert_owned_audio_removal_plan.sql",
            evidence.id,
            evidence.recording_id,
            data,
            plan.digest,
            policy,
            generation
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        if inserted.is_some() {
            return Ok(InsertAudioRemovalPlan::Inserted);
        }
        let reserved = sqlx::query_file_scalar!(
            "src/storage/has_owned_audio_removal_intent.sql",
            evidence.recording_id
        )
        .fetch_one(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        if reserved {
            return Ok(InsertAudioRemovalPlan::Reserved);
        }
        Ok(InsertAudioRemovalPlan::Stale(
            self.current_content_audio_revision().await?,
        ))
    }

    async fn cancel_audio_removal_plan(
        &self,
        id: &str,
        at_ms: i64,
    ) -> Result<Option<AudioRemovalPlan>, PersistenceError> {
        sqlx::query_file_scalar!("src/storage/cancel_owned_audio_removal_plan.sql", id, at_ms)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        self.audio_removal_plan(id).await
    }
}

pub struct SqliteAudioRemovalUnit {
    pub(super) transaction: sqlx::Transaction<'static, sqlx::Sqlite>,
}

#[async_trait::async_trait]
impl AudioRemovalRevalidationUnit for SqliteAudioRemovalUnit {
    async fn commit(self) -> Result<(), PersistenceError> {
        self.transaction
            .commit()
            .await
            .map_err(PersistenceError::new)
    }
}

#[async_trait::async_trait]
impl OwnedAudioLibraryBinding for SqliteStore {
    async fn matches_audio_removal_library(
        &self,
        scope: &OwnedAudioScope,
    ) -> Result<bool, PersistenceError> {
        let options = self.pool.connect_options();
        let database = tokio::fs::canonicalize(options.get_filename())
            .await
            .map_err(PersistenceError::new)?;
        let meta = tokio::fs::symlink_metadata(&database)
            .await
            .map_err(PersistenceError::new)?;
        Ok(database == std::path::Path::new(&scope.canonical_database)
            && meta.is_file()
            && meta.dev() == scope.database_identity.device
            && meta.ino() == scope.database_identity.inode)
    }
}

#[async_trait::async_trait]
impl AudioRemovalRevalidationStore for SqliteStore {
    type Unit = SqliteAudioRemovalUnit;

    async fn begin_audio_removal_revalidation(&self) -> Result<Self::Unit, PersistenceError> {
        Ok(SqliteAudioRemovalUnit {
            transaction: self
                .pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map_err(PersistenceError::new)?,
        })
    }

    async fn locked_audio_removal_snapshot(
        &self,
        unit: &mut Self::Unit,
        id: &str,
    ) -> Result<(Option<AudioRemovalPlan>, ContentFactsRevision), PersistenceError> {
        let plan = load_plan(&mut unit.transaction, id).await?;
        let revision = super::content_audio::revision(&mut unit.transaction).await?;
        Ok((plan, revision))
    }
}
