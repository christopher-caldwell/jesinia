//! Read-side inspection of a single database-attributed capture directory.
use super::*;
use crate::cleanup::observation::{open_root, reference_target};
use jesinia_application::storage::content::{
    audio::{AUDIO_REFERENCE_BATCH_SIZE, ContentAudioLocator, ContentAudioReference},
    capture_inventory::{
        CaptureArtifactKind, CaptureArtifactObservation, CaptureArtifactReview,
        CaptureArtifactState, CaptureFilesystemEvidence, CaptureInventoryStatus,
        CaptureSourceInspection, CaptureSourceInspectionStart, CaptureSourceScan,
        CaptureSourceTarget,
    },
    inventory::ContentInventoryScope,
};
use rustix::fs::{AtFlags, statat};

const DIRECTORY_LOOKAHEAD: usize = 65;
const SIDECAR_BYTES: u64 = 1024 * 1024;
const SOURCE_HASH_BYTES: u64 = 32 * 1024 * 1024;
mod folder;
pub use folder::LocalRecordingFolders;
mod publish;
pub use publish::LocalTranscriptSnapshots;
mod snapshot;
use snapshot::{SnapshotEntry, snapshot_entry};

/// The imported playback derivative a capture folder can hold.
const PLAYBACK: &str = "meeting-playback.m4a";

const KNOWN: [(&str, CaptureArtifactKind); 12] = {
    use CaptureArtifactKind::*;
    [
        ("session.json", Request),
        (MANIFEST, Manifest),
        (REPORT, Report),
        ("transcript.json", Transcript),
        (CONTROLLER, Controller),
        (EVENTS, Events),
        ("microphone-raw.caf", MicrophoneAudio),
        ("microphone-raw.m4a", MicrophoneAudio),
        ("microphone.m4a", MicrophoneAudio),
        ("system-raw.caf", SystemAudio),
        ("system-raw.m4a", SystemAudio),
        ("system.m4a", SystemAudio),
    ]
};

pub(super) fn is_capture_audio_name(name: &str) -> bool {
    KNOWN
        .iter()
        .any(|(leaf, kind)| *leaf == name && kind.is_source_audio())
}

pub struct LocalCaptureSourceInspection {
    root: PathBuf,
}

impl LocalCaptureSourceInspection {
    /// The caller supplies the already selected absolute storage root.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

#[async_trait]
impl CaptureSourceInspection for LocalCaptureSourceInspection {
    async fn start_capture_source_inventory(
        &self,
        target: CaptureSourceTarget,
    ) -> Result<CaptureSourceInspectionStart, CapabilityError> {
        let CaptureSourceTarget {
            session,
            scope,
            saved_folder,
            locators,
            truncated,
        } = target;
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || {
            let unresolved_locators = locators
                .iter()
                .any(|locator| locator.intentional_removal_plan_id.is_none());
            let finished = |status| {
                let mut evidence = CaptureFilesystemEvidence::with_status(status);
                evidence.locator_inventory_partial = truncated;
                evidence.unreconciled_source_locators = unresolved_locators;
                CaptureSourceInspectionStart::Finished(evidence)
            };
            let expected = root.join("captures").join(session.as_str());
            if saved_folder.is_some_and(|folder| Path::new(&folder) != expected) {
                return finished(CaptureInventoryStatus::Conflicting);
            }
            Scan::start(root, session, scope, locators, truncated, &finished)
                .unwrap_or_else(|_| finished(CaptureInventoryStatus::Uncertain))
        })
        .await
        .map_err(CapabilityError::new)
    }
}

struct Sample {
    name: &'static str,
    kind: CaptureArtifactKind,
    state: CaptureArtifactState,
    metadata: Option<Metadata>,
    frozen_transcription: bool,
}

struct Scan {
    root: PathBuf,
    session: CaptureSessionId,
    scope: ContentInventoryScope,
    lock: CaptureLock,
    captures_metadata: Metadata,
    session_metadata: Metadata,
    locators: Vec<ContentAudioLocator>,
    samples: Vec<Sample>,
    truncated: bool,
    has_unattributed_entries: bool,
    directory_limit: bool,
    reference_uncertainty: bool,
    external_references: bool,
}

impl Scan {
    fn start(
        root: PathBuf,
        session: CaptureSessionId,
        scope: ContentInventoryScope,
        locators: Vec<ContentAudioLocator>,
        truncated: bool,
        finished: &impl Fn(CaptureInventoryStatus) -> CaptureSourceInspectionStart,
    ) -> io::Result<CaptureSourceInspectionStart> {
        use CaptureInventoryStatus::*;
        let root_file = open_root(&root)?;
        let Some(lock) = CaptureLock::open_root(root_file, false, false)? else {
            return Ok(finished(Busy));
        };
        let Some(captures) = optional(directory(&lock.root, &["captures"], false))? else {
            return Ok(finished(Absent));
        };
        let Some(initial) = optional(directory(&captures, &[session.as_str()], false))? else {
            return Ok(finished(Absent));
        };
        let device = lock.root.metadata()?.dev();
        let captures_metadata = captures.metadata()?;
        let session_metadata = initial.metadata()?;
        if [&captures_metadata, &session_metadata]
            .iter()
            .any(|meta| meta.dev() != device || meta.uid() != unsafe { libc::geteuid() })
        {
            return Ok(finished(Conflicting));
        }
        let directory = directory(&lock.root, &["captures", session.as_str()], false)?;
        if !same_evidence(&directory.metadata()?, &session_metadata) {
            return Ok(finished(Changed));
        }

        let others = other_entries(&directory, &session)?;

        let mut remaining = SOURCE_HASH_BYTES;
        let session_path = root.join("captures").join(session.as_str());
        let snapshots = snapshot::NAMES.iter().filter(|name| {
            matches!(
                snapshot_entry(&directory, name, device, &session),
                SnapshotEntry::Owned(_)
            )
        });
        let samples = KNOWN
            .iter()
            .copied()
            .chain(snapshots.map(|&name| (name, CaptureArtifactKind::TranscriptSnapshot)))
            .map(|(name, kind)| {
                let path = session_path.join(name);
                let matches = locators
                    .iter()
                    .filter(|locator| same_path(locator.reference.path.as_deref(), &path));
                sample(
                    &directory,
                    &session,
                    name,
                    kind,
                    device,
                    matches,
                    &mut remaining,
                )
            })
            .collect();
        Ok(CaptureSourceInspectionStart::Scan(Box::new(Self {
            root,
            session,
            scope,
            lock,
            captures_metadata,
            session_metadata,
            locators,
            samples,
            truncated,
            has_unattributed_entries: others.unrecognized,
            directory_limit: others.limit,
            reference_uncertainty: false,
            external_references: false,
        })))
    }

    fn recheck_session(&self) -> io::Result<File> {
        let current_root = open_root(&self.root)?;
        let captures = directory(&current_root, &["captures"], false)?;
        let current = directory(&captures, &[self.session.as_str()], false)?;
        let marker = open_file(&current_root, "capture.lock")?.metadata()?;
        check_file(&marker)?;
        let held = self.lock.lock.as_ref().ok_or_else(changed)?;
        if !same_file(&current_root.metadata()?, &self.lock.root.metadata()?)
            || !same_file(&marker, &held.metadata()?)
            || !same_file(&captures.metadata()?, &self.captures_metadata)
            || !same_evidence(&current.metadata()?, &self.session_metadata)
        {
            return Err(changed());
        }
        Ok(current)
    }

    fn observe_reference(&mut self, reference: &ContentAudioReference) {
        let Some(raw) = reference.path.as_deref().filter(|path| !path.is_empty()) else {
            self.reference_uncertainty = true;
            return;
        };
        let path = Path::new(raw);
        if !path.is_absolute() {
            self.reference_uncertainty = true;
            return;
        }
        let Ok(relative) = path.strip_prefix(&self.root) else {
            self.external_references = true;
            return;
        };
        // Confirm a lexical duplicate before probing. This also works if a
        // conflicting locator points to an absent name.
        let known = self.root.join("captures").join(self.session.as_str());
        let own = self
            .locators
            .iter()
            .any(|locator| locator.reference == *reference);
        if own
            && self
                .samples
                .iter()
                .any(|sample| known.join(sample.name) == path)
        {
            return;
        }
        let result = reference_target(&self.lock.root, relative, path);
        match result {
            Ok((resolved, physical, symbolic)) => {
                let mut matched = false;
                for sample in &mut self.samples {
                    let matches = known.join(sample.name) == resolved
                        || physical.is_some_and(|key| {
                            sample
                                .metadata
                                .as_ref()
                                .is_some_and(|meta| key == (meta.dev(), meta.ino()))
                        });
                    matched |= matches;
                    if matches
                        && matches!(
                            sample.state,
                            CaptureArtifactState::Observed
                                | CaptureArtifactState::VerifiedSource
                                | CaptureArtifactState::Unattributed
                        )
                    {
                        sample.state = CaptureArtifactState::Shared;
                    }
                }
                self.reference_uncertainty |= symbolic && !matched;
            }
            Err(_) => self.reference_uncertainty = true,
        }
    }

    fn report(mut self) -> CaptureFilesystemEvidence {
        use CaptureArtifactState::*;
        if let Ok(current) = self.recheck_session() {
            // A file can gain a link without its folder changing.
            match other_entries(&current, &self.session) {
                Ok(others) => {
                    self.has_unattributed_entries |= others.unrecognized;
                    self.directory_limit |= others.limit;
                }
                Err(_) => self.has_unattributed_entries = true,
            }
            for sample in &mut self.samples {
                if !sample.still_observed(&current) {
                    sample.state = Changed;
                }
            }
        } else {
            return CaptureFilesystemEvidence::with_status(CaptureInventoryStatus::Changed);
        }
        let requests = self
            .samples
            .iter()
            .any(|sample| sample.kind == CaptureArtifactKind::Request && sample.state == Observed);
        let audio = self.samples.iter().any(|sample| {
            sample.kind.is_source_audio()
                && matches!(
                    sample.state,
                    VerifiedSource | Unattributed | Shared | ReadLimit
                )
                && sample.metadata.as_ref().is_some_and(|meta| meta.len() > 0)
        });
        let conflicting = self
            .samples
            .iter()
            .any(|sample| sample.state == Conflicting);
        let changed_name = self.samples.iter().any(|sample| sample.state == Changed);
        let status = if conflicting {
            CaptureInventoryStatus::Conflicting
        } else if changed_name {
            CaptureInventoryStatus::Changed
        } else if !requests {
            CaptureInventoryStatus::Uncertain
        } else {
            CaptureInventoryStatus::Observed
        };
        let session_path = self.root.join("captures").join(self.session.as_str());
        let unreconciled = self.locators.iter().any(|locator| {
            locator.intentional_removal_plan_id.is_none()
                && !self.samples.iter().any(|sample| {
                    sample.kind.is_source_audio()
                        && sample.state == VerifiedSource
                        && same_path(
                            locator.reference.path.as_deref(),
                            &session_path.join(sample.name),
                        )
                })
        });
        let transcript_sidecar_observed = self.samples.iter().any(|sample| {
            sample.kind == CaptureArtifactKind::Transcript
                && matches!(sample.state, Observed | Shared)
        });
        let frozen_transcription_request_observed = self.samples.iter().any(|sample| {
            sample.kind == CaptureArtifactKind::Request
                && sample.state == Observed
                && sample.frozen_transcription
        });
        CaptureFilesystemEvidence {
            status,
            artifacts: self
                .samples
                .into_iter()
                .map(|sample| CaptureArtifactObservation {
                    kind: sample.kind,
                    state: sample.state,
                    review: review_kind(sample.kind, self.scope),
                })
                .collect(),
            unattributed_entries: self.has_unattributed_entries,
            directory_limit_reached: self.directory_limit,
            locator_inventory_partial: self.truncated,
            unreconciled_source_locators: unreconciled,
            reference_walk_complete_within_root: !self.reference_uncertainty && !changed_name,
            external_references_uninspected: self.external_references,
            transcript_sidecar_observed,
            recovery_inputs_observed: requests && audio && !conflicting && !changed_name,
            frozen_transcription_request_observed,
        }
    }
}

#[async_trait]
impl CaptureSourceScan for Scan {
    async fn observe_references(
        mut self: Box<Self>,
        references: Vec<ContentAudioReference>,
    ) -> Result<Box<dyn CaptureSourceScan>, CapabilityError> {
        if references.len() > AUDIO_REFERENCE_BATCH_SIZE {
            return Err(CapabilityError::message(
                "capture reference batch exceeds bound",
            ));
        }
        let scan = tokio::task::spawn_blocking(move || {
            for reference in &references {
                self.observe_reference(reference);
            }
            self
        })
        .await
        .map_err(CapabilityError::new)?;
        Ok(scan)
    }

    async fn finish(self: Box<Self>) -> Result<CaptureFilesystemEvidence, CapabilityError> {
        tokio::task::spawn_blocking(move || self.report())
            .await
            .map_err(CapabilityError::new)
    }
}

fn same_path(raw: Option<&str>, candidate: &Path) -> bool {
    raw.is_some_and(|raw| std::ffi::OsStr::new(raw) == candidate.as_os_str())
}

fn review_kind(kind: CaptureArtifactKind, scope: ContentInventoryScope) -> CaptureArtifactReview {
    use CaptureArtifactReview::*;
    if kind.is_source_audio() {
        match scope {
            ContentInventoryScope::TranscriptOnly => PreserveSourceAudio,
            ContentInventoryScope::WholeRecording => ReviewSourceOwnership,
        }
    } else if matches!(
        kind,
        CaptureArtifactKind::Transcript | CaptureArtifactKind::TranscriptSnapshot
    ) {
        ReviewTranscriptCopy
    } else {
        ReviewRecoveryEvidence
    }
}

fn sample<'a>(
    dir: &File,
    session: &CaptureSessionId,
    name: &'static str,
    kind: CaptureArtifactKind,
    device: u64,
    mut locators: impl Iterator<Item = &'a ContentAudioLocator>,
    remaining: &mut u64,
) -> Sample {
    use CaptureArtifactState::*;
    let mut sample = Sample {
        name,
        kind,
        state: Uncertain,
        metadata: None,
        frozen_transcription: false,
    };
    let stat = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => {
            sample.state = Absent;
            return sample;
        }
        Err(_) => return sample,
    };
    if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink {
        sample.state = Alias;
        return sample;
    }
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_dev as u64 != device
    {
        sample.state = Conflicting;
        return sample;
    }
    if stat.st_nlink != 1 {
        sample.state = HardLinked;
        return sample;
    }
    let Ok(Some(file)) = EvidenceFile::open(dir, name) else {
        return sample;
    };
    if (stat.st_dev as u64, stat.st_ino) != (file.metadata.dev(), file.metadata.ino()) {
        sample.state = Changed;
        return sample;
    }
    sample.state = if kind.is_source_audio() {
        audio_state(&file, kind, &mut locators, remaining)
    } else {
        sidecar_state(&file, kind, session, &mut sample.frozen_transcription)
    };
    sample.metadata = Some(file.metadata);
    sample
}

impl Sample {
    fn still_observed(&self, directory: &File) -> bool {
        if let Some(initial) = &self.metadata {
            return EvidenceFile::open(directory, self.name)
                .ok()
                .flatten()
                .is_some_and(|latest| same_evidence(initial, &latest.metadata));
        }
        self.state != CaptureArtifactState::Absent
            || matches!(
                statat(directory, self.name, AtFlags::SYMLINK_NOFOLLOW),
                Err(rustix::io::Errno::NOENT)
            )
    }
}

fn audio_state<'a>(
    file: &EvidenceFile,
    kind: CaptureArtifactKind,
    locators: &mut impl Iterator<Item = &'a ContentAudioLocator>,
    remaining: &mut u64,
) -> CaptureArtifactState {
    use CaptureArtifactState::*;
    let Some(locator) = locators.next() else {
        return Unattributed;
    };
    if locators.next().is_some() {
        return Shared;
    }
    let expected_kind = if kind == CaptureArtifactKind::MicrophoneAudio {
        "microphone"
    } else {
        "system"
    };
    if locator.ownership.as_deref() != Some("application_owned")
        || locator.track_kind.as_deref() != Some(expected_kind)
        || locator.intentional_removal_plan_id.is_some()
    {
        return Conflicting;
    }
    let (Some(size), Some(modified), Some(hash)) = (
        locator.saved_size_bytes,
        locator.saved_modified_unix_ms,
        locator.saved_sha256.as_deref(),
    ) else {
        return Uncertain;
    };
    let observed_ms = i128::from(file.metadata.mtime()) * 1000
        + i128::from(file.metadata.mtime_nsec()) / 1_000_000;
    if size != file.metadata.len() || i128::from(modified) != observed_ms {
        return Changed;
    }
    let Some(left) = remaining.checked_sub(size.saturating_add(1)) else {
        return ReadLimit;
    };
    *remaining = left;
    let mut digest = Sha256::new();
    match io::copy(&mut (&file.file).take(size.saturating_add(1)), &mut digest) {
        Ok(bytes) if bytes == size && hex::encode(digest.finalize()).eq_ignore_ascii_case(hash) => {
            VerifiedSource
        }
        Ok(_) => Changed,
        Err(_) => Uncertain,
    }
}

fn sidecar_state(
    file: &EvidenceFile,
    kind: CaptureArtifactKind,
    id: &CaptureSessionId,
    frozen_transcription: &mut bool,
) -> CaptureArtifactState {
    use CaptureArtifactKind::*;
    use CaptureArtifactState::*;
    // A long transcript passes the sidecar limit; only its header is read.
    if kind == TranscriptSnapshot {
        use jesinia_application::transcript_snapshot::TranscriptSnapshotContent::Owned;
        return match snapshot::content(&file.file, &file.name, id) {
            Ok(Owned) => Observed,
            Ok(_) => Conflicting,
            Err(_) => Uncertain,
        };
    }
    if file.metadata.len() > SIDECAR_BYTES {
        return ReadLimit;
    }
    if kind == Events {
        let source = io::BufReader::new((&file.file).take(SIDECAR_BYTES + 1));
        let mut total = 0;
        for line in source.split(b'\n') {
            let Ok(line) = line else { return Uncertain };
            total += line.len() as u64 + 1;
            if total > SIDECAR_BYTES + 1 {
                return ReadLimit;
            }
            if !line.is_empty()
                && !serde_json::from_slice::<Value>(&line).is_ok_and(|event| event.is_object())
            {
                return Malformed;
            }
        }
        return Observed;
    }
    let Ok(value) = file.json() else {
        return Uncertain;
    };
    if !value.is_object() {
        return Malformed;
    }
    match kind {
        Request => match serde_json::from_value::<super::Request>(value) {
            Ok(request) if request.id != id.as_str() => Conflicting,
            Ok(request) if request.microphone_uid.is_some() || request.system_audio => {
                *frozen_transcription = !request.final_transcription.is_null();
                Observed
            }
            _ => Malformed,
        },
        Manifest
            if value["schema"] != "com.parakeet.local.capture"
                || value["schemaVersion"] != 1
                || value["meeting"]["id"] != id.as_str() =>
        {
            Conflicting
        }
        Transcript
            if ![
                "transcript",
                "rawTranscript",
                "transcriptSegments",
                "diarizationSegments",
            ]
            .iter()
            .any(|key| !value[*key].is_null()) =>
        {
            Unattributed
        }
        Report | Controller if value.get("id").is_some_and(|value| value != id.as_str()) => {
            Conflicting
        }
        _ => Observed,
    }
}

/// Exact review shares the native layout and sidecar interpretation, but the
/// caller holds the storage lease for both passes. Manual review also holds
/// capture; automatic expiry is limited to published sessions, which capture
/// cannot reopen and recovery excludes by source identity.
pub(crate) fn inspect_exact_capture(
    root: &File,
    library: &jesinia_application::storage::content::removal::OwnedAudioScope,
    capture_marker_present: bool,
    input: &jesinia_application::storage::content::exact_files::ExactCaptureInput,
    scope: ContentInventoryScope,
    pass: jesinia_application::storage::content::exact_files::ExactFilePass,
) -> Result<
    jesinia_application::storage::content::exact_files::ExactCaptureObservation,
    CapabilityError,
> {
    use crate::storage::content_audio::{ExactNameTarget, exact_inventory_name};
    use jesinia_application::storage::content::{
        artifact_inventory::ArtifactNameState, exact_files::ExactCaptureObservation,
    };

    let mut result = ExactCaptureObservation {
        status: CaptureInventoryStatus::Unattributed,
        names: Vec::new(),
        incomplete: true,
        session_stamp: [0; 32],
    };
    if input.anchor.conflicting {
        result.status = CaptureInventoryStatus::Conflicting;
        return Ok(result);
    }
    if input.anchor.external {
        result.status = CaptureInventoryStatus::External;
        return Ok(result);
    }
    let Some(session) = input.anchor.native.as_ref() else {
        return Ok(result);
    };
    let path = ["captures", session.as_str()];
    let relative = format!("captures/{}", session.as_str());
    let selected = Path::new(&library.canonical_root).join(&relative);
    if input
        .anchor
        .saved_folder
        .as_deref()
        .is_some_and(|folder| !same_path(Some(folder), &selected))
    {
        result.status = CaptureInventoryStatus::Conflicting;
        return Ok(result);
    }
    let opened = optional(directory(root, &path, false));
    let folder = match opened {
        Ok(Some(folder)) if capture_marker_present => folder,
        Ok(None) => {
            result.status = CaptureInventoryStatus::Absent;
            return Ok(result);
        }
        _ => {
            result.status = CaptureInventoryStatus::Uncertain;
            return Ok(result);
        }
    };
    let captures = directory(root, &["captures"], false).map_err(CapabilityError::new)?;
    let captures_meta = captures.metadata().map_err(CapabilityError::new)?;
    let metadata = folder.metadata().map_err(CapabilityError::new)?;
    if [&captures_meta, &metadata].iter().any(|meta| {
        meta.dev() != library.root_identity.device || meta.uid() != unsafe { libc::geteuid() }
    }) {
        result.status = CaptureInventoryStatus::Conflicting;
        return Ok(result);
    }
    let stamp = crate::cleanup::signature;
    let unknown = other_entries(&folder, session)
        .map_err(CapabilityError::new)?
        .any();
    let mut session_stamp = Sha256::new();
    session_stamp.update(format!(
        "{:?}{:?}",
        (captures_meta.dev(), captures_meta.ino()),
        stamp(&metadata)
    ));
    // Unsafe evidence must also differ between the passes of one review,
    // even when the folder itself didn't change.
    if unknown {
        session_stamp.update(b"unrecognized");
    }
    // Listed only when present, so reviews saved without one stay current. An
    // unowned entry is already counted as unknown.
    let mut snapshots = Vec::new();
    for name in snapshot::NAMES {
        match snapshot_entry(&folder, name, library.root_identity.device, session) {
            SnapshotEntry::Owned(_) => snapshots.push(name),
            SnapshotEntry::NotStarted(left) => {
                session_stamp.update(format!("{name}{:?}", stamp(&left)));
            }
            SnapshotEntry::Absent | SnapshotEntry::Unowned => {}
        }
    }
    result.session_stamp = session_stamp.finalize().into();
    result.status = CaptureInventoryStatus::Observed;
    result.incomplete = !input.audio.truncated_recordings.is_empty() || unknown;
    let mut native_identity = false;
    let mut anchor_conflict = false;

    for (name, kind) in KNOWN {
        let name_path = format!("{relative}/{name}");
        let stored_path = selected.join(name);
        let state = exact_inventory_name(
            root,
            library.root_identity,
            ExactNameTarget {
                relative: &name_path,
                private: false,
                expected_parent: None,
                pass,
            },
            |file, file_metadata| {
                if kind.is_source_audio() {
                    if !input.locators_proven {
                        return Err(ArtifactNameState::Uncertain);
                    }
                    return exact_source_hash(
                        file_metadata,
                        kind,
                        session,
                        &stored_path,
                        &input.audio,
                    )
                    .map(Some);
                }
                if !matches!(
                    kind,
                    CaptureArtifactKind::Request | CaptureArtifactKind::Manifest
                ) && (!native_identity || anchor_conflict)
                {
                    return Err(ArtifactNameState::Uncertain);
                }
                let file = EvidenceFile {
                    name: name.into(),
                    file: file.try_clone().map_err(|_| ArtifactNameState::Uncertain)?,
                    metadata: file_metadata.clone(),
                };
                match sidecar_state(&file, kind, session, &mut false) {
                    CaptureArtifactState::Observed => Ok(None),
                    CaptureArtifactState::Conflicting => Err(ArtifactNameState::Conflict),
                    CaptureArtifactState::ReadLimit => Err(ArtifactNameState::ReadLimit),
                    _ => Err(ArtifactNameState::Uncertain),
                }
            },
        );
        if matches!(
            kind,
            CaptureArtifactKind::Request | CaptureArtifactKind::Manifest
        ) {
            native_identity |= state.state == ArtifactNameState::Verified;
            anchor_conflict |= matches!(
                state.state,
                ArtifactNameState::Conflict
                    | ArtifactNameState::Changed
                    | ArtifactNameState::SymbolicLink
                    | ArtifactNameState::Shared
            );
        }
        result.incomplete |= !matches!(
            state.state,
            ArtifactNameState::Absent
                | ArtifactNameState::Verified
                | ArtifactNameState::PresentUnverified
        );
        result.names.push((kind, review_kind(kind, scope), state));
    }
    // The header ties a snapshot to this capture, so it doesn't need the
    // sidecars, which transcript deletion erases.
    for name in snapshots {
        let kind = CaptureArtifactKind::TranscriptSnapshot;
        let name_path = format!("{relative}/{name}");
        let state = exact_inventory_name(
            root,
            library.root_identity,
            ExactNameTarget {
                relative: &name_path,
                private: false,
                expected_parent: None,
                pass,
            },
            |file, _| {
                use jesinia_application::transcript_snapshot::TranscriptSnapshotContent::Owned;
                match snapshot::content(file, name, session) {
                    Ok(Owned) => Ok(None),
                    Ok(_) => Err(ArtifactNameState::Conflict),
                    Err(_) => Err(ArtifactNameState::Uncertain),
                }
            },
        );
        result.incomplete |= !matches!(
            state.state,
            ArtifactNameState::Verified | ArtifactNameState::PresentUnverified
        );
        result.names.push((kind, review_kind(kind, scope), state));
    }
    if !same_evidence(
        &metadata,
        &directory(root, &path, false)
            .and_then(|dir| dir.metadata())
            .map_err(CapabilityError::new)?,
    ) || !same_file(
        &captures_meta,
        &directory(root, &["captures"], false)
            .and_then(|dir| dir.metadata())
            .map_err(CapabilityError::new)?,
    ) {
        return Err(CapabilityError::message(
            "capture namespace changed during exact review",
        ));
    }
    // Active source locators without a recognized, verified name remain
    // unresolved even if every inspected name was absent.
    if pass == jesinia_application::storage::content::exact_files::ExactFilePass::VerifyContent {
        let mut unmatched = input
            .audio
            .targets
            .iter()
            .filter(|locator| locator.intentional_removal_plan_id.is_none());
        result.incomplete |= unmatched.any(|locator| {
            !result.names.iter().any(|(kind, _, evidence)| {
                kind.is_source_audio()
                    && evidence.verified.as_ref().is_some_and(|file| {
                        let expected = Path::new(&library.canonical_root).join(&file.relative_path);
                        same_path(locator.reference.path.as_deref(), &expected)
                    })
            })
        });
        if anchor_conflict {
            result.status = CaptureInventoryStatus::Conflicting;
        }
    }
    Ok(result)
}

/// What a capture folder holds beyond the names Jesinia recognizes.
#[derive(Default)]
struct OtherEntries {
    unrecognized: bool,
    /// The listing was cut off, so nothing can be said about the rest.
    limit: bool,
}

impl OtherEntries {
    fn any(&self) -> bool {
        self.unrecognized || self.limit
    }
}

/// The one inventory of unknown names that capture inventory, removal review
/// and the folder resolver share.
fn other_entries(folder: &File, session: &CaptureSessionId) -> io::Result<OtherEntries> {
    let device = folder.metadata()?.dev();
    let mut found = OtherEntries::default();
    for (index, entry) in Dir::read_from(folder)?
        .take(DIRECTORY_LOOKAHEAD)
        .enumerate()
    {
        if index + 1 == DIRECTORY_LOOKAHEAD {
            found.limit = true;
            break;
        }
        let entry = entry?;
        let name = entry.file_name();
        if !matches!(name.to_bytes(), b"." | b"..")
            && !KNOWN
                .iter()
                .any(|(known, _)| known.as_bytes() == name.to_bytes())
            && !is_finder_metadata(folder, name, device)
            && !is_snapshot(folder, name, device, session)
        {
            found.unrecognized = true;
        }
    }
    Ok(found)
}

/// A reserved name counts as known only while its content proves it.
fn is_snapshot(
    folder: &File,
    name: &std::ffi::CStr,
    device: u64,
    session: &CaptureSessionId,
) -> bool {
    snapshot::NAMES.iter().any(|reserved| {
        reserved.as_bytes() == name.to_bytes()
            && !matches!(
                snapshot_entry(folder, reserved, device, session),
                SnapshotEntry::Unowned
            )
    })
}

/// Finder writes `.DS_Store` into folders it shows. That exact name is ignored
/// while it is an ordinary file of ours with one link on the folder's volume.
/// It is only examined by name: never opened, followed, moved or deleted.
fn is_finder_metadata(folder: &File, name: &std::ffi::CStr, device: u64) -> bool {
    name.to_bytes() == b".DS_Store"
        && statat(folder, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|stat| {
            FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
                && stat.st_nlink == 1
                && stat.st_dev as u64 == device
                && stat.st_uid == unsafe { libc::geteuid() }
        })
}

fn exact_source_hash<'a>(
    metadata: &Metadata,
    kind: CaptureArtifactKind,
    session: &CaptureSessionId,
    saved_path: &Path,
    inventory: &'a jesinia_application::storage::content::audio::ContentAudioInventory,
) -> Result<&'a str, jesinia_application::storage::content::artifact_inventory::ArtifactNameState> {
    use jesinia_application::storage::content::artifact_inventory::ArtifactNameState::*;
    if !inventory.truncated_recordings.is_empty() {
        return Err(Uncertain);
    }
    let mut locators = inventory
        .targets
        .iter()
        .filter(|locator| same_path(locator.reference.path.as_deref(), saved_path));
    let locator = locators.next().ok_or(Uncertain)?;
    if locators.next().is_some() {
        return Err(Shared);
    }
    let expected_kind = if kind == CaptureArtifactKind::MicrophoneAudio {
        "microphone"
    } else {
        "system"
    };
    if !locator.available
        || locator.ownership.as_deref() != Some("application_owned")
        || locator.track_kind.as_deref() != Some(expected_kind)
        || locator.intentional_removal_plan_id.is_some()
        || locator.reference.recording_id != session.recording_id()
        || locator.source_key != session.source_key()
    {
        return Err(Conflict);
    }
    let (Some(size), Some(modified), Some(hash)) = (
        locator.saved_size_bytes,
        locator.saved_modified_unix_ms,
        locator.saved_sha256.as_deref(),
    ) else {
        return Err(Uncertain);
    };
    let observed_ms =
        i128::from(metadata.mtime()) * 1000 + i128::from(metadata.mtime_nsec()) / 1_000_000;
    if size != metadata.len() || i128::from(modified) != observed_ms {
        return Err(Changed);
    }
    Ok(hash)
}

#[cfg(test)]
mod entry_tests {
    use super::*;

    #[test]
    fn a_cut_off_listing_and_another_volume_are_never_ignored() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join(".DS_Store"), b"view settings").unwrap();
        let folder = File::open(temp.path()).unwrap();
        let device = folder.metadata().unwrap().dev();
        assert!(is_finder_metadata(&folder, c".DS_Store", device));
        // No second volume or account is available, so only the comparison.
        assert!(!is_finder_metadata(&folder, c".DS_Store", device + 1));
        assert!(!is_finder_metadata(&folder, c".ds_store", device));
        let session = CaptureSessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        assert!(!other_entries(&folder, &session).unwrap().any());

        for (name, _) in KNOWN {
            std::fs::write(temp.path().join(name), []).unwrap();
        }
        assert!(!other_entries(&folder, &session).unwrap().any());
        for index in 0..DIRECTORY_LOOKAHEAD {
            std::fs::write(temp.path().join(format!("extra-{index}")), []).unwrap();
        }
        let found = other_entries(&folder, &session).unwrap();
        assert!(found.limit && found.any());
    }
}
