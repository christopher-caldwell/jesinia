//! User-facing summaries of the native capture report and live observations.
use jesinia_application::{RecordingDetail, capture::CaptureStopReason, meeting::SavedMeeting};
use jesinia_domain::{AudioTrack, Recording, TrackKind};
use serde_json::Value;

pub const SOURCES: [(&str, &str, TrackKind); 2] = [
    ("microphone", "Microphone", TrackKind::Microphone),
    ("system", "System audio", TrackKind::System),
];

pub fn stop_explanation(reason: CaptureStopReason) -> Option<&'static str> {
    Some(match reason {
        CaptureStopReason::UserStop | CaptureStopReason::TimeLimit => return None,
        CaptureStopReason::LowDisk => {
            "Recording stopped because storage ran low. Free space before starting again."
        }
        CaptureStopReason::DiskCheckFailed => {
            "Recording stopped because available storage couldn’t be checked. Check the capture volume before trying again."
        }
        CaptureStopReason::FormatLimit => {
            "Recording stopped at the audio file size limit. Start a new recording to continue."
        }
        CaptureStopReason::SourcesUnavailable => {
            "Recording stopped because no audio source could continue. Check your inputs before starting again."
        }
        CaptureStopReason::ControllerDisconnected => {
            "Recording stopped after losing its connection to the app."
        }
        CaptureStopReason::StartupTimeout => {
            "The recording helper did not start in time. Check recording permissions and inputs."
        }
        CaptureStopReason::HeartbeatTimeout => "The recording helper stopped responding.",
        CaptureStopReason::StopTimeout => "The recording helper timed out while saving.",
        CaptureStopReason::HelperFailed => {
            "The recording helper failed. Check recording permissions and inputs before retrying."
        }
    })
}

pub fn reported_stop(report: &Value) -> Option<&'static str> {
    serde_json::from_value(report["stop_reason"].clone())
        .ok()
        .and_then(stop_explanation)
}

pub fn saved_warning(saved: &SavedMeeting) -> Option<String> {
    if let Some(reason) = saved.stop_reason.and_then(stop_explanation) {
        return Some(format!(
            "{reason} Review the saved coverage in Audio & sources."
        ));
    }
    (!saved.warnings.is_empty()).then(|| {
        "Available audio was saved with capture warnings. Review coverage in Audio & sources."
            .into()
    })
}

fn event_message(code: &str, source: &str, live: bool) -> Option<String> {
    Some(match code {
        "low_disk" if live => {
            "Storage is running low. Stop & save soon or free space on the capture volume.".into()
        }
        "disk_check_failed" if live => {
            "Available storage couldn’t be checked. Check the capture volume.".into()
        }
        "format_limit_approaching" if live => format!(
            "{source} is nearing its file size limit. Stop & save soon and start a new recording to continue."
        ),
        "sleep_wake" => {
            "The Mac slept during capture. Sleep time is excluded from the recording timeline."
                .into()
        }
        "timestamp_jump" => format!(
            "{source} stopped after a timing jump. Audio before the jump may still be usable."
        ),
        "missing_timestamp" | "short_write" => format!(
            "{source} timing is unresolved. Listen to the source on its own to check coverage."
        ),
        "disconnected" => format!("{source} disconnected. Check the input before starting again."),
        "stalled" => {
            format!("{source} stopped delivering audio. Check the input before starting again.")
        }
        "backup_microphone" => {
            "The preferred microphone didn’t start, so the backup was tried.".into()
        }
        "format_changed" => format!(
            "{source} stopped after its format changed. Check the input before starting again."
        ),
        "format_limit" => format!(
            "{source} reached its file size limit. Start a new recording to continue with this source."
        ),
        "storage_limit" => format!(
            "{source} stopped writing to leave space for saving. Free space before starting again."
        ),
        "startup_failed" => {
            format!("{source} couldn’t start. Check the input and recording permissions.")
        }
        "permission_denied" if source == "System audio" => {
            "macOS blocked system audio capture. Check Screen & System Audio Recording in Privacy & Security."
                .into()
        }
        "permission_denied" => {
            format!("{source} permission is off. Check macOS Privacy & Security before the next recording.")
        }
        "source_failed" | "write_failed" | "source_stop_failed" => {
            format!("{source} had a capture error. Check the input and review its audio coverage.")
        }
        "out_of_order" => format!("{source} dropped a buffer that arrived out of order."),
        _ => return None,
    })
}

fn add(messages: &mut Vec<String>, message: Option<String>) {
    if let Some(message) = message
        && !messages.contains(&message)
    {
        messages.push(message);
    }
}

fn add_event(messages: &mut Vec<String>, event: &Value, live: bool) {
    let source = SOURCES
        .iter()
        .find(|(key, _, _)| event["source"] == *key)
        .map_or("Audio", |(_, label, _)| *label);
    if let Some(code) = event["code"].as_str() {
        add(messages, event_message(code, source, live));
    }
}

pub fn native_finishing(status: &Value) -> bool {
    matches!(
        status["state"].as_str(),
        Some("saving" | "completed" | "failed")
    )
}

pub fn terminal_code<'a>(status: &'a Value, source: &str) -> Option<&'a str> {
    status[source]["terminal_code"].as_str().or_else(|| {
        let events = status["health_events"].as_object()?;
        // A terminal event can arrive before the next per-source heartbeat.
        events.values().find_map(|event| {
            let code = event["code"].as_str()?;
            (event["source"] == source
                && matches!(
                    code,
                    "disconnected"
                        | "stalled"
                        | "startup_failed"
                        | "source_failed"
                        | "format_limit"
                        | "format_changed"
                        | "timestamp_jump"
                        | "write_failed"
                        | "storage_limit"
                ))
            .then_some(code)
        })
    })
}

pub fn live_warnings(status: &Value) -> Vec<String> {
    let mut warnings = Vec::new();
    let finishing = native_finishing(status);
    add(&mut warnings, reported_stop(status).map(str::to_owned));
    if let Some(events) = status["health_events"].as_object() {
        for event in events.values() {
            add_event(&mut warnings, event, !finishing);
        }
    }
    if !finishing && status["event"] == "source_failed" {
        let source = status["source"].as_str().unwrap_or_default();
        if let Some((_, label, _)) = SOURCES.iter().find(|(key, _, _)| *key == source) {
            add(
                &mut warnings,
                event_message(
                    status["code"].as_str().unwrap_or("startup_failed"),
                    label,
                    true,
                ),
            );
        }
    }
    for (key, label, _) in SOURCES {
        let source = &status[key];
        if let Some(code) = terminal_code(status, key) {
            add(
                &mut warnings,
                event_message(code, label, !finishing).or_else(|| {
                    Some(format!(
                        "{label} stopped. Check the input before recording again."
                    ))
                }),
            );
        } else if !finishing
            && source["first_buffer_ready"] == true
            && source["is_receiving"] == false
        {
            warnings.push(format!("{label} isn’t delivering audio. Check the input."));
        }
    }
    if !warnings.is_empty() && !finishing {
        let receiving: Vec<_> = SOURCES
            .iter()
            .filter(|(key, _, _)| {
                status[*key]["is_receiving"] == true && terminal_code(status, key).is_none()
            })
            .map(|(_, label, _)| *label)
            .collect();
        if receiving.len() == 1 {
            warnings.push(format!("Still receiving: {}.", receiving[0]));
        }
    }
    warnings
}

pub fn receiving_label(status: &Value) -> Option<&'static str> {
    let receiving = |source: &str| {
        status[source]["is_receiving"] == true && terminal_code(status, source).is_none()
    };
    match (receiving("microphone"), receiving("system")) {
        (true, true) => Some("Mic and system audio recording"),
        (true, false) => Some("Microphone recording"),
        (false, true) => Some("System audio recording"),
        (false, false) => None,
    }
}

#[cfg(test)]
#[test]
fn active_sources_accurately_report_partial_capture() {
    use serde_json::json;
    let mut health = json!({
        "microphone":{"is_receiving":true},
        "system":{"is_receiving":true}
    });
    assert_eq!(
        receiving_label(&health),
        Some("Mic and system audio recording")
    );
    health["microphone"]["terminal_code"] = json!("disconnected");
    assert_eq!(receiving_label(&health), Some("System audio recording"));
    health["system"]["is_receiving"] = json!(false);
    assert_eq!(receiving_label(&health), None);
}

/// A friendly name saved with the effective device for this native capture.
pub fn recorded_microphone_name<'a>(
    recording: &'a Recording,
    track: &AudioTrack,
) -> Option<&'a str> {
    if track.kind != TrackKind::Microphone
        || track.recording_id != recording.id
        || !recording.source_key.starts_with("parakeet:capture:")
    {
        return None;
    }
    let report = &recording.metadata["capture"];
    let frames = report["sourceAlignment"]["microphone"]["writtenFrameCount"].as_u64();
    if frames == Some(0) {
        return None;
    }
    report["effectiveMicrophoneUID"]
        .as_str()
        .filter(|uid| !uid.trim().is_empty())?;
    report["effectiveMicrophoneName"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

pub fn recording_warnings(detail: &RecordingDetail) -> Vec<String> {
    if !detail.recording.source_key.starts_with("parakeet:capture:") {
        return Vec::new();
    }
    let report = &detail.recording.metadata["capture"];
    let mut warnings = Vec::new();
    add(&mut warnings, reported_stop(report).map(str::to_owned));
    if report["recovered"] == true {
        warnings.push(
            "Audio was recovered after an interruption. Check the saved sources for gaps.".into(),
        );
    }
    if let Some(events) = report["health_events"].as_array() {
        for event in events {
            add_event(&mut warnings, event, false);
        }
    }
    for (key, label, kind) in SOURCES {
        let source = &report["sourceAlignment"][key];
        if let Some(code) = source["terminal_code"].as_str() {
            add(
                &mut warnings,
                event_message(code, label, false)
                    .or_else(|| Some(format!("{label} stopped during capture."))),
            );
        }
        if source["droppedBuffers"].as_u64().unwrap_or(0) > 0
            || source["gapCount"].as_u64().unwrap_or(0) > 0
            || source["gaps"]
                .as_array()
                .is_some_and(|gaps| !gaps.is_empty())
            || source["gaps"].is_string()
            || (source["firstBufferReceived"] != false
                && source["errors"]
                    .as_array()
                    .is_some_and(|errors| !errors.is_empty()))
        {
            warnings.push(format!(
                "{label} may have gaps. Listen to the saved source to check coverage."
            ));
        }
        if let Some(track) = detail.tracks.iter().find(|track| track.kind == kind) {
            if !track.available {
                warnings.push(format!("{label} audio is unavailable."));
            } else if track.meeting_offset_ms().is_none() {
                add(
                    &mut warnings,
                    event_message("missing_timestamp", label, false),
                );
            }
        }
    }
    if warnings.is_empty()
        && (report["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty())
            || detail.recording.metadata["state"] == "partial_needs_inspection")
    {
        warnings.push("The capture report flagged incomplete coverage. Listen to the saved sources to check for gaps.".into());
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saved_microphone_name_requires_native_effective_evidence_for_the_microphone_track() {
        let mut recording = Recording {
            id: "fixture".into(),
            source_key: "parakeet:capture:fixture".into(),
            source_kind: "meeting".into(),
            source_title: "Fixture".into(),
            title_override: None,
            generated_title: None,
            created_at: "unknown".into(),
            duration_ms: Some(1000),
            metadata: json!({}),
        };
        let mut track = AudioTrack {
            id: "mic".into(),
            recording_id: recording.id.clone(),
            kind: TrackKind::Microphone,
            path: "fixture.caf".into(),
            start_offset_ms: None,
            sample_rate: None,
            duration_ms: Some(1000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: json!({}),
        };
        for (uid, name, expected) in [
            (
                json!("primary"),
                json!("Synthetic primary"),
                Some("Synthetic primary"),
            ),
            (
                json!("backup"),
                json!(" Synthetic backup "),
                Some("Synthetic backup"),
            ),
            (json!("backup"), Value::Null, None),
            (json!("backup"), json!(" "), None),
            (Value::Null, json!("Unconfirmed microphone"), None),
        ] {
            recording.metadata = json!({"capture": {
                "requestedMicrophoneUID": "primary",
                "requestedMicrophoneName": "Configured primary",
                "devices": [{"uid": "backup", "name": "Renamed synthetic input"}],
                "backupMicrophoneUID": "backup",
                "effectiveMicrophoneUID": uid,
                "effectiveMicrophoneName": name,
            }});
            assert_eq!(recorded_microphone_name(&recording, &track), expected);
        }

        recording.metadata["capture"]["effectiveMicrophoneUID"] = json!("backup");
        recording.metadata["capture"]["effectiveMicrophoneName"] = json!("Synthetic backup");
        track.kind = TrackKind::System;
        assert_eq!(recorded_microphone_name(&recording, &track), None);
        track.kind = TrackKind::Microphone;
        recording.source_key = "macparakeet:meeting:fixture".into();
        assert_eq!(recorded_microphone_name(&recording, &track), None);
        recording.source_key = "parakeet:capture:fixture".into();

        recording.metadata["capture"]["sourceAlignment"] =
            json!({"microphone": {"writtenFrameCount": 0}});
        assert_eq!(recorded_microphone_name(&recording, &track), None);
        recording.metadata["capture"]["sourceAlignment"]["microphone"]["writtenFrameCount"] =
            json!(16000);
        track.available = false;
        assert_eq!(
            recorded_microphone_name(&recording, &track),
            Some("Synthetic backup")
        );

        recording.metadata["capture"] = json!({"requestedMicrophoneUID": "primary"});
        track.available = true;
        assert_eq!(recorded_microphone_name(&recording, &track), None);
    }

    #[test]
    fn stalled_and_terminal_sources_keep_the_other_source_visible() {
        let status = json!({
            "state": "recording",
            "microphone": {"first_buffer_ready": true, "is_receiving": false},
            "system": {"first_buffer_ready": true, "is_receiving": true},
            "health_events": {"microphone:stalled": {"code": "stalled", "source": "microphone"}}
        });
        let warnings = live_warnings(&status);
        assert!(
            warnings
                .iter()
                .any(|s| s.contains("stopped delivering audio"))
        );
        assert!(
            warnings
                .iter()
                .any(|s| s.contains("Still receiving: System audio"))
        );

        let status = json!({
            "state": "recording",
            "microphone": {"terminal_code": "timestamp_jump", "is_receiving": false}
        });
        assert!(live_warnings(&status)[0].contains("timing jump"));
        let status = json!({
            "state": "recording",
            "microphone": {"is_receiving": true},
            "system": {"terminal_code": "permission_denied", "is_receiving": false}
        });
        assert!(
            live_warnings(&status)
                .iter()
                .any(|warning| { warning.starts_with("macOS blocked system audio capture.") })
        );
        assert!(
            live_warnings(&json!({
                "state": "saving", "stop_reason": "user_stop",
                "microphone": {"first_buffer_ready": true, "is_receiving": false}
            }))
            .is_empty()
        );
    }

    #[test]
    fn a_failed_backup_is_reported_while_system_audio_continues() {
        let warnings = live_warnings(&json!({
            "state": "recording",
            "health_events": {
                "microphone:backup_microphone": {"source": "microphone", "code": "backup_microphone"},
                "microphone:startup_failed": {"source": "microphone", "code": "startup_failed"}
            },
            "microphone": {"terminal_code": "startup_failed", "is_receiving": false},
            "system": {"is_receiving": true}
        }));
        for expected in [
            "the backup was tried",
            "Microphone couldn’t start",
            "Still receiving: System audio",
        ] {
            assert!(
                warnings.iter().any(|warning| warning.contains(expected)),
                "{expected}: {warnings:?}"
            );
        }
    }

    #[test]
    fn user_stop_still_surfaces_partial_coverage_from_the_save_receipt() {
        let mut saved = SavedMeeting {
            recording_id: "fixture".into(),
            pending_work: false,
            stop_reason: Some(CaptureStopReason::UserStop),
            warnings: vec![],
        };
        assert!(saved_warning(&saved).is_none());
        saved
            .warnings
            .push("fixture: missing microphone source audio".into());
        assert!(
            saved_warning(&saved)
                .unwrap()
                .contains("Available audio was saved")
        );
    }
}
