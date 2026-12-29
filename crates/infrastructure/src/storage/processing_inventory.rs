//! Descriptor-relative inventory for retained processing work.
use super::content_activity::probe_marker;
use crate::{
    cleanup::{
        directory,
        observation::{open_root, optional, reference_target},
        open_file, signature,
    },
    jobs::FileProcessingOwnership,
    models::MODEL_ACCESS_LOCK,
    whisper_resume::{inventory_checkpoint, is_checkpoint},
};
use parakeet_application::{
    CapabilityError,
    storage::content::{
        audio::{AUDIO_REFERENCE_BATCH_SIZE, ContentAudioReference},
        preview::ContentActivityState,
        processing_inventory::*,
    },
};
use rustix::fs::{AtFlags, Dir, FileType, Stat, statat};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) const REQUEST_LIMIT: u64 = 1024 * 1024;
pub(super) const CHECKPOINT_LIMIT: u64 = 8 * 1024 * 1024;
pub(super) const CHUNK_FOLDERS: [&str; 2] = ["whisper-chunks", "parakeet-chunks"];

#[derive(Clone)]
pub struct LocalProcessingArtifactInspection {
    pub root: PathBuf,
    pub database: PathBuf,
}

#[async_trait::async_trait]
impl ProcessingArtifactInspection for LocalProcessingArtifactInspection {
    async fn start_processing_inventory(
        &self,
    ) -> Result<Box<dyn ProcessingArtifactScan>, CapabilityError> {
        let this = self.clone();
        blocking(move || {
            let root = open_root(&this.root)?;
            let lease_directory = FileProcessingOwnership::for_database(&this.database)?
                .lease_directory()
                .to_owned();
            let work = work_identity(&root);
            Ok(Box::new(Scan {
                anchors: Arc::new(Anchors {
                    root,
                    root_path: this.root,
                    lease_directory,
                    work,
                }),
                evidence: ProcessingFilesystemEvidence::default(),
                observed: Sha256::new(),
                rechecked: Sha256::new(),
            }) as Box<dyn ProcessingArtifactScan>)
        })
        .await
    }
}

struct Anchors {
    root: File,
    root_path: PathBuf,
    lease_directory: PathBuf,
    // None means the scope could not be safely established. A missing work
    // directory is distinct from a linked or otherwise unsafe one.
    work: Option<Option<(u64, u64)>>,
}

struct Scan {
    anchors: Arc<Anchors>,
    evidence: ProcessingFilesystemEvidence,
    observed: Sha256,
    rechecked: Sha256,
}

#[async_trait::async_trait]
impl ProcessingArtifactScan for Scan {
    async fn observe_runs(
        &mut self,
        runs: Vec<ProcessingArtifactRun>,
        recheck: bool,
    ) -> Result<(), CapabilityError> {
        if runs.len() > PROCESSING_INVENTORY_BATCH {
            return Err(CapabilityError::message(
                "processing run batch exceeds bound",
            ));
        }
        let anchors = self.anchors.clone();
        let batch = blocking(move || Ok(anchors.observe(runs, recheck))).await?;
        if recheck {
            self.rechecked.update(batch.digest.finalize());
            self.evidence.changed_during_inspection |= batch.evidence.changed_during_inspection;
        } else {
            self.observed.update(batch.digest.finalize());
            self.evidence.absorb(batch.evidence);
        }
        Ok(())
    }

    async fn processing_source_references(
        &mut self,
        references: Vec<ContentAudioReference>,
    ) -> Result<ProcessingSourceReferences, CapabilityError> {
        if references.len() > AUDIO_REFERENCE_BATCH_SIZE {
            return Err(CapabilityError::message(
                "processing reference batch exceeds bound",
            ));
        }
        let anchors = self.anchors.clone();
        blocking(move || Ok(anchors.references(references))).await
    }

    async fn finish(self: Box<Self>) -> Result<ProcessingFilesystemEvidence, CapabilityError> {
        blocking(move || {
            let Self {
                anchors,
                mut evidence,
                observed,
                rechecked,
            } = *self;
            evidence.changed_during_inspection |=
                observed.finalize() != rechecked.finalize() || !anchors.root_unchanged();
            Ok(evidence)
        })
        .await
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> Result<T, CapabilityError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(CapabilityError::new)?
        .map_err(CapabilityError::new)
}

#[derive(Default)]
struct Batch {
    digest: Sha256,
    evidence: ProcessingFilesystemEvidence,
}

// Ordering is fixed at the run level. Directory enumeration may have any
// order, so each named entry contributes its own hash to the directory sum.
#[derive(Default)]
struct Fingerprint([u8; 32]);

impl Fingerprint {
    fn add(&mut self, fields: impl std::fmt::Debug) {
        let hash = Sha256::digest(format!("{fields:?}"));
        for (total, item) in self.0.iter_mut().zip(hash) {
            *total ^= item;
        }
    }
}

trait EvidenceCounts {
    fn add(&mut self, kind: ProcessingArtifactKind, state: ProcessingArtifactState, count: u64);
    fn absorb(&mut self, other: Self);
}

impl EvidenceCounts for ProcessingFilesystemEvidence {
    fn add(&mut self, kind: ProcessingArtifactKind, state: ProcessingArtifactState, count: u64) {
        *self
            .artifacts
            .entry(kind)
            .or_default()
            .entry(state)
            .or_default() += count;
    }

    fn absorb(&mut self, other: Self) {
        self.runs += other.runs;
        self.runs_with_absent_directory += other.runs_with_absent_directory;
        self.active_runs += other.active_runs;
        self.uncertain_runs += other.uncertain_runs;
        self.database_results += other.database_results;
        self.database_raw_results += other.database_raw_results;
        self.potential_transcript_copy |= other.potential_transcript_copy;
        self.changed_during_inspection |= other.changed_during_inspection;
        for (configuration, count) in other.configurations {
            *self.configurations.entry(configuration).or_default() += count;
        }
        for (kind, states) in other.artifacts {
            for (state, count) in states {
                self.add(kind, state, count);
            }
        }
    }
}

impl Anchors {
    fn root_unchanged(&self) -> bool {
        open_root(&self.root_path)
            .and_then(|current| {
                Ok(identity(&current)? == identity(&self.root)?
                    && work_identity(&current) == self.work)
            })
            .unwrap_or(false)
    }

    fn observe(&self, runs: Vec<ProcessingArtifactRun>, recheck: bool) -> Batch {
        let mut batch = Batch::default();
        let models = directory(&self.root, &["models"], false);
        let models_activity = probe_marker(&models, MODEL_ACCESS_LOCK, true);
        let leases = self
            .lease_directory
            .parent()
            .zip(
                self.lease_directory
                    .file_name()
                    .and_then(|name| name.to_str()),
            )
            .ok_or_else(|| io::Error::other("invalid processing lease directory"))
            .and_then(|(parent, name)| directory(&open_root(parent)?, &[name], false));
        for run in runs {
            let evidence = &mut batch.evidence;
            evidence.runs += 1;
            *evidence
                .configurations
                .entry(run.configuration)
                .or_default() += 1;
            evidence.database_results += u64::from(run.has_result);
            evidence.database_raw_results += u64::from(run.has_raw_result);
            evidence.potential_transcript_copy |= run.has_raw_result;
            let mut fingerprint = Fingerprint::default();
            fingerprint.add(&run);
            if canonical_uuid(&run.id) {
                let marker = format!("{}.lock", run.id);
                let activity = probe_marker(&leases, &marker, true);
                let active = run.active
                    || activity == ContentActivityState::Active
                    || models_activity == ContentActivityState::Active;
                let unknown = activity == ContentActivityState::Unknown
                    || models_activity == ContentActivityState::Unknown;
                let observed = self.observe_run(
                    &run,
                    recheck || active || unknown,
                    evidence,
                    &mut fingerprint,
                );
                evidence.active_runs += u64::from(active);
                evidence.uncertain_runs += u64::from(unknown || observed.is_err());
                fingerprint.add((activity, models_activity, observed.is_ok()));
                if !recheck {
                    evidence.changed_during_inspection |=
                        probe_marker(&leases, &marker, true) != activity;
                }
            } else {
                evidence.uncertain_runs += 1;
            }
            batch.digest.update(fingerprint.0);
        }
        batch.evidence.changed_during_inspection |= !self.root_unchanged();
        batch
    }

    fn observe_run(
        &self,
        run: &ProcessingArtifactRun,
        metadata_only: bool,
        evidence: &mut ProcessingFilesystemEvidence,
        fingerprint: &mut Fingerprint,
    ) -> io::Result<()> {
        let path = ["models", "work", run.id.as_str()];
        let Some(folder) = optional(directory(&self.root, &path, false))? else {
            evidence.runs_with_absent_directory += 1;
            fingerprint.add("absent");
            return Ok(());
        };
        let started = folder.metadata()?;
        let device = self.root.metadata()?.dev();
        if started.dev() != device || started.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::other("unexpected work directory ownership"));
        }
        let observer = RunObserver {
            root: &self.root_path,
            run,
            metadata_only,
            device,
        };
        observer.entries(&folder, None, evidence, fingerprint)?;
        if signature(&directory(&self.root, &path, false)?.metadata()?) != signature(&started) {
            evidence.changed_during_inspection = true;
        }
        Ok(())
    }

    fn references(&self, references: Vec<ContentAudioReference>) -> ProcessingSourceReferences {
        let mut result = ProcessingSourceReferences {
            run_ids: Vec::new(),
            partial: false,
        };
        let work = self.root_path.join("models/work");
        for reference in references {
            let Some(raw) = reference.path else {
                result.partial = true;
                continue;
            };
            let path = Path::new(&raw);
            let Ok(relative) = path.strip_prefix(&self.root_path) else {
                result.partial = true;
                continue;
            };
            if let Some(id) = referenced_run(&work, path) {
                result.run_ids.push(id.to_owned());
                continue;
            }
            match reference_target(&self.root, relative, path) {
                Ok((resolved, _, link)) => {
                    if let Some(id) = referenced_run(&work, &resolved) {
                        result.run_ids.push(id.to_owned());
                    } else {
                        result.partial |= link;
                    }
                }
                Err(_) => result.partial = true,
            }
        }
        result
    }
}

fn referenced_run<'a>(work: &Path, path: &'a Path) -> Option<&'a str> {
    let mut parts = path.strip_prefix(work).ok()?.components();
    let std::path::Component::Normal(id) = parts.next()? else {
        return None;
    };
    let id = id.to_str()?;
    let mut has_leaf = false;
    for part in parts {
        if !matches!(part, std::path::Component::Normal(_)) {
            return None;
        }
        has_leaf = true;
    }
    (has_leaf && canonical_uuid(id)).then_some(id)
}

fn identity(file: &File) -> io::Result<(u64, u64)> {
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

fn work_identity(root: &File) -> Option<Option<(u64, u64)>> {
    optional(directory(root, &["models", "work"], false))
        .ok()?
        .map(|dir| identity(&dir))
        .transpose()
        .ok()
}

fn canonical_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
}

struct RunObserver<'a> {
    root: &'a Path,
    run: &'a ProcessingArtifactRun,
    metadata_only: bool,
    device: u64,
}

impl RunObserver<'_> {
    fn entries(
        &self,
        directory_fd: &File,
        chunk_folder: Option<&str>,
        evidence: &mut ProcessingFilesystemEvidence,
        fingerprint: &mut Fingerprint,
    ) -> io::Result<()> {
        use ProcessingArtifactKind::*;
        use ProcessingArtifactState::*;
        let meta = directory_fd.metadata()?;
        fingerprint.add((chunk_folder, signature(&meta)));
        let mut saw_pcm = false;
        let mut saw_request = false;
        for entry in Dir::read_from(directory_fd)? {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if matches!(bytes, b"." | b"..") {
                continue;
            }
            let stat = statat(directory_fd, entry.file_name(), AtFlags::SYMLINK_NOFOLLOW)
                .map_err(io::Error::from)?;
            fingerprint.add((chunk_folder, bytes, stat_fingerprint(&stat)));
            let Ok(name) = entry.file_name().to_str() else {
                evidence.add(UnattributedEntry, Uncertain, 1);
                continue;
            };
            let ty = FileType::from_raw_mode(stat.st_mode);
            if chunk_folder.is_none() && CHUNK_FOLDERS.contains(&name) {
                if ty == FileType::Directory
                    && stat.st_dev as u64 == self.device
                    && stat.st_uid == unsafe { libc::geteuid() }
                {
                    let child = directory(directory_fd, &[name], false)?;
                    let before = child.metadata()?;
                    if (before.dev(), before.ino()) != (stat.st_dev as u64, stat.st_ino) {
                        evidence.changed_during_inspection = true;
                    } else {
                        self.entries(&child, Some(name), evidence, fingerprint)?;
                        if signature(&directory(directory_fd, &[name], false)?.metadata()?)
                            != signature(&before)
                        {
                            evidence.changed_during_inspection = true;
                        }
                    }
                } else {
                    evidence.add(UnattributedEntry, Conflicting, 1);
                }
                continue;
            }
            let kind = match (chunk_folder, name) {
                (None, "audio.f32") => {
                    saw_pcm = true;
                    DecodedAudio
                }
                (None, "request.json") => {
                    saw_request = true;
                    Request
                }
                (None, "audio.f32.partial" | "request.json.partial") => IncompleteArtifact,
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
                _ => UnattributedEntry,
            };
            let state = self.leaf_state(directory_fd, chunk_folder, name, &stat, kind);
            evidence.potential_transcript_copy |= chunk_folder.is_some();
            evidence.changed_during_inspection |= state == Changed;
            evidence.add(kind, state, 1);
        }
        if chunk_folder.is_none() {
            if !saw_pcm {
                evidence.add(DecodedAudio, Absent, 1);
            }
            if !saw_request {
                evidence.add(Request, Absent, 1);
            }
        }
        if signature(&directory_fd.metadata()?) != signature(&meta) {
            evidence.changed_during_inspection = true;
        }
        Ok(())
    }

    fn leaf_state(
        &self,
        parent: &File,
        folder: Option<&str>,
        name: &str,
        stat: &Stat,
        kind: ProcessingArtifactKind,
    ) -> ProcessingArtifactState {
        use ProcessingArtifactKind::*;
        use ProcessingArtifactState::*;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
            || stat.st_dev as u64 != self.device
            || stat.st_uid != unsafe { libc::geteuid() }
        {
            return Conflicting;
        }
        if stat.st_nlink != 1 {
            return Shared;
        }
        if kind == UnattributedEntry {
            return Uncertain;
        }
        let limit = match kind {
            Request => REQUEST_LIMIT,
            WhisperChunk | ParakeetChunk => CHECKPOINT_LIMIT,
            _ => return Observed,
        };
        if self.metadata_only {
            return Uncertain;
        }
        let Ok(mut file) = open_file(parent, name) else {
            return Changed;
        };
        let Ok(before) = file.metadata() else {
            return Uncertain;
        };
        if (before.dev(), before.ino()) != (stat.st_dev as u64, stat.st_ino)
            || !before.is_file()
            || before.nlink() != 1
        {
            return Changed;
        }
        if before.len() > limit {
            return ReadLimit;
        }
        let mut contents = Vec::new();
        if (&mut file)
            .take(limit + 1)
            .read_to_end(&mut contents)
            .is_err()
        {
            return Uncertain;
        }
        if contents.len() as u64 != before.len()
            || !file
                .metadata()
                .is_ok_and(|after| signature(&after) == signature(&before))
            || !statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|after| stat_fingerprint(&after) == stat_fingerprint(stat))
        {
            return Changed;
        }
        if let Some(folder) = folder {
            return match inventory_checkpoint(&contents, self.run, folder, name) {
                Ok(true)
                    if !matches!(
                        self.run.configuration,
                        ProcessingConfigurationEvidence::Conflicting
                    ) =>
                {
                    PotentialReplay
                }
                Ok(_) => Conflicting,
                Err(_) => Malformed,
            };
        }
        inspect_request(self.root, self.run, &contents)
    }
}

pub(super) fn inspect_request(
    root: &Path,
    run: &ProcessingArtifactRun,
    bytes: &[u8],
) -> ProcessingArtifactState {
    #[derive(serde::Deserialize)]
    struct NativeRequest {
        audio_f32: String,
        directory: String,
        preset: String,
    }
    use ProcessingArtifactState::*;
    let Ok(request) = serde_json::from_slice::<NativeRequest>(bytes) else {
        return Malformed;
    };
    let Some(model @ ("nemotron3-offline" | "nemotron3-fast128")) = run.model.as_deref() else {
        return Conflicting;
    };
    let models = root.join("models");
    let expected_pcm = models.join("work").join(&run.id).join("audio.f32");
    let preset = if model == "nemotron3-offline" {
        "offline"
    } else {
        "fast128"
    };
    if Path::new(&request.audio_f32) != expected_pcm
        || Path::new(&request.directory) != models.join(model)
        || request.preset != preset
        || run.configuration == ProcessingConfigurationEvidence::Conflicting
    {
        return Conflicting;
    }
    Observed
}

fn stat_fingerprint(s: &Stat) -> impl std::fmt::Debug + PartialEq + use<> {
    (
        s.st_dev,
        s.st_ino,
        s.st_mode,
        s.st_nlink,
        s.st_uid,
        s.st_size,
        s.st_mtime,
        s.st_mtime_nsec,
        s.st_ctime,
        s.st_ctime_nsec,
    )
}
