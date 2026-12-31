use super::*;
use jesinia_domain::recognition::{IdentityDecision, MatchPolicy};

const SUGGESTION: &str = "synthetic-comparison";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Accept,
    Replace,
    Reject,
    Undo,
}

#[derive(Clone, Copy, Debug)]
enum Change {
    Unknown,
    Assigned,
    UnknownRestored,
    DecisionRestored,
    TranscriptRestored,
    NewSpeakerRun,
    Overlap,
    Timing,
    SourceUnavailable,
}

struct Scene {
    library: Library,
    seed: Seed,
    voice: SpeakerProfile,
    other: SpeakerProfile,
}

impl Scene {
    /// The second recording's turn has no human speaker decision.
    async fn new() -> Self {
        let library = Library::new().await;
        let (_, seed, voice) = setup(&library).await;
        let service = plain(&library);
        let other = service.create("Other synthetic voice").await.unwrap();
        library
            .store
            .save_suggestion(&SpeakerSuggestion {
                source_model: None,
                id: SUGGESTION.into(),
                recording_id: seed.id.clone(),
                track_id: seed.track.clone(),
                start_ms: 0,
                end_ms: 4000,
                model: "fixture".into(),
                revision: "1".into(),
                policy: MatchPolicy {
                    minimum_score: 0.9,
                    minimum_margin: 0.1,
                    minimum_examples: 2,
                },
                decision: IdentityDecision {
                    suggested_profile: Some(voice.id.clone()),
                    candidates: vec![],
                    reason: "synthetic".into(),
                    reference_scoring: Default::default(),
                },
                created_at: THEN.into(),
                resolutions: vec![],
            })
            .await
            .unwrap();
        Self {
            library,
            seed,
            voice,
            other,
        }
    }

    fn segment(&self) -> String {
        format!("{}-0", self.seed.run)
    }

    /// The decision a reviewer would submit from what is shown now.
    async fn reviewed(&self, action: Action) -> ResolveSuggestionInput {
        let review = plain(&self.library)
            .review_suggestion(SUGGESTION)
            .await
            .unwrap();
        let assigns = matches!(action, Action::Accept | Action::Replace);
        ResolveSuggestionInput {
            id: SUGGESTION.into(),
            review_revision: review.review_revision,
            action: format!("{action:?}").to_lowercase(),
            segment_id: assigns.then(|| self.segment()),
            profile_id: (action == Action::Replace).then(|| self.other.id.clone()),
        }
    }

    async fn correct(&self, action: &str, profile_id: Option<String>) {
        plain(&self.library)
            .correct(CorrectSegmentInput {
                segment_id: self.segment(),
                profile_id,
                text: None,
                action: action.into(),
            })
            .await
            .unwrap();
    }

    async fn change(&self, change: Change) {
        let teaching = match change {
            Change::Unknown => return self.correct("unknown", None).await,
            Change::Assigned => {
                return self.correct("assign", Some(self.other.id.clone())).await;
            }
            Change::UnknownRestored => {
                self.correct("unknown", None).await;
                plain(&self.library).undo(&self.segment()).await.unwrap();
                return;
            }
            // Another reviewer decides and takes it back.
            Change::DecisionRestored => {
                let service = plain(&self.library);
                let latest = service.suggestions(None).await.unwrap()[0]
                    .resolutions
                    .last()
                    .map(|resolution| resolution.action.clone());
                let order = if latest.is_some_and(|action| action != "undo") {
                    [Action::Undo, Action::Accept]
                } else {
                    [Action::Reject, Action::Undo]
                };
                for action in order {
                    service
                        .resolve_suggestion(self.reviewed(action).await)
                        .await
                        .unwrap();
                }
                return;
            }
            Change::SourceUnavailable => {
                sqlx::query(
                    "UPDATE tracks SET data=json_set(data,'$.available',json('false')) WHERE id=?1",
                )
                .bind(&self.seed.track)
                .execute(&self.library.pool)
                .await
                .unwrap();
                return;
            }
            Change::TranscriptRestored => TeachingChange::TranscriptRestored,
            Change::NewSpeakerRun => TeachingChange::NewSpeakerRun,
            Change::Overlap => TeachingChange::Overlap,
            Change::Timing => TeachingChange::Timing,
        };
        change_teaching_evidence(
            &self.library,
            &self.seed,
            &self.voice,
            &plain(&self.library),
            teaching,
        )
        .await;
    }

    /// Everything a decision could write, including training examples.
    async fn saved(&self) -> (Vec<String>, Vec<String>, usize) {
        let resolutions = self
            .library
            .store
            .suggestion(SUGGESTION)
            .await
            .unwrap()
            .unwrap()
            .resolutions
            .into_iter()
            .map(|resolution| resolution.id)
            .collect();
        let corrections = self
            .library
            .store
            .corrections(&self.segment())
            .await
            .unwrap()
            .into_iter()
            .map(|correction| correction.id)
            .collect();
        let examples = self.library.store.examples(None).await.unwrap().len();
        (resolutions, corrections, examples)
    }
}

fn plain(library: &Library) -> SpeakerService {
    speakers(
        library,
        library.store.clone(),
        Arc::new(Probe::default()),
        None,
    )
}

fn paused(
    library: &Library,
    before: Option<Arc<Probe>>,
    checked: Option<Arc<Probe>>,
) -> SpeakerService {
    SpeakerService::new(
        library.store.clone(),
        library.store.clone(),
        library.store.clone(),
        Arc::new(Probe::default()),
        Arc::new(Probe::default()),
        Arc::new(EnrollmentWrites {
            store: library.store.clone(),
            hold: before,
            hold_checked: checked,
        }),
        Arc::new(LocalRecordingWorkOwnership::new(&library.database)),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
    )
}

#[tokio::test]
async fn suggestion_decisions_refuse_evidence_changed_before_the_writer() {
    use Change::*;

    for action in [
        Action::Accept,
        Action::Replace,
        Action::Reject,
        Action::Undo,
    ] {
        for change in [
            Unknown,
            Assigned,
            UnknownRestored,
            DecisionRestored,
            TranscriptRestored,
            NewSpeakerRun,
            Overlap,
            Timing,
            SourceUnavailable,
        ] {
            let scene = Scene::new().await;
            if action == Action::Undo {
                plain(&scene.library)
                    .resolve_suggestion(scene.reviewed(Action::Accept).await)
                    .await
                    .unwrap();
            }
            let input = scene.reviewed(action).await;
            let gate = Arc::new(Probe::default());
            let speaker = paused(&scene.library, Some(gate.clone()), None);
            let writer = tokio::spawn(async move { speaker.resolve_suggestion(input).await });
            tokio::time::timeout(WAIT, gate.entered.notified())
                .await
                .unwrap();
            scene.change(change).await;
            let changed = scene.saved().await;
            gate.resume.notify_one();
            let result = tokio::time::timeout(WAIT, writer).await.unwrap().unwrap();
            assert!(
                matches!(result, Err(ResolveSuggestionError::Conflict(_))),
                "{action:?} after {change:?}: {result:?}"
            );
            assert_eq!(scene.saved().await, changed, "{action:?} after {change:?}");
        }
    }
}

#[tokio::test]
async fn unchanged_suggestion_reviews_save_once_without_training() {
    for action in [Action::Accept, Action::Replace, Action::Reject] {
        let scene = Scene::new().await;
        let service = plain(&scene.library);
        let resolution = service
            .resolve_suggestion(scene.reviewed(action).await)
            .await
            .unwrap();
        let (resolutions, corrections, examples) = scene.saved().await;
        assert_eq!(resolutions, [resolution.id]);
        assert_eq!(corrections.len(), usize::from(action != Action::Reject));
        assert_eq!(examples, 0);
        service
            .resolve_suggestion(scene.reviewed(Action::Undo).await)
            .await
            .unwrap();
        let (resolutions, corrections, examples) = scene.saved().await;
        assert_eq!(resolutions.len(), 2);
        assert_eq!(corrections.len(), 2 * usize::from(action != Action::Reject));
        assert_eq!(examples, 0);
    }
}

#[tokio::test]
async fn suggestion_replacement_refuses_a_profile_removed_before_the_writer() {
    let scene = Scene::new().await;
    let input = scene.reviewed(Action::Replace).await;
    let gate = Arc::new(Probe::default());
    let speaker = paused(&scene.library, Some(gate.clone()), None);
    let writer = tokio::spawn(async move { speaker.resolve_suggestion(input).await });
    tokio::time::timeout(WAIT, gate.entered.notified())
        .await
        .unwrap();
    plain(&scene.library).delete(&scene.other.id).await.unwrap();
    gate.resume.notify_one();
    assert!(matches!(
        tokio::time::timeout(WAIT, writer).await.unwrap().unwrap(),
        Err(ResolveSuggestionError::NotFound(_))
    ));
    assert_eq!(scene.saved().await, (vec![], vec![], 0));
}

#[tokio::test]
async fn suggestion_evidence_cannot_change_between_the_check_and_the_save() {
    let scene = Scene::new().await;
    let input = scene.reviewed(Action::Accept).await;
    let gate = Arc::new(Probe::default());
    let speaker = paused(&scene.library, None, Some(gate.clone()));
    let writer = tokio::spawn(async move { speaker.resolve_suggestion(input).await });
    tokio::time::timeout(WAIT, gate.entered.notified())
        .await
        .unwrap();
    let other_writer = tokio::spawn({
        let pool = scene.library.pool.clone();
        let track = scene.seed.track.clone();
        async move {
            sqlx::query("UPDATE tracks SET data=json_set(data,'$.duration_ms',5000) WHERE id=?1")
                .bind(track)
                .execute(&pool)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!other_writer.is_finished());
    gate.resume.notify_one();
    tokio::time::timeout(WAIT, writer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    tokio::time::timeout(WAIT, other_writer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_failed_suggestion_correction_leaves_no_decision() {
    let scene = Scene::new().await;
    let input = scene.reviewed(Action::Accept).await;
    sqlx::query(
        "CREATE TRIGGER refuse_correction BEFORE INSERT ON corrections
         BEGIN SELECT RAISE(ABORT,'synthetic failure'); END",
    )
    .execute(&scene.library.pool)
    .await
    .unwrap();
    let service = plain(&scene.library);
    assert!(matches!(
        service.resolve_suggestion(input.clone()).await,
        Err(ResolveSuggestionError::Persistence(_))
    ));
    assert_eq!(scene.saved().await, (vec![], vec![], 0));
    sqlx::query("DROP TRIGGER refuse_correction")
        .execute(&scene.library.pool)
        .await
        .unwrap();
    service.resolve_suggestion(input).await.unwrap();
    assert_eq!(scene.saved().await.0.len(), 1);
}
