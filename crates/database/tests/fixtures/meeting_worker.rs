use super::*;
use jesinia_application::{
    CapabilityError, LibraryService,
    capture::{AudioCapture, CaptureRecordingInput, CaptureService},
    jobs::ProcessingQueries,
    meeting::{
        AutomaticMeetingEvent, FinalizeMeetingError, FinalizeMeetingInput,
        MeetingFinalizationWrites, MeetingService, RecordMeetingInput, SavedMeeting,
        worker::{
            MEETING_DISCOVERY_PAGE_SIZE, MeetingDiscoveryQueries, MeetingProcessingEvent,
            MeetingProcessingOutcome, MeetingProcessingWorker, QueueMeetingResumeError,
        },
    },
    meeting_assistance::{MeetingAssistanceService, MeetingTextGeneration},
    processing::SpeechProcessing,
    processing_control::{ProcessingControlService, ProcessingStage},
};
use jesinia_domain::meeting_assistance::{
    MeetingAssistancePreferences, MeetingProvider, MeetingRoute,
};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};

struct FixtureCaptureLease;
impl jesinia_application::capture::CaptureLease for FixtureCaptureLease {}

struct NamedCapture;

#[async_trait::async_trait]
impl AudioCapture for NamedCapture {
    fn current_status(&self) -> serde_json::Value {
        json!({})
    }

    async fn devices(&self) -> Result<serde_json::Value, CapabilityError> {
        Ok(json!({}))
    }

    async fn permissions(&self) -> Result<serde_json::Value, CapabilityError> {
        Ok(json!({}))
    }

    async fn record(
        &self,
        request: &CaptureRecordingInput,
        _: Arc<AtomicBool>,
    ) -> Result<jesinia_application::capture::CapturedAudio, CapabilityError> {
        let mut bundle = bundle();
        let id = &request.title;
        bundle.recording.id.clone_from(id);
        bundle.recording.source_key = format!("fixture:{id}");
        bundle.recording.created_at = jesinia_application::now();
        bundle.tracks[0].id = format!("{id}:system");
        bundle.tracks[0].recording_id.clone_from(id);
        bundle.tracks[0].available = true;
        bundle.segments.clear();
        Ok(jesinia_application::capture::CapturedAudio {
            bundle,
            lease: Box::new(FixtureCaptureLease),
        })
    }
}

fn service(
    tmp: &tempfile::TempDir,
    store: Arc<SqliteStore>,
    engine: Arc<dyn SpeechProcessing>,
) -> MeetingService {
    service_with_writes(tmp, store.clone(), engine, store)
}

fn service_with_writes(
    tmp: &tempfile::TempDir,
    store: Arc<SqliteStore>,
    engine: Arc<dyn SpeechProcessing>,
    writes: Arc<dyn MeetingFinalizationWrites>,
) -> MeetingService {
    MeetingService::new(
        Arc::new(CaptureService::new(Arc::new(NamedCapture), store.clone())),
        store.clone(),
        writes,
        Arc::new(FixtureModels),
        controlled_service(tmp, store.clone(), engine, store.clone(), store),
        Arc::new(
            jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
                &tmp.path().join("test.db"),
            )
            .unwrap(),
        ),
    )
}

async fn wait<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(5), future).await.unwrap()
}

fn input(id: &str) -> RecordMeetingInput {
    RecordMeetingInput {
        capture: CaptureRecordingInput {
            title: id.into(),
            microphone_uid: None,
            backup_microphone_uid: None,
            system_audio: true,
            app_fallback_title: false,
            final_transcription: None,
            duration: jesinia_application::capture::CaptureDuration::Timed { maximum_seconds: 1 },
            release: None,
        },
        transcribe_after_stop: true,
        analyze_speakers: false,
        recognition: None,
    }
}

async fn save(service: &MeetingService, id: &str) -> SavedMeeting {
    let saved = wait(service.capture_and_save(input(id), Arc::default()))
        .await
        .unwrap();
    assert_eq!(saved.recording_id, id);
    assert!(saved.pending_work);
    saved
}

fn finalize(id: &str) -> FinalizeMeetingInput {
    FinalizeMeetingInput {
        id: id.into(),
        model: None,
    }
}

/// The next dispatch or outcome; waiting lists have their own test.
async fn next(
    events: &mut mpsc::Receiver<MeetingProcessingEvent>,
) -> Option<MeetingProcessingEvent> {
    loop {
        match wait(events.recv()).await {
            Some(MeetingProcessingEvent::Waiting { .. }) => {}
            event => return event,
        }
    }
}

async fn waiting(events: &mut mpsc::Receiver<MeetingProcessingEvent>, expected: &[&str]) {
    loop {
        match wait(events.recv()).await {
            Some(MeetingProcessingEvent::Waiting { recording_ids }) => {
                if recording_ids == expected {
                    return;
                }
            }
            event => panic!("expected waiting {expected:?}, got {event:?}"),
        }
    }
}

async fn dispatch(events: &mut mpsc::Receiver<MeetingProcessingEvent>, id: &str) {
    let event = next(events).await;
    assert!(
        matches!(&event, Some(MeetingProcessingEvent::Dispatching { recording_id }) if recording_id == id),
        "{event:?}"
    );
}

async fn finished(
    events: &mut mpsc::Receiver<MeetingProcessingEvent>,
    id: &str,
) -> Result<MeetingProcessingOutcome, FinalizeMeetingError> {
    match next(events).await {
        Some(MeetingProcessingEvent::Finished {
            recording_id,
            outcome,
        }) if recording_id == id => outcome,
        event => panic!("expected outcome for {id}, got {event:?}"),
    }
}

async fn completed(events: &mut mpsc::Receiver<MeetingProcessingEvent>, id: &str) {
    let outcome = finished(events, id).await.unwrap();
    assert!(
        matches!(outcome, MeetingProcessingOutcome::Finalized(plan) if plan.status == "completed" && plan.attempts == 1)
    );
}

#[tokio::test]
async fn saves_behind_stalled_work_and_dispatches_a_coalesced_wake_after_cancellation() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let engine = Arc::new(GatedControlEngine::default());
    let meeting = Arc::new(service(&tmp, store.clone(), engine.clone()));
    let (worker, mut events) = MeetingProcessingWorker::start(meeting.clone(), store.clone());
    worker.notify_saved(&save(&meeting, "A").await);
    dispatch(&mut events, "A").await;
    wait(engine.started.notified()).await;
    let a_run = store.pending_runs().await.unwrap().remove(0);
    let control = ProcessingControlService::new(store.clone(), store.clone());
    wait(async {
        loop {
            if control.show(&a_run.id).await.unwrap().result["progress"]["stage"]
                == json!(ProcessingStage::Transcribing)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;

    let b = save(&meeting, "B").await;
    for _ in 0..32 {
        worker.notify_saved(&b);
    }
    assert!(store.detail("B").await.unwrap().unwrap().runs.is_empty());
    // An explicit finalizer using this database cannot take the worker's plan.
    let cli = service(&tmp, store.clone(), Arc::new(MeetingEngine::default()));
    assert!(matches!(
        cli.finalize(finalize("A")).await,
        Err(FinalizeMeetingError::Conflict(_))
    ));
    assert!(control.cancel(&a_run.id).await.unwrap().requested);
    engine.release.notify_one();
    assert!(matches!(
        finished(&mut events, "A").await,
        Err(FinalizeMeetingError::Incomplete { .. })
    ));
    dispatch(&mut events, "B").await;
    wait(engine.started.notified()).await;
    engine.release.notify_one();
    completed(&mut events, "B").await;
    drop(worker);
    assert!(next(&mut events).await.is_none());

    // A fresh worker ignores the cancelled A and the completed B.
    save(&meeting, "C").await;
    let (worker, mut events) = MeetingProcessingWorker::start(meeting, store.clone());
    dispatch(&mut events, "C").await;
    wait(engine.started.notified()).await;
    worker.try_resume("A".into()).unwrap();
    assert!(matches!(
        worker.try_resume("A".into()),
        Err(QueueMeetingResumeError::Busy)
    ));
    assert_eq!(
        store.pending_runs().await.unwrap().as_slice()[0].recording_id,
        "C"
    );
    engine.release.notify_one();
    completed(&mut events, "C").await;
    dispatch(&mut events, "A").await;
    wait(engine.started.notified()).await;
    engine.release.notify_one();
    let MeetingProcessingOutcome::Finalized(resumed) = finished(&mut events, "A").await.unwrap()
    else {
        panic!("explicit Resume did not finalize A");
    };
    drop(worker);
    assert!(next(&mut events).await.is_none());
    assert_eq!(resumed.attempts, 2);
    assert_eq!(resumed.model, a_run.model);
    assert_eq!(resumed.model_revision, a_run.model_revision);
    cli.finalize(finalize("A")).await.unwrap();
    let a = store.detail("A").await.unwrap().unwrap();
    assert_eq!(a.runs.len(), 2);
    assert_eq!(
        a.runs
            .iter()
            .filter(|run| run.status == "completed")
            .count(),
        1
    );
    assert_eq!(
        store.run(&a_run.id).await.unwrap().unwrap().status,
        "interrupted"
    );
    assert_eq!(store.detail("B").await.unwrap().unwrap().runs.len(), 1);
}

#[tokio::test]
async fn busy_worker_lists_every_saved_plan_it_will_still_reach() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let engine = Arc::new(GatedControlEngine::default());
    let meeting = Arc::new(service(&tmp, store.clone(), engine.clone()));
    // B and C are committed before the pass that dispatches A.
    let b = save(&meeting, "B").await;
    save(&meeting, "A").await;
    save(&meeting, "C").await;
    let (worker, mut events) = MeetingProcessingWorker::start(meeting.clone(), store.clone());
    dispatch(&mut events, "A").await;
    waiting(&mut events, &["B", "C"]).await;
    wait(engine.started.notified()).await;
    // A later save behind the scan is listed once its wake arrives.
    worker.notify_saved(&save(&meeting, "0-late").await);
    waiting(&mut events, &["0-late", "B", "C"]).await;
    // Dismissal drops out of the next list.
    meeting.set_dismissed(&b.recording_id, true).await.unwrap();
    worker.notify_saved(&b);
    waiting(&mut events, &["0-late", "C"]).await;
    engine.release.notify_one();
    completed(&mut events, "A").await;
    // The page read before dismissal still names B; ownership rechecks it.
    dispatch(&mut events, "B").await;
    assert!(matches!(
        finished(&mut events, "B").await.unwrap(),
        MeetingProcessingOutcome::NoLongerEligible
    ));
    for id in ["C", "0-late"] {
        dispatch(&mut events, id).await;
        wait(engine.started.notified()).await;
        engine.release.notify_one();
        completed(&mut events, id).await;
    }

    // A listed plan that stops being eligible is withdrawn without another run.
    worker.notify_saved(&save(&meeting, "D").await);
    dispatch(&mut events, "D").await;
    wait(engine.started.notified()).await;
    let e = save(&meeting, "E").await;
    worker.notify_saved(&e);
    waiting(&mut events, &["E"]).await;
    meeting.set_dismissed(&e.recording_id, true).await.unwrap();
    engine.release.notify_one();
    completed(&mut events, "D").await;
    waiting(&mut events, &[]).await;
    drop(worker);
    assert!(next(&mut events).await.is_none());
}

#[tokio::test]
async fn paged_discovery_skips_unrelated_rows_and_owners_without_losing_a_wake() {
    use jesinia_application::jobs::ProcessingOwnership;

    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let engine = Arc::new(GatedControlEngine::default());
    let meeting = Arc::new(service(&tmp, store.clone(), engine.clone()));
    for index in 0..(MEETING_DISCOVERY_PAGE_SIZE * 4) {
        let mut capture = input(&format!("audio-{index:03}"));
        capture.transcribe_after_stop = false;
        let saved = meeting
            .capture_and_save(capture, Arc::default())
            .await
            .unwrap();
        assert!(!saved.pending_work);
    }
    let eligible: Vec<_> = (0..MEETING_DISCOVERY_PAGE_SIZE + 3)
        .map(|index| format!("job-{index:03}"))
        .collect();
    for id in &eligible {
        save(&meeting, id).await;
    }

    let first_page = store.unstarted_page(None).await.unwrap();
    assert_eq!(first_page.len(), MEETING_DISCOVERY_PAGE_SIZE);
    assert!(
        first_page
            .iter()
            .zip(&eligible)
            .all(|(candidate, id)| &candidate.recording_id == id)
    );
    let boundary = first_page.last().unwrap();
    let second_page = store
        .unstarted_page(Some(&boundary.recording_id))
        .await
        .unwrap();
    assert_eq!(
        second_page
            .iter()
            .map(|candidate| candidate.recording_id.as_str())
            .collect::<Vec<_>>(),
        eligible[MEETING_DISCOVERY_PAGE_SIZE..]
    );
    let ownership = jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
        &tmp.path().join("test.db"),
    )
    .unwrap();
    let owner = ownership
        .try_acquire(&boundary.plan.as_ref().unwrap().id)
        .await
        .unwrap()
        .unwrap();
    let held = boundary.recording_id.clone();
    drop(first_page);
    drop(second_page);

    let (worker, mut events) = MeetingProcessingWorker::start(meeting.clone(), store.clone());
    dispatch(&mut events, &eligible[0]).await;
    wait(engine.started.notified()).await;
    // This ID sorts behind the cursor for the in-flight scan. Its save must
    // cause another pass even while the first page drains.
    worker.notify_saved(&save(&meeting, "a-late").await);
    engine.release.notify_one();
    completed(&mut events, &eligible[0]).await;
    for id in &eligible[1..] {
        dispatch(&mut events, id).await;
        if id == &held {
            assert!(matches!(
                finished(&mut events, id).await.unwrap(),
                MeetingProcessingOutcome::OwnedElsewhere
            ));
        } else {
            wait(engine.started.notified()).await;
            engine.release.notify_one();
            completed(&mut events, id).await;
        }
    }
    dispatch(&mut events, "a-late").await;
    wait(engine.started.notified()).await;
    engine.release.notify_one();
    completed(&mut events, "a-late").await;
    dispatch(&mut events, &held).await;
    assert!(matches!(
        finished(&mut events, &held).await.unwrap(),
        MeetingProcessingOutcome::OwnedElsewhere
    ));
    drop(worker);
    assert!(next(&mut events).await.is_none());
    drop(owner);
    let remaining = store.unstarted_page(None).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].recording_id, held);
    assert!(store.detail(&held).await.unwrap().unwrap().runs.is_empty());
    assert!(
        store
            .detail("audio-000")
            .await
            .unwrap()
            .unwrap()
            .runs
            .is_empty()
    );
}

#[tokio::test]
async fn queued_snapshots_respect_cli_ownership_and_dismiss_then_restore() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let worker_engine = Arc::new(GatedControlEngine::default());
    let meeting = Arc::new(service(&tmp, store.clone(), worker_engine.clone()));
    for id in ["A", "B", "C"] {
        save(&meeting, id).await;
    }
    let (worker, mut events) = MeetingProcessingWorker::start(meeting.clone(), store.clone());
    dispatch(&mut events, "A").await;
    wait(worker_engine.started.notified()).await;

    let cli_engine = Arc::new(GatedControlEngine::default());
    let cli = service(
        &tmp,
        Arc::new(SqliteStore::new(
            open_existing(&tmp.path().join("test.db")).await.unwrap(),
        )),
        cli_engine.clone(),
    );
    let cli_b = tokio::spawn(async move { cli.finalize(finalize("B")).await.unwrap() });
    wait(cli_engine.started.notified()).await;
    meeting.set_dismissed("C", true).await.unwrap();
    assert!(
        !meeting
            .pending()
            .await
            .unwrap()
            .iter()
            .any(|plan| plan.recording_id == "C")
    );
    meeting.set_dismissed("C", false).await.unwrap();

    worker_engine.release.notify_one();
    completed(&mut events, "A").await;
    dispatch(&mut events, "B").await;
    assert!(matches!(
        finished(&mut events, "B").await.unwrap(),
        MeetingProcessingOutcome::OwnedElsewhere
    ));
    dispatch(&mut events, "C").await;
    assert!(matches!(
        finished(&mut events, "C").await.unwrap(),
        MeetingProcessingOutcome::NoLongerEligible
    ));
    cli_engine.release.notify_one();
    assert_eq!(wait(cli_b).await.unwrap().attempts, 1);
    drop(worker);
    assert!(next(&mut events).await.is_none());
    assert_eq!(store.detail("B").await.unwrap().unwrap().runs.len(), 1);
    assert!(store.detail("C").await.unwrap().unwrap().runs.is_empty());
}

#[tokio::test]
async fn startup_leaves_interrupted_failed_and_legacy_plans_for_explicit_resume() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine {
        fail_once: std::sync::Mutex::new(Some("B:system".into())),
        ..Default::default()
    });
    let meeting = Arc::new(service_with_writes(
        &tmp,
        store.clone(),
        engine.clone(),
        Arc::new(LostMeetingCheckpoint {
            store: store.clone(),
            writes: AtomicUsize::new(0),
        }),
    ));
    for id in ["A", "B", "legacy"] {
        save(&meeting, id).await;
    }
    let legacy = meeting
        .pending()
        .await
        .unwrap()
        .into_iter()
        .find(|plan| plan.recording_id == "legacy")
        .unwrap();
    let mut prior_format = legacy.clone();
    prior_format.background_dispatch = false;
    assert!(
        store
            .replace_finalization("legacy", Some(&legacy), &prior_format)
            .await
            .unwrap()
    );

    let (worker, mut events) = MeetingProcessingWorker::start(meeting, store.clone());
    dispatch(&mut events, "A").await;
    assert!(matches!(
        finished(&mut events, "A").await,
        Err(FinalizeMeetingError::Persistence(_))
    ));
    dispatch(&mut events, "B").await;
    assert!(matches!(
        finished(&mut events, "B").await,
        Err(FinalizeMeetingError::Incomplete { .. })
    ));
    drop(worker);
    assert!(next(&mut events).await.is_none());

    let meeting = Arc::new(service(&tmp, store.clone(), engine.clone()));
    save(&meeting, "C").await;
    let (worker, mut events) = MeetingProcessingWorker::start(meeting.clone(), store.clone());
    dispatch(&mut events, "C").await;
    completed(&mut events, "C").await;
    drop(worker);
    assert!(next(&mut events).await.is_none());
    assert_eq!(
        *engine.calls.lock().unwrap(),
        ["A:system", "B:system", "C:system"]
    );

    let interrupted = store.detail("A").await.unwrap().unwrap();
    assert_eq!(
        interrupted.recording.metadata["meeting_finalization"]["status"],
        "running"
    );
    assert_eq!(interrupted.runs.len(), 1);
    assert_eq!(interrupted.runs[0].status, "completed");
    let resumed = meeting.finalize(finalize("A")).await.unwrap();
    assert_eq!(resumed.completed[0].run_id, interrupted.runs[0].id);
    assert_eq!(engine.calls.lock().unwrap().len(), 3);
    assert!(
        store
            .detail("legacy")
            .await
            .unwrap()
            .unwrap()
            .runs
            .is_empty()
    );
}

#[derive(Default)]
struct NotesProvider(AtomicUsize);

#[async_trait::async_trait]
impl MeetingTextGeneration for NotesProvider {
    async fn check(&self, _: MeetingProvider) -> Result<Vec<String>, CapabilityError> {
        Ok(vec![])
    }

    async fn generate(
        &self,
        _: &MeetingRoute,
        _: &str,
        _: &serde_json::Value,
        _: &serde_json::Value,
    ) -> Result<serde_json::Value, CapabilityError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(CapabilityError::message("Synthetic provider failure"))
    }
}

#[tokio::test]
async fn discovers_saved_work_after_reopen_and_does_not_replay_automatic_assistance() {
    let (tmp, store) = database().await;
    let engine = Arc::new(MeetingEngine {
        text: Some(
            "We agreed to prepare a release and complete the synthetic rollback checklist on Monday.",
        ),
        ..Default::default()
    });
    let saved = save(&service(&tmp, Arc::new(store), engine.clone()), "A").await;
    assert!(engine.calls.lock().unwrap().is_empty());
    let store = Arc::new(SqliteStore::new(
        open_existing(&tmp.path().join("test.db")).await.unwrap(),
    ));
    let provider = Arc::new(NotesProvider::default());
    let assistance = Arc::new(MeetingAssistanceService::new(
        Arc::new(LibraryService::new(
            store.clone(),
            store.clone(),
            Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
        )),
        store.clone(),
        store.clone(),
        store.clone(),
        provider.clone(),
        Arc::new(
            jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                &tmp.path().join("test.db"),
            ),
        ),
    ));
    let settings = assistance
        .save_preferences(MeetingAssistancePreferences {
            authorized: true,
            automatic_notes: true,
            automatic_titles: false,
            revision: 0,
            route: Some(MeetingRoute {
                provider: MeetingProvider::Codex,
                model: String::new(),
            }),
        })
        .await
        .unwrap();
    let (tx, mut assistance_events) = mpsc::unbounded_channel();
    let meeting = Arc::new(
        service(&tmp, store.clone(), engine.clone())
            .with_background_assistance(assistance.clone(), tx),
    );
    let (worker, mut events) = MeetingProcessingWorker::start(meeting.clone(), store.clone());
    dispatch(&mut events, "A").await;
    completed(&mut events, "A").await;
    assert!(
        matches!(wait(assistance_events.recv()).await, Some(AutomaticMeetingEvent::Started(id)) if id == "A")
    );
    assert!(
        matches!(wait(assistance_events.recv()).await, Some(AutomaticMeetingEvent::Finished(id)) if id == "A")
    );
    assert_eq!(provider.0.load(Ordering::SeqCst), 1);
    assert_eq!(assistance.history("A").await.unwrap().automatic.len(), 1);
    worker.notify_saved(&saved);
    drop(worker);
    assert!(next(&mut events).await.is_none());

    // Startup reads past completed A with opt-in still on. B provides a
    // deterministic end-of-scan witness without relying on a quiet-time sleep.
    save(&meeting, "B").await;
    let (worker, mut events) = MeetingProcessingWorker::start(meeting.clone(), store.clone());
    dispatch(&mut events, "B").await;
    completed(&mut events, "B").await;
    assert!(
        matches!(wait(assistance_events.recv()).await, Some(AutomaticMeetingEvent::Started(id)) if id == "B")
    );
    assert!(
        matches!(wait(assistance_events.recv()).await, Some(AutomaticMeetingEvent::Finished(id)) if id == "B")
    );
    meeting.finalize(finalize("A")).await.unwrap();

    assistance
        .save_preferences(MeetingAssistancePreferences {
            revision: settings.revision,
            ..Default::default()
        })
        .await
        .unwrap();
    worker.notify_saved(&save(&meeting, "C").await);
    dispatch(&mut events, "C").await;
    completed(&mut events, "C").await;
    drop(worker);
    assert!(next(&mut events).await.is_none());
    drop(meeting);
    assert!(wait(assistance_events.recv()).await.is_none());
    assert_eq!(provider.0.load(Ordering::SeqCst), 2);
    assert!(assistance.history("C").await.unwrap().automatic.is_empty());
    assert_eq!(store.detail("A").await.unwrap().unwrap().runs.len(), 1);
}

async fn opted_in_assistance(
    tmp: &tempfile::TempDir,
    store: Arc<SqliteStore>,
) -> (Arc<MeetingAssistanceService>, Arc<NotesProvider>) {
    let provider = Arc::new(NotesProvider::default());
    let assistance = Arc::new(MeetingAssistanceService::new(
        Arc::new(LibraryService::new(
            store.clone(),
            store.clone(),
            Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
        )),
        store.clone(),
        store.clone(),
        store,
        provider.clone(),
        Arc::new(
            jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                &tmp.path().join("test.db"),
            ),
        ),
    ));
    assistance
        .save_preferences(MeetingAssistancePreferences {
            authorized: true,
            automatic_notes: true,
            automatic_titles: true,
            revision: 0,
            route: Some(MeetingRoute {
                provider: MeetingProvider::Codex,
                model: String::new(),
            }),
        })
        .await
        .unwrap();
    (assistance, provider)
}

struct LoseFirstSourceCheckpoint(Arc<SqliteStore>);

#[async_trait::async_trait]
impl MeetingFinalizationWrites for LoseFirstSourceCheckpoint {
    async fn replace_finalization(
        &self,
        id: &str,
        expected: Option<&jesinia_application::meeting::MeetingFinalization>,
        next: &jesinia_application::meeting::MeetingFinalization,
    ) -> Result<bool, jesinia_application::PersistenceError> {
        if expected.is_some_and(|prior| prior.completed.is_empty()) && !next.completed.is_empty() {
            return Err(jesinia_application::PersistenceError::new(
                std::io::Error::other("lost checkpoint after SQLite committed the source"),
            ));
        }
        self.0.replace_finalization(id, expected, next).await
    }
}

#[tokio::test]
async fn first_publication_survives_checkpoint_loss_and_restarts_assistance_only_while_fresh() {
    use jesinia_application::meeting_assistance::{
        AutomaticMeetingPublication, MeetingAssistanceWrites,
    };
    for changed in [false, true] {
        let (tmp, store) = database().await;
        let store = Arc::new(store);
        let engine = Arc::new(MeetingEngine {
            text: Some(
                "The team agreed to finish the release and verify the rollback checklist before Monday.",
            ),
            ..Default::default()
        });
        let (assistance, provider) = opted_in_assistance(&tmp, store.clone()).await;
        let crash = service_with_writes(
            &tmp,
            store.clone(),
            engine.clone(),
            Arc::new(LoseFirstSourceCheckpoint(store.clone())),
        )
        .with_assistance(assistance.clone());
        let mut source = bundle();
        source.recording.id = "A".into();
        source.recording.source_key = "parakeet:capture:A".into();
        source.recording.metadata = json!({"capture_mode":"meeting", "app_fallback_title":true});
        source.tracks[0].recording_id = "A".into();
        source.tracks[0].available = true;
        source.segments.clear();
        store.import(&source).await.unwrap();
        assert!(crash.finalize(finalize("A")).await.is_err());
        assert!(assistance.history("A").await.unwrap().automatic.is_empty());
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
        drop(crash);

        let store = Arc::new(SqliteStore::new(
            open_existing(&tmp.path().join("test.db")).await.unwrap(),
        ));
        let d = store.detail("A").await.unwrap().unwrap();
        let [run] = d.runs.as_slice() else {
            panic!("expected one committed run")
        };
        let candidate_id = run.configuration["transcript_candidate"]["candidate_id"]
            .as_str()
            .unwrap();
        let finalization_id = run.configuration["meeting_finalization_id"]
            .as_str()
            .unwrap();
        assert_eq!(
            d.recording.metadata["meeting_finalization"]["completed"],
            json!([])
        );
        assert_eq!(d.segments[0].run_id, run.id);
        assert_eq!(
            store
                .original_transcript("A")
                .await
                .unwrap()
                .unwrap()
                .segments
                .unwrap(),
            d.segments
        );
        assert!(store.transcript_candidate("A").await.unwrap().is_none());
        assert_eq!(
            run.configuration["transcript_initialization"]["run_ids"],
            json!([run.id])
        );
        let proof = store
            .current_candidate_publication("A", candidate_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(proof.finalization_id.as_deref(), Some(finalization_id));
        assert_eq!(proof.revision, proof.current_revision);
        let publication = AutomaticMeetingPublication {
            recording_id: "A",
            finalization_id,
            candidate_id,
        };
        assert!(
            !store
                .claim_automatic(publication, "notes", "before plan checkpoint")
                .await
                .unwrap()
        );
        if changed {
            store
                .correct(
                    &Correction {
                        id: "correction".into(),
                        segment_id: d.segments[0].id.clone(),
                        profile_id: None,
                        replacement_text: Some("Edited while Europe was asleep".into()),
                        action: "text".into(),
                        created_at: jesinia_application::now(),
                        batch: None,
                    },
                    0,
                    None,
                )
                .await
                .unwrap();
        }
        let resumed =
            service(&tmp, store.clone(), engine.clone()).with_assistance(assistance.clone());
        let plan = resumed.finalize(finalize("A")).await.unwrap();
        assert_eq!(plan.completed[0].run_id, run.id);
        assert_eq!(engine.calls.lock().unwrap().len(), 1);
        assert_eq!(
            provider.0.load(Ordering::SeqCst),
            if changed { 0 } else { 2 }
        );
        assert_eq!(
            assistance.history("A").await.unwrap().automatic.len(),
            if changed { 0 } else { 2 }
        );
        assert!(
            !store
                .claim_automatic(publication, "notes", "replay")
                .await
                .unwrap()
        );
        assert_eq!(resumed.finalize(finalize("A")).await.unwrap(), plan);
        assert_eq!(
            provider.0.load(Ordering::SeqCst),
            if changed { 0 } else { 2 }
        );
    }
}

#[tokio::test]
async fn staged_checkpoint_loss_never_sends_and_discard_never_adopts_a_competing_preview() {
    use jesinia_application::meeting_assistance::{
        AutomaticMeetingPublication, MeetingAssistanceWrites,
    };
    use jesinia_application::processing::RunProcessingInput;
    for disposition in ["staged", "discard", "legacy discard"] {
        let discard = disposition != "staged";
        let (tmp, store) = database().await;
        let store = Arc::new(store);
        let mut source = bundle();
        source.tracks[0].available = true;
        store.import(&source).await.unwrap();
        let engine = Arc::new(MeetingEngine {
            text: Some("Preview text with a deployment phrase absent from Current"),
            ..Default::default()
        });
        let (assistance, provider) = opted_in_assistance(&tmp, store.clone()).await;
        let crash = service_with_writes(
            &tmp,
            store.clone(),
            engine.clone(),
            Arc::new(LoseFirstSourceCheckpoint(store.clone())),
        )
        .with_assistance(assistance.clone());
        assert!(crash.finalize(finalize("r")).await.is_err());
        drop(crash);
        let store = Arc::new(SqliteStore::new(
            open_existing(&tmp.path().join("test.db")).await.unwrap(),
        ));
        let staged = store.transcript_candidate("r").await.unwrap().unwrap();
        assert_eq!(staged.state, CandidateState::Ready);
        assert!(
            store
                .current_candidate_publication("r", &staged.id)
                .await
                .unwrap()
                .is_none()
        );
        let d = store.detail("r").await.unwrap().unwrap();
        let run = &d.runs[0];
        let finalization_id = run.configuration["meeting_finalization_id"]
            .as_str()
            .unwrap();
        let mut expected_candidate = staged.id.clone();
        if discard {
            assert!(discard_preview(&store, "r", &staged.id).await);
            if disposition == "legacy discard" {
                // Model a reservation released before decision receipts existed.
                let pool = open_existing(&tmp.path().join("test.db")).await.unwrap();
                sqlx::query("DELETE FROM transcript_candidate_decisions WHERE candidate_id = ?")
                    .bind(&staged.id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let processing = controlled_service(
                &tmp,
                store.clone(),
                engine.clone(),
                store.clone(),
                store.clone(),
            );
            let competing = processing
                .run(RunProcessingInput {
                    recording_id: "r".into(),
                    track_id: "track".into(),
                    model: run.model.clone(),
                    start_ms: 0,
                    duration_ms: Some(1000),
                    word_timestamps: false,
                })
                .await
                .unwrap();
            expected_candidate = competing.configuration["transcript_candidate"]["candidate_id"]
                .as_str()
                .unwrap()
                .into();
            assert_ne!(expected_candidate, staged.id);
        }
        let resumed =
            service(&tmp, store.clone(), engine.clone()).with_assistance(assistance.clone());
        for _ in 0..2 {
            let result = resumed.finalize(finalize("r")).await;
            match disposition {
                "staged" => assert!(result.is_ok()),
                _ => {
                    let Err(FinalizeMeetingError::Incomplete { report, .. }) = result else {
                        panic!("released candidate must stop the workflow");
                    };
                    let expected = if disposition == "discard" {
                        "explicitly discarded"
                    } else {
                        "absent without a durable decision"
                    };
                    assert!(
                        report
                            .failures
                            .iter()
                            .any(|failure| failure.message.contains(expected))
                    );
                }
            }
        }
        assert_eq!(
            engine.calls.lock().unwrap().len(),
            if discard { 2 } else { 1 }
        );
        assert_eq!(
            store.transcript_candidate("r").await.unwrap().unwrap().id,
            expected_candidate
        );
        assert_eq!(
            store.detail("r").await.unwrap().unwrap().segments,
            source.segments
        );
        assert!(
            store
                .list(Some("deployment phrase"))
                .await
                .unwrap()
                .is_empty()
        );
        for candidate_id in [&staged.id, &expected_candidate] {
            assert!(
                !store
                    .claim_automatic(
                        AutomaticMeetingPublication {
                            recording_id: "r",
                            finalization_id,
                            candidate_id,
                        },
                        "notes",
                        "fixture"
                    )
                    .await
                    .unwrap()
            );
        }
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
        assert!(assistance.history("r").await.unwrap().automatic.is_empty());
    }
}

#[tokio::test]
async fn worker_resume_and_cli_retry_share_the_same_candidate_slot() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let failing = Arc::new(MeetingEngine {
        fail_once: std::sync::Mutex::new(Some("A:system".into())),
        ..Default::default()
    });
    let setup = service(&tmp, store.clone(), failing);
    save(&setup, "A").await;
    assert!(setup.finalize(finalize("A")).await.is_err());
    let failed = store.detail("A").await.unwrap().unwrap().runs.remove(0);
    let engine = Arc::new(GatedControlEngine::default());
    let processing = controlled_service(
        &tmp,
        store.clone(),
        engine.clone(),
        store.clone(),
        store.clone(),
    );
    let cli_retry = tokio::spawn({
        let processing = processing.clone();
        let predecessor = failed.id.clone();
        async move { processing.retry(&predecessor).await }
    });
    wait(engine.started.notified()).await;
    let meeting = Arc::new(service(&tmp, store.clone(), engine.clone()));
    let (worker, mut events) = MeetingProcessingWorker::start(meeting.clone(), store.clone());
    worker.try_resume("A".into()).unwrap();
    dispatch(&mut events, "A").await;
    assert!(matches!(
        finished(&mut events, "A").await,
        Err(FinalizeMeetingError::Incomplete { .. })
    ));
    assert!(processing.retry(&failed.id).await.is_err());
    assert_eq!(store.pending_runs().await.unwrap().len(), 1);
    assert!(
        store
            .detail("A")
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    engine.release.notify_one();
    let retried = wait(cli_retry).await.unwrap().unwrap();
    worker.try_resume("A".into()).unwrap();
    dispatch(&mut events, "A").await;
    let MeetingProcessingOutcome::Finalized(plan) = finished(&mut events, "A").await.unwrap()
    else {
        panic!("expected worker to reconcile the CLI's committed publication")
    };
    assert_eq!(plan.completed[0].run_id, retried.id);
    let d = store.detail("A").await.unwrap().unwrap();
    assert_eq!(d.runs.len(), 2);
    assert_eq!(d.segments[0].run_id, retried.id);
    assert_eq!(
        retried.configuration["transcript_candidate"],
        failed.configuration["transcript_candidate"]
    );
    assert_eq!(retried.configuration["retry_of_run_id"], failed.id);
}

#[tokio::test]
async fn discard_before_source_checkpoint_blocks_late_worker_and_resume() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let engine = Arc::new(GatedControlEngine::default());
    let (assistance, provider) = opted_in_assistance(&tmp, store.clone()).await;
    let meeting =
        Arc::new(service(&tmp, store.clone(), engine.clone()).with_assistance(assistance.clone()));
    save(&meeting, "A").await;
    let task = tokio::spawn({
        let meeting = meeting.clone();
        async move { meeting.finalize(finalize("A")).await }
    });
    wait(engine.started.notified()).await;
    let candidate = store.transcript_candidate("A").await.unwrap().unwrap();
    let d = store.detail("A").await.unwrap().unwrap();
    assert_eq!(
        d.recording.metadata["meeting_finalization"]["completed"],
        json!([])
    );
    assert_eq!(
        d.runs[0].configuration["transcript_candidate"]["candidate_id"],
        candidate.id
    );
    assert!(discard_preview(&store, "A", &candidate.id).await);
    engine.release.notify_one();
    assert!(wait(task).await.unwrap().is_err());
    let resumed = service(&tmp, store.clone(), Arc::new(MeetingEngine::default()))
        .with_assistance(assistance.clone());
    assert!(resumed.finalize(finalize("A")).await.is_err());
    let d = store.detail("A").await.unwrap().unwrap();
    assert_eq!(d.runs.len(), 1);
    assert_eq!(d.runs[0].status, "interrupted");
    assert!(d.segments.is_empty());
    assert!(store.transcript_candidate("A").await.unwrap().is_none());
    assert!(
        store
            .current_candidate_publication("A", &candidate.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(assistance.history("A").await.unwrap().automatic.is_empty());
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn legacy_checkpoint_keeps_completed_peer_and_never_claims_a_mixed_cohort() {
    use jesinia_application::processing::{PublicationGroup, RunProcessingInput};
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let mut b = bundle();
    b.segments.clear();
    b.tracks[0].available = true;
    let mut second = b.tracks[0].clone();
    second.id = "second".into();
    second.kind = TrackKind::Microphone;
    b.tracks.push(second);
    store.import(&b).await.unwrap();
    let models = FixtureModels;
    let model = jesinia_application::LocalModels::selection(&models)
        .await
        .unwrap()
        .asr;
    let model = jesinia_application::LocalModels::readiness(&models, &model)
        .await
        .unwrap();
    let mut plan = jesinia_application::meeting::MeetingFinalization {
        version: 1,
        speaker_analysis: None,
        id: jesinia_application::new_id(),
        recording_id: "r".into(),
        model: model.id,
        model_revision: model.revision,
        status: "running".into(),
        track_ids: vec!["track".into(), "second".into()],
        completed: vec![],
        failures: vec![],
        dismissed_at: None,
        background_dispatch: true,
        attempts: 1,
        updated_at: jesinia_application::now(),
    };
    let request = RunProcessingInput {
        recording_id: "r".into(),
        track_id: "track".into(),
        model: plan.model.clone(),
        start_ms: 0,
        duration_ms: None,
        word_timestamps: false,
    };
    let mut run = ProcessingRun {
        id: "legacy-run".into(),
        recording_id: "r".into(),
        kind: "transcription".into(),
        model: plan.model.clone(),
        model_revision: plan.model_revision.clone(),
        status: "running".into(),
        started_at: jesinia_application::now(),
        completed_at: None,
        configuration: json!({
            "meeting_finalization_id":plan.id, "request":request, "track":b.tracks[0],
            "publication_group":PublicationGroup { id: plan.id.clone(), track_ids: plan.track_ids.clone() },
        }),
        result: json!({}),
        error: None,
    };
    store.start(&run).await.unwrap();
    run.status = "completed".into();
    run.completed_at = Some(jesinia_application::now());
    let evidence = TranscriptSegment {
        id: "legacy-text".into(),
        recording_id: "r".into(),
        run_id: run.id.clone(),
        track_id: Some("track".into()),
        ordinal: 0,
        start_ms: Some(2800),
        end_ms: Some(3800),
        text: "Retained legacy source".into(),
        speaker_claim: None,
        evidence: json!({}),
    };
    store.finish(&run, &[evidence]).await.unwrap();
    plan.completed
        .push(jesinia_application::meeting::CompletedMeetingTrack {
            track_id: "track".into(),
            run_id: run.id.clone(),
        });
    assert!(store.replace_finalization("r", None, &plan).await.unwrap());
    let engine = Arc::new(MeetingEngine {
        text: Some("Retained new source"),
        ..Default::default()
    });
    let (assistance, provider) = opted_in_assistance(&tmp, store.clone()).await;
    let done = service(&tmp, store.clone(), engine.clone())
        .with_assistance(assistance.clone())
        .finalize(finalize("r"))
        .await
        .unwrap();
    assert_eq!(done.completed[0].run_id, run.id);
    assert_eq!(*engine.calls.lock().unwrap(), ["second"]);
    let staged = store.transcript_candidate("r").await.unwrap().unwrap();
    assert_eq!(staged.state, CandidateState::Ineligible);
    assert_eq!(staged.sources.len(), 1);
    assert_eq!(staged.sources[0].track_id, "second");
    assert_eq!(store.detail("r").await.unwrap().unwrap().runs.len(), 2);
    assert!(
        store
            .detail("r")
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    assert!(assistance.history("r").await.unwrap().automatic.is_empty());
}

#[tokio::test]
async fn missing_planned_source_cannot_look_like_a_completed_single_source_meeting() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine {
        text: Some("Existing audio still has words"),
        ..Default::default()
    });
    let (assistance, provider) = opted_in_assistance(&tmp, store.clone()).await;
    let meeting = service(&tmp, store.clone(), engine.clone()).with_assistance(assistance.clone());
    save(&meeting, "A").await;
    let saved = meeting.pending().await.unwrap().remove(0);
    let mut missing = saved.clone();
    missing
        .track_ids
        .push("source-missing-from-inventory".into());
    assert!(
        store
            .replace_finalization("A", Some(&saved), &missing)
            .await
            .unwrap()
    );
    assert!(matches!(
        meeting.finalize(finalize("A")).await,
        Err(FinalizeMeetingError::Incomplete { .. })
    ));
    assert!(engine.calls.lock().unwrap().is_empty());
    assert!(store.transcript_candidate("A").await.unwrap().is_none());
    assert!(
        store
            .detail("A")
            .await
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    assert!(assistance.history("A").await.unwrap().automatic.is_empty());
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn correction_during_finalization_keeps_the_candidate_stale_and_provider_idle() {
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let mut source = bundle();
    source.tracks[0].available = true;
    store.import(&source).await.unwrap();
    let engine = Arc::new(GatedControlEngine::default());
    let (assistance, provider) = opted_in_assistance(&tmp, store.clone()).await;
    let meeting =
        Arc::new(service(&tmp, store.clone(), engine.clone()).with_assistance(assistance.clone()));
    let active = tokio::spawn({
        let meeting = meeting.clone();
        async move { meeting.finalize(finalize("r")).await }
    });
    wait(engine.started.notified()).await;
    store
        .correct(
            &Correction {
                id: "mid-flight-correction".into(),
                segment_id: "segment".into(),
                profile_id: None,
                replacement_text: Some("User text remains searchable".into()),
                action: "text".into(),
                created_at: jesinia_application::now(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    engine.release.notify_one();
    assert!(matches!(
        wait(active).await.unwrap(),
        Err(FinalizeMeetingError::Incomplete { .. })
    ));
    let staged = store.transcript_candidate("r").await.unwrap().unwrap();
    assert_eq!(staged.state, CandidateState::Stale);
    assert!(
        store
            .current_candidate_publication("r", &staged.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(meeting.finalize(finalize("r")).await.is_err());
    let d = store.detail("r").await.unwrap().unwrap();
    assert_eq!(d.runs.len(), 1);
    assert_eq!(d.runs[0].status, "completed");
    assert_eq!(d.segments, source.segments);
    assert_eq!(
        store.list(Some("remains searchable")).await.unwrap().len(),
        1
    );
    assert!(assistance.history("r").await.unwrap().automatic.is_empty());
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn finalization_replays_exact_acceptance_after_edit_restore_or_supersession() {
    use jesinia_application::meeting_assistance::{
        AutomaticMeetingPublication, MeetingAssistanceWrites,
    };

    for change in ["edit", "restore", "supersede", "competing"] {
        let (tmp, store) = database().await;
        let store = Arc::new(store);
        let mut source = bundle();
        source.recording.metadata = json!({"capture_mode":"meeting","app_fallback_title":true});
        source.tracks[0].available = true;
        store.import(&source).await.unwrap();

        let engine = Arc::new(MeetingEngine {
            text: Some(
                "The team agreed to finish the release and verify the rollback checklist before Monday.",
            ),
            ..Default::default()
        });
        let (assistance, provider) = opted_in_assistance(&tmp, store.clone()).await;
        let crash = service_with_writes(
            &tmp,
            store.clone(),
            engine.clone(),
            Arc::new(LoseFirstSourceCheckpoint(store.clone())),
        )
        .with_assistance(assistance.clone());
        assert!(crash.finalize(finalize("r")).await.is_err());
        drop(crash);

        let store = Arc::new(SqliteStore::new(
            open_existing(&tmp.path().join("test.db")).await.unwrap(),
        ));
        let decisions = TranscriptDecisionService::new(store.clone(), store.clone());
        let inspection = decisions.inspect("r").await.unwrap();
        let preview = inspection.preview.unwrap();
        let request = DecideCandidateInput {
            recording_id: "r".into(),
            candidate_id: preview.candidate.id,
            expected_revision: inspection.selection.revision,
            decision: CandidateDecision::Accept,
        };
        let accepted = decisions.decide_candidate(request.clone()).await.unwrap();
        let pending = store.detail("r").await.unwrap().unwrap();
        assert_eq!(
            pending.recording.metadata["meeting_finalization"]["completed"],
            json!([])
        );
        assert_eq!(accepted.run_ids, [pending.runs[0].id.clone()]);
        assert_eq!(pending.segments[0].run_id, accepted.run_ids[0]);
        assert!(pending.runs[0].configuration["transcript_initialization"].is_null());

        let mut replacement = None;
        match change {
            "restore" => {
                assert!(
                    decisions
                        .restore_original(RestoreOriginalInput {
                            recording_id: "r".into(),
                            expected_revision: accepted.resulting_revision,
                        })
                        .await
                        .unwrap()
                        .changed
                );
            }
            "edit" => {
                assert!(
                    store
                        .correct(
                            &Correction {
                                id: "accepted-edit".into(),
                                segment_id: pending.segments[0].id.clone(),
                                profile_id: None,
                                replacement_text: Some("Corrected release plan".into()),
                                action: "text".into(),
                                created_at: jesinia_application::now(),
                                batch: None,
                            },
                            0,
                            None
                        )
                        .await
                        .unwrap()
                );
            }
            _ => {
                let other = controlled_service(
                    &tmp,
                    store.clone(),
                    engine.clone(),
                    store.clone(),
                    store.clone(),
                )
                .run(controlled_request())
                .await
                .unwrap();
                let id = other.configuration["transcript_candidate"]["candidate_id"]
                    .as_str()
                    .unwrap();
                if change == "supersede" {
                    let receipt = decisions
                        .decide_candidate(DecideCandidateInput {
                            candidate_id: id.into(),
                            expected_revision: accepted.resulting_revision,
                            ..request.clone()
                        })
                        .await
                        .unwrap();
                    assert_eq!(receipt.run_ids, [other.id]);
                } else {
                    replacement = Some(id.to_owned());
                }
            }
        }
        let before = store.detail("r").await.unwrap().unwrap();
        assert_eq!(
            before.segments[0].run_id == accepted.run_ids[0],
            matches!(change, "edit" | "competing"),
        );
        assert_eq!(decisions.decide_candidate(request).await.unwrap(), accepted);
        drop(decisions);
        drop(store);

        let reopened = Arc::new(SqliteStore::new(
            open_existing(&tmp.path().join("test.db")).await.unwrap(),
        ));
        let resumed =
            service(&tmp, reopened.clone(), engine.clone()).with_assistance(assistance.clone());
        let done = resumed.finalize(finalize("r")).await.unwrap();
        assert_eq!(Some(done.id.as_str()), accepted.finalization_id.as_deref());
        assert_eq!(done.completed[0].run_id, accepted.run_ids[0]);
        assert_eq!(resumed.finalize(finalize("r")).await.unwrap(), done);
        let after = reopened.detail("r").await.unwrap().unwrap();
        assert_eq!(after.segments, before.segments);
        assert_eq!(json!(after.corrections), json!(before.corrections));
        assert_eq!(after.runs.len(), before.runs.len());
        assert_eq!(engine.calls.lock().unwrap().len(), before.runs.len());
        assert_eq!(
            reopened
                .transcript_candidate("r")
                .await
                .unwrap()
                .map(|preview| preview.id),
            replacement
        );
        for kind in ["title", "notes"] {
            assert!(
                !reopened
                    .claim_automatic(
                        AutomaticMeetingPublication {
                            recording_id: "r",
                            finalization_id: &done.id,
                            candidate_id: &accepted.candidate_id,
                        },
                        kind,
                        "after decision replay"
                    )
                    .await
                    .unwrap()
            );
        }
        assert!(assistance.history("r").await.unwrap().automatic.is_empty());
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    }
}
