//! The whole review loop over two synthetic recordings: name a clean turn,
//! re-identify, play and confirm a suggestion, re-identify again, then meet the
//! same voice in another recording. Voices are simulated; no personal audio or
//! model is used.
use super::speaker_review_checks::FakeVoices;
use super::transcript_review_checks::{click, context};
use super::*;
use crate::{AudioTrack, ImportBundle, Recording, TrackKind, TranscriptSegment};
use gpui::px;
use jesinia_application::{
    LibraryQueries, LibraryWrites,
    processing::RunWrites,
    speakers::{RematchSkip, SavedRematchPass, SavedRematchResult, SpeakerQueries, SpeakerWrites},
};
use jesinia_domain::{ProcessingRun, SpeakerInterval, SpeakerProfile};

const FIRST: &str = "loop-first";
const SECOND: &str = "loop-second";

fn leak(text: String) -> &'static str {
    Box::leak(text.into_boxed_str())
}

/// One recording with one source, given as (segment ID, start) of 4 s turns.
/// A turn whose ID ends in "short" lasts one second.
fn bundle(root: &Path, recording: &str, turns: &[(&str, i64)]) -> ImportBundle {
    let track = format!("{recording}-track");
    let path = root.join(format!("{recording}.wav"));
    let mut audio = fs::read(root.join("fixture.wav")).unwrap();
    audio.extend_from_slice(recording.as_bytes());
    fs::write(&path, audio).unwrap();
    ImportBundle {
        recording: Recording {
            id: recording.into(),
            source_key: format!("fixture:{recording}"),
            source_kind: "meeting".into(),
            source_title: format!("Synthetic {recording}"),
            title_override: None,
            generated_title: None,
            created_at: "2026-01-01".into(),
            duration_ms: Some(20_000),
            metadata: serde_json::json!({}),
        },
        tracks: vec![AudioTrack {
            id: track.clone(),
            recording_id: recording.into(),
            kind: TrackKind::System,
            path: path.display().to_string(),
            start_offset_ms: Some(0),
            sample_rate: Some(16000),
            duration_ms: Some(20_000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: serde_json::json!({}),
        }],
        segments: turns
            .iter()
            .enumerate()
            .map(|(ordinal, (id, start))| {
                let end = start + if id.ends_with("short") { 1_000 } else { 4_000 };
                TranscriptSegment {
                    id: (*id).into(),
                    recording_id: recording.into(),
                    run_id: format!("import:{recording}"),
                    track_id: Some(track.clone()),
                    ordinal,
                    start_ms: Some(*start),
                    end_ms: Some(end),
                    text: format!("Synthetic words {id}"),
                    speaker_claim: None,
                    evidence: serde_json::json!({"local_start_ms": start, "local_end_ms": end}),
                }
            })
            .collect(),
        original: serde_json::json!({}),
        warnings: vec![],
    }
}

/// Saved speaker detection covering the whole source with two voices.
async fn detect(store: &SqliteStore, recording: &str) {
    let track = format!("{recording}-track");
    let mut run = ProcessingRun {
        id: format!("speakers-{recording}"),
        recording_id: recording.into(),
        kind: "diarization".into(),
        model: "synthetic".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: "2026-01-02".into(),
        completed_at: None,
        configuration: serde_json::json!({"track": {"id": track}, "request": {}}),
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
            track_id: Some(track.clone()),
        })
        .collect();
    run.status = "completed".into();
    run.result = serde_json::json!({ "intervals": intervals });
    store.finish(&run, &[]).await.unwrap();
}

struct Desk {
    root: tempfile::TempDir,
    cx: TestAppContext,
    view: gpui::Entity<Workbench>,
    visual: VisualTestContext,
    runtime: Arc<tokio::runtime::Runtime>,
    store: SqliteStore,
    _release: ReleaseOnDrop,
}

/// Both recordings and one person without any voice example, saved before launch.
fn launch_library() -> Desk {
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let bridge = helper(path);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(path, &runtime);
    super::recognition_checks::configure_verified_embedding(path, &runtime);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&path.join("jesinia.db")).await.unwrap());
        for (recording, turns) in [
            (
                FIRST,
                &[
                    ("first-clean", 0),
                    ("first-again", 5_000),
                    ("first-stranger", 10_000),
                    ("first-short", 15_000),
                ][..],
            ),
            (
                SECOND,
                &[("second-known", 2_000), ("second-stranger", 10_000)][..],
            ),
        ] {
            store.import(&bundle(path, recording, turns)).await.unwrap();
            detect(&store, recording).await;
        }
        store
            .create_profile(&SpeakerProfile {
                id: "person".into(),
                name: "Synthetic Person".into(),
                created_at: "2026-01-01".into(),
            })
            .await
            .unwrap();
        store
    });
    let voices = Arc::new(FakeVoices::default());
    crate::TEST_VOICE.set(Some(crate::TestVoice {
        player: voices.clone(),
        screener: voices.clone(),
        embeddings: voices.clone(),
        models: voices,
    }));
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, path)
            .unwrap();
    let (_events, launch) = prepare_desktop(
        path.to_path_buf(),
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
    let release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(px(1100.), px(1800.)));
    Desk {
        root,
        cx,
        view,
        visual,
        runtime,
        store,
        _release: release,
    }
}

impl Desk {
    fn draw(&mut self) {
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn wait_eligibility(&mut self) {
        until(&self.cx, |_| {
            self.visual.update(|window, cx| window.draw(cx).clear(cx));
            self.cx
                .update(|cx| self.view.read(cx).speaker_eligibility_settled())
        });
    }

    fn click(&mut self, selector: &'static str) {
        self.wait_eligibility();
        click(&mut self.visual, selector);
        self.visual.run_until_parked();
    }

    fn shown(&mut self, selector: &'static str) -> bool {
        self.draw();
        self.visual.debug_bounds(selector).is_some()
    }

    fn settle(&self) {
        until(&self.cx, |_| {
            self.cx.update(|cx| {
                let view = self.view.read(cx);
                !view.busy() && view.speaker_queue_view.settled()
            })
        });
    }

    /// Opens a recording from the library list, then Speaker review.
    fn review(&mut self, recording: &str) {
        self.settle();
        self.click(leak(format!("recording-row:{recording}")));
        until(&self.cx, |_| {
            self.cx.update(|cx| {
                let view = self.view.read(cx);
                !view.busy()
                    && view
                        .detail
                        .as_ref()
                        .is_some_and(|detail| detail.recording.id == recording)
            })
        });
        self.click("speaker-review-view");
    }

    /// The turns currently offered a live suggestion, once it is `expected`.
    fn wait_live(&mut self, recording: &str, turns: &[&str], expected: &[&str]) {
        self.settle();
        until(&self.cx, |_| {
            // Suggestions are read when a frame shows they are needed.
            self.visual.update(|window, cx| window.draw(cx).clear(cx));
            self.cx.update(|cx| {
                let view = self.view.read(cx);
                let offered: Vec<_> = turns
                    .iter()
                    .copied()
                    .filter(|turn| view.rematch_candidate(recording, turn).is_some())
                    .collect();
                offered == expected
            })
        });
    }

    fn latest_pass(&self, recording: &str) -> Option<SavedRematchPass> {
        self.cx.update(|cx| {
            let (of, history) = self.view.read(cx).rematch.history.as_ref()?;
            (of == recording).then(|| history.latest.clone()).flatten()
        })
    }

    /// Re-identifies by click and returns the newly saved pass.
    fn reidentify(&mut self, recording: &str) -> SavedRematchPass {
        self.settle();
        let before = self.latest_pass(recording).map(|pass| pass.pass_id);
        self.click("rematch-start");
        until(&self.cx, |_| {
            let done = self.cx.update(|cx| {
                let rematch = &self.view.read(cx).rematch;
                assert!(rematch.note.is_none(), "{:?}", rematch.note);
                rematch.running.is_none()
            });
            done && self.latest_pass(recording).map(|pass| pass.pass_id) != before
        });
        self.latest_pass(recording).unwrap()
    }

    /// The person each corrected turn is named as, in saved order.
    fn decisions(&self, recording: &str) -> Vec<(String, Option<String>)> {
        self.runtime
            .block_on(self.store.detail(recording))
            .unwrap()
            .unwrap()
            .corrections
            .into_iter()
            .map(|correction| (correction.segment_id, correction.profile_id))
            .collect()
    }

    /// The recordings the person's voice examples came from.
    fn taught_from(&self) -> Vec<(String, i64)> {
        let mut taught: Vec<_> = self
            .runtime
            .block_on(self.store.examples(Some("person")))
            .unwrap()
            .into_iter()
            .map(|example| (example.recording_id, example.start_ms))
            .collect();
        taught.sort();
        taught
    }
}

fn result<'a>(pass: &'a SavedRematchPass, turn: &str) -> &'a SavedRematchResult {
    &pass
        .outcomes
        .iter()
        .find(|outcome| outcome.segment_id == turn)
        .unwrap()
        .result
}

#[test]
fn a_named_voice_is_confirmed_then_recognized_in_another_recording() {
    let mut desk = launch_library();
    const TURNS: [&str; 4] = [
        "first-clean",
        "first-again",
        "first-stranger",
        "first-short",
    ];

    // Name one clean turn by hand; that teaches the voice from it.
    desk.review(FIRST);
    desk.click("review-identify-first-clean");
    desk.click("assign-first-clean-person");
    desk.settle();
    // The saved turn leaves To review. Close the automatically opened next turn.
    assert!(desk.shown("assign-first-again-person"));
    desk.click("review-identify-first-again");
    assert_eq!(desk.taught_from(), [(FIRST.to_owned(), 0)]);

    let pass = desk.reidentify(FIRST);
    assert_eq!(
        crate::rematch_view::summary_lines(&pass.counts()),
        [
            "4 segments: 1 confirmed by you, 2 compared, 1 skipped",
            "Of 2 compared: 1 suggested (1 new), 1 unresolved",
        ]
    );
    assert!(matches!(
        result(&pass, "first-clean"),
        SavedRematchResult::Confirmed
    ));
    assert!(matches!(
        result(&pass, "first-stranger"),
        SavedRematchResult::Unresolved { .. }
    ));
    assert!(matches!(
        result(&pass, "first-short"),
        SavedRematchResult::Skipped {
            reason: RematchSkip::OutsideClipLength
        }
    ));
    desk.wait_live(FIRST, &TURNS, &["first-again"]);

    // Listen to the suggestion, then confirm it.
    desk.click("review-play-first-again");
    desk.settle();
    let played = fs::read_to_string(desk.root.path().join("interval-plays")).unwrap();
    assert!(played.contains("loop-first.wav"), "{played}");
    desk.click("review-confirm-first-again");
    desk.wait_live(FIRST, &TURNS, &[]);
    assert_eq!(
        desk.taught_from(),
        [(FIRST.to_owned(), 0), (FIRST.to_owned(), 5_000)]
    );
    let named = vec![
        ("first-clean".to_owned(), Some("person".to_owned())),
        ("first-again".to_owned(), Some("person".to_owned())),
    ];
    assert_eq!(desk.decisions(FIRST), named);

    let pass = desk.reidentify(FIRST);
    assert_eq!(
        crate::rematch_view::summary_lines(&pass.counts()),
        [
            "4 segments: 2 confirmed by you, 1 compared, 1 skipped",
            "Of 1 compared: 0 suggested (0 new), 1 unresolved",
        ]
    );
    desk.wait_live(FIRST, &TURNS, &[]);

    // The same voice is suggested in another recording; a stranger is not.
    desk.review(SECOND);
    let pass = desk.reidentify(SECOND);
    assert_eq!(
        crate::rematch_view::summary_lines(&pass.counts()),
        [
            "2 segments: 0 confirmed by you, 2 compared, 0 skipped",
            "Of 2 compared: 1 suggested (1 new), 1 unresolved",
        ]
    );
    assert!(matches!(
        result(&pass, "second-stranger"),
        SavedRematchResult::Unresolved { .. }
    ));
    desk.wait_live(
        SECOND,
        &["second-known", "second-stranger"],
        &["second-known"],
    );
    assert!(desk.shown("review-live-0"));
    assert!(!desk.shown("review-live-1"));
    // Suggesting names nobody and teaches nothing.
    assert!(desk.decisions(SECOND).is_empty());
    assert_eq!(desk.taught_from().len(), 2);

    // The first recording keeps its names after reopening and a people refresh.
    desk.review(FIRST);
    desk.cx
        .update(|cx| desk.view.update(cx, |view, cx| view.refresh_profiles(cx)));
    desk.settle();
    desk.click("review-more-filters");
    desk.click("review-filter-confirmed");
    assert!(desk.shown("review-state-0-Confirmed"));
    assert!(desk.shown("review-state-1-Confirmed"));
    assert_eq!(desk.decisions(FIRST), named);
    until(&desk.cx, |_| desk.latest_pass(FIRST).is_some());
    assert_eq!(desk.latest_pass(FIRST).unwrap().counts().confirmed, 2);
}
