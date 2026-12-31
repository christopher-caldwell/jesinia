//! The Processing page agrees with the shared projection: work started here shows
//! its stage until a saved run or a meeting card takes over.
use super::availability_checks::shown;
use super::transcript_review_checks::context;
use super::*;
use crate::Update;
use jesinia_application::{
    meeting::{MeetingFinalization, SavedMeeting},
    processing::RunWrites,
};
use std::cell::RefCell;
use tokio::sync::oneshot;

const PHASE: &str = "Transcribing on this Mac";

#[test]
fn processing_page_shows_work_before_and_after_it_has_a_saved_run() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let bridge = helper(&root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    let database = root.join("jesinia.db");
    let (store, ids) = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&database).await.unwrap());
        let mut ids = Vec::new();
        for _ in 0..3 {
            let seeded = recording_audio_fixture::seed(&store, &root, "meeting", false, None).await;
            ids.push(seeded.recording);
        }
        (store, ids)
    });
    let [a, b, c] = [&ids[0], &ids[1], &ids[2]];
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
    let change = |change: &dyn Fn(&mut crate::Workbench, &mut gpui::Context<crate::Workbench>)| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                change(view, cx);
                cx.notify();
            })
        });
    };
    let wait = |ready: &dyn Fn(&crate::Workbench) -> bool| {
        until(&cx, |_| cx.update(|cx| ready(view.read(cx))));
    };
    // Starts window processing that settles when the returned sender is used.
    let start = |id: &str| {
        let (finish, finished) = oneshot::channel::<Result<(), &'static str>>();
        let finished = RefCell::new(Some(finished));
        change(&|view, cx| {
            let finished = finished.take().unwrap();
            view.processing_task(
                id.into(),
                PHASE,
                None,
                async move {
                    let outcome: Result<(), &str> = finished.await?;
                    outcome.map_err(anyhow::Error::msg)?;
                    Ok(Update::Message("Done".into()))
                },
                cx,
            );
        });
        finish
    };
    let see = |visual: &mut VisualTestContext, selector: String| shown(visual, selector.leak());
    let stage = |id: &str, stage: &str| format!("processing-stage:{id}:{stage}");

    change(&|view, cx| view.navigate(Area::Jobs, cx));
    wait(&|view| !view.busy());
    assert!(shown(&mut visual, "processing-idle"));

    // An inspection is not processing.
    let (inspected, inspection) = oneshot::channel::<()>();
    let inspection = RefCell::new(Some(inspection));
    change(&|view, cx| {
        let inspection = inspection.take().unwrap();
        view.task(
            "Reading pending jobs",
            async move {
                inspection.await?;
                Ok(Update::Message("Read".into()))
            },
            cx,
        );
    });
    assert!(shown(&mut visual, "processing-idle"));
    inspected.send(()).unwrap();
    wait(&|view| !view.busy());

    // Window-only work, then a second recording with overlapping signals.
    let first = start(a);
    assert!(!shown(&mut visual, "processing-idle"));
    assert!(see(&mut visual, stage(a, PHASE)));
    assert!(shown(&mut visual, "processing-count:1"));
    let second = start(b);
    change(&|view, _| {
        view.meeting_work.waiting.insert(a.clone());
        view.meeting_work.active = Some(a.clone());
    });
    assert!(shown(&mut visual, "processing-count:2"));
    assert!(see(&mut visual, stage(a, PHASE)));
    assert!(see(&mut visual, stage(b, PHASE)));
    change(&|view, _| {
        view.meeting_work.waiting.clear();
        view.meeting_work.active = None;
    });

    // A saved run takes over from the window's stage.
    let run = crate::ProcessingRun {
        id: crate::new_id(),
        recording_id: a.clone(),
        kind: "transcription".into(),
        model: "fixture".into(),
        model_revision: "1".into(),
        status: "running".into(),
        started_at: crate::now(),
        completed_at: None,
        configuration: serde_json::json!({}),
        result: serde_json::json!({}),
        error: None,
    };
    runtime.block_on(store.start(&run)).unwrap();
    wait(&|view| view.pending_jobs.iter().any(|row| row.id == run.id));
    assert!(see(&mut visual, format!("cancel-job-{}", run.id)));
    assert!(!see(&mut visual, stage(a, PHASE)));
    assert!(see(&mut visual, stage(b, PHASE)));
    assert!(shown(&mut visual, "processing-count:2"));

    // A meeting plan card stands in for the stage card.
    let plan: MeetingFinalization = serde_json::from_value(serde_json::json!({
        "version": 1, "id": crate::new_id(), "recording_id": b,
        "model": "fixture", "model_revision": "1", "status": "pending",
        "track_ids": [], "completed": [], "failures": [], "attempts": 0,
        "updated_at": crate::now()
    }))
    .unwrap();
    change(&|view, _| {
        let row = view.records.iter().find(|row| row.id == *b).unwrap();
        view.meeting_plans = vec![(row.clone(), plan.clone())];
    });
    assert!(!see(&mut visual, stage(b, PHASE)));
    assert!(see(&mut visual, format!("meeting-stage:{b}:{PHASE}")));
    assert!(!see(&mut visual, format!("resume-{}", plan.id)));
    change(&|view, _| view.meeting_plans.clear());

    // Failure and completion both clear their entries.
    let mut finished = run.clone();
    finished.status = "failed".into();
    finished.completed_at = Some(crate::now());
    runtime.block_on(store.finish(&finished, &[])).unwrap();
    first.send(Err("Synthetic failure")).unwrap();
    wait(&|view| view.pending_jobs.is_empty() && view.processing_recordings().len() == 1);
    assert!(!see(&mut visual, stage(a, PHASE)));
    second.send(Ok(())).unwrap();
    wait(&|view| !view.busy());
    assert!(shown(&mut visual, "processing-idle"));

    // A meeting being saved has no recording or plan yet.
    change(&|view, _| view.capture_stop = Some(Arc::new(AtomicBool::new(true))));
    assert!(shown(&mut visual, "processing-saving"));
    assert!(!shown(&mut visual, "processing-idle"));
    // Saved, but its plan hasn't been read back. Holding the read keeps the gap.
    change(&|view, cx| {
        view.capture_stop = None;
        view.meeting_work.library_loading = Some(u64::MAX);
        view.meeting_saved(
            SavedMeeting {
                recording_id: c.clone(),
                pending_work: true,
                stop_reason: None,
                warnings: vec![],
            },
            u64::MAX,
            cx,
        );
    });
    assert!(!shown(&mut visual, "processing-saving"));
    assert!(!shown(&mut visual, "processing-idle"));
    assert!(see(&mut visual, stage(c, "Waiting to start")));
    // The row carries no plan here, so reading it leaves nothing owed.
    change(&|view, cx| {
        view.meeting_work.library_loading = None;
        view.read_meeting_rows(cx);
    });
    wait(&|view| view.meeting_work.saved.is_empty() && !view.busy());
    assert!(shown(&mut visual, "processing-idle"));
}
