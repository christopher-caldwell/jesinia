use jesinia_application::{
    CapabilityError, LibraryWrites,
    audio_locations::AudioFileIdentityReader,
    capture::CaptureSessionId,
    jobs::{OWNERSHIP_PROTOCOL, ProcessingOwnership},
    processing::RunProcessingInput,
    processing_control::CONTROL_PROTOCOL,
    speakers::SpeakerWrites,
    storage::content::{audio::*, evidence::*, preview::*, *},
    transcripts::*,
};
use jesinia_database::{SqliteStore, create_empty, migrate, open_existing, open_read_only};
use jesinia_domain::{
    AudioTrack, Correction, ImportBundle, ProcessingRun, Recording, SpeakerProfile, TrackKind,
    TranscriptSegment, VoiceExample, storage::content::*,
};
use jesinia_infrastructure::{
    audio::LocalAudioIdentity,
    jobs::FileProcessingOwnership,
    storage::{LocalContentActivity, LocalStorageInspection},
};
use serde_json::json;
use sqlx::SqlitePool;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const THEN: &str = "2026-01-01T00:00:00Z";
const NOW: i64 = 1_798_416_000_000;
const A: &str = "8f174101-6819-4a71-848f-b763460461ce";
const B: &str = "8f174101-6819-4a71-848f-b763460461cf";
const TEXT: [&str; 2] = ["Synthetic ë", "Audio 🌳"];

struct Library {
    _directory: tempfile::TempDir,
    root: PathBuf,
    database: PathBuf,
    pool: SqlitePool,
    store: Arc<SqliteStore>,
}

struct Seed {
    id: String,
    track: String,
    run: String,
    path: PathBuf,
}

impl Library {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let database = root.join("fixture.db");
        create_empty(&database).await.unwrap();
        migrate(&database).await.unwrap();
        let pool = open_existing(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(pool.clone()));
        Self {
            _directory: directory,
            root,
            database,
            pool,
            store,
        }
    }

    async fn seed(&self, session: &str, alias: Option<&Path>, text: &[&str]) -> Seed {
        self.seed_audio(session, alias, text, None).await
    }

    async fn seed_audio(
        &self,
        session: &str,
        alias: Option<&Path>,
        text: &[&str],
        sparse_bytes: Option<u64>,
    ) -> Seed {
        self.seed_sources(session, alias, text, sparse_bytes, false)
            .await
    }

    async fn seed_sources(
        &self,
        session: &str,
        alias: Option<&Path>,
        text: &[&str],
        sparse_bytes: Option<u64>,
        include_system: bool,
    ) -> Seed {
        let session = CaptureSessionId::parse(session).unwrap();
        let id = session.recording_id();
        let track = format!("track-{id}");
        let path = self
            .root
            .join(format!("captures/{}/microphone-raw.caf", session.as_str()));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        if let Some(alias) = alias {
            symlink(alias, &path).unwrap();
        } else if let Some(bytes) = sparse_bytes {
            fs::File::create(&path).unwrap().set_len(bytes).unwrap();
        } else {
            fs::write(&path, b"synthetic owned audio for retention preview").unwrap();
        }
        let mut tracks = vec![fixture_audio_track(&id, &track, TrackKind::Microphone, &path).await];
        if include_system {
            let system = path.with_file_name("system-raw.caf");
            fs::write(&system, b"independent synthetic system audio").unwrap();
            tracks
                .push(fixture_audio_track(&id, "system-fixture", TrackKind::System, &system).await);
        }
        let track_ids = tracks
            .iter()
            .map(|track| track.id.clone())
            .collect::<Vec<_>>();
        self.store
            .import(&ImportBundle {
                recording: Recording {
                    id: id.clone(),
                    source_key: session.source_key(),
                    source_kind: "meeting".into(),
                    source_title: "Fixture".into(),
                    title_override: None,
                    generated_title: None,
                    created_at: THEN.into(),
                    duration_ms: Some(1000),
                    metadata: json!({"capture_mode":"meeting"}),
                },
                tracks,
                segments: vec![],
                original: json!({"transcript":null}),
                warnings: vec![],
            })
            .await
            .unwrap();
        let candidate = self
            .store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: id.clone(),
                expected_revision: 0,
                track_ids: track_ids.clone(),
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        let mut first_run = String::new();
        for (index, track) in track_ids.iter().enumerate() {
            let owner = CandidateRunOwner {
                candidate_id: candidate.id.clone(),
                track_id: track.clone(),
            };
            let request = RunProcessingInput {
                recording_id: id.clone(),
                track_id: track.clone(),
                model: "fixture".into(),
                start_ms: 0,
                duration_ms: None,
                word_timestamps: false,
            };
            let run_id = uuid::Uuid::new_v4().to_string();
            let mut run = self
                .store
                .start_candidate_run(
                    &owner,
                    &ProcessingRun {
                        id: run_id.clone(),
                        recording_id: id.clone(),
                        kind: "transcription".into(),
                        model: "fixture".into(),
                        model_revision: "1".into(),
                        started_at: THEN.into(),
                        completed_at: None,
                        status: "running".into(),
                        result: json!({}),
                        error: None,
                        configuration: json!({"request":request,"track":{"id":track},
                "ownership_protocol":OWNERSHIP_PROTOCOL,"control_protocol":CONTROL_PROTOCOL}),
                    },
                    None,
                )
                .await
                .unwrap();
            run.status = "completed".into();
            run.completed_at = Some(THEN.into());
            let segments: Vec<_> = text
                .iter()
                .enumerate()
                .map(|(ordinal, text)| TranscriptSegment {
                    id: format!("{run_id}-{ordinal}"),
                    recording_id: id.clone(),
                    run_id: run_id.clone(),
                    track_id: Some(track.clone()),
                    ordinal,
                    start_ms: Some(0),
                    end_ms: Some(999),
                    text: (*text).into(),
                    speaker_claim: None,
                    evidence: json!({}),
                })
                .collect();
            let settlement = self
                .store
                .finish_candidate_run(&owner, &run, &segments)
                .await
                .unwrap();
            assert_eq!(
                matches!(settlement, CandidateSettlement::Initialized { .. }),
                index + 1 == track_ids.len()
            );
            if index == 0 {
                first_run = run_id;
            }
        }
        Seed {
            id,
            track,
            run: first_run,
            path,
        }
    }

    fn activity(&self) -> LocalContentActivity {
        LocalContentActivity {
            root: self.root.clone(),
            database: self.database.clone(),
        }
    }

    fn counting_audio(&self) -> Arc<CountingAudio> {
        Arc::new(CountingAudio {
            filesystem: LocalStorageInspection {
                root: self.root.clone(),
                database: self.database.clone(),
            },
            calls: AtomicUsize::new(0),
        })
    }

    async fn service(
        &self,
        audio: Arc<CountingAudio>,
        activity: Arc<dyn ContentActivityInspection>,
    ) -> ContentPreviewService {
        let readonly = Arc::new(SqliteStore::new(
            open_read_only(&self.database).await.unwrap(),
        ));
        ContentPreviewService::new(
            ContentFactsService::new(readonly.clone()),
            ContentAudioService::new(readonly.clone(), audio),
            readonly,
            activity,
        )
    }

    async fn profile(&self) {
        self.store
            .create_profile(&SpeakerProfile {
                id: "fixture-profile".into(),
                name: "Synthetic label".into(),
                created_at: THEN.into(),
            })
            .await
            .unwrap();
    }

    async fn enroll(&self, seed: &Seed) {
        self.store.enroll(&example(seed)).await.unwrap();
    }
}

async fn fixture_audio_track(
    recording: &str,
    track: &str,
    kind: TrackKind,
    path: &Path,
) -> AudioTrack {
    let fingerprint = LocalAudioIdentity.identify(path).await.unwrap();
    AudioTrack {
        id: track.to_owned(),
        recording_id: recording.to_owned(),
        kind,
        path: path.to_str().unwrap().into(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(1000),
        available: true,
        size_bytes: Some(fingerprint.size_bytes),
        modified_unix_ms: Some(fingerprint.modified_unix_ms),
        provenance: json!({"ownership":"application_owned","content_sha256":fingerprint.sha256}),
    }
}

fn example(seed: &Seed) -> VoiceExample {
    VoiceExample {
        id: "fixture-example".into(),
        profile_id: "fixture-profile".into(),
        recording_id: seed.id.clone(),
        track_id: seed.track.clone(),
        start_ms: 0,
        end_ms: 3000,
        model: "synthetic".into(),
        revision: "1".into(),
        capture_domain: "microphone".into(),
        vector: vec![1.],
        verified_at: THEN.into(),
    }
}

struct CountingAudio {
    filesystem: LocalStorageInspection,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl ContentAudioInspection for CountingAudio {
    async fn start_content_audio(
        &self,
        targets: Vec<ContentAudioLocator>,
        mode: ContentAudioInspectionMode,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.filesystem.start_content_audio(targets, mode).await
    }
}

fn policy() -> ContentRetentionPolicy {
    ContentRetentionPolicy {
        defaults: ContentRetentionDefaults {
            audio: AudioRetentionRule::AfterSuccessfulOutcome,
            transcript: TranscriptRetentionRule::AfterAge {
                days: 1.try_into().unwrap(),
            },
        },
        ..Default::default()
    }
}

fn input() -> ContentFactsPageInput {
    ContentFactsPageInput {
        selection: ContentPolicySelection::Hypothetical { policy: policy() },
        now_ms: NOW,
        limit: MAX_CONTENT_FACTS_PAGE,
        after: None,
        expected_revision: None,
    }
}

#[tokio::test]
async fn production_readonly_preview_composes_policies_and_scoped_candidate_bytes() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let audio = library.counting_audio();
    let service = library
        .service(audio.clone(), Arc::new(library.activity()))
        .await;
    let saved = service
        .page(ContentFactsPageInput {
            selection: ContentPolicySelection::Saved,
            ..input()
        })
        .await
        .unwrap();
    assert_eq!(saved.totals.audio_candidate_files, 0);
    assert_eq!(saved.totals.transcript_candidate_recordings, 0);
    assert_eq!(audio.calls.load(Ordering::Relaxed), 0);
    let preview = service.page(input()).await.unwrap();
    let meta = fs::metadata(&seed.path).unwrap();
    assert_eq!(preview.totals.audio_candidate_files, 1);
    assert_eq!(preview.totals.audio_logical_bytes, meta.len());
    assert_eq!(preview.totals.audio_allocated_bytes, meta.blocks() * 512);
    assert_eq!(
        preview.recordings[0].audio.tracks[0]
            .candidate
            .as_ref()
            .unwrap()
            .track_id,
        seed.track
    );
    assert_eq!(preview.totals.transcript_candidate_recordings, 1);
    assert_eq!(
        preview.totals.transcript_current_logical_bytes,
        TEXT.iter().map(|text| text.len() as u64).sum::<u64>()
    );
    assert!(preview.recordings[0].transcript.candidate);
    assert_eq!(
        preview.recordings[0]
            .transcript
            .current
            .as_ref()
            .unwrap()
            .observed_segments,
        2
    );
    assert_eq!(preview.revision, saved.revision);
    assert!(
        !preview.coverage.more_recordings
            && !preview.coverage.incomplete_audio
            && !preview.coverage.incomplete_transcript
    );
    assert!(!serde_json::to_string(&preview).unwrap().contains(TEXT[0]));
    assert!(!library.root.join("playback").exists());
    assert!(!library.root.join("models").exists());
    assert!(!library.root.join("fixture.db.processing-leases").exists());

    let settings = ContentRetentionService::new(library.store.clone(), library.store.clone());
    settings
        .save_policy(SaveContentRetentionPolicyInput {
            policy: policy(),
            expected_revision: saved.revision.policy,
        })
        .await
        .unwrap();
    let saved = service
        .page(ContentFactsPageInput {
            selection: ContentPolicySelection::Saved,
            ..input()
        })
        .await
        .unwrap();
    assert_eq!(
        saved.totals.audio_logical_bytes,
        preview.totals.audio_logical_bytes
    );
    assert_eq!(
        saved.totals.transcript_current_logical_bytes,
        preview.totals.transcript_current_logical_bytes
    );
}

#[tokio::test]
async fn playback_processing_enrollment_and_saved_text_dependencies_are_scoped() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let audio = library.counting_audio();
    let service = library
        .service(audio.clone(), Arc::new(library.activity()))
        .await;

    let playback_root = library.root.join("playback");
    fs::create_dir(&playback_root).unwrap();
    let playback = fs::File::create(playback_root.join(".source-use.lock")).unwrap();
    playback.lock_shared().unwrap();
    let preview = service.page(input()).await.unwrap();
    assert!(
        preview.recordings[0]
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::ActivePlayback)
    );
    assert!(preview.recordings[0].transcript.candidate);
    drop(playback);

    let owner = FileProcessingOwnership::for_database(&library.database).unwrap();
    let lease = owner.try_acquire(&seed.run).await.unwrap().unwrap();
    let preview = service.page(input()).await.unwrap();
    assert!(
        preview.recordings[0]
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::ActiveProcessing)
    );
    assert!(
        preview.recordings[0]
            .transcript
            .blockers
            .contains(&ContentPreviewBlocker::ActiveProcessing)
    );
    drop(lease);

    let model_lock = jesinia_infrastructure::models::ModelFiles::new(library.root.join("models"))
        .acquire()
        .unwrap();
    let preview = service.page(input()).await.unwrap();
    assert!(
        preview.recordings[0]
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::ActiveModels)
    );
    assert!(
        preview.recordings[0]
            .transcript
            .blockers
            .contains(&ContentPreviewBlocker::ActiveModels)
    );
    drop(model_lock);

    library.profile().await;
    library.enroll(&seed).await;
    let preview = service.page(input()).await.unwrap();
    assert!(
        preview.recordings[0]
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::ConfirmedEnrollment)
    );
    assert!(
        preview.recordings[0]
            .transcript
            .blockers
            .contains(&ContentPreviewBlocker::ConfirmedEnrollment)
    );
    assert_eq!(audio.calls.load(Ordering::Relaxed), 0);
    library
        .store
        .remove_example("fixture-example")
        .await
        .unwrap();
    library
        .store
        .correct(
            &Correction {
                id: "saved-edit".into(),
                segment_id: format!("{}-0", seed.run),
                profile_id: None,
                replacement_text: Some("saved fixture correction".into()),
                action: "text".into(),
                created_at: THEN.into(),
                batch: None,
            },
            0,
            None,
        )
        .await
        .unwrap();
    sqlx::query("INSERT INTO meeting_notes_revisions(id, recording_id, data) VALUES ('saved-notes', ?1, '{}')")
        .bind(&seed.id).execute(&library.pool).await.unwrap();
    sqlx::query("INSERT INTO transcript_cleanup_versions(id, recording_id, data) VALUES ('saved-cleanup', ?1, ?2)")
        .bind(&seed.id)
        .bind(json!({"id":"saved-cleanup","recording_id":seed.id,"rows":[]}).to_string())
        .execute(&library.pool).await.unwrap();
    let preview = service.page(input()).await.unwrap();
    assert_eq!(preview.totals.audio_candidate_files, 1);
    assert_eq!(preview.totals.transcript_candidate_recordings, 0);
    assert!(
        preview.recordings[0]
            .transcript
            .blockers
            .contains(&ContentPreviewBlocker::SavedCorrections)
    );
    assert!(
        preview.recordings[0]
            .transcript
            .blockers
            .contains(&ContentPreviewBlocker::SavedNotes)
    );
    assert!(
        preview.recordings[0]
            .transcript
            .blockers
            .contains(&ContentPreviewBlocker::SavedCleanup)
    );
}

#[tokio::test]
async fn shared_aliases_never_enter_candidate_totals_on_either_page() {
    let library = Library::new().await;
    let a = library.seed(A, None, &TEXT).await;
    library.seed(B, Some(&a.path), &TEXT).await;
    let service = library
        .service(library.counting_audio(), Arc::new(library.activity()))
        .await;
    let first = service
        .page(ContentFactsPageInput {
            limit: 1,
            ..input()
        })
        .await
        .unwrap();
    assert!(first.coverage.more_recordings);
    let second = service
        .page(ContentFactsPageInput {
            limit: 1,
            after: first.next.clone(),
            ..input()
        })
        .await
        .unwrap();
    assert!(!second.coverage.more_recordings);
    for page in [&first, &second] {
        let audio = &page.recordings[0].audio;
        assert!(
            audio.tracks[0]
                .blockers
                .contains(&ContentPreviewBlocker::SharedAudio)
        );
        assert_eq!(page.totals.audio_candidate_files, 0);
        assert_eq!(page.totals.audio_logical_bytes, 0);
        assert!(page.recordings[0].transcript.candidate);
    }
}

struct EnrollOnFinalProbe {
    activity: LocalContentActivity,
    store: Arc<SqliteStore>,
    example: VoiceExample,
    reads: AtomicUsize,
}

#[async_trait::async_trait]
impl ContentActivityInspection for EnrollOnFinalProbe {
    async fn observe_content_activity(
        &self,
        subjects: &[ContentActivitySubject],
        check_playback: bool,
    ) -> Result<ContentActivityObservation, CapabilityError> {
        let result = self
            .activity
            .observe_content_activity(subjects, check_playback)
            .await?;
        if self.reads.fetch_add(1, Ordering::Relaxed) == 1 {
            self.store
                .enroll(&self.example)
                .await
                .map_err(CapabilityError::new)?;
        }
        Ok(result)
    }
}

#[tokio::test]
async fn continuation_and_final_review_reject_revisions_for_new_dependency_evidence() {
    let library = Library::new().await;
    let a = library.seed(A, None, &TEXT).await;
    library.seed(B, None, &TEXT).await;
    library.profile().await;
    let audio = library.counting_audio();
    let service = library
        .service(audio.clone(), Arc::new(library.activity()))
        .await;
    let first = service
        .page(ContentFactsPageInput {
            limit: 1,
            ..input()
        })
        .await
        .unwrap();
    let settings = ContentRetentionService::new(library.store.clone(), library.store.clone());
    settings
        .save_policy(SaveContentRetentionPolicyInput {
            policy: policy(),
            expected_revision: first.revision.policy,
        })
        .await
        .unwrap();
    assert!(matches!(
        service.page(ContentFactsPageInput { limit: 1, after: first.next, ..input() }).await,
        Err(ReadContentPreviewError::Stale { expected, actual })
            if actual.policy > expected.policy
    ));

    let first = service
        .page(ContentFactsPageInput {
            limit: 1,
            ..input()
        })
        .await
        .unwrap();
    let activity = Arc::new(EnrollOnFinalProbe {
        activity: library.activity(),
        store: library.store.clone(),
        example: example(&a),
        reads: AtomicUsize::new(0),
    });
    let service_with_write = library.service(audio, activity).await;
    assert!(matches!(
        service_with_write.page(input()).await,
        Err(ReadContentPreviewError::Stale { expected, actual })
            if actual.policy == expected.policy && actual.evidence > expected.evidence
    ));
    assert!(matches!(
        service.page(ContentFactsPageInput { limit: 1, after: first.next, ..input() }).await,
        Err(ReadContentPreviewError::Stale { expected, actual })
            if actual.policy == expected.policy && actual.evidence > expected.evidence
    ));
    let fresh = service.page(input()).await.unwrap();
    let enrolled = fresh
        .recordings
        .iter()
        .find(|row| row.recording_id == a.id)
        .unwrap();
    assert!(
        enrolled
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::ConfirmedEnrollment)
    );
    assert_eq!(fresh.totals.audio_candidate_files, 1);
}

#[tokio::test]
async fn incomplete_audio_and_capped_transcript_accounting_return_partial_coverage() {
    let library = Library::new().await;
    let text = vec!["fixture"; MAX_PREVIEW_TRANSCRIPT_SEGMENTS + 4];
    library.seed(A, None, &text).await;
    // A potentially related live locator cannot be resolved. Its recording is
    // outside the inspected page and adds no dependency row on that page.
    sqlx::query("INSERT INTO recordings (id,source_key,source_kind,source_title,created_at,metadata,original) VALUES ('z-offpage','file:off','file','off',?1,'{}','{}')")
        .bind(THEN).execute(&library.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO tracks VALUES ('unresolved','z-offpage','{\"path\":\"relative.wav\"}')",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    let service = library
        .service(library.counting_audio(), Arc::new(library.activity()))
        .await;
    let page = service
        .page(ContentFactsPageInput {
            limit: 1,
            ..input()
        })
        .await
        .unwrap();
    assert!(
        page.coverage.more_recordings
            && page.coverage.incomplete_audio
            && page.coverage.incomplete_transcript
    );
    assert!(
        page.recordings[0]
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::AudioReferencesIncomplete)
    );
    assert!(
        page.recordings[0]
            .transcript
            .blockers
            .contains(&ContentPreviewBlocker::TranscriptAccountingIncomplete)
    );
    let current = page.recordings[0].transcript.current.as_ref().unwrap();
    assert_eq!(
        current.observed_segments,
        (MAX_PREVIEW_TRANSCRIPT_SEGMENTS + 1) as u64
    );
    assert!(current.logical_bytes.is_none());
    assert_eq!(page.totals.audio_candidate_files, 0);
    assert_eq!(page.totals.transcript_candidate_recordings, 0);
}

#[tokio::test]
async fn scoped_transcript_and_enrollment_queries_use_indexes() {
    use sqlx::Row;
    let library = Library::new().await;
    let dependencies = format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../src/storage/content_preview_dependencies.sql")
    );
    let plan = sqlx::query(&dependencies)
        .bind("fixture")
        .fetch_all(&library.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join("\n");
    for index in [
        "voice_examples_recording_ref",
        "voice_examples_track_ref",
        "meeting_notes_revisions_recording",
        "meeting_assistance_unfinished",
    ] {
        assert!(
            plan.lines()
                .any(|line| line.contains("SEARCH") && line.contains(index)),
            "{plan}"
        );
    }
    let cleanup = format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../src/storage/cleanup_count.sql")
    );
    let rows = sqlx::query(&cleanup)
        .bind("fixture")
        .bind(2_i64)
        .fetch_all(&library.pool)
        .await
        .unwrap();
    assert!(rows.iter().any(|row| {
        let line = row.get::<String, _>("detail");
        line.contains("SEARCH") && line.contains("transcript_cleanup_versions_recording")
    }));
    let uncertain = format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../src/storage/content_preview_enrollment.sql")
    );
    let plan = sqlx::query(&uncertain)
        .fetch_all(&library.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("USING INDEX voice_examples_uncertain_ref"),
        "{plan}"
    );
    let transcript = format!(
        "EXPLAIN QUERY PLAN {}",
        include_str!("../src/storage/content_preview_transcript.sql")
    );
    let plan = sqlx::query(&transcript)
        .bind("fixture")
        .bind((MAX_PREVIEW_TRANSCRIPT_SEGMENTS + 1) as i64)
        .fetch_all(&library.pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.lines()
            .any(|line| line.contains("SEARCH s USING INDEX segments_recording_run")),
        "{plan}"
    );
    assert!(
        !plan
            .lines()
            .any(|line| matches!(line, "SCAN segments" | "SCAN s")),
        "{plan}"
    );
    println!("{plan}");
}

struct PlaybackOnFinalProbe {
    activity: LocalContentActivity,
    reads: AtomicUsize,
    held: std::sync::Mutex<Option<fs::File>>,
}

#[async_trait::async_trait]
impl ContentActivityInspection for PlaybackOnFinalProbe {
    async fn observe_content_activity(
        &self,
        subjects: &[ContentActivitySubject],
        check_playback: bool,
    ) -> Result<ContentActivityObservation, CapabilityError> {
        if self.reads.fetch_add(1, Ordering::Relaxed) == 1 {
            let directory = self.activity.root.join("playback");
            fs::create_dir(&directory).unwrap();
            let marker = fs::File::create(directory.join(".source-use.lock")).unwrap();
            marker.lock_shared().unwrap();
            *self.held.lock().unwrap() = Some(marker);
        }
        self.activity
            .observe_content_activity(subjects, check_playback)
            .await
    }
}

#[tokio::test]
async fn playback_starting_during_audio_observation_blocks_the_final_audio_candidate() {
    let library = Library::new().await;
    library.seed(A, None, &TEXT).await;
    let audio = library.counting_audio();
    let activity = Arc::new(PlaybackOnFinalProbe {
        activity: library.activity(),
        reads: AtomicUsize::new(0),
        held: std::sync::Mutex::new(None),
    });
    let service = library.service(audio.clone(), activity).await;
    let preview = service.page(input()).await.unwrap();
    assert_eq!(audio.calls.load(Ordering::Relaxed), 1);
    assert!(
        preview.recordings[0]
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::ActivePlayback)
    );
    assert!(preview.recordings[0].audio.tracks[0].candidate.is_none());
    assert_eq!(preview.totals.audio_logical_bytes, 0);
    assert!(preview.recordings[0].transcript.candidate);
}

#[tokio::test]
async fn an_unsafe_existing_lease_marker_keeps_audio_without_creating_another_marker() {
    let library = Library::new().await;
    library.seed(A, None, &TEXT).await;
    let audio = library.counting_audio();
    let playback = library.root.join("playback");
    fs::create_dir(&playback).unwrap();
    let marker = playback.join(".source-use.lock");
    symlink(library.root.join("untrusted"), &marker).unwrap();
    let service = library
        .service(audio.clone(), Arc::new(library.activity()))
        .await;
    let preview = service.page(input()).await.unwrap();
    assert!(
        preview.recordings[0]
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::PlaybackEvidenceUnknown)
    );
    assert!(preview.coverage.incomplete_audio);
    assert!(preview.recordings[0].transcript.candidate);
    assert_eq!(audio.calls.load(Ordering::Relaxed), 0);
    assert!(fs::symlink_metadata(&marker).unwrap().is_symlink());
    assert!(!library.root.join("untrusted").exists());
}

#[tokio::test]
async fn changes_to_current_text_invalidate_the_scoped_byte_observation() {
    let library = Library::new().await;
    let seed = library.seed(A, None, &TEXT).await;
    let service = library
        .service(library.counting_audio(), Arc::new(library.activity()))
        .await;
    let before = service.page(input()).await.unwrap();
    sqlx::query("UPDATE segments SET data = json_set(data, '$.text', ?1) WHERE id = ?2")
        .bind("new synthetic Current bytes")
        .bind(format!("{}-0", seed.run))
        .execute(&library.pool)
        .await
        .unwrap();
    assert!(matches!(
        service.page(ContentFactsPageInput { expected_revision: Some(before.revision), ..input() }).await,
        Err(ReadContentPreviewError::Stale { expected, actual })
            if actual.policy == expected.policy && actual.evidence > expected.evidence
    ));
    let after = service.page(input()).await.unwrap();
    assert_eq!(
        after.totals.transcript_current_logical_bytes,
        ("new synthetic Current bytes".len() + TEXT[1].len()) as u64
    );
}

#[tokio::test]
async fn unresolvable_enrollment_anchors_hold_candidates_without_inspecting_audio() {
    let library = Library::new().await;
    library.seed(A, None, &TEXT).await;
    library.profile().await;
    sqlx::query(
        "INSERT INTO voice_examples(id,profile_id,data) VALUES ('legacy','fixture-profile','{}')",
    )
    .execute(&library.pool)
    .await
    .unwrap();
    let audio = library.counting_audio();
    let service = library
        .service(audio.clone(), Arc::new(library.activity()))
        .await;
    let preview = service.page(input()).await.unwrap();
    assert!(
        preview.recordings[0]
            .audio
            .blockers
            .contains(&ContentPreviewBlocker::UncertainEnrollment)
    );
    assert!(
        preview.recordings[0]
            .transcript
            .blockers
            .contains(&ContentPreviewBlocker::UncertainEnrollment)
    );
    assert!(preview.coverage.incomplete_audio && preview.coverage.incomplete_transcript);
    assert_eq!(audio.calls.load(Ordering::Relaxed), 0);
}

#[path = "fixtures/owned_audio_review.rs"]
mod owned_audio_review;

#[path = "fixtures/locked_audio_review.rs"]
mod locked_audio_review;

#[path = "fixtures/audio_removal_journal.rs"]
mod audio_removal_journal;

#[path = "fixtures/owned_audio_release.rs"]
mod owned_audio_release;
#[path = "fixtures/owned_audio_settlement.rs"]
mod owned_audio_settlement;
#[path = "fixtures/owned_audio_staging.rs"]
mod owned_audio_staging;

#[path = "fixtures/owned_audio_recovery.rs"]
mod owned_audio_recovery;

#[path = "fixtures/content_inventory.rs"]
mod content_inventory;

#[path = "fixtures/capture_source_inventory.rs"]
mod capture_source_inventory;

#[path = "fixtures/processing_artifact_inventory.rs"]
mod processing_artifact_inventory;

#[path = "fixtures/recovery_artifact_inventory.rs"]
mod recovery_artifact_inventory;

#[path = "fixtures/exact_content_review.rs"]
mod exact_content_review;

#[path = "fixtures/exact_owned_files.rs"]
mod exact_owned_files;

#[path = "fixtures/exact_processing_files.rs"]
mod exact_processing_files;

#[path = "fixtures/content_removal_review.rs"]
mod content_removal_review;

#[path = "fixtures/durable_content_removal_review.rs"]
mod durable_content_removal_review;

#[path = "fixtures/content_removal_authorization.rs"]
mod content_removal_authorization;

#[path = "fixtures/content_removal_execution.rs"]
mod content_removal_execution;

#[path = "fixtures/manual_assistance_admission.rs"]
mod manual_assistance_admission;

#[path = "fixtures/enrollment_admission.rs"]
mod enrollment_admission;

#[path = "fixtures/bulk_carry_approval.rs"]
mod bulk_carry_approval;

#[path = "fixtures/bulk_content_removal_review.rs"]
mod bulk_content_removal_review;
#[path = "fixtures/bulk_execution.rs"]
mod bulk_execution;

#[path = "fixtures/recording_deletion.rs"]
mod recording_deletion;
