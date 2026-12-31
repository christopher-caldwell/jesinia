//! Exercise the real Actions controls and native snapshot writer with platform spies.
use super::availability_checks::{hover_explains, shown};
use super::transcript_review_checks::{click, close_actions, context, open_actions};
use super::*;
use crate::{availability::Blocker, folder_actions::FolderAction};
use jesinia_application::transcript_snapshot::{
    PrepareRecordingFolderService, StagedTranscriptSnapshot, TRANSCRIPT_SNAPSHOT_FILE,
    TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE, TranscriptSnapshotFileError, TranscriptSnapshotFiles,
    TranscriptSnapshotTarget,
};
use jesinia_application::{LibraryQueries, speakers::SpeakerWrites};
use jesinia_infrastructure::{
    native::LocalTranscriptSnapshots, recording_work::LocalRecordingWorkOwnership,
};
use std::{cell::RefCell, path::PathBuf, rc::Rc};

struct StagingGate {
    files: LocalTranscriptSnapshots,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl TranscriptSnapshotFiles for StagingGate {
    async fn stage(
        &self,
        target: TranscriptSnapshotTarget,
        body: Vec<u8>,
    ) -> Result<Box<dyn StagedTranscriptSnapshot>, TranscriptSnapshotFileError> {
        let staged = self.files.stage(target, body).await?;
        self.release.notified().await;
        Ok(staged)
    }
}

#[test]
fn explicit_library_folder_actions_publish_and_guard_platform_effects() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    let database = root.join("jesinia.db");
    let (store, meeting, imported) = runtime.block_on(async {
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        let meeting = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
        let imported = recording_audio_fixture::seed(&store, &root, "youtube", false, None).await;
        (store, meeting, imported)
    });
    let folder = meeting.files[0].parent().unwrap().to_path_buf();
    let snapshot = folder.join(TRANSCRIPT_SNAPSHOT_FILE);
    let temporary = folder.join(TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE);
    let session = folder.file_name().unwrap().to_str().unwrap();
    fs::write(
        folder.join("session.json"),
        serde_json::json!({
            "id": session, "title": "Synthetic", "created_at": "2026-01-01T00:00:00Z",
            "microphone_uid": "fixture-mic", "system_audio": false, "dictation": false,
        })
        .to_string(),
    )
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
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    let effects = Rc::new(RefCell::new(Vec::<(FolderAction, PathBuf)>::new()));
    cx.update(|cx| {
        view.update(cx, |view, _| {
            let effects = effects.clone();
            view.folder_actions.spy = Some(Box::new(move |action, path| {
                effects.borrow_mut().push((action, path));
            }));
        })
    });
    let select = |id: &str| {
        cx.update(|cx| view.update(cx, |view, cx| view.open_recording(id.into(), cx)));
        until(&cx, |_| {
            cx.update(|cx| {
                view.read(cx)
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.recording.id == id)
                    && !view.read(cx).busy()
            })
        });
    };
    let ready = |visual: &mut VisualTestContext| {
        until(&cx, |_| !shown(visual, "blocked:copy-recording-path"));
    };

    let wait_for_blocker = |reason| {
        until(&cx, |_| {
            cx.update(|cx| {
                view.read(cx).folder_actions.blocker(FolderAction::CopyPath) == Some(reason)
            })
        });
    };

    select(&meeting.recording);
    // Wide Library navigation keeps the selected recording visible.
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(crate::Area::Library, cx)));
    assert!(!snapshot.exists());
    assert!(!shown(&mut visual, "copy-transcript"));
    assert!(shown(&mut visual, "export-transcript"));
    open_actions(&mut visual, "copy-recording-path");
    ready(&mut visual);
    assert!(!snapshot.exists());

    click(&mut visual, "copy-recording-path");
    until(&cx, |_| effects.borrow().len() == 1);
    let published = fs::read(&snapshot).unwrap();
    assert!(String::from_utf8_lossy(&published).contains(recording_audio_fixture::WORDS));
    assert_eq!(
        effects.borrow()[0],
        (FolderAction::CopyPath, folder.clone())
    );
    runtime.block_on(async {
        let detail = store.detail(&meeting.recording).await.unwrap().unwrap();
        assert!(
            store
                .correct(
                    &jesinia_domain::Correction {
                        batch: None,
                        id: jesinia_application::new_id(),
                        segment_id: detail.segments[0].id.clone(),
                        profile_id: None,
                        replacement_text: Some(" ".into()),
                        action: "text".into(),
                        created_at: jesinia_application::now(),
                    },
                    0,
                    None
                )
                .await
                .unwrap()
        );
    });
    open_actions(&mut visual, "show-recording-folder");
    ready(&mut visual);
    click(&mut visual, "show-recording-folder");
    until(&cx, |_| effects.borrow().len() == 2);
    assert_eq!(effects.borrow()[1], (FolderAction::Reveal, folder.clone()));

    assert!(cx.update(|cx| view.read(cx).status.contains("has no readable text")));
    assert_eq!(fs::read_to_string(&snapshot).unwrap().lines().count(), 2);

    // Searching and navigating dismiss Actions and check again when reopened,
    // without writing a snapshot or reaching the platform.
    let act = |visual: &mut VisualTestContext, control, action| {
        open_actions(visual, control);
        ready(visual);
        let done = effects.borrow().len();
        click(visual, control);
        until(&cx, |_| effects.borrow().len() == done + 1);
        assert_eq!(effects.borrow()[done], (action, folder.clone()));
    };
    let update = |change: &dyn Fn(
        &mut crate::Workbench,
        &mut gpui::Window,
        &mut gpui::Context<crate::Workbench>,
    )| {
        cx.update(|cx| {
            cx.update_window(window, |_, window, cx| {
                view.update(cx, |view, cx| {
                    change(view, window, cx);
                    cx.notify();
                })
            })
            .unwrap();
        })
    };
    for search in [true, false] {
        let before = effects.borrow().len();
        let published = fs::read(&snapshot).unwrap();
        open_actions(&mut visual, "copy-recording-path");
        update(&|view, window, cx| {
            if search {
                view.focus_library_search(window, cx);
            } else {
                view.navigate(crate::Area::Library, cx);
            }
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!shown(&mut visual, "blocked:show-recording-folder"));
        assert_eq!(effects.borrow().len(), before);
        assert_eq!(fs::read(&snapshot).unwrap(), published);
        act(&mut visual, "copy-recording-path", FolderAction::CopyPath);
        act(&mut visual, "show-recording-folder", FolderAction::Reveal);
    }

    // A narrow window showing the list hides the reader, so nothing is checked
    // until it shows again.
    let unchecked = || {
        cx.update(|cx| {
            view.read(cx).folder_actions.blocker(FolderAction::CopyPath)
                == Some(Blocker::CheckingRecordingFolder)
        })
    };
    let done = effects.borrow().len();
    visual.simulate_resize(gpui::size(gpui::px(560.), gpui::px(900.)));
    update(&|view, _, cx| view.navigate(crate::Area::Library, cx));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    assert!(!shown(&mut visual, "recording-actions"));
    assert!(unchecked());
    // Widening brings the reader back; opening Actions checks again.
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    assert_eq!(effects.borrow().len(), done);
    act(&mut visual, "copy-recording-path", FolderAction::CopyPath);
    // A narrow window showing the reader works too.
    update(&|view, window, cx| view.open(view.requested_recording.clone().unwrap(), window, cx));
    until(&cx, |_| {
        cx.update(|cx| view.read(cx).detail.is_some() && !view.read(cx).busy())
    });
    visual.simulate_resize(gpui::size(gpui::px(560.), gpui::px(900.)));
    open_actions(&mut visual, "copy-recording-path");
    ready(&mut visual);
    act(&mut visual, "copy-recording-path", FolderAction::CopyPath);
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    ready(&mut visual);

    // An unexpected entry appearing after the read-only check blocks the
    // explicit action. Neither platform effect sees a path.
    open_actions(&mut visual, "copy-recording-path");
    ready(&mut visual);
    let foreign = folder.join("notes.txt");
    fs::write(&foreign, "Synthetic unrelated file").unwrap();
    click(&mut visual, "copy-recording-path");
    until(&cx, |_| {
        cx.update(|cx| {
            view.read(cx)
                .last_error
                .as_deref()
                .is_some_and(|s| s.contains("can’t safely use"))
        })
    });
    open_actions(&mut visual, "copy-recording-path");
    wait_for_blocker(Blocker::UnrecognizedRecordingFolder);
    hover_explains(
        &mut visual,
        "copy-recording-path",
        "reason:UnrecognizedRecordingFolder",
    );
    click(&mut visual, "copy-recording-path");
    assert_eq!(effects.borrow().len(), done + 2);
    assert_eq!(
        fs::read_to_string(&foreign).unwrap(),
        "Synthetic unrelated file"
    );
    fs::remove_file(foreign).unwrap();

    // Reopening Actions refreshes availability after a repair.
    close_actions(&mut visual);
    open_actions(&mut visual, "copy-recording-path");
    ready(&mut visual);
    let gate = Arc::new(StagingGate {
        files: LocalTranscriptSnapshots::new(root.clone()),
        release: Default::default(),
    });
    let previous = fs::read(&snapshot).unwrap();
    cx.update(|cx| {
        view.update(cx, |view, _| {
            view.folder_actions.prepare = PrepareRecordingFolderService::new(
                view.folder_actions.folders.clone(),
                view.library.as_ref().clone(),
                store.clone(),
                store.clone(),
                gate.clone(),
                Arc::new(LocalRecordingWorkOwnership::new(&database)),
            );
        })
    });
    click(&mut visual, "copy-recording-path");
    until(&cx, |_| temporary.exists());
    // Hiding the reader mid-preparation abandons it, even if it shows again.
    visual.simulate_resize(gpui::size(gpui::px(560.), gpui::px(900.)));
    update(&|view, _, _| view.library_list_only = true);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.simulate_resize(gpui::size(gpui::px(1240.), gpui::px(900.)));
    gate.release.notify_one();
    until(&cx, |_| !temporary.exists());
    ready(&mut visual);
    assert_eq!(effects.borrow().len(), done + 2);
    assert_eq!(fs::read(&snapshot).unwrap(), previous);
    assert!(cx.update(|cx| view.read(cx).last_error.is_none()));
    open_actions(&mut visual, "copy-recording-path");
    ready(&mut visual);
    click(&mut visual, "copy-recording-path");
    until(&cx, |_| temporary.exists());
    select(&imported.recording);
    gate.release.notify_one();
    until(&cx, |_| !temporary.exists());
    assert_eq!(effects.borrow().len(), done + 2);
    assert_eq!(fs::read(&snapshot).unwrap(), previous);
    open_actions(&mut visual, "copy-recording-path");
    until(&cx, |_| {
        cx.update(|cx| !view.read(cx).busy()) && shown(&mut visual, "blocked:copy-recording-path")
    });
    wait_for_blocker(Blocker::ImportedRecordingFolder);
    hover_explains(
        &mut visual,
        "copy-recording-path",
        "reason:ImportedRecordingFolder",
    );
    click(&mut visual, "copy-recording-path");
    assert_eq!(effects.borrow().len(), done + 2);

    fs::remove_file(&meeting.files[0]).unwrap();
    select(&meeting.recording);
    open_actions(&mut visual, "copy-recording-path");
    wait_for_blocker(Blocker::MissingRecordingFolder);
    hover_explains(
        &mut visual,
        "copy-recording-path",
        "reason:MissingRecordingFolder",
    );
    assert_eq!(effects.borrow().len(), done + 2);
}
