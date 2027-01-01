//! Native macOS application selection and bundle metadata for writing assistance.
use gpui::PathPromptOptions;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectedApp {
    pub bundle_id: String,
    pub application_name: String,
}

pub(super) fn prompt_options() -> PathPromptOptions {
    PathPromptOptions {
        files: true,
        directories: true,
        multiple: false,
        prompt: Some("Choose an application".into()),
    }
}

fn bundle_property(info: &Path, key: &str) -> Result<String, String> {
    let command = format!("Print :{key}");
    let output = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", command.as_str()])
        .arg(info)
        .output()
        .map_err(|_| "Couldn’t read the selected application.".to_owned())?;
    if !output.status.success() {
        return Err(format!("The selected app has no readable {key}."));
    }
    String::from_utf8(output.stdout)
        .map(|value| value.trim().to_owned())
        .map_err(|_| "The selected app’s metadata isn’t valid text.".to_owned())
}

pub(super) fn selected_app(path: &Path) -> Result<SelectedApp, String> {
    if path.extension().and_then(|extension| extension.to_str()) != Some("app") || !path.is_dir() {
        return Err("Choose a macOS application (.app).".into());
    }
    let info = path.join("Contents/Info.plist");
    if !info.is_file() {
        return Err("The selected app has no Contents/Info.plist.".into());
    }
    let bundle_id = bundle_property(&info, "CFBundleIdentifier")?;
    if bundle_id.is_empty()
        || bundle_id
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("The selected app has no valid bundle identifier.".into());
    }
    let application_name = ["CFBundleDisplayName", "CFBundleName"]
        .into_iter()
        .find_map(|key| bundle_property(&info, key).ok())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .trim_end_matches(".app")
                .to_owned()
        });
    let application_name = application_name.trim().to_owned();
    if application_name.is_empty()
        || application_name.chars().count() > 200
        || application_name.chars().any(char::is_control)
    {
        return Err("The selected app has no valid name.".into());
    }
    Ok(SelectedApp {
        bundle_id,
        application_name,
    })
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_app_bundles_and_reads_bundle_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let app = directory.path().join("Example.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.example.mail</string>
<key>CFBundleDisplayName</key><string>Example Mail</string>
</dict></plist>"#,
        )
        .unwrap();
        assert_eq!(
            selected_app(&app).unwrap(),
            SelectedApp {
                bundle_id: "com.example.mail".into(),
                application_name: "Example Mail".into(),
            }
        );
        let plain = directory.path().join("notes.txt");
        std::fs::write(&plain, "not an app").unwrap();
        assert!(selected_app(&plain).is_err());
        let empty = directory.path().join("Empty.app");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(selected_app(&empty).is_err());
    }
}
