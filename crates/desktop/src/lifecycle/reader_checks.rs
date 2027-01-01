//! The reader as one continuous list: scrolling, keys, jumps, anchors and an
//! editor draft, over synthetic rows of differing heights.
use super::reader_benchmark::transcript;
use super::transcript_review_checks::{bounds, click, context, press};
use super::*;
use gpui::{Modifiers, ScrollDelta, ScrollWheelEvent, point, px};
use jesinia_application::LibraryWrites;

const ID: &str = "reader-checks";
const ROWS: usize = 300;

#[test]
fn long_transcript_is_one_continuous_list_that_keeps_its_place() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store.import(&transcript(ID, ROWS)).await.unwrap();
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
    visual.simulate_resize(gpui::size(px(1100.), px(760.)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.detail.is_some() && !view.busy()
        })
    });

    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    // The first row on screen and how far into it the viewport starts.
    let top = |visual: &mut VisualTestContext| {
        draw(visual);
        visual.update(|_, cx| {
            let top = view.read(cx).reader_list.logical_scroll_top();
            (top.item_ix, top.offset_in_item)
        })
    };
    let on_screen = |visual: &mut VisualTestContext, row: usize| {
        draw(visual);
        visual.update(|_, cx| {
            let list = &view.read(cx).reader_list;
            let viewport = list.viewport_bounds();
            list.bounds_for_item(row).is_some_and(|bounds| {
                bounds.top() < viewport.bottom() && bounds.bottom() > viewport.top()
            })
        })
    };
    let built =
        |visual: &mut VisualTestContext| visual.update(|_, cx| view.read(cx).rows_built.get());
    let wheel = |visual: &mut VisualTestContext, delta: f32| {
        let body = visual.update(|_, cx| view.read(cx).reader_list.viewport_bounds());
        visual.simulate_event(ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
            modifiers: Modifiers::none(),
            ..Default::default()
        });
    };

    draw(&mut visual);
    assert_eq!(
        visual.update(|_, cx| view.read(cx).reader_list.item_count()),
        ROWS
    );
    assert!(visual.debug_bounds("next-segments").is_none());

    // Wheel scrolling runs straight through the old page boundary, one row
    // after the next, building only rows near the viewport.
    let mut previous = 0;
    let mut seen = std::collections::BTreeSet::new();
    while previous < 45 {
        let before = built(&mut visual);
        wheel(&mut visual, -60.);
        let (row, _) = top(&mut visual);
        assert!(
            row >= previous && row <= previous + 1,
            "{previous} to {row}"
        );
        assert!(built(&mut visual) - before < 60);
        seen.insert(row);
        previous = row;
    }
    assert!([39, 40, 41].iter().all(|row| seen.contains(row)));

    // Keys reach both ends; upward movement stays near where it started even
    // though most rows above have never been measured.
    click(&mut visual, "current-transcript-tab");
    press(&mut visual, "end");
    assert!(on_screen(&mut visual, ROWS - 1));
    let (end, _) = top(&mut visual);
    press(&mut visual, "pageup");
    let (paged, _) = top(&mut visual);
    assert!(paged < end && paged > end - 20, "{end} to {paged}");
    press(&mut visual, "pagedown");
    assert!(on_screen(&mut visual, ROWS - 1));
    wheel(&mut visual, 4000.);
    let (flung, _) = top(&mut visual);
    assert!(flung > ROWS / 2 && flung < end, "{flung}");
    press(&mut visual, "home");
    assert_eq!(top(&mut visual), (0, px(0.)));

    // A far row goes to the top, following rows stay visible, and so does the last.
    for row in [200, 201, 202, 203, 204, 205, ROWS - 1, 40, 41, 0] {
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.show_reader_row(row);
                cx.notify();
            })
        });
        assert!(on_screen(&mut visual, row), "row {row}");
    }

    // A width change keeps the top row, and a large upward scroll afterwards
    // travels its full distance, not only through the rows measured above.
    visual.update(|_, cx| view.update(cx, |view, _| view.show_reader_row(150)));
    draw(&mut visual);
    wheel(&mut visual, -20.);
    let anchored = top(&mut visual);
    assert_eq!(anchored.0, 150);
    visual.simulate_resize(gpui::size(px(900.), px(760.)));
    assert_eq!(top(&mut visual).0, 150);
    visual.simulate_resize(gpui::size(px(1100.), px(760.)));
    assert_eq!(top(&mut visual).0, 150);
    wheel(&mut visual, 1500.);
    let (after_resize, _) = top(&mut visual);
    assert!((100..142).contains(&after_resize), "{after_resize}");

    // Refreshed data and a changed presentation keep the same segment on top.
    visual.update(|_, cx| view.update(cx, |view, _| view.show_reader_row(150)));
    draw(&mut visual);
    wheel(&mut visual, -20.);
    let anchored = top(&mut visual);
    cx.update(|cx| view.update(cx, |view, cx| view.meeting_recording_changed(ID.into(), cx)));
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(top(&mut visual), anchored);
    cx.update(|cx| view.update(cx, |view, _| view.reset_reader_rows(false)));
    assert_eq!(top(&mut visual), anchored);

    // A filter starts at its first match; clearing it restores every row.
    let query = |visual: &mut VisualTestContext, text: &str| {
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.transcript_query = text.into();
                view.refresh_reader_matches();
                cx.notify();
            })
        });
        draw(visual);
        visual.update(|_, cx| view.read(cx).reader_list.item_count())
    };
    assert_eq!(query(&mut visual, "needle"), 3);
    assert!(on_screen(&mut visual, 0));
    assert_eq!(query(&mut visual, ""), ROWS);
    assert_eq!(top(&mut visual), (0, px(0.)));

    // The editor keeps its draft and focus while scrolled far away, typing does
    // not rebuild the transcript, and keys leave the reader where it is.
    visual.update(|_, cx| view.update(cx, |view, _| view.show_reader_row(60)));
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.editing_segment = Some("row-60".into());
            view.edit_text
                .update(cx, |input, cx| input.set_value("Draft", window, cx));
            view.edit_text.focus_handle(cx).focus(window, cx);
            view.reset_reader_rows(false);
            cx.notify();
        })
    });
    draw(&mut visual);
    assert!(on_screen(&mut visual, 60));
    let before = built(&mut visual);
    visual.simulate_input(" kept");
    draw(&mut visual);
    assert!(built(&mut visual) - before < 200);
    for _ in 0..12 {
        wheel(&mut visual, -400.);
        draw(&mut visual);
    }
    assert!(!on_screen(&mut visual, 60));
    visual.simulate_input(" away");
    let scrolled = top(&mut visual);
    press(&mut visual, "home");
    assert_eq!(top(&mut visual), scrolled);
    visual.update(|window, cx| {
        let view = view.read(cx);
        assert!(view.edit_text.focus_handle(cx).is_focused(window));
        assert_eq!(view.editing_segment.as_deref(), Some("row-60"));
        assert_eq!(view.edit_text.read(cx).value().matches("away").count(), 1);
        assert_eq!(view.edit_text.read(cx).value().matches("kept").count(), 1);
    });
}

#[test]
fn reading_mode_groups_sources_and_keeps_shared_position() {
    use jesinia_domain::{AudioTrack, SpeakerInterval, TrackKind, reconciliation::reconcile};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store.import(&transcript(ID, ROWS)).await.unwrap();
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
    visual.simulate_resize(gpui::size(px(1100.), px(760.)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.detail.is_some() && !view.busy()
        })
    });

    let mut detail = cx.update(|cx| (**view.read(cx).detail.as_ref().unwrap()).clone());
    let track = |id: &str, kind: TrackKind| AudioTrack {
        id: id.into(),
        recording_id: ID.into(),
        kind,
        path: "fixture".into(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(ROWS as i64 * 2000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    detail.tracks = vec![
        track("system", TrackKind::System),
        track("mic", TrackKind::Microphone),
    ];
    for (index, segment) in detail.segments.iter_mut().enumerate() {
        segment.track_id = Some(
            if (index / 2) % 2 == 0 {
                "system"
            } else {
                "mic"
            }
            .into(),
        );
        segment.run_id = "run".into();
        segment.speaker_claim = None;
        segment.start_ms = Some(index as i64 * 2000);
        segment.end_ms = Some(index as i64 * 2000 + 1800);
        segment.text = format!("Row {index} words.");
        segment.evidence = serde_json::json!({});
    }
    let intervals: Vec<_> = (0..ROWS / 2)
        .filter(|pair| pair % 2 == 0)
        .map(|pair| {
            let first = pair * 2;
            SpeakerInterval {
                start_ms: first as i64 * 2000,
                end_ms: (first + 1) as i64 * 2000 + 1800,
                speaker: "system:SPEAKER_00".into(),
                track_id: Some("system".into()),
            }
        })
        .collect();
    detail.attributions = reconcile(&detail.segments, &intervals);
    detail.corrections.clear();
    detail.word_attributions.clear();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.detail = Some(crate::reader::Document::new(detail));
            view.refresh_reader_matches();
            cx.notify();
        })
    });
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    let query = |visual: &mut VisualTestContext, text: &str| {
        visual.update(|_, cx| {
            view.update(cx, |view, cx| {
                view.transcript_query = text.into();
                view.refresh_reader_matches();
                cx.notify();
            })
        });
        draw(visual);
    };

    draw(&mut visual);
    assert_eq!(cx.update(|cx| view.read(cx).reader_list.item_count()), ROWS);
    assert_eq!(
        cx.update(|cx| view.read(cx).paragraph_list.item_count()),
        ROWS / 2
    );

    // Segments is the default; a segment inside a grouped paragraph maps to
    // that paragraph when Reading opens.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.show_reader_row(125);
            cx.notify();
        })
    });
    draw(&mut visual);
    assert_eq!(
        cx.update(|cx| view.read(cx).reader_list.logical_scroll_top().item_ix),
        125
    );
    click(&mut visual, "reading-view");
    draw(&mut visual);
    assert_eq!(
        cx.update(|cx| view.read(cx).paragraph_list.logical_scroll_top().item_ix),
        62
    );
    let paragraph = bounds(&mut visual, "reading-paragraph-62");
    assert!(paragraph.top() >= px(0.));
    bounds(&mut visual, "paragraph-text-62");
    bounds(&mut visual, "play-paragraph-62");

    // Search filters paragraphs through the same corrected text, and clearing
    // it returns to the start of the Reading list.
    query(&mut visual, "row 125 words");
    assert_eq!(cx.update(|cx| view.read(cx).paragraph_list.item_count()), 1);
    assert_eq!(
        cx.update(|cx| view.read(cx).paragraph_matches.to_vec()),
        vec![62]
    );
    bounds(&mut visual, "paragraph-text-62");
    // The same search filter and its position carry across the mode switch.
    click(&mut visual, "segments-view");
    draw(&mut visual);
    assert_eq!(cx.update(|cx| view.read(cx).reader_list.item_count()), 1);
    assert_eq!(
        cx.update(|cx| view.read(cx).reader_list.logical_scroll_top().item_ix),
        0
    );
    click(&mut visual, "reading-view");
    draw(&mut visual);
    assert_eq!(cx.update(|cx| view.read(cx).paragraph_list.item_count()), 1);
    assert_eq!(
        cx.update(|cx| view.read(cx).paragraph_list.logical_scroll_top().item_ix),
        0
    );
    bounds(&mut visual, "paragraph-text-62");
    query(&mut visual, "not present");
    assert_eq!(cx.update(|cx| view.read(cx).paragraph_list.item_count()), 0);
    assert!(visual.debug_bounds("paragraph-text-62").is_none());
    query(&mut visual, "");
    assert_eq!(
        cx.update(|cx| view.read(cx).paragraph_list.item_count()),
        ROWS / 2
    );
    assert_eq!(
        cx.update(|cx| view.read(cx).paragraph_list.logical_scroll_top().item_ix),
        0
    );

    // A paragraph maps back to its first segment when Segments opens again.
    visual.update(|_, cx| {
        view.update(cx, |view, _| view.show_paragraph_row(62));
    });
    draw(&mut visual);
    click(&mut visual, "segments-view");
    draw(&mut visual);
    assert_eq!(
        cx.update(|cx| view.read(cx).reader_list.logical_scroll_top().item_ix),
        124
    );
    click(&mut visual, "reading-view");
    draw(&mut visual);
    assert_eq!(
        cx.update(|cx| view.read(cx).paragraph_list.logical_scroll_top().item_ix),
        62
    );

    // Playback follow finds the paragraph containing the active segment.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.conversation.active_row = Some(241);
            view.reveal_playing_row();
            cx.notify();
        })
    });
    draw(&mut visual);
    assert_eq!(
        cx.update(|cx| view.read(cx).paragraph_list.logical_scroll_top().item_ix),
        120
    );

    // Wheel scrolling in Reading suspends playback follow just as in Segments.
    cx.update(|cx| {
        view.update(cx, |view, _| {
            view.conversation.running = true;
        })
    });
    let body = cx.update(|cx| view.read(cx).paragraph_list.viewport_bounds());
    visual.simulate_event(ScrollWheelEvent {
        position: body.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
        modifiers: Modifiers::none(),
        ..Default::default()
    });
    draw(&mut visual);
    assert!(!cx.update(|cx| view.read(cx).conversation.following()));
}

#[test]
fn source_qualified_speakers_and_reasons_fit_narrow_readers() {
    use jesinia_domain::{AudioTrack, SpeakerInterval, TrackKind, reconciliation::reconcile};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store.import(&transcript(ID, 3)).await.unwrap();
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
    visual.simulate_resize(gpui::size(px(1100.), px(900.)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.detail.is_some() && !view.busy()
        })
    });
    let mut detail = cx.update(|cx| (**view.read(cx).detail.as_ref().unwrap()).clone());
    let track = |id: &str| AudioTrack {
        id: id.into(),
        recording_id: ID.into(),
        kind: TrackKind::System,
        path: "fixture".into(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(10_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    detail.tracks = vec![track("first"), track("second")];
    for (row, segment) in detail.segments.iter_mut().enumerate() {
        segment.track_id = Some("second".into());
        segment.speaker_claim = None;
        segment.start_ms = Some(row as i64 * 1000);
        segment.end_ms = Some(row as i64 * 1000 + 1000);
        segment.evidence = serde_json::json!({});
    }
    let voice = |start_ms, end_ms, n| SpeakerInterval {
        start_ms,
        end_ms,
        speaker: format!("second:SPEAKER_0{n}"),
        track_id: Some("second".into()),
    };
    detail.attributions = reconcile(
        &detail.segments,
        &[
            voice(0, 1000, 0),
            voice(1000, 1800, 0),
            voice(1400, 2000, 1),
        ],
    );
    // A group label is not a person, even with a long name.
    detail.corrections.push(jesinia_domain::Correction {
        id: "group-label".into(),
        segment_id: detail.segments[2].id.clone(),
        profile_id: None,
        replacement_text: None,
        action: "group".into(),
        created_at: "now".into(),
        batch: Some(jesinia_domain::CorrectionBatch {
            id: "batch".into(),
            size: 1,
            group: Some("Synthetic mixed room with several unnamed participants".into()),
        }),
    });
    assert_eq!(
        crate::reader::Document::new(detail.clone())
            .anonymous_speaker_label(Some("second"), "second:SPEAKER_00"),
        "System audio 2 speaker 1"
    );
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.detail = Some(crate::reader::Document::new(detail));
            view.refresh_reader_matches();
            cx.notify();
        })
    });
    // Collapsed Segments stays quiet: reasons and details open with Edit.
    let partial = cx.update(|cx| {
        view.read(cx).detail.as_ref().unwrap().segments[1]
            .id
            .clone()
    });
    let details: &'static str = Box::leak(format!("speaker-details-{partial}").into_boxed_str());
    let edit: &'static str = Box::leak(format!("edit-segment-{partial}").into_boxed_str());
    let play: &'static str = Box::leak(format!("play-segment-{partial}").into_boxed_str());
    let copy: &'static str = Box::leak(format!("copy-segment-{partial}").into_boxed_str());
    let editor: &'static str = Box::leak(format!("segment-editor-{partial}").into_boxed_str());
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("speaker-explanation-1").is_none());
    assert!(visual.debug_bounds(details).is_none());
    click(&mut visual, edit);
    visual.run_until_parked();
    click(&mut visual, details);
    visual.run_until_parked();
    // The smallest window, both sides of the column layout, and a wide one.
    for width in [560., 720., 900., 1100., 1440.] {
        visual.simulate_resize(gpui::size(px(width), px(900.)));
        visual.run_until_parked();
        let reader = bounds(&mut visual, "current-reader-body");
        for selector in [
            "speaker-label-0",
            "speaker-label-1",
            "speaker-label-2",
            "current-segment-0",
            "current-segment-1",
            "current-segment-2",
            "speaker-explanation-1",
            "speaker-evidence-1",
            play,
            copy,
            details,
            editor,
        ] {
            let rect = bounds(&mut visual, selector);
            assert!(
                rect.left() >= reader.left()
                    && rect.right() <= reader.right() + px(1.)
                    && rect.right() <= px(width),
                "{width}: {selector} {rect:?} leaves {reader:?}"
            );
        }
        for (label, text) in [
            ("speaker-label-0", "current-segment-0"),
            ("speaker-label-1", "current-segment-1"),
            ("speaker-label-2", "current-segment-2"),
        ] {
            let (label, text) = (bounds(&mut visual, label), bounds(&mut visual, text));
            assert!(
                label.right() <= text.left() + px(1.) || label.bottom() <= text.top() + px(1.),
                "{width}: {label:?} covers {text:?}"
            );
        }
    }
}

#[test]
fn unresolved_segments_offer_listening_identifying_and_evidence_by_click() {
    use jesinia_domain::{
        AudioTrack, SpeakerInterval, TrackKind, TranscriptSegment, reconciliation::reconcile,
    };
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    std::fs::copy(root.join("fixture.wav"), root.join("voice.wav")).unwrap();
    runtime.block_on(async {
        let mut bundle = transcript(ID, 2);
        bundle.tracks = vec![AudioTrack {
            id: "voice".into(),
            recording_id: ID.into(),
            kind: TrackKind::System,
            path: root.join("voice.wav").display().to_string(),
            start_offset_ms: Some(0),
            sample_rate: Some(16000),
            duration_ms: Some(1000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: serde_json::json!({}),
        }];
        bundle.segments = bundle
            .segments
            .into_iter()
            .enumerate()
            .map(|(row, segment)| TranscriptSegment {
                track_id: Some("voice".into()),
                speaker_claim: None,
                start_ms: Some(row as i64 * 500),
                end_ms: Some(row as i64 * 500 + 500),
                evidence: serde_json::json!({}),
                ..segment
            })
            .collect();
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store.import(&bundle).await.unwrap();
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
    visual.simulate_resize(gpui::size(px(1100.), px(900.)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    let settled = |cx: &TestAppContext| {
        until(cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.detail.is_some() && !view.busy() && view.speaker_queue_view.settled()
            })
        })
    };
    settled(&cx);
    // The first segment is only partly covered; the second has one clear voice.
    let id = cx.update(|cx| {
        view.update(cx, |view, cx| {
            let mut detail = (**view.detail.as_ref().unwrap()).clone();
            let voice = |start_ms, end_ms| SpeakerInterval {
                start_ms,
                end_ms,
                speaker: "voice:SPEAKER_00".into(),
                track_id: Some("voice".into()),
            };
            detail.attributions = reconcile(&detail.segments, &[voice(0, 200), voice(500, 1000)]);
            let id = detail.segments[0].id.clone();
            view.detail = Some(crate::reader::Document::new(detail));
            view.refresh_reader_matches();
            view.reset_reader_rows(true);
            cx.notify();
            id
        })
    });
    let selector =
        |prefix: &str| -> &'static str { Box::leak(format!("{prefix}-{id}").into_boxed_str()) };
    let (edit, play, copy, details, unknown) = (
        selector("edit-segment"),
        selector("play-segment"),
        selector("copy-segment"),
        selector("speaker-details"),
        selector("unknown"),
    );
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("speaker-explanation-0").is_none());
    assert!(visual.debug_bounds("speaker-explanation-1").is_none());
    assert!(visual.debug_bounds(details).is_none());
    assert!(visual.debug_bounds(play).is_none());
    assert!(visual.debug_bounds(copy).is_none());
    bounds(&mut visual, edit);

    click(&mut visual, edit);
    visual.run_until_parked();
    assert_eq!(
        cx.update(|cx| view.read(cx).editing_segment.clone()),
        Some(id.clone())
    );
    let words = cx.update(|cx| view.read(cx).edit_text.read(cx).value().to_string());
    assert_eq!(
        words,
        cx.update(|cx| view.read(cx).detail.as_ref().unwrap().text(0).to_owned())
    );
    bounds(&mut visual, "speaker-explanation-0");
    assert!(visual.debug_bounds("speaker-evidence-0").is_none());
    bounds(&mut visual, details);
    bounds(&mut visual, play);
    bounds(&mut visual, copy);
    bounds(&mut visual, unknown);

    click(&mut visual, details);
    visual.run_until_parked();
    bounds(&mut visual, "speaker-evidence-0");
    click(&mut visual, details);
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("speaker-evidence-0").is_none());

    click(&mut visual, play);
    until(&cx, |_| {
        cx.update(|cx| view.read(cx).segment_playback_label(ID, &id) == "Replay")
    });
    settled(&cx);
    assert_eq!(
        std::fs::read_to_string(root.join("interval-plays")).unwrap(),
        format!("{} 0 500\n", root.join("voice.wav").display())
    );

    // An unsaved draft keeps the editor open for another row's Edit.
    let other_edit = {
        let other = cx.update(|cx| {
            view.read(cx).detail.as_ref().unwrap().segments[1]
                .id
                .clone()
        });
        Box::leak(format!("edit-segment-{other}").into_boxed_str()) as &'static str
    };
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx))
        })
    });
    click(&mut visual, other_edit);
    visual.run_until_parked();
    assert_eq!(
        cx.update(|cx| view.read(cx).editing_segment.clone()),
        Some(id.clone())
    );
    assert_eq!(
        cx.update(|cx| view.read(cx).edit_text.read(cx).value().to_string()),
        "Unsaved draft"
    );
    bounds(&mut visual, "edit-blocked-1");

    // Naming the voice in the editor, here as Unknown, settles the notice.
    click(&mut visual, unknown);
    settled(&cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.update(|cx| {
        view.read(cx).detail.as_ref().unwrap().row_corrections[0]
            .speaker
            .is_some()
    }));
    assert!(visual.debug_bounds("speaker-explanation-0").is_none());
    assert!(visual.debug_bounds(details).is_none());
}

#[test]
fn another_rows_editor_waits_until_an_unsaved_draft_is_saved_or_closed() {
    use jesinia_domain::{
        AudioTrack, SpeakerInterval, TrackKind, TranscriptSegment, reconciliation::reconcile,
    };
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    runtime.block_on(async {
        let mut bundle = transcript(ID, 2);
        bundle.tracks = vec![AudioTrack {
            id: "voice".into(),
            recording_id: ID.into(),
            kind: TrackKind::System,
            path: "fixture".into(),
            start_offset_ms: Some(0),
            sample_rate: Some(16000),
            duration_ms: Some(1000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: serde_json::json!({}),
        }];
        bundle.segments = bundle
            .segments
            .into_iter()
            .enumerate()
            .map(|(row, segment)| TranscriptSegment {
                track_id: Some("voice".into()),
                speaker_claim: None,
                start_ms: Some(row as i64 * 500),
                end_ms: Some(row as i64 * 500 + 500),
                evidence: serde_json::json!({}),
                ..segment
            })
            .collect();
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store.import(&bundle).await.unwrap();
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
    // Tall enough that both rows stay on screen with an editor open.
    visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    let settled = |cx: &TestAppContext| {
        until(cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.detail.is_some() && !view.busy() && view.speaker_queue_view.settled()
            })
        })
    };
    // Both rows are only partly covered, so both offer Identify. A reload after
    // saving drops these synthetic attributions, so they are applied again.
    let unresolved = |cx: &TestAppContext| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                let mut detail = (**view.detail.as_ref().unwrap()).clone();
                let voice = |start_ms, end_ms| SpeakerInterval {
                    start_ms,
                    end_ms,
                    speaker: "voice:SPEAKER_00".into(),
                    track_id: Some("voice".into()),
                };
                detail.attributions =
                    reconcile(&detail.segments, &[voice(0, 200), voice(500, 700)]);
                view.detail = Some(crate::reader::Document::new(detail));
                view.refresh_reader_matches();
                view.reset_reader_rows(false);
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    settled(&cx);
    unresolved(&cx);
    let ids = cx.update(|cx| {
        let detail = view.read(cx).detail.as_ref().unwrap();
        [detail.segments[0].id.clone(), detail.segments[1].id.clone()]
    });
    let selector = |prefix: &str, row: usize| -> &'static str {
        Box::leak(format!("{prefix}-{}", ids[row]).into_boxed_str())
    };
    let editing = |cx: &TestAppContext| cx.update(|cx| view.read(cx).editing_segment.clone());
    let draft =
        |cx: &TestAppContext| cx.update(|cx| view.read(cx).edit_text.read(cx).value().to_string());
    let press_button = |visual: &mut VisualTestContext, selector| {
        click(visual, selector);
        visual.run_until_parked();
    };
    let type_draft = |visual: &mut VisualTestContext, words: String| {
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.edit_text
                    .update(cx, |input, cx| input.set_value(words, window, cx))
            })
        });
    };
    let blocked = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds(selector).is_some()
    };

    {
        let action = "edit-segment";
        // An untouched editor moves freely.
        press_button(&mut visual, selector(action, 0));
        assert_eq!(editing(&cx).as_ref(), Some(&ids[0]), "{action}");
        press_button(&mut visual, selector(action, 1));
        assert_eq!(editing(&cx).as_ref(), Some(&ids[1]), "{action}");

        // A draft stays put until Close.
        // Distinct per action, so each draft differs from the saved words.
        let closing = format!("Draft to close after {action}");
        let saving = format!("Draft to save after {action}");
        type_draft(&mut visual, closing.clone());
        press_button(&mut visual, selector(action, 0));
        assert_eq!(editing(&cx).as_ref(), Some(&ids[1]), "{action}");
        assert_eq!(draft(&cx), closing);
        assert!(blocked(&mut visual, "edit-blocked-0"), "{action}");
        press_button(&mut visual, selector("edit-segment", 1));
        assert_eq!(editing(&cx), None);
        press_button(&mut visual, selector(action, 0));
        assert_eq!(editing(&cx).as_ref(), Some(&ids[0]), "{action}");
        assert!(!blocked(&mut visual, "edit-blocked-0"));

        // A draft stays put until it is saved.
        type_draft(&mut visual, saving.clone());
        press_button(&mut visual, selector(action, 1));
        assert_eq!(editing(&cx).as_ref(), Some(&ids[0]), "{action}");
        assert_eq!(draft(&cx), saving);
        assert!(blocked(&mut visual, "edit-blocked-1"), "{action}");
        press_button(&mut visual, selector("save-text", 0));
        settled(&cx);
        assert_eq!(editing(&cx), None);
        assert_eq!(
            cx.update(|cx| view.read(cx).detail.as_ref().unwrap().text(0).to_owned()),
            saving
        );
        unresolved(&cx);
        press_button(&mut visual, selector(action, 1));
        assert_eq!(editing(&cx).as_ref(), Some(&ids[1]), "{action}");
        assert!(!blocked(&mut visual, "edit-blocked-1"));
        press_button(&mut visual, selector("edit-segment", 1));
    }
}

struct SegmentsFixture {
    _fixture: tempfile::TempDir,
    cx: TestAppContext,
    view: Entity<Workbench>,
    visual: VisualTestContext,
    _runtime: Arc<tokio::runtime::Runtime>,
    _release: crate::lifecycle::desktop_tests::ReleaseOnDrop,
}

fn open_segments_fixture(width: f32, height: f32) -> SegmentsFixture {
    use jesinia_application::speakers::SpeakerWrites;
    use jesinia_domain::{
        AudioTrack, SpeakerInterval, SpeakerProfile, TrackKind, TranscriptSegment,
        reconciliation::reconcile,
    };
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    std::fs::copy(root.join("fixture.wav"), root.join("voice.wav")).unwrap();
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        let track = AudioTrack {
            id: "voice".into(),
            recording_id: ID.into(),
            kind: TrackKind::System,
            path: root.join("voice.wav").display().to_string(),
            start_offset_ms: Some(0),
            sample_rate: Some(16000),
            duration_ms: Some(10_000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: serde_json::json!({}),
        };
        let mut bundle = transcript(ID, 3);
        bundle.tracks = vec![track];
        bundle.segments = bundle
            .segments
            .into_iter()
            .enumerate()
            .map(|(row, segment)| {
                let start = row as i64 * 1000;
                let end = start + 1000;
                TranscriptSegment {
                    track_id: Some("voice".into()),
                    speaker_claim: None,
                    start_ms: Some(start),
                    end_ms: Some(end),
                    evidence: serde_json::json!({
                        "local_start_ms": start,
                        "local_end_ms": end,
                    }),
                    ..segment
                }
            })
            .collect();
        store.import(&bundle).await.unwrap();
        for (id, name) in [("alex", "Alex"), ("sam", "Sam")] {
            store
                .create_profile(&SpeakerProfile {
                    id: id.into(),
                    name: name.into(),
                    created_at: "2026-01-01".into(),
                })
                .await
                .unwrap();
        }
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
    let release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(width), px(height)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.detail.is_some() && !view.busy()
        })
    });
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.refresh_profiles(cx);
            let mut detail = (**view.detail.as_ref().unwrap()).clone();
            let voice = |start_ms, end_ms, speaker: &str| SpeakerInterval {
                start_ms,
                end_ms,
                speaker: format!("voice:{speaker}"),
                track_id: Some("voice".into()),
            };
            detail.attributions = reconcile(
                &detail.segments,
                &[
                    voice(0, 400, "SPEAKER_00"),
                    voice(1000, 1600, "SPEAKER_00"),
                    voice(1400, 2000, "SPEAKER_01"),
                    voice(2000, 3000, "SPEAKER_00"),
                ],
            );
            view.detail = Some(crate::reader::Document::new(detail));
            view.refresh_reader_matches();
            view.reset_reader_rows(true);
            cx.notify();
        })
    });
    until(&cx, |_| cx.update(|cx| view.read(cx).profiles.len() >= 2));
    visual.run_until_parked();
    SegmentsFixture {
        _fixture: fixture,
        cx,
        view,
        visual,
        _runtime: runtime,
        _release: release,
    }
}

#[test]
fn segments_collapsed_stays_quiet_and_editor_spans_the_row_below_the_header() {
    let mut app = open_segments_fixture(1240., 900.);
    app.visual.update(|window, cx| window.draw(cx).clear(cx));
    for row in 0..3 {
        let label = |prefix: &str| -> &'static str {
            Box::leak(format!("{prefix}-{row}").into_boxed_str())
        };
        bounds(&mut app.visual, label("segment-time"));
        bounds(&mut app.visual, label("speaker-label"));
        bounds(&mut app.visual, label("current-segment"));
        let id = app.cx.update(|cx| {
            app.view.read(cx).detail.as_ref().unwrap().segments[row]
                .id
                .clone()
        });
        let edit = Box::leak(format!("edit-segment-{id}").into_boxed_str());
        bounds(&mut app.visual, edit);
        for absent in [
            Box::leak(format!("copy-segment-{id}").into_boxed_str()),
            Box::leak(format!("play-segment-{id}").into_boxed_str()),
            Box::leak(format!("identify-segment-{id}").into_boxed_str()),
            Box::leak(format!("hear-segment-{id}").into_boxed_str()),
            Box::leak(format!("speaker-details-{id}").into_boxed_str()),
            Box::leak(format!("save-text-{id}").into_boxed_str()),
            Box::leak(format!("undo-{id}").into_boxed_str()),
            Box::leak(format!("unknown-{id}").into_boxed_str()),
        ] {
            assert!(
                app.visual.debug_bounds(absent).is_none(),
                "collapsed row {row} exposed {absent}"
            );
        }
        assert!(
            app.visual
                .debug_bounds(label("speaker-explanation"))
                .is_none()
        );
        assert!(app.visual.debug_bounds(label("speaker-evidence")).is_none());
    }

    click(&mut app.visual, "edit-segment-row-0");
    app.visual.run_until_parked();
    let header = bounds(&mut app.visual, "segment-row-header-0");
    let editor = bounds(&mut app.visual, "segment-editor-row-0");
    let row = bounds(&mut app.visual, "segment-row-0");
    let edit = bounds(&mut app.visual, "edit-segment-row-0");
    assert!(
        editor.top() >= header.bottom() - px(1.),
        "editor {editor:?} did not start below header {header:?}"
    );
    assert!(
        editor.left() <= header.left() + px(1.) && editor.right() >= header.right() - px(1.),
        "editor {editor:?} did not span header {header:?}"
    );
    assert!(editor.left() <= row.left() + px(1.) && editor.right() >= row.right() - px(1.));
    assert!(editor.right() >= edit.right() - px(1.));
    for selector in [
        "play-segment-row-0",
        "copy-segment-row-0",
        "speaker-details-row-0",
        "speaker-explanation-0",
        "unknown-row-0",
        "assign-row-0-alex",
        "assign-row-0-sam",
        "naming-disclosure",
        "save-text-row-0",
        "undo-row-0",
    ] {
        let rect = bounds(&mut app.visual, selector);
        assert!(
            rect.left() >= editor.left() - px(1.) && rect.right() <= editor.right() + px(1.),
            "{selector} {rect:?} leaves editor {editor:?}"
        );
    }
}

#[test]
fn segments_editor_controls_are_reachable_by_scroll_and_keyboard_at_minimum_size() {
    let mut app = open_segments_fixture(560., 420.);
    click(&mut app.visual, "edit-segment-row-0");
    app.visual.run_until_parked();
    let reader = bounds(&mut app.visual, "current-reader-body");
    let expected = [
        "segment-row-header-0",
        "edit-segment-row-0",
        "play-segment-row-0",
        "copy-segment-row-0",
        "speaker-details-row-0",
        "unknown-row-0",
        "assign-row-0-alex",
        "assign-row-0-sam",
        "save-text-row-0",
        "undo-row-0",
        "naming-disclosure",
    ];
    for selector in expected {
        let rect = bounds(&mut app.visual, selector);
        assert!(
            rect.left() >= reader.left() && rect.right() <= reader.right() + px(1.),
            "{selector} {rect:?} leaves narrow reader {reader:?}"
        );
    }

    // Wheel scrolling reaches every control while the tall row stays in view.
    let list = app
        .cx
        .update(|cx| app.view.read(cx).reader_list.viewport_bounds());
    let mut seen = std::collections::BTreeSet::new();
    let collect = |app: &mut SegmentsFixture,
                   seen: &mut std::collections::BTreeSet<&'static str>| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        for selector in expected {
            if let Some(rect) = app.visual.debug_bounds(selector)
                && rect.top() >= list.top() - px(1.)
                && rect.bottom() <= list.bottom() + px(1.)
            {
                seen.insert(selector);
            }
        }
    };
    collect(&mut app, &mut seen);
    // Opening the editor scrolls its focused textarea into view; scroll back
    // up to the header, then all the way down through every control.
    for step in 0..160 {
        if seen.len() == expected.len() {
            break;
        }
        let dy = if step < 80 { 80. } else { -80. };
        app.visual.simulate_event(ScrollWheelEvent {
            position: list.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
            modifiers: Modifiers::none(),
            ..Default::default()
        });
        app.visual.run_until_parked();
        collect(&mut app, &mut seen);
    }
    assert_eq!(
        seen.len(),
        expected.len(),
        "scrolling did not reach every editor control: {:?}",
        expected
            .into_iter()
            .filter(|selector| !seen.contains(selector))
            .collect::<Vec<_>>()
    );

    // Keyboard traversal moves through the editor and scrolls focused controls in.
    let view = app.view.clone();
    let mut focused = Vec::new();
    let mut seen_controls = std::collections::BTreeSet::new();
    for _ in 0..40 {
        app.visual.dispatch_action(crate::NextFocus);
        app.visual.run_until_parked();
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        app.visual.run_until_parked();
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        let key = app.visual.update(|window, cx| {
            let focused = window.focused(cx)?;
            let view = view.read(cx);
            let controls = view.editor_focus.borrow();
            controls
                .iter()
                .find_map(|(key, handle)| (handle == &focused).then(|| key.clone()))
        });
        if let Some(key) = key {
            if !seen_controls.contains(key.as_str()) {
                let rect = bounds(&mut app.visual, Box::leak(key.clone().into_boxed_str()));
                assert!(
                    rect.top() >= list.top() - px(1.) && rect.bottom() <= list.bottom() + px(1.),
                    "focused {key} {rect:?} was not scrolled into {list:?}"
                );
                seen_controls.insert(key);
            }
            app.visual.update(|window, cx| {
                if let Some(handle) = window.focused(cx)
                    && !focused.iter().any(|previous| previous == &handle)
                {
                    focused.push(handle);
                }
            });
        }
    }
    for selector in [
        "play-segment-row-0",
        "copy-segment-row-0",
        "speaker-details-row-0",
        "unknown-row-0",
        "save-text-row-0",
        "transcript-input-context",
    ] {
        assert!(
            seen_controls.contains(selector),
            "keyboard traversal missed {selector}: {:?}",
            seen_controls
        );
    }
    assert!(
        focused.len() >= 6,
        "keyboard traversal reached too few controls: {} focused",
        focused.len()
    );
}
