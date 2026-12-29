use super::*;
use async_trait::async_trait;
use parakeet_application::meeting_assistance::*;
use parakeet_domain::meeting_assistance::*;

async fn automatic_publication_is_current(
    db: &mut sqlx::SqliteConnection,
    publication: AutomaticMeetingPublication<'_>,
) -> Result<bool, PersistenceError> {
    let saved = crate::runs::candidates::current_publication(
        db,
        publication.recording_id,
        publication.candidate_id,
    )
    .await?;
    if !saved.is_some_and(|saved| {
        saved.current_revision == saved.revision
            && saved.finalization_id.as_deref() == Some(publication.finalization_id)
    }) {
        return Ok(false);
    }
    sqlx::query_file_scalar!(
        "src/meeting_assistance/automatic_plan.sql",
        publication.recording_id,
        publication.finalization_id
    )
    .fetch_one(db)
    .await
    .map_err(PersistenceError::new)
}

#[async_trait]
impl MeetingAssistanceQueries for SqliteStore {
    async fn assistance_preferences(
        &self,
    ) -> Result<MeetingAssistancePreferences, PersistenceError> {
        sqlx::query_file_scalar!("src/meeting_assistance/preferences.sql")
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .map(|data| decode(&data))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    async fn notes_templates(&self) -> Result<Vec<NotesTemplate>, PersistenceError> {
        sqlx::query_file_scalar!("src/meeting_assistance/templates.sql")
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .iter()
            .map(|data| decode(data))
            .collect()
    }

    async fn notes_revisions(
        &self,
        recording_id: &str,
    ) -> Result<Vec<SavedMeetingNotes>, PersistenceError> {
        sqlx::query_file_scalar!("src/meeting_assistance/revisions.sql", recording_id)
            .fetch_all(&self.pool)
            .await
            .map_err(PersistenceError::new)?
            .iter()
            .map(|data| decode(data))
            .collect()
    }

    async fn automatic_publication_is_current(
        &self,
        publication: AutomaticMeetingPublication<'_>,
    ) -> Result<bool, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let eligible = automatic_publication_is_current(&mut tx, publication).await?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(eligible)
    }

    async fn automatic_assistance(
        &self,
        recording_id: &str,
    ) -> Result<Vec<AutomaticAssistance>, PersistenceError> {
        sqlx::query_file_as!(
            AutomaticAssistance,
            "src/meeting_assistance/automatic.sql",
            recording_id
        )
        .fetch_all(&self.pool)
        .await
        .map_err(PersistenceError::new)
    }
}

#[async_trait]
impl MeetingAssistanceWrites for SqliteStore {
    async fn save_assistance_preferences(
        &self,
        preferences: &MeetingAssistancePreferences,
    ) -> Result<bool, PersistenceError> {
        let revision = i64::try_from(preferences.revision).map_err(PersistenceError::new)?;
        let mut saved = preferences.clone();
        saved.revision = preferences.revision + 1;
        let data = encode(&saved)?;
        Ok(sqlx::query_file!(
            "src/meeting_assistance/save_preferences.sql",
            revision,
            data
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected()
            == 1)
    }

    async fn save_notes_template(&self, template: &NotesTemplate) -> Result<(), PersistenceError> {
        let data = encode(template)?;
        sqlx::query_file!(
            "src/meeting_assistance/save_template.sql",
            template.id,
            template.name,
            data
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn append_notes(&self, notes: &SavedMeetingNotes) -> Result<(), PersistenceError> {
        let data = encode(notes)?;
        sqlx::query_file!(
            "src/meeting_assistance/append_notes.sql",
            notes.id,
            notes.recording_id,
            data
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        Ok(())
    }

    async fn publish_generated_title(
        &self,
        recording: &Recording,
        title: &str,
    ) -> Result<bool, PersistenceError> {
        Ok(sqlx::query_file!(
            "src/meeting_assistance/publish_title.sql",
            recording.id,
            recording.source_title,
            recording.generated_title,
            title
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?
        .rows_affected()
            == 1)
    }

    async fn claim_automatic(
        &self,
        publication: AutomaticMeetingPublication<'_>,
        kind: &str,
        started_at: &str,
    ) -> Result<bool, PersistenceError> {
        // Arbitrate consent, membership and insertion under the same write lock.
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let preferences: MeetingAssistancePreferences =
            sqlx::query_file_scalar!("src/meeting_assistance/preferences.sql")
                .fetch_optional(&mut *tx)
                .await
                .map_err(PersistenceError::new)?
                .map(|data| decode(&data))
                .transpose()?
                .unwrap_or_default();
        let enabled = preferences.authorized
            && preferences.route.is_some()
            && match kind {
                "title" => preferences.automatic_titles,
                "notes" => preferences.automatic_notes,
                _ => false,
            };
        if !enabled || !automatic_publication_is_current(&mut tx, publication).await? {
            return Ok(false);
        }
        let result = sqlx::query_file!(
            "src/meeting_assistance/claim_automatic.sql",
            publication.recording_id,
            publication.finalization_id,
            kind,
            started_at
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(result.rows_affected() == 1)
    }

    async fn settle_automatic(
        &self,
        recording_id: &str,
        finalization_id: &str,
        kind: &str,
        outcome: &str,
    ) -> Result<(), PersistenceError> {
        sqlx::query_file!(
            "src/meeting_assistance/settle_automatic.sql",
            recording_id,
            finalization_id,
            kind,
            outcome
        )
        .execute(&self.pool)
        .await
        .map_err(PersistenceError::new)?;
        Ok(())
    }
}
