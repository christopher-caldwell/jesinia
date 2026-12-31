use super::{
    capture_source_inventory::captured_sidecars,
    content_removal_authorization::{authorized, confirm, save_review},
    durable_content_removal_review::{PauseAt, PausedStore, cancel, service},
    exact_owned_files::gate,
    locked_audio_review::{approval, review, service as audio_revalidation},
    *,
};
use jesinia_application::{
    LibraryQueries, PersistenceError,
    meeting_assistance::{
        AutomaticMeetingPublication, MeetingAssistanceQueries, MeetingAssistanceWrites,
        SavedMeetingNotes,
    },
    processing::RunWrites,
    storage::content::{
        inventory::{ContentInventoryScope::*, InventoryDependency},
        removal::{OwnedAudioScope, RecordAudioRemovalIntentError},
        removal_review::*,
    },
};
use jesinia_domain::meeting_assistance::{
    MeetingAssistancePreferences, MeetingNotes, MeetingProvider, MeetingRoute,
};
use sqlx::migrate::Migrator;
use std::{
    borrow::Cow,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(super) fn start(selection: &ContentRemovalIntentSelection) -> PrepareContentRemovalInput {
    PrepareContentRemovalInput {
        selection: selection.clone(),
        at_ms: NOW + 4,
    }
}

pub(super) fn prepared(outcome: PrepareContentRemovalOutcome) -> ContentRemovalExecutionReceipt {
    match outcome {
        PrepareContentRemovalOutcome::Prepared(receipt) => receipt,
        PrepareContentRemovalOutcome::Blocked(report) => panic!("blocked: {:?}", report.blockers),
    }
}

pub(super) async fn authorize(
    worker: &ContentRemovalReviewService<SqliteStore>,
    review: &ContentRemovalReviewSelection,
) -> (
    ContentRemovalIntentSelection,
    ContentRemovalAuthorizationReceipt,
) {
    let request = confirm(review);
    let selection = request.selection.clone();
    (
        selection,
        authorized(worker.confirm(request).await.unwrap()),
    )
}

pub(super) fn withdraw(
    selected: &ContentRemovalIntentSelection,
    receipt: &ContentRemovalAuthorizationReceipt,
) -> WithdrawContentRemovalInput {
    WithdrawContentRemovalInput {
        receipt: receipt.clone(),
        library: selected.review.library.clone(),
        at_ms: NOW + 5,
    }
}

pub(super) fn abort(
    selected: &ContentRemovalIntentSelection,
    receipt: &ContentRemovalExecutionReceipt,
) -> AbortContentRemovalExecutionInput {
    AbortContentRemovalExecutionInput {
        receipt: receipt.clone(),
        library: selected.review.library.clone(),
        at_ms: NOW + 6,
    }
}

#[tokio::test]
async fn both_scopes_reopen_exact_retry_and_abort_without_moving_files() {
    let library = Library::new().await;
    let a = library.seed(A, None, &TEXT).await;
    let b = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &a, A);
    captured_sidecars(&library, &b, B);
    gate(&library).await;
    let audio = review(&library, &a).await;
    let mut executions = Vec::new();
    let worker = service(&library, library.store.clone()).await;
    for (seed, scope) in [(&a, TranscriptOnly), (&b, WholeRecording)] {
        let review = save_review(&library, &seed.id, scope).await;
        let (selection, authorization) = authorize(&worker, &review).await;
        let receipt = prepared(worker.prepare_execution(start(&selection)).await.unwrap());
        assert_eq!(receipt.authorization, authorization);
        assert_eq!(receipt.authorization.scope, scope);
        assert_eq!(receipt.prepared_at_ms, NOW + 4);
        let public = serde_json::to_string(&receipt).unwrap();
        for private in ["digest", "canonical_root", "payload", &seed.id, &seed.track] {
            assert!(!public.contains(private));
        }
        assert!(matches!(
            worker.cancel(cancel(&review, 0)).await,
            Err(ContentRemovalReviewPersistenceError::Reserved)
        ));
        executions.push((selection, receipt));
    }
    let store = library.store.clone();
    let competing = audio_revalidation(&library)
        .with_revalidated(approval(&audio), |held| async move {
            held.record_intent(&*store, NOW + 5).await
        })
        .await
        .unwrap();
    assert!(matches!(
        competing,
        Err(RecordAudioRemovalIntentError::ReservationConflict)
    ));

    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let worker = service(&library, reopened).await;
    let access = &executions[0].0.review.library;
    let page = worker.prepared_executions(access, None).await.unwrap();
    assert_eq!(page.executions.len(), 2);
    assert!(page.next.is_none());
    assert!(
        worker
            .pending_intents(access, None)
            .await
            .unwrap()
            .intents
            .is_empty()
    );
    let (selected, receipt) = &executions[0];
    let mut wrong = start(selected);
    wrong.selection.review.key.scope = WholeRecording;
    assert!(matches!(
        worker.prepare_execution(wrong).await,
        Err(ContentRemovalIntentError::OperationConflict)
    ));
    let other_library = Library::new().await;
    let other_worker = service(&other_library, other_library.store.clone()).await;
    assert!(
        other_worker
            .prepared_executions(access, None)
            .await
            .is_err()
    );
    let retry = worker
        .prepare_execution(PrepareContentRemovalInput {
            selection: selected.clone(),
            at_ms: NOW + 7,
        })
        .await
        .unwrap();
    assert_eq!(&prepared(retry), receipt);
    assert_eq!(
        worker.intent_status(selected).await.unwrap().phase(),
        ContentRemovalIntentPhase::Prepared
    );
    assert!(matches!(
        worker
            .withdraw(withdraw(selected, &receipt.authorization))
            .await,
        Err(ContentRemovalIntentError::IntentPhase {
            actual: ContentRemovalIntentPhase::Prepared
        })
    ));
    let mut wrong_abort = abort(selected, receipt);
    wrong_abort.receipt.prepared_at_ms += 1;
    assert!(matches!(
        worker.abort_prepared_execution(wrong_abort).await,
        Err(ContentRemovalIntentError::OperationConflict)
    ));
    let aborted = worker
        .abort_prepared_execution(abort(selected, receipt))
        .await
        .unwrap();
    assert_eq!(aborted.phase(), ContentRemovalIntentPhase::Aborted);
    assert_eq!(
        worker
            .abort_prepared_execution(abort(selected, receipt))
            .await
            .unwrap(),
        aborted
    );
    assert!(matches!(
        worker.prepare_execution(start(selected)).await,
        Err(ContentRemovalIntentError::IntentPhase {
            actual: ContentRemovalIntentPhase::Aborted
        })
    ));
    assert_eq!(
        worker
            .prepared_executions(access, None)
            .await
            .unwrap()
            .executions,
        [executions[1].1.clone()]
    );
    library
        .store
        .rename(&a.id, "ordinary after abort")
        .await
        .unwrap();
    assert!(library.store.rename(&b.id, "still fenced").await.is_err());
    let fresh = save_review(&library, &a.id, TranscriptOnly).await;
    authorize(&worker, &fresh).await;
    assert!(a.path.is_file() && b.path.is_file());
    assert!(!library.root.join(".owned-audio-recovery").exists());
}

type Unit = <SqliteStore as ContentRemovalReviewStore>::Unit;

#[async_trait::async_trait]
impl ContentRemovalExecutionStore for PausedStore {
    async fn prepare_content_removal_execution(
        &self,
        unit: &mut Unit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError> {
        let result = self
            .inner
            .prepare_content_removal_execution(unit, operation, at_ms)
            .await?;
        self.pause(PauseAt::AfterInsert).await;
        Ok(result)
    }

    async fn abort_content_removal_execution(
        &self,
        unit: &mut Unit,
        operation: Uuid,
        at_ms: i64,
    ) -> Result<Option<ContentRemovalIntentStatus>, PersistenceError> {
        self.inner
            .abort_content_removal_execution(unit, operation, at_ms)
            .await
    }

    async fn prepared_content_removal_executions(
        &self,
        library: &OwnedAudioScope,
        after: Option<Uuid>,
    ) -> Result<PreparedContentRemovalPage, PersistenceError> {
        self.inner
            .prepared_content_removal_executions(library, after)
            .await
    }
}

#[tokio::test]
async fn writer_order_resolves_withdrawal_and_late_edit_and_detached_start() {
    for (pause, race) in [
        (PauseAt::BeforeWriter, "withdraw"),
        (PauseAt::BeforeWriter, "rename"),
        (PauseAt::BeforeWriter, "processing"),
        (PauseAt::BeforeWriter, "alias"),
        (PauseAt::AfterInsert, "prepared"),
    ] {
        let library = Library::new().await;
        let a = library.seed(A, None, &TEXT).await;
        captured_sidecars(&library, &a, A);
        let gate = gate(&library).await;
        let review = save_review(&library, &a.id, WholeRecording).await;
        let worker = service(&library, library.store.clone()).await;
        let (selected, receipt) = authorize(&worker, &review).await;
        let (store, entered, resume) = PausedStore::new(&library, pause);
        let paused = service(&library, store).await;
        let request = start(&selected);
        let caller = tokio::spawn(async move { paused.prepare_execution(request).await });
        tokio::time::timeout(Duration::from_secs(5), entered)
            .await
            .unwrap()
            .unwrap();
        if race == "prepared" {
            caller.abort();
            assert!(gate.acquire(false).await.is_err());
            let request = withdraw(&selected, &receipt);
            let withdrawer = tokio::spawn(async move { worker.withdraw(request).await });
            let store = library.store.clone();
            let id = a.id.clone();
            let late_rename = tokio::spawn(async move { store.rename(&id, "late work").await });
            resume.send(()).unwrap();
            assert!(matches!(
                withdrawer.await.unwrap(),
                Err(ContentRemovalIntentError::IntentPhase {
                    actual: ContentRemovalIntentPhase::Prepared
                })
            ));
            rejected(late_rename.await.unwrap());
            let reopened = Arc::new(SqliteStore::new(
                open_existing(&library.database).await.unwrap(),
            ));
            let worker = service(&library, reopened).await;
            assert_eq!(
                worker
                    .prepared_executions(&selected.review.library, None)
                    .await
                    .unwrap()
                    .executions
                    .len(),
                1
            );
        } else {
            if race == "withdraw" {
                worker
                    .withdraw(withdraw(&selected, &receipt))
                    .await
                    .unwrap();
            } else if race == "alias" {
                // A real SQLite import adds an off-record locator to the reviewed source.
                // Its commit leaves the scoped database stamp unchanged.
                library.seed(B, Some(&a.path), &TEXT).await;
            } else if race == "processing" {
                library.store.start(&new_run(&a)).await.unwrap();
            } else {
                library
                    .store
                    .rename(&a.id, "wins before execution")
                    .await
                    .unwrap();
            }
            resume.send(()).unwrap();
            let result = caller.await.unwrap();
            if race == "withdraw" {
                assert!(matches!(
                    result,
                    Err(ContentRemovalIntentError::IntentPhase {
                        actual: ContentRemovalIntentPhase::Withdrawn
                    })
                ));
            } else {
                assert!(matches!(
                    result,
                    Err(ContentRemovalIntentError::Review(
                        ContentRemovalReviewPersistenceError::StaleEvidence
                    ))
                ));
            }
            assert!(
                worker
                    .prepared_executions(&selected.review.library, None)
                    .await
                    .unwrap()
                    .executions
                    .is_empty()
            );
        }
    }
}

#[track_caller]
fn rejected<T: std::fmt::Debug>(result: Result<T, impl std::error::Error>) {
    let err = result.unwrap_err();
    let mut current: &dyn std::error::Error = &err;
    loop {
        if current
            .to_string()
            .contains("recording has prepared content removal")
        {
            return;
        }
        current = current.source().unwrap_or_else(|| panic!("{err:?}"));
    }
}

fn new_run(seed: &Seed) -> ProcessingRun {
    ProcessingRun {
        id: Uuid::new_v4().to_string(),
        recording_id: seed.id.clone(),
        kind: "transcription".into(),
        model: "fixture".into(),
        model_revision: "1".into(),
        started_at: THEN.into(),
        completed_at: None,
        status: "running".into(),
        result: json!({}),
        error: None,
        configuration: json!({}),
    }
}

async fn claim_fixture(library: &Library, seed: &Seed) -> (String, String) {
    let finalization = Uuid::new_v4().to_string();
    let candidate: String = sqlx::query_scalar(
        "UPDATE runs SET data=json_set(data,'$.configuration.meeting_finalization_id',?2)
         WHERE id=?1 RETURNING json_extract(data,'$.configuration.transcript_candidate.candidate_id')",
    ).bind(&seed.run).bind(&finalization).fetch_one(&library.pool).await.unwrap();
    let metadata = json!({
        "capture_mode": "meeting",
        "meeting_finalization": {
            "id": finalization, "recording_id": seed.id, "status": "completed",
            "track_ids": [&seed.track], "completed": [{"track_id": seed.track, "run_id": seed.run}]
        }
    });
    sqlx::query("UPDATE recordings SET metadata=?2 WHERE id=?1")
        .bind(&seed.id)
        .bind(metadata.to_string())
        .execute(&library.pool)
        .await
        .unwrap();
    (finalization, candidate)
}

#[tokio::test]
async fn actual_recording_writers_and_automatic_claims_observe_the_fence() {
    let library = Library::new().await;
    let recording = library.seed(A, None, &TEXT).await;
    let unrelated = library.seed(B, None, &TEXT).await;
    captured_sidecars(&library, &recording, A);
    captured_sidecars(&library, &unrelated, B);
    gate(&library).await;
    library.profile().await;
    let (finalization, candidate) = claim_fixture(&library, &recording).await;
    let publication = AutomaticMeetingPublication {
        recording_id: &recording.id,
        finalization_id: &finalization,
        candidate_id: &candidate,
    };
    assert!(
        library
            .store
            .save_assistance_preferences(&MeetingAssistancePreferences {
                authorized: true,
                automatic_titles: true,
                automatic_notes: true,
                route: Some(MeetingRoute {
                    provider: MeetingProvider::Codex,
                    model: "fixture".into()
                }),
                ..Default::default()
            })
            .await
            .unwrap()
    );

    // The real claim is available before the fence. An unsettled claim protects the recording.
    let selected = save_review(&library, &recording.id, TranscriptOnly).await;
    let worker = service(&library, library.store.clone()).await;
    let (intent, authorization) = authorize(&worker, &selected).await;
    assert!(
        library
            .store
            .claim_automatic(publication, "notes", THEN)
            .await
            .unwrap()
    );
    assert!(
        matches!(worker.prepare_execution(start(&intent)).await.unwrap(),
        PrepareContentRemovalOutcome::Blocked(report) if report.blockers.contains(
            &ContentRemovalReviewBlocker::Dependency(InventoryDependency::UnfinishedAssistance)))
    );
    worker
        .withdraw(withdraw(&intent, &authorization))
        .await
        .unwrap();
    library
        .store
        .settle_automatic(&recording.id, &finalization, "notes", "completed")
        .await
        .unwrap();
    let selected = save_review(&library, &recording.id, TranscriptOnly).await;
    let (intent, _) = authorize(&worker, &selected).await;
    let detail = library.store.detail(&recording.id).await.unwrap().unwrap();
    let edit = Correction {
        id: Uuid::new_v4().to_string(),
        segment_id: detail.segments[0].id.clone(),
        profile_id: None,
        replacement_text: Some("a delayed synthetic correction".into()),
        action: "text".into(),
        created_at: THEN.into(),
        batch: None,
    };
    let receipt = prepared(worker.prepare_execution(start(&intent)).await.unwrap());
    rejected(library.store.start(&new_run(&recording)).await);
    rejected(
        library
            .store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: recording.id.clone(),
                expected_revision: 1,
                track_ids: vec![recording.track.clone()],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await,
    );
    rejected(library.store.correct(&edit, 0, None).await);
    rejected(library.store.enroll(&example(&recording)).await);
    let mut misbound = example(&recording);
    misbound.recording_id = unrelated.id.clone();
    rejected(library.store.enroll(&misbound).await);
    rejected(
        library
            .store
            .publish_generated_title(&detail.recording, "late provider result")
            .await,
    );
    rejected(
        library
            .store
            .append_notes(&SavedMeetingNotes {
                id: Uuid::new_v4().to_string(),
                recording_id: recording.id.clone(),
                created_at: THEN.into(),
                route: MeetingRoute {
                    provider: MeetingProvider::Codex,
                    model: "fixture".into(),
                },
                template: None,
                transcript_fingerprint: "fixture".into(),
                notes: MeetingNotes {
                    summary: "synthetic late response".into(),
                    decisions: vec![],
                    action_items: vec![],
                    notes: vec![],
                },
            })
            .await,
    );
    library
        .store
        .settle_automatic(&recording.id, &finalization, "notes", "late")
        .await
        .unwrap();
    assert_eq!(
        library
            .store
            .automatic_assistance(&recording.id)
            .await
            .unwrap()[0]
            .outcome
            .as_deref(),
        Some("completed")
    );
    assert!(
        !library
            .store
            .claim_automatic(publication, "title", THEN)
            .await
            .unwrap()
    );
    let unchanged = library.store.detail(&recording.id).await.unwrap().unwrap();
    assert_eq!(unchanged.runs.len(), detail.runs.len());
    assert_eq!(unchanged.segments, detail.segments);
    let running = new_run(&unrelated);
    library.store.start(&running).await.unwrap();
    let mut completed = running;
    completed.status = "completed".into();
    completed.completed_at = Some(THEN.into());
    library.store.finish(&completed, &[]).await.unwrap();
    library.enroll(&unrelated).await;
    worker
        .abort_prepared_execution(abort(&intent, &receipt))
        .await
        .unwrap();
    assert!(
        library
            .store
            .claim_automatic(publication, "title", THEN)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn preexisting_run_prevents_preparation_and_leaves_pending_unfenced() {
    let library = Library::new().await;
    let recording = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &recording, A);
    gate(&library).await;
    let selected = save_review(&library, &recording.id, WholeRecording).await;
    let worker = service(&library, library.store.clone()).await;
    let (intent, authorization) = authorize(&worker, &selected).await;
    library.store.start(&new_run(&recording)).await.unwrap();
    assert!(
        matches!(worker.prepare_execution(start(&intent)).await.unwrap(),
        PrepareContentRemovalOutcome::Blocked(report) if report.blockers.contains(
            &ContentRemovalReviewBlocker::Dependency(InventoryDependency::RunningProcessing)))
    );
    assert_eq!(
        worker.intent_status(&intent).await.unwrap().phase(),
        ContentRemovalIntentPhase::Pending
    );
    worker
        .withdraw(withdraw(&intent, &authorization))
        .await
        .unwrap();
}

#[tokio::test]
async fn preparation_rechecks_files_even_when_the_pending_receipt_is_exact() {
    for scope in [WholeRecording, TranscriptOnly] {
        let library = Library::new().await;
        let recording = library.seed(A, None, &TEXT).await;
        captured_sidecars(&library, &recording, A);
        gate(&library).await;
        let selected = save_review(&library, &recording.id, scope).await;
        let worker = service(&library, library.store.clone()).await;
        let (intent, authorization) = authorize(&worker, &selected).await;
        fs::write(
            &recording.path,
            b"synthetic replacement after authorization",
        )
        .unwrap();
        assert!(matches!(
            worker.prepare_execution(start(&intent)).await.unwrap(),
            PrepareContentRemovalOutcome::Blocked(_)
        ));
        assert_eq!(
            worker.intent_status(&intent).await.unwrap().receipt,
            authorization
        );
        assert_eq!(
            worker.intent_status(&intent).await.unwrap().phase(),
            ContentRemovalIntentPhase::Pending
        );
        assert_eq!(
            fs::read(&recording.path).unwrap(),
            b"synthetic replacement after authorization"
        );
    }
}

#[tokio::test]
async fn populated_v24_upgrade_keeps_pending_and_withdrawn_and_prepares_long_recording() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let database = root.join("fixture.db");
    create_empty(&database).await.unwrap();
    let pool = open_existing(&database).await.unwrap();
    Migrator {
        migrations: Cow::Owned(
            sqlx::migrate!("./migrations")
                .iter()
                .filter(|m| m.version <= 24)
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
    let recording = library
        .seed(A, None, &vec!["synthetic long transcript"; 1602])
        .await;
    captured_sidecars(&library, &recording, A);
    gate(&library).await;
    let mut intents = Vec::new();
    for scope in [WholeRecording, TranscriptOnly] {
        let review = save_review(&library, &recording.id, scope).await;
        let input = confirm(&review);
        sqlx::query(
            "INSERT INTO content_removal_intents
             (operation_id,review_id,recording_id,review_revision,format_version,reviewed_digest,authorized_at_ms)
             SELECT ?1,r.id,r.recording_id,r.revision,e.format_version,e.digest,?2
             FROM content_removal_reviews r JOIN content_removal_review_evidence e ON e.review_id=r.id
             WHERE r.id=?3",
        ).bind(input.selection.operation_id.to_string()).bind(input.at_ms).bind(review.key.id.to_string())
            .execute(&library.pool).await.unwrap();
        if scope == WholeRecording {
            sqlx::query("UPDATE content_removal_intents SET state='withdrawn',withdrawn_at_ms=?2 WHERE operation_id=?1")
                .bind(input.selection.operation_id.to_string()).bind(NOW + 3).execute(&library.pool).await.unwrap();
        }
        intents.push(input.selection);
    }
    migrate(&library.database).await.unwrap();
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let worker = service(&library, reopened).await;
    let withdrawn = worker.intent_status(&intents[0]).await.unwrap();
    assert_eq!(withdrawn.phase(), ContentRemovalIntentPhase::Withdrawn);
    assert_eq!(withdrawn.withdrawn_at_ms, Some(NOW + 3));
    assert!(withdrawn.execution.is_none());
    let pending = worker.intent_status(&intents[1]).await.unwrap();
    assert_eq!(pending.phase(), ContentRemovalIntentPhase::Pending);
    let started = Instant::now();
    let receipt = prepared(worker.prepare_execution(start(&intents[1])).await.unwrap());
    eprintln!(
        "0024 upgrade, 1602-segment execution proof and checked prepare: {} ms",
        started.elapsed().as_millis()
    );
    assert_eq!(receipt.authorization, pending.receipt);
    assert!(recording.path.is_file());
}

struct MediaIngressProbe {
    bundle: ImportBundle,
    calls: AtomicUsize,
    entered: tokio::sync::Notify,
    finish: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl jesinia_application::MediaImport for MediaIngressProbe {
    async fn inspect(&self, _: &str) -> Result<serde_json::Value, CapabilityError> {
        unreachable!("this fixture uses only the import producer")
    }

    fn recording_id(&self, _: &str) -> Result<String, CapabilityError> {
        Ok(self.bundle.recording.id.clone())
    }

    async fn download(&self, _: &str, expected: &str) -> Result<ImportBundle, CapabilityError> {
        assert_eq!(expected, self.bundle.recording.id);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        self.finish.notified().await;
        Ok(self.bundle.clone())
    }
}

#[tokio::test]
async fn media_producer_and_preparation_exclude_each_other_across_disconnect_and_reopen() {
    use jesinia_application::{
        MediaImportError, MediaService, recording_work::RecordingAdmissionError,
    };
    use jesinia_infrastructure::{
        cleanup::{GuardedAudioWrites, StorageGate},
        recording_work::LocalRecordingWorkOwnership,
    };
    use tokio::time::timeout;

    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let review = save_review(&library, &seed.id, TranscriptOnly).await;
    let worker = service(&library, library.store.clone()).await;
    let (selection, _) = authorize(&worker, &review).await;
    let detail = library.store.detail(&seed.id).await.unwrap().unwrap();
    let probe = Arc::new(MediaIngressProbe {
        bundle: ImportBundle {
            recording: detail.recording,
            tracks: vec![],
            segments: vec![],
            original: json!({}),
            warnings: vec![],
        },
        calls: AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        finish: tokio::sync::Notify::new(),
    });
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let writes = Arc::new(GuardedAudioWrites {
        gate: StorageGate::for_database(&library.database).unwrap(),
        library: reopened.clone(),
        locations: reopened.clone(),
    });
    let media = Arc::new(MediaService::new(
        probe.clone(),
        writes.clone(),
        reopened.clone(),
        Arc::new(LocalRecordingWorkOwnership::new(&library.database)),
    ));
    let url = "https://example.invalid/fixture";
    let request = tokio::spawn({
        let media = media.clone();
        async move { media.import(url).await }
    });
    let wait = Duration::from_secs(5);
    timeout(wait, probe.entered.notified()).await.unwrap();
    assert!(matches!(
        worker.prepare_execution(start(&selection)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert!(matches!(
        worker.prepare_execution(start(&selection)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    probe.finish.notify_one();
    let receipt = timeout(wait, async {
        loop {
            match worker.prepare_execution(start(&selection)).await {
                Err(ContentRemovalIntentError::RecordingWorkBusy) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                result => break prepared(result.unwrap()),
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        timeout(wait, media.import(url)).await.unwrap(),
        Err(MediaImportError::Admission(
            RecordingAdmissionError::Blocked
        ))
    ));
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);

    let mut other_bundle = probe.bundle.clone();
    other_bundle.recording.id = "unrelated-synthetic-media".into();
    other_bundle.recording.source_key = "youtube:unrelated-synthetic-media".into();
    let other = Arc::new(MediaIngressProbe {
        bundle: other_bundle,
        calls: AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        finish: tokio::sync::Notify::new(),
    });
    other.finish.notify_one();
    let other_import = MediaService::new(
        other.clone(),
        writes,
        reopened,
        Arc::new(LocalRecordingWorkOwnership::new(&library.database)),
    );
    assert_eq!(
        timeout(wait, other_import.import(url))
            .await
            .unwrap()
            .unwrap()
            .id,
        "unrelated-synthetic-media"
    );
    assert_eq!(other.calls.load(Ordering::SeqCst), 1);

    worker
        .abort_prepared_execution(abort(&selection, &receipt))
        .await
        .unwrap();
    probe.finish.notify_one();
    assert_eq!(
        timeout(wait, media.import(url)).await.unwrap().unwrap().id,
        seed.id
    );
    assert_eq!(probe.calls.load(Ordering::SeqCst), 2);
}

/// One pass and one outcome, as a saved history would leave them.
async fn seed_rematch_history(library: &Library, recording_id: &str) {
    sqlx::query("INSERT INTO rematch_passes(id,recording_id,data) VALUES('pass-'||?1,?1,'{}')")
        .bind(recording_id)
        .execute(&library.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO rematch_outcomes(pass_id,ordinal,segment_id,data) VALUES('pass-'||?1,0,'s','{}')",
    )
    .bind(recording_id)
    .execute(&library.pool)
    .await
    .unwrap();
}
async fn rematch_history_rows(library: &Library, recording_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM rematch_passes WHERE recording_id=?1)
              + (SELECT count(*) FROM rematch_outcomes WHERE pass_id='pass-'||?1)",
    )
    .bind(recording_id)
    .fetch_one(&library.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn delete_transcript_native_settles_both_modes_and_replays_after_reopen() {
    use jesinia_application::dictation::{DictationQueries, DictationReceipt, DictationWrites};
    use jesinia_domain::gestures::InsertionTarget;

    let library = Library::new().await;
    let a = library
        .seed(A, None, &["erase synthetic meeting marker"])
        .await;
    let b = library
        .seed(B, None, &["erase synthetic dictation marker"])
        .await;
    captured_sidecars(&library, &a, A);
    captured_sidecars(&library, &b, B);
    for seed in [&a, &b] {
        seed_rematch_history(&library, &seed.id).await;
    }
    gate(&library).await;
    sqlx::query("UPDATE recordings SET source_kind='dictation', metadata=json_set(metadata,'$.capture_mode','dictation') WHERE id=?1")
        .bind(&b.id).execute(&library.pool).await.unwrap();
    sqlx::query("UPDATE recordings SET title_override='Saved user title', original=json_object('transcript','erase synthetic source marker')")
        .execute(&library.pool).await.unwrap();
    let dictation = DictationReceipt {
        id: Uuid::new_v4().to_string(),
        recording_id: b.id.clone(),
        target: InsertionTarget {
            bundle_id: "invalid.fixture".into(),
            process_id: 0,
            element_token: "synthetic".into(),
        },
        raw: "erase synthetic raw delivery".into(),
        enhanced: Some("erase synthetic enhanced delivery".into()),
        route: None,
        status: "retained".into(),
        failure: None,
        created_at: THEN.into(),
        insertion: None,
        timings: Default::default(),
    };
    library.store.save_dictation(&dictation).await.unwrap();
    let worker = service(&library, library.store.clone()).await;
    let mut completed = Vec::new();
    for seed in [&a, &b] {
        let review = save_review(&library, &seed.id, TranscriptOnly).await;
        let selected = confirm(&review).selection;
        let original_audio = fs::read(&seed.path).unwrap();
        let DeleteTranscriptOutcome::Deleted(receipt) = worker
            .delete_transcript(selected.clone(), NOW + 5)
            .await
            .unwrap()
        else {
            panic!("native deletion was blocked")
        };
        assert_eq!(receipt.completed_at_ms, Some(NOW + 5));
        assert_eq!(fs::read(&seed.path).unwrap(), original_audio);
        assert!(!seed.path.with_file_name("transcript.json").exists());
        let detail = library.store.detail(&seed.id).await.unwrap().unwrap();
        assert_eq!(
            detail.recording.title_override.as_deref(),
            Some("Saved user title")
        );
        assert!(detail.segments.is_empty());
        assert!(detail.runs.is_empty());
        assert!(detail.tracks[0].available);
        assert_eq!(rematch_history_rows(&library, &seed.id).await, 0);
        assert!(
            library
                .store
                .list(Some("erase synthetic"))
                .await
                .unwrap()
                .is_empty()
                || seed.id == a.id
        );
        completed.push((selected, receipt));
    }
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let worker = service(&library, reopened.clone()).await;
    let retained = reopened.dictation(&dictation.id).await.unwrap().unwrap();
    assert_eq!(retained.status, "transcript_deleted");
    assert!(retained.raw.is_empty());
    assert!(retained.enhanced.is_none());
    assert!(reopened.save_dictation(&dictation).await.is_err());
    for (selected, receipt) in completed {
        let DeleteTranscriptOutcome::Deleted(replay) =
            worker.delete_transcript(selected, NOW + 7).await.unwrap()
        else {
            panic!("exact retry did not return the receipt")
        };
        assert_eq!(replay.completed_at_ms, receipt.completed_at_ms);
    }
}

#[tokio::test]
async fn delete_transcript_native_can_resume_after_file_erase_and_failed_settlement() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let worker = service(&library, library.store.clone()).await;
    let review = save_review(&library, &seed.id, TranscriptOnly).await;
    let selected = confirm(&review).selection;
    sqlx::query("CREATE TRIGGER interrupt_transcript_deletion BEFORE UPDATE OF completed_at_ms ON transcript_deletions BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END")
        .execute(&library.pool).await.unwrap();
    let result = worker.delete_transcript(selected.clone(), NOW + 4).await;
    assert!(
        matches!(result, Err(DeleteTranscriptError::Persistence(_))),
        "{:?}",
        result.err()
    );
    assert!(seed.path.exists());
    assert!(!seed.path.with_file_name("transcript.json").exists());
    assert!(
        worker
            .cancel_transcript_deletion(selected.clone(), NOW + 5)
            .await
            .is_err()
    );
    let active = worker
        .live_transcript_deletion(&seed.id, &selected.review.library)
        .await
        .unwrap()
        .unwrap();
    assert!(active.started_at_ms.is_some());
    assert!(
        !library
            .store
            .detail(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    library
        .store
        .save_content_retention_policy(&ContentRetentionPolicy::default(), 0, None, THEN)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("DROP TRIGGER interrupt_transcript_deletion")
        .execute(&library.pool)
        .await
        .unwrap();
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let worker = service(&library, reopened.clone()).await;
    assert!(matches!(
        worker.delete_transcript(selected, NOW + 6).await.unwrap(),
        DeleteTranscriptOutcome::Deleted(_)
    ));
    assert!(
        reopened
            .detail(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    assert!(seed.path.exists());
}

#[tokio::test]
async fn interrupted_deletion_retries_its_snapshot_and_spares_a_different_file() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    let snapshot = seed.path.with_file_name("current-transcript.jsonl");
    let header = jesinia_application::transcript_snapshot::transcript_snapshot_header(
        &jesinia_application::capture::CaptureSessionId::parse(A).unwrap(),
    );
    std::fs::write(&snapshot, &header).unwrap();
    gate(&library).await;
    let worker = service(&library, library.store.clone()).await;
    let review = save_review(&library, &seed.id, TranscriptOnly).await;
    let selected = confirm(&review).selection;
    sqlx::query("CREATE TRIGGER interrupt_transcript_deletion BEFORE UPDATE OF completed_at_ms ON transcript_deletions BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END")
        .execute(&library.pool).await.unwrap();
    assert!(matches!(
        worker.delete_transcript(selected.clone(), NOW + 4).await,
        Err(DeleteTranscriptError::Persistence(_))
    ));
    assert!(!snapshot.exists());
    sqlx::query("DROP TRIGGER interrupt_transcript_deletion")
        .execute(&library.pool)
        .await
        .unwrap();

    // Whatever now holds the name was never reviewed.
    for replacement in ["my own notes\n", header.as_str()] {
        std::fs::write(&snapshot, replacement).unwrap();
        assert!(
            worker
                .delete_transcript(selected.clone(), NOW + 5)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&snapshot).unwrap(), replacement.as_bytes());
        std::fs::remove_file(&snapshot).unwrap();
    }
    assert!(matches!(
        worker.delete_transcript(selected, NOW + 6).await.unwrap(),
        DeleteTranscriptOutcome::Deleted(_)
    ));
    assert!(seed.path.exists());
}

#[tokio::test]
async fn delete_transcript_refuses_a_new_file_link_and_allows_fresh_explicit_processing() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let worker = service(&library, library.store.clone()).await;
    let detail = library.store.detail(&seed.id).await.unwrap().unwrap();
    let old_segment = detail.segments[0].clone();
    library
        .store
        .correct(
            &Correction {
                id: Uuid::new_v4().to_string(),
                segment_id: old_segment.id.clone(),
                profile_id: None,
                replacement_text: Some("stale original correction".into()),
                action: "text".into(),
                created_at: THEN.into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    let review = save_review(&library, &seed.id, TranscriptOnly).await;
    let selected = confirm(&review).selection;
    let original = seed.path.with_file_name("transcript.json");
    let alias = library.root.join("off-scope-transcript-alias");
    fs::hard_link(&original, &alias).unwrap();
    assert!(!matches!(
        worker.delete_transcript(selected.clone(), NOW + 4).await,
        Ok(DeleteTranscriptOutcome::Deleted(_))
    ));
    assert!(original.exists() && alias.exists() && seed.path.exists());
    assert!(
        !library
            .store
            .detail(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    fs::remove_file(&alias).unwrap();

    let fresh = confirm(&save_review(&library, &seed.id, TranscriptOnly).await).selection;
    assert!(matches!(
        worker.delete_transcript(fresh, NOW + 5).await.unwrap(),
        DeleteTranscriptOutcome::Deleted(_)
    ));
    let current = library
        .store
        .transcript_selection(&seed.id)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        library
            .store
            .restore_original(&RestoreOriginalInput {
                recording_id: seed.id.clone(),
                expected_revision: current.revision,
            })
            .await,
        Err(RestoreOriginalError::OriginalAbsent)
    ));
    let candidate = library
        .store
        .create_transcript_candidate(&CreateTranscriptCandidate {
            recording_id: seed.id.clone(),
            expected_revision: current.revision,
            track_ids: vec![seed.track.clone()],
            model: "fixture".into(),
            model_revision: "1".into(),
        })
        .await
        .unwrap();
    let owner = CandidateRunOwner {
        candidate_id: candidate.id,
        track_id: seed.track.clone(),
    };
    let mut scheduled = new_run(&seed);
    scheduled.configuration = json!({"request": RunProcessingInput {
        recording_id: seed.id.clone(), track_id: seed.track.clone(), model: "fixture".into(),
        start_ms: 0, duration_ms: None, word_timestamps: false,
    }, "track": {"id": seed.track}, "ownership_protocol": OWNERSHIP_PROTOCOL, "control_protocol": CONTROL_PROTOCOL});
    let mut next = library
        .store
        .start_candidate_run(&owner, &scheduled, None)
        .await
        .unwrap();
    next.status = "completed".into();
    next.completed_at = Some(THEN.into());
    let mut segment = old_segment;
    segment.id = Uuid::new_v4().to_string();
    segment.run_id = next.id.clone();
    segment.text = "Fresh explicit synthetic transcript".into();
    assert!(matches!(
        library
            .store
            .finish_candidate_run(&owner, &next, &[segment])
            .await
            .unwrap(),
        CandidateSettlement::Initialized { .. }
    ));
    assert!(
        library
            .store
            .list(Some("stale original correction"))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        library
            .store
            .list(Some("Fresh explicit synthetic transcript"))
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn delete_recording_resumes_and_keeps_only_minimal_receipt_after_reopen() {
    use jesinia_application::{
        capture::{CaptureExclusion, CaptureRecoveryQueries},
        speakers::SpeakerQueries,
    };
    let library = Library::new().await;
    let deleted = library
        .seed(A, None, &["unique whole removal marker"])
        .await;
    let unrelated = library.seed(B, None, &["unrelated retained marker"]).await;
    captured_sidecars(&library, &deleted, A);
    captured_sidecars(&library, &unrelated, B);
    for seed in [&deleted, &unrelated] {
        seed_rematch_history(&library, &seed.id).await;
    }
    gate(&library).await;
    let independent_profile = SpeakerProfile {
        id: Uuid::new_v4().to_string(),
        name: "Independent fixture speaker".into(),
        created_at: THEN.into(),
    };
    library
        .store
        .create_profile(&independent_profile)
        .await
        .unwrap();
    let worker = service(&library, library.store.clone()).await;
    let review = save_review(&library, &deleted.id, WholeRecording).await;
    let selected = confirm(&review).selection;
    sqlx::query("CREATE TRIGGER interrupt_whole_delete BEFORE UPDATE OF completed_at_ms ON transcript_deletions
        WHEN NEW.scope = 'whole_recording' BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END")
        .execute(&library.pool).await.unwrap();
    assert!(matches!(
        worker.delete_content(selected.clone(), NOW + 4).await,
        Err(DeleteTranscriptError::Persistence(_))
    ));
    assert!(!deleted.path.exists());
    assert!(!deleted.path.with_file_name("transcript.json").exists());
    assert!(library.store.detail(&deleted.id).await.unwrap().is_some());
    let pending = worker
        .live_content_deletion(&deleted.id, &selected.review.library, WholeRecording)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.operation_id, selected.operation_id);
    assert!(pending.started_at_ms.is_some());
    assert!(
        worker
            .cancel_transcript_deletion(selected.clone(), NOW + 5)
            .await
            .is_err()
    );
    sqlx::query("DROP TRIGGER interrupt_whole_delete")
        .execute(&library.pool)
        .await
        .unwrap();
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let worker = service(&library, reopened.clone()).await;
    let DeleteTranscriptOutcome::Deleted(receipt) = worker
        .delete_content(selected.clone(), NOW + 6)
        .await
        .unwrap()
    else {
        panic!("deletion did not settle")
    };
    assert_eq!(receipt.scope, WholeRecording);
    assert!(reopened.detail(&deleted.id).await.unwrap().is_none());
    assert!(reopened.detail(&unrelated.id).await.unwrap().is_some());
    assert!(
        reopened
            .profiles()
            .await
            .unwrap()
            .iter()
            .any(|profile| profile.id == independent_profile.id)
    );
    assert_eq!(rematch_history_rows(&library, &deleted.id).await, 0);
    assert_eq!(rematch_history_rows(&library, &unrelated.id).await, 2);
    assert!(unrelated.path.exists());
    assert!(unrelated.path.with_file_name("transcript.json").exists());
    assert!(
        reopened
            .list(Some("unique whole removal marker"))
            .await
            .unwrap()
            .is_empty()
    );
    let session = CaptureSessionId::parse(A).unwrap();
    assert_eq!(
        reopened
            .exclusions(std::slice::from_ref(&session))
            .await
            .unwrap()
            .get(&session),
        Some(&CaptureExclusion::Removed)
    );
    let copy = worker.delete_content(selected, NOW + 7).await.unwrap();
    let DeleteTranscriptOutcome::Deleted(copy) = copy else {
        panic!("no terminal receipt")
    };
    assert_eq!(copy.completed_at_ms, receipt.completed_at_ms);
    assert!(
        sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&library.pool)
            .await
            .unwrap()
            .is_empty()
    );
}

fn automatic_service(
    library: &Library,
    store: Arc<SqliteStore>,
) -> Arc<jesinia_application::storage::content::automatic::AutomaticRetentionService<SqliteStore>> {
    use jesinia_application::storage::content::{
        audio_workflow::RecordingAudioWorkflow, automatic::AutomaticRetentionService,
    };
    use jesinia_infrastructure::{
        native::NativeBridge,
        storage::{
            LocalAudioPayloadRelease, LocalAudioRemovalLocking, LocalExactOwnedFileInspection,
        },
    };
    let local = Arc::new(LocalStorageInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    });
    let audio = Arc::new(RecordingAudioWorkflow::new(
        store.clone(),
        local.clone(),
        Arc::new(LocalContentActivity {
            root: library.root.clone(),
            database: library.database.clone(),
        }),
        Arc::new(LocalAudioRemovalLocking::new(
            library.root.clone(),
            library.database.clone(),
        )),
        Arc::new(LocalAudioPayloadRelease),
    ));
    let inspection = Arc::new(LocalExactOwnedFileInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    });
    let content = ContentRemovalReviewService::new(
        store.clone(),
        ContentRemovalReviewPlanner::new(store.clone(), inspection.for_automatic_retention()),
        inspection.clone(),
    );
    Arc::new(AutomaticRetentionService::new(
        store,
        audio,
        content,
        local,
        Arc::new(NativeBridge::new(
            library.root.join("unused-bridge"),
            library.root.clone(),
        )),
        inspection,
    ))
}

#[tokio::test]
async fn automatic_retention_maintenance_rechecks_writer_consent_and_resumes_after_reopen() {
    use jesinia_application::{
        capture::CaptureRecoveryFiles,
        recording_work::{RecordingWorkAccess, RecordingWorkOwnership},
        storage::content::automatic::AutomaticResult,
    };
    use jesinia_infrastructure::{
        native::NativeBridge, recording_work::LocalRecordingWorkOwnership,
    };

    let library = Library::new().await;
    let seed = library
        .seed(A, None, &["Synthetic due native transcript"])
        .await;
    captured_sidecars(&library, &seed, A);
    gate(&library).await;
    let worker = automatic_service(&library, library.store.clone());
    assert_eq!(worker.run_batch(None).await.unwrap().examined, 0);
    let mut policy = ContentRetentionPolicy::default();
    policy.defaults.transcript = TranscriptRetentionRule::AfterAge {
        days: 1u16.try_into().unwrap(),
    };
    library
        .store
        .save_content_retention_policy(&policy, 0, None, THEN)
        .await
        .unwrap()
        .unwrap();
    let revision = || library.store.current_content_audio_revision();
    worker.enable(revision().await.unwrap()).await.unwrap();

    let capture = NativeBridge::new(library.root.join("unused-bridge"), library.root.clone());
    let active = capture.exclusive_access().await.unwrap().unwrap();
    assert!(worker.run_batch(None).await.unwrap().capture_busy);
    drop(active);
    let peer = LocalRecordingWorkOwnership::new(&library.database)
        .try_acquire("automatic-retention", RecordingWorkAccess::Exclusive)
        .await
        .unwrap()
        .unwrap();
    assert!(worker.run_batch(None).await.unwrap().worker_busy);
    drop(peer);

    // Simulate disable winning the writer between the automatic proof and the
    // first mutation. The stored approval still names only the auto review.
    sqlx::query(
        "CREATE TRIGGER fixture_disable_after_grant AFTER INSERT ON automatic_retention_jobs
        BEGIN UPDATE content_retention_policy SET enabled_token = NULL WHERE id = 1; END",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    let blocked = worker.run_batch(None).await.unwrap();
    assert!(
        blocked
            .results
            .iter()
            .any(|row| matches!(row.result, AutomaticResult::Changed))
    );
    assert!(seed.path.with_file_name("transcript.json").exists());
    assert_eq!(worker.run_batch(None).await.unwrap().examined, 0);
    sqlx::query("DROP TRIGGER fixture_disable_after_grant")
        .execute(&library.pool)
        .await
        .unwrap();
    worker.enable(revision().await.unwrap()).await.unwrap();

    // Move the durable not-before time ahead of the actual execution clock.
    sqlx::query("CREATE TRIGGER fixture_future_clock AFTER INSERT ON automatic_retention_jobs
        BEGIN UPDATE automatic_retention_jobs SET due_at_ms = due_at_ms + 3600000 WHERE operation_id = NEW.operation_id; END")
        .execute(&library.pool).await.unwrap();
    let future = worker.run_batch(None).await.unwrap();
    assert!(
        future
            .results
            .iter()
            .any(|row| matches!(row.result, AutomaticResult::Changed))
    );
    assert!(seed.path.with_file_name("transcript.json").exists());
    sqlx::query("DROP TRIGGER fixture_future_clock")
        .execute(&library.pool)
        .await
        .unwrap();

    // Lose the final receipt after the checked native erasure.
    sqlx::query("CREATE TRIGGER fixture_interrupt_auto_retention BEFORE UPDATE OF completed_at_ms ON transcript_deletions
        BEGIN SELECT RAISE(ABORT, 'synthetic interruption'); END").execute(&library.pool).await.unwrap();
    let stopped = worker.run_batch(None).await.unwrap();
    assert!(
        stopped
            .results
            .iter()
            .any(|row| matches!(row.result, AutomaticResult::Interrupted)),
        "{stopped:?}"
    );
    assert!(!seed.path.with_file_name("transcript.json").exists());
    assert!(
        !library
            .store
            .detail(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    sqlx::query("DROP TRIGGER fixture_interrupt_auto_retention")
        .execute(&library.pool)
        .await
        .unwrap();
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let worker = automatic_service(&library, reopened.clone());
    let done = worker.run_batch(None).await.unwrap();
    assert!(
        done.results
            .iter()
            .any(|row| matches!(row.result, AutomaticResult::Removed)),
        "{done:?}"
    );
    assert!(
        reopened
            .detail(&seed.id)
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    assert!(seed.path.exists());

    let both = library
        .seed(B, None, &["Synthetic recording with both rules due"])
        .await;
    captured_sidecars(&library, &both, B);
    policy.defaults.audio = AudioRetentionRule::AfterSuccessfulOutcome;
    library
        .store
        .save_content_retention_policy(&policy, revision().await.unwrap().policy, None, THEN)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(worker.run_batch(None).await.unwrap().examined, 0);
    worker.enable(revision().await.unwrap()).await.unwrap();
    let ordered = worker.run_batch(None).await.unwrap();
    assert_eq!(
        ordered
            .results
            .iter()
            .filter(
                |row| row.recording_id == both.id && matches!(row.result, AutomaticResult::Removed)
            )
            .map(|row| row.kind)
            .collect::<Vec<_>>(),
        [ContentKind::Audio, ContentKind::Transcript],
        "{ordered:?}"
    );
    assert!(!both.path.exists());
    assert!(
        reopened
            .detail(&both.id)
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );

    // An enabled idle scheduler reports its one pass, then waits for an event.
    let (wake, changes) = tokio::sync::watch::channel(());
    let (observe, mut batches) = tokio::sync::watch::channel(None);
    let schedule = tokio::spawn(async move {
        worker.schedule(changes, observe).await;
    });
    batches.changed().await.unwrap();
    {
        let batch = batches.borrow_and_update();
        assert_eq!(batch.as_ref().unwrap().next_due_ms, None);
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(300), batches.changed())
            .await
            .is_err()
    );
    drop(wake);
    schedule.await.unwrap();
}

#[tokio::test]
async fn automatic_exact_inspection_yields_to_native_capture_and_keeps_key_release() {
    use super::exact_owned_files::{Change, Interleave, adapter, services};
    use jesinia_application::{
        capture::{
            AudioCapture, CaptureDuration, CaptureRecordingInput, CaptureRecoveryFiles,
            CaptureService, ReleaseTime,
        },
        storage::content::{
            exact_files::ExactOwnedFileInspection, removal::OwnedAudioScopeInspection,
        },
    };
    use jesinia_infrastructure::{cleanup::GuardedAudioWrites, native::NativeBridge};
    use std::{os::unix::fs::PermissionsExt, sync::atomic::AtomicBool};
    use tokio::{sync::Notify, time::timeout};

    let library = Library::new().await;
    let seed = library
        .seed_audio(A, None, &TEXT, Some(40 * 1024 * 1024))
        .await;
    captured_sidecars(&library, &seed, A);
    let storage = gate(&library).await;
    let sidecar = seed.path.with_file_name("transcript.json");
    let helper = library.root.join("fixture-bridge");
    let script = include_str!("../../../../scripts/fixtures/meeting-capture.sh")
        .replace("${JESINIA_FIXTURE_TIMED_CAPTURE:-0}", "0")
        .replace(
            "session=$2",
            r#"session=$2
printf '%s\n' '{"event":"capture_started","duration_mode":"user_stopped"}'"#,
        )
        .replace(
            r#"[ "$command" = stop ]"#,
            r#"printf '%s' "$command" > "$directory/stop-command""#,
        );
    fs::write(&helper, script).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let bridge = Arc::new(NativeBridge::new(helper, library.root.clone()));
    let writes = Arc::new(GuardedAudioWrites {
        gate: storage.clone(),
        library: library.store.clone(),
        locations: library.store.clone(),
    });
    let capture = Arc::new(CaptureService::new(bridge.clone(), writes));
    let wait = Duration::from_secs(5);

    let mut policy = ContentRetentionPolicy::default();
    policy.defaults.transcript = TranscriptRetentionRule::AfterAge {
        days: 1u16.try_into().unwrap(),
    };
    library
        .store
        .save_content_retention_policy(&policy, 0, None, THEN)
        .await
        .unwrap()
        .unwrap();
    let worker = automatic_service(&library, library.store.clone());
    worker
        .enable(
            library
                .store
                .current_content_audio_revision()
                .await
                .unwrap(),
        )
        .await
        .unwrap();

    let manual = adapter(&library);
    let physical = LocalStorageInspection {
        root: library.root.clone(),
        database: library.database.clone(),
    }
    .owned_audio_scope()
    .await
    .unwrap();
    let manual_guard = manual.acquire(&physical).await.unwrap();
    let meeting = CaptureRecordingInput {
        microphone_uid: None,
        backup_microphone_uid: None,
        system_audio: true,
        title: "Synthetic capture during retention".into(),
        app_fallback_title: false,
        duration: CaptureDuration::UserStopped,
        final_transcription: None,
        release: None,
    };
    // The previous automatic adapter took this same global lease throughout inspection.
    assert!(
        capture
            .record(meeting.clone(), Arc::new(AtomicBool::new(true)))
            .await
            .unwrap_err()
            .to_string()
            .contains("another process owns capture")
    );
    drop(manual_guard);

    for dictation in [false, true] {
        let entered = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let (exact, files, physical) = services(
            &library,
            Interleave {
                native: manual.for_automatic_retention(),
                change: Change::PauseCapture {
                    entered: entered.clone(),
                    resume: resume.clone(),
                },
            },
        )
        .await;
        let exact = exact.inspect(&seed.id, TranscriptOnly).await.unwrap();
        let inspection = tokio::spawn(async move { files.inspect(&exact.stamp, &physical).await });
        timeout(wait, entered.notified()).await.unwrap();
        assert!(storage.acquire(false).await.is_err());

        let release = dictation.then(ReleaseTime::default);
        let mut request = meeting.clone();
        if dictation {
            request.duration = CaptureDuration::Dictation;
            request.release = release.clone();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let recording = tokio::spawn({
            let capture = capture.clone();
            let stop = stop.clone();
            async move { capture.record(request, stop).await }
        });
        timeout(wait, async {
            while bridge.current_status()["state"] != "recording" {
                assert!(!recording.is_finished(), "capture stopped before release");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(worker.run_batch(None).await.unwrap().capture_busy);
        assert!(bridge.exclusive_access().await.unwrap().is_none());
        assert!(sidecar.exists());
        if let Some(release) = release {
            release.set(1234.5).unwrap();
        }
        stop.store(true, Ordering::SeqCst);
        let published = timeout(wait, recording).await.unwrap().unwrap().unwrap();
        assert!(
            storage.acquire(false).await.is_err(),
            "publication ran while review still held the gate"
        );
        let stop_line = Path::new(&published.tracks[0].path).with_file_name("stop-command");
        assert_eq!(
            fs::read_to_string(stop_line).unwrap(),
            if dictation { "stop 1234.5" } else { "stop" }
        );
        assert!(
            library
                .store
                .detail(&published.recording.id)
                .await
                .unwrap()
                .is_some()
        );
        resume.notify_one();
        // A publication is a new database reference. No stale review clears it.
        let _ = timeout(wait, inspection).await.unwrap().unwrap();
        assert!(sidecar.exists());
    }

    let recovery = bridge.exclusive_access().await.unwrap().unwrap();
    assert!(worker.run_batch(None).await.unwrap().capture_busy);
    drop(recovery);
    let retry = worker.run_batch(None).await.unwrap();
    assert!(
        retry.results.iter().any(|row| {
            row.recording_id == seed.id
                && matches!(
                    row.result,
                    jesinia_application::storage::content::automatic::AutomaticResult::Removed
                )
        }),
        "{retry:?}"
    );
    assert!(seed.path.is_file());
}
