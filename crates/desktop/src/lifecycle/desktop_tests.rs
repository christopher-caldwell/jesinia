#[path = "availability_checks.rs"]
pub(crate) mod availability_checks;
#[path = "bulk_deletion_checks.rs"]
mod bulk_deletion_checks;
#[path = "bulk_execution_checks.rs"]
mod bulk_execution_checks;
#[path = "deletion_entry_checks.rs"]
mod deletion_entry_checks;
#[path = "dictation_setup_checks.rs"]
mod dictation_setup_checks;
#[path = "folder_action_checks.rs"]
mod folder_action_checks;
#[path = "header_checks.rs"]
mod header_checks;
#[path = "loop_checks.rs"]
mod loop_checks;
#[path = "model_assistance_checks.rs"]
mod model_assistance_checks;
#[path = "people_checks.rs"]
mod people_checks;
#[path = "processing_page_checks.rs"]
mod processing_page_checks;
#[path = "reader_benchmark.rs"]
mod reader_benchmark;
#[path = "reader_checks.rs"]
mod reader_checks;
#[path = "recognition_checks.rs"]
mod recognition_checks;
#[path = "save_key_checks.rs"]
mod save_key_checks;
#[path = "selection_checks.rs"]
mod selection_checks;
#[path = "source_label_checks.rs"]
mod source_label_checks;
#[path = "source_label_history_checks.rs"]
mod source_label_history_checks;
#[path = "speaker_queue_checks.rs"]
mod speaker_queue_checks;
#[path = "speaker_review_checks.rs"]
mod speaker_review_checks;
#[path = "status_feedback_checks.rs"]
mod status_feedback_checks;
#[path = "title_edit_checks.rs"]
mod title_edit_checks;
#[path = "transcript_review_checks.rs"]
pub(crate) mod transcript_review_checks;
#[path = "voice_sample_checks.rs"]
mod voice_sample_checks;

use super::*;
use crate::{
    Area, AudioPreferences, MeetingAudioSources, Update,
    activity::{Activity, DictationStatus, MeetingStatus},
    gestures::Shortcut,
    prepare_desktop,
};
use gpui::{AppContext, Focusable, TestAppContext, VisualTestContext, WindowVisibility};
use jesinia_application::settings::{
    AudioPreferencesQueries, AudioPreferencesWrites, SettingsQueries, SettingsWrites,
};
use jesinia_database::{SqliteStore, create_empty, migrate, open_existing};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

pub(crate) struct OfflineAssistance(pub std::path::PathBuf);

#[async_trait::async_trait]
impl jesinia_application::transcripts::TranscriptCleanupGeneration for OfflineAssistance {
    async fn clean(
        &self,
        _: &jesinia_domain::meeting_assistance::MeetingRoute,
        _: &str,
        data: &serde_json::Value,
        _: &serde_json::Value,
    ) -> Result<serde_json::Value, crate::CapabilityError> {
        let segments = data["segments"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|row| {
                        serde_json::json!({
                            "id": row["id"],
                            "text": row["text"]
                                .as_str()
                                .unwrap_or_default()
                                .replace(" uh", "")
                                .trim()
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(serde_json::json!({ "segments": segments }))
    }
}

#[async_trait::async_trait]
impl jesinia_application::meeting_assistance::MeetingTextGeneration for OfflineAssistance {
    async fn check(
        &self,
        _: jesinia_domain::meeting_assistance::MeetingProvider,
    ) -> Result<Vec<String>, crate::CapabilityError> {
        Ok(Vec::new())
    }

    async fn generate(
        &self,
        _: &jesinia_domain::meeting_assistance::MeetingRoute,
        _: &str,
        _: &serde_json::Value,
        _: &serde_json::Value,
    ) -> Result<serde_json::Value, crate::CapabilityError> {
        tokio::fs::write(self.0.join("unexpected-assistance-dispatch"), [])
            .await
            .map_err(crate::CapabilityError::new)?;
        Err(crate::CapabilityError::message(
            "Unexpected headless assistance request",
        ))
    }
}

fn helper(root: &Path) -> std::path::PathBuf {
    // One second of mono PCM silence. The simulated helper retains it for SQLite import.
    let mut wav = Vec::from(&b"RIFF\x24\x7d\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\0\x7d\0\0"[..]);
    wav.resize(wav.len() + 32_000, 0);
    fs::write(root.join("fixture.wav"), wav).unwrap();
    let helper = root.join("helper");
    fs::write(&helper, r#"#!/bin/sh
set -eu
root=$(dirname "$0")
case "$1" in
    clipboard-recover)
        echo start >> "$root/clipboard-calls"
        echo '{"restored":1,"discarded":0}'
        ;;
    devices)
        if [ -e "$root/missing-mic" ]; then
            echo '{"devices":[{"uid":"other-mic","name":"Different microphone"}]}'
        else
            echo '{"devices":[{"uid":"fixture-mic","name":"Fixture microphone"}]}'
        fi
        ;;
    permissions)
        echo read >> "$root/permission-reads"
        if [ -e "$root/fail-permissions" ]; then
            echo 'Fixture permission query failed' >&2
            exit 1
        elif [ -e "$root/denied-all" ]; then
            echo '{"microphone_status":2,"accessibility":false,"input_monitoring":false}'
        elif [ -e "$root/revoked-microphone" ]; then
            echo '{"microphone_status":0,"accessibility":true,"input_monitoring":true}'
        elif [ -e "$root/revoked-monitoring" ]; then
            echo '{"microphone_status":3,"accessibility":true,"input_monitoring":false}'
        else
            echo '{"microphone_status":3,"accessibility":true,"input_monitoring":true}'
        fi
        ;;
    play-interval)
        echo "$2 $3 $4" >> "$root/interval-plays"
        while [ -e "$root/hold-playback" ]; do /bin/sleep 0.02; done
        ;;
    hotkeys-silent)
        test "$3" = fixture-mic
        echo start >> "$root/silent-listeners"
        while [ -e "$root/await-ready" ]; do /bin/sleep 0.02; done
        if [ -e "$root/revoke-before-tap" ]; then
            echo '{"event":"failed","message":"Fixture permission changed at event tap"}'
            exit 1
        fi
        echo '{"event":"hotkeys_ready","active":1}'
        exec /bin/sleep 30
        ;;
    hotkeys)
        echo start >> "$root/listeners"
        if [ -e "$root/deny" ]; then
            echo '{"event":"failed","message":"Fixture Input Monitoring permission denied"}'
            exit 1
        fi
        echo '{"event":"hotkeys_ready","active":1}'
        exec /bin/sleep 30
        ;;
    record)
        echo start >> "$root/meetings"
        if [ -e "$root/fail-record" ]; then
            echo '{"event":"failed","message":"Fixture recording start failed"}'
            exit 1
        fi
        test "$(/usr/bin/plutil -extract duration.mode raw -o - "$2")" = user_stopped
        echo '{"event":"capture_started","duration_mode":"user_stopped"}'
        dir=$(dirname "$2")
        if [ -e "$root/health-fixture" ]; then
            test "$(/usr/bin/plutil -extract system_audio raw -o - "$2")" = true
            echo '{"event":"health","elapsed_seconds":7201,"microphone":{"first_buffer_ready":true,"is_receiving":true},"system":{"first_buffer_ready":true,"is_receiving":true}}'
            while [ ! -e "$root/degrade" ]; do /bin/sleep 0.02; done
            echo '{"event":"capture_health","source":"system","code":"format_limit_approaching"}'
            echo '{"event":"capture_health","code":"low_disk","available_bytes":314572800}'
            echo '{"event":"capture_health","code":"sleep_wake"}'
            echo '{"event":"capture_health","source":"system","code":"missing_timestamp"}'
            echo '{"event":"capture_health","source":"microphone","code":"disconnected"}'
            echo '{"event":"health","elapsed_seconds":7203,"microphone":{"first_buffer_ready":true,"is_receiving":false,"terminal_code":"disconnected"},"system":{"first_buffer_ready":true,"is_receiving":true}}'
            while [ ! -e "$root/force-stop" ]; do /bin/sleep 0.02; done
            echo '{"event":"capture_finalizing","stop_reason":"low_disk"}'
            while [ ! -e "$root/finish-save" ]; do /bin/sleep 0.02; done
            if [ ! -e "$root/no-audio" ]; then
                cp "$root/fixture.wav" "$dir/system-raw.caf"
            fi
            printf '{"schema":"com.parakeet.local.capture","schemaVersion":1,"meeting":{"id":"%s"}}
' "$(basename "$dir")" > "$dir/manifest.json"
            echo '{"requestedMicrophoneUID":"fixture-mic","requestedSystemAudio":true,"stop_reason":"low_disk","health_events":[{"code":"low_disk"},{"code":"sleep_wake"},{"source":"system","code":"missing_timestamp"},{"source":"microphone","code":"disconnected"}],"sourceAlignment":{"microphone":{"terminal_code":"disconnected","firstBufferReceived":true,"readable":false},"system":{"startOffsetMs":null,"sampleRate":16000,"writtenFrameCount":16000,"timelineFrameCount":16000,"firstBufferReceived":true}}}' > "$dir/meeting-recording-metadata.json"
            echo '{"event":"completed","report":{"stop_reason":"low_disk"}}'
            exit 0
        fi
        echo '{"event":"first_buffer","source":"microphone","microphone":{"is_receiving":true}}'
        read -r command
        test "$command" = stop
        remaining=500
        while [ -e "$root/hold-meeting-save" ]; do
            test "$remaining" -gt 0 || exit 1
            remaining=$((remaining - 1))
            /bin/sleep 0.02
        done
        cp "$root/fixture.wav" "$dir/microphone-raw.caf"
        printf '{"schema":"com.parakeet.local.capture","schemaVersion":1,"meeting":{"id":"%s"}}\n' "$(basename "$dir")" > "$dir/manifest.json"
        echo '{"requestedMicrophoneUID":"fixture-mic","effectiveMicrophoneUID":"fixture-mic","effectiveMicrophoneName":"Saved synthetic microphone","requestedSystemAudio":false,"sourceAlignment":{"microphone":{"startOffsetMs":0,"sampleRate":16000,"writtenFrameCount":16000,"timelineFrameCount":16000,"droppedBuffers":0,"gaps":[],"errors":[],"firstBufferReceived":true}}}' > "$dir/meeting-recording-metadata.json"
        echo '{"event":"completed"}'
        ;;
    *) exit 1 ;;
esac
"#).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    helper
}

/// Releases a launched test app's workbench when its fixture ends. Otherwise the
/// global and the window hold it, and with it that fixture's runtime and database
/// connections, for as long as the test process runs. This doesn't quit the app:
/// `TestAppContext::quit` blocks on the test scheduler and can deadlock.
pub(crate) struct ReleaseOnDrop(TestAppContext);

pub(crate) fn release_on_drop(cx: &TestAppContext) -> ReleaseOnDrop {
    ReleaseOnDrop(cx.clone())
}

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        // A failing test may still hold the app, and the process is ending.
        if std::thread::panicking() {
            return;
        }
        self.0.update(|cx| {
            // A launch that never happened, or a test that already let go.
            if !cx.has_global::<Desktop>() {
                return;
            }
            let window = cx.global::<Desktop>().window;
            cx.remove_global::<Desktop>();
            let _ = window.update(cx, |_, window, _| window.remove_window());
        });
        // Timer loops, such as the job monitor, hold the runtime until they
        // next wake and find the workbench gone.
        for _ in 0..2 {
            self.0.run_until_parked();
            self.0.executor().advance_clock(Duration::from_secs(1));
        }
        self.0.run_until_parked();
    }
}

fn read(cx: &TestAppContext) -> Activity {
    cx.update(|cx| cx.global::<Desktop>().view.read(cx).activity())
}

#[track_caller]
pub(crate) fn until(cx: &TestAppContext, mut ready: impl FnMut(Activity) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        cx.run_until_parked();
        let activity = read(cx);
        if ready(activity) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "activity did not settle: {activity:?}, {:?}",
            cx.update(|cx| cx.global::<Desktop>().view.read(cx).last_error.clone()),
        );
        cx.executor().advance_clock(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn window_action(cx: &TestAppContext, command: Control) {
    cx.update(|cx| {
        let view = cx.global::<Desktop>().view.clone();
        view.update(cx, |view, cx| command.dispatch(view, cx));
    });
}

fn menu_action(cx: &TestAppContext, events: &mpsc::UnboundedSender<AppEvent>, command: Control) {
    crate::native_lifecycle::simulate_status_command(events, command);
    cx.run_until_parked();
}

fn fixture_library(root: &Path, runtime: &tokio::runtime::Runtime) {
    let db = root.join("jesinia.db");
    runtime.block_on(async {
        create_empty(&db).await.unwrap();
        migrate(&db).await.unwrap();
        let store = SqliteStore::new(open_existing(&db).await.unwrap());
        store
            .save_audio_preferences(&AudioPreferences {
                microphone_uid: Some("fixture-mic".into()),
                meeting_audio_sources: MeetingAudioSources::Microphone,
                ..Default::default()
            })
            .await
            .unwrap()
            .expect("preferences were saved");
        store
            .replace_shortcuts(&[Shortcut {
                id: "fixture".into(),
                key: "right_ctrl".into(),
                enabled: true,
                modifiers: vec![],
            }])
            .await
            .unwrap();
    });
}

#[test]
fn shared_controls_survive_hidden_close_reopen_and_preserve_quit_settlement() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let db = root.join("jesinia.db");
    fixture_library(root, &runtime);
    verified_model_fixture(root);
    fs::create_dir(root.join("clipboard-recovery")).unwrap();
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap();
    let (events, launch) = prepare_desktop(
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
    assert_eq!(
        fs::read_to_string(root.join("clipboard-calls")).unwrap(),
        "start\n"
    );
    let cx = TestAppContext::single();
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, owner) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    let hide_and_reopen = |visual: &mut VisualTestContext| {
        assert!(
            !visual.simulate_close(),
            "close must retain the owned window"
        );
        cx.run_until_parked();
        cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
        assert!(!visual.update(|window, _| window.is_visible()));
        let hidden = read(&cx);
        menu_action(&cx, &events, Control::Show);
        cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
        assert_eq!(cx.windows(), [window]);
        cx.update(|cx| assert_eq!(cx.global::<Desktop>().view, owner));
        hidden
    };

    fs::write(root.join("deny"), []).unwrap();
    menu_action(&cx, &events, Control::EnableDictation);
    until(&cx, |state| {
        assert_ne!(state.dictation, DictationStatus::Listening);
        state.dictation == DictationStatus::Failed && state.enable_dictation.is_none()
    });
    cx.update(|cx| {
        assert!(
            owner
                .read(cx)
                .last_error
                .as_deref()
                .unwrap()
                .contains("permission denied")
        )
    });
    fs::remove_file(root.join("deny")).unwrap();

    window_action(&cx, Control::EnableDictation);
    let listener = cx.update(|cx| owner.read(cx).dictation_stop.clone().unwrap());
    for _ in 0..2 {
        menu_action(&cx, &events, Control::EnableDictation);
    }
    until(&cx, |state| state.dictation == DictationStatus::Listening);
    for _ in 0..3 {
        assert!(hide_and_reopen(&mut visual).disable_dictation.is_none());
        cx.update(|cx| {
            assert!(Arc::ptr_eq(
                owner.read(cx).dictation_stop.as_ref().unwrap(),
                &listener
            ))
        });
    }
    assert_eq!(
        fs::read_to_string(root.join("listeners")).unwrap(),
        "start\nstart\n"
    );
    menu_action(&cx, &events, Control::DisableDictation);
    menu_action(&cx, &events, Control::DisableDictation);
    until(&cx, |state| state.dictation == DictationStatus::Off);

    // Failed starts release the slot and publish a fixed label. No page visit is required.
    fs::write(root.join("fail-record"), []).unwrap();
    window_action(&cx, Control::StartMeeting);
    until(&cx, |state| {
        state.meeting == MeetingStatus::Failed && state.start_meeting.is_none()
    });
    assert!(read(&cx).needs_attention());
    fs::remove_file(root.join("fail-record")).unwrap();

    let (finish_work, work) = tokio::sync::oneshot::channel();
    cx.update(|cx| {
        owner.update(cx, |view, cx| {
            assert!(view.area == Area::Library);
            view.task(
                "Fixture background work",
                async move {
                    work.await?;
                    Ok(Update::Message("Fixture work finished".into()))
                },
                cx,
            );
        })
    });
    menu_action(&cx, &events, Control::StartMeeting);
    let capture = cx.update(|cx| owner.read(cx).capture_stop.clone().unwrap());
    menu_action(&cx, &events, Control::StartMeeting);
    window_action(&cx, Control::StartMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    for _ in 0..3 {
        let hidden = hide_and_reopen(&mut visual);
        assert_eq!(hidden.meeting, MeetingStatus::Recording);
        assert!(hidden.stop_meeting.is_none());
        cx.update(|cx| {
            assert!(Arc::ptr_eq(
                owner.read(cx).capture_stop.as_ref().unwrap(),
                &capture
            ))
        });
    }
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    window_action(&cx, Control::StopMeeting);
    assert_eq!(read(&cx).meeting, MeetingStatus::Saving);
    assert!(read(&cx).stop_meeting.is_some());
    menu_action(&cx, &events, Control::StopMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Idle);
    assert_eq!(
        fs::read_to_string(root.join("meetings")).unwrap(),
        "start\nstart\n"
    );
    cx.update(|cx| assert!(owner.read(cx).busy()));
    finish_work.send(()).unwrap();

    // The menu can also stop a window-started session, including while hidden.
    window_action(&cx, Control::StartMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    events
        .send(AppEvent::MeetingProgress(
            capture,
            MeetingCaptureProgress::Saving,
        ))
        .unwrap();
    cx.run_until_parked();
    assert!(
        read(&cx).stop_meeting.is_none(),
        "a former session cannot change the current one"
    );
    menu_action(&cx, &events, Control::StopMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Idle);

    window_action(&cx, Control::StartMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    menu_action(&cx, &events, Control::Quit);
    menu_action(&cx, &events, Control::Quit);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    until(&cx, |state| {
        state.quit.is_none() && state.stop_meeting.is_none()
    });
    menu_action(&cx, &events, Control::Quit);
    cx.simulate_prompt_answer("Stop and Save");
    until(&cx, |state| {
        state.quit.is_some() && state.meeting == MeetingStatus::Idle
    });
    cx.update(|cx| assert!(owner.read(cx).quit.phase == QuitPhase::Exiting));
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&db).await.unwrap());
        let rows = jesinia_application::LibraryQueries::list(&store, None)
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);
    });
}

#[test]
fn user_stopped_capture_surfaces_health_and_preserves_partial_save_evidence() {
    use jesinia_application::LibraryQueries;
    use jesinia_presentation::capture_health;
    use serde_json::Value;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let db = root.join("jesinia.db");
    fixture_library(root, &runtime);
    verified_model_fixture(root);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&db).await.unwrap());
        let revision = store.audio_preferences().await.unwrap().revision;
        store
            .save_audio_preferences(&AudioPreferences {
                microphone_uid: Some("fixture-mic".into()),
                meeting_audio_sources: MeetingAudioSources::MicrophoneAndSystem,
                revision,
                ..Default::default()
            })
            .await
            .unwrap()
            .expect("preferences were saved");
        store
    });
    fs::write(root.join("health-fixture"), []).unwrap();
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap();
    let (events, launch) = prepare_desktop(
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
    let cx = TestAppContext::single();
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, owner) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(gpui::size(gpui::px(560.), gpui::px(420.)));
    menu_action(&cx, &events, Control::StartMeeting);
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    assert!(read(&cx).stop_meeting.is_none());
    assert!(!read(&cx).needs_attention());
    cx.update(|cx| assert_eq!(owner.read(cx).meeting_health()["elapsed_seconds"], 7201));
    let directory = fs::read_dir(root.join("captures"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let options: Value =
        serde_json::from_slice(&fs::read(directory.join("session.json")).unwrap()).unwrap();
    assert_eq!(options["duration"]["mode"], "user_stopped");
    assert_eq!(options.get("maximum_seconds"), Some(&Value::Null));

    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    fs::write(root.join("degrade"), []).unwrap();
    until(&cx, |state| {
        let health = cx.update(|cx| owner.read(cx).meeting_health());
        assert!(state.stop_meeting.is_none());
        health["microphone"]["terminal_code"] == "disconnected" && state.needs_attention()
    });
    let warnings = cx.update(|cx| capture_health::live_warnings(&owner.read(cx).meeting_health()));
    for message in [
        "Storage is running low",
        "file size limit",
        "Mac slept",
        "timing is unresolved",
        "Microphone disconnected",
        "Still receiving: System audio",
    ] {
        assert!(
            warnings.iter().any(|warning| warning.contains(message)),
            "{message}: {warnings:?}"
        );
    }

    cx.update(|cx| owner.update(cx, |view, cx| view.navigate(Area::Capture, cx)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("recording-health").is_some());
    assert!(visual.debug_bounds("saving-notice").is_none());
    fs::write(root.join("force-stop"), []).unwrap();
    until(&cx, |state| state.meeting == MeetingStatus::Saving);
    assert!(read(&cx).stop_meeting.is_some());
    // Saving explains itself and leaves no empty bordered health panel.
    cx.update(|cx| owner.update(cx, |_, cx| cx.notify()));
    visual.run_until_parked();
    assert!(visual.debug_bounds("saving-notice").is_some());
    assert!(visual.debug_bounds("recording-health").is_none());
    cx.update(|cx| {
        let view = owner.read(cx);
        assert_eq!(view.activity_count(), 1);
        assert_eq!(view.processing_summary(), None);
    });
    assert!(read(&cx).needs_attention());
    let finalizing =
        cx.update(|cx| capture_health::live_warnings(&owner.read(cx).meeting_health()));
    assert!(
        finalizing
            .iter()
            .any(|warning| warning.contains("storage ran low"))
    );
    fs::write(root.join("finish-save"), []).unwrap();
    until(&cx, |state| {
        state.meeting == MeetingStatus::Idle && state.capture_attention
    });
    let (id, warning) = cx.update(|cx| owner.read(cx).capture_setup.saved_warning.clone().unwrap());
    assert!(warning.contains("storage ran low"));
    let detail = runtime.block_on(store.detail(&id)).unwrap().unwrap();
    assert_eq!(
        detail.recording.metadata["capture"]["stop_reason"],
        "low_disk"
    );
    assert_eq!(
        detail.tracks.iter().filter(|track| track.available).count(),
        1
    );
    assert!(detail.tracks.iter().any(|track| track.available
        && track.kind == jesinia_domain::TrackKind::System
        && track.meeting_offset_ms().is_none()));
    let document = jesinia_presentation::Document::new(detail);
    let system = document
        .tracks
        .iter()
        .find(|track| track.available)
        .unwrap();
    assert_eq!(
        crate::library::audio_source_details(system),
        "0:01 · Timing unresolved"
    );
    for message in [
        "storage ran low",
        "Microphone audio is unavailable",
        "timing is unresolved",
    ] {
        assert!(
            document
                .capture_warnings
                .iter()
                .any(|warning| warning.contains(message))
        );
    }

    fs::remove_file(root.join("health-fixture")).unwrap();
    visual.simulate_visibility_change(WindowVisibility::Visible);
    cx.update(|cx| owner.update(cx, |view, cx| view.navigate(Area::Capture, cx)));
    until(&cx, |state| state.start_meeting.is_none());
    menu_action(&cx, &events, Control::StartMeeting);
    assert!(
        !read(&cx).capture_attention,
        "new request clears former warnings even during startup"
    );
    until(&cx, |state| state.meeting == MeetingStatus::Recording);
    assert!(!read(&cx).needs_attention());
    if cfg!(debug_assertions) {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let stop = visual.debug_bounds("activity-stop-meeting").unwrap();
        assert!(stop.bottom() <= gpui::px(420.));
        visual.simulate_click(stop.center(), gpui::Modifiers::none());
    } else {
        menu_action(&cx, &events, Control::StopMeeting);
    }
    until(&cx, |state| state.meeting == MeetingStatus::Idle);
    assert!(!read(&cx).capture_attention);
    let rows = runtime.block_on(store.list(None)).unwrap();
    let subsequent = rows.iter().find(|row| row.id != id).unwrap();
    let detail = runtime
        .block_on(store.detail(&subsequent.id))
        .unwrap()
        .unwrap();
    assert!(detail.recording.metadata["capture"]["stop_reason"].is_null());
    let microphone = &detail.tracks[0];
    assert_eq!(
        crate::library::audio_source_name(&detail.recording, microphone),
        "Saved synthetic microphone"
    );
    assert_eq!(crate::library::audio_source_details(microphone), "0:01");
    assert!(
        jesinia_presentation::Document::new(detail)
            .capture_warnings
            .is_empty()
    );

    fs::write(root.join("health-fixture"), []).unwrap();
    fs::write(root.join("no-audio"), []).unwrap();
    menu_action(&cx, &events, Control::StartMeeting);
    until(&cx, |state| {
        state.meeting == MeetingStatus::Failed && state.start_meeting.is_none()
    });
    cx.update(|cx| {
        let view = owner.read(cx);
        assert!(view.capture_setup.saved_warning.is_none());
        let error = view.capture_setup.recording_error.as_deref().unwrap();
        assert!(
            error.contains("no usable audio") && error.contains("low_disk"),
            "{error}"
        );
    });
    assert_eq!(runtime.block_on(store.list(None)).unwrap().len(), 2);

    // A change saved elsewhere stops the next start and replaces the cache.
    fs::remove_file(root.join("no-audio")).unwrap();
    let mut elsewhere = runtime.block_on(store.audio_preferences()).unwrap();
    elsewhere.microphone_uid = Some("changed-elsewhere".into());
    let latest = runtime
        .block_on(store.save_audio_preferences(&elsewhere))
        .unwrap()
        .unwrap();
    menu_action(&cx, &events, Control::StartMeeting);
    until(&cx, |_| {
        cx.update(|cx| {
            let view = owner.read(cx);
            view.capture_stop.is_none() && view.audio_preferences == latest
        })
    });
    cx.update(|cx| {
        let error = owner.read(cx).capture_setup.recording_error.clone();
        assert!(error.unwrap().contains("Recording settings changed"));
    });
    assert_eq!(runtime.block_on(store.list(None)).unwrap().len(), 2);
}

fn verified_model_fixture(root: &Path) {
    // Synthetic files only. Save-memory residency prevents a decoder load.
    let directory = root.join("models/whisper-base.en");
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        root.join("models/selection.json"),
        r#"{"asr":"whisper-base.en","diarization":"speakrs-community-1-cpu","dictation_residency":"save-memory"}"#,
    )
    .unwrap();
    let weight = directory.join("ggml-base.en.bin");
    fs::write(&weight, b"model fixture").unwrap();
    let metadata = weight.metadata().unwrap();
    let modified = metadata
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let catalog: serde_json::Value = serde_json::from_str(include_str!(
        "../../../infrastructure/src/model-checksums.json"
    ))
    .unwrap();
    let revision = jesinia_infrastructure::models::WHISPER_REV;
    fs::write(
        directory.join("installed.json"),
        serde_json::json!({
            "id":"whisper-base.en", "revision":revision,
            "files":catalog["whisper-base.en"]["sha256"], "bytes":metadata.len(),
            "installed_at":"fixture", "upstream":null
        })
        .to_string(),
    )
    .unwrap();
    fs::write(directory.join("verified.json"), serde_json::json!({
        "revision":revision,
        "files":{"ggml-base.en.bin":{"bytes":metadata.len(),"modified_unix_ns":modified.as_nanos().to_string()}}
    }).to_string()).unwrap();
}

#[test]
fn silent_startup_uses_prerequisites_and_acknowledged_listener_state() {
    use crate::startup::{listener_preferences, save_listener_preferences};
    use jesinia_application::settings::ListenerStartupPreferences;

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    // Opt-out wins even if the last explicit listener request was Enable.
    let mut saved = ListenerStartupPreferences {
        restore_listener: false,
        listener_requested: true,
    };
    save_listener_preferences(root, saved).unwrap();
    fs::create_dir(root.join("clipboard-recovery")).unwrap();

    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap();
    let (events, launch) = prepare_desktop(
        root.to_owned(),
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
    let cx = TestAppContext::single();
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    cx.run_until_parked();
    assert_eq!(read(&cx).dictation, DictationStatus::Off);
    assert!(!root.join("models").exists());

    let opt_in = |preferences| {
        save_listener_preferences(root, preferences).unwrap();
        cx.update(|cx| {
            let view = cx.global::<Desktop>().view.clone();
            view.update(cx, |view, _| {
                view.listener_preferences = listener_preferences(root).unwrap()
            });
        });
    };
    let restore = || {
        events.send(AppEvent::RestoreDictation).unwrap();
        cx.run_until_parked();
    };
    saved.restore_listener = true;
    saved.listener_requested = false;
    opt_in(saved);
    restore();
    assert_eq!(read(&cx).dictation, DictationStatus::Off);

    saved.listener_requested = true;
    opt_in(saved);
    restore();
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Failed && !activity.has_listener
    });
    assert!(!root.join("models").exists());
    verified_model_fixture(root);
    for marker in ["missing-mic", "revoked-microphone", "revoked-monitoring"] {
        fs::write(root.join(marker), []).unwrap();
        restore();
        until(&cx, |activity| {
            activity.dictation == DictationStatus::Failed && !activity.has_listener
        });
        assert!(!root.join("silent-listeners").exists(), "{marker}");
        assert_eq!(listener_preferences(root).unwrap(), saved);
        fs::remove_file(root.join(marker)).unwrap();
    }
    cx.update(|cx| {
        let view = cx.global::<Desktop>().view.clone();
        view.update(cx, |view, _| view.shortcuts.clear());
    });
    restore();
    assert_eq!(read(&cx).dictation, DictationStatus::Failed);
    assert!(!root.join("silent-listeners").exists());
    let store = SqliteStore::new(
        runtime
            .block_on(open_existing(&root.join("jesinia.db")))
            .unwrap(),
    );
    let bindings = runtime.block_on(store.shortcuts()).unwrap();
    cx.update(|cx| {
        let view = cx.global::<Desktop>().view.clone();
        view.update(cx, |view, _| view.shortcuts = bindings);
    });

    let hold = root.join("await-ready");
    let tap_revoked = root.join("revoke-before-tap");
    fs::write(&hold, []).unwrap();
    fs::write(&tap_revoked, []).unwrap();
    restore();
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Starting && root.join("silent-listeners").exists()
    });
    restore();
    assert_eq!(read(&cx).dictation, DictationStatus::Starting);
    assert_eq!(
        fs::read_to_string(root.join("silent-listeners")).unwrap(),
        "start\n"
    );
    fs::remove_file(&hold).unwrap();
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Failed && !activity.has_listener
    });
    fs::remove_file(tap_revoked).unwrap();

    restore();
    until(&cx, |activity| {
        activity.dictation == DictationStatus::Listening
    });
    assert_eq!(listener_preferences(root).unwrap(), saved);
    assert!(read(&cx).enable_dictation.is_some());
    window_action(&cx, Control::DisableDictation);
    until(&cx, |activity| activity.dictation == DictationStatus::Off);
    assert!(!listener_preferences(root).unwrap().listener_requested);
    restore();
    assert_eq!(read(&cx).dictation, DictationStatus::Off);
    assert_eq!(
        fs::read_to_string(root.join("silent-listeners")).unwrap(),
        "start\nstart\n"
    );
    for name in [
        "listeners",
        "meetings",
        "clipboard-calls",
        "captures",
        "models/model-access.lock",
    ] {
        assert!(
            !root.join(name).exists(),
            "unexpected startup side effect: {name}"
        );
    }
    assert!(
        !fs::read_dir(root)
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("hotkeys-"))
    );
    cx.update(|cx| {
        let view = cx.global::<Desktop>().view.clone();
        view.update(cx, |view, cx| {
            assert!(!view.show_status_details);
            view.recover_interrupted_paste(cx);
        });
    });
    until(&cx, |_| {
        cx.update(|cx| cx.global::<Desktop>().view.read(cx).status.as_str() == "Clipboard restored")
    });
    assert_eq!(
        fs::read_to_string(root.join("clipboard-calls")).unwrap(),
        "start\n"
    );
}

struct GatedSpeech {
    runs: mpsc::UnboundedSender<crate::ProcessingRun>,
    release: tokio::sync::Semaphore,
}

#[async_trait::async_trait]
impl crate::SpeechProcessing for GatedSpeech {
    async fn process(
        &self,
        _: &crate::RunProcessingInput,
        track: &crate::AudioTrack,
        run: &crate::ProcessingRun,
    ) -> Result<crate::EngineOutput, crate::CapabilityError> {
        self.runs.send(run.clone()).unwrap();
        self.release.acquire().await.unwrap().forget();
        Ok(crate::EngineOutput {
            segments: vec![crate::TranscriptSegment {
                id: format!("{}-fixture", run.id),
                recording_id: run.recording_id.clone(),
                run_id: run.id.clone(),
                track_id: Some(track.id.clone()),
                ordinal: 0,
                start_ms: Some(0),
                end_ms: Some(1000),
                text: "Synthetic meeting text".into(),
                speaker_claim: None,
                evidence: serde_json::json!({}),
            }],
            intervals: vec![],
            raw: serde_json::json!([]),
            metrics: serde_json::json!({}),
        })
    }
}

#[test]
fn meeting_worker_drains_across_hidden_capture_edit_cancel_resume_and_quit() {
    use crate::{DesktopCapture, Recording, library::RecordingTab};
    use jesinia_application::{
        LibraryQueries, jobs::ProcessingQueries, meeting::AutomaticMeetingEvent,
    };

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    verified_model_fixture(root);
    let db = root.join("jesinia.db");
    let pool = runtime.block_on(open_existing(&db)).unwrap();
    let store = runtime.block_on(async {
        let store = SqliteStore::new(pool.clone());
        let mut audio = store.audio_preferences().await.unwrap();
        audio.transcribe_meetings_after_stop = true;
        store.save_audio_preferences(&audio).await.unwrap().expect("preferences were saved");
        sqlx::query(
            "WITH RECURSIVE ids(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM ids WHERE n<31)
             INSERT INTO recordings (id, source_key, source_kind, source_title, created_at, metadata, original)
             SELECT 'unrelated-'||n, 'fixture:'||n, 'meeting', 'Unrelated fixture', '2020-01-01', '{}', '{}' FROM ids",
        ).execute(&pool).await.unwrap();
        store
    });
    let recordings = || {
        runtime
            .block_on(store.list(None))
            .unwrap()
            .into_iter()
            .filter(|row| !row.id.starts_with("unrelated-"))
            .collect::<Vec<_>>()
    };
    let poison_unrelated = |poison: bool| {
        runtime.block_on(async {
        // Any full Library or pending-plans read must decode this unrelated row.
        // The worker's pending discovery only uses the ID and valid JSON metadata.
        sqlx::query("UPDATE recordings SET source_title =
            CASE WHEN ? THEN CAST(X'FF' AS TEXT) ELSE 'Unrelated fixture' END WHERE id='unrelated-0'")
            .bind(poison).execute(&pool).await.unwrap();
        if poison {
            assert!(store.list(None).await.is_err(), "fixture must catch broad reads");
        }
    })
    };
    let run = |id: &str| runtime.block_on(store.run(id)).unwrap().unwrap();
    let (calls, mut started) = mpsc::unbounded_channel();
    let speech = Arc::new(GatedSpeech {
        runs: calls,
        release: tokio::sync::Semaphore::new(0),
    });
    let prepare = || {
        let reservation =
            jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
                .unwrap();
        prepare_desktop(
            root.to_owned(),
            runtime.clone(),
            reservation,
            #[cfg(feature = "performance")]
            None,
            #[cfg(not(feature = "performance"))]
            (),
            DesktopCapture {
                bridge: bridge.clone(),
                speech: Some(speech.clone()),
                voices: None,
            },
            None,
            true,
        )
        .unwrap()
    };
    let next_run =
        |cx: &TestAppContext, started: &mut mpsc::UnboundedReceiver<crate::ProcessingRun>| {
            let mut run = None;
            until(cx, |_| {
                run = started.try_recv().ok();
                run.is_some()
            });
            run.unwrap()
        };
    let (events, launch) = prepare();
    let cx = TestAppContext::single();
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, owner) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);

    window_action(&cx, Control::StartMeeting);
    until(&cx, |state| {
        state.meeting == MeetingStatus::Recording && state.stop_meeting.is_none()
    });
    window_action(&cx, Control::StopMeeting);
    let a = next_run(&cx, &mut started);
    until(&cx, |state| {
        state.meeting == MeetingStatus::Idle && state.start_meeting.is_none()
    });
    until(&cx, |_| {
        cx.update(|cx| {
            let view = owner.read(cx);
            view.detail
                .as_ref()
                .is_some_and(|d| d.recording.id == a.recording_id)
                && view.pending_jobs.iter().any(|r| r.id == a.id)
        })
    });
    // The first meeting is processing: the reader says so instead of offering
    // Transcribe, and the run and its worker count as one activity.
    cx.update(|cx| {
        owner.update(cx, |view, cx| {
            view.navigate(Area::Library, cx);
            view.recording_tab = RecordingTab::Transcript;
            cx.notify();
        })
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("reader-processing").is_some());
    cx.update(|cx| {
        let view = owner.read(cx);
        assert_eq!(view.activity_count(), 1);
        assert!(
            view.processing_summary()
                .unwrap()
                .starts_with("Processing ")
        );
        assert_eq!(view.recording_work(&a.recording_id).unwrap().runs.len(), 1);
    });

    visual.update(|window, cx| {
        owner.update(cx, |view, cx| {
            view.search.update(cx, |input, cx| {
                input.set_value("synthetic meeting text", window, cx)
            });
            view.reload(cx);
        });
    });
    until(&cx, |_| cx.update(|cx| owner.read(cx).records.is_empty()));
    poison_unrelated(true);

    assert!(!visual.simulate_close());
    cx.run_until_parked();
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    assert!(!visual.update(|window, _| window.is_visible()));
    menu_action(&cx, &events, Control::StartMeeting);
    until(&cx, |state| {
        state.meeting == MeetingStatus::Recording && state.stop_meeting.is_none()
    });
    assert_eq!(run(&a.id).status, "running");
    cx.update(|cx| assert_eq!(owner.read(cx).activity_count(), 2));

    // Keep A's title draft across both B's delayed save and A's terminal event.
    cx.update(|cx| {
        owner.update(cx, |view, cx| {
            view.editing_title = true;
            view.recording_tab = RecordingTab::Transcript;
            let _ = cx.update_window(window, |_, window, cx| {
                view.title.update(cx, |input, cx| {
                    input.set_value("Unsaved fixture title", window, cx)
                });
            });
        });
    });
    menu_action(&cx, &events, Control::StopMeeting);
    until(&cx, |state| {
        state.meeting == MeetingStatus::Idle && state.start_meeting.is_none()
    });
    until(&cx, |_| {
        cx.update(|cx| {
            owner
                .read(cx)
                .meeting_plans
                .iter()
                .any(|(row, _)| row.id != a.recording_id)
        })
    });
    let b = cx.update(|cx| {
        let view = owner.read(cx);
        assert!(view.last_error.is_none(), "{:?}", view.last_error);
        assert!(
            view.records.is_empty(),
            "a pending recording has no matching transcript"
        );
        view.meeting_plans
            .iter()
            .find(|(row, _)| row.id != a.recording_id)
            .unwrap()
            .0
            .clone()
    });
    assert_eq!(b.metadata["meeting_finalization"]["attempts"], 0);
    // B was saved while A holds the worker. It waits, counted once, with no run.
    until(&cx, |_| {
        cx.update(|cx| owner.read(cx).meeting_work.waiting.contains(&b.id))
    });
    cx.update(|cx| {
        owner.update(cx, |view, cx| {
            let work = view.recording_work(&b.id).unwrap();
            assert_eq!(work.stage, "Waiting to start");
            assert!(work.runs.is_empty());
            assert_eq!(view.activity_count(), 2);
            assert_eq!(
                view.processing_summary().as_deref(),
                Some("Processing 2 recordings")
            );
            view.navigate(Area::Jobs, cx);
        })
    });
    cx.simulate_window_visibility_change(window, WindowVisibility::Visible);
    visual.run_until_parked();
    assert!(visual.debug_bounds("meeting-waiting").is_some());
    cx.update(|cx| owner.update(cx, |view, cx| view.navigate(Area::Library, cx)));
    cx.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    cx.update(|cx| {
        owner.update(cx, |view, cx| {
            view.cancel_processing_run(
                a.id.clone(),
                a.recording_id.clone(),
                a.configuration["meeting_finalization_id"].clone(),
                cx,
            );
        })
    });
    until(&cx, |_| {
        run(&a.id).configuration["cancellation_requested_at"].is_string()
    });
    speech.release.add_permits(1);
    let b_run = next_run(&cx, &mut started);
    assert_eq!(b_run.recording_id, b.id);
    assert_eq!(run(&a.id).status, "interrupted");
    // Waiting becomes processing, and the cancelled run stops counting.
    until(&cx, |_| {
        cx.update(|cx| {
            let view = owner.read(cx);
            !view.meeting_work.waiting.contains(&b.id)
                && view.pending_jobs.iter().any(|run| run.id == b_run.id)
                && !view.pending_jobs.iter().any(|run| run.id == a.id)
                && !view.busy()
        })
    });
    cx.update(|cx| {
        let view = owner.read(cx);
        assert_eq!(view.recording_work(&b.id).unwrap().runs.len(), 1);
        assert_eq!(view.activity_count(), 1);
    });
    cx.update(|cx| {
        let view = owner.read(cx);
        assert!(view.editing_title);
        assert_eq!(
            view.title.read(cx).value().as_ref(),
            "Unsaved fixture title"
        );
        assert_eq!(view.detail.as_ref().unwrap().recording.id, a.recording_id);
    });

    poison_unrelated(false);
    let legacy_id = "unrelated-31";
    runtime.block_on(async {
        // A legacy failed plan exists only in SQLite until Processing is opened.
        let legacy_plan = serde_json::json!({
            "version": 1, "id": crate::new_id(), "recording_id": legacy_id,
            "model": "whisper-base.en", "model_revision": "fixture", "status": "failed",
            "track_ids": [], "completed": [], "failures": [], "attempts": 1,
            "updated_at": crate::now()
        });
        sqlx::query("UPDATE recordings SET metadata=json_object('meeting_finalization', json(?)) WHERE id=?")
            .bind(legacy_plan.to_string()).bind(legacy_id).execute(&pool).await.unwrap();
    });
    cx.update(|cx| owner.update(cx, |view, cx| view.navigate(Area::Jobs, cx)));
    let has_plan = |id: &str| {
        cx.update(|cx| {
            owner
                .read(cx)
                .meeting_plans
                .iter()
                .any(|(row, _)| row.id == id)
        })
    };
    until(&cx, |_| has_plan(legacy_id));
    assert!(has_plan(&b.id));
    poison_unrelated(true);
    cx.update(|cx| {
        owner.update(cx, |view, cx| {
            view.last_error = None;
            view.resume_meeting(a.recording_id.clone(), cx);
            // B is still running: A is queued, and each keeps its own status.
            assert_eq!(view.activity_count(), 2);
            assert_eq!(
                view.recording_work(&a.recording_id).unwrap().stage,
                "Waiting to start"
            );
            assert_eq!(
                view.processing_summary().as_deref(),
                Some("Processing 2 recordings")
            );
        })
    });
    speech.release.add_permits(1);
    let resumed = next_run(&cx, &mut started);
    assert_eq!(resumed.recording_id, a.recording_id);
    assert_ne!(resumed.id, a.id);
    until(&cx, |_| {
        cx.update(|cx| {
            let view = owner.read(cx);
            view.records.iter().any(|row| row.id == b.id)
                && view.meeting_plans.iter().all(|(row, _)| row.id != b.id)
        })
    });
    cx.update(|cx| {
        let view = owner.read(cx);
        assert!(view.last_error.is_none(), "{:?}", view.last_error);
        assert!(view.area == Area::Jobs);
    });
    assert!(has_plan(legacy_id));
    assert!(has_plan(&a.recording_id));

    cx.update(|cx| {
        owner.update(cx, |view, cx| {
            view.open_recording(a.recording_id.clone(), cx);
            view.recording_tab = RecordingTab::Audio;
        })
    });
    // Simulate a saved provider result and its separate desktop notification
    // while the unrelated row still makes a full Library reload fail.
    runtime.block_on(async {
        sqlx::query("UPDATE recordings SET generated_title='Fixture assistance title' WHERE id=?")
            .bind(&b.id)
            .execute(&pool)
            .await
            .unwrap();
    });
    cx.update(|cx| {
        owner.update(cx, |view, cx| {
            view.receive_automatic_assistance(AutomaticMeetingEvent::Finished(b.id.clone()), cx);
        })
    });
    until(&cx, |_| {
        cx.update(|cx| {
            let view = owner.read(cx);
            view.detail.is_some()
                && view.records.iter().any(|row| {
                    row.id == b.id
                        && row.generated_title.as_deref() == Some("Fixture assistance title")
                })
        })
    });
    cx.update(|cx| {
        let view = owner.read(cx);
        assert!(view.last_error.is_none(), "{:?}", view.last_error);
        assert!(view.area == Area::Library);
        assert!(view.recording_tab == RecordingTab::Audio);
        assert_eq!(view.detail.as_ref().unwrap().recording.id, a.recording_id);
    });
    poison_unrelated(false);
    runtime.block_on(async {
        sqlx::query("UPDATE recordings SET metadata=json_set(metadata, '$.meeting_finalization.dismissed_at', 'fixture') WHERE id=?")
            .bind(legacy_id).execute(&pool).await.unwrap();
    });
    cx.update(|cx| owner.update(cx, |view, cx| view.load_meeting_plans(cx)));
    until(&cx, |_| !has_plan(legacy_id));

    menu_action(&cx, &events, Control::StartMeeting);
    until(&cx, |state| {
        state.meeting == MeetingStatus::Recording && state.stop_meeting.is_none()
    });
    menu_action(&cx, &events, Control::Quit);
    cx.simulate_prompt_answer("Stop and Save");
    until(&cx, |state| {
        state.meeting == MeetingStatus::Idle && state.quit.is_some()
    });
    let c: Recording = recordings()
        .into_iter()
        .find(|recording| recording.id != a.recording_id && recording.id != b.id)
        .unwrap();
    assert_eq!(c.metadata["meeting_finalization"]["attempts"], 0);
    cx.update(|cx| {
        assert!(owner.read(cx).quit.phase == QuitPhase::Draining);
        assert!(owner.read(cx).meeting_work.open);
    });
    speech.release.add_permits(1);
    until(&cx, |_| {
        cx.update(|cx| owner.read(cx).quit.phase == QuitPhase::Exiting)
    });
    assert_eq!(run(&resumed.id).status, "completed");
    assert_eq!(run(&b_run.id).status, "completed");
    assert!(started.try_recv().is_err());
    assert_eq!(
        recordings()
            .into_iter()
            .find(|row| row.id == c.id)
            .unwrap()
            .metadata["meeting_finalization"]["attempts"],
        0
    );

    let (_, launch) = prepare();
    let reopened = TestAppContext::single();
    let _release_reopened = release_on_drop(&reopened);
    reopened.update(|cx| launch(cx, false));
    let c_run = next_run(&reopened, &mut started);
    assert_eq!(c_run.recording_id, c.id);
    speech.release.add_permits(1);
    until(&reopened, |_| {
        reopened.update(|cx| {
            let view = cx.global::<Desktop>().view.read(cx);
            !view.job_monitor_running
                && !view.heartbeat_running
                && view.meeting_work.active.is_none()
                && !view.busy()
        })
    });
    let window = reopened.update(|cx| cx.global::<Desktop>().window);
    reopened.simulate_window_visibility_change(window, WindowVisibility::Hidden);
    reopened.run_until_parked();
    let idle_ticks = reopened.update(|cx| cx.global::<Desktop>().view.read(cx).heartbeat_ticks);
    reopened.executor().advance_clock(Duration::from_secs(2));
    reopened.run_until_parked();
    reopened.update(|cx| {
        let view = cx.global::<Desktop>().view.read(cx);
        assert_eq!(view.heartbeat_ticks, idle_ticks);
        assert!(!view.job_monitor_running);
    });
    assert_eq!(run(&c_run.id).status, "completed");
    reopened.update(|cx| {
        let view = cx.global::<Desktop>().view.read(cx);
        assert_eq!(view.activity_count(), 0);
        assert_eq!(view.processing_summary(), None);
    });
    assert!(started.try_recv().is_err());
    assert!(!root.join("unexpected-assistance-dispatch").exists());
}

#[test]
fn desktop_transcript_preview_decisions_preserve_current_drafts_and_notes() {
    use crate::{
        AudioTrack, ImportBundle, Recording, TrackKind, library::RecordingTab,
        transcript_review::Decision,
    };
    use jesinia_application::{
        LibraryQueries, LibraryWrites, meeting_assistance::*, speakers::SpeakerWrites,
        transcripts::*,
    };
    use jesinia_domain::{
        corrections::{CorrectionEventState, SpeakerOverride},
        meeting_assistance::*,
    };
    use serde_json::{Value, json};

    struct NotesFixture;
    #[async_trait::async_trait]
    impl MeetingTextGeneration for NotesFixture {
        async fn check(&self, _: MeetingProvider) -> Result<Vec<String>, crate::CapabilityError> {
            Ok(vec![])
        }
        async fn generate(
            &self,
            _: &MeetingRoute,
            _: &str,
            data: &Value,
            _: &Value,
        ) -> Result<Value, crate::CapabilityError> {
            assert_eq!(data["transcript"].as_array().unwrap().len(), 1);
            assert_eq!(data["transcript"][0]["text"], "Corrected original");
            assert_eq!(data["transcript"][0]["speaker"], "Unknown speaker");
            Ok(json!({"summary":"Fixture notes","decisions":[],"action_items":[],"notes":[]}))
        }
    }

    use transcript_review_checks::{
        bounds, capture, click, close_actions, compact, context, current_matches_cli, open_actions,
        press,
    };

    const RECORDING: &str = "source-fixture";

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let bridge = helper(root);
    fixture_library(root, &runtime);
    verified_model_fixture(root);
    let store = runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        store
            .import(&ImportBundle {
                recording: Recording {
                    id: "source-fixture".into(),
                    source_key: "fixture:desktop".into(),
                    source_kind: "meeting".into(),
                    source_title: "Local fixture".into(),
                    title_override: Some("Fixture title override".into()),
                    generated_title: None,
                    created_at: "2026-01-01".into(),
                    duration_ms: Some(3000),
                    metadata: serde_json::json!({}),
                },
                tracks: vec![AudioTrack {
                    id: "track-fixture".into(),
                    recording_id: "source-fixture".into(),
                    kind: TrackKind::System,
                    path: root.join("synthetic.wav").display().to_string(),
                    start_offset_ms: Some(0),
                    sample_rate: Some(16000),
                    duration_ms: Some(3000),
                    available: true,
                    size_bytes: None,
                    modified_unix_ms: None,
                    provenance: serde_json::json!({}),
                }],
                segments: vec![],
                original: serde_json::json!({}),
                warnings: vec![],
            })
            .await
            .unwrap();
        store
    });
    let (calls, mut started) = mpsc::unbounded_channel();
    let speech = Arc::new(GatedSpeech {
        runs: calls,
        release: tokio::sync::Semaphore::new(2),
    });
    let prepare = || {
        let reservation =
            jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
                .unwrap();
        prepare_desktop(
            root.to_owned(),
            runtime.clone(),
            reservation,
            #[cfg(feature = "performance")]
            None,
            #[cfg(not(feature = "performance"))]
            (),
            crate::DesktopCapture {
                bridge: bridge.clone(),
                speech: Some(speech.clone()),
                voices: None,
            },
            None,
            true,
        )
        .unwrap()
        .1
    };
    let cx = context();
    let _release = release_on_drop(&cx);
    let launch = prepare();
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let owner = cx.global::<Desktop>();
        (owner.window, owner.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.open_recording("source-fixture".into(), cx)
        })
    });
    until(&cx, |_| cx.update(|cx| view.read(cx).detail.is_some()));
    let mut calls = vec![];
    for _ in 0..2 {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.selected_track = Some("track-fixture".into());
                view.process(false, false, cx);
            })
        });
        until(&cx, |_| {
            cx.update(|cx| {
                view.read(cx).detail.as_ref().is_some_and(|detail| {
                    detail.runs.len() == calls.len() + 1
                        && detail.runs.iter().all(|run| run.status == "completed")
                })
            })
        });
        let run = started.try_recv().unwrap();
        assert!(run.configuration[TRANSCRIPT_CANDIDATE_KEY]["candidate_id"].is_string());
        calls.push(run);
    }
    let detail = runtime
        .block_on(store.detail("source-fixture"))
        .unwrap()
        .unwrap();
    assert_eq!(detail.segments.len(), 1);
    assert_eq!(detail.segments[0].run_id, calls[0].id);
    assert!(detail.recording.generated_title.is_none());
    let candidate = runtime
        .block_on(store.transcript_candidate("source-fixture"))
        .unwrap()
        .unwrap();
    assert_eq!(candidate.state, CandidateState::Ready);
    assert_eq!(
        candidate.sources[0].run_id.as_deref(),
        Some(calls[1].id.as_str())
    );

    until(&cx, |_| {
        cx.update(|cx| {
            view.read(cx)
                .transcript_review
                .page_for_test()
                .is_some_and(|(_, state)| {
                    state
                        .preview
                        .as_ref()
                        .is_some_and(|preview| preview.candidate.id == candidate.id)
                })
        })
    });
    let original = detail.segments[0].id.clone();
    runtime.block_on(async {
        assert!(
            store
                .correct(
                    &crate::Correction {
                        id: "original-correction".into(),
                        segment_id: original.clone(),
                        profile_id: None,
                        replacement_text: Some("Corrected original".into()),
                        action: "unknown".into(),
                        created_at: jesinia_application::now(),
                        batch: None,
                    },
                    0,
                    None
                )
                .await
                .unwrap()
        );
        let store = Arc::new(store.clone());
        let library = Arc::new(jesinia_application::LibraryService::new(
            store.clone(),
            store.clone(),
            Arc::new(crate::MacParakeetArtifacts),
        ));
        let assistance = MeetingAssistanceService::new(
            library,
            store.clone(),
            store.clone(),
            store,
            Arc::new(NotesFixture),
            Arc::new(
                jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(
                    &root.join("jesinia.db"),
                ),
            ),
        );
        assistance
            .save_preferences(MeetingAssistancePreferences {
                authorized: true,
                route: Some(MeetingRoute {
                    provider: MeetingProvider::Codex,
                    model: String::new(),
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            !assistance
                .generate_notes(GenerateMeetingNotesInput {
                    recording_id: RECORDING.into(),
                    template_id: None,
                })
                .await
                .unwrap()
                .stale
        );
    });
    // A persisted correction stales A. The desktop should discover it after
    // source generation and still allow the exact old Preview to be discarded.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert!(view.transcript_review.has_preview());
            view.meeting_recording_changed(RECORDING.into(), cx);
            view.refresh_meeting_notes(RECORDING.into(), cx);
        })
    });
    let query = |ready: &dyn Fn(&crate::Workbench) -> bool| {
        until(&cx, |_| cx.update(|cx| ready(view.read(cx))));
    };
    query(&|view| {
        !view.busy()
            && view
                .transcript_review
                .page_for_test()
                .is_some_and(|(_, inspection)| {
                    inspection
                        .preview
                        .as_ref()
                        .is_some_and(|preview| preview.candidate.state == CandidateState::Stale)
                })
    });
    click(&mut visual, "preview-tab");
    query(&|view| {
        view.transcript_review.page_for_test().is_some()
            && view.recording_tab == RecordingTab::Preview
    });
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(
            view.proposed_transcript_decision(Decision::Accept)
                .is_none()
        );
        assert!(
            view.proposed_transcript_decision(Decision::Discard)
                .is_some()
        );
        assert!(!view.assistance.notes_for_test().unwrap().revisions[0].stale);
    });
    compact(&mut visual, &view, 560., false, 76.);
    capture(
        &mut visual,
        "01-blocked-preview-560x420-nav76",
        &["accept-preview", "discard-preview", "preview-tab"],
        Some(("preview-body", "preview-blocker-0")),
    );
    current_matches_cli(&mut visual, &view, root, RECORDING, false);
    click(&mut visual, "preview-tab");
    query(&|view| view.transcript_review.page_for_test().is_some());
    query(&|view| !view.busy() && !view.transcript_review.loading);
    availability_checks::hover_explains(&mut visual, "accept-preview", "reason:PreviewStale");
    click(&mut visual, "accept-preview");
    assert!(cx.update(|cx| view.read(cx).confirm_action.is_none()));
    click(&mut visual, "discard-preview");
    capture(
        &mut visual,
        "02-discard-confirmation-560x420-nav76",
        &["cancel-delete", "confirm-delete"],
        Some(("preview-body", "preview-blocker-0")),
    );
    let cancel_focused = visual.update(|window, cx| {
        view.read(cx)
            .transcript_review
            .confirmation_focus
            .is_focused(window)
    });
    assert!(cancel_focused, "the confirmation should focus Cancel first");
    visual.simulate_keystrokes("escape");
    assert!(cx.update(|cx| view.read(cx).confirm_action.is_none()));
    press(&mut visual, "enter");
    assert!(
        cx.update(|cx| view.read(cx).confirm_action.is_some()),
        "Escape should return focus to Discard"
    );
    press(&mut visual, "tab");
    press(&mut visual, "shift-tab");
    assert!(visual.update(|window, cx| {
        view.read(cx)
            .transcript_review
            .confirmation_focus
            .is_focused(window)
    }));
    press(&mut visual, "tab");
    press(&mut visual, "enter");
    query(&|view| {
        !view.busy()
            && view
                .transcript_review
                .page_for_test()
                .is_some_and(|(_, state)| state.preview.is_none())
            && view.recording_tab == RecordingTab::Transcript
    });

    current_matches_cli(&mut visual, &view, root, RECORDING, false);

    let stage = |name: &str, count: usize| {
        runtime.block_on(async {
            let revision = store
                .transcript_selection(RECORDING)
                .await
                .unwrap()
                .unwrap()
                .revision;
            let mut run = calls[1].clone();
            run.id = name.into();
            run.configuration
                .as_object_mut()
                .unwrap()
                .remove(TRANSCRIPT_CANDIDATE_KEY);
            let (owner, mut run) = store
                .create_and_start_candidate_run(
                    &CreateTranscriptCandidate {
                        recording_id: RECORDING.into(),
                        expected_revision: revision,
                        track_ids: vec!["track-fixture".into()],
                        model: run.model.clone(),
                        model_revision: run.model_revision.clone(),
                    },
                    &run,
                )
                .await
                .unwrap();
            run.status = "completed".into();
            run.completed_at = Some(jesinia_application::now());
            let segments = (0..count)
                .map(|ordinal| crate::TranscriptSegment {
                    id: format!("{name}-{ordinal}"),
                    recording_id: RECORDING.into(),
                    run_id: name.into(),
                    track_id: Some("track-fixture".into()),
                    ordinal,
                    start_ms: Some(ordinal as i64 * 20),
                    end_ms: Some(ordinal as i64 * 20 + 15),
                    text: if ordinal == 40 {
                        format!(
                            "{name} words {ordinal}. {}",
                            "This synthetic sentence wraps inside the transcript reader. "
                                .repeat(4)
                        )
                    } else {
                        format!("{name} words {ordinal}")
                    },
                    speaker_claim: None,
                    evidence: json!({}),
                })
                .collect::<Vec<_>>();
            assert_eq!(
                store
                    .finish_candidate_run(&owner, &run, &segments)
                    .await
                    .unwrap(),
                CandidateSettlement::Staged(CandidateState::Ready)
            );
            owner.candidate_id
        })
    };
    let b = stage("model-b", 1003);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.meeting_recording_changed(RECORDING.into(), cx)
        })
    });
    query(&|view| {
        view.transcript_review
            .page_for_test()
            .is_some_and(|(_, state)| state.preview.as_ref().is_some_and(|p| p.candidate.id == b))
    });
    click(&mut visual, "preview-tab");
    query(&|view| {
        view.transcript_review
            .page_for_test()
            .is_some_and(|(offset, state)| {
                let preview = state.preview.as_ref().unwrap();
                assert_eq!(preview.impact.segment_count, 1003);
                assert_eq!(
                    preview
                        .impact
                        .newly_unresolved_correction_targets
                        .as_slice(),
                    std::slice::from_ref(&original)
                );
                assert_eq!(preview.attempts[0].segments.len(), 40);
                offset == 0
            })
    });
    compact(&mut visual, &view, 560., true, 44.);
    capture(
        &mut visual,
        "03-ready-preview-560x420-nav44",
        &["accept-preview", "discard-preview", "next-preview"],
        Some(("preview-body", "preview-segment-0")),
    );
    compact(&mut visual, &view, 1000., false, 196.);
    capture(
        &mut visual,
        "04-ready-preview-1000x420-nav196",
        &["accept-preview", "discard-preview", "next-preview"],
        Some(("preview-body", "preview-segment-0")),
    );
    compact(&mut visual, &view, 560., false, 76.);
    current_matches_cli(&mut visual, &view, root, RECORDING, false);
    click(&mut visual, "preview-tab");
    query(&|view| view.transcript_review.page_for_test().is_some());
    query(&|view| !view.busy() && !view.transcript_review.loading);
    availability_checks::hover_explains(&mut visual, "previous-preview", "reason:FirstPage");
    assert!(!availability_checks::shown(
        &mut visual,
        "blocked:next-preview"
    ));
    header_checks::actions_hold_still(&mut visual);
    header_checks::play_button_is_outside_the_scrubber(&mut visual);
    header_checks::restore_waits_for_preview(&cx, &view, &mut visual);
    compact(&mut visual, &view, 560., false, 76.);
    // An enabled hint stays, and gives way to the reason while blocked.
    open_actions(&mut visual, "refresh-transcript-options");
    availability_checks::hover_explains(&mut visual, "refresh-transcript-options", "text-tooltip");
    let loading = |loading| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.transcript_review.loading = loading;
                cx.notify();
            })
        })
    };
    loading(true);
    availability_checks::hover_explains(
        &mut visual,
        "refresh-transcript-options",
        "reason:LoadingTranscript",
    );
    assert!(!availability_checks::shown(&mut visual, "text-tooltip"));
    close_actions(&mut visual);
    for control in ["accept-preview", "next-preview"] {
        availability_checks::hover_explains(&mut visual, control, "reason:LoadingTranscript");
        assert!(!availability_checks::shown(&mut visual, "text-tooltip"));
    }
    loading(false);
    assert!(!availability_checks::shown(
        &mut visual,
        "blocked:accept-preview"
    ));
    click(&mut visual, "next-preview");
    query(&|view| {
        view.transcript_review
            .page_for_test()
            .is_some_and(|(offset, state)| {
                offset == 40
                    && state.preview.as_ref().unwrap().attempts[0].segments[0].id == "model-b-40"
            })
    });
    click(&mut visual, "next-preview");
    query(&|view| {
        view.transcript_review
            .page_for_test()
            .is_some_and(|(offset, state)| {
                offset == 80 && state.preview.as_ref().unwrap().attempts[0].segments.len() == 40
            })
    });
    click(&mut visual, "previous-preview");
    query(&|view| {
        view.transcript_review
            .page_for_test()
            .is_some_and(|(offset, _)| offset == 40)
    });
    cx.update(|cx| view.update(cx, |view, cx| view.read_transcript_page(1000, cx)));
    query(&|view| {
        view.transcript_review
            .page_for_test()
            .is_some_and(|(offset, state)| {
                offset == 1000 && state.preview.as_ref().unwrap().attempts[0].segments.len() == 3
            })
    });
    availability_checks::hover_explains(&mut visual, "next-preview", "reason:LastPage");
    capture(
        &mut visual,
        "05-preview-tail-560x420-nav76",
        &["previous-preview", "next-preview"],
        Some(("preview-body", "preview-segment-1000")),
    );

    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.editing_title = true;
            let _ = cx.update_window(window, |_, window, cx| {
                view.title.update(cx, |input, cx| {
                    input.set_value("Unsaved title draft", window, cx)
                });
            });
            view.refresh_transcript_review(RECORDING, cx);
        })
    });
    query(&|view| view.transcript_review.page_for_test().is_some());
    click(&mut visual, "review-preview-edits");
    cx.update(|cx| {
        assert!(view.read(cx).transcript_review.retained.is_open());
        assert!(
            view.read(cx)
                .proposed_transcript_decision(Decision::Accept)
                .is_none()
        );
        assert_eq!(view.read(cx).title.read(cx).value(), "Unsaved title draft");
    });
    visual.simulate_keystrokes("cmd-f");
    assert!(visual.update(|window, cx| {
        let state = view.read(cx);
        !state.transcript_review.retained.is_open()
            && state
                .transcript_find
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }));
    visual.simulate_keystrokes("escape");
    cx.update(|cx| {
        assert!(
            view.read(cx).editing_title,
            "closing Find should preserve a draft"
        );
        assert_eq!(view.read(cx).title.read(cx).value(), "Unsaved title draft");
    });
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.editing_title = false;
            cx.notify();
        })
    });
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.editing_segment = Some(original.clone());
            view.edit_text.update(cx, |input, cx| {
                input.set_value("Unsaved segment draft", window, cx);
            });
            view.reset_reader_rows(false);
            cx.notify();
        })
    });
    click(&mut visual, "preview-tab");
    query(&|view| view.transcript_review.page_for_test().is_some());
    click(&mut visual, "review-preview-edits");
    visual.simulate_keystrokes("escape");
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(!view.transcript_review.retained.is_open());
        assert!(
            view.proposed_transcript_decision(Decision::Accept)
                .is_none()
        );
        assert_eq!(view.editing_segment.as_deref(), Some(original.as_str()));
        assert_eq!(view.edit_text.read(cx).value(), "Unsaved segment draft");
    });
    click(&mut visual, "current-transcript-tab");
    visual.simulate_keystrokes("escape");
    assert!(cx.update(|cx| view.read(cx).editing_segment.is_none()));
    click(&mut visual, "preview-tab");
    query(&|view| {
        !view.busy()
            && view
                .proposed_transcript_decision(Decision::Accept)
                .is_some()
    });
    click(&mut visual, "accept-preview");
    cx.update(|cx| {
        assert!(matches!(&view.read(cx).confirm_action, Some(crate::shell::ConfirmAction::Transcript(request))
            if request.confirmation().contains("One corrected segment")));
    });
    click(&mut visual, "review-confirmation-edits");
    cx.update(|cx| {
        let review = &view.read(cx).transcript_review.retained;
        assert!(review.is_open());
        assert!(
            review.history_for_test().is_none(),
            "opening the target list should leave event history unloaded"
        );
    });
    click(&mut visual, "retained-target-0");
    query(&|view| {
        view.transcript_review
            .retained
            .history_for_test()
            .is_some_and(|history| {
                history.segment_id == original
                    && history.original_text == "Synthetic meeting text"
                    && history.resolved.text.as_deref() == Some("Corrected original")
                    && history.resolved.speaker == Some(SpeakerOverride::Unknown)
                    && history.events[0].correction.action == "unknown"
            })
    });
    click(&mut visual, "close-retained-edits");
    click(&mut visual, "accept-preview");
    click(&mut visual, "confirm-delete");
    query(&|view| {
        !view.busy()
            && view
                .detail
                .as_ref()
                .is_some_and(|detail| detail.segments.len() == 1003)
            && view
                .assistance
                .notes_for_test()
                .is_some_and(|h| h.revisions[0].stale)
    });
    assert_eq!(
        runtime
            .block_on(store.detail(RECORDING))
            .unwrap()
            .unwrap()
            .segments[0]
            .run_id,
        "model-b"
    );

    current_matches_cli(&mut visual, &view, root, RECORDING, true);
    capture(
        &mut visual,
        "06-current-b-560x420-nav76",
        &["export-transcript", "current-transcript-tab"],
        Some(("current-reader-body", "current-segment-0")),
    );
    visual.update(|_, cx| view.update(cx, |view, _| view.show_reader_row(40)));
    capture(
        &mut visual,
        "07-current-b-row40-560x420-nav76",
        &["export-transcript", "current-transcript-tab"],
        Some(("current-reader-body", "current-segment-40")),
    );
    assert!(bounds(&mut visual, "current-segment-40").size.height > gpui::px(32.));
    let body = bounds(&mut visual, "current-reader-body");
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: body.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-780.))),
        ..Default::default()
    });
    query(&|view| view.reader_list.logical_scroll_top().item_ix > 40);
    capture(
        &mut visual,
        "07b-current-b-scrolled-560x420-nav76",
        &["export-transcript", "current-transcript-tab"],
        None,
    );

    runtime.block_on(async {
        store
            .create_profile(&crate::SpeakerProfile {
                id: "fixture-profile".into(),
                name: "Fixture speaker".into(),
                created_at: jesinia_application::now(),
            })
            .await
            .unwrap();
        for sequence in 0..67 {
            let action = match sequence {
                0 => "assign",
                66 => "undo",
                _ => "text",
            };
            assert!(
                store
                    .correct(
                        &crate::Correction {
                            id: format!("b-history-{sequence}"),
                            segment_id: "model-b-0".into(),
                            profile_id: Some("fixture-profile".into()),
                            action: action.into(),
                            replacement_text: (sequence > 0)
                                .then(|| format!("Retained revision {sequence}")),
                            created_at: jesinia_application::now(),
                            batch: None,
                        },
                        sequence,
                        None
                    )
                    .await
                    .unwrap()
            );
        }
        for (sequence, action) in ["text", "undo"].into_iter().enumerate() {
            assert!(
                store
                    .correct(
                        &crate::Correction {
                            id: format!("b-history-only-{sequence}"),
                            segment_id: "model-b-1".into(),
                            profile_id: None,
                            action: action.into(),
                            replacement_text: (sequence == 0).then(|| "Undone wording".into()),
                            created_at: jesinia_application::now(),
                            batch: None,
                        },
                        sequence,
                        None
                    )
                    .await
                    .unwrap()
            );
        }
        for index in 2..24 {
            assert!(
                store
                    .correct(
                        &crate::Correction {
                            id: format!("b-extra-{index}"),
                            segment_id: format!("model-b-{index}"),
                            profile_id: None,
                            action: "text".into(),
                            replacement_text: Some("Other saved edit".into()),
                            created_at: jesinia_application::now(),
                            batch: None,
                        },
                        0,
                        None
                    )
                    .await
                    .unwrap()
            );
        }
    });
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.meeting_recording_changed(RECORDING.into(), cx)
        })
    });
    query(&|view| {
        view.transcript_review
            .page_for_test()
            .is_some_and(|(_, state)| {
                state.current.applicable_correction_targets == 23
                    && state.original.newly_unresolved_correction_targets.len() == 23
                    && !state
                        .original
                        .newly_unresolved_correction_targets
                        .iter()
                        .any(|id| id == "model-b-1")
            })
    });
    open_actions(&mut visual, "review-restore-edits");
    click(&mut visual, "review-restore-edits");
    compact(&mut visual, &view, 560., true, 44.);
    capture(
        &mut visual,
        "08a-retained-targets-560x420-nav44",
        &["close-retained-edits", "retained-target-0"],
        Some(("retained-edits-body", "retained-target-0")),
    );
    click(&mut visual, "retained-target-0");
    query(&|view| {
        view.transcript_review
            .retained
            .history_for_test()
            .is_some_and(|history| {
                history.segment_id == "model-b-0"
                    && history.original_text == "model-b words 0"
                    && history.resolved.text.as_deref() == Some("Retained revision 64")
                    && history.speaker_name.as_deref() == Some("Fixture speaker")
                    && history.total_events == 67
                    && history.events.len() == 20
                    && history.events[0].effect == CorrectionEventState::Undo
                    && history.events[1].effect == CorrectionEventState::Undone
            })
    });
    compact(&mut visual, &view, 560., true, 44.);
    capture(
        &mut visual,
        "08-retained-history-560x420-nav44",
        &[
            "close-retained-edits",
            "retained-edit-list",
            "next-edit-events",
        ],
        Some(("retained-edits-body", "retained-original-text")),
    );
    let body = bounds(&mut visual, "retained-edits-body");
    let row = bounds(&mut visual, "retained-history-event-0");
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: body.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), body.top() - row.top())),
        ..Default::default()
    });
    capture(
        &mut visual,
        "08c-retained-events-scrolled-560x420-nav44",
        &["retained-edit-list", "next-edit-events"],
        Some(("retained-edits-body", "retained-history-event-0")),
    );
    assert!(visual.update(|window, cx| {
        view.read(cx)
            .transcript_review
            .review_close_focus
            .is_focused(window)
    }));
    press(&mut visual, "tab");
    press(&mut visual, "tab");
    press(&mut visual, "enter");
    query(&|view| {
        view.transcript_review
            .retained
            .history_for_test()
            .is_some_and(|history| {
                history.offset == 20 && history.events[0].correction.id == "b-history-46"
            })
    });
    // Queue a history page and reopen this same recording before the read can
    // land. The result must not bring back the closed review.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.read_retained_history("model-b-0".into(), 40, cx);
            view.open_recording(RECORDING.into(), cx);
        })
    });
    query(&|view| {
        !view.busy()
            && !view.transcript_review.retained.is_open()
            && view
                .proposed_transcript_decision(Decision::Restore)
                .is_some()
    });
    open_actions(&mut visual, "restore-original");
    click(&mut visual, "restore-original");
    capture(
        &mut visual,
        "09-restore-confirmation-560x420-nav44",
        &[
            "cancel-delete",
            "confirm-delete",
            "review-confirmation-edits",
        ],
        None,
    );
    press(&mut visual, "tab");
    press(&mut visual, "enter");
    query(&|view| {
        !view.busy()
            && view.detail.as_ref().is_some_and(|detail| {
                detail.segments.len() == 1
                    && detail.segments[0].id == original
                    && *detail.matching("Corrected original") == [0]
            })
            && view
                .assistance
                .notes_for_test()
                .is_some_and(|h| !h.revisions[0].stale)
    });

    current_matches_cli(&mut visual, &view, root, RECORDING, false);
    header_checks::actions_hold_still(&mut visual);
    compact(&mut visual, &view, 1240., false, 196.);
    let competing = stage("competing", 1);
    let before_competing = runtime
        .block_on(store.transcript_selection(RECORDING))
        .unwrap()
        .unwrap();
    cx.update(|cx| view.update(cx, |view, cx| view.refresh_transcript_review(RECORDING, cx)));
    query(&|view| {
        view.proposed_transcript_decision(Decision::Accept)
            .is_some()
    });
    click(&mut visual, "preview-tab");
    query(&|view| {
        view.proposed_transcript_decision(Decision::Accept)
            .is_some()
    });
    click(&mut visual, "accept-preview");
    runtime.block_on(async {
        let revision = store
            .transcript_selection(RECORDING)
            .await
            .unwrap()
            .unwrap()
            .revision;
        store
            .decide_candidate(&DecideCandidateInput {
                recording_id: RECORDING.into(),
                candidate_id: competing.clone(),
                expected_revision: revision,
                decision: CandidateDecision::Discard,
            })
            .await
            .unwrap();
    });
    let replacement = stage("another-client", 1);
    runtime.block_on(async {
        let store = Arc::new(store.clone());
        let decisions = TranscriptDecisionService::new(store.clone(), store.clone());
        assert_eq!(
            store
                .transcript_selection(RECORDING)
                .await
                .unwrap()
                .unwrap(),
            before_competing
        );
        assert!(matches!(
            decisions
                .retained_correction_history(RetainedCorrectionInput {
                    recording_id: RECORDING.into(),
                    segment_id: original.clone(),
                    selection: before_competing,
                    scope: RetainedCorrectionScope::BeforeAccept {
                        candidate_id: competing,
                    },
                    offset: 0,
                })
                .await,
            Err(ReadRetainedCorrectionError::SelectionChanged)
        ));
    });
    click(&mut visual, "confirm-delete");
    query(&|view| {
        view.transcript_review
            .feedback_for_test()
            .is_some_and(|message| message.contains("already decided"))
            && view
                .transcript_review
                .page_for_test()
                .is_some_and(|(_, state)| {
                    state
                        .preview
                        .as_ref()
                        .is_some_and(|preview| preview.candidate.id == replacement)
                })
    });
    assert_eq!(
        runtime
            .block_on(store.detail(RECORDING))
            .unwrap()
            .unwrap()
            .segments[0]
            .id,
        original
    );

    // A page read and confirmation from the previous visit cannot attach
    // to a reopened reader, even when the recording ID is the same.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let request = view.proposed_transcript_decision(Decision::Accept).unwrap();
            view.read_transcript_page(40, cx);
            view.open_recording(RECORDING.into(), cx);
            view.confirm_transcript_decision(request, cx);
        })
    });
    query(&|view| {
        !view.busy()
            && view.recording_tab == RecordingTab::Transcript
            && view
                .detail
                .as_ref()
                .is_some_and(|detail| detail.segments[0].id == original)
            && view
                .transcript_review
                .page_for_test()
                .is_some_and(|(offset, state)| {
                    offset == 0
                        && state
                            .preview
                            .as_ref()
                            .is_some_and(|preview| preview.candidate.id == replacement)
                })
    });
    click(&mut visual, "preview-tab");
    query(&|view| {
        view.proposed_transcript_decision(Decision::Accept)
            .is_some()
    });
    click(&mut visual, "accept-preview");
    runtime.block_on(async {
        assert!(
            store
                .correct(
                    &crate::Correction {
                        id: "other-client-correction".into(),
                        segment_id: original.clone(),
                        profile_id: None,
                        replacement_text: Some("Corrected original".into()),
                        action: "text".into(),
                        created_at: jesinia_application::now(),
                        batch: None,
                    },
                    1,
                    None
                )
                .await
                .unwrap()
        );
    });
    click(&mut visual, "confirm-delete");
    query(&|view| {
        view.transcript_review
            .feedback_for_test()
            .is_some_and(|message| message.contains("corrections changed"))
            && view
                .transcript_review
                .page_for_test()
                .is_some_and(|(_, state)| {
                    state.preview.as_ref().is_some_and(|preview| {
                        preview.candidate.id == replacement
                            && preview.candidate.state == CandidateState::Stale
                    })
                })
    });
    assert_eq!(
        runtime
            .block_on(store.detail(RECORDING))
            .unwrap()
            .unwrap()
            .segments[0]
            .id,
        original
    );

    let reopened = context();
    let _release_reopened = release_on_drop(&reopened);
    let launch = prepare();
    reopened.update(|cx| launch(cx, false));
    let (window, view) = reopened.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &reopened);
    reopened.update(|cx| view.update(cx, |view, cx| view.open_recording(RECORDING.into(), cx)));
    until(&reopened, |_| {
        reopened.update(|cx| {
            let view = view.read(cx);
            view.recording_tab == RecordingTab::Transcript
                && view
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.segments[0].id == original)
                && view
                    .transcript_review
                    .page_for_test()
                    .is_some_and(|(offset, state)| {
                        offset == 0
                            && state
                                .preview
                                .as_ref()
                                .is_some_and(|preview| preview.candidate.id == replacement)
                    })
        })
    });
    compact(&mut visual, &view, 560., false, 76.);
    click(&mut visual, "notes-tab");
    until(&reopened, |_| {
        reopened.update(|cx| view.read(cx).assistance.notes_for_test().is_some())
    });
    current_matches_cli(&mut visual, &view, root, RECORDING, false);
    open_actions(&mut visual, "review-retained-edits");
    click(&mut visual, "review-retained-edits");
    capture(
        &mut visual,
        "10-retained-targets-after-reopen-560x420-nav76",
        &[
            "close-retained-edits",
            "next-edit-targets",
            "retained-target-1",
        ],
        Some(("retained-edits-body", "retained-target-1")),
    );
    click(&mut visual, "retained-target-1");
    until(&reopened, |_| {
        reopened.update(|cx| {
            view.read(cx)
                .transcript_review
                .retained
                .history_for_test()
                .is_some_and(|history| {
                    history.segment_id == "model-b-1"
                        && history.resolved.text.is_none()
                        && history.resolved.speaker.is_none()
                        && history.events[0].effect == CorrectionEventState::Undo
                        && history.events[1].effect == CorrectionEventState::Undone
                })
        })
    });
    click(&mut visual, "retained-edit-list");
    click(&mut visual, "next-edit-targets");
    let expected = reopened.update(|cx| {
        view.read(cx)
            .transcript_review
            .page_for_test()
            .unwrap()
            .1
            .retained_correction_targets[20]
            .clone()
    });
    click(&mut visual, "retained-target-20");
    until(&reopened, |_| {
        reopened.update(|cx| {
            view.read(cx)
                .transcript_review
                .retained
                .history_for_test()
                .is_some_and(|history| history.segment_id == expected && history.total_events == 1)
        })
    });
    let current = runtime.block_on(store.detail(RECORDING)).unwrap().unwrap();
    assert_eq!(current.segments[0].id, original);
    assert!(!root.join("unexpected-assistance-dispatch").exists());
}

#[path = "../../../../scripts/fixtures/recording_audio.rs"]
pub(crate) mod recording_audio_fixture;

/// While the audio panel works, each control keeps its place, says why and
/// ignores clicks. The busy state is set directly, so nothing is running.
#[track_caller]
fn check_audio_busy(
    cx: &TestAppContext,
    view: &gpui::Entity<Workbench>,
    visual: &mut VisualTestContext,
    controls: &[(&'static str, &'static str)],
) {
    use availability_checks::{hover_explains, shown};
    use transcript_review_checks::{bounds, click};

    let busy = |busy: bool| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.recording_audio.set_busy(busy);
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    let idle: Vec<_> = controls
        .iter()
        .map(|(control, _)| bounds(visual, control))
        .collect();
    busy(true);
    for ((control, blocked), idle) in controls.iter().zip(idle) {
        assert_eq!(bounds(visual, control), idle, "{control}");
        assert!(shown(visual, blocked), "{control}");
        hover_explains(visual, control, "reason:RecordingAudioBusy");
        click(visual, control);
    }
    cx.run_until_parked();
    assert!(cx.update(|cx| !view.read(cx).busy()), "nothing started");
    busy(false);
    for (control, blocked) in controls {
        assert!(!shown(visual, blocked), "{control}");
    }
}

#[test]
fn desktop_meeting_and_dictation_audio_controls_keep_transcripts_and_recover_after_reopen() {
    use crate::recording_audio;
    use availability_checks::{hover_explains, shown};
    use jesinia_application::{
        LibraryQueries, storage::content::audio_workflow::RecordingAudioReview,
    };
    use recording_audio_fixture::{WORDS, seed, stop_after_first_move};
    use transcript_review_checks::{click, compact, context, open_actions, press};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let bridge = helper(&root);
    verified_model_fixture(&root);
    let (store, meeting, dictation) = runtime.block_on(async {
        let database = root.join("jesinia.db");
        create_empty(&database).await.unwrap();
        let pool = open_existing(&database).await.unwrap();
        let legacy = sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(
                sqlx::migrate!("../database/migrations")
                    .iter()
                    .filter(|migration| migration.version <= 27)
                    .cloned()
                    .collect(),
            ),
            ..sqlx::migrate::Migrator::DEFAULT
        };
        legacy.run(&pool).await.unwrap();
        let store = Arc::new(SqliteStore::new(pool.clone()));
        let meeting = seed(&store, &root, "meeting", false, None).await;
        let dictation = seed(&store, &root, "dictation", false, None).await;
        let service = recording_audio::service(&store, &root, &database);
        let RecordingAudioReview::Reviewed(review) = service
            .review(&dictation.recording, chrono::Utc::now().timestamp_millis())
            .await
            .unwrap()
        else {
            panic!("dictation fixture should qualify")
        };
        stop_after_first_move(store.clone(), &root, &review.selection).await;
        drop(service);
        drop(store);
        pool.close().await;
        assert!(matches!(
            jesinia_database::library_schema(&database).await.unwrap(),
            jesinia_database::LibrarySchema::NeedsMigration
        ));
        migrate(&database).await.unwrap();
        let store = Arc::new(SqliteStore::new(open_existing(&database).await.unwrap()));
        // Set up for dictation, so the history isn't below the setup steps.
        store
            .save_audio_preferences(&AudioPreferences {
                microphone_uid: Some("fixture-mic".into()),
                ..Default::default()
            })
            .await
            .unwrap()
            .expect("preferences were saved");
        store
            .replace_shortcuts(&[Shortcut {
                id: "fixture".into(),
                key: "right_ctrl".into(),
                enabled: true,
                modifiers: vec![],
            }])
            .await
            .unwrap();
        (store, meeting, dictation)
    });
    let prepare = || {
        let reservation =
            jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
                .unwrap();
        prepare_desktop(
            root.clone(),
            runtime.clone(),
            reservation,
            #[cfg(feature = "performance")]
            None,
            #[cfg(not(feature = "performance"))]
            (),
            crate::DesktopCapture {
                bridge: bridge.clone(),
                speech: None,
                voices: None,
            },
            None,
            true,
        )
        .unwrap()
        .1
    };
    let cx = context();
    let _release = release_on_drop(&cx);
    let launch = prepare();
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.open_recording(meeting.recording.clone(), cx)
        })
    });
    until(&cx, |_| {
        cx.update(|cx| view.read(cx).detail.is_some() && !view.read(cx).busy())
    });
    compact(&mut visual, &view, 560., false, 76.);
    open_actions(&mut visual, "recording-audio-actions");
    click(&mut visual, "recording-audio-actions");
    wait();
    check_audio_busy(
        &cx,
        &view,
        &mut visual,
        &[
            ("protect-recording-audio", "blocked:protect-recording-audio"),
            ("review-recording-audio", "blocked:review-recording-audio"),
            (
                "open-transcript-deletion",
                "blocked:open-transcript-deletion",
            ),
            ("open-recording-deletion", "blocked:open-recording-deletion"),
            ("refresh-recording-audio", "blocked:refresh-recording-audio"),
        ],
    );
    assert!(!shown(&mut visual, "review-transcript-deletion"));
    click(&mut visual, "protect-recording-audio");
    wait();

    let service = recording_audio::service(&store, &root, &root.join("jesinia.db"));
    assert!(
        runtime
            .block_on(service.status(&meeting.recording))
            .unwrap()
            .protection
            .keep_indefinitely
    );
    click(&mut visual, "protect-recording-audio");
    wait();
    click(&mut visual, "review-recording-audio");
    wait();
    // Deleting waits for the open review.
    for control in ["open-transcript-deletion", "open-recording-deletion"] {
        hover_explains(&mut visual, control, "reason:AudioReviewOpen");
        click(&mut visual, control);
        cx.run_until_parked();
        assert!(!shown(&mut visual, "review-transcript-deletion"));
    }
    check_audio_busy(
        &cx,
        &view,
        &mut visual,
        &[
            (
                "cancel-recording-audio-review",
                "blocked:cancel-recording-audio-review",
            ),
            ("confirm-recording-audio", "blocked:confirm-recording-audio"),
        ],
    );
    assert!(meeting.files[0].is_file());
    click(&mut visual, "cancel-recording-audio-review");
    wait();
    assert!(meeting.files[0].is_file());
    assert!(!shown(&mut visual, "blocked:open-transcript-deletion"));

    // A review blocked by real playback use is closed by Refresh.
    std::fs::create_dir_all(root.join("playback")).unwrap();
    let playback = std::fs::File::create(root.join("playback/.source-use.lock")).unwrap();
    playback.lock_shared().unwrap();
    click(&mut visual, "review-recording-audio");
    wait();
    hover_explains(
        &mut visual,
        "open-recording-deletion",
        "reason:AudioReviewBlocked",
    );
    drop(playback);
    click(&mut visual, "refresh-recording-audio");
    wait();
    assert!(!shown(&mut visual, "blocked:open-recording-deletion"));
    click(&mut visual, "review-recording-audio");
    wait();
    click(&mut visual, "confirm-recording-audio");
    wait();
    assert!(!meeting.files[0].exists());
    until(&cx, |_| {
        cx.update(|cx| {
            view.read(cx)
                .detail
                .as_ref()
                .is_some_and(|detail| detail.tracks[0].intentional_removal_plan_id().is_some())
                && !view.read(cx).busy()
        })
    });

    press(&mut visual, "escape");
    assert!(!cx.update(|cx| view.read(cx).recording_audio.is_open()));
    hover_explains(&mut visual, "play-conversation", "reason:AudioRemoved");
    cx.update(|cx| view.update(cx, |view, cx| view.navigate(Area::Dictation, cx)));
    until(&cx, |_| {
        cx.update(|cx| view.read(cx).dictations.len() == 1 && !view.read(cx).busy())
    });
    click(&mut visual, "dictation-audio-actions-0");
    wait();
    check_audio_busy(
        &cx,
        &view,
        &mut visual,
        &[
            ("restore-recording-audio", "blocked:restore-recording-audio"),
            ("resume-recording-audio", "blocked:resume-recording-audio"),
        ],
    );
    click(&mut visual, "resume-recording-audio");
    wait();

    let reopened = context();
    let _release_reopened = release_on_drop(&reopened);
    let launch = prepare();
    reopened.update(|cx| launch(cx, false));
    let (window, view) = reopened.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &reopened);
    reopened.update(|cx| {
        view.update(cx, |view, cx| {
            view.open_recording(dictation.recording.clone(), cx)
        })
    });
    until(&reopened, |_| {
        reopened.update(|cx| {
            view.read(cx).detail.as_ref().is_some_and(|detail| {
                detail.segments[0].text.contains(WORDS)
                    && detail.tracks[0].intentional_removal_plan_id().is_some()
            }) && !view.read(cx).busy()
        })
    });
    compact(&mut visual, &view, 560., true, 44.);
    open_actions(&mut visual, "recording-audio-actions");
    click(&mut visual, "recording-audio-actions");
    until(&reopened, |_| reopened.update(|cx| !view.read(cx).busy()));
    let status = runtime
        .block_on(service.status(&dictation.recording))
        .unwrap();
    assert_eq!(status.operation.unwrap().verified_unlinks, 1);
    let detail = runtime
        .block_on(store.detail(&meeting.recording))
        .unwrap()
        .unwrap();
    assert!(detail.segments[0].text.contains(WORDS));
    assert_eq!(
        detail.recording.title_override.as_deref(),
        Some("Saved meeting title")
    );
}

#[path = "../../../../scripts/fixtures/conversation_playback.rs"]
mod conversation_playback_fixture;

#[test]
fn desktop_imports_and_follows_conversation_until_manual_scroll_and_stop() {
    use conversation_playback_fixture::{legacy_db, load_native, native_folder, sink};
    use transcript_review_checks::{bounds, click, compact, context};

    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(&root, &runtime);
    let source = legacy_db(&root.join("legacy-source"));
    let before = fs::read(&source).unwrap();
    let native = native_folder(&root, 6500, 150, 6500, 58);
    let bridge = sink(&root);
    let gate = root.join("playback-gate");
    let grant = |frames: u64| {
        let next = root.join("new-gate");
        fs::write(&next, frames.to_string()).unwrap();
        fs::rename(next, &gate).unwrap();
    };
    grant(187_200);
    runtime.block_on(async {
        let store = SqliteStore::new(open_existing(&root.join("jesinia.db")).await.unwrap());
        assert!(load_native(&store, &native).await);
    });
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
            .unwrap();
    let launch = prepare_desktop(
        root.clone(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        crate::DesktopCapture {
            bridge,
            speech: None,
            voices: None,
        },
        None,
        true,
    )
    .unwrap()
    .1;
    let cx = context();
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    let query = |ready: &dyn Fn(&crate::Workbench) -> bool| {
        until(&cx, |_| cx.update(|cx| ready(view.read(cx))));
    };
    cx.update(|cx| view.update(cx, |view, cx| view.import_macparakeet_database(source, cx)));
    query(&|view| {
        view.records
            .iter()
            .any(|recording| recording.source_title == "text-id-is-16xxx")
            && !view.busy()
    });
    assert_eq!(
        fs::read(root.join("legacy-source/foreign.sqlite")).unwrap(),
        before
    );

    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.open_recording(native.recording.clone(), cx)
        })
    });
    query(&|view| {
        view.detail
            .as_ref()
            .is_some_and(|detail| detail.segments.len() == 58)
    });
    compact(&mut visual, &view, 560., false, 76.);
    click(&mut visual, "play-conversation");
    query(&|view| view.conversation.progress.position_ms >= 3900);
    let shows = |view: &crate::Workbench, row: usize| {
        let viewport = view.reader_list.viewport_bounds();
        view.reader_list.bounds_for_item(row).is_some_and(|bounds| {
            bounds.top() < viewport.bottom() && bounds.bottom() > viewport.top()
        })
    };
    grant(192_000);
    query(&|view| view.conversation.active_row == Some(40) && shows(view, 40));
    let body = bounds(&mut visual, "current-reader-body");
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: body.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(gpui::px(0.), gpui::px(-170.))),
        ..Default::default()
    });
    query(&|view| !view.conversation.following());
    cx.update(|cx| view.update(cx, |view, _| view.show_reader_row(0)));
    grant(244_000);
    query(&|view| view.conversation.progress.position_ms >= 5000);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        cx.update(|cx| view.read(cx).reader_list.logical_scroll_top().item_ix),
        0
    );
    click(&mut visual, "playback-follow");
    query(&|view| {
        view.conversation.following()
            && view
                .conversation
                .active_row
                .is_some_and(|row| row > 40 && shows(view, row))
    });

    // Follow reaches the reader beside the list after wide Library navigation,
    // and leaves a narrow window's hidden reader alone.
    for (width, navigation, follows) in [(1240., 196., true), (560., 76., false)] {
        compact(&mut visual, &view, width, false, navigation);
        cx.update(|cx| view.update(cx, |view, cx| view.navigate(Area::Library, cx)));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.show_reader_row(0);
                view.reveal_playing_row();
                cx.notify();
            })
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            cx.update(|cx| view.read(cx).reader_list.logical_scroll_top().item_ix > 0),
            follows,
            "{width}"
        );
    }
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.library_list_only = false;
            cx.notify();
        })
    });

    grant(4096);
    let slider = bounds(&mut visual, "conversation-seek");
    visual.simulate_click(
        gpui::point(slider.left() + slider.size.width * 0.82, slider.center().y),
        gpui::Modifiers::none(),
    );
    query(&|view| view.conversation.running && view.conversation.progress.position_ms > 5300);
    // Pause retains the seek, and Play resumes from that position.
    click(&mut visual, "play-conversation");
    query(&|view| !view.conversation.running && !view.busy());
    let retained = cx.update(|cx| view.read(cx).conversation.seek.read(cx).value().end());
    assert!(
        retained > 750.,
        "the seek should keep the paused position: {retained}"
    );
    click(&mut visual, "play-conversation");
    query(&|view| view.conversation.running && view.conversation.progress.position_ms > 5000);

    cx.update(|cx| view.update(cx, |view, cx| view.navigate(Area::Dictation, cx)));
    click(&mut visual, "stop-playback");
    query(&|view| !view.conversation.running && !view.busy());
    runtime.block_on(async {
        use jesinia_application::storage::content::preview::{
            ContentActivityInspection, ContentActivityState,
        };
        use jesinia_infrastructure::storage::LocalContentActivity;
        let activity = LocalContentActivity {
            root: root.clone(),
            database: root.join("jesinia.db"),
        };
        tokio::time::timeout(Duration::from_secs(4), async {
            while activity
                .observe_content_activity(&[], true)
                .await
                .unwrap()
                .playback
                != ContentActivityState::Idle
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    });
    let playback_files = fs::read_dir(root.join("playback"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert!(
        playback_files
            .iter()
            .all(|name| name.to_string_lossy().ends_with(".lock"))
    );
}

#[test]
fn desktop_delete_recording_and_transcript_for_meeting_and_dictation() {
    use availability_checks::shown;
    use jesinia_application::{LibraryQueries, dictation::DictationQueries};
    use recording_audio_fixture::{WORDS, seed};
    use transcript_review_checks::{click, compact, context, open_actions};

    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fs::write(root.join("capture.lock"), []).unwrap();
    let bridge = helper(&root);
    let (store, meeting, dictation) = runtime.block_on(async {
        let database = root.join("jesinia.db");
        create_empty(&database).await.unwrap();
        let pool = open_existing(&database).await.unwrap();
        let old = sqlx::migrate::Migrator {
            migrations: std::borrow::Cow::Owned(
                sqlx::migrate!("../database/migrations")
                    .iter()
                    .filter(|migration| migration.version <= 26)
                    .cloned()
                    .collect(),
            ),
            ..sqlx::migrate::Migrator::DEFAULT
        };
        old.run(&pool).await.unwrap();
        let store = SqliteStore::new(pool.clone());
        let meeting = seed(&store, &root, "meeting", false, None).await;
        let dictation = seed(&store, &root, "dictation", false, None).await;
        drop(store);
        pool.close().await;
        migrate(&database).await.unwrap();
        let store = SqliteStore::new(open_existing(&database).await.unwrap());
        (store, meeting, dictation)
    });
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, &root)
            .unwrap();
    let launch = prepare_desktop(
        root.clone(),
        runtime.clone(),
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        crate::DesktopCapture {
            bridge,
            speech: None,
            voices: None,
        },
        None,
        true,
    )
    .unwrap()
    .1;
    let cx = context();
    let _release = release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let mut visual = VisualTestContext::from_window(window, &cx);
    let wait = || until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.open_recording(meeting.recording.clone(), cx)
        })
    });
    until(&cx, |_| {
        cx.update(|cx| view.read(cx).detail.is_some() && !view.read(cx).busy())
    });
    compact(&mut visual, &view, 560., false, 76.);
    open_actions(&mut visual, "recording-audio-actions");
    click(&mut visual, "recording-audio-actions");
    wait();
    click(&mut visual, "open-transcript-deletion");
    wait();
    check_audio_busy(
        &cx,
        &view,
        &mut visual,
        &[(
            "review-transcript-deletion",
            "blocked:review-transcript-deletion",
        )],
    );
    click(&mut visual, "review-transcript-deletion");
    wait();
    check_audio_busy(
        &cx,
        &view,
        &mut visual,
        &[
            (
                "confirm-transcript-deletion",
                "blocked:confirm-transcript-deletion",
            ),
            (
                "cancel-transcript-deletion",
                "blocked:cancel-transcript-deletion",
            ),
        ],
    );
    click(&mut visual, "cancel-transcript-deletion");
    wait();
    let detail = runtime
        .block_on(store.detail(&meeting.recording))
        .unwrap()
        .unwrap();
    assert!(detail.segments[0].text.contains(WORDS));
    click(&mut visual, "review-transcript-deletion");
    wait();
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    let detail = runtime
        .block_on(store.detail(&meeting.recording))
        .unwrap()
        .unwrap();
    assert!(detail.segments.is_empty());
    assert_eq!(
        detail.recording.title_override.as_deref(),
        Some("Saved meeting title")
    );
    assert!(meeting.files[0].exists());
    click(&mut visual, "close-transcript-deletion");
    open_actions(&mut visual, "recording-audio-actions");
    click(&mut visual, "recording-audio-actions");
    wait();
    click(&mut visual, "open-recording-deletion");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    click(&mut visual, "cancel-transcript-deletion");
    wait();
    assert!(meeting.files[0].exists());
    open_actions(&mut visual, "delete-recording");
    click(&mut visual, "delete-recording");
    wait();
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(
        runtime
            .block_on(store.detail(&meeting.recording))
            .unwrap()
            .is_none()
    );
    assert!(!meeting.files[0].exists());

    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.open_recording(dictation.recording.clone(), cx);
        })
    });
    until(&cx, |_| {
        cx.update(|cx| {
            view.read(cx)
                .detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == dictation.recording)
                && !view.read(cx).busy()
        })
    });
    open_actions(&mut visual, "recording-audio-actions");
    click(&mut visual, "recording-audio-actions");
    wait();
    click(&mut visual, "open-transcript-deletion");
    wait();
    click(&mut visual, "review-transcript-deletion");
    wait();
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    let detail = runtime
        .block_on(store.detail(&dictation.recording))
        .unwrap()
        .unwrap();
    assert!(detail.segments.is_empty());
    assert!(dictation.files[0].exists());
    let receipts = runtime.block_on(store.dictations()).unwrap();
    assert!(
        receipts
            .iter()
            .any(|receipt| receipt.recording_id == dictation.recording
                && receipt.raw.is_empty()
                && receipt.status == "transcript_deleted")
    );
    click(&mut visual, "close-transcript-deletion");
    open_actions(&mut visual, "recording-audio-actions");
    click(&mut visual, "recording-audio-actions");
    wait();
    click(&mut visual, "open-recording-deletion");
    wait();
    assert!(shown(&mut visual, "confirm-transcript-deletion"));
    click(&mut visual, "confirm-transcript-deletion");
    wait();
    assert!(
        runtime
            .block_on(store.detail(&dictation.recording))
            .unwrap()
            .is_none()
    );
    assert!(!dictation.files[0].exists());
    assert!(runtime.block_on(store.dictations()).unwrap().is_empty());
}
