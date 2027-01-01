//! Delete recording… from the recording actions menu and the Library row menu, on
//! synthetic recordings.
use super::availability_checks::shown;
use super::transcript_review_checks::{bounds, click, context, open_actions, press};
use super::*;
use gpui::{Modifiers, MouseButton};
use jesinia_application::{
    LibraryQueries,
    storage::content::{ContentRetentionWrites, SetContentProtectionInput},
};

fn right_click(visual: &mut VisualTestContext, row: &'static str) {
    let at = bounds(visual, row).center();
    visual.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
}

#[test]
fn direct_deletion_entries_bind_their_recording_and_keep_the_review() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, open, other) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let open = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let other = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        (store, open, other)
    });
    let row = |id: &str| -> &'static str { format!("recording-row:{id}").leak() };
    let other_row = row(&other.recording);
    let exists = |id: &str| runtime.block_on(store.detail(id)).unwrap().is_some();
    let protect = |keep, expected_revision| {
        runtime
            .block_on(store.set_content_protection(&SetContentProtectionInput {
                recording_id: other.recording.clone(),
                keep_indefinitely: keep,
                expected_revision,
            }))
            .unwrap();
    };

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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let open_first = || {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.open_recording(open.recording.clone(), cx)
            })
        });
        until(&cx, |_| {
            cx.update(|cx| view.read(cx).detail.is_some() && !view.read(cx).busy())
        });
    };
    let selected = || {
        cx.update(|cx| {
            view.read(cx)
                .detail
                .as_ref()
                .map(|detail| detail.recording.id.clone())
        })
    };
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    open_first();

    // The menu neither selects its row nor deletes, and can be dismissed.
    right_click(&mut visual, other_row);
    assert!(shown(&mut visual, "recording-menu"));
    press(&mut visual, "escape");
    assert!(!shown(&mut visual, "recording-menu"));
    right_click(&mut visual, other_row);
    click(&mut visual, "desktop-navigation");
    assert!(!shown(&mut visual, "recording-menu"));
    assert_eq!(selected(), Some(open.recording.clone()));
    assert_eq!(target(), None);
    open_first();

    // The row's recording, not the open one, goes straight to its review.
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert_eq!(target(), Some(other.recording.clone()));
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    assert!(!shown(&mut visual, "review-transcript-deletion"));
    assert!(exists(&other.recording) && other.files[0].is_file());
    click(&mut visual, "cancel-transcript-deletion");
    wait();
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(exists(&other.recording) && other.files[0].is_file());
    assert_eq!(target(), None);
    assert_eq!(selected(), Some(open.recording.clone()));

    // Protection blocks the direct entry in place, without navigating elsewhere.
    protect(true, 0);
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "review-transcript-deletion"));
    assert!(!shown(&mut visual, "manage-deletion-audio"));
    assert!(exists(&other.recording) && other.files[0].is_file());
    click(&mut visual, "close-transcript-deletion");
    protect(false, 1);

    // A change after the review stops its confirmation and stays in place.
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    wait();
    protect(true, 2);
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(exists(&other.recording) && other.files[0].is_file());
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "review-transcript-deletion"));
    assert!(cx.update(|cx| {
        view.read(cx)
            .recording_audio
            .message()
            .is_some_and(|message| message.contains("changed after review"))
    }));
    click(&mut visual, "close-transcript-deletion");
    protect(false, 3);

    // Leaving before the check returns drops it without starting a review.
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    open_first();
    wait();
    assert_eq!(target(), None);
    assert_eq!(selected(), Some(open.recording.clone()));

    // Deleting another row keeps the open recording selected.
    right_click(&mut visual, other_row);
    click(&mut visual, "context-delete-recording");
    wait();
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(!exists(&other.recording) && !other.files[0].exists());
    assert_eq!(selected(), Some(open.recording.clone()));
    assert!(exists(&open.recording) && open.files[0].is_file());
    assert!(!shown(&mut visual, other_row));

    // Actions deletes the open recording through the same single confirmation.
    open_actions(&mut visual, "delete-recording");
    click(&mut visual, "delete-recording");
    wait();
    assert_eq!(target(), Some(open.recording.clone()));
    assert!(exists(&open.recording));
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(!exists(&open.recording) && !open.files[0].exists());
    assert_eq!(selected(), None);
    assert!(!shown(&mut visual, row(&open.recording)));
}

#[test]
fn direct_deletion_stops_active_work_and_discards_pending_preview_automatically() {
    use jesinia_application::{
        jobs::{OWNERSHIP_PROTOCOL, ProcessingOwnership, ProcessingQueries},
        processing::{RunProcessingInput, RunWrites},
        processing_control::CONTROL_PROTOCOL,
        transcripts::{
            CreateTranscriptCandidate, TranscriptCandidateQueries, TranscriptCandidateWrites,
            TranscriptSelectionQueries,
        },
    };
    use jesinia_domain::ProcessingRun;
    use serde_json::json;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded, run_id) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let track_id = detail.tracks[0].id.clone();
        let request = RunProcessingInput {
            recording_id: seeded.recording.clone(),
            track_id: track_id.clone(),
            model: "fixture".into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps: false,
        };
        let run_id = uuid::Uuid::new_v4().to_string();
        let run = ProcessingRun {
            id: run_id.clone(),
            recording_id: seeded.recording.clone(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "1".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            completed_at: None,
            status: "running".into(),
            result: json!({}),
            error: None,
            configuration: json!({
                "request": request,
                "track": {"id": track_id},
                "ownership_protocol": OWNERSHIP_PROTOCOL,
                "control_protocol": CONTROL_PROTOCOL,
            }),
        };
        store.start(&run).await.unwrap();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![track_id],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        (store, seeded, run_id)
    });
    let ownership =
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(&database).unwrap();
    let held = runtime
        .block_on(ownership.try_acquire(&run_id))
        .unwrap()
        .unwrap();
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();

    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "deletion-stops-work"));
    assert!(shown(&mut visual, "deletion-discards-preview"));
    assert!(exists() && seeded.files[0].is_file() && has_preview());

    // The held owner makes the first confirmation wait. Nothing is discarded
    // yet, and the UI shows no duplicate prompt or Check again action.
    click(&mut visual, "confirm-transcript-deletion");
    let cancellation_requested = || {
        runtime.block_on(async {
            store
                .run(&run_id)
                .await
                .unwrap()
                .is_some_and(|run| run.configuration["cancellation_requested_at"].is_string())
        })
    };
    until(&cx, |_| cancellation_requested());
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    assert!(shown(&mut visual, "deletion-busy-status"));
    assert!(shown(&mut visual, "cancel-transcript-deletion"));
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(!shown(&mut visual, "review-transcript-deletion"));

    // Slow but responsive work keeps waiting under one approval past six seconds.
    let wait_started = std::time::Instant::now();
    while wait_started.elapsed() < std::time::Duration::from_millis(6200) {
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).busy()));
    assert!(shown(&mut visual, "deletion-busy-status"));
    assert!(shown(&mut visual, "cancel-transcript-deletion"));
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(!shown(&mut visual, "review-transcript-deletion"));

    // Releasing the owner lets the same reviewed token finish automatically.
    drop(held);
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy() && view.read(cx).recording_audio.open_for().is_none())
    });
    assert!(!exists() && !seeded.files[0].exists() && !has_preview());
    assert_eq!(target(), None);
}

#[test]
fn direct_deletion_waits_for_shared_recording_work_with_preview_intact() {
    use jesinia_application::{
        recording_work::{RecordingWorkAccess, RecordingWorkOwnership},
        transcripts::{
            CreateTranscriptCandidate, TranscriptCandidateQueries, TranscriptCandidateWrites,
            TranscriptSelectionQueries,
        },
    };

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![detail.tracks[0].id.clone()],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        (store, seeded)
    });
    let work = jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&database);
    let held = runtime
        .block_on(work.try_acquire(&seeded.recording, RecordingWorkAccess::Shared))
        .unwrap()
        .unwrap();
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "deletion-discards-preview"));

    click(&mut visual, "confirm-transcript-deletion");
    until(&cx, |_| cx.update(|cx| view.read(cx).busy()));
    std::thread::sleep(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    assert!(shown(&mut visual, "deletion-busy-status"));
    assert!(shown(&mut visual, "cancel-transcript-deletion"));
    assert!(shown(&mut visual, "close-transcript-deletion"));
    assert!(!shown(&mut visual, "deletion-committing-status"));
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));

    drop(held);
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy() && view.read(cx).recording_audio.open_for().is_none())
    });
    assert!(!exists() && !seeded.files[0].exists() && !has_preview());
    assert_eq!(target(), None);
}

#[test]
fn direct_deletion_resume_is_noncancellable_and_blocks_dismissal() {
    use jesinia_application::{
        recording_work::{RecordingWorkAccess, RecordingWorkOwnership},
        storage::content::{
            inventory::ContentInventoryScope,
            removal::OwnedAudioScopeInspection,
            removal_review::{
                ConfirmContentRemovalInput, ConfirmContentRemovalOutcome,
                ContentRemovalIntentSelection, ContentRemovalReviewPlanner,
                ContentRemovalReviewService, ReviewMarkerProvision, SaveContentRemovalReviewInput,
                SaveContentRemovalReviewOutcome, content_deletion_selection,
            },
        },
    };
    use jesinia_infrastructure::storage::{LocalExactOwnedFileInspection, LocalStorageInspection};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let library = LocalStorageInspection {
            root: root.clone(),
            database: database.clone(),
        }
        .owned_audio_scope()
        .await
        .unwrap();
        let inspection = Arc::new(LocalExactOwnedFileInspection {
            root: root.clone(),
            database: database.clone(),
        });
        let planner = ContentRemovalReviewPlanner::new(store.clone(), inspection.clone());
        let service = ContentRemovalReviewService::new(store.clone(), planner, inspection);
        let now = chrono::Utc::now().timestamp_millis();
        let selection = content_deletion_selection(
            seeded.recording.clone(),
            library,
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            0,
            ContentInventoryScope::WholeRecording,
        );
        let SaveContentRemovalReviewOutcome::Saved(receipt) = service
            .save(SaveContentRemovalReviewInput {
                selection: selection.review.clone(),
                markers: ReviewMarkerProvision::ProvisionStorageMarker,
                at_ms: now,
            })
            .await
            .unwrap()
        else {
            panic!("resume fixture review was blocked");
        };
        let confirmation = ContentRemovalIntentSelection {
            operation_id: selection.operation_id,
            review: selection.review.clone(),
            expected_revision: receipt.revision,
        };
        let ConfirmContentRemovalOutcome::Authorized(_) = service
            .confirm(ConfirmContentRemovalInput {
                selection: confirmation,
                at_ms: now + 1,
            })
            .await
            .unwrap()
        else {
            panic!("resume fixture intent was blocked");
        };
        (store, seeded)
    });
    let work = jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&database);
    let held = runtime
        .block_on(work.try_acquire(&seeded.recording, RecordingWorkAccess::Shared))
        .unwrap()
        .unwrap();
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));

    click(&mut visual, "confirm-transcript-deletion");
    until(&cx, |_| cx.update(|cx| view.read(cx).busy()));
    std::thread::sleep(std::time::Duration::from_millis(250));
    cx.run_until_parked();
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(exists() && seeded.files[0].is_file());
    assert!(shown(&mut visual, "deletion-committing-status"));
    assert!(!shown(&mut visual, "cancel-transcript-deletion"));
    assert!(!shown(&mut visual, "close-transcript-deletion"));

    press(&mut visual, "escape");
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(cx.update(|cx| view.read(cx).busy()));
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(crate::Area::Capture, cx)));
    std::thread::sleep(std::time::Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(cx.update(|cx| view.read(cx).busy()));
    assert!(exists() && seeded.files[0].is_file());

    drop(held);
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy() && view.read(cx).recording_audio.open_for().is_none())
    });
    assert!(!exists() && !seeded.files[0].exists());
    assert_eq!(target(), None);
}

#[test]
fn direct_deletion_commit_transition_repaints_without_input_while_held() {
    use jesinia_application::transcripts::{
        CreateTranscriptCandidate, TranscriptCandidateQueries, TranscriptCandidateWrites,
        TranscriptSelectionQueries,
    };

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![detail.tracks[0].id.clone()],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        (store, seeded)
    });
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.recording_audio.set_deletion_commit_gate(gate.clone());
            cx.notify();
        })
    });
    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    click(&mut visual, "confirm-transcript-deletion");

    // The phase-change watcher repaints without any user input while the
    // committed execution is deliberately held.
    until(&cx, |_| {
        cx.update(|cx| view.read(cx).recording_audio.deletion_repaint_signals() > 0)
    });
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    assert!(shown(&mut visual, "deletion-committing-status"));
    assert!(!shown(&mut visual, "deletion-busy-status"));
    assert!(!shown(&mut visual, "cancel-transcript-deletion"));
    assert!(!shown(&mut visual, "close-transcript-deletion"));

    gate.add_permits(1);
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy() && view.read(cx).recording_audio.open_for().is_none())
    });
    assert!(!exists() && !seeded.files[0].exists() && !has_preview());
    assert_eq!(target(), None);
}

#[test]
fn direct_deletion_times_out_waiting_for_unresponsive_work_without_deleting() {
    use jesinia_application::{
        jobs::{OWNERSHIP_PROTOCOL, ProcessingOwnership, ProcessingQueries},
        processing::{RunProcessingInput, RunWrites},
        processing_control::CONTROL_PROTOCOL,
        transcripts::{
            CreateTranscriptCandidate, TranscriptCandidateQueries, TranscriptCandidateWrites,
            TranscriptSelectionQueries,
        },
    };
    use jesinia_domain::ProcessingRun;
    use serde_json::json;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded, run_id) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let track_id = detail.tracks[0].id.clone();
        let request = RunProcessingInput {
            recording_id: seeded.recording.clone(),
            track_id: track_id.clone(),
            model: "fixture".into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps: false,
        };
        let run_id = uuid::Uuid::new_v4().to_string();
        let run = ProcessingRun {
            id: run_id.clone(),
            recording_id: seeded.recording.clone(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "1".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            completed_at: None,
            status: "running".into(),
            result: json!({}),
            error: None,
            configuration: json!({
                "request": request,
                "track": {"id": track_id},
                "ownership_protocol": OWNERSHIP_PROTOCOL,
                "control_protocol": CONTROL_PROTOCOL,
            }),
        };
        store.start(&run).await.unwrap();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![track_id],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        (store, seeded, run_id)
    });
    let ownership =
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(&database).unwrap();
    let held = runtime
        .block_on(ownership.try_acquire(&run_id))
        .unwrap()
        .unwrap();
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.recording_audio
                .set_deletion_stop_timeout(std::time::Duration::from_millis(500));
            cx.notify();
        })
    });
    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));

    click(&mut visual, "confirm-transcript-deletion");
    let cancellation_requested = || {
        runtime.block_on(async {
            store
                .run(&run_id)
                .await
                .unwrap()
                .is_some_and(|run| run.configuration["cancellation_requested_at"].is_string())
        })
    };
    until(&cx, |_| cancellation_requested());
    assert!(shown(&mut visual, "deletion-busy-status"));
    assert!(shown(&mut visual, "cancel-transcript-deletion"));
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    assert!(cx.update(|cx| {
        view.read(cx)
            .recording_audio
            .message()
            .is_some_and(|message| {
                message.contains("didn’t stop in time") && message.contains("Nothing was deleted")
            })
    }));
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "review-transcript-deletion"));
    click(&mut visual, "close-transcript-deletion");
    drop(held);
}

#[test]
fn direct_deletion_close_stops_the_automatic_wait_without_deleting() {
    use jesinia_application::{
        jobs::{OWNERSHIP_PROTOCOL, ProcessingOwnership, ProcessingQueries},
        processing::{RunProcessingInput, RunWrites},
        processing_control::CONTROL_PROTOCOL,
        transcripts::{
            CreateTranscriptCandidate, TranscriptCandidateQueries, TranscriptCandidateWrites,
            TranscriptSelectionQueries,
        },
    };
    use jesinia_domain::ProcessingRun;
    use serde_json::json;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded, run_id) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let track_id = detail.tracks[0].id.clone();
        let request = RunProcessingInput {
            recording_id: seeded.recording.clone(),
            track_id: track_id.clone(),
            model: "fixture".into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps: false,
        };
        let run_id = uuid::Uuid::new_v4().to_string();
        let run = ProcessingRun {
            id: run_id.clone(),
            recording_id: seeded.recording.clone(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "1".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            completed_at: None,
            status: "running".into(),
            result: json!({}),
            error: None,
            configuration: json!({
                "request": request,
                "track": {"id": track_id},
                "ownership_protocol": OWNERSHIP_PROTOCOL,
                "control_protocol": CONTROL_PROTOCOL,
            }),
        };
        store.start(&run).await.unwrap();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![track_id],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        (store, seeded, run_id)
    });
    let ownership =
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(&database).unwrap();
    let held = runtime
        .block_on(ownership.try_acquire(&run_id))
        .unwrap()
        .unwrap();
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));

    click(&mut visual, "confirm-transcript-deletion");
    let cancellation_requested = || {
        runtime.block_on(async {
            store
                .run(&run_id)
                .await
                .unwrap()
                .is_some_and(|run| run.configuration["cancellation_requested_at"].is_string())
        })
    };
    until(&cx, |_| cancellation_requested());
    assert!(shown(&mut visual, "deletion-busy-status"));
    assert!(shown(&mut visual, "close-transcript-deletion"));
    assert!(shown(&mut visual, "cancel-transcript-deletion"));
    click(&mut visual, "close-transcript-deletion");
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy() && view.read(cx).recording_audio.open_for().is_none())
    });
    assert_eq!(target(), None);
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(!shown(&mut visual, "review-transcript-deletion"));
    drop(held);
    std::thread::sleep(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert!(exists() && seeded.files[0].is_file() && has_preview());
}

#[test]
fn direct_deletion_cancel_during_preparation_keeps_everything_and_stays_open() {
    use jesinia_application::{
        jobs::{OWNERSHIP_PROTOCOL, ProcessingOwnership, ProcessingQueries},
        processing::{RunProcessingInput, RunWrites},
        processing_control::CONTROL_PROTOCOL,
        transcripts::{
            CreateTranscriptCandidate, TranscriptCandidateQueries, TranscriptCandidateWrites,
            TranscriptSelectionQueries,
        },
    };
    use jesinia_domain::ProcessingRun;
    use serde_json::json;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded, run_id) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let track_id = detail.tracks[0].id.clone();
        let request = RunProcessingInput {
            recording_id: seeded.recording.clone(),
            track_id: track_id.clone(),
            model: "fixture".into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps: false,
        };
        let run_id = uuid::Uuid::new_v4().to_string();
        let run = ProcessingRun {
            id: run_id.clone(),
            recording_id: seeded.recording.clone(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "1".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            completed_at: None,
            status: "running".into(),
            result: json!({}),
            error: None,
            configuration: json!({
                "request": request,
                "track": {"id": track_id},
                "ownership_protocol": OWNERSHIP_PROTOCOL,
                "control_protocol": CONTROL_PROTOCOL,
            }),
        };
        store.start(&run).await.unwrap();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![track_id],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        (store, seeded, run_id)
    });
    let ownership =
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(&database).unwrap();
    let held = runtime
        .block_on(ownership.try_acquire(&run_id))
        .unwrap()
        .unwrap();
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));

    click(&mut visual, "confirm-transcript-deletion");
    let cancellation_requested = || {
        runtime.block_on(async {
            store
                .run(&run_id)
                .await
                .unwrap()
                .is_some_and(|run| run.configuration["cancellation_requested_at"].is_string())
        })
    };
    until(&cx, |_| cancellation_requested());
    assert!(shown(&mut visual, "deletion-busy-status"));
    assert!(shown(&mut visual, "close-transcript-deletion"));
    click(&mut visual, "cancel-transcript-deletion");
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    assert_eq!(target(), Some(seeded.recording.clone()));
    assert!(cx.update(|cx| {
        view.read(cx)
            .recording_audio
            .message()
            .is_some_and(|message| message.contains("Deletion cancelled. Nothing was deleted."))
    }));
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "review-transcript-deletion"));
    drop(held);
    std::thread::sleep(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    click(&mut visual, "close-transcript-deletion");
}

#[test]
fn direct_deletion_escape_and_navigation_cancel_before_commit() {
    use jesinia_application::{
        jobs::{OWNERSHIP_PROTOCOL, ProcessingOwnership, ProcessingQueries},
        processing::{RunProcessingInput, RunWrites},
        processing_control::CONTROL_PROTOCOL,
        transcripts::{
            CreateTranscriptCandidate, TranscriptCandidateQueries, TranscriptCandidateWrites,
            TranscriptSelectionQueries,
        },
    };
    use jesinia_domain::ProcessingRun;
    use serde_json::json;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded, run_id) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let track_id = detail.tracks[0].id.clone();
        let request = RunProcessingInput {
            recording_id: seeded.recording.clone(),
            track_id: track_id.clone(),
            model: "fixture".into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps: false,
        };
        let run_id = uuid::Uuid::new_v4().to_string();
        let run = ProcessingRun {
            id: run_id.clone(),
            recording_id: seeded.recording.clone(),
            kind: "transcription".into(),
            model: "fixture".into(),
            model_revision: "1".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            completed_at: None,
            status: "running".into(),
            result: json!({}),
            error: None,
            configuration: json!({
                "request": request,
                "track": {"id": track_id},
                "ownership_protocol": OWNERSHIP_PROTOCOL,
                "control_protocol": CONTROL_PROTOCOL,
            }),
        };
        store.start(&run).await.unwrap();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![track_id],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        (store, seeded, run_id)
    });
    let ownership =
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(&database).unwrap();
    let held = runtime
        .block_on(ownership.try_acquire(&run_id))
        .unwrap()
        .unwrap();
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let target = || cx.update(|cx| view.read(cx).recording_audio.open_for().map(str::to_owned));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    let row = format!("recording-row:{}", seeded.recording).leak();
    let cancellation_requested = || {
        runtime.block_on(async {
            store
                .run(&run_id)
                .await
                .unwrap()
                .is_some_and(|run| run.configuration["cancellation_requested_at"].is_string())
        })
    };

    // Escape dismisses and cancels cancellable preparation.
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    click(&mut visual, "confirm-transcript-deletion");
    until(&cx, |_| cancellation_requested());
    press(&mut visual, "escape");
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy() && view.read(cx).recording_audio.open_for().is_none())
    });
    assert_eq!(target(), None);
    assert!(exists() && seeded.files[0].is_file() && has_preview());

    // Navigation also cancels before the commit boundary and leaves no later work.
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    click(&mut visual, "confirm-transcript-deletion");
    assert!(shown(&mut visual, "deletion-busy-status"));
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(crate::Area::Capture, cx)));
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy() && view.read(cx).recording_audio.open_for().is_none())
    });
    assert_eq!(target(), None);
    assert!(exists() && seeded.files[0].is_file() && has_preview());
    drop(held);
    std::thread::sleep(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    assert!(exists() && seeded.files[0].is_file() && has_preview());
}

#[test]
fn direct_deletion_does_not_claim_a_missing_preview_was_discarded() {
    use jesinia_application::{
        jobs::OWNERSHIP_PROTOCOL,
        processing::RunProcessingInput,
        processing_control::CONTROL_PROTOCOL,
        transcripts::{
            CandidateDecision, CandidateRunOwner, CandidateSettlement, CreateTranscriptCandidate,
            DecideCandidateInput, TranscriptCandidateQueries, TranscriptCandidateWrites,
            TranscriptDecisionWrites, TranscriptSelectionQueries,
        },
    };
    use jesinia_domain::{ProcessingRun, TranscriptSegment};
    use serde_json::json;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded, candidate_id, revision) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let track_id = detail.tracks[0].id.clone();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        let candidate = store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![track_id.clone()],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        let owner = CandidateRunOwner {
            candidate_id: candidate.id.clone(),
            track_id: track_id.clone(),
        };
        let request = RunProcessingInput {
            recording_id: seeded.recording.clone(),
            track_id: track_id.clone(),
            model: "fixture".into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps: false,
        };
        let run_id = uuid::Uuid::new_v4().to_string();
        let mut run = store
            .start_candidate_run(
                &owner,
                &ProcessingRun {
                    id: run_id.clone(),
                    recording_id: seeded.recording.clone(),
                    kind: "transcription".into(),
                    model: "fixture".into(),
                    model_revision: "1".into(),
                    started_at: "2026-01-01T00:00:00Z".into(),
                    completed_at: None,
                    status: "running".into(),
                    result: json!({}),
                    error: None,
                    configuration: json!({
                        "request": request,
                        "track": {"id": track_id},
                        "ownership_protocol": OWNERSHIP_PROTOCOL,
                        "control_protocol": CONTROL_PROTOCOL,
                    }),
                },
                None,
            )
            .await
            .unwrap();
        run.status = "completed".into();
        run.completed_at = Some("2026-01-01T00:00:00Z".into());
        let settlement = store
            .finish_candidate_run(
                &owner,
                &run,
                &[TranscriptSegment {
                    id: format!("{}-0", run.id),
                    recording_id: seeded.recording.clone(),
                    run_id: run.id.clone(),
                    track_id: Some(track_id),
                    ordinal: 0,
                    start_ms: Some(0),
                    end_ms: Some(900),
                    text: "synthetic ready preview".into(),
                    speaker_claim: None,
                    evidence: json!({}),
                }],
            )
            .await
            .unwrap();
        assert!(matches!(settlement, CandidateSettlement::Staged(_)));
        (store, seeded, candidate.id, revision)
    });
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "deletion-discards-preview"));
    assert!(exists() && seeded.files[0].is_file() && has_preview());

    runtime
        .block_on(store.decide_candidate(&DecideCandidateInput {
            recording_id: seeded.recording.clone(),
            candidate_id: candidate_id.clone(),
            expected_revision: revision,
            decision: CandidateDecision::Accept,
        }))
        .unwrap();
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(exists() && seeded.files[0].is_file());
    assert!(!has_preview());
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "review-transcript-deletion"));
    assert!(cx.update(|cx| {
        view.read(cx)
            .recording_audio
            .message()
            .is_some_and(|message| {
                message.contains("no longer pending") && !message.contains("discarded")
            })
    }));
    click(&mut visual, "close-transcript-deletion");
}

#[test]
fn direct_deletion_reports_a_preview_discarded_before_a_later_failure() {
    use jesinia_application::transcripts::{
        CreateTranscriptCandidate, TranscriptCandidateQueries, TranscriptCandidateWrites,
        TranscriptSelectionQueries,
    };

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let (store, seeded) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let detail = store.detail(&seeded.recording).await.unwrap().unwrap();
        let revision = store
            .transcript_selection(&seeded.recording)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .create_transcript_candidate(&CreateTranscriptCandidate {
                recording_id: seeded.recording.clone(),
                expected_revision: revision,
                track_ids: vec![detail.tracks[0].id.clone()],
                model: "fixture".into(),
                model_revision: "1".into(),
            })
            .await
            .unwrap();
        (store, seeded)
    });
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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    let exists = || {
        runtime
            .block_on(store.detail(&seeded.recording))
            .unwrap()
            .is_some()
    };
    let has_preview = || {
        runtime
            .block_on(store.transcript_candidate(&seeded.recording))
            .unwrap()
            .is_some()
    };
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    let row = format!("recording-row:{}", seeded.recording).leak();
    right_click(&mut visual, row);
    click(&mut visual, "context-delete-recording");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "deletion-discards-preview"));
    assert!(exists() && seeded.files[0].is_file() && has_preview());

    let pool = runtime.block_on(open_existing(&database)).unwrap();
    runtime
        .block_on(
            sqlx::query(
                "CREATE TRIGGER fixture_change_after_preview_discard
                 AFTER DELETE ON transcript_candidates
                 BEGIN
                     UPDATE recordings SET title_override='changed after preview discard'
                     WHERE id=OLD.recording_id;
                 END",
            )
            .execute(&pool),
        )
        .unwrap();
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(exists() && seeded.files[0].is_file());
    assert!(!has_preview());
    assert!(!shown(&mut visual, "confirm-transcript-deletion"));
    assert!(shown(&mut visual, "review-transcript-deletion"));
    assert!(cx.update(|cx| {
        view.read(cx)
            .recording_audio
            .message()
            .is_some_and(|message| {
                message.contains("preview was already discarded")
                    && message.contains("changed after review")
            })
    }));
    click(&mut visual, "close-transcript-deletion");
    runtime.block_on(pool.close());
}

#[test]
fn deletion_review_tells_same_title_same_minute_recordings_apart() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    fs::write(root.join("capture.lock"), []).unwrap();
    let database = root.join("jesinia.db");
    let starts = ["2026-01-02T14:03:05Z", "2026-01-02T14:03:41Z"];
    let ids = runtime.block_on(async {
        let pool = open_existing(&database).await.unwrap();
        let store = SqliteStore::new(pool.clone());
        let mut ids = Vec::new();
        for (start, duration) in starts.into_iter().zip([11_000_i64, 13_000]) {
            let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
            sqlx::query("UPDATE recordings SET created_at = ?, duration_ms = ? WHERE id = ?")
                .bind(start)
                .bind(duration)
                .bind(&seeded.recording)
                .execute(&pool)
                .await
                .unwrap();
            ids.push(seeded.recording);
        }
        ids
    });
    let expected: Vec<&'static str> = starts
        .into_iter()
        .zip(["0:11", "0:13"])
        .map(|(start, duration)| {
            let started = chrono::DateTime::parse_from_rfc3339(start)
                .unwrap()
                .with_timezone(&chrono::Local)
                .format("%b %-d, %Y at %-I:%M:%S %p");
            &*format!("deletion-target:{started} · Duration {duration}").leak()
        })
        .collect();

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
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    wait();
    cx.update(|cx| view.update(cx, |view, cx| view.open_recording(ids[0].clone(), cx)));
    until(&cx, |_| {
        cx.update(|cx| view.read(cx).detail.is_some() && !view.read(cx).busy())
    });

    // The unselected row first, then the open one.
    for (index, other) in [(1, 0), (0, 1)] {
        right_click(&mut visual, format!("recording-row:{}", ids[index]).leak());
        click(&mut visual, "context-delete-recording");
        wait();
        assert!(shown(&mut visual, "confirm-transcript-deletion"));
        assert!(shown(&mut visual, expected[index]));
        assert!(!shown(&mut visual, expected[other]));
        click(&mut visual, "cancel-transcript-deletion");
        wait();
        assert!(!shown(&mut visual, "close-transcript-deletion"));
    }
}
