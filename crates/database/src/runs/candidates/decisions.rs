use super::*;
use crate::library::selection;
use parakeet_domain::corrections::{CorrectionHistory, SpeakerOverride, resolve};
use std::collections::BTreeMap;

#[async_trait]
impl TranscriptDecisionQueries for SqliteStore {
    async fn inspect_transcript(
        &self,
        id: &str,
        preview_page: Option<PreviewPage>,
    ) -> Result<Option<TranscriptInspection>, PersistenceError> {
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let Some(selection) = selection(&mut tx, id).await? else {
            return Ok(None);
        };
        let context = context(&mut tx, id).await?.ok_or_else(|| {
            PersistenceError::new(std::io::Error::other("transcript context missing"))
        })?;
        let pending = candidate(&mut tx, id, &context).await?;
        let restore = restore_readiness(&mut tx, id, &selection, pending.is_some()).await?;
        let sizes = sqlx::query_file!("src/library/selection_sizes.sql", id)
            .fetch_one(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        let mut current =
            empty_impact(usize::try_from(sizes.current).map_err(PersistenceError::new)?);
        let mut original =
            empty_impact(usize::try_from(sizes.original).map_err(PersistenceError::new)?);
        let mut preview = match pending {
            Some(candidate) => {
                Some(read_preview(&mut tx, &context, candidate, preview_page).await?)
            }
            None => None,
        };

        let corrections = sqlx::query_file!("src/library/correction_targets.sql", id)
            .fetch_all(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        let mut retained_correction_targets = Vec::new();
        for events in corrections.chunk_by(|a, b| a.id == b.id) {
            let target = &events[0];
            if !target.in_current {
                retained_correction_targets.push(target.id.clone());
            }
            let history = events
                .iter()
                .map(|event| {
                    let mut correction: Correction = decode(&event.data)?;
                    correction.profile_id.clone_from(&event.profile_id);
                    Ok(correction)
                })
                .collect::<Result<Vec<_>, PersistenceError>>()?;
            let resolved = resolve(&target.id, &history);
            if resolved.text.is_none() && resolved.speaker.is_none() {
                continue;
            }
            add_target(
                &mut current,
                target.in_current,
                target.in_current,
                &target.id,
            );
            add_target(
                &mut original,
                target.in_original,
                target.in_current,
                &target.id,
            );
            if let Some(preview) = &mut preview {
                let applies = preview
                    .candidate
                    .sources
                    .iter()
                    .any(|source| source.run_id.as_deref() == Some(target.run_id.as_str()));
                add_target(&mut preview.impact, applies, target.in_current, &target.id);
            }
        }

        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(Some(TranscriptInspection {
            selection,
            current,
            original,
            preview,
            restore,
            retained_correction_targets,
        }))
    }

    async fn retained_correction_history(
        &self,
        input: &RetainedCorrectionInput,
    ) -> Result<RetainedCorrectionHistory, ReadRetainedCorrectionError> {
        use ReadRetainedCorrectionError::{NotFound, SelectionChanged};
        let mut tx = self.pool.begin().await.map_err(PersistenceError::new)?;
        let Some(observed) = selection(&mut tx, &input.recording_id).await? else {
            return Err(NotFound);
        };
        if observed != input.selection {
            return Err(SelectionChanged);
        }
        if input.scope != RetainedCorrectionScope::OutsideCurrent {
            let pending = sqlx::query_file!("src/runs/candidates/get.sql", input.recording_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(PersistenceError::new)?;
            let current_id = pending.as_ref().map(|candidate| candidate.id.as_str());
            let expected_id = match &input.scope {
                RetainedCorrectionScope::BeforeAccept { candidate_id } => {
                    Some(candidate_id.as_str())
                }
                _ => None,
            };
            if current_id != expected_id {
                return Err(SelectionChanged);
            }
        }
        let target = sqlx::query_file!(
            "src/runs/candidates/retained_target.sql",
            input.recording_id,
            input.segment_id
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(PersistenceError::new)?
        .filter(|target| target.total_events > 0)
        .ok_or(NotFound)?;

        let total_events = usize::try_from(target.total_events).map_err(PersistenceError::new)?;
        let mut cursor = i64::MAX;
        let mut history = CorrectionHistory::default();
        let mut speaker_name = None;
        let mut events = Vec::new();
        let offset = input.offset as usize;
        let end = (offset + RETAINED_CORRECTION_PAGE_SIZE as usize).min(total_events);
        let mut position = 0;
        // An exact segment and indexed sequence cursor bound each batch. The
        // scan can stop once the requested page and effective speaker are known.
        while position < total_events {
            let batch = sqlx::query_file!(
                "src/runs/candidates/retained_history_batch.sql",
                input.segment_id,
                cursor,
                64_i64
            )
            .fetch_all(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
            if batch.is_empty() {
                break;
            }
            for event in batch {
                cursor = event.sequence.saturating_sub(1);
                let mut correction: Correction = decode(&event.data)?;
                correction.profile_id = event.profile_id;
                let speaker_already_resolved = history.state().speaker.is_some();
                let effect = history.visit(&correction);
                if !speaker_already_resolved
                    && matches!(history.state().speaker, Some(SpeakerOverride::Profile(_)))
                {
                    speaker_name.clone_from(&event.speaker_name);
                }
                if (offset..end).contains(&position) {
                    events.push(RetainedCorrectionEvent {
                        correction,
                        effect,
                        speaker_name: event.speaker_name,
                    });
                }
                position += 1;
            }
            if position >= end && history.state().speaker.is_some() {
                break;
            }
        }
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(RetainedCorrectionHistory {
            segment_id: input.segment_id.clone(),
            original_text: target.original_text,
            original_speaker_claim: target.original_speaker_claim,
            start_ms: target.start_ms,
            resolved: history.finish(),
            speaker_name,
            events,
            total_events,
            offset: input.offset,
        })
    }

    async fn candidate_run_provenance(
        &self,
        run_id: &str,
    ) -> Result<Option<CandidateRunProvenance>, PersistenceError> {
        let row = sqlx::query_file!("src/runs/candidates/run_provenance.sql", run_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(PersistenceError::new)?;
        row.map(|row| {
            Ok(CandidateRunProvenance {
                recording_id: row.recording_id,
                candidate_id: row.candidate_id,
                initialization: row.initialization.as_deref().map(decode).transpose()?,
            })
        })
        .transpose()
    }

    async fn candidate_decision(
        &self,
        recording_id: &str,
        candidate_id: &str,
    ) -> Result<Option<CandidateDecisionReceipt>, PersistenceError> {
        let mut db = self.pool.acquire().await.map_err(PersistenceError::new)?;
        receipt(&mut db, recording_id, candidate_id).await
    }
}

fn empty_impact(segment_count: usize) -> TranscriptSelectionImpact {
    TranscriptSelectionImpact {
        segment_count,
        applicable_correction_targets: 0,
        unresolved_correction_targets: Vec::new(),
        newly_unresolved_correction_targets: Vec::new(),
    }
}

fn add_target(
    impact: &mut TranscriptSelectionImpact,
    applies: bool,
    in_current: bool,
    segment_id: &str,
) {
    if applies {
        impact.applicable_correction_targets += 1;
    } else {
        impact.unresolved_correction_targets.push(segment_id.into());
        if in_current {
            impact
                .newly_unresolved_correction_targets
                .push(segment_id.into());
        }
    }
}

async fn read_preview(
    db: &mut SqliteConnection,
    context: &CandidateContext,
    candidate: TranscriptCandidate,
    page: Option<PreviewPage>,
) -> Result<TranscriptPreview, PersistenceError> {
    let (limit, offset) = page.map_or((-1, 0), |page| {
        (i64::from(page.limit), i64::from(page.offset))
    });
    let rows = sqlx::query_file_scalar!(
        "src/runs/candidates/preview_segments.sql",
        candidate.id,
        limit,
        offset
    )
    .fetch_all(&mut *db)
    .await
    .map_err(PersistenceError::new)?;
    let segment_count = if page.is_some() {
        let total = sqlx::query_file_scalar!(
            "src/runs/candidates/preview_segment_count.sql",
            candidate.id
        )
        .fetch_one(&mut *db)
        .await
        .map_err(PersistenceError::new)?;
        usize::try_from(total).map_err(PersistenceError::new)?
    } else {
        rows.len()
    };
    let mut segments_by_run = BTreeMap::<String, Vec<TranscriptSegment>>::new();
    for data in rows {
        let segment: TranscriptSegment = decode(&data)?;
        segments_by_run
            .entry(segment.run_id.clone())
            .or_default()
            .push(segment);
    }
    let mut blockers = Vec::new();
    if context.revision != candidate.base_revision {
        blockers.push(PreviewBlocker::RevisionChanged);
    }
    if !context.inventory_matches(&candidate) {
        blockers.push(PreviewBlocker::SourceInventoryChanged);
    }
    if !candidate.whole_recording {
        blockers.push(PreviewBlocker::PartialRecording);
    }
    let mut attempts = Vec::new();
    for source in &candidate.sources {
        match source.status.as_deref() {
            None | Some("running" | "failed" | "interrupted") => {
                blockers.push(PreviewBlocker::SourcePending(source.track_id.clone()));
            }
            Some("completed") if source.usable_full_source => {}
            _ => blockers.push(PreviewBlocker::SourceIneligible(source.track_id.clone())),
        }
        let Some(run_id) = &source.run_id else {
            continue;
        };
        let row = sqlx::query_file!(
            "src/runs/candidates/preview_attempt.sql",
            run_id,
            candidate.recording_id
        )
        .fetch_one(&mut *db)
        .await
        .map_err(PersistenceError::new)?;
        attempts.push(PreviewAttempt {
            run: PreviewRunReceipt {
                id: row.id,
                model: row.model,
                model_revision: row.model_revision,
                status: row.status,
                started_at: row.started_at,
                completed_at: row.completed_at,
                error: row.error,
                request: decode(&row.request)?,
                retry_of_run_id: row.retry_of_run_id,
                finalization_id: row.finalization_id,
                analysis_id: row.analysis_id,
            },
            segments: segments_by_run.remove(run_id).unwrap_or_default(),
        });
    }
    let impact = empty_impact(segment_count);
    Ok(TranscriptPreview {
        candidate,
        blockers,
        attempts,
        impact,
    })
}

async fn restore_readiness(
    db: &mut SqliteConnection,
    id: &str,
    selection: &TranscriptSelection,
    pending: bool,
) -> Result<RestoreOriginalReadiness, PersistenceError> {
    use RestoreOriginalReadiness::*;
    if pending {
        return Ok(PreviewPending);
    }
    if selection.original == TranscriptAvailability::Absent {
        return Ok(OriginalAbsent);
    }
    let same_selection = !selection.current_ambiguous
        && sqlx::query_file_scalar!("src/library/same_selection.sql", id)
            .fetch_one(db)
            .await
            .map_err(PersistenceError::new)?;
    Ok(if same_selection {
        AlreadySelected
    } else {
        Ready
    })
}

async fn receipt(
    db: &mut SqliteConnection,
    recording_id: &str,
    candidate_id: &str,
) -> Result<Option<CandidateDecisionReceipt>, PersistenceError> {
    sqlx::query_file!(
        "src/runs/candidates/decision.sql",
        recording_id,
        candidate_id
    )
    .fetch_optional(db)
    .await
    .map_err(PersistenceError::new)?
    .map(|row| {
        let decision = match row.decision.as_str() {
            "accept" => CandidateDecision::Accept,
            "discard" => CandidateDecision::Discard,
            _ => {
                return Err(PersistenceError::new(std::io::Error::other(
                    "invalid candidate decision",
                )));
            }
        };
        Ok(CandidateDecisionReceipt {
            recording_id: recording_id.into(),
            candidate_id: candidate_id.into(),
            decision,
            expected_revision: row.expected_revision,
            resulting_revision: row.resulting_revision,
            finalization_id: row.finalization_id,
            analysis_id: row.analysis_id,
            run_ids: decode(&row.run_ids)?,
        })
    })
    .transpose()
}

#[async_trait]
impl TranscriptDecisionWrites for SqliteStore {
    async fn decide_candidate(
        &self,
        input: &DecideCandidateInput,
    ) -> Result<CandidateDecisionReceipt, DecideCandidateError> {
        use DecideCandidateError::*;
        let id = &input.recording_id;
        let candidate_id = &input.candidate_id;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        if let Some(prior) = receipt(&mut tx, id, candidate_id).await? {
            return if prior.decision == input.decision
                && prior.expected_revision == input.expected_revision
            {
                Ok(prior)
            } else {
                Err(AlreadyDecided)
            };
        }

        let context = context(&mut tx, id).await?.ok_or(NotFound)?;
        if context.revision != input.expected_revision {
            return Err(RevisionConflict {
                actual: context.revision,
            });
        }
        let candidate = candidate(&mut tx, id, &context)
            .await?
            .filter(|candidate| &candidate.id == candidate_id)
            .ok_or(CandidateChanged)?;
        let provenance =
            sqlx::query_file!("src/runs/candidates/decision_provenance.sql", candidate_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(PersistenceError::new)?;
        let run_ids = candidate
            .sources
            .into_iter()
            .filter_map(|source| source.run_id)
            .collect::<Vec<_>>();

        let (decision, resulting_revision) = match input.decision {
            CandidateDecision::Accept => {
                if candidate.state != CandidateState::Ready {
                    return Err(Ineligible(candidate.state));
                }
                let revision = replace_current(&mut tx, id, context.revision)
                    .await?
                    .ok_or(RevisionConflict {
                        actual: context.revision,
                    })?;
                sqlx::query_file!("src/runs/candidates/accept.sql", candidate_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(PersistenceError::new)?;
                ("accept", revision)
            }
            CandidateDecision::Discard => {
                let completed = now();
                sqlx::query_file!("src/runs/candidates/interrupt.sql", candidate_id, completed)
                    .execute(&mut *tx)
                    .await
                    .map_err(PersistenceError::new)?;
                ("discard", context.revision)
            }
        };

        let (finalization_id, analysis_id) = provenance
            .map(|row| (row.finalization_id, row.analysis_id))
            .unwrap_or_default();
        let encoded_runs = encode(&run_ids)?;
        sqlx::query_file!(
            "src/runs/candidates/record_decision.sql",
            id,
            candidate_id,
            decision,
            input.expected_revision,
            resulting_revision,
            finalization_id,
            analysis_id,
            encoded_runs
        )
        .execute(&mut *tx)
        .await
        .map_err(PersistenceError::new)?;

        if !remove_candidate(&mut tx, id, candidate_id).await? {
            return Err(CandidateChanged);
        }
        tx.commit().await.map_err(PersistenceError::new)?;

        Ok(CandidateDecisionReceipt {
            recording_id: id.clone(),
            candidate_id: candidate_id.clone(),
            decision: input.decision,
            expected_revision: input.expected_revision,
            resulting_revision,
            finalization_id,
            analysis_id,
            run_ids,
        })
    }

    async fn restore_original(
        &self,
        input: &RestoreOriginalInput,
    ) -> Result<RestoreOriginalResult, RestoreOriginalError> {
        use RestoreOriginalError::*;
        let id = &input.recording_id;
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(PersistenceError::new)?;
        let selection = selection(&mut tx, id).await?.ok_or(NotFound)?;
        if selection.revision != input.expected_revision {
            return Err(RevisionConflict {
                actual: selection.revision,
            });
        }
        let pending = sqlx::query_file!("src/runs/candidates/get.sql", id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(PersistenceError::new)?
            .is_some();
        match restore_readiness(&mut tx, id, &selection, pending).await? {
            RestoreOriginalReadiness::PreviewPending => return Err(PreviewPending),
            RestoreOriginalReadiness::OriginalAbsent => return Err(OriginalAbsent),
            RestoreOriginalReadiness::AlreadySelected => {
                return Ok(RestoreOriginalResult {
                    revision: selection.revision,
                    changed: false,
                });
            }
            RestoreOriginalReadiness::Ready => {}
        }
        let revision = replace_current(&mut tx, id, selection.revision)
            .await?
            .ok_or(RevisionConflict {
                actual: selection.revision,
            })?;
        sqlx::query_file!("src/library/restore_original.sql", id)
            .execute(&mut *tx)
            .await
            .map_err(PersistenceError::new)?;
        tx.commit().await.map_err(PersistenceError::new)?;
        Ok(RestoreOriginalResult {
            revision,
            changed: true,
        })
    }
}

async fn replace_current(
    db: &mut SqliteConnection,
    id: &str,
    expected_revision: i64,
) -> Result<Option<i64>, PersistenceError> {
    let revision = sqlx::query_file_scalar!(
        "src/runs/candidates/advance_current.sql",
        id,
        expected_revision
    )
    .fetch_optional(&mut *db)
    .await
    .map_err(PersistenceError::new)?;
    if revision.is_some() {
        sqlx::query_file!("src/library/clear_current.sql", id)
            .execute(db)
            .await
            .map_err(PersistenceError::new)?;
    }
    Ok(revision)
}
