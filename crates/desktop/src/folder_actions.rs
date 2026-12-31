//! Explicit Library folder actions. A read-only check supplies availability;
//! only clicking an action can prepare and publish the snapshot.
use super::*;
use jesinia_application::{
    recording_folder::{
        RecordingFolder, RecordingFolderService, RecordingFolderUnavailable,
        ResolveRecordingFolderError,
    },
    transcript_snapshot::{FolderTranscript, PrepareRecordingFolderService},
};
use tokio::task::AbortHandle;

#[cfg(test)]
type PlatformSpy = Box<dyn FnMut(FolderAction, PathBuf)>;
const PREPARING: &str = "Preparing recording folder…";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FolderAction {
    Reveal,
    CopyPath,
}

impl FolderAction {
    fn label(self) -> &'static str {
        match self {
            Self::Reveal => "Show in Finder",
            Self::CopyPath => "Copy Path",
        }
    }
}

pub(super) struct FolderActions {
    pub(super) folders: Arc<RecordingFolderService>,
    pub(super) prepare: PrepareRecordingFolderService,
    availability: Option<Result<RecordingFolder, Blocker>>,
    pending: Option<AbortHandle>,
    preparing: bool,
    /// Advances on reset, so an abandoned check or preparation has no effect.
    generation: u64,
    error: Option<String>,
    #[cfg(test)]
    pub(super) spy: Option<PlatformSpy>,
}

impl FolderActions {
    pub(super) fn new(
        folders: Arc<RecordingFolderService>,
        prepare: PrepareRecordingFolderService,
    ) -> Self {
        Self {
            folders,
            prepare,
            availability: None,
            pending: None,
            preparing: false,
            generation: 0,
            error: None,
            #[cfg(test)]
            spy: None,
        }
    }

    fn reset(&mut self) {
        if let Some(handle) = self.pending.take() {
            handle.abort();
        }
        self.availability = None;
        self.preparing = false;
        self.generation += 1;
    }

    pub(super) fn blocker(&self, action: FolderAction) -> Option<Blocker> {
        if action == FolderAction::Reveal && !cfg!(target_os = "macos") {
            return Some(Blocker::FinderUnavailable);
        }
        if self.preparing {
            return Some(Blocker::PreparingRecordingFolder);
        }
        match &self.availability {
            None => Some(Blocker::CheckingRecordingFolder),
            Some(Err(reason)) => Some(*reason),
            Some(Ok(_)) => None,
        }
    }

    fn perform(&mut self, action: FolderAction, path: PathBuf, cx: &mut App) {
        #[cfg(test)]
        if let Some(spy) = &mut self.spy {
            spy(action, path);
            return;
        }
        match action {
            FolderAction::Reveal => cx.reveal_path(&path),
            FolderAction::CopyPath => {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    path.to_string_lossy().into_owned(),
                ));
            }
        }
    }
}

fn unavailable(error: &ResolveRecordingFolderError) -> Blocker {
    use RecordingFolderUnavailable::*;
    match error {
        ResolveRecordingFolderError::Unavailable(reason) => match reason {
            Imported | NotACapture => Blocker::ImportedRecordingFolder,
            AudioMissing | FolderMissing => Blocker::MissingRecordingFolder,
            AudioRemoved => Blocker::RemovedRecordingFolder,
            Unidentified => Blocker::UnidentifiedRecordingFolder,
            OutsideLibrary | IdentityConflict | UnsafeFolder | UnsafeFile => {
                Blocker::UnsafeRecordingFolder
            }
            RemovalInProgress => Blocker::RecordingFolderRemoval,
            NotFound => Blocker::NoRecordingOpen,
            Changed => Blocker::RecordingFolderCheckFailed,
        },
        _ => Blocker::RecordingFolderCheckFailed,
    }
}

impl Workbench {
    pub(super) fn advance_navigation(&mut self) {
        self.clear_folder_error();
        self.folder_actions.reset();
        self.recording_menu = None;
        if self.status == PREPARING {
            self.status = "Ready".into();
        }
        self.navigation_generation += 1;
    }

    fn clear_folder_error(&mut self) {
        if let Some(error) = self.folder_actions.error.take()
            && self.last_error.as_ref() == Some(&error)
        {
            self.last_error = None;
        }
    }

    fn report_folder_error(&mut self, error: String) {
        self.status = "Recording folder action failed.".into();
        self.last_error = Some(error.clone());
        self.folder_actions.error = Some(error);
    }

    fn folder_selection_is_current(&self, navigation: u64, id: &str) -> bool {
        self.navigation_generation == navigation
            && self.reader_visible()
            && self.requested_recording.as_deref() == Some(id)
            && self
                .detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == id)
    }

    /// Follows what is on screen. A hidden reader abandons folder work, and open
    /// Actions that lost their answer to navigation check again.
    pub(super) fn sync_recording_folder(&mut self, cx: &mut Context<Self>) {
        let folder = &self.folder_actions;
        let unchecked = folder.availability.is_none() && folder.pending.is_none();
        if !self.reader_visible() {
            if !unchecked {
                self.folder_actions.reset();
                if self.status == PREPARING {
                    self.status = "Ready".into();
                }
            }
        } else if unchecked && self.transcript_review.actions_open {
            self.check_recording_folder(cx);
        }
    }

    pub(super) fn check_recording_folder(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.requested_recording.clone() else {
            return;
        };
        let navigation = self.navigation_generation;
        if self.folder_actions.pending.is_some()
            || !self.folder_selection_is_current(navigation, &id)
        {
            return;
        }
        self.folder_actions.availability = None;
        let generation = self.folder_actions.generation;
        let folders = self.folder_actions.folders.clone();
        let checked_id = id.clone();
        let task = self
            .runtime
            .spawn(async move { folders.resolve(&checked_id).await });
        self.folder_actions.pending = Some(task.abort_handle());
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.folder_actions.generation != generation
                    || !this.folder_selection_is_current(navigation, &id)
                {
                    return;
                }
                this.folder_actions.pending = None;
                this.folder_actions.availability = Some(match result {
                    Ok(Ok(folder)) if folder.folder.unrecognized_entries => {
                        Err(Blocker::UnrecognizedRecordingFolder)
                    }
                    Ok(Ok(folder)) => Ok(folder),
                    Ok(Err(error)) => Err(unavailable(&error)),
                    Err(_) => Err(Blocker::RecordingFolderCheckFailed),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn access_recording_folder(&mut self, action: FolderAction, cx: &mut Context<Self>) {
        if self.recording_folder_blocker(action).is_some() {
            return;
        }
        let Some(Ok(expected)) = self.folder_actions.availability.clone() else {
            return;
        };
        let navigation = self.navigation_generation;
        let id = expected.recording_id.clone();
        if !self.folder_selection_is_current(navigation, &id) {
            return;
        }
        let folders = self.folder_actions.folders.clone();
        let prepare = self.folder_actions.prepare.clone();
        self.clear_folder_error();
        self.folder_actions.preparing = true;
        self.status = PREPARING.into();
        let generation = self.folder_actions.generation;
        cx.notify();
        let task = self.runtime.spawn(async move {
            let checked = folders.revalidate(&expected).await?;
            if checked.folder.unrecognized_entries {
                anyhow::bail!("{}", Blocker::UnrecognizedRecordingFolder.explanation());
            }
            let prepared = prepare.prepare(&expected.recording_id).await?;
            if prepared.recording.folder.identity != expected.folder.identity {
                return Err(
                    ResolveRecordingFolderError::from(RecordingFolderUnavailable::Changed).into(),
                );
            }
            let latest = folders.revalidate(&prepared.recording).await?;
            if latest.folder.unrecognized_entries {
                anyhow::bail!("{}", Blocker::UnrecognizedRecordingFolder.explanation());
            }
            Ok::<_, anyhow::Error>((latest.folder.path, prepared.transcript))
        });
        self.folder_actions.pending = Some(task.abort_handle());
        self.pending += 1;
        self.start_heartbeat(cx);
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.pending = this.pending.saturating_sub(1);
                if this.folder_actions.generation != generation
                    || !this.folder_selection_is_current(navigation, &id)
                    || this.update_installing
                {
                    cx.notify();
                    return;
                }
                this.folder_actions.pending = None;
                this.folder_actions.preparing = false;
                if this.quit.in_progress() {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(Ok((path, transcript))) => {
                        this.folder_actions.perform(action, path, cx);
                        let outcome = match action {
                            FolderAction::Reveal => "Recording folder shown in Finder.",
                            FolderAction::CopyPath => "Recording folder path copied.",
                        };
                        let snapshot = match transcript {
                            FolderTranscript::Snapshot => " Current transcript snapshot refreshed.",
                            FolderTranscript::NoCurrent => {
                                " This recording has no Current transcript."
                            }
                            FolderTranscript::NoText => {
                                " The Current transcript has no readable text."
                            }
                        };
                        this.status = format!("{outcome}{snapshot}");
                    }
                    Ok(Err(error)) => {
                        this.report_folder_error(error.to_string());
                        this.check_recording_folder(cx);
                    }
                    Err(error) => {
                        this.report_folder_error(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn recording_folder_blocker(&self, action: FolderAction) -> Option<Blocker> {
        if self.update_installing {
            Some(Blocker::InstallingUpdate)
        } else if self.quit.in_progress() {
            Some(Blocker::Quitting)
        } else {
            self.folder_actions.blocker(action)
        }
    }

    pub(super) fn recording_folder_buttons(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        [
            ("show-recording-folder", FolderAction::Reveal),
            ("copy-recording-path", FolderAction::CopyPath),
        ].into_iter().map(|(id, action)| {
            let button = quiet(id, action.label())
                .w_full()
                .justify_start()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.transcript_review.actions_open = false;
                    this.access_recording_folder(action, cx);
                }));
            let blocker = self.recording_folder_blocker(action);
            let notice = "Refreshes a point-in-time snapshot of Current in the recording folder. Anyone with access to the folder can read it. Future folder actions can replace it, and deletion or retention can remove it.";
            let control = gated(id, button.aria_description(notice), blocker).w_full();
            let control = div().id((id, 0u32)).w_full().when(blocker.is_none(), |hint| {
                hint.tooltip(text_tooltip(notice))
            }).child(control);
            control.into_any_element()
        }).collect()
    }
}
