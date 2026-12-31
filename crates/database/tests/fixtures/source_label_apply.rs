use super::*;
use jesinia_domain::corrections::{SpeakerOverride, resolve, surviving};

/// Turns in the order the synthetic recording holds them.
const TURNS: usize = 5;

struct Scene {
    library: Library,
    seed: Seed,
    person: SpeakerProfile,
    other: SpeakerProfile,
}

impl Scene {
    /// Turn 0 has a text edit, 1 another person, 2 explicit Unknown, 3 and 4
    /// nothing. Turn 4 is excepted by `request`.
    async fn new() -> Self {
        let library = Library::new().await;
        let seed = library
            .seed(A, None, &["one", "two", "three", "four", "five"])
            .await;
        sqlx::query("UPDATE tracks SET data=json_set(data,'$.duration_ms',60000) WHERE id=?1")
            .bind(&seed.track)
            .execute(&library.pool)
            .await
            .unwrap();
        for turn in 0..TURNS {
            sqlx::query(
                "UPDATE segments SET data=json_set(data,'$.start_ms',?2,'$.end_ms',?3,
                 '$.track_id',?4) WHERE id=?1",
            )
            .bind(format!("{}-{turn}", seed.run))
            .bind(turn as i64 * 1000)
            .bind(turn as i64 * 1000 + 1000)
            .bind(&seed.track)
            .execute(&library.pool)
            .await
            .unwrap();
        }
        let speaker = speaker(&library);
        let person = speaker.create("Synthetic voice").await.unwrap();
        let other = speaker.create("Other synthetic voice").await.unwrap();
        let scene = Self {
            library,
            seed,
            person,
            other,
        };
        scene.edit(0, "text", None, Some("Corrected words")).await;
        scene
            .edit(1, "assign", Some(scene.other.id.clone()), None)
            .await;
        scene.edit(2, "unknown", None, None).await;
        scene
    }

    fn id(&self, turn: usize) -> String {
        format!("{}-{turn}", self.seed.run)
    }

    async fn edit(&self, turn: usize, action: &str, profile: Option<String>, text: Option<&str>) {
        speaker(&self.library)
            .correct(CorrectSegmentInput {
                segment_id: self.id(turn),
                profile_id: profile,
                text: text.map(str::to_owned),
                action: action.into(),
            })
            .await
            .unwrap();
    }

    async fn undo_edit(&self, turn: usize) {
        speaker(&self.library).undo(&self.id(turn)).await.unwrap();
    }

    fn request(&self) -> PreviewSourceLabelInput {
        PreviewSourceLabelInput {
            recording_id: self.seed.id.clone(),
            track_id: self.seed.track.clone(),
            target: SourceLabelTarget::Person {
                profile_id: self.person.id.clone(),
                confirmed_voices: Default::default(),
            },
            scope: SourceLabelScope::WholeSource,
            exceptions: vec![jesinia_domain::source_labels::TimeException {
                start_ms: 4000,
                end_ms: 5000,
            }],
        }
    }

    /// What a reviewer confirming the current preview would submit.
    async fn reviewed(&self) -> ApplySourceLabelInput {
        let preview = service(&self.library)
            .preview(self.request())
            .await
            .unwrap();
        ApplySourceLabelInput {
            request: preview.request,
            review_revision: preview.review_revision,
            confirmed: true,
        }
    }

    async fn reviewed_undo(&self, batch: &SourceLabelBatch) -> UndoSourceLabelInput {
        let review = service(&self.library)
            .review_undo(&self.seed.id, &batch.batch_id)
            .await
            .unwrap();
        UndoSourceLabelInput {
            recording_id: self.seed.id.clone(),
            batch_id: batch.batch_id.clone(),
            review_revision: review.review_revision,
            confirmed: true,
        }
    }

    async fn apply(&self) -> SourceLabelBatch {
        service(&self.library)
            .apply(self.reviewed().await)
            .await
            .unwrap()
    }

    /// Every correction and voice example, and each turn's stored payload.
    async fn saved(&self) -> (Vec<String>, usize, Vec<TranscriptSegment>) {
        let detail = self
            .library
            .store
            .detail(&self.seed.id)
            .await
            .unwrap()
            .unwrap();
        (
            detail.corrections.iter().map(|c| c.id.clone()).collect(),
            self.library.store.examples(None).await.unwrap().len(),
            detail.segments,
        )
    }

    /// Effective speaker and text of each turn.
    async fn shown(&self) -> Vec<(Option<SpeakerOverride>, Option<String>)> {
        let detail = self
            .library
            .store
            .detail(&self.seed.id)
            .await
            .unwrap()
            .unwrap();
        (0..TURNS)
            .map(|turn| {
                let state = resolve(&self.id(turn), &detail.corrections);
                (state.speaker, state.text)
            })
            .collect()
    }
}

fn speaker(library: &Library) -> SpeakerService {
    speakers(
        library,
        library.store.clone(),
        Arc::new(Probe::default()),
        None,
    )
}

fn service(library: &Library) -> SourceLabelService {
    SourceLabelService::new(
        library.store.clone(),
        library.store.clone(),
        library.store.clone(),
    )
}

fn paused(
    library: &Library,
    before: Option<Arc<Probe>>,
    checked: Option<Arc<Probe>>,
) -> SourceLabelService {
    SourceLabelService::new(
        library.store.clone(),
        library.store.clone(),
        Arc::new(EnrollmentWrites {
            store: library.store.clone(),
            hold: before,
            hold_checked: None,
            hold_correction: checked,
        }),
    )
}

#[tokio::test]
async fn a_confirmed_label_writes_only_proposed_turns_and_undoes_after_reopening() {
    let scene = Scene::new().await;
    let before = scene.shown().await;
    let (_, _, payloads) = scene.saved().await;
    let labeled = SpeakerOverride::Profile(scene.person.id.clone());

    let batch = scene.apply().await;
    assert_eq!(
        batch
            .turns
            .iter()
            .map(|t| &t.segment_id)
            .collect::<Vec<_>>(),
        [&scene.id(0), &scene.id(3)]
    );
    let shown = scene.shown().await;
    assert_eq!(
        shown[0],
        (Some(labeled.clone()), Some("Corrected words".into()))
    );
    assert_eq!(shown[3], (Some(labeled), None));
    for protected in [1, 2, 4] {
        assert_eq!(shown[protected], before[protected]);
    }
    let detail = scene
        .library
        .store
        .detail(&scene.seed.id)
        .await
        .unwrap()
        .unwrap();
    for turn in &batch.turns {
        let newest = surviving(&turn.segment_id, &detail.corrections)
            .next()
            .unwrap();
        assert_eq!(newest.id, turn.correction_id);
        assert_eq!(newest.batch.as_ref().unwrap().size, 2);
    }

    // A new store over the same file finds the batch.
    let reopened = Arc::new(SqliteStore::new(
        open_existing(&scene.library.database).await.unwrap(),
    ));
    let service = SourceLabelService::new(reopened.clone(), reopened.clone(), reopened);
    let review = service
        .review_undo(&scene.seed.id, &batch.batch_id)
        .await
        .unwrap();
    assert_eq!(review.batch, batch);
    let undo = UndoSourceLabelInput {
        recording_id: scene.seed.id.clone(),
        batch_id: batch.batch_id.clone(),
        review_revision: review.review_revision,
        confirmed: true,
    };
    service.undo(undo.clone()).await.unwrap();
    assert_eq!(scene.shown().await, before);
    let (corrections, examples, after) = scene.saved().await;
    assert_eq!((corrections.len(), examples), (3 + 2 + 2, 0));
    assert_eq!(after, payloads);
    // Neither the undo nor the apply can be replayed.
    assert!(matches!(
        service.undo(undo).await,
        Err(UndoSourceLabelError::Review(
            ReviewSourceLabelUndoError::Conflict(_)
        ))
    ));
}

#[tokio::test]
async fn unconfirmed_group_empty_and_stale_labels_save_nothing() {
    let scene = Scene::new().await;
    let service = service(&scene.library);
    let reviewed = scene.reviewed().await;
    let before = scene.saved().await;

    let mut input = reviewed.clone();
    input.confirmed = false;
    assert!(matches!(
        service.apply(input).await,
        Err(ApplySourceLabelError::ConfirmationRequired(_))
    ));
    let mut group = scene.request();
    group.target = SourceLabelTarget::Group {
        label: "Synthetic room".into(),
    };
    let preview = service.preview(group.clone()).await.unwrap();
    assert!(matches!(
        service
            .apply(ApplySourceLabelInput {
                request: group,
                review_revision: preview.review_revision,
                confirmed: true,
            })
            .await,
        Err(ApplySourceLabelError::Invalid(_))
    ));
    // A revision reviewed for one request does not confirm another.
    let mut input = reviewed.clone();
    input.request.exceptions.clear();
    assert!(matches!(
        service.apply(input).await,
        Err(ApplySourceLabelError::Conflict(_))
    ));
    let mut nothing = scene.request();
    nothing.scope = SourceLabelScope::Turns([scene.id(2)].into());
    let preview = service.preview(nothing.clone()).await.unwrap();
    assert!(matches!(
        service
            .apply(ApplySourceLabelInput {
                request: nothing,
                review_revision: preview.review_revision,
                confirmed: true,
            })
            .await,
        Err(ApplySourceLabelError::Invalid(_))
    ));
    let mut missing = reviewed.clone();
    missing.request.target = SourceLabelTarget::Person {
        profile_id: "missing".into(),
        confirmed_voices: Default::default(),
    };
    assert!(matches!(
        service.apply(missing).await,
        Err(ApplySourceLabelError::NotFound(_))
    ));
    assert_eq!(scene.saved().await, before);
}

#[tokio::test]
async fn a_label_refuses_changes_made_before_the_writer() {
    for change in ["unknown", "restored", "profile", "unscoped"] {
        let scene = Scene::new().await;
        let input = scene.reviewed().await;
        let gate = Arc::new(Probe::default());
        let service = paused(&scene.library, Some(gate.clone()), None);
        let writer = tokio::spawn(async move { service.apply(input).await });
        tokio::time::timeout(WAIT, gate.entered.notified())
            .await
            .unwrap();
        match change {
            "unknown" => scene.edit(3, "unknown", None, None).await,
            "restored" => {
                scene.edit(3, "unknown", None, None).await;
                scene.undo_edit(3).await;
            }
            "profile" => speaker(&scene.library)
                .delete(&scene.person.id)
                .await
                .unwrap(),
            // A turn the label would skip changes too.
            _ => {
                scene
                    .edit(2, "assign", Some(scene.other.id.clone()), None)
                    .await
            }
        }
        let changed = scene.saved().await;
        gate.resume.notify_one();
        let result = tokio::time::timeout(WAIT, writer).await.unwrap().unwrap();
        assert!(
            matches!(
                result,
                Err(ApplySourceLabelError::Conflict(_) | ApplySourceLabelError::NotFound(_))
            ),
            "{change}: {result:?}"
        );
        assert_eq!(scene.saved().await, changed, "{change}");
    }
}

#[tokio::test]
async fn a_failure_partway_saves_no_part_of_a_batch() {
    let scene = Scene::new().await;
    // Refuses the second of the two turns, so the first insert must roll back.
    let refuse = async || {
        sqlx::query(
            "CREATE TRIGGER refuse_correction BEFORE INSERT ON corrections
             WHEN NEW.segment_id LIKE '%-3' BEGIN SELECT RAISE(ABORT,'synthetic failure'); END",
        )
        .execute(&scene.library.pool)
        .await
        .unwrap();
    };
    let allow = async || {
        sqlx::query("DROP TRIGGER refuse_correction")
            .execute(&scene.library.pool)
            .await
            .unwrap();
    };
    let service = service(&scene.library);
    let input = scene.reviewed().await;
    let before = scene.saved().await;
    refuse().await;
    assert!(matches!(
        service.apply(input.clone()).await,
        Err(ApplySourceLabelError::Persistence(_))
    ));
    assert_eq!(scene.saved().await, before);
    allow().await;
    let batch = service.apply(input).await.unwrap();

    let undo = scene.reviewed_undo(&batch).await;
    let labeled = scene.saved().await;
    refuse().await;
    assert!(matches!(
        service.undo(undo.clone()).await,
        Err(UndoSourceLabelError::Persistence(_))
    ));
    assert_eq!(scene.saved().await, labeled);
    allow().await;
    service.undo(undo).await.unwrap();
}

#[tokio::test]
async fn another_writer_waits_for_a_checked_batch() {
    let scene = Scene::new().await;
    let input = scene.reviewed().await;
    let gate = Arc::new(Probe::default());
    let service = paused(&scene.library, None, Some(gate.clone()));
    let writer = tokio::spawn(async move { service.apply(input).await });
    tokio::time::timeout(WAIT, gate.entered.notified())
        .await
        .unwrap();
    let other = tokio::spawn({
        let pool = scene.library.pool.clone();
        let track = scene.seed.track.clone();
        async move {
            sqlx::query("UPDATE tracks SET data=json_set(data,'$.duration_ms',50000) WHERE id=?1")
                .bind(track)
                .execute(&pool)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!other.is_finished());
    // Release each of the two inserts.
    gate.resume.notify_one();
    tokio::time::timeout(WAIT, gate.entered.notified())
        .await
        .unwrap();
    gate.resume.notify_one();
    tokio::time::timeout(WAIT, writer)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    tokio::time::timeout(WAIT, other)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn batch_undo_is_whole_or_not_at_all_and_follows_surviving_edits() {
    for edit in ["text", "unknown", "assign", "undone"] {
        let scene = Scene::new().await;
        let batch = scene.apply().await;
        let stale = scene.reviewed_undo(&batch).await;
        match edit {
            "text" => scene.edit(3, "text", None, Some("Later words")).await,
            "unknown" => scene.edit(3, "unknown", None, None).await,
            "assign" => {
                scene
                    .edit(3, "assign", Some(scene.other.id.clone()), None)
                    .await
            }
            // One labeled turn was undone on its own.
            _ => scene.undo_edit(3).await,
        }
        let service = service(&scene.library);
        let before = scene.saved().await;
        assert!(
            matches!(
                service.review_undo(&scene.seed.id, &batch.batch_id).await,
                Err(ReviewSourceLabelUndoError::Conflict(_))
            ),
            "{edit}"
        );
        assert!(service.undo(stale.clone()).await.is_err(), "{edit}");
        assert_eq!(scene.saved().await, before, "{edit}");

        if edit != "undone" {
            // Undoing the later edit uncovers the batch for a fresh review.
            scene.undo_edit(3).await;
            assert!(matches!(
                service.undo(stale).await,
                Err(UndoSourceLabelError::Conflict(_))
            ));
            service
                .undo(scene.reviewed_undo(&batch).await)
                .await
                .unwrap();
            assert_eq!(scene.shown().await[3], (None, None), "{edit}");
        }
    }
}

#[tokio::test]
async fn batch_undo_refuses_an_edit_made_before_the_writer() {
    let scene = Scene::new().await;
    let batch = scene.apply().await;
    let input = scene.reviewed_undo(&batch).await;
    let gate = Arc::new(Probe::default());
    let service = paused(&scene.library, Some(gate.clone()), None);
    let writer = tokio::spawn(async move { service.undo(input).await });
    tokio::time::timeout(WAIT, gate.entered.notified())
        .await
        .unwrap();
    scene.edit(0, "text", None, Some("Edited meanwhile")).await;
    let changed = scene.saved().await;
    gate.resume.notify_one();
    assert!(
        tokio::time::timeout(WAIT, writer)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(scene.saved().await, changed);
}
