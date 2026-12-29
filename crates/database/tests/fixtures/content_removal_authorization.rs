use super::{
    capture_source_inventory::captured_sidecars,
    durable_content_removal_review::{
        PauseAt, PausedStore, cancel, save, saved, selection, service,
    },
    exact_owned_files::gate,
    locked_audio_review::{approval, review, service as audio_revalidation},
    *,
};
use parakeet_application::{
    PersistenceError,
    storage::content::{
        inventory::{
            ContentInventoryScope::{self, TranscriptOnly, WholeRecording},
            InventoryDependency,
        },
        removal::{AudioRemovalPlan, OwnedAudioScope, RecordAudioRemovalIntentError},
        removal_review::*,
    },
};
use sqlx::migrate::Migrator;
use std::{borrow::Cow, time::Instant};
use uuid::Uuid;

pub(super) fn confirm(review: &ContentRemovalReviewSelection) -> ConfirmContentRemovalInput {
    ConfirmContentRemovalInput {
        selection: ContentRemovalIntentSelection {
            operation_id: Uuid::new_v4(),
            review: review.clone(),
            expected_revision: 0,
        },
        at_ms: NOW + 2,
    }
}

pub(super) fn authorized(
    outcome: ConfirmContentRemovalOutcome,
) -> ContentRemovalAuthorizationReceipt {
    match outcome {
        ConfirmContentRemovalOutcome::Authorized(receipt) => receipt,
        ConfirmContentRemovalOutcome::Blocked(report) => panic!("blocked: {:?}", report.blockers),
    }
}

pub(super) async fn save_review(
    library: &Library,
    recording: &str,
    scope: ContentInventoryScope,
) -> ContentRemovalReviewSelection {
    let selected = selection(library, recording, scope).await;
    let worker = service(library, library.store.clone()).await;
    saved(
        worker
            .save(save(&selected, ReviewMarkerProvision::ExistingOnly))
            .await
            .unwrap(),
    );
    selected
}

async fn intent_count(library: &Library) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM content_removal_intents")
        .fetch_one(&library.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn confirmation_withdrawal_and_replay_cover_both_scopes_and_redact_evidence() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let other = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    captured_sidecars(&library, &other, B);
    gate(&library).await;
    let transcript = save_review(&library, &seed.id, TranscriptOnly).await;
    let whole = save_review(&library, &seed.id, WholeRecording).await;
    let unrelated = save_review(&library, &other.id, WholeRecording).await;
    let worker = service(&library, library.store.clone()).await;
    let revision = library
        .store
        .current_content_audio_revision()
        .await
        .unwrap();

    let request = confirm(&transcript);
    let selected = request.selection.clone();
    let receipt = authorized(worker.confirm(request).await.unwrap());
    assert_eq!(receipt.scope, TranscriptOnly);
    assert_eq!(receipt.operation_id, selected.operation_id);
    assert_eq!(receipt.review_id, transcript.key.id);
    assert_eq!(receipt.review_revision, 0);
    let (bound, saved): (Vec<u8>, Vec<u8>) = sqlx::query_as(
        "SELECT i.reviewed_digest, e.digest FROM content_removal_intents i
         JOIN content_removal_review_evidence e ON e.review_id=i.review_id WHERE operation_id=?1",
    )
    .bind(receipt.operation_id.to_string())
    .fetch_one(&library.pool)
    .await
    .unwrap();
    assert_eq!(bound, saved);
    let metadata = serde_json::to_string(&receipt).unwrap();
    for private in [
        "digest",
        "payload",
        "canonical_root",
        &seed.id,
        "microphone-raw",
    ] {
        assert!(!metadata.contains(private));
    }

    assert!(matches!(
        worker.confirm(confirm(&whole)).await,
        Err(ContentRemovalIntentError::CompetingIntent)
    ));
    assert!(matches!(
        worker.cancel(cancel(&transcript, 0)).await,
        Err(ContentRemovalReviewPersistenceError::Reserved)
    ));
    let another = authorized(worker.confirm(confirm(&unrelated)).await.unwrap());
    let page = worker
        .pending_intents(&selected.review.library, None)
        .await
        .unwrap();
    assert_eq!(page.intents.len(), 2);
    assert!(page.intents.contains(&receipt) && page.intents.contains(&another));
    assert_eq!(page.next, None);
    let discovered = page
        .intents
        .into_iter()
        .find(|item| item.operation_id == receipt.operation_id)
        .unwrap();

    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let worker = service(&library, reopened).await;
    let mut wrong = selected.clone();
    wrong.review = whole.clone();
    assert!(matches!(
        worker
            .confirm(ConfirmContentRemovalInput {
                selection: wrong,
                at_ms: NOW + 3
            })
            .await,
        Err(ContentRemovalIntentError::OperationConflict)
    ));
    let retry = authorized(
        worker
            .confirm(ConfirmContentRemovalInput {
                selection: selected.clone(),
                at_ms: NOW + 3,
            })
            .await
            .unwrap(),
    );
    assert_eq!(retry, receipt);

    for at_ms in [NOW + 4, NOW + 5] {
        let status = worker
            .withdraw(WithdrawContentRemovalInput {
                receipt: discovered.clone(),
                library: selected.review.library.clone(),
                at_ms,
            })
            .await
            .unwrap();
        assert_eq!(status.receipt, receipt);
        assert_eq!(status.withdrawn_at_ms, Some(NOW + 4));
    }
    worker.cancel(cancel(&transcript, 0)).await.unwrap();
    assert_eq!(
        authorized(
            worker
                .confirm(ConfirmContentRemovalInput {
                    selection: selected.clone(),
                    at_ms: NOW + 6,
                })
                .await
                .unwrap()
        ),
        receipt
    );
    assert_eq!(
        worker
            .intent_status(&selected)
            .await
            .unwrap()
            .withdrawn_at_ms,
        Some(NOW + 4)
    );
    assert_eq!(
        authorized(worker.confirm(confirm(&whole)).await.unwrap()).scope,
        WholeRecording
    );
    let page = worker.pending_intents(&whole.library, None).await.unwrap();
    assert_eq!(page.intents.len(), 2);
    assert!(!page.intents.contains(&receipt));
    assert_eq!(intent_count(&library).await, 3);
    assert_eq!(
        library
            .store
            .current_content_audio_revision()
            .await
            .unwrap(),
        revision
    );
    assert!(seed.path.is_file() && other.path.is_file());
    assert!(!library.root.join(".owned-audio-recovery").exists());
}

#[tokio::test]
async fn missing_tampered_and_stale_saved_proofs_cannot_authorize() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let worker = service(&library, library.store.clone()).await;
    for mutation in [
        "UPDATE content_removal_review_evidence SET payload=x'7b7d' WHERE review_id=?1",
        "UPDATE content_removal_review_evidence SET digest=zeroblob(32) WHERE review_id=?1",
        "UPDATE content_removal_review_evidence SET format_version=99 WHERE review_id=?1",
        "UPDATE content_removal_reviews SET summary=json_set(summary,'$.proposed_files',999) WHERE id=?1",
        "DELETE FROM content_removal_review_evidence WHERE review_id=?1",
    ] {
        let selected = save_review(&library, &seed.id, WholeRecording).await;
        // Simulate tampering of a disposable database, including its protections.
        sqlx::query("DROP TRIGGER IF EXISTS content_removal_review_evidence_immutable")
            .execute(&library.pool)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER IF EXISTS content_removal_review_cancel_only")
            .execute(&library.pool)
            .await
            .unwrap();
        sqlx::query(mutation)
            .bind(selected.key.id.to_string())
            .execute(&library.pool)
            .await
            .unwrap();
        let error = worker.confirm(confirm(&selected)).await;
        if mutation.starts_with("DELETE") {
            assert!(matches!(
                error,
                Err(ContentRemovalIntentError::MissingEvidence)
                    | Err(ContentRemovalIntentError::Review(
                        ContentRemovalReviewPersistenceError::NotFound
                    ))
            ));
        } else {
            assert!(matches!(
                error,
                Err(ContentRemovalIntentError::ChangedProof)
            ));
        }
        assert_eq!(intent_count(&library).await, 0);
    }

    let selected = save_review(&library, &seed.id, TranscriptOnly).await;
    let mut stale_revision = confirm(&selected);
    stale_revision.selection.expected_revision = 1;
    assert!(matches!(
        worker.confirm(stale_revision).await,
        Err(ContentRemovalIntentError::StaleReview { actual: 0 })
    ));
    fs::write(
        seed.path.with_file_name("transcript.json"),
        b"{\"rawTranscript\":\"changed synthetic file\"}",
    )
    .unwrap();
    assert!(matches!(
        worker.confirm(confirm(&selected)).await,
        Err(ContentRemovalIntentError::ChangedProof)
    ));
    let fresh = save_review(&library, &seed.id, TranscriptOnly).await;
    sqlx::query("UPDATE recordings SET generated_title='late synthetic title' WHERE id=?1")
        .bind(&seed.id)
        .execute(&library.pool)
        .await
        .unwrap();
    assert!(matches!(
        worker.confirm(confirm(&fresh)).await,
        Err(ContentRemovalIntentError::ChangedProof)
    ));
    assert_eq!(intent_count(&library).await, 0);
}

#[async_trait::async_trait]
impl ContentRemovalIntentStore for PausedStore {
    async fn saved_content_review_evidence(
        &self,
        review: Uuid,
    ) -> Result<Option<SavedContentReviewEvidence>, PersistenceError> {
        self.inner.saved_content_review_evidence(review).await
    }

    async fn saved_content_removal_intent(
        &self,
        operation: Uuid,
    ) -> Result<Option<StoredContentRemovalIntent>, PersistenceError> {
        self.inner.saved_content_removal_intent(operation).await
    }

    async fn pending_content_removal_intents(
        &self,
        library: &OwnedAudioScope,
        after: Option<Uuid>,
    ) -> Result<PendingContentRemovalPage, PersistenceError> {
        self.inner
            .pending_content_removal_intents(library, after)
            .await
    }

    async fn content_removal_intent_in(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
    ) -> Result<Option<StoredContentRemovalIntent>, PersistenceError> {
        self.inner.content_removal_intent_in(unit, operation).await
    }

    async fn content_manifest_matches_in(
        &self,
        unit: &mut Self::Unit,
        review: Uuid,
        manifest: &ContentReviewManifest,
    ) -> Result<bool, PersistenceError> {
        self.inner
            .content_manifest_matches_in(unit, review, manifest)
            .await
    }

    async fn reserve_content_removal_intent(
        &self,
        unit: &mut Self::Unit,
        input: &ConfirmContentRemovalInput,
    ) -> Result<Option<ContentRemovalAuthorizationReceipt>, PersistenceError> {
        let result = self
            .inner
            .reserve_content_removal_intent(unit, input)
            .await?;
        self.pause(PauseAt::AfterInsert).await;
        Ok(result)
    }

    async fn withdraw_content_removal_intent(
        &self,
        unit: &mut Self::Unit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError> {
        self.inner
            .withdraw_content_removal_intent(unit, operation, at_ms)
            .await
    }
}

#[tokio::test]
async fn checked_writer_rejects_cancellation_and_evidence_changes_after_held_proof() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    for change in ["cancel", "sqlite", "payload"] {
        let selected = save_review(&library, &seed.id, TranscriptOnly).await;
        let (store, entered, resume) = PausedStore::new(&library, PauseAt::BeforeWriter);
        let paused = service(&library, store).await;
        let request = confirm(&selected);
        let caller = tokio::spawn(async move { paused.confirm(request).await });
        entered.await.unwrap();
        match change {
            "cancel" => {
                let ordinary = service(&library, library.store.clone()).await;
                ordinary.cancel(cancel(&selected, 0)).await.unwrap();
            }
            "sqlite" => {
                sqlx::query(
                    "UPDATE recordings SET generated_title='synthetic writer race' WHERE id=?1",
                )
                .bind(&seed.id)
                .execute(&library.pool)
                .await
                .unwrap();
            }
            _ => {
                sqlx::query("DROP TRIGGER content_removal_review_evidence_immutable")
                    .execute(&library.pool)
                    .await
                    .unwrap();
                sqlx::query(
                    "UPDATE content_removal_review_evidence SET payload=x'7b7d' WHERE review_id=?1",
                )
                .bind(selected.key.id.to_string())
                .execute(&library.pool)
                .await
                .unwrap();
            }
        }
        resume.send(()).unwrap();
        let result = caller.await.unwrap();
        match change {
            "cancel" => assert!(matches!(
                result,
                Err(ContentRemovalIntentError::CancelledReview)
            )),
            "sqlite" => assert!(matches!(
                result,
                Err(ContentRemovalIntentError::Review(
                    ContentRemovalReviewPersistenceError::StaleEvidence
                ))
            )),
            _ => assert!(matches!(
                result,
                Err(ContentRemovalIntentError::ChangedProof)
            )),
        }
        assert_eq!(intent_count(&library).await, 0);
    }
}

async fn old_audio_reservation(
    library: &Library,
    audio: &AudioRemovalPlan,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO owned_audio_removal_intents
        (plan_id, recording_id, reviewed_digest, evidence, intended_at_ms)
        SELECT id,recording_id,digest,evidence,?2 FROM owned_audio_removal_plans WHERE id=?1",
    )
    .bind(&audio.evidence.id)
    .bind(NOW + 2)
    .execute(&library.pool)
    .await
    .map(|_| ())
}

#[tokio::test]
async fn audio_and_content_reservations_serialize_in_both_writer_orders() {
    for content_wins in [false, true] {
        let library = Library::new().await;
        let seed = library.seed(A, None, &TEXT).await;
        captured_sidecars(&library, &seed, A);
        let gate = gate(&library).await;
        let audio = review(&library, &seed).await;
        let selected = save_review(&library, &seed.id, WholeRecording).await;
        let (store, entered, resume) = PausedStore::new(
            &library,
            if content_wins {
                PauseAt::AfterInsert
            } else {
                PauseAt::BeforeWriter
            },
        );
        let worker = service(&library, store).await;
        let request = confirm(&selected);
        let confirmation = request.selection.clone();
        let caller = tokio::spawn(async move { worker.confirm(request).await });
        entered.await.unwrap();

        if content_wins {
            caller.abort();
            assert!(gate.acquire(false).await.is_err());
            // Emulate an older writer whose statement does not check the new intent table.
            let audio_id = audio.evidence.id.clone();
            let pool = library.pool.clone();
            let competing = tokio::spawn(async move {
                sqlx::query("INSERT INTO owned_audio_removal_intents
                    (plan_id, recording_id, reviewed_digest, evidence, intended_at_ms)
                    SELECT id,recording_id,digest,evidence,?2 FROM owned_audio_removal_plans WHERE id=?1")
                    .bind(audio_id).bind(NOW + 3).execute(&pool).await
            });
            resume.send(()).unwrap();
            let rejection = competing.await.unwrap().unwrap_err();
            assert!(
                rejection
                    .to_string()
                    .contains("pending content removal intent")
            );
            let worker = service(&library, library.store.clone()).await;
            let receipt = authorized(
                worker
                    .confirm(ConfirmContentRemovalInput {
                        selection: confirmation,
                        at_ms: NOW + 4,
                    })
                    .await
                    .unwrap(),
            );
            assert_eq!(receipt.authorized_at_ms, NOW + 2);
            assert_eq!(intent_count(&library).await, 1);
            let store = library.store.clone();
            let ordinary = audio_revalidation(&library)
                .with_revalidated(approval(&audio), |held| async move {
                    held.record_intent(&*store, NOW + 5).await
                })
                .await
                .unwrap();
            assert!(matches!(
                ordinary,
                Err(RecordAudioRemovalIntentError::ReservationConflict)
            ));
        } else {
            old_audio_reservation(&library, &audio).await.unwrap();
            resume.send(()).unwrap();
            assert!(matches!(
                caller.await.unwrap(),
                Err(ContentRemovalIntentError::Review(
                    ContentRemovalReviewPersistenceError::StaleEvidence
                ))
            ));
            let worker = service(&library, library.store.clone()).await;
            assert!(matches!(worker.confirm(confirm(&selected)).await.unwrap(),
                ConfirmContentRemovalOutcome::Blocked(report) if report.blockers.contains(
                    &ContentRemovalReviewBlocker::Dependency(InventoryDependency::LiveAudioJournal))));
            assert_eq!(intent_count(&library).await, 0);
        }
        assert!(seed.path.is_file());
        assert!(!library.root.join(".owned-audio-recovery").exists());
    }
}

#[tokio::test]
async fn populated_0023_upgrade_authorizes_long_review_and_preserves_durable_receipts() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let database = root.join("fixture.db");
    create_empty(&database).await.unwrap();
    let pool = open_existing(&database).await.unwrap();
    Migrator {
        migrations: Cow::Owned(
            sqlx::migrate!("./migrations")
                .iter()
                .filter(|m| m.version <= 23)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    let store = Arc::new(SqliteStore::new(pool.clone()));
    let library = Library {
        _directory: directory,
        root,
        database,
        pool,
        store,
    };
    let text = vec!["synthetic transcript for authorization"; 1602];
    let seed = library.seed(A, None, &text).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let review = save_review(&library, &seed.id, TranscriptOnly).await;
    let previous = service(&library, library.store.clone())
        .await
        .receipt(&review)
        .await
        .unwrap();
    migrate(&library.database).await.unwrap();
    assert_eq!(
        parakeet_database::verify(&library.database).await.unwrap()["schema_version"],
        28
    );
    let worker = service(
        &library,
        Arc::new(SqliteStore::new(
            open_existing(&library.database).await.unwrap(),
        )),
    )
    .await;
    assert_eq!(worker.receipt(&review).await.unwrap(), previous);
    let time = Instant::now();
    let receipt = authorized(worker.confirm(confirm(&review)).await.unwrap());
    eprintln!(
        "0023 upgrade and 1602-segment fresh authorization: {} ms",
        time.elapsed().as_millis()
    );
    assert_eq!(receipt.review_id, previous.id);
    assert_eq!(intent_count(&library).await, 1);
    let audio_still_present = fs::metadata(&seed.path).unwrap();
    assert!(audio_still_present.is_file());
}

#[tokio::test]
async fn discovery_uses_bounded_keyset_pages_and_discovered_receipts_can_withdraw() {
    let library = Library::new().await;
    gate(&library).await;
    let worker = service(&library, library.store.clone()).await;
    let mut requests = Vec::new();
    for ordinal in 0..CONTENT_REMOVAL_INTENT_PAGE_SIZE + 1 {
        // Text-only local snapshots have no files to create or stage.
        let id = format!("synthetic-import-{ordinal:04}");
        library
            .store
            .import(&ImportBundle {
                recording: Recording {
                    id: id.clone(),
                    source_key: format!("file:synthetic-{ordinal}"),
                    source_kind: "file".into(),
                    source_title: "Discrete synthetic source".into(),
                    title_override: None,
                    generated_title: None,
                    created_at: THEN.into(),
                    duration_ms: None,
                    metadata: json!({}),
                },
                tracks: vec![],
                segments: vec![],
                original: json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
        let selected = save_review(&library, &id, TranscriptOnly).await;
        let input = confirm(&selected);
        let key = input.selection.clone();
        let receipt = authorized(worker.confirm(input).await.unwrap());
        requests.push((key, receipt));
    }
    requests.sort_by_key(|(_, receipt)| receipt.operation_id);
    let library_scope = &requests[0].0.review.library;
    let first = worker.pending_intents(library_scope, None).await.unwrap();
    assert_eq!(first.intents.len(), CONTENT_REMOVAL_INTENT_PAGE_SIZE);
    assert_eq!(
        first.next,
        first.intents.last().map(|receipt| receipt.operation_id)
    );
    let second = worker
        .pending_intents(library_scope, first.next)
        .await
        .unwrap();
    assert_eq!(second.intents, [requests.last().unwrap().1.clone()]);
    assert!(second.next.is_none());
    let mut wrong = first.intents[0].clone();
    wrong.authorized_at_ms += 1;
    assert!(matches!(
        worker
            .withdraw(WithdrawContentRemovalInput {
                receipt: wrong,
                library: library_scope.clone(),
                at_ms: NOW + 8,
            })
            .await,
        Err(ContentRemovalIntentError::OperationConflict)
    ));
    worker
        .withdraw(WithdrawContentRemovalInput {
            receipt: first.intents[0].clone(),
            library: library_scope.clone(),
            at_ms: NOW + 8,
        })
        .await
        .unwrap();
    let remaining = worker.pending_intents(library_scope, None).await.unwrap();
    assert_eq!(remaining.intents.len(), CONTENT_REMOVAL_INTENT_PAGE_SIZE);
    assert_eq!(remaining.intents.first(), Some(&requests[1].1));
    assert_eq!(remaining.intents.last(), Some(&requests.last().unwrap().1));
    assert!(remaining.next.is_none());
}
