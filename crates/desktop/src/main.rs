mod activity;
mod analysis;
mod availability;
mod batch_naming;
mod bulk_deletion;
mod capture_recovery;
mod capture_view;
mod clock;
mod conversation;
mod dictation_setup;
mod dictation_view;
mod display;
mod example_jump;
mod folder_actions;
mod job_control;
mod library;
mod lifecycle;
mod local_models;
mod me_view;
mod meeting_assistance;
mod meeting_processing;
mod naming;
#[cfg(target_os = "macos")]
mod native_lifecycle;
#[cfg(target_os = "macos")]
mod native_popup;
#[cfg(feature = "performance")]
mod performance;
mod processing_activity;
mod reader;
mod recognition_restart;
mod recognition_view;
mod recording_audio;
mod recording_menu;
mod rematch_view;
mod retained_edits;
mod segment_playback;
mod selection;
mod settings_view;
mod shell;
mod source_label_history;
mod source_label_view;
mod speaker_eligibility;
mod speaker_queue;
mod speaker_queue_view;
mod speaker_review;
mod speaker_view;
mod startup;
mod storage;
mod suggestion_summary;
mod transcript_cleanup_view;
mod transcript_review;
mod ui;
#[cfg(target_os = "macos")]
mod updates;
mod voice_examples;
mod voice_sample_view;
use availability::{Blocker, gated};
use capture_recovery::DictationCaptureEvent;
use gpui::{div, prelude::*, px, rgb, size, *};
use gpui_base::Button;
use gpui_base::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_base::slider::{SliderEvent, SliderState};
use jesinia_application::meeting::{SavedMeeting, worker::MeetingProcessingWorker};
use jesinia_application::{capture::*, dictation::*, processing::*, settings::*, speakers::*, *};
use jesinia_database::SqliteStore;
use jesinia_domain::*;
use jesinia_infrastructure::native::{CaptureDiscoveryPriority, MeetingCaptureProgress};
use jesinia_infrastructure::{
    artifacts::MacParakeetArtifacts, audio::LocalPlayback, executables::native_helper,
    models::ModelFiles, speech::LocalSpeech, transformation::AuthorizedDictation,
};
use jesinia_presentation::people::VoiceEvidence;
use lifecycle::{AppEvent, Control, Desktop, QuitFlow};
use settings_view::SettingsTab;
use std::{
    future::Future,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;
use ui::*;

#[derive(Clone, Copy, PartialEq)]
enum Area {
    Library,
    Speakers,
    Dictation,
    Capture,
    Jobs,
    Settings(SettingsTab),
}
#[derive(Clone, Copy, PartialEq)]
enum SpeakerMode {
    Profiles,
    Clusters,
    Comparisons,
}
enum Update {
    ConversationFinished(jesinia_application::playback::PlaybackProgress),
    RecordingAudio(Box<recording_audio::Change>),
    BulkDeletion(Box<bulk_deletion::Change>),
    Assistance(Box<meeting_assistance::Change>),
    Preferences(ModelSelection, Vec<ModelInfo>),
    Clusters(jesinia_application::cluster_edits::ClusterReview),
    CopyText(String),
    /// The request generation, its search and the rows.
    LibrarySearch(u64, String, Result<Vec<Recording>, ListRecordingsError>),
    TitleSaved(reader::Document),
    Imported(ImportReport, Option<String>),
    Transcribed(String, Result<bool, String>, Option<Vec<ModelInfo>>),
    SourceProcessingSettled(String, anyhow::Result<()>),
    Detail(reader::Document),
    OpenDetail(u64, Result<reader::Document, ShowRecordingError>),
    /// The request generation, so an older list cannot replace a newer one.
    Profiles(u64, Vec<SpeakerProfile>),
    /// The list after adding, renaming or deleting, and the person just added.
    PeopleChanged(Option<String>, Vec<SpeakerProfile>),
    Examples(u64, String, voice_examples::VoiceExamples),
    ExamplesChanged(String),
    TurnNamed(Box<naming::NamedTurn>),
    BatchNamed(Box<batch_naming::FinishedBatch>),
    /// Recording, segment, the saved decision and what teaching came to.
    TeachingRetried(String, String, String, TeachingOutcome),
    ExampleCounts(u64, Result<Vec<VoiceExampleCount>, String>),
    Me(u64, Result<Option<String>, String>),
    MeChanged,
    /// A live suggestion was rejected or restored: the navigation it began in,
    /// the segment and the recording read afterwards.
    RematchDecided(u64, String, Result<reader::Document, String>),
    ExampleTranscript(
        Box<example_jump::JumpRequest>,
        Result<reader::Document, ShowRecordingError>,
    ),
    Candidates(String, Vec<EnrollmentCandidate>),
    SpeakerAssigned(u64, reader::Document),
    SegmentSaved(String),
    SegmentPlayed(String, String),
    Models(Vec<ModelInfo>),
    DictationStopped(Result<(), String>),
    LoginChanged(startup::LoginSnapshot, Result<(), String>),
    Dictations(Vec<DictationReceipt>),
    Message(String),
    Jobs(Vec<ProcessingRun>),
    StoragePreview(
        Result<
            (
                Arc<jesinia_application::storage::RetentionPreview>,
                Vec<jesinia_application::cleanup::CleanupReview>,
            ),
            String,
        >,
    ),
    CleanupReviews(
        Result<
            (
                Vec<jesinia_application::cleanup::CleanupReview>,
                Option<jesinia_application::cleanup::CleanupReview>,
            ),
            String,
        >,
    ),
    StoragePolicySaved(Result<jesinia_application::storage::RetentionPolicySnapshot, String>),
    Recovered(
        jesinia_application::jobs::ProcessingRecoveryReport,
        Vec<ProcessingRun>,
    ),
    Suggestions(
        suggestion_summary::RequestToken,
        anyhow::Result<Vec<SpeakerSuggestion>>,
    ),
    /// The flag says whether the task saved something.
    SuggestionReview(
        suggestion_summary::RequestToken,
        bool,
        anyhow::Result<Box<SpeakerSuggestionReview>>,
    ),
    SourceLabel(Box<source_label_view::Change>),
    SourceLabelSaved(Box<source_label_view::Outcome>),
    SourceLabelHistory(Box<source_label_history::Change>),
    VoiceSamples(Box<voice_sample_view::Change>),
    RewriteSaved(Vec<PromptProfile>),
    Settings(Vec<gestures::Shortcut>, Vec<PromptProfile>),
    Cleanup(Box<transcript_cleanup_view::Change>),
    Devices(Result<serde_json::Value, String>),
    DictationRequirements {
        devices: Result<serde_json::Value, String>,
        permissions: Result<serde_json::Value, String>,
    },
    RecentMeetings(Result<Vec<Recording>, String>),
    AudioPreferencesSaved(Result<AudioPreferences, (String, Option<AudioPreferences>)>),
    /// Nothing was started: the saved settings differ from those on screen.
    RecordingSettingsChanged(Box<AudioPreferences>),
    RecognitionStatus(Result<Box<jesinia_application::settings::MeetingRecognitionStatus>, String>),
    Decision(
        suggestion_summary::RequestToken,
        String,
        suggestion_summary::Decided,
    ),
    RestartOffer(
        u64,
        Result<Option<jesinia_application::meeting::RecognitionRestartOffer>, String>,
    ),
    RecognitionRestarted(
        jesinia_application::meeting::RecognitionRestartOffer,
        Result<(), String>,
        Result<reader::Document, String>,
    ),
    SuggestionSummary(u64, Result<suggestion_summary::Summary, String>),
    RecognitionSaved(Result<AudioPreferences, (String, Option<AudioPreferences>)>),
    Captured(Result<SavedMeeting, String>, u64),
    MeetingReminderChanged(String),
    MeetingFinalized(Result<reader::Document, String>, Option<String>),
    ResumeMeeting(String, Option<Vec<ModelInfo>>),
}
const SETTINGS_CHANGED: &str =
    "Recording settings changed since they were shown. Check them and start again.";
struct Workbench {
    #[cfg(feature = "performance")]
    performance: Option<performance::Recorder>,
    runtime: Arc<Runtime>,
    library: Arc<LibraryService>,
    folder_actions: folder_actions::FolderActions,
    legacy_import: Arc<LegacyImportService>,
    locations: Arc<jesinia_application::audio_locations::AudioLocationService>,
    relink_path: Entity<InputState>,
    clusters: Arc<jesinia_application::cluster_edits::ClusterEditingService>,
    cluster_review: Option<jesinia_application::cluster_edits::ClusterReview>,
    selected_clusters: Vec<String>,
    split_at: Entity<InputState>,
    media: Arc<MediaTranscriptionService>,
    speakers: Arc<SpeakerService>,
    rematch_service: RematchService,
    rematch_history_service: RematchHistoryService,
    rematch_review_service: RematchReviewService,
    rematch_confirm_service: RematchConfirmService,
    rematch: rematch_view::Rematch,
    speaker_queue: speaker_queue::SpeakerQueueController,
    speaker_queue_view: speaker_queue_view::View,
    speaker_queue_enqueues: std::collections::HashMap<String, usize>,
    #[cfg(test)]
    speaker_queue_enqueue_hold: Option<Arc<tokio::sync::Semaphore>>,
    queue_shutdown_started: bool,
    queue_shutdown_complete: bool,
    models: Arc<ModelService>,
    processing: Arc<ProcessingService>,
    analysis: Arc<jesinia_application::analysis::MeetingAnalysisService>,
    recovery: Arc<jesinia_application::jobs::ProcessingRecoveryService>,
    pending_jobs: Vec<ProcessingRun>,
    window_processing: Vec<processing_activity::WindowProcessing>,
    window_processing_token: u64,
    capture_recovery: capture_recovery::CaptureRecoveryView,
    storage: Arc<jesinia_application::storage::StorageService>,
    content_storage: storage::ContentStorage,
    recording_audio: recording_audio::View,
    recording_menu: Option<recording_menu::Menu>,
    selection: selection::Selection,
    bulk_deletion: bulk_deletion::View,
    source_label: source_label_view::View,
    source_label_history: source_label_history::View,
    voice_samples: voice_sample_view::View,
    cleanup: Arc<jesinia_application::cleanup::CleanupService<SqliteStore, SqliteStore>>,
    cleanup_reviews: Vec<jesinia_application::cleanup::CleanupReview>,
    cleanup_selected: Option<jesinia_application::cleanup::CleanupReview>,
    storage_preview: Option<Arc<jesinia_application::storage::RetentionPreview>>,
    storage_policy: Option<jesinia_application::storage::RetentionPolicySnapshot>,
    storage_days: Entity<InputState>,
    storage_busy: bool,
    storage_show_warnings: bool,
    job_control: Arc<jesinia_application::processing_control::ProcessingControlService>,
    job_monitor_running: bool,
    suggestions: Vec<SpeakerSuggestion>,
    suggestion_review: Option<SpeakerSuggestionReview>,
    suggestion_summary: suggestion_summary::View,
    recognition_restart: recognition_restart::View,
    match_score: Entity<InputState>,
    match_margin: Entity<InputState>,
    match_examples: Entity<InputState>,
    settings: Arc<SettingsService>,
    playback: Arc<PlaybackService>,
    conversation: conversation::View,
    capture: Arc<CaptureService>,
    meeting: Arc<jesinia_application::meeting::MeetingService>,
    assistance: meeting_assistance::MeetingAssistanceView,
    transcript_cleanup: transcript_cleanup_view::View,
    transcript_review: transcript_review::TranscriptReview,
    meeting_work: meeting_processing::MeetingWork,
    meeting_plans: Vec<(Recording, jesinia_application::meeting::MeetingFinalization)>,
    audio_inspection: Arc<AudioInspectionService>,
    audio_settings: Arc<AudioSettingsService>,
    recognition: recognition_view::View,
    dictation_listener: Arc<DictationListener>,
    startup_root: PathBuf,
    listener_preferences: jesinia_application::settings::ListenerStartupPreferences,
    login_settings: Option<startup::LoginSettings>,
    login_snapshot: Option<startup::LoginSnapshot>,
    login_update_pending: bool,
    dictation_history: Arc<DictationHistoryService>,
    insertion_recovery: Arc<InsertionRecoveryService>,
    dictations: Vec<DictationReceipt>,
    dictation_search: Entity<InputState>,
    history_limit: usize,
    capture_stop: Option<Arc<AtomicBool>>,
    meeting_progress: Option<MeetingCaptureProgress>,
    model_selection: Option<ModelSelection>,
    expanded_models: std::collections::HashSet<String>,
    dictation_stop: Option<Arc<AtomicBool>>,
    dictation_shutdown: Arc<AtomicBool>,
    quit: QuitFlow,
    dictation_overlay: Option<WindowHandle<DictationOverlay>>,
    feedback: Feedback,
    dictation_state: Arc<Mutex<serde_json::Value>>,
    dictation_busy: BusyNotice,
    devices: serde_json::Value,
    dictation_setup: dictation_setup::DictationSetup,
    capture_setup: capture_view::CaptureSetup,
    audio_preferences: AudioPreferences,
    focus: FocusHandle,
    main_window: AnyWindowHandle,
    heartbeat_last: Instant,
    heartbeat_max_ms: f64,
    heartbeat_running: bool,
    heartbeat_ticks: u64,
    metrics_path: Option<PathBuf>,
    area: Area,
    speaker_mode: SpeakerMode,
    library_filter: library::LibraryFilter,
    recording_tab: library::RecordingTab,
    editing_title: bool,
    /// Keyboard focus returns to Rename when a title edit ends.
    rename_focus: FocusHandle,
    person_rename_focus: FocusHandle,
    editing_segment: Option<String>,
    transcript_find: Entity<InputState>,
    transcript_query: String,
    reader_list: ListState,
    transcript_mode: reader::TranscriptMode,
    paragraph_list: ListState,
    speaker_review: speaker_review::SpeakerReview,
    paragraph_matches: std::rc::Rc<Vec<usize>>,
    reader_editor_focus: FocusHandle,
    editor_focus: std::cell::RefCell<std::collections::HashMap<String, FocusHandle>>,
    editor_scroll_request: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    /// Transcript rows constructed, for virtualization checks.
    #[cfg(test)]
    rows_built: std::cell::Cell<usize>,
    reader_matches: std::rc::Rc<Vec<usize>>,
    search_generation: u64,
    /// The search whose rows `records` holds.
    listed_query: String,
    show_media_import: bool,
    show_import_path: bool,
    show_status_details: bool,
    last_error: Option<String>,
    /// Recovery text and the one error it belongs to. See `report_failure`.
    failure_recovery: Option<(String, String)>,
    confirm_action: Option<shell::ConfirmAction>,
    show_location_tools: bool,
    show_run_history: bool,
    show_timing_details: bool,
    /// The one segment whose speaker evidence is disclosed.
    speaker_details: Option<String>,
    naming: naming::Naming,
    batch_naming: batch_naming::BatchNaming,
    speaker_eligibility: speaker_eligibility::Evidence,
    eligibility_focus: speaker_eligibility::FocusState,
    records: Vec<Recording>,
    detail: Option<reader::Document>,
    profiles: Vec<SpeakerProfile>,
    examples: Vec<VoiceExampleSummary>,
    candidates: Vec<EnrollmentCandidate>,
    recording_shortcut: Option<Instant>,
    model_list: Vec<ModelInfo>,
    shortcuts: Vec<gestures::Shortcut>,
    prompts: Vec<PromptProfile>,
    selected_track: Option<String>,
    selected_profile: Option<String>,
    /// Compare voices only assigns someone the user picked, never a default.
    replacement_profile: Option<String>,
    profiles_generation: u64,
    examples_generation: u64,
    /// The entered clip was prepared for someone who has since been removed.
    voice_clip_stale: bool,
    example_recordings: std::collections::HashMap<String, Recording>,
    /// Example counts per person, absent until loaded. No entry means none.
    voice_counts: Option<std::collections::HashMap<String, VoiceExampleCount>>,
    counts_generation: u64,
    /// The person marked as Me. `None` until it has been read.
    me: Option<Option<String>>,
    me_generation: u64,
    /// Recording groups the user opened or closed for the selected person.
    example_groups: std::collections::HashMap<String, bool>,
    show_example_details: bool,
    person_filter: Entity<InputState>,
    example_jump_generation: u64,
    /// Why one example's line couldn't be shown, under that example.
    example_jump_note: Option<(String, String)>,
    /// The line an example led to, marked until the reader moves on.
    revealed_segment: Option<String>,
    #[cfg(test)]
    test_plays: Vec<PlayAudioInput>,
    #[cfg(test)]
    test_cluster_edits: Vec<jesinia_application::cluster_edits::ClusterEdit>,
    /// Narrow Speakers shows the list or one person. Selection survives both.
    speaker_list_only: bool,
    sidebar_collapsed: bool,
    /// The usable width inside a group on the current page.
    group_width: Pixels,
    short_window: bool,
    library_list_only: bool,
    /// Whether the window last drew too narrow for the list and reader together.
    single_pane: bool,
    library_drawer_collapsed: bool,
    search: Entity<InputState>,
    title: Entity<InputState>,
    person_name: Entity<InputState>,
    person_form: Option<speaker_view::PersonForm>,
    start: Entity<InputState>,
    end: Entity<InputState>,
    edit_text: Entity<TextareaState>,
    /// The words the open editor started with, to tell a draft from an untouched editor.
    edit_baseline: String,
    /// The segment whose editor was refused to protect a draft on another one.
    edit_blocked: Option<String>,
    held_modifier: Option<&'static str>,
    import_path: Entity<InputState>,
    media_url: Entity<InputState>,
    profile_bundle: Entity<InputState>,
    profile_name: Entity<InputState>,
    profile_prompt: Entity<TextareaState>,
    profile_executable: Entity<InputState>,
    profile_arguments: Entity<InputState>,
    editing_prompt: bool,
    prompt_id: Option<String>,
    prompt_route: String,
    status: String,
    pending: usize,
    #[cfg(target_os = "macos")]
    update_checking: bool,
    update_installing: bool,
    playback_abort: Option<tokio::task::AbortHandle>,
    playback_generation: u64,
    playback_label: String,
    playback_position: Entity<SliderState>,
    playing_source: Option<String>,
    segment_playback: Option<segment_playback::SegmentPlayback>,
    clip_start: Entity<InputState>,
    clip_end: Entity<InputState>,
    show_clip: bool,
    render_peak_ms: f64,
    render_count: u64,
    requested_recording: Option<String>,
    navigation_generation: u64,
}
fn anonymous_label(s: &str) -> String {
    let leaf = s.rsplit(':').next().unwrap_or(s);
    if s.starts_with("manual:") {
        return format!("Edited voice {}", leaf.chars().take(8).collect::<String>());
    }
    leaf.strip_prefix("SPEAKER_")
        .and_then(|s| s.parse::<usize>().ok())
        .map(|n| format!("Speaker {}", n + 1))
        .unwrap_or_else(|| leaf.to_owned())
}
impl Update {
    fn detail(detail: RecordingDetail) -> Self {
        Self::Detail(reader::Document::new(detail))
    }
    fn title_saved(detail: RecordingDetail) -> Self {
        Self::TitleSaved(reader::Document::new(detail))
    }
}
fn field(input: &Entity<InputState>) -> Div {
    div()
        .min_w(px(100.))
        .min_h(px(30.))
        .px_2()
        .py_1()
        .flex()
        .flex_col()
        .justify_center()
        .bg(rgb(SIDEBAR))
        .border_1()
        .border_color(rgb(BORDER))
        .rounded(px(6.))
        .child(Input::new(input))
}
/// Opens a native menu below a picker and reports a different choice.
/// `options` returns each value with its label, and the selected position.
/// Without a native menu the picker is disabled and says so.
fn popup_menu<T: 'static>(
    id: &'static str,
    picker: Button,
    blocker: Option<Blocker>,
    cx: &Context<Workbench>,
    options: impl Fn(&Workbench, &App) -> (Vec<(T, String)>, Option<usize>) + 'static,
    choose: impl Fn(&mut Workbench, T, &mut Window, &mut Context<Workbench>) + 'static,
) -> Stateful<Div> {
    let blocker = availability::menu_blocker(cfg!(target_os = "macos"), blocker);
    #[cfg(target_os = "macos")]
    let picker = {
        use gpui_base::ElementExt as _;
        use std::{cell::Cell, rc::Rc};

        let bounds = Rc::new(Cell::new(Bounds::default()));
        let painted = bounds.clone();
        let choose = Rc::new(choose);
        picker
            .on_prepaint(move |rect, _, _| painted.set(rect))
            .on_click(cx.listener(move |this, _, window, cx| {
                let Some(anchor) = native_popup::PopupAnchor::below(window, bounds.get()) else {
                    return;
                };
                let (mut items, selected) = options(this, cx);
                if items.is_empty() {
                    return;
                }
                let choose = choose.clone();
                // AppKit handles a nested menu event loop. Open it after the current GPUI update.
                cx.spawn_in(window, async move |this, cx| {
                    let choice =
                        anchor.select(items.iter().map(|(_, label)| label.clone()), selected);
                    if let Some(index) = choice
                        && Some(index) != selected
                        && index < items.len()
                    {
                        let value = items.swap_remove(index).0;
                        let _ =
                            this.update_in(cx, |this, window, cx| choose(this, value, window, cx));
                    }
                })
                .detach();
            }))
    };
    #[cfg(not(target_os = "macos"))]
    let _ = (cx, options, choose);
    gated(id, picker, blocker)
}
enum WorkKind {
    Ordinary,
    Playback,
    /// Housekeeping that leaves the status line to newer work.
    Quiet,
    Capture,
    Dictation,
    Processing(u64),
}

impl Workbench {
    fn task(
        &mut self,
        label: &str,
        future: impl Future<Output = anyhow::Result<Update>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.launch(label, Box::pin(future), WorkKind::Ordinary, cx);
    }
    fn quiet_task(
        &mut self,
        future: impl Future<Output = anyhow::Result<Update>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.launch("", Box::pin(future), WorkKind::Quiet, cx);
    }
    fn playback_task(
        &mut self,
        label: &str,
        future: impl Future<Output = anyhow::Result<Update>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.stop_playback(cx);
        self.playback_label = label.to_owned();
        self.launch(label, Box::pin(future), WorkKind::Playback, cx);
    }
    fn stop_playback(&mut self, cx: &mut Context<Self>) {
        self.playing_source = None;
        self.conversation.stop();
        self.voice_samples.discard_audition();
        if self
            .segment_playback
            .as_ref()
            .is_some_and(|playback| !playback.completed())
        {
            self.segment_playback = None;
        }
        if let Some(handle) = self.playback_abort.take() {
            handle.abort();
            self.playback_generation += 1;
            self.status = "Playback stopped".into();
            cx.notify();
        }
    }
    fn launch(
        &mut self,
        label: &str,
        future: std::pin::Pin<Box<dyn Future<Output = anyhow::Result<Update>> + Send + 'static>>,
        kind: WorkKind,
        cx: &mut Context<Self>,
    ) {
        if self.update_installing {
            return;
        }
        if !matches!(kind, WorkKind::Quiet) {
            self.status = label.into();
        }
        self.pending += 1;
        self.monitor_jobs(cx);
        self.start_heartbeat(cx);
        cx.notify();
        let handle = self.runtime.spawn(future);
        let playback = matches!(kind, WorkKind::Playback);
        let playback_generation = self.playback_generation;
        if playback {
            self.playback_abort = Some(handle.abort_handle());
        }

        cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |this, cx| {
                this.pending = this.pending.saturating_sub(1);
                if playback {
                    if playback_generation != this.playback_generation { cx.notify(); return; }
                    this.playback_abort = None;
                    this.playing_source = None;
                    this.conversation.stop();
                }

                // Join failures must also release the session slot and cancel an
                // in-progress quit. A finished native helper alone proves no save.
                match kind {
                    WorkKind::Capture => {
                        let stop_explanation = jesinia_presentation::capture_health::reported_stop(&this.meeting_health());
                        this.capture_stop = None;
                        this.meeting_progress = None;
                        let failure = match &result {
                            Ok(Ok(Update::Captured(Ok(_), _))) => None,
                            Ok(Ok(Update::Captured(Err(error), _))) => Some(error.clone()),
                            Ok(Ok(Update::RecordingSettingsChanged(_))) => {
                                Some(SETTINGS_CHANGED.into())
                            }
                            Ok(Err(error)) => Some(format!("{error:#}")),
                            Err(error) => Some(format!("Recording task failed: {error}")),
                            _ => unreachable!("capture task must return a recording outcome"),
                        };
                        let failure = failure.map(|failure| match stop_explanation {
                            Some(reason) => format!("{reason} {failure}"),
                            None => failure,
                        });
                        this.local_capture_activity_changed(failure.is_some(), cx);
                        this.capture_setup.recording_error.clone_from(&failure);
                        if let Some(failure) = failure {
                            let failure = format!("No recording saved. {failure}");
                            this.last_error = Some(failure.clone());
                            this.quit.track_failure(failure);
                        }
                        this.finish_quit(cx);
                    }
                    WorkKind::Dictation => {
                        this.dictation_stop = None;
                        let failure = match &result {
                            Ok(Ok(Update::DictationStopped(Ok(())))) => None,
                            Ok(Ok(Update::DictationStopped(Err(error)))) => Some(error.clone()),
                            Ok(Ok(Update::RecordingSettingsChanged(_))) => {
                                this.last_error = Some(SETTINGS_CHANGED.into());
                                Some(SETTINGS_CHANGED.into())
                            }
                            Ok(Err(error)) => Some(format!("{error:#}")),
                            Err(error) => Some(format!("Dictation task failed: {error}")),
                            _ => unreachable!("dictation task must return a listener outcome"),
                        };
                        if let Ok(mut state) = this.dictation_state.lock() {
                            *state = if failure.is_some() {
                                serde_json::json!({"state":"listener_failed"})
                            } else {
                                serde_json::json!({"state":"disabled"})
                            };
                        }
                        let failed = failure.is_some();
                        if let Some(failure) = failure {
                            this.quit.track_failure(failure);
                        }
                        this.finish_quit(cx);
                        this.refresh_dictation_overlay(cx);
                        this.dictation_capture_listener_stopped(cx);
                        // A refused hold key is usually a permission; show it.
                        if failed && !this.quit.draining() {
                            this.refresh_dictation_requirements(cx);
                        }
                    }
                    WorkKind::Processing(token) => this.processing_task_settled(token),
                    WorkKind::Ordinary | WorkKind::Playback | WorkKind::Quiet => {}
                }

                match result {
                    Ok(Ok(update)) => {
                        match update {
                            Update::ConversationFinished(progress) => this.conversation_finished(progress, cx),
                            Update::RecordingAudio(change) => this.apply_recording_audio(*change, cx),
                            // It says its own status, or none.
                            Update::BulkDeletion(change) => {
                                this.apply_bulk_deletion(*change, cx);
                                return;
                            }
                            Update::SourceLabel(change) => this.apply_source_label_preview(*change),
                            Update::SourceLabelSaved(outcome) => {
                                this.finish_source_label(*outcome, cx);
                                cx.notify();
                                return;
                            }
                            Update::Clusters(review) => {
                                if this.requested_recording.as_deref()==Some(review.recording_id.as_str()) && this.selected_track.as_deref()==Some(review.track_id.as_str()) {
                                    let id=review.recording_id.clone();this.cluster_review=Some(review);this.selected_clusters.clear();
                                    let library=this.library.clone();this.task("Reloading derived speaker attribution",async move{Ok(Update::detail(library.show(&id).await?))},cx);
                                }
                            }
                            Update::Examples(generation, profile_id, examples) => {
                                this.receive_examples(generation, &profile_id, examples)
                            }
                            Update::VoiceSamples(change) => {
                                if this.apply_voice_samples(*change, cx) {
                                    cx.notify();
                                    return;
                                }
                            }
                            Update::ExamplesChanged(profile_id) => {
                                this.rematch_candidates_stale();
                                this.naming.forget_examples_of(&profile_id);
                                this.reset_reader_rows(false);
                                this.voice_examples_changed(cx);
                                this.load_example_counts(cx);
                                if this.selected_profile.as_ref() == Some(&profile_id) {
                                    this.load_examples(cx);
                                }
                            }
                            Update::TurnNamed(named) => this.receive_named_turn(*named, cx),
                            Update::BatchNamed(finished) => this.receive_batch(*finished, cx),
                            Update::TeachingRetried(recording, segment, decision, teaching) => {
                                this.receive_teaching_retry(recording, segment, decision, teaching, cx)
                            }
                            // Counting is background work; it leaves the status alone.
                            Update::ExampleCounts(generation, counts) => {
                                this.receive_example_counts(generation, counts);
                                cx.notify();
                                return;
                            }
                            Update::ExampleTranscript(request, result) => {
                                this.receive_example_transcript(*request, result, cx)
                            }
                            Update::Candidates(recording,c) => {if this.requested_recording.as_deref()==Some(recording.as_str()){this.candidates = c;}},
                            Update::StoragePreview(result) => {this.storage_busy=false;match result {Ok((preview,reviews))=>{this.storage_policy=Some(preview.saved_policy.clone());this.storage_preview=Some(preview);if let Some(selected)=&this.cleanup_selected {this.cleanup_selected=reviews.iter().find(|r|r.id==selected.id).cloned();}this.cleanup_reviews=reviews;},Err(error)=>{this.report_failure(error,"Storage inspection failed; no files changed");cx.notify();return;}}},
                            Update::CleanupReviews(result) => {this.storage_busy=false; match result {Ok((reviews,selected))=> {this.cleanup_reviews=reviews;this.cleanup_selected=selected;if let Some(r)=&this.cleanup_selected {this.status=format!("{} · {} files · no space reclaimed",storage::cleanup_state_label(r.state),r.files.len());if !r.errors.is_empty() {let errors=r.errors.join("; ");this.report_failure(errors,this.status.clone());}}else{this.status="No files qualified for this bounded review; no files moved".into();}},Err(error)=>this.report_failure(error,"Cleanup request failed; inspect saved reviews before retrying"),}cx.notify();return;},
                            Update::StoragePolicySaved(result) => {this.storage_busy=false;match result {Ok(policy)=>{this.storage_policy=Some(policy);this.storage_preview=None;this.status="Preview policy saved. No files were removed; refresh to inspect it.".into();},Err(error)=>this.report_failure(error,"Preview policy could not be saved; refresh before retrying"),}cx.notify();return;},
                            Update::Jobs(jobs) => {this.pending_jobs = jobs;this.load_meeting_plans(cx);},
                            Update::MeetingFinalized(result, warning) => {
                                match result {
                                    Ok(detail) => this.meeting_recording_changed(detail.recording.id.clone(), cx),
                                    Err(error) => this.last_error = Some(error),
                                }
                                if let Some(warning) = warning { this.last_error = Some(warning); }
                            }
                            Update::MeetingReminderChanged(id) => {
                                this.meeting_work.waiting.remove(&id);
                                this.meeting_recording_changed(id, cx);
                            }
                            Update::ResumeMeeting(id, models) => {
                                if let Some(models) = models {
                                    this.note_voice_model_facts(models);
                                }
                                this.resume_meeting(id, cx);
                                return;
                            }
                            Update::Recovered(report, jobs) => {
                                this.pending_jobs = jobs;
                                this.load_meeting_plans(cx);
                                this.status = format!("{} interrupted tasks recovered · {} active · {} need review",report.interrupted.len(),report.active.len(),report.unmanaged.len());
                                cx.notify(); return;
                            }
                            Update::Decision(token, id, decided) => {
                                let saved = matches!(decided, suggestion_summary::Decided::Saved(_));
                                this.receive_decision(token, id, decided, cx);
                                this.reconcile_requested_rematches(cx);
                                if !saved { return; }
                            }
                            Update::RestartOffer(request, result) => {
                                this.receive_restart_offer(request, result);
                                cx.notify();
                                return;
                            }
                            Update::RecognitionRestarted(offer, restarted, detail) => {
                                this.receive_restarted(offer, restarted, detail, cx);
                            }
                            Update::SuggestionSummary(request, result) => {
                                this.receive_suggestion_summary(request, result);
                                let anchor = this.review_anchor();
                                this.refresh_review_rows(anchor);
                                this.reconcile_requested_rematches(cx);
                                cx.notify();
                                return;
                            }
                            Update::Suggestions(token, result) => {
                                let failed = result.is_err();
                                this.receive_comparisons(token, result);
                                if failed { cx.notify(); return; }
                            }
                            Update::SuggestionReview(token, wrote, result) => {
                                let failed = result.is_err();
                                this.receive_review(token, wrote, result, cx);
                                if failed { cx.notify(); return; }
                            }
                            Update::SpeakerAssigned(navigation, detail) => {
                                if this.navigation_generation == navigation {
                                    let id = detail.recording.id.clone();
                                    this.receive_detail(detail);
                                    this.refresh_transcript_review(&id, cx);
                                }
                                this.speaker_evidence_changed(cx);
                            }
                            Update::SegmentSaved(segment) => {
                                if this.editing_segment.as_deref() == Some(segment.as_str()) {
                                    this.editing_segment = None;
                                    this.edit_blocked = None;
                                }
                                if let Some(id) = this.requested_recording.clone() {
                                    this.meeting_recording_changed(id, cx);
                                }
                                this.speaker_evidence_changed(cx);
                            }
                            Update::DictationRequirements {
                                devices,
                                permissions,
                            } => this.receive_dictation_requirements(devices, permissions),
                            Update::Devices(result) => {
                                this.capture_setup.refreshing_inputs = false;
                                match result {
                                    Ok(devices) => {
                                        this.devices = devices;
                                        this.capture_setup.input_error = None;
                                    }
                                    Err(error) => {
                                        this.capture_setup.input_error = Some(error);
                                    }
                                }
                            }
                            Update::RecentMeetings(result) => {
                                this.capture_setup.receive_recent_meetings(result);
                                this.read_meeting_rows(cx);
                            }
                            Update::AudioPreferencesSaved(result) => {
                                this.capture_setup.saving = false;
                                match result {
                                    Ok(preferences) => {
                                        this.audio_preferences = preferences;
                                        this.capture_setup.preference_error = None;
                                    }
                                    Err((error, latest)) => {
                                        if let Some(latest) = latest {
                                            this.audio_preferences = latest;
                                        }
                                        this.capture_setup.preference_error =
                                            Some(format!("Couldn’t save recording settings. {error}"));
                                    }
                                }
                                this.recognition_outdated(cx);
                            }
                            Update::RecordingSettingsChanged(latest) => {
                                this.audio_preferences = *latest;
                                this.recognition_outdated(cx);
                            }
                            Update::Captured(result, navigation) => {
                                match result {
                                    Ok(saved) => this.meeting_saved(saved, navigation, cx),
                                    Err(error) => this.status = error,
                                }
                                cx.notify();
                                return;
                            }
                            Update::Assistance(change) => { this.status = "Ready".into(); this.receive_assistance(*change, cx); cx.notify(); return; }
                            Update::Cleanup(change) => { this.status = "Ready".into(); this.receive_cleanup(*change, cx); cx.notify(); return; }
                            Update::CopyText(text) => {cx.write_to_clipboard(ClipboardItem::new_string(text));this.status="Transcript copied".into();cx.notify();return;},
                            Update::LibrarySearch(generation, query, result) => {
                                if this.meeting_work.library_loading == Some(generation) {
                                    this.meeting_work.library_loading = None;
                                }
                                if generation == this.search_generation {
                                    match result {
                                        Ok(rows) => {
                                            this.records = rows;
                                            this.listed_query = query;
                                        }
                                        Err(error) => this.last_error = Some(error.to_string()),
                                    }
                                }
                                this.read_meeting_rows(cx);
                            },
                            Update::TitleSaved(d) => {if let Some(row)=this.records.iter_mut().find(|r|r.id==d.recording.id){*row=d.recording.clone();}
                                if this.requested_recording.as_deref()==Some(d.recording.id.as_str()){this.restore_rename_focus(cx);this.editing_title=false;this.receive_detail(d);}},
                            Update::Imported(report, previous) => {
                                this.finish_audio_import(report, previous, cx);
                                return;
                            },
                            Update::Transcribed(id, result, models) => {
                                if let Some(models) = models {
                                    this.note_voice_model_facts(models);
                                }
                                match result {
                                    Ok(has_transcript) => {
                                        if has_transcript && this.area == Area::Library
                                            && this.recording_tab == library::RecordingTab::Audio
                                            && this.requested_recording.as_ref() == Some(&id)
                                        {
                                            this.recording_tab = library::RecordingTab::Transcript;
                                        }
                                        this.status = "Transcription finished".into();
                                    }
                                    Err(message) => {
                                        this.status = "Transcription couldn’t finish".into();
                                        this.last_error = Some(message);
                                    }
                                }
                                this.meeting_recording_changed(id, cx);
                                cx.notify();
                                return;
                            },
                            Update::SourceProcessingSettled(id, result) => {
                                this.meeting_recording_changed(id, cx);
                                if let Err(error) = result {
                                    this.show_task_error(&error);
                                    cx.notify();
                                    return;
                                }
                            }
                            Update::SourceLabelHistory(change) => {
                                if this.apply_source_label_history(*change, cx) {
                                    cx.notify();
                                    return;
                                }
                            }
                            Update::Detail(d) => {
                                this.receive_detail(d);
                                this.refresh_source_label_history(cx);
                                this.wake_automatic_retention();
                            },
                            Update::OpenDetail(navigation, result) => {
                                if this.navigation_generation == navigation {
                                    match result {
                                        Ok(detail) => {
                                            this.receive_detail(detail);
                                            this.refresh_source_label_history(cx);
                                        }
                                        Err(error) => this.last_error = Some(error.to_string()),
                                    }
                                }
                            }
                            Update::Me(generation, me) => {
                                this.receive_me(generation, me);
                                cx.notify();
                                return;
                            }
                            Update::MeChanged => this.load_me(cx),
                            Update::RematchDecided(navigation, segment, saved) => {
                                this.receive_rematch_decision(navigation, segment, saved, cx)
                            }
                            Update::PeopleChanged(added, profiles) => {
                                this.people_changed(added, profiles, cx)
                            }
                            Update::Profiles(generation, profiles) => {
                                this.receive_profiles(generation, profiles, cx)
                            }
                            Update::Models(m) => {
                                this.note_voice_model_facts(m);
                                this.recognition_outdated(cx);
                            }
                            Update::RecognitionStatus(result) => {
                                this.receive_recognition_status(result, cx);
                                return;
                            }
                            Update::RecognitionSaved(result) => this.receive_recognition_saved(result, cx),
                            Update::Dictations(receipts) => this.dictations = receipts,
                            Update::Preferences(selection, models) => {
                                this.model_selection = Some(selection);
                                this.note_voice_model_facts(models);
                                this.recognition_outdated(cx);
                            }
                            Update::LoginChanged(snapshot, result) => {
                                this.login_snapshot = Some(snapshot);
                                this.login_update_pending = false;
                                if let Err(message) = result {
                                    this.status = message.clone();
                                    this.last_error = Some(message);
                                    cx.notify();
                                    return;
                                }
                            }
                            Update::DictationStopped(result) => {
                                this.status = match result {
                                    Ok(()) => "Dictation disabled".into(),
                                    Err(message) => {
                                        this.last_error = Some(message.clone());
                                        message
                                    }
                                };
                                cx.notify();
                                return;
                            }
                            Update::RewriteSaved(profiles) => {this.prompts = profiles; this.editing_prompt = false;}
                            Update::Settings(s, p) => {
                                this.shortcuts = s;
                                this.prompts = p;
                            }
                            Update::SegmentPlayed(recording, segment) => {
                                this.finish_segment_playback(&recording, &segment);
                                this.status = "Playback finished".into();
                                cx.notify();
                                return;
                            }
                            Update::Message(m) => {
                                this.status = m;
                                cx.notify();
                                return;
                            }
                        }
                        this.status = "Ready".into();
                    }
                    Ok(Err(error)) => this.show_task_error(&error),
                    Err(e) => {this.status=format!("Background task failed: {e}");this.last_error=Some(this.status.clone());},
                };
                cx.notify();
            });
        })
        .detach();
    }
    /// A failure with its own account of what was kept and how to recover.
    /// Other status text is never presented as an error's recovery.
    fn report_failure(&mut self, error: String, recovery: impl Into<String>) {
        let recovery = recovery.into();
        self.status = recovery.clone();
        self.failure_recovery = Some((error.clone(), recovery));
        self.last_error = Some(error);
    }

    /// The recovery line for the error on screen, when it adds to the banner.
    fn error_recovery(&self) -> Option<String> {
        let error = self.last_error.as_deref()?;
        let (failed, recovery) = self.failure_recovery.as_ref()?;
        (failed == error)
            .then(|| display::recovery(recovery, error))
            .flatten()
    }

    fn show_task_error(&mut self, error: &anyhow::Error) {
        if error.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<ProcessingError>(),
                Some(ProcessingError::Cancelled(_))
            )
        }) {
            self.status =
                "Processing cancelled. Source audio and saved chunks are retained.".into();
        } else {
            self.status = format!("Failed: {error:#}");
            self.last_error = Some(self.status.clone());
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.update_installing {
            return;
        }
        let lib = self.library.clone();
        self.search_generation += 1;
        let generation = self.search_generation;
        self.meeting_work.library_loading = Some(generation);
        let search = self.search.read(cx).value().to_string();
        self.task(
            "Loading library",
            async move {
                let rows = lib
                    .list(if search.is_empty() {
                        None
                    } else {
                        Some(&search)
                    })
                    .await;
                Ok(Update::LibrarySearch(generation, search, rows))
            },
            cx,
        );
    }
    fn open(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_recording_inputs(&id, window, cx);
        self.open_recording(id, cx);
    }
    fn reset_recording_inputs(&mut self, id: &str, window: &mut Window, cx: &mut App) {
        self.reset_playback_position(window, cx);
        self.transcript_find
            .update(cx, |state, cx| state.set_value("", window, cx));
        if let Some(recording) = self.records.iter().find(|recording| recording.id == id) {
            let title = display::title(recording);
            self.title
                .update(cx, |state, cx| state.set_value(title, window, cx));
        }
    }
    fn open_recording(&mut self, id: String, cx: &mut Context<Self>) {
        self.begin_recording(id.clone(), cx);
        self.load_voice_model_facts(cx);
        let lib = self.library.clone();
        let navigation = self.navigation_generation;
        self.task(
            "Opening recording",
            async move {
                Ok(Update::OpenDetail(
                    navigation,
                    lib.show(&id).await.map(reader::Document::new),
                ))
            },
            cx,
        );
    }
    /// Clears the reader for another recording. Its detail arrives separately.
    fn begin_recording(&mut self, id: String, cx: &mut Context<Self>) {
        if self.recording_audio.is_committing() {
            return;
        }
        self.stop_playback(cx);
        self.segment_playback = None;
        self.speaker_details = None;
        self.naming.forget_refusals();
        self.batch_naming.disarm();
        self.speaker_eligibility.reset();
        self.eligibility_focus.clear();
        self.editor_focus.borrow_mut().clear();
        self.editor_scroll_request.replace(None);
        self.edit_blocked = None;
        self.conversation.reset_selection();
        self.selection = Default::default();
        let seek = self.conversation.seek.clone();
        let _ = cx.update_window(self.main_window, |_, window, cx| {
            seek.update(cx, |seek, cx| seek.set_value(0., window, cx));
        });
        self.recording_audio.close();
        self.source_label.close();
        self.source_label_history.close();
        self.voice_samples.close();
        self.advance_navigation();
        self.meeting_work.reader_dirty = false;
        self.area = Area::Library;
        self.library_list_only = false;
        self.detail = None;
        self.assistance.change_recording();
        self.transcript_cleanup.change_recording();
        self.transcript_review.change_recording();
        self.dismiss_transcript_overlay();
        self.reader_matches = Default::default();
        self.reader_list.reset(0);
        self.paragraph_matches = Default::default();
        self.paragraph_list.reset(0);
        self.speaker_review.clear();
        self.reset_paragraph_rows(true);
        self.cluster_review = None;
        self.selected_clusters.clear();
        self.suggestions.clear();
        self.suggestion_review = None;
        self.candidates.clear();
        self.selected_track = None;
        self.editing_title = false;
        self.editing_segment = None;
        self.recording_tab = library::RecordingTab::Transcript;
        self.transcript_query.clear();
        self.reset_reader_rows(true);
        self.revealed_segment = None;
        self.requested_recording = Some(id.clone());
        self.bind_speaker_queue_recording(&id, cx);
        self.load_rematch_history(cx);
        self.forget_rematch_candidates();
        self.refresh_transcript_review(&id, cx);
    }
    fn range(&self, cx: &App) -> Result<(i64, i64), String> {
        let a = clock::parse_or_seconds(&self.start.read(cx).value())
            .ok_or("Enter a start time as m:ss, h:mm:ss or seconds.")?;
        let b = clock::parse_or_seconds(&self.end.read(cx).value())
            .ok_or("Enter an end time as m:ss, h:mm:ss or seconds.")?;
        if a < 0 || b <= a || b - a > 30_000 {
            return Err("Choose an end after the start, up to 30 seconds later.".into());
        }
        Ok((a, b))
    }
    fn play(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.detail else {
            return;
        };
        let Some(track) = d
            .tracks
            .iter()
            .find(|track| Some(&track.id) == self.selected_track.as_ref())
            .cloned()
        else {
            return;
        };
        let (a, b) = match self.range(cx) {
            Ok(r) => r,
            Err(e) => {
                self.status = e;
                cx.notify();
                return;
            }
        };
        let input = PlayAudioInput {
            recording_id: d.recording.id.clone(),
            track_id: track.id.clone(),
            start_ms: a,
            duration_ms: b - a,
        };
        // Tests record the request so none of them can reach the audio device.
        #[cfg(test)]
        {
            let _ = track;
            self.test_plays.push(input);
            cx.notify();
        }
        #[cfg(not(test))]
        let playback = self.playback.clone();
        #[cfg(not(test))]
        let speakers = self.speakers.clone();
        #[cfg(not(test))]
        self.playback_task(
            "Playing source interval",
            async move {
                speakers
                    .audition_enrollment_clip(input, track, &playback)
                    .await?;
                Ok(Update::Message("Playback completed".into()))
            },
            cx,
        );
    }
    fn process(&mut self, diarize: bool, word_timestamps: bool, cx: &mut Context<Self>) {
        let Some(d) = &self.detail else {
            return;
        };
        let Some(track) = self.selected_track.clone() else {
            return;
        };
        let id = d.recording.id.clone();
        let service = self.processing.clone();
        let lib = self.library.clone();
        let request = RunProcessingInput {
            recording_id: id.clone(),
            track_id: track,
            model: if diarize {
                "selected-diarization"
            } else {
                "selected-asr"
            }
            .into(),
            start_ms: 0,
            duration_ms: None,
            word_timestamps,
        };
        self.processing_task(
            id.clone(),
            if diarize {
                "Detecting speakers"
            } else {
                "Transcribing on this Mac"
            },
            None,
            async move {
                let result = service.run(request).await;
                if diarize {
                    result?;
                    return Ok(Update::detail(lib.show(&id).await?));
                }
                Ok(Update::SourceProcessingSettled(
                    id,
                    result.map(|_| ()).map_err(Into::into),
                ))
            },
            cx,
        );
    }
}
impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A replaced or dismissed error takes its recovery text with it.
        self.failure_recovery
            .take_if(|(error, _)| self.last_error.as_ref() != Some(&*error));
        self.sync_recognition_fields(window, cx);
        if self.update_installing {
            return div()
                .id("installing-update")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(BACKGROUND))
                .text_color(rgb(TEXT))
                .child("Installing update…");
        }
        if self.quit.draining() {
            return div()
                .id("finishing-before-quit")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(BACKGROUND))
                .text_color(rgb(TEXT))
                .child(if self.bulk_deletion.deleting() {
                    "Finishing the current deletion before quitting…"
                } else if self.capture_stop.is_some() {
                    "Finishing the recording before quitting…"
                } else if self.dictation_stop.is_some() {
                    "Finishing dictation before quitting. Release any held shortcut."
                } else {
                    "Finishing meeting processing before quitting…"
                });
        }
        self.read_meeting_update(cx);
        // Rows that left the list, for any reason, leave the selection too.
        self.prune_selection();
        self.sync_bulk_deletion(cx);
        let began = Instant::now();
        let width = window.viewport_size().width;
        self.short_window = window.viewport_size().height < px(SHORT_BELOW);
        let sidebar = self.sidebar(width, cx);
        let maximum = match self.area {
            Area::Settings(_) => Some(SETTINGS_WIDTH),
            Area::Capture | Area::Dictation => Some(TASK_WIDTH),
            Area::Speakers => Some(SPEAKERS_WIDTH),
            Area::Jobs | Area::Library => None,
        };
        self.single_pane = single_library_pane(width, self.sidebar_collapsed);
        self.sync_recording_folder(cx);
        self.follow_rematch_candidates(cx);
        self.reconcile_requested_rematches(cx);
        self.follow_speaker_eligibility(cx);
        self.sync_eligibility_focus(window, cx);
        self.group_width = if self.area == Area::Library {
            // The reader's pane: what the recording list leaves it.
            let pane = width - sidebar_width(width, self.sidebar_collapsed);
            if self.single_pane {
                pane
            } else {
                pane - library_drawer_width(self.library_drawer_collapsed)
            }
        } else {
            group_width(width, self.sidebar_collapsed, maximum)
        };
        let gutter = gutter(width);
        let mut content = div()
            .id("area-content")
            .min_w_0()
            .p(gutter)
            .flex()
            .flex_col()
            .gap_3();
        if maximum.is_some() {
            // The pane width is known. Avoid repeatedly measuring nested controls
            // at their intrinsic widths before applying the page limit.
            let page_width = content_width(width, self.sidebar_collapsed, maximum);
            content = content.w(page_width + gutter * 2.).mx_auto();
        }
        if let Area::Settings(tab) = self.area {
            content = content.child(self.settings_header(tab, cx));
        }
        match self.area {
            Area::Library => {
                content = self.library_view(window, cx).id("library-area");
            }
            Area::Speakers => {
                content = content.child(self.speakers_view(cx));
            }
            Area::Settings(SettingsTab::Storage) => {
                self.content_storage.sync_fields(window, cx);
                content = content.child(self.storage_view(cx));
            }
            Area::Jobs => {
                content = content.child(self.processing_page(cx));
            }
            Area::Settings(SettingsTab::Models) => {
                content = content.child(self.local_models(cx));
            }
            Area::Capture => {
                content = content.child(self.capture_view(cx));
            }
            Area::Settings(SettingsTab::Recording) => {
                content = content.child(self.recording_settings(cx));
            }
            Area::Dictation => {
                content = content.child(self.dictation_view(cx));
            }
            Area::Settings(SettingsTab::Dictation) => {
                content = content.child(self.dictation_settings(cx));
            }
            Area::Settings(SettingsTab::Privacy) => {
                content = content.child(self.privacy_settings(cx));
            }
        }
        if self.area != Area::Library {
            content = div()
                .id(if self.area == Area::Settings(SettingsTab::Models) {
                    "models-scroll"
                } else {
                    "area-scroll"
                })
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_y_scroll()
                .when(
                    self.area == Area::Settings(SettingsTab::Storage),
                    |scroll| {
                        scroll
                            .debug_selector(|| "content-storage-scroll".into())
                            .track_scroll(&self.content_storage.scroll)
                            .restrict_scroll_to_axis()
                    },
                )
                .when(self.area == Area::Settings(SettingsTab::Models), |scroll| {
                    scroll.restrict_scroll_to_axis()
                })
                .child(content);
        }
        self.render_count += 1;
        self.render_peak_ms = self
            .render_peak_ms
            .max(began.elapsed().as_secs_f64() * 1000.);
        div()
            .id("workbench-root")
            .role(Role::Application)
            .aria_label("Jesinia")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &NextFocus, window, cx| {
                this.focus_step(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousFocus, window, cx| {
                this.focus_step(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectReviewRange, window, cx| {
                this.select_focused_review_range(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SearchLibrary, window, cx| {
                this.focus_library_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveSegmentText, _, cx| this.save_segment_text(cx)))
            .on_action(cx.listener(|this, _: &FindText, window, cx| {
                if this.area == Area::Dictation {
                    this.dictation_search.focus_handle(cx).focus(window, cx);
                } else if this.area == Area::Library
                    && this.selection.is_empty()
                    && this
                        .detail
                        .as_ref()
                        .is_some_and(|detail| !detail.segments.is_empty())
                    && (!single_library_pane(window.viewport_size().width, this.sidebar_collapsed)
                        || !this.library_list_only)
                {
                    this.dismiss_transcript_overlay();
                    this.recording_tab = library::RecordingTab::Transcript;
                    this.transcript_find.focus_handle(cx).focus(window, cx);
                } else {
                    this.focus_library_search(window, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &OpenAudio, _, cx| this.choose_audio(cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ShowLibrary, _, cx| this.navigate(Area::Library, cx)))
            .on_action(cx.listener(|this, _: &ShowCapture, _, cx| this.navigate(Area::Capture, cx)))
            .on_action(cx.listener(|this, _: &ShowSettings, _, cx| {
                if !matches!(this.area, Area::Settings(_)) {
                    this.navigate(Area::Settings(SettingsTab::Recording), cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &ShowDictation, _, cx| this.navigate(Area::Dictation, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ShowSpeakers, _, cx| this.navigate(Area::Speakers, cx)),
            )
            .on_action(cx.listener(|this, _: &DismissPanels, window, cx| {
                if this.close_recording_menu(window, cx) {
                    return;
                }
                if this.close_review_source_picker(cx) {
                    return;
                }
                if this.close_bulk_deletion(window, cx)
                    || this.close_recording_audio(window, cx)
                    || this.close_retained_review(window, cx)
                    || this.cancel_transcript_confirmation(window, cx)
                {
                    return;
                }
                if this.recording_shortcut.is_some() {
                    this.recording_shortcut = None;
                    this.held_modifier = None;
                    cx.notify();
                    return;
                }
                if this.area == Area::Library
                    && this.confirm_action.is_none()
                    && !this.show_media_import
                    && !this.show_import_path
                    && this.clear_selection(cx)
                {
                    return;
                }
                this.dismiss_person_form(window, cx);
                this.confirm_action = None;
                if this.area == Area::Library
                    && this.recording_tab == library::RecordingTab::Transcript
                    && this.transcript_find.focus_handle(cx).is_focused(window)
                {
                    this.transcript_query.clear();
                    this.refresh_reader_matches();
                    this.transcript_find
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    this.transcript_review.current_focus.focus(window, cx);
                    cx.notify();
                    return;
                }
                if !this.editing_title
                    && this.editing_segment.is_none()
                    && !this.show_media_import
                    && !this.show_import_path
                    && this.close_recording_actions(window, cx)
                {
                    return;
                }
                if this.editing_title && this.title.focus_handle(cx).is_focused(window) {
                    this.rename_focus.focus(window, cx);
                }
                this.editing_title = false;
                this.editing_segment = None;
                this.reset_reader_rows(false);
                this.show_media_import = false;
                this.show_import_path = false;
                cx.notify();
            }))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                if this.recording_shortcut.is_some()
                    && this.area == Area::Settings(SettingsTab::Dictation)
                {
                    this.record_modifier(event, cx);
                }
            }))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.recording_shortcut.is_none()
                    || this.area != Area::Settings(SettingsTab::Dictation)
                {
                    return;
                }
                cx.stop_propagation();
                this.held_modifier = None;
                this.recording_shortcut = None;
                if event.keystroke.key == "escape" {
                    cx.notify();
                    return;
                }
                let mut modifiers = vec![];
                let m = event.keystroke.modifiers;
                for (active, name) in [
                    (m.control, "ctrl"),
                    (m.alt, "alt"),
                    (m.shift, "shift"),
                    (m.platform, "cmd"),
                ] {
                    if active {
                        modifiers.push(name.into());
                    }
                }
                this.add_shortcut(&event.keystroke.key, modifiers, cx);
            }))
            .size_full()
            .tab_group()
            .bg(rgb(BACKGROUND))
            .text_color(rgb(TEXT))
            .font_family(".AppleSystemUIFont")
            .text_size(px(13.))
            .flex()
            .child(gpui_base::TextSelectionLayer)
            .children(self.recording_context_menu(cx))
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when(self.confirm_action.is_some(), |view| {
                        view.child(self.confirmation(cx))
                    })
                    .when(self.last_error.is_some(), |view| {
                        view.child(self.error_banner(cx))
                    })
                    .child(if self.recording_audio.is_open() {
                        self.recording_audio_panel(cx).into_any_element()
                    } else if self.bulk_deletion.is_open() && self.area == Area::Library {
                        self.bulk_deletion_panel(cx).into_any_element()
                    } else {
                        content.into_any_element()
                    })
                    .child(self.status_bar(cx)),
            )
    }
}
/// Without a style the input paints selection in the palette's accent, which
/// is nearly the field's own gray.
/// A field for renaming. Its text starts selected, so the highlight must show.
fn name_input(window: &mut Window, cx: &mut App, placeholder: &str) -> Entity<InputState> {
    let name = input(window, cx, "", placeholder);
    name.update(cx, |input, _| {
        input.set_editor_style(gpui_base::input::InputEditorStyle {
            selection: rgb(ui::TEXT_SELECTION).into(),
            ..Default::default()
        });
    });
    name
}
fn input(window: &mut Window, cx: &mut App, value: &str, placeholder: &str) -> Entity<InputState> {
    cx.new(|cx| {
        let mut s = InputState::new(window, cx);
        s.set_value(value.to_owned(), window, cx);
        s.set_placeholder(placeholder.to_owned(), window, cx);
        s
    })
}

actions!(
    jesinia,
    [
        NextFocus,
        PreviousFocus,
        SelectReviewRange,
        SearchLibrary,
        FindText,
        OpenAudio,
        ToggleSidebar,
        ShowLibrary,
        ShowCapture,
        ShowSettings,
        ShowDictation,
        ShowSpeakers,
        DismissPanels,
        SaveSegmentText,
        CheckForUpdates,
        Quit
    ]
);
/// When a press last went unrecorded. Kept apart from the latest state, which the earlier
/// dictation can replace before the overlay next refreshes.
type BusyNotice = Arc<Mutex<Option<Instant>>>;
const BUSY_NOTICE: Duration = Duration::from_secs(2);
fn overlay_state(latest: &str, busy: Option<Instant>, now: Instant) -> &str {
    match busy {
        Some(at) if now.saturating_duration_since(at) < BUSY_NOTICE => "busy",
        _ => latest,
    }
}
#[derive(Default)]
struct Feedback {
    latest: String,
    since: Option<Instant>,
}
impl Feedback {
    fn visible(&mut self, name: &str, now: Instant) -> bool {
        if self.latest != name {
            self.latest = name.to_owned();
            self.since = Some(now);
        }
        match name {
            "starting" | "listening" | "transcribing" | "busy" => true,
            "retained_after_failure" | "insertion_unverified" => self.since.is_some_and(|start| {
                now.saturating_duration_since(start) < Duration::from_secs(10)
            }),
            "inserted" | "cancelled" | "failed" => self
                .since
                .is_some_and(|start| now.saturating_duration_since(start) < Duration::from_secs(2)),
            _ => false,
        }
    }
}
fn dictation_error(message: &str) -> String {
    let detail = display::capability_detail(message);
    // Older receipts store the native helper's full JSON error response.
    serde_json::from_str::<serde_json::Value>(detail)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| detail.to_owned())
}
struct DictationOverlay {
    name: String,
    retained: Option<String>,
}
impl Render for DictationOverlay {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let name = self.name.as_str();
        let (label, color) = match name {
            "starting" => ("Starting microphone", 0xdfbc72),
            "listening" => ("Listening", 0x7ed6ad),
            "transcribing" => ("Transcribing locally", 0xdfbc72),
            "busy" => ("Still working, not recording", 0xdfbc72),
            "inserted" => ("Text inserted", 0x7ed6ad),
            "insertion_unverified" => ("Paste shortcut sent", ACCENT),
            "cancelled" => ("Cancelled", 0xa3b2bf),
            "failed" => ("Dictation failed — open Dictation", 0xef9a91),
            "retained_after_failure" if self.retained.is_some() => ("Transcript saved", 0xdfbc72),
            "retained_after_failure" => ("No transcript — open Dictation", 0xef9a91),
            _ => ("Dictation", 0xa3b2bf),
        };
        div()
            .id("dictation-feedback")
            .role(Role::Status)
            .aria_label(label)
            .size_full()
            .bg(rgb(SIDEBAR))
            .text_color(rgb(color))
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .relative()
            .px(px(42.))
            .child(label)
            .gap_2()
            .when_some(self.retained.clone(), |row, text| {
                row.child(button("copy-saved-dictation", "Copy text").on_click(
                    move |_, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        window.remove_window();
                    },
                ))
            })
            .child(
                button("dismiss-dictation-feedback", "×")
                    .absolute()
                    .top(px(6.))
                    .right(px(6.))
                    .size(px(32.))
                    .p_0()
                    .text_size(px(20.))
                    .rounded_full()
                    .accessibility_label("Dismiss dictation status")
                    .on_click(|_, window, _| window.remove_window()),
            )
    }
}
struct UiDictationObserver {
    state: Arc<Mutex<serde_json::Value>>,
    busy: BusyNotice,
    events: tokio::sync::mpsc::UnboundedSender<AppEvent>,
}
impl DictationObserver for UiDictationObserver {
    fn event(&self, event: serde_json::Value) {
        let name = event["state"].as_str();
        if let Ok(mut busy) = self.busy.lock() {
            match name {
                Some("busy") => *busy = Some(Instant::now()),
                // A new recording, or a cancellation, supersedes the notice.
                Some("starting" | "cancelled") => *busy = None,
                _ => {}
            }
        }
        if name != Some("busy")
            && let Ok(mut state) = self.state.lock()
        {
            let settled_cancel = name == Some("cancelled")
                && !event["receipt"].is_null()
                && state["receipt"].is_null();
            let changed = state["state"] != event["state"] || settled_cancel;
            let transition = match name {
                Some("starting") => Some(DictationCaptureEvent::Started),
                _ if !event["receipt"].is_null() => Some(DictationCaptureEvent::Saved),
                Some("failed") => Some(DictationCaptureEvent::Failed),
                _ => None,
            };
            *state = event;
            if changed {
                let _ = self
                    .events
                    .send(AppEvent::DictationActivityChanged(transition));
            }
        }
    }
}
impl Workbench {
    fn save_prompt(&mut self, authorized: bool, cx: &mut Context<Self>) {
        let arguments =
            match serde_json::from_str::<Vec<String>>(&self.profile_arguments.read(cx).value()) {
                Ok(v) => v,
                Err(e) => {
                    self.status = format!("Arguments must be a JSON array of strings: {e}");
                    cx.notify();
                    return;
                }
            };
        let id = self.prompt_id.clone().unwrap_or_else(new_id);
        self.prompt_id = Some(id.clone());
        let profile = PromptProfile {
            id,
            bundle_id: self.profile_bundle.read(cx).value().to_string(),
            application_name: self.profile_name.read(cx).value().to_string(),
            prompt: self.profile_prompt.read(cx).value().to_string(),
            executable: self.profile_executable.read(cx).value().to_string(),
            arguments,
            route: self.prompt_route.clone(),
            enabled: authorized,
            authorized,
            timeout_seconds: 60,
            authorized_route: None,
        };
        let service = self.settings.clone();
        self.task(
            "Saving application prompt",
            async move {
                service.save_prompt(&profile).await?;
                Ok(Update::Settings(
                    service.shortcuts().await?,
                    service.prompts().await?,
                ))
            },
            cx,
        );
    }
    fn persist_shortcuts(&mut self, bindings: Vec<gestures::Shortcut>, cx: &mut Context<Self>) {
        let service = self.settings.clone();
        if !self.set_listener_request(false, cx) {
            return;
        }
        if let Some(stop) = &self.dictation_stop {
            stop.store(true, Ordering::SeqCst);
        }
        self.task(
            "Saving shortcut bindings",
            async move {
                service.save_shortcuts(&bindings).await?;
                Ok(Update::Settings(
                    service.shortcuts().await?,
                    service.prompts().await?,
                ))
            },
            cx,
        );
    }
    fn start_capture(&mut self, cx: &mut Context<Self>) {
        if !self.can_start_meeting() {
            return;
        }
        if let Some(previous) = self.capture_setup.recording_error.take()
            && self.last_error.as_deref().is_some_and(|error| {
                error == previous
                    || error.strip_prefix("No recording saved. ") == Some(previous.as_str())
            })
        {
            self.last_error = None;
        }
        self.capture_setup.saved_warning = None;
        let stop = Arc::new(AtomicBool::new(false));
        self.capture_stop = Some(stop.clone());
        self.local_capture_activity_changed(false, cx);
        self.meeting_progress = None;
        let meeting = self.meeting.clone();
        let inspection = self.audio_inspection.clone();
        let preferences = self.audio_preferences.clone();
        let settings = self.audio_settings.clone();
        let navigation = self.navigation_generation;
        self.launch(
            "Recording — waiting for first buffers",
            Box::pin(async move {
                // Another process or an earlier save may have changed the intent.
                match settings.get().await {
                    Ok(latest) if latest != preferences => {
                        return Ok(Update::RecordingSettingsChanged(Box::new(latest)));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        return Ok(Update::Captured(Err(error.to_string()), navigation));
                    }
                }
                let result = async {
                    let devices = if preferences.meeting_audio_sources.includes_microphone() {
                        inspection
                            .devices()
                            .await
                            .map_err(|error| error.to_string())?
                    } else {
                        serde_json::Value::Null
                    };
                    let mut request = jesinia_presentation::saved_meeting(
                        &preferences,
                        &devices,
                        format!("Meeting {}", now()),
                        CaptureDuration::UserStopped,
                    )
                    .map_err(|error| error.to_string())?;
                    request.capture.app_fallback_title = true;
                    meeting
                        .capture_and_save(request, stop)
                        .await
                        .map_err(|error| error.to_string())
                }
                .await;
                Ok(Update::Captured(result, navigation))
            }),
            WorkKind::Capture,
            cx,
        );
    }
    // Use the existing workbench heartbeat. No popup exists while waiting,
    // and a dismissed popup stays closed until the next idle/active cycle.
    fn refresh_dictation_overlay(&mut self, cx: &mut Context<Self>) {
        // A completed dictation has already been saved by the service.
        if let Ok(state) = self.dictation_state.lock()
            && let Some(id) = state["receipt"]["id"].as_str()
            && !self.dictations.iter().any(|item| item.id == id)
            && let Ok(receipt) = serde_json::from_value(state["receipt"].clone())
        {
            self.dictations.insert(0, receipt);
            self.dictations.truncate(100);
        }
        let now = Instant::now();
        let busy = self.dictation_busy.lock().ok().and_then(|at| *at);
        let (name, retained) = self
            .dictation_state
            .lock()
            .ok()
            .map(|state| {
                let name = overlay_state(state["state"].as_str().unwrap_or("waiting"), busy, now);
                let retained = state["receipt"]["raw"]
                    .as_str()
                    .filter(|s| {
                        matches!(name, "retained_after_failure" | "insertion_unverified")
                            && !s.is_empty()
                    })
                    .map(str::to_owned);
                (name.to_owned(), retained)
            })
            .unwrap_or_default();
        if self.dictation_stop.is_none() || !self.feedback.visible(&name, now) {
            if let Some(overlay) = self.dictation_overlay.take() {
                let _ = overlay.update(cx, |_, window, _| window.remove_window());
            }
            return;
        }
        if let Some(overlay) = self.dictation_overlay {
            let _ = overlay.update(cx, |view, _, cx| {
                if view.name != name || view.retained != retained {
                    view.name = name;
                    view.retained = retained;
                    cx.notify();
                }
            });
            return;
        }
        let mut bounds = Bounds::centered(None, size(px(360.), px(52.)), cx);
        if let Some(display) = cx.primary_display() {
            let visible = display.visible_bounds();
            bounds.origin.y = visible.origin.y + visible.size.height - px(90.);
        }
        match cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: false,
                kind: WindowKind::PopUp,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Jesinia dictation status");
                cx.new(|_| DictationOverlay { name, retained })
            },
        ) {
            Ok(window) => self.dictation_overlay = Some(window),
            Err(error) => {
                self.status = format!("Cannot show dictation feedback: {error}");
                cx.notify();
            }
        }
    }
    fn start_dictation(&mut self, cx: &mut Context<Self>) {
        self.start_listener(false, cx);
    }

    fn restore_dictation(&mut self, cx: &mut Context<Self>) {
        if self.listener_preferences.should_restore() {
            // Startup runs before microphones and models are read, and the
            // native restore checks both afresh.
            if self.dictation_stop.is_none()
                && let Some(blocker) = self.dictation_shortcut_blocker()
            {
                self.listener_start_failed(
                    &format!("Could not restore dictation. {}", blocker.explanation()),
                    cx,
                );
            } else {
                self.start_listener(true, cx);
            }
        }
    }

    fn listener_start_failed(&mut self, message: &str, cx: &mut Context<Self>) {
        self.status = message.into();
        self.last_error = Some(self.status.clone());
        if let Ok(mut state) = self.dictation_state.lock() {
            *state = serde_json::json!({"state":"listener_failed"});
        }
        cx.notify();
    }

    fn start_listener(&mut self, silent: bool, cx: &mut Context<Self>) {
        let blocker = if silent {
            self.dictation_start_blocker()
        } else {
            self.dictation_enable_blocker()
        };
        if blocker.is_some() {
            return;
        }
        if self
            .audio_preferences
            .dictation_capture_microphones()
            .is_none()
        {
            self.listener_start_failed("Choose a microphone in Settings → Recording", cx);
            return;
        }
        let shown_microphones = (
            self.audio_preferences.microphone_uid.clone(),
            self.audio_preferences.meeting_backup_microphone_uid.clone(),
        );
        if !silent && !self.set_listener_request(true, cx) {
            return;
        }
        let models = ModelFiles::new(self.startup_root.join("models"));
        self.last_error = None;
        let listener = self.dictation_listener.clone();
        let settings = self.audio_settings.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.dictation_stop = Some(stop.clone());
        self.dictation_shutdown.store(false, Ordering::SeqCst);
        let shutdown = self.dictation_shutdown.clone();
        if let Ok(mut state) = self.dictation_state.lock() {
            *state = serde_json::json!({"state":"listener_starting"});
        }
        self.feedback = Feedback::default();
        if let Ok(mut pressed) = self.dictation_busy.lock() {
            *pressed = None;
        }
        self.launch(
            "Listening for configured hold shortcuts",
            Box::pin(async move {
                // Never listen on a microphone or backup that is no longer the saved one.
                match settings.get().await {
                    Ok(latest)
                        if (
                            latest.microphone_uid.clone(),
                            latest.meeting_backup_microphone_uid.clone(),
                        ) != shown_microphones =>
                    {
                        return Ok(Update::RecordingSettingsChanged(Box::new(latest)));
                    }
                    Ok(_) => {}
                    Err(error) => {
                        return Ok(Update::DictationStopped(Err(error.to_string())));
                    }
                }
                let result = if silent {
                    match models.check_dictation_installation() {
                        Ok(()) => listener.restore_saved_until_shutdown(stop, &shutdown).await
                            .map_err(|error| format!("Could not restore dictation. {error}")),
                        Err(error) => Err(format!("Could not restore dictation. Check the installed dictation model in Settings. {error}")),
                    }
                } else {
                    listener.run_saved_until_shutdown(stop, &shutdown).await
                        .map_err(|error| format!("Dictation stopped. {error}"))
                };
                Ok(Update::DictationStopped(result))
            }),
            WorkKind::Dictation,
            cx,
        );
    }
}

/// Reads the reservation settings; the selection itself is shared by every entry point.
fn engine_reservation(
    root: &std::path::Path,
) -> Result<
    std::sync::Arc<dyn jesinia_infrastructure::priority::PriorityReservation>,
    jesinia_infrastructure::priority::ReservationSettingsError,
> {
    use jesinia_infrastructure::priority::{ADAPTER_SETTING, FAULTS_SETTING, select_reservation};
    let setting =
        |name: &str| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned());
    select_reservation(
        setting(ADAPTER_SETTING).as_deref(),
        setting(FAULTS_SETTING).as_deref(),
        !cfg!(debug_assertions),
        root,
    )
}
#[cfg(not(feature = "performance"))]
fn performance_setting() -> anyhow::Result<()> {
    if std::env::var_os("JESINIA_PERFORMANCE_DIR").is_some() {
        anyhow::bail!(
            "JESINIA_PERFORMANCE_DIR: performance recording requires a build with --features performance"
        );
    }
    Ok(())
}
#[cfg(feature = "performance")]
use performance::setting as performance_setting;
fn main() -> anyhow::Result<()> {
    let bundle = startup::app_bundle();
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    let support = home
        .as_ref()
        .map(|home| home.join("Library/Application Support"));
    let login_settings = bundle.as_ref().and(support.as_ref()).map(|support| {
        startup::LoginSettings::new(
            support.join("Jesinia Startup/login.json"),
            Arc::new(jesinia_infrastructure::native::MainAppLoginItem),
        )
    });
    let mut arguments = std::env::args_os().skip(1).peekable();
    anyhow::ensure!(
        bundle.is_none() || login_settings.is_some() || arguments.peek().is_some(),
        "The bundled launch cannot locate startup preferences without an absolute home directory"
    );
    let startup::LaunchRoot { root, unattended } = startup::resolve_root(
        arguments,
        std::env::var_os("JESINIA_DATA_ROOT"),
        support
            .unwrap_or_else(|| "Library/Application Support".into())
            .join("Jesinia"),
        login_settings.as_ref(),
    )?;
    // Every setting is checked, and all refusals named, before anything is created.
    let (reservation, performance) = match (engine_reservation(&root), performance_setting()) {
        (Ok(reservation), Ok(performance)) => (reservation, performance),
        (reservation, performance) => {
            let problems: Vec<_> = [
                reservation.err().map(|error| error.to_string()),
                performance.err().map(|error| error.to_string()),
            ]
            .into_iter()
            .flatten()
            .collect();
            anyhow::bail!(problems.join("; "));
        }
    };
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?,
    );
    let _instance = if root.is_dir() {
        let Some(instance) = jesinia_infrastructure::native::claim_desktop(&root)? else {
            return Ok(());
        };
        Some(instance)
    } else {
        None
    };
    let database = root.join("jesinia.db");
    if let Some(bundle) = bundle {
        let schema = runtime.block_on(jesinia_database::library_schema(&database));
        if startup::maybe_show_setup(
            &root,
            bundle,
            runtime.clone(),
            schema.map_err(Into::into),
            unattended,
        )? {
            return Ok(());
        }
    }
    #[cfg(feature = "performance")]
    let performance = performance.map(performance::Recorder::start).transpose()?;
    let bridge = native_helper("jesinia-bridge", "JESINIA_NATIVE_BRIDGE");
    let (events, launch) = prepare_desktop(
        root.clone(),
        runtime,
        reservation,
        performance,
        bridge.into(),
        login_settings,
        unattended,
    )?;
    #[cfg(target_os = "macos")]
    native_lifecycle::install(events)?;
    #[cfg(not(target_os = "macos"))]
    drop(events);
    gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(ui::Icons)
        .with_restart_arguments(startup::restart_arguments(&root))
        .run(move |cx| launch(cx, true));
    Ok(())
}

struct DesktopCapture {
    bridge: PathBuf,
    #[cfg(test)]
    speech: Option<Arc<dyn SpeechProcessing>>,
    #[cfg(test)]
    voices: Option<Arc<dyn jesinia_application::processing::VoiceEmbeddings>>,
}

/// Stand-ins for the audio device, level decoding and the embedding model.
#[cfg(test)]
#[derive(Clone)]
struct TestVoice {
    player: Arc<dyn AudioPlayback>,
    screener: Arc<dyn jesinia_application::voice_review::ClipScreener>,
    embeddings: Arc<dyn VoiceEmbeddings>,
    models: Arc<dyn LocalModels>,
}

#[cfg(test)]
thread_local! {
    /// Read once by the desktop this test thread prepares next.
    static TEST_VOICE: std::cell::RefCell<Option<TestVoice>> = const { std::cell::RefCell::new(None) };
}

impl From<PathBuf> for DesktopCapture {
    fn from(bridge: PathBuf) -> Self {
        Self {
            bridge,
            #[cfg(test)]
            speech: None,
            #[cfg(test)]
            voices: None,
        }
    }
}

fn prepare_desktop(
    root: PathBuf,
    runtime: Arc<Runtime>,
    reservation: Arc<dyn jesinia_infrastructure::priority::PriorityReservation>,
    #[cfg(feature = "performance")] performance: Option<performance::Recorder>,
    #[cfg(not(feature = "performance"))] _performance: (),
    adapters: DesktopCapture,
    login_settings: Option<startup::LoginSettings>,
    unattended: bool,
) -> anyhow::Result<(
    tokio::sync::mpsc::UnboundedSender<AppEvent>,
    impl FnOnce(&mut App, bool),
)> {
    let database = root.join("jesinia.db");
    let pool = runtime.block_on(jesinia_database::open_existing(&database))?;
    let store = Arc::new(SqliteStore::new(pool));
    let storage = Arc::new(jesinia_application::storage::StorageService::new(
        store.clone(),
        store.clone(),
        Arc::new(jesinia_infrastructure::storage::LocalStorageInspection {
            root: root.clone(),
            database: root.join("jesinia.db"),
        }),
    ));
    let recording_audio = recording_audio::service(&store, &root, &database);
    let source_labels = Arc::new(jesinia_application::source_labels::SourceLabelService::new(
        store.clone(),
        store.clone(),
        store.clone(),
    ));
    let content_services = storage::ContentServices::new(
        &store,
        &root,
        &database,
        recording_audio.clone(),
        &adapters.bridge,
        &runtime,
    );
    let source = Arc::new(MacParakeetArtifacts);
    let models = Arc::new(ModelFiles::new(root.join("models")));
    let engine = Arc::new(LocalSpeech::new(
        models.clone(),
        native_helper("jesinia-model-runtime", "JESINIA_MODEL_RUNTIME"),
        reservation.clone(),
    ));
    let guarded_audio = Arc::new(jesinia_infrastructure::cleanup::GuardedAudioWrites {
        gate: jesinia_infrastructure::cleanup::StorageGate::for_database(&root.join("jesinia.db"))?,
        library: store.clone(),
        locations: store.clone(),
    });
    let cleanup = Arc::new(jesinia_application::cleanup::CleanupService::new(
        store.clone(),
        store.clone(),
        Arc::new(jesinia_infrastructure::cleanup::LocalCleanupFiles::new(
            root.clone(),
            root.join("jesinia.db"),
            models.clone(),
        )?),
    ));
    let legacy_import = Arc::new(LegacyImportService::new(
        Arc::new(jesinia_database::MacParakeetCatalog),
        source.clone(),
        guarded_audio.clone(),
    ));
    let library = Arc::new(LibraryService::new(
        store.clone(),
        guarded_audio.clone(),
        source,
    ));
    let locations = Arc::new(
        jesinia_application::audio_locations::AudioLocationService::new(
            store.clone(),
            guarded_audio.clone(),
            Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
        ),
    );
    let job_control = Arc::new(
        jesinia_application::processing_control::ProcessingControlService::new(
            store.clone(),
            store.clone(),
        ),
    );
    let recording_work = Arc::new(
        jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&database),
    );
    let folders = Arc::new(
        jesinia_application::recording_folder::RecordingFolderService::new(
            store.clone(),
            store.clone(),
            store.clone(),
            Arc::new(jesinia_infrastructure::native::LocalRecordingFolders::new(
                root.clone(),
            )),
        ),
    );
    let prepare_folder =
        jesinia_application::transcript_snapshot::PrepareRecordingFolderService::new(
            folders.clone(),
            library.as_ref().clone(),
            store.clone(),
            store.clone(),
            Arc::new(jesinia_infrastructure::native::LocalTranscriptSnapshots::new(root.clone())),
            recording_work.clone(),
        );
    let voice_engine: Arc<dyn VoiceEmbeddings> = engine.clone();
    #[cfg(test)]
    let voice_engine = adapters.voices.unwrap_or(voice_engine);
    let voice_models: Arc<dyn LocalModels> = models.clone();
    let player: Arc<dyn AudioPlayback> = Arc::new(LocalPlayback::new(
        root.join("playback"),
        adapters.bridge.clone(),
    ));
    let audition_player = player.clone();
    let screener: Arc<dyn jesinia_application::voice_review::ClipScreener> =
        Arc::new(jesinia_infrastructure::audio::LocalClipScreener);
    #[cfg(test)]
    let (voice_engine, voice_models, audition_player, screener) = match TEST_VOICE.take() {
        Some(voice) => (voice.embeddings, voice.models, voice.player, voice.screener),
        None => (voice_engine, voice_models, audition_player, screener),
    };
    let audio_identity = Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity);
    let rematch_service = RematchService::new(RematchDependencies {
        library: store.clone(),
        speakers: store.clone(),
        embeddings: voice_engine.clone(),
        models: voice_models.clone(),
        ownership: recording_work.clone(),
        work: store.clone(),
        files: audio_identity.clone(),
        history: store.clone(),
    });
    let rematch_history_service = RematchHistoryService::new(
        store.clone(),
        voice_models.clone(),
        recording_work.clone(),
        store.clone(),
        audio_identity.clone(),
    );
    let rematch_review_service = RematchReviewService::new(store.clone(), audio_identity.clone());
    let decision_executor = Arc::new(SpeakerDecisionExecutor::new(
        store.clone(),
        store.clone(),
        store.clone(),
        voice_engine.clone(),
        voice_models.clone(),
        audio_identity.clone(),
        recording_work.clone(),
    ));
    let speakers = Arc::new(SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        voice_engine,
        voice_models,
        store.clone(),
        recording_work.clone(),
        audio_identity.clone(),
    ));
    let rematch_confirm_service =
        RematchConfirmService::new(rematch_review_service.clone(), speakers.as_ref().clone());
    let voice_samples = jesinia_application::voice_review::VoiceSampleService::new(
        store.clone(),
        store.clone(),
        store.clone(),
    );
    let voice_screening = jesinia_application::voice_review::VoiceScreeningService::new(
        voice_samples.clone(),
        recording_work.clone(),
        store.clone(),
        screener,
        audio_identity.clone(),
    );
    let voice_auditions = jesinia_application::voice_review::VoiceAuditionService::new(
        voice_samples,
        recording_work.clone(),
        store.clone(),
        audition_player,
        audio_identity,
    );
    let ownership = Arc::new(
        jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(
            &root.join("jesinia.db"),
        )?,
    );
    let speech: Arc<dyn SpeechProcessing> = engine;
    #[cfg(test)]
    let speech = adapters.speech.unwrap_or(speech);
    let processing = Arc::new(ProcessingService::new(
        store.clone(),
        store.clone(),
        models.clone(),
        speech,
        store.clone(),
        ownership.clone(),
        store.clone(),
    ));
    let clusters = Arc::new(
        jesinia_application::cluster_edits::ClusterEditingService::new(
            store.clone(),
            store.clone(),
            ownership.clone(),
        ),
    );
    let recovery = Arc::new(jesinia_application::jobs::ProcessingRecoveryService::new(
        store.clone(),
        store.clone(),
        ownership.clone(),
    ));
    let settings = Arc::new(SettingsService::new(
        store.clone(),
        store.clone(),
        Arc::new(AuthorizedDictation::new(&root)),
    ));
    let playback = Arc::new(PlaybackService::new(store.clone(), player));
    let (events, requests) = tokio::sync::mpsc::unbounded_channel();
    let capture_events = events.clone();
    let capture_discovery_priority = Arc::new(CaptureDiscoveryPriority::default());
    let native = Arc::new(
        jesinia_infrastructure::native::NativeBridge::new(adapters.bridge, root.clone())
            .with_discovery_priority(capture_discovery_priority.clone())
            .with_meeting_progress(move |token, progress| {
                let _ = capture_events.send(AppEvent::MeetingProgress(token.clone(), progress));
            }),
    );
    let insertion_recovery = Arc::new(InsertionRecoveryService::new(native.clone()));
    let (listener_preferences, preference_error) = match startup::listener_preferences(&root) {
        Ok(preferences) => (preferences, None),
        Err(error) => (
            Default::default(),
            Some(format!(
                "Could not read listener startup preferences. {error}"
            )),
        ),
    };
    let mut startup_status = if unattended {
        "Ready".into()
    } else {
        match runtime.block_on(insertion_recovery.recover()) {
            Ok(report) if report.restored > 0 => format!(
                "Recovered {} interrupted clipboard paste(s)",
                report.restored
            ),
            Ok(_) => "Ready".into(),
            Err(e) => format!("Clipboard recovery needs attention: {e}"),
        }
    };
    if let Some(error) = preference_error {
        startup_status = error;
    }
    let audio_inspection = Arc::new(AudioInspectionService::new(native.clone()));
    let capture = Arc::new(CaptureService::new(native.clone(), guarded_audio.clone()));
    let capture_recovery = Arc::new(CaptureRecoveryService::new(
        native.clone(),
        store.clone(),
        store.clone(),
        guarded_audio.clone(),
    ));
    let analysis = Arc::new(jesinia_application::analysis::MeetingAnalysisService::new(
        store.clone(),
        store.clone(),
        processing.clone(),
        speakers.clone(),
        models.clone(),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
        ownership.clone(),
    ));
    #[cfg(not(test))]
    let generation = Arc::new(jesinia_infrastructure::meeting_cli::InstalledMeetingCli::new(&root));
    #[cfg(test)]
    let generation = Arc::new(lifecycle::desktop_tests::OfflineAssistance(root.clone()));
    let assistance = Arc::new(
        jesinia_application::meeting_assistance::MeetingAssistanceService::new(
            library.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            generation.clone(),
            recording_work.clone(),
        ),
    );
    let assistance_preferences = runtime.block_on(assistance.preferences())?;
    let transcript_cleanup = Arc::new(
        jesinia_application::transcripts::TranscriptCleanupService::new(
            store.clone(),
            store.clone(),
            generation.clone(),
        ),
    );
    let transcript_cleanup_consent = runtime
        .block_on(transcript_cleanup.consent())
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    let transcript_decisions = Arc::new(
        jesinia_application::transcripts::TranscriptDecisionService::new(
            store.clone(),
            store.clone(),
        ),
    );
    let (assistance_events, mut assistance_updates) = tokio::sync::mpsc::unbounded_channel();
    let meeting = Arc::new(
        jesinia_application::meeting::MeetingService::new(
            capture.clone(),
            store.clone(),
            store.clone(),
            models.clone(),
            processing.clone(),
            ownership.clone(),
        )
        .with_analysis(analysis.clone())
        .with_background_assistance(assistance.clone(), assistance_events),
    );
    let audio_settings = Arc::new(AudioSettingsService::new(store.clone(), store.clone()));
    let recognition = Arc::new(
        jesinia_application::settings::MeetingRecognitionSettingsService::new(
            store.clone(),
            store.clone(),
            models.clone(),
        ),
    );
    let audio_preferences = runtime.block_on(audio_settings.get())?;
    let shortcuts = runtime.block_on(settings.shortcuts())?;
    let dictation_state = Arc::new(Mutex::new(serde_json::json!({"state":"idle"})));
    let dictation_busy = BusyNotice::default();
    // Dictation shares the file lease, but owns a separate status snapshot.
    let dictation_capture = Arc::new(CaptureService::new(
        Arc::new(
            jesinia_infrastructure::native::NativeBridge::new(
                native.executable.clone(),
                root.clone(),
            )
            .with_discovery_priority(capture_discovery_priority.clone()),
        ),
        guarded_audio.clone(),
    ));
    let dictation = Arc::new(DictationService::new(
        dictation_capture,
        processing.clone(),
        settings.clone(),
        native.clone(),
        store.clone(),
        reservation,
    ));
    let dictation_history = Arc::new(DictationHistoryService::new(store.clone()));
    // One owner keeps the dictation model ready, with or without shortcuts.
    // Dropping the runtime at quit stops it; another library is another process.
    runtime.spawn({
        let processing = processing.clone();
        async move { processing.keep_dictation_ready(|_| {}).await }
    });
    let dictation_listener = Arc::new(
        DictationListener::new(
            native,
            settings.clone(),
            dictation,
            Arc::new(UiDictationObserver {
                state: dictation_state.clone(),
                busy: dictation_busy.clone(),
                events: events.clone(),
            }),
        )
        .following_residency_owner(),
    );
    let media = Arc::new(MediaTranscriptionService::new(
        Arc::new(MediaService::new(
            Arc::new(jesinia_infrastructure::media::YouTubeMedia {
                executable: jesinia_infrastructure::executables::youtube_downloader(),
                root: root.join("media"),
            }),
            guarded_audio.clone(),
            store.clone(),
            recording_work,
        )),
        processing.clone(),
    ));
    let models = Arc::new(ModelService::new(models));
    let records = runtime.block_on(library.list(None))?;
    let profiles = runtime.block_on(speakers.profiles())?;
    let selected_profile = profiles.first().map(|person| person.id.clone());
    // A sole person opens directly, even where only one column fits.
    let speaker_list_only = profiles.len() != 1;
    let login_snapshot = login_settings
        .as_ref()
        .map(startup::LoginSettings::snapshot);
    let (meeting_worker, meeting_events) = {
        let _entered = runtime.enter();
        MeetingProcessingWorker::start(meeting.clone(), store.clone())
    };
    let speaker_queue = {
        let _entered = runtime.enter();
        speaker_queue::SpeakerQueueController::start(
            store.clone(),
            decision_executor,
            runtime.handle().clone(),
            format!("desktop-{}", uuid::Uuid::new_v4()),
        )?
    };
    let launch = {
        let events = events.clone();
        move |cx: &mut App, native_status: bool| {
            let mut items = vec![
                MenuItem::action("Settings…", ShowSettings),
                MenuItem::action("Toggle Sidebar", ToggleSidebar),
                MenuItem::separator(),
            ];
            #[cfg(target_os = "macos")]
            if updates::available() {
                items.push(MenuItem::action("Check for Updates…", CheckForUpdates));
                items.push(MenuItem::separator());
            }
            items.push(MenuItem::action("Quit Jesinia", Quit));
            cx.set_menus([Menu {
                name: "Jesinia".into(),
                disabled: false,
                items,
            }]);
            gpui_base::init(cx);
            gpui_base::Theme::global_mut(cx).appearance = gpui_base::ThemeAppearance::Dark;
            gpui_base::Theme::global_mut(cx).tokens.colors = gpui_base::ColorTokens::dark();
            cx.bind_keys([
                KeyBinding::new("tab", NextFocus, None),
                KeyBinding::new("shift-tab", PreviousFocus, None),
                KeyBinding::new("shift-enter", SelectReviewRange, Some("ReviewSelect")),
                KeyBinding::new("shift-space", SelectReviewRange, Some("ReviewSelect")),
                KeyBinding::new(
                    "cmd-enter",
                    SaveSegmentText,
                    Some("TranscriptEditor > Input"),
                ),
                KeyBinding::new("cmd-f", FindText, None),
                KeyBinding::new("cmd-shift-f", SearchLibrary, None),
                KeyBinding::new("cmd-o", OpenAudio, None),
                KeyBinding::new("cmd-b", ToggleSidebar, None),
                KeyBinding::new("cmd-1", ShowLibrary, None),
                KeyBinding::new("cmd-2", ShowCapture, None),
                KeyBinding::new("cmd-,", ShowSettings, None),
                KeyBinding::new("cmd-3", ShowDictation, None),
                KeyBinding::new("cmd-4", ShowSpeakers, None),
                KeyBinding::new("escape", DismissPanels, None),
                KeyBinding::new("escape", DismissPanels, Some("Input")),
                KeyBinding::new("cmd-q", Quit, None),
            ]);
            let bounds = Bounds::centered(None, size(px(1240.), px(850.)), cx);
            let closing = events.clone();
            let main_window = cx
                .open_window(
                    WindowOptions {
                        window_bounds: Some(WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(560.), px(420.))),
                        ..Default::default()
                    },
                    move |window, cx| {
                        let development = cfg!(debug_assertions)
                            && std::env::current_exe().is_ok_and(|path| {
                                path.ends_with("Jesinia Dev.app/Contents/MacOS/JesiniaDesktop")
                            });
                        window.set_window_title(if development {
                            "Jesinia Dev"
                        } else {
                            "Jesinia"
                        });
                        let search = input(window, cx, "", "Search library");
                        let dictation_search =
                            input(window, cx, "", "Search recent dictations or apps");
                        let transcript_find = input(window, cx, "", "Search transcript");
                        let title = name_input(window, cx, "Recording title");
                        let person_name = name_input(window, cx, "Person's name");
                        let person_filter = name_input(window, cx, "Find a person");
                        let start = input(window, cx, "0:00", "m:ss or seconds");
                        let end = input(window, cx, "0:10", "m:ss or seconds");
                        let edit_text = cx.new(|cx| {
                            let mut state = TextareaState::new(window, cx).auto_grow(2, 6);
                            state.set_placeholder("Correct this transcript segment", window, cx);
                            state
                        });
                        let reader_editor_focus = edit_text.focus_handle(cx);
                        let storage_days = input(window, cx, "30", "Days, 1–3650");

                        let import_path =
                            input(window, cx, "", "Local audio file or meeting folder");
                        let media_url = input(window, cx, "", "YouTube video URL");
                        let profile_bundle = input(window, cx, "", "com.example.application");
                        let profile_name = input(window, cx, "", "Application name");
                        let profile_prompt = cx.new(|cx| {
                            let mut state = TextareaState::new(window, cx).auto_grow(3, 8);
                            state.set_placeholder(
                                "Keep it casual and fix punctuation.",
                                window,
                                cx,
                            );
                            state
                        });
                        let profile_executable = input(window, cx, "", "/absolute/path/to/cli");
                        let profile_arguments = input(window, cx, "[]", "Arguments");
                        let relink_path = input(window, cx, "", "Replacement audio file path");
                        let split_at = input(window, cx, "", "Meeting time, m:ss");
                        let match_score = input(window, cx, "", "Minimum similarity (-1 to 1)");
                        let match_margin = input(window, cx, "", "Minimum separation");
                        let match_examples = input(window, cx, "", "Verified reference count");
                        let playback_position = cx.new(|_| SliderState::new().max(1000.));
                        let clip_start = input(window, cx, "", "0:00");
                        let clip_end = input(window, cx, "", "Up to 0:30");
                        let focus = cx.focus_handle();
                        window.focus(&focus, cx);
                        let assistance = meeting_assistance::MeetingAssistanceView::new(
                            assistance,
                            assistance_preferences,
                            window,
                            cx,
                        );
                        let content_storage =
                            storage::ContentStorage::new(content_services, window, cx);
                        let view = cx.new(|cx| Workbench {
                            #[cfg(feature = "performance")]
                            performance,
                            runtime,
                            library,
                            folder_actions: folder_actions::FolderActions::new(
                                folders,
                                prepare_folder,
                            ),
                            legacy_import,
                            locations,
                            relink_path,
                            clusters,
                            cluster_review: None,
                            selected_clusters: vec![],
                            split_at,
                            media,
                            speakers,
                            rematch_service,
                            rematch_history_service,
                            rematch_review_service,
                            rematch_confirm_service,
                            rematch: Default::default(),
                            speaker_queue,
                            speaker_queue_view: Default::default(),
                            speaker_queue_enqueues: Default::default(),
                            #[cfg(test)]
                            speaker_queue_enqueue_hold: None,
                            queue_shutdown_started: false,
                            queue_shutdown_complete: false,
                            models,
                            processing,
                            analysis,
                            recovery,
                            pending_jobs: vec![],
                            window_processing: vec![],
                            window_processing_token: 0,
                            capture_recovery: capture_recovery::CaptureRecoveryView::new(
                                capture_recovery,
                                capture_discovery_priority,
                            ),
                            storage,
                            content_storage,
                            recording_menu: None,
                            selection: Default::default(),
                            bulk_deletion: bulk_deletion::View::new(
                                store.clone(),
                                &root,
                                &database,
                                cx,
                            ),
                            source_label_history: source_label_history::View::new(
                                source_labels.clone(),
                            ),
                            voice_samples: voice_sample_view::View::new(
                                voice_screening,
                                voice_auditions,
                            ),
                            source_label: source_label_view::View::new(source_labels, window, cx),
                            recording_audio: recording_audio::View::new(
                                recording_audio,
                                store.clone(),
                                &root,
                                &database,
                                ownership,
                                cx,
                            ),
                            cleanup,
                            cleanup_reviews: Vec::new(),
                            cleanup_selected: None,
                            storage_preview: None,
                            storage_policy: None,
                            storage_days,
                            storage_busy: false,
                            storage_show_warnings: false,
                            job_control,
                            job_monitor_running: false,
                            suggestions: vec![],
                            suggestion_review: None,
                            suggestion_summary: Default::default(),
                            recognition_restart: Default::default(),
                            match_score,
                            match_margin,
                            match_examples,
                            settings,
                            playback,
                            conversation: conversation::View::new(cx),
                            capture,
                            meeting,
                            meeting_work: meeting_processing::MeetingWork::new(
                                store,
                                meeting_worker,
                            ),
                            assistance,
                            transcript_cleanup: transcript_cleanup_view::View::new(
                                transcript_cleanup,
                                transcript_cleanup_consent,
                            ),
                            transcript_review: transcript_review::TranscriptReview::new(
                                transcript_decisions,
                                cx,
                            ),
                            meeting_plans: vec![],
                            audio_inspection,
                            audio_settings,
                            recognition: recognition_view::View::new(recognition, window, cx),
                            dictation_listener,
                            startup_root: root,
                            listener_preferences,
                            login_settings,
                            login_snapshot,
                            login_update_pending: false,
                            dictation_history,
                            insertion_recovery,
                            dictations: vec![],
                            dictation_search,
                            history_limit: 10,
                            capture_stop: None,
                            meeting_progress: None,
                            model_selection: None,
                            expanded_models: Default::default(),
                            dictation_stop: None,
                            dictation_shutdown: Arc::new(AtomicBool::new(false)),
                            quit: QuitFlow::default(),
                            dictation_overlay: None,
                            feedback: Feedback::default(),
                            dictation_state,
                            dictation_busy,
                            devices: serde_json::Value::Null,
                            dictation_setup: Default::default(),
                            capture_setup: capture_view::CaptureSetup::default(),
                            audio_preferences,
                            focus,
                            main_window: window.window_handle(),
                            heartbeat_last: Instant::now(),
                            heartbeat_max_ms: 0.,
                            heartbeat_running: false,
                            heartbeat_ticks: 0,
                            metrics_path: std::env::var_os("JESINIA_UI_METRICS").map(PathBuf::from),
                            area: Area::Library,
                            speaker_mode: SpeakerMode::Profiles,
                            library_filter: library::LibraryFilter::All,
                            recording_tab: library::RecordingTab::Transcript,
                            editing_title: false,
                            rename_focus: cx.focus_handle(),
                            person_rename_focus: cx.focus_handle(),
                            editing_segment: None,
                            transcript_find,
                            transcript_query: String::new(),
                            // Find resets the list on every edit. Measure visible rows and
                            // overscan only, keeping variable heights for wrapped segments.
                            reader_list: ListState::new(0, ListAlignment::Top, px(300.)),
                            transcript_mode: reader::TranscriptMode::Segments,
                            paragraph_list: ListState::new(0, ListAlignment::Top, px(300.)),
                            speaker_review: speaker_review::SpeakerReview::new(),
                            paragraph_matches: Default::default(),
                            reader_editor_focus,
                            editor_focus: Default::default(),
                            editor_scroll_request: Default::default(),
                            #[cfg(test)]
                            rows_built: Default::default(),
                            reader_matches: Default::default(),
                            search_generation: 0,
                            listed_query: String::new(),
                            show_media_import: false,
                            show_import_path: false,
                            show_status_details: false,
                            last_error: None,
                            failure_recovery: None,
                            confirm_action: None,
                            show_location_tools: false,
                            show_run_history: false,
                            show_timing_details: false,
                            speaker_details: None,
                            naming: Default::default(),
                            batch_naming: Default::default(),
                            speaker_eligibility: Default::default(),
                            eligibility_focus: Default::default(),
                            records,
                            detail: None,
                            profiles,
                            examples: vec![],
                            candidates: vec![],
                            recording_shortcut: None,
                            model_list: vec![],
                            shortcuts,
                            prompts: vec![],
                            selected_track: None,
                            selected_profile,
                            replacement_profile: None,
                            profiles_generation: 0,
                            examples_generation: 0,
                            voice_clip_stale: false,
                            example_recordings: Default::default(),
                            voice_counts: None,
                            counts_generation: 0,
                            me: None,
                            me_generation: 0,
                            example_groups: Default::default(),
                            show_example_details: false,
                            person_filter,
                            example_jump_generation: 0,
                            example_jump_note: None,
                            revealed_segment: None,
                            #[cfg(test)]
                            test_plays: vec![],
                            #[cfg(test)]
                            test_cluster_edits: vec![],
                            speaker_list_only,
                            sidebar_collapsed: native_status && shell::saved_sidebar_state(),
                            group_width: px(0.),
                            short_window: false,
                            library_list_only: true,
                            single_pane: false,
                            library_drawer_collapsed: native_status
                                && library::saved_drawer_state(),
                            search,
                            title,
                            person_name,
                            person_form: None,
                            start,
                            end,
                            edit_text,
                            edit_baseline: String::new(),
                            edit_blocked: None,
                            held_modifier: None,
                            import_path,
                            media_url,
                            profile_bundle,
                            profile_name,
                            profile_prompt,
                            profile_executable,
                            profile_arguments,
                            editing_prompt: false,
                            prompt_id: None,
                            prompt_route: "remote".into(),
                            status: startup_status,
                            pending: 0,
                            #[cfg(target_os = "macos")]
                            update_checking: false,
                            update_installing: false,
                            playback_abort: None,
                            playback_generation: 0,
                            playback_label: String::new(),
                            playback_position,
                            playing_source: None,
                            segment_playback: None,
                            clip_start,
                            clip_end,
                            show_clip: false,
                            render_peak_ms: 0.,
                            render_count: 0,
                            requested_recording: None,
                            navigation_generation: 0,
                        });
                        #[cfg(target_os = "macos")]
                        updates::register(view.downgrade(), window.window_handle(), cx);
                        window.on_window_should_close(cx, move |_, _| {
                            #[cfg(target_os = "macos")]
                            let _ = closing.send(AppEvent::Hide);
                            #[cfg(not(target_os = "macos"))]
                            let _ = closing.send(AppEvent::Control(Control::Quit));
                            false
                        });
                        view.update(cx, |this, cx| {
                            this.start_heartbeat(cx);
                            this.drain_meeting_events(meeting_events, cx);
                            this.refresh_capture_recovery(cx);
                            cx.spawn(async move |view, cx| {
                                while let Some(event) = assistance_updates.recv().await {
                                    if view
                                        .update(cx, |this, cx| {
                                            this.receive_automatic_assistance(event, cx)
                                        })
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            })
                            .detach();

                            #[cfg(feature = "performance")]
                            this.start_performance_observer(window, cx);
                            this.subscribe_search(cx);
                            this.subscribe_voice_clip(cx);
                            this.subscribe_person_filter(cx);
                            this.subscribe_source_label(cx);
                            this.subscribe_conversation(cx);
                            this.subscribe_content_fields(cx);
                            this.subscribe_assistance_model(cx);
                            this.subscribe_recognition_fields(cx);
                            this.watch_suggestion_summary(cx);
                            this.start_speaker_queue_updates(cx);
                            this.recognition_outdated(cx);
                            // Read-only checks, so the status menu is right
                            // before the Dictation page has been opened.
                            this.refresh_dictation_requirements(cx);
                            // The reader marks Me without People being visited.
                            this.load_me(cx);
                            // System Settings and device changes happen elsewhere.
                            cx.observe_window_activation(window, |this, window, cx| {
                                if window.is_window_active() {
                                    // Model files change outside this window.
                                    this.recognition_outdated(cx);
                                }
                                if window.is_window_active()
                                    && (this.dictation_needs_setup()
                                        || matches!(
                                            this.area,
                                            Area::Dictation
                                                | Area::Settings(SettingsTab::Dictation)
                                        ))
                                {
                                    this.refresh_dictation_requirements(cx);
                                }
                            })
                            .detach();
                            cx.subscribe(&this.playback_position, |this, _, event, cx| {
                                if matches!(event, SliderEvent::Release(_))
                                    && this.playing_source.is_some()
                                    && this.playback_source().is_some_and(|track| {
                                        Some(&track.id) == this.playing_source.as_ref()
                                    })
                                {
                                    this.play_selected_source(cx);
                                }
                                cx.notify();
                            })
                            .detach();
                            cx.on_focus_lost(window, |this, window, cx| {
                                this.focus.focus(window, cx)
                            })
                            .detach();
                        });
                        let quitting = view.downgrade();
                        cx.on_app_quit(move |cx| {
                            let _ = quitting.update(cx, |this, _| {
                                #[cfg(feature = "performance")]
                                if let Some(recorder) = this.performance.take() {
                                    recorder.finish();
                                }
                                if let Some(handle) = this.playback_abort.take() {
                                    handle.abort();
                                }
                            });
                            std::future::ready(())
                        })
                        .detach();
                        cx.new(|cx| gpui_base::Root::new(view, window, cx))
                    },
                )
                .expect("open Jesinia window");
            let view = main_window
                .read_with(cx, |root, _| {
                    root.view().clone().downcast::<Workbench>().ok()
                })
                .expect("read Jesinia window")
                .expect("read Jesinia workbench");
            Desktop::register(
                view,
                main_window.into(),
                events.clone(),
                requests,
                native_status,
                cx,
            );
            let _ = events.send(AppEvent::RestoreDictation);
            cx.activate(true);
        }
    };
    Ok((events, launch))
}

impl Workbench {
    fn using_redimnet(&self) -> bool {
        self.model_list.iter().any(|model| {
            model.id == jesinia_application::speakers::REDIMNET2_B2
                && model.verified
                && model.detail["selected_for_embeddings"] == true
        })
    }

    fn voice_pilot_settings(
        &self,
        for_selected_source: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.using_redimnet().then(|| {
            gated(
                "voice-pilot-settings",
                quiet("voice-pilot-settings", "Load ReDimNet2 pilot settings").on_click(
                    cx.listener(move |this, _, window, cx| {
                        let threshold = if for_selected_source
                            && this
                                .detail
                                .as_ref()
                                .zip(this.selected_track.as_ref())
                                .is_some_and(|(detail, id)| {
                                    detail.tracks.iter().any(|track| {
                                        &track.id == id
                                            && matches!(
                                                track.kind,
                                                TrackKind::File | TrackKind::System
                                            )
                                    })
                                }) {
                            "0.525"
                        } else {
                            "0.55"
                        };
                        this.match_score
                            .update(cx, |field, cx| field.set_value(threshold, window, cx));
                        this.match_margin
                            .update(cx, |field, cx| field.set_value("0.05", window, cx));
                        this.match_examples
                            .update(cx, |field, cx| field.set_value("2", window, cx));
                        cx.notify();
                    }),
                ),
                self.busy_blocker(),
            )
            .self_start()
        })
    }

    fn compare_interval(&mut self, cx: &mut Context<Self>) {
        let Some(recording_id) = self.detail.as_ref().map(|d| d.recording.id.clone()) else {
            self.status = "Open a recording first".into();
            cx.notify();
            return;
        };
        let Some(track_id) = self.selected_track.clone() else {
            self.status = "Choose a source first".into();
            cx.notify();
            return;
        };
        let (start_ms, end_ms) = match self.range(cx) {
            Ok(r) => r,
            Err(e) => {
                self.status = e;
                cx.notify();
                return;
            }
        };
        let policy = match (
            self.match_score.read(cx).value().parse::<f64>(),
            self.match_margin.read(cx).value().parse::<f64>(),
            self.match_examples.read(cx).value().parse::<usize>(),
        ) {
            (Ok(minimum_score), Ok(minimum_margin), Ok(minimum_examples)) => {
                jesinia_domain::recognition::MatchPolicy {
                    minimum_score,
                    minimum_margin,
                    minimum_examples,
                }
            }
            _ => {
                self.status="Enter an explicit similarity, separation, and reference count; no personal threshold has been approved".into();
                cx.notify();
                return;
            }
        };
        let service = self.speakers.clone();
        let token = self.next_review_request();
        self.task(
            "Comparing voices locally; no enrollment",
            async move {
                let suggestion = service
                    .suggest(SuggestSpeakerInput {
                        recording_id,
                        track_id,
                        start_ms,
                        end_ms,
                        policy,
                    })
                    .await?;
                Ok(Update::SuggestionReview(
                    token,
                    true,
                    Ok(Box::new(service.review_suggestion(&suggestion.id).await?)),
                ))
            },
            cx,
        );
    }
    fn suggestion_panel(&self, cx: &mut Context<Self>) -> Div {
        let mut panel=div().flex().flex_col().gap_3()
            .child(section_heading("Identity comparisons"))
            .child(supporting("Comparisons are predictions. Listen before confirming a transcript identity. Confirmation never adds a voice reference."));
        if !self.profiles.is_empty() {
            let people = div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(self.profiles.iter().map(|person| {
                    let id = person.id.clone();
                    choice(
                        format!("comparison-person-{}", person.id),
                        person.name.clone(),
                        self.replacement_profile.as_ref() == Some(&person.id),
                    )
                    .accessibility_label(format!("Replacement identity: {}", person.name))
                    .border_color(rgb(BORDER))
                    .debug_selector({
                        let id = person.id.clone();
                        move || format!("comparison-person-{id}")
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.replacement_profile = Some(id.clone());
                        cx.notify();
                    }))
                }));
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label("Replacement identity"))
                    .child(people),
            );
        }
        let Some(detail) = &self.detail else {
            return panel.child(supporting(
                "Open a recording in Library to compare or review its voices.",
            ));
        };
        let recording_id = detail.recording.id.clone();
        panel = panel.children(self.unread_decision("review-unrefreshed", cx));
        if let Some(review) = &self.suggestion_review {
            panel = panel.child(self.comparison_review(review, cx));
        }
        panel = panel
            .child(format!(
                "Recording: {} · audio: {}",
                display::title(&detail.recording),
                self.selected_track
                    .as_deref()
                    .and_then(|id| detail.tracks.iter().find(|t| t.id == id))
                    .map(|t| library::track_name(&t.kind).to_owned())
                    .unwrap_or_else(|| "none".into())
            ))
            .child(supporting(
                "From the start of this source: m:ss or h:mm:ss, such as 1:05.25. Plain numbers are seconds.",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Start"))
                            .child(field(&self.start)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("End"))
                            .child(field(&self.end)),
                    ),
            )
            .child(supporting(
                "Choose how closely a voice must match and how many examples to use.",
            ))
            .children(self.voice_pilot_settings(true, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Similarity"))
                            .child(field(&self.match_score)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Separation"))
                            .child(field(&self.match_margin)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Reference count"))
                            .child(field(&self.match_examples)),
                    ),
            )
            .child(
                button("compare-voice", "Compare clip")
                    .self_start()
                    .on_click(cx.listener(|this, _, _, cx| this.compare_interval(cx))),
            )
            .child(
                button("load-suggestions", "Show saved comparisons")
                    .self_start()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.read_comparisons(recording_id.clone(), cx);
                    })),
            );
        for suggestion in self.suggestions.iter().rev().take(20) {
            let id = suggestion.id.clone();
            let name = suggestion
                .decision
                .suggested_profile
                .as_ref()
                .and_then(|id| self.profiles.iter().find(|p| &p.id == id))
                .map(|p| p.name.as_str())
                .unwrap_or("Unknown");
            panel = panel.child(
                button(
                    format!("review-{}", suggestion.id),
                    format!(
                        "Review {name} · {} in source · {}",
                        clock::range(suggestion.start_ms, suggestion.end_ms),
                        display::when(&suggestion.created_at)
                    ),
                )
                .self_start()
                .on_click(cx.listener(move |this, _, _, cx| this.read_review(id.clone(), cx))),
            );
        }
        if self.suggestions.len() > 20 {
            panel = panel.child("Showing the 20 most recent comparisons.");
        }
        panel
    }

    fn comparison_review(&self, review: &SpeakerSuggestionReview, cx: &mut Context<Self>) -> Div {
        let mut panel = div()
            .debug_selector(|| "comparison-review".into())
            .flex()
            .flex_col()
            .gap_3()
            .child(
                quiet("back-to-recording", "‹ Back to recording")
                    .debug_selector(|| "back-to-recording".into())
                    .self_start()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.navigate(Area::Library, cx);
                        this.library_list_only = false;
                    })),
            );
        if let Some(notice) = self.speaker_eligibility_failure_notice(
            "eligibility-retry-comparison",
            "eligibility-retry-comparison-button",
            cx,
        ) {
            panel = panel.child(notice);
        }
        let suggestion = &review.suggestion;
        let resolved = suggestion
            .resolutions
            .last()
            .is_some_and(|r| r.action != "undo");
        let proposed = suggestion
            .decision
            .suggested_profile
            .as_ref()
            .and_then(|id| self.profiles.iter().find(|p| &p.id == id));
        let heading = if resolved {
            "Comparison reviewed".to_owned()
        } else if let Some(person) = proposed {
            format!("Possible match · {}", person.name)
        } else {
            "No clear match".to_owned()
        };
        panel = panel.child(section_heading(heading));
        if let Some(note) = suggestion_summary::outcome_note(review, &self.profiles) {
            panel = panel.child(supporting(note));
        }
        if self.deciding() {
            panel = panel.child(caption("Saving your decision…"));
        }
        if let Some(reason) = suggestion_summary::reason_for(suggestion) {
            panel = panel.child(supporting(reason));
        }
        let independent = suggestion.decision.reference_scoring
            == jesinia_domain::recognition::ReferenceScoring::StrongestIndependent;
        if self.show_status_details {
            let references = suggestion.policy.minimum_examples;
            panel = panel.child(caption(format!(
                "Minimum similarity {:.3} · Minimum separation {:.3} · Minimum {} {}",
                suggestion.policy.minimum_score,
                suggestion.policy.minimum_margin,
                if independent { "meetings" } else { "examples" },
                if independent {
                    references.max(2)
                } else {
                    references
                },
            )));
        }
        for candidate in &suggestion.decision.candidates {
            let name = self
                .profiles
                .iter()
                .find(|p| p.id == candidate.profile_id)
                .map(|p| p.name.as_str())
                .unwrap_or("Deleted profile");
            let noun = if candidate.examples == 1 {
                "example"
            } else {
                "examples"
            };
            let mut description = if suggestion.recognition.is_some() {
                format!(
                    "{name} · {}",
                    suggestion_summary::recordings_of_evidence(candidate.examples)
                )
            } else if independent {
                format!(
                    "{name} · Verified clips from {} {}",
                    candidate.examples,
                    if candidate.examples == 1 {
                        "meeting"
                    } else {
                        "meetings"
                    },
                )
            } else {
                format!("{name} · {} verified {noun}", candidate.examples)
            };
            if self.show_status_details {
                description.push_str(&format!(
                    " · Similarity {:.3} (not a probability)",
                    candidate.score
                ));
            }
            panel = panel.child(caption(description));
        }
        let play = PlayAudioInput {
            recording_id: suggestion.recording_id.clone(),
            track_id: suggestion.track_id.clone(),
            start_ms: suggestion.start_ms,
            duration_ms: suggestion.end_ms - suggestion.start_ms,
        };
        panel = panel.child(
            button("play-comparison", "Play voice clip")
                .self_start()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let service = this.playback.clone();
                    let input = play.clone();
                    this.playback_task(
                        "Playing voice clip",
                        async move {
                            service.play(input).await?;
                            Ok(Update::Message("Comparison playback complete".into()))
                        },
                        cx,
                    );
                })),
        );
        let resolution = |action: &str, segment_id: Option<String>| ResolveSuggestionInput {
            id: suggestion.id.clone(),
            review_revision: review.review_revision.clone(),
            action: action.into(),
            segment_id,
            profile_id: self.replacement_profile.clone(),
        };
        if resolved {
            use jesinia_application::speakers::SuggestionOutcome as Outcome;
            match review.outcome {
                Outcome::LineGone { .. } => return panel,
                Outcome::Applied {
                    can_undo: false, ..
                }
                | Outcome::Changed {
                    can_undo: false, ..
                } => {
                    return panel.child(supporting(
                        "To undo this decision, first undo the newer edit to that line.",
                    ));
                }
                _ => {}
            }
            let undo = resolution("undo", None);
            return panel.child(
                button("undo-comparison", "Undo comparison decision")
                    .debug_selector(|| "undo-comparison".into())
                    .disabled(self.deciding())
                    .self_start()
                    .on_click(cx.listener(move |this, _, _, cx| this.decide(undo.clone(), cx))),
            );
        }
        let reject = resolution("reject", None);
        panel = panel.child(
            button("reject-comparison", "Reject this comparison")
                .debug_selector(|| "reject-comparison".into())
                .disabled(self.deciding())
                .self_start()
                .on_click(cx.listener(move |this, _, _, cx| this.decide(reject.clone(), cx))),
        );
        if review.eligible_segments.is_empty() {
            panel=panel.child("There are no covered Current segments without a speaker decision. You can edit assignments in the transcript.");
        }
        for segment in &review.eligible_segments {
            let accept = resolution("accept", Some(segment.id.clone()));
            let replace = resolution("replace", Some(segment.id.clone()));
            let mut row = div()
                .p_3()
                .flex()
                .flex_col()
                .gap_2()
                .bg(rgb(PANEL))
                .child(segment.text.clone())
                .child(if segment.evidence["uncertain_speech"] == true {
                    "Some words may be inaccurate. Listen before choosing a speaker."
                } else {
                    "Confirming a speaker leaves the transcript unchanged."
                });
            if let Some(profile_id) = suggestion.decision.suggested_profile.as_deref() {
                let id = format!("accept-comparison-{}", segment.id);
                let blocker = self
                    .deciding()
                    .then_some(Blocker::SavingDecision)
                    .or_else(|| self.suggestion_eligibility_blocker(profile_id, &segment.id));
                row = row.child(
                    self.eligibility_gated(
                        id.clone(),
                        button(id, "I listened — confirm speaker")
                            .debug_selector(|| "accept-comparison".into())
                            .self_start()
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.decide(accept.clone(), cx)),
                            ),
                        blocker,
                        cx,
                    ),
                );
            }
            if let Some(profile_id) = self.replacement_profile.as_deref() {
                let id = format!("replace-comparison-{}", segment.id);
                let blocker = self
                    .deciding()
                    .then_some(Blocker::SavingDecision)
                    .or_else(|| self.suggestion_eligibility_blocker(profile_id, &segment.id));
                row = row.child(
                    self.eligibility_gated(
                        id.clone(),
                        button(
                            id,
                            format!(
                                "I listened — assign {} to this speech",
                                self.profiles
                                    .iter()
                                    .find(|p| p.id.as_str() == profile_id)
                                    .map(|p| p.name.as_str())
                                    .unwrap_or("selected person")
                            ),
                        )
                        .debug_selector(|| "replace-comparison".into())
                        .self_start()
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.decide(replace.clone(), cx)),
                        ),
                        blocker,
                        cx,
                    ),
                );
            }
            panel = panel.child(row);
        }
        panel
    }
}

impl Workbench {
    fn inspect_clusters(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            self.status = "Open a recording first".into();
            cx.notify();
            return;
        };
        let Some(track) = self.selected_track.clone() else {
            return;
        };
        let service = self.clusters.clone();
        let input = jesinia_application::cluster_edits::InspectClustersInput {
            recording_id: detail.recording.id.clone(),
            track_id: track,
            run_id: None,
        };
        self.task(
            "Inspecting source-scoped anonymous speakers",
            async move { Ok(Update::Clusters(service.inspect(input).await?)) },
            cx,
        );
    }
    fn edit_clusters(
        &mut self,
        edit: jesinia_application::cluster_edits::ClusterEdit,
        cx: &mut Context<Self>,
    ) {
        if self.busy() {
            self.status =
                "Wait for the current background operation before editing clusters".into();
            cx.notify();
            return;
        }
        let Some(review) = &self.cluster_review else {
            return;
        };
        if self.selected_track.as_deref() != Some(review.track_id.as_str()) {
            self.status = "Inspect clusters for the selected source first".into();
            cx.notify();
            return;
        }
        let input = jesinia_application::cluster_edits::EditClustersInput {
            recording_id: review.recording_id.clone(),
            run_id: review.run_id.clone(),
            edit,
        };
        #[cfg(test)]
        self.test_cluster_edits.push(input.edit.clone());
        let service = self.clusters.clone();
        let track = review.track_id.clone();
        self.task(
            "Saving derived cluster edit; raw result preserved",
            async move {
                let run = service.edit(input).await?;
                Ok(Update::Clusters(
                    service
                        .inspect(jesinia_application::cluster_edits::InspectClustersInput {
                            recording_id: run.recording_id,
                            track_id: track,
                            run_id: Some(run.id),
                        })
                        .await?,
                ))
            },
            cx,
        );
    }
    fn cluster_panel(&self, cx: &mut Context<Self>) -> Div {
        use jesinia_application::cluster_edits::ClusterEdit;
        let mut panel=div().flex().flex_col().gap_3().child(section_heading("Anonymous speaker clusters"))
            .child(supporting("Split or merge voices within one source. This creates a derived result and does not enroll or name a person."))
            .child(gated("inspect-clusters",button("inspect-clusters","Inspect latest clusters for selected source").on_click(cx.listener(|this,_,_,cx|this.inspect_clusters(cx))),
                if self.detail.is_none(){Some(Blocker::NoRecordingOpen)}else{self.selected_track.is_none().then_some(Blocker::NoSourceSelected)}).self_start());
        let Some(review) = self
            .cluster_review
            .as_ref()
            .filter(|r| self.selected_track.as_deref() == Some(r.track_id.as_str()))
        else {
            return panel;
        };
        if let Some(detail) = self
            .detail
            .as_ref()
            .filter(|d| d.recording.id == review.recording_id)
        {
            let source = detail
                .tracks
                .iter()
                .find(|t| t.id == review.track_id)
                .map(|t| library::track_name(&t.kind).to_owned())
                .unwrap_or_else(|| "unavailable".into());
            panel = panel.child(format!(
                "Recording: {} · source: {}",
                display::title(&detail.recording),
                source
            ));
        }
        panel = panel.child(format!(
            "{} · {} voices",
            model_name(&review.model),
            review.clusters.len()
        ));
        for cluster in &review.clusters {
            let id = cluster.id.clone();
            let mut row = div().flex().flex_col().gap_2().p_3().bg(rgb(PANEL)).child(
                button(
                    format!("choose-cluster-{}", cluster.id),
                    format!(
                        "{}{} · {} intervals · {} speech · {} meeting time",
                        if self.selected_clusters.contains(&cluster.id) {
                            "✓ "
                        } else {
                            ""
                        },
                        anonymous_label(&cluster.id),
                        cluster.interval_count,
                        clock::format(cluster.speech_ms),
                        clock::range(cluster.start_ms, cluster.end_ms)
                    ),
                )
                .self_start()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.selected_clusters.contains(&id) {
                        this.selected_clusters.retain(|v| v != &id)
                    } else {
                        this.selected_clusters.push(id.clone())
                    }
                    cx.notify();
                })),
            );
            if let Some(preview) = &cluster.preview {
                let preview = preview.clone();
                row = row.child(
                    button(
                        format!("preview-cluster-{}", cluster.id),
                        "Play a sample of this voice",
                    )
                    .self_start()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let service = this.playback.clone();
                        let input = preview.clone();
                        this.playback_task(
                            "Playing anonymous cluster evidence",
                            async move {
                                service.play(input).await?;
                                Ok(Update::Message("Cluster playback complete".into()))
                            },
                            cx,
                        );
                    })),
                );
            } else {
                row = row.child(
                    "No safely aligned, nonoverlapping preview; inspect the original track.",
                );
            }
            panel = panel.child(row);
        }
        panel=panel.child("Select one cluster to split at an explicit meeting time; select two or more to merge.")
            .child(supporting("Split at a meeting time: m:ss or h:mm:ss, such as 1:05.25. Milliseconds are no longer accepted as a plain number."))
            .child(field(&self.split_at))
            .child(gated("split-cluster",button("split-cluster","Split selected anonymous cluster").on_click(cx.listener(|this,_,_,cx|{
                let Some(speaker)=this.selected_clusters.first().filter(|_|this.selected_clusters.len()==1).cloned() else{this.status="Select exactly one cluster".into();cx.notify();return};
                let Some(at_ms)=clock::parse(&this.split_at.read(cx).value()) else{this.status="Enter the meeting time as m:ss or h:mm:ss. A number without a colon isn’t read as milliseconds or seconds.".into();cx.notify();return};
                this.edit_clusters(ClusterEdit::Split{speaker,at_ms},cx);
            })),self.busy_blocker().or_else(||(self.selected_clusters.len()!=1).then_some(Blocker::SelectOneCluster))).self_start())
            .child(gated("merge-clusters",button("merge-clusters","Merge selected anonymous clusters").on_click(cx.listener(|this,_,_,cx|{this.edit_clusters(ClusterEdit::Merge{speakers:this.selected_clusters.clone()},cx)})),
                self.busy_blocker().or_else(||(self.selected_clusters.len()<2).then_some(Blocker::SelectTwoClusters))).self_start());
        if review.can_undo {
            panel = panel.child(
                gated(
                    "undo-cluster-edit",
                    button("undo-cluster-edit", "Undo latest cluster edit").on_click(
                        cx.listener(|this, _, _, cx| this.edit_clusters(ClusterEdit::Undo, cx)),
                    ),
                    self.busy_blocker(),
                )
                .self_start(),
            );
        }
        panel
    }
}

impl Workbench {
    fn fingerprint_audio(&mut self, cx: &mut Context<Self>) {
        let (Some(detail), Some(track)) = (&self.detail, self.selected_track.clone()) else {
            return;
        };
        let input = jesinia_application::audio_locations::FingerprintAudioInput {
            recording_id: detail.recording.id.clone(),
            track_id: track,
        };
        let service = self.locations.clone();
        let library = self.library.clone();
        self.task(
            "Hashing selected source without modifying audio",
            async move {
                let track = service.fingerprint(input).await?;
                Ok(Update::detail(library.show(&track.recording_id).await?))
            },
            cx,
        );
    }
    fn relink_audio(&mut self, dry_run: bool, cx: &mut Context<Self>) {
        let (Some(detail), Some(track)) = (&self.detail, self.selected_track.clone()) else {
            return;
        };
        let input = jesinia_application::audio_locations::RelinkAudioInput {
            recording_id: detail.recording.id.clone(),
            track_id: track,
            path: PathBuf::from(self.relink_path.read(cx).value().to_string()),
            dry_run,
        };
        let service = self.locations.clone();
        let library = self.library.clone();
        self.task(
            "Verifying replacement audio content",
            async move {
                let report = service.relink(input).await?;
                if report.dry_run {
                    Ok(Update::Message(
                        "Replacement is byte-identical. Locator was not changed.".into(),
                    ))
                } else {
                    Ok(Update::detail(
                        library.show(&report.track.recording_id).await?,
                    ))
                }
            },
            cx,
        );
    }
}
#[cfg(test)]
mod tests {
    // Named imports: a glob would also bring in gpui's `test` macro.
    use super::{
        Arc, BUSY_NOTICE, BusyNotice, DictationObserver, Duration, Instant, Mutex,
        UiDictationObserver, overlay_state,
    };

    #[test]
    fn legacy_dictation_failure_shows_the_message() {
        assert_eq!(
            super::dictation_error(
                r#"capability operation failed: {"event":"failed","message":"Text retained"}"#
            ),
            "Text retained"
        );
        assert_eq!(super::dictation_error("No audio"), "No audio");
    }

    #[test]
    fn overlay_is_absent_while_waiting_and_expires_after_a_result() {
        let now = Instant::now();
        let mut feedback = super::Feedback::default();
        for name in ["idle", "waiting", "disabled"] {
            assert!(!feedback.visible(name, now));
        }
        for name in ["starting", "listening", "transcribing", "busy"] {
            assert!(feedback.visible(name, now));
            assert!(feedback.visible(name, now + Duration::from_secs(30)));
        }
        for name in ["retained_after_failure", "insertion_unverified"] {
            assert!(feedback.visible(name, now));
            assert!(feedback.visible(name, now + Duration::from_secs(9)));
            assert!(!feedback.visible(name, now + Duration::from_secs(10)));
        }
        for name in ["inserted", "cancelled", "failed"] {
            assert!(feedback.visible(name, now));
            assert!(!feedback.visible(name, now + Duration::from_secs(2)));
            assert!(!feedback.visible(name, now + Duration::from_secs(3)));
        }
        assert!(feedback.visible("starting", now + Duration::from_secs(4)));
    }
    #[test]
    fn busy_notice_outlasts_a_result_that_arrives_before_the_next_refresh() {
        let state = Arc::new(Mutex::new(serde_json::json!({"state":"transcribing"})));
        let busy = BusyNotice::default();
        let (events, mut notifications) = tokio::sync::mpsc::unbounded_channel();
        let observer = UiDictationObserver {
            state: state.clone(),
            busy: busy.clone(),
            events,
        };
        let shown = |after| {
            let latest = state.lock().unwrap()["state"].as_str().unwrap().to_owned();
            let pressed = *busy.lock().unwrap();
            overlay_state(&latest, pressed, Instant::now() + after).to_owned()
        };
        for name in ["busy", "inserted"] {
            observer.event(serde_json::json!({"state":name}));
        }
        assert_eq!(shown(Duration::ZERO), "busy");
        assert_eq!(shown(BUSY_NOTICE), "inserted");
        assert!(matches!(
            notifications.try_recv(),
            Ok(super::AppEvent::DictationActivityChanged(_))
        ));
        observer.event(serde_json::json!({"state":"inserted","receipt":{"raw":"private fixture"}}));
        assert!(notifications.try_recv().is_err());
        observer.event(serde_json::json!({"state":"busy"}));
        observer.event(serde_json::json!({"state":"starting"}));
        assert_eq!(shown(Duration::ZERO), "starting");
    }
}
