//! The People list always shows someone when anyone exists. Synthetic people
//! and voice vectors only; no audio is read and no model runs.
use super::transcript_review_checks::{bounds, click, context};
use super::*;
use crate::{
    AudioTrack, ImportBundle, Recording, shell, speaker_view::PersonForm,
    voice_examples::VoiceExamples,
};
use gpui::Focusable;
use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use jesinia_application::{
    LibraryWrites,
    speakers::{EnrollmentCandidate, SpeakerQueries, SpeakerWrites, VoiceExampleSummary},
};
use jesinia_domain::{SpeakerProfile, TrackKind, VoiceExample};

const RECORDING: &str = "people-recording";
const TRACK: &str = "people-track";

struct Fixture {
    cx: TestAppContext,
    view: Entity<Workbench>,
    visual: VisualTestContext,
    store: SqliteStore,
    runtime: Arc<tokio::runtime::Runtime>,
    _root: tempfile::TempDir,
}

fn person(name: &str) -> SpeakerProfile {
    SpeakerProfile {
        id: format!("person-{name}"),
        name: format!("Synthetic {name}"),
        created_at: "2026-01-01".into(),
    }
}

fn example(name: &str) -> VoiceExample {
    VoiceExample {
        id: format!("example-{name}"),
        profile_id: format!("person-{name}"),
        recording_id: RECORDING.into(),
        track_id: TRACK.into(),
        start_ms: 0,
        end_ms: 1000,
        model: "synthetic".into(),
        revision: "1".into(),
        capture_domain: "microphone".into(),
        vector: vec![1.0, 0.0],
        verified_at: "2026-01-01".into(),
    }
}

/// People are stored before launch, each with one verified example.
fn open(names: &[&str]) -> Fixture {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store
            .import(&ImportBundle {
                recording: Recording {
                    id: RECORDING.into(),
                    source_key: "fixture:people".into(),
                    source_kind: "meeting".into(),
                    source_title: "Synthetic".into(),
                    title_override: None,
                    generated_title: None,
                    created_at: "2026-01-01".into(),
                    duration_ms: Some(1000),
                    metadata: serde_json::json!({}),
                },
                tracks: vec![AudioTrack {
                    id: TRACK.into(),
                    recording_id: RECORDING.into(),
                    kind: TrackKind::Microphone,
                    path: root.join("fixture.wav").display().to_string(),
                    start_offset_ms: Some(0),
                    sample_rate: Some(16000),
                    duration_ms: Some(1000),
                    available: true,
                    size_bytes: None,
                    modified_unix_ms: None,
                    provenance: serde_json::json!({}),
                }],
                segments: vec![],
                original: serde_json::json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
        for name in names {
            store.create_profile(&person(name)).await.unwrap();
            store.enroll(&example(name)).await.unwrap();
        }
        store
    });
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap();
    let (_events, launch) = prepare_desktop(
        root.to_path_buf(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        bridge.into(),
        None,
        false,
    )
    .unwrap();
    let cx = context();
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(size(px(1100.), px(760.)));
    Fixture {
        cx,
        view,
        visual,
        store,
        runtime,
        _root: fixture,
    }
}

impl Fixture {
    fn settle(&self) {
        until(&self.cx, |_| {
            !self.cx.update(|cx| self.view.read(cx).busy())
        });
    }

    fn update(&mut self, change: impl FnOnce(&mut Workbench, &mut gpui::Context<Workbench>)) {
        let view = self.view.clone();
        self.visual.update(|_, cx| view.update(cx, change));
    }

    fn go(&mut self, area: Area) {
        self.update(|view, cx| view.navigate(area, cx));
        self.settle();
    }

    /// The selected person and the owners of the examples on screen.
    fn shown(&self) -> (Option<String>, Vec<String>) {
        self.cx.update(|cx| {
            let view = self.view.read(cx);
            (
                view.selected_profile.clone(),
                view.examples.iter().map(|e| e.id.clone()).collect(),
            )
        })
    }

    fn delete_selected(&mut self) {
        self.update(|view, cx| {
            let id = view.selected_profile.clone().unwrap();
            view.confirm_action = Some(shell::ConfirmAction::DeleteProfile(id));
            cx.notify();
        });
        click(&mut self.visual, "confirm-delete");
        self.settle();
    }

    fn stored_examples(&self) -> usize {
        self.runtime
            .block_on(self.store.examples(None))
            .unwrap()
            .len()
    }
}

fn showing(name: &str) -> (Option<String>, Vec<String>) {
    (
        Some(format!("person-{name}")),
        vec![format!("example-{name}")],
    )
}

#[test]
fn a_single_person_is_selected_on_first_load() {
    let mut app = open(&["a"]);
    assert_eq!(app.shown().0, Some("person-a".into()));
    app.go(Area::Speakers);
    assert_eq!(app.shown(), showing("a"));
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(view.replacement_profile, None, "no default identity");
        assert!(view.confirm_action.is_none());
    });
    assert_eq!(app.stored_examples(), 1);
}

#[test]
fn selection_survives_refresh_and_reopening_and_moves_only_on_removal() {
    let mut app = open(&["a", "b", "c"]);
    app.go(Area::Speakers);
    assert_eq!(app.shown(), showing("a"));
    click(&mut app.visual, "person-row-1");
    app.settle();
    assert_eq!(app.shown(), showing("b"));

    app.update(|view, cx| view.refresh_profiles(cx));
    app.settle();
    assert_eq!(app.shown(), showing("b"));
    app.go(Area::Library);
    app.go(Area::Speakers);
    assert_eq!(app.shown(), showing("b"));
    assert_eq!(app.stored_examples(), 3, "browsing changes nothing");

    // Removed elsewhere, so the next refresh has to move on.
    app.runtime
        .block_on(app.store.delete_profile("person-b"))
        .unwrap();
    app.update(|view, cx| view.refresh_profiles(cx));
    app.settle();
    assert_eq!(app.shown(), showing("a"));

    // Deleting through the confirmation removes that person alone.
    app.delete_selected();
    assert_eq!(app.shown(), showing("c"));
    assert_eq!(app.stored_examples(), 1);
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert!(view.speaker_list_only);
        assert_eq!(view.replacement_profile, None);
    });
}

#[test]
fn empty_onboarding_stays_empty_until_someone_is_added_and_after_removal() {
    let mut app = open(&[]);
    app.go(Area::Speakers);
    assert_eq!(app.shown(), (None, vec![]));

    let view = app.view.clone();
    app.visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.edit_person(PersonForm::Add, window, cx);
            view.person_name
                .update(cx, |input, cx| input.set_value("Synthetic d", window, cx));
            view.save_person(cx);
        })
    });
    app.settle();
    let added = app.cx.update(|cx| app.view.read(cx).profiles[0].id.clone());
    assert_eq!(app.shown(), (Some(added), vec![]));

    app.delete_selected();
    assert_eq!(app.shown(), (None, vec![]));
    app.go(Area::Library);
    app.go(Area::Speakers);
    assert_eq!(app.shown(), (None, vec![]));
    app.cx
        .update(|cx| assert!(app.view.read(cx).profiles.is_empty()));
    assert_eq!(app.stored_examples(), 0);
}

#[test]
fn late_responses_cannot_replace_a_newer_selection_or_list() {
    let mut app = open(&["a", "b"]);
    app.go(Area::Speakers);
    let (old_examples, old_profiles) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (view.examples_generation, view.profiles_generation)
    });
    let (release_list, list_gate) = tokio::sync::oneshot::channel::<()>();
    let (release_examples, examples_gate) = tokio::sync::oneshot::channel::<()>();

    // Older reads: a list with a since-removed person, and examples for person a.
    app.update(|view, cx| {
        view.task(
            "Late people",
            async move {
                list_gate.await?;
                Ok(Update::Profiles(
                    old_profiles,
                    vec![person("removed"), person("a")],
                ))
            },
            cx,
        );
        view.task(
            "Late examples",
            async move {
                examples_gate.await?;
                let late = VoiceExamples {
                    examples: vec![VoiceExampleSummary::from(example("late"))],
                    recordings: Default::default(),
                };
                Ok(Update::Examples(old_examples, "person-a".into(), late))
            },
            cx,
        );
    });

    // Switching people clears the old examples before anything loads.
    click(&mut app.visual, "person-row-1");
    assert_eq!(app.shown().0, Some("person-b".into()));
    assert!(!app.shown().1.contains(&"example-a".into()));
    click(&mut app.visual, "person-row-0");
    app.update(|view, cx| view.refresh_profiles(cx));
    let settled_except = |app: &Fixture, late: usize| {
        until(&app.cx, |_| {
            app.shown() == showing("a") && app.cx.update(|cx| app.view.read(cx).pending == late)
        })
    };
    settled_except(&app, 2);

    release_list.send(()).unwrap();
    settled_except(&app, 1);
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        let ids: Vec<_> = view.profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["person-a", "person-b"]);
    });

    release_examples.send(()).unwrap();
    app.settle();
    assert_eq!(app.shown(), showing("a"));
    assert_eq!(app.stored_examples(), 2);
}

impl Fixture {
    fn rendered(&mut self, selector: &'static str) -> bool {
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
        self.visual.debug_bounds(selector).is_some()
    }

    fn narrow(&mut self) {
        self.visual.simulate_resize(size(px(640.), px(900.)));
    }

    fn clip(&self) -> (bool, String, String) {
        self.cx.update(|cx| {
            let view = self.view.read(cx);
            (
                view.voice_clip_stale,
                view.start.read(cx).value().to_string(),
                view.end.read(cx).value().to_string(),
            )
        })
    }
}

#[test]
fn a_narrow_window_opens_the_sole_person_until_the_user_goes_back() {
    let mut app = open(&["a"]);
    app.narrow();
    app.go(Area::Speakers);
    assert!(app.rendered("back-to-people"), "detail is showing");
    assert!(!app.rendered("person-row-0"));

    click(&mut app.visual, "back-to-people");
    assert!(app.rendered("person-row-0"));
    app.update(|view, cx| view.refresh_profiles(cx));
    app.settle();
    app.go(Area::Library);
    app.go(Area::Speakers);
    assert!(app.rendered("person-row-0"), "Back survives a refresh");
    assert!(!app.rendered("back-to-people"));
    click(&mut app.visual, "add-person");
    app.cx
        .update(|cx| assert!(app.view.read(cx).person_form.is_some()));
}

#[test]
fn a_clip_prepared_for_a_removed_person_needs_a_fresh_choice() {
    let mut app = open(&["a", "b", "c", "d"]);
    app.visual.simulate_resize(size(px(1100.), px(1400.)));
    app.update(|view, cx| view.open_recording(RECORDING.into(), cx));
    app.settle();
    app.go(Area::Speakers);
    app.update(|view, cx| {
        view.selected_track = Some(TRACK.into());
        view.candidates = vec![EnrollmentCandidate {
            id: "candidate".into(),
            recording_id: RECORDING.into(),
            run_id: "run".into(),
            note: String::new(),
            track_id: TRACK.into(),
            anonymous_speaker: "SPEAKER_00".into(),
            local_start_ms: 0,
            local_end_ms: 1000,
        }];
        cx.notify();
    });
    let view = app.view.clone();
    let type_end = |app: &mut Fixture| {
        app.visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            view.read(cx).end.focus_handle(cx).focus(window, cx);
        });
        app.visual.simulate_input("1");
    };
    type_end(&mut app);
    let draft = app.clip();
    assert!(!draft.0);

    // Refreshing the same person leaves the draft alone.
    app.update(|view, cx| view.refresh_profiles(cx));
    app.settle();
    assert_eq!(app.clip(), draft);

    app.delete_selected();
    assert_eq!(app.shown(), showing("b"));
    assert_eq!(app.clip(), (true, draft.1.clone(), draft.2.clone()));
    let examples = app.stored_examples();
    click(&mut app.visual, "enroll");
    app.settle();
    app.cx
        .update(|cx| assert_eq!(app.view.read(cx).last_error, None));
    assert_eq!(app.stored_examples(), examples);
    // Choosing another person does not make the old draft theirs.
    click(&mut app.visual, "person-row-1");
    app.settle();
    assert!(app.clip().0);
    app.cx.update(|cx| {
        assert_eq!(
            app.view.read(cx).replacement_profile,
            Some("person-c".into())
        )
    });

    click(&mut app.visual, "candidate-0");
    assert!(!app.clip().0);
    // The click now reaches enrollment, which stops at the absent voice model.
    click(&mut app.visual, "enroll");
    app.settle();
    app.cx
        .update(|cx| assert!(app.view.read(cx).last_error.is_some()));
    assert_eq!(app.stored_examples(), examples);

    app.delete_selected();
    assert!(app.clip().0);
    type_end(&mut app);
    assert!(!app.clip().0);
}

const LONG_TITLE: &str = "Synthetic planning review with a deliberately long title that has to \
    wrap inside a narrow People column without pushing the clip actions out of the window";

fn add_recording(app: &Fixture, id: &str, title: &str, created_at: &str) {
    let track = |kind: TrackKind, name: &str| AudioTrack {
        id: format!("{id}-{name}"),
        recording_id: id.into(),
        kind,
        path: format!("/nonexistent/{id}-{name}.wav"),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(7_200_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    app.runtime
        .block_on(app.store.import(&ImportBundle {
            recording: Recording {
                id: id.into(),
                source_key: format!("fixture:{id}"),
                source_kind: "meeting".into(),
                source_title: "Synthetic".into(),
                title_override: Some(title.into()),
                generated_title: None,
                created_at: created_at.into(),
                duration_ms: Some(7_200_000),
                metadata: serde_json::json!({}),
            },
            tracks: vec![
                track(TrackKind::Microphone, "microphone"),
                track(TrackKind::System, "system"),
            ],
            segments: vec![],
            original: serde_json::json!({}),
            warnings: vec![],
        }))
        .unwrap();
}

fn add_clip(app: &Fixture, id: &str, recording: &str, source: &str, start_ms: i64, end_ms: i64) {
    app.runtime
        .block_on(app.store.enroll(&VoiceExample {
            id: id.into(),
            recording_id: recording.into(),
            track_id: format!("{recording}-{source}"),
            start_ms,
            end_ms,
            capture_domain: source.into(),
            ..example("a")
        }))
        .unwrap();
}

#[test]
fn grouped_clips_keep_their_own_recording_source_and_times_in_a_narrow_window() {
    let mut app = open(&["a"]);
    // Two recordings share a title; the fixture's own recording is the oldest.
    add_recording(&app, "newer", LONG_TITLE, "2026-03-02T10:00:00Z");
    add_recording(&app, "older", LONG_TITLE, "2026-02-01T10:00:00Z");
    add_clip(&app, "newer-late", "newer", "system", 3_723_040, 3_753_000);
    add_clip(&app, "newer-early", "newer", "microphone", 250, 400);
    add_clip(&app, "older-only", "older", "system", 1_000, 2_500);
    app.visual.simulate_resize(size(px(640.), px(1600.)));
    app.go(Area::Speakers);

    let titles = |app: &Fixture| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            let mut ids: Vec<_> = view.example_recordings.keys().cloned().collect();
            ids.sort();
            (ids, view.example_recordings["newer"].title_override.clone())
        })
    };
    assert_eq!(
        titles(&app),
        (
            vec!["newer".into(), "older".into(), RECORDING.into()],
            Some(LONG_TITLE.into())
        )
    );
    for selector in ["example-group-0", "example-group-1", "example-group-2"] {
        assert!(app.rendered(selector), "{selector}");
    }
    assert!(!app.rendered("example-group-3"), "grouped by recording ID");
    let width = app.visual.update(|window, _| window.viewport_size().width);
    for selector in ["example-group-0", "example-play-0", "example-remove-3"] {
        let rect = bounds(&mut app.visual, selector);
        assert!(rect.right() <= width, "{selector}: {rect:?}");
    }

    let title = bounds(&mut app.visual, "example-group-0");
    assert!(
        title.size.height > px(30.),
        "the long title wraps: {title:?}"
    );

    // Display order: newer by time, then older, then the fixture recording.
    for selector in ["example-play-0", "example-play-1", "example-play-2"] {
        click(&mut app.visual, selector);
    }
    app.cx.update(|cx| {
        let plays: Vec<_> = app
            .view
            .read(cx)
            .example_plays
            .iter()
            .map(|p| (p.track_id.clone(), p.start_ms, p.duration_ms))
            .collect();
        assert_eq!(
            plays,
            [
                ("newer-microphone".into(), 250, 150),
                ("newer-system".into(), 3_723_040, 29_960),
                ("older-system".into(), 1_000, 1_500),
            ]
        );
    });

    click(&mut app.visual, "example-remove-2");
    app.cx.update(|cx| {
        assert!(matches!(
            &app.view.read(cx).confirm_action,
            Some(shell::ConfirmAction::RemoveExample { id, profile })
                if id == "older-only" && profile == "person-a"
        ));
    });
    assert_eq!(app.stored_examples(), 4, "asking removes nothing");
    click(&mut app.visual, "confirm-delete");
    app.settle();
    assert_eq!(app.stored_examples(), 3);
    assert!(!app.rendered("example-group-2"));

    app.runtime
        .block_on(app.store.rename("newer", "Renamed synthetic review"))
        .unwrap();
    app.go(Area::Library);
    app.go(Area::Speakers);
    assert_eq!(titles(&app).1, Some("Renamed synthetic review".into()));

    // The rebuild action names the exact example it was drawn for.
    app.update(|view, cx| {
        let mut model = view.model_list[0].clone();
        model.id = jesinia_application::speakers::REDIMNET2_B2.into();
        model.verified = true;
        model.detail = serde_json::json!({"selected_for_embeddings": true});
        view.model_list = vec![model];
        cx.notify();
    });
    app.runtime
        .block_on(app.store.remove_example("newer-late"))
        .unwrap();
    click(&mut app.visual, "example-rebuild-1");
    app.settle();
    app.cx.update(|cx| {
        let error = app.view.read(cx).last_error.clone().unwrap();
        assert!(error.contains("newer-late"), "{error}");
    });
}

#[test]
fn a_clip_without_its_recording_cannot_play() {
    let mut app = open(&["a"]);
    app.go(Area::Speakers);
    app.update(|view, cx| {
        view.example_recordings.clear();
        cx.notify();
    });
    click(&mut app.visual, "example-play-0");
    app.cx
        .update(|cx| assert!(app.view.read(cx).example_plays.is_empty()));
}
