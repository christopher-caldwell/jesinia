//! Validation and versioning rules for AI-cleaned transcript text.
//!
//! Cleanup changes wording only. Segment identity, timing and speaker identity
//! are copied from the current transcript and can never come from model output.

use crate::meeting_assistance::MeetingRoute;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const TRANSCRIPT_CLEANUP_PROMPT_VERSION: &str = "transcript-cleanup-v1";
pub const MAX_CLEANUP_SEGMENTS: usize = 20_000;
pub const MAX_CLEANUP_SEGMENT_BYTES: usize = 32 * 1024;
pub const MAX_CLEANUP_INPUT_BYTES: usize = 512 * 1024;
/// Leave room for the JSON envelope inside the provider's bounded output.
pub const MAX_CLEANUP_OUTPUT_BYTES: usize = 448 * 1024;

/// One current, manually corrected transcript row sent for cleanup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupSourceRow {
    pub segment_id: String,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    /// Stable resolved speaker identity: a profile ID, group label, anonymous
    /// attribution or Unknown. Cleanup never changes it.
    pub speaker_id: String,
    pub speaker_label: String,
    /// Current corrected text; the immutable Original and correction history stay separate.
    pub text: String,
}

/// One row of a saved cleanup version. Speaker and timing come from the source row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupRowResult {
    pub segment_id: String,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub speaker_id: String,
    pub speaker_label: String,
    pub base_text: String,
    pub cleaned_text: String,
}

impl CleanupRowResult {
    pub fn changed(&self) -> bool {
        self.base_text != self.cleaned_text
    }

    pub fn removed(&self) -> bool {
        !self.base_text.trim().is_empty() && self.cleaned_text.trim().is_empty()
    }
}

/// A generated cleanup is a separate version over one current-transcript snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupVersion {
    pub id: String,
    pub recording_id: String,
    pub created_at: String,
    pub base_revision: i64,
    /// Recording-wide correction watermark when the source was captured.
    #[serde(default)]
    pub base_correction_sequence: i64,
    pub base_fingerprint: String,
    pub route: MeetingRoute,
    pub prompt_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regenerated_from: Option<String>,
    pub rows: Vec<CleanupRowResult>,
}

impl CleanupVersion {
    pub fn changed_count(&self) -> usize {
        self.rows.iter().filter(|row| row.changed()).count()
    }

    pub fn removed_count(&self) -> usize {
        self.rows.iter().filter(|row| row.removed()).count()
    }

    pub fn is_based_on(&self, revision: i64, correction_sequence: i64, fingerprint: &str) -> bool {
        self.base_revision == revision
            && self.base_correction_sequence == correction_sequence
            && self.base_fingerprint == fingerprint
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupValidationError {
    NoSegments,
    InvalidSource,
    SourceTooLong,
    InvalidOutput,
    SegmentMismatch,
    OutputTooLong,
    InvalidText,
}

impl std::fmt::Display for CleanupValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::NoSegments => "there is no transcript text to clean",
            Self::InvalidSource => "the current transcript cannot be prepared for cleanup",
            Self::SourceTooLong => "the transcript is too long to clean in one request",
            Self::InvalidOutput => "the cleanup model returned invalid output",
            Self::SegmentMismatch => {
                "the cleanup model did not return every transcript segment exactly once"
            }
            Self::OutputTooLong => "the cleaned transcript is too long",
            Self::InvalidText => "the cleaned transcript contains unsupported control characters",
        })
    }
}

impl std::error::Error for CleanupValidationError {}

/// Local keys sent to the model keep internal segment IDs out of provider requests.
pub fn cleanup_prompt_key(index: usize) -> String {
    format!("s{}", index + 1)
}

pub fn validate_cleanup_source(source: &[CleanupSourceRow]) -> Result<(), CleanupValidationError> {
    if source.is_empty() {
        return Err(CleanupValidationError::NoSegments);
    }
    if source.len() > MAX_CLEANUP_SEGMENTS {
        return Err(CleanupValidationError::SourceTooLong);
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut bytes = 0usize;
    for row in source {
        if row.segment_id.trim().is_empty() || !ids.insert(row.segment_id.as_str()) {
            return Err(CleanupValidationError::InvalidSource);
        }
        if row.text.len() > MAX_CLEANUP_SEGMENT_BYTES || row.text.contains('\0') {
            return Err(if row.text.len() > MAX_CLEANUP_SEGMENT_BYTES {
                CleanupValidationError::SourceTooLong
            } else {
                CleanupValidationError::InvalidSource
            });
        }
        bytes = bytes.saturating_add(row.text.len());
        if bytes > MAX_CLEANUP_INPUT_BYTES {
            return Err(CleanupValidationError::SourceTooLong);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CleanupOutput {
    segments: Vec<CleanupReplacement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CleanupReplacement {
    id: String,
    text: String,
}

/// Decode model output against an exact source snapshot. Output supplies text
/// only; speaker identity, timing and immutable IDs come from `source`.
pub fn parse_cleanup_output(
    source: &[CleanupSourceRow],
    value: &Value,
) -> Result<Vec<CleanupRowResult>, CleanupValidationError> {
    validate_cleanup_source(source)?;
    let output: CleanupOutput =
        serde_json::from_value(value.clone()).map_err(|_| CleanupValidationError::InvalidOutput)?;
    if output.segments.len() != source.len() {
        return Err(CleanupValidationError::SegmentMismatch);
    }
    let mut replacements = BTreeMap::new();
    let mut total = 0usize;
    for replacement in output.segments {
        if replacements.contains_key(&replacement.id) {
            return Err(CleanupValidationError::SegmentMismatch);
        }
        let text = replacement.text.trim();
        if text.len() > MAX_CLEANUP_SEGMENT_BYTES {
            return Err(CleanupValidationError::OutputTooLong);
        }
        if text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
        {
            return Err(CleanupValidationError::InvalidText);
        }
        total = total.saturating_add(text.len());
        if total > MAX_CLEANUP_OUTPUT_BYTES {
            return Err(CleanupValidationError::OutputTooLong);
        }
        replacements.insert(replacement.id, text.to_owned());
    }
    let mut rows = Vec::with_capacity(source.len());
    for (index, row) in source.iter().enumerate() {
        let key = cleanup_prompt_key(index);
        let Some(cleaned_text) = replacements.remove(&key) else {
            return Err(CleanupValidationError::SegmentMismatch);
        };
        rows.push(CleanupRowResult {
            segment_id: row.segment_id.clone(),
            start_ms: row.start_ms,
            end_ms: row.end_ms,
            speaker_id: row.speaker_id.clone(),
            speaker_label: row.speaker_label.clone(),
            base_text: row.text.clone(),
            cleaned_text,
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meeting_assistance::MeetingProvider;
    use serde_json::json;

    fn source() -> Vec<CleanupSourceRow> {
        vec![
            CleanupSourceRow {
                segment_id: "internal-seg-1".into(),
                start_ms: Some(0),
                end_ms: Some(2400),
                speaker_id: "profile:maria".into(),
                speaker_label: "María".into(),
                text: "Esto va a Sarah uh importante, eh, para todos.".into(),
            },
            CleanupSourceRow {
                segment_id: "internal-seg-2".into(),
                start_ms: Some(2400),
                end_ms: Some(5200),
                speaker_id: "profile:sarah".into(),
                speaker_label: "Sarah".into(),
                text: "Sarah va a presentar el plan, este, el plan.".into(),
            },
            CleanupSourceRow {
                segment_id: "internal-seg-3".into(),
                start_ms: None,
                end_ms: None,
                speaker_id: "unknown".into(),
                speaker_label: "Unknown speaker".into(),
                text: "um, uh, eh".into(),
            },
        ]
    }

    #[test]
    fn contextual_multilingual_cleanup_keeps_actual_names_fillers_and_repetition_rules() {
        let source = source();
        let output = json!({
            "segments": [
                {"id": "s1", "text": "Esto va a ser importante para todos."},
                {"id": "s2", "text": "Sarah va a presentar el plan."},
                {"id": "s3", "text": ""}
            ]
        });
        let rows = parse_cleanup_output(&source, &output).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].cleaned_text, "Esto va a ser importante para todos.");
        assert_eq!(rows[1].cleaned_text, "Sarah va a presentar el plan.");
        assert_eq!(rows[2].cleaned_text, "");
        assert_eq!(rows[0].base_text, source[0].text);
        // Speaker identity and timing come from the source, never from output.
        for (row, original) in rows.iter().zip(&source) {
            assert_eq!(row.segment_id, original.segment_id);
            assert_eq!(row.start_ms, original.start_ms);
            assert_eq!(row.end_ms, original.end_ms);
            assert_eq!(row.speaker_id, original.speaker_id);
            assert_eq!(row.speaker_label, original.speaker_label);
        }
        assert_eq!(rows[1].speaker_id, "profile:sarah");
        assert_eq!(rows[1].speaker_label, "Sarah");
        assert!(rows.iter().all(|row| row.changed()));
        assert!(rows[2].removed());
        let version = CleanupVersion {
            id: "v1".into(),
            recording_id: "rec-1".into(),
            created_at: "2026-12-31".into(),
            base_revision: 4,
            base_correction_sequence: 9,
            base_fingerprint: "fp".into(),
            route: MeetingRoute {
                provider: MeetingProvider::Claude,
                model: String::new(),
            },
            prompt_version: TRANSCRIPT_CLEANUP_PROMPT_VERSION.into(),
            regenerated_from: None,
            rows,
        };
        assert_eq!(version.changed_count(), 3);
        assert_eq!(version.removed_count(), 1);
        assert!(version.is_based_on(4, 9, "fp"));
        assert!(!version.is_based_on(5, 9, "fp"));
        assert!(!version.is_based_on(4, 10, "fp"));
        // Older saved cleanup JSON without the watermark remains readable.
        let mut legacy = serde_json::to_value(&version).unwrap();
        legacy
            .as_object_mut()
            .unwrap()
            .remove("base_correction_sequence");
        let restored: CleanupVersion = serde_json::from_value(legacy).unwrap();
        assert_eq!(restored.base_correction_sequence, 0);
    }

    #[test]
    fn cleanup_output_must_match_source_keys_exactly() {
        let source = source();
        let cases = [
            json!({"segments":[{"id":"s1","text":"a"},{"id":"s2","text":"b"}]}),
            json!({"segments":[{"id":"s1","text":"a"},{"id":"s2","text":"b"},{"id":"s3","text":"c"},{"id":"s4","text":"d"}]}),
            json!({"segments":[{"id":"s1","text":"a"},{"id":"s1","text":"b"},{"id":"s3","text":"c"}]}),
            json!({"segments":[{"id":"internal-seg-1","text":"a"},{"id":"s2","text":"b"},{"id":"s3","text":"c"}]}),
            json!({"segments":[{"id":"s1","text":"a"},{"id":"s2","text":"b"},{"id":"s3","text":"c","extra":true}]}),
            json!({"segments":[{"id":"s1","text":"a"},{"id":"s2","text":"b"},{"id":"s3","text":"c"}],"extra":1}),
            json!({"segments":[{"id":"s1","text":"a"},{"id":"s2","text":"b"},{"id":"s3","text":"c\0"}]}),
        ];
        for output in cases {
            assert!(parse_cleanup_output(&source, &output).is_err(), "{output}");
        }
        assert_eq!(
            parse_cleanup_output(&source, &json!({"segments":[{"id":"s1","text":"a"},{"id":"s2","text":"b"},{"id":"s3","text":"c"}]})).unwrap().len(),
            3
        );
        assert_eq!(
            parse_cleanup_output(&source, &json!({"wrong":[]})).unwrap_err(),
            CleanupValidationError::InvalidOutput
        );
    }

    #[test]
    fn source_validation_rejects_empty_duplicate_and_oversized_rows() {
        assert_eq!(
            validate_cleanup_source(&[]).unwrap_err(),
            CleanupValidationError::NoSegments
        );
        let mut duplicate = source();
        duplicate[1].segment_id = duplicate[0].segment_id.clone();
        assert_eq!(
            validate_cleanup_source(&duplicate).unwrap_err(),
            CleanupValidationError::InvalidSource
        );
        let mut huge = source();
        huge[0].text = "a".repeat(MAX_CLEANUP_SEGMENT_BYTES + 1);
        assert_eq!(
            validate_cleanup_source(&huge).unwrap_err(),
            CleanupValidationError::SourceTooLong
        );
        let mut output = json!({"segments":[
            {"id":"s1","text":"a"},
            {"id":"s2","text":"b"},
            {"id":"s3","text":"c"}
        ]});
        output["segments"][0]["text"] = json!("a".repeat(MAX_CLEANUP_SEGMENT_BYTES + 1));
        assert_eq!(
            parse_cleanup_output(&source(), &output).unwrap_err(),
            CleanupValidationError::OutputTooLong
        );
    }
}
