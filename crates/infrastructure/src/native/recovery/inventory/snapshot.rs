//! Read-only ownership check for the reserved transcript snapshot names.
use super::*;
use jesinia_application::transcript_snapshot::*;
use std::os::unix::fs::FileExt;

pub(super) const NAMES: [&str; 2] = [TRANSCRIPT_SNAPSHOT_FILE, TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE];

pub(super) enum SnapshotEntry {
    Absent,
    Owned(EvidenceFile),
    /// Left in place. The signature binds a review to what it saw.
    NotStarted(Metadata),
    Unowned,
}

/// Only an ordinary file of ours with one link on the folder's volume is
/// opened, without following links, and only its header is read.
pub(super) fn snapshot_entry(
    folder: &File,
    name: &str,
    device: u64,
    session: &CaptureSessionId,
) -> SnapshotEntry {
    use SnapshotEntry::*;
    let stat = match statat(folder, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(rustix::io::Errno::NOENT) => return Absent,
        Err(_) => return Unowned,
    };
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || stat.st_dev as u64 != device
    {
        return Unowned;
    }
    let Ok(Some(file)) = EvidenceFile::open(folder, name) else {
        return Unowned;
    };
    if (file.metadata.dev(), file.metadata.ino()) != (device, stat.st_ino) {
        return Unowned;
    }
    match content(&file.file, name, session) {
        Ok(TranscriptSnapshotContent::Owned) => Owned(file),
        Ok(TranscriptSnapshotContent::NotStarted) => NotStarted(file.metadata),
        _ => Unowned,
    }
}

/// Reads by position, so a later digest of the same file starts where it should.
pub(super) fn content(
    file: &File,
    name: &str,
    session: &CaptureSessionId,
) -> io::Result<TranscriptSnapshotContent> {
    let mut start = vec![0; transcript_snapshot_header(session).len()];
    let mut read = 0;
    while read < start.len() {
        match file.read_at(&mut start[read..], read as u64)? {
            0 => break,
            count => read += count,
        }
    }
    Ok(classify_transcript_snapshot(name, &start[..read], session))
}
