//! Execute one claimed single-turn or selected-group speaker decision.
//!
//! The review identity is rechecked before extraction and again on the writer
//! transaction that saves every assignment, eligible linked voice example and
//! queue completion together. Embedding runs outside every database transaction,
//! and a recording work lease keeps content removal away for the whole attempt.
use super::assign_teach::assign_held;
use super::eligibility::SelectedGroupClip;
use super::rematch_review::queued_candidate_is_current_held;
use super::*;
use crate::audio_locations::{AudioFileIdentity, AudioFileIdentityReader, AudioFileWitness};
use crate::processing::{EmbeddingOutput, EmbeddingRequest, VoiceEmbeddings};
use crate::recording_work::{
    RecordingAdmissionError, RecordingWorkAdmission, RecordingWorkLease, RecordingWorkOwnership,
};
use jesinia_domain::recognition::embedding_identity;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecuteSpeakerDecisionInput {
    pub decision_id: String,
    pub claim_token: String,
}

/// What one execution attempt left behind.
#[derive(Debug, Clone)]
pub enum SpeakerDecisionExecution {
    Applied {
        correction_id: String,
        example: Box<VoiceExampleSummary>,
        already_present: bool,
    },
    /// A direct Unknown or suggestion rejection saved its correction without
    /// teaching a voice example.
    AppliedWithoutTeaching {
        correction_id: String,
    },
    /// A selected group saved all corrections and eligible examples together.
    AppliedGroup {
        correction_ids: Vec<String>,
        examples: Vec<VoiceExampleSummary>,
    },
    Skipped {
        reason: String,
    },
    Conflict {
        reason: String,
    },
    Failed {
        reason: String,
    },
    Cancelled,
    ClaimLost,
    AlreadySettled,
}

#[derive(Debug, thiserror::Error)]
pub enum ExecuteSpeakerDecisionError {
    #[error(transparent)]
    Persistence(#[from] PersistenceError),
    #[error("speaker decision not found")]
    NotFound,
    #[error("only one claimed single-turn speaker decision can run here")]
    UnsupportedDecision,
}

enum PlannedDecision {
    Teach {
        segment_id: String,
        profile_id: String,
        candidate: Option<QueuedRematchCandidate>,
    },
    TeachGroup {
        profile_id: String,
        segment_ids: Vec<String>,
    },
    Direct {
        segment_id: String,
        action: &'static str,
        candidate: Option<QueuedRematchCandidate>,
    },
}

enum LeaseHold {
    Held(Arc<dyn RecordingWorkLease>),
    Unavailable(SpeakerDecisionSettlement),
}

struct ReadyVoiceModel {
    model_id: String,
    revision: String,
    space: &'static str,
    space_revision: String,
}

enum PreflightStop {
    ClaimLost,
    Cancelled,
    AlreadySettled,
    NotFound,
    StaleTarget,
}

const EXTRACTION_FAILED: &str = "Voice teaching didn't finish. Retry this decision.";

/// Executes one already claimed speaker decision at a time.
pub struct SpeakerDecisionExecutor<E> {
    store: Arc<E>,
    queries: Arc<dyn SpeakerQueries>,
    library: Arc<dyn LibraryQueries>,
    models: Arc<dyn LocalModels>,
    engine: Arc<dyn VoiceEmbeddings>,
    files: Arc<dyn AudioFileIdentityReader>,
    admission: RecordingWorkAdmission,
}

impl<E> Clone for SpeakerDecisionExecutor<E> {
    fn clone(&self) -> Self {
        Self {
            store: self.store.clone(),
            queries: self.queries.clone(),
            library: self.library.clone(),
            models: self.models.clone(),
            engine: self.engine.clone(),
            files: self.files.clone(),
            admission: self.admission.clone(),
        }
    }
}

impl<E> SpeakerDecisionExecutor<E>
where
    E: EnrollmentTransactions
        + RecordingEnrollmentStore<E::Unit>
        + ReviewedCorrectionStore<E::Unit>
        + SpeakerDecisionQueueStore<E::Unit>
        + SpeakerDecisionQueueQueries
        + SpeakerDecisionQueueWrites
        + RematchHistoryQueries
        + RematchHistoryStore<E::Unit>
        + 'static,
{
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Arc<E>,
        queries: Arc<dyn SpeakerQueries>,
        library: Arc<dyn LibraryQueries>,
        engine: Arc<dyn VoiceEmbeddings>,
        models: Arc<dyn LocalModels>,
        files: Arc<dyn AudioFileIdentityReader>,
        ownership: Arc<dyn RecordingWorkOwnership>,
    ) -> Self {
        let admission = RecordingWorkAdmission::new(ownership, store.clone());
        Self {
            store,
            queries,
            library,
            models,
            engine,
            files,
            admission,
        }
    }

    /// Run one claimed single-turn decision: individual naming/Unknown,
    /// rematch Accept/Replace, or direct rematch rejection.
    pub async fn execute_claimed(
        &self,
        input: ExecuteSpeakerDecisionInput,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        self.execute_claimed_decision(input).await
    }

    /// Compatibility name for the single-turn executor.
    pub async fn execute_claimed_individual(
        &self,
        input: ExecuteSpeakerDecisionInput,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        self.execute_claimed(input).await
    }

    async fn execute_claimed_decision(
        &self,
        input: ExecuteSpeakerDecisionInput,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        let Some(entry) = self
            .store
            .speaker_decision_entry(&input.decision_id)
            .await?
        else {
            return Err(ExecuteSpeakerDecisionError::NotFound);
        };
        if entry.status == SpeakerDecisionQueueStatus::Cancelled {
            return Ok(SpeakerDecisionExecution::Cancelled);
        }
        if entry.status == SpeakerDecisionQueueStatus::Settled {
            return Ok(SpeakerDecisionExecution::AlreadySettled);
        }
        if entry.status != SpeakerDecisionQueueStatus::Claimed
            || entry
                .claim
                .as_ref()
                .is_none_or(|claim| claim.token != input.claim_token)
        {
            return Ok(SpeakerDecisionExecution::ClaimLost);
        }
        let plan = match &entry.decision {
            SpeakerDecisionKind::Individual {
                segment_id,
                profile_id,
            } => match profile_id.as_deref() {
                Some(profile_id) if !profile_id.is_empty() => PlannedDecision::Teach {
                    segment_id: segment_id.clone(),
                    profile_id: profile_id.to_owned(),
                    candidate: None,
                },
                None => PlannedDecision::Direct {
                    segment_id: segment_id.clone(),
                    action: "unknown",
                    candidate: None,
                },
                Some(_) => return Err(ExecuteSpeakerDecisionError::UnsupportedDecision),
            },
            SpeakerDecisionKind::SelectedGroup {
                profile_id,
                segment_ids,
            } if !profile_id.trim().is_empty() && !segment_ids.is_empty() => {
                PlannedDecision::TeachGroup {
                    profile_id: profile_id.clone(),
                    segment_ids: segment_ids.clone(),
                }
            }
            SpeakerDecisionKind::SelectedGroup { .. } => {
                return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
            }
            SpeakerDecisionKind::Suggestion {
                candidate,
                action,
                replacement_profile_id,
            } => match action {
                SuggestionQueueAction::Accept => {
                    if replacement_profile_id.is_some() {
                        return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
                    }
                    PlannedDecision::Teach {
                        segment_id: candidate.segment_id.clone(),
                        profile_id: candidate.proposed_profile_id.clone(),
                        candidate: Some((**candidate).clone()),
                    }
                }
                SuggestionQueueAction::Replace => {
                    let Some(profile_id) = replacement_profile_id
                        .as_deref()
                        .filter(|id| !id.trim().is_empty())
                    else {
                        return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
                    };
                    if profile_id == candidate.proposed_profile_id {
                        return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
                    }
                    PlannedDecision::Teach {
                        segment_id: candidate.segment_id.clone(),
                        profile_id: profile_id.to_owned(),
                        candidate: Some((**candidate).clone()),
                    }
                }
                SuggestionQueueAction::Reject => {
                    if replacement_profile_id.is_some() {
                        return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
                    }
                    PlannedDecision::Direct {
                        segment_id: candidate.segment_id.clone(),
                        action: "reject",
                        candidate: Some((**candidate).clone()),
                    }
                }
            },
        };
        let target_for = |segment_id: &str| {
            entry
                .evidence
                .targets
                .iter()
                .find(|target| target.segment_id == segment_id)
                .cloned()
                .ok_or(ExecuteSpeakerDecisionError::UnsupportedDecision)
        };
        let (segment_id, profile_id, candidate, target) = match plan {
            PlannedDecision::TeachGroup {
                profile_id,
                segment_ids,
            } => {
                return self
                    .execute_selected_group(&input, &entry, &profile_id, &segment_ids)
                    .await;
            }
            PlannedDecision::Direct {
                segment_id,
                action,
                candidate,
            } => {
                let target = target_for(&segment_id)?;
                return self
                    .execute_direct(
                        &input,
                        &entry,
                        &target,
                        &segment_id,
                        action,
                        candidate.as_ref(),
                    )
                    .await;
            }
            PlannedDecision::Teach {
                segment_id,
                profile_id,
                candidate,
            } => {
                let target = target_for(&segment_id)?;
                (segment_id, profile_id, candidate, target)
            }
        };

        let lease: Arc<dyn RecordingWorkLease> =
            match self.admit_recording(&entry.recording_id).await? {
                LeaseHold::Held(lease) => lease,
                LeaseHold::Unavailable(settlement) => {
                    return self.settle_unapplied(&input, settlement).await;
                }
            };

        let Some(detail) = self.library.detail(&entry.recording_id).await? else {
            return self
                .settle_conflict(&input, "Reopen the recording before naming this turn.")
                .await;
        };
        if detail.recording.id != entry.recording_id || !target.matches_detail(&detail) {
            return self
                .settle_conflict(
                    &input,
                    "This turn or its audio changed. Review it again before naming it.",
                )
                .await;
        }
        let Some(segment) = detail
            .segments
            .iter()
            .find(|segment| segment.id == segment_id)
        else {
            return self
                .settle_conflict(&input, "This turn is no longer in the current transcript.")
                .await;
        };
        if let Some(queued) = &candidate {
            let mut check = self.store.begin_enrollment().await?;
            let current = queued_candidate_is_current_held(
                self.store.as_ref(),
                &mut check,
                &entry.recording_id,
                queued,
            )
            .await?;
            check.rollback().await?;
            if !current {
                return self
                    .settle_conflict(&input, "This suggestion changed. Review it again.")
                    .await;
            }
        }

        let model = match self.ready_voice_model().await {
            Ok(model) => model,
            Err(settlement) => return self.settle_unapplied(&input, settlement).await,
        };
        let profiles = self.queries.profiles().await?;
        let links = self
            .queries
            .example_audio_links(&entry.recording_id)
            .await?;
        let eligibility = EligibilitySnapshot::new(
            &detail,
            &profiles,
            &links,
            EligibilitySetup {
                voice_model_ready: true,
            },
        )
        .naming(&profile_id, &segment_id);
        if let SpeakerEligibility::Blocked(reason) = eligibility {
            return self
                .settle_skipped(&input, reason.explanation().to_owned())
                .await;
        }
        let clip = match detail.voice_clip(segment) {
            Ok(clip) => clip,
            Err(_) => {
                return self
                    .settle_skipped(&input, EligibilityReason::TurnChanged.explanation().into())
                    .await;
            }
        };
        let Some(track) = available_source(&detail, segment).cloned() else {
            return self
                .settle_skipped(&input, EligibilityReason::MissingAudio.explanation().into())
                .await;
        };
        let heard = match self.read_source_identity(&track).await {
            Ok(heard) => heard,
            Err(settlement) => return self.settle_unapplied(&input, settlement).await,
        };
        if let Some(queued) = &candidate
            && heard.sha256 != queued.evidence.source_sha256
        {
            return self
                .settle_conflict(&input, "This suggestion's audio changed. Review it again.")
                .await;
        }
        if let Err(settlement) = self.verify_lease(&lease).await {
            return self.settle_unapplied(&input, settlement).await;
        }

        let end_ms = match clip
            .interval
            .start_ms
            .checked_add(clip.interval.duration_ms)
        {
            Some(end_ms) => end_ms,
            None => return self.settle_failed(&input, EXTRACTION_FAILED).await,
        };
        let output = match self
            .extract_audio(&track, clip.interval.start_ms, end_ms, &model.model_id)
            .await
        {
            Ok(output) => output,
            Err(settlement) => return self.settle_unapplied(&input, settlement).await,
        };
        if let Err(settlement) = self.verify_extracted_embedding(&model, &output) {
            return self.settle_unapplied(&input, settlement).await;
        }
        if let Err(settlement) = self.confirm_model_unchanged(&model).await {
            return self.settle_unapplied(&input, settlement).await;
        }
        if let Err(settlement) = self.verify_lease(&lease).await {
            return self.settle_unapplied(&input, settlement).await;
        }
        let witness = match self.observe_and_verify_source(&track, &heard).await {
            Ok(witness) => witness,
            Err(settlement) => return self.settle_unapplied(&input, settlement).await,
        };

        let mut unit = self.store.begin_enrollment().await?;
        match self
            .store
            .preflight_speaker_decision(&mut unit, &input.decision_id, &input.claim_token)
            .await?
        {
            SpeakerDecisionPreflight::Ready(_) => {}
            SpeakerDecisionPreflight::ClaimLost => {
                unit.rollback().await?;
                return Ok(SpeakerDecisionExecution::ClaimLost);
            }
            SpeakerDecisionPreflight::Cancelled => {
                unit.rollback().await?;
                return Ok(SpeakerDecisionExecution::Cancelled);
            }
            SpeakerDecisionPreflight::AlreadySettled => {
                unit.rollback().await?;
                return Ok(SpeakerDecisionExecution::AlreadySettled);
            }
            SpeakerDecisionPreflight::NotFound => {
                unit.rollback().await?;
                return Err(ExecuteSpeakerDecisionError::NotFound);
            }
            SpeakerDecisionPreflight::StaleTarget => {
                unit.rollback().await?;
                return self
                    .settle_conflict(
                        &input,
                        "This turn or its decision changed before saving. Review it again.",
                    )
                    .await;
            }
        }

        let Some(held_detail) = self
            .store
            .held_detail(&mut unit, &entry.recording_id)
            .await?
        else {
            unit.rollback().await?;
            return self
                .settle_conflict(&input, "Reopen the recording before naming this turn.")
                .await;
        };
        if held_detail.recording.id != entry.recording_id || !target.matches_detail(&held_detail) {
            unit.rollback().await?;
            return self
                .settle_conflict(
                    &input,
                    "This turn or its audio changed before saving. Review it again.",
                )
                .await;
        }
        let Some(held_segment) = held_detail
            .segments
            .iter()
            .find(|segment| segment.id == segment_id)
        else {
            unit.rollback().await?;
            return self
                .settle_conflict(&input, "This turn is no longer in the current transcript.")
                .await;
        };
        let held_clip = match held_detail.voice_clip(held_segment) {
            Ok(clip) => clip,
            Err(_) => {
                unit.rollback().await?;
                return self
                    .settle_skipped(&input, EligibilityReason::TurnChanged.explanation().into())
                    .await;
            }
        };
        let Some(held_track) = available_source(&held_detail, held_segment).cloned() else {
            unit.rollback().await?;
            return self
                .settle_skipped(&input, EligibilityReason::MissingAudio.explanation().into())
                .await;
        };
        if held_clip.interval != clip.interval || held_track != track {
            unit.rollback().await?;
            return self
                .settle_conflict(
                    &input,
                    "This turn or its audio changed before saving. Review it again.",
                )
                .await;
        }
        if let Some(queued) = &candidate {
            let current = queued_candidate_is_current_held(
                self.store.as_ref(),
                &mut unit,
                &entry.recording_id,
                queued,
            )
            .await?;
            if !current {
                unit.rollback().await?;
                return self
                    .settle_conflict(&input, "This suggestion changed. Review it again.")
                    .await;
            }
        }
        let held_profiles = self.store.held_profiles(&mut unit).await?;
        let held_links = self
            .store
            .held_example_audio_links(&mut unit, &entry.recording_id)
            .await?;
        let held_eligibility = EligibilitySnapshot::new(
            &held_detail,
            &held_profiles,
            &held_links,
            EligibilitySetup {
                voice_model_ready: true,
            },
        )
        .naming(&profile_id, &segment_id);
        if let SpeakerEligibility::Blocked(reason) = held_eligibility {
            unit.rollback().await?;
            return self
                .settle_skipped(&input, reason.explanation().to_owned())
                .await;
        }
        let Some(turn) = held_detail.reviewed_turn(&segment_id) else {
            unit.rollback().await?;
            return self
                .settle_conflict(&input, "This turn is no longer in the current transcript.")
                .await;
        };
        let correction_id = match assign_held(
            self.store.as_ref(),
            &mut unit,
            &held_detail,
            &turn,
            &profile_id,
        )
        .await
        {
            Ok(id) => id,
            Err(AssignSpeakerError::Persistence(error)) => return Err(error.into()),
            Err(error) => {
                unit.rollback().await?;
                return self.settle_conflict(&input, &error.to_string()).await;
            }
        };
        let example = VoiceExample {
            id: enrollment::example_id(
                &profile_id,
                &entry.recording_id,
                &held_track.id,
                (clip.interval.start_ms, end_ms),
                &output.model,
                &output.revision,
            ),
            profile_id: profile_id.clone(),
            recording_id: entry.recording_id.clone(),
            track_id: held_track.id.clone(),
            start_ms: clip.interval.start_ms,
            end_ms,
            model: output.model,
            revision: output.revision,
            capture_domain: format!("{:?}", held_track.kind).to_lowercase(),
            vector: output.vector,
            verified_at: now(),
        };
        let sources = [ExampleSource {
            segment_id: segment_id.clone(),
            decision_id: correction_id.clone(),
        }];
        let saved = self
            .store
            .insert_recording_example(&mut unit, &example, &sources)
            .await?;
        let completion = self
            .store
            .complete_speaker_decision(
                &mut unit,
                &CompleteSpeakerDecisionInput {
                    id: input.decision_id.clone(),
                    claim_token: input.claim_token.clone(),
                    settled_at: now(),
                    correction_ids: vec![correction_id.clone()],
                },
            )
            .await?;
        match completion {
            CompleteSpeakerDecisionOutcome::Settled(_) => {
                if let Err(settlement) = self.verify_witness(witness.as_ref()).await {
                    unit.rollback().await?;
                    return self.settle_unapplied(&input, settlement).await;
                }
                unit.commit().await?;
                Ok(SpeakerDecisionExecution::Applied {
                    correction_id,
                    example: Box::new(saved.example.into()),
                    already_present: !saved.inserted,
                })
            }
            CompleteSpeakerDecisionOutcome::ClaimLost => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::ClaimLost)
            }
            CompleteSpeakerDecisionOutcome::Cancelled => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::Cancelled)
            }
            CompleteSpeakerDecisionOutcome::AlreadySettled => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::AlreadySettled)
            }
            CompleteSpeakerDecisionOutcome::NotFound => {
                unit.rollback().await?;
                Err(ExecuteSpeakerDecisionError::NotFound)
            }
            CompleteSpeakerDecisionOutcome::StaleTarget
            | CompleteSpeakerDecisionOutcome::UnlinkedResult => {
                unit.rollback().await?;
                self.settle_conflict(
                    &input,
                    "The assignment could not be verified before saving. Review it again.",
                )
                .await
            }
        }
    }

    /// Save an Unknown or reviewed rematch rejection without any audio,
    /// model, inference or voice example work.
    async fn execute_direct(
        &self,
        input: &ExecuteSpeakerDecisionInput,
        entry: &SpeakerDecisionQueueEntry,
        target: &SpeakerDecisionTargetEvidence,
        segment_id: &str,
        action: &'static str,
        candidate: Option<&QueuedRematchCandidate>,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        if let Some(queued) = candidate {
            let mut check = self.store.begin_enrollment().await?;
            let current = queued_candidate_is_current_held(
                self.store.as_ref(),
                &mut check,
                &entry.recording_id,
                queued,
            )
            .await?;
            check.rollback().await?;
            if !current {
                return self
                    .settle_conflict(input, "This suggestion changed. Review it again.")
                    .await;
            }
        }

        let mut unit = self.store.begin_enrollment().await?;
        match self
            .store
            .preflight_speaker_decision(&mut unit, &input.decision_id, &input.claim_token)
            .await?
        {
            SpeakerDecisionPreflight::Ready(_) => {}
            SpeakerDecisionPreflight::ClaimLost => {
                unit.rollback().await?;
                return Ok(SpeakerDecisionExecution::ClaimLost);
            }
            SpeakerDecisionPreflight::Cancelled => {
                unit.rollback().await?;
                return Ok(SpeakerDecisionExecution::Cancelled);
            }
            SpeakerDecisionPreflight::AlreadySettled => {
                unit.rollback().await?;
                return Ok(SpeakerDecisionExecution::AlreadySettled);
            }
            SpeakerDecisionPreflight::NotFound => {
                unit.rollback().await?;
                return Err(ExecuteSpeakerDecisionError::NotFound);
            }
            SpeakerDecisionPreflight::StaleTarget => {
                unit.rollback().await?;
                return self
                    .settle_conflict(
                        input,
                        "This turn or its decision changed before saving. Review it again.",
                    )
                    .await;
            }
        }
        let Some(held_detail) = self
            .store
            .held_detail(&mut unit, &entry.recording_id)
            .await?
        else {
            unit.rollback().await?;
            return self
                .settle_conflict(input, "Reopen the recording before naming this turn.")
                .await;
        };
        if held_detail.recording.id != entry.recording_id || !target.matches_detail(&held_detail) {
            unit.rollback().await?;
            return self
                .settle_conflict(
                    input,
                    "This turn or its decision changed before saving. Review it again.",
                )
                .await;
        }
        if let Some(queued) = candidate {
            let current = queued_candidate_is_current_held(
                self.store.as_ref(),
                &mut unit,
                &entry.recording_id,
                queued,
            )
            .await?;
            if !current {
                unit.rollback().await?;
                return self
                    .settle_conflict(input, "This suggestion changed. Review it again.")
                    .await;
            }
        }
        let history: Vec<Correction> = held_detail
            .corrections
            .iter()
            .filter(|correction| correction.segment_id == segment_id)
            .cloned()
            .collect();
        let previous = history.last();
        let correction = Correction {
            id: new_id(),
            segment_id: segment_id.to_owned(),
            profile_id: None,
            replacement_text: previous.and_then(|correction| correction.replacement_text.clone()),
            action: action.into(),
            created_at: now(),
            batch: None,
        };
        let attributed = profile_after(&history, &correction);
        if !self
            .store
            .insert_held_correction(&mut unit, &correction, history.len(), attributed.as_deref())
            .await?
        {
            unit.rollback().await?;
            return self
                .settle_conflict(
                    input,
                    "This turn or its decision changed before saving. Review it again.",
                )
                .await;
        }
        let completion = self
            .store
            .complete_speaker_decision(
                &mut unit,
                &CompleteSpeakerDecisionInput {
                    id: input.decision_id.clone(),
                    claim_token: input.claim_token.clone(),
                    settled_at: now(),
                    correction_ids: vec![correction.id.clone()],
                },
            )
            .await?;
        match completion {
            CompleteSpeakerDecisionOutcome::Settled(_) => {
                unit.commit().await?;
                Ok(SpeakerDecisionExecution::AppliedWithoutTeaching {
                    correction_id: correction.id,
                })
            }
            CompleteSpeakerDecisionOutcome::ClaimLost => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::ClaimLost)
            }
            CompleteSpeakerDecisionOutcome::Cancelled => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::Cancelled)
            }
            CompleteSpeakerDecisionOutcome::AlreadySettled => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::AlreadySettled)
            }
            CompleteSpeakerDecisionOutcome::NotFound => {
                unit.rollback().await?;
                Err(ExecuteSpeakerDecisionError::NotFound)
            }
            CompleteSpeakerDecisionOutcome::StaleTarget
            | CompleteSpeakerDecisionOutcome::UnlinkedResult => {
                unit.rollback().await?;
                self.settle_conflict(
                    input,
                    "The decision could not be verified before saving. Review it again.",
                )
                .await
            }
        }
    }

    async fn admit_recording(
        &self,
        recording_id: &str,
    ) -> Result<LeaseHold, ExecuteSpeakerDecisionError> {
        match self.admission.admit(recording_id).await {
            Ok(lease) => Ok(LeaseHold::Held(lease)),
            Err(RecordingAdmissionError::Blocked) => {
                Ok(LeaseHold::Unavailable(SpeakerDecisionSettlement::Failed {
                    reason: "The recording is busy or removal is preparing. Retry this decision."
                        .into(),
                }))
            }
            Err(RecordingAdmissionError::Ownership(_)) => {
                Ok(LeaseHold::Unavailable(SpeakerDecisionSettlement::Failed {
                    reason: "Recording ownership changed. Retry this decision.".into(),
                }))
            }
            Err(RecordingAdmissionError::Persistence(error)) => Err(error.into()),
        }
    }

    async fn ready_voice_model(&self) -> Result<ReadyVoiceModel, SpeakerDecisionSettlement> {
        let model_id = match self.models.selection().await {
            Ok(selection) => selection.embedding,
            Err(_) => {
                return Err(SpeakerDecisionSettlement::Failed {
                    reason: EXTRACTION_FAILED.into(),
                });
            }
        };
        let info = match self.models.readiness(&model_id).await {
            Ok(info) => info,
            Err(_) => {
                return Err(SpeakerDecisionSettlement::Failed {
                    reason: EXTRACTION_FAILED.into(),
                });
            }
        };
        if !(info.installed && info.verified && info.detail["provides_voice_embeddings"] == true) {
            return Err(SpeakerDecisionSettlement::Skipped {
                reason: EligibilityReason::MissingSetup.explanation().to_owned(),
            });
        }
        let Some((space, space_revision)) = embedding_identity(&model_id, &info.revision) else {
            return Err(SpeakerDecisionSettlement::Skipped {
                reason:
                    "The selected voice model can't be used for teaching. Choose a supported voice model first."
                        .into(),
            });
        };
        Ok(ReadyVoiceModel {
            model_id,
            revision: info.revision,
            space,
            space_revision,
        })
    }

    fn verify_extracted_embedding(
        &self,
        model: &ReadyVoiceModel,
        output: &EmbeddingOutput,
    ) -> Result<(), SpeakerDecisionSettlement> {
        if output.model != model.space || output.revision != model.space_revision {
            return Err(SpeakerDecisionSettlement::Failed {
                reason:
                    "The voice model returned a different voice space or revision. Retry this decision."
                        .into(),
            });
        }
        if recognition::cosine(&output.vector, &output.vector).is_none() {
            return Err(SpeakerDecisionSettlement::Failed {
                reason: EXTRACTION_FAILED.into(),
            });
        }
        Ok(())
    }

    async fn confirm_model_unchanged(
        &self,
        model: &ReadyVoiceModel,
    ) -> Result<(), SpeakerDecisionSettlement> {
        match self.models.selection().await {
            Ok(selection) if selection.embedding == model.model_id => {}
            Ok(_) => {
                return Err(SpeakerDecisionSettlement::Conflict {
                    reason: "The voice model changed before saving. Retry this decision.".into(),
                });
            }
            Err(_) => {
                return Err(SpeakerDecisionSettlement::Failed {
                    reason: EXTRACTION_FAILED.into(),
                });
            }
        }
        match self.models.readiness(&model.model_id).await {
            Ok(info)
                if info.installed
                    && info.verified
                    && info.detail["provides_voice_embeddings"] == true
                    && info.revision == model.revision => {}
            Ok(_) => {
                return Err(SpeakerDecisionSettlement::Conflict {
                    reason: "The voice model changed before saving. Retry this decision.".into(),
                });
            }
            Err(_) => {
                return Err(SpeakerDecisionSettlement::Failed {
                    reason: EXTRACTION_FAILED.into(),
                });
            }
        }
        Ok(())
    }

    async fn extract_audio(
        &self,
        track: &AudioTrack,
        start_ms: i64,
        end_ms: i64,
        model_id: &str,
    ) -> Result<EmbeddingOutput, SpeakerDecisionSettlement> {
        self.engine
            .embed(&EmbeddingRequest {
                track: track.clone(),
                start_ms,
                end_ms,
                model: model_id.to_owned(),
                yields_to_dictation: true,
            })
            .await
            .map_err(|_| SpeakerDecisionSettlement::Failed {
                reason: EXTRACTION_FAILED.into(),
            })
    }

    async fn read_source_identity(
        &self,
        track: &AudioTrack,
    ) -> Result<AudioFileIdentity, SpeakerDecisionSettlement> {
        enrollment::source_file(self.files.as_ref(), track)
            .await
            .map_err(|_| SpeakerDecisionSettlement::Conflict {
                reason: "The reviewed audio source is missing or changed.".into(),
            })
    }

    async fn observe_and_verify_source(
        &self,
        track: &AudioTrack,
        heard: &AudioFileIdentity,
    ) -> Result<Box<dyn AudioFileWitness>, SpeakerDecisionSettlement> {
        let witness = self
            .files
            .witness(Path::new(&track.path))
            .await
            .map_err(|_| SpeakerDecisionSettlement::Conflict {
                reason: "The reviewed audio source is missing or changed.".into(),
            })?;
        match enrollment::source_file(self.files.as_ref(), track).await {
            Ok(file) if &file == heard => {}
            _ => {
                return Err(SpeakerDecisionSettlement::Conflict {
                    reason: "The reviewed audio source changed before saving.".into(),
                });
            }
        }
        self.verify_witness(witness.as_ref()).await?;
        Ok(witness)
    }

    async fn verify_witness(
        &self,
        witness: &dyn AudioFileWitness,
    ) -> Result<(), SpeakerDecisionSettlement> {
        match witness.unchanged().await {
            Ok(true) => Ok(()),
            _ => Err(SpeakerDecisionSettlement::Conflict {
                reason: "The reviewed audio source changed before saving.".into(),
            }),
        }
    }

    async fn verify_lease(
        &self,
        lease: &Arc<dyn RecordingWorkLease>,
    ) -> Result<(), SpeakerDecisionSettlement> {
        lease
            .verify()
            .await
            .map_err(|_| SpeakerDecisionSettlement::Failed {
                reason: EXTRACTION_FAILED.into(),
            })
    }

    async fn stop_if_claim_changed(
        &self,
        input: &ExecuteSpeakerDecisionInput,
    ) -> Result<Option<SpeakerDecisionExecution>, ExecuteSpeakerDecisionError> {
        let state = self
            .store
            .speaker_decision_claim_state(&input.decision_id)
            .await?;
        Ok(match state {
            None => Some(SpeakerDecisionExecution::ClaimLost),
            Some(state) => match state.status {
                SpeakerDecisionQueueStatus::Cancelled => Some(SpeakerDecisionExecution::Cancelled),
                SpeakerDecisionQueueStatus::Settled => {
                    Some(SpeakerDecisionExecution::AlreadySettled)
                }
                SpeakerDecisionQueueStatus::Queued => Some(SpeakerDecisionExecution::ClaimLost),
                SpeakerDecisionQueueStatus::Claimed
                    if state.claim_token.as_deref() == Some(input.claim_token.as_str()) =>
                {
                    None
                }
                SpeakerDecisionQueueStatus::Claimed => Some(SpeakerDecisionExecution::ClaimLost),
            },
        })
    }

    async fn preflight_stop(
        &self,
        unit: &mut E::Unit,
        input: &ExecuteSpeakerDecisionInput,
    ) -> Result<Option<PreflightStop>, ExecuteSpeakerDecisionError> {
        Ok(
            match self
                .store
                .preflight_speaker_decision(unit, &input.decision_id, &input.claim_token)
                .await?
            {
                SpeakerDecisionPreflight::Ready(_) => None,
                SpeakerDecisionPreflight::ClaimLost => Some(PreflightStop::ClaimLost),
                SpeakerDecisionPreflight::Cancelled => Some(PreflightStop::Cancelled),
                SpeakerDecisionPreflight::AlreadySettled => Some(PreflightStop::AlreadySettled),
                SpeakerDecisionPreflight::NotFound => Some(PreflightStop::NotFound),
                SpeakerDecisionPreflight::StaleTarget => Some(PreflightStop::StaleTarget),
            },
        )
    }

    async fn finish_preflight_stop(
        &self,
        input: &ExecuteSpeakerDecisionInput,
        unit: E::Unit,
        stop: PreflightStop,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        unit.rollback().await?;
        match stop {
            PreflightStop::ClaimLost => Ok(SpeakerDecisionExecution::ClaimLost),
            PreflightStop::Cancelled => Ok(SpeakerDecisionExecution::Cancelled),
            PreflightStop::AlreadySettled => Ok(SpeakerDecisionExecution::AlreadySettled),
            PreflightStop::NotFound => Err(ExecuteSpeakerDecisionError::NotFound),
            PreflightStop::StaleTarget => {
                self.settle_conflict(
                    input,
                    "This turn or its decision changed before saving. Review it again.",
                )
                .await
            }
        }
    }

    async fn execute_selected_group(
        &self,
        input: &ExecuteSpeakerDecisionInput,
        entry: &SpeakerDecisionQueueEntry,
        profile_id: &str,
        segment_ids: &[String],
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        let targets = &entry.evidence.targets;
        if segment_ids.is_empty()
            || targets.len() != segment_ids.len()
            || targets
                .iter()
                .any(|target| !segment_ids.contains(&target.segment_id))
            || segment_ids
                .iter()
                .any(|id| !targets.iter().any(|target| &target.segment_id == id))
        {
            return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
        }
        let lease = match self.admit_recording(&entry.recording_id).await? {
            LeaseHold::Held(lease) => lease,
            LeaseHold::Unavailable(settlement) => {
                return self.settle_unapplied(input, settlement).await;
            }
        };
        let Some(detail) = self.library.detail(&entry.recording_id).await? else {
            return self
                .settle_conflict(input, "Reopen the recording before naming these turns.")
                .await;
        };
        if detail.recording.id != entry.recording_id
            || targets.iter().any(|target| !target.matches_detail(&detail))
        {
            return self
                .settle_conflict(
                    input,
                    "This selection or its audio changed. Review it again.",
                )
                .await;
        }
        let model = match self.ready_voice_model().await {
            Ok(model) => model,
            Err(settlement) => return self.settle_unapplied(input, settlement).await,
        };
        let profiles = self.queries.profiles().await?;
        let links = self
            .queries
            .example_audio_links(&entry.recording_id)
            .await?;
        let eligibility = EligibilitySnapshot::new(
            &detail,
            &profiles,
            &links,
            EligibilitySetup {
                voice_model_ready: true,
            },
        );
        let clips = match eligibility.selected_group_items(profile_id, segment_ids) {
            Ok(clips) => clips,
            Err(reason) => {
                return self
                    .settle_skipped(input, reason.explanation().to_owned())
                    .await;
            }
        };
        let covered: std::collections::BTreeSet<&str> = clips
            .iter()
            .flat_map(|clip| clip.segment_ids.iter().map(String::as_str))
            .collect();
        if covered.len() != targets.len()
            || targets
                .iter()
                .any(|target| !covered.contains(target.segment_id.as_str()))
        {
            return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
        }
        let mut jobs: Vec<(SelectedGroupClip, AudioTrack)> = Vec::with_capacity(clips.len());
        for clip in &clips {
            let Some(first_id) = clip.segment_ids.first() else {
                return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
            };
            let Some(segment) = detail
                .segments
                .iter()
                .find(|segment| &segment.id == first_id)
            else {
                return self
                    .settle_conflict(
                        input,
                        "This selection changed before saving. Review it again.",
                    )
                    .await;
            };
            let Some(track) = available_source(&detail, segment).cloned() else {
                return self
                    .settle_skipped(input, EligibilityReason::MissingAudio.explanation().into())
                    .await;
            };
            if track.id != clip.track_id {
                return self
                    .settle_conflict(
                        input,
                        "This selection changed before saving. Review it again.",
                    )
                    .await;
            }
            jobs.push((clip.clone(), track));
        }
        let mut tracks: BTreeMap<String, (AudioTrack, AudioFileIdentity)> = BTreeMap::new();
        for (_, track) in &jobs {
            if tracks.contains_key(&track.id) {
                continue;
            }
            let heard = match self.read_source_identity(track).await {
                Ok(heard) => heard,
                Err(settlement) => return self.settle_unapplied(input, settlement).await,
            };
            tracks.insert(track.id.clone(), (track.clone(), heard));
        }
        if let Err(settlement) = self.verify_lease(&lease).await {
            return self.settle_unapplied(input, settlement).await;
        }
        let mut outputs = Vec::with_capacity(jobs.len());
        for (clip, _) in &jobs {
            if let Some(outcome) = self.stop_if_claim_changed(input).await? {
                return Ok(outcome);
            }
            let Some(track) = tracks.get(&clip.track_id).map(|(track, _)| track) else {
                return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
            };
            let output = match self
                .extract_audio(track, clip.start_ms, clip.end_ms, &model.model_id)
                .await
            {
                Ok(output) => output,
                Err(settlement) => return self.settle_unapplied(input, settlement).await,
            };
            if let Err(settlement) = self.verify_extracted_embedding(&model, &output) {
                return self.settle_unapplied(input, settlement).await;
            }
            outputs.push(output);
        }
        if let Some(outcome) = self.stop_if_claim_changed(input).await? {
            return Ok(outcome);
        }
        if let Err(settlement) = self.confirm_model_unchanged(&model).await {
            return self.settle_unapplied(input, settlement).await;
        }
        if let Err(settlement) = self.verify_lease(&lease).await {
            return self.settle_unapplied(input, settlement).await;
        }
        let mut witnesses: BTreeMap<String, Box<dyn AudioFileWitness>> = BTreeMap::new();
        for (track_id, (track, heard)) in &tracks {
            let witness = match self.observe_and_verify_source(track, heard).await {
                Ok(witness) => witness,
                Err(settlement) => return self.settle_unapplied(input, settlement).await,
            };
            witnesses.insert(track_id.clone(), witness);
        }

        let mut unit = self.store.begin_enrollment().await?;
        if let Some(stop) = self.preflight_stop(&mut unit, input).await? {
            return self.finish_preflight_stop(input, unit, stop).await;
        }
        let Some(held_detail) = self
            .store
            .held_detail(&mut unit, &entry.recording_id)
            .await?
        else {
            unit.rollback().await?;
            return self
                .settle_conflict(input, "Reopen the recording before naming these turns.")
                .await;
        };
        if held_detail.recording.id != entry.recording_id
            || targets
                .iter()
                .any(|target| !target.matches_detail(&held_detail))
        {
            unit.rollback().await?;
            return self
                .settle_conflict(
                    input,
                    "This selection or its audio changed before saving. Review it again.",
                )
                .await;
        }
        for (track_id, (track, _)) in &tracks {
            if held_detail
                .tracks
                .iter()
                .find(|candidate| &candidate.id == track_id)
                != Some(track)
            {
                unit.rollback().await?;
                return self
                    .settle_conflict(
                        input,
                        "This selection or its audio changed before saving. Review it again.",
                    )
                    .await;
            }
        }
        let held_profiles = self.store.held_profiles(&mut unit).await?;
        let held_links = self
            .store
            .held_example_audio_links(&mut unit, &entry.recording_id)
            .await?;
        let held_eligibility = EligibilitySnapshot::new(
            &held_detail,
            &held_profiles,
            &held_links,
            EligibilitySetup {
                voice_model_ready: true,
            },
        );
        let held_clips = match held_eligibility.selected_group_items(profile_id, segment_ids) {
            Ok(clips) => clips,
            Err(reason) => {
                unit.rollback().await?;
                return self
                    .settle_skipped(input, reason.explanation().to_owned())
                    .await;
            }
        };
        if held_clips != clips {
            unit.rollback().await?;
            return self
                .settle_conflict(
                    input,
                    "This selection changed before saving. Review it again.",
                )
                .await;
        }

        let mut correction_ids_by_segment = BTreeMap::new();
        for target in targets {
            let Some(turn) = held_detail.reviewed_turn(&target.segment_id) else {
                unit.rollback().await?;
                return self
                    .settle_conflict(
                        input,
                        "This selection changed before saving. Review it again.",
                    )
                    .await;
            };
            let correction_id = match assign_held(
                self.store.as_ref(),
                &mut unit,
                &held_detail,
                &turn,
                profile_id,
            )
            .await
            {
                Ok(id) => id,
                Err(AssignSpeakerError::Persistence(error)) => return Err(error.into()),
                Err(error) => {
                    unit.rollback().await?;
                    return self.settle_conflict(input, &error.to_string()).await;
                }
            };
            correction_ids_by_segment.insert(target.segment_id.clone(), correction_id);
        }

        let mut examples = Vec::with_capacity(jobs.len());
        let mut correction_ids = Vec::with_capacity(targets.len());
        for target in targets {
            let Some(correction_id) = correction_ids_by_segment.get(&target.segment_id) else {
                unit.rollback().await?;
                return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
            };
            correction_ids.push(correction_id.clone());
        }
        for ((clip, _), output) in jobs.iter().zip(outputs) {
            let Some((track, _)) = tracks.get(&clip.track_id) else {
                unit.rollback().await?;
                return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
            };
            let example = VoiceExample {
                id: enrollment::example_id(
                    profile_id,
                    &entry.recording_id,
                    &track.id,
                    (clip.start_ms, clip.end_ms),
                    &output.model,
                    &output.revision,
                ),
                profile_id: profile_id.to_owned(),
                recording_id: entry.recording_id.clone(),
                track_id: track.id.clone(),
                start_ms: clip.start_ms,
                end_ms: clip.end_ms,
                model: output.model,
                revision: output.revision,
                capture_domain: format!("{:?}", track.kind).to_lowercase(),
                vector: output.vector,
                verified_at: now(),
            };
            let mut sources = Vec::with_capacity(clip.segment_ids.len());
            for segment_id in &clip.segment_ids {
                let Some(decision_id) = correction_ids_by_segment.get(segment_id) else {
                    unit.rollback().await?;
                    return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
                };
                sources.push(ExampleSource {
                    segment_id: segment_id.clone(),
                    decision_id: decision_id.clone(),
                });
            }
            let saved = self
                .store
                .insert_recording_example(&mut unit, &example, &sources)
                .await?;
            examples.push(VoiceExampleSummary::from(saved.example));
        }
        let completion = self
            .store
            .complete_speaker_decision(
                &mut unit,
                &CompleteSpeakerDecisionInput {
                    id: input.decision_id.clone(),
                    claim_token: input.claim_token.clone(),
                    settled_at: now(),
                    correction_ids: correction_ids.clone(),
                },
            )
            .await?;
        match completion {
            CompleteSpeakerDecisionOutcome::Settled(entry) => {
                for witness in witnesses.values() {
                    if let Err(settlement) = self.verify_witness(witness.as_ref()).await {
                        unit.rollback().await?;
                        return self.settle_unapplied(input, settlement).await;
                    }
                }
                unit.commit().await?;
                let stored_ids = if let Some(SpeakerDecisionOutcome::Applied {
                    correction_ids: stored,
                }) = entry.outcome
                {
                    stored
                } else {
                    correction_ids
                };
                Ok(SpeakerDecisionExecution::AppliedGroup {
                    correction_ids: stored_ids,
                    examples,
                })
            }
            CompleteSpeakerDecisionOutcome::ClaimLost => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::ClaimLost)
            }
            CompleteSpeakerDecisionOutcome::Cancelled => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::Cancelled)
            }
            CompleteSpeakerDecisionOutcome::AlreadySettled => {
                unit.rollback().await?;
                Ok(SpeakerDecisionExecution::AlreadySettled)
            }
            CompleteSpeakerDecisionOutcome::NotFound => {
                unit.rollback().await?;
                Err(ExecuteSpeakerDecisionError::NotFound)
            }
            CompleteSpeakerDecisionOutcome::StaleTarget
            | CompleteSpeakerDecisionOutcome::UnlinkedResult => {
                unit.rollback().await?;
                self.settle_conflict(
                    input,
                    "The assignments could not be verified before saving. Review them again.",
                )
                .await
            }
        }
    }

    async fn settle_skipped(
        &self,
        input: &ExecuteSpeakerDecisionInput,
        reason: String,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        self.settle_unapplied(input, SpeakerDecisionSettlement::Skipped { reason })
            .await
    }

    async fn settle_conflict(
        &self,
        input: &ExecuteSpeakerDecisionInput,
        reason: &str,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        self.settle_unapplied(
            input,
            SpeakerDecisionSettlement::Conflict {
                reason: reason.to_owned(),
            },
        )
        .await
    }

    async fn settle_failed(
        &self,
        input: &ExecuteSpeakerDecisionInput,
        reason: &str,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        self.settle_unapplied(
            input,
            SpeakerDecisionSettlement::Failed {
                reason: reason.to_owned(),
            },
        )
        .await
    }

    async fn settle_unapplied(
        &self,
        input: &ExecuteSpeakerDecisionInput,
        settlement: SpeakerDecisionSettlement,
    ) -> Result<SpeakerDecisionExecution, ExecuteSpeakerDecisionError> {
        let response = match settlement.clone() {
            SpeakerDecisionSettlement::Skipped { reason } => {
                SpeakerDecisionExecution::Skipped { reason }
            }
            SpeakerDecisionSettlement::Conflict { reason } => {
                SpeakerDecisionExecution::Conflict { reason }
            }
            SpeakerDecisionSettlement::Failed { reason } => {
                SpeakerDecisionExecution::Failed { reason }
            }
        };
        let settled = self
            .store
            .settle_speaker_decision(&SettleSpeakerDecisionInput {
                id: input.decision_id.clone(),
                claim_token: input.claim_token.clone(),
                settled_at: now(),
                outcome: settlement,
            })
            .await?;
        Ok(match settled {
            SettleSpeakerDecisionOutcome::Settled(_) => response,
            SettleSpeakerDecisionOutcome::ClaimLost => SpeakerDecisionExecution::ClaimLost,
            SettleSpeakerDecisionOutcome::Cancelled => SpeakerDecisionExecution::Cancelled,
            SettleSpeakerDecisionOutcome::AlreadySettled => {
                SpeakerDecisionExecution::AlreadySettled
            }
            SettleSpeakerDecisionOutcome::NotFound => SpeakerDecisionExecution::ClaimLost,
        })
    }
}

fn available_source<'a>(
    detail: &'a RecordingDetail,
    segment: &TranscriptSegment,
) -> Option<&'a AudioTrack> {
    detail.tracks.iter().find(|track| {
        Some(&track.id) == segment.track_id.as_ref()
            && track.recording_id == segment.recording_id
            && track.available
            && !track.path.is_empty()
            && track.kind != TrackKind::Playback
    })
}
