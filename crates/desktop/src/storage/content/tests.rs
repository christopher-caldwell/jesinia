use super::*;
use crate::lifecycle::{
    Desktop,
    desktop_tests::{
        availability_checks::{hover_explains, shown},
        transcript_review_checks::{bounds, capture, click, compact, context, press},
        until,
    },
};
use gpui::{Entity, TestAppContext, VisualTestContext};
use jesinia_application::{LibraryWrites, capture::CaptureSessionId};
use serde_json::{Value, json};
use std::{fs, process::Command};

#[path = "../../../../cli/tests/fixtures/content_recordings.rs"]
mod content_recordings;

fn settled(cx: &TestAppContext, workbench: &Entity<Workbench>) {
    until(cx, |_| {
        cx.update(|cx| !workbench.read(cx).content_storage.view.pending)
    });
}

#[track_caller]
fn page(cx: &TestAppContext, workbench: &Entity<Workbench>) -> ContentRetentionPreview {
    let (preview, error, viewing) = cx.update(|cx| {
        let view = &workbench.read(cx).content_storage.view;
        (view.page.clone(), view.error, view.previewing)
    });
    assert!(
        preview.is_some(),
        "content preview page was missing ({error:?}, open={viewing})"
    );
    preview.unwrap()
}

fn reveal(visual: &mut VisualTestContext, selector: &'static str) {
    let scroll = bounds(visual, "content-storage-scroll");
    let control = bounds(visual, selector);
    if control.top() < scroll.top() || control.bottom() > scroll.bottom() {
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: scroll.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), scroll.center().y - control.center().y)),
            ..Default::default()
        });
    }
}

fn set_pending(cx: &TestAppContext, workbench: &Entity<Workbench>, pending: bool) {
    cx.update(|cx| {
        workbench.update(cx, |this, cx| {
            this.content_storage.view.pending = pending;
            cx.notify();
        })
    });
    cx.run_until_parked();
}

fn cli(root: &Path, args: &[&str]) -> Option<Value> {
    let binary = std::env::var_os("JESINIA_TEST_CLI")?;
    let output = Command::new(binary)
        .arg("--data-root")
        .arg(root)
        .args(["storage", "content"])
        .args(args)
        .output()
        .unwrap();
    let data: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{data}");
    Some(data["data"].clone())
}

fn compare_page(
    root: &Path,
    page: &ContentRetentionPreview,
    cursor: Option<&str>,
) -> Option<String> {
    let clock = page.evaluated_at_ms.to_string();
    let limit = PAGE_SIZE.to_string();
    let policy = root.join("hypothetical.json");
    let args = if let Some(cursor) = cursor {
        vec!["preview", "--cursor", cursor]
    } else {
        let mut args = vec!["preview", "--at-ms", &clock, "--limit", &limit];
        if let ContentPolicySelection::Hypothetical { policy: draft } = &page.selection {
            fs::write(&policy, serde_json::to_vec(draft).unwrap()).unwrap();
            args.extend(["--policy-file", policy.to_str().unwrap()]);
        }
        args
    };
    let mut cli_page = cli(root, &args)?;
    let next = cli_page
        .as_object_mut()
        .unwrap()
        .remove("next_cursor")
        .unwrap();
    let mut expected = serde_json::to_value(page).unwrap();
    expected.as_object_mut().unwrap().remove("next");
    assert_eq!(cli_page, expected);
    assert_eq!(next.is_string(), page.next.is_some());
    next.as_str().map(str::to_owned)
}

#[::core::prelude::v1::test]
fn desktop_content_retention_reviews_current_evidence_and_preserves_draft() {
    use jesinia_application::storage::content::preview::ContentPreviewBlocker::*;
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let database = root.join("jesinia.db");
    let runtime = Arc::new(Runtime::new().unwrap());
    let mut sessions: Vec<_> = (1..=21)
        .map(|index| {
            let raw = format!("8f174101-6819-4a71-848f-b7634604{index:04x}");
            (CaptureSessionId::parse(&raw).unwrap().recording_id(), raw)
        })
        .collect();
    sessions.sort();
    let (store, source, alias, enrollment) = runtime.block_on(async {
        jesinia_database::create_empty(&database).await.unwrap();
        jesinia_database::migrate(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(
            jesinia_database::open_existing(&database).await.unwrap(),
        ));
        let source = content_recordings::seed(&store, &root, &sessions[0].1, None).await;
        let enrollment = content_recordings::seed(&store, &root, &sessions[1].1, None).await;
        for (_, session) in &sessions[2..20] {
            content_recordings::seed(&store, &root, session, None).await;
        }
        let alias =
            content_recordings::seed(&store, &root, &sessions[20].1, Some(&source.path)).await;
        (store, source, alias, enrollment)
    });
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
            .unwrap();
    let (_, launch) = crate::prepare_desktop(
        root.clone(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        crate::DesktopCapture {
            bridge: root.join("unused-test-bridge"),
            speech: None,
            voices: None,
        },
        None,
        true,
    )
    .unwrap();
    let cx = context();
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, workbench) = cx.update(|cx| cx.global::<Desktop>().test_handles());
    let mut visual = VisualTestContext::from_window(window, &cx);
    cx.update(|cx| workbench.update(cx, |this, cx| this.navigate(STORAGE, cx)));
    settled(&cx, &workbench);
    compact(&mut visual, &workbench, 560., false, 76.);
    capture(
        &mut visual,
        "4a4-content-editor-560-76",
        &["preview-content-policy"],
        None,
    );

    // Before the saved settings arrive, the only control waits for them.
    let loaded =
        cx.update(|cx| workbench.update(cx, |this, _| this.content_storage.view.saved.take()));
    set_pending(&cx, &workbench, true);
    hover_explains(
        &mut visual,
        "reload-content-policy",
        "reason:ContentSettingsBusy",
    );
    cx.update(|cx| {
        workbench.update(cx, |this, _| {
            this.content_storage.view.saved = loaded.clone()
        })
    });
    set_pending(&cx, &workbench, false);
    assert!(!shown(&mut visual, "blocked:reload-content-policy"));

    click(&mut visual, "preview-content-policy");
    settled(&cx, &workbench);
    let saved = page(&cx, &workbench);
    assert_eq!(saved.totals.audio_candidate_files, 0);
    compare_page(&root, &saved, None);
    press(&mut visual, "enter");
    assert!(cx.update(|cx| !workbench.read(cx).content_storage.view.previewing));

    reveal(&mut visual, "content-audio-outcome");
    click(&mut visual, "content-audio-outcome");
    reveal(&mut visual, "content-text-age");
    click(&mut visual, "content-text-age");
    reveal(&mut visual, "content-text-days");
    click(&mut visual, "content-text-days");
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("3651");
    assert!(cx.update(|cx| {
        let state = &workbench.read(cx).content_storage.view;
        !state.pending && state.draft(cx).is_err()
    }));
    reveal(&mut visual, "preview-content-policy");
    hover_explains(
        &mut visual,
        "preview-content-policy",
        "reason:InvalidRetentionAge",
    );
    click(&mut visual, "preview-content-policy");
    assert!(cx.update(|cx| !workbench.read(cx).content_storage.view.previewing));
    reveal(&mut visual, "content-text-days");
    click(&mut visual, "content-text-days");
    visual.simulate_keystrokes("cmd-a");
    visual.simulate_input("1");
    assert!(!shown(&mut visual, "blocked:preview-content-policy"));
    reveal(&mut visual, "preview-content-policy");
    set_pending(&cx, &workbench, true);
    for control in [
        "preview-content-policy",
        "reload-content-policy",
        "reset-content-draft",
    ] {
        hover_explains(&mut visual, control, "reason:ContentSettingsBusy");
        click(&mut visual, control);
    }
    assert!(cx.update(|cx| {
        let view = &workbench.read(cx).content_storage.view;
        !view.previewing && view.edited
    }));
    set_pending(&cx, &workbench, false);
    assert!(!shown(&mut visual, "blocked:reset-content-draft"));

    reveal(&mut visual, "content-meeting");
    click(&mut visual, "content-meeting");
    reveal(&mut visual, "content-audio-keep");
    click(&mut visual, "content-audio-keep");
    reveal(&mut visual, "content-dictation");
    click(&mut visual, "content-dictation");
    reveal(&mut visual, "content-text-keep");
    click(&mut visual, "content-text-keep");
    cx.update(|cx| {
        let draft = workbench.read(cx).content_storage.view.draft(cx).unwrap();
        assert_eq!(
            draft.meeting.audio,
            Some(AudioRetentionRule::KeepIndefinitely)
        );
        assert!(draft.meeting.transcript.is_none());
        assert!(draft.dictation.audio.is_none());
        assert_eq!(
            draft.dictation.transcript,
            Some(TranscriptRetentionRule::KeepIndefinitely)
        );
    });
    reveal(&mut visual, "content-text-inherit");
    click(&mut visual, "content-text-inherit");
    reveal(&mut visual, "content-meeting");
    click(&mut visual, "content-meeting");
    reveal(&mut visual, "content-audio-inherit");
    click(&mut visual, "content-audio-inherit");
    assert_eq!(
        cx.update(|cx| workbench.read(cx).content_storage.view.draft(cx).unwrap()),
        content_recordings::policy(),
    );
    reveal(&mut visual, "preview-content-policy");

    fs::create_dir_all(root.join("playback")).unwrap();
    let playback = fs::File::create(root.join("playback/.source-use.lock")).unwrap();
    playback.lock_shared().unwrap();
    click(&mut visual, "preview-content-policy");
    settled(&cx, &workbench);
    let playing = page(&cx, &workbench);
    assert!(
        playing
            .recordings
            .iter()
            .all(|row| row.audio.blockers.contains(&ActivePlayback))
    );
    assert_eq!(playing.totals.transcript_candidate_recordings, 20);
    compare_page(&root, &playing, None);
    drop(playback);
    press(&mut visual, "enter");
    runtime.block_on(content_recordings::enroll(&store, &enrollment));

    click(&mut visual, "preview-content-policy");
    settled(&cx, &workbench);
    let first = page(&cx, &workbench);
    assert_eq!(first.totals.audio_candidate_files, 18);
    assert_eq!(first.totals.transcript_candidate_recordings, 19);
    assert_eq!(first.recordings[0].recording_id, source.id);
    assert!(
        first.recordings[0].audio.tracks[0]
            .blockers
            .contains(&SharedAudio)
    );
    assert!(
        first.recordings[1]
            .audio
            .blockers
            .contains(&ConfirmedEnrollment)
    );
    assert!(
        first.recordings[1]
            .transcript
            .blockers
            .contains(&ConfirmedEnrollment)
    );
    let cursor = compare_page(&root, &first, None);
    for (width, collapsed, navigation) in
        [(560., true, 44.), (560., false, 76.), (1000., false, 196.)]
    {
        compact(&mut visual, &workbench, width, collapsed, navigation);
        capture(
            &mut visual,
            &format!("4a4-preview-{width}-{navigation}"),
            &[
                "back-content-settings",
                "save-content-policy",
                "next-content-page",
            ],
            None,
        );
    }
    // Paging and saving wait for the request in flight.
    reveal(&mut visual, "next-content-page");
    let next = bounds(&mut visual, "next-content-page");
    set_pending(&cx, &workbench, true);
    for control in ["save-content-policy", "next-content-page"] {
        hover_explains(&mut visual, control, "reason:ContentSettingsBusy");
        click(&mut visual, control);
    }
    assert_eq!(page(&cx, &workbench).evaluated_at_ms, first.evaluated_at_ms);
    assert_eq!(
        cx.update(|cx| workbench.read(cx).content_storage.view.page_number),
        1
    );
    set_pending(&cx, &workbench, false);
    assert!(!shown(&mut visual, "blocked:next-content-page"));
    assert_eq!(bounds(&mut visual, "next-content-page"), next);

    click(&mut visual, "next-content-page");
    settled(&cx, &workbench);
    let last = page(&cx, &workbench);
    assert_eq!(last.recordings[0].recording_id, alias.id);
    assert!(
        last.recordings[0].audio.tracks[0]
            .blockers
            .contains(&SharedAudio)
    );
    assert!(!last.coverage.more_recordings);
    if let Some(cursor) = cursor.as_deref() {
        compare_page(&root, &last, Some(cursor));
    }
    set_pending(&cx, &workbench, true);
    hover_explains(
        &mut visual,
        "first-content-page",
        "reason:ContentSettingsBusy",
    );
    click(&mut visual, "first-content-page");
    assert_eq!(page(&cx, &workbench).recordings[0].recording_id, alias.id);
    set_pending(&cx, &workbench, false);
    click(&mut visual, "first-content-page");
    settled(&cx, &workbench);
    assert_eq!(page(&cx, &workbench).evaluated_at_ms, first.evaluated_at_ms);

    // A new database dependency makes both the typed cursor and the open save review stale.
    let change_audio = || {
        runtime.block_on(async {
            store
                .import(&jesinia_domain::ImportBundle {
                    recording: jesinia_domain::Recording {
                        id: "new-evidence".into(),
                        source_key: "new-evidence".into(),
                        source_kind: "file".into(),
                        source_title: "New synthetic evidence".into(),
                        title_override: None,
                        generated_title: None,
                        created_at: "2026-01-01T00:00:00Z".into(),
                        duration_ms: None,
                        metadata: json!({}),
                    },
                    tracks: vec![],
                    segments: vec![],
                    original: json!({}),
                    warnings: vec![],
                })
                .await
                .unwrap();
        })
    };
    change_audio();
    click(&mut visual, "next-content-page");
    settled(&cx, &workbench);
    cx.update(|cx| {
        let view = &workbench.read(cx).content_storage.view;
        assert!(view.page.is_none());
        assert!(view.error.unwrap().contains("Preview again"));
        assert_eq!(view.draft(cx).unwrap(), content_recordings::policy());
    });
    click(&mut visual, "preview-content-policy");
    settled(&cx, &workbench);
    let service = ContentRetentionService::new(store.clone(), store.clone());
    runtime
        .block_on(service.set_protection(
            jesinia_application::storage::content::SetContentProtectionInput {
                recording_id: enrollment.id,
                keep_indefinitely: true,
                expected_revision: 0,
            },
        ))
        .unwrap();
    click(&mut visual, "save-content-policy");
    settled(&cx, &workbench);
    cx.update(|cx| {
        let view = &workbench.read(cx).content_storage.view;
        assert!(view.page.is_none());
        assert!(view.error.unwrap().contains("draft is kept"));
        assert_eq!(view.saved.as_ref().unwrap().revision, 1);
        assert_eq!(view.draft(cx).unwrap(), content_recordings::policy());
    });

    click(&mut visual, "preview-content-policy");
    settled(&cx, &workbench);
    // Change evidence without changing the content policy revision.
    runtime.block_on(content_recordings::seed(
        &store,
        &root,
        "8f174101-6819-4a71-848f-b763460400ff",
        None,
    ));
    click(&mut visual, "save-content-policy");
    settled(&cx, &workbench);
    assert_eq!(runtime.block_on(service.policy()).unwrap().revision, 1);
    assert_eq!(
        runtime.block_on(service.policy()).unwrap().policy,
        ContentRetentionPolicy::default()
    );
    click(&mut visual, "preview-content-policy");
    settled(&cx, &workbench);
    press(&mut visual, "tab");
    press(&mut visual, "enter");
    settled(&cx, &workbench);
    assert_eq!(
        runtime.block_on(service.policy()).unwrap().policy,
        content_recordings::policy()
    );
    assert_eq!(runtime.block_on(service.policy()).unwrap().revision, 2);
    assert!(source.path.is_file());
    assert!(alias.path.is_file());
    assert!(bounds(&mut visual, "preview-content-policy").size.width > px(0.));

    click(&mut visual, "storage-scratch");
    until(&cx, |_| {
        cx.update(|cx| {
            let this = workbench.read(cx);
            this.content_storage.scratch && this.storage_preview.is_some() && !this.storage_busy
        })
    });
    cx.update(|cx| {
        let saved = workbench.read(cx).storage_policy.as_ref().unwrap();
        assert_eq!(saved.revision, 0);
        assert_eq!(saved.policy, RetentionPolicy::default());
    });
    click(&mut visual, "storage-content");
    settled(&cx, &workbench);
    assert_eq!(
        cx.update(|cx| workbench
            .read(cx)
            .content_storage
            .view
            .saved
            .as_ref()
            .unwrap()
            .revision),
        2,
    );

    // A late page from another visit must never redraw or replace a draft.
    cx.update(|cx| {
        workbench.update(cx, |this, cx| {
            let visit = this.navigation_generation;
            let generation = this.content_storage.view.generation;
            this.navigate(Area::Library, cx);
            this.finish_content_storage(
                generation,
                visit,
                Some(ContentResult::Preview {
                    result: Ok(first),
                    number: 1,
                }),
                cx,
            );
            assert!(this.content_storage.view.page.is_none());
            assert!(this.area == Area::Library);
        })
    });
}

#[::core::prelude::v1::test]
fn desktop_automatic_retention_upgrades_preview_only_then_enables_from_saved_preview() {
    use jesinia_application::{
        LibraryQueries,
        storage::content::{ContentRetentionWrites, automatic::AutomaticRetentionStore},
    };
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let database = root.join("jesinia.db");
    let runtime = Arc::new(Runtime::new().unwrap());
    let (store, source) = runtime.block_on(async {
        jesinia_database::create_empty(&database).await.unwrap();
        let pool = jesinia_database::open_existing(&database).await.unwrap();
        let old = sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(
                sqlx::migrate!("../database/migrations")
                    .iter()
                    .filter(|migration| migration.version <= 27)
                    .cloned()
                    .collect(),
            ),
            ..sqlx::migrate::Migrator::DEFAULT
        };
        old.run(&pool).await.unwrap();
        let store = SqliteStore::new(pool.clone());
        let source = crate::lifecycle::desktop_tests::recording_audio_fixture::seed_retention(
            &store, &root, "meeting",
        )
        .await;
        let mut policy = ContentRetentionPolicy::default();
        policy.defaults.transcript = TranscriptRetentionRule::AfterAge {
            days: 1u16.try_into().unwrap(),
        };
        store
            .save_content_retention_policy(&policy, 0, None, "2026-01-01T00:00:00Z")
            .await
            .unwrap()
            .unwrap();
        drop(store);
        pool.close().await;
        jesinia_database::migrate(&database).await.unwrap();
        let store = SqliteStore::new(jesinia_database::open_existing(&database).await.unwrap());
        (store, source)
    });
    std::fs::write(root.join("capture.lock"), []).unwrap();
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
            .unwrap();
    let (_, launch) = crate::prepare_desktop(
        root.clone(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        crate::DesktopCapture {
            bridge: root.join("unused-test-bridge"),
            speech: None,
            voices: None,
        },
        None,
        true,
    )
    .unwrap();
    let cx = context();
    let _release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, workbench) = cx.update(|cx| cx.global::<Desktop>().test_handles());
    let mut visual = VisualTestContext::from_window(window, &cx);
    cx.update(|cx| workbench.update(cx, |this, cx| this.navigate(STORAGE, cx)));
    settled(&cx, &workbench);
    assert!(
        runtime
            .block_on(store.enabled_retention_token())
            .unwrap()
            .is_none()
    );
    assert!(
        !runtime
            .block_on(store.detail(&source.recording))
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    );
    compact(&mut visual, &workbench, 560., false, 76.);
    click(&mut visual, "preview-content-policy");
    settled(&cx, &workbench);
    reveal(&mut visual, "enable-auto-retention");
    set_pending(&cx, &workbench, true);
    hover_explains(
        &mut visual,
        "enable-auto-retention",
        "reason:ContentSettingsBusy",
    );
    click(&mut visual, "enable-auto-retention");
    set_pending(&cx, &workbench, false);
    assert!(
        runtime
            .block_on(store.enabled_retention_token())
            .unwrap()
            .is_none()
    );
    click(&mut visual, "enable-auto-retention");
    settled(&cx, &workbench);
    until(&cx, |_| {
        runtime
            .block_on(store.detail(&source.recording))
            .unwrap()
            .unwrap()
            .segments
            .is_empty()
    });
    assert!(source.files[0].exists());
    // The due check needs maintenance to report rules that expire. An empty
    // report channel stands in for maintenance that hasn't run yet.
    reveal(&mut visual, "run-auto-retention");
    let (_silent, unreported) = tokio::sync::watch::channel(None);
    let (report, status) = cx.update(|cx| {
        workbench.update(cx, |this, cx| {
            let view = &mut this.content_storage.view;
            cx.notify();
            (
                std::mem::replace(&mut view.services.report, unreported),
                view.automatic.clone().unwrap(),
            )
        })
    });
    hover_explains(
        &mut visual,
        "run-auto-retention",
        "reason:MaintenancePending",
    );
    click(&mut visual, "run-auto-retention");
    cx.update(|cx| {
        workbench.update(cx, |this, cx| {
            this.content_storage.view.automatic = Some(AutomaticRetentionStatus {
                has_expiring_rules: false,
                ..status.clone()
            });
            cx.notify();
        })
    });
    hover_explains(&mut visual, "run-auto-retention", "reason:NoExpiringRules");
    cx.update(|cx| {
        workbench.update(cx, |this, cx| {
            this.content_storage.view.services.report = report;
            this.content_storage.view.automatic = Some(status);
            cx.notify();
        })
    });
    until(&cx, |_| {
        cx.update(|cx| workbench.read(cx).automatic_retention_waker().is_some())
    });
    assert!(!shown(&mut visual, "blocked:run-auto-retention"));
    reveal(&mut visual, "disable-auto-retention");
    set_pending(&cx, &workbench, true);
    hover_explains(
        &mut visual,
        "disable-auto-retention",
        "reason:ContentSettingsBusy",
    );
    click(&mut visual, "disable-auto-retention");
    set_pending(&cx, &workbench, false);
    assert!(
        runtime
            .block_on(store.enabled_retention_token())
            .unwrap()
            .is_some()
    );
    click(&mut visual, "disable-auto-retention");
    settled(&cx, &workbench);
    assert!(
        runtime
            .block_on(store.enabled_retention_token())
            .unwrap()
            .is_none()
    );
}
