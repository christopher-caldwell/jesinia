//! Read-only observation of exact journal names and unbound transient namespaces.
use super::{
    content_activity::{PLAYBACK_ACCESS_LOCK, probe_marker},
    content_audio::{matches_managed_layout, observe_inventory_name},
};
use crate::{
    cleanup::{
        StorageGate, directory, known_path,
        observation::{open_root, optional, reference_target},
        open_file,
    },
    jobs::FileProcessingOwnership,
    models::MODEL_ACCESS_LOCK,
};
use parakeet_application::{
    CapabilityError,
    cleanup::CleanupState,
    storage::content::{
        artifact_inventory::*,
        audio::{AudioPhysicalKey, ContentAudioLocator, MAX_AUDIO_TRACKS_PER_RECORDING},
        preview::ContentActivityState,
        removal::{
            AudioPayloadReleaseOutcome, AudioReleaseParents, AudioRemovalJournal,
            ReviewedOwnedAudioTrack,
        },
    },
};
use rustix::fs::{AtFlags, Dir, FileType, statat};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

const JOURNAL_HASH_BUDGET: u64 = 128 * 1024 * 1024;

#[derive(Clone)]
pub struct LocalRecoveryArtifactInspection {
    pub root: PathBuf,
    pub database: PathBuf,
}

#[async_trait::async_trait]
impl RecoveryArtifactInspection for LocalRecoveryArtifactInspection {
    async fn start_artifact_inventory(
        &self,
        locators: Vec<ContentAudioLocator>,
        locators_partial: bool,
    ) -> Result<Box<dyn RecoveryArtifactScan>, CapabilityError> {
        if locators.len() > MAX_AUDIO_TRACKS_PER_RECORDING {
            return Err(CapabilityError::message(
                "artifact locator scope exceeds bound",
            ));
        }
        let selected = self.clone();
        blocking(move || {
            let root = open_root(&selected.root)?;
            let database = selected.database.canonicalize()?;
            let root_key = identity(&root)?;
            let db_key = database_key(&database)?;
            let work_leases = FileProcessingOwnership::for_database(&database)?
                .lease_directory()
                .to_owned();
            let gate = StorageGate::for_database(&database)?.lock_path().to_owned();
            let anchors = Arc::new(Anchors {
                root,
                path: selected.root,
                root_key,
                database,
                db_key,
                work_leases,
                gate,
                locators,
            });
            let (mut evidence, transient_stamp) = anchors.transients();
            evidence.source_locator_inventory_partial = locators_partial;
            Ok(Box::new(Scan {
                anchors,
                evidence,
                transient_stamp,
                budget: JOURNAL_HASH_BUDGET,
            }) as Box<dyn RecoveryArtifactScan>)
        })
        .await
    }
}

struct Anchors {
    root: File,
    path: PathBuf,
    root_key: AudioPhysicalKey,
    database: PathBuf,
    db_key: AudioPhysicalKey,
    work_leases: PathBuf,
    gate: PathBuf,
    locators: Vec<ContentAudioLocator>,
}

struct Scan {
    anchors: Arc<Anchors>,
    evidence: RecoveryArtifactEvidence,
    transient_stamp: [u8; 32],
    budget: u64,
}

#[async_trait::async_trait]
impl RecoveryArtifactScan for Scan {
    async fn observe_ledgers(
        &mut self,
        ledgers: Vec<ArtifactLedger>,
        recheck: bool,
    ) -> Result<[u8; 32], CapabilityError> {
        if ledgers.len() > ARTIFACT_LEDGER_BATCH {
            return Err(CapabilityError::message(
                "recovery ledger batch exceeds bound",
            ));
        }
        let anchors = self.anchors.clone();
        let budget = self.budget;
        let batch = blocking(move || anchors.observe(ledgers, budget, recheck)).await?;
        self.budget = batch.budget;
        self.evidence.changed_during_inspection |= batch.changed;
        if !recheck {
            for (kind, counts) in batch.counts {
                merge(self.evidence.journals.entry(kind).or_default(), counts);
            }
        }
        Ok(batch.stamp)
    }

    async fn finish(self: Box<Self>) -> Result<RecoveryArtifactEvidence, CapabilityError> {
        blocking(move || {
            let Self {
                anchors,
                mut evidence,
                transient_stamp,
                ..
            } = *self;
            let (_, current) = anchors.transients();
            evidence.changed_during_inspection |=
                transient_stamp != current || !anchors.unchanged();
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

fn identity(file: &File) -> io::Result<AudioPhysicalKey> {
    let meta = file.metadata()?;
    Ok(AudioPhysicalKey {
        device: meta.dev(),
        inode: meta.ino(),
    })
}

fn database_key(path: &Path) -> io::Result<AudioPhysicalKey> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid database scope"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("invalid database name"))?;
    identity(&open_file(&open_root(parent)?, name)?)
}

struct Batch {
    counts: std::collections::BTreeMap<ArtifactLedgerKind, ArtifactLedgerCounts>,
    budget: u64,
    changed: bool,
    stamp: [u8; 32],
}

#[derive(Default)]
struct Stamp(Sha256);

impl Stamp {
    fn add(&mut self, evidence: impl Serialize) -> io::Result<()> {
        serde_json::to_writer(&mut self.0, &evidence).map_err(io::Error::other)
    }

    fn finish(self) -> [u8; 32] {
        self.0.finalize().into()
    }
}

struct Activity {
    storage: ContentActivityState,
    model: ContentActivityState,
    playback: ContentActivityState,
    processing: io::Result<File>,
}

impl Activity {
    fn uncertain(
        &self,
        runs: impl IntoIterator<Item = impl AsRef<str>>,
        uses_playback: bool,
    ) -> bool {
        use ContentActivityState::Idle;
        self.storage != Idle
            || self.model != Idle
            || (uses_playback && self.playback != Idle)
            || runs.into_iter().any(|run| {
                let run = run.as_ref();
                !canonical_uuid(run)
                    || probe_marker(&self.processing, &format!("{run}.lock"), true) != Idle
            })
    }
}

impl Anchors {
    fn unchanged(&self) -> bool {
        open_root(&self.path)
            .and_then(|root| identity(&root))
            .is_ok_and(|key| key == self.root_key)
            && database_key(&self.database).is_ok_and(|key| key == self.db_key)
    }

    fn playback(&self) -> ContentActivityState {
        probe_marker(
            &directory(&self.root, &["playback"], false),
            PLAYBACK_ACCESS_LOCK,
            true,
        )
    }

    fn activity(&self) -> Activity {
        let directory = |path: &Path| {
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("invalid ownership scope"))?;
            open_root(parent)
        };
        let gate = self
            .gate
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let processing = directory(&self.work_leases).and_then(|parent| {
            let name = self
                .work_leases
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| io::Error::other("invalid processing scope"))?;
            directory_at(&parent, name)
        });
        Activity {
            storage: probe_marker(&directory(&self.gate), gate, false),
            model: probe_marker(&directory_at(&self.root, "models"), MODEL_ACCESS_LOCK, true),
            playback: self.playback(),
            processing,
        }
    }

    fn observe(
        &self,
        ledgers: Vec<ArtifactLedger>,
        budget: u64,
        recheck: bool,
    ) -> io::Result<Batch> {
        use ArtifactLedgerKind::*;
        let activity = self.activity();
        let mut batch = Batch {
            counts: Default::default(),
            budget,
            changed: !self.unchanged(),
            stamp: Default::default(),
        };
        let mut stamp = Stamp::default();
        for ledger in ledgers {
            match ledger {
                ArtifactLedger::Cleanup(ledger) => {
                    stamp.add((&ledger.review, &ledger.matching_ordinals))?;
                    let counts = batch.counts.entry(ScratchCleanup).or_default();
                    if batch.changed
                        || !self.cleanup_ledger(
                            &ledger,
                            &activity,
                            budget_for(&mut batch.budget, recheck),
                            counts,
                            &mut stamp,
                        )?
                    {
                        counts.unresolved_ledgers += 1;
                    }
                }
                ArtifactLedger::Audio(journal) => {
                    stamp.add(&journal)?;
                    let counts = batch.counts.entry(OwnedAudio).or_default();
                    if batch.changed
                        || !self.audio_ledger(
                            &journal,
                            &activity,
                            budget_for(&mut batch.budget, recheck),
                            counts,
                            &mut stamp,
                        )?
                    {
                        counts.unresolved_ledgers += 1;
                    }
                }
                ArtifactLedger::UnresolvedCleanup => {
                    stamp.add("unresolved cleanup")?;
                    batch
                        .counts
                        .entry(ScratchCleanup)
                        .or_default()
                        .unresolved_ledgers += 1;
                }
                ArtifactLedger::UnresolvedAudio => {
                    stamp.add("unresolved audio")?;
                    batch
                        .counts
                        .entry(OwnedAudio)
                        .or_default()
                        .unresolved_ledgers += 1;
                }
            }
        }
        batch.changed |= !self.unchanged();
        batch.stamp = stamp.finish();
        Ok(batch)
    }

    fn cleanup_ledger(
        &self,
        ledger: &ScopedCleanupLedger,
        activity: &Activity,
        mut budget: Option<&mut u64>,
        counts: &mut ArtifactLedgerCounts,
        stamp: &mut Stamp,
    ) -> io::Result<bool> {
        let review = &ledger.review;
        let phase = match review.state {
            CleanupState::Reviewed => LedgerPhase::Reviewed,
            CleanupState::Applying => LedgerPhase::Live,
            CleanupState::Staged => LedgerPhase::Staged,
            CleanupState::Restoring => LedgerPhase::Restoring,
            CleanupState::NeedsAttention => LedgerPhase::NeedsAttention,
            CleanupState::Restored => LedgerPhase::Restored,
        };
        bump(&mut counts.phases, phase);
        if !canonical_uuid(&review.id)
            || Path::new(&review.scope.root) != self.path
            || Path::new(&review.scope.database) != self.database
            || (review.scope.device, review.scope.inode)
                != (self.root_key.device, self.root_key.inode)
            || !review
                .computed_digest()
                .is_ok_and(|digest| digest == review.digest)
        {
            return Ok(false);
        }
        let files = ledger
            .matching_ordinals
            .iter()
            .filter_map(|index| review.files.get(*index));
        let busy = activity.uncertain(files.clone().map(|file| &file.run_id), false);
        counts.active_or_uncertain_ownership += u64::from(busy);
        stamp.add(busy)?;
        counts.mixed_recording_ledgers +=
            u64::from(ledger.matching_ordinals.len() != review.files.len());
        let mut valid = true;
        for index in &ledger.matching_ordinals {
            let Some(file) = review.files.get(*index) else {
                valid = false;
                continue;
            };
            let original = known_path(&file.relative_path, &file.run_id)
                .is_ok()
                .then_some(file.relative_path.as_str());
            valid &= original.is_some();
            let checked = ReviewedOwnedAudioTrack {
                track_id: file.run_id.clone(),
                saved_path: file.relative_path.clone(),
                identity: AudioPhysicalKey {
                    device: file.device,
                    inode: file.inode,
                },
                logical_bytes: file.bytes,
                allocated_bytes: 0,
                modified_ns: file.modified_ns,
                changed_ns: file.changed_ns,
                sha256: file.sha256.clone(),
            };
            let staging = format!(".cleanup/{}/files/{index:04}.bin", review.id);
            let mut observation = PairInspection {
                counts,
                stamp,
                budget: budget.as_deref_mut(),
                busy,
                parents: None,
                reviewed_source: None,
            };
            self.pair(original, &staging, &checked, phase, &mut observation)?;
        }
        Ok(valid)
    }

    fn audio_ledger(
        &self,
        journal: &AudioRemovalJournal,
        activity: &Activity,
        mut budget: Option<&mut u64>,
        counts: &mut ArtifactLedgerCounts,
        stamp: &mut Stamp,
    ) -> io::Result<bool> {
        let phase = if journal.released_at_ms.is_some() {
            LedgerPhase::Released
        } else if journal.restored_at_ms.is_some() {
            LedgerPhase::Restored
        } else if journal.settled_at_ms.is_some() {
            LedgerPhase::Settled
        } else if journal.restoring_at_ms.is_some() {
            LedgerPhase::Restoring
        } else if journal.entries.iter().any(|entry| entry.state == parakeet_application::storage::content::removal::AudioRecoveryState::NeedsAttention) {
            LedgerPhase::NeedsAttention
        } else {
            LedgerPhase::Live
        };
        bump(&mut counts.phases, phase);
        let scope = &journal.evidence.scope;
        if !canonical_uuid(&journal.evidence.id)
            || scope.root_identity != self.root_key
            || scope.database_identity != self.db_key
            || Path::new(&scope.canonical_root) != self.path
            || Path::new(&scope.canonical_database) != self.database
        {
            return Ok(false);
        }
        let busy = activity.uncertain(&journal.evidence.processing_run_ids, true);
        counts.active_or_uncertain_ownership += u64::from(busy);
        stamp.add(busy)?;
        for (entry, track) in journal.entries.iter().zip(&journal.evidence.tracks) {
            let release = journal
                .payload_releases
                .iter()
                .find(|release| release.ordinal == entry.ordinal);
            let state = match release {
                None => entry.state.into(),
                Some(release) => match release.completion.as_ref().map(|receipt| receipt.outcome) {
                    None => ArtifactRecoveryEntryState::ReleaseIntent,
                    Some(AudioPayloadReleaseOutcome::VerifiedUnlink) => {
                        ArtifactRecoveryEntryState::VerifiedUnlinkReceipt
                    }
                    Some(AudioPayloadReleaseOutcome::AbsenceAfterIntent) => {
                        ArtifactRecoveryEntryState::ObservedAbsenceReceipt
                    }
                },
            };
            bump(&mut counts.entries, state);
            let current_track = self.locators.iter().find(|locator| {
                locator.reference.track_id == track.track_id
                    && locator.reference.recording_id == journal.evidence.recording_id
            });
            let original = Path::new(&track.saved_path)
                .strip_prefix(&self.path)
                .ok()
                .filter(|relative| {
                    current_track.is_some_and(|locator| matches_managed_layout(locator, relative))
                })
                .and_then(Path::to_str);
            let mut observation = PairInspection {
                counts,
                stamp,
                budget: budget.as_deref_mut(),
                busy,
                parents: release.map(|r| &r.parents),
                reviewed_source: Some(track.track_id.as_str()),
            };
            self.pair(
                original,
                &entry.staging_relative_path,
                track,
                phase,
                &mut observation,
            )?;
        }
        Ok(true)
    }

    fn pair(
        &self,
        original: Option<&str>,
        staging: &str,
        file: &ReviewedOwnedAudioTrack,
        phase: LedgerPhase,
        observation: &mut PairInspection<'_>,
    ) -> io::Result<()> {
        use ArtifactNameState::*;
        let mut observe = |path: &str, private, expected_parent| {
            let budget = if observation.busy {
                None
            } else {
                observation.budget.as_deref_mut()
            };
            let (state, stamp) = observe_inventory_name(
                &self.root,
                self.root_key,
                path,
                private,
                file,
                expected_parent,
                budget,
            );
            let state = if observation.busy && state == PresentUnverified {
                ActiveUnverified
            } else {
                state
            };
            (state, stamp)
        };
        let source_conflict = self.locators.iter().any(|locator| {
            let Some(relative) = locator
                .reference
                .path
                .as_deref()
                .and_then(|raw| Path::new(raw).strip_prefix(&self.path).ok())
            else {
                return false;
            };
            if locator.intentional_removal_plan_id.is_some() {
                return false;
            }
            relative == Path::new(staging)
                || (original.is_some_and(|name| relative == Path::new(name))
                    && observation.reviewed_source != Some(locator.reference.track_id.as_str()))
        });
        let (original, first) = original.map_or((Unsafe, [0; 32]), |name| {
            observe(
                name,
                false,
                observation.parents.map(|parents| parents.original),
            )
        });
        let (staging, second) = observe(
            staging,
            true,
            observation.parents.map(|parents| parents.staging),
        );
        observation.stamp.add((first, second))?;
        let counts = &mut observation.counts;
        bump(&mut counts.original_names, original);
        bump(&mut counts.staging_names, staging);
        let pair = pair_state(original, staging);
        bump(&mut counts.paired_names, pair);
        let expected = match phase {
            LedgerPhase::Reviewed | LedgerPhase::Restored => pair == LedgerNamePair::OriginalOnly,
            LedgerPhase::Released => pair == LedgerNamePair::BothAbsent,
            _ => false,
        };
        counts.saved_source_conflicts += u64::from(source_conflict);
        counts.unresolved_pairs += u64::from(!expected || source_conflict);
        Ok(())
    }
}

struct PairInspection<'a> {
    counts: &'a mut ArtifactLedgerCounts,
    stamp: &'a mut Stamp,
    budget: Option<&'a mut u64>,
    busy: bool,
    parents: Option<&'a AudioReleaseParents>,
    reviewed_source: Option<&'a str>,
}

fn pair_state(original: ArtifactNameState, staging: ArtifactNameState) -> LedgerNamePair {
    use ArtifactNameState::*;
    let occupied = |state| !matches!(state, Absent | Unsafe | Uncertain);
    match (original, staging) {
        (Verified, Absent) => LedgerNamePair::OriginalOnly,
        (Absent, Verified) => LedgerNamePair::StagedOnly,
        (Absent, Absent) => LedgerNamePair::BothAbsent,
        (a, b) if occupied(a) && occupied(b) => LedgerNamePair::BothOccupied,
        _ => LedgerNamePair::Unresolved,
    }
}

fn budget_for(budget: &mut u64, recheck: bool) -> Option<&mut u64> {
    (!recheck).then_some(budget)
}

fn directory_at(root: &File, name: &str) -> io::Result<File> {
    directory(root, &[name], false)
}

fn canonical_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value)
}

fn bump<K: Ord>(counts: &mut std::collections::BTreeMap<K, u64>, key: K) {
    *counts.entry(key).or_default() += 1;
}

fn merge(into: &mut ArtifactLedgerCounts, from: ArtifactLedgerCounts) {
    fn add<K: Ord>(
        into: &mut std::collections::BTreeMap<K, u64>,
        from: std::collections::BTreeMap<K, u64>,
    ) {
        for (key, count) in from {
            *into.entry(key).or_default() += count;
        }
    }
    add(&mut into.phases, from.phases);
    add(&mut into.entries, from.entries);
    add(&mut into.original_names, from.original_names);
    add(&mut into.staging_names, from.staging_names);
    add(&mut into.paired_names, from.paired_names);
    into.mixed_recording_ledgers += from.mixed_recording_ledgers;
    into.unresolved_ledgers += from.unresolved_ledgers;
    into.active_or_uncertain_ownership += from.active_or_uncertain_ownership;
    into.unresolved_pairs += from.unresolved_pairs;
    into.saved_source_conflicts += from.saved_source_conflicts;
}

impl Anchors {
    fn transients(&self) -> (RecoveryArtifactEvidence, [u8; 32]) {
        let mut report = RecoveryArtifactEvidence {
            playback_activity: match self.playback() {
                ContentActivityState::Idle => ArtifactActivity::Idle,
                ContentActivityState::Active => ArtifactActivity::Active,
                ContentActivityState::Unknown => ArtifactActivity::Unknown,
            },
            ..RecoveryArtifactEvidence::default()
        };
        let mut digest = Sha256::new();
        digest.update([report.playback_activity as u8]);
        for kind in [
            ArtifactNamespace::Playback,
            ArtifactNamespace::Delivery,
            ArtifactNamespace::ClipboardRecovery,
        ] {
            let counts = report.transient.entry(kind).or_default();
            let observed = self.list_unbound(kind, counts);
            counts.coverage_partial |= observed.is_err();
            digest.update(observed.unwrap_or([0; 32]));
        }
        for locator in &self.locators {
            if locator.intentional_removal_plan_id.is_some() {
                continue;
            }
            let Some(raw) = locator.reference.path.as_deref() else {
                continue;
            };
            let path = Path::new(raw);
            let kind = transient_path(&self.path, path).or_else(|| {
                let relative = path.strip_prefix(&self.path).ok()?;
                let (resolved, _, _) = reference_target(&self.root, relative, path).ok()?;
                transient_path(&self.path, &resolved)
            });
            if let Some(kind) = kind {
                digest.update([kind as u8]);
                report
                    .transient
                    .entry(kind)
                    .or_default()
                    .saved_source_references += 1;
            }
        }
        (report, digest.finalize().into())
    }

    fn list_unbound(
        &self,
        kind: ArtifactNamespace,
        counts: &mut TransientArtifactCounts,
    ) -> io::Result<[u8; 32]> {
        let path = match kind {
            ArtifactNamespace::Playback => &["playback"][..],
            ArtifactNamespace::ClipboardRecovery => &["clipboard-recovery"][..],
            ArtifactNamespace::Delivery => &[][..],
        };
        let mut digest = Sha256::new();
        let Some(folder) = optional(directory(&self.root, path, false))? else {
            bump(&mut counts.unattributed_names, ArtifactNameState::Absent);
            return Ok(Sha256::digest(b"absent").into());
        };
        let before = folder.metadata()?;
        if before.dev() != self.root_key.device || before.uid() != unsafe { libc::geteuid() } {
            bump(&mut counts.unattributed_names, ArtifactNameState::Unsafe);
            return Err(io::Error::other("unsafe transient directory"));
        }
        digest.update(before.ino().to_le_bytes());
        let mut listing = [0u8; 32];
        for item in Dir::read_from(&folder)? {
            let item = item?;
            let raw = item.file_name().to_bytes();
            if matches!(raw, b"." | b"..")
                || (kind == ArtifactNamespace::Playback && raw == PLAYBACK_ACCESS_LOCK.as_bytes())
            {
                continue;
            }
            if kind == ArtifactNamespace::Delivery
                && !(raw.starts_with(b"insert-") && raw.ends_with(b".json"))
            {
                continue;
            }
            let typ = item
                .file_name()
                .to_str()
                .ok()
                .is_some_and(|name| transient_leaf(kind, name));
            let state = match statat(&folder, item.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) => {
                    let fingerprint = Sha256::digest(format!(
                        "{raw:?}{:?}",
                        (
                            stat.st_dev,
                            stat.st_ino,
                            stat.st_mode,
                            stat.st_nlink,
                            stat.st_uid,
                            stat.st_size,
                            stat.st_mtime,
                            stat.st_mtime_nsec,
                            stat.st_ctime,
                            stat.st_ctime_nsec,
                        )
                    ));
                    for (total, byte) in listing.iter_mut().zip(fingerprint) {
                        *total ^= byte;
                    }
                    match FileType::from_raw_mode(stat.st_mode) {
                        FileType::Symlink => ArtifactNameState::SymbolicLink,
                        FileType::RegularFile if stat.st_nlink > 1 => ArtifactNameState::Shared,
                        FileType::RegularFile
                            if stat.st_dev as u64 != self.root_key.device
                                || stat.st_uid != unsafe { libc::geteuid() } =>
                        {
                            ArtifactNameState::Unsafe
                        }
                        FileType::RegularFile if typ => ArtifactNameState::PresentUnverified,
                        _ => ArtifactNameState::Uncertain,
                    }
                }
                Err(_) => ArtifactNameState::Uncertain,
            };
            // All recognized leaves are unbound. In particular, a clipboard
            // recovery payload contains data that predates this insertion.
            counts.coverage_partial |= state != ArtifactNameState::Absent;
            bump(&mut counts.unattributed_names, state);
        }
        digest.update(listing);
        let current = directory(&self.root, path, false)?.metadata()?;
        if before.ino() != current.ino()
            || before.dev() != current.dev()
            || (
                before.mtime(),
                before.mtime_nsec(),
                before.ctime(),
                before.ctime_nsec(),
            ) != (
                current.mtime(),
                current.mtime_nsec(),
                current.ctime(),
                current.ctime_nsec(),
            )
        {
            return Err(io::Error::other(
                "transient namespace changed during inspection",
            ));
        }
        Ok(digest.finalize().into())
    }
}

fn transient_leaf(kind: ArtifactNamespace, name: &str) -> bool {
    match kind {
        ArtifactNamespace::Playback => name
            .strip_suffix(".wav")
            .or_else(|| name.strip_suffix(".m4a")),
        ArtifactNamespace::Delivery => name
            .strip_prefix("insert-")
            .and_then(|name| name.strip_suffix(".json")),
        ArtifactNamespace::ClipboardRecovery => name.strip_suffix(".json"),
    }
    .is_some_and(canonical_uuid)
}

fn transient_path(root: &Path, path: &Path) -> Option<ArtifactNamespace> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = relative.components();
    let first = parts.next()?.as_os_str().to_str()?;
    let second = parts.next();
    if parts.next().is_some() {
        return None;
    }
    match (first, second) {
        ("playback", Some(std::path::Component::Normal(leaf)))
            if transient_leaf(ArtifactNamespace::Playback, leaf.to_str()?) =>
        {
            Some(ArtifactNamespace::Playback)
        }
        ("clipboard-recovery", Some(std::path::Component::Normal(leaf)))
            if transient_leaf(ArtifactNamespace::ClipboardRecovery, leaf.to_str()?) =>
        {
            Some(ArtifactNamespace::ClipboardRecovery)
        }
        (leaf, None) if transient_leaf(ArtifactNamespace::Delivery, leaf) => {
            Some(ArtifactNamespace::Delivery)
        }
        _ => None,
    }
}
