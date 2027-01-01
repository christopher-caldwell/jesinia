//! The Speaker review queue over synthetic transcripts, driven by clicks. The
//! helper is simulated and no audio or personal data is used.
use super::reader_benchmark::transcript;
use super::transcript_review_checks::{bounds, click, context, press};
use super::*;
use crate::speaker_review::ReviewFilter;
use gpui::{Modifiers, ScrollDelta, ScrollWheelEvent, point, px};
use jesinia_application::{
    AudioPlayback, CapabilityError, LibraryWrites, LocalModels, ModelInfo, ModelSelection,
    speakers::SpeakerSuggestionReview,
};

const ID: &str = "speaker-review-checks";

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

struct Opened {
    fixture: tempfile::TempDir,
    cx: TestAppContext,
    view: gpui::Entity<Workbench>,
    visual: VisualTestContext,
    _release: crate::lifecycle::desktop_tests::ReleaseOnDrop,
}

impl Opened {
    fn settle(&self) {
        until(&self.cx, |_| {
            self.cx.update(|cx| {
                let view = self.view.read(cx);
                // The previous snapshot can still be settled between the click
                // and admission, or before its status broadcast reaches the view.
                let queue = &view.speaker_queue_view;
                view.detail.is_some()
                    && !view.busy()
                    && view.speaker_queue_enqueues.is_empty()
                    && queue.settled()
                    && queue.recording.as_deref().is_none_or(|id| {
                        view.speaker_queue.snapshot(id).map(|s| s.generation)
                            == queue.status.as_ref().map(|s| s.generation)
                    })
            })
        })
    }

    fn wait_eligibility(&mut self) {
        until(&self.cx, |_| {
            self.visual.update(|window, cx| window.draw(cx).clear(cx));
            self.cx
                .update(|cx| self.view.read(cx).speaker_eligibility_settled())
        });
    }

    fn settle_queue(&self) {
        until(&self.cx, |_| {
            self.cx
                .update(|cx| self.view.read(cx).speaker_queue_view.settled())
        });
        self.settle();
    }

    fn click(&mut self, selector: &'static str) {
        self.wait_eligibility();
        click(&mut self.visual, selector);
        self.visual.run_until_parked();
    }

    fn click_now(&mut self, selector: &'static str) {
        click(&mut self.visual, selector);
        self.visual.run_until_parked();
    }

    fn click_review_filter(&mut self, selector: &'static str) {
        if !self.shown(selector) {
            self.click("review-more-filters");
        }
        self.click(selector);
    }

    fn choose_source(&mut self, option: usize) {
        self.click("review-source-picker");
        self.click(leak(format!("review-source-option-{option}")));
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
        self.visual.debug_bounds(selector).is_some()
    }

    /// The queued segment indices.
    fn queue(&self) -> Vec<usize> {
        self.cx
            .update(|cx| self.view.read(cx).speaker_review.rows.to_vec())
    }

    fn review_top(&mut self) -> usize {
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
        self.cx.update(|cx| {
            let list = &self.view.read(cx).speaker_review.list;
            list.logical_scroll_top().item_ix
        })
    }

    fn segments_top(&mut self) -> usize {
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
        self.cx.update(|cx| {
            let list = &self.view.read(cx).reader_list;
            list.logical_scroll_top().item_ix
        })
    }
}

fn open(fixture: tempfile::TempDir, bundle: crate::ImportBundle) -> Opened {
    open_with_people(fixture, bundle, &[], None)
}

/// People, and who is Me, are saved before launch.
fn open_with_people(
    fixture: tempfile::TempDir,
    bundle: crate::ImportBundle,
    people: &[(&str, &str)],
    me: Option<&str>,
) -> Opened {
    use jesinia_application::speakers::SpeakerWrites;
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    super::recognition_checks::configure_verified_embedding(root, &runtime);
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store.import(&bundle).await.unwrap();
        for (id, name) in people {
            store
                .create_profile(&jesinia_domain::SpeakerProfile {
                    id: (*id).into(),
                    name: (*name).into(),
                    created_at: "2026-01-01".into(),
                })
                .await
                .unwrap();
        }
        if let Some(id) = me {
            assert!(store.mark_me(id).await.unwrap());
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
    visual.simulate_resize(gpui::size(px(1100.), px(900.)));
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    let mut opened = Opened {
        fixture,
        cx,
        view,
        visual,
        _release: release,
    };
    opened.settle();
    opened.wait_eligibility();
    opened
}

#[test]
fn long_queue_scrolls_filters_steps_and_keeps_its_place_across_modes() {
    use jesinia_domain::{AudioTrack, TrackKind};
    let mut bundle = transcript(ID, 300);
    let track = |id: &str| AudioTrack {
        id: id.into(),
        recording_id: ID.into(),
        kind: TrackKind::System,
        path: format!("/synthetic/{id}.wav"),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(600_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    bundle.tracks = vec![track("source-a"), track("source-b")];
    for (index, segment) in bundle.segments.iter_mut().enumerate() {
        segment.track_id = Some(
            if index % 2 == 0 {
                "source-a"
            } else {
                "source-b"
            }
            .into(),
        );
    }
    let mut app = open(tempfile::tempdir().unwrap(), bundle);

    // Opening review from the middle of Segments and leaving without moving
    // returns to the same segment.
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.show_reader_row(50);
            cx.notify();
        })
    });
    assert_eq!(app.segments_top(), 50);
    app.click("speaker-review-view");
    assert_eq!(app.queue().len(), 300);
    assert_eq!(app.review_top(), 50);
    app.click("segments-view");
    assert_eq!(app.segments_top(), 50);

    // Next moves the place, and Segments follows it.
    app.click("speaker-review-view");
    app.click("review-next-row-50");
    assert_eq!(app.review_top(), 51);
    app.click("segments-view");
    assert_eq!(app.segments_top(), 51);
    app.click("speaker-review-view");
    for area in [Area::Speakers, Area::Library] {
        app.cx.update(|cx| {
            app.view.update(cx, |view, cx| {
                view.navigate(area, cx);
                view.library_list_only = false;
            })
        });
        app.settle();
    }
    assert_eq!(app.review_top(), 51);

    for width in [560., 700., 850., 1240.] {
        app.visual.simulate_resize(gpui::size(px(width), px(900.)));
        app.visual.run_until_parked();
        let reader = bounds(&mut app.visual, "current-reader-body");
        for selector in ["speaker-review", "review-filter-open", "review-row-51"] {
            let rect = bounds(&mut app.visual, selector);
            assert!(
                rect.left() >= reader.left() && rect.right() <= reader.right() + px(1.),
                "{width}: {selector} {rect:?} leaves {reader:?}"
            );
        }
        let filters = bounds(&mut app.visual, "review-toolbar-filters");
        assert!(
            filters.bottom() <= reader.bottom(),
            "{width}: filters {filters:?} leaves {reader:?}"
        );
        let mode = bounds(&mut app.visual, "speaker-review-view");
        let identify = bounds(&mut app.visual, "rematch-start");
        let source = bounds(&mut app.visual, "review-source-picker");
        if width == 1240. {
            assert!(
                (identify.top() - mode.top()).abs() <= px(2.),
                "{width}: mode and identify do not share a row: {mode:?} {identify:?}"
            );
        } else if identify.top() < mode.top() || (identify.top() - mode.top()).abs() > px(2.) {
            assert!(
                identify.bottom() > mode.bottom(),
                "{width}: wrapped action is unreachable: {mode:?} {identify:?}"
            );
        }
        assert!(bounds(&mut app.visual, "review-list").bottom() > filters.bottom());
        if width >= 850. {
            let primary = bounds(&mut app.visual, "review-filter-open");
            assert!(
                (source.center().y - primary.center().y).abs() <= px(2.),
                "{width}: source is not with primary filters {source:?} {primary:?}"
            );
        }
        app.click("review-source-picker");
        let menu = bounds(&mut app.visual, "review-source-picker-menu");
        let viewport = app.visual.update(|window, _| window.viewport_size());
        assert!(
            menu.left() >= px(0.) && menu.right() <= viewport.width,
            "{width}: chooser outside viewport: {menu:?} {viewport:?}"
        );
        assert!(
            menu.top() >= px(-1.) && menu.bottom() <= viewport.height + px(1.),
            "{width}: chooser outside viewport: {menu:?} {viewport:?}"
        );
        let trigger = bounds(&mut app.visual, "review-source-picker");
        let aligned_left = (menu.left() - trigger.left()).abs() <= px(8.);
        let clamped_right = (menu.right() - (viewport.width - px(8.))).abs() <= px(8.);
        assert!(
            aligned_left || clamped_right,
            "{width}: chooser is not beside trigger horizontally: {menu:?} {trigger:?} {viewport:?}"
        );
        let below = (menu.top() - trigger.bottom()).abs() <= px(8.);
        let above = (menu.bottom() - trigger.top()).abs() <= px(8.);
        let clamped_top = menu.top() <= px(8.);
        assert!(
            below || above || clamped_top,
            "{width}: chooser is not beside trigger vertically: {menu:?} {trigger:?} {viewport:?}"
        );
        press(&mut app.visual, "escape");
        assert!(!app.shown("review-source-picker-menu"));
    }

    app.click("review-more-filters");
    assert!(app.shown("review-filter-confirmed"));
    app.click("review-source-picker");
    assert!(app.shown("review-source-picker-menu"));
    app.click("review-source-option-1");
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).speaker_review.source.clone())
            .as_deref(),
        Some("source-a")
    );
    app.click("review-source-picker");
    app.click("review-source-option-2");
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).speaker_review.source.clone())
            .as_deref(),
        Some("source-b")
    );
    app.click("review-source-picker");
    app.click("review-source-option-0");
    assert!(
        app.cx
            .update(|cx| app.view.read(cx).speaker_review.source.is_none())
    );
    app.click("review-source-picker");
    assert!(app.shown("review-source-picker-menu"));
    press(&mut app.visual, "escape");
    assert!(!app.shown("review-source-picker-menu"));
    app.click("review-source-picker");
    click(&mut app.visual, "recording-title");
    assert!(!app.shown("review-source-picker-menu"));

    // One continuous list: the wheel advances row by row.
    let body = app
        .cx
        .update(|cx| app.view.read(cx).speaker_review.list.viewport_bounds());
    let mut previous = app.review_top();
    for _ in 0..30 {
        app.visual.simulate_event(ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
            modifiers: Modifiers::none(),
            ..Default::default()
        });
        let row = app.review_top();
        assert!(
            row >= previous && row <= previous + 1,
            "{previous} to {row}"
        );
        previous = row;
    }
    assert!(previous > 51);
    app.click("current-transcript-tab");
    press(&mut app.visual, "home");
    assert_eq!(app.review_top(), 0);

    // Search narrows the same queue.
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.transcript_query = "needle".into();
            view.refresh_reader_matches();
            cx.notify();
        })
    });
    assert_eq!(app.queue(), [7, 107, 207]);
    app.click_review_filter("review-filter-confirmed");
    assert!(app.queue().is_empty());
    assert!(app.shown("review-empty"));
    app.click("review-filter-open");
    assert_eq!(app.queue(), [7, 107, 207]);
}

#[test]
fn queued_segments_play_keep_drafts_and_reflect_decisions() {
    use jesinia_domain::{AudioTrack, TrackKind, TranscriptSegment};
    let fixture = tempfile::tempdir().unwrap();
    // The helper writes this one-second fixture again before it is played.
    let audio = fixture.path().join("voice.wav");
    let mut bundle = transcript(ID, 3);
    let track = AudioTrack {
        id: "voice".into(),
        recording_id: ID.into(),
        kind: TrackKind::System,
        path: audio.display().to_string(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(1000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    // The last segment is on a second source of the same kind.
    bundle.tracks = vec![
        track.clone(),
        AudioTrack {
            id: "voice-2".into(),
            path: fixture.path().join("voice-2.wav").display().to_string(),
            ..track
        },
    ];
    bundle.segments = bundle
        .segments
        .into_iter()
        .enumerate()
        .map(|(row, segment)| TranscriptSegment {
            track_id: Some(if row == 2 { "voice-2" } else { "voice" }.into()),
            speaker_claim: None,
            start_ms: Some(row as i64 * 300),
            end_ms: Some(row as i64 * 300 + 300),
            evidence: serde_json::json!({}),
            ..segment
        })
        .collect();
    let ids: Vec<String> = bundle.segments.iter().map(|s| s.id.clone()).collect();
    let mut app = open(fixture, bundle);
    std::fs::copy(app.fixture.path().join("fixture.wav"), &audio).unwrap();
    let selector = |prefix: &str, row: usize| leak(format!("{prefix}-{}", ids[row]));
    let editing = |app: &Opened| {
        app.cx
            .update(|cx| app.view.read(cx).editing_segment.clone())
    };
    let draft = |app: &Opened| {
        app.cx
            .update(|cx| app.view.read(cx).edit_text.read(cx).value().to_string())
    };

    app.click("speaker-review-view");
    assert_eq!(app.queue(), [0, 1, 2]);
    assert!(app.shown("review-state-0-Unresolved"));

    app.click(selector("review-play", 0));
    until(&app.cx, |_| {
        app.cx
            .update(|cx| app.view.read(cx).segment_playback_label(ID, &ids[0]) == "Replay")
    });
    app.settle();
    assert_eq!(
        std::fs::read_to_string(app.fixture.path().join("interval-plays")).unwrap(),
        format!("{} 0 300\n", audio.display())
    );

    // The editor and its draft are the same in every mode.
    app.click(selector("review-identify", 0));
    assert_eq!(editing(&app), Some(ids[0].clone()));
    app.visual.update(|window, cx| {
        app.view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx))
        })
    });
    app.click("segments-view");
    assert_eq!(draft(&app), "Unsaved draft");
    app.click("speaker-review-view");
    assert_eq!(draft(&app), "Unsaved draft");
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    // Rows name their source as the filter does. The open editor stays queued
    // under another source, and switching modes keeps filter and draft.
    assert!(app.shown("review-row-source-0-System audio 1"));
    assert!(app.shown("review-row-source-2-System audio 2"));
    app.choose_source(2);
    assert_eq!(app.queue(), [0, 2]);
    app.click("segments-view");
    assert_eq!(draft(&app), "Unsaved draft");
    app.click("speaker-review-view");
    assert_eq!(app.queue(), [0, 2]);
    assert_eq!(editing(&app), Some(ids[0].clone()));
    assert_eq!(draft(&app), "Unsaved draft");
    app.choose_source(0);
    assert_eq!(app.queue(), [0, 1, 2]);
    app.click(selector("review-identify", 1));
    assert_eq!(editing(&app), Some(ids[0].clone()));
    assert!(app.shown("edit-blocked-1"));

    // Close discards the draft explicitly; an Unknown decision is then shown
    // and admission advances to the next turn's editor.
    app.click(selector("review-identify", 0));
    assert_eq!(editing(&app), None);
    app.click(selector("review-identify", 0));
    app.click(selector("unknown", 0));
    app.settle();
    assert_eq!(app.queue(), [1, 2]);
    assert_eq!(editing(&app), Some(ids[1].clone()));
    app.click(selector("review-identify", 1));
    assert_eq!(editing(&app), None);
    assert_eq!(app.queue(), [1, 2]);
    app.click_review_filter("review-filter-unknown");
    assert_eq!(app.queue(), [0]);
    assert!(app.shown("review-state-0-Unknown"));
    app.click("review-filter-open");

    // A saved suggestion covering two segments is pending on both. Review only
    // links to the full comparison and decides nothing itself.
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            let detail = view.detail.as_ref().unwrap();
            let covered = [&detail.segments[1], &detail.segments[2]];
            let review: SpeakerSuggestionReview = serde_json::from_value(serde_json::json!({
                "review_revision": "r",
                "eligible_segments": covered,
                "suggestion": {
                    "id": "comparison", "recording_id": ID, "track_id": "voice",
                    "start_ms": 300, "end_ms": 900, "model": "m", "revision": "1",
                    "policy": {"minimum_score": 0.8, "minimum_margin": 0.1, "minimum_examples": 1},
                    "decision": {"suggested_profile": "p", "candidates": [], "reason": "suggested"},
                    "created_at": "2026-01-01T00:00:00Z"
                }
            }))
            .unwrap();
            view.suggestion_summary
                .show_for_test(ID.into(), vec![review], vec![]);
            let anchor = view.review_anchor();
            view.refresh_review_rows(anchor);
            cx.notify();
        })
    });
    app.click("review-filter-suggested");
    assert_eq!(app.queue(), [1, 2]);
    assert!(app.shown("review-state-1-Suggested"));
    assert!(app.shown(selector("review-suggested", 1)));
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(view.speaker_review.filter, ReviewFilter::Suggested);
        let detail = view.detail.as_ref().unwrap();
        assert!(
            detail.row_corrections[1..]
                .iter()
                .all(|correction| correction.speaker.is_none())
        );
    });
}

#[test]
fn filters_count_live_profiles_groups_removed_profiles_and_unknown_apart() {
    use jesinia_application::speakers::CorrectSegmentInput;
    let bundle = transcript(ID, 4);
    let ids: Vec<String> = bundle.segments.iter().map(|s| s.id.clone()).collect();
    let mut app = open(tempfile::tempdir().unwrap(), bundle);
    let (runtime, speakers, library) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (
            view.runtime.clone(),
            view.speakers.clone(),
            view.library.clone(),
        )
    });
    let reload = |app: &Opened| {
        let detail = runtime.block_on(library.show(ID)).unwrap();
        app.cx.update(|cx| {
            app.view.update(cx, |view, cx| {
                view.receive_detail(crate::reader::Document::new(detail));
                cx.notify();
            })
        });
        app.cx.run_until_parked();
    };
    let refresh_people = |app: &Opened| {
        app.cx
            .update(|cx| app.view.update(cx, |view, cx| view.refresh_profiles(cx)));
        app.settle();
    };
    // To review, suggested, uncertain, unconfirmed, confirmed, group, Unknown.
    let counts = |app: &Opened| app.cx.update(|cx| app.view.read(cx).speaker_review.counts);
    app.click("speaker-review-view");
    assert_eq!(counts(&app), [4, 0, 0, 4, 0, 0, 0]);

    let alex = runtime
        .block_on(speakers.create("Alex Fixture"))
        .unwrap()
        .id;
    let sam = runtime.block_on(speakers.create("Sam Fixture")).unwrap().id;
    refresh_people(&app);
    for (row, profile, action) in [
        (0, Some(alex.clone()), "assign"),
        (1, Some(sam.clone()), "assign"),
        (2, None, "unknown"),
    ] {
        runtime
            .block_on(speakers.correct(CorrectSegmentInput {
                segment_id: ids[row].clone(),
                profile_id: profile,
                text: None,
                action: action.into(),
            }))
            .unwrap();
    }
    reload(&app);
    assert_eq!(counts(&app), [1, 0, 0, 1, 2, 0, 1]);
    app.click_review_filter("review-filter-confirmed");
    assert_eq!(app.queue(), [0, 1]);

    // A removed profile stops counting as confirmed, before and after the
    // transcript is read again, and isn't mistaken for an explicit Unknown.
    runtime.block_on(speakers.delete(&sam)).unwrap();
    refresh_people(&app);
    for reread in [false, true] {
        if reread {
            reload(&app);
        }
        assert_eq!(counts(&app), [2, 0, 0, 2, 1, 0, 1], "{reread}");
        assert_eq!(app.queue(), [0], "{reread}");
    }
    app.click("review-filter-open");
    assert_eq!(app.queue(), [1, 3]);
    assert!(app.shown("review-state-1-ProfileRemoved"));
    app.click_review_filter("review-filter-unknown");
    assert_eq!(app.queue(), [2]);

    // A group label is found under its own filter. It is injected last, because
    // another read would drop this synthetic correction.
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            let mut detail = (**view.detail.as_ref().unwrap()).clone();
            detail.corrections.push(jesinia_domain::Correction {
                id: "group-label".into(),
                segment_id: ids[3].clone(),
                profile_id: None,
                replacement_text: None,
                action: "group".into(),
                created_at: "now".into(),
                batch: Some(jesinia_domain::CorrectionBatch {
                    id: "batch".into(),
                    size: 1,
                    group: Some("Room".into()),
                }),
            });
            view.receive_detail(crate::reader::Document::new(detail));
            cx.notify();
        })
    });
    assert_eq!(counts(&app), [1, 0, 0, 1, 1, 1, 1]);
    app.click_review_filter("review-filter-grouped");
    assert_eq!(app.queue(), [3]);
}

#[test]
fn picked_segments_are_reviewed_on_their_own_without_losing_drafts_or_place() {
    use jesinia_domain::{AudioTrack, TrackKind, TranscriptSegment};
    let fixture = tempfile::tempdir().unwrap();
    let audio = |name: &str| fixture.path().join(name);
    let (first, second) = (audio("voice.wav"), audio("voice-2.wav"));
    let track = |id: &str, path: &Path| AudioTrack {
        id: id.into(),
        recording_id: ID.into(),
        kind: TrackKind::System,
        path: path.display().to_string(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(1000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    let mut bundle = transcript(ID, 6);
    bundle.tracks = vec![track("voice", &first), track("voice-2", &second)];
    // Even rows are on the first source, odd rows on the second.
    bundle.segments = bundle
        .segments
        .into_iter()
        .enumerate()
        .map(|(row, segment)| TranscriptSegment {
            track_id: Some(if row % 2 == 0 { "voice" } else { "voice-2" }.into()),
            speaker_claim: None,
            start_ms: Some(row as i64 * 150),
            end_ms: Some(row as i64 * 150 + 150),
            evidence: serde_json::json!({}),
            ..segment
        })
        .collect();
    let ids: Vec<String> = bundle.segments.iter().map(|s| s.id.clone()).collect();
    let mut app = open(fixture, bundle);
    std::fs::copy(app.fixture.path().join("fixture.wav"), &second).unwrap();
    let selector = |prefix: &str, row: usize| leak(format!("{prefix}-{}", ids[row]));
    // How many are selected, and how many of those the rows leave out.
    let selection = |app: &Opened| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            (
                view.selected_segments()
                    .map_or(0, |selected| selected.len()),
                view.speaker_review.selected_hidden,
            )
        })
    };
    let draft = |app: &Opened| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            (
                view.editing_segment.clone(),
                view.edit_text.read(cx).value().to_string(),
            )
        })
    };
    let search = |app: &Opened, query: &str| {
        app.cx.update(|cx| {
            app.view.update(cx, |view, cx| {
                view.transcript_query = query.into();
                view.refresh_reader_matches();
                cx.notify();
            })
        });
        app.cx.run_until_parked();
    };
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("speaker-review-view");
    assert!(!app.shown("review-selection-bar"));

    // Picked one at a time, across a source filter and a search.
    app.click(selector("review-select", 0));
    app.choose_source(2);
    assert_eq!(app.queue(), [1, 3, 5]);
    assert_eq!(selection(&app), (1, 1));
    app.click(selector("review-select", 3));
    assert_eq!(selection(&app), (2, 1));
    search(&app, "row 5.");
    assert_eq!(app.queue(), [5]);
    assert_eq!(selection(&app), (2, 2));

    // On its own the selection is in transcript order, whatever is filtered.
    assert!(app.shown("rematch-start"));
    app.click("review-selection");
    assert_eq!(app.queue(), [0, 3]);
    assert!(!app.shown("rematch-start"));
    assert_eq!(selection(&app), (2, 0));
    assert!(!app.shown("review-filter-open"));
    app.click(selector("review-play", 3));
    until(&app.cx, |_| {
        app.cx
            .update(|cx| app.view.read(cx).segment_playback_label(ID, &ids[3]) == "Replay")
    });
    app.settle();
    assert_eq!(
        std::fs::read_to_string(app.fixture.path().join("interval-plays")).unwrap(),
        format!("{} 450 150\n", second.display())
    );
    app.click(selector("review-next", 0));
    app.cx.update(|cx| {
        assert_eq!(
            app.view.read(cx).speaker_review.current.as_ref(),
            Some(&ids[3])
        )
    });
    // The selected-only action is Remove, even when Shift is still held.
    let remove = bounds(&mut app.visual, selector("review-select", 0));
    app.visual
        .simulate_click(remove.center(), Modifiers::shift());
    app.visual.run_until_parked();
    assert_eq!(app.queue(), [3]);
    app.click("review-back-to-queue");
    assert_eq!(app.queue(), [5]);
    assert!(app.shown("rematch-start"));
    search(&app, "");
    assert_eq!(app.queue(), [1, 3, 5]);

    // Small windows keep the controls inside the reader.
    for (width, height) in [(560., 520.), (720., 600.)] {
        app.visual
            .simulate_resize(gpui::size(px(width), px(height)));
        app.visual.run_until_parked();
        let reader = bounds(&mut app.visual, "current-reader-body");
        for selector in [
            "review-selection-bar",
            "review-selection",
            "review-clear-selection",
        ] {
            let rect = bounds(&mut app.visual, selector);
            assert!(
                rect.left() >= reader.left() && rect.right() <= reader.right() + px(1.),
                "{width}: {selector} {rect:?} leaves {reader:?}"
            );
        }
    }
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));

    // Clearing leaves an open draft alone.
    app.click(selector("review-identify", 1));
    app.visual.update(|window, cx| {
        app.view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx))
        })
    });
    let kept = (Some(ids[1].clone()), "Unsaved draft".to_owned());
    app.click("review-source-picker");
    press(&mut app.visual, "escape");
    assert!(!app.shown("review-source-picker-menu"));
    assert_eq!(
        draft(&app),
        kept,
        "Escape on source picker changed the open draft"
    );
    app.click("review-selection");
    assert_eq!(app.queue(), [1, 3]);
    app.click("review-clear-selection");
    assert_eq!(selection(&app), (0, 0));
    assert_eq!(app.queue(), [1, 3, 5]);
    assert_eq!(draft(&app), kept);
    app.click(selector("review-identify", 1));

    // Another recording has its own selection; coming back finds this one.
    app.click(selector("review-select", 1));
    app.click(selector("review-select", 5));
    let (runtime, library) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (view.runtime.clone(), view.library.clone())
    });
    let mut other = transcript("other-recording", 2);
    for segment in &mut other.segments {
        segment.id = format!("other-{}", segment.id);
    }
    let database = app.fixture.path().join("jesinia.db");
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&database).await.unwrap());
        store.import(&other).await.unwrap();
    });
    let visit = |app: &Opened, id: &str| {
        app.cx.update(|cx| {
            app.view
                .update(cx, |view, cx| view.open_recording(id.into(), cx))
        });
        app.settle();
    };
    visit(&app, "other-recording");
    assert_eq!(selection(&app), (0, 0));
    assert!(!app.shown("review-selection-bar"));
    visit(&app, ID);
    assert_eq!(selection(&app).0, 2);

    // A reread keeps it. A segment that is gone drops out without another
    // taking its place.
    let detail = runtime.block_on(library.show(ID)).unwrap();
    for gone in [None, Some(5)] {
        let mut detail = detail.clone();
        if let Some(row) = gone {
            detail.segments.remove(row);
        }
        app.cx.update(|cx| {
            app.view.update(cx, |view, cx| {
                view.receive_detail(crate::reader::Document::new(detail));
                cx.notify();
            })
        });
        app.cx.run_until_parked();
    }
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(
            view.selected_segments().unwrap().iter().collect::<Vec<_>>(),
            [&ids[1]]
        );
        assert_eq!(view.speaker_review.selected_dropped, 1);
        // Selecting and reviewing decided nothing.
        let detail = view.detail.as_ref().unwrap();
        assert!(detail.corrections.is_empty());
    });
}

#[test]
fn playback_stops_only_when_a_selection_change_hides_the_playing_row() {
    use jesinia_domain::{AudioTrack, TrackKind, TranscriptSegment};
    let fixture = tempfile::tempdir().unwrap();
    let paths = ["voice", "voice-2"].map(|id| fixture.path().join(format!("{id}.wav")));
    let mut bundle = transcript(ID, 2);
    bundle.tracks = ["voice", "voice-2"]
        .into_iter()
        .zip(&paths)
        .map(|(id, path)| AudioTrack {
            id: id.into(),
            recording_id: ID.into(),
            kind: TrackKind::System,
            path: path.display().to_string(),
            start_offset_ms: Some(0),
            sample_rate: Some(16000),
            duration_ms: Some(1000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: serde_json::json!({}),
        })
        .collect();
    bundle.segments = bundle
        .segments
        .into_iter()
        .enumerate()
        .map(|(row, segment)| TranscriptSegment {
            track_id: Some(if row == 0 { "voice" } else { "voice-2" }.into()),
            speaker_claim: None,
            start_ms: Some(row as i64 * 300),
            end_ms: Some(row as i64 * 300 + 300),
            evidence: serde_json::json!({}),
            ..segment
        })
        .collect();
    let ids: Vec<String> = bundle.segments.iter().map(|s| s.id.clone()).collect();
    let mut app = open(fixture, bundle);
    for path in &paths {
        std::fs::copy(app.fixture.path().join("fixture.wav"), path).unwrap();
    }
    // The simulated helper keeps playing while this file exists.
    let hold = app.fixture.path().join("hold-playback");
    std::fs::write(&hold, "").unwrap();
    let selector = |prefix: &str, row: usize| leak(format!("{prefix}-{}", ids[row]));
    let playing = |app: &Opened| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            view.playing_segment().map(str::to_owned)
        })
    };
    let play = |app: &mut Opened, row: usize| {
        app.click(selector("review-play", row));
        assert_eq!(playing(app), Some(ids[row].clone()));
    };
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("speaker-review-view");
    app.click(selector("review-select", 0));

    // Opening the selection hides an unselected playing row.
    play(&mut app, 1);
    app.click("review-selection");
    assert_eq!(app.queue(), [0]);
    assert_eq!(playing(&app), None);

    // A row that stays keeps playing through all three transitions.
    play(&mut app, 0);
    for transition in [
        "review-back-to-queue",
        "review-selection",
        "review-clear-selection",
    ] {
        app.click(transition);
        assert_eq!(playing(&app), Some(ids[0].clone()), "{transition}");
    }
    app.click(selector("review-play", 0));
    assert_eq!(playing(&app), None);

    // Back and Clear hide a selected row that the queue's filter leaves out.
    app.click(selector("review-select", 0));
    app.choose_source(2);
    assert_eq!(app.queue(), [1]);
    for transition in ["review-back-to-queue", "review-clear-selection"] {
        app.click("review-selection");
        assert_eq!(app.queue(), [0]);
        play(&mut app, 0);
        app.click(transition);
        assert_eq!(app.queue(), [1], "{transition}");
        assert_eq!(playing(&app), None, "{transition}");
    }
    std::fs::remove_file(hold).unwrap();
    app.settle();
}

#[test]
fn the_reader_marks_me_from_startup_and_follows_switch_rename_and_deletion() {
    use jesinia_application::speakers::{CorrectSegmentInput, RenameSpeakerInput};
    let bundle = transcript(ID, 3);
    let ids: Vec<String> = bundle.segments.iter().map(|s| s.id.clone()).collect();
    let mut app = open_with_people(
        tempfile::tempdir().unwrap(),
        bundle,
        &[("alex", "Alex Fixture"), ("sam", "Sam Fixture")],
        Some("alex"),
    );
    let (runtime, speakers, library) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (
            view.runtime.clone(),
            view.speakers.clone(),
            view.library.clone(),
        )
    });
    let wait_for_me = |app: &Opened, id: &str| {
        until(&app.cx, |_| {
            app.cx
                .update(|cx| app.view.read(cx).me == Some(Some(id.to_owned())))
        });
    };
    // People has not been visited.
    wait_for_me(&app, "alex");
    for (row, profile) in [(0, "alex"), (1, "sam")] {
        runtime
            .block_on(speakers.correct(CorrectSegmentInput {
                segment_id: ids[row].clone(),
                profile_id: Some(profile.into()),
                text: None,
                action: "assign".into(),
            }))
            .unwrap();
    }
    let detail = runtime.block_on(library.show(ID)).unwrap();
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.receive_detail(crate::reader::Document::new(detail));
            cx.notify();
        })
    });
    let choice = |row: usize, person: &str| leak(format!("assign-me-{}-{person}", ids[row]));

    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("segments-view");
    assert!(app.shown("segment-me-0"));
    assert!(!app.shown("segment-me-1"));
    app.click("reading-view");
    assert!(app.shown("reading-me-0"));
    assert!(!app.shown("reading-me-1"));
    app.click("speaker-review-view");
    app.click_review_filter("review-filter-confirmed");
    assert!(app.shown("review-me-0"));
    assert!(app.shown("review-state-0-Confirmed"));
    assert!(!app.shown("review-me-1"));
    app.click(leak(format!("review-identify-{}", ids[0])));
    assert!(app.shown(choice(0, "alex")));
    assert!(!app.shown(choice(0, "sam")));

    runtime.block_on(speakers.mark_me("sam")).unwrap();
    app.cx
        .update(|cx| app.view.update(cx, |view, cx| view.load_me(cx)));
    wait_for_me(&app, "sam");
    assert!(!app.shown("review-me-0"));
    assert!(app.shown("review-me-1"));
    assert!(app.shown(choice(0, "sam")));
    assert!(!app.shown(choice(0, "alex")));

    let refresh_people = |app: &Opened| {
        app.cx
            .update(|cx| app.view.update(cx, |view, cx| view.refresh_profiles(cx)));
        app.settle();
    };
    // A person actually named Me isn't labelled twice.
    runtime
        .block_on(speakers.rename(RenameSpeakerInput {
            id: "sam".into(),
            name: "Me".into(),
        }))
        .unwrap();
    refresh_people(&app);
    assert!(!app.shown("review-me-1"));
    assert!(!app.shown(choice(0, "sam")));

    runtime
        .block_on(speakers.rename(RenameSpeakerInput {
            id: "sam".into(),
            name: "Sam Again".into(),
        }))
        .unwrap();
    refresh_people(&app);
    assert!(app.shown("review-me-1"));
    runtime.block_on(speakers.delete("sam")).unwrap();
    refresh_people(&app);
    assert!(!app.shown("review-me-1"));
    assert!(!app.shown("review-me-0"));
}

#[test]
fn reidentify_saves_only_finished_passes_for_their_own_recording() {
    use jesinia_application::speakers::CorrectSegmentInput;
    const OTHER: &str = "speaker-review-other";
    let bundle = transcript(ID, 4);
    let ids: Vec<String> = bundle.segments.iter().map(|s| s.id.clone()).collect();
    let mut app = open(tempfile::tempdir().unwrap(), bundle);
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    let (runtime, speakers) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (view.runtime.clone(), view.speakers.clone())
    });
    runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        // Segment IDs are unique across the library, not per recording.
        let mut other = transcript(OTHER, 2);
        for segment in &mut other.segments {
            segment.id = format!("other-{}", segment.id);
        }
        store.import(&other).await.unwrap();
    });
    let idle = |app: &Opened| {
        until(&app.cx, |_| {
            app.cx
                .update(|cx| app.view.read(cx).rematch.running.is_none())
        });
        app.settle();
    };
    // The newest and previous pass IDs shown for the open recording.
    let saved = |app: &Opened| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            view.rematch.history.as_ref().map(|(_, history)| {
                let id = |pass: &Option<jesinia_application::speakers::SavedRematchPass>| {
                    pass.as_ref().map(|pass| pass.pass_id.clone())
                };
                (id(&history.latest), id(&history.previous))
            })
        })
    };
    let wait_for_history = |app: &Opened| until(&app.cx, |_| saved(app).is_some());
    let hold = |app: &Opened| {
        let hold = Arc::new(tokio::sync::Semaphore::new(0));
        app.cx.update(|cx| {
            app.view
                .update(cx, |view, _| view.rematch.hold = Some(hold.clone()))
        });
        hold
    };
    app.click("speaker-review-view");
    wait_for_history(&app);
    assert_eq!(saved(&app), Some((None, None)));
    assert!(!app.shown("rematch-latest"));

    // Cancelled before its save, a pass leaves nothing.
    let held = hold(&app);
    app.click("rematch-start");
    assert!(app.shown("rematch-busy"));
    assert!(!app.shown("rematch-start"));
    app.click("rematch-cancel");
    held.add_permits(1);
    idle(&app);
    assert!(app.shown("rematch-note"));
    assert_eq!(saved(&app), Some((None, None)));

    // A finished pass is saved, and an open draft and selection stay put.
    app.cx
        .update(|cx| app.view.update(cx, |view, _| view.rematch.hold = None));
    app.click(leak(format!("review-select-{}", ids[1])));
    app.click(leak(format!("review-identify-{}", ids[0])));
    let kept = |app: &Opened| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            (
                view.editing_segment.clone(),
                view.selected_segments().cloned(),
                view.speaker_review.rows.to_vec(),
                view.speaker_review.filter,
            )
        })
    };
    let before = kept(&app);
    app.click("rematch-start");
    idle(&app);
    until(&app.cx, |_| matches!(saved(&app), Some((Some(_), None))));
    let first = saved(&app).unwrap().0;
    assert!(!app.shown("rematch-latest"));
    assert!(app.shown("rematch-history-toggle"));
    app.click("rematch-history-toggle");
    assert!(app.shown("rematch-latest"));
    assert!(!app.shown("rematch-note"));
    app.click("rematch-start");
    idle(&app);
    until(&app.cx, |_| matches!(saved(&app), Some((Some(_), Some(_)))));
    assert_eq!(saved(&app).unwrap().1, first);
    assert!(app.shown("rematch-previous"));
    app.click("rematch-history-toggle");
    assert!(!app.shown("rematch-previous"));
    assert_eq!(kept(&app), before);
    let shown = saved(&app);

    // A decision made mid-pass refuses the save and keeps both snapshots.
    let held = hold(&app);
    let reached = app.cx.update(|cx| app.view.read(cx).rematch.held.clone());
    reached.store(false, std::sync::atomic::Ordering::SeqCst);
    app.click("rematch-start");
    until(&app.cx, |_| {
        reached.load(std::sync::atomic::Ordering::SeqCst)
    });
    runtime
        .block_on(speakers.correct(CorrectSegmentInput {
            segment_id: ids[2].clone(),
            profile_id: None,
            text: None,
            action: "unknown".into(),
        }))
        .unwrap();
    held.add_permits(1);
    idle(&app);
    assert!(app.shown("rematch-note"));
    assert_eq!(saved(&app), shown);

    // A pass finishing after another recording is opened doesn't show there.
    let held = hold(&app);
    app.click("rematch-start");
    app.cx.update(|cx| {
        app.view
            .update(cx, |view, cx| view.open_recording(OTHER.into(), cx))
    });
    app.settle();
    wait_for_history(&app);
    assert!(app.shown("rematch-busy"));
    assert!(!app.shown("rematch-start"));
    held.add_permits(1);
    idle(&app);
    assert_eq!(saved(&app), Some((None, None)));
    assert!(!app.shown("rematch-note"));

    // Reopening reads the snapshots back.
    app.cx.update(|cx| {
        app.view
            .update(cx, |view, cx| view.open_recording(ID.into(), cx))
    });
    app.settle();
    until(&app.cx, |_| matches!(saved(&app), Some((Some(_), Some(_)))));
    assert_eq!(saved(&app).unwrap().1, shown.unwrap().0);
}

#[test]
fn comparison_counts_are_given_against_what_they_were_counted_from() {
    use jesinia_application::speakers::RematchPassCounts;
    let counts = RematchPassCounts {
        segments: 10,
        confirmed: 2,
        compared: 5,
        suggested: 3,
        newly_suggested: 1,
        unresolved: 2,
        skipped: 3,
        profiles: vec![],
    };
    assert_eq!(
        crate::rematch_view::summary_lines(&counts),
        [
            "10 segments: 2 confirmed by you, 5 compared, 3 skipped",
            "Of 5 compared: 3 suggested (1 new), 2 unresolved",
        ]
    );
    assert_eq!(
        crate::rematch_view::summary_lines(&Default::default())[1],
        "None were compared"
    );
}

/// Deterministic voice ports for Re-identify. No model or device is used.
#[derive(Default)]
pub(super) struct FakeVoices {
    /// Embedding fails while set.
    unavailable: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl jesinia_application::processing::VoiceEmbeddings for FakeVoices {
    async fn embed(
        &self,
        request: &jesinia_application::processing::EmbeddingRequest,
    ) -> Result<jesinia_application::processing::EmbeddingOutput, CapabilityError> {
        if self.unavailable.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(CapabilityError::message("synthetic model failure"));
        }
        let (model, revision) =
            jesinia_domain::recognition::embedding_identity(&request.model, "1")
                .expect("a supported model");
        // Turns before 10 s sound close to the saved person, later ones don't.
        // Each start differs slightly, as no two clips share a voice vector.
        let vector = if request.start_ms < 10_000 {
            vec![0.999, 0.04 + request.start_ms as f32 / 1e6, 0.]
        } else {
            vec![0.1, 0., 0.99]
        };
        Ok(jesinia_application::processing::EmbeddingOutput {
            model: model.into(),
            revision,
            vector,
            metrics: serde_json::json!({}),
        })
    }
}

#[async_trait::async_trait]
impl LocalModels for FakeVoices {
    async fn selection(&self) -> Result<ModelSelection, CapabilityError> {
        Ok(ModelSelection {
            embedding: "speakrs-community-1-cpu".into(),
            ..Default::default()
        })
    }
    async fn readiness(&self, id: &str) -> Result<ModelInfo, CapabilityError> {
        Ok(ModelInfo {
            experimental_word_timestamps: false,
            id: id.into(),
            category: "embedding".into(),
            revision: "1".into(),
            installed: true,
            verified: true,
            bytes: None,
            license: "synthetic".into(),
            path: None,
            detail: serde_json::json!({"provides_voice_embeddings": true}),
        })
    }
    async fn list(&self) -> Result<Vec<ModelInfo>, CapabilityError> {
        Ok(vec![])
    }
    async fn select(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
    async fn select_embedding(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
    async fn install(&self, _: &str) -> Result<ModelInfo, CapabilityError> {
        unreachable!()
    }
    async fn verify(&self, _: &str) -> Result<ModelInfo, CapabilityError> {
        unreachable!()
    }
    async fn remove(&self, _: &str) -> Result<(), CapabilityError> {
        unreachable!()
    }
}

#[async_trait::async_trait]
impl AudioPlayback for FakeVoices {
    async fn play(
        &self,
        _: &jesinia_domain::AudioTrack,
        _: i64,
        _: i64,
    ) -> Result<(), CapabilityError> {
        unreachable!()
    }
    async fn play_from(
        &self,
        _: &jesinia_domain::AudioTrack,
        _: i64,
    ) -> Result<(), CapabilityError> {
        unreachable!()
    }
}

#[async_trait::async_trait]
impl jesinia_application::voice_review::ClipScreener for FakeVoices {
    async fn measure(
        &self,
        _: &jesinia_domain::AudioTrack,
        _: &[(i64, i64)],
    ) -> Result<Vec<Option<jesinia_domain::voice_samples::ClipLevels>>, CapabilityError> {
        unreachable!()
    }
}

/// Two four-second turns of one disposable source, in Speaker review, with a
/// saved person. Speaker detection and that person's verified clip are optional.
fn open_voices(detected: bool, verified: bool) -> Opened {
    open_voices_with(detected, verified, Default::default())
}

fn open_voices_with(
    detected: bool,
    verified: bool,
    unavailable: Arc<std::sync::atomic::AtomicBool>,
) -> Opened {
    use jesinia_application::{processing::RunWrites, speakers::SpeakerWrites};
    use jesinia_domain::{
        AudioTrack, ProcessingRun, SpeakerInterval, SpeakerProfile, TrackKind, TranscriptSegment,
        VoiceExample,
    };
    let fixture = tempfile::tempdir().unwrap();
    let audio = fixture.path().join("voice.synthetic");
    std::fs::write(&audio, b"disposable synthetic audio").unwrap();
    let mut bundle = transcript(ID, 2);
    bundle.tracks = vec![AudioTrack {
        id: "voice".into(),
        recording_id: ID.into(),
        kind: TrackKind::System,
        path: audio.display().to_string(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(20_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    }];
    bundle.segments = bundle
        .segments
        .into_iter()
        .zip([5_000, 10_000])
        .map(|(segment, start)| TranscriptSegment {
            track_id: Some("voice".into()),
            speaker_claim: None,
            start_ms: Some(start),
            end_ms: Some(start + 4_000),
            evidence: serde_json::json!({"local_start_ms": start, "local_end_ms": start + 4_000}),
            ..segment
        })
        .collect();
    let voices = Arc::new(FakeVoices { unavailable });
    crate::TEST_VOICE.set(Some(crate::TestVoice {
        player: voices.clone(),
        screener: voices.clone(),
        embeddings: voices.clone(),
        models: voices,
    }));
    let mut app = open(fixture, bundle);
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        store
            .create_profile(&SpeakerProfile {
                id: "person".into(),
                name: "Synthetic Person".into(),
                created_at: "2026-01-01".into(),
            })
            .await
            .unwrap();
        if verified {
            let (model, revision) =
                jesinia_domain::recognition::embedding_identity("speakrs-community-1-cpu", "1")
                    .unwrap();
            store
                .enroll(&VoiceExample {
                    id: "example".into(),
                    profile_id: "person".into(),
                    recording_id: "elsewhere".into(),
                    track_id: "elsewhere-track".into(),
                    start_ms: 0,
                    end_ms: 4_000,
                    model: model.into(),
                    revision,
                    capture_domain: "system".into(),
                    vector: vec![1., 0., 0.],
                    verified_at: "2026-01-01".into(),
                })
                .await
                .unwrap();
        }
        if detected {
            let mut run = ProcessingRun {
                id: "speakers-voice".into(),
                recording_id: ID.into(),
                kind: "diarization".into(),
                model: "synthetic".into(),
                model_revision: "1".into(),
                status: "running".into(),
                started_at: "2026-01-02".into(),
                completed_at: None,
                configuration: serde_json::json!({"track": {"id": "voice"}, "request": {}}),
                result: serde_json::json!({}),
                error: None,
            };
            store.start(&run).await.unwrap();
            let intervals: Vec<_> = [(0, 9_500, "a"), (9_500, 20_000, "b")]
                .into_iter()
                .map(|(start_ms, end_ms, speaker)| SpeakerInterval {
                    start_ms,
                    end_ms,
                    speaker: speaker.into(),
                    track_id: Some("voice".into()),
                })
                .collect();
            run.status = "completed".into();
            run.result = serde_json::json!({ "intervals": intervals });
            store.finish(&run, &[]).await.unwrap();
        }
    });
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("speaker-review-view");
    app
}

/// Two adjacent 2-second turns and a separate 4-second turn, all on one
/// disposable source and covered by one detected voice. No model or device is
/// used. Embedding fails while `unavailable` is set.
fn open_short_voices(unavailable: Arc<std::sync::atomic::AtomicBool>) -> Opened {
    use jesinia_application::processing::RunWrites;
    use jesinia_domain::{
        AudioTrack, ProcessingRun, SpeakerInterval, TrackKind, TranscriptSegment,
    };
    let fixture = tempfile::tempdir().unwrap();
    let audio = fixture.path().join("voice.synthetic");
    std::fs::write(&audio, b"disposable synthetic audio").unwrap();
    let mut bundle = transcript(ID, 3);
    bundle.recording.duration_ms = Some(60_000);
    bundle.tracks = vec![AudioTrack {
        id: "voice".into(),
        recording_id: ID.into(),
        kind: TrackKind::System,
        path: audio.display().to_string(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(60_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    }];
    bundle.segments = bundle
        .segments
        .into_iter()
        .zip([(4_000, 6_000), (6_500, 8_500), (12_000, 16_000)])
        .map(|(segment, (start, end))| TranscriptSegment {
            track_id: Some("voice".into()),
            speaker_claim: None,
            start_ms: Some(start),
            end_ms: Some(end),
            evidence: serde_json::json!({"local_start_ms": start, "local_end_ms": end}),
            ..segment
        })
        .collect();
    let voices = Arc::new(FakeVoices { unavailable });
    crate::TEST_VOICE.set(Some(crate::TestVoice {
        player: voices.clone(),
        screener: voices.clone(),
        embeddings: voices.clone(),
        models: voices,
    }));
    let mut app = open_with_people(fixture, bundle, &[("alex", "Alex"), ("sam", "Sam")], None);
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        let mut run = ProcessingRun {
            id: "speakers-voice".into(),
            recording_id: ID.into(),
            kind: "diarization".into(),
            model: "synthetic".into(),
            model_revision: "1".into(),
            status: "running".into(),
            started_at: "2026-01-02".into(),
            completed_at: None,
            configuration: serde_json::json!({"track": {"id": "voice"}, "request": {}}),
            result: serde_json::json!({}),
            error: None,
        };
        store.start(&run).await.unwrap();
        let intervals = vec![SpeakerInterval {
            start_ms: 3_000,
            end_ms: 60_000,
            speaker: "a".into(),
            track_id: Some("voice".into()),
        }];
        run.status = "completed".into();
        run.result = serde_json::json!({ "intervals": intervals });
        store.finish(&run, &[]).await.unwrap();
    });
    app.cx.update(|cx| {
        app.view
            .update(cx, |view, cx| view.open_recording(ID.into(), cx))
    });
    app.settle();
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("speaker-review-view");
    app
}

/// Runs a pass by click and returns what was saved.
fn reidentify(app: &mut Opened) -> jesinia_application::speakers::SavedRematchPass {
    app.click("rematch-start");
    until(&app.cx, |_| {
        app.cx.update(|cx| {
            let rematch = &app.view.read(cx).rematch;
            assert!(rematch.note.is_none(), "{:?}", rematch.note);
            rematch.running.is_none()
                && matches!(&rematch.history, Some((_, history)) if history.latest.is_some())
        })
    });
    app.cx.update(|cx| {
        let history = &app.view.read(cx).rematch.history;
        history.as_ref().unwrap().1.latest.clone().unwrap()
    })
}

#[test]
fn reidentify_saves_a_new_suggestion_and_an_unresolved_turn_and_changes_nothing_else() {
    use jesinia_application::speakers::SpeakerQueries;
    use jesinia_application::{LibraryQueries, speakers::SavedRematchResult};
    let mut app = open_voices(true, true);
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    let path = app.fixture.path().join("jesinia.db");
    // The stored examples, with their voice vectors.
    let retained = || {
        runtime.block_on(async {
            let store = SqliteStore::new(open_existing(&path).await.unwrap());
            serde_json::json!({
                "detail": store.detail(ID).await.unwrap().unwrap(),
                "examples": store.examples(None).await.unwrap(),
                "suggestions": store.suggestions(None).await.unwrap(),
            })
        })
    };
    let before = retained();

    let pass = reidentify(&mut app);
    let counts = pass.counts();
    assert_eq!(
        crate::rematch_view::summary_lines(&counts),
        [
            "2 segments: 0 confirmed by you, 2 compared, 0 skipped",
            "Of 2 compared: 1 suggested (1 new), 1 unresolved",
        ]
    );
    let outcome = |segment: &str| {
        pass.outcomes
            .iter()
            .find(|outcome| outcome.segment_id == segment)
            .unwrap()
    };
    assert_eq!(outcome("row-0").profile_id.as_deref(), Some("person"));
    assert!(matches!(
        outcome("row-0").result,
        SavedRematchResult::Suggested { newly: true, .. }
    ));
    assert_eq!(outcome("row-1").profile_id, None);
    assert!(matches!(
        outcome("row-1").result,
        SavedRematchResult::Unresolved { .. }
    ));
    assert!(!app.shown("rematch-latest"));
    app.click("rematch-history-toggle");
    assert!(app.shown("rematch-latest"));
    assert!(!app.shown("rematch-next-detect"));
    assert!(!app.shown("rematch-next-examples"));
    assert_eq!(retained(), before);

    // Read back from the library, not from what was already on screen.
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.rematch.history = None;
            view.open_recording(ID.into(), cx);
        })
    });
    app.settle();
    until(&app.cx, |_| {
        app.cx
            .update(|cx| app.view.read(cx).rematch.history.is_some())
    });
    app.cx.update(|cx| {
        let history = &app.view.read(cx).rematch.history;
        assert_eq!(history.as_ref().unwrap().1.latest.as_ref(), Some(&pass));
    });
    assert!(app.shown("rematch-latest"));
    assert_eq!(retained(), before);
}

#[test]
fn an_all_skipped_pass_without_speaker_detection_says_what_to_do() {
    let mut app = open_voices(false, true);
    let counts = reidentify(&mut app).counts();
    assert_eq!((counts.skipped, counts.compared), (2, 0));
    assert!(app.shown("rematch-next-detect"));
    assert!(!app.shown("rematch-next-examples"));
}

#[test]
fn a_pass_without_any_verified_voice_says_what_to_do() {
    let mut app = open_voices(true, false);
    let counts = reidentify(&mut app).counts();
    assert_eq!((counts.unresolved, counts.suggested), (2, 0));
    assert!(app.shown("rematch-next-examples"));
    assert!(!app.shown("rematch-next-detect"));
}

/// The segments Speaker review currently offers a live suggestion for.
fn live(cx: &TestAppContext, view: &gpui::Entity<Workbench>) -> Vec<(&'static str, bool)> {
    cx.update(|cx| {
        let view = view.read(cx);
        ["row-0", "row-1"]
            .into_iter()
            .filter_map(|id| {
                let candidate = view.rematch_candidate(ID, id)?;
                Some((id, candidate.newly))
            })
            .collect()
    })
}

#[test]
fn a_live_suggestion_is_rejected_and_restored_in_place_without_training() {
    use jesinia_application::speakers::SpeakerQueries;
    let mut app = open_voices(true, true);
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    let path = app.fixture.path().join("jesinia.db");
    let examples = || {
        runtime.block_on(async {
            let store = SqliteStore::new(open_existing(&path).await.unwrap());
            serde_json::to_value(store.examples(None).await.unwrap()).unwrap()
        })
    };
    let trained = examples();
    let counts = |app: &Opened| app.cx.update(|cx| app.view.read(cx).speaker_review.counts);
    let wait_live = |app: &mut Opened, expected: &[(&str, bool)]| {
        app.settle();
        until(&app.cx, |_| {
            // Suggestions are read when a frame shows they are needed.
            app.visual.update(|window, cx| window.draw(cx).clear(cx));
            live(&app.cx, &app.view) == expected
        });
    };

    reidentify(&mut app);
    wait_live(&mut app, &[("row-0", true)]);
    assert_eq!(counts(&app)[1], 1);
    app.click("review-filter-new");
    assert_eq!(app.queue(), [0]);
    assert!(app.shown("review-new-0"));
    assert!(app.shown("review-live-0"));
    assert!(app.shown("review-new-0"));
    assert!(app.shown("review-play-row-0"));

    // A second pass suggests the same person again.
    app.click("rematch-start");
    wait_live(&mut app, &[("row-0", false)]);
    assert!(app.shown("review-prior-0"));
    assert!(!app.shown("review-filter-new"));
    assert_eq!(app.queue(), [0]);
    app.cx.update(|cx| {
        assert_eq!(
            app.view.read(cx).speaker_review.filter,
            ReviewFilter::Suggested
        )
    });

    // Rejecting keeps the row and an unsaved draft where they are.
    app.click("review-filter-open");
    app.click("review-identify-row-1");
    let view = app.view.clone();
    app.visual.update(|window, cx| {
        let input = view.read(cx).edit_text.clone();
        input.update(cx, |input, cx| input.set_value("Unsaved draft", window, cx));
    });
    app.click("review-reject-row-0");
    app.settle_queue();
    wait_live(&mut app, &[]);
    assert_eq!(app.queue(), [0, 1]);
    assert!(app.shown("review-state-0-Unknown"));
    assert!(app.shown("review-rejected-0"));
    assert!(!app.shown("review-live-0"));
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(view.editing_segment.as_deref(), Some("row-1"));
        assert_eq!(view.edit_text.read(cx).value().to_string(), "Unsaved draft");
    });
    assert_eq!(examples(), trained);

    // After reopening, the Unknown row still offers Undo.
    app.cx.update(|cx| {
        app.view
            .update(cx, |view, cx| view.open_recording(ID.into(), cx))
    });
    app.settle();
    app.click_review_filter("review-filter-unknown");
    assert_eq!(app.queue(), [0]);
    app.click("review-undo-reject-row-0");
    wait_live(&mut app, &[("row-0", false)]);
    assert!(app.shown("review-state-0-Suggested"));
    assert!(app.shown("review-live-0"));
    assert_eq!(examples(), trained);

    // Naming the turn by hand withdraws its suggestion.
    app.click("review-identify-row-0");
    app.click("unknown-row-0");
    wait_live(&mut app, &[]);
    assert!(!app.shown("review-live-0"));
    assert!(!app.shown("review-rejected-0"));
}

#[test]
fn reject_never_lands_on_a_suggestion_that_replaced_the_one_shown() {
    use jesinia_application::speakers::{RematchCandidate, RematchInput};
    let mut app = open_voices(true, true);
    reidentify(&mut app);
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        !live(&app.cx, &app.view).is_empty()
    });
    let (runtime, rematch, history, review, library) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (
            view.runtime.clone(),
            view.rematch_service.clone(),
            view.rematch_history_service.clone(),
            view.rematch_review_service.clone(),
            view.library.clone(),
        )
    });
    let shown = app.cx.update(|cx| {
        let view = app.view.read(cx);
        view.rematch_candidate(ID, "row-0").unwrap().clone()
    });
    // A newer pass is saved without the screen hearing of it.
    let replacement = runtime.block_on(async {
        let report = rematch
            .rematch(RematchInput {
                recording_id: ID.into(),
                cancel: Default::default(),
            })
            .await
            .unwrap();
        history.save(&report).await.unwrap();
        review.candidates(ID).await.unwrap().remove(0)
    });
    assert_ne!(replacement.pass_id, shown.pass_id);
    // Held without a redraw, as when a read lands between a frame and a click.
    let put = |app: &Opened, candidate: &RematchCandidate| {
        app.cx.update(|cx| {
            app.view.update(cx, |view, _| {
                let held = [(candidate.segment_id.clone(), candidate.clone())];
                view.rematch.live = Some((ID.into(), std::rc::Rc::new(held.into())));
            })
        })
    };
    let undecided = || {
        let detail = runtime.block_on(library.show(ID)).unwrap();
        detail.corrections.is_empty()
    };
    let held_pass = |cx: &TestAppContext, view: &gpui::Entity<Workbench>| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.rematch_candidate(ID, "row-0")
                .map(|candidate| candidate.pass_id.clone())
        })
    };

    let button = bounds(&mut app.visual, "review-reject-row-0");
    put(&app, &replacement);
    app.visual
        .simulate_click(button.center(), Modifiers::none());
    app.visual.run_until_parked();
    app.settle();
    assert!(undecided(), "the replacement was not the one shown");

    // The earlier suggestion is refused and the current one is read again.
    put(&app, &shown);
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.last_error = None;
            view.reject_rematch(shown.clone(), cx);
        })
    });
    app.settle();
    assert!(undecided());
    app.cx
        .update(|cx| assert!(app.view.read(cx).last_error.is_none()));
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        held_pass(&app.cx, &app.view) == Some(replacement.pass_id.clone())
    });
}

#[test]
fn one_click_names_the_displayed_turn_and_reports_teaching_on_that_turn_alone() {
    use jesinia_application::speakers::CorrectSegmentInput;
    use jesinia_domain::corrections::SpeakerOverride;
    let fixture = tempfile::tempdir().unwrap();
    let bundle = eligibility_bundle(
        &fixture,
        ID,
        "row",
        "voice",
        &[(2_000, 6_000), (8_000, 12_000), (14_000, 18_000)],
    );
    use_fake_voices(Default::default());
    let mut app = open_with_people(fixture, bundle, &[("alex", "Alex"), ("sam", "Sam")], None);
    let (library, speakers, runtime) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (
            view.library.clone(),
            view.speakers.clone(),
            view.runtime.clone(),
        )
    });
    let speaker_of = |row: usize| {
        let detail = runtime.block_on(library.show(ID)).unwrap();
        jesinia_domain::corrections::resolve(&format!("row-{row}"), &detail.corrections).speaker
    };
    let held = |app: &Opened, row: usize| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            let segment = format!("row-{row}");
            let note = view
                .detail
                .as_ref()
                .and_then(|detail| view.queue_note_text(detail, &segment));
            note.map(|text| {
                if text.starts_with("Not saved") {
                    "not saved".to_owned()
                } else {
                    text
                }
            })
        })
    };
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("segments-view");
    app.click("edit-segment-row-1");
    assert!(app.shown("naming-disclosure"));
    assert!(!app.shown("teach-voice-row-1"));

    // The turn changes behind the reader. The click names what was shown, so it
    // is refused, and the reader then shows the current speaker.
    runtime
        .block_on(speakers.correct(CorrectSegmentInput {
            segment_id: "row-1".into(),
            profile_id: Some("sam".into()),
            text: None,
            action: "assign".into(),
        }))
        .unwrap();
    app.click("assign-row-1-alex");
    app.settle();
    assert_eq!(speaker_of(1), Some(SpeakerOverride::Profile("sam".into())));
    assert_eq!(held(&app, 1).as_deref(), Some("not saved"));
    assert!(app.shown("naming-note-1"));

    // One more click, on the turn as now shown, saves and teaches this turn.
    app.click("assign-row-1-alex");
    app.settle();
    assert_eq!(speaker_of(1), Some(SpeakerOverride::Profile("alex".into())));
    assert!(held(&app, 1).unwrap().contains("Voice example saved"));
    assert!(app.shown("naming-note-1"));
    assert!(!app.shown("naming-note-0"));
    app.cx
        .update(|cx| assert!(app.view.read(cx).confirm_action.is_none()));

    app.click("unknown-row-1");
    app.settle();
    assert_eq!(held(&app, 1), None);
    assert!(!app.shown("naming-note-1"));
    app.click("undo-row-1");
    app.settle();
    assert_eq!(speaker_of(1), Some(SpeakerOverride::Profile("alex".into())));
    assert!(!app.shown("naming-note-1"));

    // Unsaved words survive naming and undoing.
    app.click("edit-segment-row-0");
    app.visual.update(|window, cx| {
        app.view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx))
        })
    });
    for control in ["assign-row-0-alex", "undo-row-0"] {
        app.click(control);
        app.settle();
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            assert_eq!(view.editing_segment.as_deref(), Some("row-0"));
            assert_eq!(view.edit_text.read(cx).value().to_string(), "Unsaved draft");
        });
    }
    assert_eq!(speaker_of(0), None);
}

/// A first pass with row-0 suggested, and a second person to choose instead.
fn suggested(app: &mut Opened) {
    use jesinia_application::speakers::SpeakerWrites;
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        store
            .create_profile(&jesinia_domain::SpeakerProfile {
                id: "other".into(),
                name: "Other Person".into(),
                created_at: "2026-01-01".into(),
            })
            .await
            .unwrap();
    });
    app.cx
        .update(|cx| app.view.update(cx, |view, cx| view.refresh_profiles(cx)));
    app.settle();
    reidentify(app);
    wait_live(app, &[("row-0", true)]);
}

fn wait_live(app: &mut Opened, expected: &[(&str, bool)]) {
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        live(&app.cx, &app.view) == expected
    });
}

/// Who each turn is named as, and everyone's saved examples from this recording.
fn named_and_taught(app: &Opened) -> (Vec<Option<String>>, Vec<String>) {
    use jesinia_application::{LibraryQueries, speakers::SpeakerQueries};
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        let detail = store.detail(ID).await.unwrap().unwrap();
        let named = ["row-0", "row-1"]
            .map(|id| {
                jesinia_domain::corrections::speaker_decision(id, &detail.corrections)
                    .and_then(|correction| correction.profile_id.clone())
            })
            .to_vec();
        let mut taught: Vec<_> = store
            .examples(None)
            .await
            .unwrap()
            .into_iter()
            .filter(|example| example.recording_id == ID)
            .map(|example| example.profile_id)
            .collect();
        taught.sort();
        (named, taught)
    })
}

#[test]
fn confirming_names_and_teaches_and_undo_brings_the_suggestion_back() {
    let mut app = open_voices(true, true);
    suggested(&mut app);
    app.click("review-filter-suggested");

    app.click("review-confirm-row-0");
    app.settle_queue();
    wait_live(&mut app, &[]);
    assert_eq!(
        named_and_taught(&app),
        (vec![Some("person".into()), None], vec!["person".into()])
    );
    // The row stays with its result, and leaves the Suggested count.
    assert_eq!(app.queue(), [0]);
    assert!(app.shown("review-state-0-Confirmed"));
    assert!(app.shown("naming-note-0"));
    app.cx
        .update(|cx| assert_eq!(app.view.read(cx).speaker_review.counts[1], 0));

    // A second pass counts the turn as confirmed and suggests nothing for it.
    app.click("rematch-start");
    until(&app.cx, |_| {
        app.cx.update(|cx| {
            let history = &app.view.read(cx).rematch.history;
            history
                .as_ref()
                .is_some_and(|(_, history)| history.previous.is_some())
        })
    });
    app.cx.update(|cx| {
        let history = &app.view.read(cx).rematch.history;
        let latest = history.as_ref().unwrap().1.latest.as_ref().unwrap();
        assert_eq!(latest.counts().confirmed, 1);
    });
    wait_live(&mut app, &[]);

    assert!(app.queue().is_empty());
    assert!(app.shown("review-empty"));

    // Undoing the name withdraws the example, and a later pass suggests again.
    let (runtime, speakers) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (view.runtime.clone(), view.speakers.clone())
    });
    runtime.block_on(speakers.undo("row-0")).unwrap();
    assert_eq!(named_and_taught(&app), (vec![None, None], vec![]));
    app.click("rematch-start");
    app.settle();
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        !live(&app.cx, &app.view).is_empty()
    });
}

#[test]
fn choosing_someone_else_reports_queue_failure_and_can_be_chosen_again() {
    let unavailable = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut app = open_voices_with(true, true, unavailable.clone());
    suggested(&mut app);
    app.click("review-other-row-0");
    assert!(app.shown("review-person-row-0-other"));
    assert!(!app.shown("review-person-row-0-person"));

    unavailable.store(true, std::sync::atomic::Ordering::SeqCst);
    app.click("review-person-row-0-other");
    app.settle_queue();
    app.settle();
    assert!(app.shown("naming-note-0"));
    assert!(app.shown("review-other-row-0"));
    assert_eq!(named_and_taught(&app), (vec![None, None], vec![]));

    unavailable.store(false, std::sync::atomic::Ordering::SeqCst);
    app.click("review-other-row-0");
    app.click("review-person-row-0-other");
    app.settle_queue();
    assert_eq!(
        named_and_taught(&app),
        (vec![Some("other".into()), None], vec!["other".into()])
    );
}

#[test]
fn a_replaced_suggestion_cannot_be_confirmed() {
    use jesinia_application::speakers::RematchInput;
    let mut app = open_voices(true, true);
    suggested(&mut app);
    let (runtime, rematch, history) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (
            view.runtime.clone(),
            view.rematch_service.clone(),
            view.rematch_history_service.clone(),
        )
    });
    // A newer pass is saved while the earlier one is still on screen.
    runtime.block_on(async {
        let report = rematch
            .rematch(RematchInput {
                recording_id: ID.into(),
                cancel: Default::default(),
            })
            .await
            .unwrap();
        history.save(&report).await.unwrap();
    });
    app.click("review-confirm-row-0");
    app.settle_queue();
    // The refusal reads the current suggestion again.
    wait_live(&mut app, &[("row-0", false)]);
    assert_eq!(named_and_taught(&app), (vec![None, None], vec![]));
    assert!(
        !app.shown("naming-note-0"),
        "the replacement must not inherit an old error"
    );
    assert!(app.shown("review-confirm-row-0"));
}

#[test]
fn a_batch_names_only_the_picks_and_keeps_what_was_not_saved_for_retry() {
    use jesinia_application::speakers::CorrectSegmentInput;
    use jesinia_domain::corrections::SpeakerOverride;
    let fixture = tempfile::tempdir().unwrap();
    let bundle = eligibility_bundle(
        &fixture,
        ID,
        "row",
        "voice",
        &[
            (1_000, 5_000),
            (6_000, 10_000),
            (11_000, 15_000),
            (16_000, 20_000),
        ],
    );
    use_fake_voices(Default::default());
    let mut app = open_with_people(fixture, bundle, &[("alex", "Alex"), ("sam", "Sam")], None);
    let (library, speakers, runtime) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (
            view.library.clone(),
            view.speakers.clone(),
            view.runtime.clone(),
        )
    });
    let speaker_of = |row: usize| {
        let detail = runtime.block_on(library.show(ID)).unwrap();
        jesinia_domain::corrections::resolve(&format!("row-{row}"), &detail.corrections).speaker
    };
    let decisions = |row: usize| {
        let detail = runtime.block_on(library.show(ID)).unwrap();
        let id = format!("row-{row}");
        detail
            .corrections
            .iter()
            .filter(|correction| correction.segment_id == id)
            .count()
    };
    let named = |id: &str| Some(SpeakerOverride::Profile(id.into()));
    let selected = |app: &Opened| {
        app.cx.update(|cx| {
            let mut ids: Vec<String> = app
                .view
                .read(cx)
                .selected_segments()
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            ids.sort();
            ids
        })
    };
    let summary = |app: &Opened| app.cx.update(|cx| app.view.read(cx).batch_summary_text(ID));
    let armed = |app: &Opened| {
        app.cx
            .update(|cx| app.view.read(cx).batch_naming.armed_choice())
    };
    let commit = |app: &Opened| leak(format!("batch-commit-{}", armed(app).unwrap()));
    let drafting = |app: &Opened| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            assert_eq!(view.editing_segment.as_deref(), Some("row-1"));
            assert_eq!(view.edit_text.read(cx).value().to_string(), "Unsaved draft");
        })
    };

    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("speaker-review-view");
    for row in [0, 2, 3] {
        app.click(leak(format!("review-select-row-{row}")));
    }
    app.click("review-identify-row-1");
    app.visual.update(|window, cx| {
        app.view.update(cx, |view, cx| {
            view.edit_text
                .update(cx, |input, cx| input.set_value("Unsaved draft", window, cx))
        })
    });
    // The picks are hidden by this filter and still reviewed together.
    app.click_review_filter("review-filter-confirmed");
    assert_eq!(app.queue(), [1]);
    app.click("review-selection");
    assert_eq!(app.queue(), [0, 1, 2, 3]);
    assert!(app.shown("batch-disclosure"));
    assert_eq!(armed(&app), None);

    // Changing the picks drops the chosen person.
    app.click("batch-person-alex");
    let first = commit(&app);
    assert!(app.shown(first));
    app.click("review-select-row-3");
    assert_eq!(armed(&app), None);
    assert!(!app.shown(first));
    app.click("review-back-to-queue");
    app.click("review-filter-open");
    app.click("review-select-row-3");
    app.click("review-selection");
    app.click("batch-person-alex");

    // One pick changes behind the reader: the selected group is atomic, so
    // nothing is saved and every tested turn remains selected for retry.
    runtime
        .block_on(speakers.correct(CorrectSegmentInput {
            segment_id: "row-2".into(),
            profile_id: Some("sam".into()),
            text: None,
            action: "assign".into(),
        }))
        .unwrap();
    app.click(commit(&app));
    app.settle();
    assert_eq!(speaker_of(0), None);
    assert_eq!(speaker_of(1), None);
    assert_eq!(speaker_of(2), named("sam"));
    assert_eq!(speaker_of(3), None);
    assert_eq!(selected(&app), ["row-0", "row-2", "row-3"]);
    assert!(
        summary(&app)
            .expect("the conflict keeps batch feedback")
            .starts_with("Nothing was saved")
    );
    assert!(app.shown("batch-summary"));
    drafting(&app);

    // Retrying only the still-selected turns succeeds and clears those picks.
    app.click("review-select-row-2");
    assert_eq!(selected(&app), ["row-0", "row-3"]);
    app.click("batch-person-alex");
    let retry = commit(&app);
    app.click(retry);
    app.settle();
    assert_eq!(speaker_of(0), named("alex"));
    assert_eq!(speaker_of(1), None);
    assert_eq!(speaker_of(2), named("sam"));
    assert_eq!(speaker_of(3), named("alex"));
    assert!(selected(&app).is_empty());
    assert_eq!(
        summary(&app).as_deref(),
        Some("2 named as Alex. Voice teaching saved.")
    );
    assert!(app.shown("batch-summary"));
    assert_eq!((decisions(0), decisions(2), decisions(3)), (1, 1, 1));
    drafting(&app);
    app.click("review-back-to-queue");
    assert!(!app.shown("batch-summary"));
}

/// Queue an unrelated decision through the same path as the editor.
fn seed_queued_naming(app: &Opened, row: usize, profile: &str) {
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            let item = view
                .speaker_queue
                .prepare_individual(
                    view.detail.as_ref().unwrap(),
                    &format!("row-{row}"),
                    Some(profile),
                )
                .unwrap();
            view.queue_speaker_decision(item, cx);
        })
    });
    until(&app.cx, |_| {
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            view.detail.as_ref().is_some_and(|detail| {
                detail.corrections.iter().any(|correction| {
                    correction.segment_id == format!("row-{row}")
                        && correction.profile_id.as_deref() == Some(profile)
                })
            })
        })
    });
    app.settle_queue();
}

#[test]
fn a_joined_short_group_retries_after_queue_failure_and_saves_one_example() {
    use jesinia_application::speakers::SpeakerQueries;
    let unavailable = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut app = open_short_voices(unavailable.clone());
    wait_eligibility(&mut app);
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    let selected = |app: &Opened| {
        app.cx.update(|cx| {
            let mut ids: Vec<String> = app
                .view
                .read(cx)
                .selected_segments()
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            ids.sort();
            ids
        })
    };
    let summary = |app: &Opened| app.cx.update(|cx| app.view.read(cx).batch_summary_text(ID));
    let commit = |app: &Opened| {
        leak(format!(
            "batch-commit-{}",
            app.cx
                .update(|cx| app.view.read(cx).batch_naming.armed_choice())
                .expect("the person is armed")
        ))
    };

    // An unrelated turn keeps its own result outside the selected group.
    seed_queued_naming(&app, 2, "sam");
    unavailable.store(true, std::sync::atomic::Ordering::SeqCst);
    app.click("review-select-row-0");
    app.click("review-select-row-1");
    app.click("review-selection");
    assert!(app.shown("review-short-0"));
    app.click("batch-person-alex");
    app.click(commit(&app));
    app.settle();
    assert_eq!(
        named_and_taught(&app),
        (vec![None, None], vec!["sam".into()])
    );
    assert_eq!(selected(&app), ["row-0", "row-1"]);
    assert_eq!(
        summary(&app).as_deref(),
        Some("Nothing was saved: Voice teaching didn't finish. Retry this decision.")
    );
    assert!(app.shown("batch-summary"));

    // The failed group left the picks selected; trying again teaches them as
    // one joined example rather than one per short segment.
    unavailable.store(false, std::sync::atomic::Ordering::SeqCst);
    app.click("batch-person-alex");
    app.click(commit(&app));
    app.settle();
    assert_eq!(
        named_and_taught(&app),
        (
            vec![Some("alex".into()), Some("alex".into())],
            vec!["alex".into(), "sam".into()]
        )
    );
    assert!(selected(&app).is_empty());
    assert_eq!(
        summary(&app).as_deref(),
        Some("2 named as Alex. Voice teaching saved.")
    );
    assert!(app.shown("batch-summary"));
    app.click("review-back-to-queue");
    app.click_review_filter("review-filter-confirmed");
    assert!(app.shown("naming-note-2"));
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    let examples = runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        store.examples(Some("alex")).await.unwrap()
    });
    assert_eq!(examples.len(), 1);
    assert_eq!(examples[0].recording_id, ID);
}

#[test]
fn a_detail_refresh_recounts_only_current_group_corrections() {
    use jesinia_application::speakers::CorrectSegmentInput;
    let mut app = open_short_voices(Arc::new(std::sync::atomic::AtomicBool::new(false)));
    wait_eligibility(&mut app);
    let (library, speakers, runtime) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (
            view.library.clone(),
            view.speakers.clone(),
            view.runtime.clone(),
        )
    });
    let summary = |app: &Opened| app.cx.update(|cx| app.view.read(cx).batch_summary_text(ID));
    let refresh = |app: &Opened| {
        let detail = runtime.block_on(library.show(ID)).unwrap();
        app.cx.update(|cx| {
            app.view.update(cx, |view, cx| {
                view.receive_detail(crate::reader::Document::new(detail));
                cx.notify();
            })
        });
        app.settle();
    };

    // An unrelated turn on the same recording keeps its own result.
    seed_queued_naming(&app, 2, "sam");

    // Name the adjacent pair together through the durable group queue.
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("review-select-row-0");
    app.click("review-select-row-1");
    app.click("review-selection");
    app.click("batch-person-alex");
    let commit = leak(format!(
        "batch-commit-{}",
        app.cx
            .update(|cx| app.view.read(cx).batch_naming.armed_choice())
            .expect("the person is armed")
    ));
    app.click(commit);
    app.settle();
    assert_eq!(
        summary(&app).as_deref(),
        Some("2 named as Alex. Voice teaching saved.")
    );

    // A text edit keeps the same speaker decisions, so the group summary holds.
    runtime
        .block_on(speakers.correct(CorrectSegmentInput {
            segment_id: "row-0".into(),
            profile_id: None,
            text: Some("Edited words".into()),
            action: "text".into(),
        }))
        .unwrap();
    refresh(&app);
    assert_eq!(
        summary(&app).as_deref(),
        Some("2 named as Alex. Voice teaching saved.")
    );

    // Another window reassigns the second contributor, so only the first
    // saved correction is still counted in the group's feedback.
    runtime
        .block_on(speakers.correct(CorrectSegmentInput {
            segment_id: "row-1".into(),
            profile_id: Some("sam".into()),
            text: None,
            action: "assign".into(),
        }))
        .unwrap();
    refresh(&app);
    assert_eq!(summary(&app).as_deref(), Some("1 named as Alex."));

    // The unrelated row is still reachable with its own note.
    assert!(app.shown("review-back-to-queue"));
    app.click("review-back-to-queue");
    app.click_review_filter("review-filter-confirmed");
    assert!(app.shown("naming-note-2"));
}

#[test]
fn a_stale_batch_button_names_neither_another_person_nor_another_selection() {
    let mut app = open_with_people(
        tempfile::tempdir().unwrap(),
        transcript(ID, 3),
        &[("alex", "Alex"), ("sam", "Sam")],
        Some("sam"),
    );
    let (library, runtime) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (view.library.clone(), view.runtime.clone())
    });
    let saved = || {
        runtime
            .block_on(library.show(ID))
            .unwrap()
            .corrections
            .len()
    };
    let armed = |app: &Opened| {
        app.cx
            .update(|cx| app.view.read(cx).batch_naming.armed_choice())
    };
    // What a button drawn for `choice` does when its click arrives late.
    let late = |app: &mut Opened, choice: u64| {
        app.cx.update(|cx| {
            app.view
                .update(cx, |view, cx| view.commit_batch(choice, cx))
        });
        app.visual.run_until_parked();
        app.settle();
    };
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    until(&app.cx, |_| {
        app.cx
            .update(|cx| app.view.read(cx).me == Some(Some("sam".to_owned())))
    });
    app.click("speaker-review-view");
    app.click("review-select-row-0");
    app.click("review-select-row-1");
    app.click("review-selection");
    assert!(app.shown("batch-me-sam"));
    assert!(!app.shown("batch-me-alex"));

    // Another person is chosen with the same count.
    app.click("batch-person-alex");
    let alex = armed(&app).unwrap();
    app.click("batch-person-sam");
    let sam = armed(&app).unwrap();
    assert_ne!(alex, sam);
    late(&mut app, alex);
    assert_eq!(saved(), 0);
    assert_eq!(armed(&app), Some(sam));

    // A different pair of picks, again two of them.
    app.click("review-back-to-queue");
    app.click("review-select-row-0");
    app.click("review-select-row-2");
    app.click("review-selection");
    late(&mut app, sam);
    assert_eq!(saved(), 0);
    app.click("batch-person-sam");
    let replaced = armed(&app).unwrap();
    late(&mut app, sam);
    assert_eq!(saved(), 0);
    assert_eq!(armed(&app), Some(replaced));

    // The current button, after the selection view was left without a reset.
    app.click("segments-view");
    late(&mut app, replaced);
    assert_eq!(saved(), 0);
    assert_eq!(armed(&app), None);
}

/// The selector is inside the window and within the review column.
fn reachable(app: &mut Opened, selector: &'static str) {
    let review = bounds(&mut app.visual, "speaker-review");
    let viewport = app.visual.update(|window, _| window.viewport_size());
    let rect = bounds(&mut app.visual, selector);
    assert!(
        rect.left() >= review.left()
            && rect.right() <= review.right() + px(1.)
            && rect.top() >= review.top()
            && rect.bottom() <= review.bottom().min(viewport.height) + px(1.),
        "{viewport:?}: {selector} {rect:?} leaves {review:?}"
    );
}

#[test]
fn wide_review_rows_pair_content_and_actions_while_narrow_rows_wrap() {
    let mut app = open_voices(true, true);
    assert_eq!(crate::review_voice_label("anonymous-0"), "Speaker 1");
    assert_eq!(crate::review_voice_label("SPEAKER_01"), "Speaker 2");
    assert_eq!(crate::review_voice_label("a"), "Speaker A");
    assert_eq!(crate::review_voice_label("b"), "Speaker B");
    let manual = crate::review_voice_label("manual:private-cluster-identifier");
    assert_eq!(manual, "Edited voice");
    assert!(!manual.contains("private"));
    assert_eq!(
        crate::review_voice_label(&format!("anonymous-{}", usize::MAX)),
        "Detected speaker"
    );

    // Native 1240 px with the expanded navigation and library sidebars.
    app.visual.simulate_resize(gpui::size(px(1240.), px(900.)));
    app.visual.run_until_parked();
    let wide_row = bounds(&mut app.visual, "review-row-0");
    let metadata = bounds(&mut app.visual, "review-row-meta-0");
    let source = bounds(&mut app.visual, "review-row-source-0-System audio");
    let speaker = bounds(&mut app.visual, "review-speaker-0");
    let state = bounds(&mut app.visual, "review-state-0-Unresolved");
    let text = bounds(&mut app.visual, "review-row-text-0");
    let actions = bounds(&mut app.visual, "review-row-actions-0");
    let controls = [
        bounds(&mut app.visual, "review-select-row-0"),
        bounds(&mut app.visual, "review-play-row-0"),
        bounds(&mut app.visual, "review-identify-row-0"),
        bounds(&mut app.visual, "review-next-row-0"),
    ];
    for part in [source, speaker, state] {
        assert!(
            (part.center().y - metadata.center().y).abs() <= px(2.),
            "metadata should stay on one compact line: {metadata:?}, {part:?}"
        );
    }
    assert!(source.right() <= speaker.left() + px(1.));
    assert!(speaker.right() <= state.left() + px(1.));
    assert!(text.top() >= metadata.bottom() - px(1.));
    assert!(
        (actions.top() - text.top()).abs() <= px(2.),
        "actions should sit beside the transcript: {actions:?} {text:?}"
    );
    assert!(actions.left() >= text.right() - px(1.));
    assert!(actions.right() <= wide_row.right() + px(1.));
    for control in controls {
        assert!(control.left() >= actions.left() - px(1.));
        assert!(control.right() <= actions.right() + px(1.));
        assert!(control.top() >= wide_row.top() - px(1.));
        assert!(control.bottom() <= wide_row.bottom() + px(1.));
        assert!((control.top() - actions.top()).abs() <= px(2.));
    }

    // Narrower widths keep every capability and wrap the controls below.
    for width in [560., 700., 850.] {
        app.visual.simulate_resize(gpui::size(px(width), px(900.)));
        app.visual.run_until_parked();
        let row = bounds(&mut app.visual, "review-row-0");
        let metadata = bounds(&mut app.visual, "review-row-meta-0");
        let text = bounds(&mut app.visual, "review-row-text-0");
        let actions = bounds(&mut app.visual, "review-row-actions-0");
        assert!(
            text.top() >= metadata.bottom() - px(1.),
            "{width}: transcript should follow metadata"
        );
        assert!(
            actions.top() >= text.bottom() - px(1.),
            "{width}: actions should wrap below the transcript: {actions:?} {text:?}"
        );
        assert!(actions.left() >= row.left() - px(1.));
        assert!(actions.right() <= row.right() + px(1.));
        for selector in [
            "review-select-row-0",
            "review-play-row-0",
            "review-identify-row-0",
            "review-next-row-0",
        ] {
            let control = bounds(&mut app.visual, selector);
            assert!(
                control.left() >= row.left() - px(1.)
                    && control.right() <= row.right() + px(1.)
                    && control.top() >= row.top() - px(1.)
                    && control.bottom() <= row.bottom() + px(1.),
                "{width}: {selector} {control:?} leaves row {row:?}"
            );
        }
    }
    let narrow_row = bounds(&mut app.visual, "review-row-0");
    assert!(
        wide_row.size.height < narrow_row.size.height,
        "wide rows should be more compact than stacked rows: {wide_row:?} {narrow_row:?}"
    );
}

#[test]
fn short_and_narrow_review_keeps_controls_and_rows_reachable() {
    let mut app = open_voices(true, true);
    suggested(&mut app);
    // Exercise the same accessibility tree as native clients during list
    // autoscroll. The discarded layout must not register duplicate controls.
    app.visual.update(|window, cx| {
        window.activate_accessibility_for_test();
        window.draw(cx).clear(cx);
        assert!(window.is_a11y_active());
    });
    // A second pass gives both snapshots and the repeated suggestion is no
    // longer new.
    reidentify(&mut app);
    wait_live(&mut app, &[("row-0", false)]);
    app.click("review-select-row-0");
    app.click("review-select-row-1");

    for (width, height) in [(560., 420.), (560., 600.), (900., 420.)] {
        app.visual
            .simulate_resize(gpui::size(px(width), px(height)));
        app.visual.run_until_parked();
        for selector in [
            "review-filter-open",
            "review-selection",
            "review-clear-selection",
            "rematch-details",
        ] {
            reachable(&mut app, selector);
        }
        let identify = bounds(&mut app.visual, "rematch-start");
        let viewport = app.visual.update(|window, _| window.viewport_size());
        assert!(
            identify.top() >= px(0.) && identify.bottom() <= viewport.height,
            "{width}x{height}: {identify:?} outside {viewport:?}"
        );
        let rows = bounds(&mut app.visual, "review-list");
        assert!(rows.size.height >= px(47.), "{width}x{height}: {rows:?}");
        if width == 560. && height == 420. {
            let row = bounds(&mut app.visual, "review-row-0");
            assert!(
                row.size.height > rows.size.height,
                "{width}x{height}: tall row {row:?} is not taller than {rows:?}"
            );
        }

        // Tabbing through the window in both directions brings the actual
        // focused button, not just the row's bottom edge, into the list.
        for forward in [true, false] {
            let direction = if forward { "Tab" } else { "Shift-Tab" };
            app.click("review-filter-open");
            let mut visited = std::collections::HashSet::new();
            for _ in 0..80 {
                if forward {
                    app.visual.dispatch_action(crate::NextFocus);
                } else {
                    app.visual.dispatch_action(crate::PreviousFocus);
                }
                app.visual.update(|window, cx| window.draw(cx).clear(cx));
                let focused = app.visual.update(|window, cx| {
                    let focused = window.focused(cx)?;
                    let view = app.view.read(cx);
                    let review = &view.speaker_review;
                    let controls = review.row_controls.borrow();
                    review.rows.iter().enumerate().find_map(|(item, &index)| {
                        let id = &view.detail.as_ref()?.segments.get(index)?.id;
                        let control = controls
                            .get(id)?
                            .iter()
                            .find(|control| control.focus == focused)?;
                        Some((item, control.selector.clone()))
                    })
                });
                let Some((item, selector)) = focused else {
                    continue;
                };
                visited.insert(item);
                let selector = leak(selector);
                let button = bounds(&mut app.visual, selector);
                let list = app
                    .cx
                    .update(|cx| app.view.read(cx).speaker_review.list.viewport_bounds());
                assert!(
                    button.top() >= list.top() - px(1.)
                        && button.bottom() <= list.bottom() + px(1.)
                        && button.left() >= list.left() - px(1.)
                        && button.right() <= list.right() + px(1.),
                    "{width}x{height} {direction}: focused {selector} {button:?} is outside {list:?}"
                );
            }
            assert_eq!(
                visited.len(),
                2,
                "{width}x{height} {direction}: visited {visited:?}"
            );
        }
    }

    // The selection alone at the short, narrow size: choosing and confirming
    // stay in the window.
    app.visual.simulate_resize(gpui::size(px(560.), px(420.)));
    app.visual.run_until_parked();
    app.click("review-selection");
    reachable(&mut app, "batch-person-person");
    app.click("batch-person-person");
    let commit = leak(format!(
        "batch-commit-{}",
        app.cx
            .update(|cx| app.view.read(cx).batch_naming.armed_choice())
            .unwrap()
    ));
    for selector in [
        "review-back-to-queue",
        "review-clear-selection",
        "batch-person-person",
        commit,
    ] {
        reachable(&mut app, selector);
    }
}

fn use_fake_voices(unavailable: Arc<std::sync::atomic::AtomicBool>) -> Arc<FakeVoices> {
    let voices = Arc::new(FakeVoices { unavailable });
    crate::TEST_VOICE.set(Some(crate::TestVoice {
        player: voices.clone(),
        screener: voices.clone(),
        embeddings: voices.clone(),
        models: voices.clone(),
    }));
    voices
}

fn eligibility_bundle(
    fixture: &tempfile::TempDir,
    recording: &str,
    prefix: &str,
    track: &str,
    rows: &[(i64, i64)],
) -> crate::ImportBundle {
    use jesinia_domain::{AudioTrack, TrackKind, TranscriptSegment};
    let audio = fixture.path().join(format!("{prefix}.synthetic"));
    std::fs::write(&audio, b"disposable synthetic audio").unwrap();
    let mut bundle = transcript(recording, rows.len());
    bundle.recording.duration_ms = Some(60_000);
    bundle.tracks = vec![AudioTrack {
        id: track.into(),
        recording_id: recording.into(),
        kind: TrackKind::System,
        path: audio.display().to_string(),
        start_offset_ms: Some(0),
        sample_rate: Some(16_000),
        duration_ms: Some(60_000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    }];
    bundle.segments = bundle
        .segments
        .into_iter()
        .enumerate()
        .map(|(index, segment)| {
            let (start, end) = rows[index];
            TranscriptSegment {
                id: format!("{prefix}-{index}"),
                track_id: Some(track.into()),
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
    bundle
}

fn saved_example(
    id: &str,
    profile: &str,
    recording: &str,
    track: &str,
    start: i64,
    end: i64,
) -> jesinia_domain::VoiceExample {
    let (model, revision) =
        jesinia_domain::recognition::embedding_identity("speakrs-community-1-cpu", "1").unwrap();
    jesinia_domain::VoiceExample {
        id: id.into(),
        profile_id: profile.into(),
        recording_id: recording.into(),
        track_id: track.into(),
        start_ms: start,
        end_ms: end,
        model: model.into(),
        revision,
        capture_domain: "system".into(),
        vector: vec![1., 0., 0.],
        verified_at: "2026-01-01".into(),
    }
}

fn seed_example(app: &Opened, example: &jesinia_domain::VoiceExample) {
    use jesinia_application::speakers::SpeakerWrites;
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        store.enroll(example).await.unwrap();
    });
}

fn import_recording(app: &Opened, bundle: &crate::ImportBundle) {
    use jesinia_application::LibraryWrites;
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        store.import(bundle).await.unwrap();
    });
}

fn wait_eligibility(app: &mut Opened) {
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        app.cx
            .update(|cx| app.view.read(cx).speaker_eligibility_loaded())
    });
}

#[test]
fn a_blocked_speaker_choice_explains_and_saves_nothing() {
    use super::availability_checks::hover_explains;
    use crate::availability::Blocker;
    use jesinia_application::LibraryQueries;
    use jesinia_application::speakers::EligibilityReason;
    let fixture = tempfile::tempdir().unwrap();
    let bundle = eligibility_bundle(&fixture, ID, "row", "voice", &[(5_000, 9_000)]);
    use_fake_voices(Default::default());
    let mut app = open_with_people(fixture, bundle, &[("alex", "Alex"), ("sam", "Sam")], None);
    seed_example(
        &app,
        &saved_example("blocking-example", "sam", ID, "voice", 5_000, 9_000),
    );
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.reset_speaker_eligibility();
            cx.notify();
        })
    });
    wait_eligibility(&mut app);
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(
            view.naming_eligibility_blocker("alex", "row-0"),
            Some(Blocker::SpeakerEligibility(
                EligibilityReason::VerifiedForSomeoneElse
            ))
        );
        assert_eq!(view.naming_eligibility_blocker("sam", "row-0"), None);
    });
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("segments-view");
    app.click("edit-segment-row-0");
    assert!(app.shown("blocked:assign-row-0-alex"));
    assert!(!app.shown("blocked:assign-row-0-sam"));
    hover_explains(
        &mut app.visual,
        "blocked:assign-row-0-alex",
        "reason:SpeakerEligibility(VerifiedForSomeoneElse)",
    );
    assert!(!app.shown("keyboard-reason:assign-row-0-alex"));
    app.click("speaker-review-view");
    let mut explained = false;
    for _ in 0..80 {
        app.visual.dispatch_action(crate::NextFocus);
        if app.shown("keyboard-reason:assign-row-0-alex") {
            explained = true;
            break;
        }
    }
    assert!(
        explained,
        "Tab must reach the blocked speaker choice and visibly show its reason"
    );
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).eligibility_focus_keys()),
        ["assign-row-0-alex"]
    );
    // A refresh changes the blocker but keeps the same live control and focus.
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.reset_speaker_eligibility();
            cx.notify();
        })
    });
    app.wait_eligibility();
    assert!(app.shown("keyboard-reason:assign-row-0-alex"));
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).eligibility_focus_keys()),
        ["assign-row-0-alex"]
    );
    app.click("assign-row-0-alex");
    app.settle();
    app.cx.update(|cx| {
        assert!(
            app.view
                .read(cx)
                .detail
                .as_ref()
                .and_then(|detail| app.view.read(cx).queue_note_text(detail, "row-0"))
                .is_none()
        );
    });
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    let corrections = runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        store.detail(ID).await.unwrap().unwrap().corrections
    });
    assert!(corrections.is_empty());
}

#[test]
fn unavailable_voice_model_disables_naming_and_the_whole_batch() {
    use super::availability_checks::hover_explains;
    let mut app = open_short_voices(Default::default());
    wait_eligibility(&mut app);
    std::fs::remove_file(
        app.fixture
            .path()
            .join("models")
            .join("speakrs-community-1-cpu")
            .join("verified.json"),
    )
    .unwrap();
    app.cx.update(|cx| {
        app.view
            .update(cx, |view, cx| view.reload_voice_model_facts_for_test(cx))
    });
    app.wait_eligibility();
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("review-identify-row-2");
    assert!(app.shown("blocked:assign-row-2-alex"));
    hover_explains(
        &mut app.visual,
        "blocked:assign-row-2-alex",
        "reason:SpeakerEligibility(MissingSetup)",
    );
    app.click("assign-row-2-alex");
    app.settle();
    app.cx.update(|cx| {
        assert!(
            app.view
                .read(cx)
                .detail
                .as_ref()
                .and_then(|detail| app.view.read(cx).queue_note_text(detail, "row-2"))
                .is_none()
        );
    });
    app.click("review-identify-row-2");
    app.click("review-select-row-0");
    app.click("review-select-row-1");
    app.click("review-selection");
    app.click("batch-person-alex");
    let commit = leak(format!(
        "batch-commit-{}",
        app.cx
            .update(|cx| app.view.read(cx).batch_naming.armed_choice())
            .expect("the person is armed")
    ));
    let blocked = leak(format!("blocked:{commit}"));
    assert!(app.shown(blocked));
    hover_explains(
        &mut app.visual,
        blocked,
        "reason:SpeakerEligibility(MissingSetup)",
    );
    app.click(commit);
    app.settle();
    assert_eq!(named_and_taught(&app), (vec![None, None], vec![]));
}

#[test]
fn a_valid_short_group_commit_stays_available_and_teaches_together() {
    let mut app = open_short_voices(Default::default());
    wait_eligibility(&mut app);
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("review-select-row-0");
    app.click("review-select-row-1");
    app.click("review-selection");
    assert!(app.shown("review-short-0"));
    app.click("batch-person-alex");
    let commit = leak(format!(
        "batch-commit-{}",
        app.cx
            .update(|cx| app.view.read(cx).batch_naming.armed_choice())
            .expect("the person is armed")
    ));
    assert!(app.shown(commit));
    assert!(!app.shown(leak(format!("blocked:{commit}"))));
    app.click(commit);
    app.settle();
    assert_eq!(
        named_and_taught(&app),
        (
            vec![Some("alex".into()), Some("alex".into())],
            vec!["alex".into()]
        )
    );
}

#[test]
fn a_stale_recording_response_cannot_replace_the_new_recordings_evidence() {
    use crate::availability::Blocker;
    use jesinia_application::LibraryQueries;
    use jesinia_application::speakers::EligibilityReason;
    const SECOND: &str = "speaker-review-second";
    let fixture = tempfile::tempdir().unwrap();
    let first = eligibility_bundle(&fixture, ID, "row", "voice", &[(5_000, 9_000)]);
    let second = eligibility_bundle(
        &fixture,
        SECOND,
        "second",
        "second-track",
        &[(5_000, 9_000)],
    );
    use_fake_voices(Default::default());
    let mut app = open_with_people(fixture, first, &[("alex", "Alex"), ("sam", "Sam")], None);
    import_recording(&app, &second);
    seed_example(
        &app,
        &saved_example(
            "second-example",
            "sam",
            SECOND,
            "second-track",
            5_000,
            9_000,
        ),
    );
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.reset_speaker_eligibility();
            view.hold_next_speaker_eligibility(hold.clone());
            cx.notify();
        })
    });
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        app.cx
            .update(|cx| app.view.read(cx).speaker_eligibility_requested_recording() == Some(ID))
    });
    app.cx.update(|cx| {
        app.view
            .update(cx, |view, cx| view.open_recording(SECOND.into(), cx))
    });
    app.settle();
    wait_eligibility(&mut app);
    let blocked = Some(Blocker::SpeakerEligibility(
        EligibilityReason::VerifiedForSomeoneElse,
    ));
    app.cx.update(|cx| {
        assert_eq!(
            app.view
                .read(cx)
                .naming_eligibility_blocker("alex", "second-0"),
            blocked
        );
    });
    let completed = app
        .cx
        .update(|cx| app.view.read(cx).speaker_eligibility_completed());
    hold.add_permits(1);
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        app.cx.update(|cx| {
            let view = app.view.read(cx);
            view.speaker_eligibility_completed() > completed && view.speaker_eligibility_loaded()
        })
    });
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(
            view.detail
                .as_ref()
                .map(|detail| detail.recording.id.as_str()),
            Some(SECOND)
        );
        assert_eq!(view.naming_eligibility_blocker("alex", "second-0"), blocked);
    });
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("segments-view");
    app.click("edit-segment-second-0");
    assert!(app.shown("blocked:assign-second-0-alex"));
    app.click("assign-second-0-alex");
    app.settle();
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    let corrections = runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        store.detail(SECOND).await.unwrap().unwrap().corrections
    });
    assert!(corrections.is_empty());
}

fn stored_corrections(app: &Opened, recording: &str) -> Vec<jesinia_domain::Correction> {
    use jesinia_application::LibraryQueries;
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    runtime.block_on(async {
        let path = app.fixture.path().join("jesinia.db");
        let store = SqliteStore::new(open_existing(&path).await.unwrap());
        store.detail(recording).await.unwrap().unwrap().corrections
    })
}

#[test]
fn delayed_and_failed_evidence_reads_block_safely_and_recover() {
    use super::availability_checks::hover_explains;
    use crate::availability::Blocker;
    let fixture = tempfile::tempdir().unwrap();
    let bundle = eligibility_bundle(&fixture, ID, "row", "voice", &[(5_000, 9_000)]);
    use_fake_voices(Default::default());
    let mut app = open_with_people(fixture, bundle, &[("alex", "Alex")], None);
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("segments-view");
    app.click("edit-segment-row-0");

    // A delayed read blocks named choices, but not text editing or Unknown.
    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.reset_speaker_eligibility();
            view.hold_next_speaker_eligibility(hold.clone());
            cx.notify();
        })
    });
    assert!(app.shown("blocked:assign-row-0-alex"));
    hover_explains(
        &mut app.visual,
        "blocked:assign-row-0-alex",
        "reason:SpeakerEvidenceLoading",
    );
    assert!(!app.shown("blocked:unknown-row-0"));
    assert!(!app.shown("blocked:save-text-row-0"));
    app.click_now("assign-row-0-alex");
    app.visual.run_until_parked();
    assert!(stored_corrections(&app, ID).is_empty());
    assert!(app.cx.update(|cx| {
        app.view
            .read(cx)
            .detail
            .as_ref()
            .and_then(|detail| app.view.read(cx).queue_note_text(detail, "row-0"))
            .is_none()
    }));

    hold.add_permits(1);
    app.wait_eligibility();
    assert_eq!(
        app.cx.update(|cx| app
            .view
            .read(cx)
            .naming_eligibility_blocker("alex", "row-0")),
        None
    );

    // A failed read says so visibly and offers Check again before anything is saved.
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.reset_speaker_eligibility();
            view.fail_next_speaker_eligibility();
            cx.notify();
        })
    });
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        app.cx.update(|cx| {
            app.view
                .read(cx)
                .naming_eligibility_blocker("alex", "row-0")
                == Some(Blocker::SpeakerEvidenceFailed)
        })
    });
    assert!(app.shown("blocked:assign-row-0-alex"));
    assert!(app.shown("eligibility-retry-editor"));
    assert!(app.shown("eligibility-retry-editor-button"));
    let notice_bounds = bounds(&mut app.visual, "eligibility-retry-editor");
    let retry_bounds = bounds(&mut app.visual, "eligibility-retry-editor-button");
    assert!(
        notice_bounds.size.height <= px(32.),
        "wide failure notice should keep Check again on one wrapping row: {notice_bounds:?}"
    );
    assert!(retry_bounds.left() > notice_bounds.left());
    assert!(retry_bounds.right() <= notice_bounds.right() + px(1.));
    hover_explains(
        &mut app.visual,
        "blocked:assign-row-0-alex",
        "reason:SpeakerEvidenceFailed",
    );
    app.click_now("assign-row-0-alex");
    app.visual.run_until_parked();
    assert!(stored_corrections(&app, ID).is_empty());
    assert!(app.shown("eligibility-retry-editor-button"));

    app.click("eligibility-retry-editor-button");
    app.wait_eligibility();
    assert_eq!(
        app.cx.update(|cx| app
            .view
            .read(cx)
            .naming_eligibility_blocker("alex", "row-0")),
        None
    );
    app.click("assign-row-0-alex");
    app.settle();
    let corrections = stored_corrections(&app, ID);
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].profile_id.as_deref(), Some("alex"));
}

#[test]
fn delayed_and_failed_model_reads_block_safely_and_recover() {
    use super::availability_checks::hover_explains;
    use crate::availability::Blocker;
    let fixture = tempfile::tempdir().unwrap();
    let bundle = eligibility_bundle(&fixture, ID, "row", "voice", &[(5_000, 9_000)]);
    use_fake_voices(Default::default());
    let mut app = open_with_people(fixture, bundle, &[("alex", "Alex")], None);
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("segments-view");
    app.click("edit-segment-row-0");

    let hold = Arc::new(tokio::sync::Semaphore::new(0));
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.hold_next_voice_model_facts(hold.clone());
            view.reload_voice_model_facts_for_test(cx);
            cx.notify();
        })
    });
    assert!(app.shown("blocked:assign-row-0-alex"));
    hover_explains(
        &mut app.visual,
        "blocked:assign-row-0-alex",
        "reason:CheckingVoiceModel",
    );
    assert!(!app.shown("blocked:unknown-row-0"));
    assert!(!app.shown("blocked:save-text-row-0"));
    app.click_now("assign-row-0-alex");
    app.visual.run_until_parked();
    assert!(stored_corrections(&app, ID).is_empty());

    let completed = app
        .cx
        .update(|cx| app.view.read(cx).voice_model_facts_completed());
    hold.add_permits(1);
    app.wait_eligibility();
    assert!(
        app.cx
            .update(|cx| app.view.read(cx).voice_model_facts_completed())
            > completed
    );
    assert_eq!(
        app.cx.update(|cx| app
            .view
            .read(cx)
            .naming_eligibility_blocker("alex", "row-0")),
        None
    );

    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.fail_next_voice_model_facts();
            view.reload_voice_model_facts_for_test(cx);
            cx.notify();
        })
    });
    until(&app.cx, |_| {
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
        app.cx.update(|cx| {
            app.view
                .read(cx)
                .naming_eligibility_blocker("alex", "row-0")
                == Some(Blocker::VoiceModelCheckFailed)
        })
    });
    assert!(app.shown("blocked:assign-row-0-alex"));
    assert!(app.shown("eligibility-retry-editor"));
    assert!(app.shown("eligibility-retry-editor-button"));
    hover_explains(
        &mut app.visual,
        "blocked:assign-row-0-alex",
        "reason:VoiceModelCheckFailed",
    );
    app.click_now("assign-row-0-alex");
    app.visual.run_until_parked();
    assert!(stored_corrections(&app, ID).is_empty());
    assert!(app.shown("eligibility-retry-editor-button"));

    app.click("eligibility-retry-editor-button");
    app.wait_eligibility();
    assert_eq!(
        app.cx.update(|cx| app
            .view
            .read(cx)
            .naming_eligibility_blocker("alex", "row-0")),
        None
    );
    app.click("assign-row-0-alex");
    app.settle();
    let corrections = stored_corrections(&app, ID);
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].profile_id.as_deref(), Some("alex"));
}

#[test]
fn an_invalid_group_blocks_every_pick_and_a_valid_remainder_recovers() {
    use super::availability_checks::hover_explains;
    let mut app = open_short_voices(Default::default());
    app.wait_eligibility();
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("review-select-row-0");
    app.click("review-select-row-2");
    app.click("review-selection");
    app.click("batch-person-alex");
    let commit = leak(format!(
        "batch-commit-{}",
        app.cx
            .update(|cx| app.view.read(cx).batch_naming.armed_choice())
            .expect("the person is armed")
    ));
    let blocked = leak(format!("blocked:{commit}"));
    assert!(app.shown(blocked));
    hover_explains(
        &mut app.visual,
        blocked,
        "reason:SpeakerEligibility(TooShort)",
    );
    app.click(commit);
    app.settle();
    assert!(stored_corrections(&app, ID).is_empty());

    app.click("review-clear-selection");
    app.click("review-select-row-2");
    app.click("review-selection");
    app.click("batch-person-alex");
    let commit = leak(format!(
        "batch-commit-{}",
        app.cx
            .update(|cx| app.view.read(cx).batch_naming.armed_choice())
            .expect("the person is armed")
    ));
    assert!(!app.shown(leak(format!("blocked:{commit}"))));
    app.click(commit);
    app.settle();
    let corrections = stored_corrections(&app, ID);
    assert_eq!(corrections.len(), 1);
    assert_eq!(corrections[0].segment_id, "row-2");
    assert_eq!(corrections[0].profile_id.as_deref(), Some("alex"));
}

#[test]
fn suggestion_handler_rechecks_navigation_and_stale_source() {
    let mut app = open_voices(true, true);
    suggested(&mut app);
    wait_live(&mut app, &[("row-0", true)]);
    app.wait_eligibility();
    let candidate = app
        .cx
        .update(|cx| app.view.read(cx).rematch_candidate(ID, "row-0").cloned())
        .expect("a live suggestion was shown");
    let runtime = app.cx.update(|cx| app.view.read(cx).runtime.clone());
    let original = app.cx.update(|cx| {
        let library = app.view.read(cx).library.clone();
        runtime.block_on(library.show(ID)).unwrap()
    });

    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.requested_recording = Some("another-recording".into());
            view.confirm_rematch(candidate.clone(), "person".into(), cx);
        })
    });
    app.visual.run_until_parked();
    assert!(stored_corrections(&app, ID).is_empty());
    assert!(app.cx.update(|cx| {
        app.view
            .read(cx)
            .detail
            .as_ref()
            .and_then(|detail| app.view.read(cx).queue_note_text(detail, "row-0"))
            .is_none()
    }));

    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.requested_recording = Some(ID.into());
            let mut stale = original.clone();
            stale.tracks[0].available = false;
            view.detail = Some(crate::reader::Document::new(stale));
            cx.notify();
            view.confirm_rematch(candidate, "person".into(), cx);
        })
    });
    app.visual.run_until_parked();
    assert!(stored_corrections(&app, ID).is_empty());
    assert!(app.cx.update(|cx| {
        app.view
            .read(cx)
            .detail
            .as_ref()
            .and_then(|detail| app.view.read(cx).queue_note_text(detail, "row-0"))
            .is_none()
    }));
}

#[test]
fn comparison_handler_rechecks_navigation_and_stale_source() {
    use crate::availability::Blocker;
    use jesinia_application::speakers::{EligibilityReason, ResolveSuggestionInput};
    let fixture = tempfile::tempdir().unwrap();
    let bundle = eligibility_bundle(&fixture, ID, "row", "voice", &[(5_000, 9_000)]);
    use_fake_voices(Default::default());
    let app = open_with_people(fixture, bundle, &[("alex", "Alex"), ("sam", "Sam")], None);
    let review = app.cx.update(|cx| {
        let view = app.view.read(cx);
        let segment = &view.detail.as_ref().unwrap().segments[0];
        serde_json::from_value::<SpeakerSuggestionReview>(serde_json::json!({
            "review_revision": "r",
            "eligible_segments": [segment],
            "suggestion": {
                "id": "comparison", "recording_id": ID, "track_id": "voice",
                "start_ms": 5000, "end_ms": 9000, "model": "m", "revision": "1",
                "policy": {"minimum_score": 0.8, "minimum_margin": 0.1, "minimum_examples": 1},
                "decision": {"suggested_profile": "alex", "candidates": [], "reason": "suggested"},
                "created_at": "2026-01-01T00:00:00Z"
            }
        }))
        .unwrap()
    });
    let input = ResolveSuggestionInput {
        id: "comparison".into(),
        review_revision: "r".into(),
        action: "accept".into(),
        segment_id: Some("row-0".into()),
        profile_id: None,
    };
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.suggestion_review = Some(review);
            view.requested_recording = Some("another-recording".into());
            view.decide(input.clone(), cx);
            assert!(!view.deciding());
        })
    });
    app.visual.run_until_parked();
    assert!(stored_corrections(&app, ID).is_empty());

    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.requested_recording = Some(ID.into());
            let mut stale = (**view.detail.as_ref().unwrap()).clone();
            stale.tracks[0].available = false;
            view.detail = Some(crate::reader::Document::new(stale));
            assert_eq!(
                view.suggestion_eligibility_blocker("alex", "row-0"),
                Some(Blocker::SpeakerEligibility(EligibilityReason::MissingAudio))
            );
            view.decide(input, cx);
            assert!(!view.deciding());
        })
    });
    app.visual.run_until_parked();
    assert!(stored_corrections(&app, ID).is_empty());
}

#[test]
fn keyboard_focus_handles_prune_when_controls_leave_or_recording_changes() {
    const SECOND: &str = "speaker-review-focus-second";
    let fixture = tempfile::tempdir().unwrap();
    let first = eligibility_bundle(&fixture, ID, "row", "voice", &[(5_000, 9_000)]);
    let second = eligibility_bundle(
        &fixture,
        SECOND,
        "second",
        "second-track",
        &[(5_000, 9_000)],
    );
    use_fake_voices(Default::default());
    let mut app = open_with_people(fixture, first, &[("alex", "Alex"), ("sam", "Sam")], None);
    seed_example(
        &app,
        &saved_example("blocking-example", "sam", ID, "voice", 5_000, 9_000),
    );
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.reset_speaker_eligibility();
            cx.notify();
        })
    });
    app.click("segments-view");
    app.click("edit-segment-row-0");
    assert!(app.shown("blocked:assign-row-0-alex"));
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).eligibility_focus_keys()),
        ["assign-row-0-alex"]
    );

    // Closing the editor removes its disabled control; stale handles prune.
    app.click("edit-segment-row-0");
    assert!(!app.shown("blocked:assign-row-0-alex"));
    assert!(!app.shown("blocked:assign-row-0-alex"));
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).eligibility_focus_count()),
        0
    );

    app.click("edit-segment-row-0");
    assert!(app.shown("blocked:assign-row-0-alex"));
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).eligibility_focus_keys()),
        ["assign-row-0-alex"]
    );

    // Switching recordings drops the previous recording's handles immediately.
    import_recording(&app, &second);
    app.cx.update(|cx| {
        app.view
            .update(cx, |view, cx| view.open_recording(SECOND.into(), cx))
    });
    app.settle();
    app.wait_eligibility();
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).eligibility_focus_count()),
        0
    );
    app.click("segments-view");
    app.click("edit-segment-second-0");
    app.visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        app.cx
            .update(|cx| app.view.read(cx).eligibility_focus_count()),
        0
    );
}

#[test]
fn shift_click_selects_inclusive_filtered_range_across_virtualized_rows() {
    let mut app = open(tempfile::tempdir().unwrap(), transcript(ID, 300));
    app.visual.simulate_resize(gpui::size(px(1100.), px(900.)));
    app.click("speaker-review-view");
    let selected = |app: &Opened| {
        app.cx.update(|cx| {
            let mut ids: Vec<String> = app
                .view
                .read(cx)
                .selected_segments()
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            ids.sort();
            ids
        })
    };
    let reveal = |app: &mut Opened, row: usize| {
        app.cx.update(|cx| {
            app.view.update(cx, |view, cx| {
                view.speaker_review.list.scroll_to(gpui::ListOffset {
                    item_ix: row,
                    offset_in_item: px(0.),
                });
                cx.notify();
            })
        });
        app.visual.run_until_parked();
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
    };
    let shift_click = |app: &mut Opened, selector: &'static str| {
        let rect = bounds(&mut app.visual, selector);
        app.visual.simulate_click(rect.center(), Modifiers::shift());
        app.visual.run_until_parked();
    };

    reveal(&mut app, 280);
    app.click("review-select-row-280");
    reveal(&mut app, 10);
    app.click("review-select-row-10");
    assert_eq!(selected(&app), ["row-10", "row-280"]);

    // The far end of the range is rendered; the rows between are not.
    reveal(&mut app, 150);
    app.visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(app.visual.debug_bounds("review-select-row-100").is_none());
    shift_click(&mut app, "review-select-row-150");
    let picked = selected(&app);
    assert_eq!(picked.len(), 142, "rows 10..=150 plus the earlier row 280");
    for id in ["row-10", "row-100", "row-150", "row-280"] {
        assert!(picked.contains(&id.to_owned()), "missing {id}");
    }
    for id in ["row-0", "row-9", "row-151"] {
        assert!(!picked.contains(&id.to_owned()), "unexpected {id}");
    }

    // Shift from the same anchor extends backwards inclusively.
    reveal(&mut app, 5);
    shift_click(&mut app, "review-select-row-5");
    let picked = selected(&app);
    assert_eq!(picked.len(), 147);
    assert!(picked.contains(&"row-5".to_owned()));
    assert!(picked.contains(&"row-9".to_owned()));
    assert!(!picked.contains(&"row-4".to_owned()));

    // Clear ends the range; a Shift-click without an anchor adds only itself.
    app.click("review-clear-selection");
    assert!(selected(&app).is_empty());
    reveal(&mut app, 20);
    shift_click(&mut app, "review-select-row-20");
    assert_eq!(selected(&app), ["row-20"]);
    assert!(!app.shown("batch-disclosure"));
}

#[test]
fn range_anchor_invalidates_on_queue_changes_and_stale_clicks_are_ignored() {
    use jesinia_domain::{AudioTrack, TrackKind, TranscriptSegment};
    let fixture = tempfile::tempdir().unwrap();
    let audio = |name: &str| fixture.path().join(name);
    let (first, second) = (audio("voice.wav"), audio("voice-2.wav"));
    let track = |id: &str, path: &Path| AudioTrack {
        id: id.into(),
        recording_id: ID.into(),
        kind: TrackKind::System,
        path: path.display().to_string(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(1000),
        available: true,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    let mut bundle = transcript(ID, 6);
    bundle.tracks = vec![track("voice", &first), track("voice-2", &second)];
    bundle.segments = bundle
        .segments
        .into_iter()
        .enumerate()
        .map(|(row, segment)| TranscriptSegment {
            track_id: Some(if row % 2 == 0 { "voice" } else { "voice-2" }.into()),
            speaker_claim: None,
            start_ms: Some(row as i64 * 150),
            end_ms: Some(row as i64 * 150 + 150),
            evidence: serde_json::json!({}),
            ..segment
        })
        .collect();
    let ids: Vec<String> = bundle.segments.iter().map(|s| s.id.clone()).collect();
    let mut app = open(fixture, bundle);
    std::fs::copy(app.fixture.path().join("fixture.wav"), &second).unwrap();
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("speaker-review-view");
    let selector = |row: usize| leak(format!("review-select-{}", ids[row]));
    let selected = |app: &Opened| {
        app.cx.update(|cx| {
            let mut ids: Vec<String> = app
                .view
                .read(cx)
                .selected_segments()
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            ids.sort();
            ids
        })
    };
    let shift_click = |app: &mut Opened, row: usize| {
        let selector = selector(row);
        let rect = bounds(&mut app.visual, selector);
        app.visual.simulate_click(rect.center(), Modifiers::shift());
        app.visual.run_until_parked();
    };
    let search = |app: &Opened, query: &str| {
        app.cx.update(|cx| {
            app.view.update(cx, |view, cx| {
                view.transcript_query = query.into();
                view.refresh_reader_matches();
                cx.notify();
            })
        });
        app.cx.run_until_parked();
    };

    // A filter change clears the anchor even if the queue returns to the same rows.
    app.click(selector(0));
    app.click_review_filter("review-filter-confirmed");
    assert!(app.queue().is_empty());
    app.click("review-filter-open");
    shift_click(&mut app, 2);
    assert_eq!(selected(&app), [ids[0].clone(), ids[2].clone()]);
    assert!(!selected(&app).contains(&ids[1]));

    // Search also clears the anchor.
    search(&app, "row 5.");
    assert_eq!(app.queue(), [5]);
    search(&app, "");
    shift_click(&mut app, 4);
    assert_eq!(
        selected(&app),
        [ids[0].clone(), ids[2].clone(), ids[4].clone()]
    );
    assert!(!selected(&app).contains(&ids[3]));

    // Source filtering clears the anchor, preserving picks outside the new range.
    app.click("review-clear-selection");
    app.click(selector(1));
    app.choose_source(2);
    assert_eq!(app.queue(), [1, 3, 5]);
    shift_click(&mut app, 5);
    assert_eq!(selected(&app), [ids[1].clone(), ids[5].clone()]);
    assert!(!selected(&app).contains(&ids[3]));
    app.choose_source(0);
    app.click("review-clear-selection");

    // Another recording clears the anchor while each recording keeps its picks.
    app.click(selector(0));
    let (runtime, library) = app.cx.update(|cx| {
        let view = app.view.read(cx);
        (view.runtime.clone(), view.library.clone())
    });
    let mut other = transcript("other-recording", 2);
    for segment in &mut other.segments {
        segment.id = format!("other-{}", segment.id);
    }
    import_recording(&app, &other);
    let visit = |app: &Opened, id: &str| {
        app.cx.update(|cx| {
            app.view
                .update(cx, |view, cx| view.open_recording(id.into(), cx))
        });
        app.settle();
    };
    visit(&app, "other-recording");
    visit(&app, ID);
    shift_click(&mut app, 3);
    assert_eq!(selected(&app), [ids[0].clone(), ids[3].clone()]);
    assert!(!selected(&app).contains(&ids[1]));
    assert!(!selected(&app).contains(&ids[2]));
    app.click("review-clear-selection");

    // A membership change in the transcript clears the anchor too.
    app.click(selector(0));
    let detail = runtime.block_on(library.show(ID)).unwrap();
    let mut detail = detail.clone();
    detail.segments.remove(1);
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.receive_detail(crate::reader::Document::new(detail));
            cx.notify();
        })
    });
    app.cx.run_until_parked();
    assert_eq!(app.queue(), [0, 1, 2, 3, 4]);
    shift_click(&mut app, 3);
    assert_eq!(selected(&app), [ids[0].clone(), ids[3].clone()]);
    assert!(!selected(&app).contains(&ids[2]));

    // A click from a removed row or another recording does nothing.
    let before = selected(&app);
    app.cx.update(|cx| {
        app.view.update(cx, |view, cx| {
            view.select_review_segment(&ids[1], ID, true, cx);
            view.select_review_segment(&ids[2], "different-recording", true, cx);
            cx.notify();
        })
    });
    app.cx.run_until_parked();
    assert_eq!(selected(&app), before);
}

#[test]
fn keyboard_shift_enter_and_space_select_ranges_without_toggling() {
    let mut app = open(tempfile::tempdir().unwrap(), transcript(ID, 8));
    app.visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    app.click("speaker-review-view");
    let selected = |app: &Opened| {
        app.cx.update(|cx| {
            let mut ids: Vec<String> = app
                .view
                .read(cx)
                .selected_segments()
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            ids.sort();
            ids
        })
    };
    let focus_select = |app: &mut Opened, row: usize| {
        let id = format!("row-{row}");
        let selector = format!("review-select-{id}");
        let focus = app.cx.update(|cx| {
            let view = app.view.read(cx);
            let controls = view.speaker_review.row_controls.borrow();
            controls
                .get(&id)
                .and_then(|controls| {
                    controls
                        .iter()
                        .find(|control| control.selector == selector)
                        .map(|control| control.focus.clone())
                })
                .unwrap_or_else(|| panic!("missing {selector}"))
        });
        app.visual.update(|window, cx| focus.focus(window, cx));
        app.visual.run_until_parked();
        app.visual.update(|window, cx| window.draw(cx).clear(cx));
    };

    app.click("review-select-row-1");
    focus_select(&mut app, 5);
    press(&mut app.visual, "shift-enter");
    app.visual.run_until_parked();
    assert_eq!(
        selected(&app),
        (1..=5).map(|row| format!("row-{row}")).collect::<Vec<_>>()
    );
    assert!(!selected(&app).contains(&"row-6".to_owned()));

    // Shift-Space extends from the same anchor in the other direction.
    focus_select(&mut app, 0);
    press(&mut app.visual, "shift-space");
    app.visual.run_until_parked();
    assert_eq!(
        selected(&app),
        (0..=5).map(|row| format!("row-{row}")).collect::<Vec<_>>()
    );

    // Plain Enter still toggles one row and moves the anchor to it.
    focus_select(&mut app, 7);
    press(&mut app.visual, "enter");
    app.visual.run_until_parked();
    assert!(selected(&app).contains(&"row-7".to_owned()));
    assert!(!selected(&app).contains(&"row-6".to_owned()));
    focus_select(&mut app, 6);
    press(&mut app.visual, "shift-enter");
    app.visual.run_until_parked();
    assert_eq!(
        selected(&app),
        (0..=7).map(|row| format!("row-{row}")).collect::<Vec<_>>()
    );
    assert!(!app.shown("batch-disclosure"));
}

#[test]
fn first_person_can_be_created_and_taught_without_leaving_review() {
    let fixture = tempfile::tempdir().unwrap();
    let bundle = eligibility_bundle(&fixture, ID, "row", "voice", &[(2000, 6000), (8000, 12000)]);
    use_fake_voices(Default::default());
    let mut app = open(fixture, bundle);
    app.click("speaker-review-view");
    app.click("review-identify-row-0");
    app.click("inline-add-person");
    super::transcript_review_checks::press(&mut app.visual, "escape");
    assert!(!app.shown("save-person"));
    assert!(app.shown("segment-editor-row-0"));
    app.click("inline-add-person");
    let view = app.view.clone();
    app.visual.update(|window, cx| {
        let input = view.read(cx).person_name.clone();
        input.update(cx, |input, cx| input.set_value("First speaker", window, cx));
    });
    app.click("save-person");
    app.settle();
    let person = app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(view.editing_segment.as_deref(), Some("row-0"));
        assert_eq!(view.speaker_review.counts[4], 0);
        assert_eq!(view.profiles.len(), 1);
        view.profiles[0].id.clone()
    });
    app.click(leak(format!("assign-row-0-{person}")));
    app.settle();
    app.cx.update(|cx| {
        let view = app.view.read(cx);
        assert_eq!(view.speaker_review.counts[4], 1);
        assert_eq!(view.editing_segment.as_deref(), Some("row-1"));
        let detail = view.detail.as_ref().unwrap();
        assert!(
            view.queue_note_text(detail, "row-0")
                .unwrap()
                .contains("Voice example saved")
        );
    });
}
