use super::*;
use jesinia_application::speakers::SpeakerQueries;
use jesinia_application::{LibraryService, RecordingSource};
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

    fn group_request(&self, label: &str) -> PreviewSourceLabelInput {
        PreviewSourceLabelInput {
            target: SourceLabelTarget::Group {
                label: label.into(),
            },
            ..self.request()
        }
    }

    async fn confirm(&self, request: PreviewSourceLabelInput) -> ApplySourceLabelInput {
        let preview = service(&self.library).preview(request).await.unwrap();
        ApplySourceLabelInput {
            request: preview.request,
            review_revision: preview.review_revision,
            confirmed: true,
        }
    }

    /// The recording as readers and exports see it, after reopening the file.
    async fn reopened(&self) -> (LibraryService, Vec<SpeakerProfile>) {
        let store = Arc::new(SqliteStore::new(
            open_existing(&self.library.database).await.unwrap(),
        ));
        let profiles = store.profiles().await.unwrap();
        (
            LibraryService::new(store.clone(), store, Arc::new(NoSource)),
            profiles,
        )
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
    let service = SourceLabelService::new(reopened.clone(), reopened.clone(), reopened.clone());
    let evidence = source_evidence(&detail, &scene.seed.track).unwrap();
    let listed = service
        .batches(&scene.seed.id, &scene.seed.track, &evidence)
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].batch_id, batch.batch_id);
    assert!(listed[0].can_undo());
    let labeled_segments = reopened
        .batch_labeled_segments(&scene.seed.id)
        .await
        .unwrap();
    assert_eq!(
        labeled_segments.iter().map(|s| &s.id).collect::<Vec<_>>(),
        [&scene.id(0), &scene.id(3)]
    );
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
async fn unconfirmed_empty_and_stale_labels_save_nothing() {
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

struct NoSource;

#[async_trait::async_trait]
impl RecordingSource for NoSource {
    async fn discover(
        &self,
        _: &std::path::Path,
    ) -> Result<jesinia_application::Discovery, CapabilityError> {
        Err(CapabilityError::message("unused"))
    }
    async fn import_file(
        &self,
        _: &std::path::Path,
    ) -> Result<jesinia_domain::ImportBundle, CapabilityError> {
        Err(CapabilityError::message("unused"))
    }
    async fn inspect_tracks(
        &self,
        _: &[AudioTrack],
    ) -> Result<Vec<serde_json::Value>, CapabilityError> {
        Err(CapabilityError::message("unused"))
    }
}

#[tokio::test]
async fn a_group_label_round_trips_apart_from_a_person_of_the_same_name_and_undoes() {
    let scene = Scene::new().await;
    // Turn 1 belongs to a person who has the group's name.
    let name = "Other synthetic voice";
    let before = scene.shown().await;
    let (_, _, payloads) = scene.saved().await;
    let profiles_before = scene.library.store.profiles().await.unwrap().len();
    let batch = service(&scene.library)
        .apply(scene.confirm(scene.group_request(name)).await)
        .await
        .unwrap();

    let group = SpeakerOverride::Group(name.into());
    let shown = scene.shown().await;
    assert_eq!(
        shown[0],
        (Some(group.clone()), Some("Corrected words".into()))
    );
    assert_eq!(shown[3], (Some(group), None));
    for protected in [1, 2, 4] {
        assert_eq!(shown[protected], before[protected]);
    }
    assert_eq!(scene.saved().await.2, payloads);
    assert_eq!(
        scene.library.store.profiles().await.unwrap().len(),
        profiles_before
    );

    let (library, profiles) = scene.reopened().await;
    let id = &scene.seed.id;
    let jsonl = library.export_jsonl(id, &profiles).await.unwrap();
    let turns: Vec<serde_json::Value> = jsonl
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(turns[0]["speaker"], format!("Group: {name}"));
    assert_eq!(turns[0]["speaker_kind"], "group");
    assert_eq!(turns[0]["text"], "Corrected words");
    assert_eq!(turns[1]["speaker"], name);
    assert!(turns[1].get("speaker_kind").is_none());
    assert_eq!(turns[2]["speaker"], "Unknown");
    let xml = library.export_xml(id, &profiles).await.unwrap();
    assert_eq!(xml.matches("speaker_kind=\"group\"").count(), 2);
    assert!(xml.contains(&format!("speaker=\"Group: {name}\"")));
    assert!(xml.contains(&format!("speaker=\"{name}\"")));
    let markdown = library.export_markdown(id).await.unwrap();
    assert_eq!(markdown.matches(&format!("Group: {name}: ")).count(), 2);
    assert!(markdown.contains(&format!("Group: {name}: Corrected words")));

    // A later label, for a person or a group, leaves group turns alone.
    for request in [scene.request(), scene.group_request("Another room")] {
        let preview = service(&scene.library).preview(request).await.unwrap();
        assert!(preview.selection.proposed.is_empty());
    }

    // Text edits keep the label and block the batch until undone.
    scene.edit(3, "text", None, Some("Edited later")).await;
    assert_eq!(
        scene.shown().await[3].0,
        Some(SpeakerOverride::Group(name.into()))
    );
    assert!(matches!(
        service(&scene.library)
            .review_undo(id, &batch.batch_id)
            .await,
        Err(ReviewSourceLabelUndoError::Conflict(_))
    ));
    scene.undo_edit(3).await;
    service(&scene.library)
        .undo(scene.reviewed_undo(&batch).await)
        .await
        .unwrap();
    assert_eq!(scene.shown().await, before);
    assert_eq!(scene.saved().await.1, 0);
}

#[tokio::test]
async fn a_group_label_is_refused_when_stale_and_saves_nothing_on_failure() {
    let scene = Scene::new().await;
    let service = service(&scene.library);
    let input = scene.confirm(scene.group_request("Room")).await;
    let before = scene.saved().await;
    // The reviewed revision belongs to one label.
    let mut renamed = input.clone();
    renamed.request.target = SourceLabelTarget::Group {
        label: "Another room".into(),
    };
    assert!(matches!(
        service.apply(renamed).await,
        Err(ApplySourceLabelError::Conflict(_))
    ));
    let mut multiline = scene.group_request("Room\nextra");
    multiline.exceptions.clear();
    assert!(service.preview(multiline).await.is_err());
    sqlx::query(
        "CREATE TRIGGER refuse_correction BEFORE INSERT ON corrections
         WHEN NEW.segment_id LIKE '%-3' BEGIN SELECT RAISE(ABORT,'synthetic failure'); END",
    )
    .execute(&scene.library.pool)
    .await
    .unwrap();
    assert!(matches!(
        service.apply(input.clone()).await,
        Err(ApplySourceLabelError::Persistence(_))
    ));
    assert_eq!(scene.saved().await, before);
    sqlx::query("DROP TRIGGER refuse_correction")
        .execute(&scene.library.pool)
        .await
        .unwrap();
    scene.edit(3, "unknown", None, None).await;
    let changed = scene.saved().await;
    assert!(matches!(
        service.apply(input).await,
        Err(ApplySourceLabelError::Conflict(_))
    ));
    assert_eq!(scene.saved().await, changed);
}

#[tokio::test]
async fn a_group_labeled_turn_cannot_teach_a_voice() {
    let library = Library::new().await;
    let (_, seed, voice) = setup(&library).await;
    let (input, _) = teaching(&library, &seed, &voice).await;
    let labels = service(&library);
    let preview = labels
        .preview(PreviewSourceLabelInput {
            recording_id: seed.id.clone(),
            track_id: seed.track.clone(),
            target: SourceLabelTarget::Group {
                label: "Synthetic voice".into(),
            },
            scope: SourceLabelScope::WholeSource,
            exceptions: vec![],
        })
        .await
        .unwrap();
    labels
        .apply(ApplySourceLabelInput {
            request: preview.request,
            review_revision: preview.review_revision,
            confirmed: true,
        })
        .await
        .unwrap();
    let speaker = speaker(&library);
    // Neither an earlier review nor a fresh clip of a group turn can teach.
    let (fresh, _) = teaching(&library, &seed, &voice).await;
    for request in [input, fresh] {
        assert!(matches!(
            speaker.teach_turn(request).await,
            Err(TeachSpeakerTurnError::Conflict(_))
        ));
    }
    assert!(speaker.examples(None).await.unwrap().is_empty());
}

/// Move one turn to another source of the same recording.
async fn move_turn(scene: &Scene, turn: usize, track: &str) {
    sqlx::query("UPDATE segments SET data=json_set(data,'$.track_id',?2) WHERE id=?1")
        .bind(scene.id(turn))
        .bind(track)
        .execute(&scene.library.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_undo_review_belongs_to_the_selected_source_only() {
    let scene = Scene::new().await;
    let first = scene.seed.track.clone();
    let second = format!("{first}-second");
    sqlx::query(
        "INSERT INTO tracks(id,recording_id,data)
         SELECT ?1,recording_id,json_set(data,'$.id',?1) FROM tracks WHERE id=?2",
    )
    .bind(&second)
    .bind(&first)
    .execute(&scene.library.pool)
    .await
    .unwrap();
    move_turn(&scene, 3, &second).await;
    move_turn(&scene, 4, &second).await;

    let service = service(&scene.library);
    let mut batches = Vec::new();
    for track in [&first, &second] {
        let mut request = scene.group_request("Synthetic room");
        request.track_id = track.clone();
        request.exceptions.clear();
        let reviewed = scene.confirm(request).await;
        batches.push(service.apply(reviewed).await.unwrap().batch_id);
    }
    let (first_batch, second_batch) = (batches[0].clone(), batches[1].clone());

    let review = async |track: &str, batch: &str| {
        let detail = scene
            .library
            .store
            .detail(&scene.seed.id)
            .await
            .unwrap()
            .unwrap();
        let evidence = source_evidence(&detail, track).unwrap();
        service
            .review_undo_shown(&scene.seed.id, track, batch, &evidence)
            .await
    };
    let before = scene.saved().await;
    let shown = scene.shown().await;

    // One source's current evidence never reviews another source's batch.
    for (track, batch) in [(&first, &second_batch), (&second, &first_batch)] {
        assert!(matches!(
            review(track, batch).await,
            Err(ReviewSourceLabelUndoError::NotFound(_))
        ));
    }
    assert!(matches!(
        review("no-such-source", &first_batch).await,
        Err(ReviewSourceLabelUndoError::NotFound(_))
    ));
    for (track, batch) in [(&first, &first_batch), (&second, &second_batch)] {
        let review = review(track, batch).await.unwrap();
        assert_eq!(&review.batch.batch_id, batch);
    }

    // A batch whose turns sit on two sources belongs to neither.
    move_turn(&scene, 4, &first).await;
    for track in [&first, &second] {
        assert!(matches!(
            review(track, &second_batch).await,
            Err(ReviewSourceLabelUndoError::NotFound(_))
        ));
    }

    let after = scene.saved().await;
    assert_eq!((&after.0, after.1), (&before.0, 0), "nothing was written");
    assert_eq!(scene.shown().await, shown);
}

/// Four second turns a minute apart, under one detected voice.
async fn voiced_scene() -> Scene {
    voiced_scene_at(0).await
}

/// The source starts `offset` ms into the meeting.
async fn voiced_scene_at(offset: i64) -> Scene {
    use jesinia_application::processing::RunWrites;

    let scene = Scene::new().await;
    sqlx::query("UPDATE tracks SET data=json_set(data,'$.duration_ms',600000,'$.start_offset_ms',?2) WHERE id=?1")
        .bind(&scene.seed.track)
        .bind(offset)
        .execute(&scene.library.pool)
        .await
        .unwrap();
    for turn in 0..TURNS {
        sqlx::query(
            "UPDATE segments SET data=json_set(data,'$.start_ms',?2,'$.end_ms',?3) WHERE id=?1",
        )
        .bind(scene.id(turn))
        .bind(offset + turn as i64 * 60_000)
        .bind(offset + turn as i64 * 60_000 + 4_000)
        .execute(&scene.library.pool)
        .await
        .unwrap();
    }
    let mut run = jesinia_domain::ProcessingRun {
        id: "synthetic-voices".into(),
        recording_id: scene.seed.id.clone(),
        kind: "diarization".into(),
        model: "synthetic".into(),
        model_revision: "1".into(),
        started_at: "2026-01-01".into(),
        completed_at: None,
        status: "running".into(),
        result: serde_json::json!({}),
        error: None,
        configuration: serde_json::json!({"track":{"id":scene.seed.track},"request":{}}),
    };
    scene.library.store.start(&run).await.unwrap();
    run.status = "completed".into();
    run.completed_at = Some("2026-01-01".into());
    run.result = serde_json::json!({"intervals":[
        {"start_ms":offset,"end_ms":offset + 300_000,"speaker":"A","track_id":scene.seed.track}
    ]});
    scene.library.store.finish(&run, &[]).await.unwrap();
    scene
}

#[tokio::test]
async fn choosing_voice_samples_writes_nothing_and_leaves_automatic_candidates_alone() {
    use jesinia_application::voice_review::{SelectVoiceSamplesInput, VoiceSampleService};

    let scene = voiced_scene().await;
    let batch = scene.apply().await;

    let automatic = async || {
        serde_json::to_value(
            speaker(&scene.library)
                .candidates(&scene.seed.id)
                .await
                .unwrap(),
        )
        .unwrap()
    };
    let candidates = automatic().await;
    let before = scene.saved().await;
    let store = scene.library.store.clone();
    let review = VoiceSampleService::new(store.clone(), store.clone(), store)
        .select(SelectVoiceSamplesInput {
            profile_id: scene.person.id.clone(),
            recording_id: scene.seed.id.clone(),
            track_id: scene.seed.track.clone(),
            batch_id: batch.batch_id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(review.samples.len(), batch.turns.len());
    assert!(!review.samples.is_empty());

    let after = scene.saved().await;
    assert_eq!((&after.0, after.1), (&before.0, 0));
    assert_eq!(after.2.len(), before.2.len());
    assert_eq!(automatic().await, candidates);
}

/// Sound in turns 0 and 4, silence in turn 3, and a file that ends inside
/// turn 4.
fn write_screened_audio(path: &std::path::Path) {
    write_audio(path, &[0..4, 240..242]);
}

/// 242 seconds of silence with a tone in the given seconds.
fn write_audio(path: &std::path::Path, audible: &[std::ops::Range<u32>]) {
    let rate = 8_000u32;
    let mut wav = Vec::from(&b"RIFF"[..]);
    let samples = 242 * rate;
    wav.extend((36 + samples * 2).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * 2).to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((samples * 2).to_le_bytes());
    for n in 0..samples {
        let second = n / rate;
        let loud = audible.iter().any(|range| range.contains(&second));
        let value = if loud && n % 40 < 20 {
            6_000i16
        } else if loud {
            -6_000
        } else {
            0
        };
        wav.extend(value.to_le_bytes());
    }
    std::fs::write(path, wav).unwrap();
}

/// Runs the real screener, then optionally waits or changes the source.
#[derive(Default)]
struct StagedScreener {
    hold: Option<Arc<Probe>>,
    append: Option<std::path::PathBuf>,
}

#[async_trait::async_trait]
impl jesinia_application::voice_review::ClipScreener for StagedScreener {
    async fn measure(
        &self,
        track: &jesinia_domain::AudioTrack,
        intervals: &[(i64, i64)],
    ) -> Result<
        Vec<Option<jesinia_domain::voice_samples::ClipLevels>>,
        jesinia_application::CapabilityError,
    > {
        let levels = jesinia_infrastructure::audio::LocalClipScreener
            .measure(track, intervals)
            .await?;
        if let Some(probe) = &self.hold {
            probe.entered.notify_one();
            probe.resume.notified().await;
        }
        if let Some(path) = &self.append {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            file.write_all(&[0, 0]).unwrap();
        }
        Ok(levels)
    }
}

#[tokio::test]
async fn screening_drops_unusable_audio_and_refuses_a_changed_source() {
    use jesinia_application::recording_work::{RecordingWorkAccess, RecordingWorkOwnership};
    use jesinia_application::voice_review::*;
    use jesinia_domain::voice_samples::{AudioRejection, VoiceSkip};

    let scene = voiced_scene().await;
    sqlx::query(
        "UPDATE tracks SET data=json_remove(data,'$.size_bytes','$.modified_unix_ms',
         '$.provenance.content_sha256') WHERE id=?1",
    )
    .bind(&scene.seed.track)
    .execute(&scene.library.pool)
    .await
    .unwrap();
    write_screened_audio(&scene.seed.path);
    let batch = scene.apply().await;
    let request = SelectVoiceSamplesInput {
        profile_id: scene.person.id.clone(),
        recording_id: scene.seed.id.clone(),
        track_id: scene.seed.track.clone(),
        batch_id: batch.batch_id.clone(),
    };
    let ownership = Arc::new(LocalRecordingWorkOwnership::new(&scene.library.database));
    let service = |screener: StagedScreener| {
        let store = scene.library.store.clone();
        VoiceScreeningService::new(
            VoiceSampleService::new(store.clone(), store.clone(), store.clone()),
            ownership.clone(),
            store,
            Arc::new(screener),
            Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
        )
    };
    let before = scene.saved().await;
    let audio = std::fs::read(&scene.seed.path).unwrap();

    let screened = service(StagedScreener::default())
        .screen(request.clone())
        .await
        .unwrap();
    assert_eq!(
        screened
            .review()
            .samples
            .iter()
            .map(|s| &s.segment_id)
            .collect::<Vec<_>>(),
        [&scene.id(0)]
    );
    assert_eq!(
        screened.review().skipped,
        [
            (scene.id(3), VoiceSkip::Audio(AudioRejection::Silent)),
            (scene.id(4), VoiceSkip::Audio(AudioRejection::Truncated))
        ]
    );
    assert!(
        screened
            .review()
            .limits
            .contains(&VoiceSampleLimit::LevelScreeningOnly)
    );
    assert_eq!(screened.source().size_bytes, audio.len() as u64);
    assert_eq!(std::fs::read(&scene.seed.path).unwrap(), audio);

    // The recording stays owned while decoding outlives its caller.
    let probe = Arc::new(Probe::default());
    let held = service(StagedScreener {
        hold: Some(probe.clone()),
        append: None,
    });
    let input = request.clone();
    let waiter = tokio::spawn(async move { held.screen(input).await });
    probe.entered.notified().await;
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    let exclusive = async || {
        ownership
            .try_acquire(&scene.seed.id, RecordingWorkAccess::Exclusive)
            .await
            .unwrap()
    };
    assert!(exclusive().await.is_none());
    probe.resume.notify_one();
    while exclusive().await.is_none() {
        tokio::task::yield_now().await;
    }

    // A source that changes during or after screening yields nothing.
    let changing = service(StagedScreener {
        hold: None,
        append: Some(scene.seed.path.clone()),
    });
    assert!(matches!(
        changing.screen(request.clone()).await,
        Err(ScreenVoiceSamplesError::Conflict(_))
    ));
    std::fs::remove_file(&scene.seed.path).unwrap();
    assert!(matches!(
        service(StagedScreener::default()).screen(request).await,
        Err(ScreenVoiceSamplesError::Conflict(_))
    ));
    let after = scene.saved().await;
    assert_eq!((&after.0, after.1), (&before.0, 0), "nothing was written");
}

/// A playback spy that can wait, fail or change the file while "playing".
#[derive(Default)]
struct PlaybackSpy {
    played: std::sync::Mutex<Vec<(String, i64, i64)>>,
    hold: std::sync::Mutex<Option<Arc<Probe>>>,
    fail: std::sync::atomic::AtomicBool,
    append: std::sync::Mutex<Option<std::path::PathBuf>>,
}

#[async_trait::async_trait]
impl jesinia_application::AudioPlayback for PlaybackSpy {
    async fn play(
        &self,
        track: &jesinia_domain::AudioTrack,
        start_ms: i64,
        duration_ms: i64,
    ) -> Result<(), jesinia_application::CapabilityError> {
        self.played
            .lock()
            .unwrap()
            .push((track.id.clone(), start_ms, duration_ms));
        let hold = self.hold.lock().unwrap().clone();
        if let Some(probe) = hold {
            probe.entered.notify_one();
            probe.resume.notified().await;
        }
        let append = self.append.lock().unwrap().take();
        if let Some(path) = append {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            file.write_all(&[0, 0]).unwrap();
        }
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(jesinia_application::CapabilityError::message(
                "synthetic playback failure",
            ));
        }
        Ok(())
    }

    async fn play_from(
        &self,
        _: &jesinia_domain::AudioTrack,
        _: i64,
    ) -> Result<(), jesinia_application::CapabilityError> {
        panic!("an audition plays one bounded clip")
    }
}

#[tokio::test]
async fn audition_plays_only_the_exact_screened_clip_while_it_is_still_true() {
    use jesinia_application::recording_work::{RecordingWorkAccess, RecordingWorkOwnership};
    use jesinia_application::voice_review::*;
    use std::sync::atomic::Ordering;

    // The meeting clock runs seven seconds ahead of the source.
    let scene = voiced_scene_at(7_000).await;
    sqlx::query(
        "UPDATE tracks SET data=json_remove(data,'$.size_bytes','$.modified_unix_ms',
         '$.provenance.content_sha256') WHERE id=?1",
    )
    .bind(&scene.seed.track)
    .execute(&scene.library.pool)
    .await
    .unwrap();
    write_audio(&scene.seed.path, &[0..4, 180..184]);
    let batch = scene.apply().await;
    let request = SelectVoiceSamplesInput {
        profile_id: scene.person.id.clone(),
        recording_id: scene.seed.id.clone(),
        track_id: scene.seed.track.clone(),
        batch_id: batch.batch_id.clone(),
    };
    let ownership = Arc::new(LocalRecordingWorkOwnership::new(&scene.library.database));
    let spy = Arc::new(PlaybackSpy::default());
    let store = scene.library.store.clone();
    let samples = VoiceSampleService::new(store.clone(), store.clone(), store.clone());
    let files = Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity);
    let screening = VoiceScreeningService::new(
        samples.clone(),
        ownership.clone(),
        store.clone(),
        Arc::new(StagedScreener::default()),
        files.clone(),
    );
    let auditions = VoiceAuditionService::new(
        samples,
        ownership.clone(),
        store.clone(),
        spy.clone(),
        files,
    );
    let screened = screening.screen(request.clone()).await.unwrap();
    let played = || std::mem::take(&mut *spy.played.lock().unwrap());
    let before = scene.saved().await;
    let turn = scene.id(3);

    let heard = auditions.audition(&screened, &turn).await.unwrap();
    assert_eq!(played(), [(scene.seed.track.clone(), 180_000, 4_000)]);
    assert_eq!(heard.segment_id(), turn);
    assert_eq!(
        (heard.interval().start_ms, heard.interval().duration_ms),
        (180_000, 4_000)
    );
    assert_eq!(heard.request(), &request);
    assert_eq!(heard.source(), screened.source());
    assert_eq!(heard.review_revision(), screened.review().review_revision);

    // Hearing is not confirming; confirmed input is what guarded teaching accepts.
    assert!(matches!(
        auditions.confirmed_turn(&heard, false).await,
        Err(AuditionVoiceSampleError::ConfirmationRequired(_))
    ));
    let input = auditions.confirmed_turn(&heard, true).await.unwrap();
    assert_eq!(input.segment_id, turn);
    assert!(input.confirmed);
    // Teaching is held to the file that was heard, even where the library
    // retained nothing about it.
    let playback = jesinia_application::PlaybackService::new(store.clone(), spy.clone());
    let teaching = speaker(&scene.library);
    teaching
        .audition_teach_turn(input.clone(), &playback)
        .await
        .unwrap();
    assert_eq!(played(), [(scene.seed.track.clone(), 180_000, 4_000)]);
    let original = std::fs::read(&scene.seed.path).unwrap();
    write_audio(&scene.seed.path, &[0..4, 181..184]);
    assert!(matches!(
        teaching.audition_teach_turn(input.clone(), &playback).await,
        Err(jesinia_application::speakers::TeachSpeakerTurnError::Conflict(_))
    ));
    assert!(matches!(
        teaching.teach_turn(input).await,
        Err(jesinia_application::speakers::TeachSpeakerTurnError::Conflict(_))
    ));
    assert!(played().is_empty());
    std::fs::write(&scene.seed.path, &original).unwrap();
    // A restored file has a new modification time, so it is measured again.
    let screened = screening.screen(request.clone()).await.unwrap();
    let heard = auditions.audition(&screened, &turn).await.unwrap();
    played();

    // Another turn, source, person or interval plays nothing.
    for wrong in [scene.id(1), scene.id(4), "no-such-turn".into()] {
        assert!(matches!(
            auditions.audition(&screened, &wrong).await,
            Err(AuditionVoiceSampleError::NotFound(_))
        ));
    }
    // Records alone would offer the silent turn; screening doesn't.
    let unscreened = VoiceSampleService::new(store.clone(), store.clone(), store.clone())
        .select(request.clone())
        .await
        .unwrap();
    let silent = scene.id(4);
    let offers = |review: &VoiceSampleReview| review.samples.iter().any(|s| s.segment_id == silent);
    assert_eq!(
        unscreened.review_revision,
        screened.review().review_revision
    );
    assert!(offers(&unscreened));
    assert!(!offers(screened.review()));
    // Another person has no screened review of this label.
    let other = SelectVoiceSamplesInput {
        profile_id: scene.other.id.clone(),
        ..request.clone()
    };
    assert!(matches!(
        screening.screen(other).await,
        Err(ScreenVoiceSamplesError::Selection(_))
    ));
    assert!(played().is_empty());

    // Failed playback and a file changed mid-play yield no audition.
    spy.fail.store(true, Ordering::SeqCst);
    assert!(matches!(
        auditions.audition(&screened, &turn).await,
        Err(AuditionVoiceSampleError::Capability(_))
    ));
    spy.fail.store(false, Ordering::SeqCst);
    let audio = std::fs::read(&scene.seed.path).unwrap();
    *spy.append.lock().unwrap() = Some(scene.seed.path.clone());
    assert!(matches!(
        auditions.audition(&screened, &turn).await,
        Err(AuditionVoiceSampleError::Conflict(_))
    ));
    assert_eq!(played().len(), 2);
    assert!(auditions.confirmed_turn(&heard, true).await.is_err());
    std::fs::write(&scene.seed.path, &audio).unwrap();
    // The same bytes, rewritten, are no longer the measured file.
    let screened = screening.screen(request.clone()).await.unwrap();

    // Ownership lasts as long as playback, and cancelling ends both.
    let probe = Arc::new(Probe::default());
    *spy.hold.lock().unwrap() = Some(probe.clone());
    let exclusive = async || {
        ownership
            .try_acquire(&scene.seed.id, RecordingWorkAccess::Exclusive)
            .await
            .unwrap()
    };
    let waiter = tokio::spawn({
        let (auditions, screened, turn) = (auditions.clone(), screened.clone(), turn.clone());
        async move { auditions.audition(&screened, &turn).await }
    });
    probe.entered.notified().await;
    assert!(exclusive().await.is_none());
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    assert!(exclusive().await.is_some());
    *spy.hold.lock().unwrap() = None;
    played();
    let heard = auditions.audition(&screened, &turn).await.unwrap();

    // A saved example over the same audio makes the sample stale.
    scene
        .library
        .store
        .enroll(&jesinia_domain::VoiceExample {
            id: "synthetic-example".into(),
            profile_id: scene.other.id.clone(),
            recording_id: scene.seed.id.clone(),
            track_id: scene.seed.track.clone(),
            start_ms: 181_000,
            end_ms: 185_000,
            model: "synthetic".into(),
            revision: "1".into(),
            capture_domain: "microphone".into(),
            vector: vec![1.],
            verified_at: "2026-01-02".into(),
        })
        .await
        .unwrap();
    played();
    assert!(matches!(
        auditions.audition(&screened, &turn).await,
        Err(AuditionVoiceSampleError::Conflict(_))
    ));
    assert!(matches!(
        auditions.confirmed_turn(&heard, true).await,
        Err(AuditionVoiceSampleError::Conflict(_))
    ));
    // So does another voice detected over it, or a changed assignment.
    assert!(
        scene
            .library
            .store
            .remove_example("synthetic-example")
            .await
            .unwrap()
    );
    let screened = screening.screen(request.clone()).await.unwrap();
    scene.edit(3, "unknown", None, None).await;
    assert!(matches!(
        auditions.audition(&screened, &turn).await,
        Err(AuditionVoiceSampleError::Conflict(_))
    ));
    std::fs::remove_file(&scene.seed.path).unwrap();
    assert!(auditions.audition(&screened, &turn).await.is_err());
    assert!(played().is_empty());

    let after = scene.saved().await;
    assert_eq!(after.1, 0, "no example was taught");
    assert_eq!(
        after.0.len(),
        before.0.len() + 1,
        "only the edit made above"
    );
}
