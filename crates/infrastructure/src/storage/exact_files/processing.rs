//! Exact work and cleanup names borrowed under the existing review scope.
use super::*;
use crate::{
    cleanup::{directory, known_path, signature},
    jobs::FileProcessingOwnership,
    storage::processing_inventory::{
        CHECKPOINT_LIMIT, CHUNK_FOLDERS, REQUEST_LIMIT, inspect_request,
    },
    whisper_resume::{inventory_checkpoint, is_checkpoint},
};
use parakeet_application::{
    cleanup::{CleanupFile, CleanupState, MAX_FILES},
    storage::content::processing_inventory::{
        ProcessingArtifactKind, ProcessingArtifactRun, ProcessingArtifactState,
        ProcessingConfigurationEvidence,
    },
};
use rustix::fs::Dir;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::Metadata,
    io::Read,
};

const DIRECTORY_LIMIT: usize = 1024;

type NameStamp = (u64, u64, u64, i128, i128, u64);

impl GuardedFiles {
    pub(super) fn processing_names(
        &self,
        input: ExactProcessingInput,
        pass: ExactFilePass,
    ) -> Result<ExactProcessingObservation, CapabilityError> {
        use ProcessingArtifactKind::*;
        let mut evidence = ExactProcessingObservation {
            namespace_stamp: [0; 32],
            names: Vec::new(),
            missing: false,
            unresolved: false,
            unattributed: 0,
        };
        let run = input.run;
        if run.active || !canonical_uuid(&run.id) {
            evidence.unresolved = true;
            return Ok(evidence);
        }
        let lease = self.processing_marker(&run.id)?;
        let run_path = ["models", "work", run.id.as_str()];
        let work = match self.owned_directory(&run_path) {
            Ok(Some(work)) => work,
            Ok(None) => {
                evidence.namespace_stamp = namespace_stamp(&lease, &[]);
                evidence.missing = true;
                return Ok(evidence);
            }
            Err(_) => {
                evidence.unresolved = true;
                return Ok(evidence);
            }
        };
        let initial = stamp(&work).map_err(CapabilityError::new)?;
        let mut directories = vec![Some(initial)];
        let mut names = BTreeMap::new();
        let mut coverage =
            collect_names(&work, None, &mut names, &mut evidence).map_err(CapabilityError::new)?;
        for folder in CHUNK_FOLDERS {
            let path = ["models", "work", run.id.as_str(), folder];
            match self.owned_directory(&path) {
                Ok(Some(child)) => {
                    directories.push(Some(stamp(&child).map_err(CapabilityError::new)?));
                    coverage &= collect_names(&child, Some(folder), &mut names, &mut evidence)
                        .map_err(CapabilityError::new)?;
                }
                Ok(None) => directories.push(None),
                Err(_) => {
                    directories.push(None);
                    evidence.unattributed += 1;
                    evidence.unresolved = true;
                }
            }
        }
        evidence.namespace_stamp = namespace_stamp(&lease, &directories);
        let bound = run.configuration == ProcessingConfigurationEvidence::BoundRequest
            && input.cleanup_claims.is_some()
            && coverage;
        evidence.unresolved |= !bound;
        let nemotron = matches!(
            run.model.as_deref(),
            Some("nemotron3-offline" | "nemotron3-fast128")
        );
        if nemotron {
            names
                .entry((Request, "request.json".into()))
                .or_insert(None);
            names
                .entry((DecodedAudio, "audio.f32".into()))
                .or_insert(None);
        }
        let root = Path::new(&self.scope.canonical_root);
        let mut request_verified = false;
        // Request sorts before PCM. The configuration is the durable path
        // attribution required for separately binding the derivative.
        for ((kind, name), folder) in names {
            let relative = format!("models/work/{}/{name}", run.id);
            let eligible = bound
                && !input
                    .cleanup_claims
                    .as_ref()
                    .is_some_and(|claims| claims.contains(&relative));
            let mut observed = exact_inventory_name(
                &self.root,
                self.scope.root_identity,
                ExactNameTarget {
                    relative: &relative,
                    private: false,
                    expected_parent: None,
                    pass,
                },
                |file, meta| {
                    if !eligible {
                        return Err(ArtifactNameState::Uncertain);
                    }
                    match kind {
                        Request => verify_request(root, &run, file, meta)?,
                        DecodedAudio
                            if request_verified && meta.len() > 0 && meta.len() % 4 == 0 => {}
                        WhisperChunk | ParakeetChunk => {
                            let folder = folder.ok_or(ArtifactNameState::Unsafe)?;
                            let (_, leaf) =
                                name.split_once('/').ok_or(ArtifactNameState::Unsafe)?;
                            verify_checkpoint(&run, folder, leaf, file, meta)?;
                        }
                        _ => return Err(ArtifactNameState::Uncertain),
                    }
                    Ok(None)
                },
            );
            if !eligible
                || matches!(kind, IncompleteArtifact | UnattributedEntry)
                || (matches!(kind, Request | DecodedAudio) && !nemotron)
            {
                observed.absent = None;
            }
            request_verified |= kind == Request && observed.state == ArtifactNameState::Verified;
            evidence.unresolved |= !matches!(
                observed.state,
                ArtifactNameState::Verified
                    | ArtifactNameState::Absent
                    | ArtifactNameState::PresentUnverified
            );
            evidence.names.push((kind, observed));
        }
        let stable_root = self
            .owned_directory(&run_path)
            .ok()
            .flatten()
            .is_some_and(|now| stamp(&now).ok() == Some(initial));
        if !stable_root || !lease.unchanged().map_err(CapabilityError::new)? {
            return Err(CapabilityError::message(
                "processing work changed during exact review",
            ));
        }
        for (folder, before) in CHUNK_FOLDERS
            .into_iter()
            .zip(directories.into_iter().skip(1))
        {
            let after = self
                .owned_directory(&["models", "work", &run.id, folder])
                .ok()
                .flatten()
                .and_then(|current| stamp(&current).ok());
            if before != after {
                return Err(CapabilityError::message(
                    "processing checkpoint directory changed",
                ));
            }
        }
        Ok(evidence)
    }

    pub(super) fn scratch_names(
        &self,
        input: ExactScratchInput,
        pass: ExactFilePass,
    ) -> Result<ExactScratchObservation, CapabilityError> {
        let review = input.review;
        let phase = match review.state {
            CleanupState::Reviewed => LedgerPhase::Reviewed,
            CleanupState::Applying => LedgerPhase::Live,
            CleanupState::Staged => LedgerPhase::Staged,
            CleanupState::Restoring => LedgerPhase::Restoring,
            CleanupState::Restored => LedgerPhase::Restored,
            CleanupState::NeedsAttention => LedgerPhase::NeedsAttention,
        };
        let scope = &review.scope;
        let valid = matches!(input.attribution, ScratchAttribution::Scoped)
            && canonical_uuid(&review.id)
            && scope.database == self.scope.canonical_database
            && scope.root == self.scope.canonical_root
            && scope.device == self.scope.root_identity.device
            && scope.inode == self.scope.root_identity.inode
            && !review.files.is_empty()
            && review.files.len() <= MAX_FILES
            && review
                .computed_digest()
                .is_ok_and(|digest| digest == review.digest)
            && review
                .files
                .iter()
                .all(|file| known_path(&file.relative_path, &file.run_id).is_ok());
        let mut result = ExactScratchObservation {
            namespace_stamp: [0; 32],
            phase,
            entries: Vec::new(),
            unresolved: !valid,
            mixed: matches!(input.attribution, ScratchAttribution::Mixed),
        };
        if !valid {
            return Ok(result);
        }
        let runs = review
            .files
            .iter()
            .map(|file| file.run_id.as_str())
            .collect::<BTreeSet<_>>();
        let leases = runs
            .into_iter()
            .map(|run| self.processing_marker(run))
            .collect::<Result<Vec<_>, _>>()?;
        let mut namespace = Sha256::new();
        for lease in &leases {
            namespace.update(namespace_stamp(lease, &[]));
        }
        result.namespace_stamp = namespace.finalize().into();

        for (ordinal, file) in review.files.iter().enumerate() {
            let staged = format!(".cleanup/{}/files/{ordinal:04}.bin", review.id);
            let inspect = |relative, private| {
                exact_inventory_name(
                    &self.root,
                    self.scope.root_identity,
                    ExactNameTarget {
                        relative,
                        private,
                        expected_parent: None,
                        pass,
                    },
                    |_, meta| scratch_fingerprint(file, meta),
                )
            };
            let original = inspect(&file.relative_path, false);
            let staged = inspect(&staged, true);
            let consistent = match phase {
                LedgerPhase::Reviewed | LedgerPhase::Restored => matches!(
                    (original.state, staged.state),
                    (ArtifactNameState::Verified, ArtifactNameState::Absent)
                ),
                LedgerPhase::Staged => matches!(
                    (original.state, staged.state),
                    (ArtifactNameState::Absent, ArtifactNameState::Verified)
                ),
                _ => false,
            };
            result.entries.push(ExactRecoveryObservation {
                phase,
                original,
                staged,
                consistent,
            });
        }
        for lease in &leases {
            if !lease.unchanged().map_err(CapabilityError::new)? {
                return Err(CapabilityError::message("scratch run ownership changed"));
            }
        }
        Ok(result)
    }

    fn owned_directory(&self, parts: &[&str]) -> io::Result<Option<File>> {
        let mut current = self.root.try_clone()?;
        for part in parts {
            let Some(next) = optional(directory(&current, &[*part], false))? else {
                return Ok(None);
            };
            let meta = next.metadata()?;
            if meta.dev() != self.scope.root_identity.device
                || meta.uid() != unsafe { libc::geteuid() }
            {
                return Err(io::Error::other("unowned processing directory"));
            }
            current = next;
        }
        Ok(Some(current))
    }

    fn processing_marker(&self, run: &str) -> Result<ExistingMarker, CapabilityError> {
        let ownership =
            FileProcessingOwnership::for_database(Path::new(&self.scope.canonical_database))
                .map_err(CapabilityError::new)?;
        ExistingMarker::acquire(
            ownership.lease_directory().join(format!("{run}.lock")),
            false,
            false,
        )
        .map_err(CapabilityError::new)
    }
}

fn collect_names(
    dir: &File,
    folder: Option<&'static str>,
    names: &mut BTreeMap<(ProcessingArtifactKind, String), Option<&'static str>>,
    evidence: &mut ExactProcessingObservation,
) -> io::Result<bool> {
    use ProcessingArtifactKind::*;
    for (index, entry) in Dir::read_from(dir)?.enumerate() {
        if index == DIRECTORY_LIMIT {
            evidence.unattributed += 1;
            return Ok(false);
        }
        let entry = entry?;
        let raw = entry.file_name().to_bytes();
        if matches!(raw, b"." | b"..") {
            continue;
        }
        let Ok(name) = entry.file_name().to_str() else {
            evidence.unattributed += 1;
            continue;
        };
        let kind = match (folder, name) {
            (None, "request.json") => Request,
            (None, "audio.f32") => DecodedAudio,
            (None, "request.json.partial" | "audio.f32.partial") => IncompleteArtifact,
            (Some(folder), name) if is_checkpoint(folder, name) => {
                if folder == CHUNK_FOLDERS[0] {
                    WhisperChunk
                } else {
                    ParakeetChunk
                }
            }
            (Some(folder), name)
                if name
                    .strip_suffix(".partial")
                    .is_some_and(|name| is_checkpoint(folder, name)) =>
            {
                IncompleteArtifact
            }
            (None, name) if CHUNK_FOLDERS.contains(&name) => continue,
            _ => {
                evidence.unattributed += 1;
                continue;
            }
        };
        let name = folder.map_or_else(|| name.into(), |folder| format!("{folder}/{name}"));
        names.insert((kind, name), folder);
    }
    evidence.unresolved |= evidence.unattributed != 0;
    Ok(true)
}

fn bounded_shape(file: &File, meta: &Metadata, limit: u64) -> Result<Vec<u8>, ArtifactNameState> {
    if meta.len() > limit {
        return Err(ArtifactNameState::ReadLimit);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ArtifactNameState::Uncertain)?;
    if bytes.len() as u64 != meta.len() {
        return Err(ArtifactNameState::Changed);
    }
    Ok(bytes)
}

fn verify_request(
    root: &Path,
    run: &ProcessingArtifactRun,
    file: &File,
    meta: &Metadata,
) -> Result<(), ArtifactNameState> {
    let bytes = bounded_shape(file, meta, REQUEST_LIMIT)?;
    match inspect_request(root, run, &bytes) {
        ProcessingArtifactState::Observed => Ok(()),
        ProcessingArtifactState::Conflicting => Err(ArtifactNameState::Conflict),
        _ => Err(ArtifactNameState::Uncertain),
    }
}

fn verify_checkpoint(
    run: &ProcessingArtifactRun,
    folder: &str,
    name: &str,
    file: &File,
    meta: &Metadata,
) -> Result<(), ArtifactNameState> {
    let bytes = bounded_shape(file, meta, CHECKPOINT_LIMIT)?;
    match inventory_checkpoint(&bytes, run, folder, name) {
        Ok(true) => Ok(()),
        Ok(false) => Err(ArtifactNameState::Conflict),
        Err(_) => Err(ArtifactNameState::Uncertain),
    }
}

fn scratch_fingerprint<'a>(
    file: &'a CleanupFile,
    meta: &Metadata,
) -> Result<Option<&'a str>, ArtifactNameState> {
    let (device, inode, size, modified, _, _) = signature(meta);
    if (device, inode) != (file.device, file.inode) {
        return Err(ArtifactNameState::Conflict);
    }
    if (size, modified) != (file.bytes, file.modified_ns) {
        return Err(ArtifactNameState::Changed);
    }
    Ok(Some(&file.sha256))
}

fn namespace_stamp(lease: &ExistingMarker, directories: &[Option<NameStamp>]) -> [u8; 32] {
    let key = lease.held.as_ref().and_then(|file| key(file).ok());
    Sha256::digest(format!("{key:?}{directories:?}")).into()
}

fn stamp(file: &File) -> io::Result<NameStamp> {
    Ok(signature(&file.metadata()?))
}

fn canonical_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
}
