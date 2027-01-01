use clap::{Args, Subcommand};
use jesinia_application::transcripts::*;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Subcommand)]
pub(super) enum TranscriptCommand {
    /// Inspect Current, Original, and the exact pending Preview.
    Inspect {
        recording_id: String,
        /// Offset within Preview segments, ordered by source and time.
        #[arg(long, default_value_t = 0)]
        offset: u32,
        /// Offset within each list of correction target IDs.
        #[arg(long, default_value_t = 0)]
        correction_offset: u32,
        /// Maximum Preview rows and maximum IDs per correction list.
        #[arg(long, default_value_t = 40, value_parser = clap::value_parser!(u32).range(1..=500))]
        limit: u32,
    },
    /// Read the original and saved correction history for a retained turn.
    History {
        recording_id: String,
        segment_id: String,
        #[arg(long, default_value_t = 0)]
        offset: u32,
        /// Use the impact scope for accepting this Preview.
        #[arg(long, conflicts_with = "before_restore")]
        candidate_id: Option<String>,
        /// Use the impact scope for restoring Original.
        #[arg(long)]
        before_restore: bool,
    },
    /// Select the exact ready Preview as Current at the inspected revision.
    Accept(CandidateArgs),
    /// Release the exact Preview at the inspected revision.
    Discard(CandidateArgs),
    /// Select the stored Original as Current at the inspected revision.
    RestoreOriginal {
        recording_id: String,
        #[arg(long, value_parser = clap::value_parser!(i64).range(0..))]
        expected_revision: i64,
    },
}

#[derive(Args)]
pub(super) struct CandidateArgs {
    recording_id: String,
    candidate_id: String,
    #[arg(long, value_parser = clap::value_parser!(i64).range(0..))]
    expected_revision: i64,
}

impl TranscriptCommand {
    pub(super) async fn execute(
        self,
        service: &TranscriptDecisionService,
    ) -> anyhow::Result<Value> {
        let decision = match self {
            Self::Inspect {
                recording_id,
                offset,
                correction_offset,
                limit,
            } => {
                let page = PreviewPage { offset, limit };
                let result = service.inspect_page(&recording_id, page).await?;
                let preview = result.preview.as_ref().map(|preview| {
                    let attempts: Vec<_> = preview
                        .attempts
                        .iter()
                        .map(|attempt| json!({"run": attempt.run, "segments": attempt.segments}))
                        .collect();
                    let shown: usize = preview
                        .attempts
                        .iter()
                        .map(|attempt| attempt.segments.len())
                        .sum();
                    let next = offset as usize + shown;
                    json!({
                        "candidate": preview.candidate,
                        "blockers": preview.blockers,
                        "attempts": attempts,
                        "impact": impact(&preview.impact, correction_offset, limit),
                        "page": { "offset": offset, "limit": limit, "next_offset":
                            (next < preview.impact.segment_count).then_some(next) }
                    })
                });
                return Ok(json!({
                    "recording_id": recording_id,
                    "selection": result.selection,
                    "current": impact(&result.current, correction_offset, limit),
                    "original": impact(&result.original, correction_offset, limit),
                    "preview": preview,
                    "restore": result.restore,
                    "retained_correction_targets": result.retained_correction_targets.iter().skip(correction_offset as usize).take(limit as usize).collect::<Vec<_>>(),
                    "retained_correction_target_count": result.retained_correction_targets.len(),
                    "correction_page": { "offset": correction_offset, "limit": limit }
                }));
            }
            Self::History {
                recording_id,
                segment_id,
                offset,
                candidate_id,
                before_restore,
            } => {
                let selection = service
                    .inspect_page(
                        &recording_id,
                        PreviewPage {
                            offset: 0,
                            limit: 1,
                        },
                    )
                    .await?
                    .selection;
                let scope = if let Some(candidate_id) = candidate_id {
                    RetainedCorrectionScope::BeforeAccept { candidate_id }
                } else if before_restore {
                    RetainedCorrectionScope::BeforeRestore
                } else {
                    RetainedCorrectionScope::OutsideCurrent
                };
                let history = service
                    .retained_correction_history(RetainedCorrectionInput {
                        recording_id,
                        segment_id,
                        selection,
                        scope,
                        offset,
                    })
                    .await?;
                return Ok(json!({
                    "segment_id": history.segment_id, "original_text": history.original_text,
                    "original_speaker_claim": history.original_speaker_claim, "start_ms": history.start_ms,
                    "resolved": history.resolved, "speaker_name": history.speaker_name,
                    "offset": history.offset, "total_events": history.total_events,
                    "events": history.events.iter().map(|event| json!({
                        "correction": event.correction, "effect": format!("{:?}", event.effect),
                        "speaker_name": event.speaker_name,
                    })).collect::<Vec<_>>(),
                }));
            }
            Self::Accept(args) => (args, CandidateDecision::Accept),
            Self::Discard(args) => (args, CandidateDecision::Discard),
            Self::RestoreOriginal {
                recording_id,
                expected_revision,
            } => {
                return super::value(
                    service
                        .restore_original(RestoreOriginalInput {
                            recording_id,
                            expected_revision,
                        })
                        .await?,
                );
            }
        };
        let (args, decision) = decision;
        super::value(
            service
                .decide_candidate(DecideCandidateInput {
                    recording_id: args.recording_id,
                    candidate_id: args.candidate_id,
                    expected_revision: args.expected_revision,
                    decision,
                })
                .await?,
        )
    }
}

fn impact(impact: &TranscriptSelectionImpact, offset: u32, limit: u32) -> Value {
    let newly_unresolved = &impact.newly_unresolved_correction_targets;
    let unresolved = &impact.unresolved_correction_targets;
    let page_ids = |ids: &[String]| {
        let start = (offset as usize).min(ids.len());
        let end = (start + limit as usize).min(ids.len());
        json!(&ids[start..end])
    };
    let newly_unresolved_ids = newly_unresolved.iter().collect::<HashSet<_>>();
    let already_unresolved: Vec<_> = unresolved
        .iter()
        .filter(|id| !newly_unresolved_ids.contains(id))
        .skip(offset as usize)
        .take(limit as usize)
        .collect();
    json!({
        "segment_count": impact.segment_count,
        "applicable_correction_targets": impact.applicable_correction_targets,
        "unresolved_correction_count": impact.unresolved_correction_count(),
        "newly_unresolved_correction_count": newly_unresolved.len(),
        "already_unresolved_correction_count": unresolved.len() - newly_unresolved.len(),
        "unresolved_correction_targets": page_ids(unresolved),
        "newly_unresolved_correction_targets": page_ids(newly_unresolved),
        "already_unresolved_correction_targets": already_unresolved,
    })
}

pub(super) fn error_kind(error: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    if let Some(error) = error.downcast_ref::<ReadRetainedCorrectionError>() {
        return Some(match error {
            ReadRetainedCorrectionError::NotFound => "not_found",
            ReadRetainedCorrectionError::SelectionChanged => "conflict",
            ReadRetainedCorrectionError::Persistence(_) => "persistence",
        });
    }
    if let Some(error) = error.downcast_ref::<DecideCandidateError>() {
        return Some(match error {
            DecideCandidateError::NotFound => "not_found",
            DecideCandidateError::RevisionConflict { .. } => "revision_conflict",
            DecideCandidateError::CandidateChanged => "candidate_changed",
            DecideCandidateError::AlreadyDecided => "already_decided",
            DecideCandidateError::Ineligible(_) => "ineligible_preview",
            DecideCandidateError::Persistence(_) => "persistence",
        });
    }
    if let Some(error) = error.downcast_ref::<RestoreOriginalError>() {
        return Some(match error {
            RestoreOriginalError::NotFound => "not_found",
            RestoreOriginalError::RevisionConflict { .. } => "revision_conflict",
            RestoreOriginalError::PreviewPending => "preview_pending",
            RestoreOriginalError::OriginalAbsent => "original_absent",
            RestoreOriginalError::Persistence(_) => "persistence",
        });
    }
    error
        .downcast_ref::<InspectTranscriptError>()
        .map(|error| match error {
            InspectTranscriptError::NotFound => "not_found",
            InspectTranscriptError::Persistence(_) => "persistence",
        })
}

pub(super) fn error_details(error: &(dyn std::error::Error + 'static)) -> Option<Value> {
    match error.downcast_ref::<DecideCandidateError>() {
        Some(DecideCandidateError::RevisionConflict { actual }) => {
            return Some(json!({"actual_revision": actual}));
        }
        Some(DecideCandidateError::Ineligible(state)) => return Some(json!({"state": state})),
        _ => {}
    }
    match error.downcast_ref::<RestoreOriginalError>() {
        Some(RestoreOriginalError::RevisionConflict { actual }) => {
            Some(json!({"actual_revision": actual}))
        }
        _ => None,
    }
}

pub(super) fn add_publication(result: &mut Value, publication: &Option<TranscriptDisposition>) {
    if let Some(publication) = publication {
        result["transcript_publication"] = json!(publication);
    }
}
