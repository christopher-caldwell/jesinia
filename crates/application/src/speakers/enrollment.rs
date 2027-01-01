//! Recording-backed voice enrollment and the exact clips the user can audition.
use super::*;
use crate::recording_work::{
    RecordingAdmissionError, RecordingWorkLease, RecordingWorkQueries, finish_recording_work,
};
use crate::voice_review::VoiceSampleAudition;
use jesinia_domain::corrections::speaker_decision;
use std::path::Path;

/// One exclusive writer for saving a recording-backed example. Reads through it
/// stay true until it commits, and dropping it saves nothing.
#[async_trait]
pub trait EnrollmentUnit: Send {
    async fn commit(self) -> Result<(), PersistenceError>;
    /// Release the writer explicitly before settling elsewhere or returning.
    async fn rollback(self) -> Result<(), PersistenceError>;
}

#[async_trait]
pub trait EnrollmentTransactions: Send + Sync {
    type Unit: EnrollmentUnit;
    async fn begin_enrollment(&self) -> Result<Self::Unit, PersistenceError>;
}

/// A transcript turn and speaker decision an example was taught from. Its
/// evidence lasts only while every such turn stays attributed to the same person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExampleSource {
    pub segment_id: String,
    pub decision_id: String,
}

/// The example now stored under the ID that was saved.
#[derive(Debug, Clone)]
pub struct RecordedExample {
    pub example: VoiceExample,
    /// False when that ID was already taken and nothing was inserted.
    pub inserted: bool,
}

#[async_trait]
pub trait RecordingEnrollmentStore<U: EnrollmentUnit>: RecordingWorkQueries {
    async fn enrollment_track(
        &self,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError>;

    async fn held_track(
        &self,
        unit: &mut U,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError>;

    async fn held_detail(
        &self,
        unit: &mut U,
        recording_id: &str,
    ) -> Result<Option<RecordingDetail>, PersistenceError>;

    /// Turns of this recording that carry a saved label, Current or not.
    async fn held_labeled_segments(
        &self,
        unit: &mut U,
        recording_id: &str,
    ) -> Result<Vec<TranscriptSegment>, PersistenceError>;

    async fn held_examples(&self, unit: &mut U) -> Result<Vec<VoiceExample>, PersistenceError>;

    /// One person's saved examples, read on the writer transaction without
    /// loading the rest of the library.
    async fn held_examples_for_profile(
        &self,
        unit: &mut U,
        profile_id: &str,
    ) -> Result<Vec<VoiceExample>, PersistenceError>;

    /// Lightweight example spans and contributors for one recording, without
    /// loading vectors, read on the writer transaction.
    async fn held_example_audio_links(
        &self,
        unit: &mut U,
        recording_id: &str,
    ) -> Result<Vec<ExampleAudioLink>, PersistenceError>;

    /// The outer value is absent when the example no longer exists.
    async fn held_example_sources(
        &self,
        unit: &mut U,
        id: &str,
    ) -> Result<Option<Vec<ExampleSource>>, PersistenceError>;

    /// Saves the example and its contributors together. An existing example
    /// keeps its own, except that saving it with none makes it independent.
    async fn insert_recording_example(
        &self,
        unit: &mut U,
        example: &VoiceExample,
        sources: &[ExampleSource],
    ) -> Result<RecordedExample, PersistenceError>;
}

pub(super) struct TeachingWrite<'a> {
    input: &'a TeachSpeakerTurnInput,
    /// Set when nobody listened first, so overlapping audio is refused.
    isolated: bool,
    /// Set when teaching a screened audition, which holds it to much more.
    audition: Option<&'a VoiceSampleAudition>,
    files: &'a dyn AudioFileIdentityReader,
    sha256: &'a str,
}

/// The checked write, erased so the service is not generic over its unit.
#[async_trait]
pub(super) trait EnrollmentWriter: Send + Sync {
    async fn track(
        &self,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError>;

    /// The writer's checks on an auditioned turn, without saving.
    async fn check_audition(
        &self,
        input: &TeachSpeakerTurnInput,
        audition: &VoiceSampleAudition,
    ) -> Result<(), EnrollSpeakerError>;

    /// Recheck the source, and for a taught turn all of its reviewed evidence,
    /// on the writer that saves the example.
    async fn save_checked(
        &self,
        example: &VoiceExample,
        expected_track: &AudioTrack,
        teaching: Option<TeachingWrite<'_>>,
        rebuilt_from: Option<&str>,
        cancelled: &tokio::sync::oneshot::Sender<()>,
    ) -> Result<RecordedExample, EnrollSpeakerError>;
}

#[async_trait]
impl<E> EnrollmentWriter for E
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    async fn track(
        &self,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError> {
        self.enrollment_track(recording_id, track_id).await
    }

    async fn check_audition(
        &self,
        input: &TeachSpeakerTurnInput,
        audition: &VoiceSampleAudition,
    ) -> Result<(), EnrollSpeakerError> {
        let mut unit = self.begin_enrollment().await?;
        check_held_teaching(self, &mut unit, input, Some(audition)).await?;
        Ok(())
    }

    async fn save_checked(
        &self,
        example: &VoiceExample,
        expected_track: &AudioTrack,
        teaching: Option<TeachingWrite<'_>>,
        rebuilt_from: Option<&str>,
        cancelled: &tokio::sync::oneshot::Sender<()>,
    ) -> Result<RecordedExample, EnrollSpeakerError> {
        let mut unit = self.begin_enrollment().await?;
        if expected_track.id != example.track_id
            || expected_track.recording_id != example.recording_id
            || self
                .held_track(&mut unit, &example.recording_id, &example.track_id)
                .await?
                .as_ref()
                != Some(expected_track)
        {
            return Err(EnrollSpeakerError::Conflict(
                "The reviewed voice source changed before saving".into(),
            ));
        }
        // A rebuilt vector rests on the same verification as the clip it copies.
        let mut sources = match rebuilt_from {
            Some(id) => self
                .held_example_sources(&mut unit, id)
                .await?
                .ok_or_else(|| {
                    EnrollSpeakerError::Conflict(
                        "The verified clip being rebuilt was removed".into(),
                    )
                })?,
            None => vec![],
        };
        if let Some(teaching) = teaching {
            sources = vec![
                check_held_teaching(self, &mut unit, teaching.input, teaching.audition).await?,
            ];
            if teaching.isolated {
                check_held_isolation(self, &mut unit, teaching.input).await?;
            }
            let file = source_file(teaching.files, expected_track).await?;
            if file.sha256 != teaching.sha256
                || teaching
                    .audition
                    .is_some_and(|audition| *audition.source() != file)
            {
                return Err(source_changed());
            }
            ensure_enrollment_waiter(cancelled)?;
        }
        let saved = self
            .insert_recording_example(&mut unit, example, &sources)
            .await?;
        unit.commit().await?;
        Ok(saved)
    }
}

/// Everything database-dependent that must hold when a taught turn is saved.
async fn check_held_teaching<E>(
    store: &E,
    unit: &mut E::Unit,
    input: &TeachSpeakerTurnInput,
    audition: Option<&VoiceSampleAudition>,
) -> Result<ExampleSource, EnrollSpeakerError>
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    let recording_id = &input.clip.interval.recording_id;
    let detail = store
        .held_detail(unit, recording_id)
        .await?
        .ok_or_else(recording_gone)?;
    // An auditioned turn was valid when heard, so any later difference is a
    // conflict, whichever rule it now breaks.
    if let Some(audition) = audition {
        let labeled = store.held_labeled_segments(unit, recording_id).await?;
        let profiles = store.held_profiles(unit).await?;
        let examples = store.held_examples(unit).await?;
        if !audition.still_eligible(&detail, &labeled, &profiles, &examples) {
            return Err(audition_stale());
        }
    }
    check_teaching_clip(&detail, input)?;
    let decision = speaker_decision(&input.segment_id, &detail.corrections).ok_or_else(|| {
        EnrollSpeakerError::Conflict(
            "The speaker assignment changed. Review the turn and confirm the voice again".into(),
        )
    })?;
    Ok(ExampleSource {
        segment_id: input.segment_id.clone(),
        decision_id: decision.id.clone(),
    })
}

/// Speech or examples saved while the voice was being extracted.
async fn check_held_isolation<E>(
    store: &E,
    unit: &mut E::Unit,
    input: &TeachSpeakerTurnInput,
) -> Result<(), EnrollSpeakerError>
where
    E: EnrollmentTransactions + RecordingEnrollmentStore<E::Unit>,
{
    let detail = store
        .held_detail(unit, &input.clip.interval.recording_id)
        .await?
        .ok_or_else(recording_gone)?;
    let examples = store.held_examples(unit).await?;
    match unsafe_to_teach(
        &detail,
        &input.clip.interval,
        &input.segment_id,
        &input.profile_id,
        &examples,
    ) {
        Some(skip) => Err(EnrollSpeakerError::Conflict(skip.explanation().into())),
        None => Ok(()),
    }
}

fn audition_stale() -> EnrollSpeakerError {
    EnrollSpeakerError::Conflict(
        "The recording changed since this sample was heard. Screen and listen again".into(),
    )
}

/// The same person, audio and voice model always name the same example.
pub(super) fn example_id(
    profile_id: &str,
    recording_id: &str,
    track_id: &str,
    (start_ms, end_ms): (i64, i64),
    model: &str,
    revision: &str,
) -> String {
    stable_id(
        "voice-example",
        &format!("{profile_id}:{recording_id}:{track_id}:{start_ms}:{end_ms}:{model}:{revision}"),
    )
}

fn source_changed() -> EnrollSpeakerError {
    EnrollSpeakerError::Conflict("The reviewed voice source is missing or changed".into())
}

/// The file behind a taught turn must exist and match its retained facts.
pub(super) async fn source_file(
    files: &dyn AudioFileIdentityReader,
    track: &AudioTrack,
) -> Result<AudioFileIdentity, EnrollSpeakerError> {
    let identity = files
        .identify(Path::new(&track.path))
        .await
        .map_err(|_| source_changed())?;
    if track
        .size_bytes
        .is_some_and(|size| size != identity.size_bytes)
        || track
            .modified_unix_ms
            .is_some_and(|modified| modified != identity.modified_unix_ms)
        || track.provenance["content_sha256"]
            .as_str()
            .is_some_and(|hash| hash != identity.sha256)
    {
        return Err(source_changed());
    }
    Ok(identity)
}

fn recording_gone() -> EnrollSpeakerError {
    EnrollSpeakerError::Conflict("Reopen the recording and review the turn".into())
}

/// Whether retained records still support teaching exactly what was reviewed.
/// A correction saved on another turn does not change this turn's identity,
/// timing, source or speaker analysis, so it does not invalidate the review.
fn check_teaching_clip(
    detail: &RecordingDetail,
    input: &TeachSpeakerTurnInput,
) -> Result<(), EnrollSpeakerError> {
    use jesinia_domain::corrections::{SpeakerOverride, resolve};

    let segment = detail
        .segments
        .iter()
        .find(|segment| segment.id == input.segment_id)
        .ok_or_else(|| {
            EnrollSpeakerError::Conflict("This turn is no longer in the current transcript".into())
        })?;
    if resolve(&segment.id, &detail.corrections).speaker
        != Some(SpeakerOverride::Profile(input.profile_id.clone()))
    {
        return Err(EnrollSpeakerError::Conflict(
            "The speaker assignment changed. Review the turn and confirm the voice again".into(),
        ));
    }
    let current = detail.reviewed_voice_clip(segment)?;
    if current.interval != input.clip.interval || current.source != input.clip.source {
        return Err(EnrollSpeakerError::Conflict(
            "The source interval changed. Listen again before teaching the voice".into(),
        ));
    }
    if !input.clip.evidence.still_matches(&current.evidence, detail) {
        return Err(EnrollSpeakerError::Conflict(
            "The transcript or speaker analysis changed. Review the turn and confirm the voice again"
                .into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollSpeakerInput {
    pub profile_id: String,
    pub recording_id: String,
    pub track_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub confirmed: bool,
}
#[derive(Debug, Clone)]
pub struct TeachSpeakerTurnInput {
    pub segment_id: String,
    pub profile_id: String,
    pub clip: ReviewedVoiceClip,
    pub confirmed: bool,
}

/// One finished audition the listener now confirms. It is used up either way.
#[derive(Debug)]
pub struct TeachAuditionedSampleInput {
    pub audition: VoiceSampleAudition,
    pub confirmed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewedVoiceClip {
    pub interval: PlayAudioInput,
    source: AudioTrack,
    evidence: ReviewedEvidence,
}

/// The retained records a reviewer's decision rested on. A change to the turn,
/// its assignment, source, speaker analysis or selected transcript run needs a
/// fresh review. Corrections saved on other turns do not.
#[derive(Debug, Clone, PartialEq)]
struct ReviewedEvidence {
    /// The revision when the turn was reviewed, alongside every correction then,
    /// so appended edits elsewhere can be told from a selected-run change.
    transcript_revision: i64,
    /// Append-only, so a changed and restored assignment still differs.
    corrections: Vec<ReviewedCorrection>,
    /// Carries the transcription run, source and timing.
    segment: TranscriptSegment,
    /// The shown speaker run for this source, its coverage and its intervals.
    speaker_run: Option<(String, bool, Value)>,
}

/// The smallest correction record that can explain a transcript revision change.
#[derive(Debug, Clone, PartialEq)]
struct ReviewedCorrection {
    id: String,
    segment_id: String,
    profile_id: Option<String>,
}

impl ReviewedEvidence {
    fn segment_correction_ids(&self) -> Vec<&str> {
        self.corrections
            .iter()
            .filter(|correction| correction.segment_id == self.segment.id)
            .map(|correction| correction.id.as_str())
            .collect()
    }

    /// Whether changes to the recording's transcript since this snapshot are
    /// confined to appended corrections and correction profile reassignments.
    /// The transcript revision adds one step for each of those, so any
    /// unexplained step is a selected transcript change and still requires a
    /// fresh review.
    fn revision_unchanged(&self, detail: &RecordingDetail) -> bool {
        use std::collections::BTreeMap;

        let previous: BTreeMap<&str, &ReviewedCorrection> = self
            .corrections
            .iter()
            .map(|correction| (correction.id.as_str(), correction))
            .collect();
        let mut found = 0i64;
        let mut appended = 0i64;
        let mut reassigned = 0i64;
        for current in &detail.corrections {
            match previous.get(current.id.as_str()) {
                Some(before) => {
                    if before.segment_id != current.segment_id {
                        return false;
                    }
                    found += 1;
                    if before.profile_id != current.profile_id {
                        reassigned += 1;
                    }
                }
                None => appended += 1,
            }
        }
        if found != self.corrections.len() as i64 {
            return false;
        }
        self.transcript_revision
            .checked_add(appended + reassigned)
            .is_some_and(|expected| detail.transcript_revision == expected)
    }

    fn still_matches(&self, current: &ReviewedEvidence, detail: &RecordingDetail) -> bool {
        self.segment == current.segment
            && self.speaker_run == current.speaker_run
            && self.segment_correction_ids() == current.segment_correction_ids()
            && self.revision_unchanged(detail)
    }
}

/// Why a turn has no clip that can be taught.
#[derive(Debug, Clone, Copy)]
pub(super) enum ClipRefusal {
    OtherRecording,
    NoSource,
    Untimed,
    TooShort,
    TooLong,
    OutsideSource,
    DamagedDetection,
    SeveralVoices,
}

impl ClipRefusal {
    fn message(self) -> &'static str {
        match self {
            Self::OtherRecording => "This turn belongs to another recording",
            Self::NoSource => "This turn has no available original audio source",
            Self::Untimed => "This turn has no reliable source timing",
            Self::TooShort | Self::TooLong | Self::OutsideSource => {
                "Choose a source clip lasting 3–30 seconds"
            }
            Self::DamagedDetection => {
                "Speaker detection for this source is damaged. Run it again before teaching"
            }
            Self::SeveralVoices => "Choose a clip with one voice speaking alone",
        }
    }
}

impl From<ClipRefusal> for TeachingSkip {
    fn from(refusal: ClipRefusal) -> Self {
        match refusal {
            ClipRefusal::OtherRecording => Self::NotCurrent,
            ClipRefusal::NoSource => Self::NoAudioSource,
            ClipRefusal::Untimed | ClipRefusal::OutsideSource => Self::UnreliableTiming,
            ClipRefusal::TooShort => Self::TooShort,
            ClipRefusal::TooLong => Self::TooLong,
            ClipRefusal::DamagedDetection => Self::DamagedDetection,
            ClipRefusal::SeveralVoices => Self::SeveralVoices,
        }
    }
}

impl RecordingDetail {
    /// The exact source interval the user can audition before teaching a voice.
    pub fn reviewed_voice_clip(
        &self,
        segment: &TranscriptSegment,
    ) -> Result<ReviewedVoiceClip, ValidationError> {
        self.voice_clip(segment)
            .map_err(|refusal| ValidationError(refusal.message().into()))
    }

    /// The same clip, with the reason it can't be taught kept as a value.
    pub(super) fn voice_clip(
        &self,
        segment: &TranscriptSegment,
    ) -> Result<ReviewedVoiceClip, ClipRefusal> {
        if segment.recording_id != self.recording.id {
            return Err(ClipRefusal::OtherRecording);
        }
        let track = self
            .tracks
            .iter()
            .find(|track| {
                Some(&track.id) == segment.track_id.as_ref()
                    && track.recording_id == segment.recording_id
                    && track.available
                    && track.kind != TrackKind::Playback
            })
            .ok_or(ClipRefusal::NoSource)?;
        let untimed = || ClipRefusal::Untimed;
        let offset = track.meeting_offset_ms().ok_or_else(untimed)?;
        let (start_ms, end_ms) = segment_local_bounds(segment, track).ok_or_else(untimed)?;
        let (Some(meeting_start), Some(meeting_end)) = (segment.start_ms, segment.end_ms) else {
            return Err(untimed());
        };
        if start_ms.checked_add(offset) != Some(meeting_start)
            || end_ms.checked_add(offset) != Some(meeting_end)
            || ["local_start_ms", "local_end_ms"].iter().any(|key| {
                segment
                    .evidence
                    .get(key)
                    .is_some_and(|value| !value.is_null() && value.as_i64().is_none())
            })
        {
            return Err(untimed());
        }
        let duration_ms = end_ms.checked_sub(start_ms).ok_or_else(untimed)?;
        if duration_ms < 3000 {
            return Err(ClipRefusal::TooShort);
        }
        if duration_ms > 30_000 {
            return Err(ClipRefusal::TooLong);
        }
        if start_ms < 0 || track.duration_ms.is_some_and(|duration| end_ms > duration) {
            return Err(ClipRefusal::OutsideSource);
        }
        let speaker_run =
            if let Some(selected) = crate::current_speaker_runs(self, None).remove(&track.id) {
                let intervals = selected
                    .teaching_intervals(track)
                    .ok_or(ClipRefusal::DamagedDetection)?;
                let mut voices = intervals
                    .iter()
                    .filter(|interval| {
                        interval.start_ms < meeting_end && interval.end_ms > meeting_start
                    })
                    .map(|interval| &interval.speaker);
                if let Some(first) = voices.next()
                    && voices.any(|voice| voice != first)
                {
                    return Err(ClipRefusal::SeveralVoices);
                }
                Some((
                    selected.run.id.clone(),
                    selected.full,
                    selected.run.result["intervals"].clone(),
                ))
            } else {
                None
            };
        Ok(ReviewedVoiceClip {
            evidence: ReviewedEvidence {
                transcript_revision: self.transcript_revision,
                corrections: self
                    .corrections
                    .iter()
                    .map(|correction| ReviewedCorrection {
                        id: correction.id.clone(),
                        segment_id: correction.segment_id.clone(),
                        profile_id: correction.profile_id.clone(),
                    })
                    .collect(),
                segment: segment.clone(),
                speaker_run,
            },
            interval: PlayAudioInput {
                recording_id: segment.recording_id.clone(),
                track_id: track.id.clone(),
                start_ms,
                duration_ms,
            },
            source: track.clone(),
        })
    }
}
enum EnrollmentSource {
    Selected,
    Reviewed(AudioTrack),
    Teaching {
        input: Box<TeachSpeakerTurnInput>,
        audition: Option<Box<VoiceSampleAudition>>,
        isolated: bool,
    },
    Rebuild {
        domain: String,
        example_id: String,
    },
}

fn validate_voice_interval(
    start_ms: i64,
    end_ms: i64,
    minimum_ms: i64,
) -> Result<(), ValidationError> {
    if start_ms >= 0
        && end_ms
            .checked_sub(start_ms)
            .is_some_and(|length| (minimum_ms..=30_000).contains(&length))
    {
        return Ok(());
    }
    Err(ValidationError(if minimum_ms == 1 {
        "Play a nonnegative interval up to 30 seconds".into()
    } else {
        "Use a verified, clean 3–30 second speech sample".into()
    }))
}

fn validate_voice_end(track: &AudioTrack, end_ms: i64) -> Result<(), ValidationError> {
    if track.duration_ms.is_some_and(|duration| end_ms > duration) {
        return Err(ValidationError(
            "The voice interval extends beyond the selected source".into(),
        ));
    }
    Ok(())
}

fn enrollment_admission(error: RecordingAdmissionError) -> EnrollSpeakerError {
    match error {
        RecordingAdmissionError::Blocked => {
            EnrollSpeakerError::RemovalInProgress(error.to_string())
        }
        RecordingAdmissionError::Ownership(error) => error.into(),
        RecordingAdmissionError::Persistence(error) => error.into(),
    }
}

fn teach_error(error: EnrollSpeakerError) -> TeachSpeakerTurnError {
    match error {
        EnrollSpeakerError::Conflict(message) => TeachSpeakerTurnError::Conflict(message),
        EnrollSpeakerError::Invalid(error) => error.into(),
        EnrollSpeakerError::Persistence(error) => error.into(),
        other => other.into(),
    }
}

fn ensure_enrollment_waiter(
    cancelled: &tokio::sync::oneshot::Sender<()>,
) -> Result<(), EnrollSpeakerError> {
    if cancelled.is_closed() {
        return Err(EnrollSpeakerError::Cancelled(
            "Enrollment was cancelled before saving".into(),
        ));
    }
    Ok(())
}

impl SpeakerService {
    /// Teach exactly the screened sample that was auditioned, to the person it
    /// was screened for. Anything that changed since refuses the save.
    pub async fn teach_audition(
        &self,
        input: TeachAuditionedSampleInput,
    ) -> Result<VoiceExampleSummary, TeachSpeakerTurnError> {
        if !input.confirmed {
            return Err(TeachSpeakerTurnError::ConfirmationRequired(
                "Confirm that this person is speaking alone in the clip you heard".into(),
            ));
        }
        let teaching = input.audition.teaching_input();
        Ok(self
            .teach(teaching, Some(Box::new(input.audition)), false)
            .await?
            .0)
    }

    pub async fn teach_turn(
        &self,
        input: TeachSpeakerTurnInput,
    ) -> Result<VoiceExampleSummary, TeachSpeakerTurnError> {
        Ok(self.teach(input, None, false).await?.0)
    }

    async fn teach(
        &self,
        input: TeachSpeakerTurnInput,
        audition: Option<Box<VoiceSampleAudition>>,
        isolated: bool,
    ) -> Result<(VoiceExampleSummary, bool), TeachSpeakerTurnError> {
        if !input.confirmed {
            return Err(TeachSpeakerTurnError::ConfirmationRequired(
                "Confirm that this person is speaking alone before teaching the clip".into(),
            ));
        }
        let interval = &input.clip.interval;
        let end_ms = interval
            .start_ms
            .checked_add(interval.duration_ms)
            .ok_or_else(|| ValidationError("The reviewed voice interval is invalid".into()))?;
        let request = EnrollSpeakerInput {
            profile_id: input.profile_id.clone(),
            recording_id: interval.recording_id.clone(),
            track_id: interval.track_id.clone(),
            start_ms: interval.start_ms,
            end_ms,
            confirmed: true,
        };
        let source = EnrollmentSource::Teaching {
            input: Box::new(input),
            audition,
            isolated,
        };
        self.enroll_from(request, source).await.map_err(teach_error)
    }

    /// Teaching with no listening step. The flag is true when the example was
    /// already saved.
    pub(super) async fn teach_isolated(
        &self,
        input: TeachSpeakerTurnInput,
    ) -> Result<(VoiceExampleSummary, bool), TeachSpeakerTurnError> {
        self.teach(input, None, true).await
    }

    async fn confirm_teaching_clip(
        &self,
        input: &TeachSpeakerTurnInput,
    ) -> Result<(), EnrollSpeakerError> {
        let detail = self
            .library
            .detail(&input.clip.interval.recording_id)
            .await?
            .ok_or_else(recording_gone)?;
        check_teaching_clip(&detail, input)
    }

    /// Fails early, before and after extraction. The writer that saves checks
    /// again.
    async fn recheck_teaching(
        &self,
        input: &TeachSpeakerTurnInput,
        audition: Option<&VoiceSampleAudition>,
    ) -> Result<(), EnrollSpeakerError> {
        match audition {
            Some(audition) => self.enrollment.check_audition(input, audition).await,
            None => self.confirm_teaching_clip(input).await,
        }
    }

    pub async fn audition_teach_turn(
        &self,
        input: TeachSpeakerTurnInput,
        playback: &PlaybackService,
    ) -> Result<(), TeachSpeakerTurnError> {
        let interval = &input.clip.interval;
        let lease = self
            .admission
            .admit(&interval.recording_id)
            .await
            .map_err(enrollment_admission)
            .map_err(teach_error)?;
        self.confirm_teaching_clip(&input)
            .await
            .map_err(teach_error)?;
        let track = self
            .track(&interval.recording_id, &interval.track_id)
            .await
            .map_err(teach_error)?;
        if track != input.clip.source {
            return Err(TeachSpeakerTurnError::Conflict(
                "The reviewed voice source changed".into(),
            ));
        }
        source_file(self.source_files.as_ref(), &track)
            .await
            .map_err(teach_error)?;
        lease.verify().await.map_err(EnrollSpeakerError::from)?;
        playback
            .play_voice_clip(&track, interval.start_ms, interval.duration_ms, lease)
            .await?;
        Ok(())
    }

    pub async fn audition_enrollment_clip(
        &self,
        interval: PlayAudioInput,
        expected_track: AudioTrack,
        playback: &PlaybackService,
    ) -> Result<(), EnrollSpeakerError> {
        let end_ms = interval
            .start_ms
            .checked_add(interval.duration_ms)
            .ok_or_else(|| ValidationError("The reviewed voice interval is invalid".into()))?;
        validate_voice_interval(interval.start_ms, end_ms, 1)?;
        let lease = self
            .admission
            .admit(&interval.recording_id)
            .await
            .map_err(enrollment_admission)?;
        let track = self
            .track(&interval.recording_id, &interval.track_id)
            .await?;
        if track != expected_track {
            return Err(EnrollSpeakerError::Conflict(
                "The reviewed voice source changed".into(),
            ));
        }
        validate_voice_end(&track, end_ms)?;
        lease.verify().await?;
        playback
            .play_voice_clip(&track, interval.start_ms, interval.duration_ms, lease)
            .await?;
        Ok(())
    }

    /// Reuse the user's existing verification for the exact same source interval.
    /// Each model owns a separate vector. Rebuilding preserves the original example.
    pub async fn rebuild_example(
        &self,
        id: &str,
    ) -> Result<VoiceExampleSummary, RebuildVoiceExampleError> {
        let example = self
            .queries
            .examples(None)
            .await?
            .into_iter()
            .find(|example| example.id == id && !example.verified_at.is_empty())
            .ok_or_else(|| RebuildVoiceExampleError::NotFound(id.into()))?;
        Ok(self
            .enroll_from(
                EnrollSpeakerInput {
                    profile_id: example.profile_id,
                    recording_id: example.recording_id,
                    track_id: example.track_id,
                    start_ms: example.start_ms,
                    end_ms: example.end_ms,
                    confirmed: true,
                },
                EnrollmentSource::Rebuild {
                    domain: example.capture_domain,
                    example_id: example.id,
                },
            )
            .await?
            .0)
    }

    pub async fn enroll(
        &self,
        input: EnrollSpeakerInput,
    ) -> Result<VoiceExampleSummary, EnrollSpeakerError> {
        Ok(self.enroll_from(input, EnrollmentSource::Selected).await?.0)
    }

    pub async fn enroll_reviewed(
        &self,
        input: EnrollSpeakerInput,
        expected_track: AudioTrack,
    ) -> Result<VoiceExampleSummary, EnrollSpeakerError> {
        Ok(self
            .enroll_from(input, EnrollmentSource::Reviewed(expected_track))
            .await?
            .0)
    }

    async fn enroll_from(
        &self,
        input: EnrollSpeakerInput,
        source: EnrollmentSource,
    ) -> Result<(VoiceExampleSummary, bool), EnrollSpeakerError> {
        if !input.confirmed {
            return Err(EnrollSpeakerError::ConfirmationRequired(
                "EnrollSpeakerInput requires explicit identity confirmation after listening".into(),
            ));
        }
        validate_voice_interval(input.start_ms, input.end_ms, 3_000)?;
        let lease = self
            .admission
            .admit(&input.recording_id)
            .await
            .map_err(enrollment_admission)?;
        if let EnrollmentSource::Teaching {
            input, audition, ..
        } = &source
        {
            self.recheck_teaching(input, audition.as_deref()).await?;
        }
        let track = self.track(&input.recording_id, &input.track_id).await?;
        let source_matches = match &source {
            EnrollmentSource::Selected => true,
            EnrollmentSource::Reviewed(expected) => *expected == track,
            EnrollmentSource::Teaching { input, .. } => input.clip.source == track,
            EnrollmentSource::Rebuild { domain, .. } => {
                *domain == format!("{:?}", track.kind).to_lowercase()
            }
        };
        if !source_matches {
            return Err(EnrollSpeakerError::Conflict(
                "The original source for this verified clip is unavailable or has changed".into(),
            ));
        }
        validate_voice_end(&track, input.end_ms)?;
        if !self
            .queries
            .profiles()
            .await?
            .iter()
            .any(|p| p.id == input.profile_id)
        {
            return Err(EnrollSpeakerError::NotFound(input.profile_id));
        }

        let service = self.clone();
        let (cancelled, waiter) = tokio::sync::oneshot::channel::<()>();
        let result = finish_recording_work(lease, move |lease| async move {
            service
                .embed_and_save(input, track, source, lease, cancelled)
                .await
        })
        .await
        .map_err(CapabilityError::new)?;
        drop(waiter);
        result
    }

    async fn track(&self, recording: &str, id: &str) -> Result<AudioTrack, EnrollSpeakerError> {
        let track = self
            .enrollment
            .track(recording, id)
            .await?
            .ok_or_else(|| EnrollSpeakerError::NotFound(id.into()))?;
        if track.id != id
            || track.recording_id != recording
            || !track.available
            || track.path.is_empty()
            || track.kind == TrackKind::Playback
        {
            return Err(EnrollSpeakerError::Conflict(
                "Choose an available original source belonging to this recording".into(),
            ));
        }
        Ok(track)
    }

    async fn embed_and_save(
        &self,
        input: EnrollSpeakerInput,
        track: AudioTrack,
        source: EnrollmentSource,
        lease: Arc<dyn RecordingWorkLease>,
        cancelled: tokio::sync::oneshot::Sender<()>,
    ) -> Result<(VoiceExampleSummary, bool), EnrollSpeakerError> {
        let model = self.models.selection().await?.embedding;
        lease.verify().await?;
        ensure_enrollment_waiter(&cancelled)?;
        if self.track(&input.recording_id, &input.track_id).await? != track {
            return Err(EnrollSpeakerError::Conflict(
                "The reviewed voice source changed before enrollment".into(),
            ));
        }
        let (teaching, audition) = match &source {
            EnrollmentSource::Teaching {
                input, audition, ..
            } => (Some(input.as_ref()), audition.as_deref()),
            _ => (None, None),
        };
        let isolated = matches!(source, EnrollmentSource::Teaching { isolated: true, .. });
        let heard = match teaching {
            Some(_) => {
                let file = source_file(self.source_files.as_ref(), &track).await?;
                if audition.is_some_and(|audition| *audition.source() != file) {
                    return Err(source_changed());
                }
                Some(file.sha256)
            }
            None => None,
        };
        ensure_enrollment_waiter(&cancelled)?;
        let output = self
            .engine
            .embed(&EmbeddingRequest {
                track: track.clone(),
                start_ms: input.start_ms,
                end_ms: input.end_ms,
                model,
                yields_to_dictation: false,
            })
            .await?;
        ensure_enrollment_waiter(&cancelled)?;
        if let Some(teaching) = teaching {
            self.recheck_teaching(teaching, audition).await?;
        }
        if self.track(&input.recording_id, &input.track_id).await? != track {
            return Err(EnrollSpeakerError::Conflict(
                "The reviewed voice source changed during enrollment".into(),
            ));
        }
        if recognition::cosine(&output.vector, &output.vector).is_none() {
            return Err(ValidationError("invalid embedding".into()).into());
        }
        let existing = self
            .queries
            .examples(Some(&input.profile_id))
            .await?
            .into_iter()
            .find(|e| {
                e.recording_id == input.recording_id
                    && e.track_id == input.track_id
                    && e.start_ms == input.start_ms
                    && e.end_ms == input.end_ms
                    && e.model == output.model
                    && e.revision == output.revision
            });
        // An audition saves a new example or nothing, and teaching never takes
        // over a saved one. A clip verified by hand goes on to the writer, which
        // makes it independent of any transcript decision.
        if let Some(existing) = &existing
            && teaching.is_some()
        {
            if audition.is_some() {
                return Err(audition_stale());
            }
            return Ok((existing.clone().into(), true));
        }
        let new_id = || {
            example_id(
                &input.profile_id,
                &input.recording_id,
                &input.track_id,
                (input.start_ms, input.end_ms),
                &output.model,
                &output.revision,
            )
        };
        let example = VoiceExample {
            id: existing.map_or_else(new_id, |existing| existing.id),
            profile_id: input.profile_id,
            recording_id: input.recording_id,
            track_id: input.track_id,
            start_ms: input.start_ms,
            end_ms: input.end_ms,
            model: output.model,
            revision: output.revision,
            capture_domain: format!("{:?}", track.kind).to_lowercase(),
            vector: output.vector,
            verified_at: now(),
        };
        lease.verify().await?;
        ensure_enrollment_waiter(&cancelled)?;
        let rebuilt_from = match &source {
            EnrollmentSource::Rebuild { example_id, .. } => Some(example_id.as_str()),
            _ => None,
        };
        let teaching = teaching
            .zip(heard.as_deref())
            .map(|(input, sha256)| TeachingWrite {
                input,
                isolated,
                audition,
                files: self.source_files.as_ref(),
                sha256,
            });
        let saved = self
            .enrollment
            .save_checked(&example, &track, teaching, rebuilt_from, &cancelled)
            .await?;
        // Another writer may have saved this exact example first.
        Ok((saved.example.into(), !saved.inserted))
    }
}
