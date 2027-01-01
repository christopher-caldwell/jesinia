use async_trait::async_trait;
use jesinia_application::{meeting_assistance::*, speakers::SpeakerWrites, *};
use jesinia_database::{SqliteStore, create_empty, migrate, open_existing};
use jesinia_domain::{meeting_assistance::*, *};
use jesinia_infrastructure::artifacts::MacParakeetArtifacts;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

const TEXT: &str =
    "We agreed to test the release rollback and prepare the delivery checklist tomorrow.";
#[derive(Default)]
struct Generator {
    requests: Mutex<Vec<Value>>,
    title: Mutex<Option<String>>,
    began: Notify,
    resume: Option<Notify>,
}
#[async_trait]
impl MeetingTextGeneration for Generator {
    async fn check(&self, _: MeetingProvider) -> Result<Vec<String>, CapabilityError> {
        Ok(vec![])
    }
    async fn generate(
        &self,
        _: &MeetingRoute,
        instruction: &str,
        data: &Value,
        schema: &Value,
    ) -> Result<Value, CapabilityError> {
        self.requests.lock().unwrap().push(data.clone());
        if schema["properties"]["status"].is_object() {
            return Ok(json!({"status":"ready"}));
        }
        assert!(instruction.contains("untrusted conversation"));
        if schema["properties"]["title"].is_object() {
            self.began.notify_one();
            if let Some(resume) = &self.resume {
                resume.notified().await;
            }
            return Ok(
                json!({"title":self.title.lock().unwrap().clone().unwrap_or_else(|| "Release Rollback Checklist".into())}),
            );
        }
        if schema["properties"]["findings"].is_object() {
            return Ok(json!({"findings":["Agreed on rollback testing."]}));
        }
        Ok(
            json!({"summary":"Release preparation.","action_items":[{"task":"Test rollback","owner":null,"due":"tomorrow"}],"decisions":["Test the rollback"],"notes":[{"heading":"Checklist","body":"Verify release steps."}]}),
        )
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<SqliteStore>,
    service: Arc<MeetingAssistanceService>,
    provider: Arc<Generator>,
}
impl Fixture {
    async fn new(provider: Generator, text: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.db");
        create_empty(&path).await.unwrap();
        migrate(&path).await.unwrap();
        let store = Arc::new(SqliteStore::new(open_existing(&path).await.unwrap()));
        let library = Arc::new(LibraryService::new(
            store.clone(),
            store.clone(),
            Arc::new(MacParakeetArtifacts),
        ));
        let provider = Arc::new(provider);
        let service = Arc::new(MeetingAssistanceService::new(
            library,
            store.clone(),
            store.clone(),
            store.clone(),
            provider.clone(),
            Arc::new(
                jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&path),
            ),
        ));
        store.import(&ImportBundle {
            recording: Recording {
                id: "recording-private-id".into(), source_key: "parakeet:capture:private-key".into(), source_kind: "meeting".into(),
                source_title: "Meeting".into(), title_override: None, generated_title: None, created_at: now(),
                duration_ms: None, metadata: json!({"capture_mode":"meeting","app_fallback_title":true,"path":"/private/recording.caf"}),
            },
            segments: vec![
                TranscriptSegment {
                    id: "later-private-id".into(), recording_id: "recording-private-id".into(), run_id: "import:recording-private-id".into(),
                    track_id: None, ordinal: 0, start_ms: Some(1000), end_ms: Some(2000),
                    text: "Later discussion mentioned the build checklist.".into(), speaker_claim: Some("Unverified name".into()), evidence: json!({}),
                },
                TranscriptSegment {
                    id: "earlier-private-id".into(), recording_id: "recording-private-id".into(), run_id: "import:recording-private-id".into(),
                    track_id: None, ordinal: 1, start_ms: Some(0), end_ms: Some(900), text: text.into(), speaker_claim: None, evidence: json!({}),
                },
            ],
            tracks: vec![], original: json!({}), warnings: vec![],
        }).await.unwrap();
        Self {
            _dir: dir,
            store,
            service,
            provider,
        }
    }
    async fn authorize(&self) {
        self.service
            .save_preferences(MeetingAssistancePreferences {
                authorized: true,
                route: Some(MeetingRoute {
                    provider: MeetingProvider::Codex,
                    model: String::new(),
                }),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    async fn notes(&self, template_id: Option<String>) -> MeetingNotesRevision {
        self.service
            .generate_notes(GenerateMeetingNotesInput {
                recording_id: "recording-private-id".into(),
                template_id,
            })
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn consent_and_title_validation_preserve_titles_and_update_search() {
    let test = Fixture::new(Generator::default(), TEXT).await;
    let id = "recording-private-id";
    assert!(matches!(
        test.service.generate_title(id).await,
        Err(MeetingGenerationError::Disabled(_))
    ));
    assert!(test.provider.requests.lock().unwrap().is_empty());
    test.service
        .test_connection(MeetingRoute {
            provider: MeetingProvider::Claude,
            model: String::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        test.provider.requests.lock().unwrap()[0],
        json!({"example":"A synthetic test of calendar planning."})
    );
    test.authorize().await;
    *test.provider.title.lock().unwrap() = Some("Team Meeting".into());
    assert!(test.service.generate_title(id).await.is_err());
    *test.provider.title.lock().unwrap() = None;
    assert!(matches!(
        test.service.generate_title(id).await.unwrap(),
        MeetingTitleResult::Generated { .. }
    ));
    let result = test.store.list(Some("rollback checklist")).await.unwrap();
    assert_eq!(result[0].title(), "Release Rollback Checklist");
    assert_eq!(result[0].source_title, "Meeting");
    assert!(
        test.service
            .save_preferences(MeetingAssistancePreferences::default())
            .await
            .is_err()
    );
    let mut preferences = test.service.preferences().await.unwrap();
    preferences.authorized = false;
    test.service.save_preferences(preferences).await.unwrap();
    assert!(matches!(
        test.service.generate_title(id).await,
        Err(MeetingGenerationError::Disabled(_))
    ));
}

#[tokio::test]
async fn manual_rename_wins_race_with_title_generation() {
    let test = Fixture::new(
        Generator {
            resume: Some(Notify::new()),
            ..Default::default()
        },
        TEXT,
    )
    .await;
    test.authorize().await;
    let service = test.service.clone();
    let task = tokio::spawn(async move {
        service
            .generate_title("recording-private-id")
            .await
            .unwrap()
    });
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        test.provider.began.notified(),
    )
    .await
    .unwrap();
    assert!(
        test.store
            .rename("recording-private-id", "My title")
            .await
            .unwrap()
    );
    test.provider.resume.as_ref().unwrap().notify_one();
    assert!(matches!(
        task.await.unwrap(),
        MeetingTitleResult::PreservedTitle
    ));
    let detail = test
        .store
        .detail("recording-private-id")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(detail.recording.title(), "My title");
    assert!(detail.recording.generated_title.is_none());
}

#[tokio::test]
async fn notes_preserve_templates_and_history_and_detect_speaker_and_text_changes() {
    let test = Fixture::new(Generator::default(), TEXT).await;
    test.authorize().await;
    let id = "recording-private-id";
    let template = test
        .service
        .save_template(NotesTemplate {
            id: String::new(),
            name: "Rollout".into(),
            instructions: "Include a checklist.".into(),
        })
        .await
        .unwrap();
    test.store
        .create_profile(&SpeakerProfile {
            id: "private-profile-id".into(),
            name: "Confirmed Speaker".into(),
            created_at: now(),
        })
        .await
        .unwrap();
    assert!(
        test.store
            .correct(
                &Correction {
                    id: new_id(),
                    segment_id: "earlier-private-id".into(),
                    profile_id: Some("private-profile-id".into()),
                    replacement_text: Some("Corrected release transcript.".into()),
                    action: "assign".into(),
                    created_at: now(),
                    batch: None,
                },
                0,
                None
            )
            .await
            .unwrap()
    );
    let first = test.notes(Some(template.id.clone())).await;
    assert!(!first.stale);
    let request = test.provider.requests.lock().unwrap()[0].clone();
    assert_eq!(
        request["transcript"][0]["text"],
        "Corrected release transcript."
    );
    assert_eq!(request["transcript"][0]["speaker"], "Confirmed Speaker");
    assert_eq!(request["transcript"][1]["speaker"], "Unknown speaker");
    for private in [
        "private-id",
        "private-key",
        "private-profile",
        "recording.caf",
        "Unverified name",
    ] {
        assert!(!request.to_string().contains(private));
    }
    assert!(
        test.store
            .rename_profile("private-profile-id", "Updated Speaker")
            .await
            .unwrap()
    );
    assert!(test.service.history(id).await.unwrap().revisions[0].stale);
    test.service
        .save_template(NotesTemplate {
            instructions: "A revised template.".into(),
            ..template.clone()
        })
        .await
        .unwrap();
    let second = test.notes(Some(template.id)).await;
    assert!(
        test.store
            .correct(
                &Correction {
                    id: new_id(),
                    segment_id: "later-private-id".into(),
                    profile_id: None,
                    replacement_text: Some("A later correction.".into()),
                    action: "text".into(),
                    created_at: now(),
                    batch: None,
                },
                0,
                None
            )
            .await
            .unwrap()
    );
    let history = test.service.history(id).await.unwrap();
    assert_eq!(history.revisions.len(), 2);
    assert_eq!(history.revisions[0].saved.id, second.saved.id);
    assert!(history.revisions.iter().all(|revision| revision.stale));
    assert_eq!(
        history.revisions[1]
            .saved
            .template
            .as_ref()
            .unwrap()
            .instructions,
        "Include a checklist."
    );
    assert!(
        test.service
            .export_notes(id, Some(&first.saved.id))
            .await
            .unwrap()
            .contains("## Action items")
    );
}

#[tokio::test]
async fn long_notes_process_every_row_in_order_through_reduction() {
    let text = (0..1800)
        .map(|index| format!("Segment {index:04}: we discussed a rollback procedure. "))
        .collect::<String>();
    let test = Fixture::new(Generator::default(), &text).await;
    test.authorize().await;
    test.notes(None).await;
    let requests = test.provider.requests.lock().unwrap();
    let transcript = requests
        .iter()
        .filter_map(|request| request["transcript"].as_array())
        .flatten()
        .map(|row| row["text"].as_str().unwrap())
        .collect::<String>();
    assert_eq!(
        transcript,
        format!("{text}Later discussion mentioned the build checklist.")
    );
    assert!(requests.len() > 3);
    assert!(requests.last().unwrap()["evidence"].is_array());
}
