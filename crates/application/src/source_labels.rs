//! Labeling one source of one recording: a read-only preview, then a confirmed
//! apply and batch undo. No voice example is read or created.
use crate::speakers::{
    EnrollmentTransactions, RecordingEnrollmentStore, ReviewedCorrectionStore, SpeakerQueries,
};
use crate::{LibraryQueries, PersistenceError, RecordingDetail};
use jesinia_domain::source_labels::{
    SkipReason, SourceLabelSelection, SourceLabelTarget, SourceTurn, TimeException, select_turns,
};
use jesinia_domain::{
    SpeakerProfile, TrackKind, TranscriptSegment, ValidationError, corrections, reconciliation,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

mod apply;
mod history;
pub use apply::*;
pub use history::*;

/// The turns the reviewer chose to label. There is no default scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceLabelScope {
    WholeSource,
    Turns(BTreeSet<String>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewSourceLabelInput {
    pub recording_id: String,
    pub track_id: String,
    pub target: SourceLabelTarget,
    pub scope: SourceLabelScope,
    /// Meeting-clock intervals to leave alone.
    pub exceptions: Vec<TimeException>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceLabelPreview {
    /// Binds the request and the evidence behind this result, for a later apply.
    pub review_revision: String,
    /// The reviewed request, with exceptions sorted and deduplicated.
    pub request: PreviewSourceLabelInput,
    pub speaker_run_id: Option<String>,
    /// False when detected voices may be missing from part of the source.
    pub full_source_analysis: bool,
    pub selection: SourceLabelSelection,
    pub skipped_counts: BTreeMap<SkipReason, usize>,
}

operation_error!(PreviewSourceLabelError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found",Conflict=>"conflict"});

#[derive(Clone)]
pub struct SourceLabelService {
    library: Arc<dyn LibraryQueries>,
    speakers: Arc<dyn SpeakerQueries>,
    writer: Arc<dyn apply::SourceLabelWriter>,
    labeled: Arc<dyn LabeledSegmentQueries>,
}

impl SourceLabelService {
    pub fn new<E>(
        library: Arc<dyn LibraryQueries>,
        speakers: Arc<dyn SpeakerQueries>,
        writer: Arc<E>,
    ) -> Self
    where
        E: EnrollmentTransactions
            + RecordingEnrollmentStore<E::Unit>
            + ReviewedCorrectionStore<E::Unit>
            + LabeledSegmentQueries
            + 'static,
    {
        Self {
            library,
            speakers,
            labeled: writer.clone(),
            writer,
        }
    }

    pub async fn preview(
        &self,
        input: PreviewSourceLabelInput,
    ) -> Result<SourceLabelPreview, PreviewSourceLabelError> {
        let detail = self
            .library
            .detail(&input.recording_id)
            .await?
            .ok_or_else(|| PreviewSourceLabelError::NotFound(input.recording_id.clone()))?;
        let profiles = self.speakers.profiles().await?;
        preview_records(&detail, &profiles, input)
    }

    /// Preview only if the retained records still match what the reviewer is
    /// looking at, as identified by [`source_evidence`].
    pub async fn preview_shown(
        &self,
        input: PreviewSourceLabelInput,
        shown_evidence: &str,
    ) -> Result<SourceLabelPreview, PreviewSourceLabelError> {
        let detail = self
            .library
            .detail(&input.recording_id)
            .await?
            .ok_or_else(|| PreviewSourceLabelError::NotFound(input.recording_id.clone()))?;
        if source_evidence(&detail, &input.track_id)? != shown_evidence {
            return Err(PreviewSourceLabelError::Conflict(
                "This recording changed since it was shown. Reload it, check the turns, then preview again"
                    .into(),
            ));
        }
        let profiles = self.speakers.profiles().await?;
        preview_records(&detail, &profiles, input)
    }

    /// Save a previewed person label. The preview is repeated on the writer.
    pub async fn apply(
        &self,
        input: ApplySourceLabelInput,
    ) -> Result<SourceLabelBatch, ApplySourceLabelError> {
        if !input.confirmed {
            return Err(ApplySourceLabelError::ConfirmationRequired(
                "Confirm the previewed turns before labeling them".into(),
            ));
        }
        self.writer.apply_checked(input).await
    }

    pub async fn review_undo(
        &self,
        recording_id: &str,
        batch_id: &str,
    ) -> Result<SourceLabelUndoReview, ReviewSourceLabelUndoError> {
        let detail = self
            .library
            .detail(recording_id)
            .await?
            .ok_or_else(|| ReviewSourceLabelUndoError::NotFound(recording_id.into()))?;
        apply::undo_review(&detail, batch_id)
    }

    pub async fn undo(
        &self,
        input: UndoSourceLabelInput,
    ) -> Result<SourceLabelBatch, UndoSourceLabelError> {
        if !input.confirmed {
            return Err(UndoSourceLabelError::ConfirmationRequired(
                "Confirm the turns before undoing their label".into(),
            ));
        }
        self.writer.undo_checked(input).await
    }
}

/// The preview of records already read, so a writer can repeat it exactly.
fn preview_records(
    detail: &RecordingDetail,
    profiles: &[SpeakerProfile],
    mut input: PreviewSourceLabelInput,
) -> Result<SourceLabelPreview, PreviewSourceLabelError> {
    input.exceptions.sort();
    input.exceptions.dedup();
    if let SourceLabelTarget::Person { profile_id, .. } = &input.target
        && !profiles.iter().any(|profile| &profile.id == profile_id)
    {
        return Err(PreviewSourceLabelError::NotFound(profile_id.clone()));
    }
    let track = detail
        .tracks
        .iter()
        .find(|track| track.id == input.track_id && track.recording_id == input.recording_id)
        .ok_or_else(|| PreviewSourceLabelError::NotFound(input.track_id.clone()))?;
    if track.kind == TrackKind::Playback {
        return Err(ValidationError("choose an original audio source".into()).into());
    }
    let source: Vec<TranscriptSegment> = detail
        .segments
        .iter()
        .filter(|segment| {
            segment.recording_id == input.recording_id
                && segment.track_id.as_ref() == Some(&track.id)
        })
        .cloned()
        .collect();
    let scoped: Vec<TranscriptSegment> = match &input.scope {
        SourceLabelScope::WholeSource => source.clone(),
        SourceLabelScope::Turns(ids) => {
            if ids.is_empty() {
                return Err(ValidationError("choose at least one turn".into()).into());
            }
            if ids.iter().any(|id| !source.iter().any(|s| &s.id == id)) {
                return Err(PreviewSourceLabelError::Conflict(
                    "A chosen turn is not in the current transcript of this source".into(),
                ));
            }
            source
                .iter()
                .filter(|segment| ids.contains(&segment.id))
                .cloned()
                .collect()
        }
    };
    let run = crate::current_speaker_runs(detail, None).remove(&track.id);
    let intervals = match &run {
        Some(run) => run.teaching_intervals(track),
        None => Some(&[][..]),
    };
    let detected = reconciliation::reconcile(&scoped, intervals.unwrap_or_default());
    let turns: Vec<SourceTurn> = scoped
        .iter()
        .zip(detected)
        .map(|(segment, evidence)| SourceTurn {
            segment_id: segment.id.clone(),
            span: crate::reliable_local_bounds(segment, track)
                .and(segment.start_ms.zip(segment.end_ms)),
            voices: intervals.map(|_| evidence.anonymous_speakers.into_iter().collect()),
            overlapping: evidence.overlapping_speech,
            speaker: corrections::resolve(&segment.id, &detail.corrections).speaker,
        })
        .collect();
    let selection = select_turns(&turns, &input.target, &input.exceptions)?;
    let mut skipped_counts = BTreeMap::new();
    for skipped in &selection.skipped {
        *skipped_counts.entry(skipped.reason).or_default() += 1;
    }
    Ok(SourceLabelPreview {
        review_revision: revision(detail, track, &source, &input)?,
        speaker_run_id: run.as_ref().map(|run| run.run.id.clone()),
        full_source_analysis: run.is_some_and(|run| run.full),
        request: input,
        selection,
        skipped_counts,
    })
}

/// Identifies the records of one source that a reviewer reads before labeling:
/// its audio, Current turns, speaker detection and corrections. Order of turns
/// and runs does not matter.
pub fn source_evidence(
    detail: &RecordingDetail,
    track_id: &str,
) -> Result<String, PersistenceError> {
    use sha2::{Digest, Sha256};

    let track = detail.tracks.iter().find(|track| track.id == track_id);
    let mut source: Vec<_> = detail
        .segments
        .iter()
        .filter(|segment| segment.track_id.as_deref() == Some(track_id))
        .collect();
    source.sort_by(|a, b| a.id.cmp(&b.id));
    let mut runs: Vec<_> = detail
        .runs
        .iter()
        .filter(|run| run.kind == "diarization")
        .collect();
    runs.sort_by(|a, b| a.id.cmp(&b.id));
    let history: Vec<_> = detail
        .corrections
        .iter()
        .filter(|correction| source.iter().any(|s| s.id == correction.segment_id))
        .collect();
    let evidence = serde_json::to_vec(&(
        "source-label-shown-v1",
        detail.transcript_revision,
        track,
        source,
        runs,
        history,
    ))
    .map_err(PersistenceError::new)?;
    Ok(format!("{:x}", Sha256::digest(evidence)))
}

/// Covers every Current turn of the source, including those out of scope.
fn revision(
    detail: &RecordingDetail,
    track: &jesinia_domain::AudioTrack,
    source: &[TranscriptSegment],
    input: &PreviewSourceLabelInput,
) -> Result<String, PersistenceError> {
    use sha2::{Digest, Sha256};

    let runs: Vec<_> = detail
        .runs
        .iter()
        .filter(|run| run.kind == "diarization")
        .collect();
    let history: Vec<_> = detail
        .corrections
        .iter()
        .filter(|correction| source.iter().any(|s| s.id == correction.segment_id))
        .collect();
    let evidence = serde_json::to_vec(&(
        "source-label-preview-v1",
        input,
        detail.transcript_revision,
        track,
        source,
        runs,
        history,
    ))
    .map_err(PersistenceError::new)?;
    Ok(format!("{:x}", Sha256::digest(evidence)))
}

#[cfg(test)]
mod tests;
