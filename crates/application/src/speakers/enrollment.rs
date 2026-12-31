//! Recording-backed voice enrollment and the exact clips the user can audition.
use super::*;
use crate::recording_work::{
    RecordingAdmissionError, RecordingWorkLease, RecordingWorkQueries, finish_recording_work,
};

#[async_trait]
pub trait RecordingEnrollmentStore: RecordingWorkQueries {
    async fn enrollment_track(
        &self,
        recording_id: &str,
        track_id: &str,
    ) -> Result<Option<AudioTrack>, PersistenceError>;

    /// Compare the current track and save the example in one checked writer.
    async fn save_recording_example(
        &self,
        example: &VoiceExample,
        expected_track: &AudioTrack,
    ) -> Result<bool, PersistenceError>;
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

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewedVoiceClip {
    pub interval: PlayAudioInput,
    source: AudioTrack,
}

impl RecordingDetail {
    /// The exact source interval the user can audition before teaching a voice.
    pub fn reviewed_voice_clip(
        &self,
        segment: &TranscriptSegment,
    ) -> Result<ReviewedVoiceClip, ValidationError> {
        if segment.recording_id != self.recording.id {
            return Err(ValidationError(
                "This turn belongs to another recording".into(),
            ));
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
            .ok_or_else(|| {
                ValidationError("This turn has no available original audio source".into())
            })?;
        if self.attributions.iter().any(|evidence| {
            evidence.segment_id == segment.id
                && (evidence.overlapping_speech || evidence.anonymous_speakers.len() > 1)
        }) {
            return Err(ValidationError(
                "Choose a clip with one voice speaking alone".into(),
            ));
        }
        let (start_ms, end_ms) = segment_local_bounds(segment, track)
            .ok_or_else(|| ValidationError("This turn has no reliable source timing".into()))?;
        let duration_ms = end_ms
            .checked_sub(start_ms)
            .filter(|length| {
                (3000..=30_000).contains(length)
                    && start_ms >= 0
                    && track.duration_ms.is_none_or(|duration| end_ms <= duration)
            })
            .ok_or_else(|| ValidationError("Choose a source clip lasting 3–30 seconds".into()))?;
        Ok(ReviewedVoiceClip {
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
    Teaching(TeachSpeakerTurnInput),
    Rebuild(String),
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
    pub async fn teach_turn(
        &self,
        input: TeachSpeakerTurnInput,
    ) -> Result<VoiceExampleSummary, TeachSpeakerTurnError> {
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
        self.enroll_from(request, EnrollmentSource::Teaching(input))
            .await
            .map_err(teach_error)
    }

    async fn confirm_teaching_clip(
        &self,
        input: &TeachSpeakerTurnInput,
    ) -> Result<(), EnrollSpeakerError> {
        use jesinia_domain::corrections::{SpeakerOverride, resolve};

        let mut detail = self
            .library
            .detail(&input.clip.interval.recording_id)
            .await?
            .ok_or_else(|| {
                EnrollSpeakerError::Conflict("Reopen the recording and review the turn".into())
            })?;
        // The query returns retained records only. Judge the clip against the
        // same attribution the reader shows.
        crate::attribute_speakers(&mut detail);
        let segment = detail
            .segments
            .iter()
            .find(|segment| segment.id == input.segment_id)
            .ok_or_else(|| {
                EnrollSpeakerError::Conflict(
                    "This turn is no longer in the current transcript".into(),
                )
            })?;
        if resolve(&segment.id, &detail.corrections).speaker
            != Some(SpeakerOverride::Profile(input.profile_id.clone()))
        {
            return Err(EnrollSpeakerError::Conflict(
                "The speaker assignment changed. Review the turn and confirm the voice again"
                    .into(),
            ));
        }
        if detail.reviewed_voice_clip(segment)? != input.clip {
            return Err(EnrollSpeakerError::Conflict(
                "The source interval changed. Listen again before teaching the voice".into(),
            ));
        }
        Ok(())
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
                EnrollmentSource::Rebuild(example.capture_domain),
            )
            .await?)
    }

    pub async fn enroll(
        &self,
        input: EnrollSpeakerInput,
    ) -> Result<VoiceExampleSummary, EnrollSpeakerError> {
        self.enroll_from(input, EnrollmentSource::Selected).await
    }

    pub async fn enroll_reviewed(
        &self,
        input: EnrollSpeakerInput,
        expected_track: AudioTrack,
    ) -> Result<VoiceExampleSummary, EnrollSpeakerError> {
        self.enroll_from(input, EnrollmentSource::Reviewed(expected_track))
            .await
    }

    async fn enroll_from(
        &self,
        input: EnrollSpeakerInput,
        source: EnrollmentSource,
    ) -> Result<VoiceExampleSummary, EnrollSpeakerError> {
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
        if let EnrollmentSource::Teaching(teach) = &source {
            self.confirm_teaching_clip(teach).await?;
        }
        let track = self.track(&input.recording_id, &input.track_id).await?;
        let source_matches = match &source {
            EnrollmentSource::Selected => true,
            EnrollmentSource::Reviewed(expected) => *expected == track,
            EnrollmentSource::Teaching(teach) => teach.clip.source == track,
            EnrollmentSource::Rebuild(domain) => {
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
            .enrollment_track(recording, id)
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
    ) -> Result<VoiceExampleSummary, EnrollSpeakerError> {
        let model = self.models.selection().await?.embedding;
        lease.verify().await?;
        ensure_enrollment_waiter(&cancelled)?;
        if self.track(&input.recording_id, &input.track_id).await? != track {
            return Err(EnrollSpeakerError::Conflict(
                "The reviewed voice source changed before enrollment".into(),
            ));
        }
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
        if let EnrollmentSource::Teaching(teach) = &source {
            self.confirm_teaching_clip(teach).await?;
        }
        if self.track(&input.recording_id, &input.track_id).await? != track {
            return Err(EnrollSpeakerError::Conflict(
                "The reviewed voice source changed during enrollment".into(),
            ));
        }
        if recognition::cosine(&output.vector, &output.vector).is_none() {
            return Err(ValidationError("invalid embedding".into()).into());
        }
        if let Some(existing) = self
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
            })
        {
            return Ok(existing.into());
        }
        let example_id = stable_id(
            "voice-example",
            &format!(
                "{}:{}:{}:{}:{}:{}:{}",
                input.profile_id,
                input.recording_id,
                input.track_id,
                input.start_ms,
                input.end_ms,
                output.model,
                output.revision
            ),
        );
        let example = VoiceExample {
            id: example_id,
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
        if !self
            .enrollment
            .save_recording_example(&example, &track)
            .await?
        {
            return Err(EnrollSpeakerError::Conflict(
                "The reviewed voice source changed during enrollment".into(),
            ));
        }
        Ok(example.into())
    }
}
