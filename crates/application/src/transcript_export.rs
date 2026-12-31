use super::{LibraryService, RecordingDetail, ShowRecordingError};
use jesinia_domain::{
    Correction, SpeakerProfile, TrackKind,
    corrections::{SpeakerOverride, resolve},
};
use serde::Serialize;
use std::collections::HashMap;

operation_error!(ExportJsonlError,sources{Read:ShowRecordingError=>"nested",Encode:serde_json::Error=>"encoding"},values{});
operation_error!(ExportXmlError,sources{Read:ShowRecordingError=>"nested"},values{UnsupportedCharacter=>"invalid_input"});

#[derive(Serialize)]
struct Turn<'a> {
    start: String,
    end: String,
    source: &'static str,
    speaker: &'a str,
    /// Present when `speaker` is a label that is not a person's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    speaker_kind: Option<&'static str>,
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
        Ok(render_jsonl(&detail, profiles)?.0)
    }

    /// Export the same corrected turns as XML 1.0.
    pub async fn export_xml(
        &self,
        id: &str,
        profiles: &[SpeakerProfile],
    ) -> Result<String, ExportXmlError> {
        let detail = self.show(id).await?;
        let mut output = String::from("<transcript>\n");
        for_each_turn(&detail, profiles, |turn| {
            output.push_str("<turn");
            for (key, value) in [
                ("start", turn.start.as_str()),
                ("end", turn.end.as_str()),
                ("source", turn.source),
                ("speaker", turn.speaker),
            ] {
                output.push(' ');
                output.push_str(key);
                output.push_str("=\"");
                append_xml(&mut output, value, true)?;
                output.push('"');
            }
            if let Some(kind) = turn.speaker_kind {
                output.push_str(" speaker_kind=\"");
                output.push_str(kind);
                output.push('"');
            }
            output.push('>');
            append_xml(&mut output, turn.text, false)?;
            output.push_str("</turn>\n");
            Ok::<_, ExportXmlError>(())
        })?;
        output.push_str("</transcript>\n");
        Ok(output)
    }
}

/// Render from an already checked Current detail. Also report whether any
/// corrected turn contains readable text.
pub(crate) fn render_jsonl(
    detail: &RecordingDetail,
    profiles: &[SpeakerProfile],
) -> Result<(String, bool), serde_json::Error> {
    let mut output = String::new();
    let mut has_text = false;
    for_each_turn(detail, profiles, |turn| {
        has_text |= !turn.text.trim().is_empty();
        output.push_str(&serde_json::to_string(&turn)?);
        output.push('\n');
        Ok::<_, serde_json::Error>(())
    })?;
    Ok((output, has_text))
}

fn for_each_turn<E>(
    detail: &RecordingDetail,
    profiles: &[SpeakerProfile],
    mut visit: impl FnMut(Turn<'_>) -> Result<(), E>,
) -> Result<(), E> {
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
        let mut group_name = None;
        let speaker = match correction.speaker.as_ref() {
            Some(SpeakerOverride::Group(label)) => {
                group_name.insert(format!("Group: {label}")).as_str()
            }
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
        let speaker_kind =
            matches!(correction.speaker, Some(SpeakerOverride::Group(_))).then_some("group");
        visit(Turn {
            start: timestamp(segment.start_ms),
            end: timestamp(segment.end_ms),
            source,
            speaker,
            text: correction.text.as_deref().unwrap_or(&segment.text),
            speaker_kind,
        })?;
    }
    Ok(())
}

fn append_xml(output: &mut String, value: &str, attribute: bool) -> Result<(), ExportXmlError> {
    for character in value.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' if attribute => output.push_str("&quot;"),
            '\'' if attribute => output.push_str("&#x27;"),
            '\t' if attribute => output.push_str("&#x9;"),
            '\n' if attribute => output.push_str("&#xA;"),
            '\r' => output.push_str("&#xD;"),
            '\t' | '\n' => output.push(character),
            '\0'..='\u{1f}' | '\u{fffe}' | '\u{ffff}' => {
                return Err(ExportXmlError::UnsupportedCharacter(format!(
                    "XML 1.0 cannot represent U+{:04X} in this transcript. Use JSONL to preserve it.",
                    character as u32
                )));
            }
            _ => output.push(character),
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_preserves_attribute_whitespace_and_rejects_invalid_characters() {
        let mut output = String::new();
        append_xml(&mut output, "\"\t&\r\n'", true).unwrap();
        assert_eq!(output, "&quot;&#x9;&amp;&#xD;&#xA;&#x27;");
        assert!(matches!(
            append_xml(&mut output, "\0", false),
            Err(ExportXmlError::UnsupportedCharacter(_))
        ));
    }
}
