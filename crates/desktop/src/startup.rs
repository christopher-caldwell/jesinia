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

pub(super) fn data_root() -> Result<PathBuf> {
    let mut arguments = std::env::args_os().skip(1);
    let root = match arguments.next().as_deref() {
        None => std::env::var_os("PARAKEET_DATA_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join("Library/Application Support/ParakeetLocal")
            }),
        Some(option) if option == "--data-root" => {
            PathBuf::from(arguments.next().context("--data-root needs a directory")?)
        }
        Some(_) => anyhow::bail!("Usage: ParakeetLocal [--data-root DIRECTORY]"),
    };
    anyhow::ensure!(
        !root.as_os_str().is_empty() && arguments.next().is_none(),
        "Usage: ParakeetLocal [--data-root DIRECTORY]"
    );
    Ok(std::path::absolute(root)?)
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

struct Setup;

impl Render for Setup {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        div()
    }
}

pub(super) fn show_setup(
    root: PathBuf,
    bundle: PathBuf,
    runtime: Arc<Runtime>,
    schema: Result<LibrarySchema>,
) {
    gpui_platform::application()
        .with_restart_arguments(restart_arguments(&root))
        .run(move |cx| {
            let bounds = Bounds::centered(None, size(px(520.), px(230.)), cx);
            let Ok(window) = cx.open_window(
                WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |window, cx| {
                    window.set_window_title("Parakeet Local");
                    cx.new(|_| Setup)
                },
            ) else {
                cx.quit();
                return;
            };
            cx.activate(true);
            cx.spawn(async move |cx| {
                let result = setup(window.into(), &root, runtime, schema, cx).await;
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
}

async fn setup(
    window: gpui::AnyWindowHandle,
    root: &Path,
    runtime: Arc<Runtime>,
    schema: Result<LibrarySchema>,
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
            if create {
                parakeet_database::create_empty(&database).await?;
            }
            parakeet_database::migrate(&database).await
        })
        .await?
        .map_err(anyhow::Error::from_boxed)?;
    Ok(true)
}
