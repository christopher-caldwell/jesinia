//! Listening levels checked before clips are offered. The records decide which
//! turns are eligible; the audio can only remove some of them, after which the
//! same spread across time chooses among the rest.
use super::*;
use crate::CapabilityError;
use crate::audio_locations::{AudioFileIdentity, AudioFileIdentityReader};
use crate::recording_work::{
    RecordingAdmissionError, RecordingWorkAdmission, RecordingWorkLease, RecordingWorkOwnership,
    RecordingWorkQueries, finish_recording_work,
};
use async_trait::async_trait;
use jesinia_domain::AudioTrack;
use jesinia_domain::voice_samples::{ClipLevels, screen_clip};
use std::path::Path;

/// Turns measured in one request, which bounds what is held in memory.
pub const MAX_SCREENED_TURNS: usize = 600;

#[async_trait]
pub trait ClipScreener: Send + Sync {
    /// Measure source-local `(start, end)` intervals of one original source,
    /// reading it without changing it and no more than once through. The
    /// result follows the request order; `None` means it could not be decoded.
    async fn measure(
        &self,
        track: &AudioTrack,
        intervals: &[(i64, i64)],
    ) -> Result<Vec<Option<ClipLevels>>, CapabilityError>;
}

/// Samples that passed screening and the exact file they were measured in. A
/// later audition or verification must find both unchanged.
///
/// Only screening makes one and nothing can change it, so a sample in it has
/// passed acoustic screening. It can be read:
///
/// ```
/// use jesinia_application::voice_review::{ScreenedVoiceReview, VoiceSampleReview};
/// fn read(screened: &ScreenedVoiceReview) -> &VoiceSampleReview {
///     screened.review()
/// }
/// ```
///
/// An unscreened selection can't be wrapped as screened:
///
/// ```compile_fail
/// use jesinia_application::audio_locations::AudioFileIdentity;
/// use jesinia_application::voice_review::{ScreenedVoiceReview, VoiceSampleReview};
/// fn forge(review: VoiceSampleReview, source: AudioFileIdentity) -> ScreenedVoiceReview {
///     ScreenedVoiceReview { review, source }
/// }
/// ```
///
/// Nor put in place of a screened one:
///
/// ```compile_fail
/// use jesinia_application::voice_review::{ScreenedVoiceReview, VoiceSampleReview};
/// fn replace(screened: &mut ScreenedVoiceReview, unscreened: VoiceSampleReview) {
///     screened.review = unscreened;
/// }
/// ```
///
/// Nor can one of its candidates be added:
///
/// ```compile_fail
/// use jesinia_application::voice_review::{ScreenedVoiceReview, VoiceSampleCandidate};
/// fn add(screened: &mut ScreenedVoiceReview, rejected: VoiceSampleCandidate) {
///     screened.review().samples.push(rejected);
/// }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenedVoiceReview {
    review: VoiceSampleReview,
    source: AudioFileIdentity,
}

impl ScreenedVoiceReview {
    pub fn review(&self) -> &VoiceSampleReview {
        &self.review
    }
    pub fn source(&self) -> &AudioFileIdentity {
        &self.source
    }
}

operation_error!(ScreenVoiceSamplesError,sources{Persistence:PersistenceError=>"persistence",Selection:SelectVoiceSamplesError=>"nested",Capability:CapabilityError=>"capability"},values{Conflict=>"conflict"});

#[derive(Clone)]
pub struct VoiceScreeningService {
    samples: VoiceSampleService,
    admission: RecordingWorkAdmission,
    screener: Arc<dyn ClipScreener>,
    files: Arc<dyn AudioFileIdentityReader>,
}

impl VoiceScreeningService {
    pub fn new(
        samples: VoiceSampleService,
        ownership: Arc<dyn RecordingWorkOwnership>,
        work: Arc<dyn RecordingWorkQueries>,
        screener: Arc<dyn ClipScreener>,
        files: Arc<dyn AudioFileIdentityReader>,
    ) -> Self {
        Self {
            samples,
            admission: RecordingWorkAdmission::new(ownership, work),
            screener,
            files,
        }
    }

    pub async fn screen(
        &self,
        input: SelectVoiceSamplesInput,
    ) -> Result<ScreenedVoiceReview, ScreenVoiceSamplesError> {
        let lease = self
            .admission
            .admit(&input.recording_id)
            .await
            .map_err(admission_error)?;
        let service = self.clone();
        // Decoding that outlives its caller keeps the recording owned.
        finish_recording_work(lease, move |lease| async move {
            service.screen_owned(input, lease).await
        })
        .await
        .map_err(CapabilityError::new)?
    }

    async fn screen_owned(
        &self,
        input: SelectVoiceSamplesInput,
        lease: Arc<dyn RecordingWorkLease>,
    ) -> Result<ScreenedVoiceReview, ScreenVoiceSamplesError> {
        let unscreened = self.samples.select(input.clone()).await?;
        // Everything the records allow, including turns not yet chosen.
        let mut eligible: Vec<&str> = eligible_ids(&unscreened).collect();
        let detail = self
            .samples
            .library
            .detail(&input.recording_id)
            .await?
            .ok_or_else(changed)?;
        let track = detail
            .tracks
            .iter()
            .find(|track| track.id == input.track_id)
            .ok_or_else(changed)?;
        let mut turns = Vec::with_capacity(eligible.len());
        for id in eligible.drain(..) {
            let segment = detail
                .segments
                .iter()
                .find(|segment| segment.id == id)
                .ok_or_else(changed)?;
            let span = crate::reliable_local_bounds(segment, track).ok_or_else(changed)?;
            turns.push((span, id.to_string()));
        }
        turns.sort();
        let measured = spread(turns.len(), MAX_SCREENED_TURNS);
        let intervals: Vec<(i64, i64)> = measured.iter().map(|&index| turns[index].0).collect();

        let source = retained_identity(self.files.as_ref(), track)
            .await
            .ok_or_else(source_changed)?;
        lease
            .verify()
            .await
            .map_err(RecordingAdmissionError::from)
            .map_err(admission_error)?;
        let levels = self.screener.measure(track, &intervals).await?;
        if levels.len() != intervals.len() {
            return Err(CapabilityError::message("audio screening lost a clip").into());
        }
        if retained_identity(self.files.as_ref(), track).await.as_ref() != Some(&source) {
            return Err(source_changed());
        }
        lease
            .verify()
            .await
            .map_err(RecordingAdmissionError::from)
            .map_err(admission_error)?;

        let mut rejected: BTreeMap<&str, Option<AudioRejection>> = turns
            .iter()
            .map(|(_, id)| (id.as_str(), Some(AudioRejection::NotScreened)))
            .collect();
        for (&index, levels) in measured.iter().zip(&levels) {
            let ((start, end), id) = &turns[index];
            rejected.insert(id, screen_clip(end - start, levels.as_ref()));
        }
        let labeled = self
            .samples
            .labeled
            .batch_labeled_segments(&input.recording_id)
            .await?;
        let profiles = self.samples.speakers.profiles().await?;
        let examples = self.samples.speakers.examples(None).await?;
        let latest = self
            .samples
            .library
            .detail(&input.recording_id)
            .await?
            .ok_or_else(changed)?;
        // The records measured against must still be the ones reported.
        let person = profiles
            .iter()
            .find(|profile| profile.id == input.profile_id)
            .ok_or_else(changed)?;
        if revision(&latest, &examples, &input, &person.name)? != unscreened.review_revision {
            return Err(changed());
        }
        let mut review = select_records(&latest, &labeled, &profiles, &examples, input, &|id| {
            rejected.get(id).copied().flatten()
        })?;
        for limit in &mut review.limits {
            if *limit == VoiceSampleLimit::AudioNotScreened {
                *limit = VoiceSampleLimit::LevelScreeningOnly;
            }
        }
        Ok(ScreenedVoiceReview { review, source })
    }
}

/// Turns the records allow, whether chosen or passed over for the spread.
pub(super) fn eligible_ids(review: &VoiceSampleReview) -> impl Iterator<Item = &str> {
    let passed_over = review
        .skipped
        .iter()
        .filter(|(_, reason)| {
            matches!(reason, VoiceSkip::TooCloseToSample | VoiceSkip::SampleLimit)
        })
        .map(|(id, _)| id.as_str());
    review
        .samples
        .iter()
        .map(|sample| sample.segment_id.as_str())
        .chain(passed_over)
}

/// The file's identity, if it exists and matches what the library retained.
pub(super) async fn retained_identity(
    files: &dyn AudioFileIdentityReader,
    track: &AudioTrack,
) -> Option<AudioFileIdentity> {
    let identity = files.identify(Path::new(&track.path)).await.ok()?;
    let differs = track
        .size_bytes
        .is_some_and(|size| size != identity.size_bytes)
        || track
            .modified_unix_ms
            .is_some_and(|modified| modified != identity.modified_unix_ms)
        || track.provenance["content_sha256"]
            .as_str()
            .is_some_and(|hash| hash != identity.sha256);
    (!differs).then_some(identity)
}

/// Up to `limit` indices spread evenly over `count`, keeping both ends.
fn spread(count: usize, limit: usize) -> Vec<usize> {
    if count <= limit {
        return (0..count).collect();
    }
    (0..limit).map(|n| n * (count - 1) / (limit - 1)).collect()
}

fn changed() -> ScreenVoiceSamplesError {
    ScreenVoiceSamplesError::Conflict(
        "The recording changed while its audio was screened. Choose samples again".into(),
    )
}

fn source_changed() -> ScreenVoiceSamplesError {
    ScreenVoiceSamplesError::Conflict("The original audio source is missing or changed".into())
}

fn admission_error(error: RecordingAdmissionError) -> ScreenVoiceSamplesError {
    match error {
        RecordingAdmissionError::Persistence(error) => error.into(),
        error => ScreenVoiceSamplesError::Conflict(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::spread;

    #[test]
    fn screening_is_bounded_and_spread_over_every_turn() {
        assert_eq!(spread(3, 5), [0, 1, 2]);
        assert_eq!(spread(100, 4), [0, 33, 66, 99]);
        let many = spread(5000, 600);
        assert_eq!((many.len(), many[0], many[599]), (600, 0, 4999));
        assert!(many.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
