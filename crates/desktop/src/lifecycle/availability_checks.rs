//! The recording and dictation controls through the real workbench: what is
//! disabled, why, and that hovering says so. The helper is simulated.
use super::transcript_review_checks::{bounds, click, context};
use super::*;
use crate::availability::Blocker;
use crate::settings_view::SettingsTab;
use gpui::{Modifiers, div, point, prelude::*, px, size};

/// Draws, then returns whether the selector is on screen.
pub(crate) fn shown(visual: &mut VisualTestContext, selector: &'static str) -> bool {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.debug_bounds(selector).is_some()
}

#[track_caller]
pub(crate) fn hover_explains(
    visual: &mut VisualTestContext,
    control: &'static str,
    reason: &'static str,
) {
    let rect = bounds(visual, control);
    for position in [point(px(1.), px(1.)), rect.center()] {
        visual.simulate_mouse_move(position, None, Modifiers::none());
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
    }
    assert!(shown(visual, reason), "{control} did not show {reason}");
}

#[test]
fn recording_and_dictation_controls_say_why_they_are_disabled() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    super::verified_model_fixture(root);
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
    let idle = |cx: &TestAppContext| {
        until(cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                !view.busy() && view.devices["devices"].is_array()
            })
        })
    };
    let change = |cx: &TestAppContext, edit: &dyn Fn(&mut Workbench)| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                edit(view);
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    let go = |cx: &TestAppContext, area| {
        cx.update(|cx| view.update(cx, |view, cx| view.navigate(area, cx)));
        cx.run_until_parked();
    };

    // Meeting: the header button, the status menu state and the tooltip agree.
    go(&cx, Area::Capture);
    idle(&cx);
    assert_eq!(read(&cx).start_meeting, None);
    assert!(!shown(&mut visual, "blocked:start-recording"));
    let button = bounds(&mut visual, "start-recording");

    change(&cx, &|view| {
        view.devices = serde_json::json!({"devices": []});
    });
    assert_eq!(read(&cx).start_meeting, Some(Blocker::NoMicrophoneFound));
    assert_eq!(bounds(&mut visual, "start-recording"), button);
    hover_explains(&mut visual, "start-recording", "reason:NoMicrophoneFound");
    click(&mut visual, "start-recording");
    cx.run_until_parked();
    assert_eq!(read(&cx).meeting, MeetingStatus::Idle);
    assert!(!root.join("meetings").exists());

    change(&cx, &|view| {
        view.devices = serde_json::json!({"devices":[{"uid":"other-mic","name":"Other"}]});
    });
    assert_eq!(
        read(&cx).start_meeting,
        Some(Blocker::ChosenMicrophoneUnavailable)
    );
    change(&cx, &|view| view.capture_setup.refreshing_inputs = true);
    assert_eq!(read(&cx).start_meeting, Some(Blocker::CheckingMicrophones));
    hover_explains(&mut visual, "start-recording", "reason:CheckingMicrophones");

    change(&cx, &|view| {
        view.capture_setup.refreshing_inputs = false;
        view.devices =
            serde_json::json!({"devices":[{"uid":"fixture-mic","name":"Fixture microphone"}]});
    });
    assert_eq!(read(&cx).start_meeting, None);
    assert!(!shown(&mut visual, "reason:CheckingMicrophones"));
    click(&mut visual, "start-recording");
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    assert_eq!(read(&cx).stop_meeting, None);
    assert!(!shown(&mut visual, "blocked:stop-recording"));

    // Recording settings are fixed while the meeting runs.
    go(&cx, Area::Settings(SettingsTab::Recording));
    hover_explains(
        &mut visual,
        "recording-source-gate-0",
        "reason:RecordingMeeting",
    );
    hover_explains(&mut visual, "microphone-picker", "reason:RecordingMeeting");
    hover_explains(
        &mut visual,
        "refresh-audio-devices",
        "reason:RecordingMeeting",
    );

    go(&cx, Area::Capture);
    click(&mut visual, "stop-recording");
    assert_eq!(read(&cx).stop_meeting, Some(Blocker::SavingMeeting));
    hover_explains(&mut visual, "stop-recording", "reason:SavingMeeting");
    until(&cx, |state| state.meeting == MeetingStatus::Idle);
    idle(&cx);

    // Dictation: each real cause has its own words, updated in place.
    go(&cx, Area::Dictation);
    assert_eq!(read(&cx).enable_dictation, None);
    let button = bounds(&mut visual, "start-listening");
    let saved = cx.update(|cx| view.read(cx).shortcuts.clone());
    change(&cx, &|view| view.shortcuts.clear());
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::NoShortcut));
    assert_eq!(bounds(&mut visual, "start-listening"), button);
    hover_explains(&mut visual, "start-listening", "reason:NoShortcut");
    click(&mut visual, "start-listening");
    cx.run_until_parked();
    assert!(!read(&cx).has_listener);
    assert!(!root.join("listeners").exists());

    let mut off = saved.clone();
    off[0].enabled = false;
    change(&cx, &|view| view.shortcuts = off.clone());
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::ShortcutsOff));
    assert!(!shown(&mut visual, "reason:NoShortcut"));
    hover_explains(&mut visual, "start-listening", "reason:ShortcutsOff");

    change(&cx, &|view| {
        view.shortcuts = saved.clone();
        view.recording_shortcut = Some(Instant::now());
    });
    assert_eq!(read(&cx).enable_dictation, Some(Blocker::RecordingShortcut));
    hover_explains(&mut visual, "start-listening", "reason:RecordingShortcut");
    change(&cx, &|view| view.recording_shortcut = None);
    assert_eq!(read(&cx).enable_dictation, None);
    assert!(!shown(&mut visual, "blocked:start-listening"));

    // Shortcut editing waits for other work and says so.
    go(&cx, Area::Settings(SettingsTab::Dictation));
    change(&cx, &|view| view.pending += 1);
    hover_explains(&mut visual, "toggle-binding-0", "reason:WorkInProgress");
    change(&cx, &|view| view.pending -= 1);
    assert!(!shown(&mut visual, "blocked:toggle-binding-0"));

    // Shutdown states reach the status menu even though the window is replaced.
    change(&cx, &|view| view.update_installing = true);
    let activity = read(&cx);
    assert_eq!(activity.start_meeting, Some(Blocker::InstallingUpdate));
    assert_eq!(activity.enable_dictation, Some(Blocker::InstallingUpdate));
    assert_eq!(activity.quit, Some(Blocker::InstallingUpdate));
    change(&cx, &|view| view.update_installing = false);
}

#[test]
fn library_speaker_and_processing_controls_say_why_they_are_disabled() {
    use crate::{
        AudioTrack, ImportBundle, Recording, SpeakerMode, TrackKind, TranscriptSegment,
        library::RecordingTab,
    };
    use jesinia_application::{LibraryWrites, cluster_edits::ClusterReview};

    const ID: &str = "blocked-fixture";
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    let track = |id: &str, kind, available| AudioTrack {
        id: id.into(),
        recording_id: ID.into(),
        kind,
        path: root.join(format!("{id}.wav")).display().to_string(),
        start_offset_ms: Some(0),
        sample_rate: Some(16000),
        duration_ms: Some(3000),
        available,
        size_bytes: None,
        modified_unix_ms: None,
        provenance: serde_json::json!({}),
    };
    let segment = |id: &str, ordinal, start_ms: Option<i64>| TranscriptSegment {
        id: id.into(),
        recording_id: ID.into(),
        run_id: format!("import:{ID}"),
        track_id: Some("present".into()),
        ordinal,
        start_ms,
        end_ms: start_ms.map(|start| start + 500),
        text: format!("Synthetic line {id}"),
        speaker_claim: None,
        evidence: serde_json::json!({}),
    };
    runtime.block_on(async {
        SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap())
            .import(&ImportBundle {
                recording: Recording {
                    id: ID.into(),
                    source_key: "fixture:blocked".into(),
                    source_kind: "meeting".into(),
                    source_title: "Synthetic".into(),
                    title_override: None,
                    generated_title: None,
                    created_at: "2026-01-01".into(),
                    duration_ms: Some(3000),
                    metadata: serde_json::json!({}),
                },
                tracks: vec![
                    track("present", TrackKind::System, true),
                    track("gone", TrackKind::Microphone, false),
                ],
                segments: vec![segment("timed", 0, Some(0)), segment("untimed", 1, None)],
                original: serde_json::json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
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
    let change = |cx: &TestAppContext, edit: &dyn Fn(&mut Workbench, &mut Context<Workbench>)| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                edit(view, cx);
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    let settled = |cx: &TestAppContext| {
        until(cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.detail.is_some() && !view.busy()
            })
        })
    };
    change(&cx, &|view, cx| view.open_recording(ID.into(), cx));
    settled(&cx);

    // Play, stop and replay one segment through real clicks. The helper is
    // simulated: it records what it was asked to play and waits while held.
    std::fs::copy(root.join("fixture.wav"), root.join("present.wav")).unwrap();
    change(&cx, &|view, _| {
        view.editing_segment = Some("timed".into());
        view.reset_reader_rows(false);
    });
    let plays = || std::fs::read_to_string(root.join("interval-plays")).unwrap_or_default();
    let expected = format!("{} 0 500\n", root.join("present.wav").display());
    let label = |cx: &TestAppContext| {
        cx.update(|cx| {
            let view = view.read(cx);
            let detail = view.detail.as_ref().unwrap();
            view.segment_playback_label(&detail.recording.id, "timed")
        })
    };
    std::fs::write(root.join("hold-playback"), "").unwrap();
    assert_eq!(label(&cx), "Play");
    click(&mut visual, "play-segment-timed");
    until(&cx, |_| plays() == expected);
    assert_eq!(label(&cx), "Stop");
    click(&mut visual, "play-segment-timed");
    cx.run_until_parked();
    assert_eq!(label(&cx), "Play");
    assert!(cx.update(|cx| view.read(cx).playback_abort.is_none()));
    std::fs::remove_file(root.join("hold-playback")).unwrap();
    click(&mut visual, "play-segment-timed");
    until(&cx, |_| label(&cx) == "Replay");
    settled(&cx);
    assert_eq!(plays(), expected.repeat(2));
    click(&mut visual, "play-segment-timed");
    until(&cx, |_| {
        plays() == expected.repeat(3) && label(&cx) == "Replay"
    });
    settled(&cx);
    change(&cx, &|view, _| {
        view.editing_segment = None;
        view.reset_reader_rows(false);
    });
    std::fs::remove_file(root.join("present.wav")).unwrap();

    // A line's time button separates missing timing from missing audio.
    assert!(!shown(&mut visual, "blocked:play-speech-timed"));
    let time = bounds(&mut visual, "play-speech-untimed");
    hover_explains(&mut visual, "play-speech-untimed", "reason:NoSpeechTiming");
    visual.simulate_click(time.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).playback_abort.is_none()));
    let original = cx.update(|cx| (**view.read(cx).detail.as_ref().unwrap()).clone());
    let show = |cx: &TestAppContext, edit: &dyn Fn(&mut crate::RecordingDetail)| {
        let mut detail = original.clone();
        edit(&mut detail);
        change(cx, &|view, _| {
            view.detail = Some(crate::reader::Document::new(detail.clone()));
            view.refresh_reader_matches();
        });
    };
    let timed = bounds(&mut visual, "play-speech-timed");
    show(&cx, &|detail| {
        detail.tracks.iter_mut().for_each(|t| t.available = false)
    });
    // Missing audio adds a notice above the reader; the control keeps its size.
    assert_eq!(bounds(&mut visual, "play-speech-timed").size, timed.size);
    hover_explains(&mut visual, "play-speech-timed", "reason:AudioMissing");
    show(&cx, &|detail| {
        for track in &mut detail.tracks {
            track.available = false;
            track.path.clear();
            track.provenance = serde_json::json!({"intentional_removal_plan_id":"fixture"});
        }
    });
    hover_explains(&mut visual, "play-speech-timed", "reason:AudioRemoved");
    show(&cx, &|detail| {
        detail
            .tracks
            .iter_mut()
            .for_each(|t| t.start_offset_ms = None)
    });
    hover_explains(&mut visual, "play-speech-timed", "reason:AudioNotAligned");
    show(&cx, &|_| {});
    assert!(!shown(&mut visual, "blocked:play-speech-timed"));

    // Correction: nothing to undo, then other work, then a real save and undo.
    let edit_line = |cx: &TestAppContext| {
        change(cx, &|view, _| {
            view.editing_segment = Some("timed".into());
            view.reset_reader_rows(false);
        })
    };
    edit_line(&cx);
    // Inline segment playback uses the segment's own original source and exact
    // source-local timing, and explains the same audio and timing blockers.
    assert!(!shown(&mut visual, "blocked:play-segment-timed"));
    bounds(&mut visual, "play-segment-timed");
    show(&cx, &|detail| {
        detail
            .tracks
            .iter_mut()
            .for_each(|track| track.available = false)
    });
    hover_explains(&mut visual, "play-segment-timed", "reason:AudioMissing");
    show(&cx, &|detail| {
        for track in &mut detail.tracks {
            track.available = false;
            track.path.clear();
            track.provenance = serde_json::json!({"intentional_removal_plan_id":"fixture"});
        }
    });
    hover_explains(&mut visual, "play-segment-timed", "reason:AudioRemoved");
    show(&cx, &|detail| {
        detail
            .tracks
            .iter_mut()
            .for_each(|track| track.start_offset_ms = None)
    });
    hover_explains(&mut visual, "play-segment-timed", "reason:AudioNotAligned");
    show(&cx, &|detail| {
        for segment in &mut detail.segments {
            segment.start_ms = None;
            segment.end_ms = None;
            segment.evidence = serde_json::json!({});
        }
    });
    hover_explains(&mut visual, "play-segment-timed", "reason:NoSpeechTiming");
    show(&cx, &|detail| {
        detail
            .tracks
            .iter_mut()
            .for_each(|track| track.start_offset_ms = None);
        for segment in &mut detail.segments {
            segment.start_ms = None;
            segment.end_ms = None;
            segment.evidence = serde_json::json!({
                "timing_space": "track_local_only",
                "local_start_ms": 0,
                "local_end_ms": 500
            });
        }
    });
    assert!(!shown(&mut visual, "blocked:play-segment-timed"));
    show(&cx, &|_| {});
    hover_explains(&mut visual, "undo-timed", "reason:NothingToUndo");
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.edit_text.update(cx, |input, cx| {
                input.set_value("Corrected line", window, cx)
            })
        })
    });
    change(&cx, &|view, _| view.pending += 1);
    hover_explains(&mut visual, "save-text-timed", "reason:WorkInProgress");
    click(&mut visual, "save-text-timed");
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| view.read(cx).pending), 1, "nothing started");
    change(&cx, &|view, _| view.pending -= 1);
    click(&mut visual, "save-text-timed");
    settled(&cx);
    let text = |cx: &TestAppContext| {
        cx.update(|cx| view.read(cx).detail.as_ref().unwrap().text(0).to_owned())
    };
    assert_eq!(text(&cx), "Corrected line");
    edit_line(&cx);
    assert!(!shown(&mut visual, "blocked:undo-timed"));
    click(&mut visual, "undo-timed");
    settled(&cx);
    assert_eq!(text(&cx), "Synthetic line timed");

    // Source processing names the missing file, and analysis waits for work.
    change(&cx, &|view, _| {
        view.editing_segment = None;
        view.recording_tab = RecordingTab::Audio;
        view.selected_track = Some("gone".into());
    });
    hover_explains(&mut visual, "diarize-source", "reason:AudioMissing");
    click(&mut visual, "diarize-source");
    assert!(cx.update(|cx| view.read(cx).window_processing.is_empty()));
    change(&cx, &|view, _| view.selected_track = Some("present".into()));
    assert!(!shown(&mut visual, "blocked:diarize-source"));

    change(&cx, &|view, _| {
        view.recording_tab = RecordingTab::Processing;
        view.pending_jobs = vec![crate::ProcessingRun {
            id: "cancelling".into(),
            recording_id: ID.into(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "fixture".into(),
            status: "running".into(),
            started_at: "2026-01-01".into(),
            completed_at: None,
            configuration: serde_json::json!({"cancellation_requested_at":"2026-01-01"}),
            result: serde_json::json!({}),
            error: None,
        }];
    });
    hover_explains(
        &mut visual,
        "cancel-job-cancelling",
        "reason:CancellationPending",
    );
    change(&cx, &|view, _| view.pending += 1);
    hover_explains(&mut visual, "analyze-meeting", "reason:WorkInProgress");
    change(&cx, &|view, _| {
        view.pending -= 1;
        view.pending_jobs.clear();
    });
    assert!(!shown(&mut visual, "blocked:analyze-meeting"));

    // Cluster actions that used to refuse after a click.
    change(&cx, &|view, cx| {
        view.navigate(Area::Speakers, cx);
        view.speaker_mode = SpeakerMode::Clusters;
        view.selected_track = None;
    });
    hover_explains(&mut visual, "inspect-clusters", "reason:NoSourceSelected");
    change(&cx, &|view, _| {
        view.selected_track = Some("present".into());
        view.cluster_review = Some(ClusterReview {
            recording_id: ID.into(),
            track_id: "present".into(),
            run_id: "fixture-run".into(),
            model: "fixture".into(),
            can_undo: true,
            clusters: vec![],
        });
    });
    assert!(!shown(&mut visual, "blocked:inspect-clusters"));
    hover_explains(&mut visual, "split-cluster", "reason:SelectOneCluster");
    hover_explains(&mut visual, "merge-clusters", "reason:SelectTwoClusters");
    change(&cx, &|view, _| {
        view.selected_clusters = vec!["a".into(), "b".into()]
    });
    assert!(!shown(&mut visual, "blocked:merge-clusters"));
    change(&cx, &|view, _| view.pending += 1);
    hover_explains(&mut visual, "merge-clusters", "reason:WorkInProgress");
    hover_explains(&mut visual, "undo-cluster-edit", "reason:WorkInProgress");
    let status = cx.update(|cx| view.read(cx).status.clone());
    click(&mut visual, "undo-cluster-edit");
    assert_eq!(cx.update(|cx| view.read(cx).status.clone()), status);
    change(&cx, &|view, _| view.pending -= 1);
}

#[test]
fn processing_scratch_controls_say_why_they_are_disabled() {
    use jesinia_application::cleanup::{CleanupReview, CleanupScope, CleanupState};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
            .unwrap();
    let (_events, launch) = prepare_desktop(
        root.clone(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        bridge.into(),
        None,
        true,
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
    // Tall enough that no scratch control needs scrolling into view.
    visual.simulate_resize(gpui::size(px(1100.), px(2400.)));
    let change = |cx: &TestAppContext, edit: &dyn Fn(&mut Workbench)| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                edit(view);
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    let measured = |cx: &TestAppContext| {
        until(cx, |_| {
            cx.update(|cx| {
                let view = view.read(cx);
                view.storage_preview.is_some() && !view.storage_busy && !view.busy()
            })
        })
    };
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(Area::Settings(SettingsTab::Storage), cx)
        })
    });
    cx.run_until_parked();
    click(&mut visual, "storage-scratch");
    measured(&cx);
    // A hypothetical preview offers to save its policy.
    click(&mut visual, "preview-storage-age");
    until(&cx, |_| {
        cx.update(|cx| {
            let view = view.read(cx);
            view.storage_preview
                .as_ref()
                .is_some_and(|preview| preview.hypothetical)
                && !view.storage_busy
        })
    });

    // Without a measurement there is nothing to review.
    let preview = cx.update(|cx| view.read(cx).storage_preview.clone().unwrap());
    let review = bounds(&mut visual, "review-cleanup");
    change(&cx, &|view| view.storage_preview = None);
    hover_explains(&mut visual, "review-cleanup", "reason:StorageNotMeasured");
    click(&mut visual, "review-cleanup");
    cx.run_until_parked();
    assert!(!cx.update(|cx| view.read(cx).storage_busy));
    let restored = preview.clone();
    change(&cx, &move |view| {
        view.storage_preview = Some(restored.clone());
    });
    assert!(!shown(&mut visual, "blocked:review-cleanup"));
    assert_eq!(bounds(&mut visual, "review-cleanup").size, review.size);

    // Synthetic saved reviews, so their controls exist without moving files.
    let synthetic = |state| CleanupReview {
        id: "synthetic".into(),
        scope: CleanupScope {
            root: root.display().to_string(),
            database: root.join("jesinia.db").display().to_string(),
            device: 0,
            inode: 0,
        },
        saved_policy: preview.saved_policy.clone(),
        effective_policy: preview.effective_policy.clone(),
        files: vec![],
        reviewed_at: "2026-01-01T00:00:00Z".into(),
        digest: "synthetic".into(),
        state,
        updated_at: "2026-01-01T00:00:00Z".into(),
        errors: vec![],
        reclaimed_bytes: 0,
    };
    let ready = synthetic(CleanupState::Reviewed);
    change(&cx, &move |view| {
        view.cleanup_reviews = vec![ready.clone()];
        view.cleanup_selected = Some(ready.clone());
    });
    let controls = [
        ("refresh-storage", "blocked:refresh-storage"),
        ("preview-keep-all", "blocked:preview-keep-all"),
        ("preview-storage-age", "blocked:preview-storage-age"),
        ("save-retention-policy", "blocked:save-retention-policy"),
        ("review-cleanup", "blocked:review-cleanup"),
        ("cleanup-synthetic", "blocked:cleanup-synthetic"),
        ("stage-cleanup", "blocked:stage-cleanup"),
    ];
    let revision = preview.saved_policy.revision;
    let check = |visual: &mut VisualTestContext, controls: &[(&'static str, &'static str)]| {
        let idle: Vec<_> = controls
            .iter()
            .map(|(control, _)| bounds(visual, control))
            .collect();
        change(&cx, &|view| view.storage_busy = true);
        for ((control, blocked), idle) in controls.iter().zip(&idle) {
            // Only the Usage help text may change, never a control's size.
            assert_eq!(bounds(visual, control).size, idle.size, "{control}");
            assert!(shown(visual, blocked), "{control}");
            hover_explains(visual, control, "reason:StorageBusy");
            click(visual, control);
        }
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.confirm_action.is_none());
            assert_eq!(view.storage_policy.as_ref().unwrap().revision, revision);
            assert!(view.storage_preview.as_ref().unwrap().hypothetical);
        });
        change(&cx, &|view| view.storage_busy = false);
        for (control, blocked) in controls {
            assert!(!shown(visual, blocked), "{control}");
        }
    };
    check(&mut visual, &controls);

    // Enabled, moving files still only asks for confirmation.
    click(&mut visual, "stage-cleanup");
    cx.run_until_parked();
    assert!(cx.update(|cx| matches!(
        view.read(cx).confirm_action,
        Some(crate::shell::ConfirmAction::StageCleanup { .. })
    )));
    change(&cx, &|view| view.confirm_action = None);

    let retained = synthetic(CleanupState::NeedsAttention);
    change(&cx, &move |view| {
        view.cleanup_selected = Some(retained.clone());
    });
    check(
        &mut visual,
        &[("restore-cleanup", "blocked:restore-cleanup")],
    );
}

struct EdgeReasonView {
    start: gpui::FocusHandle,
    blocked: gpui::FocusHandle,
    bounds: std::rc::Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>,
    place_bottom: bool,
}

impl gpui::Render for EdgeReasonView {
    fn render(
        &mut self,
        window: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl IntoElement {
        use crate::availability::{KeyboardReason, gated_with_focus};
        use gpui_base::Button;
        let placement = div()
            .absolute()
            .right(px(8.))
            .w(px(120.))
            .flex()
            .justify_end();
        let placement = if self.place_bottom {
            placement.bottom(px(8.))
        } else {
            placement.top(px(8.))
        };
        div()
            .size_full()
            .child(
                div().absolute().top(px(8.)).left(px(8.)).child(
                    Button::new("edge-start")
                        .debug_selector(|| "edge-start".into())
                        .track_focus(&self.start)
                        .tab_index(0)
                        .child("Start"),
                ),
            )
            .child(placement.child(gated_with_focus(
                "edge-blocked",
                Button::new("edge-blocked-choice").child("Blocked choice"),
                Some(Blocker::SpeakerEligibility(
                    jesinia_application::speakers::EligibilityReason::TooShort,
                )),
                Some(KeyboardReason {
                    handle: self.blocked.clone(),
                    bounds: self.bounds.clone(),
                    focused: self.blocked.is_focused(window),
                    viewport: window.viewport_size(),
                }),
            )))
    }
}

#[test]
fn keyboard_reason_is_clamped_inside_window_beside_edges() {
    for width in [560., 1100.] {
        for place_bottom in [true, false] {
            let mut cx = context();
            cx.update(|cx| {
                gpui_base::init(cx);
                let theme = gpui_base::Theme::global_mut(cx);
                theme.appearance = gpui_base::ThemeAppearance::Dark;
                theme.tokens.colors = gpui_base::ColorTokens::dark();
            });
            let start = cx.update(|cx| cx.focus_handle().tab_stop(true).tab_index(0));
            let blocked = cx.update(|cx| cx.focus_handle().tab_stop(true).tab_index(0));
            let view_start = start.clone();
            let view_blocked = blocked.clone();
            let window = cx.open_window(size(px(width), px(420.)), move |_, _| EdgeReasonView {
                start: view_start,
                blocked: view_blocked,
                bounds: std::rc::Rc::new(std::cell::Cell::new(gpui::Bounds::default())),
                place_bottom,
            });
            let mut visual = VisualTestContext::from_window(window.into(), &cx);
            visual.simulate_resize(size(px(width), px(420.)));
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.update(|window, cx| start.focus(window, cx));
            visual.update(|window, cx| window.draw(cx).clear(cx));
            assert!(visual.update(|window, _| start.is_focused(window)));
            assert!(
                visual
                    .debug_bounds("keyboard-reason:edge-blocked")
                    .is_none()
            );
            visual.update(|window, cx| window.focus_next(cx));
            visual.update(|window, cx| window.draw(cx).clear(cx));
            assert!(
                visual.update(|window, _| blocked.is_focused(window)),
                "{width}x420 bottom={place_bottom}: Tab did not focus blocked choice"
            );
            let reason = visual
                .debug_bounds("keyboard-reason:edge-blocked")
                .unwrap_or_else(|| {
                    panic!("{width}x420 bottom={place_bottom}: missing keyboard reason")
                });
            let blocked_rect = visual
                .debug_bounds("blocked:edge-blocked")
                .unwrap_or_else(|| panic!("{width}x420: missing blocked cover"));
            let viewport = visual.update(|window, _| window.viewport_size());
            let margin = px(8.);
            assert!(
                blocked_rect.right() >= viewport.width - margin - px(1.),
                "{width}x420 bottom={place_bottom}: choice {blocked_rect:?} is not near the right edge of {viewport:?}"
            );
            if place_bottom {
                assert!(
                    blocked_rect.bottom() >= viewport.height - margin - px(1.),
                    "{width}x420: choice {blocked_rect:?} is not near the bottom edge of {viewport:?}"
                );
            } else {
                assert!(
                    blocked_rect.top() <= margin + px(1.),
                    "{width}x420: choice {blocked_rect:?} is not near the top edge of {viewport:?}"
                );
            }
            assert!(
                reason.left() >= margin - px(1.)
                    && reason.right() <= viewport.width - margin + px(1.)
                    && reason.top() >= margin - px(1.)
                    && reason.bottom() <= viewport.height - margin + px(1.),
                "{width}x420 bottom={place_bottom}: reason {reason:?} leaves {viewport:?}"
            );
            let overlaps = reason.left() < blocked_rect.right()
                && reason.right() > blocked_rect.left()
                && reason.top() < blocked_rect.bottom()
                && reason.bottom() > blocked_rect.top();
            assert!(
                !overlaps,
                "{width}x420 bottom={place_bottom}: reason {reason:?} covers focused choice {blocked_rect:?}"
            );
            if place_bottom {
                assert!(reason.bottom() <= blocked_rect.top() + px(0.5));
            } else {
                assert!(reason.top() >= blocked_rect.bottom() - px(0.5));
            }
        }
    }
}
