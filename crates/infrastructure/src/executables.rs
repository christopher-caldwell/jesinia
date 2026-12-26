use std::{
    env, fs,
    path::{Path, PathBuf},
};

pub fn native_helper(name: &str, setting: &str) -> PathBuf {
    if let Some(path) = env::var_os(setting) {
        return path.into();
    }
    if let Ok(exe) = env::current_exe()
        && let Some(directory) = exe.parent()
    {
        let sibling = directory.join(name);
        if sibling.is_file() {
            return sibling;
        }
        if let Some(target) = directory.parent() {
            return target.join("native").join(name);
        }
    }
    name.into()
}

pub fn media_tool(name: &str, setting: &str) -> PathBuf {
    if let Some(path) = env::var_os(setting) {
        return path.into();
    }
    let path = env::var_os("PATH").unwrap_or_default();
    env::split_paths(&path)
        .chain([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ])
        .map(|directory| directory.join(name))
        .find(|path| executable(path))
        .unwrap_or_else(|| name.into())
}

pub(crate) fn media_tool_error(
    error: std::io::Error,
    name: &str,
    setting: &str,
) -> parakeet_application::CapabilityError {
    if error.kind() == std::io::ErrorKind::NotFound {
        return parakeet_application::CapabilityError::message(format!(
            "{name} was not found. Install it or set {setting} to its absolute path."
        ));
    }
    parakeet_application::CapabilityError::new(error)
}

fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        metadata.is_file()
    })
}
