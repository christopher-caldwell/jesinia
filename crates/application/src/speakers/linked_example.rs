//! One voice example resting on several turns, such as short turns of one person
//! taken together. It lasts only while every one of them stays that person's.
//! Which turns may be taken together is the caller's rule, not this write's.
use super::*;
use crate::audio_locations::AudioFileIdentityReader;
use jesinia_domain::corrections::{resolve, speaker_decision};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone)]
pub struct LinkedExample {
    /// Already extracted from `track`, over one interval holding every turn.
    pub example: VoiceExample,
    /// The source as it was when the audio was read.
    pub track: AudioTrack,
    /// Two or more turns and the decisions that named them.
    pub turns: Vec<ExampleSource>,
}

#[derive(Debug, Clone)]
pub enum LinkedSave {
    Saved(VoiceExample),
    /// This person already has this audio. That example keeps its own basis.
    AlreadyPresent(VoiceExample),
}

operation_error!(LinkedExampleError,sources{Persistence:PersistenceError=>"persistence"},values{InvalidInput=>"invalid_input",NotFound=>"not_found",Conflict=>"conflict"});

/// What must still hold when joined short turns are written.
pub(super) struct JoinGuard<'a> {
    pub members: &'a [join_teach::Member],
    pub files: &'a dyn AudioFileIdentityReader,
    /// The source file as it was before extraction.
    pub sha256: &'a str,
    pub cancel: &'a AtomicBool,
    /// Closed when nobody is waiting for the result.
    pub waiter: &'a tokio::sync::oneshot::Sender<()>,
}

#[async_trait]
pub(super) trait JoinedWriter: Send + Sync {
    async fn save_joined(
        &self,
        write: &LinkedExample,
        guard: &JoinGuard<'_>,
    ) -> Result<LinkedSave, LinkedExampleError>;
}

/// The checked write. An error leaves nothing saved.
#[async_trait]
pub trait LinkedExampleWriter: Send + Sync {
    async fn save_linked_example(
        &self,
        write: &LinkedExample,
    ) -> Result<LinkedSave, LinkedExampleError>;
}

fn changed() -> LinkedExampleError {
    LinkedExampleError::Conflict("A turn or its source changed. Review the turns again".into())
}

fn taken() -> LinkedExampleError {
    LinkedExampleError::Conflict("Another voice example already has this ID".into())
}

/// The same person, audio and voice model.
fn same_identity(saved: &VoiceExample, proposed: &VoiceExample) -> bool {
    saved.profile_id == proposed.profile_id
        && saved.recording_id == proposed.recording_id
        && saved.track_id == proposed.track_id
        && saved.start_ms == proposed.start_ms
        && saved.end_ms == proposed.end_ms
        && saved.model == proposed.model
        && saved.revision == proposed.revision
}

/// The whole grouping rule and the audio file, rechecked under the writer.
async fn check_join(
    detail: &RecordingDetail,
    examples: &[VoiceExample],
    write: &LinkedExample,
    guard: &JoinGuard<'_>,
) -> Result<(), LinkedExampleError> {
    let example = &write.example;
    let interval =
        join_teach::joined_interval(detail, guard.members, &example.profile_id, examples)
            .map_err(|skip| LinkedExampleError::Conflict(skip.explanation().into()))?;
    let file = enrollment::source_file(guard.files, &write.track)
        .await
        .map_err(|error| LinkedExampleError::Conflict(error.to_string()))?;
    if interval != (example.start_ms, example.end_ms) || file.sha256 != guard.sha256 {
        return Err(changed());
    }
    if guard.cancel.load(Ordering::SeqCst) || guard.waiter.is_closed() {
        return Err(LinkedExampleError::Conflict(
            "Stopped before the voice example was saved".into(),
        ));
    }
    Ok(())
}

fn check_shape(write: &LinkedExample) -> Result<(), LinkedExampleError> {
    let invalid = |reason: &str| Err(LinkedExampleError::InvalidInput(reason.into()));
    let example = &write.example;
    let distinct: std::collections::BTreeSet<_> =
        write.turns.iter().map(|turn| &turn.segment_id).collect();
    if write.turns.len() < 2 || distinct.len() != write.turns.len() {
        return invalid("Link at least two different turns");
    }
    if example.start_ms < 0
        || !example
            .end_ms
            .checked_sub(example.start_ms)
            .is_some_and(|length| (3_000..=30_000).contains(&length))
    {
        return invalid("A voice example lasts 3–30 seconds");
    }
    if example.verified_at.is_empty()
        || recognition::cosine(&example.vector, &example.vector).is_none()
    {
        return invalid("The voice example is incomplete");
    }
    Ok(())
}

/// Every turn still holds the decision it was given and lies in the example.
fn check_turns(detail: &RecordingDetail, write: &LinkedExample) -> Result<(), LinkedExampleError> {
    let example = &write.example;
    for turn in &write.turns {
        let segment = detail
            .segments
            .iter()
            .find(|segment| segment.id == turn.segment_id)
            .ok_or_else(changed)?;
        let attributed = resolve(&segment.id, &detail.corrections).speaker
            == Some(SpeakerOverride::Profile(example.profile_id.clone()));
        let decided = speaker_decision(&segment.id, &detail.corrections)
            .is_some_and(|decision| decision.id == turn.decision_id);
        let inside = segment.track_id.as_ref() == Some(&example.track_id)
            && crate::reliable_local_bounds(segment, &write.track)
                .is_some_and(|(start, end)| start >= example.start_ms && end <= example.end_ms);
        if !(attributed && decided && inside) {
            return Err(changed());
        }
    }
    Ok(())
}

#[async_trait]
impl<E> LinkedExampleWriter for E
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    async fn save_linked_example(
        &self,
        write: &LinkedExample,
    ) -> Result<LinkedSave, LinkedExampleError> {
        write_linked(self, write, None).await
    }
}

#[async_trait]
impl<E> JoinedWriter for E
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    async fn save_joined(
        &self,
        write: &LinkedExample,
        guard: &JoinGuard<'_>,
    ) -> Result<LinkedSave, LinkedExampleError> {
        write_linked(self, write, Some(guard)).await
    }
}

async fn write_linked<E>(
    store: &E,
    write: &LinkedExample,
    guard: Option<&JoinGuard<'_>>,
) -> Result<LinkedSave, LinkedExampleError>
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    check_shape(write)?;
    let LinkedExample {
        example,
        track,
        turns,
    } = write;
    let mut unit = store.begin_enrollment().await?;
    let current = store
        .held_track(&mut unit, &example.recording_id, &example.track_id)
        .await?;
    if current.as_ref() != Some(track)
        || track.id != example.track_id
        || track.recording_id != example.recording_id
        || !track.available
        || track.path.is_empty()
        || track.intentional_removal_plan_id().is_some()
        || track.kind == TrackKind::Playback
        || format!("{:?}", track.kind).to_lowercase() != example.capture_domain
    {
        return Err(changed());
    }
    if !store
        .held_profiles(&mut unit)
        .await?
        .iter()
        .any(|profile| profile.id == example.profile_id)
    {
        return Err(LinkedExampleError::NotFound(example.profile_id.clone()));
    }
    if track
        .duration_ms
        .is_some_and(|duration| example.end_ms > duration)
    {
        return Err(LinkedExampleError::Conflict(
            "The voice example runs past the end of its source".into(),
        ));
    }
    let detail = store
        .held_detail(&mut unit, &example.recording_id)
        .await?
        .ok_or_else(changed)?;
    check_turns(&detail, write)?;
    let examples = store.held_examples(&mut unit).await?;
    if let Some(guard) = guard {
        check_join(&detail, &examples, write, guard).await?;
    }
    // An ID that names other evidence is never treated as this example.
    if examples
        .iter()
        .any(|saved| saved.id == example.id && !same_identity(saved, example))
    {
        return Err(taken());
    }
    let mut same_audio = examples.iter().filter(|saved| {
        saved.recording_id == example.recording_id
            && saved.track_id == example.track_id
            && saved.start_ms < example.end_ms
            && saved.end_ms > example.start_ms
    });
    if same_audio
        .clone()
        .any(|saved| saved.profile_id != example.profile_id)
    {
        return Err(LinkedExampleError::Conflict(
            "This audio is already a verified example of someone else".into(),
        ));
    }
    if let Some(saved) = same_audio.find(|saved| same_identity(saved, example)) {
        return Ok(LinkedSave::AlreadyPresent(saved.clone()));
    }
    let saved = store
        .insert_recording_example(&mut unit, example, turns)
        .await?;
    if !saved.inserted {
        return Err(taken());
    }
    unit.commit().await?;
    Ok(LinkedSave::Saved(saved.example))
}
