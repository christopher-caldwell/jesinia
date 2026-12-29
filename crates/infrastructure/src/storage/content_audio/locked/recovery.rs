//! Inspect, restore and release recovery names under the anchored root and held leases.
use super::*;
use crate::cleanup::components;
use parakeet_application::storage::content::removal::{
    AudioRecoveryName, AudioRecoveryPayloadIssue, AudioRecoveryTrackObservation,
    ReviewedOwnedAudioTrack,
};
use parakeet_application::storage::content::{
    artifact_inventory::ArtifactNameState,
    exact_files::{AbsentOwnedName, ExactFilePass, ExactNameObservation, VerifiedOwnedName},
};

pub(super) async fn inspect_payloads(
    held: Arc<HeldFilesystem>,
    journal: &AudioRemovalJournal,
    locators: &[ContentAudioLocator],
) -> Result<AudioRecoveryPayloadObservation, CapabilityError> {
    if journal.evidence.scope != held.scope
        || journal.entries.len() != journal.evidence.tracks.len()
        || journal.entries.len() > MAX_AUDIO_TRACKS_PER_RECORDING
        || locators.len() > MAX_AUDIO_TRACKS_PER_RECORDING
    {
        return Err(CapabilityError::message(
            "invalid anchored audio recovery scope",
        ));
    }
    let layout_matches = locators.iter().all(|locator| {
        locator
            .reference
            .path
            .as_deref()
            .and_then(|path| Path::new(path).strip_prefix(&held.anchored.canonical).ok())
            .is_some_and(|relative| matches_managed_layout(locator, relative))
    });
    let journal = journal.clone();
    tokio::task::spawn_blocking(move || -> Result<_, CapabilityError> {
        ensure_scope(&held)?;
        let mut entries = Vec::with_capacity(journal.entries.len());
        for (entry, track) in journal.entries.iter().zip(&journal.evidence.tracks) {
            let original = Path::new(&track.saved_path)
                .strip_prefix(&held.anchored.canonical)
                .ok()
                .and_then(Path::to_str);
            if entry.staging_relative_path
                != AudioRemovalJournal::staging_path(&journal.evidence.id, entry.ordinal)
            {
                return Err(CapabilityError::message(
                    "audio recovery path differs from the committed journal",
                ));
            }
            let original = original.map(|path| observe_payload(&held, path, false, track));
            let staging = observe_payload(&held, &entry.staging_relative_path, true, track);
            entries.push((entry, original, staging));
        }

        // Earlier names may change while a later file is being hashed.
        // Reopen every name at the end, including known absent names.
        let tracks = entries
            .into_iter()
            .map(|(entry, original, staging)| AudioRecoveryTrackObservation {
                ordinal: entry.ordinal,
                original: original.map_or(
                    AudioRecoveryName::Uncertain {
                        issue: AudioRecoveryPayloadIssue::UnsafePath,
                    },
                    |seen| seen.finish(&held),
                ),
                staging: staging.finish(&held),
            })
            .collect();
        ensure_scope(&held)?;
        Ok(AudioRecoveryPayloadObservation {
            tracks,
            locators_match_managed_layout: layout_matches,
        })
    })
    .await
    .map_err(CapabilityError::new)?
}

pub(super) async fn inspect_references(
    held: Arc<HeldFilesystem>,
    journal: &AudioRemovalJournal,
    references: Vec<ContentAudioReference>,
) -> Result<AudioRecoveryReferences, CapabilityError> {
    if journal.evidence.scope != held.scope
        || journal.entries.len() != journal.evidence.tracks.len()
        || journal.entries.len() > MAX_AUDIO_TRACKS_PER_RECORDING
        || references.len() > AUDIO_REFERENCE_BATCH_SIZE
    {
        return Err(CapabilityError::message(
            "invalid audio recovery reference batch",
        ));
    }
    let recording = journal.evidence.recording_id.clone();
    let names = journal
        .entries
        .iter()
        .zip(&journal.evidence.tracks)
        .map(|(entry, track)| {
            (
                held.anchored.canonical.join(&entry.staging_relative_path),
                track.clone(),
            )
        })
        .collect::<Vec<_>>();
    tokio::task::spawn_blocking(move || -> Result<_, CapabilityError> {
        ensure_scope(&held)?;
        let mut result = AudioRecoveryReferences::default();
        let locations: BTreeMap<_, _> = references
            .iter()
            .map(|reference| reference.path.as_deref())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|path| (path, held.anchored.locate(path)))
            .collect();
        for reference in &references {
            let path = reference.path.as_deref();
            let location = &locations[&path];
            result.incomplete |= matches!(location, Location::Uncertain(_))
                || (matches!(location, Location::Missing)
                    && path.is_some_and(|raw| {
                        Path::new(raw)
                            .components()
                            .any(|part| part == std::path::Component::ParentDir)
                    }));
            for (staging, track) in &names {
                let reviewed_reference = reference.recording_id == recording
                    && reference.track_id == track.track_id
                    && path == Some(track.saved_path.as_str());
                let references_payload = path.is_some_and(|raw| {
                    Path::new(raw) == Path::new(&track.saved_path) || Path::new(raw) == staging
                }) || location.file() == Some(track.identity);
                if !reviewed_reference && references_payload {
                    result.shared_track_ids.insert(track.track_id.clone());
                }
            }
        }
        result.incomplete |= locations
            .iter()
            .any(|(path, before)| held.anchored.locate(*path) != *before);
        ensure_scope(&held)?;
        Ok(result)
    })
    .await
    .map_err(CapabilityError::new)?
}

fn ensure_scope(held: &HeldFilesystem) -> Result<(), CapabilityError> {
    if held.still_holds_scope().map_err(CapabilityError::new)? {
        Ok(())
    } else {
        Err(CapabilityError::message(
            "audio recovery root or lease marker changed",
        ))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum NameStamp {
    Missing {
        parent: AudioPhysicalKey,
        absent_part: usize,
    },
    File {
        parent: AudioPhysicalKey,
        stat: FileStat,
    },
    Occupied(AudioRecoveryPayloadIssue),
    Uncertain(AudioRecoveryPayloadIssue),
}

struct SeenPayload<'a> {
    path: &'a str,
    private: bool,
    stamp: NameStamp,
    observation: AudioRecoveryName,
}

impl SeenPayload<'_> {
    fn finish(self, held: &HeldFilesystem) -> AudioRecoveryName {
        if self.stamp == probe(held, self.path, self.private).0 {
            self.observation
        } else {
            AudioRecoveryName::Uncertain {
                issue: AudioRecoveryPayloadIssue::ChangedDuringInspection,
            }
        }
    }
}

fn observe_payload<'a>(
    held: &HeldFilesystem,
    relative: &'a str,
    private: bool,
    track: &ReviewedOwnedAudioTrack,
) -> SeenPayload<'a> {
    use AudioRecoveryPayloadIssue::*;
    let (stamp, file) = probe(held, relative, private);
    let observation = match &stamp {
        NameStamp::Missing { .. } => AudioRecoveryName::Missing,
        NameStamp::Occupied(issue) => AudioRecoveryName::Occupied { issue: *issue },
        NameStamp::Uncertain(issue) => AudioRecoveryName::Uncertain { issue: *issue },
        NameStamp::File { stat, .. } => {
            let issue = if stat.links != 1 {
                Some(MultipleLinks)
            } else if stat.key.device != track.identity.device {
                Some(OtherDevice)
            } else if stat.key != track.identity {
                Some(WrongIdentity)
            } else if stat.bytes != track.logical_bytes || stat.modified_ns != track.modified_ns {
                Some(ChangedSizeOrTime)
            } else {
                None
            };
            match issue {
                Some(issue) => AudioRecoveryName::Occupied { issue },
                None => verify_digest(file, stat, track),
            }
        }
    };
    SeenPayload {
        path: relative,
        private,
        stamp,
        observation,
    }
}

fn verify_digest(
    file: Option<File>,
    stat: &FileStat,
    track: &ReviewedOwnedAudioTrack,
) -> AudioRecoveryName {
    use AudioRecoveryPayloadIssue::*;
    match read_stable_digest(file, stat) {
        Ok(digest) if digest.eq_ignore_ascii_case(&track.sha256) => AudioRecoveryName::Verified {
            changed_ns: stat.changed_ns,
        },
        Ok(_) => AudioRecoveryName::Occupied {
            issue: DigestMismatch,
        },
        Err(issue) => AudioRecoveryName::Uncertain { issue },
    }
}

fn read_stable_digest(
    file: Option<File>,
    stat: &FileStat,
) -> Result<String, AudioRecoveryPayloadIssue> {
    use AudioRecoveryPayloadIssue::*;
    use std::io::{Seek, SeekFrom};
    let Some(mut file) = file else {
        return Err(Unreadable);
    };
    file.seek(SeekFrom::Start(0)).map_err(|_| Unreadable)?;
    let digest = stream_audio_sha256((&mut file).take(stat.bytes));
    if !file
        .metadata()
        .is_ok_and(|meta| meta.is_file() && FileStat::of(&meta) == *stat)
    {
        return Err(ChangedDuringInspection);
    }
    match digest {
        Ok((digest, len)) if len == stat.bytes => Ok(digest),
        Ok(_) => Err(ChangedDuringInspection),
        Err(_) => Err(Unreadable),
    }
}

fn probe(held: &HeldFilesystem, relative: &str, private: bool) -> (NameStamp, Option<File>) {
    probe_root(
        &held.anchored.root,
        held.scope.root_identity,
        relative,
        private,
    )
}

fn probe_root(
    root: &File,
    root_identity: AudioPhysicalKey,
    relative: &str,
    private: bool,
) -> (NameStamp, Option<File>) {
    use AudioRecoveryPayloadIssue::*;
    use NameStamp::*;
    // Open each component independently. ENOENT is absence only beneath
    // directories that were opened without following links.
    if relative.len() > 4096 {
        return (Uncertain(UnsafePath), None);
    }
    let Ok(parts) = components(relative) else {
        return (Uncertain(UnsafePath), None);
    };
    let Some((leaf, parents)) = parts.split_last() else {
        return (Uncertain(UnsafePath), None);
    };
    if parts.len() > MAX_LOCATOR_COMPONENTS {
        return (Uncertain(UnsafePath), None);
    }
    let device = root_identity.device;
    let Ok(mut current) = root.try_clone() else {
        return (Uncertain(Unreadable), None);
    };
    let mut parent = root_identity;
    for (index, part) in parents.iter().enumerate() {
        current = match directory(&current, &[*part], false) {
            Ok(child) => child,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return (
                    Missing {
                        parent,
                        absent_part: index,
                    },
                    None,
                );
            }
            Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
                return (Uncertain(UnsafePath), None);
            }
            Err(_) => return (Uncertain(Unreadable), None),
        };
        let Ok(meta) = current.metadata() else {
            return (Uncertain(Unreadable), None);
        };
        parent = FileStat::of(&meta).key;
        if parent.device != device {
            return (Uncertain(OtherDevice), None);
        }
        if private && super::stage::validate_private_directory(&meta, device).is_err() {
            return (Uncertain(UnsafePath), None);
        }
    }
    use rustix::fs::{AtFlags, FileType, statat};
    match statat(&current, *leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile => {}
            FileType::Symlink => return (Occupied(SymbolicLink), None),
            _ => return (Occupied(NotRegular), None),
        },
        Err(rustix::io::Errno::NOENT) => {}
        Err(_) => return (Uncertain(Unreadable), None),
    }
    let file = match open_file(&current, leaf) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return (
                Missing {
                    parent,
                    absent_part: parents.len(),
                },
                None,
            );
        }
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return (Occupied(SymbolicLink), None);
        }
        Err(_) => return (Uncertain(Unreadable), None),
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => (
            File {
                parent,
                stat: FileStat::of(&meta),
            },
            Some(file),
        ),
        Ok(_) => (Occupied(NotRegular), None),
        Err(_) => (Uncertain(Unreadable), None),
    }
}

/// This diagnostic boundary never acquires a marker or makes a private parent.
/// The caller compares the returned stamp across its scoped read passes.
pub(crate) fn observe_inventory_name(
    root: &File,
    root_identity: AudioPhysicalKey,
    relative: &str,
    private: bool,
    track: &ReviewedOwnedAudioTrack,
    expected_parent: Option<AudioPhysicalKey>,
    budget: Option<&mut u64>,
) -> (ArtifactNameState, [u8; 32]) {
    use ArtifactNameState::*;
    use sha2::{Digest, Sha256};
    let (stamp, file) = probe_root(root, root_identity, relative, private);
    let state = match &stamp {
        NameStamp::Missing { .. } => Absent,
        NameStamp::Occupied(AudioRecoveryPayloadIssue::SymbolicLink) => SymbolicLink,
        NameStamp::Occupied(_) => Conflict,
        NameStamp::Uncertain(
            AudioRecoveryPayloadIssue::UnsafePath | AudioRecoveryPayloadIssue::OtherDevice,
        ) => Unsafe,
        NameStamp::Uncertain(_) => Uncertain,
        NameStamp::File { stat, .. } if stat.links != 1 => Shared,
        NameStamp::File { stat, .. } if stat.key != track.identity => Conflict,
        NameStamp::File { stat, .. }
            if stat.bytes != track.logical_bytes || stat.modified_ns != track.modified_ns =>
        {
            Changed
        }
        NameStamp::File { .. } if budget.is_none() => PresentUnverified,
        NameStamp::File { stat, .. } => {
            let budget = budget.expect("budget present");
            if stat.bytes > *budget || stat.bytes > 32 * 1024 * 1024 {
                ReadLimit
            } else {
                *budget -= stat.bytes;
                match verify_digest(file, stat, track) {
                    AudioRecoveryName::Verified { .. } => Verified,
                    AudioRecoveryName::Occupied { .. }
                    | AudioRecoveryName::Uncertain {
                        issue: AudioRecoveryPayloadIssue::ChangedDuringInspection,
                    } => Changed,
                    _ => Uncertain,
                }
            }
        }
    };
    let state = if expected_parent.is_some_and(|parent| wrong_parent(&stamp, relative, parent)) {
        Changed
    } else {
        state
    };
    let after = probe_root(root, root_identity, relative, private).0;
    let state = if stamp == after { state } else { Changed };
    (state, Sha256::digest(format!("{stamp:?}")).into())
}

fn wrong_parent(stamp: &NameStamp, relative: &str, expected: AudioPhysicalKey) -> bool {
    match stamp {
        NameStamp::File { parent, .. } => *parent != expected,
        NameStamp::Missing {
            parent,
            absent_part,
        } => *parent != expected || relative.split('/').count() != absent_part + 1,
        _ => false,
    }
}

pub(crate) struct ExactNameTarget<'a> {
    pub relative: &'a str,
    pub private: bool,
    pub expected_parent: Option<AudioPhysicalKey>,
    pub pass: ExactFilePass,
}

pub(crate) fn exact_inventory_name<'hash>(
    root: &File,
    root_identity: AudioPhysicalKey,
    target: ExactNameTarget<'_>,
    classify: impl FnOnce(&File, &Metadata) -> Result<Option<&'hash str>, ArtifactNameState>,
) -> ExactNameObservation {
    use ArtifactNameState::*;
    use sha2::{Digest, Sha256};
    let ExactNameTarget {
        relative,
        private,
        expected_parent,
        pass,
    } = target;
    let (stamp, file) = probe_root(root, root_identity, relative, private);
    let metadata_stamp = Sha256::digest(format!("{relative}\0{stamp:?}")).into();
    let base = |state| ExactNameObservation {
        state,
        metadata_stamp,
        verified: None,
        absent: None,
    };
    if expected_parent.is_some_and(|parent| wrong_parent(&stamp, relative, parent)) {
        return base(Changed);
    }
    let mut result = match (&stamp, file) {
        (
            NameStamp::Missing {
                parent,
                absent_part,
            },
            _,
        ) => ExactNameObservation {
            absent: Some(AbsentOwnedName {
                relative_path: relative.into(),
                existing_parent: *parent,
                missing_component: *absent_part,
            }),
            ..base(Absent)
        },
        (NameStamp::Occupied(AudioRecoveryPayloadIssue::SymbolicLink), _) => base(SymbolicLink),
        (NameStamp::Occupied(_), _) => base(Conflict),
        (
            NameStamp::Uncertain(
                AudioRecoveryPayloadIssue::UnsafePath | AudioRecoveryPayloadIssue::OtherDevice,
            ),
            _,
        ) => base(Unsafe),
        (NameStamp::Uncertain(_), _) => base(Uncertain),
        (NameStamp::File { stat, .. }, _) if stat.links != 1 => base(Shared),
        (NameStamp::File { stat, .. }, _) if stat.key.device != root_identity.device => {
            base(Unsafe)
        }
        (NameStamp::File { parent, stat }, Some(file)) => match file.metadata() {
            Ok(meta) if meta.uid() != unsafe { libc::geteuid() } => base(Unsafe),
            Ok(meta) if FileStat::of(&meta) != *stat => base(Changed),
            Ok(_) if pass == ExactFilePass::RecheckNames => base(PresentUnverified),
            Ok(meta) => match classify(&file, &meta) {
                Err(state) => base(state),
                Ok(expected) => match read_stable_digest(Some(file), stat) {
                    Ok(sha256)
                        if expected
                            .is_none_or(|expected| sha256.eq_ignore_ascii_case(expected)) =>
                    {
                        ExactNameObservation {
                            state: Verified,
                            metadata_stamp,
                            absent: None,
                            verified: Some(VerifiedOwnedName {
                                relative_path: relative.into(),
                                parent: *parent,
                                file: stat.key,
                                bytes: stat.bytes,
                                modified_ns: stat.modified_ns,
                                changed_ns: stat.changed_ns,
                                sha256,
                            }),
                        }
                    }
                    Ok(_) | Err(AudioRecoveryPayloadIssue::ChangedDuringInspection) => {
                        base(Changed)
                    }
                    Err(_) => base(Uncertain),
                },
            },
            Err(_) => base(Uncertain),
        },
        _ => base(Uncertain),
    };
    if stamp != probe_root(root, root_identity, relative, private).0 {
        result = base(Changed);
    }
    result
}

pub(super) async fn act(
    held: Arc<HeldFilesystem>,
    target: AudioRecoveryFileTarget<'_>,
) -> Result<i128, CapabilityError> {
    let journal = target.journal();
    let index = target.ordinal();
    let action = target.action();
    let stamp = target.changed_ns();
    let track = journal.evidence.tracks.get(index);
    let entry = journal.entries.get(index);
    let (Some(track), Some(entry)) = (track, entry) else {
        return Err(changed_name());
    };
    if journal.evidence.scope != held.scope
        || entry.ordinal as usize != index
        || entry.track_id != track.track_id
        || entry.staging_relative_path
            != AudioRemovalJournal::staging_path(&journal.evidence.id, entry.ordinal)
        || !uuid::Uuid::parse_str(&journal.evidence.id)
            .is_ok_and(|id| id.to_string() == journal.evidence.id)
    {
        return Err(changed_name());
    }
    let track = track.clone();
    let staging = entry.staging_relative_path.clone();
    tokio::task::spawn_blocking(move || act_on_names(&held, &track, &staging, stamp, action))
        .await
        .map_err(CapabilityError::new)?
}

fn act_on_names(
    held: &HeldFilesystem,
    track: &ReviewedOwnedAudioTrack,
    staging: &str,
    stamp: i128,
    action: parakeet_application::storage::content::removal::AudioRecoveryFileAction,
) -> Result<i128, CapabilityError> {
    use parakeet_application::storage::content::removal::AudioRecoveryFileAction::*;
    ensure_scope(held)?;
    let original = Path::new(&track.saved_path)
        .strip_prefix(&held.anchored.canonical)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(changed_name)?;
    let at_staging = matches!(action, SyncStaging | RestoreStaging | VerifyStaging);
    let (occupied, absent) = if at_staging {
        ((staging, true), (original, false))
    } else {
        ((original, false), (staging, true))
    };
    let (before, payload) = checked_names(held, occupied, absent, track, Some(stamp))?;
    if matches!(action, VerifyOriginal | VerifyStaging) {
        ensure_scope(held)?;
        return Ok(before.changed_ns);
    }

    let original_parent =
        open_recovery_parent(held, original, false).map_err(CapabilityError::new)?;
    let staging_parent = open_recovery_parent(held, staging, true);
    // An original-only intent may never have created any private directories.
    let staging_parent = match staging_parent {
        Ok(parent) => Some(parent),
        Err(error) if !at_staging && error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(CapabilityError::new(error)),
    };
    let mut synced_parents = Vec::new();
    if let Some((parents, _)) = &staging_parent {
        synced_parents.extend(parents);
    }
    synced_parents.extend(&original_parent.0);

    let mut final_names = (occupied, absent);
    let mut expected_stamp = Some(stamp);
    if action == RestoreStaging {
        let (stage_dirs, stage_leaf) = staging_parent.as_ref().ok_or_else(changed_name)?;
        let stage_dir = stage_dirs.last().ok_or_else(changed_name)?;
        let (original_dirs, original_leaf) = &original_parent;
        let original_dir = original_dirs.last().ok_or_else(changed_name)?;

        // Bind the reopened anchored names to the descriptors used in rename.
        let (source, _) = probe(held, staging, true);
        let (destination, _) = probe(held, original, false);
        if source
            != (NameStamp::File {
                parent: FileStat::of(&stage_dir.metadata().map_err(CapabilityError::new)?).key,
                stat: before.clone(),
            })
            || destination
                != (NameStamp::Missing {
                    parent: FileStat::of(&original_dir.metadata().map_err(CapabilityError::new)?)
                        .key,
                    absent_part: original_dirs.len() - 1,
                })
            || FileStat::of(&payload.metadata().map_err(CapabilityError::new)?) != before
        {
            return Err(changed_name());
        }
        ensure_scope(held)?;
        crate::cleanup::rename_exclusive(stage_dir, stage_leaf, original_dir, original_leaf)
            .map_err(CapabilityError::new)?;
        final_names = (absent, occupied);
        expected_stamp = None; // ctime may change on rename.
    }

    // A failed post-move check or sync leaves the operation discoverable.
    let verified = checked_names(held, final_names.0, final_names.1, track, expected_stamp);
    let payload_sync = payload.sync_all();
    let mut directory_sync = Ok(());
    for dir in synced_parents.into_iter().rev() {
        directory_sync = directory_sync.and(dir.sync_all());
    }
    let (stat, _) = verified?;
    payload_sync.map_err(CapabilityError::new)?;
    directory_sync.map_err(CapabilityError::new)?;
    let (after, _) = checked_names(
        held,
        final_names.0,
        final_names.1,
        track,
        Some(stat.changed_ns),
    )?;
    if after != stat || FileStat::of(&payload.metadata().map_err(CapabilityError::new)?) != stat {
        return Err(changed_name());
    }
    ensure_scope(held)?;
    Ok(stat.changed_ns)
}

fn checked_names(
    held: &HeldFilesystem,
    occupied: (&str, bool),
    absent: (&str, bool),
    track: &ReviewedOwnedAudioTrack,
    stamp: Option<i128>,
) -> Result<(FileStat, File), CapabilityError> {
    let (name, payload) = probe(held, occupied.0, occupied.1);
    if let (NameStamp::File { stat, .. }, Some(file)) = (name, payload)
        && stat.key == track.identity
        && stat.key.device == held.scope.root_identity.device
        && stat.links == 1
        && stat.bytes == track.logical_bytes
        && stat.modified_ns == track.modified_ns
        && stamp.is_none_or(|expected| stat.changed_ns == expected)
        && matches!(probe(held, absent.0, absent.1).0, NameStamp::Missing { .. })
    {
        return Ok((stat, file));
    }
    Err(changed_name())
}

fn open_recovery_parent<'a>(
    held: &HeldFilesystem,
    relative: &'a str,
    private: bool,
) -> io::Result<(Vec<File>, &'a str)> {
    let parts = components(relative)?;
    let (leaf, parents) = parts
        .split_last()
        .ok_or_else(|| io::Error::other("empty recovery path"))?;
    if parts.len() > MAX_LOCATOR_COMPONENTS {
        return Err(io::Error::other("recovery path exceeds component limit"));
    }
    let device = held.scope.root_identity.device;
    let mut files = vec![held.anchored.root.try_clone()?];
    for part in parents {
        let parent = files
            .last()
            .ok_or_else(|| io::Error::other("missing root"))?;
        let child = directory(parent, &[*part], false)?;
        let meta = child.metadata()?;
        if meta.dev() != device
            || (private && super::stage::validate_private_directory(&meta, device).is_err())
        {
            return Err(io::Error::other("unsafe recovery parent"));
        }
        files.push(child);
    }
    Ok((files, leaf))
}

fn changed_name() -> CapabilityError {
    CapabilityError::message("audio recovery name, identity or ownership changed")
}

pub(super) async fn verify_release_names(
    held: Arc<HeldFilesystem>,
    journal: &AudioRemovalJournal,
    ordinal: u32,
    staging: AudioReleaseStagingCheck,
) -> Result<AudioReleaseParents, CapabilityError> {
    let index = ordinal as usize;
    let track = journal
        .evidence
        .tracks
        .get(index)
        .ok_or_else(changed_name)?;
    let entry = journal.entries.get(index).ok_or_else(changed_name)?;
    if journal.evidence.scope != held.scope
        || journal.settled_at_ms.is_none()
        || entry.ordinal != ordinal
        || entry.track_id != track.track_id
        || entry.staging_relative_path
            != AudioRemovalJournal::staging_path(&journal.evidence.id, ordinal)
    {
        return Err(changed_name());
    }
    let track = track.clone();
    let private = entry.staging_relative_path.clone();
    tokio::task::spawn_blocking(move || verify_release_pair(&held, &track, &private, staging))
        .await
        .map_err(CapabilityError::new)?
}

fn verify_release_pair(
    held: &HeldFilesystem,
    track: &ReviewedOwnedAudioTrack,
    private: &str,
    staging: AudioReleaseStagingCheck,
) -> Result<AudioReleaseParents, CapabilityError> {
    ensure_scope(held)?;
    let original = Path::new(&track.saved_path)
        .strip_prefix(&held.anchored.canonical)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(changed_name)?;
    let absent_parent = |path, private| match probe(held, path, private).0 {
        NameStamp::Missing {
            parent,
            absent_part,
        } if components(path).is_ok_and(|parts| parts.len() == absent_part + 1) => Ok(parent),
        _ => Err(changed_name()),
    };
    let original_parent = absent_parent(original, false)?;
    let staging_parent = match staging {
        AudioReleaseStagingCheck::Present { changed_ns } => {
            let (name, file) = probe(held, private, true);
            let (NameStamp::File { parent, stat }, Some(file)) = (name, file) else {
                return Err(changed_name());
            };
            if verify_release_payload(&file, track, changed_ns)? != stat {
                return Err(changed_name());
            }
            parent
        }
        AudioReleaseStagingCheck::Absent | AudioReleaseStagingCheck::SyncAbsent => {
            absent_parent(private, true)?
        }
    };

    if staging == AudioReleaseStagingCheck::SyncAbsent {
        let (parents, _) =
            open_recovery_parent(held, private, true).map_err(CapabilityError::new)?;
        let directory = parents.last().ok_or_else(changed_name)?;
        if FileStat::of(&directory.metadata().map_err(CapabilityError::new)?).key != staging_parent
        {
            return Err(changed_name());
        }
        directory.sync_all().map_err(CapabilityError::new)?;
        if absent_parent(private, true)? != staging_parent
            || absent_parent(original, false)? != original_parent
        {
            return Err(changed_name());
        }
    }
    ensure_scope(held)?;
    Ok(AudioReleaseParents {
        original: original_parent,
        staging: staging_parent,
    })
}

pub(super) async fn release(
    held: Arc<HeldFilesystem>,
    access: AudioPayloadReleaseAccess<'_>,
) -> Result<(), CapabilityError> {
    let evidence = access.evidence();
    let entry = access.staged_entry();
    let intent = access.intent();
    let track = access.track();
    if evidence.scope != held.scope
        || entry.state
            != parakeet_application::storage::content::removal::AudioRecoveryState::Staged
        || entry.ordinal != intent.ordinal
        || entry.track_id != track.track_id
        || intent.completion.is_some()
        || !uuid::Uuid::parse_str(&evidence.id).is_ok_and(|id| id.to_string() == evidence.id)
        || entry.staging_relative_path
            != AudioRemovalJournal::staging_path(&evidence.id, intent.ordinal)
    {
        return Err(changed_name());
    }
    let track = track.clone();
    let target = entry.staging_relative_path.clone();
    let parents = intent.parents;
    let changed_ns = access.observed_changed_ns();
    // Own the native guard descriptors until the blocking syscall, checks,
    // and sync finish. The application worker separately owns the writer.
    tokio::task::spawn_blocking(move || {
        unlink_staged_payload(&held, &track, &target, parents, changed_ns, File::sync_all)
    })
    .await
    .map_err(CapabilityError::new)?
}

fn unlink_staged_payload(
    held: &HeldFilesystem,
    track: &ReviewedOwnedAudioTrack,
    private: &str,
    parents: AudioReleaseParents,
    changed_ns: i128,
    sync_directory: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(), CapabilityError> {
    let (directories, leaf) =
        open_recovery_parent(held, private, true).map_err(CapabilityError::new)?;
    let directory = directories.last().ok_or_else(changed_name)?;
    if FileStat::of(&directory.metadata().map_err(CapabilityError::new)?).key != parents.staging {
        return Err(changed_name());
    }
    let payload = open_file(directory, leaf).map_err(CapabilityError::new)?;
    let leaf_c = CString::new(leaf).map_err(CapabilityError::new)?;
    // Rewalk the root, including the absent original and both parent IDs.
    // Reopen the leaf from the pinned parent immediately before unlinkat.
    let current = verify_release_pair(
        held,
        track,
        private,
        AudioReleaseStagingCheck::Present { changed_ns },
    )?;
    let last = open_file(directory, leaf).map_err(CapabilityError::new)?;
    let before = verify_release_payload(&payload, track, changed_ns)?;
    if current != parents || verify_release_payload(&last, track, changed_ns)? != before {
        return Err(changed_name());
    }
    // SAFETY: the descriptor is the checked private parent and the CString
    // is its single verified child name. Zero flags cannot remove directories.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), leaf_c.as_ptr(), 0) } != 0 {
        return Err(CapabilityError::new(io::Error::last_os_error()));
    }

    let verify_unlinked = || -> Result<(), CapabilityError> {
        let after = FileStat::of(&payload.metadata().map_err(CapabilityError::new)?);
        if after.key != before.key
            || after.links != 0
            || after.bytes != before.bytes
            || after.modified_ns != before.modified_ns
            || verify_release_pair(held, track, private, AudioReleaseStagingCheck::Absent)?
                != parents
        {
            return Err(changed_name());
        }
        Ok(())
    };
    // Attempt to sync the pinned directory even if a post-unlink check fails.
    // An error here keeps the committed intent outstanding.
    let checked = verify_unlinked();
    let synced = sync_directory(directory).map_err(CapabilityError::new);
    checked?;
    synced?;
    verify_unlinked()
}

fn verify_release_payload(
    file: &File,
    track: &ReviewedOwnedAudioTrack,
    changed_ns: i128,
) -> Result<FileStat, CapabilityError> {
    let meta = file.metadata().map_err(CapabilityError::new)?;
    let stat = FileStat::of(&meta);
    if meta.is_file()
        && stat.key == track.identity
        && stat.links == 1
        && stat.bytes == track.logical_bytes
        && stat.modified_ns == track.modified_ns
        && stat.changed_ns == changed_ns
    {
        Ok(stat)
    } else {
        Err(changed_name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

    #[test]
    fn real_unlink_with_failed_directory_sync_cannot_be_acknowledged() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let database = root.join("fixture.db");
        fs::write(&database, b"synthetic scope").unwrap();
        let storage = LocalStorageInspection {
            root: root.clone(),
            database,
        };
        let scope = AudioScope::new(&storage).unwrap().review_scope().unwrap();
        let held = acquire(&storage, scope, vec![]).unwrap();
        let original = root.join("fixture.caf");
        let plan = uuid::Uuid::new_v4().to_string();
        let target = AudioRemovalJournal::staging_path(&plan, 0);
        let staged = root.join(&target);
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(staged.parent().unwrap())
            .unwrap();
        let bytes = b"disposable staged payload";
        fs::write(&staged, bytes).unwrap();
        let pinned = File::open(&staged).unwrap();
        let stat = FileStat::of(&pinned.metadata().unwrap());
        let track = ReviewedOwnedAudioTrack {
            track_id: "fixture".into(),
            saved_path: original.to_str().unwrap().into(),
            identity: stat.key,
            logical_bytes: stat.bytes,
            allocated_bytes: stat.allocated,
            modified_ns: stat.modified_ns,
            changed_ns: stat.changed_ns,
            sha256: stream_audio_sha256(&bytes[..]).unwrap().0,
        };
        let parents = verify_release_pair(
            &held.files,
            &track,
            &target,
            AudioReleaseStagingCheck::Present {
                changed_ns: stat.changed_ns,
            },
        )
        .unwrap();
        let fault = unlink_staged_payload(
            &held.files,
            &track,
            &target,
            parents,
            stat.changed_ns,
            |_| Err(io::Error::other("injected directory sync failure")),
        )
        .unwrap_err();
        assert!(
            fault
                .to_string()
                .contains("injected directory sync failure")
        );
        assert!(!staged.exists());
        assert!(!original.exists());
        assert_eq!(pinned.metadata().unwrap().nlink(), 0);
        assert_eq!(
            verify_release_pair(
                &held.files,
                &track,
                &target,
                AudioReleaseStagingCheck::SyncAbsent
            )
            .unwrap(),
            parents
        );
    }
}
