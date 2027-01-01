//! Applying a reviewed person or group label and undoing it, each checked and saved by
//! one writer. No voice example is read or created.
use super::*;
use crate::speakers::{
    EnrollmentTransactions, EnrollmentUnit, RecordingEnrollmentStore, ReviewedCorrectionStore,
};
use crate::{new_id, now};
use async_trait::async_trait;
use jesinia_domain::{Correction, CorrectionBatch};

#[derive(Debug, Clone)]
pub struct ApplySourceLabelInput {
    /// The request exactly as it was previewed.
    pub request: PreviewSourceLabelInput,
    pub review_revision: String,
    pub confirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabeledTurn {
    pub segment_id: String,
    pub correction_id: String,
}

/// The corrections one reviewed label saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLabelBatch {
    pub recording_id: String,
    pub batch_id: String,
    pub turns: Vec<LabeledTurn>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceLabelUndoReview {
    pub review_revision: String,
    pub batch: SourceLabelBatch,
}

#[derive(Debug, Clone)]
pub struct UndoSourceLabelInput {
    pub recording_id: String,
    pub batch_id: String,
    pub review_revision: String,
    pub confirmed: bool,
}

operation_error!(ApplySourceLabelError,sources{Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found",Conflict=>"conflict",ConfirmationRequired=>"confirmation_required"});
operation_error!(ReviewSourceLabelUndoError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found",Conflict=>"conflict"});
operation_error!(UndoSourceLabelError,sources{Persistence:PersistenceError=>"persistence",Review:ReviewSourceLabelUndoError=>"nested"},values{Conflict=>"conflict",ConfirmationRequired=>"confirmation_required"});

/// The checked writes, erased so the service is not generic over its unit.
#[async_trait]
pub(super) trait SourceLabelWriter: Send + Sync {
    async fn apply_checked(
        &self,
        input: ApplySourceLabelInput,
    ) -> Result<SourceLabelBatch, ApplySourceLabelError>;

    async fn undo_checked(
        &self,
        input: UndoSourceLabelInput,
    ) -> Result<SourceLabelBatch, UndoSourceLabelError>;
}

#[async_trait]
impl<E> SourceLabelWriter for E
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>,
{
    async fn apply_checked(
        &self,
        input: ApplySourceLabelInput,
    ) -> Result<SourceLabelBatch, ApplySourceLabelError> {
        // Returning before commit drops the unit, which saves nothing.
        let mut unit = self.begin_enrollment().await?;
        let recording_id = input.request.recording_id.clone();
        let detail = self
            .held_detail(&mut unit, &recording_id)
            .await?
            .ok_or_else(|| ApplySourceLabelError::NotFound(recording_id.clone()))?;
        let profiles = self.held_profiles(&mut unit).await?;
        let (action, profile_id, group) = match input.request.target.clone() {
            SourceLabelTarget::Person { profile_id, .. } => ("assign", Some(profile_id), None),
            SourceLabelTarget::Group { label } => ("group", None, Some(label)),
        };
        let preview = preview_records(&detail, &profiles, input.request).map_err(apply_error)?;
        if preview.review_revision != input.review_revision {
            return Err(ApplySourceLabelError::Conflict(
                "The source label preview changed. Preview and review it again".into(),
            ));
        }
        let proposed = preview.selection.proposed;
        if proposed.is_empty() {
            return Err(ValidationError("no turn can take this label".into()).into());
        }
        let membership = CorrectionBatch {
            id: new_id(),
            size: proposed.len(),
            group,
        };
        let created_at = now();
        let mut turns = Vec::with_capacity(proposed.len());
        for turn in proposed {
            let correction = Correction {
                id: new_id(),
                segment_id: turn.segment_id.clone(),
                profile_id: profile_id.clone(),
                // Corrections carry the effective text, which search reads.
                replacement_text: corrections::resolve(&turn.segment_id, &detail.corrections).text,
                action: action.into(),
                created_at: created_at.clone(),
                batch: Some(membership.clone()),
            };
            let history = history_len(&detail, &turn.segment_id);
            let attributed = corrections::profile_after(&detail.corrections, &correction);
            if !self
                .insert_held_correction(&mut unit, &correction, history, attributed.as_deref())
                .await?
            {
                return Err(ApplySourceLabelError::Conflict(
                    "Correction history changed. Preview and review it again".into(),
                ));
            }
            turns.push(LabeledTurn {
                segment_id: turn.segment_id,
                correction_id: correction.id,
            });
        }
        unit.commit().await?;
        Ok(SourceLabelBatch {
            recording_id,
            batch_id: membership.id,
            turns,
        })
    }

    async fn undo_checked(
        &self,
        input: UndoSourceLabelInput,
    ) -> Result<SourceLabelBatch, UndoSourceLabelError> {
        let mut unit = self.begin_enrollment().await?;
        let detail = self
            .held_detail(&mut unit, &input.recording_id)
            .await?
            .ok_or_else(|| ReviewSourceLabelUndoError::NotFound(input.recording_id.clone()))?;
        let review = undo_review(&detail, &input.batch_id)?;
        if review.review_revision != input.review_revision {
            return Err(UndoSourceLabelError::Conflict(
                "The labeled turns changed. Review the undo again".into(),
            ));
        }
        for turn in &review.batch.turns {
            let mut surviving = corrections::surviving(&turn.segment_id, &detail.corrections);
            let prior = surviving.nth(1);
            let correction = Correction {
                id: new_id(),
                segment_id: turn.segment_id.clone(),
                profile_id: prior.and_then(|c| c.profile_id.clone()),
                replacement_text: prior.and_then(|c| c.replacement_text.clone()),
                action: "undo".into(),
                created_at: now(),
                batch: None,
            };
            let history = history_len(&detail, &turn.segment_id);
            let attributed = corrections::profile_after(&detail.corrections, &correction);
            if !self
                .insert_held_correction(&mut unit, &correction, history, attributed.as_deref())
                .await?
            {
                return Err(UndoSourceLabelError::Conflict(
                    "Correction history changed. Review the undo again".into(),
                ));
            }
        }
        unit.commit().await?;
        Ok(review.batch)
    }
}

fn apply_error(error: PreviewSourceLabelError) -> ApplySourceLabelError {
    match error {
        PreviewSourceLabelError::Persistence(error) => error.into(),
        PreviewSourceLabelError::Invalid(error) => error.into(),
        PreviewSourceLabelError::NotFound(message) => ApplySourceLabelError::NotFound(message),
        PreviewSourceLabelError::Conflict(message) => ApplySourceLabelError::Conflict(message),
    }
}

fn history_len(detail: &RecordingDetail, segment_id: &str) -> usize {
    detail
        .corrections
        .iter()
        .filter(|correction| correction.segment_id == segment_id)
        .count()
}

/// A batch can be undone only whole: every correction it saved is still on a
/// Current turn and is that turn's newest surviving edit.
pub(super) fn undo_review(
    detail: &RecordingDetail,
    batch_id: &str,
) -> Result<SourceLabelUndoReview, ReviewSourceLabelUndoError> {
    use sha2::{Digest, Sha256};

    let members: Vec<(&Correction, &CorrectionBatch)> = detail
        .corrections
        .iter()
        .filter_map(|correction| Some((correction, correction.batch.as_ref()?)))
        .filter(|(_, batch)| batch.id == batch_id)
        .collect();
    if members.is_empty() {
        return Err(ReviewSourceLabelUndoError::NotFound(batch_id.into()));
    }
    let mut turns = Vec::with_capacity(members.len());
    let mut evidence = Vec::with_capacity(members.len());
    for (correction, batch) in &members {
        let segment = detail
            .segments
            .iter()
            .find(|segment| segment.id == correction.segment_id);
        let newest = corrections::surviving(&correction.segment_id, &detail.corrections).next();
        let (Some(segment), true) = (
            segment,
            batch.size == members.len() && newest.is_some_and(|c| c.id == correction.id),
        ) else {
            return Err(ReviewSourceLabelUndoError::Conflict(
                "Some labeled turns were edited, undone or replaced. Undo those turns individually"
                    .into(),
            ));
        };
        let history: Vec<_> = detail
            .corrections
            .iter()
            .filter(|c| c.segment_id == correction.segment_id)
            .collect();
        evidence.push((segment, history));
        turns.push(LabeledTurn {
            segment_id: correction.segment_id.clone(),
            correction_id: correction.id.clone(),
        });
    }
    let bytes = serde_json::to_vec(&(
        "source-label-undo-v1",
        &detail.recording.id,
        batch_id,
        detail.transcript_revision,
        evidence,
    ))
    .map_err(PersistenceError::new)?;
    Ok(SourceLabelUndoReview {
        review_revision: format!("{:x}", Sha256::digest(bytes)),
        batch: SourceLabelBatch {
            recording_id: detail.recording.id.clone(),
            batch_id: batch_id.into(),
            turns,
        },
    })
}
