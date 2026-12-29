use super::*;
use crate::cleanup::{directory, signature};
use parakeet_application::storage::content::capture_inventory::{
    CaptureArtifactKind, CaptureArtifactReview, CaptureInventoryStatus,
};
use rustix::fs::Dir;
use sha2::{Digest, Sha256};
use std::io::Read;

impl GuardedFiles {
    pub(super) fn managed_source(
        &self,
        input: &ExactCaptureInput,
        scope: ContentInventoryScope,
        pass: ExactFilePass,
    ) -> Result<ExactCaptureObservation, CapabilityError> {
        use ArtifactNameState::*;
        use CaptureArtifactReview::*;
        use CaptureInventoryStatus as Status;

        let mut result = ExactCaptureObservation {
            status: Status::Unattributed,
            names: Vec::new(),
            incomplete: true,
            session_stamp: [0; 32],
        };
        let [track] = input.audio.targets.as_slice() else {
            return Ok(result);
        };
        if !input.locators_proven
            || !input.audio.truncated_recordings.is_empty()
            || input.anchor.saved_folder.is_some()
        {
            return Ok(result);
        }
        let Some(video) = track.source_key.strip_prefix("youtube:") else {
            return Ok(result);
        };
        let relative = format!("media/{video}/source.m4a");
        if !matches_managed_layout(track, Path::new(&relative)) {
            return Ok(result);
        }
        let selected = Path::new(&self.scope.canonical_root);
        let cleared = track.intentional_removal_plan_id.is_some();
        if cleared && (track.reference.path.as_deref() != Some("") || track.available) {
            result.status = Status::Conflicting;
            return Ok(result);
        }
        if !cleared {
            let Some(raw) = track.reference.path.as_deref() else {
                return Ok(result);
            };
            if track.ownership.as_deref() == Some("external_read_only")
                || !Path::new(raw).starts_with(selected)
            {
                result.status = Status::External;
                return Ok(result);
            }
            if selected.join(&relative).as_os_str() != Path::new(raw).as_os_str()
                || !track.available
                || track.ownership.as_deref() != Some("application_owned")
            {
                return Ok(result);
            }
        }
        {
            // The downloader uses this existing per-video lock independently
            // of the library's storage marker. Retain it across both passes.
            let mut held = self
                .managed
                .lock()
                .map_err(|_| CapabilityError::message("managed media guard unavailable"))?;
            if held.is_none() {
                let path = selected.join("media").join(video).join("import.lock");
                match ExistingMarker::acquire(path, true, false) {
                    Ok(marker) => *held = Some(marker),
                    Err(ExactFileGuardError::Busy) => {
                        result.status = Status::Busy;
                        return Ok(result);
                    }
                    Err(_) => {
                        result.status = Status::Uncertain;
                        return Ok(result);
                    }
                }
            }
        }
        let parts = ["media", video];
        let presence = directory(&self.root, &parts, false);
        let folder = match optional(presence) {
            Ok(Some(folder)) => folder,
            Ok(None) => {
                result.status = Status::Absent;
                result.incomplete = !cleared;
                return Ok(result);
            }
            Err(_) => {
                result.status = Status::Uncertain;
                return Ok(result);
            }
        };
        let metadata = folder.metadata().map_err(CapabilityError::new)?;
        if metadata.dev() != self.scope.root_identity.device
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            result.status = Status::Conflicting;
            return Ok(result);
        }
        result.status = Status::Observed;
        let before = signature(&metadata);
        let parent = AudioPhysicalKey {
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        result.session_stamp = Sha256::digest(format!("{before:?}")).into();
        result.incomplete = has_extra_entries(&folder).map_err(CapabilityError::new)?;
        let inspect = |relative| ExactNameTarget {
            relative,
            private: false,
            expected_parent: Some(parent),
            pass,
        };

        if !cleared {
            let evidence = exact_inventory_name(
                &self.root,
                self.scope.root_identity,
                inspect(&relative),
                |_, meta| {
                    let (Some(size), Some(modified), Some(hash)) = (
                        track.saved_size_bytes.filter(|size| *size > 0),
                        track.saved_modified_unix_ms,
                        track.saved_sha256.as_deref().filter(|hash| {
                            hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                        }),
                    ) else {
                        return Err(Uncertain);
                    };
                    let observed_ms =
                        i128::from(meta.mtime()) * 1000 + i128::from(meta.mtime_nsec()) / 1_000_000;
                    if meta.len() != size || i128::from(modified) != observed_ms {
                        return Err(Changed);
                    }
                    Ok(Some(hash))
                },
            );
            result.incomplete |= !matches!(evidence.state, Verified | PresentUnverified);
            let treatment = match scope {
                ContentInventoryScope::TranscriptOnly => PreserveSourceAudio,
                ContentInventoryScope::WholeRecording => ReviewSourceOwnership,
            };
            result
                .names
                .push((CaptureArtifactKind::ManagedAudio, treatment, evidence));
        }

        let sidecar = format!("media/{video}/metadata.json");
        let evidence = exact_inventory_name(
            &self.root,
            self.scope.root_identity,
            inspect(&sidecar),
            |file, meta| {
                const MAX_BYTES: u64 = 64 * 1024;
                if meta.len() > MAX_BYTES {
                    return Err(ReadLimit);
                }
                let mut bytes = Vec::new();
                file.take(MAX_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| Uncertain)?;
                if bytes.len() as u64 > MAX_BYTES {
                    return Err(ReadLimit);
                }
                let expected = input
                    .managed_metadata
                    .as_ref()
                    .filter(|data| data["id"].as_str() == Some(video))
                    .and_then(|data| serde_json::to_vec_pretty(data).ok());
                if expected.as_deref() != Some(&bytes) {
                    return Err(Conflict);
                }
                Ok(None)
            },
        );
        result.incomplete |= !matches!(evidence.state, Verified | PresentUnverified | Absent);
        let treatment = match scope {
            ContentInventoryScope::TranscriptOnly => PreserveSourceMetadata,
            ContentInventoryScope::WholeRecording => ReviewRecoveryEvidence,
        };
        result
            .names
            .push((CaptureArtifactKind::ManagedMetadata, treatment, evidence));

        let after = directory(&self.root, &parts, false)
            .and_then(|dir| dir.metadata())
            .map_err(CapabilityError::new)?;
        if before != signature(&after) {
            return Err(CapabilityError::message("managed media namespace changed"));
        }
        Ok(result)
    }
}

fn has_extra_entries(directory: &File) -> io::Result<bool> {
    for (index, entry) in Dir::read_from(directory)?.take(16).enumerate() {
        let entry = entry?;
        if index == 15
            || !matches!(
                entry.file_name().to_bytes(),
                b"." | b".." | b"source.m4a" | b"metadata.json" | b"import.lock"
            )
        {
            return Ok(true);
        }
    }
    Ok(false)
}
