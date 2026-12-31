//! Descriptor-relative publication of the transcript snapshot.
//!
//! Every name is resolved inside the one folder opened by `stage`. A lock on
//! that directory, which creates no file, serializes writers.
use super::*;
use jesinia_application::{recording_folder::FolderIdentity, transcript_snapshot::*};
use rustix::fs::{FlockOperation, RenameFlags, Stat, flock, fstat, renameat_with, unlinkat};
use std::os::unix::fs::{FileExt, PermissionsExt};

use TranscriptSnapshotFileError::{Busy, Changed, Failed, FolderChanged, Occupied};

const PUBLISHED: &str = TRANSCRIPT_SNAPSHOT_FILE;
const TEMPORARY: &str = TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE;

pub struct LocalTranscriptSnapshots {
    root: PathBuf,
}

impl LocalTranscriptSnapshots {
    /// The caller supplies the already selected absolute storage root.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

#[async_trait]
impl TranscriptSnapshotFiles for LocalTranscriptSnapshots {
    async fn stage(
        &self,
        target: TranscriptSnapshotTarget,
        body: Vec<u8>,
    ) -> Result<Box<dyn StagedTranscriptSnapshot>, TranscriptSnapshotFileError> {
        let root = self.root.clone();
        let staged = tokio::task::spawn_blocking(move || Staged::write(root, target, &body))
            .await
            .map_err(failed)??;
        Ok(Box::new(staged))
    }
}

/// File evidence that stays comparable across renames, which may change ctime.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Seen {
    identity: FolderIdentity,
    size: u64,
    modified: (i64, i64),
    links: u64,
    mode: u32,
    owner: u32,
}

impl From<Stat> for Seen {
    fn from(stat: Stat) -> Self {
        Self {
            identity: FolderIdentity {
                device: stat.st_dev as u64,
                inode: stat.st_ino,
            },
            size: stat.st_size as u64,
            modified: (stat.st_mtime, stat.st_mtime_nsec),
            links: stat.st_nlink as u64,
            mode: u32::from(stat.st_mode),
            owner: stat.st_uid,
        }
    }
}

fn seen(folder: &File, name: &str) -> Result<Option<Seen>, TranscriptSnapshotFileError> {
    match statat(folder, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat.into())),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(error) => Err(system(error)),
    }
}

fn failed(error: impl std::error::Error + Send + Sync + 'static) -> TranscriptSnapshotFileError {
    Failed(CapabilityError::new(error))
}

fn system(error: rustix::io::Errno) -> TranscriptSnapshotFileError {
    failed(io::Error::from(error))
}

/// The capture folder, only while it is still the directory the caller resolved.
fn open_folder(
    root: &Path,
    session: &CaptureSessionId,
    expected: FolderIdentity,
) -> Result<File, TranscriptSnapshotFileError> {
    let canonical = root.canonicalize().map_err(failed)?;
    let root = open_root(&canonical).map_err(failed)?;
    let device = root.metadata().map_err(failed)?.dev();
    let captures = directory(&root, &["captures"], false).map_err(|_| FolderChanged)?;
    let folder = directory(&captures, &[session.as_str()], false).map_err(|_| FolderChanged)?;
    let found = folder.metadata().map_err(failed)?;
    for info in [&captures.metadata().map_err(failed)?, &found] {
        if info.dev() != device || info.uid() != unsafe { libc::geteuid() } {
            return Err(FolderChanged);
        }
    }
    if (found.dev(), found.ino()) != (expected.device, expected.inode) {
        return Err(FolderChanged);
    }
    Ok(folder)
}

/// Keep the descriptor open so its inode cannot be reused during a comparison.
struct OwnedSnapshot {
    evidence: EvidenceFile,
    state: Seen,
}

fn owned_snapshot(
    folder: &File,
    name: &str,
    target: &TranscriptSnapshotTarget,
) -> Result<Option<OwnedSnapshot>, TranscriptSnapshotFileError> {
    let evidence = match snapshot_entry(folder, name, target.folder.device, &target.session) {
        SnapshotEntry::Absent => return Ok(None),
        SnapshotEntry::Owned(evidence) => evidence,
        SnapshotEntry::NotStarted(_) | SnapshotEntry::Unowned => return Err(Occupied),
    };
    let state = fstat(&evidence.file).map_err(system)?.into();
    if !same_evidence(
        &evidence.metadata,
        &evidence.file.metadata().map_err(failed)?,
    ) || seen(folder, name)? != Some(state)
    {
        return Err(Changed);
    }
    Ok(Some(OwnedSnapshot { evidence, state }))
}

/// Dropping this releases the folder lock with its descriptor.
struct Staged {
    root: PathBuf,
    target: TranscriptSnapshotTarget,
    folder: File,
    /// The exact file returned by exclusive creation. Never reopen it for writes.
    temporary: File,
    written: Option<Seen>,
    previous: Option<OwnedSnapshot>,
    done: bool,
}

impl Staged {
    fn prepare(
        root: PathBuf,
        target: TranscriptSnapshotTarget,
    ) -> Result<Self, TranscriptSnapshotFileError> {
        let folder = open_folder(&root, &target.session, target.folder)?;
        match flock(&folder, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Err(Busy),
            Err(error) => return Err(system(error)),
        }
        open_folder(&root, &target.session, target.folder)?;
        if other_entries(&folder, &target.session)
            .map_err(failed)?
            .any()
        {
            return Err(Occupied);
        }
        let previous = owned_snapshot(&folder, PUBLISHED, &target)?;
        if let Some(interrupted) = owned_snapshot(&folder, TEMPORARY, &target)? {
            // A crash may leave a temporary copy with its full ownership header.
            if seen(&folder, TEMPORARY)? != Some(interrupted.state) {
                return Err(Changed);
            }
            unlinkat(&folder, TEMPORARY, AtFlags::empty()).map_err(system)?;
            drop(interrupted);
        }
        let temporary = File::from(
            openat(
                &folder,
                TEMPORARY,
                OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::CREATE | OFlags::EXCL,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(|error| match error {
                rustix::io::Errno::EXIST => Occupied,
                error => system(error),
            })?,
        );
        Ok(Self {
            root,
            target,
            folder,
            temporary,
            written: None,
            previous,
            done: false,
        })
    }

    fn write(
        root: PathBuf,
        target: TranscriptSnapshotTarget,
        body: &[u8],
    ) -> Result<Self, TranscriptSnapshotFileError> {
        let mut staged = Self::prepare(root, target)?;
        let header = transcript_snapshot_header(&staged.target.session);
        // The process umask may have narrowed the mode.
        staged
            .temporary
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(failed)?;
        staged.check_temporary(0)?;
        // The header is durable, with its name, before any private content.
        staged
            .temporary
            .write_all_at(header.as_bytes(), 0)
            .map_err(failed)?;
        staged.temporary.sync_all().map_err(failed)?;
        staged.folder.sync_all().map_err(failed)?;
        open_folder(&staged.root, &staged.target.session, staged.target.folder)?;
        staged.check_temporary(header.len() as u64)?;
        staged.check_header()?;
        staged
            .temporary
            .write_all_at(body, header.len() as u64)
            .map_err(failed)?;
        staged.temporary.sync_all().map_err(failed)?;
        staged.check_header()?;
        staged.written = Some(staged.check_temporary((header.len() + body.len()) as u64)?);
        Ok(staged)
    }

    fn check_header(&self) -> Result<(), TranscriptSnapshotFileError> {
        match snapshot::content(&self.temporary, TEMPORARY, &self.target.session).map_err(failed)? {
            TranscriptSnapshotContent::Owned => Ok(()),
            _ => Err(Changed),
        }
    }

    fn check_temporary(&self, bytes: u64) -> Result<Seen, TranscriptSnapshotFileError> {
        let state = Seen::from(fstat(&self.temporary).map_err(system)?);
        if state.size != bytes
            || state.links != 1
            || state.mode & 0o7777 != 0o600
            || seen(&self.folder, TEMPORARY)? != Some(state)
        {
            return Err(Changed);
        }
        Ok(state)
    }

    fn publish(&mut self) -> Result<(), TranscriptSnapshotFileError> {
        let session = &self.target.session;
        let check_folder = || open_folder(&self.root, session, self.target.folder);
        check_folder()?;
        if other_entries(&self.folder, session).map_err(failed)?.any() {
            return Err(Changed);
        }
        let written = self.written.ok_or(Changed)?;
        let confirm = self.check_temporary(written.size)?;
        if confirm != written {
            return Err(Changed);
        }
        let previous = self.previous.as_ref().map(|old| old.state);
        if seen(&self.folder, PUBLISHED)? != previous {
            return Err(Changed);
        }
        let rename = |from, to, flags| renameat_with(&self.folder, from, &self.folder, to, flags);
        if let Some(old) = &self.previous {
            if !same_evidence(
                &old.evidence.metadata,
                &old.evidence.file.metadata().map_err(failed)?,
            ) {
                return Err(Changed);
            }
            // Swap, so whatever held the name is still there to examine.
            rename(TEMPORARY, PUBLISHED, RenameFlags::EXCHANGE).map_err(system)?;
            let destination = seen(&self.folder, PUBLISHED)?;
            let displaced = seen(&self.folder, TEMPORARY)?;
            if destination != Some(written) || displaced != previous {
                // Restore the names only while the destination still holds our write.
                if destination == Some(written) && displaced.is_some() {
                    rename(TEMPORARY, PUBLISHED, RenameFlags::EXCHANGE).map_err(system)?;
                }
                return Err(Changed);
            }
        } else {
            rename(TEMPORARY, PUBLISHED, RenameFlags::NOREPLACE).map_err(|error| match error {
                rustix::io::Errno::EXIST => Occupied,
                error => system(error),
            })?;
            if seen(&self.folder, PUBLISHED)? != Some(written) {
                return Err(Changed);
            }
        }
        self.done = true;
        self.folder.sync_all().map_err(failed)?;
        if previous.is_some() {
            if seen(&self.folder, TEMPORARY)? != previous {
                return Err(Changed);
            }
            unlinkat(&self.folder, TEMPORARY, AtFlags::empty()).map_err(system)?;
            self.folder.sync_all().map_err(failed)?;
        }
        check_folder().map(drop)
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let Ok(state) = fstat(&self.temporary).map(Seen::from) else {
            return;
        };
        // The live descriptor pins the inode even on failure before the header.
        // A fully staged file must also still be unchanged.
        if state.links == 1
            && self.written.is_none_or(|written| written == state)
            && matches!(
                snapshot::content(&self.temporary, TEMPORARY, &self.target.session),
                Ok(TranscriptSnapshotContent::Owned | TranscriptSnapshotContent::NotStarted)
            )
            && seen(&self.folder, TEMPORARY).ok().flatten() == Some(state)
            && unlinkat(&self.folder, TEMPORARY, AtFlags::empty()).is_ok()
        {
            let _ = self.folder.sync_all();
        }
    }
}

#[async_trait]
impl StagedTranscriptSnapshot for Staged {
    async fn publish(mut self: Box<Self>) -> Result<(), TranscriptSnapshotFileError> {
        tokio::task::spawn_blocking(move || Staged::publish(&mut self))
            .await
            .map_err(failed)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn cleanup_before_the_header_is_bound_to_the_created_file() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let session = CaptureSessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let folder = root_path.join("captures").join(session.as_str());
        fs::create_dir_all(&folder).unwrap();
        let metadata = folder.metadata().unwrap();
        let target = TranscriptSnapshotTarget {
            session,
            folder: FolderIdentity {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
        };
        let temporary = folder.join(TEMPORARY);

        // An interrupted stage may have produced no bytes at all.
        let staged = Staged::prepare(root_path.clone(), target.clone()).unwrap();
        drop(staged);
        assert!(!temporary.exists());

        // A different empty file at that name is never the writer's file.
        let staged = Staged::prepare(root_path, target).unwrap();
        fs::remove_file(&temporary).unwrap();
        fs::write(&temporary, []).unwrap();
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)).unwrap();
        let replacement = temporary.metadata().unwrap();
        drop(staged);
        assert_eq!(temporary.metadata().unwrap().ino(), replacement.ino());
        assert_eq!(fs::read(&temporary).unwrap(), b"");
        assert!(!folder.join(PUBLISHED).exists());
    }
}
