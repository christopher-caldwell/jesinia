use super::{content_removal::SqliteAudioRemovalUnit, *};
use parakeet_application::storage::content::{
    inventory::ContentInventoryScope,
    removal::{AudioRemovalRevalidationStore, AudioRemovalRevalidationUnit},
    removal_review::*,
};
use uuid::Uuid;

struct ReviewRow {
    id: String,
    recording_id: String,
    scope: String,
    library: String,
    summary: String,
    created_at_ms: i64,
    revision: i64,
    cancelled_at_ms: Option<i64>,
}

impl ReviewRow {
    fn decoded(self) -> Result<StoredContentRemovalReview, PersistenceError> {
        let id = Uuid::parse_str(&self.id).map_err(PersistenceError::new)?;
        let scope = decode_scope(&self.scope)?;
        Ok(StoredContentRemovalReview {
            selection: ContentRemovalReviewSelection {
                key: ContentRemovalReviewKey {
                    id,
                    recording_id: self.recording_id,
                    scope,
                },
                library: decode(&self.library)?,
            },
            receipt: ContentRemovalReviewReceipt {
                id,
                scope,
                revision: self.revision,
                created_at_ms: self.created_at_ms,
                cancelled_at_ms: self.cancelled_at_ms,
                summary: decode(&self.summary)?,
            },
        })
    }
}

pub(super) fn decode_scope(raw: &str) -> Result<ContentInventoryScope, PersistenceError> {
    match raw {
        "transcript_only" => Ok(ContentInventoryScope::TranscriptOnly),
        "whole_recording" => Ok(ContentInventoryScope::WholeRecording),
        _ => Err(PersistenceError::new(std::io::Error::other(
            "invalid saved content review scope",
        ))),
    }
}

async fn read(
    db: &mut sqlx::SqliteConnection,
    id: Uuid,
) -> Result<Option<StoredContentRemovalReview>, PersistenceError> {
    let id = id.to_string();
    sqlx::query_file_as!(ReviewRow, "src/storage/read_content_removal_review.sql", id)
        .fetch_optional(db)
        .await
        .map_err(PersistenceError::new)?
        .map(ReviewRow::decoded)
        .transpose()
}

#[async_trait::async_trait]
impl ContentRemovalReviewQueries for SqliteStore {
    async fn saved_content_removal_review(
        &self,
        id: Uuid,
    ) -> Result<Option<StoredContentRemovalReview>, PersistenceError> {
        let mut connection = self.pool.acquire().await.map_err(PersistenceError::new)?;
        read(&mut connection, id).await
    }
}

#[async_trait::async_trait]
impl ContentRemovalReviewStore for SqliteStore {
    type Unit = SqliteAudioRemovalUnit;

    async fn begin_content_review_write(&self) -> Result<Self::Unit, PersistenceError> {
        self.begin_audio_removal_revalidation().await
    }

    async fn commit_content_review_write(&self, unit: Self::Unit) -> Result<(), PersistenceError> {
        unit.commit().await
    }

    async fn content_removal_review_in(
        &self,
        unit: &mut Self::Unit,
        id: Uuid,
    ) -> Result<Option<StoredContentRemovalReview>, PersistenceError> {
        read(&mut unit.transaction, id).await
    }

    async fn insert_content_removal_review(
        &self,
        unit: &mut Self::Unit,
        id: Uuid,
        manifest: &ContentReviewManifest,
        summary: &ContentRemovalManifestSummary,
        at_ms: i64,
    ) -> Result<ContentRemovalReviewReceipt, PersistenceError> {
        let id = id.to_string();
        let recording = manifest.database_stamp().recording_id();
        let scope = match manifest.database_stamp().scope() {
            ContentInventoryScope::TranscriptOnly => "transcript_only",
            ContentInventoryScope::WholeRecording => "whole_recording",
        };
        let library = encode(manifest.library())?;
        let summary = encode(summary)?;
        let row = sqlx::query_file_as!(
            ReviewRow,
            "src/storage/insert_content_removal_review.sql",
            id,
            recording,
            scope,
            library,
            summary,
            at_ms
        )
        .fetch_one(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        let version = ContentReviewManifest::FORMAT_VERSION;
        let payload = manifest.payload();
        let digest = manifest.digest().as_slice();
        sqlx::query_file!(
            "src/storage/insert_content_removal_review_evidence.sql",
            id,
            version,
            payload,
            digest
        )
        .execute(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        Ok(row.decoded()?.receipt)
    }

    async fn cancel_content_removal_review(
        &self,
        unit: &mut Self::Unit,
        id: Uuid,
        expected_revision: i64,
        at_ms: i64,
    ) -> Result<ContentRemovalReviewCancellation, PersistenceError> {
        let id = id.to_string();
        let updated = sqlx::query_file_as!(
            ReviewRow,
            "src/storage/cancel_content_removal_review.sql",
            id,
            expected_revision,
            at_ms
        )
        .fetch_optional(&mut *unit.transaction)
        .await
        .map_err(PersistenceError::new)?;
        if let Some(row) = updated {
            return Ok(ContentRemovalReviewCancellation::Cancelled(
                row.decoded()?.receipt,
            ));
        }
        let reserved =
            sqlx::query_file_scalar!("src/storage/content_review_has_pending_intent.sql", id)
                .fetch_one(&mut *unit.transaction)
                .await
                .map_err(PersistenceError::new)?;
        Ok(if reserved {
            ContentRemovalReviewCancellation::Reserved
        } else {
            ContentRemovalReviewCancellation::Conflict
        })
    }
}
