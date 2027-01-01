//! The People list always shows someone when anyone exists. Synthetic people
//! and voice vectors only; no audio is read and no model runs.
use super::transcript_review_checks::{bounds, click, context, press};
use super::*;
use crate::{
    AudioTrack, ImportBundle, Recording, library::RecordingTab, shell, speaker_view::PersonForm,
    voice_examples::VoiceExamples,
};
use gpui::Focusable;
use gpui::{Entity, TestAppContext, VisualTestContext, px, size};
use jesinia_application::{
    LibraryQueries, LibraryWrites,
    speakers::{EnrollmentCandidate, SpeakerQueries, SpeakerWrites, VoiceExampleSummary},
};
use jesinia_domain::{SpeakerProfile, TrackKind, TranscriptSegment, VoiceExample};

const RECORDING: &str = "people-recording";
const TRACK: &str = "people-track";

struct Fixture {
    cx: TestAppContext,
    view: Entity<Workbench>,
    visual: VisualTestContext,
    /// Declared after the handles above, so it releases once they are gone.
    _release: ReleaseOnDrop,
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
    let _release = release_on_drop(&cx);
    Fixture {
        cx,
        view,
        visual,
        _release,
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
    fn expand(&mut self, toggles: &[&'static str]) {
        for toggle in toggles {
            click(&mut self.visual, toggle);
        }
    }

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
    assert!(!app.rendered("example-play-0"), "clips start folded");
    app.expand(&["example-toggle-0", "example-toggle-1", "example-toggle-2"]);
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
            .test_plays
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
        .update(|cx| assert!(app.view.read(cx).test_plays.is_empty()));
    app.show("example-show-0");
    assert_eq!(app.note(), None, "the button is off");
}

const OFFSET: i64 = 10_000;

fn line(recording: &str, source: &str, ordinal: usize, start: i64) -> TranscriptSegment {
    TranscriptSegment {
        id: format!("{recording}-{source}-{ordinal}"),
        recording_id: recording.into(),
        run_id: format!("import:{recording}"),
        track_id: Some(format!("{recording}-{source}")),
        ordinal,
        start_ms: Some(start),
        end_ms: Some(start + 1_000),
        text: format!("Synthetic {source} line {ordinal}"),
        speaker_claim: None,
        evidence: serde_json::json!({}),
    }
}

/// Forty microphone lines a second apart from zero, system speech over the same
/// times, and a microphone source that starts ten seconds into the recording.
fn add_transcribed(app: &Fixture, id: &str) {
    let track = |kind: TrackKind, name: &str, offset: Option<i64>| AudioTrack {
        id: format!("{id}-{name}"),
        recording_id: id.into(),
        kind,
        path: format!("/nonexistent/{id}-{name}.wav"),
        start_offset_ms: offset,
        sample_rate: Some(16000),
        duration_ms: Some(120_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    let segments = (0..40)
        .flat_map(|n| {
            [
                line(id, "microphone", n, n as i64 * 1_000),
                line(id, "system", n, n as i64 * 1_000),
            ]
        })
        .collect();
    app.runtime
        .block_on(app.store.import(&ImportBundle {
            recording: Recording {
                id: id.into(),
                source_key: format!("fixture:{id}"),
                source_kind: "meeting".into(),
                source_title: "Synthetic".into(),
                title_override: Some(format!("Synthetic {id}")),
                generated_title: None,
                created_at: "2026-03-01T10:00:00Z".into(),
                duration_ms: Some(120_000),
                metadata: serde_json::json!({}),
            },
            tracks: vec![
                track(TrackKind::Microphone, "microphone", Some(OFFSET)),
                track(TrackKind::System, "system", Some(0)),
                track(TrackKind::File, "unaligned", None),
            ],
            segments,
            original: serde_json::json!({}),
            warnings: vec![],
        }))
        .unwrap();
}

impl Fixture {
    /// The line marked in the reader, once it is drawn inside the reader.
    fn revealed(&mut self) -> String {
        let (id, index) = self.cx.update(|cx| {
            let view = self.view.read(cx);
            assert!(view.area == Area::Library);
            assert!(view.recording_tab == RecordingTab::Transcript);
            assert!(!view.library_list_only);
            let id = view.revealed_segment.clone().expect("a revealed line");
            let segments = &view.detail.as_ref().unwrap().segments;
            let index = segments.iter().position(|s| s.id == id).unwrap();
            (id, index)
        });
        let selector: &'static str = Box::leak(format!("current-segment-{index}").into());
        let row = bounds(&mut self.visual, selector);
        let body = bounds(&mut self.visual, "current-reader-body");
        assert!(
            row.top() >= body.top() && row.top() < body.bottom(),
            "{id} at {row:?} is outside {body:?}"
        );
        id
    }

    fn note(&self) -> Option<String> {
        self.cx.update(|cx| {
            let note = self.view.read(cx).example_jump_note.clone();
            note.map(|(_, note)| note)
        })
    }

    fn show(&mut self, selector: &'static str) {
        click(&mut self.visual, selector);
        self.settle();
    }
}

#[test]
fn an_example_reveals_its_own_source_line_after_the_source_offset() {
    let mut app = open(&["a"]);
    add_transcribed(&app, "long");
    // Twenty seconds into a source that started at ten: the line at thirty.
    add_clip(&app, "target", "long", "microphone", 20_000, 20_900);
    app.visual.simulate_resize(size(px(640.), px(700.)));
    app.go(Area::Speakers);
    app.expand(&["example-toggle-0"]);
    app.show("example-show-0");
    assert_eq!(app.revealed(), "long-microphone-30");
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert!(view.playing_source.is_none(), "nothing plays");
        assert!(view.test_plays.is_empty());
        assert!(view.confirm_action.is_none());
    });
    assert_eq!(app.stored_examples(), 2);

    // Already open, hidden by a search, with an edit in progress.
    let view = app.view.clone();
    app.visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.transcript_find
                .update(cx, |input, cx| input.set_value("system line 3", window, cx));
            view.transcript_query = "system line 3".into();
            view.refresh_reader_matches();
            view.editing_segment = Some("long-system-3".into());
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved words", window, cx));
        })
    });
    app.go(Area::Speakers);
    app.show("example-show-0");
    assert_eq!(app.revealed(), "long-microphone-30");
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert!(view.transcript_query.is_empty());
        assert_eq!(view.editing_segment.as_deref(), Some("long-system-3"));
        assert_eq!(view.edit_text.read(cx).value().as_ref(), "Unsaved words");
    });
}

#[test]
fn another_recording_never_discards_an_open_edit_and_reasons_stay_on_people() {
    let mut app = open(&["a"]);
    add_transcribed(&app, "long");
    add_clip(&app, "past-end", "long", "microphone", 90_000, 90_900);
    add_clip(&app, "unaligned", "long", "unaligned", 1_000, 2_000);
    add_clip(&app, "target", "long", "system", 5_000, 5_900);
    app.visual.simulate_resize(size(px(640.), px(1400.)));
    app.go(Area::Speakers);
    app.expand(&["example-toggle-0", "example-toggle-1"]);

    // Clips in time order, then the fixture's clip from a recording without text.
    for (selector, expected) in [
        ("example-show-0", "isn’t lined up"),
        ("example-show-2", "overlaps its time"),
        ("example-show-3", "no transcript"),
    ] {
        app.show(selector);
        let note = app.note().expect(selector);
        assert!(note.contains(expected), "{note}");
        app.cx
            .update(|cx| assert!(app.view.read(cx).area == Area::Speakers));
    }
    assert!(app.rendered("example-note-3"));

    app.update(|view, cx| view.open_recording(RECORDING.into(), cx));
    app.settle();
    app.update(|view, cx| {
        view.editing_segment = Some("draft".into());
        view.navigate(Area::Speakers, cx);
    });
    app.settle();
    app.show("example-show-1");
    assert!(app.note().unwrap().contains("An edit is still open"));
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(view.requested_recording.as_deref(), Some(RECORDING));
        assert_eq!(view.editing_segment.as_deref(), Some("draft"));
    });
    app.update(|view, _| view.editing_segment = None);
    app.show("example-show-1");
    assert_eq!(app.revealed(), "long-system-5");
}

#[test]
fn a_late_transcript_does_not_pull_the_user_away() {
    let mut app = open(&["a", "b"]);
    add_transcribed(&app, "long");
    add_clip(&app, "target", "long", "microphone", 1_000, 1_900);
    app.visual.simulate_resize(size(px(1100.), px(900.)));
    app.go(Area::Speakers);

    // Each change is made in the same update as the request, so the transcript
    // always arrives after it.
    type Change = fn(&mut Workbench, &mut gpui::Context<Workbench>);
    let changes: [Change; 5] = [
        |view, _| view.select_person(Some("person-b".into())),
        |view, cx| view.navigate(Area::Dictation, cx),
        |view, _| view.speaker_mode = crate::SpeakerMode::Clusters,
        |view, _| view.examples.clear(),
        |view, _| {
            view.confirm_action = Some(shell::ConfirmAction::DeleteProfile("person-a".into()))
        },
    ];
    for change in changes {
        app.update(|view, cx| {
            view.speaker_mode = crate::SpeakerMode::Profiles;
            view.confirm_action = None;
            view.select_person(Some("person-a".into()));
            view.navigate(Area::Speakers, cx);
        });
        app.settle();
        let example = app.cx.update(|cx| {
            let view = app.view.read(cx);
            view.examples.iter().find(|e| e.id == "target").cloned()
        });
        app.update(|view, cx| {
            view.show_example_in_transcript(example.unwrap(), cx);
            change(view, cx);
        });
        app.settle();
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            assert!(view.area != Area::Library);
            assert_eq!(view.requested_recording, None);
            assert_eq!(view.revealed_segment, None);
            assert_eq!(view.example_jump_note, None);
        });
    }
}

#[test]
fn a_transcript_refreshed_while_one_is_loading_is_not_replaced_by_the_older_one() {
    let mut app = open(&["a"]);
    add_transcribed(&app, "long");
    add_clip(&app, "target", "long", "microphone", 1_000, 1_900);
    app.visual.simulate_resize(size(px(1100.), px(900.)));
    app.update(|view, cx| view.open_recording("long".into(), cx));
    app.settle();
    app.go(Area::Speakers);
    let example = app.cx.update(|cx| {
        let view = app.view.read(cx);
        view.examples.iter().find(|e| e.id == "target").cloned()
    });
    let example = example.unwrap();
    let mut newer = app
        .runtime
        .block_on(app.store.detail("long"))
        .unwrap()
        .unwrap();
    newer.segments.clear();
    app.update(|view, cx| {
        view.show_example_in_transcript(example, cx);
        view.receive_detail(crate::reader::Document::new(newer));
    });
    app.settle();
    assert!(app.note().unwrap().contains("no transcript"));
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert!(view.area == Area::Speakers);
        assert!(view.detail.as_ref().unwrap().segments.is_empty());
    });
}

fn set_field(
    app: &mut Fixture,
    field: fn(&Workbench) -> &Entity<gpui_base::input::InputState>,
    value: &'static str,
) {
    let view = app.view.clone();
    app.visual.update(|window, cx| {
        let input = field(view.read(cx)).clone();
        input.update(cx, |input, cx| input.set_value(value, window, cx));
    });
}

impl Fixture {
    fn played(&self) -> Vec<(String, i64, i64)> {
        self.cx.update(|cx| {
            let plays = self.view.read(cx).test_plays.iter();
            plays
                .map(|p| (p.track_id.clone(), p.start_ms, p.duration_ms))
                .collect()
        })
    }

    fn status(&self) -> String {
        self.cx.update(|cx| self.view.read(cx).status.clone())
    }
}

#[test]
fn suggested_and_typed_clock_times_reach_playback_to_the_millisecond() {
    let mut app = open(&["a"]);
    app.visual.simulate_resize(size(px(640.), px(1400.)));
    app.update(|view, cx| view.open_recording(RECORDING.into(), cx));
    app.settle();
    app.go(Area::Speakers);
    app.update(|view, cx| {
        view.selected_track = Some(TRACK.into());
        view.candidates = vec![EnrollmentCandidate {
            id: "candidate".into(),
            recording_id: RECORDING.into(),
            run_id: "run".into(),
            track_id: TRACK.into(),
            anonymous_speaker: "SPEAKER_00".into(),
            local_start_ms: 3_599_999,
            local_end_ms: 3_603_250,
            note: String::new(),
        }];
        cx.notify();
    });
    click(&mut app.visual, "candidate-0");
    let clip = app.clip();
    assert_eq!(
        (clip.1.as_str(), clip.2.as_str()),
        ("59:59.999", "1:00:03.25")
    );
    click(&mut app.visual, "play-enrollment");
    assert_eq!(app.played(), [(TRACK.into(), 3_599_999, 3_251)]);
    let width = app.visual.update(|window, _| window.viewport_size().width);
    for selector in ["candidate-0", "play-enrollment"] {
        let rect = bounds(&mut app.visual, selector);
        assert!(rect.right() <= width, "{selector}: {rect:?}");
    }

    // A plain number still means seconds in these fields.
    set_field(&mut app, |view| &view.start, "90.25");
    set_field(&mut app, |view| &view.end, "1:31");
    click(&mut app.visual, "play-enrollment");
    assert_eq!(app.played()[1], (TRACK.into(), 90_250, 750));
    for (start, end) in [("1:60", "2:00"), ("0:10", "0:10"), ("0:00", "0:30.001")] {
        set_field(&mut app, |view| &view.start, start);
        set_field(&mut app, |view| &view.end, end);
        click(&mut app.visual, "play-enrollment");
    }
    assert_eq!(
        app.played().len(),
        2,
        "invalid and oversized clips do not play"
    );

    // The Library's clip fields share the format and stay colon-only.
    app.go(Area::Library);
    app.update(|view, cx| {
        view.library_list_only = false;
        view.recording_tab = RecordingTab::Audio;
        view.selected_track = Some(TRACK.into());
        view.show_clip = true;
        cx.notify();
    });
    assert_eq!(
        bounds(&mut app.visual, "source-card-people-track")
            .size
            .width,
        bounds(&mut app.visual, "source-player").size.width,
    );
    set_field(&mut app, |view| &view.clip_start, "0:00.25");
    set_field(&mut app, |view| &view.clip_end, "0:00.9");
    click(&mut app.visual, "play-interval");
    assert_eq!(app.played()[2], (TRACK.into(), 250, 650));
    set_field(&mut app, |view| &view.clip_start, "0");
    click(&mut app.visual, "play-interval");
    assert_eq!(app.played().len(), 3);
    assert!(app.status().contains("m:ss"), "{}", app.status());
}

#[test]
fn a_cluster_split_takes_clock_time_and_never_reads_bare_milliseconds() {
    use jesinia_application::cluster_edits::{ClusterEdit, ClusterReview, ClusterSummary};
    let mut app = open(&["a"]);
    app.visual.simulate_resize(size(px(640.), px(1400.)));
    app.update(|view, cx| view.open_recording(RECORDING.into(), cx));
    app.settle();
    app.go(Area::Speakers);
    app.update(|view, cx| {
        view.speaker_mode = crate::SpeakerMode::Clusters;
        view.selected_track = Some(TRACK.into());
        view.cluster_review = Some(ClusterReview {
            recording_id: RECORDING.into(),
            track_id: TRACK.into(),
            run_id: "missing-run".into(),
            model: "synthetic".into(),
            clusters: vec![ClusterSummary {
                id: "SPEAKER_00".into(),
                interval_count: 1,
                speech_ms: 1_500,
                start_ms: 0,
                end_ms: 3_700_000,
                preview: None,
            }],
            can_undo: false,
        });
        view.selected_clusters = vec!["SPEAKER_00".into()];
        cx.notify();
    });
    for refused in ["90000", "90.5", "1:60"] {
        set_field(&mut app, |view| &view.split_at, refused);
        click(&mut app.visual, "split-cluster");
        app.settle();
        assert!(app.status().contains("m:ss"), "{}", app.status());
    }
    app.cx
        .update(|cx| assert!(app.view.read(cx).test_cluster_edits.is_empty()));

    set_field(&mut app, |view| &view.split_at, "1:01:30.007");
    click(&mut app.visual, "split-cluster");
    app.settle();
    app.cx.update(|cx| {
        assert!(matches!(
            &app.view.read(cx).test_cluster_edits[..],
            [ClusterEdit::Split { speaker, at_ms: 3_690_007 }] if speaker == "SPEAKER_00"
        ));
    });
}

#[test]
fn audio_sources_wrap_to_the_reader_and_keep_the_selected_timeline_stable() {
    let mut app = open(&[]);
    app.go(Area::Library);
    app.visual.simulate_resize(size(px(1280.), px(1300.)));
    app.update(|view, cx| view.open_recording(RECORDING.into(), cx));
    app.settle();
    app.update(|view, cx| {
        let mut detail = (**view.detail.as_ref().unwrap()).clone();
        detail.recording.source_key = "parakeet:capture:synthetic".into();
        detail.recording.metadata = serde_json::json!({"capture": {
            "effectiveMicrophoneUID": "fixture",
            "effectiveMicrophoneName": "Long synthetic historical input ".repeat(8),
        }});
        detail.tracks[0].duration_ms = Some(3_600_250);
        let mut system = detail.tracks[0].clone();
        system.id = "layout-system".into();
        system.kind = TrackKind::System;
        system.duration_ms = Some(8_750);
        detail.tracks.push(system.clone());
        system.id = "layout-missing".into();
        system.kind = TrackKind::File;
        system.available = false;
        system.duration_ms = None;
        system.sample_rate = None;
        detail.tracks.push(system);
        view.detail = Some(jesinia_presentation::Document::new(detail));
        let mut model = view.model_list[0].clone();
        model.category = "asr".into();
        model.installed = true;
        model.verified = true;
        model.detail = serde_json::json!({"selected_for_meetings": true});
        view.model_list = vec![model];
        view.library_list_only = false;
        view.recording_tab = RecordingTab::Audio;
        view.selected_track = Some(TRACK.into());
        cx.notify();
    });
    let mic = bounds(&mut app.visual, "source-card-people-track");
    let system = bounds(&mut app.visual, "source-card-layout-system");
    assert_eq!(mic.top(), system.top());
    assert!(mic.right() < system.left());
    let transcribe = bounds(&mut app.visual, "transcribe-recording");
    let clip = bounds(&mut app.visual, "show-clip");
    let file = bounds(&mut app.visual, "audio-locations");
    assert_eq!(transcribe.center().y, clip.center().y);
    assert_eq!(clip.center().y, file.center().y);
    assert!(transcribe.right() < clip.left() && clip.right() < file.left());

    let timeline = bounds(&mut app.visual, "source-timeline");
    let player = bounds(&mut app.visual, "source-player");
    assert_eq!(timeline.size.width, player.size.width - px(16.));
    app.visual.simulate_click(
        gpui::point(timeline.right() - px(10.), timeline.center().y),
        gpui::Modifiers::none(),
    );
    let position = app
        .visual
        .update(|_, cx| app.view.read(cx).playback_position.read(cx).value().end());
    assert!(position > 950., "{position}");
    click(&mut app.visual, "audio-locations");
    assert_eq!(bounds(&mut app.visual, "audio-locations"), file);
    assert_eq!(bounds(&mut app.visual, "show-clip"), clip);
    assert_eq!(bounds(&mut app.visual, "source-timeline"), timeline);
    assert_eq!(
        app.visual
            .update(|_, cx| app.view.read(cx).playback_position.read(cx).value().end()),
        position
    );

    app.visual.simulate_resize(size(px(470.), px(1300.)));
    let mic = bounds(&mut app.visual, "source-card-people-track");
    let system = bounds(&mut app.visual, "source-card-layout-system");
    assert!(mic.bottom() < system.top());
    assert_eq!(mic.size.width, system.size.width);
    for selector in [
        "transcribe-recording",
        "show-clip",
        "audio-locations",
        "source-timeline",
    ] {
        let control = bounds(&mut app.visual, selector);
        assert!(
            control.left() >= mic.left() && control.right() <= mic.right(),
            "{selector}: {control:?}"
        );
    }

    click(&mut app.visual, "source-card-layout-system");
    click(&mut app.visual, "show-clip");
    set_field(&mut app, |view| &view.clip_start, "0:01.125");
    set_field(&mut app, |view| &view.clip_end, "0:02.375");
    click(&mut app.visual, "play-interval");
    assert_eq!(app.played(), [("layout-system".into(), 1125, 1250)]);

    click(&mut app.visual, "source-card-layout-missing");
    assert!(!app.rendered("source-timeline"));
    assert!(!app.rendered("show-clip"));
    assert!(app.rendered("audio-locations"));
    assert!(app.rendered("blocked:diarize-source"));
    app.cx.update(|cx| {
        assert_eq!(
            app.view.read(cx).selected_track.as_deref(),
            Some("layout-missing")
        );
    });
}

#[test]
fn rename_selects_the_name_once_and_keeps_the_draft_until_cancelled() {
    let mut app = open(&["a"]);
    app.go(Area::Speakers);
    let view = app.view.clone();
    // Draft, selected text, and whether the field and Rename hold focus.
    let state = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let view = view.read(cx);
            let input = view.person_name.read(cx);
            let value = input.value().to_string();
            (
                value[input.selected_range()].to_owned(),
                value,
                view.person_name.focus_handle(cx).is_focused(window),
                view.person_rename_focus.is_focused(window),
            )
        })
    };
    let editing = |selected: &str, value: &str| (selected.into(), value.into(), true, false);
    let open_form = || app.cx.update(|cx| view.read(cx).person_form.is_some());

    click(&mut app.visual, "rename-person");
    assert_eq!(
        state(&mut app.visual),
        editing("Synthetic a", "Synthetic a")
    );
    // Typing replaces the whole name.
    app.visual.simulate_input("Renée 名前");
    assert_eq!(state(&mut app.visual), editing("", "Renée 名前"));

    // Neither a redraw nor a refresh reselects or overwrites the draft.
    press(&mut app.visual, "shift-left");
    app.visual.update(|_, cx| {
        view.update(cx, |view, cx| view.refresh_profiles(cx));
    });
    until(&app.cx, |_| !app.cx.update(|cx| view.read(cx).busy()));
    app.cx.run_until_parked();
    bounds(&mut app.visual, "cancel-person");
    assert_eq!(state(&mut app.visual), editing("前", "Renée 名前"));

    // Escape and Cancel discard the draft and return to Rename.
    press(&mut app.visual, "escape");
    bounds(&mut app.visual, "rename-person");
    assert!(!open_form());
    assert!(state(&mut app.visual).3);
    press(&mut app.visual, "enter");
    assert_eq!(
        state(&mut app.visual),
        editing("Synthetic a", "Synthetic a")
    );
    app.visual.simulate_input("Discarded");
    click(&mut app.visual, "cancel-person");
    bounds(&mut app.visual, "rename-person");
    assert!(!open_form());
    assert!(state(&mut app.visual).3);
    assert_eq!(
        app.runtime.block_on(app.store.profiles()).unwrap()[0].name,
        "Synthetic a"
    );

    // Add starts empty, even after a rename left a draft behind.
    click(&mut app.visual, "add-person");
    assert_eq!(state(&mut app.visual), editing("", ""));
    press(&mut app.visual, "escape");
    assert!(!open_form());
}

#[test]
fn an_open_rename_survives_another_click_and_escape_elsewhere() {
    let mut app = open(&["a"]);
    add_transcribed(&app, "long");
    app.update(|view, cx| view.open_recording("long".into(), cx));
    app.settle();
    app.go(Area::Speakers);
    let view = app.view.clone();
    // Selected text, draft, and whether the field and Rename hold focus.
    let state = |visual: &mut VisualTestContext| {
        visual.update(|window, cx| {
            let view = view.read(cx);
            let input = view.person_name.read(cx);
            let value = input.value().to_string();
            (
                value[input.selected_range()].to_owned(),
                value,
                view.person_name.focus_handle(cx).is_focused(window),
                view.person_rename_focus.is_focused(window),
            )
        })
    };
    let open_form = |cx: &TestAppContext| cx.update(|cx| view.read(cx).person_form.is_some());
    let kept = ("t".to_owned(), "Draft".to_owned(), true, false);

    click(&mut app.visual, "rename-person");
    app.visual.simulate_input("Draft");
    press(&mut app.visual, "shift-left");
    assert_eq!(state(&mut app.visual), kept);
    click(&mut app.visual, "rename-person");
    assert_eq!(state(&mut app.visual), kept);

    // Escape in Library Find clears the search and nothing else.
    app.go(Area::Library);
    app.visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.transcript_find.update(cx, |input, cx| {
                input.set_value("words", window, cx);
                input.focus(window, cx);
            });
            view.transcript_query = "words".into();
            cx.notify();
        })
    });
    press(&mut app.visual, "escape");
    app.cx
        .update(|cx| assert!(view.read(cx).transcript_query.is_empty()));
    assert!(open_form(&app.cx));
    assert!(!state(&mut app.visual).3);
    app.go(Area::Settings(crate::SettingsTab::Dictation));
    press(&mut app.visual, "escape");
    assert!(open_form(&app.cx));
    assert!(!state(&mut app.visual).3);

    // Returning shows the same draft, and Rename goes back into it.
    app.go(Area::Speakers);
    click(&mut app.visual, "rename-person");
    assert_eq!(state(&mut app.visual), kept);

    // Escape from another field on this page cancels without taking its focus.
    app.visual.update(|window, cx| {
        let start = view.read(cx).start.clone();
        start.update(cx, |input, cx| input.focus(window, cx));
    });
    press(&mut app.visual, "escape");
    assert!(!open_form(&app.cx));
    assert!(!state(&mut app.visual).3);

    // A cancelled draft does not come back.
    click(&mut app.visual, "rename-person");
    assert_eq!(
        state(&mut app.visual),
        ("Synthetic a".into(), "Synthetic a".into(), true, false)
    );
    press(&mut app.visual, "escape");
    assert!(!open_form(&app.cx));
    assert!(state(&mut app.visual).3);
}

/// The counts shown beside one person in the list.
fn counts(app: &Fixture, name: &str) -> Option<String> {
    app.cx.update(|cx| {
        let people = app.view.read(cx).voice_counts.as_ref().expect("counted");
        people
            .get(&format!("person-{name}"))
            .map(|c| jesinia_presentation::people::brief(c.examples, c.recordings))
    })
}

#[test]
fn a_person_without_recordings_shows_no_evidence_at_either_width() {
    let mut app = open(&["a"]);
    app.runtime
        .block_on(app.store.remove_example("example-a"))
        .unwrap();
    app.go(Area::Speakers);
    for width in [1100., 640.] {
        app.visual.simulate_resize(size(px(width), px(900.)));
        assert!(app.rendered("evidence-summary"), "{width}");
        assert!(app.rendered("evidence-next-step"), "{width}");
        assert!(!app.rendered("evidence-limit-0"), "{width}");
        assert!(!app.rendered("example-group-0"), "{width}");
        assert!(!app.rendered("example-details"), "{width}");
    }
    assert_eq!(counts(&app, "a"), None);
    assert!(!app.rendered("person-filter"));
}

#[test]
fn one_recording_states_its_limit_and_keeps_technical_details_folded() {
    let mut app = open(&["a"]);
    app.go(Area::Speakers);
    for width in [1100., 640.] {
        app.visual.simulate_resize(size(px(width), px(1400.)));
        assert!(app.rendered("evidence-limit-0"), "{width}");
        assert!(
            app.rendered("example-play-0"),
            "one clip needs no unfolding"
        );
        assert!(!app.rendered("example-technical-0"), "{width}");
        let window = app.visual.update(|window, _| window.viewport_size().width);
        for selector in [
            "evidence-limit-0",
            "evidence-next-step",
            "example-toggle-0",
            "example-play-0",
        ] {
            let rect = bounds(&mut app.visual, selector);
            assert!(rect.right() <= window, "{selector}: {rect:?}");
        }
    }
    click(&mut app.visual, "example-details");
    assert!(app.rendered("example-technical-0"));
    click(&mut app.visual, "example-toggle-0");
    assert!(!app.rendered("example-play-0"));
    app.update(|view, cx| view.refresh_profiles(cx));
    app.settle();
    assert!(
        !app.rendered("example-play-0"),
        "a refresh keeps the choice"
    );
    assert_eq!(counts(&app, "a"), Some("1 example · 1 recording".into()));
}

#[test]
fn many_recordings_and_people_are_counted_folded_and_searchable() {
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let mut app = open(&names);
    for (id, created) in [("second", "2026-02-01"), ("third", "2026-03-01")] {
        add_recording(
            &app,
            id,
            "Synthetic review",
            &format!("{created}T10:00:00Z"),
        );
        add_clip(&app, &format!("{id}-1"), id, "microphone", 0, 4_000);
        add_clip(&app, &format!("{id}-2"), id, "microphone", 5_000, 9_000);
    }
    app.visual.simulate_resize(size(px(1100.), px(1600.)));
    app.go(Area::Speakers);
    assert_eq!(counts(&app, "a"), Some("5 examples · 3 recordings".into()));
    assert_eq!(counts(&app, "h"), Some("1 example · 1 recording".into()));
    for width in [1100., 640.] {
        app.visual.simulate_resize(size(px(width), px(1600.)));
        app.update(|view, cx| {
            view.speaker_list_only = false;
            cx.notify();
        });
        for selector in ["example-group-0", "example-group-1", "example-group-2"] {
            assert!(app.rendered(selector), "{width} {selector}");
        }
        assert!(!app.rendered("example-play-0"), "{width}");
    }
    // Opening one group leaves the others folded and keeps clip numbers.
    click(&mut app.visual, "example-toggle-1");
    assert!(app.rendered("example-play-2"));
    assert!(!app.rendered("example-play-0"));
    assert!(!app.rendered("example-play-4"));

    // Another person starts folded as their own profile requires.
    click(&mut app.visual, "back-to-people");
    assert!(app.rendered("person-filter"));
    set_field(&mut app, |view| &view.person_filter, "  SYNTHETIC H ");
    assert!(app.rendered("person-row-7"));
    assert!(!app.rendered("person-row-0"));
    set_field(&mut app, |view| &view.person_filter, "nobody");
    assert!(!app.rendered("person-row-7"));
    click(&mut app.visual, "add-person");
    assert!(app.rendered("person-row-0"), "adding clears the search");
    assert_eq!(app.stored_examples(), 12, "browsing changes nothing");
}

#[test]
fn switching_people_reads_only_their_examples_and_counts_need_no_vectors() {
    let mut app = open(&["a", "b", "c"]);
    app.go(Area::Speakers);
    // Person c's stored vector can no longer be decoded, so any read that
    // includes it fails.
    app.runtime.block_on(async {
        let path = app._root.path().join("jesinia.db");
        let pool = open_existing(&path).await.unwrap();
        sqlx::query(
            "UPDATE voice_examples SET data = json_set(data, '$.vector', 'unreadable') \
             WHERE id = 'example-c'",
        )
        .execute(&pool)
        .await
        .unwrap();
    });
    assert!(app.runtime.block_on(app.store.examples(None)).is_err());
    let counted_before = app.cx.update(|cx| app.view.read(cx).counts_generation);

    click(&mut app.visual, "person-row-1");
    app.settle();
    assert_eq!(app.shown(), showing("b"));
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(view.last_error, None);
        assert_eq!(view.counts_generation, counted_before, "no recount");
    });

    app.update(|view, cx| view.refresh_profiles(cx));
    app.settle();
    assert_eq!(counts(&app, "c"), Some("1 example · 1 recording".into()));
    app.cx
        .update(|cx| assert_eq!(app.view.read(cx).last_error, None));
}

#[test]
fn totals_follow_removal_and_a_late_count_cannot_replace_them() {
    let mut app = open(&["a", "b"]);
    add_recording(&app, "second", "Synthetic review", "2026-02-01T10:00:00Z");
    add_clip(&app, "second-1", "second", "microphone", 0, 4_000);
    app.visual.simulate_resize(size(px(1100.), px(1400.)));
    app.go(Area::Speakers);
    assert_eq!(counts(&app, "a"), Some("2 examples · 2 recordings".into()));
    assert_eq!(counts(&app, "b"), Some("1 example · 1 recording".into()));
    let old = app.cx.update(|cx| app.view.read(cx).counts_generation);

    click(&mut app.visual, "example-toggle-0");
    click(&mut app.visual, "example-remove-0");
    click(&mut app.visual, "confirm-delete");
    app.settle();
    assert_eq!(counts(&app, "a"), Some("1 example · 1 recording".into()));
    click(&mut app.visual, "example-remove-0");
    click(&mut app.visual, "confirm-delete");
    app.settle();
    assert_eq!(counts(&app, "a"), None, "shown as no examples");
    assert_eq!(counts(&app, "b"), Some("1 example · 1 recording".into()));

    app.update(|view, _| view.receive_example_counts(old, Ok(vec![])));
    assert_eq!(counts(&app, "b"), Some("1 example · 1 recording".into()));
}

#[test]
fn narrow_me_page_keeps_saved_examples_reachable_and_rename_available() {
    let mut app = open(&["a", "b"]);
    let mut second = example("a");
    second.id = "example-a-2".into();
    second.start_ms = 2_000;
    second.end_ms = 6_000;
    app.runtime.block_on(app.store.enroll(&second)).unwrap();
    app.update(|view, cx| view.refresh_profiles(cx));
    app.settle();

    assert_eq!(
        jesinia_presentation::people::brief(2, 1),
        "2 examples · 1 recording"
    );
    assert_eq!(
        crate::me_view::me_note(true),
        "Me is only a label. Saved voice examples are unchanged."
    );
    assert!(!crate::me_view::me_note(true).contains("add a voice example"));
    assert!(!crate::me_view::me_note(true).contains("teach"));
    assert!(crate::me_view::me_note(false).contains("add a voice example"));

    app.visual.simulate_resize(size(px(560.), px(560.)));
    app.go(Area::Speakers);
    assert_eq!(counts(&app, "a"), Some("2 examples · 1 recording".into()));
    click(&mut app.visual, "person-row-0");
    until(&app.cx, |_| app.shown().1.len() == 2);
    app.cx.run_until_parked();

    let visible = |app: &mut Fixture, selector: &'static str| {
        let viewport = app.visual.update(|window, _| window.viewport_size());
        let rect = bounds(&mut app.visual, selector);
        assert!(
            rect.left() >= px(0.)
                && rect.right() <= viewport.width + px(1.)
                && rect.top() >= px(0.)
                && rect.bottom() <= viewport.height + px(1.),
            "{selector} {rect:?} leaves viewport {viewport:?}"
        );
    };
    visible(&mut app, "rename-person");
    visible(&mut app, "evidence-summary");
    visible(&mut app, "example-toggle-0");

    click(&mut app.visual, "this-is-me");
    until(&app.cx, |_| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            view.me == Some(Some("person-a".into())) && !view.busy()
        })
    });
    app.cx.run_until_parked();

    // Marking Me must not clear the loaded evidence or list counts.
    assert_eq!(app.shown().1.len(), 2);
    assert_eq!(counts(&app, "a"), Some("2 examples · 1 recording".into()));
    // Existing examples stay above the add-example form, not behind it.
    let summary = bounds(&mut app.visual, "evidence-summary");
    let toggle = bounds(&mut app.visual, "example-toggle-0");
    let clip = bounds(&mut app.visual, "voice-clip");
    assert!(summary.bottom() <= clip.top(), "{summary:?} {clip:?}");
    assert!(toggle.bottom() <= clip.top(), "{toggle:?} {clip:?}");
    assert!(app.rendered("me-note"));

    // At the minimum height the Me note and saved examples remain in view.
    app.visual.simulate_resize(size(px(560.), px(420.)));
    app.visual.run_until_parked();
    visible(&mut app, "rename-person");
    visible(&mut app, "evidence-summary");
    visible(&mut app, "example-toggle-0");

    // Rename stays reachable in the narrow Me view and preserves evidence/Me.
    click(&mut app.visual, "rename-person");
    assert!(app.cx.update(|cx| {
        matches!(
            &app.view.read(cx).person_form,
            Some(PersonForm::Rename(id)) if id.as_str() == "person-a"
        )
    }));
    let view = app.view.clone();
    app.visual.update(|window, cx| {
        let input = view.read(cx).person_name.clone();
        input.update(cx, |input, cx| input.set_value("Sam", window, cx));
    });
    click(&mut app.visual, "save-person");
    until(&app.cx, |_| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            !view.busy()
                && view
                    .profiles
                    .iter()
                    .any(|person| person.id == "person-a" && person.name == "Sam")
        })
    });
    app.settle();
    app.cx.run_until_parked();
    assert_eq!(
        app.cx.update(|cx| app.view.read(cx).me.clone()),
        Some(Some("person-a".into()))
    );
    assert_eq!(app.shown().1.len(), 2);
    visible(&mut app, "rename-person");
    visible(&mut app, "evidence-summary");
    visible(&mut app, "example-toggle-0");
    assert!(app.rendered("me-note"));
}

#[test]
fn me_is_chosen_explicitly_switched_cleared_and_dropped_with_its_person() {
    let mut app = open(&["a", "b"]);
    app.go(Area::Speakers);
    let me = |app: &Fixture| app.cx.update(|cx| app.view.read(cx).me.clone());
    let wait = |app: &Fixture, expected: Option<&str>| {
        let expected = Some(expected.map(str::to_owned));
        until(&app.cx, |_| {
            me(app) == expected && !app.cx.update(|cx| app.view.read(cx).busy())
        });
    };
    wait(&app, None);

    click(&mut app.visual, "this-is-me");
    wait(&app, Some("person-a"));
    assert!(app.visual.debug_bounds("person-me").is_some());
    assert!(app.visual.debug_bounds("person-row-me-0").is_some());
    assert!(app.visual.debug_bounds("person-row-me-1").is_none());

    // Looking at someone else changes nothing until the button is used.
    click(&mut app.visual, "person-row-1");
    app.settle();
    assert_eq!(me(&app), Some(Some("person-a".into())));
    assert!(app.visual.debug_bounds("person-me").is_none());
    click(&mut app.visual, "this-is-me");
    wait(&app, Some("person-b"));
    assert!(app.visual.debug_bounds("person-row-me-0").is_none());
    assert!(app.visual.debug_bounds("person-row-me-1").is_some());

    click(&mut app.visual, "clear-me");
    wait(&app, None);
    assert!(app.visual.debug_bounds("person-row-me-1").is_none());

    click(&mut app.visual, "this-is-me");
    wait(&app, Some("person-b"));
    app.delete_selected();
    wait(&app, None);
    assert_eq!(app.shown(), showing("a"));
    assert!(app.visual.debug_bounds("person-me").is_none());
    // Designating someone never touched the saved examples.
    assert_eq!(app.stored_examples(), 1);
}
