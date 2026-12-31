//! The People list always shows someone when anyone exists. Synthetic people
//! and voice vectors only; no audio is read and no model runs.
use super::transcript_review_checks::{click, context};
use super::*;
use crate::{AudioTrack, ImportBundle, Recording, shell, speaker_view::PersonForm};
use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use jesinia_application::{
    LibraryWrites,
    speakers::{SpeakerQueries, SpeakerWrites, VoiceExampleSummary},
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
                let late = vec![VoiceExampleSummary::from(example("late"))];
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
