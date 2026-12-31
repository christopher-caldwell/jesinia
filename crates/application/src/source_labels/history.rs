//! The labels saved from one source, read from the retained corrections.
use super::*;
use async_trait::async_trait;
use jesinia_domain::{Correction, CorrectionBatch};

/// Turns that carry a batch label, whether or not they are still Current.
#[async_trait]
pub trait LabeledSegmentQueries: Send + Sync {
    async fn batch_labeled_segments(
        &self,
        recording_id: &str,
    ) -> Result<Vec<TranscriptSegment>, PersistenceError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceLabelBatchTarget {
    /// No name when the person is no longer saved.
    Person {
        name: Option<String>,
    },
    Group {
        label: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchTurnState {
    /// The batch label is still the turn's newest surviving edit.
    Labeled,
    /// A later edit sits on top of the label.
    ChangedSince,
    Undone,
    /// The turn left the Current transcript.
    NotCurrent,
}

#[derive(Debug, Clone)]
pub struct SourceLabelBatchTurn {
    pub segment_id: String,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub text: String,
    pub state: BatchTurnState,
}

#[derive(Debug, Clone)]
pub struct SourceLabelBatchSummary {
    pub batch_id: String,
    pub target: SourceLabelBatchTarget,
    pub created_at: String,
    /// How many turns the batch saved.
    pub size: usize,
    pub turns: Vec<SourceLabelBatchTurn>,
}

impl SourceLabelBatchSummary {
    pub fn count(&self, state: BatchTurnState) -> usize {
        self.turns.iter().filter(|turn| turn.state == state).count()
    }

    /// Only a batch that is still whole can be undone together.
    pub fn can_undo(&self) -> bool {
        self.turns.len() == self.size && self.count(BatchTurnState::Labeled) == self.size
    }
}

/// Every batch saved on this source, newest first.
pub(super) fn batches(
    detail: &RecordingDetail,
    labeled: &[TranscriptSegment],
    profiles: &[SpeakerProfile],
    track_id: &str,
) -> Vec<SourceLabelBatchSummary> {
    let mut members: Vec<(&CorrectionBatch, Vec<&Correction>)> = Vec::new();
    for correction in &detail.corrections {
        let Some(batch) = &correction.batch else {
            continue;
        };
        match members.iter_mut().find(|(known, _)| known.id == batch.id) {
            Some((_, corrections)) => corrections.push(correction),
            None => members.push((batch, vec![correction])),
        }
    }
    let mut summaries = Vec::new();
    // Corrections are in saved order.
    for (batch, saved) in members.into_iter().rev() {
        let mut turns: Vec<SourceLabelBatchTurn> = saved
            .iter()
            .filter_map(|correction| {
                let current = detail
                    .segments
                    .iter()
                    .find(|segment| segment.id == correction.segment_id);
                let segment = current.or_else(|| {
                    labeled
                        .iter()
                        .find(|segment| segment.id == correction.segment_id)
                })?;
                if segment.track_id.as_deref() != Some(track_id) {
                    return None;
                }
                let mut surviving =
                    corrections::surviving(&correction.segment_id, &detail.corrections);
                let state = if current.is_none() {
                    BatchTurnState::NotCurrent
                } else {
                    match surviving.position(|kept| kept.id == correction.id) {
                        Some(0) => BatchTurnState::Labeled,
                        Some(_) => BatchTurnState::ChangedSince,
                        None => BatchTurnState::Undone,
                    }
                };
                Some(SourceLabelBatchTurn {
                    segment_id: segment.id.clone(),
                    start_ms: segment.start_ms,
                    end_ms: segment.end_ms,
                    text: corrections::resolve(&segment.id, &detail.corrections)
                        .text
                        .unwrap_or_else(|| segment.text.clone()),
                    state,
                })
            })
            .collect();
        let Some(first) = saved.first().filter(|_| !turns.is_empty()) else {
            continue;
        };
        turns.sort_by(|a, b| (a.start_ms, &a.segment_id).cmp(&(b.start_ms, &b.segment_id)));
        let target = match &batch.group {
            Some(label) => SourceLabelBatchTarget::Group {
                label: label.clone(),
            },
            None => SourceLabelBatchTarget::Person {
                name: profiles
                    .iter()
                    .find(|profile| Some(&profile.id) == first.profile_id.as_ref())
                    .map(|profile| profile.name.clone()),
            },
        };
        summaries.push(SourceLabelBatchSummary {
            batch_id: batch.id.clone(),
            target,
            created_at: first.created_at.clone(),
            size: batch.size,
            turns,
        });
    }
    summaries
}

impl SourceLabelService {
    /// The saved labels of one source, if the retained records still match
    /// what is on screen.
    pub async fn batches(
        &self,
        recording_id: &str,
        track_id: &str,
        shown_evidence: &str,
    ) -> Result<Vec<SourceLabelBatchSummary>, ReviewSourceLabelUndoError> {
        let detail = self
            .shown_detail(recording_id, track_id, shown_evidence)
            .await?;
        let labeled = self.labeled.batch_labeled_segments(recording_id).await?;
        let profiles = self.speakers.profiles().await?;
        Ok(batches(&detail, &labeled, &profiles, track_id))
    }

    /// Review undoing one batch of the selected original source, against the
    /// records on screen.
    pub async fn review_undo_shown(
        &self,
        recording_id: &str,
        track_id: &str,
        batch_id: &str,
        shown_evidence: &str,
    ) -> Result<SourceLabelUndoReview, ReviewSourceLabelUndoError> {
        let detail = self
            .shown_detail(recording_id, track_id, shown_evidence)
            .await?;
        // Evidence is per source, so it says nothing about a batch elsewhere.
        let not_here = || ReviewSourceLabelUndoError::NotFound(batch_id.into());
        let track = detail
            .tracks
            .iter()
            .find(|track| track.id == track_id && track.recording_id == recording_id)
            .filter(|track| track.kind != TrackKind::Playback)
            .ok_or_else(not_here)?;
        let review = apply::undo_review(&detail, batch_id)?;
        let on_track = |turn: &LabeledTurn| {
            detail.segments.iter().any(|segment| {
                segment.id == turn.segment_id
                    && segment.recording_id == recording_id
                    && segment.track_id.as_ref() == Some(&track.id)
            })
        };
        if !review.batch.turns.iter().all(on_track) {
            return Err(not_here());
        }
        Ok(review)
    }

    async fn shown_detail(
        &self,
        recording_id: &str,
        track_id: &str,
        shown_evidence: &str,
    ) -> Result<RecordingDetail, ReviewSourceLabelUndoError> {
        let detail = self
            .library
            .detail(recording_id)
            .await?
            .ok_or_else(|| ReviewSourceLabelUndoError::NotFound(recording_id.into()))?;
        if source_evidence(&detail, track_id)? != shown_evidence {
            return Err(ReviewSourceLabelUndoError::Conflict(
                "This recording changed since it was shown. Reload it, then review again".into(),
            ));
        }
        Ok(detail)
    }
}
