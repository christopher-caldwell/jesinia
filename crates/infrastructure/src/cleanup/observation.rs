//! Shared descriptor-only read helpers for diagnostic filesystem inventory.
use super::{components, directory};
use rustix::fs::{AtFlags, FileType, readlinkat, statat};
use std::{
    fs::File,
    io,
    path::{Component, Path, PathBuf},
};

pub(crate) fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn changed() -> io::Error {
    io::Error::other("unsafe or changed filesystem evidence")
}

pub(crate) fn open_root(root: &Path) -> io::Result<File> {
    let relative = root.strip_prefix("/").map_err(io::Error::other)?;
    let parts = components(relative.to_str().ok_or_else(changed)?)?;
    if parts.len() > 32 || relative.as_os_str().len() > 4096 {
        return Err(changed());
    }
    directory(&File::open("/")?, &parts, false)
}

type ReferenceTarget = (PathBuf, Option<(u64, u64)>, bool);

pub(crate) fn reference_target(
    root: &File,
    relative: &Path,
    absolute: &Path,
) -> io::Result<ReferenceTarget> {
    let parts = components(relative.to_str().ok_or_else(changed)?)?;
    let (leaf, parents) = parts.split_last().ok_or_else(changed)?;
    if parts.len() > 32 {
        return Err(changed());
    }
    let Some(parent) = optional(directory(root, parents, false))? else {
        return Ok((absolute.into(), None, false));
    };
    match statat(&parent, *leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::Symlink => {
            let link = readlinkat(&parent, *leaf, Vec::new())?;
            let destination = Path::new(link.to_str().map_err(io::Error::other)?);
            let joined = absolute.parent().ok_or_else(changed)?.join(destination);
            // Lexical alias evidence only. No symlink target is opened.
            let target = lexical_absolute(&joined)?;
            Ok((target, None, true))
        }
        Ok(stat) => Ok((
            absolute.into(),
            Some((stat.st_dev as u64, stat.st_ino)),
            false,
        )),
        Err(rustix::io::Errno::NOENT) => Ok((absolute.into(), None, false)),
        Err(error) => Err(error.into()),
    }
}

fn lexical_absolute(path: &Path) -> io::Result<PathBuf> {
    let mut result = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => result.push(name),
            Component::ParentDir if result.pop() => {}
            _ => return Err(changed()),
        }
    }
    Ok(result)
}
