//! The release updater is deliberately manual, like Smaller Talk's.
use super::{CheckForUpdates, Workbench, startup};
use anyhow::{Context as _, Result, ensure};
use gpui::{AnyWindowHandle, App, AsyncApp, Context, PromptButton, PromptLevel, WeakEntity};
use gpui_updater_core::{
    Artifact, EngineConfig, UpdateEngine, Verification, Version, VersionBinding,
};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
};
use tempfile::TempDir;
use tokio::runtime::Runtime;

mod github;
use github::{GitHubRelease, RELEASES};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const KEY_PATH: &str = "Contents/Resources/release.pub";
const EXECUTABLES: [&str; 4] = [
    "ParakeetLocal",
    "parakeet",
    "parakeet-bridge",
    "parakeet-model-runtime",
];

pub(super) fn available() -> bool {
    startup::app_bundle().is_some_and(|app| app.join(KEY_PATH).is_file())
}

pub(super) fn register(view: WeakEntity<Workbench>, window: AnyWindowHandle, cx: &mut App) {
    if available() {
        cx.on_action(move |_: &CheckForUpdates, cx| {
            let _ = view.update(cx, |workbench, cx| check(workbench, window, cx));
        });
    }
}

fn check(workbench: &mut Workbench, window: AnyWindowHandle, cx: &mut Context<Workbench>) {
    if workbench.update_checking || workbench.quit.in_progress() {
        return;
    }
    workbench.update_checking = true;
    let runtime = workbench.runtime.clone();
    cx.spawn(async move |view, cx| {
        let result = check_and_install(window, &view, &runtime, cx).await;
        let _ = view.update(cx, |workbench, cx| {
            workbench.update_checking = false;
            if result.is_err() && workbench.update_installing {
                workbench.restore_meeting_worker(cx);
            }
            workbench.update_installing = false;
            if workbench.status == "Downloading update…" {
                workbench.status = "Ready".into();
            }
            cx.notify();
        });
        match result {
            Ok(Some(path)) => {
                cx.update(|cx| {
                    cx.set_restart_path(path);
                    cx.restart();
                });
            }
            Ok(None) => {}
            Err(error) => {
                let detail = format!("{error:#}");
                let actions = [
                    PromptButton::cancel("OK"),
                    PromptButton::ok("Open Releases"),
                ];
                if let Ok(answer) = window.update(cx, |_, window, cx| {
                    window.prompt(
                        PromptLevel::Critical,
                        "Couldn’t update Parakeet Local",
                        Some(&detail),
                        &actions,
                        cx,
                    )
                }) && answer.await == Ok(1)
                {
                    cx.update(|cx| cx.open_url(RELEASES));
                }
            }
        }
    })
    .detach();
}

async fn check_and_install(
    window: AnyWindowHandle,
    view: &WeakEntity<Workbench>,
    runtime: &Arc<Runtime>,
    cx: &mut AsyncApp,
) -> Result<Option<PathBuf>> {
    let (bundle, key, staging, engine, release) = runtime
        .spawn_blocking(|| -> Result<_> {
            let bundle =
                startup::app_bundle().context("Open an installed copy of Parakeet Local")?;
            let key = fs::read_to_string(bundle.join(KEY_PATH))?.trim().to_owned();
            let staging = tempfile::tempdir()?;
            let config = engine_config(&key, &bundle, &staging)?;
            let engine = UpdateEngine::new(GitHubRelease, config);
            let release = engine.check().context("Checking GitHub Releases")?;
            if let Some(release) = &release {
                engine.check_location(release)?;
            }
            Ok((bundle, key, staging, engine, release))
        })
        .await??;
    let Some(release) = release else {
        let _ = window
            .update(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Info,
                    "Parakeet Local is up to date",
                    Some(&format!("You’re running {VERSION}.")),
                    &["OK"],
                    cx,
                )
            })?
            .await;
        return Ok(None);
    };
    let notes = release
        .notes
        .as_deref()
        .unwrap_or_default()
        .chars()
        .take(700)
        .collect::<String>();
    let detail = format!(
        "You’re running {VERSION}. Finish active work and turn off hold dictation before installing.\n\n{notes}"
    );
    let answer = window.update(cx, |_, window, cx| {
        window.prompt(
            PromptLevel::Info,
            &format!("Parakeet Local {} is available", release.version),
            Some(&detail),
            &[
                PromptButton::cancel("Later"),
                PromptButton::ok("Install and Restart"),
            ],
            cx,
        )
    })?;
    if answer.await != Ok(1) {
        return Ok(None);
    }
    view.update(cx, |workbench, cx| -> Result<()> {
        idle(workbench)?;
        workbench.status = "Downloading update…".into();
        cx.notify();
        Ok(())
    })??;

    let (engine, artifact, staging) = runtime
        .spawn_blocking(move || -> Result<_> {
            let artifact = engine.download(&release, |_, _| {})?;
            verify_payload(&artifact, &key, &staging)?;
            Ok((engine, artifact, staging))
        })
        .await??;
    let settled = view.update(cx, |workbench, cx| -> Result<_> {
        idle(workbench)?;
        workbench.update_installing = true;
        cx.notify();
        Ok(workbench.meeting_work.drain_for_restart())
    })??;
    settled
        .await
        .context("Waiting for meeting processing to settle")?;

    runtime
        .spawn_blocking(move || {
            let path = install(&engine, &artifact, &bundle)?;
            drop(staging);
            Ok(Some(path))
        })
        .await?
}

fn idle(workbench: &Workbench) -> Result<()> {
    ensure!(
        !workbench.quit.in_progress()
            && workbench.pending == 0
            && workbench.meeting_work.active.is_none()
            && workbench.capture_stop.is_none()
            && workbench.dictation_stop.is_none(),
        "Finish active work, stop playback and turn off hold dictation before installing the update."
    );
    Ok(())
}

fn engine_config(key: &str, bundle: &Path, staging: &TempDir) -> Result<EngineConfig> {
    Ok(EngineConfig::new(Version::parse(VERSION)?)
        .minisign_public_key(key)
        .verification(Verification::Signature)
        .version_binding(VersionBinding::Required)
        .max_download_size(256 * 1024 * 1024)
        .deltas(false)
        .install_root(bundle)
        .download_dir(staging.path()))
}

fn verify_payload(artifact: &Artifact, key: &str, staging: &TempDir) -> Result<()> {
    let mount = staging.path().join("mounted-update");
    fs::create_dir(&mount)?;
    command(
        Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-readonly",
                "-nobrowse",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(&mount)
            .arg(artifact.path()),
    )?;
    let checked = verify_app(&mount, key);
    let detached = command(
        Command::new("/usr/bin/hdiutil")
            .args(["detach", "-force"])
            .arg(&mount),
    );
    checked.and(detached.map(|_| ()))
}

fn verify_app(mount: &Path, key: &str) -> Result<()> {
    let mut apps = Vec::new();
    for entry in fs::read_dir(mount)? {
        let entry = entry?;
        if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "app")
        {
            apps.push(entry);
        }
    }
    ensure!(
        apps.len() == 1
            && apps[0].file_name() == "Parakeet Local.app"
            && apps[0].file_type()?.is_dir(),
        "The disk image must contain exactly one Parakeet Local app bundle"
    );
    let app = apps[0].path();
    ensure!(
        bundle_property(&app, "CFBundleIdentifier")? == "dev.caldwell.parakeet-local",
        "The disk image contains the wrong app bundle identifier"
    );
    ensure!(
        bundle_property(&app, "CFBundleExecutable")? == EXECUTABLES[0],
        "The disk image contains the wrong app executable"
    );
    ensure!(
        fs::read_to_string(app.join(KEY_PATH))?.trim() == key,
        "The update changes the trusted release key"
    );
    command(
        Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app),
    )?;
    for name in EXECUTABLES {
        command(
            Command::new("/usr/bin/lipo")
                .arg(app.join("Contents/MacOS").join(name))
                .args(["-verify_arch", "arm64"]),
        )?;
    }
    Ok(())
}

fn install(
    engine: &UpdateEngine<GitHubRelease>,
    artifact: &Artifact,
    bundle: &Path,
) -> Result<PathBuf> {
    // The installed executable is common to all processes from this copy of the app.
    let executable = File::open(bundle.join("Contents/MacOS").join(EXECUTABLES[0]))?;
    executable
        .try_lock()
        .context("Another copy of Parakeet Local is installing an update")?;
    ensure!(
        bundle_property(bundle, "CFBundleShortVersionString")? == VERSION,
        "This copy of Parakeet Local was already replaced. Reopen the app before updating."
    );
    let name = bundle
        .file_name()
        .context("The app bundle has no name")?
        .to_string_lossy();
    for suffix in ["new", "old"] {
        let previous = bundle.with_file_name(format!(".{name}.{suffix}"));
        ensure!(
            matches!(fs::symlink_metadata(&previous), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "An earlier update left {}. See the release guide before retrying.",
            previous.display()
        );
    }
    engine
        .install(artifact)?
        .restart_path
        .context("Reopen Parakeet Local to finish updating")
}

fn bundle_property(bundle: &Path, key: &str) -> Result<String> {
    command(
        Command::new("/usr/libexec/PlistBuddy")
            .args(["-c", &format!("Print :{key}")])
            .arg(bundle.join("Contents/Info.plist")),
    )
}

fn command(command: &mut Command) -> Result<String> {
    let output = command
        .output()
        .with_context(|| format!("Running {}", command.get_program().to_string_lossy()))?;
    ensure!(
        output.status.success(),
        "{}: {}",
        command.get_program().to_string_lossy(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_updater_core::{Asset, Release};

    #[test]
    #[ignore = "requires a packaged app and a locally signed newer DMG fixture"]
    fn verifies_and_installs_a_signed_dmg() -> Result<()> {
        let work = tempfile::tempdir()?;
        let bundle = work.path().join("Parakeet Local.app");
        let installed = std::env::var_os("PARAKEET_TEST_INSTALLED_APP").context("test app path")?;
        command(Command::new("/usr/bin/ditto").arg(installed).arg(&bundle))?;
        let image =
            PathBuf::from(std::env::var_os("PARAKEET_TEST_UPDATE_DMG").context("test DMG path")?);
        let version = Version::parse(&std::env::var("PARAKEET_TEST_UPDATE_VERSION")?)?;
        let signature = fs::read_to_string(image.with_extension("dmg.minisig"))?;
        let key = fs::read_to_string(bundle.join(KEY_PATH))?;
        let staging = tempfile::tempdir()?;
        let name = image
            .file_name()
            .context("test DMG name")?
            .to_string_lossy();
        let file = staging.path().join(name.as_ref());
        fs::copy(&image, &file)?;
        let engine =
            UpdateEngine::new(GitHubRelease, engine_config(key.trim(), &bundle, &staging)?);
        // A correct cached image is reused after verification. Refuse network fallback in this test.
        let asset = Asset::new(
            name.as_ref(),
            "http://no-network.invalid/fixture",
            fs::metadata(&file)?.len(),
        );
        let unsigned = Release::new(version.clone(), asset.clone());
        let wrong_version =
            Release::new(Version::new(9, 9, 9), asset.clone()).with_minisign_signature(&signature);
        assert!(engine.download(&unsigned, |_, _| {}).is_err());
        assert!(engine.download(&wrong_version, |_, _| {}).is_err());
        assert_eq!(
            bundle_property(&bundle, "CFBundleShortVersionString")?,
            VERSION
        );
        let release = Release::new(version.clone(), asset).with_minisign_signature(signature);
        let artifact = engine.download(&release, |_, _| {})?;
        verify_payload(&artifact, key.trim(), &staging)?;
        let parked = bundle.with_file_name(".Parakeet Local.app.old");
        fs::create_dir(&parked)?;
        assert!(install(&engine, &artifact, &bundle).is_err());
        assert!(parked.is_dir());
        fs::remove_dir(parked)?;
        assert_eq!(install(&engine, &artifact, &bundle)?, bundle);
        assert_eq!(
            bundle_property(&bundle, "CFBundleShortVersionString")?,
            version.to_string()
        );
        Ok(())
    }
}
