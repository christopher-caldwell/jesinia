use anyhow::Context as _;
use clap::{Args, Parser, Subcommand};
use jesinia_application::meeting_assistance::*;
use jesinia_application::{capture::*, processing::*, settings::*, speakers::*, *};
use jesinia_database::SqliteStore;
use jesinia_domain::meeting_assistance::*;
use jesinia_domain::{gestures::Shortcut, recognition::MatchPolicy, *};
use jesinia_infrastructure::{
    artifacts::MacParakeetArtifacts,
    executables::{media_tool, native_helper},
    media::YouTubeMedia,
    models::ModelFiles,
    speech::LocalSpeech,
    transformation::AuthorizedDictation,
};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

mod audio_commands;
mod automatic_retention;
mod content_commands;
mod review_commands;
mod transcript_commands;
mod transcript_deletion;
use content_commands::ContentCommand;
use jesinia_application::transcripts::TranscriptDecisionService;
use transcript_commands::{TranscriptCommand, add_publication};

#[derive(Parser)]
#[command(
    name = "jesinia",
    version,
    about = "Local speech workbench. JSON stdout; progress stderr. Database setup is explicit."
)]
struct Cli {
    #[arg(long, global = true, help = "Independent application storage root")]
    data_root: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "Override SQLite file; never created by ordinary commands"
    )]
    database: Option<PathBuf>,
    #[arg(
        long,
        global = true,
        help = "JSON is already the default output format"
    )]
    json: bool,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Storage {
        #[command(subcommand)]
        command: Storage,
    },
    Jobs {
        #[command(subcommand)]
        command: Jobs,
    },
    Doctor,
    Db {
        #[command(subcommand)]
        command: Db,
    },
    Models {
        #[command(subcommand)]
        command: Models,
    },
    Meetings {
        #[command(subcommand)]
        command: Meetings,
    },
    Transcribe(ProcessArgs),
    TranscribeAll {
        meeting_id: String,
        #[arg(long, default_value = "selected-asr")]
        model: String,
    },
    Capture {
        #[command(subcommand)]
        command: Capture,
    },
    Dictation {
        #[command(subcommand)]
        command: Dictation,
    },
    Speakers {
        #[command(subcommand)]
        command: Speakers,
    },
    Prompts {
        #[command(subcommand)]
        command: Prompts,
    },
    Shortcuts {
        #[command(subcommand)]
        command: Shortcuts,
    },
    Media {
        #[command(subcommand)]
        command: Media,
    },
    Benchmark {
        #[command(subcommand)]
        command: Benchmark,
    },
}
#[derive(Subcommand)]
enum Storage {
    /// Review and optionally confirm an exact set of native recordings.
    BulkDelete(review_commands::recordings::BulkDelete),
    /// Review, remove, restore, or protect one recording’s audio.
    Audio {
        #[command(subcommand)]
        command: audio_commands::AudioCommand,
    },
    /// Review and explicitly delete a recording’s transcript while keeping its audio.
    DeleteTranscript {
        #[command(subcommand)]
        command: transcript_deletion::Command,
    },
    /// Review or permanently delete a native recording and its owned local content.
    DeleteRecording {
        #[command(subcommand)]
        command: transcript_deletion::Command,
    },
    /// Inspect saved audio and transcript retention policy or preview candidate content.
    Content {
        #[command(subcommand)]
        command: ContentCommand,
    },
    /// Review, reversibly stage, or restore completed processing scratch.
    Cleanup {
        #[command(subcommand)]
        command: Cleanup,
    },
    /// Read-only file accounting, including referenced audio outside this root.
    Usage,
    /// Read the saved preview policy; defaults to keep all.
    Policy,
    /// Preview candidates without changing policy or removing files.
    Preview {
        #[arg(long, conflicts_with = "keep_all")]
        completed_scratch_days: Option<u16>,
        #[arg(long)]
        keep_all: bool,
    },
    /// Save a preview policy only. It never starts cleanup.
    #[command(group(clap::ArgGroup::new("choice").required(true).args(["completed_scratch_days","keep_all"])))]
    SetPolicy {
        #[arg(long, conflicts_with = "keep_all")]
        completed_scratch_days: Option<u16>,
        #[arg(long)]
        keep_all: bool,
        #[arg(long)]
        expected_revision: u64,
    },
}
#[derive(Subcommand)]
enum Cleanup {
    /// Persist a bounded concrete review. No audio files are moved.
    Review {
        #[arg(long)]
        completed_scratch_days: Option<u16>,
        #[arg(long, default_value_t = 128)]
        limit: usize,
    },
    List,
    Show {
        id: String,
    },
    /// Move exactly the reviewed files to recovery. Reclaims zero bytes.
    Apply {
        id: String,
        #[arg(long)]
        review_digest: String,
        #[arg(long)]
        confirm: bool,
    },
    /// Restore retained files without overwriting anything.
    Restore {
        id: String,
    },
}
#[derive(Subcommand)]
enum Jobs {
    Show { id: String },
    Cancel { id: String },
    Pending,
    Recover,
    Retry { id: String },
}
#[derive(Subcommand)]
enum Dictation {
    RecoverClipboard,
    History,
    Show {
        id: String,
    },
    Listen {
        #[arg(long, required_unless_present = "saved")]
        microphone_uid: Option<String>,
        /// Use the microphone selected in Recording settings.
        #[arg(long, conflicts_with = "microphone_uid")]
        saved: bool,
    },
    AudioSettings {
        #[arg(long, conflicts_with = "clear_microphone")]
        microphone_uid: Option<String>,
        #[arg(long)]
        clear_microphone: bool,
        #[arg(long)]
        system: Option<bool>,
    },
}
#[derive(Subcommand)]
enum Capture {
    /// Inspect or change the saved meeting sources and after-stop actions.
    Settings {
        #[arg(long)]
        transcribe_after_stop: Option<bool>,
        /// Saved meeting inputs, independent of dictation.
        #[arg(long, value_parser = ["microphone", "system", "microphone_and_system"])]
        sources: Option<String>,
        #[arg(long)]
        analyze_after_stop: Option<bool>,
        /// Optional meeting microphone used when the preferred input is unavailable.
        #[arg(long, conflicts_with = "clear_backup_microphone")]
        backup_microphone_uid: Option<String>,
        #[arg(long)]
        clear_backup_microphone: bool,
    },
    Devices,
    Permissions,
    /// List interrupted captures, or list only reversible dismissals.
    Recoverable {
        #[arg(long)]
        dismissed: bool,
    },
    /// Read trusted source facts for a native session ID.
    Inspect {
        session_id: String,
    },
    /// Hide an interrupted capture from the default list.
    Dismiss {
        session_id: String,
    },
    /// Return a dismissed capture to the default list.
    Restore {
        session_id: String,
    },
    /// Import retained audio explicitly. Use --session-id for stable JSON.
    Recover {
        #[arg(required_unless_present = "session_id", conflicts_with = "session_id")]
        directory: Option<PathBuf>,
        #[arg(long)]
        session_id: Option<String>,
    },
    /// Stop early with Ctrl-C to retain audio and run any requested follow-up.
    Record {
        /// Use the desktop's saved sources, device and after-stop actions.
        #[arg(long, conflicts_with_all = ["microphone_uid","system","transcribe","analyze_speakers"])]
        saved: bool,
        /// Report live capture state as JSON on stderr.
        #[arg(long)]
        health: bool,
        #[arg(long)]
        microphone_uid: Option<String>,
        #[arg(long)]
        system: bool,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, default_value_t = 60)]
        seconds: u64,
        /// Run pinned local ASR on every saved source after stopping; audio is retained on failure.
        #[arg(long)]
        transcribe: bool,
        /// Also diarize sources and prepare anonymous speaker candidates after Stop.
        #[arg(long)]
        analyze_speakers: bool,
    },
}
#[derive(Subcommand)]
enum Db {
    Create,
    Migrate,
    Verify,
}
#[derive(Clone, clap::ValueEnum)]
enum PreloadMode {
    On,
    Off,
}
#[derive(Clone, clap::ValueEnum)]
enum ResidencyMode {
    Always,
    TenMinutes,
    SaveMemory,
}
#[derive(Subcommand)]
enum Models {
    /// Choose the model for meeting transcripts, or `follow` to match dictation.
    MeetingAsr {
        model: String,
    },
    /// How long the dictation model stays in memory.
    DictationResidency {
        #[arg(value_enum)]
        mode: ResidencyMode,
    },
    /// Alias: on is `always`, off is `save-memory`.
    DictationPreload {
        #[arg(value_enum)]
        mode: PreloadMode,
    },
    SelectEmbedding {
        model: String,
    },
    Selected,
    Select {
        model: String,
    },
    List,
    Install {
        model: String,
    },
    Verify {
        model: String,
    },
    Remove {
        model: String,
    },
}
#[derive(Clone, Copy, clap::ValueEnum)]
enum CliMeetingProvider {
    Claude,
    Codex,
}

#[derive(Args)]
struct MeetingRouteArgs {
    #[arg(long, value_enum)]
    provider: CliMeetingProvider,
    /// Omit to use the CLI's default model.
    #[arg(long, default_value = "")]
    model: String,
}
impl From<MeetingRouteArgs> for MeetingRoute {
    fn from(value: MeetingRouteArgs) -> Self {
        Self {
            provider: match value.provider {
                CliMeetingProvider::Claude => MeetingProvider::Claude,
                CliMeetingProvider::Codex => MeetingProvider::Codex,
            },
            model: value.model,
        }
    }
}

#[derive(Subcommand)]
enum Assistance {
    Show,
    Providers,
    /// Allow text sharing with the selected CLI and model for this library.
    Configure {
        #[command(flatten)]
        route: MeetingRouteArgs,
        /// Explicit consent to send corrected meeting transcripts through the CLI.
        #[arg(long, required = true)]
        allow_transcript_sharing: bool,
        #[arg(long)]
        automatic_titles: bool,
        #[arg(long)]
        automatic_notes: bool,
        #[arg(long)]
        expected_revision: u64,
    },
    Disable {
        #[arg(long)]
        expected_revision: u64,
    },
    /// Sends a synthetic sample through the selected CLI.
    Test {
        #[command(flatten)]
        route: MeetingRouteArgs,
    },
}

#[derive(Subcommand)]
enum MeetingNotesCommand {
    History {
        id: String,
    },
    Generate {
        id: String,
        #[arg(long)]
        template: Option<String>,
    },
    Export {
        id: String,
        #[arg(long)]
        revision: Option<String>,
    },
    Templates,
    SaveTemplate {
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        name: String,
        #[arg(long)]
        instructions: String,
    },
}

#[derive(Subcommand)]
enum Meetings {
    /// Publish Current into the owned recording folder and return the checked path.
    PrepareFolder {
        id: String,
    },
    /// Inspect or decide which transcript the library uses.
    Transcript {
        #[command(subcommand)]
        command: TranscriptCommand,
    },
    /// Configure opt-in transcript sharing, inspect installed CLIs, or test with synthetic text.
    Assistance {
        #[command(subcommand)]
        command: Assistance,
    },
    /// Generate a title for a meeting with an app-assigned title.
    GenerateTitle {
        id: String,
    },
    /// Generate, read, or export meeting notes and manage their reusable templates.
    Notes {
        #[command(subcommand)]
        command: MeetingNotesCommand,
    },
    /// Run/resume pinned ASR, diarization and clean speaker preparation. Matching is optional.
    Analyze {
        id: String,
        #[arg(long,requires_all=["minimum_margin","minimum_examples"])]
        minimum_score: Option<f64>,
        #[arg(long,requires_all=["minimum_score","minimum_examples"])]
        minimum_margin: Option<f64>,
        #[arg(long,requires_all=["minimum_score","minimum_margin"])]
        minimum_examples: Option<usize>,
        #[arg(long)]
        new_run: bool,
    },
    /// Read the current saved analysis without starting work.
    Analysis {
        id: String,
    },
    /// Resume durable final transcription; completed source work is reused.
    Finalize {
        id: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Hide an unfinished transcript from Processing, retaining audio and completed work.
    DismissTranscription {
        id: String,
    },
    /// Return a dismissed meeting to Processing without starting transcription.
    RestoreTranscription {
        id: String,
    },
    PendingTranscriptions,
    Fingerprint {
        id: String,
        #[arg(long)]
        track: String,
    },
    Relink {
        id: String,
        #[arg(long)]
        track: String,
        path: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Show the last five meetings in the recording workspace.
    Recent,
    /// Page through corrected transcript rows and their original evidence.
    Reader {
        id: String,
        #[arg(long, default_value = "")]
        search: String,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 40, value_parser = clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    PlaySegment {
        id: String,
        segment: String,
    },
    /// Play the complete conversation unless an individual track is selected.
    Play {
        id: String,
        #[arg(long)]
        track: Option<String>,
        #[arg(long, default_value_t = 0)]
        start_ms: i64,
        /// Start at the recording-clock time of this Current segment.
        #[arg(long, conflicts_with_all = ["track", "start_ms", "plan"])]
        segment: Option<String>,
        /// Print verified source selection without starting audio output.
        #[arg(long, conflicts_with_all = ["track", "start_ms", "duration_ms", "to_end"])]
        plan: bool,
        #[arg(long, conflicts_with = "duration_ms")]
        to_end: bool,
        #[arg(long)]
        duration_ms: Option<i64>,
    },
    Discover {
        path: Option<PathBuf>,
        #[arg(long)]
        details: bool,
    },
    Import {
        path: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    ImportSourceDb {
        path: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    List {
        #[arg(long)]
        search: Option<String>,
    },
    Show {
        id: String,
    },
    Tracks {
        id: String,
    },
    Rename {
        id: String,
        title: String,
    },
    Export {
        id: String,
        #[arg(long, default_value = "json")]
        format: String,
    },
}
#[derive(Args, Clone)]
struct ProcessArgs {
    meeting_id: String,
    #[arg(long)]
    track: String,
    #[arg(long, default_value = "selected-asr")]
    model: String,
    #[arg(long, default_value_t = 0)]
    start_ms: i64,
    #[arg(long)]
    duration_ms: Option<i64>,
    /// Preserve experimental model-estimated word timing; does not force speaker identity.
    #[arg(long)]
    word_timestamps: bool,
}
impl ProcessArgs {
    fn request(self) -> RunProcessingInput {
        RunProcessingInput {
            recording_id: self.meeting_id,
            track_id: self.track,
            model: self.model,
            start_ms: self.start_ms,
            duration_ms: self.duration_ms,
            word_timestamps: self.word_timestamps,
        }
    }
}
#[derive(Subcommand)]
enum Speakers {
    /// Read or change which saved person is marked as Me.
    Me {
        #[command(subcommand)]
        command: review_commands::speakers::MeCommand,
    },
    /// Read verified example and distinct-recording counts.
    ExampleCounts,
    /// Name reviewed turns and teach from eligible audio.
    Teach(review_commands::speakers::TeachTurns),
    /// Compare a recording again and review saved rematch suggestions.
    Rematch {
        #[command(subcommand)]
        command: review_commands::speakers::RematchCommand,
    },
    /// Preview, apply and undo a reviewed source label.
    SourceLabel {
        #[command(subcommand)]
        command: review_commands::recordings::SourceLabelCommand,
    },
    /// Screen, audition and teach voice samples from saved source labels.
    VoiceSamples {
        #[command(subcommand)]
        command: review_commands::speakers::VoiceSamplesCommand,
    },
    /// Configure future speaker suggestions or restart reviewed recognition.
    Recognition {
        #[command(subcommand)]
        command: review_commands::recognition::RecognitionCommand,
    },
    Clusters {
        recording: String,
        #[arg(long)]
        track: String,
        #[arg(long)]
        run: Option<String>,
    },
    ReviewSuggestion {
        id: String,
    },
    SplitCluster {
        recording: String,
        run: String,
        speaker: String,
        at_ms: i64,
    },
    MergeClusters {
        recording: String,
        run: String,
        #[arg(required=true,num_args=2..)]
        speakers: Vec<String>,
    },
    UndoClusterEdit {
        recording: String,
        run: String,
    },
    Suggestions {
        #[arg(long)]
        recording: Option<String>,
    },
    ResolveSuggestion {
        id: String,
        #[arg(long)]
        review_revision: String,
        #[arg(long)]
        action: String,
        #[arg(long)]
        segment: Option<String>,
        #[arg(long)]
        profile: Option<String>,
    },
    Candidates {
        meeting: String,
    },
    List,
    Create {
        name: String,
    },
    Rename {
        id: String,
        name: String,
    },
    Delete {
        id: String,
    },
    Examples {
        profile: Option<String>,
    },
    RemoveExample {
        id: String,
    },
    /// Extract a new embedding for the exact audio of an already verified example.
    RebuildExample {
        id: String,
    },
    Diarize {
        meeting_id: String,
        #[arg(long)]
        track: String,
        #[arg(long, default_value_t = 0)]
        start_ms: i64,
        #[arg(long)]
        duration_ms: Option<i64>,
    },
    Enroll {
        profile: String,
        meeting: String,
        #[arg(long)]
        track: String,
        #[arg(long)]
        start_ms: i64,
        #[arg(long)]
        end_ms: i64,
        #[arg(
            long,
            help = "Confirm that a human listened and verified this identity"
        )]
        confirmed: bool,
    },
    Suggest {
        meeting: String,
        #[arg(long)]
        track: String,
        #[arg(long)]
        start_ms: i64,
        #[arg(long)]
        end_ms: i64,
        #[arg(
            long,
            help = "Explicit tuning threshold; no uncalibrated permanent default"
        )]
        minimum_score: f64,
        #[arg(long)]
        minimum_margin: f64,
        #[arg(long, default_value_t = 2)]
        minimum_examples: usize,
    },
    Assign {
        segment: String,
        profile: String,
    },
    Reject {
        segment: String,
    },
    Unknown {
        segment: String,
    },
    Text {
        segment: String,
        text: String,
    },
    Undo {
        segment: String,
    },
}
#[derive(Subcommand)]
enum Prompts {
    List,
    Put {
        file: PathBuf,
        #[arg(long, help = "Explicitly authorize this declared local/remote route")]
        authorize: bool,
    },
    Revoke {
        id: String,
    },
    Test {
        bundle_id: String,
        text: String,
        #[arg(long, help = "Only resolve route; never start a subprocess")]
        dry_run: bool,
    },
}
#[derive(Subcommand)]
enum Shortcuts {
    List,
    Set { file: PathBuf },
}
#[derive(Subcommand)]
enum Media {
    Inspect {
        url: String,
    },
    Import {
        url: String,
    },
    Transcribe {
        url: String,
        #[arg(long, default_value = "selected-asr")]
        model: String,
    },
}
#[derive(Subcommand)]
enum Benchmark {
    ScoreSpeakers {
        reference: PathBuf,
        prediction: PathBuf,
        #[arg(long, default_value = "english_case_punctuation")]
        normalization: String,
    },
    Run {
        suite: PathBuf,
    },
    Score {
        reference: PathBuf,
        prediction: PathBuf,
        #[arg(long, default_value_t = 0)]
        collar_ms: i64,
        #[arg(long)]
        ignore_overlap: bool,
    },
    Report {
        path: PathBuf,
    },
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
fn data_root() -> PathBuf {
    home().join("Library/Application Support/Jesinia")
}
fn selected(selection: ModelSelection) -> anyhow::Result<Value> {
    let meeting = selection.meeting_asr_id().to_owned();
    let mut out = serde_json::to_value(selection)?;
    out["effective_meeting_asr"] = meeting.into();
    Ok(out)
}
fn source_root() -> PathBuf {
    home().join("Library/Application Support/MacParakeet/meeting-recordings")
}
fn writes(command: &Command) -> bool {
    if let Command::Speakers { command } = command {
        match command {
            Speakers::Me { command } => return command.writes(),
            Speakers::Rematch { command } => return command.writes(),
            Speakers::SourceLabel { command } => return command.writes(),
            Speakers::VoiceSamples { command } => return command.writes(),
            Speakers::Recognition { command } => return command.writes(),
            _ => {}
        }
    }
    if let Command::Capture {
        command:
            Capture::Settings {
                transcribe_after_stop,
                sources,
                analyze_after_stop,
                backup_microphone_uid,
                clear_backup_microphone,
            },
    } = command
    {
        return sources.is_some()
            || transcribe_after_stop.is_some()
            || analyze_after_stop.is_some()
            || backup_microphone_uid.is_some()
            || *clear_backup_microphone;
    }
    if let Command::Dictation {
        command:
            Dictation::AudioSettings {
                microphone_uid,
                clear_microphone,
                system,
            },
    } = command
    {
        return microphone_uid.is_some() || *clear_microphone || system.is_some();
    }
    matches!(
        command,
        Command::Storage {
            command: Storage::BulkDelete(_)
                | Storage::SetPolicy { .. }
                | Storage::Cleanup {
                    command: Cleanup::Review { .. }
                        | Cleanup::Apply { .. }
                        | Cleanup::Restore { .. }
                }
        } | Command::Jobs {
            command: Jobs::Recover | Jobs::Retry { .. } | Jobs::Cancel { .. }
        } | Command::Meetings {
            command: Meetings::Import { dry_run: false, .. }
                | Meetings::ImportSourceDb { dry_run: false, .. }
                | Meetings::DismissTranscription { .. }
                | Meetings::RestoreTranscription { .. }
                | Meetings::Transcript {
                    command: TranscriptCommand::Accept(_)
                        | TranscriptCommand::Discard(_)
                        | TranscriptCommand::RestoreOriginal { .. }
                }
                | Meetings::Finalize { .. }
                | Meetings::PrepareFolder { .. }
                | Meetings::Analyze { .. }
                | Meetings::Rename { .. }
                | Meetings::GenerateTitle { .. }
                | Meetings::Assistance {
                    command: Assistance::Configure { .. } | Assistance::Disable { .. }
                }
                | Meetings::Notes {
                    command: MeetingNotesCommand::Generate { .. }
                        | MeetingNotesCommand::SaveTemplate { .. }
                }
                | Meetings::Fingerprint { .. }
                | Meetings::Relink { dry_run: false, .. }
        } | Command::Transcribe(_)
            | Command::TranscribeAll { .. }
            | Command::Capture {
                command: Capture::Record { .. }
                    | Capture::Recover { .. }
                    | Capture::Dismiss { .. }
                    | Capture::Restore { .. }
            }
            | Command::Dictation {
                command: Dictation::Listen { .. } | Dictation::RecoverClipboard
            }
            | Command::Speakers {
                command: Speakers::Create { .. }
                    | Speakers::Rename { .. }
                    | Speakers::Teach(_)
                    | Speakers::Delete { .. }
                    | Speakers::RemoveExample { .. }
                    | Speakers::RebuildExample { .. }
                    | Speakers::Diarize { .. }
                    | Speakers::Enroll { .. }
                    | Speakers::Assign { .. }
                    | Speakers::Reject { .. }
                    | Speakers::Unknown { .. }
                    | Speakers::Text { .. }
                    | Speakers::Undo { .. }
                    | Speakers::Suggest { .. }
                    | Speakers::ResolveSuggestion { .. }
                    | Speakers::SplitCluster { .. }
                    | Speakers::MergeClusters { .. }
                    | Speakers::UndoClusterEdit { .. }
            }
            | Command::Prompts {
                command: Prompts::Put { .. } | Prompts::Revoke { .. }
            }
            | Command::Shortcuts {
                command: Shortcuts::Set { .. }
            }
            | Command::Media {
                command: Media::Import { .. } | Media::Transcribe { .. }
            }
            | Command::Benchmark {
                command: Benchmark::Run { .. }
            }
    )
}
fn value<T: serde::Serialize>(v: T) -> anyhow::Result<Value> {
    Ok(serde_json::to_value(v)?)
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
async fn execute(
    cli: Cli,
    #[cfg(test)] speech: Option<Arc<dyn SpeechProcessing>>,
) -> anyhow::Result<Value> {
    let root = cli.data_root.unwrap_or_else(data_root);
    let database = cli.database.unwrap_or_else(|| root.join("jesinia.db"));
    if let Command::Storage {
        command: Storage::Content { command },
    } = cli.command
    {
        return command.execute(&root, &database).await;
    }
    if let Command::Storage {
        command: Storage::Audio { command },
    } = cli.command
    {
        return command.execute(&root, &database).await;
    }
    use jesinia_application::storage::content::inventory::ContentInventoryScope;
    match cli.command {
        Command::Storage {
            command: Storage::DeleteTranscript { command },
        } => {
            return command
                .execute(&root, &database, ContentInventoryScope::TranscriptOnly)
                .await;
        }
        Command::Storage {
            command: Storage::DeleteRecording { command },
        } => {
            return command
                .execute(&root, &database, ContentInventoryScope::WholeRecording)
                .await;
        }
        _ => {}
    }
    let writable = writes(&cli.command);
    let open_library = || async {
        let pool = if writable {
            jesinia_database::open_existing(&database).await
        } else {
            jesinia_database::open_read_only(&database).await
        };
        pool.with_context(|| {
            format!(
                "open {}; run db create and db migrate explicitly",
                database.display()
            )
        })
    };
    if let Command::Meetings {
        command: Meetings::Transcript { command },
    } = cli.command
    {
        let pool = open_library().await?;
        let store = Arc::new(SqliteStore::new(pool.clone()));
        let service = TranscriptDecisionService::new(store.clone(), store);
        let result = command.execute(&service).await;
        pool.close().await;
        return result;
    }
    let models = Arc::new(ModelFiles::new(root.join("models")));
    let reservation = engine_reservation(&root)?;
    let source = Arc::new(MacParakeetArtifacts);
    let native = Arc::new(jesinia_infrastructure::native::NativeBridge::new(
        native_helper("jesinia-bridge", "JESINIA_NATIVE_BRIDGE"),
        root.clone(),
    ));
    let media = Arc::new(YouTubeMedia {
        executable: jesinia_infrastructure::executables::youtube_downloader(),
        root: root.join("media"),
    });
    match &cli.command {
        Command::Dictation {
            command: Dictation::RecoverClipboard,
        } => {
            return value(
                jesinia_application::dictation::InsertionRecoveryService::new(native.clone())
                    .recover()
                    .await?,
            );
        }
        Command::Capture {
            command: Capture::Devices,
        } => {
            return Ok(AudioInspectionService::new(native.clone())
                .devices()
                .await?);
        }
        Command::Capture {
            command: Capture::Permissions,
        } => {
            return Ok(AudioInspectionService::new(native.clone())
                .permissions()
                .await?);
        }
        Command::Doctor => {
            let database_status = if database.exists() {
                match jesinia_database::verify(&database).await {
                    Ok(v) => v,
                    Err(e) => json!({"error":e.to_string()}),
                }
            } else {
                json!({"initialized":false})
            };
            let ffmpeg = tokio::process::Command::new(media_tool("ffmpeg", "JESINIA_FFMPEG"))
                .arg("-version")
                .output()
                .await
                .ok()
                .map(|o| o.status.success())
                .unwrap_or(false);
            return Ok(
                json!({"platform":std::env::consts::OS,"architecture":std::env::consts::ARCH,"data_root":root,"database":database_status,"ffmpeg":ffmpeg,"models":models.list().await?,"ai_disabled_without_authorized_profile":true,"does_not_request_hardware_permissions":true}),
            );
        }
        Command::Db { command } => {
            match command {
                Db::Create => jesinia_database::create_empty(&database)
                    .await
                    .map_err(anyhow::Error::from_boxed)?,
                Db::Migrate => jesinia_database::migrate(&database)
                    .await
                    .map_err(anyhow::Error::from_boxed)?,
                Db::Verify => {
                    return jesinia_database::verify(&database)
                        .await
                        .map_err(anyhow::Error::from_boxed);
                }
            }
            return Ok(
                json!({"database":database,"operation":if matches!(command,Db::Create){"created_empty"}else{"migrated"}}),
            );
        }
        Command::Models { command } => {
            let service = ModelService::new(models.clone());
            return match command {
                Models::List => value(service.list().await?),
                Models::SelectEmbedding { model } => {
                    selected(service.select_embedding(model).await?)
                }
                Models::MeetingAsr { model } => selected(
                    service
                        .select_meeting_asr((model != "follow").then_some(model.as_str()))
                        .await?,
                ),
                Models::DictationResidency { mode } => selected(
                    service
                        .set_dictation_residency(match mode {
                            ResidencyMode::Always => DictationResidency::Always,
                            ResidencyMode::TenMinutes => DictationResidency::TenMinutes,
                            ResidencyMode::SaveMemory => DictationResidency::SaveMemory,
                        })
                        .await?,
                ),
                Models::DictationPreload { mode } => selected(
                    service
                        .set_dictation_residency(match mode {
                            PreloadMode::On => DictationResidency::Always,
                            PreloadMode::Off => DictationResidency::SaveMemory,
                        })
                        .await?,
                ),
                Models::Selected => selected(service.selection().await?),
                Models::Select { model } => selected(service.select(model).await?),
                Models::Install { model } => {
                    let install = service.install(model);
                    tokio::pin!(install);
                    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
                    loop {
                        tokio::select! {
                            result = &mut install => break value(result?),
                            _ = tick.tick() => if let Some(progress) = service.download_progress() {
                                eprintln!("{}", json!({"download":progress}));
                            }
                        }
                    }
                }
                Models::Verify { model } => value(service.verify(model).await?),
                Models::Remove { model } => {
                    service.remove(model).await?;
                    Ok(json!({"removed":model}))
                }
            };
        }
        Command::Meetings {
            command:
                Meetings::Import {
                    path,
                    dry_run: true,
                },
        } => {
            return value(
                DiscoveryService::new(source.clone())
                    .plan_import(path)
                    .await?,
            );
        }
        Command::Meetings {
            command: Meetings::Discover { path, details },
        } => {
            let discovery = DiscoveryService::new(source.clone())
                .discover(&path.clone().unwrap_or_else(source_root))
                .await?;
            return if *details {
                value(discovery)
            } else {
                value(discovery.audit())
            };
        }
        Command::Media {
            command: Media::Inspect { url },
        } => return Ok(media.inspect(url).await?),
        Command::Benchmark {
            command:
                Benchmark::Score { .. } | Benchmark::ScoreSpeakers { .. } | Benchmark::Report { .. },
        } => {
            return match &cli.command {
                Command::Benchmark { command } => match command {
                    Benchmark::ScoreSpeakers {
                        reference,
                        prediction,
                        normalization,
                    } => value(
                        jesinia_application::scoring::ScoringService::new(Arc::new(
                            jesinia_infrastructure::evaluation::EvaluationFiles {
                                root: root.join("evaluations"),
                            },
                        ))
                        .speaker_words(jesinia_application::scoring::ScoreSpeakerWordsInput {
                            reference: reference.clone(),
                            prediction: prediction.clone(),
                            normalization: normalization.clone(),
                        })
                        .await?,
                    ),
                    Benchmark::Score {
                        reference,
                        prediction,
                        collar_ms,
                        ignore_overlap,
                    } => value(
                        jesinia_application::scoring::ScoringService::new(Arc::new(
                            jesinia_infrastructure::evaluation::EvaluationFiles {
                                root: root.join("evaluations"),
                            },
                        ))
                        .diarization(jesinia_application::scoring::ScoreDiarizationInput {
                            reference: reference.clone(),
                            prediction: prediction.clone(),
                            collar_ms: *collar_ms,
                            score_overlap: !ignore_overlap,
                        })
                        .await?,
                    ),
                    Benchmark::Report { path } => {
                        Ok(serde_json::from_slice(&tokio::fs::read(path).await?)?)
                    }
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            };
        }
        _ => {}
    }
    // Connections are opened only for actual database consumers. Read commands use mode=ro.
    let pool = open_library().await?;
    let store = Arc::new(SqliteStore::new(pool.clone()));
    let guarded_audio = Arc::new(jesinia_infrastructure::cleanup::GuardedAudioWrites {
        gate: jesinia_infrastructure::cleanup::StorageGate::for_database(&database)?,
        library: store.clone(),
        locations: store.clone(),
    });
    if let Command::Capture {
        command:
            command @ (Capture::Recoverable { .. }
            | Capture::Inspect { .. }
            | Capture::Dismiss { .. }
            | Capture::Restore { .. }
            | Capture::Recover { .. }),
    } = &cli.command
    {
        let recovery = CaptureRecoveryService::new(native, store.clone(), store, guarded_audio);
        return match command {
            Capture::Recoverable { dismissed: true } => value(recovery.discover_dismissed().await?),
            Capture::Recoverable { dismissed: false } => value(recovery.discover().await?),
            Capture::Inspect { session_id } => value(
                recovery
                    .inspect(&CaptureSessionId::parse(session_id)?)
                    .await?,
            ),
            Capture::Dismiss { session_id } | Capture::Restore { session_id } => {
                let id = CaptureSessionId::parse(session_id)?;
                let dismissed = matches!(command, Capture::Dismiss { .. });
                let changed = recovery.set_dismissed(&id, dismissed).await?;
                Ok(json!({"session_id": id, "dismissed": dismissed, "changed": changed}))
            }
            Capture::Recover {
                session_id: Some(session_id),
                ..
            } => {
                let id = CaptureSessionId::parse(session_id)?;
                let (outcome, recording_id) = match recovery.recover(&id).await? {
                    RecoveredCapture::Imported { bundle } => ("imported", bundle.recording.id),
                    RecoveredCapture::AlreadyImported { recording_id } => {
                        ("already_imported", recording_id)
                    }
                };
                Ok(json!({"session_id": id, "outcome": outcome, "recording_id": recording_id}))
            }
            Capture::Recover {
                directory: Some(directory),
                ..
            } => match recovery.recover_directory(directory).await? {
                RecoveredCapture::Imported { bundle } => value(bundle),
                existing => value(existing),
            },
            _ => unreachable!("Clap requires a recovery target"),
        };
    }
    let cleanup = jesinia_application::cleanup::CleanupService::new(
        store.clone(),
        store.clone(),
        Arc::new(jesinia_infrastructure::cleanup::LocalCleanupFiles::new(
            root.clone(),
            database.clone(),
            models.clone(),
        )?),
    );
    let player = Arc::new(jesinia_infrastructure::audio::LocalPlayback::new(
        root.join("playback"),
        native_helper("jesinia-bridge", "JESINIA_NATIVE_BRIDGE"),
    ));
    let playback = PlaybackService::new(store.clone(), player.clone());
    let library = Arc::new(LibraryService::new(
        store.clone(),
        guarded_audio.clone(),
        source.clone(),
    ));
    let engine = Arc::new(LocalSpeech::new(
        models.clone(),
        native_helper("jesinia-model-runtime", "JESINIA_MODEL_RUNTIME"),
        reservation.clone(),
    ));
    let ownership =
        Arc::new(jesinia_infrastructure::jobs::FileProcessingOwnership::for_database(&database)?);
    let recovery = jesinia_application::jobs::ProcessingRecoveryService::new(
        store.clone(),
        store.clone(),
        ownership.clone(),
    );
    let processing = Arc::new(ProcessingService::new(
        store.clone(),
        store.clone(),
        models.clone(),
        {
            #[cfg(test)]
            let engine = speech.unwrap_or_else(|| engine.clone());
            engine.clone()
        },
        store.clone(),
        ownership.clone(),
        store.clone(),
    ));
    let recording_work = Arc::new(
        jesinia_infrastructure::recording_work::LocalRecordingWorkOwnership::new(&database),
    );
    let speakers = Arc::new(SpeakerService::new(
        store.clone(),
        store.clone(),
        store.clone(),
        engine.clone(),
        models.clone(),
        store.clone(),
        recording_work.clone(),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
    ));
    let settings = Arc::new(SettingsService::new(
        store.clone(),
        store.clone(),
        Arc::new(AuthorizedDictation::new(&root)),
    ));
    let locations = jesinia_application::audio_locations::AudioLocationService::new(
        store.clone(),
        guarded_audio.clone(),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
    );
    let analysis = Arc::new(jesinia_application::analysis::MeetingAnalysisService::new(
        store.clone(),
        store.clone(),
        processing.clone(),
        speakers.clone(),
        models.clone(),
        Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity),
        ownership.clone(),
    ));
    let capture = Arc::new(CaptureService::new(native.clone(), guarded_audio.clone()));
    let assistance = Arc::new(MeetingAssistanceService::new(
        library.clone(),
        store.clone(),
        store.clone(),
        store.clone(),
        Arc::new(jesinia_infrastructure::meeting_cli::InstalledMeetingCli::new(&root)),
        recording_work.clone(),
    ));
    let meeting = jesinia_application::meeting::MeetingService::new(
        capture.clone(),
        store.clone(),
        store.clone(),
        models.clone(),
        processing.clone(),
        ownership.clone(),
    )
    .with_analysis(analysis.clone())
    .with_assistance(assistance.clone());
    let storage = jesinia_application::storage::StorageService::new(
        store.clone(),
        store.clone(),
        Arc::new(jesinia_infrastructure::storage::LocalStorageInspection {
            root: root.clone(),
            database: database.clone(),
        }),
    );
    let transcript_decisions = TranscriptDecisionService::new(store.clone(), store.clone());
    let result = match cli.command {
        Command::Storage { command } => match command {
            Storage::BulkDelete(command) => command.execute(&root, &database, store, library).await,
            Storage::Content { .. }
            | Storage::Audio { .. }
            | Storage::DeleteTranscript { .. }
            | Storage::DeleteRecording { .. } => {
                unreachable!("content storage uses its own composition")
            }
            Storage::Cleanup { command } => match command {
                Cleanup::Review {
                    completed_scratch_days,
                    limit,
                } => value(
                    serde_json::json!({"review":cleanup.review(jesinia_application::cleanup::ReviewCleanupInput{policy:completed_scratch_days.map(|days| jesinia_domain::storage::RetentionPolicy {completed_scratch_after_days:Some(days)}),limit}).await?,"reclaimed_bytes":0}),
                ),
                Cleanup::List => value(cleanup.list().await?),
                Cleanup::Show { id } => value(cleanup.show(&id).await?),
                Cleanup::Apply {
                    id,
                    review_digest,
                    confirm,
                } => cleanup_value(
                    cleanup
                        .apply(jesinia_application::cleanup::ApplyCleanupInput {
                            id: id.to_string(),
                            review_digest: review_digest.to_string(),
                            confirmed: confirm,
                        })
                        .await?,
                ),
                Cleanup::Restore { id } => cleanup_value(cleanup.restore(&id).await?),
            },
            Storage::Usage => value(storage.usage().await?),
            Storage::Policy => value(storage.policy().await?),
            Storage::Preview {
                completed_scratch_days,
                keep_all,
            } => value(
                storage
                    .preview(if keep_all || completed_scratch_days.is_some() {
                        Some(jesinia_domain::storage::RetentionPolicy {
                            completed_scratch_after_days: completed_scratch_days,
                        })
                    } else {
                        None
                    })
                    .await?,
            ),
            Storage::SetPolicy {
                completed_scratch_days,
                keep_all: _,
                expected_revision,
            } => value(
                storage
                    .save_policy(jesinia_application::storage::SaveRetentionPolicyInput {
                        policy: jesinia_domain::storage::RetentionPolicy {
                            completed_scratch_after_days: completed_scratch_days,
                        },
                        expected_revision,
                    })
                    .await?,
            ),
        },
        Command::Jobs { command } => match command {
            Jobs::Show { id } => value(
                jesinia_application::processing_control::ProcessingControlService::new(
                    store.clone(),
                    store.clone(),
                )
                .show(&id)
                .await?,
            ),
            Jobs::Cancel { id } => value(
                jesinia_application::processing_control::ProcessingControlService::new(
                    store.clone(),
                    store.clone(),
                )
                .cancel(&id)
                .await?,
            ),
            Jobs::Pending => value(recovery.pending().await?),
            Jobs::Recover => value(recovery.recover().await?),
            Jobs::Retry { id } => {
                let run = processing.retry(&id).await?;
                let disposition = transcript_decisions
                    .generated_disposition([&*run.id])
                    .await?;
                let mut result = value(run)?;
                add_publication(&mut result, &disposition);
                Ok(result)
            }
        },
        Command::Meetings { command } => match command {
            Meetings::Transcript { .. } => unreachable!(),
            Meetings::PrepareFolder { id } => {
                review_commands::recordings::prepare_folder(
                    root,
                    store,
                    &library,
                    recording_work,
                    &id,
                )
                .await
            }
            Meetings::Assistance { command } => match command {
                Assistance::Show => value(assistance.preferences().await?),
                Assistance::Providers => value(assistance.provider_status().await),
                Assistance::Configure {
                    route,
                    allow_transcript_sharing,
                    automatic_titles,
                    automatic_notes,
                    expected_revision,
                } => value(
                    assistance
                        .save_preferences(MeetingAssistancePreferences {
                            authorized: allow_transcript_sharing,
                            route: Some(route.into()),
                            automatic_titles,
                            automatic_notes,
                            revision: expected_revision,
                        })
                        .await?,
                ),
                Assistance::Disable { expected_revision } => {
                    let mut settings = assistance.preferences().await?;
                    settings.authorized = false;
                    settings.automatic_titles = false;
                    settings.automatic_notes = false;
                    settings.revision = expected_revision;
                    value(assistance.save_preferences(settings).await?)
                }
                Assistance::Test { route } => {
                    assistance.test_connection(route.into()).await?;
                    Ok(json!({"connected":true, "sample":"synthetic"}))
                }
            },
            Meetings::GenerateTitle { id } => value(assistance.generate_title(&id).await?),
            Meetings::Notes { command } => match command {
                MeetingNotesCommand::History { id } => value(assistance.history(&id).await?),
                MeetingNotesCommand::Generate { id, template } => value(
                    assistance
                        .generate_notes(GenerateMeetingNotesInput {
                            recording_id: id,
                            template_id: template,
                        })
                        .await?,
                ),
                MeetingNotesCommand::Export { id, revision } => Ok(
                    json!({"format":"markdown","text":assistance.export_notes(&id, revision.as_deref()).await?}),
                ),
                MeetingNotesCommand::Templates => value(assistance.templates().await?),
                MeetingNotesCommand::SaveTemplate {
                    id,
                    name,
                    instructions,
                } => value(
                    assistance
                        .save_template(NotesTemplate {
                            id: id.unwrap_or_default(),
                            name,
                            instructions,
                        })
                        .await?,
                ),
            },
            Meetings::Analysis { id } => value(analysis.show(&id).await?),
            Meetings::Analyze {
                id,
                minimum_score,
                minimum_margin,
                minimum_examples,
                new_run,
            } => {
                let plan = analysis
                    .analyze(jesinia_application::analysis::AnalyzeMeetingInput {
                        recording_id: id,
                        matching_policy: minimum_score.map(|minimum_score| {
                            jesinia_domain::recognition::MatchPolicy {
                                minimum_score,
                                minimum_margin: minimum_margin.expect("clap checked"),
                                minimum_examples: minimum_examples.expect("clap checked"),
                            }
                        }),
                        new_run,
                    })
                    .await?;
                let run_ids = plan
                    .sources
                    .iter()
                    .filter(|source| plan.publication_group.track_ids.contains(&source.track.id))
                    .filter_map(|source| source.transcription.as_deref());
                let disposition = transcript_decisions.generated_disposition(run_ids).await?;
                let mut result = value(plan)?;
                add_publication(&mut result, &disposition);
                Ok(result)
            }
            Meetings::Finalize { id, model } => {
                let plan = meeting
                    .finalize(jesinia_application::meeting::FinalizeMeetingInput {
                        id: id.to_string(),
                        model: model.as_deref().map(str::to_owned),
                    })
                    .await?;
                let disposition = transcript_decisions
                    .generated_disposition(
                        plan.completed.iter().map(|source| source.run_id.as_str()),
                    )
                    .await?;
                let mut result = value(plan)?;
                add_publication(&mut result, &disposition);
                Ok(result)
            }
            Meetings::DismissTranscription { id } => value(meeting.set_dismissed(&id, true).await?),
            Meetings::RestoreTranscription { id } => {
                value(meeting.set_dismissed(&id, false).await?)
            }
            Meetings::PendingTranscriptions => value(meeting.pending().await?),
            Meetings::Fingerprint { id, track } => value(
                locations
                    .fingerprint(
                        jesinia_application::audio_locations::FingerprintAudioInput {
                            recording_id: id,
                            track_id: track,
                        },
                    )
                    .await?,
            ),
            Meetings::Relink {
                id,
                track,
                path,
                dry_run,
            } => value(
                locations
                    .relink(jesinia_application::audio_locations::RelinkAudioInput {
                        recording_id: id,
                        track_id: track,
                        path,
                        dry_run,
                    })
                    .await?,
            ),
            Meetings::ImportSourceDb { path, dry_run } => value(
                LegacyImportService::new(
                    Arc::new(jesinia_database::MacParakeetCatalog),
                    source.clone(),
                    guarded_audio.clone(),
                )
                .import(ImportLegacyInput {
                    path: path.to_path_buf(),
                    dry_run,
                })
                .await?,
            ),
            Meetings::Import { path, dry_run } => value(
                library
                    .import_path(ImportRecordingsInput {
                        path: path.to_path_buf(),
                        dry_run,
                    })
                    .await?,
            ),
            Meetings::List { search } => value(library.list(search.as_deref()).await?),
            Meetings::Recent => value(jesinia_presentation::recent_meetings(
                library.list(None).await?,
            )),
            Meetings::Reader {
                id,
                search,
                offset,
                limit,
            } => {
                let document = jesinia_presentation::Document::new(library.show(&id).await?);
                let matches = document.matching(&search);
                let rows: Vec<_> = matches.iter().skip(offset).take(limit as usize).map(|&i| {
                    let segment = &document.segments[i];
                    let correction = &document.row_corrections[i];
                    let words: Vec<_> = document.row_word_indices[i].iter().map(|&index| &document.word_attributions[index]).collect();
                    let source = segment.track_id.as_ref().and_then(|id| document.tracks.iter().find(|track| &track.id == id));
                    json!({"segment":segment, "text":document.text(i), "correction":correction,
                        "attribution":document.row_attributions[i].map(|index| &document.attributions[index]),
                        "words":words, "speaker_provenance":document.speaker_provenance(i),
                        "speaker_label":matches!(document.speaker_provenance(i), jesinia_application::playback::ReaderSpeaker::AnonymousModel)
                            .then(|| document.row_attributions[i].and_then(|index| document.attributions[index].anonymous_speakers.first()))
                            .flatten()
                            .map(|speaker| document.anonymous_speaker_label(segment.track_id.as_deref(), speaker)),
                        "speaker_explanation":document.speaker_explanation(i),
                        "timing_confidence":document.timing_confidence(i),
                        "source":source.map(|track| json!({"track_id":track.id,"kind":track.kind,
                            "recording_offset_ms":track.meeting_offset_ms(),"timeline_integrity":track.timeline_integrity(),
                            "audio_removed":track.intentional_removal_plan_id().is_some(),"saved_available":track.available}))})
                }).collect();
                Ok(json!({"recording_id":id, "offset":offset, "total":matches.len(), "rows":rows}))
            }
            Meetings::PlaySegment { id, segment } => value(
                playback
                    .play_segment(PlaySegmentInput {
                        recording_id: id,
                        segment_id: segment,
                    })
                    .await?,
            ),
            Meetings::Play {
                id,
                track,
                start_ms,
                segment,
                plan,
                to_end,
                duration_ms,
            } => {
                use jesinia_application::playback::{ConversationStart, PlayConversationInput};
                if plan {
                    value(playback.conversation_plan(&id).await?)
                } else if let Some(track) = track {
                    if to_end {
                        playback.play_from(&id, &track, start_ms).await?;
                        Ok(json!({"played_track":track,"start_ms":start_ms,"to_end":true}))
                    } else {
                        let duration_ms = duration_ms.unwrap_or(10_000);
                        playback
                            .play(PlayAudioInput {
                                recording_id: id,
                                track_id: track.clone(),
                                start_ms,
                                duration_ms,
                            })
                            .await?;
                        Ok(
                            json!({"played_track":track,"start_ms":start_ms,"requested_duration_ms":duration_ms}),
                        )
                    }
                } else {
                    value(
                        playback
                            .play_conversation(
                                PlayConversationInput {
                                    recording_id: id,
                                    position: segment.map_or(
                                        ConversationStart::Time(start_ms),
                                        ConversationStart::Segment,
                                    ),
                                    duration_ms,
                                },
                                None,
                            )
                            .await?,
                    )
                }
            }
            Meetings::Show { id } => value(library.show(&id).await?),
            Meetings::Tracks { id } => value(library.tracks(&id).await?),
            Meetings::Rename { id, title } => {
                library
                    .rename(RenameRecordingInput {
                        id: id.clone(),
                        title: title.clone(),
                    })
                    .await?;
                Ok(json!({"renamed":id,"title":title}))
            }
            Meetings::Export { id, format } => match format.as_str() {
                "json" => value(library.show(&id).await?),
                "markdown" => Ok(json!({"markdown":library.export_markdown(&id).await?})),
                "text" => Ok(json!({"text":library.export_text(&id).await?})),
                "jsonl" => {
                    let profiles = speakers.profiles().await?;
                    Ok(json!({"jsonl":library.export_jsonl(&id, &profiles).await?}))
                }
                "xml" => {
                    let profiles = speakers.profiles().await?;
                    Ok(json!({"xml":library.export_xml(&id, &profiles).await?}))
                }
                _ => anyhow::bail!("format must be json, jsonl, markdown, text or xml"),
            },
            Meetings::Discover { .. } => unreachable!(),
        },
        Command::Dictation {
            command: Dictation::History,
        } => value(
            jesinia_application::dictation::DictationHistoryService::new(store.clone())
                .list()
                .await?,
        ),
        Command::Dictation {
            command: Dictation::Show { id },
        } => value(
            jesinia_application::dictation::DictationHistoryService::new(store.clone())
                .show(&id)
                .await?,
        ),
        Command::Dictation {
            command:
                Dictation::AudioSettings {
                    microphone_uid,
                    clear_microphone,
                    system,
                },
        } => {
            let service = AudioSettingsService::new(store.clone(), store.clone());
            let mut preferences = service.get().await?;
            if microphone_uid.is_some() || clear_microphone || system.is_some() {
                if clear_microphone {
                    preferences.microphone_uid = None;
                } else if let Some(uid) = microphone_uid {
                    preferences.microphone_uid = Some(uid);
                }
                if let Some(enabled) = system {
                    preferences.system_audio = enabled;
                }
                preferences = service.save(&preferences).await?;
            }
            value(preferences)
        }
        Command::Dictation {
            command: Dictation::Listen { microphone_uid, .. },
        } => {
            let explicit_microphone = microphone_uid;
            if explicit_microphone.is_none() {
                let preferences = AudioSettingsService::new(store.clone(), store.clone())
                    .get()
                    .await?;
                if preferences.dictation_capture_microphones().is_none() {
                    return Err(ValidationError("Choose a microphone first".into()).into());
                }
            }
            let dictation = Arc::new(jesinia_application::dictation::DictationService::new(
                capture,
                processing.clone(),
                settings.clone(),
                native.clone(),
                store.clone(),
                reservation,
            ));
            let listener = jesinia_application::dictation::DictationListener::new(
                native,
                settings.clone(),
                dictation,
                Arc::new(jesinia_infrastructure::native::StderrDictationObserver),
            );
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let signal = stop.clone();
            let task = tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                signal.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            match explicit_microphone {
                Some(uid) => listener.run(uid, stop).await?,
                None => listener.run_saved(stop).await?,
            }
            task.abort();
            Ok(json!({"stopped":true}))
        }
        Command::TranscribeAll { meeting_id, model } => {
            let runs = processing
                .recording(TranscribeRecordingInput {
                    id: meeting_id,
                    model,
                })
                .await?;
            let disposition = transcript_decisions
                .generated_disposition(runs.iter().map(|run| run.id.as_str()))
                .await?;
            let mut results: Vec<Value> = runs.into_iter().map(value).collect::<Result<_, _>>()?;
            for result in &mut results {
                add_publication(result, &disposition);
            }
            value(results)
        }
        Command::Capture {
            command:
                Capture::Settings {
                    transcribe_after_stop,
                    sources,
                    analyze_after_stop,
                    backup_microphone_uid,
                    clear_backup_microphone,
                },
        } => {
            let service = AudioSettingsService::new(store.clone(), store.clone());
            let mut preferences = service.get().await?;
            if let Some(enabled) = analyze_after_stop {
                let transcribe = enabled || preferences.transcribe_meetings_after_stop;
                preferences.set_after_stop(transcribe, enabled);
            }
            if let Some(enabled) = transcribe_after_stop {
                let analyze = enabled && preferences.analyze_meetings_after_stop;
                preferences.set_after_stop(enabled, analyze);
            }
            if let Some(ref source) = sources {
                preferences.meeting_audio_sources = serde_json::from_value(json!(source))?;
            }
            if clear_backup_microphone || backup_microphone_uid.is_some() {
                preferences.meeting_backup_microphone_uid = backup_microphone_uid.clone();
            }
            if sources.is_some()
                || transcribe_after_stop.is_some()
                || analyze_after_stop.is_some()
                || clear_backup_microphone
                || backup_microphone_uid.is_some()
            {
                preferences = service.save(&preferences).await?;
            }
            value(preferences)
        }
        Command::Capture {
            command:
                Capture::Record {
                    saved,
                    health,
                    microphone_uid,
                    system,
                    title,
                    seconds,
                    transcribe,
                    analyze_speakers,
                },
        } => {
            let app_fallback_title = title.is_none();
            let title = title.unwrap_or_else(|| "Meeting".into());
            let mut input = if saved {
                let preferences = AudioSettingsService::new(store.clone(), store.clone())
                    .get()
                    .await?;
                let devices = if preferences.meeting_audio_sources.includes_microphone() {
                    if preferences.microphone_uid.is_none()
                        && preferences.meeting_backup_microphone_uid.is_none()
                    {
                        return Err(ValidationError(
                            "Choose a preferred or backup microphone first".into(),
                        )
                        .into());
                    }
                    AudioInspectionService::new(native.clone())
                        .devices()
                        .await?
                } else {
                    Value::Null
                };
                jesinia_presentation::saved_meeting(
                    &preferences,
                    &devices,
                    title,
                    CaptureDuration::Timed {
                        maximum_seconds: seconds,
                    },
                )?
            } else {
                meeting::RecordMeetingInput {
                    capture: CaptureRecordingInput {
                        microphone_uid,
                        backup_microphone_uid: None,
                        system_audio: system,
                        title,
                        duration: jesinia_application::capture::CaptureDuration::Timed {
                            maximum_seconds: seconds,
                        },
                        app_fallback_title: false,
                        final_transcription: None,
                        release: None,
                    },
                    transcribe_after_stop: transcribe,
                    analyze_speakers,
                    recognition: None,
                }
            };
            input.capture.app_fallback_title = app_fallback_title;
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut interrupt =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
            let recording = meeting.record(input, stop.clone());
            tokio::pin!(recording);
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
            let recorded = loop {
                tokio::select! {
                    result = &mut recording => break result?,
                    Some(()) = interrupt.recv() => stop.store(true, std::sync::atomic::Ordering::SeqCst),
                    _ = tick.tick(), if health => eprintln!("{}",json!({"capture":capture.status()})),
                }
            };
            let disposition =
                transcript_decisions
                    .generated_disposition(recorded.finalization.iter().flat_map(|plan| {
                        plan.completed.iter().map(|source| source.run_id.as_str())
                    }))
                    .await?;
            let mut result = value(recorded)?;
            add_publication(&mut result, &disposition);
            Ok(result)
        }
        Command::Transcribe(args) => {
            let run = processing.run(args.request()).await?;
            let disposition = transcript_decisions
                .generated_disposition([&*run.id])
                .await?;
            let mut result = value(run)?;
            add_publication(&mut result, &disposition);
            Ok(result)
        }
        Command::Speakers { command } => match command {
            Speakers::Me { command } => command.execute(&speakers).await,
            Speakers::ExampleCounts => review_commands::speakers::example_counts(&speakers).await,
            Speakers::Teach(command) => command.execute(&library, &speakers).await,
            Speakers::SourceLabel { command } => command.execute(store, &library).await,
            Speakers::VoiceSamples { command } => {
                command
                    .execute(store, recording_work, player, &speakers)
                    .await
            }
            Speakers::Recognition { command } => command.execute(store, models, &meeting).await,
            Speakers::Rematch { command } => {
                let files = Arc::new(jesinia_infrastructure::audio::LocalAudioIdentity);
                let pass = RematchService::new(RematchDependencies {
                    library: store.clone(),
                    speakers: store.clone(),
                    embeddings: engine,
                    models: models.clone(),
                    ownership: recording_work.clone(),
                    work: store.clone(),
                    files: files.clone(),
                    history: store.clone(),
                });
                let history = RematchHistoryService::new(
                    store.clone(),
                    models,
                    recording_work,
                    store.clone(),
                    files.clone(),
                );
                let review = RematchReviewService::new(store, files);
                command.execute(pass, history, review, &speakers).await
            }
            Speakers::Clusters {
                recording,
                track,
                run,
            } => value(
                jesinia_application::cluster_edits::ClusterEditingService::new(
                    store.clone(),
                    store.clone(),
                    ownership.clone(),
                )
                .inspect(jesinia_application::cluster_edits::InspectClustersInput {
                    recording_id: recording,
                    track_id: track,
                    run_id: run,
                })
                .await?,
            ),
            Speakers::ReviewSuggestion { id } => value(speakers.review_suggestion(&id).await?),
            Speakers::Candidates { meeting } => value(speakers.candidates(&meeting).await?),
            Speakers::List => value(speakers.profiles().await?),
            Speakers::Create { name } => value(speakers.create(&name).await?),
            Speakers::Rename { id, name } => {
                speakers
                    .rename(RenameSpeakerInput {
                        id: id.clone(),
                        name: name.clone(),
                    })
                    .await?;
                Ok(json!({"renamed":id}))
            }
            Speakers::Delete { id } => {
                speakers.delete(&id).await?;
                Ok(json!({"deleted":id}))
            }
            Speakers::Examples { profile } => value(speakers.examples(profile.as_deref()).await?),
            Speakers::RemoveExample { id } => {
                speakers.remove_example(&id).await?;
                Ok(json!({"removed":id}))
            }
            Speakers::RebuildExample { id } => value(speakers.rebuild_example(&id).await?),
            Speakers::Diarize {
                meeting_id,
                track,
                start_ms,
                duration_ms,
            } => value(
                processing
                    .run(RunProcessingInput {
                        recording_id: meeting_id,
                        track_id: track,
                        model: "selected-diarization".into(),
                        start_ms,
                        duration_ms,
                        word_timestamps: false,
                    })
                    .await?,
            ),
            Speakers::Enroll {
                profile,
                meeting,
                track,
                start_ms,
                end_ms,
                confirmed,
            } => value(
                speakers
                    .enroll(EnrollSpeakerInput {
                        profile_id: profile,
                        recording_id: meeting,
                        track_id: track,
                        start_ms,
                        end_ms,
                        confirmed,
                    })
                    .await?,
            ),
            Speakers::Suggest {
                meeting,
                track,
                start_ms,
                end_ms,
                minimum_score,
                minimum_margin,
                minimum_examples,
            } => value(
                speakers
                    .suggest(SuggestSpeakerInput {
                        recording_id: meeting.to_string(),
                        track_id: track.to_string(),
                        start_ms,
                        end_ms,
                        policy: MatchPolicy {
                            minimum_score,
                            minimum_margin,
                            minimum_examples,
                        },
                    })
                    .await?,
            ),
            Speakers::Assign { segment, profile } => value(
                speakers
                    .correct(CorrectSegmentInput {
                        segment_id: segment.to_string(),
                        profile_id: Some(profile),
                        text: None,
                        action: ("assign").to_string(),
                    })
                    .await?,
            ),
            Speakers::Reject { segment } => value(
                speakers
                    .correct(CorrectSegmentInput {
                        segment_id: segment.to_string(),
                        profile_id: None,
                        text: None,
                        action: ("reject").to_string(),
                    })
                    .await?,
            ),
            Speakers::Unknown { segment } => value(
                speakers
                    .correct(CorrectSegmentInput {
                        segment_id: segment.to_string(),
                        profile_id: None,
                        text: None,
                        action: ("unknown").to_string(),
                    })
                    .await?,
            ),
            Speakers::Text { segment, text } => value(
                speakers
                    .correct(CorrectSegmentInput {
                        segment_id: segment.to_string(),
                        profile_id: None,
                        text: Some(text),
                        action: ("text").to_string(),
                    })
                    .await?,
            ),
            Speakers::SplitCluster {
                recording,
                run,
                speaker,
                at_ms,
            } => value(
                jesinia_application::cluster_edits::ClusterEditingService::new(
                    store.clone(),
                    store.clone(),
                    ownership.clone(),
                )
                .edit(jesinia_application::cluster_edits::EditClustersInput {
                    recording_id: recording,
                    run_id: run,
                    edit: jesinia_application::cluster_edits::ClusterEdit::Split { speaker, at_ms },
                })
                .await?,
            ),
            Speakers::MergeClusters {
                recording,
                run,
                speakers,
            } => value(
                jesinia_application::cluster_edits::ClusterEditingService::new(
                    store.clone(),
                    store.clone(),
                    ownership.clone(),
                )
                .edit(jesinia_application::cluster_edits::EditClustersInput {
                    recording_id: recording,
                    run_id: run,
                    edit: jesinia_application::cluster_edits::ClusterEdit::Merge { speakers },
                })
                .await?,
            ),
            Speakers::UndoClusterEdit { recording, run } => value(
                jesinia_application::cluster_edits::ClusterEditingService::new(
                    store.clone(),
                    store.clone(),
                    ownership.clone(),
                )
                .edit(jesinia_application::cluster_edits::EditClustersInput {
                    recording_id: recording,
                    run_id: run,
                    edit: jesinia_application::cluster_edits::ClusterEdit::Undo,
                })
                .await?,
            ),
            Speakers::Suggestions { recording } => {
                value(speakers.suggestions(recording.as_deref()).await?)
            }
            Speakers::ResolveSuggestion {
                id,
                review_revision,
                action,
                segment,
                profile,
            } => value(
                speakers
                    .resolve_suggestion(ResolveSuggestionInput {
                        id,
                        review_revision,
                        action,
                        segment_id: segment,
                        profile_id: profile,
                    })
                    .await?,
            ),
            Speakers::Undo { segment } => value(speakers.undo(&segment).await?),
        },
        Command::Prompts { command } => match command {
            Prompts::List => value(settings.prompts().await?),
            Prompts::Put { file, authorize } => {
                let mut p: PromptProfile = serde_json::from_slice(&tokio::fs::read(file).await?)?;
                p.authorized = authorize;
                settings.save_prompt(&p).await?;
                value(p)
            }
            Prompts::Revoke { id } => value(settings.revoke(&id).await?),
            Prompts::Test {
                bundle_id,
                text,
                dry_run,
            } => value(
                settings
                    .transform(TransformTextInput {
                        bundle_id: bundle_id.to_string(),
                        raw: text.to_string(),
                        dry_run,
                    })
                    .await?,
            ),
        },
        Command::Shortcuts { command } => match command {
            Shortcuts::List => value(settings.shortcuts().await?),
            Shortcuts::Set { file } => {
                let bindings: Vec<Shortcut> =
                    serde_json::from_slice(&tokio::fs::read(file).await?)?;
                settings.save_shortcuts(&bindings).await?;
                value(bindings)
            }
        },
        Command::Media {
            command: Media::Import { url },
        } => value(
            MediaService::new(media, guarded_audio.clone(), store, recording_work)
                .import(&url)
                .await?,
        ),
        Command::Media {
            command: Media::Transcribe { url, model },
        } => {
            let receipt = MediaTranscriptionService::new(
                Arc::new(MediaService::new(
                    media,
                    guarded_audio.clone(),
                    store.clone(),
                    recording_work,
                )),
                processing.clone(),
            )
            .transcribe(TranscribeMediaInput { url, model })
            .await?;
            if receipt.transcription_failure.is_some() {
                return Err(IncompleteMedia(receipt).into());
            }
            let disposition = transcript_decisions
                .generated_disposition(receipt.runs.iter().map(|run| run.id.as_str()))
                .await?;
            let mut result = value(receipt)?;
            add_publication(&mut result, &disposition);
            Ok(result)
        }
        Command::Benchmark {
            command: Benchmark::Run { suite },
        } => Ok(jesinia_application::evaluation::EvaluationService::new(
            Arc::new(jesinia_infrastructure::evaluation::EvaluationFiles {
                root: root.join("evaluations"),
            }),
            source,
            guarded_audio,
            processing,
        )
        .run(&suite)
        .await?),
        _ => unreachable!(),
    };
    pool.close().await;
    result
}
#[derive(Debug)]
struct IncompleteMedia(MediaTranscription);
impl std::fmt::Display for IncompleteMedia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Audio retained as {}; transcription failed: {}",
            self.0.recording.id,
            self.0
                .transcription_failure
                .as_deref()
                .unwrap_or("incomplete")
        )
    }
}
impl std::error::Error for IncompleteMedia {}
fn kind(error: &anyhow::Error) -> &'static str {
    if error.is::<review_commands::recordings::IncompleteBulk>() {
        return "incomplete";
    }
    if error.downcast_ref::<IncompleteCleanup>().is_some() {
        return "storage";
    }
    if error.downcast_ref::<IncompleteMedia>().is_some() {
        return "processing";
    }
    for cause in error.chain() {
        if let Some(failure) = cause.downcast_ref::<review_commands::ReviewRefused>() {
            return failure.0;
        }
        if let Some(failure) = cause.downcast_ref::<content_commands::ContentFailure>() {
            return failure.kind();
        }
        if let Some(kind) = transcript_commands::error_kind(cause) {
            return kind;
        }
        macro_rules! classify {($($type:ty),*)=>{$(if let Some(error)=cause.downcast_ref::<$type>(){let kind=error.kind();if kind!="nested"{return kind;}})*};}
        classify!(
            jesinia_application::cleanup::ListCleanupReviewsError,
            jesinia_application::cleanup::ShowCleanupReviewError,
            jesinia_application::cleanup::ReviewCleanupError,
            jesinia_application::cleanup::ApplyCleanupError,
            jesinia_application::cleanup::RestoreCleanupError,
            jesinia_application::storage::InspectStorageError,
            jesinia_application::storage::ReadRetentionPolicyError,
            jesinia_application::storage::SaveRetentionPolicyError,
            jesinia_application::storage::PreviewRetentionError,
            ImportRecordingsError,
            jesinia_application::analysis::AnalyzeMeetingError,
            jesinia_application::analysis::ShowMeetingAnalysisError,
            InspectMediaError,
            jesinia_application::meeting::ListPendingMeetingsError,
            MeetingAssistanceSettingsError,
            MeetingConnectionError,
            MeetingNotesHistoryError,
            SaveMeetingTemplateError,
            MeetingGenerationError,
            jesinia_application::scoring::ScoreDiarizationError,
            jesinia_application::scoring::ScoreSpeakerWordsError,
            jesinia_application::audio_locations::FingerprintAudioError,
            jesinia_application::audio_locations::RelinkAudioError,
            ListRecordingsError,
            ShowRecordingError,
            RenameRecordingError,
            InspectTracksError,
            ExportMarkdownError,
            ExportTextError,
            ExportXmlError,
            PlanImportError,
            DiscoverRecordingsError,
            MediaImportError,
            TranscribeMediaError,
            ImportLegacyError,
            PlayAudioError,
            PlaySegmentError,
            ListModelsError,
            InstallModelError,
            VerifyModelError,
            RemoveModelError,
            SelectModelError,
            SetDictationResidencyError,
            SelectMeetingModelError,
            SelectEmbeddingModelError,
            SelectedModelsError,
            TranscribeRecordingError,
            RetryProcessingError,
            jesinia_application::jobs::ListProcessingJobsError,
            jesinia_application::jobs::RecoverProcessingJobsError,
            ListSpeakersError,
            ReadMeError,
            MarkMeError,
            ClearMeError,
            AssignSpeakerError,
            BatchAssignError,
            RematchError,
            SaveRematchError,
            LoadRematchHistoryError,
            ListRematchCandidatesError,
            ConfirmRematchError,
            RejectRematchError,
            UndoRematchRejectionError,
            TeachSpeakerTurnError,
            jesinia_application::settings::ReadMeetingRecognitionError,
            jesinia_application::settings::EnableMeetingRecognitionError,
            jesinia_application::meeting::RestartRecognitionError,
            jesinia_application::source_labels::PreviewSourceLabelError,
            jesinia_application::source_labels::ApplySourceLabelError,
            jesinia_application::source_labels::ReviewSourceLabelUndoError,
            jesinia_application::source_labels::UndoSourceLabelError,
            jesinia_application::voice_review::SelectVoiceSamplesError,
            jesinia_application::voice_review::ScreenVoiceSamplesError,
            jesinia_application::voice_review::AuditionVoiceSampleError,
            ListSuggestionsError,
            ReviewSuggestionError,
            jesinia_application::cluster_edits::InspectClustersError,
            jesinia_application::cluster_edits::EditClustersError,
            ResolveSuggestionError,
            ListVoiceExamplesError,
            CreateSpeakerError,
            RenameSpeakerError,
            DeleteSpeakerError,
            RemoveVoiceExampleError,
            EnrollSpeakerError,
            RebuildVoiceExampleError,
            SuggestSpeakerError,
            CorrectSegmentError,
            UndoCorrectionError,
            EnrollmentCandidatesError,
            ListPromptsError,
            SavePromptError,
            RevokePromptError,
            ListShortcutsError,
            SaveShortcutsError,
            TransformTextError,
            ReadAudioPreferencesError,
            SaveAudioPreferencesError,
            CaptureRecordingError,
            RecoverCaptureError,
            ListAudioDevicesError,
            InspectPermissionsError,
            ListRecoverableCapturesError,
            InspectInterruptedCaptureError,
            SetCaptureDismissalError,
            jesinia_application::dictation::DictateSpeechError,
            jesinia_application::dictation::RecoverInsertionError,
            jesinia_application::dictation::ListDictationsError,
            jesinia_application::dictation::ShowDictationError,
            jesinia_application::dictation::ListenForDictationError,
            jesinia_application::evaluation::RunEvaluationError,
            jesinia_application::evaluation::ReadEvaluationReportError
        );
        if let Some(e) = cause.downcast_ref::<jesinia_application::meeting::RecordMeetingError>() {
            return e.kind();
        }
        if let Some(e) = cause.downcast_ref::<jesinia_application::meeting::FinalizeMeetingError>()
        {
            return e.kind();
        }
        if let Some(e) =
            cause.downcast_ref::<jesinia_application::processing_control::ShowProcessingRunError>()
        {
            return e.kind();
        }
        if let Some(e) = cause
            .downcast_ref::<jesinia_application::processing_control::CancelProcessingRunError>()
        {
            return e.kind();
        }
        if cause.is::<ValidationError>() {
            return "invalid_input";
        }
        if let Some(error) = cause.downcast_ref::<ProcessingError>() {
            return match error {
                ProcessingError::Cancelled(_) => "cancelled",
                ProcessingError::NotFound(_) => "not_found",
                ProcessingError::Unavailable(_) => "source",
                ProcessingError::Conflict(_) => "conflict",
                ProcessingError::Invalid(_) => "invalid_input",
                ProcessingError::Persistence(_) => "persistence",
                ProcessingError::Engine(_) => "model",
            };
        }
        if cause.is::<CapabilityError>() {
            return "capability";
        }
    }
    "operation_failed"
}
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            if matches!(
                e.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                print!("{e}");
                return;
            }
            println!(
                "{}",
                json!({"schema_version":1,"ok":false,"error":{"kind":"invalid_arguments","message":e.to_string()}})
            );
            std::process::exit(2)
        }
    };
    match execute(
        cli,
        #[cfg(test)]
        None,
    )
    .await
    {
        Ok(data) => println!("{}", json!({"schema_version":1,"ok":true,"data":data})),
        Err(error) => {
            let kind = kind(&error);
            let retained = error
                .downcast_ref::<IncompleteMedia>()
                .map(|e| json!(e.0))
                .or_else(|| {
                    error
                        .downcast_ref::<review_commands::recordings::IncompleteBulk>()
                        .map(|e| e.0.clone())
                })
                .or_else(|| {
                    error
                        .downcast_ref::<IncompleteCleanup>()
                        .map(|e| json!(e.0))
                })
                .or_else(|| {
                    error.chain().find_map(|e| {
                        e.downcast_ref::<jesinia_application::processing::TranscribeRecordingError>(
                        )
                        .and_then(|e| e.retained())
                    })
                })
                .or_else(|| {
                    error.chain().find_map(|e| {
                        e.downcast_ref::<jesinia_application::analysis::AnalyzeMeetingError>()
                            .and_then(|e| e.retained())
                    })
                })
                .or_else(|| {
                    error.chain().find_map(|e| {
                        e.downcast_ref::<jesinia_application::meeting::FinalizeMeetingError>()
                            .and_then(|e| e.retained())
                    })
                })
                .or_else(|| {
                    error.chain().find_map(|e| {
                        e.downcast_ref::<jesinia_application::meeting::RecordMeetingError>()
                            .and_then(|e| e.retained_recording_id())
                            .map(|id| json!({"recording_id":id}))
                    })
                });
            let mut details = json!({"kind":kind,"message":error.to_string(),
                "causes":error.chain().map(ToString::to_string).collect::<std::collections::BTreeSet<_>>()});
            if let Some(context) = error.chain().find_map(|cause| {
                cause
                    .downcast_ref::<content_commands::ContentFailure>()
                    .and_then(content_commands::ContentFailure::details)
                    .or_else(|| transcript_commands::error_details(cause))
            }) {
                details["details"] = context;
            }
            println!(
                "{}",
                json!({"schema_version":1,"ok":false,"retained_result":retained,"error":details})
            );
            std::process::exit(match kind {
                "invalid_input" | "invalid_arguments" => 2,
                "not_found" => 3,
                "confirmation_required" => 4,
                "conflict" | "revision_conflict" | "candidate_changed" | "already_decided"
                | "ineligible_preview" | "preview_pending" | "original_absent" => 5,
                "cancelled" => 6,
                _ => 1,
            });
        }
    }
}

#[derive(Debug)]
struct IncompleteCleanup(jesinia_application::cleanup::CleanupReview);
impl std::fmt::Display for IncompleteCleanup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cleanup needs attention; files retained; inspect review {}",
            self.0.id
        )
    }
}
impl std::error::Error for IncompleteCleanup {}
fn cleanup_value(
    review: jesinia_application::cleanup::CleanupReview,
) -> anyhow::Result<serde_json::Value> {
    if review.state == jesinia_application::cleanup::CleanupState::NeedsAttention {
        return Err(IncompleteCleanup(review).into());
    }
    value(review)
}

#[cfg(test)]
mod candidate_tests;
