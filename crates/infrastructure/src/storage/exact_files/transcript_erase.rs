//! Remove only reviewed, attributable names under the held exact-review guards.
use super::*;
use crate::cleanup::{components, directory};
use parakeet_application::storage::content::artifact_inventory::ArtifactNameState;

impl LocalExactAccess {
    pub(super) async fn check_transcript_names(
        &self,
        names: Vec<VerifiedOwnedName>,
        may_be_absent: bool,
    ) -> Result<(), CapabilityError> {
        let held = self.0.clone();
        tokio::task::spawn_blocking(move || {
            held.check()?;
            for reviewed in &names {
                let observation = exact_inventory_name(
                    &held.root,
                    held.scope.root_identity,
                    ExactNameTarget {
                        relative: &reviewed.relative_path,
                        private: false,
                        expected_parent: Some(reviewed.parent),
                        pass: ExactFilePass::VerifyContent,
                    },
                    |_, _| Ok(Some(reviewed.sha256.as_str())),
                );
                if observation.verified.as_ref() != Some(reviewed)
                    && !(may_be_absent && observation.state == ArtifactNameState::Absent)
                {
                    return Err(changed());
                }
            }
            held.check()
        })
        .await
        .map_err(CapabilityError::new)?
    }

    pub(super) async fn unlink_transcript_names(
        &self,
        names: Vec<VerifiedOwnedName>,
        absent: Vec<AbsentOwnedName>,
    ) -> Result<(), CapabilityError> {
        let held = self.0.clone();
        tokio::task::spawn_blocking(move || {
            held.check()?;
            for name in &absent {
                check_absent(&held, name)?;
            }
            for file in &names {
                ensure_absent(&held, file)?;
            }
            for name in &absent {
                check_absent(&held, name)?;
            }
            held.check()
        })
        .await
        .map_err(CapabilityError::new)?
    }
}

fn changed() -> CapabilityError {
    CapabilityError::message("a reviewed transcript file or parent changed")
}

fn ensure_absent(held: &GuardedFiles, reviewed: &VerifiedOwnedName) -> Result<(), CapabilityError> {
    use rustix::fs::{AtFlags, unlinkat};
    let parts = components(&reviewed.relative_path).map_err(CapabilityError::new)?;
    let (name, parents) = parts.split_last().ok_or_else(changed)?;
    let parent = directory(&held.root, parents, false).map_err(|_| changed())?;
    if key(&parent).map_err(CapabilityError::new)? != reviewed.parent {
        return Err(changed());
    }
    match open_file(&parent, name) {
        Ok(file) => {
            let meta = file.metadata().map_err(CapabilityError::new)?;
            let stat = super::super::content_audio::FileStat::of(&meta);
            if !meta.is_file()
                || stat.links != 1
                || stat.key != reviewed.file
                || stat.bytes != reviewed.bytes
                || stat.modified_ns != reviewed.modified_ns
                || stat.changed_ns != reviewed.changed_ns
            {
                return Err(changed());
            }
            held.check()?;
            let current = directory(&held.root, parents, false).map_err(|_| changed())?;
            if key(&current).map_err(CapabilityError::new)? != reviewed.parent
                || open_file(&current, name)
                    .and_then(|current| current.metadata())
                    .map(|meta| super::super::content_audio::FileStat::of(&meta))
                    .ok()
                    .as_ref()
                    != Some(&stat)
            {
                return Err(changed());
            }
            unlinkat(&parent, *name, AtFlags::empty()).map_err(CapabilityError::new)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(changed()),
    }
    parent.sync_all().map_err(CapabilityError::new)?;
    let current = directory(&held.root, parents, false).map_err(|_| changed())?;
    if key(&current).map_err(CapabilityError::new)? != reviewed.parent
        || !open_file(&current, name).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    {
        return Err(changed());
    }
    Ok(())
}

fn check_absent(held: &GuardedFiles, expected: &AbsentOwnedName) -> Result<(), CapabilityError> {
    let observed = exact_inventory_name(
        &held.root,
        held.scope.root_identity,
        ExactNameTarget {
            relative: &expected.relative_path,
            private: false,
            expected_parent: None,
            pass: ExactFilePass::RecheckNames,
        },
        |_, _| Ok(None),
    );
    if observed.absent.is_some_and(|name| {
        name.existing_parent == expected.existing_parent
            && name.missing_component == expected.missing_component
    }) {
        Ok(())
    } else {
        Err(changed())
    }
}
