use async_trait::async_trait;
use jesinia_application::{capture::*, *};
use jesinia_domain::*;
use serde_json::{Value, json};
use std::{
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::Instant,
};

mod recovery;
pub use recovery::{
    CaptureDiscoveryPriority, LocalCaptureSourceInspection, LocalRecordingFolders,
    LocalTranscriptSnapshots,
};
pub(crate) use recovery::{inspect_exact_capture, maintenance_capture_available};

struct CaptureWatchdog {
    started: Instant,
    finite_deadline: Option<Instant>,
    heartbeat: Option<Instant>,
    stopping: Option<Instant>,
}

impl CaptureWatchdog {
    fn new(duration: CaptureDuration, now: Instant) -> Self {
        Self {
            started: now,
            finite_deadline: duration
                .maximum_seconds()
                .map(|seconds| now + Duration::from_secs(seconds + 20)),
            heartbeat: None,
            stopping: None,
        }
    }

    fn event(&mut self, event: &str, now: Instant) {
        match event {
            "capture_started" => self.heartbeat = Some(now),
            "health" if self.heartbeat.is_some() => self.heartbeat = Some(now),
            "capture_finalizing" | "completed" => self.stop(now),
            _ => {}
        }
    }

    fn stop(&mut self, now: Instant) {
        self.stopping.get_or_insert(now);
    }

    fn expired(&self, now: Instant) -> Option<CaptureStopReason> {
        if let Some(stopping) = self.stopping {
            return (now.saturating_duration_since(stopping) >= Duration::from_secs(10))
                .then_some(CaptureStopReason::StopTimeout);
        }
        if let Some(heartbeat) = self.heartbeat {
            if now.saturating_duration_since(heartbeat) >= Duration::from_secs(10) {
                return Some(CaptureStopReason::HeartbeatTimeout);
            }
        } else if now.saturating_duration_since(self.started) >= Duration::from_secs(20) {
            return Some(CaptureStopReason::StartupTimeout);
        }
        self.finite_deadline
            .filter(|deadline| now >= *deadline)
            .map(|_| CaptureStopReason::StopTimeout)
    }
}

async fn write_controller_stop(directory: &std::path::Path, reason: CaptureStopReason) {
    // There may already be too little space for a recovery receipt. Preserve
    // the original error and the audio in that case.
    let path = directory.join("controller-stop.json");
    if let Ok(mut file) = tokio::fs::File::create(path).await
        && let Ok(data) = serde_json::to_vec(&json!({"stop_reason": reason}))
        && file.write_all(&data).await.is_ok()
    {
        let _ = file.sync_all().await;
    }
}

fn capture_failure(status: std::process::ExitStatus, microphone: bool) -> &'static str {
    // An abort may come from TCC before the bridge can emit an event. The
    // signal alone cannot distinguish a privacy violation from another crash.
    if microphone && status.signal() == Some(libc::SIGABRT) {
        "Microphone capture aborted. Check the macOS crash report. If it mentions NSMicrophoneUsageDescription, launch Jesinia from Finder or run the CLI in Terminal so macOS can request microphone access"
    } else {
        "native capture failed"
    }
}

type MeetingProgressObserver = dyn Fn(&Arc<AtomicBool>, MeetingCaptureProgress) + Send + Sync;

#[derive(Clone)]
pub struct NativeBridge {
    state: Arc<std::sync::Mutex<Value>>,
    meeting_progress: Option<Arc<MeetingProgressObserver>>,
    discovery_priority: Option<Arc<CaptureDiscoveryPriority>>,
    pub executable: PathBuf,
    pub root: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeetingCaptureProgress {
    Starting,
    Recording,
    Saving,
}

impl NativeBridge {
    pub fn new(executable: PathBuf, root: PathBuf) -> Self {
        Self {
            executable,
            root,
            state: Arc::new(std::sync::Mutex::new(
                json!({"event":"idle","state":"idle"}),
            )),
            meeting_progress: None,
            discovery_priority: None,
        }
    }

    pub fn with_discovery_priority(mut self, priority: Arc<CaptureDiscoveryPriority>) -> Self {
        self.discovery_priority = Some(priority);
        self
    }

    /// Observe status initialization, first audio and the transition to saving.
    /// The stop token identifies the request that produced the event.
    pub fn with_meeting_progress(
        mut self,
        observe: impl Fn(&Arc<AtomicBool>, MeetingCaptureProgress) + Send + Sync + 'static,
    ) -> Self {
        self.meeting_progress = Some(Arc::new(observe));
        self
    }

    fn capture_failed(&self, reason: CaptureStopReason) {
        if let Ok(mut state) = self.state.lock() {
            state["event"] = json!("failed");
            state["state"] = json!("failed");
            state["stop_reason"] = json!(reason);
            for source in ["microphone", "system"] {
                if let Some(health) = state[source].as_object_mut() {
                    health.insert("is_receiving".into(), json!(false));
                }
            }
        }
    }
    pub async fn query(&self, mode: &str) -> Result<Value, CapabilityError> {
        let output = tokio::time::timeout(
            Duration::from_secs(10),
            Command::new(&self.executable)
                .arg(mode)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)?;
        let v: Value = serde_json::from_slice(&output.stdout).map_err(CapabilityError::new)?;
        if !output.status.success() {
            return Err(CapabilityError::message(v.to_string()));
        }
        Ok(v)
    }
    pub async fn insert(
        &self,
        target: &gestures::InsertionTarget,
        text: &str,
        expires_at: f64,
    ) -> Result<jesinia_application::dictation::InsertionReport, CapabilityError> {
        tokio::fs::create_dir_all(&self.root)
            .await
            .map_err(CapabilityError::new)?;
        let path = self.root.join(format!("insert-{}.json", new_id()));
        let mut v = serde_json::to_value(target).map_err(CapabilityError::new)?;
        v["text"] = json!(text);
        // The helper compares this with its own clock right before writing.
        v["expires_at"] = json!(expires_at);
        v["clipboard_recovery_directory"] = json!(self.root.join("clipboard-recovery"));
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .await
            .map_err(CapabilityError::new)?;
        file.write_all(&serde_json::to_vec(&v).map_err(CapabilityError::new)?)
            .await
            .map_err(CapabilityError::new)?;
        drop(file);
        let output = tokio::time::timeout(
            Duration::from_secs(10),
            Command::new(&self.executable)
                .arg("insert")
                .arg(&path)
                .kill_on_drop(true)
                .output(),
        )
        .await;
        let _ = tokio::fs::remove_file(&path).await;
        let output = output
            .map_err(CapabilityError::new)?
            .map_err(CapabilityError::new)?;
        let result: Value = serde_json::from_slice(&output.stdout).map_err(CapabilityError::new)?;
        if !output.status.success() {
            return Err(CapabilityError::message(
                result["message"].as_str().unwrap_or(
                    "Could not verify insertion. Inspect the original field before pasting.",
                ),
            ));
        }
        let inserted = result["inserted"].as_bool();
        let report: jesinia_application::dictation::InsertionReport =
            serde_json::from_value(result).map_err(CapabilityError::new)?;
        let confirmed = report.confirmed() && inserted == Some(true);
        let dispatched = report.method == "clipboard"
            && report.verification == "paste_dispatched"
            && inserted == Some(false);
        if !confirmed && !dispatched {
            return Err(CapabilityError::message(
                "insertion did not report success; inspect original target before retrying",
            ));
        }
        Ok(report)
    }
}
#[async_trait]
impl jesinia_application::dictation::TextInsertionRecovery for NativeBridge {
    async fn recover(
        &self,
    ) -> Result<jesinia_application::dictation::InsertionRecoveryReport, CapabilityError> {
        let directory = self.root.join("clipboard-recovery");
        if !directory.exists() {
            return Ok(Default::default());
        }
        let output = tokio::time::timeout(
            Duration::from_secs(10),
            Command::new(&self.executable)
                .arg("clipboard-recover")
                .arg(directory)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)?;
        if !output.status.success() {
            return Err(CapabilityError::message(String::from_utf8_lossy(
                &output.stdout,
            )));
        }
        serde_json::from_slice(&output.stdout).map_err(CapabilityError::new)
    }
}
#[async_trait]
impl AudioCapture for NativeBridge {
    fn current_status(&self) -> Value {
        self.state
            .lock()
            .map(|v| v.clone())
            .unwrap_or_else(|_| json!({"event":"state_error"}))
    }
    async fn devices(&self) -> Result<Value, CapabilityError> {
        self.query("devices").await
    }
    async fn permissions(&self) -> Result<Value, CapabilityError> {
        self.query("permissions").await
    }
    async fn record(
        &self,
        request: &CaptureRecordingInput,
        stop: Arc<AtomicBool>,
    ) -> Result<CapturedAudio, CapabilityError> {
        request.validate().map_err(CapabilityError::new)?;
        tokio::fs::create_dir_all(&self.root)
            .await
            .map_err(CapabilityError::new)?;
        let mut lock = if let Some(priority) = &self.discovery_priority {
            priority.acquire_capture(&self.root).await?
        } else {
            recovery::CaptureLock::for_recording(&self.root)?
        };
        if let Ok(mut state) = self.state.lock() {
            *state = json!({"event":"starting","state":"starting","first_buffer_ready":false,"requested_microphone_uid":request.microphone_uid,"requested_system_audio":request.system_audio});
        }
        let dictating = request.release.is_some();
        let progress = self.meeting_progress.as_ref().filter(|_| !dictating);
        if let Some(observe) = progress {
            observe(&stop, MeetingCaptureProgress::Starting);
        }
        let id = CaptureSessionId::parse(&new_id()).map_err(CapabilityError::new)?;
        let directory = self.root.join("captures").join(id.as_str());
        lock.create_session_directory(id.clone())?;
        let options = directory.join("session.json");
        let created_at = now();
        let value = json!({"id":id,"created_at":created_at,"directory":directory,"title":request.title,"microphone_uid":request.microphone_uid,"backup_microphone_uid":request.backup_microphone_uid,"system_audio":request.system_audio,"duration":request.duration,"maximum_seconds":request.duration.maximum_seconds(),"final_transcription":request.final_transcription,"app_fallback_title":request.app_fallback_title,"dictation":request.release.is_some(),"state":"starting"});
        tokio::fs::write(
            &options,
            serde_json::to_vec_pretty(&value).map_err(CapabilityError::new)?,
        )
        .await
        .map_err(CapabilityError::new)?;
        let mut command = Command::new(&self.executable);
        lock.inherit_in(&mut command);
        let mut child = command
            // Terminal Ctrl-C must reach the controller first so the writer can finalize.
            .process_group(0)
            .arg("record")
            .arg(&options)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(CapabilityError::new)?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| CapabilityError::message("capture control pipe unavailable"))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| CapabilityError::message("capture event pipe unavailable"))?;
        let user_stopped = request.duration == CaptureDuration::UserStopped;
        let event_path = directory.join("events.jsonl");
        let state = self.state.clone();
        let mut first_audio = progress.cloned();
        let capture_token = stop.clone();
        let watchdog = Arc::new(std::sync::Mutex::new(CaptureWatchdog::new(
            request.duration,
            Instant::now(),
        )));
        let event_watchdog = watchdog.clone();
        let event_lease = lock.retain();
        let mut events = tokio::spawn(async move {
            let _lease = event_lease;
            let mut lines = BufReader::new(output).lines();
            let mut file = tokio::fs::File::create(event_path).await?;
            while let Some(line) = lines.next_line().await? {
                let event = serde_json::from_str::<Value>(&line).unwrap_or(Value::Null);
                let name = event["event"].as_str().unwrap_or("unknown");
                // An older helper would interpret an absent duration limit as
                // 7200 seconds. Require explicit acknowledgement in open mode.
                if (name != "capture_started"
                    || !user_stopped
                    || event["duration_mode"] == "user_stopped")
                    && let Ok(mut watchdog) = event_watchdog.lock()
                {
                    watchdog.event(name, Instant::now());
                }
                // Heartbeats are live observations. Recovery only needs transitions,
                // first-buffer offsets, terminal reports and the finite health codes.
                if name != "health" {
                    file.write_all(line.as_bytes()).await?;
                    file.write_all(b"\n").await?;
                }
                if let Ok(mut latest) = state.lock() {
                    let mut merged = latest.as_object().cloned().unwrap_or_default();
                    if name == "capture_health" {
                        let key = format!(
                            "{}:{}",
                            event["source"].as_str().unwrap_or("session"),
                            event["code"].as_str().unwrap_or("unknown")
                        );
                        let warnings = merged.entry("health_events").or_insert_with(|| json!({}));
                        warnings[key.as_str()] = event.clone();
                    } else if let Some(fields) = event.as_object() {
                        for (key, value) in fields {
                            merged.insert(key.clone(), value.clone());
                        }
                    }
                    if let Some(reason) = event
                        .pointer("/report/stop_reason")
                        .filter(|reason| reason.is_string())
                    {
                        merged.insert("stop_reason".into(), reason.clone());
                    }
                    if matches!(name, "capture_finalizing" | "completed" | "failed") {
                        for source in ["microphone", "system"] {
                            if let Some(health) =
                                merged.get_mut(source).and_then(Value::as_object_mut)
                            {
                                health.insert("is_receiving".into(), json!(false));
                            }
                        }
                    }
                    let ready = ["microphone", "system"].iter().any(|source| {
                        merged
                            .get(*source)
                            .is_some_and(|health| health["is_receiving"] == true)
                    });
                    let state = match name {
                        "first_buffer" => "recording",
                        "health" if ready => "recording",
                        "health" => "waiting_or_stalled",
                        "capture_started" if ready => "recording",
                        "capture_finalizing" => "saving",
                        "completed" => "completed",
                        "failed" => "failed",
                        "source_failed" => "source_failed",
                        _ => latest["state"].as_str().unwrap_or("starting"),
                    };
                    merged.insert("state".into(), json!(state));
                    *latest = Value::Object(merged);
                    drop(latest);
                    if (name == "first_buffer" || ready)
                        && let Some(observe) = first_audio.take()
                    {
                        observe(&capture_token, MeetingCaptureProgress::Recording);
                    }
                }
            }
            file.flush().await?;
            Ok::<_, std::io::Error>(())
        });
        // Dictation has a short release-to-insert budget. Keep meeting polling
        // unchanged and wake immediately when the dictation helper exits.
        let mut stop_sent = false;
        let status = loop {
            if let Some(status) = child.try_wait().map_err(CapabilityError::new)? {
                break status;
            }
            let now = Instant::now();
            if stop.load(Ordering::SeqCst) && !stop_sent {
                let command = match request.release.as_ref().and_then(|at| at.get()) {
                    Some(at) => format!("stop {at}\n"),
                    None => "stop\n".into(),
                };
                if let Ok(mut watchdog) = watchdog.lock() {
                    watchdog.stop(now);
                }
                let _ = tokio::time::timeout(
                    Duration::from_secs(1),
                    stdin.write_all(command.as_bytes()),
                )
                .await;
                stop_sent = true;
            }
            let expired = watchdog
                .lock()
                .ok()
                .and_then(|watchdog| watchdog.expired(now));
            if let Some(reason) = expired {
                let _ = tokio::time::timeout(Duration::from_secs(2), child.kill()).await;
                events.abort();
                let _ = events.await;
                write_controller_stop(&directory, reason).await;
                self.capture_failed(reason);
                return Err(CapabilityError::message(format!(
                    "native capture did not settle ({}); retained recovery audio in {}",
                    json!(reason),
                    directory.display()
                )));
            }
            if dictating {
                tokio::select! {
                    result = child.wait() => break result.map_err(CapabilityError::new)?,
                    _ = tokio::time::sleep(Duration::from_millis(15)) => {}
                }
            } else {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        match tokio::time::timeout(Duration::from_secs(2), &mut events).await {
            Ok(Ok(Ok(()))) => {}
            _ => {
                events.abort();
                write_controller_stop(&directory, CaptureStopReason::HelperFailed).await;
                self.capture_failed(CaptureStopReason::HelperFailed);
                return Err(CapabilityError::message(format!(
                    "native capture event stream did not settle; retained session in {}",
                    directory.display()
                )));
            }
        }
        if !status.success() {
            write_controller_stop(&directory, CaptureStopReason::HelperFailed).await;
            let explanation = self
                .state
                .lock()
                .ok()
                .filter(|s| s["event"] == "failed")
                .and_then(|s| s["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| {
                    capture_failure(status, request.microphone_uid.is_some()).into()
                });
            self.capture_failed(CaptureStopReason::HelperFailed);
            return Err(CapabilityError::message(format!(
                "{explanation} ({status}); retained session in {}",
                directory.display()
            )));
        }
        if user_stopped
            && !watchdog
                .lock()
                .is_ok_and(|watchdog| watchdog.heartbeat.is_some())
        {
            write_controller_stop(&directory, CaptureStopReason::HelperFailed).await;
            self.capture_failed(CaptureStopReason::HelperFailed);
            return Err(CapabilityError::message(format!(
                "native helper did not acknowledge user-stopped capture; retained session in {}",
                directory.display()
            )));
        }
        if let Some(observe) = progress {
            observe(&stop, MeetingCaptureProgress::Saving);
        }
        let discovery = crate::artifacts::MacParakeetArtifacts
            .discover(&directory)
            .await?;
        let mut bundle = discovery.recordings.into_iter().next().ok_or_else(|| {
            CapabilityError::message("native capture did not produce readable artifacts")
        })?;
        if bundle.recording.source_key != id.source_key()
            || bundle.recording.id != id.recording_id()
            || bundle.recording.metadata["manifest"]["schemaVersion"] != 1
            || bundle.recording.metadata["source_id"] != id.as_str()
            || bundle.recording.metadata["capture"]
                .get("id")
                .is_some_and(|value| value != id.as_str())
        {
            self.capture_failed(CaptureStopReason::HelperFailed);
            return Err(CapabilityError::message(format!(
                "native capture artifacts do not match session {}; retained evidence in {}",
                id.as_str(),
                directory.display()
            )));
        }
        let report = &bundle.recording.metadata["capture"]["sourceAlignment"];
        let has_usable_source = bundle.tracks.iter().any(|track| {
            let source = match track.kind {
                TrackKind::Microphone => "microphone",
                TrackKind::System => "system",
                _ => return false,
            };
            track.available
                && track.duration_ms.is_some_and(|duration| duration > 0)
                && report[source]["firstBufferReceived"] == true
                && report[source]["writtenFrameCount"]
                    .as_u64()
                    .is_some_and(|frames| frames > 0)
        });
        if !has_usable_source {
            let stop_reason =
                serde_json::from_value(bundle.recording.metadata["capture"]["stop_reason"].clone())
                    .unwrap_or(CaptureStopReason::SourcesUnavailable);
            self.capture_failed(stop_reason);
            let reason = bundle.recording.metadata["capture"]["stop_reason"]
                .as_str()
                .unwrap_or("unknown");
            return Err(CapabilityError::message(format!(
                "capture has no usable audio ({reason}); retained session in {}",
                directory.display()
            )));
        }
        bundle.recording.metadata["state"] = json!(if bundle.warnings.is_empty() {
            "ready_for_transcription"
        } else {
            "partial_needs_inspection"
        });
        if !dictating {
            // The helper has closed its writers. Sync the files before their
            // directory entries, while this session still owns capture.
            let files = [
                "session.json",
                "events.jsonl",
                "manifest.json",
                "meeting-recording-metadata.json",
            ]
            .map(|name| directory.join(name));
            let audio = bundle
                .tracks
                .iter()
                .filter(|track| track.available)
                .map(|track| PathBuf::from(&track.path));
            for path in files.into_iter().chain(audio).chain([
                directory,
                self.root.join("captures"),
                self.root.clone(),
            ]) {
                let file = tokio::fs::File::open(path)
                    .await
                    .map_err(CapabilityError::new)?;
                file.sync_all().await.map_err(CapabilityError::new)?;
            }
        }
        lock.helper_settled();
        Ok(CapturedAudio {
            bundle,
            lease: Box::new(lock),
        })
    }
}
#[async_trait]
impl jesinia_application::dictation::TextInsertion for NativeBridge {
    async fn insert(
        &self,
        target: &gestures::InsertionTarget,
        text: &str,
        expires_at: f64,
    ) -> Result<jesinia_application::dictation::InsertionReport, CapabilityError> {
        NativeBridge::insert(self, target, text, expires_at).await
    }
}

struct NativeShortcutStream {
    child: tokio::process::Child,
    lines: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    _lease: std::fs::File,
}
#[async_trait]
impl jesinia_application::dictation::ShortcutStream for NativeShortcutStream {
    async fn next_event(
        &mut self,
    ) -> Result<Option<jesinia_application::dictation::ShortcutEvent>, CapabilityError> {
        loop {
            let Some(line) = self.lines.next_line().await.map_err(CapabilityError::new)? else {
                let status = self.child.wait().await.map_err(CapabilityError::new)?;
                if !status.success() {
                    return Err(CapabilityError::message(format!(
                        "native global shortcuts failed: {status}"
                    )));
                }
                return Ok(None);
            };
            let v: Value = serde_json::from_str(&line).map_err(CapabilityError::new)?;
            if v["event"] == "failed" {
                return Err(CapabilityError::message(
                    v["message"].as_str().unwrap_or("native shortcut failure"),
                ));
            }
            if v["event"] == "hotkeys_ready" {
                continue;
            }
            return serde_json::from_value(v)
                .map(Some)
                .map_err(CapabilityError::new);
        }
    }
}
#[async_trait]
impl jesinia_application::dictation::GlobalShortcuts for NativeBridge {
    async fn listen(
        &self,
        bindings: &[gestures::Shortcut],
    ) -> Result<Box<dyn jesinia_application::dictation::ShortcutStream>, CapabilityError> {
        self.start_shortcuts(bindings, None).await
    }

    async fn listen_without_prompt(
        &self,
        bindings: &[gestures::Shortcut],
        microphone_uid: &str,
        backup_microphone_uid: Option<&str>,
    ) -> Result<Box<dyn jesinia_application::dictation::ShortcutStream>, CapabilityError> {
        let device_list = self.query("devices").await?;
        // Readiness accepts either configured input; the capture helper still
        // prefers the primary for every new hold.
        let present = [Some(microphone_uid), backup_microphone_uid]
            .into_iter()
            .flatten()
            .find(|uid| {
                device_list["devices"].as_array().is_some_and(|devices| {
                    devices
                        .iter()
                        .any(|device| device["uid"].as_str() == Some(*uid))
                })
            });
        let Some(present) = present else {
            return Err(CapabilityError::message(
                "The selected microphone is unavailable",
            ));
        };
        let permissions = self.query("permissions").await?;
        if permissions["microphone_status"].as_u64() != Some(3)
            || permissions["accessibility"].as_bool() != Some(true)
            || permissions["input_monitoring"].as_bool() != Some(true)
        {
            return Err(CapabilityError::message(
                "Dictation needs Microphone, Accessibility and Input Monitoring permissions",
            ));
        }
        self.start_shortcuts(bindings, Some(present)).await
    }
}

impl NativeBridge {
    async fn start_shortcuts(
        &self,
        bindings: &[gestures::Shortcut],
        silent_microphone: Option<&str>,
    ) -> Result<Box<dyn jesinia_application::dictation::ShortcutStream>, CapabilityError> {
        if silent_microphone.is_none() {
            tokio::fs::create_dir_all(&self.root)
                .await
                .map_err(CapabilityError::new)?;
        }
        let lease = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join("shortcuts.lock"))
            .map_err(CapabilityError::new)?;
        fs2::FileExt::try_lock_exclusive(&lease).map_err(|e| {
            CapabilityError::message(format!(
                "another process owns global dictation shortcuts: {e}"
            ))
        })?;
        let mut file = tempfile::Builder::new()
            .prefix("hotkeys-")
            .tempfile_in(&self.root)
            .map_err(CapabilityError::new)?;
        serde_json::to_writer(file.as_file_mut(), bindings).map_err(CapabilityError::new)?;
        let mut command = Command::new(&self.executable);
        match silent_microphone {
            Some(uid) => {
                command.arg("hotkeys-silent").arg(file.path()).arg(uid);
            }
            None => {
                command.arg("hotkeys").arg(file.path());
            }
        }
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .map_err(CapabilityError::new)?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| CapabilityError::message("native shortcut event stream unavailable"))?;
        let mut lines = BufReader::new(output).lines();
        let ready = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .map_err(|_| CapabilityError::message("Native shortcut listener did not become ready"))?
            .map_err(CapabilityError::new)?
            .ok_or_else(|| {
                CapabilityError::message("Native shortcut listener exited before it was ready")
            })?;
        let ready: Value = serde_json::from_str(&ready).map_err(CapabilityError::new)?;
        if ready["event"] != "hotkeys_ready" {
            return Err(CapabilityError::message(
                ready["message"]
                    .as_str()
                    .unwrap_or("Unexpected native shortcut readiness response"),
            ));
        }
        if silent_microphone.is_some() && ready["active"].as_u64() != Some(bindings.len() as u64) {
            return Err(CapabilityError::message(
                "Native shortcut listener did not acknowledge all enabled bindings",
            ));
        }
        Ok(Box::new(NativeShortcutStream {
            _lease: lease,
            child,
            lines,
        }))
    }
}
// The full event is for the local UI. Never mirror text, field snapshots or
// arbitrary helper errors into terminal logs.
fn dictation_diagnostic(event: &Value) -> Value {
    let timings = serde_json::from_value::<jesinia_application::dictation::DictationTimings>(
        event["receipt"]["timings"].clone(),
    )
    .ok();
    json!({"state":event["state"],"timings":timings})
}
#[derive(Default)]
pub struct StderrDictationObserver;
impl jesinia_application::dictation::DictationObserver for StderrDictationObserver {
    fn preload(&self, diagnostic: jesinia_application::processing::PreloadDiagnostic) {
        eprintln!("dictation: {}", json!({"preload": diagnostic}));
    }
    fn event(&self, event: Value) {
        eprintln!("dictation: {}", dictation_diagnostic(&event));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[cfg(target_os = "macos")]
    #[test]
    fn main_app_login_status_allows_first_launch_without_a_service_record() {
        use jesinia_application::settings::LoginRegistration::*;
        assert_eq!(main_app_registration(3), NotRegistered);
        assert_eq!(main_app_registration(0), NotRegistered);
        assert_eq!(main_app_registration(1), Enabled);
        assert_eq!(main_app_registration(2), RequiresApproval);
        assert_eq!(main_app_registration(4), Unknown);
    }

    #[test]
    fn watchdog_tracks_startup_heartbeats_and_both_stop_paths() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut meeting = CaptureWatchdog::new(CaptureDuration::UserStopped, start);
        // A source can deliver audio before the helper finishes starting the other source.
        meeting.event("first_buffer", at(1));
        assert_eq!(
            meeting.expired(at(20)),
            Some(CaptureStopReason::StartupTimeout)
        );
        meeting.event("capture_started", at(2));
        for second in 3..=7201 {
            meeting.event("health", at(second));
            assert_eq!(meeting.expired(at(second)), None);
        }
        assert_eq!(
            meeting.expired(at(7211)),
            Some(CaptureStopReason::HeartbeatTimeout)
        );
        meeting.event("capture_finalizing", at(7202));
        assert_eq!(meeting.expired(at(7211)), None);
        assert_eq!(
            meeting.expired(at(7212)),
            Some(CaptureStopReason::StopTimeout)
        );

        let mut timed = CaptureWatchdog::new(CaptureDuration::Timed { maximum_seconds: 5 }, start);
        timed.event("capture_started", at(1));
        timed.event("health", at(24));
        assert_eq!(timed.expired(at(25)), Some(CaptureStopReason::StopTimeout));
        timed.stop(at(4));
        assert_eq!(timed.expired(at(13)), None);
        assert_eq!(timed.expired(at(14)), Some(CaptureStopReason::StopTimeout));

        let mut dictation = CaptureWatchdog::new(CaptureDuration::Dictation, start);
        dictation.event("capture_started", at(1));
        dictation.event("health", at(139));
        assert_eq!(
            dictation.expired(at(140)),
            Some(CaptureStopReason::StopTimeout)
        );
    }

    #[tokio::test]
    async fn silent_listener_readiness_accepts_a_configured_backup_and_refuses_neither() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("data");
        std::fs::create_dir_all(&root).unwrap();
        let marker = temp.path().join("silent-mic");
        let helper = temp.path().join("bridge");
        std::fs::write(
            &helper,
            format!(
                r#"#!/bin/sh
case "$1" in
  devices) printf '%s\n' '{{"devices":[{{"uid":"backup-mic","name":"Backup"}}]}}' ;;
  permissions) printf '%s\n' '{{"microphone_status":3,"accessibility":true,"input_monitoring":true}}' ;;
  hotkeys-silent) printf '%s' "$3" > "{}"; printf '%s\n' '{{"event":"hotkeys_ready","active":1}}'; exec /bin/sleep 30 ;;
esac
"#,
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bridge = NativeBridge::new(helper, root);
        let bindings = [gestures::Shortcut {
            id: "f6".into(),
            key: "f6".into(),
            modifiers: vec![],
            enabled: true,
        }];
        let stream = jesinia_application::dictation::GlobalShortcuts::listen_without_prompt(
            &bridge,
            &bindings,
            "primary-mic",
            Some("backup-mic"),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "backup-mic");
        drop(stream);
        // A missing preferred UID resolves directly to the configured backup.
        let backup_only = jesinia_application::dictation::GlobalShortcuts::listen_without_prompt(
            &bridge,
            &bindings,
            "backup-mic",
            None,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "backup-mic");
        drop(backup_only);
        let unavailable = jesinia_application::dictation::GlobalShortcuts::listen_without_prompt(
            &bridge,
            &bindings,
            "primary-mic",
            None,
        )
        .await;
        assert!(unavailable.is_err());
    }

    #[tokio::test]
    async fn user_stopped_capture_preserves_native_health_and_available_source() {
        let temp = tempfile::tempdir().unwrap();
        let helper = temp.path().join("bridge");
        let fixture = include_str!("../../../scripts/fixtures/meeting-capture.sh");
        let fixture = fixture
            .replace(
                "    read -r command\n    [ \"$command\" = stop ]\n    reason=user_stop",
                r#"    [ "$(/usr/bin/plutil -extract duration.mode raw -o - "$session")" = user_stopped ]
    [ "$(/usr/bin/plutil -extract backup_microphone_uid raw -o - "$session")" = fixture-backup ]
    printf '%s\n' '{"event":"capture_started","duration_mode":"user_stopped"}'
    printf '%s\n' '{"event":"health","elapsed_seconds":7201,"system":{"is_receiving":true}}'
    printf '%s\n' '{"event":"capture_health","code":"disconnected","source":"microphone"}'
    printf '%s\n' '{"event":"capture_health","code":"low_disk","available_bytes":134217728}'
    printf '%s\n' '{"event":"capture_finalizing","stop_reason":"low_disk"}'
    reason=low_disk"#,
            )
            .replace(
                r#""sourceAlignment""#,
                r#""health_events":[{"code":"disconnected","source":"microphone"},{"code":"low_disk"}],"sourceAlignment""#,
            );
        std::fs::write(&helper, fixture).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bridge = NativeBridge::new(helper, temp.path().join("library"));
        let request = CaptureRecordingInput {
            microphone_uid: Some("fixture-mic".into()),
            backup_microphone_uid: Some("fixture-backup".into()),
            system_audio: true,
            title: "Partial fixture".into(),
            duration: CaptureDuration::UserStopped,
            app_fallback_title: false,
            final_transcription: None,
            release: None,
        };
        let CapturedAudio { bundle, lease: _ } =
            AudioCapture::record(&bridge, &request, Arc::new(AtomicBool::new(false)))
                .await
                .unwrap();
        let status = bridge.current_status();
        assert_eq!(
            status["health_events"]["session:low_disk"]["available_bytes"],
            134217728
        );
        assert_eq!(
            status["health_events"]["microphone:disconnected"]["code"],
            "disconnected"
        );
        assert_eq!(status["stop_reason"], "low_disk");
        assert_eq!(status["elapsed_seconds"], 7201);
        assert_eq!(
            bundle.recording.metadata["capture"]["stop_reason"],
            "low_disk"
        );
        assert_eq!(
            bundle.recording.metadata["state"],
            "partial_needs_inspection"
        );
        let system = bundle
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::System)
            .unwrap();
        let mic = bundle
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Microphone)
            .unwrap();
        assert!(system.available);
        assert!(!mic.available);
        assert_eq!(mic.start_offset_ms, None);
        let directory = std::path::Path::new(&system.path).parent().unwrap();
        let session: Value =
            serde_json::from_slice(&std::fs::read(directory.join("session.json")).unwrap())
                .unwrap();
        assert!(session["maximum_seconds"].is_null());
        let events = std::fs::read_to_string(directory.join("events.jsonl")).unwrap();
        assert!(!events.contains("\"elapsed_seconds\""));
        assert!(events.contains("\"code\":\"low_disk\""));
        let access = bridge.exclusive_access().await.unwrap().unwrap();
        let session_id = bridge.session_id_for_directory(directory).unwrap();
        let recovered = access.prepare(&session_id).await.unwrap();
        assert_eq!(
            recovered.recording.metadata["capture"]["stop_reason"],
            "low_disk"
        );
    }

    #[tokio::test]
    async fn unexpected_helper_exit_releases_lease_and_records_failure() {
        let temp = tempfile::tempdir().unwrap();
        let helper = temp.path().join("bridge");
        std::fs::write(
            &helper,
            r#"#!/bin/sh
echo '{"event":"capture_started","duration_mode":"user_stopped"}'
echo '{"event":"health","system":{"is_receiving":true}}'
exit 1
"#,
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bridge = NativeBridge::new(helper, temp.path().join("library"));
        let request = CaptureRecordingInput {
            microphone_uid: None,
            backup_microphone_uid: None,
            system_audio: true,
            title: "Helper death fixture".into(),
            duration: CaptureDuration::UserStopped,
            app_fallback_title: false,
            final_transcription: None,
            release: None,
        };
        let failure = tokio::time::timeout(
            Duration::from_secs(3),
            AudioCapture::record(&bridge, &request, Arc::new(AtomicBool::new(false))),
        )
        .await
        .unwrap()
        .err()
        .expect("fixture capture must fail");
        assert!(failure.to_string().contains("retained session"));
        assert_eq!(bridge.current_status()["stop_reason"], "helper_failed");
        assert_eq!(bridge.current_status()["system"]["is_receiving"], false);
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(bridge.root.join("capture.lock"))
            .unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();
        let directory = std::fs::read_dir(bridge.root.join("captures"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let receipt: Value =
            serde_json::from_slice(&std::fs::read(directory.join("controller-stop.json")).unwrap())
                .unwrap();
        assert_eq!(receipt["stop_reason"], "helper_failed");
    }

    #[test]
    fn diagnostics_exclude_private_fields() {
        let event = json!({"state":"inserted","message":"PRIVATE","receipt":{
            "raw":"PRIVATE","target":"PRIVATE","timings":{"insertion_seconds":0.1,"extra":"PRIVATE"}
        }});
        let safe = dictation_diagnostic(&event);
        assert_eq!(safe["timings"]["insertion_seconds"], 0.1);
        assert!(!safe.to_string().contains("PRIVATE"));
    }

    #[test]
    fn microphone_abort_offers_privacy_diagnostics_only_for_the_matching_signal() {
        use std::process::ExitStatus;
        let abort = ExitStatus::from_raw(libc::SIGABRT);
        assert!(capture_failure(abort, true).contains("NSMicrophoneUsageDescription"));
        assert_eq!(capture_failure(abort, false), "native capture failed");
        assert_eq!(
            capture_failure(ExitStatus::from_raw(1 << 8), true),
            "native capture failed"
        );
    }

    // A shell script stands in for the helper: it keeps the stop command and writes its report.
    async fn record(
        release: Option<ReleaseTime>,
        errors: &str,
        session_errors: &str,
    ) -> (ImportBundle, String, Value) {
        let tmp = tempfile::tempdir().unwrap();
        let audio = tmp.path().join("synthetic.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = hound::WavWriter::create(&audio, spec).unwrap();
        for _ in 0..16000 {
            wav.write_sample(0i16).unwrap();
        }
        wav.finalize().unwrap();
        let helper = tmp.path().join("helper");
        std::fs::write(
            &helper,
            format!(
                r#"#!/bin/sh
d=$(dirname "$2")
read -r command
printf '%s' "$command" > "$d/stop"
cp "{audio}" "$d/microphone-raw.caf"
printf '{{"schema":"com.parakeet.local.capture","schemaVersion":1,"meeting":{{"id":"%s"}}}}' "$(basename "$d")" > "$d/manifest.json"
printf '{{"requestedMicrophoneUID":"mic","requestedSystemAudio":false,"sourceAlignment":{{"microphone":{{"startOffsetMs":0,"sampleRate":16000,"writtenFrameCount":16000,"timelineFrameCount":16000,"droppedBuffers":0,"gaps":[],"errors":{errors},"firstBufferReceived":true}}}},"errors":{session_errors}}}' > "$d/meeting-recording-metadata.json"
"#,
                audio = audio.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bridge = NativeBridge::new(helper, tmp.path().join("data"));
        let request = CaptureRecordingInput {
            microphone_uid: Some("mic".into()),
            backup_microphone_uid: None,
            system_audio: false,
            title: "Synthetic".into(),
            duration: if release.is_some() {
                CaptureDuration::Dictation
            } else {
                CaptureDuration::Timed { maximum_seconds: 5 }
            },
            app_fallback_title: false,
            final_transcription: None,
            release,
        };
        let CapturedAudio { bundle, lease: _ } =
            AudioCapture::record(&bridge, &request, Arc::new(AtomicBool::new(true)))
                .await
                .unwrap();
        let directory = PathBuf::from(&bundle.tracks[0].path)
            .parent()
            .unwrap()
            .to_owned();
        let command = std::fs::read_to_string(directory.join("stop")).unwrap();
        let session =
            serde_json::from_slice(&std::fs::read(directory.join("session.json")).unwrap())
                .unwrap();
        (bundle, command, session)
    }

    #[tokio::test]
    async fn late_insert_request_carries_the_original_expiry() {
        let tmp = tempfile::tempdir().unwrap();
        let helper = tmp.path().join("helper");
        std::fs::write(
            &helper,
            "#!/bin/sh\ncp \"$2\" \"$(dirname \"$0\")/request.json\"\necho '{\"inserted\":true,\"method\":\"fixture\",\"verification\":\"value_readback\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bridge = NativeBridge::new(helper, tmp.path().join("data"));
        let target = gestures::InsertionTarget {
            bundle_id: "com.example.fixture".into(),
            process_id: 1,
            element_token: "fixture".into(),
        };
        // Long past on any running clock: the adapter must not refresh or convert it.
        jesinia_application::dictation::TextInsertion::insert(&bridge, &target, "text", 12.5)
            .await
            .unwrap();
        let request: Value =
            serde_json::from_slice(&std::fs::read(tmp.path().join("request.json")).unwrap())
                .unwrap();
        assert_eq!(request["expires_at"], 12.5);
        std::fs::write(
            &bridge.executable,
            "#!/bin/sh\necho '{\"inserted\":false,\"method\":\"clipboard\",\"verification\":\"paste_dispatched\",\"clipboard_status\":\"restored\"}'\n",
        )
        .unwrap();
        let report = bridge.insert(&target, "text", 12.5).await.unwrap();
        assert!(!report.confirmed());
        assert_eq!(report.verification, "paste_dispatched");
        assert_eq!(report.clipboard_status.as_deref(), Some("restored"));
    }

    /// A misnamed field would read as absent and silently stop every insertion.
    #[test]
    fn key_up_line_carries_the_continuous_release_instant() {
        let up: jesinia_application::dictation::ShortcutEvent = serde_json::from_value(
            json!({"event":"up","binding":"f6","released_at":1.5,"released_continuous":1801.5}),
        )
        .unwrap();
        assert!(matches!(
            up,
            jesinia_application::dictation::ShortcutEvent::Up {
                released_continuous: Some(at),
                ..
            } if at == 1801.5
        ));
    }

    #[tokio::test]
    async fn dictation_stop_carries_release_time_and_microphone_errors_warn() {
        let release = ReleaseTime::default();
        release.set(1234.5).unwrap();
        let (bundle, command, session) = record(Some(release), "[]", "[]").await;
        assert_eq!(command, "stop 1234.5");
        assert_eq!(session["dictation"], true);
        assert!(bundle.warnings.is_empty(), "{:?}", bundle.warnings);

        let (bundle, command, session) = record(None, r#"["Microphone disconnected"]"#, "[]").await;
        assert_eq!(command, "stop");
        assert_eq!(session["dictation"], false);
        assert_eq!(bundle.warnings.len(), 1, "{:?}", bundle.warnings);
        assert_eq!(
            bundle.recording.metadata["state"],
            "partial_needs_inspection"
        );

        // A failure of the whole session can leave the track's own report clean.
        let (bundle, ..) = record(None, "[]", r#"["No usable buffers within 12 seconds"]"#).await;
        assert_eq!(bundle.warnings.len(), 1, "{:?}", bundle.warnings);
    }
}

/// Service Management must run in the signed main app's process.
pub struct MainAppLoginItem;

#[cfg(target_os = "macos")]
#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

#[cfg(target_os = "macos")]
fn main_app_registration(status: isize) -> jesinia_application::settings::LoginRegistration {
    use jesinia_application::settings::LoginRegistration::*;
    match status {
        // A fresh main app can have no login service record yet (SMAppServiceStatusNotFound).
        // Treat it as unregistered so Finder can show setup and the user can opt in later.
        0 | 3 => NotRegistered,
        1 => Enabled,
        2 => RequiresApproval,
        _ => Unknown,
    }
}

impl jesinia_application::settings::LoginItem for MainAppLoginItem {
    fn status(&self) -> jesinia_application::settings::LoginRegistration {
        use jesinia_application::settings::LoginRegistration::*;
        #[cfg(target_os = "macos")]
        {
            objc2::rc::autoreleasepool(|_| {
                let service: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> =
                    unsafe { objc2::msg_send![objc2::class!(SMAppService), mainAppService] };
                let Some(service) = service else {
                    return Unknown;
                };
                let status: isize = unsafe { objc2::msg_send![&*service, status] };
                main_app_registration(status)
            })
        }
        #[cfg(not(target_os = "macos"))]
        Unavailable
    }

    fn set_registered(&self, enabled: bool) -> Result<(), CapabilityError> {
        use jesinia_application::settings::LoginRegistration::*;
        match (enabled, self.status()) {
            (true, Enabled | RequiresApproval) | (false, NotRegistered) => return Ok(()),
            (_, Unavailable | Unknown) => {
                return Err(CapabilityError::message(
                    "macOS login registration is unavailable",
                ));
            }
            _ => {}
        }
        #[cfg(target_os = "macos")]
        {
            objc2::rc::autoreleasepool(|_| {
                let service: Option<objc2::rc::Retained<objc2::runtime::AnyObject>> =
                    unsafe { objc2::msg_send![objc2::class!(SMAppService), mainAppService] };
                let service =
                    service.ok_or_else(|| CapabilityError::message("No macOS login service"))?;
                let mut error: *mut objc2::runtime::AnyObject = std::ptr::null_mut();
                let changed: objc2::runtime::Bool = unsafe {
                    if enabled {
                        objc2::msg_send![&*service, registerAndReturnError: &mut error as *mut _]
                    } else {
                        objc2::msg_send![&*service, unregisterAndReturnError: &mut error as *mut _]
                    }
                };
                if changed.as_bool() {
                    Ok(())
                } else {
                    let code: Option<isize> = unsafe { error.as_ref() }
                        .map(|error| unsafe { objc2::msg_send![error, code] });
                    Err(CapabilityError::message(match code {
                        Some(code) => {
                            format!("macOS could not change login registration (error {code})")
                        }
                        None => "macOS could not change login registration".into(),
                    }))
                }
            })
        }
        #[cfg(not(target_os = "macos"))]
        Err(CapabilityError::message(
            "macOS login registration is unavailable",
        ))
    }
}

/// Held for the desktop lifetime. Lock the existing directory itself so a
/// duplicate exits before composition and a rejected startup creates no lockfile.
pub fn claim_desktop(root: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    let directory = std::fs::File::open(root)?;
    if !directory.metadata()?.is_dir() {
        return Err(std::io::Error::other(
            "The selected library root is not a directory",
        ));
    }
    match fs2::FileExt::try_lock_exclusive(&directory) {
        Ok(()) => Ok(Some(directory)),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    }
}
