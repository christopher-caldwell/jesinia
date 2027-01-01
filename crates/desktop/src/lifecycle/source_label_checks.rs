//! The source label form over synthetic sources: choosing, previewing, voice
//! confirmation, exclusions, stale results and narrow widths. Nothing is saved.
use super::availability_checks::hover_explains;
use super::reader_benchmark::transcript;
use super::transcript_review_checks::{bounds, click, context};
use super::*;
use crate::library::RecordingTab;
use gpui::px;
use jesinia_application::speakers::{SpeakerQueries, SpeakerWrites};
use jesinia_application::{LibraryQueries, LibraryWrites, processing::RunWrites};
use jesinia_domain::source_labels::SkipReason;
use jesinia_domain::{AudioTrack, Correction, ProcessingRun, SpeakerProfile, TrackKind};

const ID: &str = "label-checks";

pub(super) async fn seed(store: &SqliteStore, root: &Path) {
    let mut bundle = transcript(ID, 26);
    bundle.tracks = [
        ("label-mic", TrackKind::Microphone),
        ("label-system", TrackKind::System),
    ]
    .map(|(id, kind)| AudioTrack {
        id: id.into(),
        recording_id: ID.into(),
        kind,
        path: root.join(format!("{id}.synthetic")).display().to_string(),
        start_offset_ms: Some(0),
        sample_rate: None,
        duration_ms: Some(60_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::Value::Null,
    })
    .into();
    for (index, segment) in bundle.segments.iter_mut().enumerate() {
        let start = index as i64 * 2000;
        segment.id = format!("turn-{index:02}");
        segment.track_id = Some(
            if index < 25 {
                "label-mic"
            } else {
                "label-system"
            }
            .into(),
        );
        segment.start_ms = Some(start);
        segment.end_ms = Some(start + 1000);
        segment.speaker_claim = None;
        segment.evidence = serde_json::json!({"local_start_ms":start,"local_end_ms":start + 1000});
    }
    store.import(&bundle).await.unwrap();
    detect(store, "label-voices", "A", "B").await;
    store
        .create_profile(&SpeakerProfile {
            id: "person".into(),
            name: "Synthetic Person".into(),
            created_at: "2026-01-01".into(),
        })
        .await
        .unwrap();
}

/// Replace the microphone's speaker detection: one voice for the first twenty
/// turns and another for the rest.
async fn detect(store: &SqliteStore, id: &str, first: &str, rest: &str) {
    let intervals = serde_json::json!([
        {"start_ms":0,"end_ms":39_500,"speaker":first,"track_id":"label-mic"},
        {"start_ms":39_500,"end_ms":50_000,"speaker":rest,"track_id":"label-mic"},
    ]);
    detect_intervals(store, id, intervals).await;
}

async fn detect_intervals(store: &SqliteStore, id: &str, intervals: serde_json::Value) {
    let mut run = ProcessingRun {
        id: id.into(),
        recording_id: ID.into(),
        kind: "diarization".into(),
        model: "synthetic".into(),
        model_revision: "1".into(),
        started_at: "2026-01-02".into(),
        completed_at: None,
        status: "running".into(),
        result: serde_json::json!({}),
        error: None,
        configuration: serde_json::json!({"track":{"id":"label-mic"},"request":{}}),
    };
    store.start(&run).await.unwrap();
    run.status = "completed".into();
    run.completed_at = Some("2026-01-01".into());
    run.result = serde_json::json!({ "intervals": intervals });
    store.finish(&run, &[]).await.unwrap();
}

#[test]
fn source_label_form_previews_without_saving() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        seed(&store, root).await;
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
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    // Tall enough that the whole Audio & sources view is on screen.
    visual.simulate_resize(gpui::size(px(1100.), px(6000.)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    let settle = || {
        until(&cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.detail.is_some() && !view.busy()
            })
        })
    };
    settle();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.recording_tab = RecordingTab::Audio;
            view.selected_track = Some("label-mic".into());
            cx.notify();
        })
    });
    visual.run_until_parked();

    let shows = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds(selector).is_some()
    };
    let choose = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        click(visual, selector);
        visual.run_until_parked();
    };
    let type_into = |visual: &mut VisualTestContext, field: usize, text: &str| {
        visual.update(|window, cx| {
            let form = &view.read(cx).source_label;
            let input = [&form.group_name, &form.except_start, &form.except_end][field].clone();
            input.read(cx).focus_handle(cx).focus(window, cx);
        });
        visual.simulate_input(text);
        visual.run_until_parked();
    };
    let counts = || {
        cx.update(|cx| {
            let form = view.read(cx).source_label.form.as_ref().unwrap();
            form.preview.as_ref().map(|preview| {
                (
                    preview.selection.proposed.len(),
                    preview.selection.skipped.len(),
                )
            })
        })
    };
    let preview = |visual: &mut VisualTestContext| {
        choose(visual, "label-preview");
        settle();
        visual.run_until_parked();
    };

    // Nothing is assumed: the form opens without a target or scope.
    choose(&mut visual, "label-source");
    assert!(shows(&mut visual, "source-label-form"));
    assert!(shows(&mut visual, "blocked:label-preview"));
    choose(&mut visual, "label-person");
    choose(&mut visual, "label-person-person");
    assert!(shows(&mut visual, "blocked:label-preview"));
    choose(&mut visual, "label-whole");

    // Two detected voices: a person gets nothing until a voice is confirmed.
    preview(&mut visual);
    assert_eq!(counts(), Some((0, 25)));
    assert!(shows(&mut visual, "label-voice-1"));
    choose(&mut visual, "label-voice-0");
    assert_eq!(counts(), None, "a confirmation asks for a new preview");
    preview(&mut visual);
    assert_eq!(counts(), Some((20, 5)));
    assert!(shows(&mut visual, "label-result"));
    assert!(shows(&mut visual, "label-hear-turn-00"));
    choose(&mut visual, "label-show-skipped");
    assert!(shows(&mut visual, "label-hear-turn-20"));

    // The button under a voice plays the turn it names.
    let heard = |visual: &mut VisualTestContext, selector: &'static str| {
        choose(visual, selector);
        settle();
        cx.update(|cx| {
            view.read(cx)
                .source_label
                .form
                .as_ref()
                .unwrap()
                .heard
                .clone()
        })
    };
    assert_eq!(
        heard(&mut visual, "label-voice-hear-0-turn-00").as_deref(),
        Some("turn-00")
    );

    // A typed time blocks the preview until it is added or cleared.
    type_into(&mut visual, 1, "0:00");
    assert!(shows(&mut visual, "blocked:label-preview"));
    assert!(shows(&mut visual, "blocked:label-exclude"));
    type_into(&mut visual, 2, "0:04");
    choose(&mut visual, "label-exclude");
    assert_eq!(counts(), None);
    // Other turns may hold other voices, so the confirmation starts over.
    preview(&mut visual);
    assert_eq!(counts(), Some((0, 25)));
    // The left-out start of the recording is never offered as a sample.
    assert!(!shows(&mut visual, "label-voice-hear-0-turn-00"));
    assert_eq!(
        heard(&mut visual, "label-voice-hear-0-turn-02").as_deref(),
        Some("turn-02")
    );
    choose(&mut visual, "label-voice-0");
    preview(&mut visual);
    cx.update(|cx| {
        let form = view.read(cx).source_label.form.as_ref().unwrap();
        let preview = form.preview.as_ref().unwrap();
        assert_eq!(preview.skipped_counts[&SkipReason::TimeException], 2);
        assert_eq!(preview.selection.proposed.len(), 18);
    });
    choose(&mut visual, "label-unexclude-0-4000");

    // Chosen turns limit the label.
    choose(&mut visual, "label-chosen");
    assert!(shows(&mut visual, "blocked:label-preview"));
    choose(&mut visual, "label-turn-turn-05");
    choose(&mut visual, "label-turns-next");
    choose(&mut visual, "label-turn-turn-22");
    preview(&mut visual);
    // Both voices are in scope, so the person needs confirming again.
    assert_eq!(counts(), Some((0, 2)));
    // Nor is an earlier turn of the same voice that wasn't chosen.
    assert!(!shows(&mut visual, "label-voice-hear-0-turn-00"));
    assert_eq!(
        heard(&mut visual, "label-voice-hear-0-turn-05").as_deref(),
        Some("turn-05")
    );
    choose(&mut visual, "label-voice-0");
    preview(&mut visual);
    assert_eq!(counts(), Some((1, 1)));

    // A group covers voices without confirmation.
    choose(&mut visual, "label-group");
    assert!(shows(&mut visual, "blocked:label-preview"));
    type_into(&mut visual, 0, "Synthetic room");
    preview(&mut visual);
    assert_eq!(counts(), Some((2, 0)));
    type_into(&mut visual, 0, " two");
    assert_eq!(counts(), None);

    // A result for a form that has since been replaced is dropped.
    cx.update(|cx| {
        visual_update(cx, window, |window, cx| {
            view.update(cx, |view, cx| {
                view.preview_source_label(cx);
                view.toggle_source_label("label-mic".into(), window, cx);
                view.toggle_source_label("label-mic".into(), window, cx);
            })
        })
    });
    settle();
    visual.run_until_parked();
    cx.update(|cx| {
        let form = view.read(cx).source_label.form.as_ref().unwrap();
        assert!(form.preview.is_none() && !form.running && form.kind.is_none());
    });

    // Narrow windows wrap rather than push controls off screen.
    choose(&mut visual, "label-group");
    type_into(
        &mut visual,
        0,
        "A long synthetic group name for a meeting room",
    );
    choose(&mut visual, "label-whole");
    preview(&mut visual);
    visual.simulate_resize(gpui::size(px(760.), px(6000.)));
    for selector in [
        "label-preview",
        "label-exclude",
        "label-chosen",
        "label-result",
        "label-hear-turn-00",
    ] {
        visual.run_until_parked();
        let rect = bounds(&mut visual, selector);
        assert!(rect.right() <= px(760.), "{selector}: {rect:?}");
    }

    // Records that change without the screen reloading are not previewed.
    visual.simulate_resize(gpui::size(px(1100.), px(6000.)));
    choose(&mut visual, "label-person");
    choose(&mut visual, "label-person-person");
    preview(&mut visual);
    choose(&mut visual, "label-voice-0");
    preview(&mut visual);
    assert_eq!(counts(), Some((20, 5)));
    // New speaker detection reuses the voice names for different turns.
    runtime.block_on(detect(&store, "label-voices-again", "B", "A"));
    let rejected = |visual: &mut VisualTestContext| {
        preview(visual);
        cx.update(|cx| {
            let form = view.read(cx).source_label.form.as_ref().unwrap();
            assert!(form.stale && form.preview.is_none());
            assert!(form.confirmed.is_empty() && form.detected.is_empty());
            assert!(form.samples.is_empty());
        });
        choose(visual, "label-reload");
        settle();
        visual.run_until_parked();
        cx.update(|cx| {
            let form = view.read(cx).source_label.form.as_ref().unwrap();
            assert!(!form.stale && form.preview.is_none());
        });
    };
    rejected(&mut visual);
    preview(&mut visual);
    assert_eq!(counts(), Some((0, 25)));
    // A correction saved elsewhere is noticed the same way.
    assert!(
        runtime
            .block_on(store.correct(
                &Correction {
                    id: "label-correction".into(),
                    segment_id: "turn-03".into(),
                    profile_id: None,
                    replacement_text: None,
                    action: "unknown".into(),
                    created_at: "2026-01-02".into(),
                    batch: None,
                },
                0,
                None
            ))
            .unwrap()
    );
    choose(&mut visual, "label-voice-0");
    rejected(&mut visual);
    preview(&mut visual);
    cx.update(|cx| {
        let form = view.read(cx).source_label.form.as_ref().unwrap();
        let preview = form.preview.as_ref().unwrap();
        assert_eq!(preview.skipped_counts[&SkipReason::ExplicitUnknown], 1);
    });

    // Changing source or recording clears the form.
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    settle();
    cx.update(|cx| assert!(view.read(cx).source_label.form.is_none()));

    let saved = runtime.block_on(store.detail(ID)).unwrap().unwrap();
    assert_eq!(saved.corrections.len(), 1, "only the one made above");
}

fn visual_update(
    cx: &mut gpui::App,
    window: gpui::AnyWindowHandle,
    edit: impl FnOnce(&mut gpui::Window, &mut gpui::App),
) {
    window.update(cx, |_, window, cx| edit(window, cx)).unwrap();
}

#[test]
fn source_label_is_saved_only_when_confirmed() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        seed(&store, root).await;
        store.import(&transcript("label-other", 3)).await.unwrap();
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
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(6000.)));
    let settle = || {
        until(&cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.detail.is_some() && !view.busy()
            })
        })
    };
    let shows = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds(selector).is_some()
    };
    let choose = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        click(visual, selector);
        visual.run_until_parked();
    };
    let open = |visual: &mut VisualTestContext, id: &str, track: &str| {
        cx.update(|cx| view.update(cx, |view, cx| view.open_recording(id.into(), cx)));
        settle();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.recording_tab = RecordingTab::Audio;
                view.selected_track = Some(track.into());
                cx.notify();
            })
        });
        visual.run_until_parked();
    };
    let preview = |visual: &mut VisualTestContext| {
        choose(visual, "label-preview");
        settle();
        visual.run_until_parked();
    };
    let person_preview = |visual: &mut VisualTestContext| {
        preview(visual);
        choose(visual, "label-voice-0");
        preview(visual);
    };
    let type_name = |visual: &mut VisualTestContext, text: &str| {
        visual.update(|window, cx| {
            let input = view.read(cx).source_label.group_name.clone();
            input.read(cx).focus_handle(cx).focus(window, cx);
        });
        visual.simulate_input(text);
        visual.run_until_parked();
    };
    let confirm = |visual: &mut VisualTestContext| {
        choose(visual, "label-confirm");
        settle();
        visual.run_until_parked();
    };
    let saved = || {
        runtime
            .block_on(store.detail(ID))
            .unwrap()
            .unwrap()
            .corrections
    };

    open(&mut visual, ID, "label-mic");
    choose(&mut visual, "label-source");
    choose(&mut visual, "label-person");
    choose(&mut visual, "label-person-person");
    choose(&mut visual, "label-whole");
    person_preview(&mut visual);
    assert!(saved().is_empty(), "a preview saves nothing");

    // Asking and then cancelling saves nothing.
    choose(&mut visual, "label-apply");
    assert!(shows(&mut visual, "label-confirmation"));
    assert!(saved().is_empty());
    choose(&mut visual, "label-cancel");
    assert!(!shows(&mut visual, "label-confirmation"));
    assert!(saved().is_empty());

    // Changing the selection or leaving the screen withdraws the question.
    choose(&mut visual, "label-apply");
    choose(&mut visual, "label-chosen");
    assert!(!shows(&mut visual, "label-confirmation"));
    assert!(!shows(&mut visual, "label-apply"));
    choose(&mut visual, "label-whole");
    person_preview(&mut visual);
    choose(&mut visual, "label-apply");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(crate::Area::Speakers, cx);
            view.navigate(crate::Area::Library, cx);
        })
    });
    settle();
    assert!(!shows(&mut visual, "label-confirmation"));

    // Records changed after the review: confirming is refused.
    assert!(
        runtime
            .block_on(store.correct(
                &Correction {
                    id: "label-elsewhere".into(),
                    segment_id: "turn-03".into(),
                    profile_id: None,
                    replacement_text: None,
                    action: "unknown".into(),
                    created_at: "2026-01-02".into(),
                    batch: None,
                },
                0,
                None
            ))
            .unwrap()
    );
    choose(&mut visual, "label-apply");
    confirm(&mut visual);
    assert_eq!(saved().len(), 1);
    cx.update(|cx| {
        let form = view.read(cx).source_label.form.as_ref().unwrap();
        assert!(form.stale && !form.confirming && form.preview.is_none());
        assert!(form.confirmed.is_empty() && form.samples.is_empty());
    });
    choose(&mut visual, "label-reload");
    settle();

    // Submitting twice saves the reviewed turns once.
    person_preview(&mut visual);
    choose(&mut visual, "label-apply");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.confirm_source_label(cx);
            view.confirm_source_label(cx);
        })
    });
    settle();
    visual.run_until_parked();
    let after = saved();
    assert_eq!(after.len(), 20);
    let labeled: Vec<_> = after.iter().filter(|c| c.batch.is_some()).collect();
    assert_eq!(labeled.len(), 19);
    let batch = &labeled[0].batch.as_ref().unwrap().id;
    assert!(labeled.iter().all(|c| c.action == "assign"
        && c.profile_id.as_deref() == Some("person")
        && &c.batch.as_ref().unwrap().id == batch));
    assert!(
        runtime.block_on(store.examples(None)).unwrap().is_empty(),
        "a label is not a voice example"
    );
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.source_label.form.is_none());
        assert_eq!(view.detail.as_ref().unwrap().corrections.len(), 20);
    });
    assert!(shows(&mut visual, "label-saved"));
    choose(&mut visual, "label-show-transcript");
    cx.update(|cx| assert!(view.read(cx).recording_tab == RecordingTab::Transcript));

    // Reopened, the saved labels are kept and nothing is left to propose.
    open(&mut visual, ID, "label-mic");
    assert!(!shows(&mut visual, "label-saved"));
    choose(&mut visual, "label-source");
    choose(&mut visual, "label-person");
    choose(&mut visual, "label-person-person");
    choose(&mut visual, "label-whole");
    person_preview(&mut visual);
    assert!(shows(&mut visual, "blocked:label-apply"));
    cx.update(|cx| {
        let form = view.read(cx).source_label.form.as_ref().unwrap();
        let preview = form.preview.as_ref().unwrap();
        assert!(preview.selection.proposed.is_empty());
        assert_eq!(preview.skipped_counts[&SkipReason::ManualAssignment], 19);
    });

    // A group saved while another recording is opened leaves that one on screen.
    choose(&mut visual, "label-group");
    type_name(&mut visual, "Synthetic room");
    choose(&mut visual, "label-chosen");
    choose(&mut visual, "label-turns-next");
    choose(&mut visual, "label-turn-turn-22");
    preview(&mut visual);
    choose(&mut visual, "label-apply");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.confirm_source_label(cx);
            view.open_recording("label-other".into(), cx);
        })
    });
    settle();
    visual.run_until_parked();
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.detail.as_ref().unwrap().recording.id, "label-other");
        assert!(view.source_label.form.is_none());
    });
    let after = saved();
    assert_eq!(after.len(), 21);
    assert_eq!(after.iter().filter(|c| c.action == "group").count(), 1);

    // A source without speaker detection has no voice samples and can be labeled.
    open(&mut visual, ID, "label-system");
    choose(&mut visual, "label-source");
    choose(&mut visual, "label-group");
    type_name(&mut visual, "Far end");
    choose(&mut visual, "label-whole");
    preview(&mut visual);
    cx.update(|cx| {
        let form = view.read(cx).source_label.form.as_ref().unwrap();
        assert!(form.samples.is_empty() && form.detected.is_empty());
    });
    choose(&mut visual, "label-apply");
    confirm(&mut visual);
    assert_eq!(saved().len(), 22);
    assert!(shows(&mut visual, "label-saved"));

    // Two voices whose only sample is the same turn each keep a working button.
    runtime.block_on(detect_intervals(
        &store,
        "label-voices-shared",
        serde_json::json!([
            {"start_ms":48_000,"end_ms":48_400,"speaker":"C","track_id":"label-mic"},
            {"start_ms":48_500,"end_ms":49_000,"speaker":"D","track_id":"label-mic"},
        ]),
    ));
    open(&mut visual, ID, "label-mic");
    choose(&mut visual, "label-source");
    choose(&mut visual, "label-person");
    choose(&mut visual, "label-person-person");
    choose(&mut visual, "label-chosen");
    choose(&mut visual, "label-turns-next");
    choose(&mut visual, "label-turn-turn-24");
    preview(&mut visual);
    assert!(shows(&mut visual, "label-voice-hear-0-turn-24"));
    choose(&mut visual, "label-voice-hear-1-turn-24");
    settle();
    cx.update(|cx| {
        let form = view.read(cx).source_label.form.as_ref().unwrap();
        assert_eq!(form.heard.as_deref(), Some("turn-24"));
    });
}

/// A change to the loaded recording, as removal or damaged records leave it.
type Damage = fn(&mut crate::RecordingDetail);

fn remove(detail: &mut crate::RecordingDetail) {
    for track in &mut detail.tracks {
        track.available = false;
        track.path.clear();
        track.provenance = serde_json::json!({"intentional_removal_plan_id":"fixture"});
    }
}
fn lose(detail: &mut crate::RecordingDetail) {
    detail.tracks.iter_mut().for_each(|t| t.available = false);
}
fn unalign(detail: &mut crate::RecordingDetail) {
    detail
        .tracks
        .iter_mut()
        .for_each(|t| t.start_offset_ms = None);
}
fn untime(detail: &mut crate::RecordingDetail) {
    for segment in &mut detail.segments {
        segment.start_ms = None;
        segment.end_ms = None;
        segment.evidence = serde_json::json!({});
    }
}
fn open_ended(detail: &mut crate::RecordingDetail) {
    for segment in &mut detail.segments {
        segment.end_ms = None;
        segment.evidence = serde_json::json!({});
    }
}

#[test]
fn source_label_playback_explains_itself_like_the_reader() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        seed(&store, root).await;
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
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(6000.)));
    let settle = || {
        until(&cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.detail.is_some() && !view.busy()
            })
        })
    };
    let shows = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds(selector).is_some()
    };
    let choose = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        click(visual, selector);
        visual.run_until_parked();
        settle();
        visual.run_until_parked();
    };
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    settle();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.editing_segment = Some("turn-00".into());
            view.reset_reader_rows(false);
            cx.notify();
        })
    });
    let tab = |tab: RecordingTab| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.recording_tab = tab;
                view.selected_track = Some("label-mic".into());
                cx.notify();
            })
        });
    };
    tab(RecordingTab::Audio);

    // A preview with two voices, one confirmed, so there are proposed rows,
    // skipped rows and a button under each voice.
    for selector in [
        "label-source",
        "label-person",
        "label-person-person",
        "label-whole",
        "label-preview",
        "label-voice-0",
        "label-preview",
        "label-show-skipped",
    ] {
        choose(&mut visual, selector);
    }
    // Each button with the result list that holds it. Voice buttons stay put.
    let buttons = [
        (
            "label-show-proposed",
            "label-hear-turn-00",
            "blocked:label-hear-turn-00",
            "turn-00",
        ),
        (
            "label-show-skipped",
            "label-hear-turn-20",
            "blocked:label-hear-turn-20",
            "turn-20",
        ),
        (
            "label-show-skipped",
            "label-voice-hear-0-turn-00",
            "blocked:label-voice-hear-0-turn-00",
            "turn-00",
        ),
    ];
    let original = cx.update(|cx| (**view.read(cx).detail.as_ref().unwrap()).clone());
    let show = |damage: &dyn Fn(&mut crate::RecordingDetail)| {
        let mut detail = original.clone();
        damage(&mut detail);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.detail = Some(crate::reader::Document::new(detail));
                view.refresh_reader_matches();
                cx.notify();
            })
        });
    };
    let heard = || {
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.source_label.form.as_mut().unwrap().heard.take()
            })
        })
    };

    for (damage, reason) in [
        (remove as Damage, "reason:AudioRemoved"),
        (lose, "reason:AudioMissing"),
        (unalign, "reason:AudioNotAligned"),
        (untime, "reason:NoSpeechTiming"),
        (open_ended, "reason:NoSpeechTiming"),
    ] {
        show(&damage);
        tab(RecordingTab::Audio);
        for (list, button, blocked, _) in buttons {
            choose(&mut visual, list);
            assert!(shows(&mut visual, blocked), "{button}: {reason}");
            hover_explains(&mut visual, button, reason);
            choose(&mut visual, button);
            assert_eq!(heard(), None, "{button}: {reason}");
        }
        tab(RecordingTab::Transcript);
        hover_explains(&mut visual, "play-segment-turn-00", reason);
    }

    // Playable turns: aligned audio, and source-only timing without alignment.
    fn source_only(detail: &mut crate::RecordingDetail) {
        unalign(detail);
        for segment in &mut detail.segments {
            segment.evidence["timing_space"] = "track_local_only".into();
        }
    }
    fn untouched(_: &mut crate::RecordingDetail) {}
    for damage in [untouched as Damage, source_only] {
        show(&damage);
        tab(RecordingTab::Audio);
        for (list, button, blocked, turn) in buttons {
            choose(&mut visual, list);
            assert!(!shows(&mut visual, blocked), "{button}");
            choose(&mut visual, button);
            assert_eq!(heard().as_deref(), Some(turn), "{button}");
        }
        tab(RecordingTab::Transcript);
        assert!(!shows(&mut visual, "blocked:play-segment-turn-00"));
    }

    // Labels play their own source only. The reader can still play the
    // conversation from the other one.
    show(&|detail| {
        detail.tracks.iter_mut().for_each(|t| {
            t.available = t.id != "label-mic";
        })
    });
    tab(RecordingTab::Audio);
    for (list, button, _, _) in buttons {
        choose(&mut visual, list);
        hover_explains(&mut visual, button, "reason:AudioMissing");
    }
    tab(RecordingTab::Transcript);
    hover_explains(&mut visual, "play-segment-turn-00", "reason:AudioMissing");
}
