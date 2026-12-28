use super::{LibraryService, RecordingDetail, ShowRecordingError};
use parakeet_domain::{
    Correction, SpeakerProfile, TrackKind,
    corrections::{SpeakerOverride, resolve},
};
use serde::Serialize;
use std::collections::HashMap;

operation_error!(ExportJsonlError,sources{Read:ShowRecordingError=>"nested",Encode:serde_json::Error=>"encoding"},values{});

#[derive(Serialize)]
struct Turn<'a> {
    start: String,
    end: String,
    source: &'static str,
    speaker: &'a str,
    text: &'a str,
}

impl LibraryService {
    /// Export the full corrected Current transcript for local use by an agent.
    pub async fn export_jsonl(
        &self,
        id: &str,
        profiles: &[SpeakerProfile],
    ) -> Result<String, ExportJsonlError> {
        let detail = self.show(id).await?;
        Ok(jsonl(&detail, profiles)?)
    }
}

fn jsonl(
    detail: &RecordingDetail,
    profiles: &[SpeakerProfile],
) -> Result<String, serde_json::Error> {
    let names: HashMap<_, _> = profiles
        .iter()
        .map(|profile| (profile.id.as_str(), profile.name.as_str()))
        .collect();
    let tracks: HashMap<_, _> = detail
        .tracks
        .iter()
        .map(|track| (track.id.as_str(), &track.kind))
        .collect();
    let attributions: HashMap<_, _> = detail
        .attributions
        .iter()
        .map(|attribution| (attribution.segment_id.as_str(), attribution))
        .collect();
    let mut histories = HashMap::<_, Vec<Correction>>::new();
    for correction in &detail.corrections {
        histories
            .entry(correction.segment_id.as_str())
            .or_default()
            .push(correction.clone());
    }

    let mut anonymous = HashMap::new();
    let mut output = String::new();
    for segment in &detail.segments {
        let correction = histories
            .get(segment.id.as_str())
            .map(|history| resolve(&segment.id, history))
            .unwrap_or_default();
        let track = segment.track_id.as_deref();
        let source = match track.and_then(|id| tracks.get(id)) {
            Some(TrackKind::Microphone) => "Microphone",
            Some(TrackKind::System) => "System audio",
            Some(TrackKind::File) => "Audio file",
            Some(TrackKind::Playback) => "Playback mix",
            None => "Unresolved source",
        };
        let speaker = match correction.speaker.as_ref() {
            Some(SpeakerOverride::Profile(id)) => {
                names.get(id.as_str()).copied().unwrap_or("Unknown")
            }
            Some(SpeakerOverride::Unknown) => "Unknown",
            None => {
                let attribution = attributions.get(segment.id.as_str());
                if let (Some(track), Some(attribution)) = (track, attribution)
                    && tracks.contains_key(track)
                    && attribution.state == "anonymous_model_attribution"
                    && let [voice] = attribution.anonymous_speakers.as_slice()
                {
                    let number = anonymous.len() + 1;
                    anonymous
                        .entry((track, voice.as_str()))
                        .or_insert_with(|| format!("Anonymous speaker {number}"))
                        .as_str()
                } else {
                    "Unknown"
                }
            }
        };
        let line = serde_json::to_string(&Turn {
            start: timestamp(segment.start_ms),
            end: timestamp(segment.end_ms),
            source,
            speaker,
            text: correction.text.as_deref().unwrap_or(&segment.text),
        })?;
        output.push_str(&line);
        output.push('\n');
    }
    Ok(output)
}

fn timestamp(ms: Option<i64>) -> String {
    let Some(ms) = ms.filter(|ms| *ms >= 0) else {
        return "Untimed".into();
    };
    let seconds = ms / 1000;
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}.{:03}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            ms % 1000
        )
    } else {
        format!("{:02}:{:02}.{:03}", seconds / 60, seconds % 60, ms % 1000)
    }
}
