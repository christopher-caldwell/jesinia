use jesinia_application::{
    CapabilityError, LibraryWrites,
    speakers::SpeakerWrites,
    storage::content::{ContentInventoryService, exact_review::*, inventory::*},
    transcripts::*,
};
use jesinia_database::{SqliteStore, create_empty, migrate, open_existing, open_read_only};
use jesinia_domain::{
    AudioTrack, Correction, ImportBundle, Recording, TranscriptSegment,
    meeting_assistance::{MeetingProvider, MeetingRoute},
};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{path::PathBuf, sync::Arc};
use uuid::Uuid;

const THEN: &str = "2026-01-01T00:00:00Z";

struct Library {
    _directory: tempfile::TempDir,
    database: PathBuf,
    pool: SqlitePool,
    store: Arc<SqliteStore>,
}

impl Library {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("fixture.db");
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let pool = open_existing(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(pool.clone()));
        Self {
            _directory: directory,
            database,
            pool,
            store,
        }
    }
}

struct FakeCleanup;

#[async_trait::async_trait]
impl TranscriptCleanupGeneration for FakeCleanup {
    async fn clean(
        &self,
        _: &MeetingRoute,
        _: &str,
        data: &Value,
        _: &Value,
    ) -> Result<Value, CapabilityError> {
        let segments = data["segments"].as_array().unwrap();
        Ok(json!({
            "segments": segments.iter().map(|row| json!({
                "id": row["id"],
                "text": format!("cleaned {}", row["text"].as_str().unwrap())
            })).collect::<Vec<_>>()
        }))
    }
}

fn bundle(recording: &str) -> ImportBundle {
    ImportBundle {
        recording: Recording {
            id: recording.into(),
            source_key: format!("synthetic:{recording}"),
            source_kind: "meeting".into(),
            source_title: "Synthetic cleanup".into(),
            title_override: None,
            generated_title: None,
            created_at: THEN.into(),
            duration_ms: Some(1000),
            metadata: json!({"capture_mode":"meeting"}),
        },
        tracks: vec![AudioTrack {
            id: format!("{recording}-track"),
            recording_id: recording.into(),
            kind: jesinia_domain::TrackKind::Microphone,
            path: "/synthetic/audio.wav".into(),
            start_offset_ms: Some(0),
            sample_rate: Some(16000),
            duration_ms: Some(1000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: json!({}),
        }],
        segments: vec![TranscriptSegment {
            id: format!("{recording}-segment"),
            recording_id: recording.into(),
            run_id: format!("import:{recording}"),
            track_id: Some(format!("{recording}-track")),
            ordinal: 0,
            start_ms: Some(0),
            end_ms: Some(999),
            text: "Original raw words".into(),
            speaker_claim: None,
            evidence: json!({}),
        }],
        original: json!({"transcript": null}),
        warnings: vec![],
    }
}

#[tokio::test]
async fn cleanup_versions_are_atomic_versioned_and_counted() {
    let library = Library::new().await;
    let recording = "cleanup-recording";
    assert!(library.store.import(&bundle(recording)).await.unwrap());
    library
        .store
        .correct(
            &Correction {
                id: "manual-edit".into(),
                segment_id: format!("{recording}-segment"),
                profile_id: None,
                replacement_text: Some("Esto va a Sarah uh importante.".into()),
                action: "text".into(),
                created_at: THEN.into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let service = TranscriptCleanupService::new(
        library.store.clone(),
        library.store.clone(),
        Arc::new(FakeCleanup),
    );
    let route = MeetingRoute {
        provider: MeetingProvider::Claude,
        model: "sonnet".into(),
    };
    let initial = service.consent().await.unwrap();
    assert_eq!((initial.revision, initial.authorized), (0, false));
    let saved = service
        .save_consent(TranscriptCleanupConsent {
            revision: 0,
            authorized: true,
            route: Some(route.clone()),
        })
        .await
        .unwrap();
    assert_eq!(saved.revision, 1);
    let stale_consent = service
        .save_consent(TranscriptCleanupConsent {
            revision: 0,
            authorized: false,
            route: Some(route.clone()),
        })
        .await
        .unwrap_err();
    assert_eq!(stale_consent.kind(), "conflict");

    let source = service.source(recording).await.unwrap();
    assert_eq!(source.revision, 1);
    assert_eq!(source.correction_sequence, 1);
    assert_eq!(source.rows.len(), 1);
    assert_eq!(source.rows[0].text, "Esto va a Sarah uh importante.");
    let first = service
        .generate(GenerateCleanupInput {
            recording_id: recording.into(),
            expected_revision: source.revision,
            expected_fingerprint: source.fingerprint.clone(),
            regenerated_from: None,
        })
        .await
        .unwrap();
    assert_eq!(first.base_revision, 1);
    assert_eq!(first.base_correction_sequence, 1);
    assert_eq!(service.versions(recording).await.unwrap().len(), 1);
    let fresh = service.compare(recording, &first.id).await.unwrap();
    assert!(!fresh.stale);
    assert_eq!(fresh.changed_count, 1);

    // A later manual edit makes the old expected snapshot and append stale.
    library
        .store
        .correct(
            &Correction {
                id: "second-edit".into(),
                segment_id: format!("{recording}-segment"),
                profile_id: None,
                replacement_text: Some("Edited after cleanup.".into()),
                action: "text".into(),
                created_at: THEN.into(),
                batch: None,
            },
            1,
            None,
        )
        .await
        .unwrap();
    let stale_generation = service
        .generate(GenerateCleanupInput {
            recording_id: recording.into(),
            expected_revision: source.revision,
            expected_fingerprint: source.fingerprint.clone(),
            regenerated_from: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(
        stale_generation,
        TranscriptCleanupError::Stale { actual: 2 }
    ));
    assert!(
        !TranscriptCleanupWrites::append_cleanup_version(library.store.as_ref(), &first)
            .await
            .unwrap()
    );
    let updated = service.source(recording).await.unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.correction_sequence, 2);
    assert_ne!(updated.fingerprint, source.fingerprint);
    let stale = service.compare(recording, &first.id).await.unwrap();
    assert!(stale.stale);

    // Revoking consent stops an otherwise current version from being saved.
    let revoked = service
        .save_consent(TranscriptCleanupConsent {
            revision: 1,
            authorized: false,
            route: Some(route),
        })
        .await
        .unwrap();
    assert_eq!(revoked.revision, 2);
    let mut current_old = first.clone();
    current_old.id = "revoked-version".into();
    current_old.base_revision = updated.revision;
    current_old.base_correction_sequence = updated.correction_sequence;
    current_old.base_fingerprint = updated.fingerprint;
    assert!(
        !TranscriptCleanupWrites::append_cleanup_version(library.store.as_ref(), &current_old)
            .await
            .unwrap()
    );
    assert_eq!(service.versions(recording).await.unwrap().len(), 1);

    let inventory = ContentInventoryService::new(library.store.clone())
        .inspect(recording, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(inventory.snapshot.derived.cleanup_versions, 1);
    let readonly = Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    ));
    let exact = ExactContentReviewService::new(readonly)
        .inspect(recording, ContentInventoryScope::TranscriptOnly)
        .await
        .unwrap();
    assert_eq!(exact.inventory.snapshot.derived.cleanup_versions, 1);
    assert!(
        !exact
            .bindings
            .issues
            .contains_key(&ContentBindingIssue::CleanupVersion)
    );
    sqlx::query(
        "INSERT INTO transcript_cleanup_versions(id,recording_id,data) VALUES ('bad-cleanup',?1,?2)",
    )
    .bind(recording)
    .bind(json!({"id":"different","recording_id":recording,"rows":[]}).to_string())
    .execute(&library.pool)
    .await
    .unwrap();
    let malformed = ExactContentReviewService::new(Arc::new(SqliteStore::new(
        open_read_only(&library.database).await.unwrap(),
    )))
    .inspect(recording, ContentInventoryScope::TranscriptOnly)
    .await
    .unwrap();
    assert_eq!(malformed.inventory.snapshot.derived.cleanup_versions, 2);
    assert_eq!(
        malformed
            .bindings
            .issues
            .get(&ContentBindingIssue::CleanupVersion),
        Some(&1)
    );
}

async fn insert_recording(library: &Library, id: &str) {
    sqlx::query(
        "INSERT INTO recordings(id,source_key,source_kind,source_title,created_at,duration_ms,metadata,original)
         VALUES (?1,?2,'meeting','Fixture','2026-01-01',1000,'{}','{}')",
    )
    .bind(id)
    .bind(format!("synthetic:{id}"))
    .execute(&library.pool)
    .await
    .unwrap();
}

async fn insert_version(library: &Library, id: &str, recording: &str) {
    sqlx::query("INSERT INTO transcript_cleanup_versions(id,recording_id,data) VALUES (?1,?2,?3)")
        .bind(id)
        .bind(recording)
        .bind(json!({"id":id,"recording_id":recording,"rows":[]}).to_string())
        .execute(&library.pool)
        .await
        .unwrap();
}

async fn prepare_deletion(library: &Library, recording: &str, scope: &str) -> (String, String) {
    let review = Uuid::new_v4().to_string();
    let operation = Uuid::new_v4().to_string();
    let digest = vec![7_u8; 32];
    sqlx::query(
        "INSERT INTO content_removal_reviews(id,recording_id,scope,library,summary,created_at_ms)
         VALUES (?1,?2,?3,'{}','{}',0)",
    )
    .bind(&review)
    .bind(recording)
    .bind(scope)
    .execute(&library.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO content_removal_review_evidence(review_id,format_version,payload,digest)
         VALUES (?1,1,?2,?3)",
    )
    .bind(&review)
    .bind(vec![1_u8])
    .bind(&digest)
    .execute(&library.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO content_removal_intents(operation_id,review_id,recording_id,review_revision,format_version,reviewed_digest,authorized_at_ms)
         VALUES (?1,?2,?3,0,1,?4,10)",
    )
    .bind(&operation)
    .bind(&review)
    .bind(recording)
    .bind(&digest)
    .execute(&library.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE content_removal_intents SET state='prepared', prepared_at_ms=20 WHERE operation_id=?1")
        .bind(&operation)
        .execute(&library.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO transcript_deletions(operation_id,review_id,recording_id,scope,review_revision,library_identity,started_at_ms)
         VALUES (?1,?2,?3,?4,0,'fixture',20)",
    )
    .bind(&operation)
    .bind(&review)
    .bind(recording)
    .bind(scope)
    .execute(&library.pool)
    .await
    .unwrap();
    (operation, review)
}

async fn complete_deletion(library: &Library, operation: &str) {
    sqlx::query("UPDATE transcript_deletions SET completed_at_ms=30 WHERE operation_id=?1")
        .bind(operation)
        .execute(&library.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn transcript_and_recording_deletion_retire_every_cleanup_version() {
    let library = Library::new().await;
    for id in [
        "transcript-recording",
        "whole-recording",
        "prepared-recording",
        "other",
    ] {
        insert_recording(&library, id).await;
    }
    insert_version(&library, "transcript-version", "transcript-recording").await;
    insert_version(&library, "whole-version", "whole-recording").await;
    insert_version(&library, "prepared-version", "prepared-recording").await;
    insert_version(&library, "other-version", "other").await;

    let (transcript_operation, _) =
        prepare_deletion(&library, "transcript-recording", "transcript_only").await;
    complete_deletion(&library, &transcript_operation).await;
    let count = |recording: &'static str| {
        let pool = library.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM transcript_cleanup_versions WHERE recording_id=?1",
            )
            .bind(recording)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    assert_eq!(count("transcript-recording").await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM recordings WHERE id='transcript-recording'"
        )
        .fetch_one(&library.pool)
        .await
        .unwrap(),
        1
    );
    assert_eq!(count("other").await, 1);

    let (whole_operation, _) =
        prepare_deletion(&library, "whole-recording", "whole_recording").await;
    complete_deletion(&library, &whole_operation).await;
    assert_eq!(count("whole-recording").await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM recordings WHERE id='whole-recording'")
            .fetch_one(&library.pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(count("other").await, 1);

    // Prepared removal freezes cleanup version inserts, updates and deletes.
    let (_prepared_operation, _) =
        prepare_deletion(&library, "prepared-recording", "transcript_only").await;
    let insert = sqlx::query(
        "INSERT INTO transcript_cleanup_versions(id,recording_id,data) VALUES ('blocked','prepared-recording','{}')",
    )
    .execute(&library.pool)
    .await;
    assert!(insert.is_err());
    let update =
        sqlx::query("UPDATE transcript_cleanup_versions SET data='{}' WHERE id='prepared-version'")
            .execute(&library.pool)
            .await;
    assert!(update.is_err());
    let delete = sqlx::query("DELETE FROM transcript_cleanup_versions WHERE id='prepared-version'")
        .execute(&library.pool)
        .await;
    assert!(delete.is_err());
    assert_eq!(count("prepared-recording").await, 1);
    assert_eq!(count("other").await, 1);
}
