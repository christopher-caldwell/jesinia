use crate::cleanup::{directory, observation::open_root, open_file};
use async_trait::async_trait;
use parakeet_application::{
    CapabilityError,
    recording_work::{
        RecordingWorkAccess, RecordingWorkError, RecordingWorkLease, RecordingWorkOwnership,
    },
};
use rustix::fs::{Mode, OFlags, openat};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct LocalRecordingWorkOwnership {
    database: PathBuf,
}

impl LocalRecordingWorkOwnership {
    pub fn new(database: &Path) -> Self {
        Self {
            database: database.into(),
        }
    }
}

struct HeldRecordingWork {
    database: PathBuf,
    database_key: (u64, u64),
    directory_name: String,
    directory_key: (u64, u64),
    marker_name: String,
    marker: File,
}

struct LocalRecordingWorkLease(Arc<HeldRecordingWork>);

#[async_trait]
impl RecordingWorkOwnership for LocalRecordingWorkOwnership {
    async fn try_acquire(
        &self,
        recording_id: &str,
        access: RecordingWorkAccess,
    ) -> Result<Option<Box<dyn RecordingWorkLease>>, RecordingWorkError> {
        let marker_name = format!("{:x}.lock", Sha256::digest(recording_id.as_bytes()));
        let database = self.database.clone();
        let held = tokio::task::spawn_blocking(move || acquire(&database, marker_name, access))
            .await
            .map_err(CapabilityError::new)?
            .map_err(CapabilityError::new)?;
        Ok(held.map(|held| Box::new(LocalRecordingWorkLease(Arc::new(held))) as Box<_>))
    }
}

#[async_trait]
impl RecordingWorkLease for LocalRecordingWorkLease {
    async fn verify(&self) -> Result<(), RecordingWorkError> {
        let held = self.0.clone();
        tokio::task::spawn_blocking(move || held.verify())
            .await
            .map_err(CapabilityError::new)?
            .map_err(|error| CapabilityError::new(error).into())
    }
}

impl HeldRecordingWork {
    fn verify(&self) -> io::Result<()> {
        let (parent, database) = open_database(&self.database)?;
        let directory = open_lease_directory(&parent, &self.directory_name, false)?;
        let marker = open_file(&directory, &self.marker_name)?;
        validate_marker(&marker)?;
        if key(&database)? != self.database_key
            || key(&directory)? != self.directory_key
            || key(&marker)? != key(&self.marker)?
        {
            return Err(changed());
        }
        Ok(())
    }
}

fn acquire(
    database: &Path,
    marker_name: String,
    access: RecordingWorkAccess,
) -> io::Result<Option<HeldRecordingWork>> {
    let database = database.canonicalize()?;
    let (parent, database_file) = open_database(&database)?;
    let name = database
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(changed)?;
    let directory_name = format!("{name}.recording-work-leases");
    let directory = open_lease_directory(&parent, &directory_name, true)?;
    let flags =
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let marker = File::from(openat(
        &directory,
        &*marker_name,
        flags,
        Mode::RUSR | Mode::WUSR,
    )?);
    validate_marker(&marker)?;
    let locked = match access {
        RecordingWorkAccess::Shared => fs2::FileExt::try_lock_shared(&marker),
        RecordingWorkAccess::Exclusive => fs2::FileExt::try_lock_exclusive(&marker),
    };
    match locked {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        Err(error) => return Err(error),
    }
    let held = HeldRecordingWork {
        database,
        database_key: key(&database_file)?,
        directory_name,
        directory_key: key(&directory)?,
        marker_name,
        marker,
    };
    held.verify()?;
    Ok(Some(held))
}

fn open_database(path: &Path) -> io::Result<(File, File)> {
    let parent = open_root(path.parent().ok_or_else(changed)?)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(changed)?;
    let file = open_file(&parent, name)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(changed());
    }
    Ok((parent, file))
}

fn open_lease_directory(parent: &File, name: &str, create: bool) -> io::Result<File> {
    let dir = directory(parent, &[name], create)?;
    let meta = dir.metadata()?;
    // SAFETY: geteuid reads the process identity without touching memory.
    if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
        return Err(changed());
    }
    Ok(dir)
}

fn validate_marker(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    // SAFETY: geteuid reads the process identity without touching memory.
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(changed());
    }
    Ok(())
}

fn changed() -> io::Error {
    io::Error::other("recording work ownership is unsafe or changed")
}

fn key(file: &File) -> io::Result<(u64, u64)> {
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}
