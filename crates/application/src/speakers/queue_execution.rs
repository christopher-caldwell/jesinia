//! Execute one claimed individual named-speaker decision.
//!
//! The review identity is rechecked before extraction and again on the writer
//! transaction that saves the assignment, linked voice example and queue
//! completion together. Embedding runs outside every database transaction, and
//! a recording work lease keeps content removal away for the whole attempt.
use super::assign_teach::assign_held;
use super::rematch_review::queued_candidate_is_current_held;
use super::*;
use crate::audio_locations::{AudioFileIdentityReader, AudioFileWitness};
use crate::processing::{EmbeddingRequest, VoiceEmbeddings};
use crate::recording_work::{
    RecordingAdmissionError, RecordingWorkAdmission, RecordingWorkLease, RecordingWorkOwnership,
};
use jesinia_domain::recognition::embedding_identity;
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
    Direct {
        segment_id: String,
        action: &'static str,
        candidate: Option<QueuedRematchCandidate>,
    },
}

const EXTRACTION_FAILED: &str = "Voice teaching didn't finish. Retry this decision.";

/// Executes one already claimed individual named-speaker decision at a time.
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
        let segment_id = match &plan {
            PlannedDecision::Teach { segment_id, .. }
            | PlannedDecision::Direct { segment_id, .. } => segment_id.clone(),
        };
        let Some(target) = entry
            .evidence
            .targets
            .iter()
            .find(|target| target.segment_id == segment_id)
            .cloned()
        else {
            return Err(ExecuteSpeakerDecisionError::UnsupportedDecision);
        };
        let (profile_id, candidate) = match plan {
            PlannedDecision::Direct {
                segment_id,
                action,
                candidate,
            } => {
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
                profile_id,
                candidate,
                ..
            } => (profile_id, candidate),
        };

        let lease: Arc<dyn RecordingWorkLease> =
            match self.admission.admit(&entry.recording_id).await {
                Ok(lease) => lease,
                Err(RecordingAdmissionError::Blocked) => {
                    return self
                        .settle_failed(
                            &input,
                            "The recording is busy or removal is preparing. Retry this decision.",
                        )
                        .await;
                }
                Err(RecordingAdmissionError::Ownership(_)) => {
                    return self
                        .settle_failed(&input, "Recording ownership changed. Retry this decision.")
                        .await;
                }
                Err(RecordingAdmissionError::Persistence(error)) => return Err(error.into()),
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

        let model_id = match self.models.selection().await {
            Ok(selection) => selection.embedding,
            Err(_) => return self.settle_failed(&input, EXTRACTION_FAILED).await,
        };
        let model_info = match self.models.readiness(&model_id).await {
            Ok(info) => info,
            Err(_) => return self.settle_failed(&input, EXTRACTION_FAILED).await,
        };
        let voice_model_ready = model_info.installed
            && model_info.verified
            && model_info.detail["provides_voice_embeddings"] == true;
        if !voice_model_ready {
            return self
                .settle_skipped(
                    &input,
                    EligibilityReason::MissingSetup.explanation().to_owned(),
                )
                .await;
        }
        let Some((space, space_revision)) = embedding_identity(&model_id, &model_info.revision)
        else {
            return self
                .settle_skipped(
                    &input,
                    "The selected voice model can't be used for teaching. Choose a supported voice model first."
                        .into(),
                )
                .await;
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
        let heard = match enrollment::source_file(self.files.as_ref(), &track).await {
            Ok(file) => file,
            Err(_) => {
                return self
                    .settle_conflict(&input, "The reviewed audio source is missing or changed.")
                    .await;
            }
        };
        if let Some(queued) = &candidate
            && heard.sha256 != queued.evidence.source_sha256
        {
            return self
                .settle_conflict(&input, "This suggestion's audio changed. Review it again.")
                .await;
        }
        if lease.verify().await.is_err() {
            return self.settle_failed(&input, EXTRACTION_FAILED).await;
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
            .engine
            .embed(&EmbeddingRequest {
                track: track.clone(),
                start_ms: clip.interval.start_ms,
                end_ms,
                model: model_id.clone(),
                yields_to_dictation: true,
            })
            .await
        {
            Ok(output) => output,
            Err(_) => return self.settle_failed(&input, EXTRACTION_FAILED).await,
        };
        if output.model != space || output.revision != space_revision {
            return self
                .settle_failed(
                    &input,
                    "The voice model returned a different voice space or revision. Retry this decision.",
                )
                .await;
        }
        if recognition::cosine(&output.vector, &output.vector).is_none() {
            return self.settle_failed(&input, EXTRACTION_FAILED).await;
        }
        match self.models.selection().await {
            Ok(selection) if selection.embedding == model_id => {}
            Ok(_) => {
                return self
                    .settle_conflict(
                        &input,
                        "The voice model changed before saving. Retry this decision.",
                    )
                    .await;
            }
            Err(_) => return self.settle_failed(&input, EXTRACTION_FAILED).await,
        }
        match self.models.readiness(&model_id).await {
            Ok(info)
                if info.installed
                    && info.verified
                    && info.detail["provides_voice_embeddings"] == true
                    && info.revision == model_info.revision => {}
            Ok(_) => {
                return self
                    .settle_conflict(
                        &input,
                        "The voice model changed before saving. Retry this decision.",
                    )
                    .await;
            }
            Err(_) => return self.settle_failed(&input, EXTRACTION_FAILED).await,
        }
        if lease.verify().await.is_err() {
            return self.settle_failed(&input, EXTRACTION_FAILED).await;
        }
        let witness: Box<dyn AudioFileWitness> =
            match self.files.witness(Path::new(&track.path)).await {
                Ok(witness) => witness,
                Err(_) => {
                    return self
                        .settle_conflict(&input, "The reviewed audio source is missing or changed.")
                        .await;
                }
            };
        match enrollment::source_file(self.files.as_ref(), &track).await {
            Ok(file) if file == heard => {}
            _ => {
                return self
                    .settle_conflict(&input, "The reviewed audio source changed before saving.")
                    .await;
            }
        }
        match witness.unchanged().await {
            Ok(true) => {}
            _ => {
                return self
                    .settle_conflict(&input, "The reviewed audio source changed before saving.")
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
                match witness.unchanged().await {
                    Ok(true) => {}
                    _ => {
                        unit.rollback().await?;
                        return self
                            .settle_conflict(
                                &input,
                                "The reviewed audio source changed before saving.",
                            )
                            .await;
                    }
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
