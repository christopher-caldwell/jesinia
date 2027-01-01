//! Prepared reader data. Raw evidence stays in RecordingDetail.
mod reading;
use jesinia_application::{
    RecordingDetail,
    capture::{CaptureDuration, CaptureRecordingInput},
    meeting::RecordMeetingInput,
    playback::ReaderSpeaker,
};
use jesinia_domain::corrections::{CorrectionHistory, CorrectionState, SpeakerOverride};
use jesinia_domain::{AudioPreferences, Recording, ValidationError};
pub use reading::{Paragraph, ReadingVoice};
use std::{collections::HashMap, ops::Deref, rc::Rc};

pub mod capture_health;
pub mod people;
mod speaker_evidence;
pub use speaker_evidence::speaker_number;

pub struct Document {
    detail: RecordingDetail,
    pub analysis: Result<Option<jesinia_application::analysis::MeetingAnalysis>, String>,
    pub capture_warnings: Vec<String>,
    pub row_corrections: Vec<CorrectionState>,
    pub row_attributions: Vec<Option<usize>>,
    pub row_word_indices: Vec<Vec<usize>>,
    folded: Vec<String>,
    playback_rows: Vec<PlaybackRow>,
    pub paragraphs: Vec<Paragraph>,
}
struct PlaybackRow {
    start: i64,
    end: i64,
    row: usize,
    longest_through_here: usize,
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
        let mut histories = HashMap::<_, CorrectionHistory>::new();
        for event in detail.corrections.iter().rev() {
            let target = event.segment_id.as_str();
            if rows.contains_key(target) {
                histories.entry(target).or_default().visit(event);
            }
        }
        let states = histories
            .into_iter()
            .map(|(target, history)| (target, history.finish()))
            .collect::<HashMap<_, _>>();
        let corrections = detail
            .segments
            .iter()
            .map(|segment| states.get(segment.id.as_str()).cloned().unwrap_or_default())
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
                let plan: jesinia_application::analysis::MeetingAnalysis =
                    serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
                plan.validate().map_err(|e| e.to_string())?;
                Ok(plan)
            })
            .transpose();
        let mut playback_rows: Vec<_> = detail
            .segments
            .iter()
            .enumerate()
            .filter_map(|(row, segment)| {
                let (start, end) = jesinia_application::playback::recording_interval(segment)?;
                Some(PlaybackRow {
                    start,
                    end,
                    row,
                    longest_through_here: 0,
                })
            })
            .collect();
        playback_rows.sort_by_key(|row| (row.start, row.row));
        let mut longest = 0;
        for i in 0..playback_rows.len() {
            if playback_rows[i].end > playback_rows[longest].end {
                longest = i;
            }
            playback_rows[i].longest_through_here = longest;
        }
        let capture_warnings = capture_health::recording_warnings(&detail);
        let mut document = Self {
            detail,
            capture_warnings,
            analysis,
            row_corrections: corrections,
            row_attributions,
            row_word_indices,
            folded,
            playback_rows,
            paragraphs: Vec::new(),
        };
        document.paragraphs = document.prepare_paragraphs();
        document
    }
    pub fn row_playing_at(&self, ms: i64) -> Option<usize> {
        let index = self
            .playback_rows
            .partition_point(|row| row.start <= ms)
            .checked_sub(1)?;
        let row = &self.playback_rows[index];
        let covered = if ms < row.end {
            row
        } else {
            &self.playback_rows[row.longest_through_here]
        };
        (ms < covered.end).then_some(covered.row)
    }

    pub fn speaker_provenance(&self, index: usize) -> ReaderSpeaker<'_> {
        match &self.row_corrections[index].speaker {
            Some(SpeakerOverride::Profile(profile_id)) => {
                ReaderSpeaker::ManualProfile { profile_id }
            }
            Some(SpeakerOverride::Unknown) => ReaderSpeaker::ManualUnknown,
            Some(SpeakerOverride::Group(label)) => ReaderSpeaker::ManualGroup { label },
            None => {
                let segment = &self.segments[index];
                let imported = segment.run_id.starts_with("import:");
                if let Some(label) = segment.speaker_claim.as_deref().filter(|_| imported) {
                    ReaderSpeaker::ImportedUnverified { label }
                } else if self.row_attributions[index]
                    .is_some_and(|i| self.attributions[i].state == "anonymous_model_attribution")
                {
                    ReaderSpeaker::AnonymousModel
                } else {
                    ReaderSpeaker::Unknown
                }
            }
        }
    }

    pub fn timing_confidence(&self, index: usize) -> &'static str {
        let segment = &self.segments[index];
        if jesinia_application::playback::recording_interval(segment).is_some() {
            if segment.run_id.starts_with("import:") {
                "imported_recording_clock"
            } else {
                "recording_clock"
            }
        } else if matches!(
            (segment.evidence["local_start_ms"].as_i64(), segment.evidence["local_end_ms"].as_i64()),
            (Some(start), Some(end)) if start >= 0 && end > start
        ) {
            "source_local_only"
        } else {
            "unavailable"
        }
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
        && !jesinia_application::meeting_assistance::is_meeting(recording)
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
    duration: CaptureDuration,
) -> Result<RecordMeetingInput, ValidationError> {
    let sources = preferences.meeting_audio_sources;
    let microphone_uid = if sources.includes_microphone() {
        let available = devices["devices"].as_array().ok_or_else(|| {
            ValidationError("Couldn’t check microphones before starting the meeting".into())
        })?;
        Some(
            preferences
                .meeting_microphone(|uid| {
                    available
                        .iter()
                        .any(|device| device["uid"].as_str() == Some(uid))
                })
                .ok_or_else(|| {
                    ValidationError(
                        "Choose or connect a preferred or backup microphone before recording"
                            .into(),
                    )
                })?
                .to_owned(),
        )
    } else {
        None
    };
    // Only the preferred input has a backup; a backup chosen because it was missing does not.
    let backup_microphone_uid = microphone_uid
        .as_ref()
        .filter(|uid| preferences.microphone_uid.as_ref() == Some(*uid))
        .and(preferences.meeting_backup_microphone_uid.clone())
        .filter(|backup| microphone_uid.as_ref() != Some(backup));
    Ok(RecordMeetingInput {
        capture: CaptureRecordingInput {
            microphone_uid,
            backup_microphone_uid,
            system_audio: sources.includes_system(),
            title,
            duration,
            app_fallback_title: false,
            final_transcription: None,
            release: None,
        },
        transcribe_after_stop: preferences.transcribe_meetings_after_stop,
        analyze_speakers: preferences.analyze_meetings_after_stop,
        recognition: preferences.meeting_recognition.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_meeting_resolves_only_the_configured_available_input() {
        let mut saved = AudioPreferences {
            microphone_uid: Some("input-z".into()),
            meeting_backup_microphone_uid: Some("input-a".into()),
            ..Default::default()
        };
        let request = |saved: &AudioPreferences, devices| {
            saved_meeting(saved, &devices, "Test".into(), CaptureDuration::UserStopped)
        };
        let both = request(
            &saved,
            serde_json::json!({
                "devices":[{"uid":"unconfigured","is_default":true},{"uid":"input-a"},{"uid":"input-z"}]
            }),
        )
        .unwrap();
        assert_eq!(both.capture.microphone_uid.as_deref(), Some("input-z"));
        assert_eq!(
            both.capture.backup_microphone_uid.as_deref(),
            Some("input-a")
        );
        both.capture.validate().unwrap();
        let backup = request(&saved, serde_json::json!({"devices":[{"uid":"input-a"}]})).unwrap();
        assert_eq!(backup.capture.microphone_uid.as_deref(), Some("input-a"));
        assert!(backup.capture.backup_microphone_uid.is_none());
        assert!(backup.capture.system_audio);
        assert!(
            request(
                &saved,
                serde_json::json!({"devices":[{"uid":"unconfigured","is_default":true}]})
            )
            .is_err()
        );
        let unplugged =
            request(&saved, serde_json::json!({"devices":[{"uid":"input-z"}]})).unwrap();
        assert_eq!(
            unplugged.capture.backup_microphone_uid.as_deref(),
            Some("input-a")
        );
        saved.meeting_audio_sources = jesinia_domain::MeetingAudioSources::System;
        let system = request(&saved, serde_json::Value::Null).unwrap();
        assert!(system.capture.microphone_uid.is_none());
        assert!(system.capture.system_audio);
    }

    #[test]
    fn saved_meeting_carries_only_an_opted_in_recognition_setup() {
        use jesinia_domain::recognition::{
            AnalysisModel, MatchPolicy, RecognitionConfig, ReferenceScoring,
        };
        let mut saved = AudioPreferences {
            meeting_audio_sources: jesinia_domain::MeetingAudioSources::System,
            transcribe_meetings_after_stop: true,
            analyze_meetings_after_stop: true,
            ..Default::default()
        };
        let request = |saved: &AudioPreferences| {
            saved_meeting(
                saved,
                &serde_json::Value::Null,
                "Test".into(),
                CaptureDuration::UserStopped,
            )
            .unwrap()
        };
        assert_eq!(request(&saved).recognition, None);
        saved.meeting_recognition = Some(RecognitionConfig {
            version: 1,
            embedding: AnalysisModel {
                id: "model".into(),
                revision: "1".into(),
            },
            scoring: ReferenceScoring::Mean,
            policy: MatchPolicy {
                minimum_score: 0.5,
                minimum_margin: 0.1,
                minimum_examples: 2,
            },
            single_candidate_minimum_score: None,
        });
        assert_eq!(request(&saved).recognition, saved.meeting_recognition);
        saved.set_after_stop(true, false);
        saved.set_after_stop(true, true);
        assert_eq!(request(&saved).recognition, None);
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
