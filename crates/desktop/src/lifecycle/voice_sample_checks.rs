//! Screened samples of a saved person label: listening, skipping and saving one
//! confirmed clip at a time. Audio is synthetic and nothing reaches a device or
//! a model.
use super::source_label_checks::seed;
use super::transcript_review_checks::{click, context};
use super::*;
use crate::TestVoice;
use crate::library::RecordingTab;
use gpui::px;
use jesinia_application::speakers::{SpeakerQueries, SpeakerWrites};
use jesinia_application::voice_review::ClipScreener;
use jesinia_application::{
    AudioPlayback, CapabilityError, LocalModels, ModelInfo, ModelSelection,
    processing::{EmbeddingOutput, EmbeddingRequest, VoiceEmbeddings},
};
use jesinia_domain::AudioTrack;
use jesinia_domain::voice_samples::{ClipLevels, LEVEL_WINDOW_MS};
use std::sync::atomic::AtomicUsize;

const ID: &str = "label-checks";

#[derive(Default)]
struct Stage {
    plays: AtomicUsize,
    saves: AtomicUsize,
    fail: AtomicBool,
    /// Playback stays unfinished until told otherwise.
    hold: AtomicBool,
}

#[async_trait::async_trait]
impl AudioPlayback for Stage {
    async fn play(&self, _: &AudioTrack, _: i64, _: i64) -> Result<(), CapabilityError> {
        self.plays.fetch_add(1, Ordering::SeqCst);
        while self.hold.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Err(CapabilityError::message("synthetic playback failure"));
        }
        Ok(())
    }
    async fn play_from(&self, _: &AudioTrack, _: i64) -> Result<(), CapabilityError> {
        unreachable!()
    }
}

#[async_trait::async_trait]
impl ClipScreener for Stage {
    async fn measure(
        &self,
        _: &AudioTrack,
        intervals: &[(i64, i64)],
    ) -> Result<Vec<Option<ClipLevels>>, CapabilityError> {
        Ok(intervals
            .iter()
            .map(|&(start, end)| {
                Some(ClipLevels {
                    decoded_ms: end - start,
                    finite: true,
                    windows: vec![0.2; ((end - start) / LEVEL_WINDOW_MS) as usize],
                })
            })
            .collect())
    }
}

#[async_trait::async_trait]
impl VoiceEmbeddings for Stage {
    async fn embed(&self, _: &EmbeddingRequest) -> Result<EmbeddingOutput, CapabilityError> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        Ok(EmbeddingOutput {
            model: "synthetic".into(),
            revision: "1".into(),
            vector: vec![1., 0.],
            metrics: serde_json::json!({}),
        })
    }
}

#[async_trait::async_trait]
impl LocalModels for Stage {
    async fn selection(&self) -> Result<ModelSelection, CapabilityError> {
        Ok(Default::default())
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

#[test]
fn a_saved_person_label_is_taught_one_heard_clip_at_a_time() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        seed(&store, root).await;
        // Turns 1 and 18 are long enough to teach a voice and far enough apart
        // to both be offered. Turn 18 stops before the second voice starts.
        let pool = open_existing(&root.join("jesinia.db")).await.unwrap();
        for (turn, end) in [(1, 6_000), (18, 39_500)] {
            sqlx::query(
                "UPDATE segments SET data=json_set(data,'$.end_ms',?2,
                 '$.evidence.local_end_ms',?2) WHERE id=?1",
            )
            .bind(format!("turn-{turn:02}"))
            .bind(end)
            .execute(&pool)
            .await
            .unwrap();
        }
        // Their neighbours would otherwise talk over them.
        for turn in [2, 19] {
            sqlx::query(
                "UPDATE segments SET data=json_set(data,'$.start_ms',?2,'$.end_ms',?3,
                 '$.evidence.local_start_ms',?2,'$.evidence.local_end_ms',?3) WHERE id=?1",
            )
            .bind(format!("turn-{turn:02}"))
            .bind(turn * 2000 + 2000)
            .bind(turn * 2000 + 2500)
            .execute(&pool)
            .await
            .unwrap();
        }
        store
    });
    fs::write(root.join("label-mic.synthetic"), b"synthetic source").unwrap();
    let stage = Arc::new(Stage::default());
    crate::TEST_VOICE.set(Some(TestVoice {
        player: stage.clone(),
        screener: stage.clone(),
        embeddings: stage.clone(),
        models: stage.clone(),
    }));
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
    let press = |visual: &mut VisualTestContext, selector: &'static str| {
        visual.run_until_parked();
        click(visual, selector);
        visual.run_until_parked();
    };
    let choose = |visual: &mut VisualTestContext, selector: &'static str| {
        press(visual, selector);
        settle();
        visual.run_until_parked();
    };
    let heard = || {
        cx.update(|cx| {
            let open = view.read(cx).voice_samples.open.as_ref();
            open.and_then(|open| open.heard.as_ref())
                .map(|heard| heard.segment_id().to_owned())
        })
    };
    let offered = || {
        cx.update(|cx| {
            let open = view.read(cx).voice_samples.open.as_ref();
            open.and_then(|open| open.screened.as_ref())
                .map(|screened| {
                    screened
                        .review()
                        .samples
                        .iter()
                        .map(|sample| sample.segment_id.clone())
                        .collect::<Vec<_>>()
                })
        })
    };
    let examples = || runtime.block_on(store.examples(None)).unwrap();
    // What the Save button drawn for this turn would send now.
    let drawn = |turn: &str| {
        cx.update(|cx| {
            let open = view.read(cx).voice_samples.open.as_ref().unwrap();
            let review = open.screened.as_ref().unwrap().review();
            (
                open.request.batch_id.clone(),
                turn.to_owned(),
                review.review_revision.clone(),
            )
        })
    };
    let press_save = |(batch, turn, revision): &(String, String, String)| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.save_voice_sample(batch, turn, revision, cx)
            })
        });
    };
    let shown_name = || {
        cx.update(|cx| {
            let open = view.read(cx).voice_samples.open.as_ref();
            open.and_then(|open| open.screened.as_ref())
                .map(|screened| screened.review().person_name.clone())
        })
    };
    let audio_tab = |visual: &mut VisualTestContext| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.recording_tab = RecordingTab::Audio;
                view.selected_track = Some("label-mic".into());
                cx.notify();
            })
        });
        visual.run_until_parked();
    };

    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    settle();
    audio_tab(&mut visual);

    // Label two turns as the person, then ask for samples.
    for selector in [
        "label-source",
        "label-person",
        "label-person-person",
        "label-chosen",
        "label-turn-turn-01",
        "label-turn-turn-18",
        "label-preview",
    ] {
        choose(&mut visual, selector);
    }
    // Each turn lasts long enough, so the label asks to confirm the voice.
    for selector in ["label-apply", "label-confirm"] {
        choose(&mut visual, selector);
    }
    choose(&mut visual, "label-voice-0");
    let state = cx.update(|cx| {
        let view = view.read(cx);
        format!(
            "{} pending={} status={:?} error={:?}",
            view.voice_samples.diagnostic(),
            view.pending,
            view.status,
            view.last_error
        )
    });
    assert_eq!(offered().expect(&state), ["turn-01", "turn-18"]);
    assert!(shows(&mut visual, "blocked:voice-save-0"), "not heard yet");
    assert_eq!(stage.plays.load(Ordering::SeqCst), 0);

    // A failed or stopped playback leaves nothing to save.
    stage.fail.store(true, Ordering::SeqCst);
    choose(&mut visual, "voice-play-0");
    assert_eq!(heard(), None);
    assert!(shows(&mut visual, "blocked:voice-save-0"));
    assert!(shows(&mut visual, "voice-note"));
    stage.fail.store(false, Ordering::SeqCst);
    stage.hold.store(true, Ordering::SeqCst);
    press(&mut visual, "voice-play-0");
    assert!(shows(&mut visual, "blocked:voice-save-0"), "still playing");
    choose(&mut visual, "voice-play-0");
    stage.hold.store(false, Ordering::SeqCst);
    assert_eq!(heard(), None);
    press_save(&drawn("turn-01"));
    settle();
    assert!(examples().is_empty());

    // Only the latest finished clip can be saved.
    choose(&mut visual, "voice-play-0");
    assert_eq!(heard().as_deref(), Some("turn-01"));
    assert!(!shows(&mut visual, "blocked:voice-save-0"));
    assert!(shows(&mut visual, "blocked:voice-save-1"));
    choose(&mut visual, "voice-play-1");
    assert_eq!(heard().as_deref(), Some("turn-18"));
    assert!(shows(&mut visual, "blocked:voice-save-0"));

    // A control drawn for another row, label or earlier records can't use it.
    let (batch, turn, revision) = drawn("turn-18");
    for stale in [
        drawn("turn-01"),
        ("another-batch".into(), turn.clone(), revision.clone()),
        (batch, turn, "earlier-records".into()),
    ] {
        press_save(&stale);
        settle();
        assert_eq!(heard().as_deref(), Some("turn-18"));
    }
    assert!(examples().is_empty());
    assert_eq!(stage.saves.load(Ordering::SeqCst), 0);

    // Skipping drops it, and so does leaving.
    choose(&mut visual, "voice-skip-1");
    assert_eq!(heard(), None);
    assert!(!shows(&mut visual, "voice-save-1"));
    choose(&mut visual, "voice-skip-1");
    assert!(shows(&mut visual, "blocked:voice-save-1"));
    choose(&mut visual, "voice-play-0");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(crate::Area::Speakers, cx);
            view.navigate(crate::Area::Library, cx);
        })
    });
    settle();
    assert_eq!(heard(), None);
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    settle();
    audio_tab(&mut visual);
    assert!(!shows(&mut visual, "voice-samples"));
    choose(&mut visual, "label-history-toggle");
    choose(&mut visual, "label-voice-0");
    assert!(examples().is_empty());
    assert_eq!(stage.saves.load(Ordering::SeqCst), 0);

    // One confirmation saves one example, however often it is repeated.
    choose(&mut visual, "voice-play-0");
    let button = drawn("turn-01");
    press_save(&button);
    press_save(&button);
    settle();
    visual.run_until_parked();
    let saved = examples();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].profile_id, "person");
    assert_eq!((saved[0].start_ms, saved[0].end_ms), (2_000, 6_000));
    assert_eq!(stage.saves.load(Ordering::SeqCst), 1);
    assert_eq!(heard(), None);
    assert_eq!(offered().unwrap(), ["turn-18"]);
    cx.update(|cx| {
        let counts = view.read(cx).voice_counts.as_ref().expect("counted");
        assert_eq!(
            (counts["person"].examples, counts["person"].recordings),
            (1, 1)
        );
    });

    // Removing the example through People needs a fresh listen.
    choose(&mut visual, "voice-play-0");
    assert_eq!(heard().as_deref(), Some("turn-18"));
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(crate::Area::Speakers, cx)));
    settle();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.select_person(Some("person".into()));
            view.speaker_list_only = false;
            view.load_examples(cx);
        })
    });
    settle();
    choose(&mut visual, "example-remove-0");
    choose(&mut visual, "confirm-delete");
    assert!(examples().is_empty());
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(crate::Area::Library, cx)));
    settle();
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    settle();
    audio_tab(&mut visual);
    choose(&mut visual, "label-history-toggle");
    choose(&mut visual, "label-voice-0");
    assert_eq!(heard(), None);
    assert_eq!(offered().unwrap(), ["turn-01", "turn-18"]);
    assert!(shows(&mut visual, "blocked:voice-save-0"));

    // A clip heard before the records changed can't be saved.
    choose(&mut visual, "voice-play-0");
    let changed = runtime.block_on(async {
        let pool = open_existing(&root.join("jesinia.db")).await.unwrap();
        sqlx::query("UPDATE segments SET data=json_set(data,'$.text','changed') WHERE id=?1")
            .bind("turn-10")
            .execute(&pool)
            .await
            .unwrap()
    });
    assert_eq!(changed.rows_affected(), 1);
    choose(&mut visual, "voice-save-0");
    assert!(examples().is_empty());
    assert_eq!(heard(), None);
    assert!(shows(&mut visual, "voice-screen-again"));
    assert!(shows(&mut visual, "voice-note"));
    choose(&mut visual, "voice-screen-again");
    assert!(shows(&mut visual, "blocked:voice-save-0"));

    // Leaving while a clip plays stops it, and its result never arrives.
    stage.hold.store(true, Ordering::SeqCst);
    press(&mut visual, "voice-play-0");
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(crate::Area::Speakers, cx)));
    stage.hold.store(false, Ordering::SeqCst);
    settle();
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(crate::Area::Library, cx)));
    settle();
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ID.into(), cx)));
    settle();
    audio_tab(&mut visual);
    choose(&mut visual, "label-history-toggle");
    choose(&mut visual, "label-voice-0");
    assert_eq!(heard(), None);

    // So do another tab, and records that changed under a heard clip.
    choose(&mut visual, "voice-play-0");
    assert!(heard().is_some());
    choose(&mut visual, "processing-tab");
    assert_eq!(heard(), None);
    choose(&mut visual, "audio-tab");
    assert!(shows(&mut visual, "blocked:voice-save-0"));
    choose(&mut visual, "voice-play-0");
    runtime.block_on(async {
        let pool = open_existing(&root.join("jesinia.db")).await.unwrap();
        sqlx::query("UPDATE segments SET data=json_set(data,'$.text','again') WHERE id=?1")
            .bind("turn-10")
            .execute(&pool)
            .await
            .unwrap();
    });
    cx.update(|cx| view.update(cx, |view, cx| view.reload_labeled_recording(ID.into(), cx)));
    settle();
    assert_eq!(heard(), None);
    assert_eq!(offered(), None);
    choose(&mut visual, "voice-screen-again");
    choose(&mut visual, "voice-play-0");
    // Closing the panel forgets the clip.
    choose(&mut visual, "label-voice-0");
    assert!(!shows(&mut visual, "voice-samples"));
    assert!(cx.update(|cx| view.read(cx).voice_samples.open.is_none()));
    assert!(examples().is_empty());
    choose(&mut visual, "label-voice-0");

    // Another source closes the panel and forgets the clip.
    choose(&mut visual, "voice-play-0");
    assert!(heard().is_some());
    choose(&mut visual, "source-card-label-system");
    assert!(cx.update(|cx| view.read(cx).voice_samples.open.is_none()));
    choose(&mut visual, "source-card-label-mic");
    choose(&mut visual, "label-history-toggle");
    choose(&mut visual, "label-voice-0");

    // A rename made elsewhere refuses the clip heard under the old name.
    assert_eq!(shown_name().as_deref(), Some("Synthetic Person"));
    choose(&mut visual, "voice-play-0");
    let old_button = drawn("turn-01");
    let saves = stage.saves.load(Ordering::SeqCst);
    assert!(
        runtime
            .block_on(store.rename_profile("person", "Renamed"))
            .unwrap()
    );
    choose(&mut visual, "voice-save-0");
    assert!(examples().is_empty());
    assert_eq!(stage.saves.load(Ordering::SeqCst), saves);
    assert_eq!(heard(), None);
    assert_eq!(shown_name(), None, "the old name is gone");
    choose(&mut visual, "voice-screen-again");
    assert_eq!(shown_name().as_deref(), Some("Renamed"));
    choose(&mut visual, "voice-play-0");
    press_save(&old_button);
    settle();
    assert_eq!(heard().as_deref(), Some("turn-01"));
    // It also refuses an audition itself.
    assert!(
        runtime
            .block_on(store.rename_profile("person", "Again"))
            .unwrap()
    );
    choose(&mut visual, "voice-play-0");
    assert_eq!(heard(), None);
    choose(&mut visual, "voice-screen-again");
    assert_eq!(shown_name().as_deref(), Some("Again"));

    // A rename People reports refreshes an open panel without being asked.
    choose(&mut visual, "voice-play-0");
    assert!(
        runtime
            .block_on(store.rename_profile("person", "Final"))
            .unwrap()
    );
    let profiles = runtime.block_on(store.profiles()).unwrap();
    cx.update(|cx| view.update(cx, |view, cx| view.people_changed(None, profiles, cx)));
    settle();
    visual.run_until_parked();
    assert_eq!(heard(), None);
    assert_eq!(shown_name().as_deref(), Some("Final"));
    assert!(shows(&mut visual, "blocked:voice-save-0"));
    assert!(examples().is_empty());

    // Narrow windows keep every control on screen.
    visual.simulate_resize(gpui::size(px(760.), px(6000.)));
    for selector in ["voice-play-0", "voice-save-0", "voice-skip-0"] {
        visual.run_until_parked();
        let rect = super::transcript_review_checks::bounds(&mut visual, selector);
        assert!(rect.right() <= px(760.), "{selector}: {rect:?}");
    }
}
