use super::*;
use crate::{capture::CaptureStopReason, dictation::InsertionReport};
use chrono::DateTime;
use serde_json::Value;
use std::collections::BTreeSet;

/// Limits per recording, independent of transcript length.
pub const MAX_SOURCE_EVIDENCE: usize = 16;
pub const MAX_RECOVERABLE_RUNS: usize = 16;

#[derive(Deserialize)]
pub struct RecordingEvidenceHeader {
    pub recording_id: String,
    pub source_key: String,
    pub source_kind: String,
    pub capture_mode: Value,
    pub recorded_at: String,
    pub protected: bool,
    #[serde(default)]
    pub transcript_deleted: bool,
    pub current_revision: Option<i64>,
    pub current_ambiguous: bool,
    pub imported_current: bool,
    pub pending_preview_id: Option<String>,
    pub active_run: bool,
    pub partial_capture: bool,
    pub capture_stop: Value,
    pub microphone_requested: bool,
    pub system_requested: bool,
    pub finalization_status: Option<String>,
    pub finalization_failures: bool,
    pub finalization_track_ids: Value,
    pub needs_analysis: bool,
    pub analysis_status: Option<String>,
}

#[derive(Deserialize)]
pub struct ContentSourceFact {
    pub id: String,
    pub kind: Option<String>,
    pub partial: bool,
}

#[derive(Deserialize)]
pub struct CurrentSourceFact {
    pub run_id: String,
    pub source_track_id: Option<String>,
    pub request_track_id: Option<String>,
    pub candidate_id: Option<String>,
    pub completed_at: Option<String>,
    pub full_completion: bool,
    pub has_segments: bool,
    pub decision: Option<String>,
    pub decision_revision: Option<i64>,
    pub decision_runs: Value,
    pub initialization: Value,
}

#[derive(Deserialize)]
pub struct DeliveryFact {
    pub id: String,
    pub receipt_id: Option<String>,
    pub receipt_recording_id: Option<String>,
    pub status: Option<String>,
    pub failed: bool,
    pub insertion: Value,
}

#[derive(Deserialize)]
pub struct UnsettledContentRun {
    pub status: String,
    pub candidate_id: Option<String>,
    pub decided: bool,
}

pub struct RecordingEvidence {
    pub header: RecordingEvidenceHeader,
    pub sources: Vec<ContentSourceFact>,
    pub current: Vec<CurrentSourceFact>,
    pub deliveries: Vec<DeliveryFact>,
    pub unsettled: Vec<UnsettledContentRun>,
}

impl RecordingEvidence {
    pub(in crate::storage::content) fn evaluate(
        self,
        policy: &ContentRetentionPolicy,
        now_ms: i64,
    ) -> EvaluatedContentRecording {
        let header = &self.header;
        let category = self.category();
        let recorded_at = match header.recorded_at.as_str() {
            "" | "unknown" => RetentionRecordingTime::Missing,
            value => parse_timestamp(value).map_or(RetentionRecordingTime::Invalid, |unix_ms| {
                RetentionRecordingTime::Known { unix_ms }
            }),
        };
        let work = self.work(category, now_ms);
        let decision = |kind| {
            let policy_category = category
                .policy_category()
                .or_else(|| header.protected.then_some(ContentCategory::Other))?;
            Some(policy.resolve(
                kind,
                ContentRetentionEvidence {
                    category: policy_category,
                    protected: header.protected,
                    recorded_at_ms: match recorded_at {
                        RetentionRecordingTime::Known { unix_ms } => Some(unix_ms),
                        RetentionRecordingTime::Missing => None,
                        RetentionRecordingTime::Invalid => Some(-1),
                    },
                    work: work.policy_work(),
                },
                now_ms,
            ))
        };
        let audio = decision(ContentKind::Audio);
        let transcript = decision(ContentKind::Transcript);
        EvaluatedContentRecording {
            recording_id: self.header.recording_id,
            category,
            recorded_at,
            protected: self.header.protected,
            current_revision: self.header.current_revision,
            pending_preview_id: self.header.pending_preview_id,
            work,
            audio,
            transcript,
        }
    }

    fn category(&self) -> RetentionRecordingCategory {
        use RetentionRecordingCategory::*;
        let h = &self.header;
        let native = h.source_key.starts_with("parakeet:capture:");
        match (
            h.source_kind.as_str(),
            native,
            h.capture_mode.as_str(),
            self.deliveries.is_empty(),
        ) {
            ("meeting", true, Some("meeting"), true) => NativeMeeting,
            ("meeting", true, Some("dictation"), _) => Dictation,
            ("meeting", true, None, false) if h.capture_mode.is_null() => Dictation,
            ("meeting", false, None, true)
                if h.capture_mode.is_null() && h.source_key.starts_with("macparakeet:meeting:") =>
            {
                ImportedMeeting
            }
            ("file", false, None, true)
                if h.capture_mode.is_null()
                    && (h.source_key.starts_with("file:")
                        || h.source_key.starts_with("macparakeet:file:")) =>
            {
                File
            }
            ("youtube", false, None, true)
                if h.capture_mode.is_null()
                    && (h.source_key.starts_with("youtube:")
                        || h.source_key.starts_with("macparakeet:youtube:")) =>
            {
                YouTube
            }
            (_, _, _, false) | (_, _, Some("meeting" | "dictation"), _) => Contradictory,
            _ => Unknown,
        }
    }

    fn work(&self, category: RetentionRecordingCategory, now_ms: i64) -> ContentWorkEvidence {
        use ContentWorkEvidence::*;
        let h = &self.header;
        if h.active_run {
            return ActiveWork;
        }
        if h.pending_preview_id.is_some() {
            return PendingPreview;
        }
        if h.partial_capture || self.sources.iter().any(|source| source.partial) {
            return IncompleteCapture;
        }
        for (requested, kind) in [
            (h.microphone_requested, "microphone"),
            (h.system_requested, "system"),
        ] {
            if requested
                && !self
                    .sources
                    .iter()
                    .any(|source| source.kind.as_deref() == Some(kind))
            {
                return IncompleteCapture;
            }
        }
        if !h.capture_stop.is_null() {
            match serde_json::from_value::<CaptureStopReason>(h.capture_stop.clone()) {
                Ok(reason) if reason.is_abnormal() => return IncompleteCapture,
                Err(_) => return UnknownWorkflow,
                _ => {}
            }
        }
        for status in [
            h.finalization_status.as_deref(),
            h.analysis_status.as_deref(),
        ] {
            match status {
                None | Some("completed") => {}
                Some("running" | "pending" | "interrupted") => return RecoverableWork,
                Some("failed") => return FailedWork,
                _ => return UnknownWorkflow,
            }
        }
        if h.finalization_failures {
            return FailedWork;
        }
        if h.needs_analysis && h.analysis_status.is_none() {
            return RecoverableWork;
        }
        if self.sources.len() > MAX_SOURCE_EVIDENCE
            || self.current.len() > MAX_SOURCE_EVIDENCE
            || self.unsettled.len() > MAX_RECOVERABLE_RUNS
        {
            return EvidenceLimit;
        }
        if self.deliveries.len() > 1 {
            return AmbiguousDelivery;
        }
        if h.transcript_deleted
            && !h.imported_current
            && !h.current_ambiguous
            && self.current.is_empty()
            && self.unsettled.is_empty()
            && matches!(
                category,
                RetentionRecordingCategory::NativeMeeting | RetentionRecordingCategory::Dictation
            )
        {
            return TranscriptIntentionallyDeleted;
        }
        let proof = match category {
            RetentionRecordingCategory::Unknown => UnknownCategory,
            RetentionRecordingCategory::Contradictory => ContradictoryCategory,
            RetentionRecordingCategory::Dictation if h.current_ambiguous => AmbiguousCurrent,
            RetentionRecordingCategory::Dictation => self.delivery(),
            _ => self.transcription(now_ms),
        };
        let delivery_current =
            matches!(proof, ConfirmedDelivery { .. }).then(|| self.transcription(now_ms));
        let verified_candidate = match delivery_current.as_ref().unwrap_or(&proof) {
            VerifiedTranscription { candidate_id, .. } => Some(candidate_id.as_str()),
            _ => None,
        };
        self.unsettled_reason(verified_candidate).unwrap_or(proof)
    }

    fn unsettled_reason(&self, verified_candidate: Option<&str>) -> Option<ContentWorkEvidence> {
        let mut failed = false;
        for run in &self.unsettled {
            if run.decided
                || (verified_candidate.is_some()
                    && run.candidate_id.as_deref() == verified_candidate)
            {
                continue;
            }
            if run.status == "interrupted" {
                return Some(ContentWorkEvidence::RecoverableWork);
            }
            failed = true;
        }
        failed.then_some(ContentWorkEvidence::FailedWork)
    }

    fn delivery(&self) -> ContentWorkEvidence {
        use ContentWorkEvidence::*;
        let Some(receipt) = self.deliveries.first() else {
            return MissingDelivery;
        };
        if receipt.receipt_id.as_deref() != Some(&receipt.id)
            || receipt.receipt_recording_id.as_deref() != Some(&self.header.recording_id)
        {
            return UnverifiedDelivery;
        }
        if receipt.failed
            || matches!(
                receipt.status.as_deref(),
                Some("cancelled" | "retained_after_failure")
            )
        {
            return FailedDelivery;
        }
        if receipt.status.as_deref() == Some("inserted")
            && serde_json::from_value::<InsertionReport>(receipt.insertion.clone())
                .is_ok_and(|report| report.confirmed())
        {
            return ConfirmedDelivery {
                receipt_id: receipt.id.clone(),
            };
        }
        UnverifiedDelivery
    }

    fn transcription(&self, now_ms: i64) -> ContentWorkEvidence {
        use ContentWorkEvidence::*;
        let h = &self.header;
        if h.current_ambiguous {
            return AmbiguousCurrent;
        }
        if h.imported_current {
            return if self.current.is_empty() {
                UnverifiedLegacyCurrent
            } else {
                ContradictoryCurrent
            };
        }
        let Some(first) = self.current.first() else {
            return MissingCurrent;
        };
        let Some(candidate) = first.candidate_id.as_deref().filter(|id| !id.is_empty()) else {
            return UnverifiedLegacyCurrent;
        };
        let Some(revision) = h.current_revision else {
            return ContradictoryCurrent;
        };
        let expected: BTreeSet<_> = self
            .sources
            .iter()
            .filter(|source| source.kind.as_deref() != Some("playback"))
            .map(|source| source.id.as_str())
            .collect();
        let observed: BTreeSet<_> = self
            .current
            .iter()
            .filter_map(|run| run.source_track_id.as_deref())
            .collect();
        if expected.is_empty()
            || expected != observed
            || observed.len() != self.current.len()
            || self.sources.iter().any(|row| {
                !matches!(
                    row.kind.as_deref(),
                    Some("file" | "system" | "microphone" | "playback")
                )
            })
        {
            return IncompleteCurrentCoverage;
        }
        if h.finalization_status.is_some()
            && !h.finalization_track_ids.as_array().is_some_and(|ids| {
                !ids.is_empty()
                    && ids
                        .iter()
                        .all(|id| id.as_str().is_some_and(|id| expected.contains(id)))
            })
        {
            return IncompleteCurrentCoverage;
        }
        if self.current.iter().any(|run| {
            run.candidate_id.as_deref() != Some(candidate)
                || run.source_track_id != run.request_track_id
                || !run.full_completion
                || !run.has_segments
                || !run
                    .completed_at
                    .as_deref()
                    .and_then(parse_timestamp)
                    .is_some_and(|time| time <= now_ms)
        }) {
            return ContradictoryCurrent;
        }
        let run_ids: BTreeSet<_> = self.current.iter().map(|run| run.run_id.as_str()).collect();
        let matches_runs = |value: &Value| {
            value.as_array().is_some_and(|ids| {
                ids.len() == run_ids.len()
                    && ids
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<BTreeSet<_>>()
                        == run_ids
            })
        };
        let valid_revision =
            |value: Option<i64>| value.is_some_and(|value| value > 0 && value <= revision);
        let initializations = self
            .current
            .iter()
            .filter(|run| !run.initialization.is_null())
            .collect::<Vec<_>>();
        let proved = match (first.decision.as_deref(), initializations.as_slice()) {
            (Some("accept"), []) => {
                valid_revision(first.decision_revision) && matches_runs(&first.decision_runs)
            }
            (None, [run]) => {
                valid_revision(run.initialization["revision"].as_i64())
                    && matches_runs(&run.initialization["run_ids"])
            }
            _ => false,
        };
        if proved {
            VerifiedTranscription {
                candidate_id: candidate.to_owned(),
                run_ids: run_ids.into_iter().map(str::to_owned).collect(),
            }
        } else if first.decision.is_none() && initializations.is_empty() {
            UnverifiedLegacyCurrent
        } else {
            ContradictoryCurrent
        }
    }
}

fn parse_timestamp(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.timestamp_millis())
        .filter(|time| *time >= 0)
}
