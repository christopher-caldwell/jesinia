use jesinia_application::{
    LibraryQueries, LibraryWrites, RecordingListEntryQueries,
    processing::RunWrites,
    speakers::{SpeakerQueries, SpeakerWrites},
    transcripts::*,
};
#[path = "fixtures/discard_preview.rs"]
mod discard_preview;
use discard_preview::discard_preview;

use jesinia_database::*;
use jesinia_domain::*;
use serde_json::json;
#[path = "fixtures/candidate_processing.rs"]
mod candidate_processing;
#[path = "fixtures/meeting_worker.rs"]
mod meeting_worker;

struct FixtureCaptureLease;
impl jesinia_application::capture::CaptureLease for FixtureCaptureLease {}

async fn database() -> (tempfile::TempDir, SqliteStore) {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("test.db");
    create_empty(&p).await.unwrap();
    migrate(&p).await.unwrap();
    let store = SqliteStore::new(open_existing(&p).await.unwrap());
    (tmp, store)
}
fn bundle() -> ImportBundle {
    ImportBundle {
        recording: Recording {
            id: "r".into(),
            source_key: "original:r".into(),
            source_kind: "meeting".into(),
            source_title: "Original title".into(),
            title_override: None,
            generated_title: None,
            created_at: "2026-01-01".into(),
            duration_ms: Some(10000),
            metadata: json!({"read_only":true}),
        },
        tracks: vec![AudioTrack {
            id: "track".into(),
            recording_id: "r".into(),
            kind: TrackKind::System,
            path: "/missing/source.m4a".into(),
            start_offset_ms: Some(2800),
            sample_rate: Some(48000),
            duration_ms: Some(10000),
            available: false,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: json!({}),
        }],
        segments: vec![TranscriptSegment {
            id: "segment".into(),
            recording_id: "r".into(),
            run_id: "import:r".into(),
            track_id: None,
            ordinal: 0,
            start_ms: Some(2000),
            end_ms: Some(3000),
            text: "Original evidence".into(),
            speaker_claim: Some("Me".into()),
            evidence: json!({"verified":false}),
        }],
        original: json!({"raw":"retained"}),
        warnings: vec![],
    }
}
#[tokio::test]
async fn import_idempotency_title_search_and_read_only_runtime() {
    let (tmp, s) = database().await;
    assert!(s.import(&bundle()).await.unwrap());
    assert!(!s.import(&bundle()).await.unwrap());
    assert!(s.rename("r", "My title").await.unwrap());
    assert!(!s.rename("absent", "x").await.unwrap());
    s.import(&bundle()).await.unwrap();
    assert_eq!(
        s.detail("r").await.unwrap().unwrap().recording.title(),
        "My title"
    );
    assert_eq!(s.list(Some("evidence")).await.unwrap().len(), 1);
    let ro = SqliteStore::new(open_read_only(&tmp.path().join("test.db")).await.unwrap());
    assert!(ro.rename("r", "no").await.is_err());
    assert_eq!(ro.list(None).await.unwrap().len(), 1);
}
#[tokio::test]
async fn bad_import_rolls_back_and_concurrent_import_is_atomic() {
    let (_tmp, s) = database().await;
    let mut bad = bundle();
    bad.tracks[0].recording_id = "missing".into();
    assert!(s.import(&bad).await.is_err());
    assert!(s.list(None).await.unwrap().is_empty());
    let b = bundle();
    let (a, c) = tokio::join!(s.import(&b), s.import(&b));
    assert_ne!(a.unwrap(), c.unwrap());
}
#[tokio::test]
async fn unmarked_completion_retains_evidence_without_replacing_import_or_corrections() {
    let (_tmp, s) = database().await;
    s.import(&bundle()).await.unwrap();
    s.create_profile(&SpeakerProfile {
        id: "person".into(),
        name: "Synthetic".into(),
        created_at: "now".into(),
    })
    .await
    .unwrap();
    s.correct(
        &Correction {
            id: "c".into(),
            segment_id: "segment".into(),
            profile_id: Some("person".into()),
            replacement_text: Some("Human correction".into()),
            action: "assign".into(),
            created_at: "now".into(),
            batch: None,
        },
        0,
        None,
    )
    .await
    .unwrap();
    let mut run = ProcessingRun {
        id: "run".into(),
        recording_id: "r".into(),
        kind: "transcription".into(),
        model: "model".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: "now".into(),
        completed_at: None,
        configuration: json!({}),
        result: json!({}),
        error: None,
    };
    s.start(&run).await.unwrap();
    assert_eq!(
        s.detail("r").await.unwrap().unwrap().segments[0].id,
        "segment"
    );
    run.status = "completed".into();
    let mut segment = bundle().segments.remove(0);
    segment.id = "new".into();
    segment.run_id = "run".into();
    s.finish(&run, &[segment]).await.unwrap();
    let d = s.detail("r").await.unwrap().unwrap();
    assert_eq!(d.segments.len(), 1);
    assert_eq!(d.segments[0].id, "segment");
    assert_eq!(s.segment("new").await.unwrap().unwrap().run_id, "run");
    assert_eq!(d.corrections.len(), 1);
    assert_eq!(
        s.segment("segment").await.unwrap().unwrap().text,
        "Original evidence"
    );
    assert!(s.finish(&run, &[]).await.is_err());
    s.delete_profile("person").await.unwrap();
    assert!(
        s.corrections("segment").await.unwrap()[0]
            .profile_id
            .is_none()
    );
}
#[tokio::test]
async fn doctor_does_not_create_storage() {
    let t = tempfile::tempdir().unwrap();
    let absent = t.path().join("absent.db");
    assert!(verify(&absent).await.is_err());
    assert!(!absent.exists());
    assert!(open_read_only(&absent).await.is_err());
    assert!(!absent.exists());
}

#[tokio::test]
async fn foreign_database_is_refused_before_wal_or_migration() {
    use sqlx::sqlite::SqlitePoolOptions;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("foreign.db");
    let pool = SqlitePoolOptions::new()
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    sqlx::query("CREATE TABLE original_evidence(content TEXT)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO original_evidence VALUES('unchanged')")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let original = std::fs::read(&path).unwrap();
    assert!(open_existing(&path).await.is_err());
    assert!(migrate(&path).await.is_err());
    assert!(open_read_only(&path).await.is_err());
    assert_eq!(original, std::fs::read(&path).unwrap());
    assert!(!dir.path().join("foreign.db-wal").exists());
}
#[tokio::test]
async fn concurrent_corrections_compare_and_append() {
    let (_tmp, store) = database().await;
    store.import(&bundle()).await.unwrap();
    let c = Correction {
        id: "a".into(),
        segment_id: "segment".into(),
        profile_id: None,
        replacement_text: Some("one".into()),
        action: "text".into(),
        created_at: "now".into(),
        batch: None,
    };
    let mut other = c.clone();
    other.id = "b".into();
    other.replacement_text = Some("two".into());
    let (a, b) = tokio::join!(store.correct(&c, 0, None), store.correct(&other, 0, None));
    assert_ne!(a.unwrap(), b.unwrap());
    assert_eq!(store.corrections("segment").await.unwrap().len(), 1);
}

struct FixtureModels;
#[async_trait::async_trait]
impl jesinia_application::LocalModels for FixtureModels {
    async fn selection(
        &self,
    ) -> Result<jesinia_application::ModelSelection, jesinia_application::CapabilityError> {
        Ok(Default::default())
    }
    async fn list(
        &self,
    ) -> Result<Vec<jesinia_application::ModelInfo>, jesinia_application::CapabilityError> {
        Ok(vec![])
    }
    async fn install(
        &self,
        _: &str,
    ) -> Result<jesinia_application::ModelInfo, jesinia_application::CapabilityError> {
        Err(jesinia_application::CapabilityError::message(
            "test does not install",
        ))
    }
    async fn verify(
        &self,
        id: &str,
    ) -> Result<jesinia_application::ModelInfo, jesinia_application::CapabilityError> {
        Ok(jesinia_application::ModelInfo {
            experimental_word_timestamps: false,
            id: id.into(),
            category: "asr".into(),
            revision: "test".into(),
            installed: true,
            verified: true,
            bytes: Some(1),
            license: "test".into(),
            path: None,
            detail: json!({}),
        })
    }
    async fn select(&self, _: &str) -> Result<(), jesinia_application::CapabilityError> {
        Ok(())
    }
    async fn select_embedding(&self, _: &str) -> Result<(), jesinia_application::CapabilityError> {
        Ok(())
    }
    async fn remove(&self, _: &str) -> Result<(), jesinia_application::CapabilityError> {
        Ok(())
    }
}
struct FixtureEngine;
#[async_trait::async_trait]
impl jesinia_application::processing::VoiceEmbeddings for FixtureEngine {
    async fn embed(
        &self,
        _: &jesinia_application::processing::EmbeddingRequest,
    ) -> Result<
        jesinia_application::processing::EmbeddingOutput,
        jesinia_application::CapabilityError,
    > {
        Ok(jesinia_application::processing::EmbeddingOutput {
            model: "test".into(),
            revision: "1".into(),
            vector: vec![1., 0.],
            metrics: json!({"mock":true}),
        })
    }
}

#[tokio::test]
async fn teaching_from_a_current_assigned_turn_requires_exact_reviewed_audio() {
    use jesinia_application::speakers::*;
    use std::sync::Arc;

    let (tmp, store) = database().await;
    let mut fixture = bundle();
    fixture.tracks[0].available = true;
    let audio = tmp.path().join("synthetic.audio");
    std::fs::write(&audio, b"synthetic owned audio").unwrap();
    fixture.tracks[0].path = audio.to_string_lossy().into_owned();
    fixture.segments[0].track_id = Some("track".into());
    fixture.segments[0].start_ms = Some(4000);
    fixture.segments[0].end_ms = Some(8400);
    store.import(&fixture).await.unwrap();
    let store = Arc::new(store);
    let service = SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        Arc::new(FixtureEngine),
        Arc::new(FixtureModels),
        store.clone(),
        Arc::new(
            jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                &tmp.path().join("test.db"),
            ),
        ),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
    );
    let person = service.create("Public fixture").await.unwrap();
    let mut detail = store.detail("r").await.unwrap().unwrap();
    let segment = &detail.segments[0];
    let clip = detail.reviewed_voice_clip(segment).unwrap();
    assert_eq!(
        (clip.interval.start_ms, clip.interval.duration_ms),
        (1200, 4400)
    );
    let mut inconsistent = segment.clone();
    inconsistent.evidence["local_start_ms"] = json!(0);
    assert!(detail.reviewed_voice_clip(&inconsistent).is_err());
    detail.tracks[0].duration_ms = Some(5500);
    assert!(detail.reviewed_voice_clip(segment).is_err());
    let mut input = TeachSpeakerTurnInput {
        segment_id: "segment".into(),
        profile_id: person.id.clone(),
        clip,
        confirmed: true,
    };
    assert!(matches!(
        service.teach_turn(input.clone()).await,
        Err(TeachSpeakerTurnError::Conflict(_))
    ));
    assert!(service.examples(Some(&person.id)).await.unwrap().is_empty());

    let assign = |profile_id| CorrectSegmentInput {
        segment_id: "segment".into(),
        profile_id,
        text: None,
        action: "assign".into(),
    };
    service
        .correct(assign(Some(person.id.clone())))
        .await
        .unwrap();
    assert!(service.examples(Some(&person.id)).await.unwrap().is_empty());
    assert!(matches!(
        service.teach_turn(input.clone()).await,
        Err(TeachSpeakerTurnError::Conflict(_))
    ));
    let assigned = store.detail("r").await.unwrap().unwrap();
    input.clip = assigned.reviewed_voice_clip(&assigned.segments[0]).unwrap();
    input.confirmed = false;
    assert!(matches!(
        service.teach_turn(input.clone()).await,
        Err(TeachSpeakerTurnError::ConfirmationRequired(_))
    ));
    input.confirmed = true;
    let mut changed = input.clone();
    changed.clip.interval.start_ms += 1;
    assert!(matches!(
        service.teach_turn(changed).await,
        Err(TeachSpeakerTurnError::Conflict(_))
    ));
    let example = service.teach_turn(input.clone()).await.unwrap();
    assert_eq!((example.start_ms, example.end_ms), (1200, 5600));
    assert_eq!(example.capture_domain, "system");
    assert_eq!(
        service.teach_turn(input.clone()).await.unwrap().id,
        example.id
    );
    assert_eq!(service.examples(Some(&person.id)).await.unwrap().len(), 1);
    service.undo("segment").await.unwrap();
    assert!(matches!(
        service.teach_turn(input).await,
        Err(TeachSpeakerTurnError::Conflict(_))
    ));
    // Undoing the assignment retires what was taught from it.
    assert!(service.examples(Some(&person.id)).await.unwrap().is_empty());
}

#[tokio::test]
async fn teaching_and_candidates_judge_the_same_run_the_reader_shows() {
    use jesinia_application::{LibraryService, speakers::*};
    use std::sync::Arc;

    let (tmp, store) = database().await;
    let mut fixture = bundle();
    fixture.tracks[0].available = true;
    let audio = tmp.path().join("synthetic.audio");
    std::fs::write(&audio, b"synthetic owned audio").unwrap();
    fixture.tracks[0].path = audio.to_string_lossy().into_owned();
    fixture.segments[0].track_id = Some("track".into());
    fixture.segments[0].start_ms = Some(4000);
    fixture.segments[0].end_ms = Some(8400);
    store.import(&fixture).await.unwrap();
    let store = Arc::new(store);
    let service = SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        Arc::new(FixtureEngine),
        Arc::new(FixtureModels),
        store.clone(),
        Arc::new(
            jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                &tmp.path().join("test.db"),
            ),
        ),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
    );
    let library = LibraryService::new(store.clone(), store.clone(), Arc::new(NoRecordingSource));
    let intervals_for = |speakers: &[&str]| {
        json!(
            speakers
                .iter()
                .map(|speaker| {
                    json!({"start_ms":3000,"end_ms":10000,"speaker":speaker,"track_id":"track"})
                })
                .collect::<Vec<_>>()
        )
    };
    let diarize = async |id: &str, request: serde_json::Value, intervals: serde_json::Value| {
        let mut run = ProcessingRun {
            id: id.into(),
            recording_id: "r".into(),
            kind: "diarization".into(),
            model: "test".into(),
            model_revision: "1".into(),
            status: "running".into(),
            started_at: "now".into(),
            completed_at: None,
            configuration: json!({"track":{"id":"track"},"request":request}),
            result: json!({}),
            error: None,
        };
        store.start(&run).await.unwrap();
        run.status = "completed".into();
        run.result = json!({"intervals":intervals});
        store.finish(&run, &[]).await.unwrap();
    };
    let person = service.create("Public fixture").await.unwrap();
    service
        .correct(CorrectSegmentInput {
            segment_id: "segment".into(),
            profile_id: Some(person.id.clone()),
            text: None,
            action: "assign".into(),
        })
        .await
        .unwrap();

    // Bounded analysis is shown but offers no candidate to teach from.
    diarize(
        "bounded",
        json!({"start_ms":0,"duration_ms":10000}),
        intervals_for(&["a"]),
    )
    .await;
    assert!(service.candidates("r").await.unwrap().is_empty());
    let shown = library.show("r").await.unwrap();
    assert_eq!(shown.attributions[0].anonymous_speakers, ["a"]);
    let input = TeachSpeakerTurnInput {
        segment_id: "segment".into(),
        profile_id: person.id.clone(),
        clip: shown.reviewed_voice_clip(&shown.segments[0]).unwrap(),
        confirmed: true,
    };

    // Overlap published after the clip was reviewed blocks teaching it.
    diarize("overlap", json!({}), intervals_for(&["a", "b"])).await;
    let shown = library.show("r").await.unwrap();
    assert!(shown.reviewed_voice_clip(&shown.segments[0]).is_err());
    assert!(matches!(
        service.teach_turn(input.clone()).await,
        Err(TeachSpeakerTurnError::Invalid(_))
    ));
    assert!(service.examples(Some(&person.id)).await.unwrap().is_empty());

    // A newer bounded run cannot hide the full-source overlap.
    diarize(
        "narrow",
        json!({"start_ms":0,"duration_ms":10000}),
        intervals_for(&["a"]),
    )
    .await;
    assert!(service.teach_turn(input.clone()).await.is_err());

    diarize("full", json!({}), intervals_for(&["a"])).await;
    assert_eq!(service.candidates("r").await.unwrap()[0].run_id, "full");
    // The evidence changed, so the review made before it is not reusable.
    assert!(matches!(
        service.teach_turn(input).await,
        Err(TeachSpeakerTurnError::Conflict(_))
    ));
    assert!(service.examples(Some(&person.id)).await.unwrap().is_empty());
    let shown = library.show("r").await.unwrap();
    let input = TeachSpeakerTurnInput {
        segment_id: "segment".into(),
        profile_id: person.id.clone(),
        clip: shown.reviewed_voice_clip(&shown.segments[0]).unwrap(),
        confirmed: true,
    };
    for (id, invalid) in [
        ("malformed", json!({"unexpected": true})),
        (
            "invalid-timing",
            json!([{"start_ms":5000,"end_ms":4000,"speaker":"a","track_id":"track"}]),
        ),
        (
            "wrong-track",
            json!([{"start_ms":3000,"end_ms":10000,"speaker":"b","track_id":"other"}]),
        ),
    ] {
        diarize(id, json!({}), invalid).await;
        let shown = library.show("r").await.unwrap();
        assert!(shown.reviewed_voice_clip(&shown.segments[0]).is_err());
        assert!(service.candidates("r").await.unwrap().is_empty());
        assert!(service.teach_turn(input.clone()).await.is_err());
        assert!(service.examples(None).await.unwrap().is_empty());
    }
    diarize("repaired", json!({}), intervals_for(&["a"])).await;
    let shown = library.show("r").await.unwrap();
    let input = TeachSpeakerTurnInput {
        clip: shown.reviewed_voice_clip(&shown.segments[0]).unwrap(),
        ..input
    };
    service.teach_turn(input).await.unwrap();
    assert_eq!(service.examples(Some(&person.id)).await.unwrap().len(), 1);
}

#[async_trait::async_trait]
impl jesinia_application::processing::SpeechProcessing for FixtureEngine {
    async fn process(
        &self,
        _: &jesinia_application::processing::RunProcessingInput,
        _: &AudioTrack,
        _: &ProcessingRun,
    ) -> Result<jesinia_application::processing::EngineOutput, jesinia_application::CapabilityError>
    {
        let mut segment = bundle().segments.remove(0);
        segment.recording_id = "wrong-recording".into();
        Ok(jesinia_application::processing::EngineOutput {
            segments: vec![segment],
            intervals: vec![],
            raw: json!({"mock":true}),
            metrics: json!({}),
        })
    }
}
#[tokio::test]
async fn invalid_model_output_settles_failed_without_publishing_segments() {
    use jesinia_application::processing::*;
    use std::sync::Arc;
    let (_tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let service = ProcessingService::new(
        store.clone(),
        store.clone(),
        Arc::new(FixtureModels),
        Arc::new(FixtureEngine),
        store.clone(),
        std::sync::Arc::new(
            jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
                &_tmp.path().join("test.db"),
            )
            .unwrap(),
        ),
        store.clone(),
    );
    let unsupported = service
        .run(RunProcessingInput {
            recording_id: "r".into(),
            track_id: "track".into(),
            model: "fixture".into(),
            start_ms: 0,
            duration_ms: Some(5000),
            word_timestamps: true,
        })
        .await
        .unwrap_err();
    assert!(unsupported.to_string().contains("does not support"));
    assert!(store.detail("r").await.unwrap().unwrap().runs.is_empty());
    assert!(
        service
            .run(RunProcessingInput {
                recording_id: "r".into(),
                track_id: "track".into(),
                model: "fixture".into(),
                start_ms: 0,
                duration_ms: Some(5000),
                word_timestamps: false,
            })
            .await
            .is_err()
    );
    let d = store.detail("r").await.unwrap().unwrap();
    assert_eq!(d.runs.len(), 1);
    assert_eq!(d.runs[0].status, "failed");
    assert!(d.runs[0].error.as_ref().unwrap().contains("outside"));
    assert_eq!(d.segments[0].id, "segment");
}
#[tokio::test]
async fn suggestion_resolution_is_durable_atomic_and_never_enrolls_predictions() {
    use jesinia_application::speakers::*;
    use jesinia_domain::recognition::MatchPolicy;
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.segments[0].track_id = Some("track".into());
    b.segments[0].start_ms = Some(3000);
    b.segments[0].end_ms = Some(4000);
    store.import(&b).await.unwrap();
    store
        .create_profile(&SpeakerProfile {
            id: "person".into(),
            name: "Synthetic fixture".into(),
            created_at: "now".into(),
        })
        .await
        .unwrap();
    for id in ["e1", "e2"] {
        store
            .enroll(&VoiceExample {
                id: id.into(),
                profile_id: "person".into(),
                recording_id: "r".into(),
                track_id: "track".into(),
                start_ms: if id == "e1" { 0 } else { 5000 },
                end_ms: if id == "e1" { 5000 } else { 10000 },
                model: "test".into(),
                revision: "1".into(),
                capture_domain: "system".into(),
                vector: vec![1., 0.],
                verified_at: "fixture-confirmation".into(),
            })
            .await
            .unwrap();
    }
    let store = Arc::new(store);
    let service = SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        Arc::new(FixtureEngine),
        Arc::new(FixtureModels),
        store.clone(),
        Arc::new(
            jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                &tmp.path().join("test.db"),
            ),
        ),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
    );
    let s = service
        .suggest(SuggestSpeakerInput {
            recording_id: "r".into(),
            track_id: "track".into(),
            start_ms: 0,
            end_ms: 5000,
            policy: MatchPolicy {
                minimum_score: 0.9,
                minimum_margin: 0.1,
                minimum_examples: 2,
            },
        })
        .await
        .unwrap();
    assert_eq!(s.decision.suggested_profile.as_deref(), Some("person"));
    assert_eq!(
        service
            .review_suggestion(&s.id)
            .await
            .unwrap()
            .eligible_segments
            .len(),
        1
    );
    let original_review = service.review_suggestion(&s.id).await.unwrap();
    service
        .correct(CorrectSegmentInput {
            segment_id: "segment".into(),
            profile_id: None,
            text: None,
            action: "unknown".into(),
        })
        .await
        .unwrap();
    let unknown_review = service.review_suggestion(&s.id).await.unwrap();
    assert!(unknown_review.eligible_segments.is_empty());
    let accept = |review_revision| ResolveSuggestionInput {
        id: s.id.clone(),
        review_revision,
        action: "accept".into(),
        segment_id: Some("segment".into()),
        profile_id: None,
    };
    assert!(
        service
            .resolve_suggestion(accept(unknown_review.review_revision))
            .await
            .is_err()
    );
    service.undo("segment").await.unwrap();
    assert!(matches!(
        service
            .resolve_suggestion(accept(original_review.review_revision.clone()))
            .await,
        Err(ResolveSuggestionError::Conflict(_))
    ));
    let mut narrow = s.clone();
    narrow.id = "narrow-comparison".into();
    narrow.start_ms = 300;
    narrow.end_ms = 3500;
    store.save_suggestion(&narrow).await.unwrap();
    // The segment is 200–1200 ms in track time. Partial coverage must not be offered.
    assert!(
        service
            .review_suggestion(&narrow.id)
            .await
            .unwrap()
            .eligible_segments
            .is_empty()
    );
    assert!(
        service
            .resolve_suggestion(ResolveSuggestionInput {
                review_revision: service
                    .review_suggestion(&narrow.id)
                    .await
                    .unwrap()
                    .review_revision,
                id: narrow.id,
                action: "accept".into(),
                segment_id: Some("segment".into()),
                profile_id: None
            })
            .await
            .is_err()
    );
    assert_eq!(service.suggestions(Some("r")).await.unwrap().len(), 2);
    let before_run = service.review_suggestion(&s.id).await.unwrap();
    let mut speaker_run = ProcessingRun {
        id: "suggestion-speaker-run".into(),
        recording_id: "r".into(),
        kind: "diarization".into(),
        model: "fixture".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: "now".into(),
        completed_at: None,
        configuration: json!({"track":{"id":"track"},"request":{}}),
        result: json!({}),
        error: None,
    };
    store.start(&speaker_run).await.unwrap();
    speaker_run.status = "completed".into();
    speaker_run.result = json!({"intervals":[]});
    store.finish(&speaker_run, &[]).await.unwrap();
    assert!(matches!(
        service
            .resolve_suggestion(accept(before_run.review_revision))
            .await,
        Err(ResolveSuggestionError::Conflict(_))
    ));
    assert!(
        store
            .suggestion(&s.id)
            .await
            .unwrap()
            .unwrap()
            .resolutions
            .is_empty()
    );
    let fresh_review = service.review_suggestion(&s.id).await.unwrap();
    service
        .resolve_suggestion(accept(fresh_review.review_revision.clone()))
        .await
        .unwrap();
    assert_eq!(
        store
            .corrections("segment")
            .await
            .unwrap()
            .last()
            .unwrap()
            .profile_id
            .as_deref(),
        Some("person")
    );
    assert_eq!(store.examples(None).await.unwrap().len(), 2);
    service
        .resolve_suggestion(ResolveSuggestionInput {
            id: s.id.clone(),
            review_revision: service
                .review_suggestion(&s.id)
                .await
                .unwrap()
                .review_revision,
            action: "undo".into(),
            segment_id: None,
            profile_id: None,
        })
        .await
        .unwrap();
    assert!(
        store
            .corrections("segment")
            .await
            .unwrap()
            .last()
            .unwrap()
            .profile_id
            .is_none()
    );
    assert_eq!(
        store
            .suggestion(&s.id)
            .await
            .unwrap()
            .unwrap()
            .resolutions
            .len(),
        2
    );
    let stale = SuggestionResolution {
        id: "stale".into(),
        suggestion_id: s.id.clone(),
        action: "reject".into(),
        profile_id: None,
        segment_id: None,
        correction_id: None,
        created_at: "now".into(),
    };
    let mut unit = store.begin_enrollment().await.unwrap();
    assert!(!store.insert_resolution(&mut unit, &stale, 0).await.unwrap());
    drop(unit);
    assert_eq!(
        store
            .suggestion(&s.id)
            .await
            .unwrap()
            .unwrap()
            .resolutions
            .len(),
        2
    );

    // The current outcome of a confirmation is read back with the review.
    let review = service.review_suggestion(&s.id).await.unwrap();
    assert_eq!(review.outcome, SuggestionOutcome::Open);
    service
        .resolve_suggestion(accept(review.review_revision))
        .await
        .unwrap();
    assert_eq!(
        service.review_suggestion(&s.id).await.unwrap().outcome,
        SuggestionOutcome::Applied {
            profile_id: "person".into(),
            replaced: false,
            can_undo: true,
        }
    );
    // Leave it unresolved for what follows.
    service
        .resolve_suggestion(ResolveSuggestionInput {
            id: s.id.clone(),
            review_revision: service
                .review_suggestion(&s.id)
                .await
                .unwrap()
                .review_revision,
            action: "undo".into(),
            segment_id: None,
            profile_id: None,
        })
        .await
        .unwrap();
    assert!(matches!(
        service
            .resolve_suggestion(accept(fresh_review.review_revision))
            .await,
        Err(ResolveSuggestionError::Conflict(_))
    ));
    service
        .resolve_suggestion(ResolveSuggestionInput {
            review_revision: service
                .review_suggestion(&s.id)
                .await
                .unwrap()
                .review_revision,
            id: s.id,
            action: "reject".into(),
            segment_id: None,
            profile_id: None,
        })
        .await
        .unwrap();
    assert_eq!(store.examples(None).await.unwrap().len(), 2);
}

#[tokio::test]
async fn cluster_edits_and_repeated_undo_preserve_original_runs() {
    use jesinia_application::cluster_edits::*;
    use std::sync::Arc;
    let (_tmp, store) = database().await;
    store.import(&bundle()).await.unwrap();
    let intervals = vec![
        SpeakerInterval {
            start_ms: 0,
            end_ms: 1000,
            speaker: "a".into(),
            track_id: Some("track".into()),
        },
        SpeakerInterval {
            start_ms: 200,
            end_ms: 700,
            speaker: "b".into(),
            track_id: Some("track".into()),
        },
    ];
    let mut raw = ProcessingRun {
        id: "raw".into(),
        recording_id: "r".into(),
        kind: "diarization".into(),
        model: "fixture".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: "now".into(),
        completed_at: None,
        configuration: json!({"track":{"id":"track"}}),
        result: json!({}),
        error: None,
    };
    store.start(&raw).await.unwrap();
    raw.status = "completed".into();
    raw.result = json!({"intervals":intervals,"raw":{"untouched":true}});
    store.finish(&raw, &[]).await.unwrap();
    let store = Arc::new(store);
    let service = ClusterEditingService::new(
        store.clone(),
        store.clone(),
        Arc::new(
            jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
                &_tmp.path().join("test.db"),
            )
            .unwrap(),
        ),
    );
    let reviewed = service
        .inspect(InspectClustersInput {
            recording_id: "r".into(),
            track_id: "track".into(),
            run_id: Some(raw.id.clone()),
        })
        .await
        .unwrap();
    assert_eq!(reviewed.clusters.len(), 2);
    assert!(!reviewed.can_undo);
    assert!(
        service
            .inspect(InspectClustersInput {
                recording_id: "r".into(),
                track_id: "other".into(),
                run_id: None
            })
            .await
            .is_err()
    );
    let split = service
        .edit(EditClustersInput {
            recording_id: "r".into(),
            run_id: raw.id.clone(),
            edit: ClusterEdit::Split {
                speaker: "a".into(),
                at_ms: 500,
            },
        })
        .await
        .unwrap();
    assert_eq!(split.result["intervals"].as_array().unwrap().len(), 3);
    let new = split.result["intervals"][2]["speaker"]
        .as_str()
        .unwrap()
        .to_string();
    let merged = service
        .edit(EditClustersInput {
            recording_id: "r".into(),
            run_id: split.id.clone(),
            edit: ClusterEdit::Merge {
                speakers: vec!["a".into(), new],
            },
        })
        .await
        .unwrap();
    assert_eq!(merged.result["intervals"].as_array().unwrap().len(), 2);
    let undo = service
        .edit(EditClustersInput {
            recording_id: "r".into(),
            run_id: merged.id,
            edit: ClusterEdit::Undo,
        })
        .await
        .unwrap();
    assert_eq!(undo.result["intervals"], split.result["intervals"]);
    let undo_again = service
        .edit(EditClustersInput {
            recording_id: "r".into(),
            run_id: undo.id,
            edit: ClusterEdit::Undo,
        })
        .await
        .unwrap();
    assert_eq!(undo_again.result["intervals"], raw.result["intervals"]);
    assert!(
        service
            .edit(EditClustersInput {
                recording_id: "r".into(),
                run_id: undo_again.id,
                edit: ClusterEdit::Undo
            })
            .await
            .is_err()
    );
    let d = store.detail("r").await.unwrap().unwrap();
    assert_eq!(
        d.runs.iter().find(|r| r.id == "raw").unwrap().result,
        raw.result
    );
}

#[derive(Default)]
struct FixtureCapture(Vec<String>, bool);
#[async_trait::async_trait]
impl jesinia_application::capture::AudioCapture for FixtureCapture {
    fn current_status(&self) -> serde_json::Value {
        json!({"mock":true})
    }
    async fn devices(&self) -> Result<serde_json::Value, jesinia_application::CapabilityError> {
        Ok(json!({"mock":true}))
    }
    async fn permissions(&self) -> Result<serde_json::Value, jesinia_application::CapabilityError> {
        Ok(json!({"mock":true}))
    }
    async fn record(
        &self,
        _: &jesinia_application::capture::CaptureRecordingInput,
        _: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<jesinia_application::capture::CapturedAudio, jesinia_application::CapabilityError>
    {
        let mut b = bundle();
        b.tracks[0].available = true;
        if self.1 {
            b.segments.clear();
        }
        b.warnings = self.0.clone();
        Ok(jesinia_application::capture::CapturedAudio {
            bundle: b,
            lease: Box::new(FixtureCaptureLease),
        })
    }
}
#[derive(Default)]
struct InsertionSpy(std::sync::atomic::AtomicUsize);
#[async_trait::async_trait]
impl jesinia_application::dictation::TextInsertion for InsertionSpy {
    async fn insert(
        &self,
        _: &jesinia_domain::gestures::InsertionTarget,
        _: &str,
        _: f64,
    ) -> Result<jesinia_application::dictation::InsertionReport, jesinia_application::CapabilityError>
    {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(jesinia_application::dictation::InsertionReport {
            method: "fixture".into(),
            verification: "value_readback".into(),
            clipboard_status: None,
        })
    }
}
#[async_trait::async_trait]
impl jesinia_application::settings::TextTransformation for InsertionSpy {
    async fn transform(
        &self,
        _: &PromptProfile,
        _: &str,
    ) -> Result<String, jesinia_application::CapabilityError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("should not be reached".into())
    }
}
struct UncertainEngine;
#[async_trait::async_trait]
impl jesinia_application::processing::SpeechProcessing for UncertainEngine {
    async fn process(
        &self,
        _: &jesinia_application::processing::RunProcessingInput,
        _: &AudioTrack,
        _: &ProcessingRun,
    ) -> Result<jesinia_application::processing::EngineOutput, jesinia_application::CapabilityError>
    {
        Ok(jesinia_application::processing::EngineOutput {
            segments: vec![],
            intervals: vec![],
            raw: json!([{"text":"Potentially fabricated speech","evidence":{"uncertain_speech":true}}]),
            metrics: json!({"mock":true}),
        })
    }
}
async fn dictate_fixture(
    cancel: bool,
    warnings: Vec<String>,
    fresh: bool,
    engine: std::sync::Arc<dyn jesinia_application::processing::SpeechProcessing>,
) -> (
    tempfile::TempDir,
    SqliteStore,
    jesinia_application::dictation::DictationReceipt,
    usize,
) {
    use jesinia_application::{capture::CaptureService, dictation::*, settings::*};
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let spy = Arc::new(InsertionSpy::default());
    let settings = Arc::new(SettingsService::new(
        store.clone(),
        store.clone(),
        spy.clone(),
    ));
    settings
        .save_prompt(&PromptProfile {
            id: "fixture".into(),
            bundle_id: "com.example.fixture".into(),
            application_name: "Test only".into(),
            enabled: true,
            prompt: "test".into(),
            executable: "/test/mock-not-executed".into(),
            arguments: vec![],
            route: "local".into(),
            authorized: true,
            timeout_seconds: 5,
            authorized_route: None,
        })
        .await
        .unwrap();
    let capture = Arc::new(CaptureService::new(
        Arc::new(FixtureCapture(warnings, fresh)),
        store.clone(),
    ));
    let processing = controlled_service(&tmp, store.clone(), engine, store.clone(), store.clone());
    let service = DictationService::new(
        capture,
        processing,
        settings,
        spy.clone(),
        store.clone(),
        reservation(&tmp),
    );
    let control = DictationControl::default();
    control.insert_before.set(10.0).unwrap();
    if cancel {
        control.cancel();
    }
    let receipt = service
        .dictate(
            DictateSpeechInput {
                microphone_uid: "fixture-device".into(),
                target: jesinia_domain::gestures::InsertionTarget {
                    bundle_id: "com.example.fixture".into(),
                    process_id: 1,
                    element_token: "fixture".into(),
                },
            },
            control,
        )
        .await
        .unwrap();
    let calls = spy.0.load(std::sync::atomic::Ordering::SeqCst);
    (tmp, (*store).clone(), receipt, calls)
}
#[tokio::test]
async fn cancelled_dictation_never_runs_models_ai_or_insertion() {
    use jesinia_application::dictation::DictationQueries;
    let (_tmp, store, receipt, calls) =
        dictate_fixture(true, vec![], true, std::sync::Arc::new(UncertainEngine)).await;
    assert_eq!(calls, 0);
    assert_eq!(receipt.status, "cancelled");
    assert!(store.detail("r").await.unwrap().unwrap().runs.is_empty());
    assert_eq!(
        store.dictation(&receipt.id).await.unwrap().unwrap().status,
        "cancelled"
    );
}
#[tokio::test]
async fn uncertain_dictation_retains_text_without_ai_or_automatic_insertion() {
    use jesinia_application::dictation::DictationQueries;
    let (_tmp, store, receipt, calls) =
        dictate_fixture(false, vec![], true, std::sync::Arc::new(UncertainEngine)).await;
    assert_eq!(calls, 0);
    assert_eq!(receipt.status, "retained_after_failure");
    assert_eq!(receipt.raw, "Potentially fabricated speech");
    assert!(receipt.failure.unwrap().contains("uncertain"));
    assert_eq!(
        store.dictations().await.unwrap()[0].raw,
        "Potentially fabricated speech"
    );
}

#[tokio::test]
async fn refused_or_unreleased_delivery_retains_text() {
    use jesinia_application::{capture::*, dictation::*, settings::*, *};
    use std::sync::{Arc, Mutex};
    // Stands in for the helper, which makes every refusal and words its own reason.
    #[derive(Default)]
    struct Refusing(Mutex<Vec<f64>>);
    #[async_trait::async_trait]
    impl TextInsertion for Refusing {
        async fn insert(
            &self,
            _: &jesinia_domain::gestures::InsertionTarget,
            _: &str,
            expires_at: f64,
        ) -> Result<InsertionReport, CapabilityError> {
            self.0.lock().unwrap().push(expires_at);
            Err(CapabilityError::message("synthetic: refused"))
        }
    }
    for (expires_at, reason) in [
        (Some(110.0), "synthetic: refused"),
        (None, "key release time could not be verified"),
    ] {
        let (tmp, s) = database().await;
        let s = Arc::new(s);
        let settings = Arc::new(SettingsService::new(
            s.clone(),
            s.clone(),
            Arc::new(InsertionSpy::default()),
        ));
        let helper = Arc::new(Refusing::default());
        let service = DictationService::new(
            Arc::new(CaptureService::new(
                Arc::new(FixtureCapture(vec![], true)),
                s.clone(),
            )),
            controlled_service(
                &tmp,
                s.clone(),
                Arc::new(ReviewGoodEngine),
                s.clone(),
                s.clone(),
            ),
            settings,
            helper.clone(),
            s.clone(),
            reservation(&tmp),
        );
        let control = DictationControl::default();
        if let Some(at) = expires_at {
            control.insert_before.set(at).unwrap();
        }
        let input = DictateSpeechInput {
            microphone_uid: "fixture-device".into(),
            target: jesinia_domain::gestures::InsertionTarget {
                bundle_id: "com.example.fixture".into(),
                process_id: 1,
                element_token: "fixture".into(),
            },
        };
        let receipt = service.dictate(input, control).await.unwrap();
        let saved = s.dictation(&receipt.id).await.unwrap().unwrap();
        assert_eq!(saved.status, "retained_after_failure");
        assert_eq!(saved.raw, "synthetic fixture");
        assert!(saved.failure.unwrap().contains(reason));
        // Without a release time the helper is not asked at all.
        assert_eq!(*helper.0.lock().unwrap(), Vec::from_iter(expires_at));
    }
}

struct FailingEngine;
#[async_trait::async_trait]
impl jesinia_application::processing::SpeechProcessing for FailingEngine {
    async fn process(
        &self,
        _: &jesinia_application::processing::RunProcessingInput,
        _: &AudioTrack,
        _: &ProcessingRun,
    ) -> Result<jesinia_application::processing::EngineOutput, jesinia_application::CapabilityError>
    {
        Err(jesinia_application::CapabilityError::message(
            "synthetic recognition failure",
        ))
    }
}
struct SilentEngine;
#[async_trait::async_trait]
impl jesinia_application::processing::SpeechProcessing for SilentEngine {
    async fn process(
        &self,
        _: &jesinia_application::processing::RunProcessingInput,
        _: &AudioTrack,
        _: &ProcessingRun,
    ) -> Result<jesinia_application::processing::EngineOutput, jesinia_application::CapabilityError>
    {
        Ok(jesinia_application::processing::EngineOutput {
            segments: vec![],
            intervals: vec![],
            raw: json!([]),
            metrics: json!({"mock":true}),
        })
    }
}
#[tokio::test]
async fn incomplete_capture_keeps_text_without_ai_or_insertion() {
    use jesinia_application::{dictation::DictationQueries, processing::SpeechProcessing};
    use std::sync::Arc;
    // The same text reaches AI and insertion when the capture is clean.
    let (_tmp, _, receipt, calls) =
        dictate_fixture(false, vec![], true, Arc::new(ReviewGoodEngine)).await;
    assert_eq!((receipt.status.as_str(), calls), ("inserted", 2));
    let cases: [(Arc<dyn SpeechProcessing>, &str, &str); 3] = [
        (
            Arc::new(ReviewGoodEngine),
            "synthetic fixture",
            "retained for review",
        ),
        (Arc::new(SilentEngine), "", "no text"),
        (Arc::new(FailingEngine), "", "transcription is incomplete"),
    ];
    for (engine, raw, detail) in cases {
        let (_tmp, store, receipt, calls) =
            dictate_fixture(false, vec!["synthetic gap".into()], true, engine).await;
        assert_eq!(calls, 0, "automatic delivery with outcome {detail}");
        let saved = store.dictation(&receipt.id).await.unwrap().unwrap();
        assert_eq!(saved.status, "retained_after_failure");
        assert_eq!(saved.raw, raw);
        assert_eq!(saved.recording_id, "r");
        let failure = saved.failure.unwrap();
        assert!(failure.contains("capture was incomplete"), "{failure}");
        assert!(failure.contains(detail), "{failure}");
        assert!(store.detail("r").await.unwrap().is_some());
    }
}

#[tokio::test]
async fn dictation_forwards_the_configured_backup_and_refreshes_it_for_each_hold() {
    use jesinia_application::{capture::*, dictation::*, settings::*, *};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    #[derive(Default)]
    struct RecordingCapture {
        calls: AtomicUsize,
        backups: Mutex<Vec<Option<String>>>,
        requests: Mutex<Vec<(Option<String>, Option<String>)>>,
    }
    #[async_trait::async_trait]
    impl AudioCapture for RecordingCapture {
        fn current_status(&self) -> serde_json::Value {
            json!({})
        }
        async fn devices(&self) -> Result<serde_json::Value, CapabilityError> {
            Ok(json!({"devices":[]}))
        }
        async fn permissions(&self) -> Result<serde_json::Value, CapabilityError> {
            Ok(json!({}))
        }
        async fn record(
            &self,
            request: &CaptureRecordingInput,
            _: Arc<AtomicBool>,
        ) -> Result<CapturedAudio, CapabilityError> {
            self.backups
                .lock()
                .unwrap()
                .push(request.backup_microphone_uid.clone());
            self.requests.lock().unwrap().push((
                request.microphone_uid.clone(),
                request.backup_microphone_uid.clone(),
            ));
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let mut b = bundle();
            b.tracks[0].available = true;
            b.tracks[0].kind = TrackKind::Microphone;
            b.recording.id = format!("dictation-backup-{call}");
            b.recording.source_key = format!("fixture:dictation-backup-{call}");
            b.tracks[0].id = format!("mic-backup-{call}");
            b.tracks[0].recording_id = b.recording.id.clone();
            b.segments.clear();
            Ok(CapturedAudio {
                bundle: b,
                lease: Box::new(FixtureCaptureLease),
            })
        }
    }
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let prefs = AudioPreferences {
        microphone_uid: Some("desktop-mic".into()),
        meeting_backup_microphone_uid: Some("backup-mic".into()),
        ..Default::default()
    };
    store.save_audio_preferences(&prefs).await.unwrap().unwrap();
    let capture = Arc::new(RecordingCapture::default());
    let service = DictationService::new(
        Arc::new(CaptureService::new(capture.clone(), store.clone())),
        controlled_service(
            &tmp,
            store.clone(),
            Arc::new(ReviewGoodEngine),
            store.clone(),
            store.clone(),
        ),
        Arc::new(SettingsService::new(
            store.clone(),
            store.clone(),
            Arc::new(InsertionSpy::default()),
        )),
        Arc::new(InsertionSpy::default()),
        store.clone(),
        reservation(&tmp),
    );
    for microphone in ["desktop-mic", "other-mic"] {
        let control = DictationControl::default();
        control.stop.store(true, Ordering::SeqCst);
        control.insert_before.set(110.0).unwrap();
        let receipt = service
            .dictate(
                DictateSpeechInput {
                    microphone_uid: microphone.into(),
                    target: jesinia_domain::gestures::InsertionTarget {
                        bundle_id: "com.example.fixture".into(),
                        process_id: 1,
                        element_token: "fixture".into(),
                    },
                },
                control,
            )
            .await
            .unwrap();
        assert_eq!(receipt.status, "inserted", "{:?}", receipt.failure);
    }
    assert_eq!(
        *capture.backups.lock().unwrap(),
        [Some("backup-mic".into()), None]
    );
    let mut cleared = store.audio_preferences().await.unwrap();
    cleared.meeting_backup_microphone_uid = None;
    let saved = store
        .save_audio_preferences(&cleared)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.meeting_backup_microphone_uid, None);
    let control = DictationControl::default();
    control.stop.store(true, Ordering::SeqCst);
    control.insert_before.set(110.0).unwrap();
    service
        .dictate(
            DictateSpeechInput {
                microphone_uid: "desktop-mic".into(),
                target: jesinia_domain::gestures::InsertionTarget {
                    bundle_id: "com.example.fixture".into(),
                    process_id: 1,
                    element_token: "fixture".into(),
                },
            },
            control,
        )
        .await
        .unwrap();
    assert_eq!(
        capture.backups.lock().unwrap().last().cloned().flatten(),
        None
    );
    // A saved hold reads the primary and backup from one preference snapshot.
    let target = || jesinia_domain::gestures::InsertionTarget {
        bundle_id: "com.example.fixture".into(),
        process_id: 1,
        element_token: "fixture".into(),
    };
    let mut missing_primary = store.audio_preferences().await.unwrap();
    missing_primary.microphone_uid = None;
    missing_primary.meeting_backup_microphone_uid = Some("backup-mic".into());
    // Validation and persistence both accept a backup-only preference.
    let saved_backup_only = AudioSettingsService::new(store.clone(), store.clone())
        .save(&missing_primary)
        .await
        .unwrap();
    assert_eq!(saved_backup_only.microphone_uid, None);
    assert_eq!(
        saved_backup_only.meeting_backup_microphone_uid.as_deref(),
        Some("backup-mic")
    );
    let reloaded = store.audio_preferences().await.unwrap();
    assert_eq!(reloaded.microphone_uid, None);
    assert_eq!(
        reloaded.meeting_backup_microphone_uid.as_deref(),
        Some("backup-mic")
    );
    let control = DictationControl::default();
    control.stop.store(true, Ordering::SeqCst);
    control.insert_before.set(110.0).unwrap();
    service.dictate_saved(target(), control).await.unwrap();
    let mut both = store.audio_preferences().await.unwrap();
    both.microphone_uid = Some("primary-mic".into());
    both.meeting_backup_microphone_uid = Some("backup-mic".into());
    store.save_audio_preferences(&both).await.unwrap().unwrap();
    let control = DictationControl::default();
    control.stop.store(true, Ordering::SeqCst);
    control.insert_before.set(110.0).unwrap();
    service.dictate_saved(target(), control).await.unwrap();
    let mut primary_only = store.audio_preferences().await.unwrap();
    primary_only.meeting_backup_microphone_uid = None;
    store
        .save_audio_preferences(&primary_only)
        .await
        .unwrap()
        .unwrap();
    let control = DictationControl::default();
    control.stop.store(true, Ordering::SeqCst);
    control.insert_before.set(110.0).unwrap();
    service.dictate_saved(target(), control).await.unwrap();
    assert_eq!(
        *capture.requests.lock().unwrap(),
        [
            (Some("desktop-mic".into()), Some("backup-mic".into())),
            (Some("other-mic".into()), None),
            (Some("desktop-mic".into()), None),
            (Some("backup-mic".into()), None),
            (Some("primary-mic".into()), Some("backup-mic".into())),
            (Some("primary-mic".into()), None),
        ]
    );
}

#[tokio::test]
async fn cut_capture_settles_and_the_next_hold_inserts_once() {
    use jesinia_application::{capture::*, dictation::*, settings::*, *};
    use jesinia_domain::gestures::{InsertionTarget, Shortcut};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use tokio::sync::{Semaphore, mpsc};
    #[derive(Default)]
    struct Capture {
        calls: AtomicUsize,
        released_at: Mutex<Option<f64>>,
    }
    #[async_trait::async_trait]
    impl AudioCapture for Capture {
        fn current_status(&self) -> serde_json::Value {
            json!({})
        }
        async fn devices(&self) -> Result<serde_json::Value, CapabilityError> {
            Ok(json!([]))
        }
        async fn permissions(&self) -> Result<serde_json::Value, CapabilityError> {
            Ok(json!({}))
        }
        async fn record(
            &self,
            request: &CaptureRecordingInput,
            stop: Arc<AtomicBool>,
        ) -> Result<jesinia_application::capture::CapturedAudio, CapabilityError> {
            let mut b = bundle();
            b.tracks[0].available = true;
            let capture = self.calls.fetch_add(1, Ordering::SeqCst);
            b.recording.id = format!("dictation-{capture}");
            b.recording.source_key = format!("fixture:dictation-{capture}");
            b.tracks[0].id = format!("mic-{capture}");
            b.tracks[0].recording_id.clone_from(&b.recording.id);
            b.segments.clear();
            // The first capture ends on its own while the key is held.
            if capture == 0 {
                b.warnings.push("synthetic cut".into());
            } else {
                while !stop.load(Ordering::SeqCst) {
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                }
                *self.released_at.lock().unwrap() =
                    request.release.as_ref().and_then(|at| at.get().copied());
            }
            Ok(jesinia_application::capture::CapturedAudio {
                bundle: b,
                lease: Box::new(FixtureCaptureLease),
            })
        }
    }
    struct Gated {
        entered: Arc<Semaphore>,
        gate: Arc<Semaphore>,
    }
    #[async_trait::async_trait]
    impl jesinia_application::processing::SpeechProcessing for Gated {
        async fn process(
            &self,
            input: &jesinia_application::processing::RunProcessingInput,
            track: &AudioTrack,
            run: &ProcessingRun,
        ) -> Result<jesinia_application::processing::EngineOutput, CapabilityError> {
            self.entered.add_permits(1);
            self.gate.acquire().await.unwrap().forget();
            ReviewGoodEngine.process(input, track, run).await
        }
    }
    struct Stream(mpsc::Receiver<ShortcutEvent>);
    #[async_trait::async_trait]
    impl ShortcutStream for Stream {
        async fn next_event(&mut self) -> Result<Option<ShortcutEvent>, CapabilityError> {
            Ok(self.0.recv().await)
        }
    }
    struct Keys(Mutex<Option<Stream>>);
    #[async_trait::async_trait]
    impl GlobalShortcuts for Keys {
        async fn listen(&self, _: &[Shortcut]) -> Result<Box<dyn ShortcutStream>, CapabilityError> {
            Ok(Box::new(self.0.lock().unwrap().take().unwrap()))
        }
    }
    struct Terminal(mpsc::UnboundedSender<String>);
    impl DictationObserver for Terminal {
        fn event(&self, event: serde_json::Value) {
            if event.get("receipt").is_some() || event["state"] == "busy" {
                let _ = self.0.send(event["state"].as_str().unwrap().into());
            }
        }
    }
    let down = || ShortcutEvent::Down {
        binding: "f6".into(),
        target: InsertionTarget {
            bundle_id: "com.example.fixture".into(),
            process_id: 1,
            element_token: "fixture".into(),
        },
    };
    let up = |binding: &str| ShortcutEvent::Up {
        binding: binding.into(),
        released_at: Some(42.5),
        released_continuous: Some(1042.5),
    };
    #[derive(Default)]
    struct Expiries(Mutex<Vec<f64>>);
    #[async_trait::async_trait]
    impl TextInsertion for Expiries {
        async fn insert(
            &self,
            _: &InsertionTarget,
            _: &str,
            expires_at: f64,
        ) -> Result<InsertionReport, CapabilityError> {
            self.0.lock().unwrap().push(expires_at);
            Ok(InsertionReport {
                method: "fixture".into(),
                verification: "value_readback".into(),
                clipboard_status: None,
            })
        }
    }
    let (tmp, s) = database().await;
    let s = Arc::new(s);
    let spy = Arc::new(InsertionSpy::default());
    let inserted = Arc::new(Expiries::default());
    let settings = Arc::new(SettingsService::new(s.clone(), s.clone(), spy.clone()));
    settings
        .save_shortcuts(&["f6", "f7"].map(|key| Shortcut {
            id: key.into(),
            key: key.into(),
            modifiers: vec![],
            enabled: true,
        }))
        .await
        .unwrap();
    let capture = Arc::new(Capture::default());
    let entered = Arc::new(Semaphore::new(0));
    let gate = Arc::new(Semaphore::new(0));
    let engine = Arc::new(Gated {
        entered: entered.clone(),
        gate: gate.clone(),
    });
    let dictation = Arc::new(DictationService::new(
        Arc::new(CaptureService::new(capture.clone(), s.clone())),
        controlled_service(&tmp, s.clone(), engine, s.clone(), s.clone()),
        settings.clone(),
        inserted.clone(),
        s,
        reservation(&tmp),
    ));
    let (keys, events) = mpsc::channel(1);
    let (terminal, mut settled) = mpsc::unbounded_channel();
    let listener = DictationListener::new(
        Arc::new(Keys(Mutex::new(Some(Stream(events))))),
        settings,
        dictation,
        Arc::new(Terminal(terminal)),
    );
    let shutdown = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move { listener.run("synthetic-mic".into(), shutdown).await }
    });
    let limit = std::time::Duration::from_secs(10);
    tokio::time::timeout(limit, async {
        keys.send(down()).await.unwrap();
        entered.acquire().await.unwrap().forget();
        let other = || ShortcutEvent::Down {
            binding: "f7".into(),
            target: InsertionTarget {
                bundle_id: "com.example.other".into(),
                process_id: 2,
                element_token: "other".into(),
            },
        };
        // The capture ended by itself and f6 is still held: a press already says so.
        keys.send(other()).await.unwrap();
        assert_eq!(settled.recv().await.unwrap(), "busy");
        // Released and still settling: further presses record nothing and say so.
        let unavailable = ShortcutEvent::Unavailable {
            reason: "synthetic: no focused element".into(),
        };
        for event in [up("f6"), down(), up("f6"), unavailable] {
            keys.send(event).await.unwrap();
        }
        assert_eq!(settled.recv().await.unwrap(), "busy");
        assert_eq!(settled.recv().await.unwrap(), "busy");
        assert_eq!(capture.calls.load(Ordering::SeqCst), 1);
        gate.add_permits(1);
        assert_eq!(settled.recv().await.unwrap(), "retained_after_failure");
        assert!(inserted.0.lock().unwrap().is_empty());
        keys.send(down()).await.unwrap();
        // Still recording: a second press stays ignored, without a notice.
        for event in [other(), up("f7"), up("f6")] {
            keys.send(event).await.unwrap();
        }
        gate.add_permits(1);
        assert_eq!(settled.recv().await.unwrap(), "inserted");
    })
    .await
    .unwrap();
    assert_eq!(capture.calls.load(Ordering::SeqCst), 2);
    // Ten seconds after the release on the sleep-inclusive clock; audio keeps its own.
    assert_eq!(*inserted.0.lock().unwrap(), [1052.5]);
    assert_eq!(*capture.released_at.lock().unwrap(), Some(42.5));
    shutdown.store(true, Ordering::SeqCst);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn job_recovery_preserves_active_legacy_and_prior_evidence() {
    use jesinia_application::jobs::*;
    use std::sync::Arc;
    let (tmp, store) = database().await;
    store.import(&bundle()).await.unwrap();
    let store = Arc::new(store);
    let ownership = Arc::new(
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
            &tmp.path().join("test.db"),
        )
        .unwrap(),
    );
    let run = ProcessingRun {
        id: uuid::Uuid::new_v4().to_string(),
        recording_id: "r".into(),
        kind: "transcription".into(),
        model: "fixture".into(),
        model_revision: "test".into(),
        status: "running".into(),
        started_at: "2026-01-01".into(),
        completed_at: None,
        configuration: json!({"ownership_protocol":OWNERSHIP_PROTOCOL,"request":{"recording_id":"r","track_id":"track","model":"fixture","start_ms":0,"duration_ms":5000}}),
        result: json!({"partial_evidence":"retain"}),
        error: None,
    };
    let lease = ownership.try_acquire(&run.id).await.unwrap().unwrap();
    store.start(&run).await.unwrap();
    let mut legacy = run.clone();
    legacy.id = uuid::Uuid::new_v4().to_string();
    legacy.configuration = json!({});
    store.start(&legacy).await.unwrap();
    let service = ProcessingRecoveryService::new(store.clone(), store.clone(), ownership);
    let report = service.recover().await.unwrap();
    assert_eq!(report.active, vec![run.id.clone()]);
    assert_eq!(report.unmanaged, vec![legacy.id.clone()]);
    assert!(report.interrupted.is_empty());
    drop(lease);
    let report = service.recover().await.unwrap();
    assert_eq!(report.interrupted, vec![run.id.clone()]);
    let recovered = ProcessingQueries::run(&*store, &run.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recovered.status, "interrupted");
    assert_eq!(recovered.result, run.result);
    assert_eq!(
        recovered.configuration["request"],
        run.configuration["request"]
    );
    assert_eq!(
        store.detail("r").await.unwrap().unwrap().segments[0].text,
        "Original evidence"
    );
    assert_eq!(
        ProcessingQueries::run(&*store, &legacy.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        "running"
    );
    assert!(service.recover().await.unwrap().interrupted.is_empty());
    let mut late = run.clone();
    late.status = "completed".into();
    assert!(store.finish(&late, &[]).await.is_err());
}

#[tokio::test]
async fn retry_links_new_run_and_refuses_live_completed_or_changed_model() {
    use jesinia_application::{jobs::*, processing::*};
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let ownership = Arc::new(
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
            &tmp.path().join("test.db"),
        )
        .unwrap(),
    );
    let service = ProcessingService::new(
        store.clone(),
        store.clone(),
        Arc::new(FixtureModels),
        Arc::new(UncertainEngine),
        store.clone(),
        ownership,
        store.clone(),
    );
    let mut prior = ProcessingRun {
        id: uuid::Uuid::new_v4().to_string(),
        recording_id: "r".into(),
        kind: "transcription".into(),
        model: "fixture".into(),
        model_revision: "test".into(),
        status: "running".into(),
        started_at: "now".into(),
        completed_at: None,
        configuration: json!({
            "request":{"recording_id":"r","track_id":"track","model":"selected-asr","start_ms":0,"duration_ms":5000},
            "publication_group": "opaque legacy metadata",
        }),
        result: json!({}),
        error: None,
    };
    store.start(&prior).await.unwrap();
    assert!(matches!(
        service.retry(&prior.id).await,
        Err(RetryProcessingError::Conflict(_))
    ));
    prior.status = "failed".into();
    prior.completed_at = Some("then".into());
    prior.error = Some("fixture failure".into());
    store.finish(&prior, &[]).await.unwrap();
    let retried = service.retry(&prior.id).await.unwrap();
    assert_ne!(retried.id, prior.id);
    assert_eq!(retried.status, "completed");
    assert_eq!(retried.configuration["retry_of_run_id"], prior.id);
    assert_eq!(retried.model, "fixture");
    assert!(retried.configuration["publication_group"].is_null());
    assert_eq!(
        ProcessingQueries::run(&*store, &prior.id)
            .await
            .unwrap()
            .unwrap()
            .configuration["publication_group"],
        prior.configuration["publication_group"]
    );
    assert_eq!(
        ProcessingQueries::run(&*store, &prior.id)
            .await
            .unwrap()
            .unwrap()
            .error,
        prior.error
    );
    assert!(service.retry(&retried.id).await.is_err());
    let mut changed = prior.clone();
    changed.id = uuid::Uuid::new_v4().to_string();
    changed.status = "running".into();
    changed.model_revision = "old-weights".into();
    store.start(&changed).await.unwrap();
    changed.status = "failed".into();
    store.finish(&changed, &[]).await.unwrap();
    assert!(
        service
            .retry(&changed.id)
            .await
            .unwrap_err()
            .to_string()
            .contains("model revision changed")
    );
    assert_eq!(store.detail("r").await.unwrap().unwrap().runs.len(), 3);
}

#[tokio::test]
async fn audio_relink_verifies_content_is_dry_run_safe_and_preserves_evidence() {
    use jesinia_application::audio_locations::*;
    use jesinia_infrastructure::audio::LocalAudioIdentity;
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let original = tmp.path().join("original.wav");
    std::fs::write(&original, b"fixture bytes retained exactly").unwrap();
    let reader = Arc::new(LocalAudioIdentity);
    let identity = reader.identify(&original).await.unwrap();
    let mut b = bundle();
    b.tracks[0].path = identity.path;
    b.tracks[0].size_bytes = Some(identity.size_bytes);
    b.tracks[0].modified_unix_ms = Some(identity.modified_unix_ms);
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    store.rename("r", "User title").await.unwrap();
    let store = Arc::new(store);
    let service = AudioLocationService::new(store.clone(), store.clone(), reader);
    let anchored = service
        .fingerprint(FingerprintAudioInput {
            recording_id: "r".into(),
            track_id: "track".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        anchored.provenance["content_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    let backup = tmp.path().join("moved.wav");
    std::fs::rename(&original, &backup).unwrap();
    let input = RelinkAudioInput {
        recording_id: "r".into(),
        track_id: "track".into(),
        path: backup.clone(),
        dry_run: true,
    };
    let preview = service.relink(input.clone()).await.unwrap();
    assert!(preview.changed);
    assert!(preview.dry_run);
    assert_eq!(
        store.detail("r").await.unwrap().unwrap().tracks[0].path,
        anchored.path
    );
    let mut input = input;
    input.dry_run = false;
    let saved = service.relink(input.clone()).await.unwrap();
    let detail = store.detail("r").await.unwrap().unwrap();
    assert_eq!(detail.recording.title(), "User title");
    assert_eq!(detail.segments[0], b.segments[0]);
    assert_eq!(
        detail.tracks[0].start_offset_ms,
        b.tracks[0].start_offset_ms
    );
    assert_eq!(detail.tracks[0].id, "track");
    assert_eq!(
        saved.track.path,
        backup.canonicalize().unwrap().to_string_lossy()
    );
    assert!(!service.relink(input).await.unwrap().changed);
    assert_eq!(
        saved.track.provenance["locator_history"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(!store.replace_locator(&anchored, &anchored).await.unwrap());
    let wrong = tmp.path().join("wrong.wav");
    std::fs::write(&wrong, b"different file content entirely").unwrap();
    assert!(matches!(
        service
            .relink(RelinkAudioInput {
                recording_id: "r".into(),
                track_id: "track".into(),
                path: wrong,
                dry_run: false
            })
            .await,
        Err(RelinkAudioError::Conflict(_))
    ));
    assert_eq!(
        std::fs::read(backup).unwrap(),
        b"fixture bytes retained exactly"
    );
}

#[tokio::test]
async fn missing_unfingerprinted_audio_cannot_be_replaced_by_a_guess() {
    use jesinia_application::audio_locations::*;
    use std::sync::Arc;
    let (tmp, store) = database().await;
    store.import(&bundle()).await.unwrap();
    let store = Arc::new(store);
    let service = AudioLocationService::new(
        store.clone(),
        store.clone(),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
    );
    let replacement = tmp.path().join("unrelated.wav");
    std::fs::write(&replacement, b"unrelated").unwrap();
    assert!(matches!(
        service
            .relink(RelinkAudioInput {
                recording_id: "r".into(),
                track_id: "track".into(),
                path: replacement,
                dry_run: false
            })
            .await,
        Err(RelinkAudioError::Unverifiable(_))
    ));
    assert_eq!(
        store.detail("r").await.unwrap().unwrap().tracks[0],
        bundle().tracks[0]
    );
}

#[derive(Default)]
struct MeetingEngine {
    calls: std::sync::Mutex<Vec<String>>,
    fail_once: std::sync::Mutex<Option<String>>,
    text: Option<&'static str>,
}
#[async_trait::async_trait]
impl jesinia_application::processing::SpeechProcessing for MeetingEngine {
    async fn process(
        &self,
        _: &jesinia_application::processing::RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
    ) -> Result<jesinia_application::processing::EngineOutput, jesinia_application::CapabilityError>
    {
        self.calls.lock().unwrap().push(track.id.clone());
        let mut failure = self.fail_once.lock().unwrap();
        if failure.as_deref() == Some(track.id.as_str()) {
            *failure = None;
            return Err(jesinia_application::CapabilityError::message(
                "injected source failure",
            ));
        }
        Ok(jesinia_application::processing::EngineOutput {
            segments: self
                .text
                .into_iter()
                .map(|text| TranscriptSegment {
                    id: jesinia_application::new_id(),
                    recording_id: track.recording_id.clone(),
                    run_id: run.id.clone(),
                    track_id: Some(track.id.clone()),
                    ordinal: 0,
                    start_ms: Some(3000),
                    end_ms: Some(3600),
                    text: text.into(),
                    speaker_claim: None,
                    evidence: json!({}),
                })
                .collect(),
            intervals: vec![],
            raw: json!({"simulated":true}),
            metrics: json!({}),
        })
    }
}
fn meeting_service(
    tmp: &tempfile::TempDir,
    store: std::sync::Arc<SqliteStore>,
    engine: std::sync::Arc<MeetingEngine>,
    writes: std::sync::Arc<dyn jesinia_application::meeting::MeetingFinalizationWrites>,
) -> jesinia_application::meeting::MeetingService {
    use std::sync::Arc;
    let ownership = Arc::new(
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
            &tmp.path().join("test.db"),
        )
        .unwrap(),
    );
    let models = Arc::new(FixtureModels);
    let processing = Arc::new(jesinia_application::processing::ProcessingService::new(
        store.clone(),
        store.clone(),
        models.clone(),
        engine,
        store.clone(),
        ownership.clone(),
        store.clone(),
    ));
    jesinia_application::meeting::MeetingService::new(
        Arc::new(jesinia_application::capture::CaptureService::new(
            Arc::new(FixtureCapture::default()),
            store.clone(),
        )),
        store,
        writes,
        models,
        processing,
        ownership,
    )
}
#[tokio::test]
async fn meeting_capture_saves_a_durable_plan_and_finalization_is_idempotent() {
    use std::sync::{Arc, atomic::AtomicBool};
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine::default());
    let service = meeting_service(&tmp, store.clone(), engine.clone(), store.clone());
    let report = service
        .record(
            jesinia_application::meeting::RecordMeetingInput {
                capture: jesinia_application::capture::CaptureRecordingInput {
                    microphone_uid: None,
                    backup_microphone_uid: None,
                    system_audio: true,
                    title: "Fixture capture".into(),
                    duration: jesinia_application::capture::CaptureDuration::Timed {
                        maximum_seconds: 1,
                    },
                    app_fallback_title: false,
                    final_transcription: None,
                    release: None,
                },
                transcribe_after_stop: true,
                analyze_speakers: false,
                recognition: None,
            },
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
    let first = report.finalization.unwrap();
    assert_eq!(first.status, "completed");
    assert_eq!(first.track_ids, vec!["track"]);
    assert!(service.pending().await.unwrap().is_empty());
    assert_eq!(
        service
            .finalize(jesinia_application::meeting::FinalizeMeetingInput {
                id: ("r").to_string(),
                model: None
            })
            .await
            .unwrap(),
        first
    );
    assert_eq!(engine.calls.lock().unwrap().len(), 1);
    let d = store.detail("r").await.unwrap().unwrap();
    assert_eq!(d.recording.metadata["read_only"], true);
    assert_eq!(d.tracks[0].start_offset_ms, Some(2800));
    assert_eq!(d.runs.len(), 1);
    assert_eq!(d.runs[0].configuration["meeting_finalization_id"], first.id);
    assert!(
        service
            .finalize(jesinia_application::meeting::FinalizeMeetingInput {
                id: ("r").to_string(),
                model: Some(str::to_owned("different-model"))
            })
            .await
            .is_err()
    );
    use jesinia_application::settings::{AudioPreferencesQueries, AudioPreferencesWrites};

    let earlier: AudioPreferences = serde_json::from_value(json!({
        "microphone_uid": "selected-input",
        "system_audio": false,
        "transcribe_meetings_after_stop": false,
        "analyze_meetings_after_stop": false
    }))
    .unwrap();
    assert_eq!(
        earlier.meeting_audio_sources,
        MeetingAudioSources::MicrophoneAndSystem
    );
    assert!(
        !store
            .audio_preferences()
            .await
            .unwrap()
            .transcribe_meetings_after_stop
    );
    let preferences = AudioPreferences {
        meeting_audio_sources: MeetingAudioSources::System,
        transcribe_meetings_after_stop: true,
        ..earlier
    };
    store
        .save_audio_preferences(&preferences)
        .await
        .unwrap()
        .expect("preferences were saved");
    let restored = store.audio_preferences().await.unwrap();
    assert_eq!(restored.meeting_audio_sources, MeetingAudioSources::System);
    assert_eq!(restored.microphone_uid.as_deref(), Some("selected-input"));
    assert!(restored.transcribe_meetings_after_stop);
}
#[tokio::test]
async fn meeting_partial_failure_resumes_only_failed_sources_and_keeps_title() {
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    let mut second = b.tracks[0].clone();
    second.id = "second".into();
    second.kind = TrackKind::Microphone;
    b.tracks.push(second);
    let mut playback = b.tracks[0].clone();
    playback.id = "playback".into();
    playback.kind = TrackKind::Playback;
    b.tracks.push(playback);
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine::default());
    *engine.fail_once.lock().unwrap() = Some("second".into());
    let service = meeting_service(&tmp, store.clone(), engine.clone(), store.clone());
    let error = service
        .finalize(jesinia_application::meeting::FinalizeMeetingInput {
            id: ("r").to_string(),
            model: None,
        })
        .await
        .unwrap_err();
    let retained = error.retained().unwrap();
    assert_eq!(retained["recording_id"], "r");
    let pending = service.pending().await.unwrap().remove(0);
    assert_eq!(pending.status, "failed");
    assert_eq!(pending.completed.len(), 1);
    assert_eq!(pending.failures.len(), 1);
    assert_eq!(pending.track_ids.len(), 2);
    let hidden = service.set_dismissed("r", true).await.unwrap();
    assert_eq!(hidden.status, "failed");
    assert_eq!(hidden.failures, pending.failures);
    assert_eq!(hidden.completed, pending.completed);
    assert!(hidden.dismissed_at.is_some());
    assert!(service.pending().await.unwrap().is_empty());
    let reopened = meeting_service(&tmp, store.clone(), engine.clone(), store.clone());
    assert!(reopened.pending().await.unwrap().is_empty());
    reopened.set_dismissed("r", false).await.unwrap();
    assert_eq!(
        service.pending().await.unwrap()[0].completed,
        pending.completed
    );
    service.set_dismissed("r", true).await.unwrap();
    store.rename("r", "User title survives").await.unwrap();
    let done = service
        .finalize(jesinia_application::meeting::FinalizeMeetingInput {
            id: ("r").to_string(),
            model: None,
        })
        .await
        .unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(done.attempts, 2);
    assert!(done.dismissed_at.is_none());
    assert!(service.set_dismissed("r", true).await.is_err());
    let calls = engine.calls.lock().unwrap().clone();
    assert_eq!(calls.iter().filter(|id| id.as_str() == "track").count(), 1);
    assert_eq!(calls.iter().filter(|id| id.as_str() == "second").count(), 2);
    assert!(!calls.contains(&"playback".into()));
    let d = store.detail("r").await.unwrap().unwrap();
    assert_eq!(d.recording.title(), "User title survives");
    assert_eq!(d.runs.len(), 3);
    assert_eq!(d.runs.iter().filter(|r| r.status == "failed").count(), 1);
    let failed = d.runs.iter().find(|r| r.status == "failed").unwrap();
    let retry = d
        .runs
        .iter()
        .find(|r| r.configuration["retry_of_run_id"] == failed.id)
        .unwrap();
    assert_eq!(retry.status, "completed");
    assert_eq!(
        retry.configuration["meeting_finalization_id"],
        failed.configuration["meeting_finalization_id"]
    );
    assert_eq!(d.recording.metadata["read_only"], true);
}
struct LostMeetingCheckpoint {
    store: std::sync::Arc<SqliteStore>,
    writes: std::sync::atomic::AtomicUsize,
}
#[async_trait::async_trait]
impl jesinia_application::meeting::MeetingFinalizationWrites for LostMeetingCheckpoint {
    async fn replace_finalization(
        &self,
        id: &str,
        expected: Option<&jesinia_application::meeting::MeetingFinalization>,
        next: &jesinia_application::meeting::MeetingFinalization,
    ) -> Result<bool, jesinia_application::PersistenceError> {
        if self
            .writes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            == 2
        {
            return Err(jesinia_application::PersistenceError::new(
                std::io::Error::other("injected checkpoint interruption"),
            ));
        }
        self.store.replace_finalization(id, expected, next).await
    }
}
#[tokio::test]
async fn meeting_checkpoint_loss_reuses_durable_run_and_refuses_an_active_owner() {
    use jesinia_application::{jobs::ProcessingOwnership, meeting::MeetingFinalizationWrites};
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine::default());
    let writes = Arc::new(LostMeetingCheckpoint {
        store: store.clone(),
        writes: std::sync::atomic::AtomicUsize::new(0),
    });
    let service = meeting_service(&tmp, store.clone(), engine.clone(), writes);
    assert!(
        service
            .finalize(jesinia_application::meeting::FinalizeMeetingInput {
                id: ("r").to_string(),
                model: None
            })
            .await
            .is_err()
    );
    let plan = service.pending().await.unwrap().remove(0);
    assert_eq!(plan.status, "running");
    assert!(plan.completed.is_empty());
    let ownership = jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
        &tmp.path().join("test.db"),
    )
    .unwrap();
    let lease = ownership.try_acquire(&plan.id).await.unwrap().unwrap();
    assert!(matches!(
        service
            .finalize(jesinia_application::meeting::FinalizeMeetingInput {
                id: ("r").to_string(),
                model: None
            })
            .await,
        Err(jesinia_application::meeting::FinalizeMeetingError::Conflict(_))
    ));
    drop(lease);
    let done = service
        .finalize(jesinia_application::meeting::FinalizeMeetingInput {
            id: ("r").to_string(),
            model: None,
        })
        .await
        .unwrap();
    assert_eq!(done.completed.len(), 1);
    assert_eq!(engine.calls.lock().unwrap().len(), 1);
    let mut forged = done.clone();
    forged.completed[0].run_id = "not-a-real-run".into();
    assert!(
        store
            .replace_finalization("r", Some(&done), &forged)
            .await
            .unwrap()
    );
    assert!(matches!(
        service
            .finalize(jesinia_application::meeting::FinalizeMeetingInput {
                id: ("r").to_string(),
                model: None
            })
            .await,
        Err(jesinia_application::meeting::FinalizeMeetingError::Conflict(_))
    ));
    assert!(
        !store
            .replace_finalization("r", Some(&done), &done)
            .await
            .unwrap()
    );
}
#[tokio::test]
async fn meeting_missing_source_is_failure_even_when_playback_exists() {
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let mut b = bundle();
    let mut playback = b.tracks[0].clone();
    playback.id = "playback".into();
    playback.kind = TrackKind::Playback;
    playback.available = true;
    b.tracks.push(playback);
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine::default());
    let service = meeting_service(&tmp, store.clone(), engine.clone(), store.clone());
    let error = service
        .finalize(jesinia_application::meeting::FinalizeMeetingInput {
            id: ("r").to_string(),
            model: None,
        })
        .await
        .unwrap_err();
    let retained = error.retained().unwrap();
    assert_eq!(retained["finalization"]["status"], "failed");
    assert_eq!(retained["finalization"]["failures"][0]["track_id"], "track");
    assert!(engine.calls.lock().unwrap().is_empty());
}

struct MeetingRevisionRace(std::sync::atomic::AtomicUsize);
#[async_trait::async_trait]
impl jesinia_application::LocalModels for MeetingRevisionRace {
    async fn selection(
        &self,
    ) -> Result<jesinia_application::ModelSelection, jesinia_application::CapabilityError> {
        FixtureModels.selection().await
    }
    async fn list(
        &self,
    ) -> Result<Vec<jesinia_application::ModelInfo>, jesinia_application::CapabilityError> {
        FixtureModels.list().await
    }
    async fn install(
        &self,
        id: &str,
    ) -> Result<jesinia_application::ModelInfo, jesinia_application::CapabilityError> {
        FixtureModels.install(id).await
    }
    async fn verify(
        &self,
        id: &str,
    ) -> Result<jesinia_application::ModelInfo, jesinia_application::CapabilityError> {
        let mut m = FixtureModels.verify(id).await?;
        if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 2 {
            m.revision = "changed-between-preflight-and-start".into();
        }
        Ok(m)
    }
    async fn select(&self, id: &str) -> Result<(), jesinia_application::CapabilityError> {
        FixtureModels.select(id).await
    }
    async fn select_embedding(&self, id: &str) -> Result<(), jesinia_application::CapabilityError> {
        FixtureModels.select_embedding(id).await
    }
    async fn remove(&self, id: &str) -> Result<(), jesinia_application::CapabilityError> {
        FixtureModels.remove(id).await
    }
}
#[tokio::test]
async fn meeting_revision_change_between_preflight_and_run_is_refused() {
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine::default());
    let ownership = Arc::new(
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
            &tmp.path().join("test.db"),
        )
        .unwrap(),
    );
    let models = Arc::new(MeetingRevisionRace(std::sync::atomic::AtomicUsize::new(0)));
    let processing = Arc::new(jesinia_application::processing::ProcessingService::new(
        store.clone(),
        store.clone(),
        models.clone(),
        engine.clone(),
        store.clone(),
        ownership.clone(),
        store.clone(),
    ));
    let service = jesinia_application::meeting::MeetingService::new(
        Arc::new(jesinia_application::capture::CaptureService::new(
            Arc::new(FixtureCapture::default()),
            store.clone(),
        )),
        store.clone(),
        store.clone(),
        models,
        processing,
        ownership,
    );
    let error = service
        .finalize(jesinia_application::meeting::FinalizeMeetingInput {
            id: ("r").to_string(),
            model: None,
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.retained().unwrap()["finalization"]["model_revision"],
        "test"
    );
    assert!(store.detail("r").await.unwrap().unwrap().runs.is_empty());
    assert!(engine.calls.lock().unwrap().is_empty());
}

#[derive(Default)]
struct GatedControlEngine {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
    active: std::sync::atomic::AtomicBool,
}
#[async_trait::async_trait]
impl jesinia_application::processing::SpeechProcessing for GatedControlEngine {
    async fn process(
        &self,
        _: &jesinia_application::processing::RunProcessingInput,
        _: &AudioTrack,
        _: &ProcessingRun,
    ) -> Result<jesinia_application::processing::EngineOutput, jesinia_application::CapabilityError>
    {
        unreachable!("controlled test path")
    }
    async fn process_controlled(
        &self,
        _: &jesinia_application::processing::RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
        control: jesinia_application::processing_control::ProcessingControl,
    ) -> Result<jesinia_application::processing::EngineOutput, jesinia_application::CapabilityError>
    {
        self.active.store(true, std::sync::atomic::Ordering::SeqCst);
        control.publish(
            jesinia_application::processing_control::ProcessingStage::Transcribing,
            5000,
            Some(10000),
            1,
            Some(50),
        );
        self.started.notify_one();
        self.release.notified().await;
        self.active
            .store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(jesinia_application::processing::EngineOutput {
            segments: vec![TranscriptSegment {
                id: format!("{}:new", run.id),
                recording_id: run.recording_id.clone(),
                run_id: run.id.clone(),
                track_id: Some(track.id.clone()),
                ordinal: 0,
                start_ms: Some(2800),
                end_ms: Some(3800),
                text: "Unpublished cancelled output".into(),
                speaker_claim: None,
                evidence: json!({"simulated":true}),
            }],
            intervals: vec![],
            raw: json!({"simulated":true}),
            metrics: json!({}),
        })
    }
}
fn controlled_service(
    tmp: &tempfile::TempDir,
    store: std::sync::Arc<SqliteStore>,
    engine: std::sync::Arc<dyn jesinia_application::processing::SpeechProcessing>,
    candidates: std::sync::Arc<dyn TranscriptCandidateWrites>,
    control: std::sync::Arc<dyn jesinia_application::processing_control::RunControlWrites>,
) -> std::sync::Arc<jesinia_application::processing::ProcessingService> {
    std::sync::Arc::new(jesinia_application::processing::ProcessingService::new(
        store.clone(),
        store.clone(),
        std::sync::Arc::new(FixtureModels),
        engine,
        candidates,
        std::sync::Arc::new(
            jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
                &tmp.path().join("test.db"),
            )
            .unwrap(),
        ),
        control,
    ))
}
fn reservation(
    tmp: &tempfile::TempDir,
) -> std::sync::Arc<dyn jesinia_infrastructure::priority::PriorityReservation> {
    jesinia_infrastructure::priority::select_reservation(None, None, false, tmp.path()).unwrap()
}
fn controlled_request() -> jesinia_application::processing::RunProcessingInput {
    jesinia_application::processing::RunProcessingInput {
        recording_id: "r".into(),
        track_id: "track".into(),
        model: "fixture".into(),
        start_ms: 0,
        duration_ms: None,
        word_timestamps: false,
    }
}
async fn wait_settled(store: &SqliteStore, id: &str) -> ProcessingRun {
    use jesinia_application::jobs::ProcessingQueries;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let r = store.run(id).await.unwrap().unwrap();
            if r.status != "running" {
                break r;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn cancelling_and_dropping_waiter_keeps_worker_owned_until_exit() {
    use jesinia_application::{jobs::*, processing_control::*};
    use std::sync::{Arc, atomic::Ordering};
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let engine = Arc::new(GatedControlEngine::default());
    let service = controlled_service(
        &tmp,
        store.clone(),
        engine.clone(),
        store.clone(),
        store.clone(),
    );
    let work = service.clone();
    let waiter = tokio::spawn(async move { work.run(controlled_request()).await });
    engine.started.notified().await;
    let id = store.pending_runs().await.unwrap()[0].id.clone();
    let control = ProcessingControlService::new(store.clone(), store.clone());
    assert!(control.cancel(&id).await.unwrap().requested);
    assert!(service.retry(&id).await.is_err());
    waiter.abort();
    let _ = waiter.await;
    let ownership = Arc::new(
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
            &tmp.path().join("test.db"),
        )
        .unwrap(),
    );
    assert!(ownership.try_acquire(&id).await.unwrap().is_none());
    let recovery = ProcessingRecoveryService::new(store.clone(), store.clone(), ownership.clone());
    assert_eq!(recovery.recover().await.unwrap().active, vec![id.clone()]);
    assert!(engine.active.load(Ordering::SeqCst));
    engine.release.notify_one();
    let r = wait_settled(&store, &id).await;
    assert_eq!(r.status, "interrupted");
    assert!(!engine.active.load(Ordering::SeqCst));
    assert!(r.configuration["cancellation_requested_at"].is_string());
    assert_eq!(
        r.result["unpublished_segments"].as_array().unwrap().len(),
        1
    );
    let d = store.detail("r").await.unwrap().unwrap();
    assert_eq!(d.segments.len(), 1);
    assert_eq!(d.segments[0].text, "Original evidence");
    assert!(!control.cancel(&id).await.unwrap().requested);
}
struct TerminalCancellationRace(std::sync::Arc<SqliteStore>);
#[async_trait::async_trait]
impl TranscriptCandidateWrites for TerminalCancellationRace {
    async fn create_transcript_candidate(
        &self,
        input: &CreateTranscriptCandidate,
    ) -> Result<TranscriptCandidate, TranscriptCandidateError> {
        self.0.create_transcript_candidate(input).await
    }

    async fn create_and_start_candidate_run(
        &self,
        input: &CreateTranscriptCandidate,
        run: &ProcessingRun,
    ) -> Result<(CandidateRunOwner, ProcessingRun), TranscriptCandidateError> {
        self.0.create_and_start_candidate_run(input, run).await
    }

    async fn start_candidate_run(
        &self,
        owner: &CandidateRunOwner,
        run: &ProcessingRun,
        retry: Option<&str>,
    ) -> Result<ProcessingRun, TranscriptCandidateError> {
        self.0.start_candidate_run(owner, run, retry).await
    }

    async fn finish_candidate_run(
        &self,
        owner: &CandidateRunOwner,
        run: &ProcessingRun,
        segments: &[TranscriptSegment],
    ) -> Result<CandidateSettlement, TranscriptCandidateError> {
        use jesinia_application::processing_control::RunControlWrites;
        if run.status == "completed" {
            assert!(
                self.0
                    .request_cancellation(&run.id, "terminal-race")
                    .await?
            );
        }
        self.0.finish_candidate_run(owner, run, segments).await
    }
}
#[tokio::test]
async fn cancellation_wins_atomic_completion_race_without_publishing_output() {
    use jesinia_application::jobs::ProcessingQueries;
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let service = controlled_service(
        &tmp,
        store.clone(),
        Arc::new(UncertainEngine),
        Arc::new(TerminalCancellationRace(store.clone())),
        store.clone(),
    );
    assert!(matches!(
        service.run(controlled_request()).await,
        Err(jesinia_application::processing::ProcessingError::Cancelled(
            _
        ))
    ));
    let d = store.detail("r").await.unwrap().unwrap();
    assert_eq!(d.runs[0].status, "interrupted");
    assert_eq!(
        d.runs[0].configuration["cancellation_requested_at"],
        "terminal-race"
    );
    assert!(store.pending_runs().await.unwrap().is_empty());
    assert_eq!(d.segments[0].text, "Original evidence");
}
#[tokio::test]
async fn progress_is_monotonic_and_old_runs_refuse_cancellation() {
    use jesinia_application::jobs::ProcessingQueries;
    use jesinia_application::processing_control::*;
    use std::sync::Arc;
    let (_tmp, store) = database().await;
    store.import(&bundle()).await.unwrap();
    let store = Arc::new(store);
    let mut r = ProcessingRun {
        id: uuid::Uuid::new_v4().to_string(),
        recording_id: "r".into(),
        kind: "transcription".into(),
        model: "fixture".into(),
        model_revision: "test".into(),
        status: "running".into(),
        started_at: "fixture".into(),
        completed_at: None,
        configuration: json!({"ownership_protocol":"file-lock-v1"}),
        result: serde_json::Value::Null,
        error: None,
    };
    store.start(&r).await.unwrap();
    let service = ProcessingControlService::new(store.clone(), store.clone());
    assert!(matches!(
        service.cancel(&r.id).await,
        Err(CancelProcessingRunError::Conflict(_))
    ));
    r.id = uuid::Uuid::new_v4().to_string();
    r.configuration["control_protocol"] = json!(CONTROL_PROTOCOL);
    store.start(&r).await.unwrap();
    let c = ProcessingControl::default();
    c.publish(
        ProcessingStage::Transcribing,
        1000,
        Some(10000),
        0,
        Some(10),
    );
    let old = c.snapshot();
    c.publish(ProcessingStage::Transcribing, 5000, Some(10000), 1, None);
    let next = c.snapshot();
    assert!(store.save_progress(&r.id, &next).await.unwrap());
    assert!(!store.save_progress(&r.id, &old).await.unwrap());
    assert_eq!(
        store.run(&r.id).await.unwrap().unwrap().result["progress"]["audio_completed_ms"],
        5000
    );
    assert!(service.cancel(&r.id).await.unwrap().requested);
    assert!(service.cancel(&r.id).await.unwrap().requested);
    assert_eq!(
        store.control_state(&r.id).await.unwrap().unwrap().status,
        "running"
    );
}

struct BrokenProgress {
    store: std::sync::Arc<SqliteStore>,
    failed: tokio::sync::Notify,
}
#[async_trait::async_trait]
impl jesinia_application::processing_control::RunControlWrites for BrokenProgress {
    async fn save_progress(
        &self,
        _: &str,
        _: &jesinia_application::processing_control::RunProgress,
    ) -> Result<bool, jesinia_application::PersistenceError> {
        self.failed.notify_one();
        Err(jesinia_application::PersistenceError::new(
            std::io::Error::other("injected progress storage failure"),
        ))
    }
    async fn request_cancellation(
        &self,
        id: &str,
        at: &str,
    ) -> Result<bool, jesinia_application::PersistenceError> {
        self.store.request_cancellation(id, at).await
    }
}
#[tokio::test]
async fn progress_write_failure_drains_worker_before_releasing_ownership() {
    use jesinia_application::jobs::*;
    use std::sync::{Arc, atomic::Ordering};
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let engine = Arc::new(GatedControlEngine::default());
    let progress = Arc::new(BrokenProgress {
        store: store.clone(),
        failed: tokio::sync::Notify::new(),
    });
    let service = controlled_service(
        &tmp,
        store.clone(),
        engine.clone(),
        store.clone(),
        progress.clone(),
    );
    let work = service.clone();
    let task = tokio::spawn(async move { work.run(controlled_request()).await });
    engine.started.notified().await;
    progress.failed.notified().await;
    let id = store.pending_runs().await.unwrap()[0].id.clone();
    assert!(!task.is_finished());
    assert!(engine.active.load(Ordering::SeqCst));
    let ownership = jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
        &tmp.path().join("test.db"),
    )
    .unwrap();
    assert!(ownership.try_acquire(&id).await.unwrap().is_none());
    engine.release.notify_one();
    assert!(matches!(
        task.await.unwrap(),
        Err(jesinia_application::processing::ProcessingError::Persistence(_))
    ));
    let run = store.run(&id).await.unwrap().unwrap();
    assert_eq!(run.status, "interrupted");
    assert!(run.error.unwrap().contains("persistence failed"));
    assert!(!engine.active.load(Ordering::SeqCst));
}

#[tokio::test]
async fn cancellation_stops_remaining_sources_in_both_recording_workflows() {
    use jesinia_application::{
        capture::CaptureService, jobs::ProcessingQueries, meeting::MeetingService,
        processing::TranscribeRecordingInput, processing_control::ProcessingControlService,
    };
    use std::sync::Arc;
    for meeting in [false, true] {
        let (tmp, store) = database().await;
        let mut b = bundle();
        b.tracks[0].available = true;
        let mut second = b.tracks[0].clone();
        second.id = "second-track".into();
        second.kind = TrackKind::Microphone;
        b.tracks.push(second);
        store.import(&b).await.unwrap();
        let store = Arc::new(store);
        let engine = Arc::new(GatedControlEngine::default());
        let processing = controlled_service(
            &tmp,
            store.clone(),
            engine.clone(),
            store.clone(),
            store.clone(),
        );
        let service = MeetingService::new(
            Arc::new(CaptureService::new(
                Arc::new(FixtureCapture::default()),
                store.clone(),
            )),
            store.clone(),
            store.clone(),
            Arc::new(FixtureModels),
            processing.clone(),
            Arc::new(
                jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
                    &tmp.path().join("test.db"),
                )
                .unwrap(),
            ),
        );
        let waiter = tokio::spawn(async move {
            if meeting {
                assert!(
                    service
                        .finalize(jesinia_application::meeting::FinalizeMeetingInput {
                            id: ("r").to_string(),
                            model: None
                        })
                        .await
                        .is_err()
                );
            } else {
                let error = processing
                    .recording(TranscribeRecordingInput {
                        id: "r".into(),
                        model: "fixture".into(),
                    })
                    .await
                    .unwrap_err();
                assert_eq!(error.kind(), "cancelled");
            }
        });
        engine.started.notified().await;
        let id = store.pending_runs().await.unwrap()[0].id.clone();
        ProcessingControlService::new(store.clone(), store.clone())
            .cancel(&id)
            .await
            .unwrap();
        engine.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .unwrap()
            .unwrap();
        let detail = store.detail("r").await.unwrap().unwrap();
        assert_eq!(
            detail.runs.len(),
            1,
            "cancellation must not start the other source"
        );
        assert_eq!(detail.runs[0].status, "interrupted");
        assert_eq!(detail.segments.len(), 1, "original evidence survives");
        if meeting {
            assert_eq!(
                detail.recording.metadata["meeting_finalization"]["status"],
                "failed"
            );
            assert_eq!(
                detail.recording.metadata["meeting_finalization"]["completed"],
                json!([])
            );
        }
    }
}

#[tokio::test]
async fn storage_policy_defaults_is_versioned_and_read_only_preview_does_not_initialize_models() {
    use jesinia_application::storage::*;
    use jesinia_domain::storage::RetentionPolicy;
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let inspection = Arc::new(jesinia_infrastructure::storage::LocalStorageInspection {
        root: tmp.path().into(),
        database: tmp.path().join("test.db"),
    });
    let service = Arc::new(StorageService::new(
        store.clone(),
        store.clone(),
        inspection,
    ));
    let first = service.policy().await.unwrap();
    assert_eq!(first.revision, 0);
    assert_eq!(first.policy, RetentionPolicy::default());
    let preview = service.preview(None).await.unwrap();
    assert!(preview.candidates.is_empty());
    assert!(!preview.automatic_cleanup);
    assert!(!preview.execution_available);
    assert!(!tmp.path().join("models").exists());
    let p = RetentionPolicy {
        completed_scratch_after_days: Some(30),
    };
    let saved = service
        .save_policy(jesinia_application::storage::SaveRetentionPolicyInput {
            policy: p,
            expected_revision: 0,
        })
        .await
        .unwrap();
    assert_eq!(saved.revision, 1);
    let (a, b) = tokio::join!(
        service.save_policy(jesinia_application::storage::SaveRetentionPolicyInput {
            policy: RetentionPolicy {
                completed_scratch_after_days: Some(7)
            },
            expected_revision: 1
        }),
        service.save_policy(jesinia_application::storage::SaveRetentionPolicyInput {
            policy: RetentionPolicy {
                completed_scratch_after_days: Some(90)
            },
            expected_revision: 1
        })
    );
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(service.policy().await.unwrap().revision, 2);
    assert!(matches!(
        service
            .save_policy(jesinia_application::storage::SaveRetentionPolicyInput {
                policy: RetentionPolicy::default(),
                expected_revision: 1
            })
            .await,
        Err(SaveRetentionPolicyError::Conflict(_))
    ));
    assert!(
        service
            .save_policy(jesinia_application::storage::SaveRetentionPolicyInput {
                policy: RetentionPolicy {
                    completed_scratch_after_days: Some(0)
                },
                expected_revision: 2
            })
            .await
            .is_err()
    );
    assert_eq!(service.policy().await.unwrap().revision, 2);
    let readonly = SqliteStore::new(open_read_only(&tmp.path().join("test.db")).await.unwrap());
    assert_eq!(readonly.retention_policy().await.unwrap().revision, 2);
    assert!(
        readonly
            .save_retention_policy(&RetentionPolicy::default(), 2, "invalid read-only mutation")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn storage_preview_only_admits_old_owned_completed_scratch_without_losing_evidence() {
    use jesinia_application::storage::*;
    use jesinia_domain::storage::{RetentionPolicy, StorageProtection};
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let audio = tmp.path().join("original.wav");
    std::fs::write(&audio, b"read-only source fixture").unwrap();
    let original = std::fs::read(&audio).unwrap();
    let mut eligible = None;
    for name in [
        "eligible",
        "active",
        "failed",
        "interrupted",
        "recent",
        "unresolved",
        "pending",
        "speaker",
        "correction",
        "unmanaged",
    ] {
        let mut b = bundle();
        b.recording.id = name.into();
        b.recording.source_key = format!("fixture:{name}");
        b.recording.title_override = Some(format!("User title {name}"));
        if name == "pending" {
            b.recording.metadata["meeting_finalization"] = json!({"status":"failed"});
        }
        b.tracks[0].id = format!("track-{name}");
        b.tracks[0].recording_id = name.into();
        b.tracks[0].path = audio.to_str().unwrap().into();
        b.tracks[0].available = true;
        b.segments[0].id = format!("segment-{name}");
        b.segments[0].recording_id = name.into();
        b.segments[0].run_id = format!("import-{name}");
        b.segments[0].track_id = Some(b.tracks[0].id.clone());
        store.import(&b).await.unwrap();
        let mut run = ProcessingRun {
            id: uuid::Uuid::new_v4().to_string(),
            recording_id: name.into(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "fixture".into(),
            status: "running".into(),
            started_at: "2020-01-01T00:00:00Z".into(),
            completed_at: None,
            configuration: if name == "unmanaged" {
                json!({})
            } else {
                json!({"ownership_protocol":"file-lock-v1"})
            },
            result: json!({"raw":"original result remains in the database"}),
            error: None,
        };
        store.start(&run).await.unwrap();
        if name != "active" {
            run.status = if ["failed", "interrupted"].contains(&name) {
                name
            } else {
                "completed"
            }
            .into();
            run.completed_at = Some(match name {
                "recent" => jesinia_application::now(),
                "unresolved" => "not a timestamp".into(),
                _ => "2020-01-02T00:00:00Z".into(),
            });
            store.finish(&run, &[]).await.unwrap();
        }
        let work = tmp
            .path()
            .join("models/work")
            .join(&run.id)
            .join("whisper-chunks");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("chunk-0000.json"), b"checkpoint fixture").unwrap();
        if name == "eligible" {
            eligible = Some(run.id.clone());
            std::fs::write(work.join("chunk-0001.json.partial"), b"uncertain").unwrap();
            std::fs::hard_link(&audio, work.parent().unwrap().join("audio.f32")).unwrap();
            let request = work.parent().unwrap().join("request.json");
            std::fs::write(&request, b"linked request fixture").unwrap();
            std::fs::hard_link(&request, tmp.path().join("other-link")).unwrap();
        }
        if name == "speaker" {
            store
                .create_profile(&SpeakerProfile {
                    id: "profile".into(),
                    name: "Fixture person".into(),
                    created_at: "fixture".into(),
                })
                .await
                .unwrap();
            store
                .enroll(&VoiceExample {
                    id: "example".into(),
                    profile_id: "profile".into(),
                    recording_id: name.into(),
                    track_id: format!("track-{name}"),
                    start_ms: 0,
                    end_ms: 1000,
                    model: "fixture".into(),
                    revision: "1".into(),
                    capture_domain: "fixture".into(),
                    vector: vec![1., 0.],
                    verified_at: "human fixture".into(),
                })
                .await
                .unwrap();
        }
        if name == "correction" {
            store
                .correct(
                    &Correction {
                        id: "correction".into(),
                        segment_id: format!("segment-{name}"),
                        profile_id: None,
                        replacement_text: Some("Human correction".into()),
                        action: "text".into(),
                        created_at: "fixture".into(),
                        batch: None,
                    },
                    0,
                    None,
                )
                .await
                .unwrap();
        }
    }
    let unknown = tmp
        .path()
        .join("models/work")
        .join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(&unknown).unwrap();
    std::fs::write(unknown.join("audio.f32"), b"unknown owner").unwrap();
    for path in [
        "models/weights/model.bin",
        "captures/recoverable/source.caf",
        "playback/current.wav",
        "clipboard-recovery/journal.json",
    ] {
        let p = tmp.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"protected fixture").unwrap();
    }
    let store = Arc::new(store);
    let service = StorageService::new(
        store.clone(),
        store.clone(),
        Arc::new(jesinia_infrastructure::storage::LocalStorageInspection {
            root: tmp.path().into(),
            database: tmp.path().join("test.db"),
        }),
    );
    let readonly_default = service.preview(None).await.unwrap();
    assert!(readonly_default.candidates.is_empty());
    let preview = service
        .preview(Some(RetentionPolicy {
            completed_scratch_after_days: Some(1),
        }))
        .await
        .unwrap();
    assert!(preview.hypothetical);
    assert_eq!(preview.saved_policy.revision, 0);
    assert_eq!(preview.candidates.len(), 1);
    assert_eq!(preview.candidates[0].run_id, eligible.unwrap());
    assert_eq!(
        preview.candidate_totals.logical_bytes,
        b"checkpoint fixture".len() as u64
    );
    for reason in [
        StorageProtection::ActiveRun,
        StorageProtection::RecoverableRun,
        StorageProtection::TooRecentOrFuture,
        StorageProtection::CompletionTimeUnknown,
        StorageProtection::PendingMeeting,
        StorageProtection::SpeakerReference,
        StorageProtection::ManualCorrection,
        StorageProtection::UnknownRun,
        StorageProtection::LinkedAudio,
        StorageProtection::MultipleHardLinks,
        StorageProtection::UncertainArtifact,
        StorageProtection::Models,
        StorageProtection::RecordedAudio,
        StorageProtection::Playback,
        StorageProtection::Recovery,
    ] {
        assert!(
            preview.protected.contains_key(&reason),
            "missing {reason:?}"
        );
    }
    let protected = preview
        .protected
        .values()
        .map(|s| s.logical_bytes)
        .sum::<u64>();
    assert_eq!(
        protected + preview.candidate_totals.logical_bytes,
        preview.usage.owned_totals.logical_bytes
    );
    assert_eq!(std::fs::read(&audio).unwrap(), original);
    assert_eq!(store.examples(None).await.unwrap().len(), 1);
    let corrected = store.detail("correction").await.unwrap().unwrap();
    assert_eq!(
        corrected.recording.title_override.as_deref(),
        Some("User title correction")
    );
    assert_eq!(corrected.corrections.len(), 1);
    assert!(!preview.execution_available);
    assert!(!preview.automatic_cleanup);
}

#[tokio::test]
async fn storage_accounting_separates_database_override_and_referenced_external_audio() {
    use jesinia_application::storage::StorageService;
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let root = tmp.path().join("owned");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("owned.bin"), b"owned").unwrap();
    let outside = tmp.path().join("outside.wav");
    std::fs::write(&outside, b"external source bytes").unwrap();
    let mut b = bundle();
    b.tracks[0].path = outside.to_str().unwrap().into();
    b.tracks[0].available = true;
    store.import(&b).await.unwrap();
    let store = Arc::new(store);
    let service = StorageService::new(
        store.clone(),
        store,
        Arc::new(jesinia_infrastructure::storage::LocalStorageInspection {
            root: root.clone(),
            database: tmp.path().join("test.db"),
        }),
    );
    let report = service.usage().await.unwrap();
    assert_eq!(report.owned_totals.logical_bytes, 5);
    assert!(report.database_outside_root_bytes > 0);
    assert_eq!(
        report.referenced_external_file_bytes,
        b"external source bytes".len() as u64
    );
    assert_eq!(report.external_audio.len(), 1);
    assert_eq!(report.unresolved_audio_references, 0);
    assert!(report.complete);
    assert_eq!(std::fs::read(outside).unwrap(), b"external source bytes");
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
}

async fn start_fixture_asr(
    store: &SqliteStore,
    run: &ProcessingRun,
    tracks: &[&str],
    revision: i64,
) -> (CandidateRunOwner, ProcessingRun) {
    store
        .create_and_start_candidate_run(
            &CreateTranscriptCandidate {
                recording_id: run.recording_id.clone(),
                expected_revision: revision,
                track_ids: tracks.iter().map(|track| (*track).into()).collect(),
                model: run.model.clone(),
                model_revision: run.model_revision.clone(),
            },
            run,
        )
        .await
        .unwrap()
}

fn fixture_asr_run(
    id: &str,
    track: &str,
    start_ms: i64,
    duration_ms: Option<i64>,
) -> ProcessingRun {
    ProcessingRun {
        id: id.into(),
        recording_id: "r".into(),
        kind: "transcription".into(),
        model: "fixture".into(),
        model_revision: "v1".into(),
        status: "running".into(),
        started_at: "2020-01-01T00:00:00Z".into(),
        completed_at: None,
        configuration: json!({
            "track": {"id":track},
            "request": {"recording_id":"r","track_id":track,"model":"fixture","start_ms":start_ms,"duration_ms":duration_ms},
            "ownership_protocol": jesinia_application::jobs::OWNERSHIP_PROTOCOL,
            "control_protocol": jesinia_application::processing_control::CONTROL_PROTOCOL,
        }),
        result: json!({}),
        error: None,
    }
}

async fn finish_fixture_asr(
    store: &SqliteStore,
    owner: &CandidateRunOwner,
    mut run: ProcessingRun,
    segments: &[TranscriptSegment],
) -> CandidateSettlement {
    run.status = "completed".into();
    run.completed_at = Some("2020-01-01T00:00:01Z".into());
    store
        .finish_candidate_run(owner, &run, segments)
        .await
        .unwrap()
}

#[tokio::test]
async fn regression_excerpt_must_not_hide_existing_complete_transcript() {
    let (_tmp, s) = database().await;
    let mut b = bundle();
    b.segments.clear();
    b.tracks[0].available = true;
    s.import(&b).await.unwrap();
    let (owner, run) = start_fixture_asr(
        &s,
        &fixture_asr_run("full", "track", 0, None),
        &["track"],
        0,
    )
    .await;
    let mut first = bundle().segments.remove(0);
    first.id = "full-first".into();
    first.run_id = "full".into();
    first.track_id = Some("track".into());
    first.start_ms = Some(0);
    first.end_ms = Some(1000);
    let mut last = first.clone();
    last.id = "full-last".into();
    last.start_ms = Some(9000);
    last.end_ms = Some(10000);
    last.ordinal = 1;
    assert_eq!(
        finish_fixture_asr(&s, &owner, run, &[first.clone(), last]).await,
        CandidateSettlement::Initialized { revision: 1 }
    );
    assert_eq!(s.detail("r").await.unwrap().unwrap().segments.len(), 2);
    let (owner, run) = start_fixture_asr(
        &s,
        &fixture_asr_run("excerpt", "track", 5000, Some(1000)),
        &["track"],
        1,
    )
    .await;
    let mut excerpt = first;
    excerpt.id = "excerpt-only".into();
    excerpt.run_id = "excerpt".into();
    excerpt.start_ms = Some(5000);
    excerpt.end_ms = Some(6000);
    assert_eq!(
        finish_fixture_asr(&s, &owner, run, &[excerpt]).await,
        CandidateSettlement::Staged(CandidateState::Ineligible)
    );
    let visible = s.detail("r").await.unwrap().unwrap().segments;
    assert!(
        s.segment("full-last").await.unwrap().is_some(),
        "original evidence still exists"
    );
    assert!(
        visible.iter().any(|s| s.id == "full-last"),
        "a bounded excerpt replaced the entire current transcript: {:?}",
        visible.iter().map(|s| &s.id).collect::<Vec<_>>()
    );
}

struct NoRecordingSource;
#[async_trait::async_trait]
impl jesinia_application::RecordingSource for NoRecordingSource {
    async fn discover(
        &self,
        _: &std::path::Path,
    ) -> Result<jesinia_application::Discovery, jesinia_application::CapabilityError> {
        Err(jesinia_application::CapabilityError::message("unused"))
    }
    async fn import_file(
        &self,
        _: &std::path::Path,
    ) -> Result<ImportBundle, jesinia_application::CapabilityError> {
        Err(jesinia_application::CapabilityError::message("unused"))
    }
    async fn inspect_tracks(
        &self,
        _: &[AudioTrack],
    ) -> Result<Vec<serde_json::Value>, jesinia_application::CapabilityError> {
        Err(jesinia_application::CapabilityError::message("unused"))
    }
}

#[tokio::test]
async fn regression_bounded_diarization_must_not_replace_full_attribution() {
    use jesinia_application::{LibraryService, cluster_edits::*, speakers::SpeakerService};
    use std::sync::Arc;
    let (tmp, store) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    b.segments.clear();
    store.import(&b).await.unwrap();
    let run = |id: &str, kind: &str, request: serde_json::Value| ProcessingRun {
        id: id.into(),
        recording_id: "r".into(),
        kind: kind.into(),
        model: "fixture".into(),
        model_revision: "v1".into(),
        status: "running".into(),
        started_at: "2020-01-01T00:00:00Z".into(),
        completed_at: None,
        configuration: json!({"track":{"id":"track"},"request":request}),
        result: json!({}),
        error: None,
    };
    let full_request = json!({"start_ms":0,"duration_ms":null});
    let (owner, transcript) = start_fixture_asr(
        &store,
        &fixture_asr_run("transcript", "track", 0, None),
        &["track"],
        0,
    )
    .await;
    let mut early = bundle().segments.remove(0);
    early.id = "early".into();
    early.run_id = "transcript".into();
    early.track_id = Some("track".into());
    early.start_ms = Some(3000);
    early.end_ms = Some(4000);
    let mut late = early.clone();
    late.id = "late".into();
    late.ordinal = 1;
    late.start_ms = Some(11000);
    late.end_ms = Some(12000);
    assert_eq!(
        finish_fixture_asr(&store, &owner, transcript, &[early, late]).await,
        CandidateSettlement::Initialized { revision: 1 }
    );
    let interval = |start_ms, end_ms, speaker: &str| SpeakerInterval {
        start_ms,
        end_ms,
        speaker: speaker.into(),
        track_id: Some("track".into()),
    };
    // The audited trigger: a bounded run started after the full run.
    for (id, request, intervals) in [
        ("full", full_request, vec![interval(2800, 12800, "a")]),
        (
            "bounded-after",
            json!({"start_ms":5000,"duration_ms":5000}),
            vec![interval(7800, 12800, "b")],
        ),
    ] {
        let mut r = run(id, "diarization", request);
        store.start(&r).await.unwrap();
        r.status = "completed".into();
        r.result = json!({"intervals":intervals});
        store.finish(&r, &[]).await.unwrap();
    }
    let store = Arc::new(store);
    let library = LibraryService::new(store.clone(), store.clone(), Arc::new(NoRecordingSource));
    let shown = library.show("r").await.unwrap();
    for id in ["early", "late"] {
        let a = shown
            .attributions
            .iter()
            .find(|a| a.segment_id == id)
            .unwrap();
        assert_eq!(
            a.state, "anonymous_model_attribution",
            "a newer bounded diarization replaced full attribution for {id}"
        );
        assert_eq!(a.anonymous_speakers, ["a"], "speaker for {id}");
    }
    let speakers = SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        Arc::new(FixtureEngine),
        Arc::new(FixtureModels),
        store.clone(),
        Arc::new(
            jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                &tmp.path().join("test.db"),
            ),
        ),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
    );
    let candidates = speakers.candidates("r").await.unwrap();
    assert!(!candidates.is_empty());
    assert!(
        candidates.iter().all(|c| c.run_id == "full"),
        "enrollment candidates came from a bounded run: {:?}",
        candidates.iter().map(|c| &c.run_id).collect::<Vec<_>>()
    );
    let clusters = ClusterEditingService::new(
        store.clone(),
        store.clone(),
        Arc::new(
            jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
                &tmp.path().join("test.db"),
            )
            .unwrap(),
        ),
    );
    async fn inspected_run(clusters: &ClusterEditingService, run_id: Option<&str>) -> String {
        let input = InspectClustersInput {
            recording_id: "r".into(),
            track_id: "track".into(),
            run_id: run_id.map(str::to_owned),
        };
        clusters.inspect(input).await.unwrap().run_id
    }
    assert_eq!(inspected_run(&clusters, None).await, "full");
    assert_eq!(
        inspected_run(&clusters, Some("bounded-after")).await,
        "bounded-after",
        "an explicit run is still inspectable"
    );
    // A cluster edit inherits its source's coverage through the edit chain.
    let bounded_edit = clusters
        .edit(EditClustersInput {
            recording_id: "r".into(),
            run_id: "bounded-after".into(),
            edit: ClusterEdit::Split {
                speaker: "b".into(),
                at_ms: 10000,
            },
        })
        .await
        .unwrap();
    assert_eq!(inspected_run(&clusters, None).await, "full");
    clusters
        .edit(EditClustersInput {
            recording_id: "r".into(),
            run_id: bounded_edit.id,
            edit: ClusterEdit::Undo,
        })
        .await
        .unwrap();
    assert_eq!(inspected_run(&clusters, None).await, "full");
    let full_edit = clusters
        .edit(EditClustersInput {
            recording_id: "r".into(),
            run_id: "full".into(),
            edit: ClusterEdit::Split {
                speaker: "a".into(),
                at_ms: 8000,
            },
        })
        .await
        .unwrap();
    assert_eq!(inspected_run(&clusters, None).await, full_edit.id);
    let shown = library.show("r").await.unwrap();
    assert!(
        shown
            .attributions
            .iter()
            .filter(|a| a.segment_id == "early" || a.segment_id == "late")
            .all(|a| a.state == "anonymous_model_attribution"),
        "an edit of the full run must stay current over bounded history"
    );
}

#[tokio::test]
async fn regression_scoped_transcript_read_matches_view_across_recordings() {
    // Both the scoped reader and the compatibility view must respect the
    // recording boundary used by the legacy publication bridge.
    async fn complete(
        s: &SqliteStore,
        pool: &sqlx::SqlitePool,
        recording: &str,
        configuration: serde_json::Value,
    ) {
        let mut run = ProcessingRun {
            id: format!("{recording}-run"),
            recording_id: recording.into(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "v1".into(),
            status: "running".into(),
            started_at: "now".into(),
            completed_at: None,
            configuration,
            result: json!({}),
            error: None,
        };
        s.start(&run).await.unwrap();
        run.status = "completed".into();
        run.completed_at = Some("now".into());
        let mut segment = bundle().segments.remove(0);
        segment.id = format!("{recording}-new");
        segment.recording_id = recording.into();
        segment.run_id = run.id.clone();
        s.finish(&run, &[segment]).await.unwrap();
        sqlx::query("INSERT INTO sync_legacy_transcript VALUES (?1, 0)")
            .bind(recording)
            .execute(pool)
            .await
            .unwrap();
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("test.db");
    create_empty(&path).await.unwrap();
    let pool = open_existing(&path).await.unwrap();
    sqlx::migrate::Migrator {
        migrations: std::borrow::Cow::Owned(
            sqlx::migrate!("./migrations")
                .iter()
                .filter(|migration| migration.version <= 11)
                .cloned()
                .collect(),
        ),
        ..sqlx::migrate::Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    let s = SqliteStore::new(pool.clone());
    for id in ["a", "b", "c", "d", "e"] {
        let mut b = bundle();
        b.recording.id = id.into();
        b.recording.source_key = format!("original:{id}");
        b.tracks[0].id = format!("{id}-track");
        b.tracks[0].recording_id = id.into();
        b.segments[0].id = format!("{id}-import");
        b.segments[0].recording_id = id.into();
        b.segments[0].run_id = format!("import:{id}");
        if id == "e" {
            b.segments.clear();
        }
        s.import(&b).await.unwrap();
    }
    // a and b: full-source runs with no track id; b's run is newer than a's.
    complete(&s, &pool, "a", json!({})).await;
    complete(&s, &pool, "b", json!({})).await;
    // c: imported evidence only.
    // d: a coordinated batch whose second source completed only under recording e.
    complete(
        &s,
        &pool,
        "d",
        json!({"track":{"id":"d-1"},"publication_group":{"id":"g","track_ids":["d-1","d-2"]}}),
    )
    .await;
    complete(
        &s,
        &pool,
        "e",
        json!({"track":{"id":"d-2"},"publication_group":{"id":"g","track_ids":["d-2"]}}),
    )
    .await;
    migrate(&path).await.unwrap();
    for (id, expected) in [
        ("a", "a-new"),
        ("b", "b-new"),
        ("c", "c-import"),
        ("d", "d-import"),
        ("e", "e-new"),
    ] {
        let read = s
            .detail(id)
            .await
            .unwrap()
            .unwrap()
            .segments
            .into_iter()
            .map(|s| s.id)
            .collect::<Vec<_>>();
        let view = sqlx::query_scalar::<_, String>(
            "SELECT id FROM current_transcript_segments WHERE recording_id=?1 \
             ORDER BY start_ms IS NULL,start_ms,ordinal,id",
        )
        .bind(id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(read, [expected], "recording {id}");
        assert_eq!(read, view, "recording {id} differs from the view");
    }
    pool.close().await;
}

#[tokio::test]
async fn regression_library_search_must_find_corrected_current_text() {
    let (_tmp, s) = database().await;
    s.import(&bundle()).await.unwrap();
    s.correct(
        &Correction {
            id: "corrected".into(),
            segment_id: "segment".into(),
            profile_id: None,
            replacement_text: Some("zebra-corrected-token".into()),
            action: "text".into(),
            created_at: "now".into(),
            batch: None,
        },
        0,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        s.list(Some("zebra-corrected-token")).await.unwrap().len(),
        1,
        "current corrected transcript is invisible to library search"
    );
    for term in [
        "ZEBRA-CORRECTED-TOKEN",
        "ORIGINAL TITLE",
        "Original evidence",
        "absent",
    ] {
        let scoped = s
            .recording_list_entry("r", Some(term))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            scoped.matches_search,
            !s.list(Some(term)).await.unwrap().is_empty(),
            "{term}"
        );
    }
    assert!(
        s.recording_list_entry("missing", None)
            .await
            .unwrap()
            .is_none()
    );
}

struct ReviewGoodEngine;
#[async_trait::async_trait]
impl jesinia_application::processing::SpeechProcessing for ReviewGoodEngine {
    async fn process(
        &self,
        _: &jesinia_application::processing::RunProcessingInput,
        track: &AudioTrack,
        run: &ProcessingRun,
    ) -> Result<jesinia_application::processing::EngineOutput, jesinia_application::CapabilityError>
    {
        let mut segment = bundle().segments.remove(0);
        segment.id = format!("{}-segment", run.id);
        segment.recording_id = run.recording_id.clone();
        segment.run_id = run.id.clone();
        segment.track_id = Some(track.id.clone());
        Ok(jesinia_application::processing::EngineOutput {
            segments: vec![segment],
            intervals: vec![],
            raw: json!([{"text":"synthetic fixture"}]),
            metrics: json!({"review_adapter":true}),
        })
    }
}
#[tokio::test]
async fn regression_full_transcription_must_report_missing_authoritative_source() {
    use std::sync::Arc;
    let (tmp, s) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    let mut missing = b.tracks[0].clone();
    missing.id = "missing-mic".into();
    missing.kind = TrackKind::Microphone;
    missing.available = false;
    b.tracks.push(missing);
    s.import(&b).await.unwrap();
    let s = Arc::new(s);
    let service = controlled_service(
        &tmp,
        s.clone(),
        Arc::new(ReviewGoodEngine),
        s.clone(),
        s.clone(),
    );
    let result = service
        .recording(jesinia_application::processing::TranscribeRecordingInput {
            id: "r".into(),
            model: "fixture".into(),
        })
        .await;
    assert!(
        result.is_err(),
        "full-transcription returned success with one authoritative source silently excluded"
    );
}

#[tokio::test]
async fn regression_shortcut_stream_failure_must_cancel_active_capture() {
    use jesinia_application::{capture::*, dictation::*, settings::*, *};
    use jesinia_domain::gestures::{InsertionTarget, Shortcut};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    struct Capture {
        started: Arc<tokio::sync::Notify>,
        stop: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    }
    #[async_trait::async_trait]
    impl AudioCapture for Capture {
        fn current_status(&self) -> serde_json::Value {
            json!({})
        }
        async fn devices(&self) -> Result<serde_json::Value, CapabilityError> {
            Ok(json!([]))
        }
        async fn permissions(&self) -> Result<serde_json::Value, CapabilityError> {
            Ok(json!({}))
        }
        async fn record(
            &self,
            _: &CaptureRecordingInput,
            stop: Arc<AtomicBool>,
        ) -> Result<jesinia_application::capture::CapturedAudio, CapabilityError> {
            *self.stop.lock().unwrap() = Some(stop.clone());
            self.started.notify_one();
            while !stop.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            Err(CapabilityError::message(
                "review capture stopped without audio or insertion",
            ))
        }
    }
    struct Stream {
        phase: u8,
        mode: &'static str,
        started: Arc<tokio::sync::Notify>,
    }
    #[async_trait::async_trait]
    impl ShortcutStream for Stream {
        async fn next_event(&mut self) -> Result<Option<ShortcutEvent>, CapabilityError> {
            if self.phase == 0 {
                self.phase = 1;
                return Ok(Some(ShortcutEvent::Down {
                    binding: "f6".into(),
                    target: InsertionTarget {
                        bundle_id: "review.synthetic".into(),
                        process_id: 1,
                        element_token: "synthetic".into(),
                    },
                }));
            }
            self.started.notified().await;
            match self.mode {
                "error" => Err(CapabilityError::message(
                    "synthetic native shortcut pipe failure",
                )),
                "eof" => Ok(None),
                _ => std::future::pending().await,
            }
        }
    }
    struct Keys(Arc<tokio::sync::Notify>, &'static str);
    #[async_trait::async_trait]
    impl GlobalShortcuts for Keys {
        async fn listen(&self, _: &[Shortcut]) -> Result<Box<dyn ShortcutStream>, CapabilityError> {
            Ok(Box::new(Stream {
                phase: 0,
                mode: self.1,
                started: self.0.clone(),
            }))
        }
    }
    struct NoExternalActions;
    #[async_trait::async_trait]
    impl TextInsertion for NoExternalActions {
        async fn insert(
            &self,
            _: &InsertionTarget,
            _: &str,
            _: f64,
        ) -> Result<InsertionReport, CapabilityError> {
            panic!("review never inserts into a real application")
        }
    }
    #[async_trait::async_trait]
    impl TextTransformation for NoExternalActions {
        async fn transform(&self, _: &PromptProfile, _: &str) -> Result<String, CapabilityError> {
            panic!("review never invokes AI")
        }
    }
    impl DictationObserver for NoExternalActions {
        fn event(&self, _: serde_json::Value) {}
    }
    for mode in ["error", "eof", "stop", "caller_abort"] {
        let (tmp, s) = database().await;
        let s = Arc::new(s);
        let settings = Arc::new(SettingsService::new(
            s.clone(),
            s.clone(),
            Arc::new(NoExternalActions),
        ));
        settings
            .save_shortcuts(&[Shortcut {
                id: "f6".into(),
                key: "f6".into(),
                modifiers: vec![],
                enabled: true,
            }])
            .await
            .unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let stop = Arc::new(Mutex::new(None));
        let dictation = Arc::new(DictationService::new(
            Arc::new(CaptureService::new(
                Arc::new(Capture {
                    started: started.clone(),
                    stop: stop.clone(),
                }),
                s.clone(),
            )),
            controlled_service(
                &tmp,
                s.clone(),
                Arc::new(ReviewGoodEngine),
                s.clone(),
                s.clone(),
            ),
            settings.clone(),
            Arc::new(NoExternalActions),
            s,
            reservation(&tmp),
        ));
        let listener = DictationListener::new(
            Arc::new(Keys(started, mode)),
            settings,
            dictation,
            Arc::new(NoExternalActions),
        );
        let shutdown = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn({
            let shutdown = shutdown.clone();
            async move { listener.run("synthetic-mic".into(), shutdown).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while stop.lock().unwrap().is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if mode == "stop" {
            shutdown.store(true, Ordering::SeqCst);
        }
        if mode == "caller_abort" {
            task.abort();
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), task)
            .await
            .unwrap();
        match mode {
            "caller_abort" => assert!(result.unwrap_err().is_cancelled()),
            "stop" => assert!(result.unwrap().is_ok()),
            _ => assert!(result.unwrap().is_err()),
        }
        let control = stop.lock().unwrap().clone().unwrap();
        assert!(
            control.load(Ordering::SeqCst),
            "{mode}: active dictation must be cancelled before listener exit"
        );
    }
}

#[tokio::test]
async fn source_catalog_reads_foreign_legacy_and_live_wal_without_changing_source() {
    use jesinia_application::LegacyCatalog;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
    for text_uuid in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("source.db");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal),
            )
            .await
            .unwrap();
        sqlx::query("CREATE TABLE transcriptions(id BLOB PRIMARY KEY,fileName TEXT,createdAt TEXT,titleOverride TEXT)").execute(&pool).await.unwrap();
        let uuid = "11111111-1111-4111-8111-111111111111";
        if text_uuid {
            sqlx::query(
                "INSERT INTO transcriptions VALUES(?1,'original title','2020-01-01','User title')",
            )
            .bind(uuid)
            .execute(&pool)
            .await
            .unwrap();
        } else {
            sqlx::query(
                "INSERT INTO transcriptions VALUES(?1,'original title','2020-01-01','User title')",
            )
            .bind(uuid::Uuid::parse_str(uuid).unwrap().as_bytes().as_slice())
            .execute(&pool)
            .await
            .unwrap();
        }
        // Keep the writer alive and its committed changes in WAL, not a copied main file.
        let before_db = std::fs::read(&path).unwrap();
        let wal = path.with_file_name("source.db-wal");
        let before_wal = std::fs::read(&wal).unwrap();
        let rows = jesinia_database::MacParakeetCatalog
            .read(&path)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].source_id, uuid);
        assert_eq!(rows[0].title, "User title");
        assert_eq!(std::fs::read(&path).unwrap(), before_db);
        assert_eq!(std::fs::read(&wal).unwrap(), before_wal);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("PRAGMA application_id")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert!(
            jesinia_database::open_existing(&path).await.is_err(),
            "destination ownership guard remains strict"
        );
        pool.close().await;
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("unsupported.db");
    let pool = SqlitePoolOptions::new()
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    sqlx::query("CREATE TABLE transcriptions(unrelated TEXT)")
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        jesinia_database::MacParakeetCatalog
            .read(&path)
            .await
            .unwrap_err()
            .to_string()
            .contains("columns missing")
    );
}

#[tokio::test]
async fn coordinated_transcription_publishes_all_sources_together_and_search_ignores_history() {
    let (_tmp, s) = database().await;
    let mut b = bundle();
    b.tracks[0].available = true;
    let mut second = b.tracks[0].clone();
    second.id = "second".into();
    second.kind = TrackKind::Microphone;
    b.tracks.push(second);
    let mut segment = b.segments.remove(0);
    s.import(&b).await.unwrap();
    let (owner, first) = start_fixture_asr(
        &s,
        &fixture_asr_run("batch-a", "track", 0, None),
        &["track", "second"],
        0,
    )
    .await;
    segment.id = "new-a".into();
    segment.run_id = first.id.clone();
    segment.track_id = Some("track".into());
    segment.text = "new batch token".into();
    assert_eq!(
        finish_fixture_asr(&s, &owner, first, &[segment.clone()]).await,
        CandidateSettlement::Staged(CandidateState::Staging)
    );
    assert!(s.detail("r").await.unwrap().unwrap().segments.is_empty());
    assert!(s.list(Some("new batch token")).await.unwrap().is_empty());
    assert!(
        !s.recording_list_entry("r", Some("new batch token"))
            .await
            .unwrap()
            .unwrap()
            .matches_search
    );
    let second_owner = CandidateRunOwner {
        candidate_id: owner.candidate_id,
        track_id: "second".into(),
    };
    let second = s
        .start_candidate_run(
            &second_owner,
            &fixture_asr_run("batch-b", "second", 0, None),
            None,
        )
        .await
        .unwrap();
    segment.id = "new-b".into();
    segment.run_id = second.id.clone();
    segment.track_id = Some("second".into());
    assert_eq!(
        finish_fixture_asr(&s, &second_owner, second, &[segment]).await,
        CandidateSettlement::Initialized { revision: 1 }
    );
    assert_eq!(s.detail("r").await.unwrap().unwrap().segments.len(), 2);
    // Correction snapshots and Undo agree with the Domain resolver's current text.
    s.correct(
        &Correction {
            id: "edit-1".into(),
            segment_id: "new-a".into(),
            profile_id: None,
            replacement_text: Some("changed unique text".into()),
            action: "text".into(),
            created_at: "now".into(),
            batch: None,
        },
        0,
        None,
    )
    .await
    .unwrap();
    assert_eq!(s.list(Some("changed unique text")).await.unwrap().len(), 1);
    s.correct(
        &Correction {
            id: "undo-1".into(),
            segment_id: "new-a".into(),
            profile_id: None,
            replacement_text: None,
            action: "undo".into(),
            created_at: "now".into(),
            batch: None,
        },
        1,
        None,
    )
    .await
    .unwrap();
    assert!(
        s.list(Some("changed unique text"))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(s.list(Some("new batch token")).await.unwrap().len(), 1);
    for term in [
        "Original evidence",
        "changed unique text",
        "new batch token",
    ] {
        let scoped = s
            .recording_list_entry("r", Some(term))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            scoped.matches_search,
            !s.list(Some(term)).await.unwrap().is_empty(),
            "{term}"
        );
    }
}

#[tokio::test]
async fn meeting_assistance_waits_for_local_success_and_does_not_hold_finalize() {
    use jesinia_application::{
        meeting::{AutomaticMeetingEvent, FinalizeMeetingInput},
        meeting_assistance::*,
        *,
    };
    use jesinia_domain::meeting_assistance::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::{Notify, mpsc};

    #[derive(Default)]
    struct Remote {
        entered: Notify,
        finish: Notify,
        calls: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl MeetingTextGeneration for Remote {
        async fn check(&self, _: MeetingProvider) -> Result<Vec<String>, CapabilityError> {
            Ok(vec![])
        }
        async fn generate(
            &self,
            _: &MeetingRoute,
            _: &str,
            data: &serde_json::Value,
            _: &serde_json::Value,
        ) -> Result<serde_json::Value, CapabilityError> {
            let attempt = self.calls.fetch_add(1, Ordering::SeqCst);
            assert!(
                data["transcript"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("release")
            );
            if attempt == 0 {
                self.entered.notify_one();
                self.finish.notified().await;
                return Err(CapabilityError::message(
                    "Simulated sign-in failure. Retry manually.",
                ));
            }
            Ok(
                json!({"summary":"Prepared the release.","decisions":[],"action_items":[],"notes":[]}),
            )
        }
    }

    let (tmp, store) = database().await;
    let store = Arc::new(store);
    let engine = Arc::new(MeetingEngine {
        text: Some("We have a release to prepare for Monday including an agreed rollback test."),
        fail_once: std::sync::Mutex::new(Some("track".into())),
        ..Default::default()
    });
    let mut source = bundle();
    source.tracks[0].available = true;
    source.segments.clear();
    store.import(&source).await.unwrap();
    let provider = Arc::new(Remote::default());
    let library = Arc::new(LibraryService::new(
        store.clone(),
        store.clone(),
        Arc::new(jesinia_infrastructure::artifacts::MacParakeetArtifacts),
    ));
    let service = Arc::new(MeetingAssistanceService::new(
        library,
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
    service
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
    let (tx, mut events) = mpsc::unbounded_channel();
    let meeting = meeting_service(&tmp, store.clone(), engine, store.clone())
        .with_background_assistance(service.clone(), tx);
    let request = FinalizeMeetingInput {
        id: "r".into(),
        model: None,
    };
    assert!(meeting.finalize(request.clone()).await.is_err());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert!(service.history("r").await.unwrap().automatic.is_empty());
    assert!(events.try_recv().is_err());

    let deadline = std::time::Duration::from_secs(3);
    let report = tokio::time::timeout(deadline, meeting.finalize(request.clone()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(report.status, "completed");
    tokio::time::timeout(deadline, provider.entered.notified())
        .await
        .unwrap();
    assert!(matches!(events.recv().await, Some(AutomaticMeetingEvent::Started(id)) if id == "r"));
    let durable = store.detail("r").await.unwrap().unwrap();
    assert_eq!(
        durable.recording.metadata["meeting_finalization"]["status"],
        "completed"
    );
    let automatic = service.history("r").await.unwrap().automatic;
    assert_eq!(automatic.len(), 1);
    assert_eq!(automatic[0].kind, "notes"); // Preserve the imported source title.
    assert!(automatic[0].outcome.is_none());
    assert_eq!(meeting.finalize(request.clone()).await.unwrap(), report);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    provider.finish.notify_one();
    assert!(
        matches!(tokio::time::timeout(deadline, events.recv()).await.unwrap(), Some(AutomaticMeetingEvent::Finished(id)) if id == "r")
    );
    let history = service.history("r").await.unwrap();
    assert!(
        history.automatic[0]
            .outcome
            .as_deref()
            .unwrap()
            .contains("Simulated sign-in failure")
    );
    assert!(history.revisions.is_empty());
    let generated = service
        .generate_notes(GenerateMeetingNotesInput {
            recording_id: "r".into(),
            template_id: None,
        })
        .await
        .unwrap();
    assert_eq!(generated.saved.notes.summary, "Prepared the release.");
    assert_eq!(meeting.finalize(request).await.unwrap(), report);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn detail_orders_tied_and_untimed_segments_after_streaming() {
    let (_tmp, store) = database().await;
    let mut fixture = bundle();
    let template = fixture.segments.pop().unwrap();
    for (id, start_ms, ordinal) in [
        ("untimed", None, 0),
        ("later", Some(200), 0),
        ("b", Some(100), 2),
        ("a", Some(100), 2),
        ("first", Some(100), 1),
    ] {
        fixture.segments.push(TranscriptSegment {
            id: id.into(),
            start_ms,
            end_ms: start_ms.map(|ms| ms + 10),
            ordinal,
            ..template.clone()
        });
    }
    store.import(&fixture).await.unwrap();
    let detail = store.detail("r").await.unwrap().unwrap();
    assert_eq!(
        detail
            .segments
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>(),
        ["first", "a", "b", "later", "untimed"]
    );
}

#[tokio::test]
async fn example_counts_group_by_person_and_distinct_recording() {
    use jesinia_application::speakers::VoiceExampleCount;

    let (_tmp, store) = database().await;
    let example = |id: &str, person: &str, recording: &str| jesinia_domain::VoiceExample {
        id: id.into(),
        profile_id: person.into(),
        recording_id: recording.into(),
        track_id: "track".into(),
        start_ms: 0,
        end_ms: 4000,
        model: "synthetic".into(),
        revision: "1".into(),
        capture_domain: "microphone".into(),
        vector: vec![1.0],
        verified_at: "2026-01-01".into(),
    };
    for person in ["a", "b", "nobody"] {
        store
            .create_profile(&jesinia_domain::SpeakerProfile {
                id: person.into(),
                name: person.into(),
                created_at: "2026-01-01".into(),
            })
            .await
            .unwrap();
    }
    for (id, person, recording) in [
        ("1", "a", "one"),
        ("2", "a", "one"),
        ("3", "a", "two"),
        ("4", "b", "one"),
    ] {
        store.enroll(&example(id, person, recording)).await.unwrap();
    }
    let counted = |person: &str, examples, recordings| VoiceExampleCount {
        profile_id: person.into(),
        examples,
        recordings,
    };
    let mut counts = store.example_counts().await.unwrap();
    counts.sort_by(|a, b| a.profile_id.cmp(&b.profile_id));
    assert_eq!(counts, [counted("a", 3, 2), counted("b", 1, 1)]);

    assert!(store.remove_example("3").await.unwrap());
    assert!(store.remove_example("4").await.unwrap());
    assert_eq!(store.example_counts().await.unwrap(), [counted("a", 2, 1)]);
}

#[path = "fixtures/assign_teach.rs"]
mod assign_teach;
#[path = "fixtures/example_sources.rs"]
mod example_sources;
#[path = "fixtures/speaker_queue.rs"]
mod speaker_queue;
#[path = "fixtures/speaker_queue_execution.rs"]
mod speaker_queue_execution;

#[tokio::test]
async fn configured_dictation_app_persists_bound_route_and_detects_changed_destination() {
    use jesinia_application::{
        CapabilityError,
        meeting_assistance::MeetingAssistanceWrites,
        settings::{DictationAppInput, SettingsService, TextTransformation, TransformTextInput},
    };
    use jesinia_domain::meeting_assistance::{
        MeetingAssistancePreferences, MeetingProvider, MeetingRoute,
    };
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RouteSpy(Mutex<Vec<MeetingRoute>>);
    #[async_trait::async_trait]
    impl TextTransformation for RouteSpy {
        async fn transform(&self, _: &PromptProfile, _: &str) -> Result<String, CapabilityError> {
            Err(CapabilityError::message("legacy transform is not used"))
        }
        async fn transform_configured(
            &self,
            route: &MeetingRoute,
            instructions: &str,
            raw: &str,
        ) -> Result<String, CapabilityError> {
            self.0.lock().unwrap().push(route.clone());
            Ok(format!("{instructions}: {raw}"))
        }
    }

    let (tmp, store) = database().await;
    let path = tmp.path().join("test.db");
    let store = Arc::new(store);
    let route = MeetingRoute {
        provider: MeetingProvider::Claude,
        model: "sonnet".into(),
    };
    let other = MeetingRoute {
        provider: MeetingProvider::Codex,
        model: "gpt-fixture".into(),
    };
    assert!(
        store
            .save_assistance_preferences(&MeetingAssistancePreferences {
                authorized: true,
                route: Some(route.clone()),
                automatic_titles: false,
                automatic_notes: false,
                revision: 0,
            })
            .await
            .unwrap()
    );
    let spy = Arc::new(RouteSpy::default());
    let service = SettingsService::new(store.clone(), store.clone(), spy);
    let profile = service
        .save_dictation_app(DictationAppInput {
            id: None,
            bundle_id: "com.example.mail".into(),
            application_name: "Mail".into(),
            instructions: "Keep it short.".into(),
            authorized: true,
            route: Some(route.clone()),
        })
        .await
        .unwrap();
    drop(service);
    drop(store);

    let reopened = Arc::new(SqliteStore::new(open_existing(&path).await.unwrap()));
    let spy = Arc::new(RouteSpy::default());
    let service = SettingsService::new(reopened.clone(), reopened.clone(), spy.clone());
    let profiles = service.prompts().await.unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].authorized_route.as_ref(), Some(&route));
    assert_eq!(profiles[0].route, PromptProfile::CONFIGURED_PROVIDER_ROUTE);

    assert!(
        reopened
            .save_assistance_preferences(&MeetingAssistancePreferences {
                authorized: true,
                route: Some(other.clone()),
                automatic_titles: false,
                automatic_notes: false,
                revision: 1,
            })
            .await
            .unwrap()
    );
    let unchanged = service
        .transform(TransformTextInput {
            bundle_id: "com.example.mail".into(),
            raw: "hello".into(),
            dry_run: false,
        })
        .await
        .unwrap();
    assert!(unchanged.enhanced.is_none());
    assert!(
        unchanged
            .failure
            .as_deref()
            .unwrap()
            .contains("destination changed")
    );
    assert!(spy.0.lock().unwrap().is_empty());
    let conflict = service
        .save_dictation_app(DictationAppInput {
            id: Some(profile.id.clone()),
            bundle_id: "com.example.mail".into(),
            application_name: "Mail".into(),
            instructions: "Keep it short.".into(),
            authorized: true,
            route: Some(route),
        })
        .await
        .unwrap_err();
    assert_eq!(conflict.kind(), "conflict");

    let rebound = service
        .save_dictation_app(DictationAppInput {
            id: Some(profile.id.clone()),
            bundle_id: "com.example.mail".into(),
            application_name: "Mail".into(),
            instructions: "Keep it short.".into(),
            authorized: true,
            route: Some(other.clone()),
        })
        .await
        .unwrap();
    assert_eq!(rebound.authorized_route.as_ref(), Some(&other));
    let rewritten = service
        .transform(TransformTextInput {
            bundle_id: "com.example.mail".into(),
            raw: "hello".into(),
            dry_run: false,
        })
        .await
        .unwrap();
    assert_eq!(rewritten.enhanced.as_deref(), Some("Keep it short.: hello"));
    assert_eq!(spy.0.lock().unwrap().as_slice(), [other]);
}
