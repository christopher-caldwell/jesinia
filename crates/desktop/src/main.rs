mod activity;
mod analysis;
mod capture_view;
mod dictation_view;
mod display;
mod job_control;
mod library;
mod meeting_assistance;
#[cfg(target_os = "macos")]
mod native_popup;
#[cfg(feature = "performance")]
mod performance;
mod reader;
mod settings_view;
mod shell;
mod speaker_view;
mod startup;
mod storage;
mod ui;
#[cfg(target_os = "macos")]
mod updates;
use gpui::{div, prelude::*, px, rgb, size, *};
use gpui_base::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_base::slider::{SliderEvent, SliderState};
use parakeet_application::{capture::*, dictation::*, processing::*, settings::*, speakers::*, *};
use parakeet_database::SqliteStore;
use parakeet_domain::*;
use parakeet_infrastructure::{
    artifacts::MacParakeetArtifacts, audio::LocalPlayback, executables::native_helper,
    models::ModelFiles, speech::LocalSpeech, transformation::AuthorizedCli,
};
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
    Assistance(Box<meeting_assistance::Change>),
    DictationPreload(bool),
    Clusters(parakeet_application::cluster_edits::ClusterReview),
    CopyText(String),
    LibrarySearch(u64, Vec<Recording>),
    TitleSaved(reader::Document),
    Imported(ImportReport, Option<String>),
    Transcribed(Result<reader::Document, String>, Option<Vec<ModelInfo>>),
    Detail(reader::Document),
    Profiles(Vec<SpeakerProfile>),
    PersonSaved(String, Vec<SpeakerProfile>),
    Examples(String, Vec<VoiceExampleSummary>),
    Candidates(String, Vec<EnrollmentCandidate>),
    RefreshSelected,
    SegmentSaved(String),
    Models(Vec<ModelInfo>),
    DictationStopped(Result<(), String>),
    Dictations(Vec<DictationReceipt>),
    Message(String),
    Jobs(Vec<ProcessingRun>),
    StoragePreview(
        Result<
            (
                Arc<parakeet_application::storage::RetentionPreview>,
                Vec<parakeet_application::cleanup::CleanupReview>,
            ),
            String,
        >,
    ),
    CleanupReviews(
        Result<
            (
                Vec<parakeet_application::cleanup::CleanupReview>,
                Option<parakeet_application::cleanup::CleanupReview>,
            ),
            String,
        >,
    ),
    StoragePolicySaved(Result<parakeet_application::storage::RetentionPolicySnapshot, String>),
    Recovered(
        parakeet_application::jobs::ProcessingRecoveryReport,
        Vec<ProcessingRun>,
    ),
    Suggestions(String, Vec<SpeakerSuggestion>),
    SuggestionReview(SpeakerSuggestionReview),
    Settings(Vec<gestures::Shortcut>, Vec<PromptProfile>),
    Devices(Result<serde_json::Value, String>),
    RecentMeetings(Result<Vec<Recording>, String>),
    AudioPreferencesSaved(Result<AudioPreferences, String>),
    Captured(Result<reader::Document, String>, Option<String>),
    MeetingFinalized(Result<reader::Document, String>, Option<String>),
    MeetingPlans(
        Vec<(
            Recording,
            parakeet_application::meeting::MeetingFinalization,
        )>,
    ),
}
struct Workbench {
    #[cfg(feature = "performance")]
    performance: Option<performance::Recorder>,
    runtime: Arc<Runtime>,
    library: Arc<LibraryService>,
    locations: Arc<parakeet_application::audio_locations::AudioLocationService>,
    relink_path: Entity<InputState>,
    clusters: Arc<parakeet_application::cluster_edits::ClusterEditingService>,
    cluster_review: Option<parakeet_application::cluster_edits::ClusterReview>,
    selected_clusters: Vec<String>,
    split_at: Entity<InputState>,
    media: Arc<MediaTranscriptionService>,
    speakers: Arc<SpeakerService>,
    models: Arc<ModelService>,
    processing: Arc<ProcessingService>,
    analysis: Arc<parakeet_application::analysis::MeetingAnalysisService>,
    recovery: Arc<parakeet_application::jobs::ProcessingRecoveryService>,
    pending_jobs: Vec<ProcessingRun>,
    storage: Arc<parakeet_application::storage::StorageService>,
    cleanup: Arc<parakeet_application::cleanup::CleanupService<SqliteStore, SqliteStore>>,
    cleanup_reviews: Vec<parakeet_application::cleanup::CleanupReview>,
    cleanup_selected: Option<parakeet_application::cleanup::CleanupReview>,
    storage_preview: Option<Arc<parakeet_application::storage::RetentionPreview>>,
    storage_policy: Option<parakeet_application::storage::RetentionPolicySnapshot>,
    storage_days: Entity<InputState>,
    storage_busy: bool,
    storage_show_warnings: bool,
    job_control: Arc<parakeet_application::processing_control::ProcessingControlService>,
    job_monitor_running: bool,
    suggestions: Vec<SpeakerSuggestion>,
    suggestion_review: Option<SpeakerSuggestionReview>,
    match_score: Entity<InputState>,
    match_margin: Entity<InputState>,
    match_examples: Entity<InputState>,
    settings: Arc<SettingsService>,
    playback: Arc<PlaybackService>,
    capture: Arc<CaptureService>,
    meeting: Arc<parakeet_application::meeting::MeetingService>,
    assistance: meeting_assistance::MeetingAssistanceView,
    meeting_plans: Vec<(
        Recording,
        parakeet_application::meeting::MeetingFinalization,
    )>,
    audio_inspection: Arc<AudioInspectionService>,
    audio_settings: Arc<AudioSettingsService>,
    dictation_listener: Arc<DictationListener>,
    dictation_history: Arc<DictationHistoryService>,
    insertion_recovery: Arc<InsertionRecoveryService>,
    dictations: Vec<DictationReceipt>,
    dictation_search: Entity<InputState>,
    history_limit: usize,
    capture_stop: Option<Arc<AtomicBool>>,
    dictation_preload: Option<bool>,
    dictation_stop: Option<Arc<AtomicBool>>,
    dictation_overlay: Option<WindowHandle<DictationOverlay>>,
    feedback: Feedback,
    dictation_state: Arc<Mutex<serde_json::Value>>,
    dictation_busy: BusyNotice,
    devices: serde_json::Value,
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
    editing_segment: Option<String>,
    transcript_find: Entity<InputState>,
    transcript_query: String,
    show_transcript_find: bool,
    reader_list: ListState,
    reader_editor_focus: FocusHandle,
    reader_matches: std::rc::Rc<Vec<usize>>,
    search_generation: u64,
    show_media_import: bool,
    show_import_path: bool,
    show_status_details: bool,
    last_error: Option<String>,
    confirm_action: Option<shell::ConfirmAction>,
    show_location_tools: bool,
    show_run_history: bool,
    show_word_evidence: bool,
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
    sidebar_collapsed: bool,
    library_list_only: bool,
    search: Entity<InputState>,
    title: Entity<InputState>,
    person_name: Entity<InputState>,
    person_form: Option<speaker_view::PersonForm>,
    start: Entity<InputState>,
    end: Entity<InputState>,
    edit_text: Entity<TextareaState>,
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
    clip_start: Entity<InputState>,
    clip_end: Entity<InputState>,
    show_clip: bool,
    render_peak_ms: f64,
    render_count: u64,
    segment_page: usize,
    requested_recording: Option<String>,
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
        .px_2()
        .py_2()
        .bg(rgb(SIDEBAR))
        .rounded_md()
        .child(Input::new(input))
}
impl Workbench {
    fn task(
        &mut self,
        label: &str,
        future: impl Future<Output = anyhow::Result<Update>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.launch(label, Box::pin(future), false, cx);
    }
    fn playback_task(
        &mut self,
        label: &str,
        future: impl Future<Output = anyhow::Result<Update>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        self.stop_playback(cx);
        self.playback_label = label.to_owned();
        self.launch(label, Box::pin(future), true, cx);
    }
    fn stop_playback(&mut self, cx: &mut Context<Self>) {
        self.playing_source = None;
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
        playback: bool,
        cx: &mut Context<Self>,
    ) {
        if self.update_installing {
            return;
        }
        self.status = label.into();
        self.pending += 1;
        self.monitor_jobs(cx);
        self.start_heartbeat(cx);
        cx.notify();
        let handle = self.runtime.spawn(future);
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
                }

                match result {
                    Ok(Ok(update)) => {
                        match update {
                            Update::Clusters(review) => {
                                if this.requested_recording.as_deref()==Some(review.recording_id.as_str()) && this.selected_track.as_deref()==Some(review.track_id.as_str()) {
                                    let id=review.recording_id.clone();this.cluster_review=Some(review);this.selected_clusters.clear();
                                    let library=this.library.clone();this.task("Reloading derived speaker attribution",async move{Ok(Update::detail(library.show(&id).await?))},cx);
                                }
                            }
                            Update::Examples(profile_id, examples) => {
                                if this.selected_profile.as_deref() == Some(profile_id.as_str()) {
                                    this.examples = examples;
                                }
                            }
                            Update::Candidates(recording,c) => {if this.requested_recording.as_deref()==Some(recording.as_str()){this.candidates = c;}},
                            Update::StoragePreview(result) => {this.storage_busy=false;match result {Ok((preview,reviews))=>{this.storage_policy=Some(preview.saved_policy.clone());this.storage_preview=Some(preview);if let Some(selected)=&this.cleanup_selected {this.cleanup_selected=reviews.iter().find(|r|r.id==selected.id).cloned();}this.cleanup_reviews=reviews;},Err(error)=>{this.last_error=Some(error);this.status="Storage inspection failed; no files changed".into();cx.notify();return;}}},
                            Update::CleanupReviews(result) => {this.storage_busy=false; match result {Ok((reviews,selected))=> {this.cleanup_reviews=reviews;this.cleanup_selected=selected;if let Some(r)=&this.cleanup_selected {this.status=format!("{} · {} files · no space reclaimed",storage::cleanup_state_label(r.state),r.files.len());if !r.errors.is_empty() {this.last_error=Some(r.errors.join("; "));}}else{this.status="No files qualified for this bounded review; no files moved".into();}},Err(error)=>{this.last_error=Some(error);this.status="Cleanup request failed; inspect saved reviews before retrying".into();}}cx.notify();return;},
                            Update::StoragePolicySaved(result) => {this.storage_busy=false;match result {Ok(policy)=>{this.storage_policy=Some(policy);this.storage_preview=None;this.status="Preview policy saved. No files were removed; refresh to inspect it.".into();},Err(error)=>{this.last_error=Some(error);this.status="Preview policy could not be saved; refresh before retrying".into();}}cx.notify();return;},
                            Update::Jobs(jobs) => {this.pending_jobs = jobs;this.load_meeting_plans(cx);},
                            Update::MeetingPlans(plans) => this.meeting_plans = plans,
                            Update::MeetingFinalized(result, warning) => {
                                this.load_meeting_plans(cx);
                                match result {Ok(d)=>this.receive_detail(d),Err(e)=>{this.status=e.clone();this.last_error=Some(e);cx.notify();return;}}
                                if let Some(warning)=warning {this.status=warning.clone();this.last_error=Some(warning);cx.notify();return;}
                            },
                            Update::Recovered(report, jobs) => {
                                this.pending_jobs = jobs;
                                this.load_meeting_plans(cx);
                                this.status = format!("{} interrupted tasks recovered · {} active · {} need review",report.interrupted.len(),report.active.len(),report.unmanaged.len());
                                cx.notify(); return;
                            }
                            Update::Suggestions(recording, suggestions) => {
                                if this.requested_recording.as_deref() == Some(recording.as_str()) {this.suggestions=suggestions;}
                            }
                            Update::SuggestionReview(review) => {
                                if this.requested_recording.as_deref() == Some(review.suggestion.recording_id.as_str()) {
                                    let id=review.suggestion.recording_id.clone();
                                    if let Some(row)=this.suggestions.iter_mut().find(|r|r.id==review.suggestion.id){*row=review.suggestion.clone();}else{this.suggestions.push(review.suggestion.clone());}
                                    this.suggestion_review=Some(review);
                                    let library=this.library.clone();
                                    this.task("Reloading current transcript",async move {Ok(Update::detail(library.show(&id).await?))},cx);
                                }
                            }
                            Update::RefreshSelected | Update::SegmentSaved(_) => {
                                if let Update::SegmentSaved(id) = update
                                    && this.editing_segment.as_deref() == Some(id.as_str()) { this.editing_segment = None; }
                                if let Some(id) = this.requested_recording.clone() {
                                    let library = this.library.clone();
                                    this.task(
                                        "Reloading saved corrections",
                                        async move { Ok(Update::detail(library.show(&id).await?)) },
                                        cx,
                                    );
                                }
                            }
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
                            }
                            Update::AudioPreferencesSaved(result) => {
                                this.capture_setup.saving = false;
                                match result {
                                    Ok(preferences) => {
                                        this.audio_preferences = preferences;
                                        this.capture_setup.preference_error = None;
                                    }
                                    Err(error) => {
                                        this.capture_setup.preference_error =
                                            Some(format!("Couldn’t save recording settings. {error}"));
                                    }
                                }
                            }
                            Update::Captured(result, warning) => {
                                this.capture_stop = None;
                                match result {
                                    Ok(d) => {
                                        this.editing_title=false;this.editing_segment=None;this.segment_page=0;
                                        this.recording_tab=library::RecordingTab::Transcript;
                                        this.show_transcript_find=false;this.transcript_query.clear();
                                        this.cluster_review=None;this.selected_clusters.clear();this.candidates.clear();
                                        this.suggestions.clear();this.suggestion_review=None;
                                        this.reader_list.reset(0);
                                        this.library_filter=library::LibraryFilter::All;
                                        let _=cx.update_window(this.main_window,|_,window,cx|{
                                            this.reset_recording_inputs(&d.recording.id, window, cx);
                                            this.search.update(cx,|input,cx|input.set_value("",window,cx));
                                        });
                                        this.requested_recording = Some(d.recording.id.clone());
                                        this.selected_track = d
                                            .tracks
                                            .iter()
                                            .find(|t| t.available)
                                            .map(|t| t.id.clone());
                                        if let Some(row) =
                                            this.records.iter_mut().find(|r| r.id == d.recording.id)
                                        {
                                            *row = d.recording.clone();
                                        }
                                        this.receive_detail(d);
                                        this.area = Area::Library;
                                        this.library_list_only = false;
                                        this.reload(cx);
                                        if let Some(warning)=warning {this.status=warning.clone();this.last_error=Some(warning);cx.notify();return;}
                                    }
                                    Err(e) => {
                                        this.capture_setup.recording_error = Some(e.clone());
                                        this.status = e;
                                        cx.notify();
                                        return;
                                    }
                                }
                            }
                            Update::Assistance(change) => { this.status = "Ready".into(); this.receive_assistance(*change, cx); cx.notify(); return; }
                            Update::CopyText(text) => {cx.write_to_clipboard(ClipboardItem::new_string(text));this.status="Transcript copied".into();cx.notify();return;},
                            Update::LibrarySearch(generation,r) => {if generation==this.search_generation {this.records=r;}},
                            Update::TitleSaved(d) => {if let Some(row)=this.records.iter_mut().find(|r|r.id==d.recording.id){*row=d.recording.clone();}
                                if this.requested_recording.as_deref()==Some(d.recording.id.as_str()){this.editing_title=false;this.receive_detail(d);}},
                            Update::Imported(report, previous) => {
                                this.finish_audio_import(report, previous, cx);
                                return;
                            },
                            Update::Transcribed(result, models) => {
                                if let Some(models) = models { this.model_list = models; }
                                match result {
                                    Ok(detail) => {
                                        let has_transcript = !detail.segments.is_empty();
                                        if has_transcript && this.area == Area::Library
                                            && this.recording_tab == library::RecordingTab::Audio
                                            && this.requested_recording.as_ref() == Some(&detail.recording.id)
                                        {
                                            this.recording_tab = library::RecordingTab::Transcript;
                                        }
                                        this.receive_detail(detail);
                                        this.status = if has_transcript { "Transcript ready" } else { "No speech was transcribed" }.into();
                                    }
                                    Err(message) => {
                                        this.status = "Transcription couldn’t finish".into();
                                        this.last_error = Some(message);
                                    }
                                }
                                cx.notify();
                                return;
                            },
                            Update::Detail(d) => this.receive_detail(d),
                            Update::PersonSaved(id, profiles) => {
                                this.person_form = None;
                                this.profiles = profiles;
                                this.selected_profile = Some(id.clone());
                                this.examples.clear();
                                this.load_examples(id, cx);
                            }
                            Update::Profiles(p) => {
                                if this
                                    .selected_profile
                                    .as_ref()
                                    .is_some_and(|id| !p.iter().any(|p| p.id == *id))
                                {
                                    this.selected_profile = None;
                                    this.examples.clear();
                                }
                                this.profiles = p;
                                if let Some(id) = this.selected_profile.clone() {
                                    this.load_examples(id, cx);
                                }
                            }
                            Update::Models(m) => this.model_list = m,
                            Update::Dictations(receipts) => this.dictations = receipts,
                            Update::DictationPreload(enabled) => this.dictation_preload = Some(enabled),
                            Update::DictationStopped(result) => {
                                this.dictation_stop = None;
                                if let Ok(mut state) = this.dictation_state.lock() {
                                    *state = serde_json::json!({"state":"disabled"});
                                }
                                if let Some(overlay) = this.dictation_overlay.take() {
                                    let _ =
                                        overlay.update(cx, |_, window, _| window.remove_window());
                                }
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
                            Update::Settings(s, p) => {
                                this.shortcuts = s;
                                this.prompts = p;
                            }
                            Update::Message(m) => {
                                this.status = m;
                                cx.notify();
                                return;
                            }
                        }
                        this.status = "Ready".into();
                    }
                    Ok(Err(e)) => {if e.chain().any(|cause|matches!(cause.downcast_ref::<ProcessingError>(),Some(ProcessingError::Cancelled(_)))){this.status="Processing cancelled. Source audio and saved chunks are retained.".into();}else{this.status=format!("Failed: {e:#}");this.last_error=Some(this.status.clone());}},
                    Err(e) => {this.status=format!("Background task failed: {e}");this.last_error=Some(this.status.clone());},
                };
                cx.notify();
            });
        })
        .detach();
    }
    fn reload(&mut self, cx: &mut Context<Self>) {
        let lib = self.library.clone();
        self.search_generation += 1;
        let generation = self.search_generation;
        let search = self.search.read(cx).value().to_string();
        self.task(
            "Loading library",
            async move {
                Ok(Update::LibrarySearch(
                    generation,
                    lib.list(if search.is_empty() {
                        None
                    } else {
                        Some(&search)
                    })
                    .await?,
                ))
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
        self.area = Area::Library;
        self.library_list_only = false;
        self.detail = None;
        self.assistance.change_recording();
        self.reader_matches = Default::default();
        self.reader_list.reset(0);
        self.cluster_review = None;
        self.selected_clusters.clear();
        self.suggestions.clear();
        self.suggestion_review = None;
        self.candidates.clear();
        self.selected_track = None;
        self.segment_page = 0;
        self.editing_title = false;
        self.editing_segment = None;
        self.recording_tab = library::RecordingTab::Transcript;
        self.transcript_query.clear();
        self.reset_reader_rows(true);
        self.requested_recording = Some(id.clone());
        let lib = self.library.clone();
        self.task(
            "Opening recording",
            async move { Ok(Update::detail(lib.show(&id).await?)) },
            cx,
        );
    }
    fn range(&self, cx: &App) -> Result<(i64, i64), String> {
        let a = speaker_view::parse_seconds(&self.start.read(cx).value())
            .ok_or("Enter a start time in seconds.")?;
        let b = speaker_view::parse_seconds(&self.end.read(cx).value())
            .ok_or("Enter an end time in seconds.")?;
        if a < 0 || b <= a || b - a > 30_000 {
            return Err("Choose an end after the start, up to 30 seconds later.".into());
        }
        Ok((a, b))
    }
    fn play(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.detail else {
            return;
        };
        let Some(track) = self.selected_track.clone() else {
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
        let id = d.recording.id.clone();
        let service = self.playback.clone();
        self.playback_task(
            "Playing source interval",
            async move {
                service
                    .play(PlayAudioInput {
                        recording_id: id.to_string(),
                        track_id: track.to_string(),
                        start_ms: a,
                        duration_ms: b - a,
                    })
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
        self.task(
            "Processing locally; navigation remains available",
            async move {
                service.run(request).await?;
                Ok(Update::detail(lib.show(&id).await?))
            },
            cx,
        );
    }
    fn refresh_profiles(&mut self, cx: &mut Context<Self>) {
        let service = self.speakers.clone();
        self.task(
            "Loading speaker profiles",
            async move { Ok(Update::Profiles(service.profiles().await?)) },
            cx,
        );
    }
    fn load_examples(&mut self, profile_id: String, cx: &mut Context<Self>) {
        let service = self.speakers.clone();
        self.task(
            "Loading verified examples",
            async move {
                let examples = service.examples(Some(&profile_id)).await?;
                Ok(Update::Examples(profile_id, examples))
            },
            cx,
        );
    }
}
impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let began = Instant::now();
        let compact = compact_nav(window.viewport_size().width);
        let sidebar = self.sidebar(window.viewport_size().width, cx);
        let mut content = div()
            .id("area-content")
            .min_w_0()
            .p(if compact { px(12.) } else { px(20.) })
            .flex()
            .flex_col()
            .gap_3();
        if matches!(
            self.area,
            Area::Capture | Area::Dictation | Area::Speakers | Area::Jobs | Area::Settings(_)
        ) {
            content = content
                .w_full()
                .max_w(workspace_width() + px(40.))
                .self_center();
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
                content = content.child(self.storage_view(cx));
            }
            Area::Jobs => {
                let actions =
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(button("refresh-jobs", "Refresh").self_start().on_click(
                            cx.listener(|this, _, _, cx| {
                                let service = this.recovery.clone();
                                this.task(
                                    "Reading pending jobs",
                                    async move { Ok(Update::Jobs(service.pending().await?)) },
                                    cx,
                                );
                            }),
                        ))
                        .child(
                            button("recover-jobs", "Check for interrupted work")
                                .self_start()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let service = this.recovery.clone();
                                    this.task(
                                        "Checking for interrupted work",
                                        async move {
                                            let report = service.recover().await?;
                                            Ok(Update::Recovered(report, service.pending().await?))
                                        },
                                        cx,
                                    );
                                })),
                        );
                content = content.child(page_title("Processing")).child(actions);
                if !self.pending_jobs.is_empty() {
                    content =
                        content.child(caption(format!("{} in progress", self.pending_jobs.len())));
                } else if self.meeting_plans.is_empty() {
                    content = content.child(caption(
                        "No work in progress. You can retry a transcript from its recording.",
                    ));
                }
                if !self.meeting_plans.is_empty() {
                    content = content.child(section_heading("Unfinished meeting transcripts"));
                }
                for (recording, plan) in &self.meeting_plans {
                    content = content.child(self.meeting_card(recording, plan, true, cx));
                }
                for run in &self.pending_jobs {
                    content = content.child(self.processing_job(run, cx));
                }
            }
            Area::Settings(SettingsTab::Models) => {
                let mut models = div().flex().flex_col().gap_3();
                if let Some(progress) = self.models.download_progress() {
                    models = models.child(format!(
                        "Downloading {} · file {}/{} · {:.1} / {} MB",
                        model_name(&progress.model),
                        progress.file_index,
                        progress.total_files,
                        progress.downloaded_bytes as f64 / 1_000_000.,
                        progress
                            .total_bytes
                            .map(|n| format!("{:.1}", n as f64 / 1_000_000.))
                            .unwrap_or_else(|| "unknown".into())
                    ));
                }
                for m in &self.model_list {
                    let id = m.id.clone();
                    let verify_id = m.id.clone();
                    let select_id = m.id.clone();
                    let embedding_id = m.id.clone();
                    let remove_id = m.id.clone();
                    models = models.child(
                        settings_panel()
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px(15.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(ui::model_name(&m.id).to_owned()),
                                    )
                                    .child(pill(
                                        if m.verified {
                                            "Ready offline"
                                        } else if m.installed {
                                            "Needs verification"
                                        } else {
                                            "Not downloaded"
                                        },
                                        if m.verified { SUCCESS } else { MUTED },
                                    )),
                            )
                            .child(caption(format!(
                                "{} · {}",
                                display::label(&m.category),
                                m.bytes
                                    .map(|b| format!("{:.0} MB", b as f64 / 1_000_000.))
                                    .unwrap_or("Size not specified".into())
                            )))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .when(m.detail["selected"] == true, |row| {
                                        row.child(pill("Selected for processing", ACCENT))
                                    })
                                    .when(m.detail["selected_for_embeddings"] == true, |row| {
                                        row.child(pill("Selected for voice examples", SUCCESS))
                                    }),
                            )
                            .when(self.show_status_details, |row| {
                                row.child(caption(format!(
                                    "Revision {} · {}",
                                    m.revision, m.license
                                )))
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        primary(format!("select-{}", m.id), "Use model")
                                            .disabled(
                                                !m.verified
                                                    || m.detail["selected"] == true
                                                    || self.busy(),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let service = this.models.clone();
                                                let id = select_id.clone();
                                                this.task(
                                                    "Selecting model",
                                                    async move {
                                                        service.select(&id).await?;
                                                        Ok(Update::Models(service.list().await?))
                                                    },
                                                    cx,
                                                );
                                            })),
                                    )
                                    .when(m.detail["provides_voice_embeddings"] == true, |row| {
                                        row.child(
                                            button(
                                                format!("embedding-{}", m.id),
                                                "Use for voice examples",
                                            )
                                            .disabled(
                                                !m.verified
                                                    || m.detail["selected_for_embeddings"] == true
                                                    || self.busy(),
                                            )
                                            .on_click(
                                                cx.listener(move |this, _, _, cx| {
                                                    let service = this.models.clone();
                                                    let id = embedding_id.clone();
                                                    this.task(
                                                        "Selecting embedding model",
                                                        async move {
                                                            service.select_embedding(&id).await?;
                                                            Ok(Update::Models(
                                                                service.list().await?,
                                                            ))
                                                        },
                                                        cx,
                                                    );
                                                }),
                                            ),
                                        )
                                    })
                                    .child(
                                        danger(format!("remove-model-{}", m.id), "Remove…")
                                            .disabled(!m.installed || self.busy())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.confirm_action =
                                                    Some(shell::ConfirmAction::RemoveModel(
                                                        remove_id.clone(),
                                                    ));
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        primary(format!("install-{}", m.id), "Download")
                                            .disabled(m.installed || self.busy())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let service = this.models.clone();
                                                let id = id.clone();
                                                this.task(
                                                    "Downloading local model",
                                                    async move {
                                                        service.install(&id).await?;
                                                        Ok(Update::Models(service.list().await?))
                                                    },
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        button(format!("verify-{}", m.id), "Verify files")
                                            .disabled(!m.installed || self.busy())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                let service = this.models.clone();
                                                let id = verify_id.clone();
                                                this.task(
                                                    "Verifying model files",
                                                    async move {
                                                        service.verify(&id).await?;
                                                        Ok(Update::Models(service.list().await?))
                                                    },
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    );
                }
                content = content.child(settings_group(
                    "Local models",
                    "Choose models for transcription, speaker detection and voice examples.",
                    models,
                ));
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
                content = content.child(self.meeting_assistance_settings(cx));
                let mut profiles = settings_panel().child(caption("Your original words are saved. Check the instructions and provider before allowing a tool to send text off this Mac."));
                for (index, p) in self.prompts.iter().enumerate() {
                    let profile = p.clone();
                    let revoke = p.clone();
                    profiles = profiles.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                button(
                                    ("edit-prompt", index),
                                    format!(
                                        "Edit {} · {} · {}",
                                        p.application_name,
                                        display::label(&p.route),
                                        if p.authorized && p.enabled {
                                            "On"
                                        } else if p.authorized {
                                            "Off"
                                        } else {
                                            "Not authorized"
                                        }
                                    ),
                                )
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.profile_prompt.update(cx, |state, cx| {
                                            state.set_value(profile.prompt.clone(), window, cx)
                                        });
                                        this.editing_prompt = true;
                                        this.prompt_id = Some(profile.id.clone());
                                        this.prompt_route = profile.route.clone();
                                        for (entity, value) in [
                                            (&this.profile_bundle, profile.bundle_id.clone()),
                                            (&this.profile_name, profile.application_name.clone()),
                                            (&this.profile_executable, profile.executable.clone()),
                                            (
                                                &this.profile_arguments,
                                                serde_json::to_string(&profile.arguments)
                                                    .unwrap_or_default(),
                                            ),
                                        ] {
                                            entity
                                                .update(cx, |s, cx| s.set_value(value, window, cx));
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(button(("revoke-prompt", index), "Revoke").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    let mut p = revoke.clone();
                                    p.authorized = false;
                                    p.enabled = false;
                                    let service = this.settings.clone();
                                    this.task(
                                        "Revoking AI route",
                                        async move {
                                            service.save_prompt(&p).await?;
                                            Ok(Update::Settings(
                                                service.shortcuts().await?,
                                                service.prompts().await?,
                                            ))
                                        },
                                        cx,
                                    );
                                }),
                            )),
                    );
                }
                profiles =
                    profiles.child(button("new-prompt", "Set up an app").self_start().on_click(
                        cx.listener(|this, _, window, cx| {
                            this.profile_prompt
                                .update(cx, |state, cx| state.set_value("", window, cx));
                            this.editing_prompt = true;
                            this.prompt_id = None;
                            this.prompt_route = "remote".into();
                            for entity in [
                                &this.profile_bundle,
                                &this.profile_name,
                                &this.profile_executable,
                            ] {
                                entity.update(cx, |s, cx| s.set_value("", window, cx));
                            }
                            this.profile_arguments
                                .update(cx, |s, cx| s.set_value("[]", window, cx));
                            cx.notify();
                        }),
                    ));
                content = content.child(settings_group("Writing assistance", "Transcription and speaker detection run on this Mac. Choose how to rewrite dictation for each app.", profiles));
                if self.editing_prompt {
                    let editor = settings_panel().child("Application bundle identifier").child(field(&self.profile_bundle))
                .child("Application name").child(field(&self.profile_name))
                .child("Your transformation prompt").child(div().p_2().bg(rgb(SIDEBAR)).child(Textarea::new(&self.profile_prompt)))
                .child("AI CLI executable (absolute path)").child(field(&self.profile_executable))
                .child("CLI arguments (JSON array, no shell expansion)").child(field(&self.profile_arguments))
                .child(button("prompt-route",format!("Route: {} · click to change",self.prompt_route)).self_start().on_click(cx.listener(|this,_,_,cx|{this.prompt_route=if this.prompt_route=="remote"{"local"}else{"remote"}.into();cx.notify();})))
                .child("Declare local only if you have verified that the CLI runs inference on this device. A remote route may send your transcript to its provider.")
                .child(div().flex().flex_wrap().gap_2()
                    .child(button("save-prompt-draft","Save disabled draft").on_click(cx.listener(|this,_,_,cx|this.save_prompt(false,cx))))
                    .child(button("authorize-prompt","Authorize this route & save").on_click(cx.listener(|this,_,_,cx|this.save_prompt(true,cx))))
                    .child(quiet("close-prompt","Close").on_click(cx.listener(|this,_,_,cx|{this.editing_prompt=false;cx.notify();}))));
                    content = content.child(settings_group(
                        "App settings",
                        "Review how this app should handle your dictation.",
                        editor,
                    ));
                }
            }
        }
        if self.area != Area::Library {
            content = div()
                .id("area-scroll")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_y_scroll()
                .child(content);
        }
        self.render_count += 1;
        self.render_peak_ms = self
            .render_peak_ms
            .max(began.elapsed().as_secs_f64() * 1000.);
        div()
            .id("workbench-root")
            .role(Role::Application)
            .aria_label("Parakeet Local")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &NextFocus, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &PreviousFocus, window, cx| window.focus_prev(cx)))
            .on_action(cx.listener(|this, _: &SearchLibrary, window, cx| {
                this.area = Area::Library;
                this.library_list_only = true;
                this.search.focus_handle(cx).focus(window, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SaveSegmentText, _, cx| this.save_segment_text(cx)))
            .on_action(cx.listener(|this, _: &FindText, window, cx| {
                if this.area == Area::Dictation {
                    this.dictation_search.focus_handle(cx).focus(window, cx);
                } else if this.area == Area::Library
                    && this.detail.is_some()
                    && (!single_library_pane(window.viewport_size().width, this.sidebar_collapsed)
                        || !this.library_list_only)
                {
                    this.show_transcript_find = true;
                    this.transcript_find.focus_handle(cx).focus(window, cx);
                } else {
                    this.area = Area::Library;
                    this.library_list_only = true;
                    this.search.focus_handle(cx).focus(window, cx);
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
                if this.recording_shortcut.is_some() {
                    this.recording_shortcut = None;
                    this.held_modifier = None;
                    cx.notify();
                    return;
                }
                this.person_form = None;
                this.confirm_action = None;
                if this.show_transcript_find {
                    this.show_transcript_find = false;
                    this.transcript_query.clear();
                    this.refresh_reader_matches();
                    this.transcript_find
                        .update(cx, |input, cx| input.set_value("", window, cx));
                }
                this.editing_title = false;
                this.editing_segment = None;
                this.reset_reader_rows(false);
                this.show_media_import = false;
                this.show_import_path = false;
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &Quit, _, cx| cx.quit()))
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
                    .child(content)
                    .child(self.status_bar(cx)),
            )
    }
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
    parakeet_local,
    [
        NextFocus,
        PreviousFocus,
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
            "retained_after_failure" => self.since.is_some_and(|start| {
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
    let detail = message
        .trim_start_matches("capability operation failed: ")
        .trim();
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
struct UiDictationObserver(Arc<Mutex<serde_json::Value>>, BusyNotice);
impl DictationObserver for UiDictationObserver {
    fn event(&self, event: serde_json::Value) {
        let name = event["state"].as_str();
        if let Ok(mut busy) = self.1.lock() {
            match name {
                Some("busy") => *busy = Some(Instant::now()),
                // A new recording, or a cancellation, supersedes the notice.
                Some("starting" | "cancelled") => *busy = None,
                _ => {}
            }
        }
        if name != Some("busy")
            && let Ok(mut state) = self.0.lock()
        {
            *state = event;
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
        if self.capture_stop.is_some() {
            self.status = "A capture session is already active".into();
            cx.notify();
            return;
        }
        let mut request = match parakeet_presentation::saved_meeting(
            &self.audio_preferences,
            format!("Meeting {}", now()),
            7200,
        ) {
            Ok(request) => request,
            Err(error) => {
                self.status = error.to_string();
                cx.notify();
                return;
            }
        };
        request.capture.app_fallback_title = true;
        let stop = Arc::new(AtomicBool::new(false));
        self.capture_stop = Some(stop.clone());
        let meeting = self.meeting.clone();
        let lib = self.library.clone();
        self.task(
            "Recording — waiting for first buffers",
            async move {
                let (id, warning) = match meeting.record(request, stop).await {
                    Ok(report) => (Some(report.recording_id), None),
                    Err(error) => (
                        error.retained_recording_id().map(str::to_owned),
                        Some(error.to_string()),
                    ),
                };
                let result = match id {
                    Some(id) => lib
                        .show(&id)
                        .await
                        .map(reader::Document::new)
                        .map_err(|e| e.to_string()),
                    None => Err(warning.clone().unwrap_or_else(|| "Recording failed".into())),
                };
                Ok(Update::Captured(result, warning))
            },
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
                    .filter(|s| name == "retained_after_failure" && !s.is_empty())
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
                window.set_window_title("Parakeet dictation status");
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
        if self.dictation_stop.is_some() {
            return;
        }
        let Some(uid) = self.audio_preferences.microphone_uid.clone() else {
            self.status = "Choose a microphone in Settings → Recording".into();
            cx.notify();
            return;
        };
        self.last_error = None;
        let listener = self.dictation_listener.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.dictation_stop = Some(stop.clone());
        if let Ok(mut state) = self.dictation_state.lock() {
            *state = serde_json::json!({"state":"waiting"});
        }
        self.feedback = Feedback::default();
        if let Ok(mut pressed) = self.dictation_busy.lock() {
            *pressed = None;
        }
        self.task(
            "Listening for configured hold shortcuts",
            async move {
                let result = listener
                    .run(uid, stop)
                    .await
                    .map_err(|error| format!("Dictation stopped. {error}"));
                Ok(Update::DictationStopped(result))
            },
            cx,
        );
    }
}

/// Reads the reservation settings; the selection itself is shared by every entry point.
fn engine_reservation(
    root: &std::path::Path,
) -> Result<
    std::sync::Arc<dyn parakeet_infrastructure::priority::PriorityReservation>,
    parakeet_infrastructure::priority::ReservationSettingsError,
> {
    use parakeet_infrastructure::priority::{ADAPTER_SETTING, FAULTS_SETTING, select_reservation};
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
    if std::env::var_os("PARAKEET_PERFORMANCE_DIR").is_some() {
        anyhow::bail!(
            "PARAKEET_PERFORMANCE_DIR: performance recording requires a build with --features performance"
        );
    }
    Ok(())
}
#[cfg(feature = "performance")]
use performance::setting as performance_setting;
fn main() -> anyhow::Result<()> {
    let root = startup::data_root()?;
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
    let database = root.join("parakeet.db");
    if let Some(bundle) = startup::app_bundle() {
        let schema = runtime.block_on(parakeet_database::library_schema(&database));
        if !matches!(schema, Ok(parakeet_database::LibrarySchema::Ready)) {
            startup::show_setup(root, bundle, runtime, schema.map_err(Into::into));
            return Ok(());
        }
    }
    #[cfg(feature = "performance")]
    let performance = performance.map(performance::Recorder::start).transpose()?;
    #[cfg(not(feature = "performance"))]
    let () = performance;
    let pool = runtime.block_on(parakeet_database::open_existing(&database))?;
    let store = Arc::new(SqliteStore::new(pool));
    let storage = Arc::new(parakeet_application::storage::StorageService::new(
        store.clone(),
        store.clone(),
        Arc::new(parakeet_infrastructure::storage::LocalStorageInspection {
            root: root.clone(),
            database: root.join("parakeet.db"),
        }),
    ));
    let source = Arc::new(MacParakeetArtifacts);
    let models = Arc::new(ModelFiles::new(root.join("models")));
    let engine = Arc::new(LocalSpeech::new(
        models.clone(),
        native_helper("parakeet-model-runtime", "PARAKEET_MODEL_RUNTIME"),
        reservation.clone(),
    ));
    let guarded_audio = Arc::new(parakeet_infrastructure::cleanup::GuardedAudioWrites {
        gate: parakeet_infrastructure::cleanup::StorageGate::for_database(
            &root.join("parakeet.db"),
        )?,
        library: store.clone(),
        locations: store.clone(),
    });
    let cleanup = Arc::new(parakeet_application::cleanup::CleanupService::new(
        store.clone(),
        store.clone(),
        Arc::new(parakeet_infrastructure::cleanup::LocalCleanupFiles::new(
            root.clone(),
            root.join("parakeet.db"),
            models.clone(),
        )?),
    ));
    let library = Arc::new(LibraryService::new(
        store.clone(),
        guarded_audio.clone(),
        source,
    ));
    let locations = Arc::new(
        parakeet_application::audio_locations::AudioLocationService::new(
            store.clone(),
            guarded_audio.clone(),
            Arc::new(parakeet_infrastructure::audio::LocalAudioIdentity),
        ),
    );
    let job_control = Arc::new(
        parakeet_application::processing_control::ProcessingControlService::new(
            store.clone(),
            store.clone(),
        ),
    );
    let speakers = Arc::new(SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        engine.clone(),
        models.clone(),
    ));
    let ownership = Arc::new(
        parakeet_infrastructure::jobs::FileProcessingOwnership::for_database(
            &root.join("parakeet.db"),
        )?,
    );
    let processing = Arc::new(ProcessingService::new(
        store.clone(),
        store.clone(),
        models.clone(),
        engine,
        store.clone(),
        ownership.clone(),
        store.clone(),
    ));
    let clusters = Arc::new(
        parakeet_application::cluster_edits::ClusterEditingService::new(
            store.clone(),
            store.clone(),
            ownership.clone(),
        ),
    );
    let recovery = Arc::new(parakeet_application::jobs::ProcessingRecoveryService::new(
        store.clone(),
        store.clone(),
        ownership.clone(),
    ));
    let settings = Arc::new(SettingsService::new(
        store.clone(),
        store.clone(),
        Arc::new(AuthorizedCli),
    ));
    let playback = Arc::new(PlaybackService::new(
        store.clone(),
        Arc::new(LocalPlayback {
            root: root.join("playback"),
            native_player: native_helper("parakeet-bridge", "PARAKEET_NATIVE_BRIDGE"),
        }),
    ));
    let native = Arc::new(parakeet_infrastructure::native::NativeBridge::new(
        native_helper("parakeet-bridge", "PARAKEET_NATIVE_BRIDGE"),
        root.clone(),
    ));
    let insertion_recovery = Arc::new(InsertionRecoveryService::new(native.clone()));
    let startup_status = match runtime.block_on(insertion_recovery.recover()) {
        Ok(report) if report.restored > 0 => format!(
            "Recovered {} interrupted clipboard paste(s)",
            report.restored
        ),
        Ok(_) => "Ready".into(),
        Err(e) => format!("Clipboard recovery needs attention: {e}"),
    };
    let audio_inspection = Arc::new(AudioInspectionService::new(native.clone()));
    let capture = Arc::new(CaptureService::new(native.clone(), guarded_audio.clone()));
    let analysis = Arc::new(parakeet_application::analysis::MeetingAnalysisService::new(
        store.clone(),
        store.clone(),
        processing.clone(),
        speakers.clone(),
        models.clone(),
        Arc::new(parakeet_infrastructure::audio::LocalAudioIdentity),
        ownership.clone(),
    ));
    let assistance = Arc::new(
        parakeet_application::meeting_assistance::MeetingAssistanceService::new(
            library.clone(),
            store.clone(),
            store.clone(),
            store.clone(),
            Arc::new(parakeet_infrastructure::meeting_cli::InstalledMeetingCli::default()),
        ),
    );
    let assistance_preferences = runtime.block_on(assistance.preferences())?;
    let (assistance_events, mut assistance_updates) = tokio::sync::mpsc::unbounded_channel();
    let meeting = Arc::new(
        parakeet_application::meeting::MeetingService::new(
            capture.clone(),
            store.clone(),
            store.clone(),
            models.clone(),
            processing.clone(),
            ownership,
        )
        .with_analysis(analysis.clone())
        .with_background_assistance(assistance.clone(), assistance_events),
    );
    let audio_settings = Arc::new(AudioSettingsService::new(store.clone(), store.clone()));
    let audio_preferences = runtime.block_on(audio_settings.get())?;
    let shortcuts = runtime.block_on(settings.shortcuts())?;
    let dictation_state = Arc::new(Mutex::new(serde_json::json!({"state":"idle"})));
    let dictation_busy = BusyNotice::default();
    let dictation = Arc::new(DictationService::new(
        capture.clone(),
        processing.clone(),
        settings.clone(),
        native.clone(),
        store.clone(),
        reservation,
    ));
    let dictation_history = Arc::new(DictationHistoryService::new(store.clone()));
    let dictation_listener = Arc::new(DictationListener::new(
        native,
        settings.clone(),
        dictation,
        Arc::new(UiDictationObserver(
            dictation_state.clone(),
            dictation_busy.clone(),
        )),
    ));
    let media = Arc::new(MediaTranscriptionService::new(
        Arc::new(MediaService::new(
            Arc::new(parakeet_infrastructure::media::YouTubeMedia {
                executable: parakeet_infrastructure::executables::youtube_downloader(),
                root: root.join("media"),
            }),
            guarded_audio.clone(),
            store.clone(),
        )),
        processing.clone(),
    ));
    let models = Arc::new(ModelService::new(models));
    let records = runtime.block_on(library.list(None))?;
    let profiles = runtime.block_on(speakers.profiles())?;
    gpui_platform::application()
        .with_assets(ui::Icons)
        .with_restart_arguments(startup::restart_arguments(&root))
        .run(move |cx: &mut App| {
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
            items.push(MenuItem::action("Quit Parakeet Local", Quit));
            cx.set_menus([Menu {
                name: "Parakeet Local".into(),
                disabled: false,
                items,
            }]);
            gpui_base::init(cx);
            gpui_base::Theme::global_mut(cx).appearance = gpui_base::ThemeAppearance::Dark;
            gpui_base::Theme::global_mut(cx).tokens.colors = gpui_base::ColorTokens::dark();
            cx.bind_keys([
                KeyBinding::new("tab", NextFocus, None),
                KeyBinding::new("shift-tab", PreviousFocus, None),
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
                                path.ends_with(
                                    "Parakeet Local Dev.app/Contents/MacOS/ParakeetLocal",
                                )
                            });
                        window.set_window_title(if development {
                            "Parakeet Local Dev"
                        } else {
                            "Parakeet Local"
                        });
                        let search = input(window, cx, "", "Search library");
                        let dictation_search =
                            input(window, cx, "", "Search recent dictations or apps");
                        let transcript_find = input(window, cx, "", "Find in this transcript");
                        let title = input(window, cx, "", "Recording title");
                        let person_name = input(window, cx, "", "Person's name");
                        let start = input(window, cx, "0", "Start in seconds");
                        let end = input(window, cx, "10", "End in seconds");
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
                            state.set_placeholder("Transformation prompt", window, cx);
                            state
                        });
                        let profile_executable = input(window, cx, "", "/absolute/path/to/cli");
                        let profile_arguments = input(window, cx, "[]", "Arguments");
                        let relink_path = input(window, cx, "", "Replacement audio file path");
                        let split_at = input(window, cx, "", "Meeting-time split in ms");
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
                        let view = cx.new(|_| Workbench {
                            #[cfg(feature = "performance")]
                            performance,
                            runtime,
                            library,
                            locations,
                            relink_path,
                            clusters,
                            cluster_review: None,
                            selected_clusters: vec![],
                            split_at,
                            media,
                            speakers,
                            models,
                            processing,
                            analysis,
                            recovery,
                            pending_jobs: vec![],
                            storage,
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
                            match_score,
                            match_margin,
                            match_examples,
                            settings,
                            playback,
                            capture,
                            meeting,
                            assistance,
                            meeting_plans: vec![],
                            audio_inspection,
                            audio_settings,
                            dictation_listener,
                            dictation_history,
                            insertion_recovery,
                            dictations: vec![],
                            dictation_search,
                            history_limit: 10,
                            capture_stop: None,
                            dictation_preload: None,
                            dictation_stop: None,
                            dictation_overlay: None,
                            feedback: Feedback::default(),
                            dictation_state,
                            dictation_busy,
                            devices: serde_json::Value::Null,
                            capture_setup: capture_view::CaptureSetup::default(),
                            audio_preferences,
                            focus,
                            main_window: window.window_handle(),
                            heartbeat_last: Instant::now(),
                            heartbeat_max_ms: 0.,
                            heartbeat_running: false,
                            heartbeat_ticks: 0,
                            metrics_path: std::env::var_os("PARAKEET_UI_METRICS")
                                .map(PathBuf::from),
                            area: Area::Library,
                            speaker_mode: SpeakerMode::Profiles,
                            library_filter: library::LibraryFilter::All,
                            recording_tab: library::RecordingTab::Transcript,
                            editing_title: false,
                            editing_segment: None,
                            transcript_find,
                            transcript_query: String::new(),
                            show_transcript_find: false,
                            reader_list: ListState::new(0, ListAlignment::Top, px(300.))
                                .measure_all(),
                            reader_editor_focus,
                            reader_matches: Default::default(),
                            search_generation: 0,
                            show_media_import: false,
                            show_import_path: false,
                            show_status_details: false,
                            last_error: None,
                            confirm_action: None,
                            show_location_tools: false,
                            show_run_history: false,
                            show_word_evidence: false,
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
                            selected_profile: None,
                            sidebar_collapsed: shell::saved_sidebar_state(),
                            library_list_only: true,
                            search,
                            title,
                            person_name,
                            person_form: None,
                            start,
                            end,
                            edit_text,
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
                            clip_start,
                            clip_end,
                            show_clip: false,
                            render_peak_ms: 0.,
                            render_count: 0,
                            segment_page: 0,
                            requested_recording: None,
                        });
                        #[cfg(target_os = "macos")]
                        updates::register(view.downgrade(), window.window_handle(), cx);
                        let closing = view.downgrade();
                        window.on_window_should_close(cx, move |_, cx| {
                            closing
                                .update(cx, |workbench, _| !workbench.update_installing)
                                .unwrap_or(true)
                        });
                        view.update(cx, |this, cx| {
                            this.start_heartbeat(cx);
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
                            this.refresh_models(cx);
                            cx.subscribe(&this.playback_position, |this, _, event, cx| {
                                if matches!(event, SliderEvent::Release(_))
                                    && this.playing_source.is_some()
                                    && this.playback_source().is_some_and(|track| {
                                        Some(&track.id) == this.playing_source.as_ref()
                                    })
                                {
                                    this.play_recording(cx);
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
                            let state = quitting
                                .update(cx, |this, _| {
                                    #[cfg(feature = "performance")]
                                    if let Some(recorder) = this.performance.take() {
                                        recorder.finish();
                                    }
                                    if let Some(handle) = this.playback_abort.take() {
                                        handle.abort();
                                    }
                                    let active = this.capture_stop.is_some();
                                    if let Some(stop) = &this.capture_stop {
                                        stop.store(true, Ordering::SeqCst);
                                    }
                                    if let Some(stop) = &this.dictation_stop {
                                        stop.store(true, Ordering::SeqCst);
                                    }
                                    (active, this.runtime.clone(), this.capture.clone())
                                })
                                .ok();
                            async move {
                                if let Some((true, runtime, capture)) = state {
                                    let _ = runtime
                                        .spawn(async move {
                                            let began = Instant::now();
                                            while began.elapsed()
                                                < std::time::Duration::from_secs(12)
                                            {
                                                if capture.status()["event"] == "completed"
                                                    || capture.status()["event"] == "failed"
                                                {
                                                    break;
                                                }
                                                tokio::time::sleep(
                                                    std::time::Duration::from_millis(100),
                                                )
                                                .await;
                                            }
                                        })
                                        .await;
                                }
                            }
                        })
                        .detach();
                        cx.new(|cx| gpui_base::Root::new(view, window, cx))
                    },
                )
                .expect("open Parakeet Local window");
            let main_id = AnyWindowHandle::from(main_window).window_id();
            cx.on_window_closed(move |cx, id| {
                if id == main_id {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
    Ok(())
}

impl Workbench {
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
                parakeet_domain::recognition::MatchPolicy {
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
                    service.review_suggestion(&suggestion.id).await?,
                ))
            },
            cx,
        );
    }
    fn resolve_review(&mut self, action: &str, segment_id: Option<String>, cx: &mut Context<Self>) {
        let Some(review) = &self.suggestion_review else {
            return;
        };
        let input = ResolveSuggestionInput {
            id: review.suggestion.id.clone(),
            action: action.into(),
            segment_id,
            profile_id: self.selected_profile.clone(),
        };
        let service = self.speakers.clone();
        self.task(
            "Saving reversible identity decision; no enrollment",
            async move {
                service.resolve_suggestion(input.clone()).await?;
                Ok(Update::SuggestionReview(
                    service.review_suggestion(&input.id).await?,
                ))
            },
            cx,
        );
    }
    fn suggestion_panel(&self, cx: &mut Context<Self>) -> Div {
        let mut panel=div().flex().flex_col().gap_2().mt_4()
            .child(div().text_xl().child("Identity comparisons"))
            .child("Comparisons are predictions. Listen before confirming a transcript identity. Confirmation never adds a voice reference.");
        for person in &self.profiles {
            let id = person.id.clone();
            panel = panel.child(
                button(
                    format!("comparison-person-{}", person.id),
                    format!(
                        "{}Replacement identity: {}",
                        if self.selected_profile.as_ref() == Some(&person.id) {
                            "✓ "
                        } else {
                            ""
                        },
                        person.name
                    ),
                )
                .self_start()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected_profile = Some(id.clone());
                    cx.notify();
                })),
            );
        }
        let Some(detail) = &self.detail else {
            return panel.child("Open a recording in Library to compare or review its voices.");
        };
        let recording_id = detail.recording.id.clone();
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
            .child("Start and end in seconds from the beginning of this source")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(field(&self.start))
                    .child(field(&self.end)),
            )
            .child("Choose how closely a voice must match and how many examples to use.")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child("Similarity")
                            .child(field(&self.match_score)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child("Separation")
                            .child(field(&self.match_margin)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child("Reference count")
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
                        let service = this.speakers.clone();
                        let id = recording_id.clone();
                        this.task(
                            "Reading saved comparison evidence",
                            async move {
                                Ok(Update::Suggestions(
                                    id.clone(),
                                    service.suggestions(Some(&id)).await?,
                                ))
                            },
                            cx,
                        );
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
                        "Review {name} · {:.1}–{:.1}s · {}",
                        suggestion.start_ms as f64 / 1000.,
                        suggestion.end_ms as f64 / 1000.,
                        display::when(&suggestion.created_at)
                    ),
                )
                .self_start()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let service = this.speakers.clone();
                    let id = id.clone();
                    this.task(
                        "Reading comparison and covered speech",
                        async move {
                            Ok(Update::SuggestionReview(
                                service.review_suggestion(&id).await?,
                            ))
                        },
                        cx,
                    );
                })),
            );
        }
        if self.suggestions.len() > 20 {
            panel = panel.child("Showing the 20 most recent comparisons.");
        }
        let Some(review) = &self.suggestion_review else {
            return panel;
        };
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
        if self.show_status_details {
            panel = panel.child(caption(format!(
                "Minimum similarity {:.3} · Minimum separation {:.3} · Minimum examples {}",
                suggestion.policy.minimum_score,
                suggestion.policy.minimum_margin,
                suggestion.policy.minimum_examples
            )));
        }
        for candidate in &suggestion.decision.candidates {
            let name = self
                .profiles
                .iter()
                .find(|p| p.id == candidate.profile_id)
                .map(|p| p.name.as_str())
                .unwrap_or("Deleted profile");
            let examples = if candidate.examples == 1 {
                "example"
            } else {
                "examples"
            };
            let mut description = format!("{name} · {} verified {examples}", candidate.examples);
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
        if resolved {
            return panel.child(
                button("undo-comparison", "Undo comparison decision")
                    .self_start()
                    .on_click(cx.listener(|this, _, _, cx| this.resolve_review("undo", None, cx))),
            );
        }
        panel = panel.child(
            button("reject-comparison", "Reject this comparison")
                .self_start()
                .on_click(cx.listener(|this, _, _, cx| this.resolve_review("reject", None, cx))),
        );
        if review.eligible_segments.is_empty() {
            panel=panel.child("This clip doesn’t cover a full transcript segment. Choose a longer clip or change the speaker in the transcript.");
        }
        for segment in &review.eligible_segments {
            let accept = segment.id.clone();
            let replace = segment.id.clone();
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
            if suggestion.decision.suggested_profile.is_some() {
                row = row.child(
                    button(
                        format!("accept-comparison-{}", segment.id),
                        "I listened — confirm speaker",
                    )
                    .self_start()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.resolve_review("accept", Some(accept.clone()), cx)
                    })),
                );
            }
            if self.selected_profile.is_some() {
                row = row.child(
                    button(
                        format!("replace-comparison-{}", segment.id),
                        format!(
                            "I listened — assign {} to this speech",
                            self.selected_profile
                                .as_ref()
                                .and_then(|id| self.profiles.iter().find(|p| &p.id == id))
                                .map(|p| p.name.as_str())
                                .unwrap_or("selected person")
                        ),
                    )
                    .self_start()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.resolve_review("replace", Some(replace.clone()), cx)
                    })),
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
        let input = parakeet_application::cluster_edits::InspectClustersInput {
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
        edit: parakeet_application::cluster_edits::ClusterEdit,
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
        let input = parakeet_application::cluster_edits::EditClustersInput {
            recording_id: review.recording_id.clone(),
            run_id: review.run_id.clone(),
            edit,
        };
        let service = self.clusters.clone();
        let track = review.track_id.clone();
        self.task(
            "Saving derived cluster edit; raw result preserved",
            async move {
                let run = service.edit(input).await?;
                Ok(Update::Clusters(
                    service
                        .inspect(parakeet_application::cluster_edits::InspectClustersInput {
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
        use parakeet_application::cluster_edits::ClusterEdit;
        let mut panel=div().flex().flex_col().gap_2().mt_4().child(div().text_xl().child("Anonymous speaker clusters"))
            .child("Split or merge voices within one source. This creates a derived result and does not enroll or name a person.")
            .child(button("inspect-clusters","Inspect latest clusters for selected source").self_start().on_click(cx.listener(|this,_,_,cx|this.inspect_clusters(cx))));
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
                        "{}{} · {} intervals · {:.1}s speech · {:.1}–{:.1}s meeting time",
                        if self.selected_clusters.contains(&cluster.id) {
                            "✓ "
                        } else {
                            ""
                        },
                        anonymous_label(&cluster.id),
                        cluster.interval_count,
                        cluster.speech_ms as f64 / 1000.,
                        cluster.start_ms as f64 / 1000.,
                        cluster.end_ms as f64 / 1000.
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
            .child(field(&self.split_at))
            .child(button("split-cluster","Split selected anonymous cluster").self_start().on_click(cx.listener(|this,_,_,cx|{
                let Some(speaker)=this.selected_clusters.first().filter(|_|this.selected_clusters.len()==1).cloned() else{this.status="Select exactly one cluster".into();cx.notify();return};
                let Ok(at_ms)=this.split_at.read(cx).value().parse::<i64>() else{this.status="Enter a meeting-time split in milliseconds".into();cx.notify();return};
                this.edit_clusters(ClusterEdit::Split{speaker,at_ms},cx);
            })))
            .child(button("merge-clusters","Merge selected anonymous clusters").self_start().on_click(cx.listener(|this,_,_,cx|{this.edit_clusters(ClusterEdit::Merge{speakers:this.selected_clusters.clone()},cx)})));
        if review.can_undo {
            panel = panel.child(
                button("undo-cluster-edit", "Undo latest cluster edit")
                    .self_start()
                    .on_click(
                        cx.listener(|this, _, _, cx| this.edit_clusters(ClusterEdit::Undo, cx)),
                    ),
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
        let input = parakeet_application::audio_locations::FingerprintAudioInput {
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
        let input = parakeet_application::audio_locations::RelinkAudioInput {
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
        assert!(feedback.visible("retained_after_failure", now));
        assert!(feedback.visible("retained_after_failure", now + Duration::from_secs(9)));
        assert!(!feedback.visible("retained_after_failure", now + Duration::from_secs(10)));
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
        let observer = UiDictationObserver(state.clone(), busy.clone());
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
        observer.event(serde_json::json!({"state":"busy"}));
        observer.event(serde_json::json!({"state":"starting"}));
        assert_eq!(shown(Duration::ZERO), "starting");
    }
}
