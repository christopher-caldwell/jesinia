//! The bounded descriptor-relative transfer. Bulk hashing belongs to revalidation.
use super::*;
use crate::cleanup::{components, rename_exclusive};
use parakeet_application::storage::content::removal::{
    AudioRecoveryState, AudioRemovalJournal, ReviewedOwnedAudioTrack,
};

pub(super) async fn stage(
    held: Arc<HeldFilesystem>,
    target: AudioStagingTarget<'_>,
) -> Result<(), AudioStageFileError> {
    use AudioStageFileError::*;
    let entry = target.entry();
    if held.scope != *target.scope() {
        return Err(ScopeChanged);
    }
    if entry.state != AudioRecoveryState::Moving
        || entry.track_id != target.track().track_id
        || !uuid::Uuid::parse_str(target.plan_id())
            .is_ok_and(|id| id.to_string() == target.plan_id())
        || entry.staging_relative_path
            != AudioRemovalJournal::staging_path(target.plan_id(), entry.ordinal)
    {
        return Err(InvalidTarget);
    }
    let plan_id = target.plan_id().to_owned();
    let ordinal = entry.ordinal;
    let track = target.track().clone();
    // Keep the owned lease descriptors in the blocking worker as well as
    // the journal driver, through the final sync and identity checks.
    tokio::task::spawn_blocking(move || transfer(&held, &plan_id, ordinal, &track, File::sync_all))
        .await
        .map_err(|error| Files(CapabilityError::new(error)))?
}

fn transfer(
    held: &HeldFilesystem,
    plan_id: &str,
    ordinal: u32,
    track: &ReviewedOwnedAudioTrack,
    sync_payload: impl FnOnce(&File) -> io::Result<()>,
) -> Result<(), AudioStageFileError> {
    use AudioStageFileError::*;
    let scope = &held.anchored;
    if !held.still_holds_scope().map_err(files)? {
        return Err(ScopeChanged);
    }
    let relative = Path::new(&track.saved_path)
        .strip_prefix(&scope.canonical)
        .ok()
        .and_then(Path::to_str)
        .ok_or(InvalidTarget)?;
    let parts = components(relative).map_err(|_| InvalidTarget)?;
    let (source_name, source_parts) = parts.split_last().ok_or(InvalidTarget)?;
    if parts.len() > MAX_LOCATOR_COMPONENTS {
        return Err(InvalidTarget);
    }
    let source_dir = directory(&scope.root, source_parts, false).map_err(|_| SourceChanged)?;
    let source_file = open_file(&source_dir, source_name).map_err(|_| SourceChanged)?;
    let device = held.scope.root_identity.device;
    if track.identity.device != device || source_dir.metadata().map_err(files)?.dev() != device {
        return Err(OtherVolume);
    }
    let before = source_stat(&source_file, track, true)?;
    let destination = private_destination(&scope.root, plan_id, device, true)?;
    let destination_name = ordinal.to_string();

    // The no-overwrite flag is authoritative even when a competing name is
    // inserted after this check. An existing target is never a replay here.
    match open_file(&destination.files, &destination_name) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Ok(_) => return Err(DestinationOccupied),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Err(DestinationOccupied),
        Err(error) => return Err(files(error)),
    }
    if !held.still_holds_scope().map_err(files)? {
        return Err(ScopeChanged);
    }
    let current_destination = private_destination(&scope.root, plan_id, device, false)?;
    if !destination
        .same_hierarchy(&current_destination)
        .map_err(files)?
    {
        return Err(UnsafeDestination);
    }

    let current_parent = directory(&scope.root, source_parts, false).map_err(|_| SourceChanged)?;
    let current_source = open_file(&current_parent, source_name).map_err(|_| SourceChanged)?;
    if !same_file(&source_dir, &current_parent).map_err(files)?
        || source_stat(&current_source, track, true)? != before
        || source_stat(&source_file, track, true)? != before
    {
        return Err(SourceChanged);
    }
    rename_exclusive(
        &source_dir,
        source_name,
        &destination.files,
        &destination_name,
    )
    .map_err(|error| match error.raw_os_error() {
        Some(libc::EEXIST | libc::ENOTEMPTY) => DestinationOccupied,
        Some(libc::EXDEV) => OtherVolume,
        _ => files(error),
    })?;

    // After rename, ctime can legitimately change. The destination must be
    // the same inode as the pinned source descriptor, with unchanged content
    // metadata and one link. Never undo a move when verification is uncertain.
    let verify_moved = || -> Result<File, AudioStageFileError> {
        let original =
            directory(&scope.root, source_parts, false).map_err(|_| DestinationUncertain)?;
        let recovery = private_destination(&scope.root, plan_id, device, false)
            .map_err(|_| DestinationUncertain)?;
        if !same_file(&original, &source_dir).map_err(files)?
            || !recovery.same_hierarchy(&destination).map_err(files)?
            || !open_file(&original, source_name)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            return Err(DestinationUncertain);
        }
        let destination =
            open_file(&recovery.files, &destination_name).map_err(|_| DestinationUncertain)?;
        if source_stat(&destination, track, false).map_err(|_| DestinationUncertain)?
            != source_stat(&source_file, track, false).map_err(|_| DestinationUncertain)?
        {
            return Err(DestinationUncertain);
        }
        Ok(destination)
    };

    let payload = verify_moved();
    let payload_sync = payload.and_then(|file| sync_payload(&file).map_err(sync_error));
    // Sync both names and the recovery hierarchy even on a post-rename
    // error. An earlier failed attempt may have left a directory entry whose
    // parent was never synced.
    let directory_sync = sync_directories([
        &source_dir,
        &destination.files,
        &destination.operation,
        &destination.namespace,
        &*scope.root,
    ]);
    payload_sync?;
    directory_sync?;
    verify_moved()?;
    if !held.still_holds_scope().map_err(files)? {
        return Err(ScopeChanged);
    }
    Ok(())
}

struct StagingDirectories {
    namespace: File,
    operation: File,
    files: File,
}

impl StagingDirectories {
    fn same_hierarchy(&self, other: &Self) -> io::Result<bool> {
        Ok(same_file(&self.namespace, &other.namespace)?
            && same_file(&self.operation, &other.operation)?
            && same_file(&self.files, &other.files)?)
    }
}

fn private_destination(
    root: &File,
    plan_id: &str,
    device: u64,
    create: bool,
) -> Result<StagingDirectories, AudioStageFileError> {
    let namespace = private_child(root, ".owned-audio-recovery", device, create)?;
    let operation = private_child(&namespace, plan_id, device, create)?;
    let files = private_child(&operation, "files", device, create)?;
    Ok(StagingDirectories {
        namespace,
        operation,
        files,
    })
}

fn private_child(
    parent: &File,
    name: &str,
    device: u64,
    create: bool,
) -> Result<File, AudioStageFileError> {
    use AudioStageFileError::*;
    let child = directory(parent, &[name], create).map_err(|error| match error.raw_os_error() {
        Some(libc::ELOOP | libc::ENOTDIR) => UnsafeDestination,
        _ => files(error),
    })?;
    let meta = child.metadata().map_err(files)?;
    validate_private_directory(&meta, device)?;
    Ok(child)
}

pub(super) fn validate_private_directory(
    meta: &Metadata,
    device: u64,
) -> Result<(), AudioStageFileError> {
    use AudioStageFileError::*;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o7777 != 0o700 {
        return Err(UnsafeDestination);
    }
    if meta.dev() != device {
        return Err(OtherVolume);
    }
    Ok(())
}

fn sync_directories<'a>(
    directories: impl IntoIterator<Item = &'a File>,
) -> Result<(), AudioStageFileError> {
    let mut result = Ok(());
    for directory in directories {
        result = result.and(directory.sync_all());
    }
    result.map_err(sync_error)
}

fn source_stat(
    file: &File,
    track: &ReviewedOwnedAudioTrack,
    exact_ctime: bool,
) -> Result<FileStat, AudioStageFileError> {
    let meta = file.metadata().map_err(files)?;
    let stat = FileStat::of(&meta);
    if !meta.is_file()
        || stat.links != 1
        || stat.key != track.identity
        || stat.bytes != track.logical_bytes
        || stat.allocated != track.allocated_bytes
        || stat.modified_ns != track.modified_ns
        || (exact_ctime && stat.changed_ns != track.changed_ns)
    {
        return Err(AudioStageFileError::SourceChanged);
    }
    Ok(stat)
}

fn same_file(first: &File, second: &File) -> io::Result<bool> {
    Ok(identity(&first.metadata()?) == identity(&second.metadata()?))
}

fn files(error: io::Error) -> AudioStageFileError {
    AudioStageFileError::Files(CapabilityError::new(error))
}

fn sync_error(error: io::Error) -> AudioStageFileError {
    AudioStageFileError::Sync(CapabilityError::new(error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_device_mismatch_and_atomic_collision_preserve_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = open_directory(temp.path()).unwrap();
        let plan = uuid::Uuid::new_v4().to_string();
        let device = root.metadata().unwrap().dev();
        let staging = private_destination(&root, &plan, device, true).unwrap();

        // Validate the descriptor's device, without mounting another volume.
        assert!(matches!(
            private_destination(&root, &plan, device ^ 1, false),
            Err(AudioStageFileError::OtherVolume)
        ));

        let source = temp.path().join("fixture.caf");
        let occupied = temp
            .path()
            .join(AudioRemovalJournal::staging_path(&plan, 0));
        fs::write(&source, b"synthetic source").unwrap();
        fs::write(&occupied, b"existing staging payload").unwrap();
        // Check the rename primitive itself, independently of the preflight.
        let error = rename_exclusive(&root, "fixture.caf", &staging.files, "0").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(source).unwrap(), b"synthetic source");
        assert_eq!(fs::read(occupied).unwrap(), b"existing staging payload");
    }

    #[test]
    fn payload_sync_failure_after_real_rename_retains_the_staged_inode() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let database = root.join("fixture.db");
        fs::write(&database, b"synthetic scope").unwrap();
        let source = root.join("fixture.caf");
        let bytes = b"synthetic audio payload";
        fs::write(&source, bytes).unwrap();

        let storage = LocalStorageInspection {
            root: root.clone(),
            database,
        };
        let expected = AudioScope::new(&storage).unwrap().review_scope().unwrap();
        let held = acquire(&storage, expected, vec![]).unwrap();
        let stat = FileStat::of(&fs::metadata(&source).unwrap());
        let track = ReviewedOwnedAudioTrack {
            track_id: "synthetic-track".into(),
            saved_path: source.to_str().unwrap().into(),
            identity: stat.key,
            logical_bytes: stat.bytes,
            allocated_bytes: stat.allocated,
            modified_ns: stat.modified_ns,
            changed_ns: stat.changed_ns,
            sha256: stream_audio_sha256(&bytes[..]).unwrap().0,
        };
        let plan_id = uuid::Uuid::new_v4().to_string();
        let result = transfer(&held.files, &plan_id, 0, &track, |_| {
            Err(io::Error::other("injected payload sync failure"))
        });
        assert!(matches!(result, Err(AudioStageFileError::Sync(_))));
        let staged = root.join(AudioRemovalJournal::staging_path(&plan_id, 0));
        assert!(!source.exists());
        assert_eq!(fs::read(&staged).unwrap(), bytes);
        assert_eq!(
            FileStat::of(&fs::metadata(staged).unwrap()).key,
            track.identity
        );
    }
}
