use anyhow::{Context as _, Result};
use gpui::{
    App, AppContext, Bounds, PromptButton, PromptLevel, Render, WindowOptions, div, px, size,
};
use parakeet_database::LibrarySchema;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::runtime::Runtime;

use parakeet_application::settings::{ListenerStartupPreferences, LoginItem, LoginRegistration};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{fs, io::ErrorKind, os::unix::fs::MetadataExt};

pub(super) struct LaunchRoot {
    pub root: PathBuf,
    /// A bundled launch can be a login launch until both the saved request and
    /// observed registration indicate that launch at login is off.
    pub unattended: bool,
}

pub(super) fn resolve_root(
    arguments: impl IntoIterator<Item = OsString>,
    environment_root: Option<OsString>,
    default_root: PathBuf,
    login: Option<&LoginSettings>,
) -> Result<LaunchRoot> {
    let mut arguments = arguments.into_iter();
    let root = match arguments.next().as_deref() {
        None => {
            if let Some(login) = login {
                if let Some(intent) = login.read()? {
                    intent.target.check()?;
                    return Ok(LaunchRoot {
                        root: intent.target.root,
                        unattended: intent.requested
                            || login.status() != LoginRegistration::NotRegistered,
                    });
                }
                anyhow::ensure!(
                    login.status() == LoginRegistration::NotRegistered,
                    "No library was selected for bundled startup. Open the app with --data-root and choose a login library in Settings."
                );
            }
            environment_root.map(PathBuf::from).unwrap_or(default_root)
        }
        Some(option) if option == "--data-root" => {
            PathBuf::from(arguments.next().context("--data-root needs a directory")?)
        }
        Some(_) => anyhow::bail!("Usage: ParakeetLocal [--data-root DIRECTORY]"),
    };
    anyhow::ensure!(
        !root.as_os_str().is_empty() && arguments.next().is_none(),
        "Usage: ParakeetLocal [--data-root DIRECTORY]"
    );
    Ok(LaunchRoot {
        root: std::path::absolute(root)?,
        unattended: false,
    })
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LibraryTarget {
    root: PathBuf,
    directory_inode: u64,
    database_inode: u64,
    directory_created: Option<std::time::SystemTime>,
    database_created: Option<std::time::SystemTime>,
}

impl LibraryTarget {
    fn select(root: &Path) -> Result<Self> {
        let root = root
            .canonicalize()
            .context("The selected library is unavailable")?;
        let directory = fs::symlink_metadata(&root)?;
        let database = fs::symlink_metadata(root.join("parakeet.db"))?;
        anyhow::ensure!(
            directory.is_dir() && database.is_file(),
            "The selected library needs an existing, ordinary parakeet.db"
        );
        Ok(Self {
            root,
            directory_inode: directory.ino(),
            database_inode: database.ino(),
            directory_created: directory.created().ok(),
            database_created: database.created().ok(),
        })
    }

    fn check(&self) -> Result<()> {
        anyhow::ensure!(
            self.root.is_absolute() && *self == Self::select(&self.root)?,
            "The selected login library has moved or been replaced. Select it again in Settings."
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct LoginIntent {
    requested: bool,
    target: LibraryTarget,
}

pub(super) struct LoginSnapshot {
    pub requested_root: Result<Option<PathBuf>>,
    pub registration: LoginRegistration,
}

#[derive(Clone)]
pub(super) struct LoginSettings {
    path: PathBuf,
    item: Arc<dyn LoginItem>,
}

impl LoginSettings {
    pub(super) fn new(path: PathBuf, item: Arc<dyn LoginItem>) -> Self {
        Self { path, item }
    }

    fn read(&self) -> Result<Option<LoginIntent>> {
        read_preference(&self.path)
    }

    fn status(&self) -> LoginRegistration {
        self.item.status()
    }

    pub(super) fn snapshot(&self) -> LoginSnapshot {
        LoginSnapshot {
            requested_root: self.read().map(|intent| {
                intent
                    .filter(|intent| intent.requested)
                    .map(|intent| intent.target.root)
            }),
            registration: self.status(),
        }
    }

    /// Write requested intent before asking macOS. A failed registration leaves
    /// the selected target available and the mismatch visible in Settings.
    pub(super) fn set(&self, root: &Path, requested: bool) -> Result<()> {
        let directory = self
            .path
            .parent()
            .context("Missing login preference directory")?;
        fs::create_dir_all(directory)?;
        let _lease = parakeet_infrastructure::native::claim_desktop(directory)?
            .context("Another window is changing the login preference")?;
        if requested {
            let target = LibraryTarget::select(root)?;
            write_preference(&self.path, &LoginIntent { requested, target })?;
        } else {
            match self.read() {
                Ok(Some(mut intent)) => {
                    intent.requested = false;
                    write_preference(&self.path, &intent)?;
                }
                Ok(None) => {}
                // Even an unreadable target must not prevent explicit deregistration.
                Err(error) => {
                    self.item.set_registered(false)?;
                    return Err(error
                        .context("Login item disabled, but the saved preference is unreadable"));
                }
            }
        }
        self.item.set_registered(requested)?;
        Ok(())
    }
}

fn read_preference<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("Invalid startup preference file")?,
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn write_preference(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut temporary =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing preference directory")?)?;
    serde_json::to_writer(temporary.as_file_mut(), value)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

pub(super) fn listener_preferences(root: &Path) -> Result<ListenerStartupPreferences> {
    Ok(read_preference(&root.join("listener-startup.json"))?.unwrap_or_default())
}

pub(super) fn save_listener_preferences(
    root: &Path,
    preferences: ListenerStartupPreferences,
) -> Result<()> {
    write_preference(&root.join("listener-startup.json"), &preferences)
}

pub(super) fn restart_arguments(root: &Path) -> Vec<OsString> {
    vec!["--data-root".into(), root.as_os_str().to_owned()]
}

pub(super) fn app_bundle() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let bundle = executable.ancestors().nth(3)?;
    (bundle
        .extension()
        .is_some_and(|extension| extension == "app")
        && executable.ends_with("Contents/MacOS/ParakeetLocal"))
    .then(|| bundle.to_owned())
}

enum SetupRoute {
    Prompt(Result<LibrarySchema>),
    ReviewUpgrade,
}

fn setup_route(schema: Result<LibrarySchema>, unattended: bool) -> Result<Option<SetupRoute>> {
    match (schema, unattended) {
        (Ok(LibrarySchema::Ready), _) => Ok(None),
        (Ok(LibrarySchema::NeedsMigration), true) => Ok(Some(SetupRoute::ReviewUpgrade)),
        (_, true) => anyhow::bail!("The selected login library is unavailable"),
        (schema, false) => Ok(Some(SetupRoute::Prompt(schema))),
    }
}

struct Setup {
    review: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Setup {
    fn review_upgrade(&mut self, cx: &mut gpui::Context<Self>) {
        if let Some(review) = self.review.take() {
            let _ = review.send(());
            cx.notify();
        }
    }
}

impl Render for Setup {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use crate::ui::{BACKGROUND, TEXT, body, page_title, primary};
        use gpui::prelude::*;
        let review = div().flex().flex_col().gap_3().p_5()
            .child(page_title("Library update required"))
            .child(body("Review the update to open this library. You can close this window and update later."))
            .child(primary("review-library-update", "Review Database Update")
                .self_start()
                .on_click(cx.listener(|this, _, _, cx| this.review_upgrade(cx))));
        div()
            .size_full()
            .bg(gpui::rgb(BACKGROUND))
            .text_color(gpui::rgb(TEXT))
            .when(self.review.is_some(), |view| view.child(review))
    }
}

pub(super) fn maybe_show_setup(
    root: &Path,
    bundle: PathBuf,
    runtime: Arc<Runtime>,
    schema: Result<LibrarySchema>,
    unattended: bool,
) -> Result<bool> {
    let Some(route) = setup_route(schema, unattended)? else {
        return Ok(false);
    };
    let root = root.to_owned();
    let (schema, selected, review, reviewed) = match route {
        SetupRoute::Prompt(schema) => (schema, None, None, None),
        SetupRoute::ReviewUpgrade => {
            let selected = LibraryTarget::select(&root)?;
            let (review, reviewed) = tokio::sync::oneshot::channel();
            (
                Ok(LibrarySchema::NeedsMigration),
                Some(selected),
                Some(review),
                Some(reviewed),
            )
        }
    };
    gpui_platform::application()
        .with_restart_arguments(restart_arguments(&root))
        .run(move |cx| {
            gpui_base::init(cx);
            gpui_base::Theme::global_mut(cx).appearance = gpui_base::ThemeAppearance::Dark;
            let bounds = Bounds::centered(None, size(px(520.), px(230.)), cx);
            let Ok(window) = cx.open_window(
                WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    window.set_window_title("Parakeet Local");
                    cx.new(|_| Setup { review })
                },
            ) else {
                cx.quit();
                return;
            };
            if !unattended {
                cx.activate(true);
            }
            cx.spawn(async move |cx| {
                if let Some(reviewed) = reviewed
                    && reviewed.await.is_err()
                {
                    return;
                }
                let result = setup(window.into(), &root, runtime, schema, selected, cx).await;
                if let Err(error) = result {
                    if let Ok(prompt) =
                        gpui::AnyWindowHandle::from(window).update(cx, |_, window, cx| {
                            window.prompt(
                                PromptLevel::Critical,
                                "Couldn’t open the library",
                                Some(&format!("{error:#}")),
                                &["Quit"],
                                cx,
                            )
                        })
                    {
                        let _ = prompt.await;
                    }
                } else if matches!(result, Ok(true)) {
                    cx.update(|cx: &mut App| {
                        cx.set_restart_path(bundle);
                        cx.restart();
                    });
                    return;
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
    Ok(true)
}

async fn setup(
    window: gpui::AnyWindowHandle,
    root: &Path,
    runtime: Arc<Runtime>,
    schema: Result<LibrarySchema>,
    selected: Option<LibraryTarget>,
    cx: &mut gpui::AsyncApp,
) -> Result<bool> {
    let (title, detail, action, create) = match schema? {
        LibrarySchema::Missing => (
            "Set up Parakeet Local",
            format!("Create a new local library at {}?", root.display()),
            "Set Up",
            true,
        ),
        LibrarySchema::NeedsMigration => (
            "This library needs an update",
            format!(
                "Quit any other Parakeet processes and back up {} before updating its database.",
                root.display()
            ),
            "Update Database",
            false,
        ),
        LibrarySchema::Ready => return Ok(true),
    };
    if let Some(selected) = &selected {
        selected.check()?;
    }
    let answer = window.update(cx, |_, window, cx| {
        window.prompt(
            PromptLevel::Info,
            title,
            Some(&detail),
            &[PromptButton::cancel("Quit"), PromptButton::ok(action)],
            cx,
        )
    })?;
    if answer.await != Ok(1) {
        return Ok(false);
    }
    let database = root.join("parakeet.db");
    runtime
        .spawn(async move {
            if let Some(selected) = selected {
                selected.check()?;
            }
            if create {
                parakeet_database::create_empty(&database)
                    .await
                    .map_err(anyhow::Error::from_boxed)?;
            }
            parakeet_database::migrate(&database)
                .await
                .map_err(anyhow::Error::from_boxed)
        })
        .await??;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use parakeet_application::CapabilityError;
    use std::sync::Mutex;

    struct SimulatedLogin {
        status: Mutex<LoginRegistration>,
        requests: Mutex<Vec<bool>>,
    }

    impl LoginItem for SimulatedLogin {
        fn status(&self) -> LoginRegistration {
            *self.status.lock().unwrap()
        }

        fn set_registered(&self, enabled: bool) -> Result<(), CapabilityError> {
            self.requests.lock().unwrap().push(enabled);
            *self.status.lock().unwrap() = if enabled {
                LoginRegistration::RequiresApproval
            } else {
                LoginRegistration::NotRegistered
            };
            Ok(())
        }
    }

    #[test]
    fn bundled_startup_uses_only_the_explicit_target_and_distinguishes_os_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("selected library");
        let fallback = tmp.path().join("unused");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("parakeet.db"), "identity fixture").unwrap();
        let settings_path = tmp.path().join("preferences/login.json");
        let item = Arc::new(SimulatedLogin {
            status: Mutex::new(LoginRegistration::NotRegistered),
            requests: Mutex::new(Vec::new()),
        });
        let preferences = LoginSettings::new(settings_path.clone(), item.clone());
        let resolve = || {
            resolve_root(
                [],
                Some(fallback.clone().into()),
                fallback.clone(),
                Some(&preferences),
            )
        };

        assert!(!resolve().unwrap().unattended);
        assert!(!settings_path.exists());
        assert!(!listener_preferences(&root).unwrap().should_restore());
        *item.status.lock().unwrap() = LoginRegistration::Enabled;
        assert!(
            resolve().is_err(),
            "OS launch without target must not use the fallback"
        );
        assert!(item.requests.lock().unwrap().is_empty());

        preferences.set(&root, true).unwrap();
        let snapshot = preferences.snapshot();
        assert_eq!(
            snapshot.requested_root.unwrap(),
            Some(root.canonicalize().unwrap())
        );
        assert_eq!(snapshot.registration, LoginRegistration::RequiresApproval);
        *item.status.lock().unwrap() = LoginRegistration::NotRegistered;
        assert!(
            resolve().unwrap().unattended,
            "an enabled request may still register"
        );
        let boot = resolve().unwrap();
        assert!(boot.unattended);
        assert_eq!(boot.root, root.canonicalize().unwrap());
        assert!(!listener_preferences(&root).unwrap().should_restore());

        let listener = ListenerStartupPreferences {
            restore_listener: true,
            listener_requested: true,
        };
        save_listener_preferences(&root, listener).unwrap();
        preferences.set(&root, false).unwrap();
        let snapshot = preferences.snapshot();
        assert_eq!(snapshot.requested_root.unwrap(), None);
        assert_eq!(snapshot.registration, LoginRegistration::NotRegistered);
        assert_eq!(*item.requests.lock().unwrap(), [true, false]);
        assert_eq!(listener_preferences(&root).unwrap(), listener);
        let boot = resolve().unwrap();
        assert_eq!(boot.root, root.canonicalize().unwrap());
        assert!(
            !boot.unattended,
            "confirmed opt-out restores interactive startup"
        );
        for status in [
            LoginRegistration::Enabled,
            LoginRegistration::RequiresApproval,
            LoginRegistration::Unavailable,
            LoginRegistration::Unknown,
        ] {
            *item.status.lock().unwrap() = status;
            let boot = resolve().unwrap();
            assert_eq!(boot.root, root.canonicalize().unwrap());
            assert!(boot.unattended, "uncertain deregistration: {status:?}");
        }

        let restarted = resolve_root(
            restart_arguments(&fallback),
            Some(root.clone().into()),
            root.clone(),
            Some(&preferences),
        )
        .unwrap();
        assert_eq!(restarted.root, fallback);
        assert!(!restarted.unattended);
        let moved = tmp.path().join("moved");
        fs::rename(&root, &moved).unwrap();
        assert!(resolve().is_err());
        std::os::unix::fs::symlink(&moved, &root).unwrap();
        assert!(resolve().is_err());
        fs::remove_file(&root).unwrap();
        fs::create_dir(&root).unwrap();
        fs::write(root.join("parakeet.db"), "replacement").unwrap();
        assert!(resolve().is_err());
        fs::write(&settings_path, b"corrupt preference").unwrap();
        assert!(resolve().is_err());
        assert!(!fallback.exists());
    }
    #[test]
    fn an_unattended_outdated_library_waits_for_a_review_action() {
        use gpui::TestAppContext;
        use tokio::sync::oneshot::error::TryRecvError;

        let tmp = tempfile::tempdir().unwrap();
        let database = tmp.path().join("parakeet.db");
        let runtime = Runtime::new().unwrap();
        runtime
            .block_on(parakeet_database::create_empty(&database))
            .unwrap();
        let original = fs::read(&database).unwrap();
        let probe = || {
            runtime
                .block_on(parakeet_database::library_schema(&database))
                .map_err(Into::into)
        };

        assert!(matches!(
            setup_route(probe(), true).unwrap(),
            Some(SetupRoute::ReviewUpgrade)
        ));
        assert!(matches!(
            setup_route(probe(), false).unwrap(),
            Some(SetupRoute::Prompt(Ok(LibrarySchema::NeedsMigration)))
        ));
        assert!(setup_route(Ok(LibrarySchema::Missing), true).is_err());
        assert!(setup_route(Err(anyhow::anyhow!("unreadable")), true).is_err());

        let cx = TestAppContext::single();
        let (send, mut wait) = tokio::sync::oneshot::channel();
        let review = cx.update(|cx| cx.new(|_| Setup { review: Some(send) }));
        assert_eq!(wait.try_recv(), Err(TryRecvError::Empty));
        cx.update(|cx| review.update(cx, Setup::review_upgrade));
        assert_eq!(wait.try_recv(), Ok(()));
        assert!(matches!(probe().unwrap(), LibrarySchema::NeedsMigration));
        assert_eq!(fs::read(&database).unwrap(), original);
    }
}
