use async_trait::async_trait;
use chrono::Utc;
use jesinia_domain::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use uuid::Uuid;

macro_rules! operation_error {
    ($name:ident, sources {$($source_variant:ident:$source_type:ty => $source_kind:literal),* $(,)?}, values {$($value_variant:ident => $value_kind:literal),* $(,)?}) => {
        #[derive(Debug,thiserror::Error)]pub enum $name {
            $(#[error(transparent)] $source_variant(#[from] $source_type),)*
            $(#[error("{0}")] $value_variant(String),)*
        }
        impl $name{pub fn kind(&self)->&'static str{match self{$(Self::$source_variant(_)=>$source_kind,)*$(Self::$value_variant(_)=>$value_kind,)*}}}
    };
}
pub mod audio_locations;
pub mod jobs;
pub mod meeting;
pub mod meeting_assistance;
pub mod processing;
pub mod processing_control;
pub mod recording_folder;
pub mod recording_work;
pub mod reservation;
pub mod settings;
pub mod source_labels;
pub mod speakers;
mod transcript_export;
pub mod transcript_snapshot;
pub mod transcripts;
pub mod voice_review;
pub use transcript_export::{ExportJsonlError, ExportXmlError};

#[derive(Debug, thiserror::Error)]
#[error("persistence operation failed: {source}")]
pub struct PersistenceError {
    #[source]
    source: Box<dyn std::error::Error + Send + Sync>,
}
impl PersistenceError {
    pub fn new(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(error),
        }
    }
}
#[derive(Debug, thiserror::Error)]
#[error("capability operation failed: {source}")]
pub struct CapabilityError {
    #[source]
    source: Box<dyn std::error::Error + Send + Sync>,
}
impl CapabilityError {
    pub fn new(error: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self {
            source: Box::new(error),
        }
    }
    pub fn message(message: impl Into<String>) -> Self {
        Self::new(std::io::Error::other(message.into()))
    }
}

operation_error!(ImportRecordingsError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence",Source:CapabilityError=>"source"},values{});
operation_error!(ListRecordingsError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ShowRecordingError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(RenameRecordingError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
operation_error!(InspectTracksError,sources{Read:ShowRecordingError=>"nested",Source:CapabilityError=>"source"},values{});
operation_error!(ExportTextError,sources{Read:ShowRecordingError=>"nested"},values{});
operation_error!(ExportMarkdownError,sources{Read:ShowRecordingError=>"nested"},values{});
operation_error!(PlanImportError,sources{Invalid:ValidationError=>"invalid_input",Source:CapabilityError=>"source"},values{});
operation_error!(DiscoverRecordingsError,sources{Source:CapabilityError=>"source"},values{});
operation_error!(InspectMediaError,sources{Source:CapabilityError=>"source"},values{});
operation_error!(MediaImportError,sources{Source:CapabilityError=>"source",Persistence:PersistenceError=>"persistence",Admission:recording_work::RecordingAdmissionError=>"recording_admission"},values{});
operation_error!(ImportLegacyError,sources{Source:CapabilityError=>"source",Persistence:PersistenceError=>"persistence"},values{});
#[derive(Debug, Clone)]
pub struct ImportRecordingsInput {
    pub path: std::path::PathBuf,
    pub dry_run: bool,
}
#[derive(Debug, Clone)]
pub struct RenameRecordingInput {
    pub id: String,
    pub title: String,
}
#[derive(Debug, Clone)]
pub struct ImportLegacyInput {
    pub path: std::path::PathBuf,
    pub dry_run: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingDetail {
    pub recording: Recording,
    pub tracks: Vec<AudioTrack>,
    pub segments: Vec<TranscriptSegment>,
    pub runs: Vec<ProcessingRun>,
    pub corrections: Vec<Correction>,
    pub attributions: Vec<jesinia_domain::reconciliation::SegmentAttribution>,
    #[serde(default)]
    pub word_attributions: Vec<jesinia_domain::word_timing::WordAttribution>,
    pub unmapped_corrected_segments: Vec<String>,
    /// Advances whenever Current membership or a correction changes, including
    /// a change that restores an earlier state.
    #[serde(default, skip_serializing)]
    pub transcript_revision: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Discovery {
    pub root: String,
    pub recordings: Vec<ImportBundle>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct ImportReport {
    pub imported: usize,
    pub existing: usize,
    pub recordings: Vec<String>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct RecordingAudit {
    pub meetings: usize,
    pub microphone: usize,
    pub system: usize,
    pub both: usize,
    pub usable_alignment: usize,
    pub diarized_claims: usize,
    pub missing_source_audio: usize,
    pub duration_ms_sorted: Vec<i64>,
    pub source_formats: Vec<String>,
    pub recovered_source_claims: usize,
    pub timed_segments: usize,
    pub untimed_segments: usize,
    pub warnings: Vec<String>,
}
impl Discovery {
    pub fn audit(&self) -> RecordingAudit {
        let has =
            |r: &ImportBundle, k: TrackKind| r.tracks.iter().any(|t| t.kind == k && t.available);
        let mut durations: Vec<_> = self
            .recordings
            .iter()
            .filter_map(|r| r.recording.duration_ms)
            .collect();
        durations.sort();
        let mut formats = std::collections::BTreeSet::new();
        for r in &self.recordings {
            for t in &r.tracks {
                if let Some(ext) = Path::new(&t.path).extension() {
                    formats.insert(ext.to_string_lossy().to_string());
                }
            }
        }
        RecordingAudit {
            meetings: self.recordings.len(),
            microphone: self
                .recordings
                .iter()
                .filter(|r| has(r, TrackKind::Microphone))
                .count(),
            system: self
                .recordings
                .iter()
                .filter(|r| has(r, TrackKind::System))
                .count(),
            both: self
                .recordings
                .iter()
                .filter(|r| has(r, TrackKind::Microphone) && has(r, TrackKind::System))
                .count(),
            usable_alignment: self
                .recordings
                .iter()
                .filter(|r| {
                    r.tracks
                        .iter()
                        .filter(|t| matches!(t.kind, TrackKind::Microphone | TrackKind::System))
                        .any(|t| t.available && t.meeting_offset_ms().is_some())
                })
                .count(),
            diarized_claims: self
                .recordings
                .iter()
                .filter(|r| {
                    r.original["transcript"]["diarizationSegments"]
                        .as_array()
                        .is_some_and(|s| !s.is_empty())
                })
                .count(),
            missing_source_audio: self
                .recordings
                .iter()
                .filter(|r| {
                    !has(r, TrackKind::Microphone)
                        && !has(r, TrackKind::System)
                        && !has(r, TrackKind::File)
                })
                .count(),
            duration_ms_sorted: durations,
            source_formats: formats.into_iter().collect(),
            recovered_source_claims: self
                .recordings
                .iter()
                .filter(|r| r.original["transcript"]["recoveredFromCrash"] == true)
                .count(),
            timed_segments: self
                .recordings
                .iter()
                .flat_map(|r| &r.segments)
                .filter(|s| s.start_ms.is_some())
                .count(),
            untimed_segments: self
                .recordings
                .iter()
                .flat_map(|r| &r.segments)
                .filter(|s| s.start_ms.is_none())
                .count(),
            warnings: self
                .warnings
                .iter()
                .cloned()
                .chain(self.recordings.iter().flat_map(|r| r.warnings.clone()))
                .collect(),
        }
    }
}
#[async_trait]
pub trait RecordingSource: Send + Sync {
    async fn discover(&self, root: &Path) -> Result<Discovery, CapabilityError>;
    async fn import_file(&self, path: &Path) -> Result<ImportBundle, CapabilityError>;
    async fn inspect_tracks(&self, tracks: &[AudioTrack]) -> Result<Vec<Value>, CapabilityError>;
}
#[async_trait]
pub trait LibraryQueries: Send + Sync {
    async fn list(&self, search: Option<&str>) -> Result<Vec<Recording>, PersistenceError>;
    async fn detail(&self, id: &str) -> Result<Option<RecordingDetail>, PersistenceError>;
}
/// A recording row with its membership in the current library search.
pub struct RecordingListEntry {
    pub recording: Recording,
    pub matches_search: bool,
}

#[async_trait]
pub trait RecordingListEntryQueries: Send + Sync {
    async fn recording_list_entry(
        &self,
        id: &str,
        search: Option<&str>,
    ) -> Result<Option<RecordingListEntry>, PersistenceError>;
}

#[async_trait]
pub trait LibraryWrites: Send + Sync {
    async fn import(&self, bundle: &ImportBundle) -> Result<bool, PersistenceError>;
    async fn publish_capture(
        &self,
        bundle: &ImportBundle,
        _lease: &dyn capture::CaptureLease,
    ) -> Result<bool, PersistenceError> {
        self.import(bundle).await
    }
    async fn rename(&self, id: &str, title: &str) -> Result<bool, PersistenceError>;
}
/// Whether a diarization run speaks for its whole source. Bounded (start or
/// duration limited) runs stay in history but must not replace full-source
/// attribution, matching the legacy transcript publication coverage rule.
/// Cluster-edit runs carry no request, so they inherit the coverage of the
/// speech run they were derived from; an unresolvable chain is not full.
pub(crate) fn covers_full_source(run: &ProcessingRun, runs: &[ProcessingRun]) -> bool {
    let mut current = run;
    for _ in 0..=runs.len() {
        let Some(source) = current.configuration["human_edit_source_run"].as_str() else {
            let request = &current.configuration["request"];
            return (request["start_ms"].is_null() || request["start_ms"].as_i64() == Some(0))
                && request["duration_ms"].is_null();
        };
        match runs.iter().find(|r| r.id == source) {
            Some(parent) => current = parent,
            None => return false,
        }
    }
    false
}
/// The retained intervals that currently speak for each source.
pub struct SpeakerIntervalSelection {
    pub intervals: Vec<SpeakerInterval>,
    /// Sources whose selected run covers the whole source.
    pub analyzed_tracks: std::collections::BTreeSet<String>,
}
/// The speaker-detection run that currently speaks for one source.
pub(crate) struct SpeakerRun<'a> {
    pub run: &'a ProcessingRun,
    /// False for a bounded run, which may be shown but never counts as full.
    pub full: bool,
    intervals: Option<Vec<SpeakerInterval>>,
}
impl SpeakerRun<'_> {
    /// Evidence used for teaching must describe this exact source timeline.
    pub(crate) fn teaching_intervals(&self, track: &AudioTrack) -> Option<&[SpeakerInterval]> {
        let intervals = self.intervals.as_deref()?;
        let offset = track.meeting_offset_ms()?;
        let within_source = intervals.iter().all(|interval| {
            interval.validate().is_ok()
                && interval.track_id.as_deref() == Some(track.id.as_str())
                && interval.start_ms >= offset
                && interval
                    .end_ms
                    .checked_sub(offset)
                    .is_some_and(|end| track.duration_ms.is_none_or(|duration| end <= duration))
        });
        within_source.then_some(intervals)
    }
}
/// The one run selection shared by displayed attribution and enrollment
/// candidates, keyed by source. Completed runs are read in recorded order; a run
/// made for a transcript that is not Current is skipped, and a bounded run never
/// replaces a full-source one. `only` names an analysis's own runs, which may
/// preview a transcript that has not become Current.
pub(crate) fn current_speaker_runs<'a>(
    d: &'a RecordingDetail,
    only: Option<&[String]>,
) -> std::collections::BTreeMap<String, SpeakerRun<'a>> {
    speaker_runs(d, only, false)
}

fn speaker_runs<'a>(
    d: &'a RecordingDetail,
    only: Option<&[String]>,
    skip_unreadable: bool,
) -> std::collections::BTreeMap<String, SpeakerRun<'a>> {
    let mut latest = std::collections::BTreeMap::<String, SpeakerRun<'a>>::new();
    for run in d.runs.iter().filter(|r| {
        r.kind == "diarization"
            && r.status == "completed"
            && only.is_none_or(|ids| ids.contains(&r.id))
    }) {
        let track = run.configuration["track"]["id"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        if only.is_none()
            && let Some(transcription) =
                run.configuration["attribution_transcription_run_id"].as_str()
            && !d.segments.iter().any(|segment| {
                segment.run_id == transcription && segment.track_id.as_deref() == Some(&track)
            })
        {
            continue;
        }
        let full = covers_full_source(run, &d.runs);
        if latest
            .get(&track)
            .is_some_and(|current| current.full && !full)
        {
            continue;
        }
        let intervals = serde_json::from_value(run.result["intervals"].clone()).ok();
        if !skip_unreadable || intervals.is_some() {
            latest.insert(
                track,
                SpeakerRun {
                    run,
                    full,
                    intervals,
                },
            );
        }
    }
    latest
}
/// Choose intervals from completed runs, given in the order they were recorded.
pub fn select_speaker_intervals(d: &RecordingDetail) -> SpeakerIntervalSelection {
    // The reader keeps its existing fallback when a newer payload is unreadable.
    let latest = speaker_runs(d, None, true);
    let analyzed_tracks = latest
        .iter()
        .filter(|(_, selected)| selected.full)
        .map(|(track, _)| track.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let intervals = latest
        .into_values()
        .filter_map(|selected| selected.intervals)
        .flatten()
        .collect::<Vec<_>>();
    SpeakerIntervalSelection {
        intervals,
        analyzed_tracks,
    }
}
/// Derive anonymous attribution from retained intervals at read time. Nothing
/// here is persisted, so original runs replay unchanged.
pub fn attribute_speakers(d: &mut RecordingDetail) {
    let SpeakerIntervalSelection {
        intervals,
        analyzed_tracks,
    } = select_speaker_intervals(d);
    d.attributions = jesinia_domain::reconciliation::reconcile(&d.segments, &intervals);
    d.word_attributions = jesinia_domain::word_timing::reconcile_words(
        &d.segments,
        &intervals,
        &d.attributions,
        &d.tracks,
    );
    let unanalyzed = d
        .segments
        .iter()
        .filter(|s| {
            s.track_id
                .as_ref()
                .is_none_or(|t| !analyzed_tracks.contains(t))
        })
        .map(|s| s.id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for attribution in &mut d.attributions {
        if unanalyzed.contains(attribution.segment_id.as_str()) {
            attribution.mark_unanalyzed();
        }
    }
    for word in &mut d.word_attributions {
        if unanalyzed.contains(word.segment_id.as_str()) {
            word.attribution.mark_unanalyzed();
        }
    }
}
#[derive(Clone)]
pub struct LibraryService {
    queries: Arc<dyn LibraryQueries>,
    writes: Arc<dyn LibraryWrites>,
    source: Arc<dyn RecordingSource>,
}
impl LibraryService {
    pub fn new(
        queries: Arc<dyn LibraryQueries>,
        writes: Arc<dyn LibraryWrites>,
        source: Arc<dyn RecordingSource>,
    ) -> Self {
        Self {
            queries,
            writes,
            source,
        }
    }
    pub async fn import_path(
        &self,
        input: ImportRecordingsInput,
    ) -> Result<ImportReport, ImportRecordingsError> {
        let path = input.path.as_path();
        let dry_run = input.dry_run;
        let discovery = inspect_import_source(self.source.as_ref(), path).await?;
        let mut report = ImportReport {
            imported: 0,
            existing: 0,
            recordings: vec![],
            warnings: discovery.warnings,
        };
        for bundle in discovery.recordings {
            for s in &bundle.segments {
                s.validate()?;
            }
            report.warnings.extend(bundle.warnings.clone());
            report.recordings.push(bundle.recording.id.clone());
            if dry_run {
                continue;
            }
            if self.writes.import(&bundle).await? {
                report.imported += 1;
            } else {
                report.existing += 1;
            }
        }
        Ok(report)
    }
    pub async fn list(&self, search: Option<&str>) -> Result<Vec<Recording>, ListRecordingsError> {
        Ok(self.queries.list(search).await?)
    }
    pub async fn show(&self, id: &str) -> Result<RecordingDetail, ShowRecordingError> {
        let mut d = self
            .queries
            .detail(id)
            .await?
            .ok_or_else(|| ShowRecordingError::NotFound(id.into()))?;
        order_segments(&mut d.segments);
        let active = d
            .segments
            .iter()
            .map(|s| s.id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        d.unmapped_corrected_segments = d
            .corrections
            .iter()
            .filter(|c| !active.contains(c.segment_id.as_str()))
            .map(|c| c.segment_id.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        attribute_speakers(&mut d);
        Ok(d)
    }
    pub async fn tracks(&self, id: &str) -> Result<Vec<Value>, InspectTracksError> {
        let detail = self.show(id).await?;
        Ok(self.source.inspect_tracks(&detail.tracks).await?)
    }
    pub async fn rename(&self, input: RenameRecordingInput) -> Result<(), RenameRecordingError> {
        let id = &input.id;
        let title = &input.title;
        Recording::validate_title(title)?;
        if !self.writes.rename(id, title).await? {
            return Err(RenameRecordingError::NotFound(id.into()));
        }
        Ok(())
    }
    pub async fn export_markdown(&self, id: &str) -> Result<String, ExportMarkdownError> {
        use jesinia_domain::corrections::SpeakerOverride;
        let d = self.show(id).await?;
        let mut text = format!(
            "# {}\n\nRecording: {}\n\n",
            d.recording.title(),
            d.recording.id
        );
        for segment in d.segments {
            let correction = jesinia_domain::corrections::resolve(&segment.id, &d.corrections);
            let words = correction.text.as_deref().unwrap_or(&segment.text);
            let speaker = match correction.speaker.as_ref() {
                Some(SpeakerOverride::Profile(id)) => id.clone(),
                Some(SpeakerOverride::Group(label)) => format!("Group: {label}"),
                Some(SpeakerOverride::Unknown) | None => "Unknown".into(),
            };
            let time = segment
                .start_ms
                .map(|x| format!("{:.3}s", x as f64 / 1000.))
                .unwrap_or_else(|| "untimed".into());
            text.push_str(&format!("- [{time}] {speaker}: {words}\n"));
        }
        Ok(text)
    }
    pub async fn export_text(&self, id: &str) -> Result<String, ExportTextError> {
        let detail = self.show(id).await?;
        Ok(detail
            .segments
            .iter()
            .map(|segment| {
                jesinia_domain::corrections::resolve(&segment.id, &detail.corrections)
                    .text
                    .unwrap_or_else(|| segment.text.clone())
            })
            .collect::<Vec<_>>()
            .join("\n\n"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    #[serde(default)]
    pub experimental_word_timestamps: bool,
    pub id: String,
    pub category: String,
    pub revision: String,
    pub installed: bool,
    pub verified: bool,
    pub bytes: Option<u64>,
    pub license: String,
    pub path: Option<String>,
    pub detail: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelDownloadProgress {
    pub model: String,
    pub file: String,
    pub file_index: usize,
    pub total_files: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}
#[async_trait]
pub trait LocalModels: Send + Sync {
    fn download_progress(&self) -> Option<ModelDownloadProgress> {
        None
    }
    async fn selection(&self) -> Result<ModelSelection, CapabilityError>;
    async fn set_dictation_residency(
        &self,
        _residency: DictationResidency,
    ) -> Result<(), CapabilityError> {
        Err(CapabilityError::message("Model preferences are read-only"))
    }
    /// `None` makes meetings follow the dictation model.
    async fn set_meeting_asr(&self, _id: Option<&str>) -> Result<(), CapabilityError> {
        Err(CapabilityError::message("Model preferences are read-only"))
    }
    async fn select(&self, id: &str) -> Result<(), CapabilityError>;
    async fn select_embedding(&self, id: &str) -> Result<(), CapabilityError>;
    async fn list(&self) -> Result<Vec<ModelInfo>, CapabilityError>;
    async fn install(&self, id: &str) -> Result<ModelInfo, CapabilityError>;
    async fn verify(&self, id: &str) -> Result<ModelInfo, CapabilityError>;
    async fn readiness(&self, id: &str) -> Result<ModelInfo, CapabilityError> {
        self.verify(id).await
    }
    async fn remove(&self, id: &str) -> Result<(), CapabilityError>;
}
/// How long the dictation model stays in memory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DictationResidency {
    #[default]
    Always,
    TenMinutes,
    SaveMemory,
}
impl DictationResidency {
    /// `None` never expires while something keeps the model ready.
    pub fn idle_timeout(self) -> Option<std::time::Duration> {
        match self {
            Self::Always => None,
            Self::TenMinutes => Some(std::time::Duration::from_secs(600)),
            Self::SaveMemory => Some(std::time::Duration::from_secs(60)),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredSelection", into = "StoredSelection")]
pub struct ModelSelection {
    pub dictation_residency: DictationResidency,
    /// Dictation and files.
    pub asr: String,
    /// `None` follows `asr`. An explicit choice stays, even when equal to it.
    pub meeting_asr: Option<String>,
    pub diarization: String,
    pub embedding: String,
}
impl ModelSelection {
    pub fn meeting_asr_id(&self) -> &str {
        self.meeting_asr.as_deref().unwrap_or(&self.asr)
    }
}
/// The `selection.json` shape. `dictation_preload` is written for older builds,
/// which drop the newer fields if they rewrite the file.
#[derive(Serialize, Deserialize)]
struct StoredSelection {
    #[serde(default)]
    dictation_preload: Option<bool>,
    #[serde(default)]
    dictation_residency: Option<DictationResidency>,
    asr: String,
    #[serde(default)]
    meeting_asr: Option<String>,
    diarization: String,
    #[serde(default = "default_embedding_choice")]
    embedding: String,
}
impl From<StoredSelection> for ModelSelection {
    fn from(stored: StoredSelection) -> Self {
        let legacy = if stored.dictation_preload == Some(false) {
            DictationResidency::SaveMemory
        } else {
            DictationResidency::Always
        };
        Self {
            dictation_residency: stored.dictation_residency.unwrap_or(legacy),
            asr: stored.asr,
            meeting_asr: stored.meeting_asr,
            diarization: stored.diarization,
            embedding: stored.embedding,
        }
    }
}
impl From<ModelSelection> for StoredSelection {
    fn from(selection: ModelSelection) -> Self {
        Self {
            dictation_preload: Some(selection.dictation_residency == DictationResidency::Always),
            dictation_residency: Some(selection.dictation_residency),
            asr: selection.asr,
            meeting_asr: selection.meeting_asr,
            diarization: selection.diarization,
            embedding: selection.embedding,
        }
    }
}
fn default_embedding_choice() -> String {
    "speakrs-community-1-coreml".into()
}
impl Default for ModelSelection {
    fn default() -> Self {
        Self {
            dictation_residency: DictationResidency::Always,
            asr: "whisper-base.en".into(),
            meeting_asr: None,
            diarization: "nemotron3-fast128".into(),
            embedding: default_embedding_choice(),
        }
    }
}
operation_error!(ListModelsError,sources{Provider:CapabilityError=>"capability"},values{});
operation_error!(InstallModelError,sources{Provider:CapabilityError=>"capability"},values{});
operation_error!(VerifyModelError,sources{Provider:CapabilityError=>"capability"},values{});
operation_error!(RemoveModelError,sources{Provider:CapabilityError=>"capability"},values{});
operation_error!(SetDictationResidencyError,sources{Provider:CapabilityError=>"capability"},values{});
operation_error!(SelectMeetingModelError,sources{Provider:CapabilityError=>"capability"},values{Unsupported=>"invalid_input"});
operation_error!(SelectModelError,sources{Provider:CapabilityError=>"capability"},values{});
operation_error!(SelectedModelsError,sources{Provider:CapabilityError=>"capability"},values{});
operation_error!(SelectEmbeddingModelError,sources{Provider:CapabilityError=>"capability"},values{Unsupported=>"invalid_input"});
pub struct ModelService {
    models: Arc<dyn LocalModels>,
}
impl ModelService {
    pub async fn set_dictation_residency(
        &self,
        residency: DictationResidency,
    ) -> Result<ModelSelection, SetDictationResidencyError> {
        self.models.set_dictation_residency(residency).await?;
        Ok(self.models.selection().await?)
    }
    /// `None` follows dictation and needs no weights.
    pub async fn select_meeting_asr(
        &self,
        id: Option<&str>,
    ) -> Result<ModelSelection, SelectMeetingModelError> {
        if let Some(id) = id {
            let model = self.models.readiness(id).await?;
            if model.category != "asr" || !model.installed || !model.verified {
                return Err(SelectMeetingModelError::Unsupported(
                    "Choose an installed, verified transcription model for meetings".into(),
                ));
            }
        }
        self.models.set_meeting_asr(id).await?;
        Ok(self.models.selection().await?)
    }
    pub fn download_progress(&self) -> Option<ModelDownloadProgress> {
        self.models.download_progress()
    }
    pub async fn select_embedding(
        &self,
        id: &str,
    ) -> Result<ModelSelection, SelectEmbeddingModelError> {
        let model = self.models.readiness(id).await?;
        if !model.verified || model.detail["provides_voice_embeddings"] != true {
            return Err(SelectEmbeddingModelError::Unsupported(
                "Choose an installed, verified bundle that supplies voice embeddings".into(),
            ));
        }
        self.models.select_embedding(id).await?;
        Ok(self.models.selection().await?)
    }

    pub async fn selection(&self) -> Result<ModelSelection, SelectedModelsError> {
        Ok(self.models.selection().await?)
    }
    pub async fn select(&self, id: &str) -> Result<ModelSelection, SelectModelError> {
        let model = self.models.readiness(id).await?;
        if !model.verified {
            return Err(CapabilityError::message(
                "install and verify the model before selecting it",
            )
            .into());
        }
        self.models.select(id).await?;
        Ok(self.models.selection().await?)
    }

    pub fn new(models: Arc<dyn LocalModels>) -> Self {
        Self { models }
    }
    pub async fn list(&self) -> Result<Vec<ModelInfo>, ListModelsError> {
        let selected = self.models.selection().await?;
        let mut list = self.models.list().await?;
        for m in &mut list {
            m.detail["selected"] = json!(selected.asr == m.id || selected.diarization == m.id);
            m.detail["selected_for_meetings"] = json!(selected.meeting_asr_id() == m.id);
            m.detail["selected_for_embeddings"] = json!(selected.embedding == m.id);
        }
        Ok(list)
    }
    pub async fn install(&self, id: &str) -> Result<ModelInfo, InstallModelError> {
        Ok(self.models.install(id).await?)
    }
    pub async fn verify(&self, id: &str) -> Result<ModelInfo, VerifyModelError> {
        Ok(self.models.verify(id).await?)
    }
    pub async fn remove(&self, id: &str) -> Result<(), RemoveModelError> {
        self.models.remove(id).await?;
        Ok(())
    }
}
pub fn now() -> String {
    Utc::now().to_rfc3339()
}
pub fn new_id() -> String {
    Uuid::new_v4().to_string()
}
pub fn receipt() -> Value {
    json!({"application_version":env!("CARGO_PKG_VERSION"),"local_only":true})
}

async fn inspect_import_source(
    source: &dyn RecordingSource,
    path: &Path,
) -> Result<Discovery, CapabilityError> {
    let mut discovery = if path.is_file() {
        Discovery {
            root: path.display().to_string(),
            recordings: vec![source.import_file(path).await?],
            warnings: vec![],
        }
    } else {
        source.discover(path).await?
    };
    discovery.recordings.retain(|bundle| {
        if bundle.recording.source_key.starts_with("parakeet:capture:") {
            discovery.warnings.push(format!(
                "{}: import native sessions through capture recovery in their owning library",
                bundle.recording.id
            ));
            return false;
        }
        true
    });
    Ok(discovery)
}
pub struct DiscoveryService {
    source: Arc<dyn RecordingSource>,
}
impl DiscoveryService {
    pub fn new(source: Arc<dyn RecordingSource>) -> Self {
        Self { source }
    }
    pub async fn plan_import(&self, path: &Path) -> Result<ImportReport, PlanImportError> {
        let discovery = inspect_import_source(self.source.as_ref(), path).await?;
        let mut report = ImportReport {
            imported: 0,
            existing: 0,
            recordings: vec![],
            warnings: discovery.warnings,
        };
        for bundle in discovery.recordings {
            for segment in &bundle.segments {
                segment.validate()?;
            }
            report.recordings.push(bundle.recording.id);
            report.warnings.extend(bundle.warnings);
        }
        Ok(report)
    }
    pub async fn discover(&self, path: &Path) -> Result<Discovery, DiscoverRecordingsError> {
        Ok(self.source.discover(path).await?)
    }
}
#[async_trait]
pub trait MediaImport: Send + Sync {
    async fn inspect(&self, url: &str) -> Result<Value, CapabilityError>;
    /// Resolve the exact recording before any producer I/O.
    fn recording_id(&self, url: &str) -> Result<String, CapabilityError>;
    async fn download(
        &self,
        url: &str,
        expected_recording: &str,
    ) -> Result<ImportBundle, CapabilityError>;
}
pub struct MediaService {
    media: Arc<dyn MediaImport>,
    writes: Arc<dyn LibraryWrites>,
    queries: Arc<dyn RecordingListEntryQueries>,
    admission: recording_work::RecordingWorkAdmission,
}
impl MediaService {
    pub fn new<Q: RecordingListEntryQueries + recording_work::RecordingWorkQueries + 'static>(
        media: Arc<dyn MediaImport>,
        writes: Arc<dyn LibraryWrites>,
        queries: Arc<Q>,
        ownership: Arc<dyn recording_work::RecordingWorkOwnership>,
    ) -> Self {
        let admission = recording_work::RecordingWorkAdmission::new(ownership, queries.clone());
        Self {
            media,
            writes,
            queries,
            admission,
        }
    }
    pub async fn inspect(&self, url: &str) -> Result<Value, InspectMediaError> {
        Ok(self.media.inspect(url).await?)
    }
    pub async fn import(&self, url: &str) -> Result<Recording, MediaImportError> {
        self.import_with_admission(url)
            .await
            .map(|(recording, _)| recording)
    }

    async fn import_with_admission(
        &self,
        url: &str,
    ) -> Result<(Recording, Arc<dyn recording_work::RecordingWorkLease>), MediaImportError> {
        let recording_id = self.media.recording_id(url)?;
        let lease = self.admission.admit(&recording_id).await?;
        let url = url.to_owned();
        let media = self.media.clone();
        let writes = self.writes.clone();
        // The producer can write files before the import statement. Keep its
        // admission and the dispatched write alive through disconnects.
        let recording_id =
            recording_work::finish_recording_work(lease.clone(), move |lease| async move {
                let bundle = media.download(&url, &recording_id).await?;
                if bundle.recording.id != recording_id {
                    return Err(MediaImportError::Source(CapabilityError::message(
                        "the media producer returned a different recording",
                    )));
                }
                lease
                    .verify()
                    .await
                    .map_err(recording_work::RecordingAdmissionError::from)?;
                writes.import(&bundle).await?;
                Ok(recording_id)
            })
            .await
            .map_err(PersistenceError::new)??;
        let recording = self
            .queries
            .recording_list_entry(&recording_id, None)
            .await?
            .ok_or_else(|| {
                PersistenceError::new(std::io::Error::other("imported recording is missing"))
            })?
            .recording;
        Ok((recording, lease))
    }
}

pub mod evaluation;
pub mod playback;
pub mod scoring;

#[async_trait]
pub trait AudioPlayback: Send + Sync {
    async fn play(
        &self,
        track: &AudioTrack,
        start_ms: i64,
        duration_ms: i64,
    ) -> Result<(), CapabilityError>;
    /// An audition adapter that dispatches blocking scratch work must retain the
    /// lease independently until that work and its scratch have settled.
    async fn play_voice_clip(
        &self,
        track: &AudioTrack,
        start_ms: i64,
        duration_ms: i64,
        lease: Arc<dyn recording_work::RecordingWorkLease>,
    ) -> Result<(), CapabilityError> {
        let result = self.play(track, start_ms, duration_ms).await;
        drop(lease);
        result
    }

    async fn play_from(&self, track: &AudioTrack, start_ms: i64) -> Result<(), CapabilityError>;

    async fn playback_file(&self, track: &AudioTrack) -> Option<playback::PlaybackFile> {
        track.available.then_some(playback::PlaybackFile {
            identity: None,
            duration_ms: track.duration_ms,
        })
    }

    async fn play_conversation(
        &self,
        _plan: &playback::ConversationPlan,
        _start_ms: i64,
        _duration_ms: i64,
        _progress: Option<tokio::sync::watch::Sender<playback::PlaybackProgress>>,
    ) -> Result<(), CapabilityError> {
        Err(CapabilityError::message(
            "Conversation audio output is unavailable",
        ))
    }
}
operation_error!(PlayAudioError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence",Source:CapabilityError=>"source"},values{NotFound=>"not_found",Unavailable=>"source"});
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayAudioInput {
    pub recording_id: String,
    pub track_id: String,
    pub start_ms: i64,
    pub duration_ms: i64,
}
pub struct PlaybackService {
    queries: Arc<dyn LibraryQueries>,
    player: Arc<dyn AudioPlayback>,
}
impl PlaybackService {
    pub fn new(queries: Arc<dyn LibraryQueries>, player: Arc<dyn AudioPlayback>) -> Self {
        Self { queries, player }
    }
    pub async fn play(&self, input: PlayAudioInput) -> Result<(), PlayAudioError> {
        let recording_id = input.recording_id.as_str();
        let track_id = input.track_id.as_str();
        let start_ms = input.start_ms;
        let duration_ms = input.duration_ms;
        if start_ms < 0 || duration_ms <= 0 || duration_ms > 30_000 {
            return Err(
                ValidationError("play a nonnegative interval up to 30 seconds".into()).into(),
            );
        }
        let d = self
            .queries
            .detail(recording_id)
            .await?
            .ok_or_else(|| PlayAudioError::NotFound(recording_id.into()))?;
        let t = d
            .tracks
            .iter()
            .find(|t| t.id == track_id && t.recording_id == recording_id)
            .ok_or_else(|| PlayAudioError::NotFound(track_id.into()))?;
        self.play_track_interval(t, &input).await
    }

    /// Play one already-resolved original-source interval. Callers validate
    /// their own bounds; only positive intervals on available original audio
    /// reach the adapter.
    async fn play_track_interval(
        &self,
        track: &AudioTrack,
        input: &PlayAudioInput,
    ) -> Result<(), PlayAudioError> {
        if input.start_ms < 0 || input.duration_ms <= 0 {
            return Err(ValidationError(
                "play a nonnegative interval with a positive duration".into(),
            )
            .into());
        }
        reject_intentionally_removed_audio(track)?;
        if !track.available || track.path.is_empty() {
            return Err(PlayAudioError::Unavailable(
                "the original audio source is unavailable".into(),
            ));
        }
        self.player
            .play(track, input.start_ms, input.duration_ms)
            .await?;
        Ok(())
    }

    pub(crate) async fn play_voice_clip(
        &self,
        track: &AudioTrack,
        start_ms: i64,
        duration_ms: i64,
        lease: Arc<dyn recording_work::RecordingWorkLease>,
    ) -> Result<(), CapabilityError> {
        self.player
            .play_voice_clip(track, start_ms, duration_ms, lease)
            .await
    }

    pub async fn play_from(
        &self,
        recording_id: &str,
        track_id: &str,
        start_ms: i64,
    ) -> Result<(), PlayAudioError> {
        let detail = self
            .queries
            .detail(recording_id)
            .await?
            .ok_or_else(|| PlayAudioError::NotFound(recording_id.into()))?;
        let track = detail
            .tracks
            .iter()
            .find(|track| track.id == track_id)
            .ok_or_else(|| PlayAudioError::NotFound(track_id.into()))?;
        reject_intentionally_removed_audio(track)?;
        if !track.available {
            return Err(PlayAudioError::NotFound(track_id.into()));
        }
        if start_ms < 0
            || track
                .duration_ms
                .is_some_and(|duration| start_ms >= duration)
        {
            return Err(
                ValidationError("Choose a position before the end of the audio".into()).into(),
            );
        }
        self.player.play_from(track, start_ms).await?;
        Ok(())
    }
}

fn reject_intentionally_removed_audio(track: &AudioTrack) -> Result<(), PlayAudioError> {
    if track.intentional_removal_plan_id().is_some() {
        return Err(PlayAudioError::Unavailable(
            "audio was intentionally removed".into(),
        ));
    }
    Ok(())
}

pub mod capture;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacySourceRecord {
    pub source_id: String,
    pub source_type: String,
    pub title: String,
    pub created_at: String,
    pub duration_ms: Option<i64>,
    pub file_path: Option<String>,
    pub original: Value,
}
#[async_trait]
pub trait LegacyCatalog: Send + Sync {
    async fn read(&self, path: &Path) -> Result<Vec<LegacySourceRecord>, CapabilityError>;
}
#[async_trait]
pub trait LegacyNormalization: Send + Sync {
    async fn normalize(&self, source: &LegacySourceRecord)
    -> Result<ImportBundle, CapabilityError>;
}
pub struct LegacyImportService {
    catalog: Arc<dyn LegacyCatalog>,
    normalizer: Arc<dyn LegacyNormalization>,
    writes: Arc<dyn LibraryWrites>,
}
impl LegacyImportService {
    pub fn new(
        catalog: Arc<dyn LegacyCatalog>,
        normalizer: Arc<dyn LegacyNormalization>,
        writes: Arc<dyn LibraryWrites>,
    ) -> Self {
        Self {
            catalog,
            normalizer,
            writes,
        }
    }
    pub async fn import(
        &self,
        input: ImportLegacyInput,
    ) -> Result<ImportReport, ImportLegacyError> {
        let path = input.path.as_path();
        let dry_run = input.dry_run;
        let rows = self.catalog.read(path).await?;
        let mut report = ImportReport {
            imported: 0,
            existing: 0,
            recordings: vec![],
            warnings: vec![],
        };
        for row in rows {
            let b = self.normalizer.normalize(&row).await?;
            report.recordings.push(b.recording.id.clone());
            report.warnings.extend(b.warnings.clone());
            if !dry_run {
                if self.writes.import(&b).await? {
                    report.imported += 1;
                } else {
                    report.existing += 1;
                }
            }
        }
        Ok(report)
    }
}

pub mod dictation;

#[cfg(test)]
mod consent_tests;
#[cfg(test)]
mod coverage_tests;
#[cfg(test)]
mod selection_tests;

operation_error!(TranscribeMediaError,sources{Import:MediaImportError=>"nested"},values{});
#[derive(Debug, Clone)]
pub struct TranscribeMediaInput {
    pub url: String,
    pub model: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct MediaTranscription {
    pub recording: Recording,
    pub runs: Vec<ProcessingRun>,
    pub transcription_failure: Option<String>,
}
pub struct MediaTranscriptionService {
    media: Arc<MediaService>,
    processing: Arc<processing::ProcessingService>,
}
impl MediaTranscriptionService {
    pub fn new(media: Arc<MediaService>, processing: Arc<processing::ProcessingService>) -> Self {
        Self { media, processing }
    }
    pub async fn transcribe(
        &self,
        input: TranscribeMediaInput,
    ) -> Result<MediaTranscription, TranscribeMediaError> {
        let (recording, _lease) = self.media.import_with_admission(&input.url).await?;
        let result = self
            .processing
            .recording(processing::TranscribeRecordingInput {
                id: recording.id.clone(),
                model: input.model,
            })
            .await;
        let (runs, transcription_failure) = match result {
            Ok(r) => (r, None),
            Err(e) => (vec![], Some(e.to_string())),
        };
        Ok(MediaTranscription {
            recording,
            runs,
            transcription_failure,
        })
    }
}

pub mod cluster_edits;

operation_error!(PlaySegmentError,sources{Persistence:PersistenceError=>"persistence",Playback:PlayAudioError=>"nested",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found",Unlinked=>"source"});
#[derive(Debug, Clone)]
pub struct PlaySegmentInput {
    pub recording_id: String,
    pub segment_id: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct PlayedSegment {
    pub track_id: String,
    pub local_start_ms: i64,
    pub played_duration_ms: i64,
    pub truncated_to_30_seconds: bool,
}
fn segment_local_bounds(segment: &TranscriptSegment, track: &AudioTrack) -> Option<(i64, i64)> {
    let bound = |key: &str, meeting_time: Option<i64>| {
        segment.evidence[key]
            .as_i64()
            .or_else(|| meeting_time?.checked_sub(track.meeting_offset_ms()?))
    };
    Some((
        bound("local_start_ms", segment.start_ms)?,
        bound("local_end_ms", segment.end_ms)?,
    ))
}

fn local_evidence_bounds(segment: &TranscriptSegment) -> Result<Option<(i64, i64)>, &'static str> {
    let start = segment.evidence.get("local_start_ms");
    let end = segment.evidence.get("local_end_ms");
    let absent = |value: Option<&Value>| value.is_none_or(Value::is_null);
    if absent(start) && absent(end) {
        return Ok(None);
    }
    let (Some(start), Some(end)) = (start, end) else {
        return Err("segment has incomplete source-local timing");
    };
    let (Some(start), Some(end)) = (start.as_i64(), end.as_i64()) else {
        return Err("segment has invalid source-local timing");
    };
    Ok(Some((start, end)))
}

const SOURCE_END_ROUNDING_MS: i64 = 100;

/// Exact source-local playback bounds for one segment on its own original
/// source. Source-local-only evidence needs no recording alignment; recording
/// clock evidence subtracts the source offset and must agree with any local
/// bounds. This is playback, not teaching eligibility, so it applies no
/// training clip duration limits.
pub fn segment_source_bounds(
    segment: &TranscriptSegment,
    track: &AudioTrack,
) -> Result<(i64, i64), &'static str> {
    if segment.recording_id != track.recording_id {
        return Err("segment belongs to another recording");
    }
    if track.kind == TrackKind::Playback {
        return Err("segment does not reference an original audio source");
    }
    let local = local_evidence_bounds(segment)?;
    let (start_ms, end_ms) =
        if let Some((meeting_start, meeting_end)) = crate::playback::recording_interval(segment) {
            let offset = track
                .meeting_offset_ms()
                .ok_or("segment's source is not aligned to the recording")?;
            let start = meeting_start
                .checked_sub(offset)
                .ok_or("segment has no reliable source-local timing")?;
            let end = meeting_end
                .checked_sub(offset)
                .ok_or("segment has no reliable source-local timing")?;
            if let Some((local_start, local_end)) = local
                && (local_start != start || local_end != end)
            {
                return Err("segment's source-local timing disagrees with its source offset");
            }
            (start, end)
        } else {
            local.ok_or("segment has no reliable source-local timing")?
        };
    if start_ms < 0 || end_ms <= start_ms {
        return Err("segment has no reliable source-local timing");
    }
    // Transcript times can round just past the probed source length. Stop at the
    // source's end for that; a larger overrun means the timing is wrong.
    let end_ms = match track.duration_ms {
        Some(duration) if end_ms > duration => {
            if end_ms - duration > SOURCE_END_ROUNDING_MS || start_ms >= duration {
                return Err("segment extends beyond its original source");
            }
            duration
        }
        _ => end_ms,
    };
    Ok((start_ms, end_ms))
}

/// Source-local bounds only when every retained time for the turn agrees with
/// the source timeline.
fn reliable_local_bounds(segment: &TranscriptSegment, track: &AudioTrack) -> Option<(i64, i64)> {
    let offset = track.meeting_offset_ms()?;
    let (start, end) = segment_local_bounds(segment, track)?;
    let consistent = start >= 0
        && end > start
        && track.duration_ms.is_none_or(|duration| end <= duration)
        && start.checked_add(offset) == Some(segment.start_ms?)
        && end.checked_add(offset) == Some(segment.end_ms?)
        && ["local_start_ms", "local_end_ms"].iter().all(|key| {
            segment
                .evidence
                .get(key)
                .is_none_or(|value| value.is_null() || value.is_i64())
        });
    consistent.then_some((start, end))
}

impl PlaybackService {
    pub async fn play_segment(
        &self,
        input: PlaySegmentInput,
    ) -> Result<PlayedSegment, PlaySegmentError> {
        let d = self
            .queries
            .detail(&input.recording_id)
            .await?
            .ok_or_else(|| PlaySegmentError::NotFound(input.recording_id.clone()))?;
        let segment = d
            .segments
            .iter()
            .find(|s| s.id == input.segment_id && s.recording_id == input.recording_id)
            .ok_or_else(|| PlaySegmentError::NotFound(input.segment_id.clone()))?;
        let track = d
            .tracks
            .iter()
            .find(|track| {
                Some(&track.id) == segment.track_id.as_ref()
                    && track.recording_id == input.recording_id
            })
            .ok_or_else(|| {
                PlaySegmentError::Unlinked(
                    "segment has no authoritative original audio source".into(),
                )
            })?;
        let (start, end) = segment_source_bounds(segment, track)
            .map_err(|reason| PlaySegmentError::Unlinked(reason.into()))?;
        let duration = end
            .checked_sub(start)
            .filter(|duration| *duration > 0)
            .ok_or_else(|| ValidationError("segment interval is invalid".into()))?;
        let interval = PlayAudioInput {
            recording_id: input.recording_id,
            track_id: track.id.clone(),
            start_ms: start,
            duration_ms: duration,
        };
        // Segment review listens to the whole original interval; the 30-second
        // clip bound and teaching clip limits do not apply here.
        self.play_track_interval(track, &interval).await?;
        Ok(PlayedSegment {
            track_id: track.id.clone(),
            local_start_ms: interval.start_ms,
            played_duration_ms: interval.duration_ms,
            truncated_to_30_seconds: false,
        })
    }
}

pub mod storage;

pub mod cleanup;

pub mod analysis;
