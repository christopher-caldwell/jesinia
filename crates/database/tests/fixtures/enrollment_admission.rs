use super::{
    capture_source_inventory::captured_sidecars,
    content_removal_authorization::save_review,
    content_removal_execution::{abort, authorize, prepared, start},
    durable_content_removal_review::service,
    exact_owned_files::gate,
    *,
};
use jesinia_application::{
    AudioPlayback, LibraryQueries, LocalModels, ModelInfo, ModelSelection, PersistenceError,
    PlaybackService,
    processing::{EmbeddingOutput, EmbeddingRequest, VoiceEmbeddings},
    recording_work::RecordingWorkQueries,
    speakers::*,
    storage::content::{inventory::ContentInventoryScope::*, removal_review::*},
};
use jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership;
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
    /// Pauses after the writer has read its evidence and before it saves.
    hold_checked: Option<Arc<Probe>>,
    /// Pauses before each correction a decision saves.
    hold_correction: Option<Arc<Probe>>,
}

#[async_trait::async_trait]
impl jesinia_application::source_labels::LabeledSegmentQueries for EnrollmentWrites {
    async fn batch_labeled_segments(
        &self,
        recording_id: &str,
    ) -> Result<Vec<jesinia_domain::TranscriptSegment>, PersistenceError> {
        self.store.batch_labeled_segments(recording_id).await
    }
}

#[async_trait::async_trait]
impl ReviewedCorrectionStore<Unit> for EnrollmentWrites {
    async fn held_profiles(
        &self,
        unit: &mut Unit,
    ) -> Result<Vec<SpeakerProfile>, PersistenceError> {
        self.store.held_profiles(unit).await
    }

    async fn insert_held_correction(
        &self,
        unit: &mut Unit,
        correction: &Correction,
        expected_revision: usize,
        attributed: Option<&str>,
    ) -> Result<bool, PersistenceError> {
        if let Some(barrier) = &self.hold_correction {
            barrier.entered.notify_one();
            barrier.resume.notified().await;
        }
        self.store
            .insert_held_correction(unit, correction, expected_revision, attributed)
            .await
    }
}

#[async_trait::async_trait]
impl SuggestionDecisionStore<Unit> for EnrollmentWrites {
    async fn held_suggestion(
        &self,
        unit: &mut Unit,
        id: &str,
    ) -> Result<Option<SpeakerSuggestion>, PersistenceError> {
        self.store.held_suggestion(unit, id).await
    }

    async fn insert_resolution(
        &self,
        unit: &mut Unit,
        resolution: &SuggestionResolution,
        expected_revision: usize,
    ) -> Result<bool, PersistenceError> {
        if let Some(barrier) = &self.hold_checked {
            barrier.entered.notify_one();
            barrier.resume.notified().await;
        }
        self.store
            .insert_resolution(unit, resolution, expected_revision)
            .await
    }
}

#[async_trait::async_trait]
impl RecordingWorkQueries for EnrollmentWrites {
    async fn recording_work_blocked(&self, id: &str) -> Result<bool, PersistenceError> {
        self.store.recording_work_blocked(id).await
    }
}

type Unit = <SqliteStore as EnrollmentTransactions>::Unit;

#[async_trait::async_trait]
impl EnrollmentTransactions for EnrollmentWrites {
    type Unit = Unit;

    async fn begin_enrollment(&self) -> Result<Unit, PersistenceError> {
        if let Some(barrier) = &self.hold {
            barrier.entered.notify_one();
            barrier.resume.notified().await;
        }
        self.store.begin_enrollment().await
    }
}

#[async_trait::async_trait]
impl RecordingEnrollmentStore<Unit> for EnrollmentWrites {
    async fn enrollment_track(
        &self,
        recording: &str,
        track: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        self.store.enrollment_track(recording, track).await
    }

    async fn held_track(
        &self,
        unit: &mut Unit,
        recording: &str,
        track: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        self.store.held_track(unit, recording, track).await
    }

    async fn held_detail(
        &self,
        unit: &mut Unit,
        recording: &str,
    ) -> Result<Option<jesinia_application::RecordingDetail>, PersistenceError> {
        self.store.held_detail(unit, recording).await
    }

    async fn held_labeled_segments(
        &self,
        unit: &mut Unit,
        recording: &str,
    ) -> Result<Vec<jesinia_domain::TranscriptSegment>, PersistenceError> {
        self.store.held_labeled_segments(unit, recording).await
    }

    async fn held_examples(&self, unit: &mut Unit) -> Result<Vec<VoiceExample>, PersistenceError> {
        self.store.held_examples(unit).await
    }

    async fn held_examples_for_profile(
        &self,
        unit: &mut Unit,
        profile_id: &str,
    ) -> Result<Vec<VoiceExample>, PersistenceError> {
        self.store.held_examples_for_profile(unit, profile_id).await
    }

    async fn held_example_audio_links(
        &self,
        unit: &mut Unit,
        recording: &str,
    ) -> Result<Vec<ExampleAudioLink>, PersistenceError> {
        self.store.held_example_audio_links(unit, recording).await
    }

    async fn held_example_sources(
        &self,
        unit: &mut Unit,
        id: &str,
    ) -> Result<Option<Vec<ExampleSource>>, PersistenceError> {
        self.store.held_example_sources(unit, id).await
    }

    async fn insert_recording_example(
        &self,
        unit: &mut Unit,
        example: &VoiceExample,
        sources: &[ExampleSource],
    ) -> Result<RecordedExample, PersistenceError> {
        self.store
            .insert_recording_example(unit, example, sources)
            .await
    }
}

#[path = "source_label_preview.rs"]
mod source_label_preview;

#[path = "suggestion_admission.rs"]
mod suggestion_admission;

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
            hold_checked: None,
            hold_correction: None,
        }),
        Arc::new(LocalRecordingWorkOwnership::new(&library.database)),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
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

#[derive(Clone, Copy, Debug)]
enum TeachingChange {
    SpeakerRestored,
    TranscriptRestored,
    NewSpeakerRun,
    Overlap,
    MissingAudio,
    Timing,
    AudioBytes,
}

async fn change_teaching_evidence(
    library: &Library,
    seed: &Seed,
    profile: &SpeakerProfile,
    speaker: &SpeakerService,
    change: TeachingChange,
) {
    use jesinia_application::processing::RunWrites;

    let detail = library.store.detail(&seed.id).await.unwrap().unwrap();
    let original = &detail.segments[0];
    match change {
        TeachingChange::SpeakerRestored => {
            for profile_id in [None, Some(profile.id.clone())] {
                speaker
                    .correct(CorrectSegmentInput {
                        segment_id: original.id.clone(),
                        profile_id,
                        text: None,
                        action: "assign".into(),
                    })
                    .await
                    .unwrap();
            }
        }
        TeachingChange::TranscriptRestored => {
            let candidate = library
                .store
                .create_transcript_candidate(&CreateTranscriptCandidate {
                    recording_id: seed.id.clone(),
                    expected_revision: detail.transcript_revision,
                    track_ids: vec![seed.track.clone()],
                    model: "fixture".into(),
                    model_revision: "1".into(),
                })
                .await
                .unwrap();
            let owner = CandidateRunOwner {
                candidate_id: candidate.id.clone(),
                track_id: seed.track.clone(),
            };
            let mut run = library
                .store
                .start_candidate_run(
                    &owner,
                    &ProcessingRun {
                        id: format!("{}-replacement", seed.run),
                        recording_id: seed.id.clone(),
                        kind: "transcription".into(),
                        model: "fixture".into(),
                        model_revision: "1".into(),
                        started_at: THEN.into(),
                        completed_at: None,
                        status: "running".into(),
                        result: json!({}),
                        error: None,
                        configuration: json!({
                            "track":{"id":seed.track},
                            "request":{
                                "recording_id":seed.id,
                                "track_id":seed.track,
                                "model":"fixture",
                                "start_ms":0,
                                "duration_ms":null
                            },
                            "ownership_protocol":OWNERSHIP_PROTOCOL,
                            "control_protocol":CONTROL_PROTOCOL
                        }),
                    },
                    None,
                )
                .await
                .unwrap();
            run.status = "completed".into();
            run.completed_at = Some(THEN.into());
            let replacement = TranscriptSegment {
                id: format!("{}-0", run.id),
                run_id: run.id.clone(),
                ..original.clone()
            };
            library
                .store
                .finish_candidate_run(&owner, &run, &[replacement])
                .await
                .unwrap();
            let accepted = library
                .store
                .decide_candidate(&DecideCandidateInput {
                    recording_id: seed.id.clone(),
                    candidate_id: candidate.id,
                    expected_revision: detail.transcript_revision,
                    decision: CandidateDecision::Accept,
                })
                .await
                .unwrap();
            let changed = library.store.detail(&seed.id).await.unwrap().unwrap();
            assert_ne!(changed.segments[0].id, original.id);
            let restored = library
                .store
                .restore_original(&RestoreOriginalInput {
                    recording_id: seed.id.clone(),
                    expected_revision: accepted.resulting_revision,
                })
                .await
                .unwrap();
            assert!(restored.changed);
            let restored = library.store.detail(&seed.id).await.unwrap().unwrap();
            assert_eq!(restored.segments[0], *original);
        }
        TeachingChange::NewSpeakerRun | TeachingChange::Overlap => {
            let mut run = ProcessingRun {
                id: format!("{}-speaker-run", seed.run),
                recording_id: seed.id.clone(),
                kind: "diarization".into(),
                model: "fixture".into(),
                model_revision: "1".into(),
                started_at: THEN.into(),
                completed_at: None,
                status: "running".into(),
                result: json!({}),
                error: None,
                configuration: json!({"track":{"id":seed.track},"request":{}}),
            };
            library.store.start(&run).await.unwrap();
            run.status = "completed".into();
            run.completed_at = Some(THEN.into());
            run.result = json!({"intervals":[{"start_ms":0,"end_ms":4000,"speaker":"a","track_id":seed.track}]});
            if matches!(change, TeachingChange::Overlap) {
                run.result["intervals"].as_array_mut().unwrap().push(
                    json!({"start_ms":1000,"end_ms":2000,"speaker":"b","track_id":seed.track}),
                );
            }
            library.store.finish(&run, &[]).await.unwrap();
        }
        TeachingChange::Timing => {
            sqlx::query("UPDATE segments SET data=json_set(data,'$.end_ms',3900) WHERE id=?1")
                .bind(&original.id)
                .execute(&library.pool)
                .await
                .unwrap();
        }
        TeachingChange::MissingAudio => fs::remove_file(&seed.path).unwrap(),
        TeachingChange::AudioBytes => {
            fs::write(
                &seed.path,
                b"synthetic owned audio replaced during embedding",
            )
            .unwrap();
        }
    }
}

async fn edit_unrelated_turn(seed: &Seed, profile: &SpeakerProfile, speaker: &SpeakerService) {
    let unrelated = format!("{}-1", seed.run);
    for (action, profile_id, text) in [
        ("text", None, Some("Unrelated edited words".into())),
        ("assign", Some(profile.id.clone()), None),
    ] {
        speaker
            .correct(CorrectSegmentInput {
                segment_id: unrelated.clone(),
                profile_id,
                text,
                action: action.into(),
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn unrelated_edits_do_not_invalidate_pending_teaching() {
    for before_write in [false, true] {
        let library = Library::new().await;
        let (a, _, profile) = setup(&library).await;
        let (input, _) = teaching(&library, &a, &profile).await;
        let gate = Arc::new(Probe {
            hold: !before_write,
            ..Default::default()
        });
        let speaker = speakers(
            &library,
            library.store.clone(),
            gate.clone(),
            before_write.then(|| gate.clone()),
        );
        let writer = tokio::spawn({
            let speaker = speaker.clone();
            async move { speaker.teach_turn(input).await }
        });
        tokio::time::timeout(WAIT, gate.entered.notified())
            .await
            .unwrap();
        edit_unrelated_turn(&a, &profile, &speaker).await;
        gate.resume.notify_one();
        let result = tokio::time::timeout(WAIT, writer).await.unwrap().unwrap();
        let saved = match result {
            Ok(saved) => saved,
            Err(error) => panic!("unrelated edit before write {before_write}: {error:?}"),
        };
        assert_eq!((saved.start_ms, saved.end_ms), (0, 4000));
        assert_eq!(speaker.examples(None).await.unwrap().len(), 1);
        assert_eq!(gate.embeddings.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn teaching_rejects_review_changes_during_embedding_and_at_the_writer() {
    use TeachingChange::*;

    for (change, before_write) in [
        (SpeakerRestored, false),
        (SpeakerRestored, true),
        (TranscriptRestored, true),
        (NewSpeakerRun, true),
        (Overlap, true),
        (MissingAudio, true),
        (Timing, true),
        (AudioBytes, false),
    ] {
        let library = Library::new().await;
        let (a, _, profile) = setup(&library).await;
        let (input, _) = teaching(&library, &a, &profile).await;
        let gate = Arc::new(Probe {
            hold: !before_write,
            ..Default::default()
        });
        let speaker = speakers(
            &library,
            library.store.clone(),
            gate.clone(),
            before_write.then(|| gate.clone()),
        );
        let writer = tokio::spawn({
            let speaker = speaker.clone();
            async move { speaker.teach_turn(input).await }
        });
        tokio::time::timeout(WAIT, gate.entered.notified())
            .await
            .unwrap();
        change_teaching_evidence(&library, &a, &profile, &speaker, change).await;
        gate.resume.notify_one();
        let result = tokio::time::timeout(WAIT, writer).await.unwrap().unwrap();
        assert!(
            if matches!(change, Overlap) {
                matches!(result, Err(TeachSpeakerTurnError::Invalid(_)))
            } else {
                matches!(result, Err(TeachSpeakerTurnError::Conflict(_)))
            },
            "{change:?} before write {before_write}: {result:?}"
        );
        assert_eq!(gate.embeddings.load(Ordering::SeqCst), 1);
        assert!(speaker.examples(None).await.unwrap().is_empty());
    }

    let library = Library::new().await;
    let (a, _, profile) = setup(&library).await;
    let (input, _) = teaching(&library, &a, &profile).await;
    let speaker = speakers(
        &library,
        library.store.clone(),
        Arc::new(Probe::default()),
        None,
    );
    speaker.teach_turn(input).await.unwrap();
    assert_eq!(speaker.examples(None).await.unwrap().len(), 1);
}
