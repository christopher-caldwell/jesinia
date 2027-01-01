use jesinia_application::{
    LibraryQueries, LibraryWrites,
    storage::{
        StoragePolicyWrites, StorageQueries,
        content::{audio::ContentAudioQueries, *},
    },
};
use jesinia_database::{
    LibrarySchema, SqliteStore, create_empty, library_schema, migrate, open_existing,
    open_read_only,
};
use jesinia_domain::{
    AudioTrack, Correction, ImportBundle, Recording, TrackKind, TranscriptSegment,
    storage::{RetentionPolicy, content::*},
};
use serde_json::json;
use sqlx::{SqlitePool, migrate::Migrator};
use std::{borrow::Cow, path::Path, sync::Arc};

const RECORDING: &str = "content-fixture";

fn service(pool: SqlitePool) -> ContentRetentionService {
    let store = Arc::new(SqliteStore::new(pool));
    ContentRetentionService::new(store.clone(), store)
}

async fn seed(pool: &SqlitePool) {
    let store = SqliteStore::new(pool.clone());
    store
        .import(&ImportBundle {
            recording: Recording {
                id: RECORDING.into(),
                source_key: "fixture:recording".into(),
                source_kind: "meeting".into(),
                source_title: "Synthetic source".into(),
                title_override: Some("Saved title".into()),
                generated_title: None,
                created_at: "2026-12-20T12:00:00Z".into(),
                duration_ms: Some(2000),
                metadata: json!({"fixture":true}),
            },
            tracks: vec![AudioTrack {
                id: "synthetic-track".into(),
                recording_id: RECORDING.into(),
                kind: TrackKind::System,
                path: "synthetic-only.caf".into(),
                start_offset_ms: Some(0),
                sample_rate: Some(16000),
                duration_ms: Some(2000),
                available: true,
                size_bytes: None,
                modified_unix_ms: None,
                provenance: json!({}),
            }],
            segments: vec![TranscriptSegment {
                id: "synthetic-original".into(),
                recording_id: RECORDING.into(),
                run_id: "import:synthetic".into(),
                track_id: None,
                ordinal: 0,
                start_ms: Some(0),
                end_ms: Some(1000),
                text: "Original fixture wording.".into(),
                speaker_claim: None,
                evidence: json!({}),
            }],
            original: json!({"fixture_original":true}),
            warnings: vec![],
        })
        .await
        .unwrap();
    seed_correction(
        pool,
        &Correction {
            id: "synthetic-correction".into(),
            segment_id: "synthetic-original".into(),
            profile_id: None,
            replacement_text: Some("Corrected fixture wording.".into()),
            action: "unknown".into(),
            created_at: "2026-12-22T12:00:00Z".into(),
            batch: None,
        },
    )
    .await;
}

/// Saves a correction the way any library version stores it. The current
/// adapter also expects columns that older fixtures do not have yet.
async fn seed_correction(pool: &SqlitePool, correction: &Correction) {
    sqlx::query("INSERT INTO corrections(id,segment_id,profile_id,data) VALUES(?1,?2,?3,?4)")
        .bind(&correction.id)
        .bind(&correction.segment_id)
        .bind(&correction.profile_id)
        .bind(serde_json::to_string(correction).unwrap())
        .execute(pool)
        .await
        .unwrap();
}

async fn create_library(path: &Path) -> SqlitePool {
    create_empty(path).await.unwrap();
    migrate(path).await.unwrap();
    let pool = open_existing(path).await.unwrap();
    seed(&pool).await;
    pool
}

fn short_policy() -> ContentRetentionPolicy {
    ContentRetentionPolicy {
        defaults: ContentRetentionDefaults {
            audio: AudioRetentionRule::AfterSuccessfulOutcome,
            transcript: TranscriptRetentionRule::AfterAge {
                days: 30.try_into().unwrap(),
            },
        },
        meeting: ContentRetentionOverrides {
            audio: Some(AudioRetentionRule::KeepIndefinitely),
            transcript: None,
        },
        dictation: ContentRetentionOverrides {
            audio: None,
            transcript: Some(TranscriptRetentionRule::KeepIndefinitely),
        },
    }
}

fn protection(id: &str, keep_indefinitely: bool, revision: u64) -> SetContentProtectionInput {
    SetContentProtectionInput {
        recording_id: id.into(),
        keep_indefinitely,
        expected_revision: revision,
    }
}

fn save(revision: u64) -> SaveContentRetentionPolicyInput {
    SaveContentRetentionPolicyInput {
        policy: short_policy(),
        expected_revision: revision,
    }
}

#[tokio::test]
async fn populated_schema_13_changes_only_through_explicit_additive_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    create_empty(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    Migrator {
        migrations: Cow::Owned(
            sqlx::migrate!("./migrations")
                .iter()
                .filter(|m| m.version <= 13)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    seed(&pool).await;
    let store = SqliteStore::new(pool.clone());
    let scratch = store
        .save_retention_policy(
            &RetentionPolicy {
                completed_scratch_after_days: Some(21),
            },
            0,
            "2026-12-23T12:00:00Z",
        )
        .await
        .unwrap()
        .unwrap();
    let detail = serde_json::to_value(store.detail(RECORDING).await.unwrap().unwrap()).unwrap();
    assert!(matches!(
        library_schema(&path).await.unwrap(),
        LibrarySchema::NeedsMigration
    ));
    assert!(service(pool.clone()).policy().await.is_err());
    assert_eq!(
        jesinia_database::verify(&path).await.unwrap()["schema_version"],
        13
    );
    pool.close().await;

    for _ in 0..2 {
        migrate(&path).await.unwrap();
        assert!(matches!(
            library_schema(&path).await.unwrap(),
            LibrarySchema::Ready
        ));
        let pool = open_existing(&path).await.unwrap();
        let store = SqliteStore::new(pool.clone());
        let retention = service(pool.clone());
        assert_eq!(store.retention_policy().await.unwrap(), scratch);
        assert_eq!(
            serde_json::to_value(store.detail(RECORDING).await.unwrap().unwrap()).unwrap(),
            detail
        );
        assert_eq!(
            retention.policy().await.unwrap(),
            ContentRetentionPolicySnapshot {
                policy: ContentRetentionPolicy::default(),
                revision: 0,
                policy_updated_at: None,
            }
        );
        assert_eq!(
            retention.protection(RECORDING).await.unwrap(),
            ContentProtectionSnapshot {
                recording_id: RECORDING.into(),
                keep_indefinitely: false,
                revision: 0,
            }
        );
        let verified = jesinia_database::verify(&path).await.unwrap();
        assert_eq!(verified["schema_version"], 34);
        assert_eq!(verified["integrity"], "ok");
        pool.close().await;
    }
}

#[tokio::test]
async fn independent_clients_share_one_compare_and_save_revision_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.db");
    let pool = create_library(&path).await;
    let other_pool = open_existing(&path).await.unwrap();
    let first = service(pool.clone());
    let second = service(other_pool.clone());
    let saved = first.save_policy(save(0)).await.unwrap();
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.policy, short_policy());
    assert!(saved.policy_updated_at.is_some());
    assert!(matches!(
        second.save_policy(save(0)).await,
        Err(SaveContentRetentionPolicyError::Conflict(_))
    ));

    let (policy, item) = tokio::join!(
        first.save_policy(save(1)),
        second.set_protection(protection(RECORDING, true, 1)),
    );
    match (policy, item) {
        (Ok(saved), Err(SetContentProtectionError::Conflict(_))) => assert_eq!(saved.revision, 2),
        (Err(SaveContentRetentionPolicyError::Conflict(_)), Ok(saved)) => {
            assert_eq!(saved.revision, 2);
            assert!(saved.keep_indefinitely);
        }
        result => panic!("expected one winner and one conflict: {result:?}"),
    }
    let previous_policy_time = second.policy().await.unwrap().policy_updated_at;
    let protected = first
        .set_protection(protection(RECORDING, true, 2))
        .await
        .unwrap();
    assert_eq!(protected.revision, 3);
    assert!(protected.keep_indefinitely);
    assert_eq!(
        second.policy().await.unwrap().policy_updated_at,
        previous_policy_time
    );
    assert!(matches!(
        second.set_protection(protection(RECORDING, false, 2)).await,
        Err(SetContentProtectionError::Conflict(_))
    ));
    assert!(matches!(
        second.save_policy(save(2)).await,
        Err(SaveContentRetentionPolicyError::Conflict(_))
    ));
    pool.close().await;
    other_pool.close().await;

    let reopened = service(open_existing(&path).await.unwrap());
    assert_eq!(reopened.policy().await.unwrap().policy, short_policy());
    assert_eq!(reopened.protection(RECORDING).await.unwrap(), protected);
    let cleared = reopened
        .set_protection(protection(RECORDING, false, 3))
        .await
        .unwrap();
    assert!(!cleared.keep_indefinitely);
    assert_eq!(cleared.revision, 4);
    migrate(&path).await.unwrap();
    assert_eq!(reopened.protection(RECORDING).await.unwrap(), cleared);
    assert_eq!(reopened.policy().await.unwrap().revision, 4);
}

#[tokio::test]
async fn missing_targets_invalid_requests_and_failed_writes_publish_no_revision() {
    let dir = tempfile::tempdir().unwrap();
    let pool = create_library(&dir.path().join("fixture.db")).await;
    let retention = service(pool.clone());
    assert!(matches!(
        retention.protection("missing").await,
        Err(ReadContentProtectionError::NotFound(_))
    ));
    assert!(matches!(
        retention
            .set_protection(protection("missing", true, 0))
            .await,
        Err(SetContentProtectionError::NotFound(_))
    ));
    assert!(matches!(
        retention.set_protection(protection("   ", true, 0)).await,
        Err(SetContentProtectionError::Invalid(_))
    ));
    assert!(matches!(
        retention.save_policy(save(i64::MAX as u64)).await,
        Err(SaveContentRetentionPolicyError::Invalid(_))
    ));
    assert!(matches!(
        retention
            .set_protection(protection(RECORDING, true, u64::MAX))
            .await,
        Err(SetContentProtectionError::Invalid(_))
    ));

    sqlx::query("CREATE TRIGGER reject_protection BEFORE INSERT ON content_protection BEGIN SELECT RAISE(ABORT, 'injected protection failure'); END")
        .execute(&pool).await.unwrap();
    assert!(matches!(
        retention
            .set_protection(protection(RECORDING, true, 0))
            .await,
        Err(SetContentProtectionError::Persistence(_))
    ));
    assert_eq!(retention.policy().await.unwrap().revision, 0);
    assert!(
        !retention
            .protection(RECORDING)
            .await
            .unwrap()
            .keep_indefinitely
    );
    assert_eq!(retention.save_policy(save(0)).await.unwrap().revision, 1);
}

#[tokio::test]
async fn invalid_stored_policy_cannot_turn_into_eligibility() {
    let dir = tempfile::tempdir().unwrap();
    let pool = create_library(&dir.path().join("fixture.db")).await;
    let retention = service(pool.clone());
    let mut invalid = serde_json::to_value(short_policy()).unwrap();
    invalid["defaults"]["transcript"]["days"] = json!(0);
    sqlx::query("UPDATE content_retention_policy SET data = ? WHERE id = 1")
        .bind(invalid.to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        retention.policy().await,
        Err(ReadContentRetentionPolicyError::Persistence(_))
    ));
}

#[tokio::test]
async fn preview_cursor_key_is_installed_explicitly_without_changing_content_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("schema-16.db");
    create_empty(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    Migrator {
        migrations: Cow::Owned(
            sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version <= 16)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    seed(&pool).await;
    let store = SqliteStore::new(pool.clone());
    let retention = service(pool.clone());
    let policy = retention.save_policy(save(0)).await.unwrap();
    let protection = retention
        .set_protection(protection(RECORDING, true, 1))
        .await
        .unwrap();
    let revision = store.current_content_audio_revision().await.unwrap();
    pool.close().await;

    let read_only = open_read_only(&path).await.unwrap();
    let store = SqliteStore::new(read_only.clone());
    assert!(store.content_preview_cursor_key().await.is_err());
    assert_eq!(
        jesinia_database::verify(&path).await.unwrap()["schema_version"],
        16
    );
    read_only.close().await;

    let mut previous_key = None;
    for _ in 0..2 {
        migrate(&path).await.unwrap();
        let read_only = open_read_only(&path).await.unwrap();
        let store = SqliteStore::new(read_only.clone());
        let key = store.content_preview_cursor_key().await.unwrap();
        if let Some(previous_key) = previous_key {
            assert!(
                key == previous_key,
                "repeating migration changed the cursor key"
            );
        }
        previous_key = Some(key);
        let retention = service(read_only.clone());
        assert_eq!(retention.policy().await.unwrap().policy, policy.policy);
        assert_eq!(retention.protection(RECORDING).await.unwrap(), protection);
        assert_eq!(
            store.current_content_audio_revision().await.unwrap(),
            revision
        );
        read_only.close().await;
    }
}
