use super::{
    capture_source_inventory::captured_sidecars,
    content_removal_authorization::save_review,
    content_removal_execution::{abort, authorize, prepared, start},
    durable_content_removal_review::service,
    exact_owned_files::gate,
    *,
};
use parakeet_application::{
    AudioPlayback, LibraryQueries, LocalModels, ModelInfo, ModelSelection, PersistenceError,
    PlaybackService,
    processing::{EmbeddingOutput, EmbeddingRequest, VoiceEmbeddings},
    recording_work::RecordingWorkQueries,
    speakers::*,
    storage::content::{inventory::ContentInventoryScope::*, removal_review::*},
};
use parakeet_infrastructure::recording_work::LocalRecordingWorkOwnership;
use std::time::Duration;
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct Probe {
    embeddings: AtomicUsize,
    auditions: AtomicUsize,
    hold: bool,
    fail: bool,
    entered: Notify,
    resume: Notify,
}

#[async_trait::async_trait]
impl VoiceEmbeddings for Probe {
    async fn embed(&self, input: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        self.embeddings.fetch_add(1, Ordering::SeqCst);
        assert_eq!((input.start_ms, input.end_ms), (0, 4000));
        // Read only the task-created fixture the production query supplied.
        assert!(
            fs::read(&input.track.path)
                .unwrap()
                .starts_with(b"synthetic owned audio")
        );
        if self.hold {
            self.entered.notify_one();
            self.resume.notified().await;
        }
        if self.fail {
            return Err(CapabilityError::message("fixture embedding failure"));
        }
        Ok(EmbeddingOutput {
            model: "fixture".into(),
            revision: "1".into(),
            vector: vec![1.0, 0.0],
            metrics: json!({}),
        })
    }
}

#[async_trait::async_trait]
impl AudioPlayback for Probe {
    async fn play(&self, _: &AudioTrack, _: i64, _: i64) -> Result<(), CapabilityError> {
        self.auditions.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn play_from(&self, _: &AudioTrack, _: i64) -> Result<(), CapabilityError> {
        panic!("enrollment must play the selected interval")
    }
}

#[async_trait::async_trait]
impl LocalModels for Probe {
    async fn selection(&self) -> Result<ModelSelection, CapabilityError> {
        Ok(ModelSelection {
            embedding: "fixture".into(),
            ..Default::default()
        })
    }
    async fn list(&self) -> Result<Vec<ModelInfo>, CapabilityError> {
        unreachable!()
    }
    async fn select(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
    async fn select_embedding(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
    async fn install(&self, _: &str) -> Result<ModelInfo, CapabilityError> {
        unreachable!()
    }
    async fn verify(&self, _: &str) -> Result<ModelInfo, CapabilityError> {
        unreachable!()
    }
    async fn remove(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
}

#[derive(Clone)]
struct EnrollmentWrites {
    store: Arc<SqliteStore>,
    hold: Option<Arc<Probe>>,
}

#[async_trait::async_trait]
impl RecordingWorkQueries for EnrollmentWrites {
    async fn recording_work_blocked(&self, id: &str) -> Result<bool, PersistenceError> {
        self.store.recording_work_blocked(id).await
    }
}

#[async_trait::async_trait]
impl RecordingEnrollmentStore for EnrollmentWrites {
    async fn enrollment_track(
        &self,
        recording: &str,
        track: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        self.store.enrollment_track(recording, track).await
    }

    async fn save_recording_example(
        &self,
        example: &VoiceExample,
        expected: &AudioTrack,
    ) -> Result<bool, PersistenceError> {
        if let Some(barrier) = &self.hold {
            barrier.entered.notify_one();
            barrier.resume.notified().await;
        }
        self.store.save_recording_example(example, expected).await
    }
}

fn speakers(
    library: &Library,
    store: Arc<SqliteStore>,
    probe: Arc<Probe>,
    hold_save: Option<Arc<Probe>>,
) -> SpeakerService {
    SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        probe.clone(),
        probe,
        Arc::new(EnrollmentWrites {
            store,
            hold: hold_save,
        }),
        Arc::new(LocalRecordingWorkOwnership::new(&library.database)),
    )
}

async fn setup(library: &Library) -> (Seed, Seed, SpeakerProfile) {
    let a = library.seed(A, None, &TEXT).await;
    let b = library.seed(B, None, &TEXT).await;
    for (seed, session) in [(&a, A), (&b, B)] {
        captured_sidecars(library, seed, session);
        sqlx::query("UPDATE tracks SET data=json_set(data,'$.duration_ms',6000) WHERE id=?1")
            .bind(&seed.track)
            .execute(&library.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE segments SET data=json_set(data,'$.end_ms',4000) WHERE id=?1")
            .bind(format!("{}-0", seed.run))
            .execute(&library.pool)
            .await
            .unwrap();
    }
    gate(library).await;
    let service = speakers(
        library,
        library.store.clone(),
        Arc::new(Probe::default()),
        None,
    );
    let profile = service.create("Synthetic voice").await.unwrap();
    service
        .correct(CorrectSegmentInput {
            segment_id: format!("{}-0", a.run),
            profile_id: Some(profile.id.clone()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();
    (a, b, profile)
}

fn enroll(seed: &Seed, profile: &SpeakerProfile) -> EnrollSpeakerInput {
    EnrollSpeakerInput {
        profile_id: profile.id.clone(),
        recording_id: seed.id.clone(),
        track_id: seed.track.clone(),
        start_ms: 0,
        end_ms: 4000,
        confirmed: true,
    }
}

async fn teaching(
    library: &Library,
    seed: &Seed,
    profile: &SpeakerProfile,
) -> (TeachSpeakerTurnInput, AudioTrack) {
    let detail = library.store.detail(&seed.id).await.unwrap().unwrap();
    let segment = &detail.segments[0];
    (
        TeachSpeakerTurnInput {
            segment_id: segment.id.clone(),
            profile_id: profile.id.clone(),
            clip: detail.reviewed_voice_clip(segment).unwrap(),
            confirmed: true,
        },
        detail.tracks[0].clone(),
    )
}

#[tokio::test]
async fn prepared_and_reopened_enrollment_refuses_audio_and_auditions_until_abort() {
    let library = Library::new().await;
    let (a, b, profile) = setup(&library).await;
    let (teaching, source) = teaching(&library, &a, &profile).await;
    let worker = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, WholeRecording).await;
    let (selection, _) = authorize(&worker, &review).await;

    let probe = Arc::new(Probe::default());
    let speaker = speakers(&library, library.store.clone(), probe.clone(), None);
    let mut wrong = enroll(&a, &profile);
    wrong.track_id = b.track.clone();
    assert!(matches!(
        speaker.enroll(wrong).await,
        Err(EnrollSpeakerError::NotFound(_))
    ));
    let receipt = prepared(worker.prepare_execution(start(&selection)).await.unwrap());
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&library.database).await.unwrap(),
    ));
    let playback = PlaybackService::new(reopened.clone(), probe.clone());
    let speaker = speakers(&library, reopened, probe.clone(), None);
    assert!(matches!(
        speaker.enroll(enroll(&a, &profile)).await,
        Err(EnrollSpeakerError::RemovalInProgress(_))
    ));
    assert!(speaker.teach_turn(teaching.clone()).await.is_err());
    assert!(
        speaker
            .audition_teach_turn(teaching.clone(), &playback)
            .await
            .is_err()
    );
    assert!(
        speaker
            .audition_enrollment_clip(teaching.clip.interval.clone(), source, &playback)
            .await
            .is_err()
    );
    assert_eq!(probe.embeddings.load(Ordering::SeqCst), 0);
    assert_eq!(probe.auditions.load(Ordering::SeqCst), 0);
    assert!(speaker.examples(None).await.unwrap().is_empty());

    speaker.enroll(enroll(&b, &profile)).await.unwrap();
    worker
        .abort_prepared_execution(abort(&selection, &receipt))
        .await
        .unwrap();
    speaker
        .audition_teach_turn(teaching.clone(), &playback)
        .await
        .unwrap();
    let example = speaker.teach_turn(teaching).await.unwrap();
    assert_eq!(example.track_id, a.track);
    assert_eq!((example.start_ms, example.end_ms), (0, 4000));
    assert_eq!(probe.embeddings.load(Ordering::SeqCst), 2);
    assert_eq!(probe.auditions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn pending_enrollment_blocks_prepare_through_detached_embedding_and_failure() {
    let library = Library::new().await;
    let (a, b, profile) = setup(&library).await;
    let worker = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, TranscriptOnly).await;
    let (selection, _) = authorize(&worker, &review).await;
    let failure = speakers(
        &library,
        library.store.clone(),
        Arc::new(Probe {
            fail: true,
            ..Default::default()
        }),
        None,
    );
    assert!(matches!(
        failure.enroll(enroll(&a, &profile)).await,
        Err(EnrollSpeakerError::Embedding(_))
    ));
    let probe = Arc::new(Probe {
        hold: true,
        ..Default::default()
    });
    let speaker = speakers(&library, library.store.clone(), probe.clone(), None);
    let input = enroll(&a, &profile);
    let caller = tokio::spawn(async move { speaker.enroll(input).await });
    tokio::time::timeout(WAIT, probe.entered.notified())
        .await
        .unwrap();
    assert!(matches!(
        worker.prepare_execution(start(&selection)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    let unrelated = save_review(&library, &b.id, WholeRecording).await;
    let (other, _) = authorize(&worker, &unrelated).await;
    prepared(worker.prepare_execution(start(&other)).await.unwrap());
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(matches!(
        worker.prepare_execution(start(&selection)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    probe.resume.notify_one();
    tokio::time::timeout(WAIT, async {
        loop {
            match worker.prepare_execution(start(&selection)).await {
                Ok(outcome) => break prepared(outcome),
                Err(ContentRemovalIntentError::RecordingWorkBusy) => tokio::task::yield_now().await,
                Err(error) => panic!("{error}"),
            }
        }
    })
    .await
    .unwrap();
    assert!(library.store.examples(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn detached_enrollment_save_keeps_owner_and_protects_its_source() {
    let library = Library::new().await;
    let (a, _, profile) = setup(&library).await;
    let worker = service(&library, library.store.clone()).await;
    let review = save_review(&library, &a.id, WholeRecording).await;
    let (selection, _) = authorize(&worker, &review).await;
    let probe = Arc::new(Probe::default());
    let barrier = Arc::new(Probe::default());
    let speaker = speakers(
        &library,
        library.store.clone(),
        probe,
        Some(barrier.clone()),
    );
    let input = enroll(&a, &profile);
    let caller = tokio::spawn(async move { speaker.enroll(input).await });
    tokio::time::timeout(WAIT, barrier.entered.notified())
        .await
        .unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert!(matches!(
        worker.prepare_execution(start(&selection)).await,
        Err(ContentRemovalIntentError::RecordingWorkBusy)
    ));
    barrier.resume.notify_one();
    let outcome = tokio::time::timeout(WAIT, async {
        loop {
            match worker.prepare_execution(start(&selection)).await {
                Err(ContentRemovalIntentError::RecordingWorkBusy) => tokio::task::yield_now().await,
                other => break other,
            }
        }
    })
    .await
    .unwrap();
    let protected = library.store.examples(None).await.unwrap();
    assert_eq!(protected.len(), 1);
    assert_eq!(protected[0].track_id, a.track);
    match outcome {
        Ok(PrepareContentRemovalOutcome::Blocked(report)) => assert!(!report.blockers.is_empty()),
        Ok(PrepareContentRemovalOutcome::Prepared(_)) => panic!("protected recording was prepared"),
        Err(error) => panic!("{error}"),
    }
}

#[tokio::test]
async fn a_changed_track_cannot_be_enrolled_after_work_or_write_dispatch() {
    let library = Library::new().await;
    let (a, _, profile) = setup(&library).await;
    let (teaching, track) = teaching(&library, &a, &profile).await;
    let probe = Arc::new(Probe::default());
    let barrier = Arc::new(Probe::default());
    let speaker = speakers(
        &library,
        library.store.clone(),
        probe.clone(),
        Some(barrier.clone()),
    );
    let writer = tokio::spawn({
        let speaker = speaker.clone();
        let input = teaching.clone();
        async move { speaker.teach_turn(input).await }
    });
    tokio::time::timeout(WAIT, barrier.entered.notified())
        .await
        .unwrap();
    sqlx::query("UPDATE tracks SET data=json_set(data,'$.duration_ms',5000) WHERE id=?1")
        .bind(&a.track)
        .execute(&library.pool)
        .await
        .unwrap();
    barrier.resume.notify_one();
    assert!(matches!(
        writer.await.unwrap(),
        Err(TeachSpeakerTurnError::Conflict(_))
    ));
    assert!(speaker.examples(None).await.unwrap().is_empty());
    assert!(matches!(
        speaker.enroll_reviewed(enroll(&a, &profile), track).await,
        Err(EnrollSpeakerError::Conflict(_))
    ));
    assert!(matches!(
        speaker.teach_turn(teaching).await,
        Err(TeachSpeakerTurnError::Conflict(_))
    ));
    assert_eq!(probe.embeddings.load(Ordering::SeqCst), 1);
}
