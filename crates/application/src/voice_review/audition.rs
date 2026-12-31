//! Playing one screened sample exactly as it was reviewed. A finished audition
//! is not a confirmation: the listener still has to give one to the guarded
//! teaching operation that accepts it. Nothing here writes.
use super::screening::{eligible_ids, retained_identity};
use super::*;
use crate::audio_locations::{AudioFileIdentity, AudioFileIdentityReader};
use crate::recording_work::{
    RecordingAdmissionError, RecordingWorkAdmission, RecordingWorkLease, RecordingWorkOwnership,
    RecordingWorkQueries,
};
use crate::speakers::TeachSpeakerTurnInput;
use crate::{AudioPlayback, CapabilityError, PlayAudioInput, now};
use jesinia_domain::AudioTrack;

/// Proof that one exact clip of one unchanged file played to the end. It is
/// held in memory only, can't be made any other way and can't be copied, so it
/// is taught at most once.
#[derive(Debug, PartialEq)]
pub struct VoiceSampleAudition {
    heard: Bound,
    played_at: String,
}

impl VoiceSampleAudition {
    pub fn request(&self) -> &SelectVoiceSamplesInput {
        &self.heard.request
    }
    pub fn segment_id(&self) -> &str {
        &self.heard.segment_id
    }
    /// The source-local interval that played.
    pub fn interval(&self) -> &PlayAudioInput {
        &self.heard.clip.interval
    }
    pub fn review_revision(&self) -> &str {
        &self.heard.review_revision
    }
    pub fn source(&self) -> &AudioFileIdentity {
        &self.heard.source
    }
    pub fn played_at(&self) -> &str {
        &self.played_at
    }

    /// Only for the guarded teaching operation, after its own confirmation.
    pub(crate) fn teaching_input(&self) -> TeachSpeakerTurnInput {
        TeachSpeakerTurnInput {
            profile_id: self.heard.request.profile_id.clone(),
            segment_id: self.heard.segment_id.clone(),
            clip: self.heard.clip.clone(),
            confirmed: true,
        }
    }

    /// Whether these records are the ones screened and still allow the turn.
    /// A removed person, label or source counts as not.
    pub(crate) fn still_eligible(
        &self,
        detail: &RecordingDetail,
        labeled: &[TranscriptSegment],
        profiles: &[SpeakerProfile],
        examples: &[VoiceExample],
    ) -> bool {
        select_records(
            detail,
            labeled,
            profiles,
            examples,
            self.heard.request.clone(),
            &no_screening,
        )
        .is_ok_and(|review| {
            review.review_revision == self.heard.review_revision
                && eligible_ids(&review).any(|id| id == self.heard.segment_id)
        })
    }
}

/// Everything a screened sample was reviewed against.
#[derive(Debug, Clone, PartialEq)]
struct Bound {
    request: SelectVoiceSamplesInput,
    segment_id: String,
    clip: ReviewedVoiceClip,
    review_revision: String,
    source: AudioFileIdentity,
}

operation_error!(AuditionVoiceSampleError,sources{Persistence:PersistenceError=>"persistence",Selection:SelectVoiceSamplesError=>"nested",Capability:CapabilityError=>"capability"},values{NotFound=>"not_found",Conflict=>"conflict",ConfirmationRequired=>"confirmation_required"});

#[derive(Clone)]
pub struct VoiceAuditionService {
    samples: VoiceSampleService,
    admission: RecordingWorkAdmission,
    player: Arc<dyn AudioPlayback>,
    files: Arc<dyn AudioFileIdentityReader>,
}

impl VoiceAuditionService {
    pub fn new(
        samples: VoiceSampleService,
        ownership: Arc<dyn RecordingWorkOwnership>,
        work: Arc<dyn RecordingWorkQueries>,
        player: Arc<dyn AudioPlayback>,
        files: Arc<dyn AudioFileIdentityReader>,
    ) -> Self {
        Self {
            samples,
            admission: RecordingWorkAdmission::new(ownership, work),
            player,
            files,
        }
    }

    /// Play the chosen sample of a screened review, or nothing. Dropping the
    /// returned future stops playback and yields no audition.
    pub async fn audition(
        &self,
        screened: &ScreenedVoiceReview,
        segment_id: &str,
    ) -> Result<VoiceSampleAudition, AuditionVoiceSampleError> {
        let review = screened.review();
        let sample = review
            .samples
            .iter()
            .find(|sample| sample.segment_id == segment_id)
            .ok_or_else(|| AuditionVoiceSampleError::NotFound(segment_id.into()))?;
        let heard = Bound {
            request: review.request.clone(),
            segment_id: sample.segment_id.clone(),
            clip: sample.clip.clone(),
            review_revision: review.review_revision.clone(),
            source: screened.source().clone(),
        };
        let lease = self.admit(&heard).await?;
        let track = self.current(&heard).await?;
        verify(&lease).await?;
        self.player
            .play_voice_clip(
                &track,
                heard.clip.interval.start_ms,
                heard.clip.interval.duration_ms,
                lease.clone(),
            )
            .await?;
        // What played is only known to be the reviewed clip if nothing moved.
        self.current(&heard).await?;
        verify(&lease).await?;
        Ok(VoiceSampleAudition {
            heard,
            played_at: now(),
        })
    }

    async fn admit(
        &self,
        heard: &Bound,
    ) -> Result<Arc<dyn RecordingWorkLease>, AuditionVoiceSampleError> {
        self.admission
            .admit(&heard.request.recording_id)
            .await
            .map_err(admission_error)
    }

    /// The source to play, if everything bound is still true: the records, the
    /// turn's eligibility, its exact bounds and the measured file.
    async fn current(&self, heard: &Bound) -> Result<AudioTrack, AuditionVoiceSampleError> {
        let review = self.samples.select(heard.request.clone()).await?;
        if review.review_revision != heard.review_revision
            || !eligible_ids(&review).any(|id| id == heard.segment_id)
        {
            return Err(stale());
        }
        let detail = self
            .samples
            .library
            .detail(&heard.request.recording_id)
            .await?
            .ok_or_else(stale)?;
        let segment = detail
            .segments
            .iter()
            .find(|segment| segment.id == heard.segment_id)
            .ok_or_else(stale)?;
        if detail.reviewed_voice_clip(segment).map_err(|_| stale())? != heard.clip
            || heard.clip.interval.recording_id != heard.request.recording_id
            || heard.clip.interval.track_id != heard.request.track_id
        {
            return Err(stale());
        }
        let track = detail
            .tracks
            .into_iter()
            .find(|track| track.id == heard.request.track_id)
            .ok_or_else(stale)?;
        crate::reject_intentionally_removed_audio(&track).map_err(|_| source_changed())?;
        if retained_identity(self.files.as_ref(), &track).await != Some(heard.source.clone()) {
            return Err(source_changed());
        }
        Ok(track)
    }
}

async fn verify(lease: &Arc<dyn RecordingWorkLease>) -> Result<(), AuditionVoiceSampleError> {
    lease
        .verify()
        .await
        .map_err(RecordingAdmissionError::from)
        .map_err(admission_error)
}

fn stale() -> AuditionVoiceSampleError {
    AuditionVoiceSampleError::Conflict(
        "The recording changed since these samples were screened. Screen them again".into(),
    )
}

fn source_changed() -> AuditionVoiceSampleError {
    AuditionVoiceSampleError::Conflict("The original audio source is missing or changed".into())
}

fn admission_error(error: RecordingAdmissionError) -> AuditionVoiceSampleError {
    match error {
        RecordingAdmissionError::Persistence(error) => error.into(),
        error => AuditionVoiceSampleError::Conflict(error.to_string()),
    }
}
