//! One eligibility decision per control: a `Blocker` both disables it and says why.
use super::*;
use crate::activity::MeetingStatus;
use gpui::{Anchor, Point};
use gpui_base::{ElementExt as _, Radio};
use jesinia_application::speakers::EligibilityReason;
use std::{cell::Cell, rc::Rc};

/// A real condition that makes a control unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Blocker {
    Quitting,
    InstallingUpdate,
    RecordingMeeting,
    SavingMeeting,
    NoActiveMeeting,
    SavingRecordingSettings,
    CheckingMicrophones,
    MicrophoneCheckFailed,
    NoMicrophoneFound,
    NoMicrophoneChosen,
    ChosenMicrophoneUnavailable,
    NotOnThisPlatform,
    DictationAlreadyOn,
    DictationOff,
    DictationStopping,
    RecordingShortcut,
    NoShortcut,
    ShortcutsOff,
    CheckingLoginItem,
    LoadingRecentMeetings,
    PlayingAudio,
    WorkInProgress,
    ModelNotReady,
    ProcessingRecording,
    WaitingForProcessing,
    NoAudio,
    AudioRemoved,
    AudioMissing,
    NoSpeechTiming,
    AudioNotAligned,
    NoRecordingOpen,
    NoSourceSelected,
    NothingToUndo,
    NothingToLabel,
    BatchNotWhole,
    SelectOneCluster,
    SelectTwoClusters,
    NoPreparedVoices,
    LoadingTranscript,
    SavingDecision,
    ReviewingSavedEdits,
    UnsavedEdit,
    TranscriptCheckFailed,
    NoPreview,
    PreviewUnfinished,
    PreviewIncomplete,
    PreviewStale,
    PreviewWaiting,
    NoOriginal,
    OriginalSelected,
    FirstPage,
    LastPage,
    CancellationPending,
    StorageBusy,
    VoiceClipStale,
    VoiceNotHeard,
    ExampleRecordingMissing,
    StorageNotMeasured,
    RecordingAudioBusy,
    AudioReviewOpen,
    AudioReviewBlocked,
    DeletionReviewFinishing,
    SearchPending,
    ContentSettingsBusy,
    InvalidRetentionAge,
    NoNativeMenu,
    NoReadyModel,
    AssistanceSettingsBusy,
    InvalidModelName,
    CliUnavailable,
    GeneratingHere,
    GeneratingElsewhere,
    NoTranscript,
    SavingTemplate,
    NoExpiringRules,
    MaintenancePending,
    DictationMicrophoneUnavailable,
    CheckingDictationSetup,
    CheckingRecordingFolder,
    PreparingRecordingFolder,
    ImportedRecordingFolder,
    MissingRecordingFolder,
    RemovedRecordingFolder,
    UnidentifiedRecordingFolder,
    UnsafeRecordingFolder,
    UnrecognizedRecordingFolder,
    RecordingFolderRemoval,
    RecordingFolderCheckFailed,
    FinderUnavailable,
    NotVerifiedOwned,
    NoLabelKind,
    NoLabelPerson,
    NoLabelName,
    NoLabelScope,
    NoLabelTurns,
    UnaddedExclusion,
    InvalidExclusion,
    RecognitionNeedsSpeakers,
    CheckingVoiceModel,
    VoiceModelCheckFailed,
    VoiceModelNotReady,
    IncompleteThresholds,
    SavedVoiceModelUnavailable,
    SpeakerEligibility(EligibilityReason),
    SpeakerEvidenceLoading,
    SpeakerEvidenceFailed,
}

impl Blocker {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::CheckingRecordingFolder => "Jesinia is checking this recording’s folder.",
            Self::PreparingRecordingFolder => "Jesinia is preparing this recording’s folder.",
            Self::ImportedRecordingFolder => {
                "Jesinia doesn’t own a recording folder for this source."
            }
            Self::MissingRecordingFolder => "The recording folder or its saved audio is missing.",
            Self::RemovedRecordingFolder => "The recording’s audio was removed.",
            Self::UnidentifiedRecordingFolder => {
                "The capture details are missing. Transcript deletion also removes these details."
            }
            Self::UnsafeRecordingFolder => {
                "Jesinia can’t verify that this folder and its files belong to the recording."
            }
            Self::UnrecognizedRecordingFolder => {
                "The folder contains files Jesinia can’t safely use."
            }
            Self::RecordingFolderRemoval => "Content removal is in progress for this recording.",
            Self::RecordingFolderCheckFailed => "Jesinia couldn’t check the recording folder.",
            Self::FinderUnavailable => "Finder is available only on macOS.",
            Self::NoLabelKind => "The label has no target yet.",
            Self::NoLabelPerson => "No person is chosen.",
            Self::NoLabelName => "The group has no name.",
            Self::NoLabelScope => "No turns are in scope yet.",
            Self::NoLabelTurns => "No turn is chosen.",
            Self::UnaddedExclusion => "A time is typed but not left out yet.",
            Self::InvalidExclusion => "The time to leave out isn’t complete.",
            Self::Quitting => "Jesinia is quitting.",
            Self::RecognitionNeedsSpeakers => "Speakers aren’t identified after recording.",
            Self::CheckingVoiceModel => "The voice model is being checked.",
            Self::VoiceModelCheckFailed => "Jesinia couldn’t check the voice model.",
            Self::VoiceModelNotReady => "The selected voice model isn’t downloaded and checked.",
            Self::IncompleteThresholds => "The matching thresholds are incomplete or invalid.",
            Self::SavedVoiceModelUnavailable => {
                "The voice model saved for speaker name suggestions isn’t available."
            }
            Self::InstallingUpdate => "An update is being installed.",
            Self::RecordingMeeting => "A meeting is being recorded.",
            Self::SavingMeeting => "The meeting recording is being saved.",
            Self::NoActiveMeeting => "No meeting is being recorded.",
            Self::SavingRecordingSettings => "Recording settings are being saved.",
            Self::CheckingMicrophones => "Microphones are being checked.",
            Self::MicrophoneCheckFailed => "Jesinia couldn’t check the microphones.",
            Self::NoMicrophoneFound => "No microphone was found.",
            Self::NoMicrophoneChosen => "No microphone is chosen.",
            Self::ChosenMicrophoneUnavailable => "The chosen microphone isn’t available.",
            Self::NotOnThisPlatform => "Microphone choice is only available on macOS.",
            Self::DictationAlreadyOn => "Dictation is already on.",
            Self::DictationOff => "Dictation is off.",
            Self::DictationStopping => "Dictation is stopping.",
            Self::RecordingShortcut => "A new shortcut is being recorded.",
            Self::NoShortcut => "Dictation has no shortcut.",
            Self::ShortcutsOff => "No hold shortcut is enabled. Escape alone doesn’t count.",
            Self::CheckingLoginItem => "The login setting is being checked.",
            Self::LoadingRecentMeetings => "Recent meetings are loading.",
            Self::PlayingAudio => "Audio is playing.",
            Self::WorkInProgress => "Jesinia is finishing another task.",
            Self::ModelNotReady => "This model isn’t downloaded and checked.",
            Self::ProcessingRecording => "This recording is already being processed.",
            Self::WaitingForProcessing => "This recording is waiting its turn to be transcribed.",
            Self::NoAudio => "This recording has no audio.",
            Self::AudioRemoved => "The audio was removed.",
            Self::AudioMissing => "The audio file is missing.",
            Self::NoSpeechTiming => "This text has no reliable time in the audio.",
            Self::AudioNotAligned => "The available audio isn’t lined up with this time.",
            Self::NoRecordingOpen => "No recording is open.",
            Self::NoSourceSelected => "No audio source is selected.",
            Self::NothingToUndo => "This line has no correction to undo.",
            Self::NothingToLabel => "The preview has no turn to label.",
            Self::BatchNotWhole => "This label is no longer whole.",
            Self::SelectOneCluster => "Splitting needs exactly one selected voice.",
            Self::SelectTwoClusters => "Merging needs two or more selected voices.",
            Self::NoPreparedVoices => "This analysis prepared no voice clips.",
            Self::LoadingTranscript => "The transcript is loading.",
            Self::SavingDecision => "A transcript decision is being saved.",
            Self::ReviewingSavedEdits => "Saved edits are open.",
            Self::UnsavedEdit => "An edit is still open.",
            Self::TranscriptCheckFailed => "Jesinia couldn’t check the transcript options.",
            Self::NoPreview => "There is no preview to decide on.",
            Self::PreviewUnfinished => "Part of the preview is still running or failed.",
            Self::PreviewIncomplete => "The preview doesn’t cover the whole recording.",
            Self::PreviewStale => "The transcript changed after this preview was made.",
            Self::PreviewWaiting => "A new preview is waiting for your decision.",
            Self::NoOriginal => "There is no original transcript to restore.",
            Self::OriginalSelected => "The original transcript is already in use.",
            Self::FirstPage => "This is the first page.",
            Self::LastPage => "This is the last page.",
            Self::NotVerifiedOwned => "Jesinia can delete only recordings it can verify it owns.",
            Self::CancellationPending => "Cancellation was already requested.",
            Self::StorageBusy => "Storage is finishing another action.",
            Self::VoiceClipStale => "This clip was prepared for a person who was removed.",
            Self::VoiceNotHeard => "This clip hasn’t played to the end.",
            Self::ExampleRecordingMissing => "This clip’s recording can’t be found.",
            Self::StorageNotMeasured => "Storage usage hasn’t been measured.",
            Self::RecordingAudioBusy => "This recording’s audio and text are being worked on.",
            Self::AudioReviewOpen => "An audio removal review is open.",
            Self::AudioReviewBlocked => "The blocked audio removal review is still shown.",
            Self::DeletionReviewFinishing => "The last deletion review is still finishing.",
            Self::SearchPending => "The list hasn’t caught up with the search.",
            Self::ContentSettingsBusy => "Content retention is finishing another request.",
            Self::InvalidRetentionAge => "A retention age isn’t a whole number from 1 to 3650.",
            Self::NoNativeMenu => "Jesinia can’t open this menu on this platform.",
            Self::NoReadyModel => "No dictation model is downloaded and checked.",
            Self::AssistanceSettingsBusy => "Meeting assistance is saving or testing.",
            Self::InvalidModelName => "The model name isn’t valid.",
            Self::CliUnavailable => "This provider’s command-line tool can’t be used.",
            Self::GeneratingHere => "A title or notes are being generated for this meeting.",
            Self::GeneratingElsewhere => {
                "A title or notes are being generated for another meeting."
            }
            Self::NoTranscript => "This meeting has no transcript.",
            Self::SavingTemplate => "The template is being saved.",
            Self::NoExpiringRules => "No saved rule removes anything over time.",
            Self::MaintenancePending => "Automatic retention hasn’t caught up yet.",
            Self::DictationMicrophoneUnavailable => "The chosen microphone isn’t available.",
            Self::CheckingDictationSetup => "Dictation requirements are being checked.",
            Self::SpeakerEligibility(reason) => reason.explanation(),
            Self::SpeakerEvidenceLoading => {
                "Jesinia is checking this recording’s saved voice examples."
            }
            Self::SpeakerEvidenceFailed => {
                "Jesinia couldn’t check this recording’s saved voice examples."
            }
        }
    }

    pub(super) fn remedy(self) -> &'static str {
        match self {
            Self::CheckingRecordingFolder => "Wait for the folder check to finish.",
            Self::PreparingRecordingFolder => "Wait for the snapshot to finish.",
            Self::ImportedRecordingFolder => "Use Export to save the current transcript.",
            Self::MissingRecordingFolder => {
                "Check Audio & sources and restore the files to their original location, then reopen Actions."
            }
            Self::RemovedRecordingFolder => {
                "Check Manage audio and transcript for a copy to restore."
            }
            Self::UnidentifiedRecordingFolder => {
                "Use Audio & sources to access any remaining audio."
            }
            Self::UnsafeRecordingFolder => {
                "Check the recording’s files under Audio & sources, then reopen Actions."
            }
            Self::UnrecognizedRecordingFolder => {
                "Check the folder contents or use Export. Reopen Actions to check again."
            }
            Self::RecordingFolderRemoval => {
                "Finish or resolve the removal in Manage audio and transcript, then reopen Actions."
            }
            Self::RecordingFolderCheckFailed => "Close and reopen Actions to try again.",
            Self::FinderUnavailable => "Use Copy Path to copy the recording directory.",
            Self::Quitting => "Wait for it to close, or cancel the quit prompt.",
            Self::RecognitionNeedsSpeakers => {
                "Choose Transcribe and identify speakers under After recording."
            }
            Self::CheckingVoiceModel => "Wait for the check to finish.",
            Self::VoiceModelCheckFailed => "Use Check again.",
            Self::VoiceModelNotReady => "Download or verify it under Local models.",
            Self::IncompleteThresholds => "Fix the value described above the button.",
            Self::SavedVoiceModelUnavailable => {
                "Restore it under Local models, or turn suggestions off in Recording settings."
            }
            Self::InstallingUpdate => "Wait for the update to finish.",
            Self::RecordingMeeting => "Stop and save the meeting first.",
            Self::SavingMeeting | Self::DictationStopping => "Wait for it to finish.",
            Self::NoActiveMeeting => "Start a meeting recording first.",
            Self::SavingRecordingSettings
            | Self::CheckingMicrophones
            | Self::CheckingLoginItem
            | Self::LoadingRecentMeetings
            | Self::WorkInProgress => "Try again in a moment.",
            Self::MicrophoneCheckFailed => "Choose Refresh in Settings → Recording.",
            Self::NoMicrophoneFound => "Connect a microphone, then choose Refresh.",
            Self::NoMicrophoneChosen => "Choose one in Settings → Recording.",
            Self::ChosenMicrophoneUnavailable => {
                "Connect it, or choose another in Settings → Recording."
            }
            Self::NotOnThisPlatform => "Use Jesinia on a Mac to choose a microphone.",
            Self::DictationAlreadyOn => "Turn it off before turning it on again.",
            Self::DictationOff => "Turn dictation on first.",
            Self::RecordingShortcut => "Finish or cancel it in Settings → Dictation.",
            Self::NoShortcut => "Add one in Settings → Dictation.",
            Self::ShortcutsOff => "Enable or add one in Settings → Dictation.",
            Self::PlayingAudio => "Stop playback or wait for it to end.",
            Self::ModelNotReady => "Download or check it in Settings → Local models.",
            Self::ProcessingRecording => "Wait for it to finish.",
            Self::WaitingForProcessing => "Wait for it to start and finish.",
            Self::NoAudio => "Import its audio as a new recording to use it.",
            Self::AudioRemoved => "Check Manage audio and transcript for a copy to restore.",
            Self::AudioMissing => "Relink it under File details & moved audio in Audio & sources.",
            Self::NoSpeechTiming => "Listen with Play a clip in Audio & sources.",
            Self::AudioNotAligned => "Play the source in Audio & sources.",
            Self::NoRecordingOpen => "Open one in Library.",
            Self::NoSourceSelected => "Choose one in the recording’s Audio & sources.",
            Self::NoLabelKind => "Choose Saved person or Group.",
            Self::NoLabelPerson => "Choose a saved person.",
            Self::NoLabelName => "Type a name for the group.",
            Self::NoLabelScope => "Choose Whole source or Chosen turns.",
            Self::NoLabelTurns => "Choose at least one turn.",
            Self::UnaddedExclusion => "Choose Leave out this time, or clear both fields.",
            Self::InvalidExclusion => "Enter two times as m:ss, the end after the start.",
            Self::NothingToUndo => "Correct its text or speaker first.",
            Self::NothingToLabel => "Change the turns, left-out times or voices.",
            Self::BatchNotWhole => "Newer edits are kept. Undo lines one at a time.",
            Self::SelectOneCluster => "Select one voice.",
            Self::SelectTwoClusters => "Select at least two voices.",
            Self::NoPreparedVoices => "Run a new analysis.",
            Self::LoadingTranscript => "Try again in a moment.",
            Self::SavingDecision => "Wait for it to finish.",
            Self::ReviewingSavedEdits => "Close them first.",
            Self::UnsavedEdit => "Save or cancel it first.",
            Self::TranscriptCheckFailed => "Choose Reload saved transcript under Actions.",
            Self::NoPreview => "Transcribe again to make one.",
            Self::PreviewUnfinished => "Wait for it, or discard it and transcribe again.",
            Self::PreviewIncomplete => "Discard it and transcribe the whole recording.",
            Self::PreviewStale => "Discard it and transcribe again.",
            Self::PreviewWaiting => "Accept or discard it first.",
            Self::NoOriginal => "Keep the current transcript.",
            Self::OriginalSelected => "There is nothing to restore.",
            Self::FirstPage => "Use Next to see more.",
            Self::LastPage => "Use Previous to go back.",
            Self::NotVerifiedOwned => "This one stays in your library as it is.",
            Self::CancellationPending => "Wait for processing to stop.",
            Self::StorageBusy => "Try again in a moment.",
            Self::VoiceClipStale => "Choose a suggested clip or edit the start or end time.",
            Self::VoiceNotHeard => "Play it, then save it if you heard only this person.",
            Self::ExampleRecordingMissing => "Refresh People, or remove the example.",
            Self::StorageNotMeasured => "Choose Refresh storage usage first.",
            Self::RecordingAudioBusy
            | Self::DeletionReviewFinishing
            | Self::SearchPending
            | Self::ContentSettingsBusy
            | Self::AssistanceSettingsBusy
            | Self::GeneratingHere
            | Self::GeneratingElsewhere
            | Self::SavingTemplate => "Wait for it to finish.",
            Self::NoNativeMenu => "Use Jesinia on a Mac.",
            Self::NoReadyModel => "Download or check one below.",
            Self::InvalidModelName => "Correct it, or leave it blank for the CLI default.",
            Self::CliUnavailable => "Check the connection status, or choose another provider.",
            Self::NoTranscript => "Transcribe the meeting first.",
            Self::NoExpiringRules => "Save a rule that removes content by age or after success.",
            Self::MaintenancePending | Self::CheckingDictationSetup => "Try again in a moment.",
            Self::DictationMicrophoneUnavailable => {
                "Reconnect it and choose Check again in Dictation, or choose another there."
            }
            Self::AudioReviewOpen => "Cancel it or remove the audio first.",
            Self::AudioReviewBlocked => "Choose Refresh to close it.",
            Self::InvalidRetentionAge => {
                "Check each After age rule under App defaults, Meetings and Dictation."
            }
            Self::SpeakerEligibility(_) => "",
            Self::SpeakerEvidenceLoading => "Wait for the check to finish.",
            Self::SpeakerEvidenceFailed => "Choose Check again.",
        }
    }

    pub(super) fn explanation(self) -> String {
        let remedy = self.remedy();
        if remedy.is_empty() {
            self.reason().to_owned()
        } else {
            format!("{} {remedy}", self.reason())
        }
    }
}

/// A native menu can't open without platform support, whatever else applies.
pub(super) fn menu_blocker(native: bool, other: Option<Blocker>) -> Option<Blocker> {
    if native {
        other
    } else {
        Some(Blocker::NoNativeMenu)
    }
}

/// A control that can be turned off and described.
pub(super) trait Gate: StatefulInteractiveElement + IntoElement {
    fn set_disabled(self, disabled: bool) -> Self;
}

impl Gate for Button {
    fn set_disabled(self, disabled: bool) -> Self {
        self.disabled(disabled)
    }
}

impl Gate for Radio {
    fn set_disabled(self, disabled: bool) -> Self {
        self.disabled(disabled)
    }
}

/// Disables `control` when something blocks it and explains why on hover and to
/// accessibility clients. A disabled control ignores input, so a separate layer
/// above it receives the pointer. The wrapper is present in both states, which
/// keeps the layout still when availability changes. Put sizing on the wrapper.
pub(super) fn gated(
    id: impl Into<ElementId>,
    control: impl Gate,
    blocker: Option<Blocker>,
) -> Stateful<Div> {
    gated_with_focus(id, control, blocker, None)
}

/// Focus facts for a blocked control whose reason is shown visibly on
/// keyboard focus. Bounds are recorded by the cover each frame.
pub(super) struct KeyboardReason {
    pub(super) handle: FocusHandle,
    pub(super) bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(super) focused: bool,
    pub(super) viewport: Size<Pixels>,
}

/// Like `gated`, and when `focus` is supplied the cover is a keyboard stop
/// whose focused state visibly shows the same short explanation.
pub(super) fn gated_with_focus(
    id: impl Into<ElementId>,
    control: impl Gate,
    blocker: Option<Blocker>,
    focus: Option<KeyboardReason>,
) -> Stateful<Div> {
    let id = id.into();
    let selector = id.to_string();
    let control = describe(control, blocker);
    div()
        .id(id)
        .debug_selector({
            let selector = selector.clone();
            move || selector
        })
        .relative()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .max_w_full()
        .child(control)
        .when_some(blocker, |wrapper, blocker| {
            let keyboard_selector = selector.clone();
            let explanation = blocker.explanation();
            let overlay = div()
                .id(format!("blocked:{explanation}"))
                .debug_selector(move || format!("blocked:{selector}"))
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .block_mouse_except_scroll()
                .tooltip(move |_, cx| cx.new(|_| Explanation(blocker)).into());
            let overlay = if let Some(focus) = focus {
                let KeyboardReason {
                    handle,
                    bounds,
                    focused,
                    viewport,
                } = focus;
                let paint_bounds = bounds.clone();
                let overlay = overlay
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .track_focus(&handle)
                    .tab_index(0)
                    .role(Role::Label)
                    .aria_label(explanation.clone())
                    .aria_description(explanation.clone())
                    .focus(|style| style.border_color(rgb(ACCENT)))
                    .on_prepaint(move |rect, _, _| paint_bounds.set(rect));
                if focused {
                    let (anchor, position) = reason_anchor(bounds.get(), viewport);
                    let max_width = (viewport.width - px(16.)).min(px(220.)).max(px(1.));
                    overlay.child(
                        deferred(
                            anchored()
                                .anchor(anchor)
                                .position(position)
                                .snap_to_window_with_margin(px(8.))
                                .child(
                                    content_surface()
                                        .debug_selector(move || {
                                            format!("keyboard-reason:{keyboard_selector}")
                                        })
                                        .occlude()
                                        .shadow_md()
                                        .px_2()
                                        .py_1()
                                        .max_w(max_width)
                                        .whitespace_normal()
                                        .text_color(rgb(TEXT))
                                        .text_size(px(12.))
                                        .child(explanation),
                                ),
                        )
                        .with_priority(10),
                    )
                } else {
                    overlay
                }
            } else {
                overlay
            };
            wrapper.child(
                // A changed reason is a new element, so an open tooltip never
                // keeps an old one.
                overlay,
            )
        })
}

/// Place the keyboard reason on the side with room, aligned away from the
/// nearest side edge. Anchored snapping keeps the full surface in the window.
fn reason_anchor(control: Bounds<Pixels>, viewport: Size<Pixels>) -> (Anchor, Point<Pixels>) {
    let margin = px(8.);
    let gap = px(4.);
    let preferred_height = px(160.);
    let below_space = viewport.height - margin - (control.bottom() + gap);
    let above_space = control.top() - gap - margin;
    let below = below_space >= preferred_height || below_space >= above_space;
    let align_right =
        control.left() + px(220.) > viewport.width - margin && control.right() - px(220.) >= margin;
    let x = if align_right {
        control.right()
    } else {
        control.left()
    };
    if below {
        let anchor = if align_right {
            Anchor::TopRight
        } else {
            Anchor::TopLeft
        };
        (anchor, point(x, control.bottom() + gap))
    } else {
        let anchor = if align_right {
            Anchor::BottomRight
        } else {
            Anchor::BottomLeft
        };
        (anchor, point(x, control.top() - gap))
    }
}

/// The state the control itself carries, including for accessibility clients.
fn describe<C: Gate>(control: C, blocker: Option<Blocker>) -> C {
    control
        .set_disabled(blocker.is_some())
        .when_some(blocker, |control, blocker| {
            control.aria_description(blocker.explanation())
        })
}

struct Explanation(Blocker);

impl Render for Explanation {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let blocker = self.0;
        content_surface()
            .debug_selector(move || format!("reason:{blocker:?}"))
            .shadow_md()
            .px_2()
            .py_1()
            .max_w(tooltip_max_width(window))
            .whitespace_normal()
            .text_color(rgb(TEXT))
            .text_size(px(12.))
            .child(blocker.explanation())
    }
}

impl Workbench {
    pub(super) fn shutdown_blocker(&self) -> Option<Blocker> {
        if self.update_installing {
            Some(Blocker::InstallingUpdate)
        } else if self.quit.in_progress() {
            Some(Blocker::Quitting)
        } else {
            None
        }
    }

    /// Editing waits for every other task except the idle dictation listener.
    pub(super) fn busy_blocker(&self) -> Option<Blocker> {
        self.busy().then(|| {
            if self.capture_stop.is_some() {
                Blocker::RecordingMeeting
            } else if self.playback_abort.is_some() {
                Blocker::PlayingAudio
            } else {
                Blocker::WorkInProgress
            }
        })
    }

    /// Speaker decisions may be queued while playback continues, but capture,
    /// shutdown, deletion and other active work still block the choice.
    pub(super) fn speaker_choice_blocker(&self) -> Option<Blocker> {
        if self.queue_shutdown_started || self.recording_audio.deletion_in_progress() {
            return Some(Blocker::WorkInProgress);
        }
        self.shutdown_blocker().or_else(|| {
            if self.capture_stop.is_some() {
                Some(Blocker::RecordingMeeting)
            } else if self.pending
                > usize::from(self.dictation_stop.is_some())
                    + usize::from(self.playback_abort.is_some())
            {
                Some(Blocker::WorkInProgress)
            } else {
                None
            }
        })
    }

    /// Recording settings are fixed for the length of a meeting.
    pub(super) fn recording_settings_blocker(&self) -> Option<Blocker> {
        if self.capture_stop.is_some() {
            Some(match self.meeting_status() {
                MeetingStatus::Saving => Blocker::SavingMeeting,
                _ => Blocker::RecordingMeeting,
            })
        } else if self.capture_setup.saving {
            Some(Blocker::SavingRecordingSettings)
        } else {
            None
        }
    }

    pub(super) fn microphone_refresh_blocker(&self) -> Option<Blocker> {
        if self.capture_stop.is_some() {
            self.recording_settings_blocker()
        } else {
            self.capture_setup
                .refreshing_inputs
                .then_some(Blocker::CheckingMicrophones)
        }
    }

    /// A backup can be cleared without any connected input.
    pub(super) fn backup_microphone_blocker(&self) -> Option<Blocker> {
        if !cfg!(target_os = "macos") {
            return Some(Blocker::NotOnThisPlatform);
        }
        self.recording_settings_blocker()
            .or_else(|| self.microphone_refresh_blocker())
    }

    pub(super) fn microphone_blocker(&self) -> Option<Blocker> {
        self.backup_microphone_blocker().or_else(|| {
            // The menu lists only inputs with an identifier.
            self.devices["devices"]
                .as_array()
                .is_none_or(|devices| !devices.iter().any(|device| device["uid"].is_string()))
                .then(|| {
                    if self.capture_setup.input_error.is_some() {
                        Blocker::MicrophoneCheckFailed
                    } else {
                        Blocker::NoMicrophoneFound
                    }
                })
        })
    }

    pub(super) fn meeting_start_blocker(&self) -> Option<Blocker> {
        if let Some(blocker) = self
            .shutdown_blocker()
            .or_else(|| self.recording_settings_blocker())
        {
            return Some(blocker);
        }
        if self
            .audio_preferences
            .meeting_audio_sources
            .includes_microphone()
            && self.capture_setup.refreshing_inputs
        {
            return Some(Blocker::CheckingMicrophones);
        }
        (!self.meeting_input_available())
            .then(|| self.missing_microphone())
            .or_else(|| self.saved_recognition_blocker())
    }

    fn missing_microphone(&self) -> Blocker {
        if self.capture_setup.input_error.is_some() {
            Blocker::MicrophoneCheckFailed
        } else if self.devices["devices"]
            .as_array()
            .is_some_and(Vec::is_empty)
        {
            Blocker::NoMicrophoneFound
        } else if self.audio_preferences.microphone_uid.is_none()
            && self
                .audio_preferences
                .meeting_backup_microphone_uid
                .is_none()
        {
            Blocker::NoMicrophoneChosen
        } else {
            Blocker::ChosenMicrophoneUnavailable
        }
    }

    pub(super) fn meeting_stop_blocker(&self) -> Option<Blocker> {
        let Some(stop) = &self.capture_stop else {
            return Some(Blocker::NoActiveMeeting);
        };
        (self.meeting_status() == MeetingStatus::Saving || stop.load(Ordering::SeqCst))
            .then_some(Blocker::SavingMeeting)
    }

    pub(super) fn dictation_enable_blocker(&self) -> Option<Blocker> {
        // Permissions don't block: enabling is how macOS learns of the app.
        self.dictation_start_blocker()
            .or_else(|| self.dictation_microphone_blocker())
            .or_else(|| self.dictation_model_blocker())
    }

    /// What stops a listener regardless of the microphone and model, which a
    /// restore at startup checks natively instead.
    pub(super) fn dictation_start_blocker(&self) -> Option<Blocker> {
        if let Some(stop) = &self.dictation_stop {
            return Some(if stop.load(Ordering::SeqCst) {
                Blocker::DictationStopping
            } else {
                Blocker::DictationAlreadyOn
            });
        }
        if let Some(blocker) = self.shutdown_blocker() {
            return Some(blocker);
        }
        if self.recording_shortcut.is_some() {
            return Some(Blocker::RecordingShortcut);
        }
        self.dictation_shortcut_blocker()
    }

    pub(super) fn dictation_disable_blocker(&self) -> Option<Blocker> {
        if self.quit.draining() {
            return Some(Blocker::Quitting);
        }
        match &self.dictation_stop {
            None => Some(Blocker::DictationOff),
            Some(stop) => stop
                .load(Ordering::SeqCst)
                .then_some(Blocker::DictationStopping),
        }
    }

    /// The cases where conversation playback is already known to be refused.
    /// Damaged files and unknown durations are only found on playing.
    pub(super) fn conversation_blocker(detail: &reader::Document) -> Option<Blocker> {
        if detail
            .tracks
            .iter()
            .any(|track| track.intentional_removal_plan_id().is_some())
        {
            Some(Blocker::AudioRemoved)
        } else {
            (!detail
                .tracks
                .iter()
                .any(|track| track.available && !track.path.is_empty()))
            .then_some(Blocker::AudioMissing)
        }
    }

    /// Why this source can't be read, when it can't.
    pub(super) fn source_blocker(track: &AudioTrack) -> Option<Blocker> {
        (!track.available).then(|| {
            if track.intentional_removal_plan_id().is_some() {
                Blocker::AudioRemoved
            } else {
                Blocker::AudioMissing
            }
        })
    }

    /// Why one segment cannot play its exact original-source interval. Audio
    /// comes before timing, as for a reader line.
    pub(super) fn segment_playback_blocker(
        detail: &reader::Document,
        segment: &TranscriptSegment,
    ) -> Option<Blocker> {
        if segment.recording_id != detail.recording.id {
            return Some(Blocker::NoAudio);
        }
        let Some(track) = detail.tracks.iter().find(|track| {
            track.recording_id == detail.recording.id
                && segment.track_id.as_ref() == Some(&track.id)
        }) else {
            return Some(Blocker::NoAudio);
        };
        if track.kind == TrackKind::Playback {
            return Some(Blocker::NoAudio);
        }
        if track.intentional_removal_plan_id().is_some() {
            return Some(Blocker::AudioRemoved);
        }
        if !track.available || track.path.is_empty() {
            return Some(Blocker::AudioMissing);
        }
        match jesinia_application::segment_source_bounds(segment, track) {
            Ok(_) => None,
            Err(_) => {
                let recording_clock =
                    jesinia_application::playback::recording_interval(segment).is_some();
                if recording_clock && track.meeting_offset_ms().is_none() {
                    Some(Blocker::AudioNotAligned)
                } else {
                    Some(Blocker::NoSpeechTiming)
                }
            }
        }
    }

    /// Why one turn can't be heard from its own source, which is how source
    /// labeling plays it. Audio comes before timing, as for a reader line.
    pub(super) fn source_turn_blocker(detail: &reader::Document, index: usize) -> Option<Blocker> {
        let Some(segment) = detail.segments.get(index) else {
            return Some(Blocker::NoAudio);
        };
        Self::segment_playback_blocker(detail, segment)
    }

    /// Explains a line whose speech can't be played. Missing audio comes before
    /// missing timing, since nothing can be heard without it.
    pub(super) fn unplayable_speech(
        detail: &reader::Document,
        segment: &TranscriptSegment,
        source_local: bool,
    ) -> Blocker {
        if detail.tracks.is_empty() {
            return Blocker::NoAudio;
        }
        if !detail.tracks.iter().any(|track| track.available) {
            return if detail
                .tracks
                .iter()
                .all(|track| track.intentional_removal_plan_id().is_some())
            {
                Blocker::AudioRemoved
            } else {
                Blocker::AudioMissing
            };
        }
        if source_local {
            return detail
                .tracks
                .iter()
                .find(|track| segment.track_id.as_ref() == Some(&track.id))
                .and_then(Self::source_blocker)
                .unwrap_or(Blocker::NoSpeechTiming);
        }
        if jesinia_application::playback::recording_interval(segment).is_some() {
            Blocker::AudioNotAligned
        } else {
            Blocker::NoSpeechTiming
        }
    }

    pub(super) fn login_blocker(&self) -> Option<Blocker> {
        self.shutdown_blocker().or_else(|| {
            self.login_update_pending
                .then_some(Blocker::CheckingLoginItem)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Blocker, describe, gated};
    use crate::ui::button;
    use gpui::{
        Bounds, Context, Element as _, IntoElement, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
        Pixels, Point, Render, RenderOnce as _, Role, TestAppContext, VisualTestContext, Window,
        accesskit, canvas, div, point, prelude::*, px,
    };
    use std::{cell::Cell, rc::Rc, sync::Mutex, time::Duration};

    #[derive(Default)]
    struct Harness {
        blocker: Option<Blocker>,
        clicks: Rc<Cell<usize>>,
        parent_clicks: Rc<Cell<usize>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            let parent_clicks = self.parent_clicks.clone();
            div()
                .id("parent")
                .tab_group()
                .size_full()
                .p_4()
                .flex()
                .flex_col()
                .items_start()
                .on_click(move |_, _, _| parent_clicks.set(parent_clicks.get() + 1))
                .child(gated(
                    "action",
                    button("action", "Record").on_click(move |_, _, cx| {
                        clicks.set(clicks.get() + 1);
                        cx.stop_propagation();
                    }),
                    self.blocker,
                ))
                .child(div().debug_selector(|| "below".into()).child("Below"))
        }
    }

    fn bounds(visual: &mut VisualTestContext, selector: &'static str) -> Option<Bounds<Pixels>> {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.debug_bounds(selector)
    }

    fn hover(visual: &mut VisualTestContext, position: Point<Pixels>) {
        visual.simulate_mouse_move(position, None, Modifiers::none());
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn keys(visual: &mut VisualTestContext) {
        visual.update(|window, cx| {
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        for key in ["enter", "space"] {
            let keystroke = Keystroke::parse(key).unwrap();
            visual.simulate_event(KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            });
            visual.simulate_event(KeyUpEvent { keystroke });
        }
    }

    #[gpui::test]
    fn a_blocked_control_explains_itself_on_hover_and_ignores_input(cx: &mut TestAppContext) {
        let harness = Harness::default();
        let (clicks, parent_clicks) = (harness.clicks.clone(), harness.parent_clicks.clone());
        let (view, visual) = cx.add_window_view(|_, _| harness);
        let set = |visual: &mut VisualTestContext, blocker| {
            visual.update(|_, cx| {
                view.update(cx, |view, cx| {
                    view.blocker = blocker;
                    cx.notify();
                })
            })
        };

        let enabled = bounds(visual, "action").unwrap();
        let below = bounds(visual, "below").unwrap();
        assert!(bounds(visual, "blocked:action").is_none());
        hover(visual, enabled.center());
        assert!(bounds(visual, "reason:NoShortcut").is_none());

        set(visual, Some(Blocker::NoShortcut));
        assert_eq!(
            bounds(visual, "action").unwrap(),
            enabled,
            "no layout shift"
        );
        assert_eq!(bounds(visual, "below").unwrap(), below, "no layout shift");
        assert_eq!(bounds(visual, "blocked:action").unwrap(), enabled);
        hover(visual, point(px(300.), px(300.)));
        hover(visual, enabled.center());
        assert!(bounds(visual, "reason:NoShortcut").is_some());

        visual.simulate_click(enabled.center(), Modifiers::none());
        keys(visual);
        assert_eq!(clicks.get(), 0);
        assert_eq!(parent_clicks.get(), 0, "the click must not fall through");

        // An open tooltip never outlives the reason it gave.
        hover(visual, point(px(300.), px(300.)));
        hover(visual, enabled.center());
        set(visual, Some(Blocker::RecordingShortcut));
        assert!(bounds(visual, "reason:NoShortcut").is_none());
        hover(visual, enabled.center() + point(px(1.), px(0.)));
        assert!(bounds(visual, "reason:RecordingShortcut").is_some());

        set(visual, None);
        assert!(bounds(visual, "reason:RecordingShortcut").is_none());
        assert!(bounds(visual, "blocked:action").is_none());
        visual.simulate_click(enabled.center(), Modifiers::none());
        assert_eq!(clicks.get(), 1);
        keys(visual);
        assert_eq!(clicks.get(), 3);
    }

    #[gpui::test]
    fn accessibility_clients_get_the_reason_and_the_disabled_state(cx: &mut TestAppContext) {
        type Captured = std::sync::Arc<Mutex<Vec<accesskit::Node>>>;
        struct Probe(Captured);
        impl Render for Probe {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let captured = self.0.clone();
                canvas(
                    move |_, window, cx| {
                        *captured.lock().unwrap() = [None, Some(Blocker::NoShortcut)]
                            .map(|blocker| {
                                let mut node = accesskit::Node::new(Role::Button);
                                describe(button("probe", "Record"), blocker)
                                    .render(window, cx)
                                    .into_element()
                                    .write_a11y_info(&mut node);
                                node
                            })
                            .into();
                    },
                    |_, _, _, _| {},
                )
            }
        }

        let captured = Captured::default();
        let result = captured.clone();
        let (_, visual) = cx.add_window_view(move |_, _| Probe(captured));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let nodes = result.lock().unwrap();
        assert!(!nodes[0].is_disabled());
        assert_eq!(nodes[0].description(), None);
        assert!(nodes[1].is_disabled());
        assert_eq!(nodes[1].label(), Some("Record"));
        assert_eq!(
            nodes[1].description(),
            Some("Dictation has no shortcut. Add one in Settings → Dictation.")
        );
    }

    #[test]
    fn a_picker_without_a_native_menu_says_so_first() {
        let busy = Some(Blocker::WorkInProgress);
        assert_eq!(super::menu_blocker(true, None), None);
        assert_eq!(super::menu_blocker(true, busy), busy);
        assert_eq!(
            super::menu_blocker(false, busy),
            Some(Blocker::NoNativeMenu)
        );
    }

    #[test]
    fn every_blocker_gives_a_reason_and_a_remedy() {
        use Blocker::*;
        for blocker in [
            Quitting,
            InstallingUpdate,
            RecordingMeeting,
            SavingMeeting,
            NoActiveMeeting,
            SavingRecordingSettings,
            CheckingMicrophones,
            MicrophoneCheckFailed,
            NoMicrophoneFound,
            NoMicrophoneChosen,
            ChosenMicrophoneUnavailable,
            NotOnThisPlatform,
            DictationAlreadyOn,
            DictationOff,
            DictationStopping,
            RecordingShortcut,
            NoShortcut,
            ShortcutsOff,
            CheckingLoginItem,
            LoadingRecentMeetings,
            PlayingAudio,
            WorkInProgress,
            ModelNotReady,
            ProcessingRecording,
            WaitingForProcessing,
            NoAudio,
            AudioRemoved,
            AudioMissing,
            NoSpeechTiming,
            AudioNotAligned,
            NoRecordingOpen,
            NoSourceSelected,
            NothingToUndo,
            NothingToLabel,
            BatchNotWhole,
            SelectOneCluster,
            SelectTwoClusters,
            NoPreparedVoices,
            LoadingTranscript,
            SavingDecision,
            ReviewingSavedEdits,
            UnsavedEdit,
            TranscriptCheckFailed,
            NoPreview,
            PreviewUnfinished,
            PreviewIncomplete,
            PreviewStale,
            PreviewWaiting,
            NoOriginal,
            OriginalSelected,
            FirstPage,
            LastPage,
            CancellationPending,
            StorageBusy,
            VoiceClipStale,
            VoiceNotHeard,
            ExampleRecordingMissing,
            StorageNotMeasured,
            RecordingAudioBusy,
            AudioReviewOpen,
            AudioReviewBlocked,
            DeletionReviewFinishing,
            SearchPending,
            ContentSettingsBusy,
            InvalidRetentionAge,
            NoNativeMenu,
            NoReadyModel,
            AssistanceSettingsBusy,
            InvalidModelName,
            CliUnavailable,
            GeneratingHere,
            GeneratingElsewhere,
            NoTranscript,
            SavingTemplate,
            NoExpiringRules,
            MaintenancePending,
            DictationMicrophoneUnavailable,
            CheckingDictationSetup,
            CheckingRecordingFolder,
            PreparingRecordingFolder,
            ImportedRecordingFolder,
            MissingRecordingFolder,
            RemovedRecordingFolder,
            UnidentifiedRecordingFolder,
            UnsafeRecordingFolder,
            UnrecognizedRecordingFolder,
            RecordingFolderRemoval,
            RecordingFolderCheckFailed,
            FinderUnavailable,
            NotVerifiedOwned,
            NoLabelKind,
            NoLabelPerson,
            NoLabelName,
            NoLabelScope,
            NoLabelTurns,
            UnaddedExclusion,
            InvalidExclusion,
            RecognitionNeedsSpeakers,
            CheckingVoiceModel,
            VoiceModelCheckFailed,
            VoiceModelNotReady,
            IncompleteThresholds,
            SavedVoiceModelUnavailable,
        ] {
            assert!(blocker.reason().ends_with('.'), "{blocker:?}");
            assert!(blocker.remedy().ends_with('.'), "{blocker:?}");
        }
    }
}
