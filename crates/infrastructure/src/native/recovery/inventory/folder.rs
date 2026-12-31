//! Read-only check of the one capture directory that belongs to a recording.
use super::*;
use jesinia_application::recording_folder::*;
use jesinia_domain::TrackKind;

pub struct LocalRecordingFolders {
    root: PathBuf,
}

impl LocalRecordingFolders {
    /// The caller supplies the already selected absolute storage root.
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

#[async_trait]
impl RecordingFolderInspection for LocalRecordingFolders {
    async fn inspect(
        &self,
        target: RecordingFolderTarget,
    ) -> Result<Result<ObservedRecordingFolder, RecordingFolderUnavailable>, CapabilityError> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || observe(&root, &target))
            .await
            .map_err(CapabilityError::new)
    }
}

fn observe(
    selected: &Path,
    target: &RecordingFolderTarget,
) -> Result<ObservedRecordingFolder, RecordingFolderUnavailable> {
    use RecordingFolderUnavailable::*;
    // The selected root may be reached through an alias such as /var. Nothing
    // below it may be a link.
    let canonical = selected.canonicalize().map_err(|_| FolderMissing)?;
    let relative = Path::new("captures").join(target.session.as_str());
    let spellings = [selected.join(&relative), canonical.join(&relative)];
    if target
        .saved_folder
        .as_deref()
        .is_some_and(|saved| !spellings.iter().any(|path| Path::new(saved) == path))
    {
        return Err(OutsideLibrary);
    }

    // Every saved locator must name a source directly inside that directory.
    let mut expected = Vec::new();
    for audio in &target.audio {
        let path = Path::new(&audio.path);
        let name = spellings
            .iter()
            .find_map(|folder| path.strip_prefix(folder).ok())
            .and_then(Path::to_str)
            .ok_or(OutsideLibrary)?;
        let allowed = match audio.kind {
            TrackKind::Microphone => name.starts_with("microphone") && is_capture_audio_name(name),
            TrackKind::System => name.starts_with("system") && is_capture_audio_name(name),
            TrackKind::Playback => name == PLAYBACK,
            TrackKind::File => false,
        };
        if !allowed {
            return Err(OutsideLibrary);
        }
        expected.push((audio, name));
    }

    let root = open_root(&canonical).map_err(|_| UnsafeFolder)?;
    let open = |parts: &[&str]| {
        directory(&root, parts, false).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                FolderMissing
            } else {
                UnsafeFolder
            }
        })
    };
    let captures = open(&["captures"])?;
    let folder = open(&["captures", target.session.as_str()])?;
    let device = root.metadata().map_err(|_| UnsafeFolder)?.dev();
    let identity = folder.metadata().map_err(|_| UnsafeFolder)?;
    for info in [&captures.metadata().map_err(|_| UnsafeFolder)?, &identity] {
        if info.dev() != device || info.uid() != unsafe { libc::geteuid() } {
            return Err(UnsafeFolder);
        }
    }

    // The session request or manifest has to name this capture.
    let mut identified = false;
    for (name, kind) in [
        ("session.json", CaptureArtifactKind::Request),
        (MANIFEST, CaptureArtifactKind::Manifest),
    ] {
        let Some(file) = owned_file(&folder, name, device)? else {
            continue;
        };
        let metadata = file.metadata().map_err(|_| UnsafeFile)?;
        let evidence = EvidenceFile {
            name: name.into(),
            file,
            metadata,
        };
        match sidecar_state(&evidence, kind, &target.session, &mut false) {
            CaptureArtifactState::Observed => identified = true,
            CaptureArtifactState::Conflicting => return Err(IdentityConflict),
            _ => return Err(Unidentified),
        }
    }
    if !identified {
        return Err(Unidentified);
    }
    // The capture report travels with the folder, so it must be just as safe.
    owned_file(&folder, REPORT, device)?;

    let mut present = Vec::new();
    let mut missing = Vec::new();
    for (audio, name) in expected {
        let readable = owned_file(&folder, name, device)?.is_some_and(|file| {
            file.metadata()
                .is_ok_and(|metadata| metadata.len() > 0 && audio.available)
        });
        if readable {
            present.push(audio.kind.clone());
        } else {
            missing.push(audio.kind.clone());
        }
    }
    if present.is_empty() {
        return Err(AudioMissing);
    }

    let unrecognized_entries = unrecognized(&folder).map_err(|_| UnsafeFolder)?;
    // The name must still lead to the directory that was read.
    let current = open(&["captures", target.session.as_str()])?
        .metadata()
        .map_err(|_| Changed)?;
    if !same_file(&current, &identity) {
        return Err(Changed);
    }
    Ok(ObservedRecordingFolder {
        path: canonical.join(relative),
        identity: FolderIdentity {
            device: identity.dev(),
            inode: identity.ino(),
        },
        audio: present,
        missing_audio: missing,
        unrecognized_entries,
    })
}

/// None when the name is absent. Links, special files, extra hard links and
/// other owners' files are refused.
fn owned_file(
    folder: &File,
    name: &str,
    device: u64,
) -> Result<Option<File>, RecordingFolderUnavailable> {
    use RecordingFolderUnavailable::UnsafeFile;
    let Some(file) = optional(open_file(folder, name)).map_err(|_| UnsafeFile)? else {
        return Ok(None);
    };
    let metadata = file.metadata().map_err(|_| UnsafeFile)?;
    if metadata.dev() != device || check_file(&metadata).is_err() {
        return Err(UnsafeFile);
    }
    Ok(Some(file))
}

/// Matches what removal review recognizes, so the flag predicts it.
fn unrecognized(folder: &File) -> io::Result<bool> {
    for (index, entry) in Dir::read_from(folder)?
        .take(DIRECTORY_LOOKAHEAD)
        .enumerate()
    {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if index + 1 == DIRECTORY_LOOKAHEAD
            || (!matches!(name, b"." | b"..")
                && !KNOWN.iter().any(|(known, _)| known.as_bytes() == name))
        {
            return Ok(true);
        }
    }
    Ok(false)
}
