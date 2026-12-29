use super::{LocalStorageInspection, allocated, append_suffix, identity};
use crate::{
    audio::stream_audio_sha256,
    cleanup::{directory, open_file},
};
use parakeet_application::{
    CapabilityError,
    capture::CaptureSessionId,
    storage::content::{
        audio::*,
        evidence::MAX_CONTENT_FACTS_PAGE,
        removal::{OwnedAudioScope, OwnedAudioScopeInspection},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_LOCATOR_COMPONENTS: usize = 32;

#[async_trait::async_trait]
impl ContentAudioInspection for LocalStorageInspection {
    async fn start_content_audio(
        &self,
        targets: Vec<ContentAudioLocator>,
        mode: ContentAudioInspectionMode,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError> {
        validate_targets(&targets, mode)?;
        let storage = self.clone();
        let scan = tokio::task::spawn_blocking(move || {
            let scope = AudioScope::new(&storage).map_err(CapabilityError::new)?;
            AudioScan::new(scope, targets, mode)
        })
        .await
        .map_err(CapabilityError::new)??;
        Ok(Box::new(scan))
    }
}

fn validate_targets(
    targets: &[ContentAudioLocator],
    mode: ContentAudioInspectionMode,
) -> Result<(), CapabilityError> {
    let max_tracks = match mode {
        ContentAudioInspectionMode::Preview => {
            MAX_CONTENT_FACTS_PAGE as usize * MAX_AUDIO_TRACKS_PER_RECORDING
        }
        ContentAudioInspectionMode::ManualRecordingReview => MAX_AUDIO_TRACKS_PER_RECORDING,
    };
    if targets.len() > max_tracks
        || (mode == ContentAudioInspectionMode::ManualRecordingReview
            && targets.first().is_some_and(|first| {
                targets
                    .iter()
                    .any(|target| target.reference.recording_id != first.reference.recording_id)
            }))
    {
        return Err(CapabilityError::message(
            "audio target inventory exceeds its bound",
        ));
    }
    Ok(())
}

#[async_trait::async_trait]
impl OwnedAudioScopeInspection for LocalStorageInspection {
    async fn owned_audio_scope(&self) -> Result<OwnedAudioScope, CapabilityError> {
        let storage = self.clone();
        tokio::task::spawn_blocking(move || AudioScope::new(&storage)?.review_scope())
            .await
            .map_err(CapabilityError::new)?
            .map_err(CapabilityError::new)
    }
}

mod locked;
pub(crate) use locked::{ExactNameTarget, exact_inventory_name, observe_inventory_name};
pub use locked::{LocalAudioPayloadRelease, LocalAudioRemovalLocking};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileStat {
    pub(super) key: AudioPhysicalKey,
    pub(super) bytes: u64,
    allocated: u64,
    pub(super) links: u64,
    pub(super) modified_ns: i128,
    pub(super) changed_ns: i128,
}

impl FileStat {
    pub(super) fn of(meta: &Metadata) -> Self {
        let (device, inode) = identity(meta);
        Self {
            key: AudioPhysicalKey { device, inode },
            bytes: meta.len(),
            allocated: allocated(meta),
            links: meta.nlink(),
            modified_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
            changed_ns: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Location {
    Present {
        canonical: PathBuf,
        kind: AudioLocatorKind,
        stat: FileStat,
    },
    Missing,
    Uncertain(AudioInspectionIssue),
}

impl Location {
    fn file(&self) -> Option<AudioPhysicalKey> {
        match self {
            Self::Present { stat, .. } => Some(stat.key),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct AudioScope {
    selected: PathBuf,
    canonical: PathBuf,
    root: Arc<File>,
    selected_database: PathBuf,
    database_files: [PathBuf; 3],
}

impl AudioScope {
    fn new(storage: &LocalStorageInspection) -> io::Result<Self> {
        let canonical = storage.root.canonicalize()?;
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&canonical)?;
        let database = storage.database.canonicalize()?;
        Ok(Self {
            selected: storage.root.clone(),
            canonical,
            root: Arc::new(root),
            selected_database: storage.database.clone(),
            database_files: [
                append_suffix(&database, "-wal"),
                append_suffix(&database, "-shm"),
                database,
            ],
        })
    }

    fn review_scope(&self) -> io::Result<OwnedAudioScope> {
        let database = self.selected_database.canonicalize()?;
        let meta = fs::symlink_metadata(&database)?;
        if database != self.database_files[2] || !meta.is_file() || !self.still_selected()? {
            return Err(io::Error::other(
                "audio review scope changed or is not a local library",
            ));
        }
        let path_string = |path: &Path| {
            path.to_str()
                .map(str::to_owned)
                .ok_or_else(|| io::Error::other("audio review scope requires UTF-8 paths"))
        };
        Ok(OwnedAudioScope {
            canonical_root: path_string(&self.canonical)?,
            root_identity: FileStat::of(&self.root.metadata()?).key,
            canonical_database: path_string(&database)?,
            database_identity: FileStat::of(&meta).key,
        })
    }

    fn still_selected(&self) -> io::Result<bool> {
        let current = self.selected.canonicalize()?;
        Ok(current == self.canonical
            && identity(&fs::metadata(&current)?) == identity(&self.root.metadata()?))
    }

    fn locate(&self, raw: Option<&str>) -> Location {
        use AudioInspectionIssue::*;
        let Some(raw) = raw.filter(|raw| {
            !raw.is_empty() && raw.len() <= MAX_AUDIO_LOCATOR_BYTES && !raw.contains('\0')
        }) else {
            return Location::Uncertain(InvalidLocator);
        };
        let path = Path::new(raw);
        if !path.is_absolute() || path.components().count() > MAX_LOCATOR_COMPONENTS {
            return Location::Uncertain(InvalidLocator);
        }
        // Tolerate the configured root alias above the selected library,
        // while checking descendant path components against its canonical root.
        let expected = path
            .strip_prefix(&self.selected)
            .map(|relative| self.canonical.join(relative))
            .unwrap_or_else(|_| path.to_path_buf());
        let result = path.canonicalize().and_then(|canonical| {
            let meta = fs::symlink_metadata(&canonical)?;
            Ok((canonical, meta))
        });
        match result {
            Ok((canonical, meta)) if meta.is_file() && canonical.to_str().is_some() => {
                let lexical_alias = raw
                    .split('/')
                    .skip(1)
                    .any(|part| matches!(part, "" | "." | ".."));
                let kind = if !lexical_alias && expected.as_os_str() == canonical.as_os_str() {
                    AudioLocatorKind::Direct
                } else if has_symlink_component(&expected) {
                    AudioLocatorKind::SymbolicAlias
                } else {
                    AudioLocatorKind::PathAlias
                };
                Location::Present {
                    canonical,
                    kind,
                    stat: FileStat::of(&meta),
                }
            }
            Ok(_) => Location::Uncertain(SpecialFile),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if has_symlink_component(&expected) {
                    Location::Uncertain(UnresolvedSymlink)
                } else {
                    Location::Missing
                }
            }
            Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
                Location::Uncertain(UnresolvedSymlink)
            }
            Err(_) => Location::Uncertain(UnreadableLocator),
        }
    }

    fn open_owned(&self, canonical: &Path) -> io::Result<File> {
        let relative = canonical
            .strip_prefix(&self.canonical)
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| io::Error::other("audio is outside the selected root"))?;
        let mut parts = relative.split('/').collect::<Vec<_>>();
        let name = parts
            .pop()
            .ok_or_else(|| io::Error::other("missing audio basename"))?;
        let parent = directory(&self.root, &parts, false)?;
        open_file(&parent, name)
    }

    fn fingerprint(
        &self,
        canonical: &Path,
        expected: &FileStat,
    ) -> Result<String, AudioInspectionIssue> {
        use AudioInspectionIssue::*;
        let check = |file: &File| {
            let meta = file.metadata().map_err(|_| UnreadableLocator)?;
            if !meta.is_file() || FileStat::of(&meta) != *expected {
                return Err(ChangedDuringInspection);
            }
            Ok(())
        };
        let mut file = self
            .open_owned(canonical)
            .map_err(|_| ChangedDuringInspection)?;
        check(&file)?;
        let (digest, bytes) =
            stream_audio_sha256((&mut file).take(expected.bytes)).map_err(|_| UnreadableLocator)?;
        check(&file)?;
        check(
            &self
                .open_owned(canonical)
                .map_err(|_| ChangedDuringInspection)?,
        )?;
        if bytes != expected.bytes {
            return Err(ChangedDuringInspection);
        }
        Ok(digest)
    }
}

fn has_symlink_component(path: &Path) -> bool {
    let mut prefix = PathBuf::new();
    path.components().any(|part| {
        prefix.push(part);
        fs::symlink_metadata(&prefix).is_ok_and(|md| md.is_symlink())
    })
}

pub(super) fn matches_managed_layout(locator: &ContentAudioLocator, relative: &Path) -> bool {
    let Some(relative) = relative.to_str() else {
        return false;
    };
    let parts: Vec<_> = relative.split('/').collect();
    match (locator.source_kind.as_str(), parts.as_slice()) {
        ("meeting", ["captures", session, filename]) => {
            let Ok(session) = CaptureSessionId::parse(session) else {
                return false;
            };
            session.source_key() == locator.source_key
                && session.recording_id() == locator.reference.recording_id
                && matches!(
                    (locator.track_kind.as_deref(), *filename),
                    (
                        Some("microphone"),
                        "microphone-raw.caf" | "microphone-raw.m4a" | "microphone.m4a"
                    ) | (
                        Some("system"),
                        "system-raw.caf" | "system-raw.m4a" | "system.m4a"
                    )
                )
        }
        ("youtube", ["media", video, "source.m4a"]) => {
            !video.is_empty()
                && video
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                && locator.track_kind.as_deref() == Some("file")
                && locator.source_key == format!("youtube:{video}")
                && parakeet_domain::stable_id("recording", &locator.source_key)
                    == locator.reference.recording_id
        }
        _ => false,
    }
}

struct AudioScan {
    scope: AudioScope,
    target_locations: BTreeMap<Option<String>, Location>,
    files: BTreeMap<AudioPhysicalKey, ObservedAudioFile>,
    tracks: Vec<ObservedAudioTrack>,
    changed_files: BTreeSet<AudioPhysicalKey>,
    root_changed: bool,
    examined_references: usize,
    reference_batches: usize,
    unresolved_references: usize,
    changed_references: usize,
}

impl AudioScan {
    fn new(
        scope: AudioScope,
        targets: Vec<ContentAudioLocator>,
        mode: ContentAudioInspectionMode,
    ) -> Result<Self, CapabilityError> {
        let locations = targets
            .iter()
            .map(|target| target.reference.path.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|path| {
                let location = scope.locate(path.as_deref());
                (path, location)
            })
            .collect::<BTreeMap<_, _>>();
        let mut files = BTreeMap::<AudioPhysicalKey, ObservedAudioFile>::new();
        let mut digests = BTreeMap::new();
        let mut hash_budget =
            (mode == ContentAudioInspectionMode::Preview).then_some(MAX_AUDIO_HASH_BYTES);
        let mut tracks = Vec::with_capacity(targets.len());
        let mut changed_files = BTreeSet::new();
        for target in targets {
            if target.intentional_removal_plan_id.is_some() {
                tracks.push(ObservedAudioTrack {
                    reference: target.reference,
                    observation: AudioTrackObservation::IntentionallyRemoved,
                });
                continue;
            }
            let observation = match &locations[&target.reference.path] {
                Location::Missing => AudioTrackObservation::Missing,
                Location::Uncertain(reason) => AudioTrackObservation::Uncertain { reason: *reason },
                Location::Present {
                    stat,
                    canonical,
                    kind,
                } => {
                    let row = files.entry(stat.key).or_insert_with(|| ObservedAudioFile {
                        identity: stat.key,
                        canonical_path: canonical.to_string_lossy().into_owned(),
                        logical_bytes: stat.bytes,
                        allocated_bytes: stat.allocated,
                        hard_links: stat.links,
                        modified_ns: stat.modified_ns,
                        changed_ns: stat.changed_ns,
                        sha256: None,
                        stable: true,
                        reference_count: 0,
                        references: Vec::new(),
                    });
                    let ownership = match assess(&scope, &target, canonical, *kind, stat) {
                        Ok(expected_digest) => {
                            let observed = digests.entry(stat.key).or_insert_with(|| {
                                if let Some(remaining) = &mut hash_budget {
                                    *remaining = remaining
                                        .checked_sub(stat.bytes)
                                        .ok_or(AudioInspectionIssue::HashBudget)?;
                                }
                                scope.fingerprint(canonical, stat)
                            });
                            match observed {
                                Ok(digest) if digest.eq_ignore_ascii_case(expected_digest) => {
                                    row.sha256 = Some(digest.clone());
                                    AudioOwnership::VerifiedAppOwned
                                }
                                Ok(_) => AudioOwnership::Uncertain {
                                    reason: AudioInspectionIssue::ChangedSinceSaved,
                                },
                                Err(reason) => {
                                    if *reason == AudioInspectionIssue::ChangedDuringInspection {
                                        changed_files.insert(stat.key);
                                    }
                                    AudioOwnership::Uncertain { reason: *reason }
                                }
                            }
                        }
                        Err(ownership) => ownership,
                    };
                    AudioTrackObservation::Present {
                        file: stat.key,
                        locator: *kind,
                        ownership,
                    }
                }
            };
            tracks.push(ObservedAudioTrack {
                reference: target.reference,
                observation,
            });
        }

        tracks.sort_by(|a, b| {
            (&a.reference.recording_id, &a.reference.track_id)
                .cmp(&(&b.reference.recording_id, &b.reference.track_id))
        });
        Ok(Self {
            scope,
            target_locations: locations,
            files,
            tracks,
            changed_files,
            root_changed: false,
            examined_references: 0,
            reference_batches: 0,
            unresolved_references: 0,
            changed_references: 0,
        })
    }

    fn observe_batch(&mut self, references: Vec<ContentAudioReference>) {
        self.reference_batches += 1;
        self.examined_references += references.len();
        let locations = references
            .iter()
            .map(|reference| reference.path.as_deref())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|path| (path, self.scope.locate(path)))
            .collect::<BTreeMap<_, _>>();
        self.root_changed |= !self.scope.still_selected().unwrap_or(false);
        // Check the batch before releasing its locators. Only target identities
        // and bounded matching samples survive into the next batch.
        let mut changed_locators = BTreeSet::new();
        for (path, old) in &locations {
            let current = self.scope.locate(*path);
            if self.root_changed || current != *old {
                changed_locators.insert(*path);
                self.changed_files.extend(
                    old.file()
                        .into_iter()
                        .chain(current.file())
                        .filter(|key| self.files.contains_key(key)),
                );
            }
            if let Location::Present { stat, .. } = old
                && let Some(file) = self.files.get(&stat.key)
                && !matches_file_stat(file, stat)
            {
                self.changed_files.insert(stat.key);
            }
        }
        for reference in &references {
            let path = reference.path.as_deref();
            match &locations[&path] {
                Location::Present { stat, kind, .. } => {
                    if let Some(file) = self.files.get_mut(&stat.key) {
                        file.reference_count += 1;
                        if file.references.len() < MAX_AUDIO_REFERENCE_SAMPLES {
                            file.references.push(ObservedAudioReference {
                                reference: reference.clone(),
                                locator: *kind,
                            });
                        }
                    }
                }
                Location::Uncertain(_) => self.unresolved_references += 1,
                Location::Missing => {}
            }
            if changed_locators.contains(&path)
                || locations[&path]
                    .file()
                    .is_some_and(|key| self.changed_files.contains(&key))
            {
                self.changed_references += 1;
            }
        }
    }

    fn complete(mut self) -> AudioInspection {
        self.root_changed |= !self.scope.still_selected().unwrap_or(false);
        let mut changed_targets = BTreeSet::new();
        for (path, old) in &self.target_locations {
            let current = self.scope.locate(path.as_deref());
            if self.root_changed || current != *old {
                changed_targets.insert(path);
                self.changed_files.extend(
                    old.file()
                        .into_iter()
                        .chain(current.file())
                        .filter(|key| self.files.contains_key(key)),
                );
            }
            if let Location::Present { stat, .. } = old
                && let Some(file) = self.files.get(&stat.key)
                && !matches_file_stat(file, stat)
            {
                self.changed_files.insert(stat.key);
            }
        }
        for track in &mut self.tracks {
            if let AudioTrackObservation::Present {
                file,
                ref mut ownership,
                ..
            } = track.observation
            {
                if self.changed_files.contains(&file) {
                    *ownership = AudioOwnership::Uncertain {
                        reason: AudioInspectionIssue::ChangedDuringInspection,
                    };
                }
            } else if changed_targets.contains(&track.reference.path) {
                track.observation = AudioTrackObservation::Uncertain {
                    reason: AudioInspectionIssue::ChangedDuringInspection,
                };
            }
        }
        for (key, file) in &mut self.files {
            if self.changed_files.contains(key) {
                file.stable = false;
                file.sha256 = None;
            }
        }
        if self.reference_batches == 0 {
            // With no observed identity there was nothing to search for.
            self.unresolved_references = self
                .tracks
                .iter()
                .filter(|track| {
                    matches!(
                        self.target_locations[&track.reference.path],
                        Location::Uncertain(_)
                    )
                })
                .count();
        }
        AudioInspection {
            tracks: self.tracks,
            files: self.files.into_values().collect(),
            examined_references: self.examined_references,
            reference_batches: self.reference_batches,
            unresolved_references: self.unresolved_references,
            changed_references: self.changed_references,
            target_identity_changed: self.root_changed
                || !changed_targets.is_empty()
                || !self.changed_files.is_empty(),
        }
    }
}

fn matches_file_stat(file: &ObservedAudioFile, stat: &FileStat) -> bool {
    file.modified_ns == stat.modified_ns
        && file.changed_ns == stat.changed_ns
        && file.logical_bytes == stat.bytes
        && file.allocated_bytes == stat.allocated
        && file.hard_links == stat.links
}

#[async_trait::async_trait]
impl ContentAudioScan for AudioScan {
    fn has_reference_targets(&self) -> bool {
        !self.files.is_empty()
    }

    async fn observe_references(
        mut self: Box<Self>,
        references: Vec<ContentAudioReference>,
    ) -> Result<Box<dyn ContentAudioScan>, CapabilityError> {
        if references.len() > AUDIO_REFERENCE_BATCH_SIZE {
            return Err(CapabilityError::message(
                "audio reference batch exceeds its bound",
            ));
        }
        let scan = tokio::task::spawn_blocking(move || {
            self.observe_batch(references);
            self
        })
        .await
        .map_err(CapabilityError::new)?;
        Ok(scan)
    }

    async fn finish(self: Box<Self>) -> Result<AudioInspection, CapabilityError> {
        tokio::task::spawn_blocking(move || self.complete())
            .await
            .map_err(CapabilityError::new)
    }
}

fn assess<'a>(
    scope: &AudioScope,
    target: &'a ContentAudioLocator,
    canonical: &Path,
    kind: AudioLocatorKind,
    stat: &FileStat,
) -> Result<&'a str, AudioOwnership> {
    use AudioInspectionIssue::*;
    use AudioOwnership::{ExternalOriginal, Uncertain};
    let Ok(relative) = canonical.strip_prefix(&scope.canonical) else {
        return Err(ExternalOriginal);
    };
    if target.ownership.as_deref() == Some("external_read_only") {
        return Err(ExternalOriginal);
    }
    if kind != AudioLocatorKind::Direct {
        return Err(Uncertain {
            reason: AliasLocator,
        });
    }
    if target.ownership.as_deref() != Some("application_owned")
        || scope
            .database_files
            .iter()
            .any(|db_file| db_file == canonical)
        || !matches_managed_layout(target, relative)
    {
        return Err(Uncertain {
            reason: UnrecognizedOwnership,
        });
    }
    if stat.links != 1 {
        return Err(Uncertain { reason: HardLinked });
    }
    let digest = target
        .saved_sha256
        .as_deref()
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let (Some(digest), Some(size), Some(modified)) = (
        digest,
        target.saved_size_bytes,
        target.saved_modified_unix_ms,
    ) else {
        return Err(Uncertain {
            reason: MissingSavedFingerprint,
        });
    };
    if !target.available {
        return Err(Uncertain {
            reason: SavedUnavailable,
        });
    }
    if stat.bytes == 0 {
        return Err(Uncertain { reason: EmptyFile });
    }
    if stat.bytes != size
        || stat.modified_ns < 0
        || stat.modified_ns / 1_000_000 != i128::from(modified)
    {
        return Err(Uncertain {
            reason: ChangedSinceSaved,
        });
    }
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_fingerprint_refuses_a_replaced_locator() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let database = root.join("fixture.db");
        let audio = root.join("audio");
        fs::write(&database, b"synthetic database").unwrap();
        fs::write(&audio, b"first synthetic audio").unwrap();
        let scope = AudioScope::new(&LocalStorageInspection {
            root: root.clone(),
            database,
        })
        .unwrap();
        let Location::Present {
            canonical, stat, ..
        } = scope.locate(audio.to_str())
        else {
            panic!("fixture should resolve");
        };
        let replacement = root.join("replacement");
        fs::write(&replacement, b"other synthetic audio").unwrap();
        fs::rename(&replacement, &audio).unwrap();
        assert_eq!(
            scope.fingerprint(&canonical, &stat),
            Err(AudioInspectionIssue::ChangedDuringInspection)
        );
    }
}
