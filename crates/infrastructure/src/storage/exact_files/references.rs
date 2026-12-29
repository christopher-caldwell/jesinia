use super::*;
use parakeet_application::storage::content::audio::MAX_AUDIO_LOCATOR_BYTES;
use sha2::{Digest, Sha256};
use std::{fs, path::Component};

/// Resolve a saved reference using metadata only. In particular, external
/// names may point into the guarded library and their bytes are never opened.
pub(super) fn inspect(
    scope: &OwnedAudioScope,
    kind: ExactReferenceKind,
    path: &str,
) -> Option<ExactReferenceName> {
    let raw = Path::new(path);
    if path.len() > MAX_AUDIO_LOCATOR_BYTES
        || !raw.is_absolute()
        || raw.components().count() > 32
        || path.contains('\0')
    {
        return None;
    }
    let directory = matches!(kind, ExactReferenceKind::SourceFolder);
    let mut prefix = raw;
    let mut suffix = Vec::new();
    loop {
        match prefix.canonicalize() {
            Ok(canonical) => {
                let meta = fs::symlink_metadata(&canonical).ok()?;
                if (directory || !suffix.is_empty()) && !meta.is_dir()
                    || !directory && suffix.is_empty() && !meta.is_file()
                {
                    return None;
                }
                let key = AudioPhysicalKey {
                    device: meta.dev(),
                    inode: meta.ino(),
                };
                suffix.reverse();
                let mut resolved = if directory {
                    selected_spelling(scope, canonical)?
                } else {
                    canonical
                };
                for part in &suffix {
                    resolved.push(part);
                }
                let direct = raw.as_os_str() == resolved.as_os_str();
                let signature = crate::cleanup::signature(&meta);
                let mut stamp = Sha256::new();
                stamp.update(resolved.to_str()?.as_bytes());
                stamp.update(format!("{signature:?}").as_bytes());
                stamp.update([u8::from(direct), u8::from(suffix.is_empty())]);
                return Some(ExactReferenceName {
                    resolved,
                    identity: suffix.is_empty().then_some(key),
                    direct,
                    missing: (!suffix.is_empty()).then_some((key, suffix)),
                    metadata_stamp: stamp.finalize().into(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if !matches!(fs::symlink_metadata(prefix), Err(e) if e.kind() == io::ErrorKind::NotFound)
                    || !matches!(prefix.components().next_back(), Some(Component::Normal(_)))
                    || path.split('/').any(|part| matches!(part, "." | ".."))
                {
                    return None;
                }
                suffix.push(prefix.file_name()?.to_str()?.into());
                prefix = prefix.parent()?;
            }
            Err(_) => return None,
        }
    }
}

fn selected_spelling(scope: &OwnedAudioScope, path: PathBuf) -> Option<PathBuf> {
    let root = Path::new(&scope.canonical_root);
    if path.starts_with(root) {
        return Some(path);
    }
    // Resolve a differently spelled ancestor of an in-library directory by
    // the selected root's physical identity before comparing relative names.
    if let Some(ancestor) = path
        .ancestors()
        .find(|ancestor| ancestor.components().count() == root.components().count())
        && fs::symlink_metadata(ancestor).is_ok_and(|meta| {
            meta.is_dir()
                && meta.dev() == scope.root_identity.device
                && meta.ino() == scope.root_identity.inode
        })
    {
        return Some(root.join(path.strip_prefix(ancestor).ok()?));
    }
    Some(path)
}
