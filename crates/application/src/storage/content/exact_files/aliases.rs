//! Invocation-local closure over proposed names and durable library references.
use super::*;

use super::{MAX_REVIEW_NAMES, MAX_REVIEW_PATH_BYTES};

#[derive(Clone, Copy)]
pub enum ExactReferenceKind {
    Track,
    RunSource,
    SourceFolder,
    AudioJournal,
    ScratchReview,
}

impl ExactReferenceKind {
    const ALL: [Self; 5] = [
        Self::Track,
        Self::RunSource,
        Self::SourceFolder,
        Self::AudioJournal,
        Self::ScratchReview,
    ];
}

pub struct ExactSavedReference {
    pub owner: String,
    /// None denotes malformed or unbound evidence, not established absence.
    pub path: Option<String>,
}

pub struct ExactReferenceName {
    pub resolved: std::path::PathBuf,
    pub identity: Option<AudioPhysicalKey>,
    pub direct: bool,
    pub missing: Option<(AudioPhysicalKey, Vec<String>)>,
    pub metadata_stamp: [u8; 32],
}

#[derive(Default, Debug, PartialEq, Eq, Serialize)]
pub struct ExactAliasReport {
    pub names: usize,
    pub pages: u64,
    pub references: u64,
    pub conflicting_references: u64,
    pub unresolved_references: u64,
    pub unattributed_scratch_claims: bool,
    pub target_limit_reached: bool,
}

impl ExactAliasReport {
    /// This covers alias evidence only. The other review dependencies still apply.
    pub fn clear(&self) -> bool {
        self.coverage_complete() && self.conflicting_references == 0
    }

    pub fn coverage_complete(&self) -> bool {
        !self.target_limit_reached
            && self.unresolved_references == 0
            && !self.unattributed_scratch_claims
    }
}

#[derive(Default)]
struct NameOwners {
    track: Option<String>,
    journals: BTreeSet<String>,
    scratch: Option<String>,
}

pub(in crate::storage::content) struct AliasTargets<'a> {
    root: &'a std::path::Path,
    capture: &'a ExactCaptureInput,
    scope: ContentInventoryScope,
    names: BTreeMap<std::path::PathBuf, NameOwners>,
    folded_names: BTreeSet<std::path::PathBuf>,
    identities: BTreeSet<AudioPhysicalKey>,
    parents: BTreeSet<AudioPhysicalKey>,
    absent: BTreeMap<AudioPhysicalKey, BTreeSet<Vec<String>>>,
    bytes: usize,
    observations: usize,
    capped: bool,
}

impl<'a> AliasTargets<'a> {
    pub(in crate::storage::content) fn new(
        library: &'a OwnedAudioScope,
        capture: &'a ExactCaptureInput,
        scope: ContentInventoryScope,
    ) -> Self {
        Self {
            root: std::path::Path::new(&library.canonical_root),
            capture,
            scope,
            names: BTreeMap::new(),
            folded_names: BTreeSet::new(),
            identities: BTreeSet::new(),
            parents: BTreeSet::new(),
            absent: BTreeMap::new(),
            bytes: 0,
            observations: 0,
            capped: false,
        }
    }

    pub(in crate::storage::content) fn add(&mut self, names: &[ExactAliasCandidate<'_>]) {
        for candidate in names {
            if self.capped {
                return;
            }
            if candidate.role.preserved_for(self.scope) {
                continue;
            }
            let (relative, identity) = match candidate.name {
                ExactAliasName::Present(file) => (&file.relative_path, Some(file.file)),
                ExactAliasName::Absent(absent) => (&absent.relative_path, None),
            };
            let path = self.root.join(relative);
            self.bytes += path.as_os_str().len();
            self.observations += 1;
            if self.observations > MAX_REVIEW_NAMES || self.bytes > MAX_REVIEW_PATH_BYTES {
                self.capped = true;
                return;
            }
            let owners = self.names.entry(path.clone()).or_default();
            self.folded_names.insert(fold_path(&path));
            if let ExactAliasName::Absent(absent) = candidate.name {
                self.parents.insert(absent.existing_parent);
                let suffix = relative
                    .split('/')
                    .skip(absent.missing_component)
                    .map(str::to_ascii_lowercase)
                    .collect();
                self.absent
                    .entry(absent.existing_parent)
                    .or_default()
                    .insert(suffix);
            }
            if let Some(identity) = identity {
                self.identities.insert(identity);
                if matches!(candidate.role, ExactAliasRole::Capture(kind, _) if kind.is_source_audio())
                    && let Some(track) = self.capture.audio.targets.iter().find(|track| {
                        track.reference.path.as_deref().is_some_and(|saved| {
                            std::path::Path::new(saved).as_os_str() == path.as_os_str()
                        })
                    })
                {
                    owners.track = Some(track.reference.track_id.clone());
                }
            }
            if let ExactAliasName::Present(file) = candidate.name {
                self.parents.insert(file.parent);
            }
            match candidate.role {
                ExactAliasRole::OwnedAudioOriginal(_) | ExactAliasRole::OwnedAudioStaging(_) => {
                    if let Some(ledger) = candidate.ledger_id {
                        owners.journals.insert(ledger.into());
                    }
                }
                ExactAliasRole::ScratchOriginal(_) | ExactAliasRole::ScratchStaging(_) => {
                    owners.scratch = candidate.ledger_id.map(str::to_owned);
                }
                _ => {}
            }
        }
    }

    pub(in crate::storage::content) async fn scan(
        &self,
        snapshot: &mut dyn ExactFileInputs,
        access: &dyn ExactOwnedFileAccess,
        recording: &str,
    ) -> Result<(ExactAliasReport, [u8; 32], ReferenceEvidence), InspectExactFilesError> {
        let mut report = ExactAliasReport {
            names: self.names.len(),
            target_limit_reached: self.capped,
            ..Default::default()
        };
        let mut stamp = Sha256::new();
        let mut seen = ReferenceEvidence::new();
        if self.capped || self.names.is_empty() {
            return Ok((report, stamp.finalize().into(), seen));
        }
        report.unattributed_scratch_claims = snapshot.scratch_binding_uncertain();
        stamp.update([u8::from(report.unattributed_scratch_claims)]);
        for kind in ExactReferenceKind::ALL {
            stamp.update([kind as u8]);
            let mut after = None;
            loop {
                let page = snapshot.references(kind, after.as_deref()).await?;
                report.pages += 1;
                if !page.items.is_empty() {
                    let observations = access
                        .reference_names(kind, &page.items)
                        .await
                        .map_err(|_| InspectExactFilesError::Files)?;
                    if observations.len() != page.items.len() {
                        return Err(InspectExactFilesError::Files);
                    }
                    for (claim, observation) in page.items.into_iter().zip(observations) {
                        report.references += 1;
                        seen.insert(
                            (kind as u8, claim.owner.clone(), claim.path.clone()),
                            observation.as_ref().map(|found| found.metadata_stamp),
                        );
                        frame(&mut stamp, claim.owner.as_bytes());
                        frame(
                            &mut stamp,
                            claim.path.as_deref().unwrap_or_default().as_bytes(),
                        );
                        let Some(observation) = observation else {
                            stamp.update([0]);
                            report.unresolved_references += 1;
                            continue;
                        };
                        stamp.update([1]);
                        stamp.update(observation.metadata_stamp);
                        if self.conflicts(kind, &claim, &observation, recording) {
                            report.conflicting_references += 1;
                        }
                    }
                }
                let Some(next) = page.next else { break };
                after = Some(next);
            }
        }
        Ok((report, stamp.finalize().into(), seen))
    }

    fn conflicts(
        &self,
        kind: ExactReferenceKind,
        claim: &ExactSavedReference,
        observed: &ExactReferenceName,
        recording: &str,
    ) -> bool {
        if matches!(kind, ExactReferenceKind::SourceFolder) {
            if observed.direct
                && claim.owner == recording
                && !self.capture.anchor.conflicting
                && self.capture.anchor.native.as_ref().is_some_and(|session| {
                    self.root.join("captures").join(session.as_str()) == observed.resolved
                })
            {
                return false;
            }
            let folder = fold_path(&observed.resolved);
            if self
                .folded_names
                .range(folder.clone()..)
                .next()
                .is_some_and(|path| path.starts_with(&folder))
                || observed
                    .identity
                    .is_some_and(|key| self.parents.contains(&key))
            {
                return true;
            }
        }
        if let Some(owners) = self.names.get(&observed.resolved) {
            let allowed = match kind {
                ExactReferenceKind::Track => owners.track.as_deref() == Some(&claim.owner),
                ExactReferenceKind::AudioJournal => owners.journals.contains(&claim.owner),
                ExactReferenceKind::ScratchReview => {
                    owners.scratch.as_deref() == Some(&claim.owner)
                }
                ExactReferenceKind::RunSource | ExactReferenceKind::SourceFolder => false,
            };
            return !observed.direct || !allowed;
        }
        observed
            .identity
            .is_some_and(|key| self.identities.contains(&key))
            || observed.missing.as_ref().is_some_and(|(parent, suffix)| {
                self.absent.get(parent).is_some_and(|names| {
                    if suffix.iter().any(|part| !part.is_ascii()) {
                        return true;
                    }
                    let folded = suffix
                        .iter()
                        .map(|part| part.to_ascii_lowercase())
                        .collect::<Vec<_>>();
                    if matches!(kind, ExactReferenceKind::SourceFolder) {
                        names
                            .range(folded.clone()..)
                            .next()
                            .is_some_and(|name| name.starts_with(&folded))
                    } else {
                        names.contains(&folded)
                    }
                })
            })
    }
}

fn fold_path(path: &std::path::Path) -> std::path::PathBuf {
    path.to_string_lossy().to_ascii_lowercase().into()
}
