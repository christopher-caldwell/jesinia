//! Suggestion decisions checked and saved by one writer.
use super::*;
use jesinia_domain::corrections::profile_after;

/// What every reviewed decision reads and appends on its exclusive unit.
#[async_trait]
pub trait ReviewedCorrectionStore<U: EnrollmentUnit>: Send + Sync {
    async fn held_profiles(&self, unit: &mut U) -> Result<Vec<SpeakerProfile>, PersistenceError>;

    /// False when the segment has a different number of corrections. Retires
    /// examples taught from this turn for anyone but `attributed`.
    async fn insert_held_correction(
        &self,
        unit: &mut U,
        correction: &Correction,
        expected_revision: usize,
        attributed: Option<&str>,
    ) -> Result<bool, PersistenceError>;
}

/// Suggestion records read and appended through the same exclusive unit that
/// guards enrollment, so a decision cannot rest on records another writer is
/// changing.
#[async_trait]
pub trait SuggestionDecisionStore<U: EnrollmentUnit>: ReviewedCorrectionStore<U> {
    async fn held_suggestion(
        &self,
        unit: &mut U,
        id: &str,
    ) -> Result<Option<SpeakerSuggestion>, PersistenceError>;

    /// False when the suggestion has a different number of decisions.
    async fn insert_resolution(
        &self,
        unit: &mut U,
        resolution: &SuggestionResolution,
        expected_revision: usize,
    ) -> Result<bool, PersistenceError>;
}

/// The checked write, erased so the service is not generic over its unit.
#[async_trait]
pub(super) trait SuggestionWriter: Send + Sync {
    async fn resolve_checked(
        &self,
        input: ResolveSuggestionInput,
    ) -> Result<SuggestionResolution, ResolveSuggestionError>;
}

#[async_trait]
impl<E> SuggestionWriter for E
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + SuggestionDecisionStore<E::Unit>,
{
    async fn resolve_checked(
        &self,
        input: ResolveSuggestionInput,
    ) -> Result<SuggestionResolution, ResolveSuggestionError> {
        let mut unit = self.begin_enrollment().await?;
        let suggestion = self
            .held_suggestion(&mut unit, &input.id)
            .await?
            .ok_or_else(|| ResolveSuggestionError::NotFound(input.id.clone()))?;
        let detail = self
            .held_detail(&mut unit, &suggestion.recording_id)
            .await?
            .ok_or_else(|| ResolveSuggestionError::NotFound(suggestion.recording_id.clone()))?;
        let profiles = self.held_profiles(&mut unit).await?;
        let decision = decide(input, &suggestion, &detail, &profiles)?;
        // Returning before commit drops the unit, which saves neither record.
        let changed = || {
            ResolveSuggestionError::Conflict(
                "suggestion or correction changed; inspect before resolving again".into(),
            )
        };
        if !self
            .insert_resolution(
                &mut unit,
                &decision.resolution,
                suggestion.resolutions.len(),
            )
            .await?
        {
            return Err(changed());
        }
        if let Some((correction, expected)) = &decision.correction {
            let attributed = profile_after(&detail.corrections, correction);
            if !self
                .insert_held_correction(&mut unit, correction, *expected, attributed.as_deref())
                .await?
            {
                return Err(changed());
            }
        }
        unit.commit().await?;
        Ok(decision.resolution)
    }
}

struct Decision {
    resolution: SuggestionResolution,
    /// The correction and the history length it was decided against.
    correction: Option<(Correction, usize)>,
}

/// Whether retained records still support the reviewed action.
fn decide(
    input: ResolveSuggestionInput,
    suggestion: &SpeakerSuggestion,
    detail: &RecordingDetail,
    profiles: &[SpeakerProfile],
) -> Result<Decision, ResolveSuggestionError> {
    if suggestion_review_revision(suggestion, detail)? != input.review_revision {
        return Err(ResolveSuggestionError::Conflict(
            "Comparison evidence changed. Reopen the comparison and review it again".into(),
        ));
    }
    let latest = suggestion.resolutions.last();
    if input.action != "undo" && latest.is_some_and(|r| r.action != "undo") {
        return Err(ResolveSuggestionError::Conflict(
            "suggestion is resolved; undo that decision before replacing it".into(),
        ));
    }
    if input.action == "undo" && latest.is_none_or(|r| r.action == "undo") {
        return Err(ResolveSuggestionError::Conflict(
            "no active suggestion decision to undo".into(),
        ));
    }
    let profile = if input.action == "accept" {
        Some(
            suggestion
                .decision
                .suggested_profile
                .clone()
                .ok_or_else(|| {
                    ValidationError("Unknown has no predicted identity to accept".into())
                })?,
        )
    } else if input.action == "replace" {
        Some(input.profile_id.clone().ok_or_else(|| {
            ValidationError("replacement needs an explicitly chosen profile".into())
        })?)
    } else {
        None
    };
    if let Some(id) = &profile
        && !profiles.iter().any(|p| p.id == *id)
    {
        return Err(ResolveSuggestionError::NotFound(id.clone()));
    }
    let mut correction = None;
    if let Some(profile_id) = &profile {
        let segment_id = input.segment_id.as_ref().ok_or_else(|| {
            ValidationError("acceptance requires an explicitly chosen transcript segment".into())
        })?;
        let segment = detail
            .segments
            .iter()
            .find(|segment| &segment.id == segment_id)
            .ok_or_else(|| {
                ResolveSuggestionError::Conflict("The selected segment is no longer Current".into())
            })?;
        if !suggestion_can_assign(segment, detail, suggestion) {
            return Err(ValidationError(
                "Choose a covered Current segment without an existing speaker decision".into(),
            )
            .into());
        }
        let history: Vec<_> = detail
            .corrections
            .iter()
            .filter(|correction| &correction.segment_id == segment_id)
            .collect();
        correction = Some((
            Correction {
                id: new_id(),
                segment_id: segment_id.clone(),
                profile_id: Some(profile_id.clone()),
                replacement_text: history.last().and_then(|c| c.replacement_text.clone()),
                action: "assign".into(),
                created_at: now(),
                batch: None,
            },
            history.len(),
        ));
    }
    if input.action == "undo" {
        let latest = latest.expect("validated latest resolution");
        if let (Some(correction_id), Some(segment_id)) = (&latest.correction_id, &latest.segment_id)
        {
            if !detail.segments.iter().any(|segment| {
                &segment.id == segment_id && covered_by_suggestion(segment, detail, suggestion)
            }) {
                return Err(ResolveSuggestionError::Conflict(
                    "The comparison segment is no longer covered in Current".into(),
                ));
            }
            // Newest surviving edits first. Later edits that were undone no
            // longer cover the suggestion's correction. If the user already
            // undid that correction, only the decision is left to undo.
            let survives = jesinia_domain::corrections::surviving(segment_id, &detail.corrections)
                .any(|c| &c.id == correction_id);
            let history_len = detail
                .corrections
                .iter()
                .filter(|correction| &correction.segment_id == segment_id)
                .count();
            let mut active =
                jesinia_domain::corrections::surviving(segment_id, &detail.corrections);
            let newest = active.next().map(|c| &c.id);
            if survives && newest != Some(correction_id) {
                return Err(ResolveSuggestionError::Conflict(
                    "newer transcript corrections exist; inspect and undo those first".into(),
                ));
            }
            let prior = active.next();
            correction = survives.then(|| {
                (
                    Correction {
                        id: new_id(),
                        segment_id: segment_id.clone(),
                        profile_id: prior.and_then(|c| c.profile_id.clone()),
                        replacement_text: prior.and_then(|c| c.replacement_text.clone()),
                        action: "undo".into(),
                        created_at: now(),
                        batch: None,
                    },
                    history_len,
                )
            });
        }
    }
    let resolution = SuggestionResolution {
        id: new_id(),
        suggestion_id: input.id,
        action: input.action,
        profile_id: profile,
        segment_id: correction.as_ref().map(|(c, _)| c.segment_id.clone()),
        correction_id: correction.as_ref().map(|(c, _)| c.id.clone()),
        created_at: now(),
    };
    Ok(Decision {
        resolution,
        correction,
    })
}
