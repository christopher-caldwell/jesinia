//! Read-only retention preview. Coverage and candidates are scoped to one facts page.
use super::{audio::*, evidence::*};
use crate::{CapabilityError, PersistenceError};
use async_trait::async_trait;
use jesinia_domain::storage::content::{
    ContentRetentionDecision, ContentRetentionPolicy, ContentRetentionReason,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub const MAX_PREVIEW_PROCESSING_RUNS: usize = 64;
pub const MAX_PREVIEW_TRANSCRIPT_SEGMENTS: usize = 4096;

pub struct ContentDependencySubject {
    pub recording_id: String,
    pub inspect_transcript: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedTranscriptBytes {
    pub observed_segments: u64,
    /// UTF-8 bytes of raw Current segment text. None means the accounting cap
    /// or invalid text made a complete observation unavailable.
    pub logical_bytes: Option<u64>,
}

pub struct ContentDependencies {
    pub recording_id: String,
    pub enrollment: bool,
    pub uncertain_enrollment: bool,
    pub saved_corrections: bool,
    pub saved_notes: bool,
    pub saved_cleanup: bool,
    pub dictation_receipt: bool,
    pub unfinished_assistance: bool,
    pub processing_run_ids: Vec<String>,
    pub incomplete_processing: bool,
    pub transcript: Option<ScopedTranscriptBytes>,
}

pub enum ReadContentDependencies {
    Observed(Vec<ContentDependencies>),
    Stale(ContentFactsRevision),
}

#[async_trait]
pub trait ContentPreviewQueries: Send + Sync {
    async fn content_dependencies(
        &self,
        subjects: &[ContentDependencySubject],
        expected: ContentFactsRevision,
    ) -> Result<ReadContentDependencies, PersistenceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentActivityState {
    Idle,
    Active,
    Unknown,
}

pub struct ContentActivitySubject {
    pub recording_id: String,
    pub processing_run_ids: Vec<String>,
}

pub struct ContentActivityObservation {
    pub processing: BTreeMap<String, ContentActivityState>,
    pub playback: ContentActivityState,
    pub models: ContentActivityState,
    pub storage: ContentActivityState,
}

#[async_trait]
pub trait ContentActivityInspection: Send + Sync {
    async fn observe_content_activity(
        &self,
        subjects: &[ContentActivitySubject],
        check_playback: bool,
    ) -> Result<ContentActivityObservation, CapabilityError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentPreviewBlocker {
    ConfirmedEnrollment,
    UncertainEnrollment,
    ActiveProcessing,
    ProcessingEvidenceIncomplete,
    ActivePlayback,
    PlaybackEvidenceUnknown,
    ActiveModels,
    ModelEvidenceUnknown,
    ActiveStorageOperation,
    StorageEvidenceUnknown,
    SavedCorrections,
    SavedNotes,
    SavedCleanup,
    DictationReceipt,
    UnsupportedTranscriptSource,
    UnfinishedAssistance,
    NoTranscript,
    TranscriptAccountingIncomplete,
    NoSavedAudio,
    MissingAudio,
    ExternalAudio,
    AudioLocatorUncertain,
    SharedAudio,
    MultipleHardLinks,
    AudioReferencesIncomplete,
}

impl ContentPreviewBlocker {
    fn uncertain(self) -> bool {
        use ContentPreviewBlocker::*;
        matches!(
            self,
            UncertainEnrollment
                | ProcessingEvidenceIncomplete
                | PlaybackEvidenceUnknown
                | ModelEvidenceUnknown
                | StorageEvidenceUnknown
                | TranscriptAccountingIncomplete
                | AudioLocatorUncertain
                | AudioReferencesIncomplete
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioFileEstimate {
    pub track_id: String,
    pub identity: AudioPhysicalKey,
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioTrackPreview {
    pub track_id: String,
    pub blockers: BTreeSet<ContentPreviewBlocker>,
    pub observation_issue: Option<AudioInspectionIssue>,
    pub candidate: Option<AudioFileEstimate>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AudioRetentionPreview {
    pub policy: Option<ContentRetentionDecision>,
    pub blockers: BTreeSet<ContentPreviewBlocker>,
    pub tracks: Vec<AudioTrackPreview>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TranscriptRetentionPreview {
    pub policy: Option<ContentRetentionDecision>,
    pub blockers: BTreeSet<ContentPreviewBlocker>,
    pub current: Option<ScopedTranscriptBytes>,
    pub candidate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentPreviewRecording {
    pub recording_id: String,
    pub category: RetentionRecordingCategory,
    pub recorded_at: RetentionRecordingTime,
    pub pending_preview_id: Option<String>,
    pub current_revision: Option<i64>,
    pub work: ContentWorkEvidence,
    pub audio: AudioRetentionPreview,
    pub transcript: TranscriptRetentionPreview,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContentPreviewTotals {
    pub audio_candidate_files: usize,
    pub audio_logical_bytes: u64,
    pub audio_allocated_bytes: u64,
    pub transcript_candidate_recordings: usize,
    pub transcript_current_logical_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentPreviewCoverage {
    pub more_recordings: bool,
    pub incomplete_audio: bool,
    pub incomplete_transcript: bool,
    pub estimate_overflow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentRetentionPreview {
    pub revision: ContentFactsRevision,
    pub evaluated_at_ms: i64,
    pub selection: ContentPolicySelection,
    pub effective_policy: ContentRetentionPolicy,
    pub recordings: Vec<ContentPreviewRecording>,
    pub totals: ContentPreviewTotals,
    pub coverage: ContentPreviewCoverage,
    pub next: Option<ContentFactsCursor>,
}

#[derive(Debug, thiserror::Error)]
pub enum ReadContentPreviewError {
    #[error(transparent)]
    Facts(ReadContentFactsError),
    #[error(transparent)]
    Audio(ReadContentAudioError),
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error(transparent)]
    Inspection(#[from] CapabilityError),
    #[error("content retention policy or database evidence changed; restart the preview")]
    Stale {
        expected: ContentFactsRevision,
        actual: ContentFactsRevision,
    },
}

pub struct ContentPreviewService {
    facts: ContentFactsService,
    audio: ContentAudioService,
    dependencies: Arc<dyn ContentPreviewQueries>,
    activity: Arc<dyn ContentActivityInspection>,
}

impl ContentPreviewService {
    pub fn new(
        facts: ContentFactsService,
        audio: ContentAudioService,
        dependencies: Arc<dyn ContentPreviewQueries>,
        activity: Arc<dyn ContentActivityInspection>,
    ) -> Self {
        Self {
            facts,
            audio,
            dependencies,
            activity,
        }
    }

    pub async fn page(
        &self,
        input: ContentFactsPageInput,
    ) -> Result<ContentRetentionPreview, ReadContentPreviewError> {
        let facts = self.facts.page(input).await.map_err(|error| match error {
            ReadContentFactsError::Stale { expected, actual } => {
                ReadContentPreviewError::Stale { expected, actual }
            }
            other => ReadContentPreviewError::Facts(other),
        })?;
        let revision = facts.revision;
        let mut recordings: Vec<_> = facts
            .recordings
            .into_iter()
            .map(|row| ContentPreviewRecording {
                recording_id: row.recording_id,
                category: row.category,
                recorded_at: row.recorded_at,
                pending_preview_id: row.pending_preview_id,
                current_revision: row.current_revision,
                work: row.work,
                audio: AudioRetentionPreview {
                    policy: row.audio,
                    ..Default::default()
                },
                transcript: TranscriptRetentionPreview {
                    policy: row.transcript,
                    ..Default::default()
                },
            })
            .collect();
        let subjects: Vec<_> = recordings
            .iter()
            .filter(|row| row.audio.prospective() || row.transcript.prospective())
            .map(|row| ContentDependencySubject {
                recording_id: row.recording_id.clone(),
                inspect_transcript: row.transcript.prospective(),
            })
            .collect();
        if !subjects.is_empty() {
            self.inspect(&mut recordings, &subjects, revision, facts.evaluated_at_ms)
                .await?;
        }

        let actual = self.audio.current_revision().await?;
        if actual != revision {
            return Err(ReadContentPreviewError::Stale {
                expected: revision,
                actual,
            });
        }
        let mut totals = ContentPreviewTotals::default();
        let mut coverage = ContentPreviewCoverage {
            more_recordings: facts.next.is_some(),
            incomplete_audio: false,
            incomplete_transcript: false,
            estimate_overflow: false,
        };
        let mut counted = BTreeSet::new();
        for row in &mut recordings {
            coverage.incomplete_audio |= uncertain_policy(row.audio.policy, &row.work)
                || row.audio.blockers.iter().any(|block| block.uncertain())
                || row
                    .audio
                    .tracks
                    .iter()
                    .any(|track| track.blockers.iter().any(|block| block.uncertain()));
            coverage.incomplete_transcript |= uncertain_policy(row.transcript.policy, &row.work)
                || row
                    .transcript
                    .blockers
                    .iter()
                    .any(|block| block.uncertain());
            for file in row
                .audio
                .tracks
                .iter()
                .filter_map(|track| track.candidate.as_ref())
            {
                if counted.insert(file.identity) {
                    totals.audio_candidate_files += 1;
                    coverage.estimate_overflow |=
                        !add_bytes(&mut totals.audio_logical_bytes, file.logical_bytes);
                    coverage.estimate_overflow |=
                        !add_bytes(&mut totals.audio_allocated_bytes, file.allocated_bytes);
                }
            }
            if row.transcript.ready()
                && let Some(bytes) = row
                    .transcript
                    .current
                    .as_ref()
                    .and_then(|current| current.logical_bytes)
            {
                row.transcript.candidate = true;
                totals.transcript_candidate_recordings += 1;
                coverage.estimate_overflow |=
                    !add_bytes(&mut totals.transcript_current_logical_bytes, bytes);
            }
        }
        Ok(ContentRetentionPreview {
            revision,
            evaluated_at_ms: facts.evaluated_at_ms,
            selection: facts.selection,
            effective_policy: facts.effective_policy,
            recordings,
            totals,
            coverage,
            next: facts.next,
        })
    }

    async fn inspect(
        &self,
        recordings: &mut [ContentPreviewRecording],
        subjects: &[ContentDependencySubject],
        revision: ContentFactsRevision,
        evaluated_at_ms: i64,
    ) -> Result<(), ReadContentPreviewError> {
        let mut dependencies = match self
            .dependencies
            .content_dependencies(subjects, revision)
            .await?
        {
            ReadContentDependencies::Observed(rows) => rows
                .into_iter()
                .map(|row| (row.recording_id.clone(), row))
                .collect::<BTreeMap<_, _>>(),
            ReadContentDependencies::Stale(actual) => {
                return Err(ReadContentPreviewError::Stale {
                    expected: revision,
                    actual,
                });
            }
        };
        let mut activity_subjects = Vec::new();
        for row in recordings
            .iter_mut()
            .filter(|row| row.audio.prospective() || row.transcript.prospective())
        {
            let dependency = dependencies.remove(&row.recording_id).ok_or_else(|| {
                PersistenceError::new(std::io::Error::other(
                    "missing content dependency observation",
                ))
            })?;
            row.apply_dependencies(&dependency);
            row.transcript.current = dependency.transcript;
            if row.audio.ready() || row.transcript.ready() {
                activity_subjects.push(ContentActivitySubject {
                    recording_id: row.recording_id.clone(),
                    processing_run_ids: dependency.processing_run_ids,
                });
            }
        }
        if activity_subjects.is_empty() {
            return Ok(());
        }
        let check_playback = recordings.iter().any(|row| row.audio.ready());
        let before = self
            .activity
            .observe_content_activity(&activity_subjects, check_playback)
            .await?;
        apply_activity(recordings, &activity_subjects, &before, check_playback);
        let inspected_ids: Vec<_> = recordings
            .iter()
            .filter(|row| row.audio.ready())
            .map(|row| row.recording_id.clone())
            .collect();
        let audio = if inspected_ids.is_empty() {
            None
        } else {
            Some(
                self.audio
                    .recordings(inspected_ids, revision, evaluated_at_ms)
                    .await
                    .map_err(|error| match error {
                        ReadContentAudioError::Stale { expected, actual } => {
                            ReadContentPreviewError::Stale { expected, actual }
                        }
                        other => ReadContentPreviewError::Audio(other),
                    })?,
            )
        };
        let after = self
            .activity
            .observe_content_activity(&activity_subjects, check_playback)
            .await?;
        apply_activity(recordings, &activity_subjects, &after, check_playback);
        if let Some(audio) = audio {
            apply_audio(recordings, &audio);
        }
        Ok(())
    }
}

impl AudioRetentionPreview {
    fn prospective(&self) -> bool {
        self.policy
            .is_some_and(ContentRetentionDecision::is_eligible)
    }

    fn ready(&self) -> bool {
        self.prospective() && self.blockers.is_empty()
    }
}

impl TranscriptRetentionPreview {
    fn prospective(&self) -> bool {
        self.policy
            .is_some_and(ContentRetentionDecision::is_eligible)
    }

    fn ready(&self) -> bool {
        self.prospective() && self.blockers.is_empty()
    }
}

impl ContentPreviewRecording {
    fn block_content(&mut self, reason: ContentPreviewBlocker) {
        if self.audio.prospective() {
            self.audio.blockers.insert(reason);
        }
        if self.transcript.prospective() {
            self.transcript.blockers.insert(reason);
        }
    }

    fn apply_dependencies(&mut self, dep: &ContentDependencies) {
        use ContentPreviewBlocker::*;
        for reason in common_dependency_blockers(dep) {
            self.block_content(reason);
        }
        if self.transcript.prospective() {
            for (blocked, reason) in [
                (dep.saved_corrections, SavedCorrections),
                (dep.saved_notes, SavedNotes),
                (dep.saved_cleanup, SavedCleanup),
                (
                    dep.dictation_receipt
                        && !matches!(self.work, ContentWorkEvidence::ConfirmedDelivery { .. }),
                    DictationReceipt,
                ),
                (
                    !matches!(
                        self.category,
                        RetentionRecordingCategory::NativeMeeting
                            | RetentionRecordingCategory::Dictation
                    ),
                    UnsupportedTranscriptSource,
                ),
                (dep.unfinished_assistance, UnfinishedAssistance),
            ] {
                if blocked {
                    self.transcript.blockers.insert(reason);
                }
            }
            match dep.transcript.as_ref() {
                Some(current)
                    if current.observed_segments == 0 || current.logical_bytes == Some(0) =>
                {
                    self.transcript.blockers.insert(NoTranscript);
                }
                Some(current) if current.logical_bytes.is_some() => {}
                _ => {
                    self.transcript
                        .blockers
                        .insert(TranscriptAccountingIncomplete);
                }
            }
        }
    }
}

pub(super) fn common_dependency_blockers(
    dep: &ContentDependencies,
) -> impl Iterator<Item = ContentPreviewBlocker> + use<> {
    use ContentPreviewBlocker::*;
    [
        (dep.enrollment, ConfirmedEnrollment),
        (dep.uncertain_enrollment, UncertainEnrollment),
        (dep.incomplete_processing, ProcessingEvidenceIncomplete),
    ]
    .into_iter()
    .filter_map(|(blocked, reason)| blocked.then_some(reason))
}

pub(super) fn common_activity_blockers(
    activity: &ContentActivityObservation,
    id: &str,
) -> impl Iterator<Item = ContentPreviewBlocker> + use<> {
    use ContentActivityState::*;
    use ContentPreviewBlocker::*;
    [
        (
            activity.processing.get(id).copied().unwrap_or(Unknown),
            ActiveProcessing,
            ProcessingEvidenceIncomplete,
        ),
        (activity.models, ActiveModels, ModelEvidenceUnknown),
        (
            activity.storage,
            ActiveStorageOperation,
            StorageEvidenceUnknown,
        ),
    ]
    .into_iter()
    .filter_map(|(state, active, unknown)| match state {
        Active => Some(active),
        Unknown => Some(unknown),
        Idle => None,
    })
}

pub(super) fn playback_blocker(
    activity: &ContentActivityObservation,
) -> Option<ContentPreviewBlocker> {
    use ContentActivityState::*;
    use ContentPreviewBlocker::*;
    match activity.playback {
        Active => Some(ActivePlayback),
        Unknown => Some(PlaybackEvidenceUnknown),
        Idle => None,
    }
}

fn apply_activity(
    rows: &mut [ContentPreviewRecording],
    subjects: &[ContentActivitySubject],
    activity: &ContentActivityObservation,
    check_playback: bool,
) {
    for row in rows.iter_mut().filter(|row| {
        subjects
            .iter()
            .any(|subject| subject.recording_id == row.recording_id)
    }) {
        for reason in common_activity_blockers(activity, &row.recording_id) {
            row.block_content(reason);
        }
        if check_playback && row.audio.prospective() {
            row.audio.blockers.extend(playback_blocker(activity));
        }
    }
}

fn apply_audio(rows: &mut [ContentPreviewRecording], page: &ContentAudioPage) {
    use ContentPreviewBlocker::*;
    let files: BTreeMap<_, _> = page
        .inspection
        .files
        .iter()
        .map(|file| (file.identity, file))
        .collect();
    let mut tracks_by_recording = BTreeMap::<_, Vec<_>>::new();
    for track in &page.inspection.tracks {
        tracks_by_recording
            .entry(track.reference.recording_id.as_str())
            .or_default()
            .push(track);
    }
    for row in rows
        .iter_mut()
        .filter(|row| page.recording_ids.contains(&row.recording_id))
    {
        if !page.references_complete() {
            row.audio.blockers.insert(AudioReferencesIncomplete);
        }
        let Some(tracks) = tracks_by_recording.remove(row.recording_id.as_str()) else {
            row.audio.blockers.insert(NoSavedAudio);
            continue;
        };
        let ready = row.audio.ready();
        row.audio.tracks = tracks
            .into_iter()
            .map(|track| {
                let file = match track.observation {
                    AudioTrackObservation::Present { file, .. } => files.get(&file).copied(),
                    _ => None,
                };
                assess_audio_track(page, track, file, ready)
            })
            .collect();
    }
}

pub(super) fn assess_audio_track(
    page: &ContentAudioPage,
    track: &ObservedAudioTrack,
    file_stat: Option<&ObservedAudioFile>,
    ready: bool,
) -> AudioTrackPreview {
    use ContentPreviewBlocker::*;
    let mut preview = AudioTrackPreview {
        track_id: track.reference.track_id.clone(),
        blockers: BTreeSet::new(),
        observation_issue: None,
        candidate: None,
    };
    match track.observation {
        AudioTrackObservation::IntentionallyRemoved => {
            preview.blockers.insert(NoSavedAudio);
            preview.observation_issue = Some(AudioInspectionIssue::IntentionallyRemoved);
        }
        AudioTrackObservation::Missing => {
            preview.blockers.insert(MissingAudio);
        }
        AudioTrackObservation::Uncertain { reason } => {
            preview.blockers.insert(AudioLocatorUncertain);
            preview.observation_issue = Some(reason);
        }
        AudioTrackObservation::Present { ownership, .. } => {
            match ownership {
                AudioOwnership::ExternalOriginal => {
                    preview.blockers.insert(ExternalAudio);
                }
                AudioOwnership::Uncertain { reason } => {
                    preview.blockers.insert(AudioLocatorUncertain);
                    preview.observation_issue = Some(reason);
                }
                AudioOwnership::VerifiedAppOwned => {}
            }
            if let Some(observed) = file_stat {
                if observed.hard_links > 1 {
                    preview.blockers.insert(MultipleHardLinks);
                }
                if observed.reference_count > 1 {
                    preview.blockers.insert(SharedAudio);
                }
            }
            if ready && preview.blockers.is_empty() {
                if let Some(owned) = page.exclusive_owned_file(&preview.track_id) {
                    preview.candidate = Some(AudioFileEstimate {
                        track_id: preview.track_id.clone(),
                        identity: owned.identity,
                        logical_bytes: owned.logical_bytes,
                        allocated_bytes: owned.allocated_bytes,
                    });
                } else {
                    preview.blockers.insert(AudioReferencesIncomplete);
                }
            }
        }
    }
    preview
}

fn add_bytes(total: &mut u64, bytes: u64) -> bool {
    let next = total.checked_add(bytes);
    *total = next.unwrap_or(u64::MAX);
    next.is_some()
}

fn uncertain_policy(
    decision: Option<ContentRetentionDecision>,
    work: &ContentWorkEvidence,
) -> bool {
    use ContentRetentionReason::*;
    decision.is_none_or(|decision| match decision.reason {
        UnknownWork | UnverifiedOutcome | MissingOrInvalidRecordingTime => true,
        IncompleteWork => matches!(work, ContentWorkEvidence::IncompleteCurrentCoverage),
        _ => false,
    })
}
