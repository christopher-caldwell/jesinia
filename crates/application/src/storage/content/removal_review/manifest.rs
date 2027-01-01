//! Private deterministic review payload admitted only after exact closure.
use super::*;
use crate::storage::content::{audio::AudioPhysicalKey, exact_files::ReferenceEvidence};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Private evidence for a subsequent checked writer. The public report has no
/// serialization path to this payload or its digest.
pub struct ContentReviewManifest {
    stamp: ContentReviewStamp,
    library: OwnedAudioScope,
    payload: Vec<u8>,
    digest: [u8; 32],
    /// The payload's combined file digest, split. Never persisted.
    target: [u8; 32],
    references: Arc<ReferenceEvidence>,
    stable_names: BTreeMap<String, ManifestName>,
}

impl ContentReviewManifest {
    pub const FORMAT_VERSION: i64 = 1;

    pub fn database_stamp(&self) -> &ContentReviewStamp {
        &self.stamp
    }

    pub fn library(&self) -> &OwnedAudioScope {
        &self.library
    }

    /// Exact versioned bytes for the checked persistence adapter.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    pub(super) fn proof(&self) -> ReviewProof {
        ReviewProof {
            payload: self.payload.clone(),
            target: self.target,
            references: self.references.clone(),
        }
    }

    pub(super) fn stable_names(&self) -> &BTreeMap<String, ManifestName> {
        &self.stable_names
    }

    pub(super) fn references(&self) -> Arc<ReferenceEvidence> {
        self.references.clone()
    }
}

#[derive(Clone)]
pub(in crate::storage::content) struct ConfirmedFileBinding {
    names: BTreeMap<String, ManifestName>,
    references: Arc<ReferenceEvidence>,
}

impl ConfirmedFileBinding {
    pub(super) fn new(
        names: BTreeMap<String, ManifestName>,
        references: Arc<ReferenceEvidence>,
    ) -> Self {
        Self { names, references }
    }

    pub(super) fn matches(
        &self,
        manifest: &ContentReviewManifest,
        planned_run_ids: &BTreeSet<String>,
    ) -> bool {
        self.matches_parts(
            manifest.stable_names(),
            &manifest.references(),
            planned_run_ids,
        )
    }

    pub(super) fn matches_binding(
        &self,
        other: &ConfirmedFileBinding,
        planned_run_ids: &BTreeSet<String>,
    ) -> bool {
        self.matches_parts(&other.names, &other.references, planned_run_ids)
    }

    fn matches_parts(
        &self,
        names: &BTreeMap<String, ManifestName>,
        references: &Arc<ReferenceEvidence>,
        planned_run_ids: &BTreeSet<String>,
    ) -> bool {
        let stable_names: BTreeMap<_, _> = names
            .iter()
            .filter(|(path, _)| !is_planned_scratch(path, planned_run_ids))
            .map(|(path, name)| (path.clone(), name.clone()))
            .collect();
        stable_names == self.names && references.as_ref() == self.references.as_ref()
    }
}

fn is_planned_scratch(path: &str, planned_run_ids: &BTreeSet<String>) -> bool {
    planned_run_ids
        .iter()
        .any(|id| path.starts_with(&format!("models/work/{id}/")))
}

/// What a saved review proved, held only for the life of a bulk approval.
#[derive(Clone)]
pub(super) struct ReviewProof {
    pub(super) payload: Vec<u8>,
    pub(super) target: [u8; 32],
    pub(super) references: Arc<ReferenceEvidence>,
}

#[derive(Serialize)]
struct ManifestPayload<'a> {
    format: &'static str,
    stamp: &'a ContentReviewStamp,
    library: &'a OwnedAudioScope,
    file_and_alias_binding: &'a [u8; 32],
    database: &'a ContentRemovalDatabaseImpact,
    names: BTreeMap<String, ManifestName>,
}

#[derive(Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub(super) struct ManifestName {
    pub(super) evidence: ManifestNameEvidence,
    pub(super) preserved: bool,
    pub(super) claims: BTreeSet<ManifestClaim>,
}

#[derive(Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum ManifestNameEvidence {
    Verified {
        parent: AudioPhysicalKey,
        file: AudioPhysicalKey,
        bytes: u64,
        #[serde(deserialize_with = "manifest_timestamp")]
        modified_ns: i128,
        #[serde(deserialize_with = "manifest_timestamp")]
        changed_ns: i128,
        sha256: String,
    },
    Absent {
        existing_parent: AudioPhysicalKey,
        missing_component: usize,
    },
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, serde::Deserialize)]
pub(super) struct ManifestClaim {
    pub(super) role: ExactAliasRole,
    pub(super) ledger_id: Option<String>,
}

pub(super) struct ManifestNames {
    scope: ContentInventoryScope,
    names: BTreeMap<String, ManifestName>,
    identities: BTreeMap<AudioPhysicalKey, String>,
    observed: usize,
    path_bytes: usize,
    blocker: Option<ContentRemovalReviewBlocker>,
}

impl ManifestNames {
    pub(super) fn new(scope: ContentInventoryScope) -> Self {
        Self {
            scope,
            names: BTreeMap::new(),
            identities: BTreeMap::new(),
            observed: 0,
            path_bytes: 0,
            blocker: None,
        }
    }

    pub(super) fn blocker(&self) -> Option<ContentRemovalReviewBlocker> {
        self.blocker
    }

    pub(super) fn names_snapshot(&self) -> BTreeMap<String, ManifestName> {
        self.names.clone()
    }

    pub(super) fn bind(
        self,
        stamp: ContentReviewStamp,
        library: OwnedAudioScope,
        binding: &ExactOwnedFileBinding,
        database: &ContentRemovalDatabaseImpact,
    ) -> Result<(ContentReviewManifest, ContentRemovalManifestSummary), serde_json::Error> {
        let mut summary = ContentRemovalManifestSummary::default();
        for name in self.names.values() {
            match name.evidence {
                ManifestNameEvidence::Verified { bytes, .. } if name.preserved => {
                    summary.preserved_owned_files += 1;
                    summary.preserved_logical_bytes =
                        summary.preserved_logical_bytes.saturating_add(bytes);
                }
                ManifestNameEvidence::Verified { bytes, .. } => {
                    summary.proposed_files += 1;
                    summary.proposed_logical_bytes =
                        summary.proposed_logical_bytes.saturating_add(bytes);
                    if name.claims.iter().any(|claim| match claim.role {
                        ExactAliasRole::Capture(kind, _) => kind.is_source_audio(),
                        ExactAliasRole::OwnedAudioOriginal(_)
                        | ExactAliasRole::OwnedAudioStaging(_) => true,
                        _ => false,
                    }) {
                        summary.proposed_audio_files += 1;
                        summary.proposed_audio_logical_bytes =
                            summary.proposed_audio_logical_bytes.saturating_add(bytes);
                    }
                }
                ManifestNameEvidence::Absent { .. } => summary.anchored_absences += 1,
            }
        }
        let stable_names = self.names.clone();
        let payload = serde_json::to_vec(&ManifestPayload {
            format: "parakeet:content-removal-review:v1",
            stamp: &stamp,
            library: &library,
            file_and_alias_binding: binding.bytes(),
            database,
            names: self.names,
        })?;
        let digest = Sha256::digest(&payload).into();
        Ok((
            ContentReviewManifest {
                stamp,
                library,
                payload,
                digest,
                target: *binding.target(),
                references: binding.references(),
                stable_names,
            },
            summary,
        ))
    }

    fn add(&mut self, candidate: &ExactAliasCandidate<'_>) {
        use ContentRemovalReviewBlocker::{ConflictingNames, ManifestLimit};
        let relative = match candidate.name {
            ExactAliasName::Present(file) => &file.relative_path,
            ExactAliasName::Absent(absent) => &absent.relative_path,
        };
        self.observed += 1;
        self.path_bytes += relative.len();
        if self.observed > MAX_REVIEW_NAMES || self.path_bytes > MAX_REVIEW_PATH_BYTES {
            self.blocker = Some(ManifestLimit);
            return;
        }
        let preserved = candidate.role.preserved_for(self.scope);
        let evidence = match candidate.name {
            ExactAliasName::Present(file) => {
                let assigned = self
                    .identities
                    .entry(file.file)
                    .or_insert_with(|| relative.clone());
                if assigned != relative {
                    self.blocker = Some(ConflictingNames);
                    return;
                }
                ManifestNameEvidence::Verified {
                    parent: file.parent,
                    file: file.file,
                    bytes: file.bytes,
                    modified_ns: file.modified_ns,
                    changed_ns: file.changed_ns,
                    sha256: file.sha256.clone(),
                }
            }
            ExactAliasName::Absent(absent) => ManifestNameEvidence::Absent {
                existing_parent: absent.existing_parent,
                missing_component: absent.missing_component,
            },
        };
        let claim = ManifestClaim {
            role: candidate.role,
            ledger_id: candidate.ledger_id.map(str::to_owned),
        };
        use std::collections::btree_map::Entry;
        match self.names.entry(relative.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(ManifestName {
                    evidence,
                    preserved,
                    claims: BTreeSet::from([claim]),
                });
            }
            Entry::Occupied(mut entry) => {
                let name = entry.get_mut();
                if name.evidence != evidence || name.preserved != preserved {
                    self.blocker = Some(ConflictingNames);
                    return;
                }
                name.claims.insert(claim);
            }
        }
    }
}

#[async_trait]
impl ExactAliasObserver for ManifestNames {
    async fn observe(
        &mut self,
        _snapshot: &mut dyn ExactFileInputs,
        names: &[ExactAliasCandidate<'_>],
    ) -> Result<(), CapabilityError> {
        for name in names {
            if self.blocker.is_some() {
                break;
            }
            self.add(name);
        }
        Ok(())
    }
}

#[derive(serde::Deserialize)]
pub(super) struct SavedTranscriptManifest {
    pub format: String,
    pub stamp: ContentReviewStamp,
    pub library: OwnedAudioScope,
    pub database: SavedTranscriptImpact,
    pub names: BTreeMap<String, ManifestName>,
}

#[derive(serde::Deserialize)]
pub(super) struct SavedTranscriptImpact {
    pub retire_scratch_reviews: usize,
}

// These are filesystem nanoseconds in the signed 64-bit JSON integer range.
// The tagged format buffers its fields, which Serde cannot read as i128.
fn manifest_timestamp<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<i128, D::Error> {
    <i64 as serde::Deserialize>::deserialize(deserializer).map(i128::from)
}
