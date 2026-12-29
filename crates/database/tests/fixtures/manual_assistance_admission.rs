use super::{
    capture_source_inventory::captured_sidecars,
    content_removal_authorization::save_review,
    content_removal_execution::{abort, authorize, prepared, start, withdraw},
    durable_content_removal_review::{PauseAt, PausedStore, service},
    exact_owned_files::gate,
    *,
};
use parakeet_application::{
    LibraryQueries, LibraryService, PersistenceError, RecordingDetail,
    meeting_assistance::*,
    storage::content::{inventory::ContentInventoryScope::*, removal_review::*},
};
use parakeet_domain::meeting_assistance::{
    MeetingAssistancePreferences, MeetingProvider, MeetingRoute,
};
use parakeet_infrastructure::{
    artifacts::MacParakeetArtifacts, recording_work::LocalRecordingWorkOwnership,
};
use serde_json::Value;
use std::{io::Write, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::Notify,
};

const SHORT: &str = "The synthetic team agreed to document the release checklist and verify the rollback procedure.";
const SETUP_LIMIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Provider {
    sends: AtomicUsize,
    entered: Notify,
    resume: Notify,
    hold_at: usize,
    fail: bool,
}

#[async_trait::async_trait]
impl MeetingTextGeneration for Provider {
    async fn check(&self, _: MeetingProvider) -> Result<Vec<String>, CapabilityError> {
        Ok(vec!["fixture".into()])
    }

    async fn generate(
        &self,
        _: &MeetingRoute,
        _: &str,
        data: &Value,
        schema: &Value,
    ) -> Result<Value, CapabilityError> {
        let ordinal = self.sends.fetch_add(1, Ordering::SeqCst) + 1;
        if ordinal == self.hold_at {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        if self.fail {
            return Err(CapabilityError::message("synthetic provider failure"));
        }
        let properties = &schema["properties"];
        if properties["status"].is_object() {
            assert_eq!(
                data,
                &json!({"example":"A synthetic test of calendar planning."})
            );
            return Ok(json!({"status":"ready"}));
        }
        if properties["findings"].is_object() {
            return Ok(json!({"findings":["Synthetic evidence."]}));
        }
        if properties["title"].is_object() {
            return Ok(json!({"title":"Release Checklist Review"}));
        }
        Ok(json!({"summary":"Synthetic summary.", "action_items":[], "decisions":[], "notes":[]}))
    }
}

struct Reads {
    store: Arc<SqliteStore>,
    details: AtomicUsize,
    hold_at: usize,
    entered: Notify,
    resume: Notify,
}

#[async_trait::async_trait]
impl LibraryQueries for Reads {
    async fn list(&self, search: Option<&str>) -> Result<Vec<Recording>, PersistenceError> {
        self.store.list(search).await
    }

    async fn detail(&self, recording: &str) -> Result<Option<RecordingDetail>, PersistenceError> {
        let ordinal = self.details.fetch_add(1, Ordering::SeqCst) + 1;
        if ordinal == self.hold_at {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        self.store.detail(recording).await
    }
}

fn assistance(
    database: &Path,
    store: Arc<SqliteStore>,
    provider: Arc<Provider>,
    hold_read_at: usize,
) -> (Arc<MeetingAssistanceService>, Arc<Reads>) {
    let reads = Arc::new(Reads {
        store: store.clone(),
        details: AtomicUsize::new(0),
        hold_at: hold_read_at,
        entered: Notify::new(),
        resume: Notify::new(),
    });
    let library = Arc::new(LibraryService::new(
        reads.clone(),
        store.clone(),
        Arc::new(MacParakeetArtifacts),
    ));
    (
        Arc::new(MeetingAssistanceService::new(
            library,
            store.clone(),
            store.clone(),
            store,
            provider,
            Arc::new(LocalRecordingWorkOwnership::new(database)),
        )),
        reads,
    )
}

fn notes(recording: &str) -> GenerateMeetingNotesInput {
    GenerateMeetingNotesInput {
        recording_id: recording.into(),
        template_id: None,
    }
}

fn route() -> MeetingRoute {
    MeetingRoute {
        provider: MeetingProvider::Codex,
        model: "fixture".into(),
    }
}

async fn opt_in(assistance: &MeetingAssistanceService) {
    assistance
        .save_preferences(MeetingAssistancePreferences {
            authorized: true,
            route: Some(route()),
            ..Default::default()
        })
        .await
        .unwrap();
}

async fn title_enabled(library: &Library, seed: &Seed) {
    sqlx::query("UPDATE recordings SET generated_title='Synthetic previous title' WHERE id=?1")
        .bind(&seed.id)
        .execute(&library.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn prepare_wins_before_commit_and_after_reopen_without_transcript_reads_or_sends() {
    let library = Library::new().await;
    let a = library.seed(A, None, &[SHORT]).await;
    let b = library.seed(B, None, &[SHORT]).await;
    captured_sidecars(&library, &a, A);
    captured_sidecars(&library, &b, B);
    gate(&library).await;
    title_enabled(&library, &a).await;
    let provider = Arc::new(Provider::default());
    let (worker, reads) = assistance(
        &library.database,
        library.store.clone(),
        provider.clone(),
        0,
    );
    opt_in(&worker).await;
    let removal = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, TranscriptOnly).await;
    let (intent, _) = authorize(&removal, &review).await;

    let (store, entered, resume) = PausedStore::new(&library, PauseAt::BeforeWriter);
    let preparing = service(&library, store).await;
    let request = start(&intent);
    let caller = tokio::spawn(async move { preparing.prepare_execution(request).await });
    tokio::time::timeout(SETUP_LIMIT, entered)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        worker.generate_title(&a.id).await,
        Err(MeetingGenerationError::RemovalInProgress(_))
    ));
    assert!(matches!(
        worker.generate_notes(notes(&a.id)).await,
        Err(MeetingGenerationError::RemovalInProgress(_))
    ));
    assert_eq!(provider.sends.load(Ordering::SeqCst), 0);
    assert_eq!(reads.details.load(Ordering::SeqCst), 0);
    resume.send(()).unwrap();
    let receipt = prepared(caller.await.unwrap().unwrap());
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let (worker, reads) = assistance(&library.database, reopened, provider.clone(), 0);
    assert!(matches!(
        worker.generate_title(&a.id).await,
        Err(MeetingGenerationError::RemovalInProgress(_))
    ));
    assert!(matches!(
        worker.generate_notes(notes(&a.id)).await,
        Err(MeetingGenerationError::RemovalInProgress(_))
    ));
    assert_eq!(provider.sends.load(Ordering::SeqCst), 0);
    assert_eq!(reads.details.load(Ordering::SeqCst), 0);

    worker.test_connection(route()).await.unwrap();
    assert_eq!(reads.details.load(Ordering::SeqCst), 0);
    worker.generate_notes(notes(&b.id)).await.unwrap();
    assert_eq!(provider.sends.load(Ordering::SeqCst), 2);
    assert!(
        library
            .store
            .automatic_assistance(&a.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        library
            .store
            .notes_revisions(&a.id)
            .await
            .unwrap()
            .is_empty()
    );

    removal
        .abort_prepared_execution(abort(&intent, &receipt))
        .await
        .unwrap();
    assert!(matches!(
        worker.generate_title(&a.id).await.unwrap(),
        MeetingTitleResult::Generated { .. }
    ));
    worker.generate_notes(notes(&a.id)).await.unwrap();
    assert_eq!(provider.sends.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn manual_wins_across_chunks_and_through_note_settlement_without_a_library_lock() {
    let library = Library::new().await;
    let phrase = format!("{SHORT} ").repeat(290);
    let a = library.seed(A, None, &[&phrase, &phrase]).await;
    let b = library.seed(B, None, &[SHORT]).await;
    captured_sidecars(&library, &a, A);
    captured_sidecars(&library, &b, B);
    gate(&library).await;
    let provider = Arc::new(Provider {
        hold_at: 2,
        ..Default::default()
    });
    let (worker, reads) = assistance(
        &library.database,
        library.store.clone(),
        provider.clone(),
        2,
    );
    opt_in(&worker).await;
    let removal = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, WholeRecording).await;
    let (intent, authorization) = authorize(&removal, &review).await;
    let input = notes(&a.id);
    let caller = tokio::spawn(async move { worker.generate_notes(input).await });

    tokio::time::timeout(SETUP_LIMIT, provider.entered.notified())
        .await
        .unwrap();
    assert_eq!(provider.sends.load(Ordering::SeqCst), 2);
    assert!(matches!(
        removal.prepare_execution(start(&intent)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    assert_eq!(
        removal.intent_status(&intent).await.unwrap().phase(),
        ContentRemovalIntentPhase::Pending
    );
    library
        .store
        .rename(&b.id, "unrelated writer during provider work")
        .await
        .unwrap();
    let other = save_review(&library, &b.id, WholeRecording).await;
    let (other_intent, _) = authorize(&removal, &other).await;
    prepared(
        removal
            .prepare_execution(start(&other_intent))
            .await
            .unwrap(),
    );

    provider.resume.notify_one();
    tokio::time::timeout(SETUP_LIMIT, reads.entered.notified())
        .await
        .unwrap();
    assert!(provider.sends.load(Ordering::SeqCst) > 2);
    assert!(matches!(
        removal.prepare_execution(start(&intent)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    reads.resume.notify_one();
    assert!(!caller.await.unwrap().unwrap().stale);
    assert_eq!(library.store.notes_revisions(&a.id).await.unwrap().len(), 1);
    assert!(matches!(
        removal.prepare_execution(start(&intent)).await,
        Err(ContentRemovalIntentError::ChangedProof)
    ));
    removal
        .withdraw(withdraw(&intent, &authorization))
        .await
        .unwrap();
    let fresh = save_review(&library, &a.id, WholeRecording).await;
    let (new_intent, _) = authorize(&removal, &fresh).await;
    prepared(removal.prepare_execution(start(&new_intent)).await.unwrap());
}

#[tokio::test]
async fn cancellation_timeout_and_provider_failure_release_the_guard_without_publishing() {
    let library = Library::new().await;
    let a = library.seed(A, None, &[SHORT]).await;
    captured_sidecars(&library, &a, A);
    gate(&library).await;
    let removal = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, TranscriptOnly).await;
    let (intent, _) = authorize(&removal, &review).await;
    for reason in ["cancel", "timeout", "failure"] {
        let provider = Arc::new(Provider {
            hold_at: usize::from(reason != "failure"),
            fail: reason == "failure",
            ..Default::default()
        });
        let (worker, _) = assistance(
            &library.database,
            library.store.clone(),
            provider.clone(),
            0,
        );
        if reason == "cancel" {
            opt_in(&worker).await;
        }
        let input = notes(&a.id);
        let caller = tokio::spawn(async move { worker.generate_notes(input).await });
        match reason {
            "cancel" => {
                tokio::time::timeout(SETUP_LIMIT, provider.entered.notified())
                    .await
                    .unwrap();
                caller.abort();
                assert!(caller.await.unwrap_err().is_cancelled());
            }
            "timeout" => {
                tokio::time::timeout(SETUP_LIMIT, provider.entered.notified())
                    .await
                    .unwrap();
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(601)).await;
                let result = caller.await.unwrap();
                tokio::time::resume();
                assert!(matches!(result, Err(MeetingGenerationError::TimedOut(_))));
            }
            _ => assert!(matches!(
                caller.await.unwrap(),
                Err(MeetingGenerationError::Provider(_))
            )),
        }
        assert_eq!(provider.sends.load(Ordering::SeqCst), 1);
        assert!(
            library
                .store
                .notes_revisions(&a.id)
                .await
                .unwrap()
                .is_empty()
        );
    }
    let receipt = prepared(removal.prepare_execution(start(&intent)).await.unwrap());
    removal
        .abort_prepared_execution(abort(&intent, &receipt))
        .await
        .unwrap();
    let (worker, _) = assistance(
        &library.database,
        library.store.clone(),
        Arc::new(Provider::default()),
        0,
    );
    worker.generate_notes(notes(&a.id)).await.unwrap();
}

#[tokio::test]
async fn manual_owner_child() {
    let Some(path) = std::env::var_os("PARAKEET_TEST_MANUAL_ADMISSION_DB") else {
        return;
    };
    let database = PathBuf::from(path);
    let store = Arc::new(SqliteStore::new(
        open_existing(&database.canonicalize().unwrap())
            .await
            .unwrap(),
    ));
    let provider = Arc::new(Provider {
        hold_at: 1,
        ..Default::default()
    });
    let (worker, _) = assistance(&database, store, provider.clone(), 0);
    let input = notes(&CaptureSessionId::parse(A).unwrap().recording_id());
    let call = tokio::spawn(async move { worker.generate_notes(input).await });
    tokio::time::timeout(SETUP_LIMIT, provider.entered.notified())
        .await
        .unwrap();
    println!("MANUAL_LEASE_READY");
    std::io::stdout().flush().unwrap();
    let _ = call.await;
}

#[tokio::test]
async fn process_death_releases_manual_admission_and_pending_preparation_can_resume() {
    let library = Library::new().await;
    let a = library.seed(A, None, &[SHORT]).await;
    captured_sidecars(&library, &a, A);
    gate(&library).await;
    let (worker, _) = assistance(
        &library.database,
        library.store.clone(),
        Arc::new(Provider::default()),
        0,
    );
    opt_in(&worker).await;
    let removal = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, WholeRecording).await;
    let (intent, _) = authorize(&removal, &review).await;
    let alias = library.root.join("database-alias.db");
    symlink(&library.database, &alias).unwrap();
    // Open SQLite via its original production path. The child chooses the alias only for the lease.
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "manual_assistance_admission::manual_owner_child",
            "--nocapture",
        ])
        .env("PARAKEET_TEST_MANUAL_ADMISSION_DB", &alias)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    tokio::time::timeout(SETUP_LIMIT, async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line == "MANUAL_LEASE_READY" {
                return;
            }
        }
        panic!("child did not reach its synthetic provider");
    })
    .await
    .unwrap();
    assert!(matches!(
        removal.prepare_execution(start(&intent)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    child.kill().await.unwrap();
    assert!(
        library
            .store
            .notes_revisions(&a.id)
            .await
            .unwrap()
            .is_empty()
    );
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let removal = service(&library, reopened).await;
    prepared(removal.prepare_execution(start(&intent)).await.unwrap());
}

#[tokio::test]
async fn unsafe_marker_directory_fails_closed_before_reads_and_leaves_foreign_files_alone() {
    let library = Library::new().await;
    let a = library.seed(A, None, &[SHORT]).await;
    captured_sidecars(&library, &a, A);
    gate(&library).await;
    let provider = Arc::new(Provider::default());
    let (worker, reads) = assistance(
        &library.database,
        library.store.clone(),
        provider.clone(),
        0,
    );
    opt_in(&worker).await;
    let removal = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, TranscriptOnly).await;
    let (intent, _) = authorize(&removal, &review).await;

    let foreign = tempfile::tempdir().unwrap();
    let marker_dir = library.root.join("fixture.db.recording-work-leases");
    symlink(foreign.path(), &marker_dir).unwrap();
    assert!(matches!(
        worker.generate_notes(notes(&a.id)).await,
        Err(MeetingGenerationError::RecordingWork(_))
    ));
    assert!(matches!(
        removal.prepare_execution(start(&intent)).await,
        Err(ContentRemovalIntentError::RecordingWorkOwnership(_))
    ));
    assert_eq!(reads.details.load(Ordering::SeqCst), 0);
    assert_eq!(provider.sends.load(Ordering::SeqCst), 0);
    assert!(foreign.path().read_dir().unwrap().next().is_none());
    assert_eq!(fs::read_link(marker_dir).unwrap(), foreign.path());
}

struct PausedNotesWrite {
    store: Arc<SqliteStore>,
    entered: Notify,
    resume: Notify,
    finished: Notify,
}

#[async_trait::async_trait]
impl MeetingAssistanceWrites for PausedNotesWrite {
    async fn append_notes(&self, notes: &SavedMeetingNotes) -> Result<(), PersistenceError> {
        self.entered.notify_one();
        self.resume.notified().await;
        let result = self.store.append_notes(notes).await;
        self.finished.notify_one();
        result
    }

    async fn save_assistance_preferences(
        &self,
        preferences: &MeetingAssistancePreferences,
    ) -> Result<bool, PersistenceError> {
        self.store.save_assistance_preferences(preferences).await
    }

    async fn save_notes_template(
        &self,
        template: &parakeet_domain::meeting_assistance::NotesTemplate,
    ) -> Result<(), PersistenceError> {
        self.store.save_notes_template(template).await
    }

    async fn publish_generated_title(
        &self,
        recording: &Recording,
        title: &str,
    ) -> Result<bool, PersistenceError> {
        self.store.publish_generated_title(recording, title).await
    }

    async fn claim_automatic(
        &self,
        publication: AutomaticMeetingPublication<'_>,
        kind: &str,
        at: &str,
    ) -> Result<bool, PersistenceError> {
        self.store.claim_automatic(publication, kind, at).await
    }

    async fn settle_automatic(
        &self,
        recording: &str,
        finalization: &str,
        kind: &str,
        outcome: &str,
    ) -> Result<(), PersistenceError> {
        self.store
            .settle_automatic(recording, finalization, kind, outcome)
            .await
    }
}

#[tokio::test]
async fn cancelling_the_waiter_after_dispatch_keeps_ownership_until_the_note_write_returns() {
    let library = Library::new().await;
    let a = library.seed(A, None, &[SHORT]).await;
    captured_sidecars(&library, &a, A);
    gate(&library).await;
    let removal = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, TranscriptOnly).await;
    let (intent, authorization) = authorize(&removal, &review).await;
    let writes = Arc::new(PausedNotesWrite {
        store: library.store.clone(),
        entered: Notify::new(),
        resume: Notify::new(),
        finished: Notify::new(),
    });
    let worker = MeetingAssistanceService::new(
        Arc::new(LibraryService::new(
            library.store.clone(),
            library.store.clone(),
            Arc::new(MacParakeetArtifacts),
        )),
        library.store.clone(),
        library.store.clone(),
        writes.clone(),
        Arc::new(Provider::default()),
        Arc::new(LocalRecordingWorkOwnership::new(&library.database)),
    );
    opt_in(&worker).await;
    let input = notes(&a.id);
    let caller = tokio::spawn(async move { worker.generate_notes(input).await });
    tokio::time::timeout(SETUP_LIMIT, writes.entered.notified())
        .await
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(matches!(
        removal.prepare_execution(start(&intent)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    assert!(
        library
            .store
            .notes_revisions(&a.id)
            .await
            .unwrap()
            .is_empty()
    );
    writes.resume.notify_one();
    tokio::time::timeout(SETUP_LIMIT, writes.finished.notified())
        .await
        .unwrap();
    assert_eq!(library.store.notes_revisions(&a.id).await.unwrap().len(), 1);
    removal
        .withdraw(withdraw(&intent, &authorization))
        .await
        .unwrap();
    let fresh = save_review(&library, &a.id, TranscriptOnly).await;
    let (new_intent, _) = authorize(&removal, &fresh).await;
    prepared(removal.prepare_execution(start(&new_intent)).await.unwrap());
}
