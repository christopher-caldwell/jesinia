//! Prepared reader data. Raw evidence stays in RecordingDetail.
mod reading;
pub use reading::{Paragraph, ReadingVoice};

use parakeet_application::{
    RecordingDetail, capture::CaptureRecordingInput, meeting::RecordMeetingInput,
};
use parakeet_domain::corrections::{self, CorrectionState};
use parakeet_domain::{AudioPreferences, Recording, ValidationError};
use std::{collections::HashMap, ops::Deref, rc::Rc};

pub struct Document {
    detail: RecordingDetail,
    pub analysis: Result<Option<parakeet_application::analysis::MeetingAnalysis>, String>,
    pub row_corrections: Vec<CorrectionState>,
    pub row_attributions: Vec<Option<usize>>,
    pub row_word_indices: Vec<Vec<usize>>,
    folded: Vec<String>,
    pub paragraphs: Vec<Paragraph>,
}
impl Deref for Document {
    type Target = RecordingDetail;
    fn deref(&self) -> &Self::Target {
        &self.detail
    }
}
impl Document {
    /// Called in the existing background application task, never during rendering.
    pub fn new(detail: RecordingDetail) -> Self {
        let mut attributions = HashMap::new();
        for (i, attribution) in detail.attributions.iter().enumerate() {
            // Match the prior reader's first-claim semantics if malformed input repeats an ID.
            attributions
                .entry(attribution.segment_id.as_str())
                .or_insert(i);
        }
        let row_attributions = detail
            .segments
            .iter()
            .map(|s| attributions.get(s.id.as_str()).copied())
            .collect();
        let rows: HashMap<_, _> = detail
            .segments
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id.as_str(), i))
            .collect();
        let mut row_word_indices = vec![Vec::new(); detail.segments.len()];
        for (i, word) in detail.word_attributions.iter().enumerate() {
            if let Some(row) = rows.get(word.segment_id.as_str()) {
                let indices = &mut row_word_indices[*row];
                // The expanded reader displays at most 100 words per row, as before.
                // Raw evidence remains complete in detail.word_attributions.
                if indices.len() < 100 {
                    indices.push(i);
                }
            }
        }
        let corrections = detail
            .segments
            .iter()
            .map(|s| corrections::resolve(&s.id, &detail.corrections))
            .collect::<Vec<_>>();
        let folded = detail
            .segments
            .iter()
            .zip(&corrections)
            .map(|(s, c)| c.text.as_deref().unwrap_or(&s.text).to_lowercase())
            .collect();
        let analysis = detail
            .recording
            .metadata
            .get("meeting_analysis")
            .filter(|v| !v.is_null())
            .map(|v| {
                let plan: parakeet_application::analysis::MeetingAnalysis =
                    serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
                plan.validate().map_err(|e| e.to_string())?;
                Ok(plan)
            })
            .transpose();
        let mut document = Self {
            detail,
            analysis,
            row_corrections: corrections,
            row_attributions,
            row_word_indices,
            folded,
            paragraphs: Vec::new(),
        };
        document.paragraphs = document.prepare_paragraphs();
        document
    }
    pub fn text(&self, index: usize) -> &str {
        self.row_corrections[index]
            .text
            .as_deref()
            .unwrap_or(&self.segments[index].text)
    }
    pub fn matching(&self, query: &str) -> Rc<Vec<usize>> {
        let query = query.to_lowercase();
        Rc::new(
            self.folded
                .iter()
                .enumerate()
                .filter_map(|(i, text)| (query.is_empty() || text.contains(&query)).then_some(i))
                .collect(),
        )
    }
}

/// Native dictations historically use the meeting container. Match only the
/// generated source title, never a user rename or an imported meeting title.
pub fn is_dictation(recording: &Recording) -> bool {
    recording.source_kind == "meeting"
        && !parakeet_application::meeting_assistance::is_meeting(recording)
}

pub fn recent_meetings(recordings: Vec<Recording>) -> Vec<Recording> {
    recordings
        .into_iter()
        .filter(|recording| recording.source_kind == "meeting" && !is_dictation(recording))
        .take(5)
        .collect()
}

/// Translate the saved recording form into the same request in either entry point.
pub fn saved_meeting(
    preferences: &AudioPreferences,
    devices: &serde_json::Value,
    title: String,
    maximum_seconds: u64,
) -> Result<RecordMeetingInput, ValidationError> {
    let sources = preferences.meeting_audio_sources;
    let microphone_uid = if sources.includes_microphone() {
        let available = devices["devices"].as_array().ok_or_else(|| {
            ValidationError("Couldn’t check microphones before starting the meeting".into())
        })?;
        Some(preferences
            .meeting_microphone(|uid| available.iter().any(|device| device["uid"].as_str() == Some(uid)))
            .ok_or_else(|| ValidationError("Choose or connect a preferred or backup microphone before recording".into()))?
            .to_owned())
    } else {
        None
    };
    Ok(RecordMeetingInput {
        capture: CaptureRecordingInput {
            microphone_uid,
            system_audio: sources.includes_system(),
            title,
            maximum_seconds,
            app_fallback_title: false,
            final_transcription: None,
            release: None,
        },
        transcribe_after_stop: preferences.transcribe_meetings_after_stop,
        analyze_speakers: preferences.analyze_meetings_after_stop,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_meeting_resolves_only_the_configured_available_input() {
        let mut saved = AudioPreferences {
            microphone_uid: Some("airpods".into()),
            meeting_backup_microphone_uid: Some("webcam".into()),
            ..Default::default()
        };
        let request = |saved: &AudioPreferences, devices| {
            saved_meeting(saved, &devices, "Test".into(), 30)
        };
        let both = request(&saved, serde_json::json!({
            "devices":[{"uid":"webcam","is_default":true},{"uid":"airpods","is_default":false}]
        })).unwrap();
        assert_eq!(both.capture.microphone_uid.as_deref(), Some("airpods"));
        let backup = request(&saved, serde_json::json!({"devices":[{"uid":"webcam"}]})).unwrap();
        assert_eq!(backup.capture.microphone_uid.as_deref(), Some("webcam"));
        assert!(backup.capture.system_audio);
        assert!(request(&saved, serde_json::json!({"devices":[{"uid":"other","is_default":true}]})).is_err());
        saved.meeting_audio_sources = parakeet_domain::MeetingAudioSources::System;
        let system = request(&saved, serde_json::Value::Null).unwrap();
        assert!(system.capture.microphone_uid.is_none());
        assert!(system.capture.system_audio);
    }

    #[test]
    fn recent_meetings_skip_native_dictations_even_when_renamed() {
        let mut r = Recording {
            id: "1".into(),
            source_key: "parakeet:capture:1".into(),
            source_kind: "meeting".into(),
            source_title: "Dictation 2026-10-01T13:30:00Z".into(),
            title_override: Some("Notes".into()),
            generated_title: None,
            created_at: String::new(),
            duration_ms: None,
            metadata: serde_json::Value::Null,
        };
        assert!(recent_meetings(vec![r.clone()]).is_empty());
        r.source_key = "macparakeet:meeting:1".into();
        assert!(!is_dictation(&r));
        r.source_key = "parakeet:capture:1".into();
        r.source_title = "Dictation planning".into();
        assert_eq!(recent_meetings(vec![r]).len(), 1);
    }
}
