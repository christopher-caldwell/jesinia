use super::*;
use crate::cleanup::{directory, open_file};
use rustix::fs::{Dir, FileType, Mode, OFlags, openat};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, Metadata},
    io::{self, BufRead, Read, Seek},
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
};

mod inventory;
pub(crate) use inventory::inspect_exact_capture;
pub use inventory::{
    LocalCaptureSourceInspection, LocalRecordingFolders, LocalTranscriptSnapshots,
};

const MANIFEST: &str = "manifest.json";
const REPORT: &str = "meeting-recording-metadata.json";
const CONTROLLER: &str = "controller-stop.json";
const EVENTS: &str = "events.jsonl";
const SOURCES: [(TrackKind, &str); 2] = [
    (TrackKind::Microphone, "microphone"),
    (TrackKind::System, "system"),
];

/// Local capture may cancel a desktop discovery pass before taking the native
/// lease. The file lease still arbitrates access across processes.
#[derive(Default)]
pub struct CaptureDiscoveryPriority {
    scanning: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
    permit: Arc<tokio::sync::Mutex<()>>,
    starting: std::sync::atomic::AtomicUsize,
}

struct StartingCapture<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for StartingCapture<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl CaptureDiscoveryPriority {
    pub fn spawn<T: Send + 'static>(
        &self,
        runtime: &tokio::runtime::Runtime,
        discover: impl Future<Output = T> + Send + 'static,
    ) -> Option<tokio::task::JoinHandle<T>> {
        let mut scanning = self.scanning.lock().expect("discovery task slot");
        if self.starting.load(Ordering::SeqCst) != 0 {
            return None;
        }
        let permit = self.permit.clone().try_lock_owned().ok()?;
        let task = runtime.spawn(async move {
            let _permit = permit;
            discover.await
        });
        *scanning = Some(task.abort_handle());
        Some(task)
    }

    pub(super) async fn acquire_capture(
        &self,
        root: &Path,
    ) -> Result<CaptureLock, CapabilityError> {
        self.starting.fetch_add(1, Ordering::SeqCst);
        let _starting = StartingCapture(&self.starting);
        if let Some(task) = self.scanning.lock().expect("discovery task slot").take() {
            task.abort();
        }
        let _permit = self.permit.lock().await;
        CaptureLock::for_recording(root)
    }
}

pub(super) struct CaptureLock {
    root: File,
    lock: Option<Arc<File>>,
    release_on_drop: bool,
    session: Option<(CaptureSessionId, File)>,
}

impl CaptureLease for CaptureLock {
    fn verify_new_session(&self, bundle: &ImportBundle) -> Result<bool, CapabilityError> {
        let Some((id, created)) = &self.session else {
            return Ok(false);
        };
        let verify = || -> io::Result<()> {
            let changed = || io::Error::other("new capture session no longer matches its files");
            let current = directory(&self.root, &["captures", id.as_str()], false)?;
            let info = current.metadata()?;
            if !self.release_on_drop
                || !same_file(&created.metadata()?, &info)
                || bundle.recording.id != id.recording_id()
                || bundle.recording.source_key != id.source_key()
            {
                return Err(changed());
            }
            let folder = Path::new(
                bundle.recording.metadata["source_folder"]
                    .as_str()
                    .ok_or_else(changed)?,
            );
            if !same_file(&File::open(folder)?.metadata()?, &info) {
                return Err(changed());
            }
            for track in &bundle.tracks {
                let name = Path::new(&track.path)
                    .strip_prefix(folder)
                    .ok()
                    .and_then(|name| name.to_str())
                    .filter(|name| inventory::is_capture_audio_name(name))
                    .ok_or_else(changed)?;
                let Some(file) = optional(open_file(&current, name))? else {
                    if track.available || track.size_bytes.is_some() {
                        return Err(changed());
                    }
                    continue;
                };
                let anchored = file.metadata()?;
                check_file(&anchored)?;
                let modified = anchored
                    .modified()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .and_then(|value| u64::try_from(value.as_millis()).ok());
                if anchored.dev() != info.dev()
                    || !same_file(&std::fs::symlink_metadata(&track.path)?, &anchored)
                    || track.size_bytes != Some(anchored.len())
                    || track.modified_unix_ms != modified
                {
                    return Err(changed());
                }
            }
            Ok(())
        };
        verify().map_err(CapabilityError::new)?;
        Ok(true)
    }
}

impl Drop for CaptureLock {
    fn drop(&mut self) {
        if self.release_on_drop
            && let Some(file) = &self.lock
        {
            let _ = fs2::FileExt::unlock(file.as_ref());
        }
    }
}

impl CaptureLock {
    fn open(root: &Path, recording: bool, exclusive: bool) -> io::Result<Option<Self>> {
        Self::open_root(File::open(root)?, recording, exclusive)
    }

    fn open_root(root_file: File, recording: bool, exclusive: bool) -> io::Result<Option<Self>> {
        let lock = if recording {
            Some(File::from(openat(
                &root_file,
                "capture.lock",
                OFlags::RDWR
                    | OFlags::CREATE
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )?))
        } else {
            optional(open_file(&root_file, "capture.lock"))?
        };
        if let Some(file) = &lock {
            check_file(&file.metadata()?)?;
            let outcome = if exclusive {
                fs2::FileExt::try_lock_exclusive(file)
            } else {
                fs2::FileExt::try_lock_shared(file)
            };
            match outcome {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        } else if recording || optional(directory(&root_file, &["captures"], false))?.is_some() {
            return Err(io::Error::other("capture directory has no ownership lock"));
        }
        Ok(Some(Self {
            root: root_file,
            lock: lock.map(Arc::new),
            release_on_drop: !recording,
            session: None,
        }))
    }

    pub(super) fn for_recording(root: &Path) -> Result<Self, CapabilityError> {
        let root = File::open(root).map_err(CapabilityError::new)?;
        let captures =
            optional(directory(&root, &["captures"], false)).map_err(CapabilityError::new)?;
        // Only the synchronous maintenance probe ever holds this exclusively.
        // The actual cross-process capture/recovery lease stays nonblocking.
        if let Some(captures) = &captures {
            fs2::FileExt::lock_shared(captures).map_err(CapabilityError::new)?;
        }
        Self::open_root(root, true, true)
            .map_err(CapabilityError::new)?
            .ok_or_else(|| CapabilityError::message("another process owns capture"))
    }

    pub(super) fn create_session_directory(
        &mut self,
        id: CaptureSessionId,
    ) -> Result<(), CapabilityError> {
        let captures = directory(&self.root, &["captures"], true).map_err(CapabilityError::new)?;
        rustix::fs::mkdirat(&captures, id.as_str(), Mode::RUSR | Mode::WUSR | Mode::XUSR)
            .map_err(CapabilityError::new)?;
        let created = directory(&captures, &[id.as_str()], false).map_err(CapabilityError::new)?;
        self.session = Some((id, created));
        Ok(())
    }

    pub(super) fn helper_settled(&mut self) {
        // The helper has exited and its event writer has flushed. Explicit
        // unlock avoids extending ownership via an unrelated concurrent fork.
        self.release_on_drop = true;
    }

    pub(super) fn retain(&self) -> Arc<File> {
        self.lock
            .as_ref()
            .expect("recording holds the lease")
            .clone()
    }

    pub(super) fn inherit_in(&self, command: &mut Command) {
        let fd = self
            .lock
            .as_ref()
            .expect("recording holds the lease")
            .as_raw_fd();
        // The helper can still be closing writers after controller death. Its
        // reference to the same locked file description outlives the controller.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn check_file(meta: &Metadata) -> io::Result<()> {
    if meta.is_file() && meta.nlink() == 1 && meta.uid() == unsafe { libc::geteuid() } {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "capture evidence must be an owned regular file with one link",
        ))
    }
}

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

fn same_evidence(a: &Metadata, b: &Metadata) -> bool {
    same_file(a, b)
        && (
            a.len(),
            a.mtime(),
            a.mtime_nsec(),
            a.ctime(),
            a.ctime_nsec(),
        ) == (
            b.len(),
            b.mtime(),
            b.mtime_nsec(),
            b.ctime(),
            b.ctime_nsec(),
        )
}

/// Serialize only the immediate availability probe with capture admission.
pub(crate) fn maintenance_capture_available(root: &Path) -> io::Result<bool> {
    let root = crate::cleanup::observation::open_root(root)?;
    let Some(captures) = optional(directory(&root, &["captures"], false))? else {
        return Ok(optional(open_file(&root, "capture.lock"))?.is_none());
    };
    match fs2::FileExt::try_lock_exclusive(&captures) {
        Ok(()) => Ok(CaptureLock::open_root(root, false, false)?.is_some()),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(error) => Err(error),
    }
}

struct Access {
    root: PathBuf,
    lock: CaptureLock,
    exclusive: bool,
}

#[async_trait]
impl CaptureRecoveryFiles for NativeBridge {
    async fn read_access(&self) -> Result<Option<Box<dyn CaptureRecoveryAccess>>, CapabilityError> {
        self.recovery_access(false)
    }

    async fn maintenance_available(&self) -> Result<bool, CapabilityError> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || maintenance_capture_available(&root.canonicalize()?))
            .await
            .map_err(CapabilityError::new)?
            .map_err(CapabilityError::new)
    }

    async fn exclusive_access(
        &self,
    ) -> Result<Option<Box<dyn CaptureRecoveryAccess>>, CapabilityError> {
        self.recovery_access(true)
    }

    fn session_id_for_directory(&self, path: &Path) -> Result<CaptureSessionId, CapabilityError> {
        let invalid =
            || CapabilityError::message("expected a direct owned capture session directory");
        let parent = path.parent().ok_or_else(invalid)?;
        let root = parent.parent().ok_or_else(invalid)?;
        let root = if root.as_os_str().is_empty() {
            Path::new(".")
        } else {
            root
        };
        if parent.file_name().and_then(|name| name.to_str()) != Some("captures")
            || root.canonicalize().map_err(CapabilityError::new)?
                != self.root.canonicalize().map_err(CapabilityError::new)?
            || !parent
                .symlink_metadata()
                .map_err(CapabilityError::new)?
                .is_dir()
            || !path
                .symlink_metadata()
                .map_err(CapabilityError::new)?
                .is_dir()
        {
            return Err(invalid());
        }
        CaptureSessionId::parse(
            path.file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(invalid)?,
        )
        .map_err(CapabilityError::new)
    }
}

impl NativeBridge {
    fn recovery_access(
        &self,
        exclusive: bool,
    ) -> Result<Option<Box<dyn CaptureRecoveryAccess>>, CapabilityError> {
        let root = self.root.canonicalize().map_err(CapabilityError::new)?;
        let lock = CaptureLock::open(&root, false, exclusive).map_err(CapabilityError::new)?;
        Ok(lock.map(|lock| {
            Box::new(Access {
                root,
                lock,
                exclusive,
            }) as Box<_>
        }))
    }
}

#[derive(Deserialize)]
struct Request {
    id: String,
    title: String,
    created_at: String,
    microphone_uid: Option<String>,
    #[serde(default)]
    backup_microphone_uid: Option<String>,
    system_audio: bool,
    dictation: bool,
    #[serde(default)]
    app_fallback_title: bool,
    #[serde(default)]
    final_transcription: Value,
}

struct EvidenceFile {
    name: String,
    file: File,
    metadata: Metadata,
}

impl EvidenceFile {
    fn open(dir: &File, name: &str) -> io::Result<Option<Self>> {
        let Some(file) = optional(open_file(dir, name))? else {
            return Ok(None);
        };
        let metadata = file.metadata()?;
        check_file(&metadata)?;
        Ok(Some(Self {
            name: name.into(),
            file,
            metadata,
        }))
    }

    fn json(&self) -> io::Result<Value> {
        const MAX: u64 = 1024 * 1024;
        let mut bytes = Vec::new();
        (&self.file).take(MAX + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "capture sidecar exceeds 1 MiB",
            ));
        }
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
}

struct Evidence {
    directory: File,
    directory_metadata: Metadata,
    path: PathBuf,
    request: Request,
    manifest: Value,
    report: Value,
    controller: Value,
    audio: Vec<(TrackKind, &'static str, Option<EvidenceFile>)>,
    sidecars: Vec<EvidenceFile>,
}

impl Access {
    fn session_dir(&self, id: &CaptureSessionId) -> io::Result<Option<File>> {
        if self.lock.lock.is_none() {
            return Ok(None);
        }
        optional(directory(
            &self.lock.root,
            &["captures", id.as_str()],
            false,
        ))
    }

    fn evidence(
        &self,
        id: &CaptureSessionId,
        include_events: bool,
    ) -> io::Result<Option<Evidence>> {
        let Some(dir) = self.session_dir(id)? else {
            return Ok(None);
        };
        let directory_metadata = dir.metadata()?;
        if directory_metadata.uid() != unsafe { libc::geteuid() } {
            return Ok(None);
        }
        let Some(session) = EvidenceFile::open(&dir, "session.json")? else {
            return Ok(None);
        };
        let Ok(request) = serde_json::from_value::<Request>(session.json()?) else {
            return Ok(None);
        };
        if request.id != id.as_str() || (request.microphone_uid.is_none() && !request.system_audio)
        {
            return Ok(None);
        }
        let mut sidecars = vec![session];
        let mut sidecar = |name| -> io::Result<Value> {
            let Some(file) = EvidenceFile::open(&dir, name)? else {
                return Ok(Value::Null);
            };
            let value = file.json()?;
            sidecars.push(file);
            Ok(value)
        };
        let manifest = sidecar(MANIFEST)?;
        // A readable sidecar with a different identity/schema is foreign evidence.
        if !manifest.is_null()
            && (manifest["schema"] != "com.parakeet.local.capture"
                || manifest["schemaVersion"] != 1
                || manifest["meeting"]["id"] != id.as_str())
        {
            return Ok(None);
        }
        let report = sidecar(REPORT)?;
        if report.get("id").is_some_and(|value| value != id.as_str()) {
            return Ok(None);
        }
        let controller = sidecar(CONTROLLER)?;
        if include_events && let Some(events) = EvidenceFile::open(&dir, EVENTS)? {
            sidecars.push(events);
        }
        let mut audio = Vec::new();
        for (kind, source) in SOURCES {
            let requested = match kind {
                TrackKind::Microphone => request.microphone_uid.is_some(),
                _ => request.system_audio,
            };
            if !requested {
                continue;
            }
            let mut file = None;
            for suffix in ["-raw.caf", "-raw.m4a", ".m4a"] {
                if let Some(candidate) = EvidenceFile::open(&dir, &format!("{source}{suffix}"))? {
                    file = Some(candidate);
                    break;
                }
            }
            audio.push((kind, source, file));
        }
        if !audio
            .iter()
            .any(|(_, _, file)| file.as_ref().is_some_and(|file| file.metadata.len() > 0))
        {
            return Ok(None);
        }
        Ok(Some(Evidence {
            path: self.root.join("captures").join(id.as_str()),
            directory: dir,
            directory_metadata,
            request,
            manifest,
            report,
            controller,
            audio,
            sidecars,
        }))
    }

    fn recheck(&self, id: &CaptureSessionId, evidence: &Evidence) -> io::Result<()> {
        let current = self.session_dir(id)?.ok_or_else(changed)?;
        if !same_evidence(&current.metadata()?, &evidence.directory_metadata)
            || !same_file(
                &File::open(&self.root)?.metadata()?,
                &self.lock.root.metadata()?,
            )
        {
            return Err(changed());
        }
        for file in evidence.sidecars.iter().chain(
            evidence
                .audio
                .iter()
                .filter_map(|(_, _, file)| file.as_ref()),
        ) {
            let latest = EvidenceFile::open(&current, &file.name)?.ok_or_else(changed)?;
            if !same_evidence(&latest.metadata, &file.metadata) {
                return Err(changed());
            }
        }
        Ok(())
    }
}

fn changed() -> io::Error {
    io::Error::other("native capture evidence changed during recovery")
}

impl Evidence {
    fn mode(&self) -> CaptureMode {
        if self.request.dictation {
            CaptureMode::Dictation
        } else {
            CaptureMode::Meeting
        }
    }

    fn reason(&self) -> Option<&str> {
        self.controller["stop_reason"]
            .as_str()
            .or(self.report["stop_reason"].as_str())
    }

    fn summary(&self, id: &CaptureSessionId) -> InterruptedCapture {
        InterruptedCapture {
            session_id: id.clone(),
            directory: self.path.clone(),
            title: self.manifest["meeting"]["title"]
                .as_str()
                .unwrap_or(&self.request.title)
                .into(),
            created_at: self.manifest["meeting"]["createdAt"]
                .as_str()
                .unwrap_or(&self.request.created_at)
                .into(),
            mode: self.mode(),
            has_manifest: !self.manifest.is_null(),
            has_frozen_plan: !self.request.final_transcription.is_null(),
            coverage: if self.manifest.is_null()
                || self.report.is_null()
                || self
                    .reason()
                    .and_then(stop_reason)
                    .is_some_and(CaptureStopReason::is_abnormal)
                || self.report["errors"]
                    .as_array()
                    .is_some_and(|errors| !errors.is_empty())
                || self.audio.iter().any(|(_, source, file)| {
                    file.as_ref().is_none_or(|file| file.metadata.len() == 0)
                        || self.report["sourceAlignment"][source]["readable"] == false
                        || self.report["sourceAlignment"][source]["terminal_code"].is_string()
                        || self.report["sourceAlignment"][source]["gapCount"]
                            .as_u64()
                            .unwrap_or(0)
                            > 0
                        || self.report["sourceAlignment"][source]["startOffsetMs"]
                            .as_i64()
                            .is_none_or(|offset| offset < 0)
                        || self.report["sourceAlignment"][source]["droppedBuffers"]
                            .as_u64()
                            .unwrap_or(0)
                            > 0
                        || self.report["sourceAlignment"][source]["gaps"]
                            .as_array()
                            .is_some_and(|gaps| !gaps.is_empty())
                        || self.report["sourceAlignment"][source]["errors"]
                            .as_array()
                            .is_some_and(|errors| !errors.is_empty())
                }) {
                CaptureCoverage::Partial
            } else {
                CaptureCoverage::Unverified
            },
            stop_reason: self.reason().and_then(stop_reason),
            sources: self
                .audio
                .iter()
                .map(|(kind, source, file)| {
                    let alignment = &self.report["sourceAlignment"][source];
                    let reported = alignment["timelineFrameCount"]
                        .as_f64()
                        .or_else(|| alignment["writtenFrameCount"].as_f64())
                        .zip(alignment["sampleRate"].as_f64())
                        .filter(|(frames, rate)| *frames >= 0. && *rate > 0.);
                    CaptureSourceFacts {
                        kind: kind.clone(),
                        retained_bytes: file.as_ref().map(|file| file.metadata.len()),
                        reported_offset_ms: alignment["startOffsetMs"]
                            .as_i64()
                            .filter(|offset| *offset >= 0),
                        reported_duration_ms: reported
                            .map(|(frames, rate)| (frames * 1000. / rate).round() as i64),
                        reported_readable: alignment["readable"].as_bool(),
                        terminal_code: alignment["terminal_code"].as_str().map(str::to_owned),
                    }
                })
                .collect(),
        }
    }

    fn event_facts(&self) -> io::Result<EventFacts> {
        let mut facts = EventFacts::default();
        let Some(events) = self.sidecars.iter().find(|file| file.name == EVENTS) else {
            return Ok(facts);
        };
        // Progress can be long-lived. Bound the explicit read, and downgrade
        // event-derived offsets and input identity if evidence beyond the
        // bound is unavailable.
        const MAX: u64 = 64 * 1024 * 1024;
        let lines = io::BufReader::new((&events.file).take(MAX));
        for line in lines.split(b'\n') {
            let line = line?;
            let Ok(event) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if let Some(reason) = event["stop_reason"]
                .as_str()
                .or(event["report"]["stop_reason"].as_str())
            {
                facts.stop = Some(reason.to_owned());
            }
            if matches!(
                event["event"].as_str(),
                Some("capture_health" | "source_failed")
            ) && let Some(code) = event["code"].as_str()
                && facts.health.len() < 64
            {
                let source = event["source"].as_str().unwrap_or("session");
                facts
                    .health
                    .insert((source.into(), code.into()), event.clone());
            }
            // The last input the helper bound. A switch to the backup reports
            // none until that device starts, which drops the preferred one.
            if matches!(
                event["event"].as_str(),
                Some("capture_started" | "microphone_started" | "microphone_switching")
            ) {
                facts.microphone = Some((
                    event["effective_microphone_uid"].clone(),
                    event["effective_microphone_name"].clone(),
                ));
            }
            let index = match event["source"].as_str() {
                Some("microphone") => 0,
                Some("system") => 1,
                _ => continue,
            };
            if event["event"] == "first_buffer" && !facts.first_seen[index] {
                facts.first_seen[index] = true;
                facts.offsets[index] = event["start_offset_ms"].as_i64();
            }
            if matches!(
                event["code"].as_str(),
                Some("missing_timestamp" | "short_write")
            ) {
                facts.unaligned[index] = true;
            }
        }
        if events.metadata.len() > MAX {
            facts.unaligned = [true; 2];
            facts.microphone = None;
        }
        Ok(facts)
    }
}

fn stop_reason(reason: &str) -> Option<CaptureStopReason> {
    serde_json::from_value(json!(reason)).ok()
}

#[derive(Default)]
struct EventFacts {
    offsets: [Option<i64>; 2],
    first_seen: [bool; 2],
    unaligned: [bool; 2],
    stop: Option<String>,
    health: std::collections::BTreeMap<(String, String), Value>,
    /// Effective microphone UID and name.
    microphone: Option<(Value, Value)>,
}

#[async_trait]
impl CaptureRecoveryAccess for Access {
    fn session_ids(&self) -> Result<Vec<CaptureSessionId>, CapabilityError> {
        if self.lock.lock.is_none() {
            return Ok(vec![]);
        }
        let Some(captures) = optional(directory(&self.lock.root, &["captures"], false))
            .map_err(CapabilityError::new)?
        else {
            return Ok(vec![]);
        };
        let mut ids = Vec::new();
        for entry in Dir::read_from(&captures).map_err(CapabilityError::new)? {
            let entry = entry.map_err(CapabilityError::new)?;
            if matches!(entry.file_type(), FileType::Directory | FileType::Unknown)
                && let Some(id) = entry
                    .file_name()
                    .to_str()
                    .ok()
                    .and_then(|name| CaptureSessionId::parse(name).ok())
            {
                ids.push(id);
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    fn inspect(
        &self,
        id: &CaptureSessionId,
    ) -> Result<Option<InterruptedCapture>, CapabilityError> {
        match self.evidence(id, false) {
            Ok(evidence) => Ok(evidence.map(|evidence| evidence.summary(id))),
            // A hostile member never makes the rest of the recovery list unavailable.
            Err(error) if unsafe_entry(&error) => Ok(None),
            Err(error) => Err(CapabilityError::new(error)),
        }
    }

    async fn prepare(&self, id: &CaptureSessionId) -> Result<ImportBundle, CapabilityError> {
        if !self.exclusive || self.lock.lock.is_none() {
            return Err(CapabilityError::message(
                "recovery needs the exclusive capture lease",
            ));
        }
        let evidence = self
            .evidence(id, true)
            .map_err(CapabilityError::new)?
            .ok_or_else(|| CapabilityError::message("capture is no longer eligible"))?;
        let events = evidence.event_facts().map_err(CapabilityError::new)?;
        let summary = evidence.summary(id);
        let recording_id = id.recording_id();
        let mut warnings = vec![
            "Recovered capture; source coverage may be partial and timeline gaps may be unknown"
                .into(),
        ];
        let mut tracks = Vec::new();
        for (kind, source, file) in &evidence.audio {
            let original = &evidence.report["sourceAlignment"][source];
            let event_index = usize::from(*kind == TrackKind::System);
            let mut track = crate::artifacts::track_from_metadata(
                evidence.path.join(
                    file.as_ref()
                        .map_or_else(|| format!("{source}-raw.caf"), |file| file.name.clone()),
                ),
                &recording_id,
                kind.clone(),
                original,
                file.as_ref().map(|file| &file.metadata),
            );
            if original.get("startOffsetMs").is_none() && !events.unaligned[event_index] {
                track.start_offset_ms = events.offsets[event_index].filter(|offset| *offset >= 0);
            } else if events.unaligned[event_index] {
                track.start_offset_ms = None;
            }
            track.provenance["ownership"] = json!("application_owned");
            track.provenance["unmapped_capture_gaps"] = json!(
                original["timelineFrameCount"].as_u64().is_none()
                    || original["gaps"].is_string()
                    || events.unaligned[event_index]
            );
            track.available = false;
            if let Some(file) = file
                .as_ref()
                .filter(|file| file.metadata.len() > 0 && original["readable"] != false)
            {
                match probe_file(file).await {
                    Ok((probe, hash)) => {
                        track.available = true;
                        track.duration_ms = probe["duration_ms"].as_i64();
                        track.sample_rate = probe["sample_rate"].as_u64().map(|rate| rate as u32);
                        track.provenance["probe"] = probe;
                        track.provenance["content_sha256"] = json!(hash);
                    }
                    Err(error) => warnings.push(format!("{source}: {error}")),
                }
            }
            if !track.available {
                warnings.push(format!("{source}: no readable retained audio"));
            }
            if track.start_offset_ms.is_none() {
                warnings.push(format!("{source}: alignment unknown"));
            }
            tracks.push(track);
        }
        if !tracks.iter().any(|track| track.available) {
            return Err(CapabilityError::message(warnings.join(". ")));
        }
        for file in &evidence.sidecars {
            file.file.sync_all().map_err(CapabilityError::new)?;
        }
        let captures =
            directory(&self.lock.root, &["captures"], false).map_err(CapabilityError::new)?;
        for dir in [&evidence.directory, &captures, &self.lock.root] {
            dir.sync_all().map_err(CapabilityError::new)?;
        }
        self.recheck(id, &evidence).map_err(CapabilityError::new)?;
        let reason = evidence.reason().or(events.stop.as_deref());
        if let Some(reason) =
            reason.filter(|reason| stop_reason(reason).is_none_or(CaptureStopReason::is_abnormal))
        {
            warnings.push(format!("capture stopped ({reason})"));
        }
        let mut capture = evidence.report.as_object().cloned().unwrap_or_default();
        capture.insert("stop_reason".into(), json!(reason));
        capture.insert("recovered".into(), json!(true));
        capture.insert(
            "requestedMicrophoneUID".into(),
            json!(evidence.request.microphone_uid),
        );
        capture.insert(
            "backupMicrophoneUID".into(),
            json!(evidence.request.backup_microphone_uid),
        );
        capture.insert(
            "requestedSystemAudio".into(),
            json!(evidence.request.system_audio),
        );
        if let Some((uid, name)) = events.microphone {
            // A report can explicitly settle on no input. Only a matching event
            // can provide the missing name for a device the report identified.
            if !capture.contains_key("effectiveMicrophoneUID")
                && !capture.contains_key("effectiveMicrophoneName")
            {
                capture.insert("effectiveMicrophoneUID".into(), uid.clone());
            }
            if uid.as_str().is_some_and(|uid| !uid.trim().is_empty())
                && capture.get("effectiveMicrophoneUID") == Some(&uid)
                && capture
                    .get("effectiveMicrophoneName")
                    .and_then(Value::as_str)
                    .is_none_or(|name| name.trim().is_empty())
                && name.as_str().is_some_and(|name| !name.trim().is_empty())
            {
                capture.insert("effectiveMicrophoneName".into(), name);
            }
        }
        if !capture.contains_key("health_events") && !events.health.is_empty() {
            capture.insert(
                "health_events".into(),
                json!(events.health.into_values().collect::<Vec<_>>()),
            );
        }
        Ok(ImportBundle {
            recording: Recording {
                id: recording_id,
                source_key: id.source_key(),
                source_kind: "meeting".into(),
                source_title: summary.title,
                title_override: None,
                generated_title: None,
                created_at: summary.created_at,
                duration_ms: evidence.manifest["meeting"]["durationMs"]
                    .as_i64()
                    .filter(|duration| *duration >= 0),
                metadata: json!({
                    "source_id": id, "source_folder": evidence.path, "manifest": evidence.manifest,
                    "capture": capture, "state": "recovered_partial", "capture_mode": summary.mode,
                    "app_fallback_title": evidence.request.app_fallback_title,
                    "requested_final_transcription": evidence.request.final_transcription,
                    "imported_claims_verified": false,
                }),
            },
            tracks,
            segments: vec![],
            original: json!({"manifest": evidence.manifest, "transcript": null, "metadata": evidence.report, "controller_stop": evidence.controller}),
            warnings,
        })
    }
}

fn unsafe_entry(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR))
        || error.kind() == io::ErrorKind::InvalidData
}

async fn probe_file(file: &EvidenceFile) -> Result<(Value, String), CapabilityError> {
    let handle = file.file.try_clone().map_err(CapabilityError::new)?;
    let probe = crate::audio::probe_retained(handle).await?;
    if probe["duration_ms"]
        .as_i64()
        .is_none_or(|duration| duration <= 0)
    {
        return Err(CapabilityError::message(
            "retained audio has no measurable duration",
        ));
    }
    let mut handle = file.file.try_clone().map_err(CapabilityError::new)?;
    let fingerprint = tokio::task::spawn_blocking(move || {
        handle.sync_all()?;
        handle.rewind()?;
        let mut digest = Sha256::new();
        io::copy(&mut handle, &mut digest)?;
        Ok::<_, io::Error>(hex::encode(digest.finalize()))
    })
    .await
    .map_err(CapabilityError::new)?
    .map_err(CapabilityError::new)?;
    Ok((probe, fingerprint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_start_cancels_a_discovery_holding_the_read_lease() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        drop(CaptureLock::for_recording(root).unwrap());
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let priority = CaptureDiscoveryPriority::default();
        let bridge = NativeBridge::new(root.join("unused-helper"), root.into());
        let (entered, ready) = tokio::sync::oneshot::channel();
        let scan = priority
            .spawn(&runtime, async move {
                let _access = bridge.read_access().await.unwrap().unwrap();
                entered.send(()).unwrap();
                std::future::pending::<()>().await;
            })
            .unwrap();
        runtime.block_on(async {
            ready.await.unwrap();
            let lease =
                tokio::time::timeout(Duration::from_secs(2), priority.acquire_capture(root))
                    .await
                    .unwrap()
                    .unwrap();
            assert!(scan.await.unwrap_err().is_cancelled());
            assert!(CaptureLock::open(root, false, false).unwrap().is_none());
            drop(lease);
        });
    }

    #[tokio::test]
    async fn helper_keeps_capture_lease_after_controller_reference_drops() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let lease = CaptureLock::for_recording(root).unwrap();
        let mut command = Command::new("/bin/sh");
        lease.inherit_in(&mut command);
        let mut helper = command
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = helper.stdin.take().unwrap();
        drop(lease);
        assert!(CaptureLock::open(root, false, false).unwrap().is_none());
        drop(stdin);
        helper.wait().await.unwrap();
        assert!(CaptureLock::open(root, false, true).unwrap().is_some());
    }
}
