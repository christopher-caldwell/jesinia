//! Display-only formatting. Keep stored titles, identifiers and CLI receipts intact.
use chrono::{DateTime, Local, NaiveDate};
use jesinia_domain::Recording;

pub fn when(raw: &str) -> String {
    let (day, time) = day_time(raw);
    if time.is_empty() {
        day
    } else {
        format!("{day} at {time}")
    }
}

pub fn day_time(raw: &str) -> (String, String) {
    let Ok(date) = DateTime::parse_from_rfc3339(raw) else {
        return (
            NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .map(|d| d.format("%b %-d, %Y").to_string())
                .unwrap_or_else(|_| "Date unavailable".into()),
            String::new(),
        );
    };
    let local = date.with_timezone(&Local);
    let today = Local::now().date_naive();
    let day = match (today - local.date_naive()).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ => local.format("%b %-d, %Y").to_string(),
    };
    (day, local.format("%-I:%M %p").to_string())
}

/// When a recording was made, in full: it must stay readable beside any title.
pub fn recorded_at(raw: &str) -> String {
    DateTime::parse_from_rfc3339(raw)
        .map(|date| {
            date.with_timezone(&Local)
                .format("%b %-d, %Y at %-I:%M %p")
                .to_string()
        })
        .unwrap_or_else(|_| day_time(raw).0)
}

/// Tells apart recordings that share a title and minute before deleting one:
/// the start to the second, and the duration as the Library lists it.
pub fn deletion_target(created_at: &str, duration_ms: Option<i64>) -> String {
    let started = DateTime::parse_from_rfc3339(created_at)
        .map(|date| {
            date.with_timezone(&Local)
                .format("%b %-d, %Y at %-I:%M:%S %p")
                .to_string()
        })
        .unwrap_or_else(|_| day_time(created_at).0);
    let duration = match duration_ms {
        Some(ms) if ms >= 0 => crate::library::time_label(Some(ms)),
        _ => "unknown".into(),
    };
    format!("{started} · Duration {duration}")
}

pub fn generated_title(title: &str) -> Option<String> {
    let (kind, stamp) = title.split_once(' ')?;
    if !matches!(kind, "Meeting" | "Dictation") {
        return None;
    }
    let local = DateTime::parse_from_rfc3339(stamp)
        .ok()?
        .with_timezone(&Local);
    Some(format!("{kind} at {}", local.format("%-I:%M %p")))
}

pub fn title(r: &Recording) -> String {
    r.title_override
        .clone()
        .or_else(|| r.generated_title.clone())
        .or_else(|| generated_title(&r.source_title))
        .unwrap_or_else(|| r.source_title.clone())
}

pub fn label(raw: &str) -> String {
    match raw {
        "asr" | "transcription" | "transcribe" => "Transcription",
        "diarization" | "diarize" => "Speaker detection",
        "embedding" | "embeddings" | "voice_embedding" => "Voice matching",
        "system" | "system_audio" => "System audio",
        "completed" | "complete" => "Complete",
        "running" => "In progress",
        "pending" => "Waiting",
        "failed" => "Couldn’t finish",
        "interrupted" => "Interrupted",
        "cancelled" => "Cancelled",
        "loading_model" => "Loading the model",
        "verifying_source" => "Checking the audio",
        "decoding" => "Preparing audio",
        "transcribing" => "Transcribing",
        "diarizing" => "Separating speakers",
        "waiting_for_dictation" => "Waiting for dictation to finish",
        _ => {
            let mut text = raw.replace('_', " ");
            if let Some(first) = text.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            return text;
        }
    }
    .into()
}

pub fn app_name(bundle: &str) -> String {
    // Launch Services can find an app even after it has quit. Cache lookups off
    // the 100 ms feedback update path.
    thread_local! {
        static NAMES: std::cell::RefCell<std::collections::HashMap<String,String>> = Default::default();
    }
    NAMES.with(|names| {
        names
            .borrow_mut()
            .entry(bundle.to_owned())
            .or_insert_with(|| {
                #[cfg(target_os = "macos")]
                if let Some(name) = objc2_app_kit::NSWorkspace::sharedWorkspace()
                    .URLForApplicationWithBundleIdentifier(&objc2_foundation::NSString::from_str(
                        bundle,
                    ))
                    .and_then(|url| url.lastPathComponent())
                {
                    return name.to_string().trim_end_matches(".app").to_owned();
                }
                match bundle {
                    "com.christophercaldwell.smallertalk" => "Smaller Talk",
                    "com.apple.TextEdit" => "TextEdit",
                    _ => "Other app",
                }
                .into()
            })
            .clone()
    })
}

pub fn capability_detail(message: &str) -> &str {
    message
        .trim_start_matches("capability operation failed: ")
        .trim()
}

fn unwrapped(error: &str) -> &str {
    capability_detail(
        error
            .trim_start_matches("Failed: ")
            .trim_start_matches("Dictation stopped. "),
    )
}

/// The original diagnostic remains available under Details.
pub fn problem(error: &str) -> String {
    let message = unwrapped(error);
    let lower = message.to_lowercase();
    if lower.contains("privacy & security") {
        return message.to_owned();
    }
    if lower.contains("no shortcut received") || lower.contains("escape is reserved") {
        return message.to_owned();
    }
    if lower.contains("microphone") && (lower.contains("denied") || lower.contains("permission")) {
        return "Allow microphone access in System Settings, then try again.".into();
    }
    if lower.contains("model") && (lower.contains("busy") || lower.contains("lease")) {
        return "Another task is using the model. Try again when it finishes.".into();
    }
    if lower.contains("model") && (lower.contains("verif") || lower.contains("install")) {
        return "Check the selected model in Settings → Local models.".into();
    }
    if lower.contains("no speech") || lower.contains("no text") {
        return "No speech was detected. Check the audio and try again.".into();
    }
    if lower.contains("cancelled") {
        return "Processing was cancelled.".into();
    }
    if message.len() > 160
        || message.contains(['{', '}', '_', '/'])
        || message.split_whitespace().any(|part| part.len() > 32)
        || lower.contains("sql")
        || lower.contains("os error")
        || lower.contains("operation failed")
    {
        return "Open Details for more information about what went wrong.".into();
    }
    message.to_owned()
}

/// The private detail worth expanding, without the transport prefix. None when
/// Details would only repeat the banner summary.
pub fn detail(error: &str) -> Option<String> {
    let message = unwrapped(error);
    (message != problem(error)).then(|| message.to_owned())
}

/// A saved status or recovery line when it adds something beyond the banner.
/// Generic idle and transport-failure statuses are not recovery guidance.
pub fn recovery(status: &str, error: &str) -> Option<String> {
    let status = status.trim();
    if status.is_empty() || status == "Ready" || status == error.trim() {
        return None;
    }
    let line = problem(status);
    if line.is_empty()
        || line == problem(error)
        || line == "Open Details for more information about what went wrong."
    {
        return None;
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deletion_targets_keep_what_is_known() {
        assert_eq!(
            deletion_target("2026-01-02", None),
            "Jan 2, 2026 · Duration unknown"
        );
        assert_eq!(
            deletion_target("unknown", Some(-1)),
            "Date unavailable · Duration unknown"
        );
        assert!(deletion_target("unknown", Some(2_900)).ends_with("Duration 0:02"));
    }
    #[test]
    fn friendly_dates_and_generated_titles() {
        let stamp = Local::now().to_rfc3339();
        assert!(when(&stamp).starts_with("Today at "));
        assert_eq!(when("2026-01-02"), "Jan 2, 2026");
        assert_eq!(when("unknown"), "Date unavailable");
        assert!(
            generated_title(&format!("Dictation {stamp}"))
                .unwrap()
                .starts_with("Dictation at ")
        );
        assert!(generated_title("Meeting with Sarah").is_none());
        assert!(generated_title("Notes 2026-12-27T16:47:02Z").is_none());
        assert_eq!(label("loading_model"), "Loading the model");
    }
    #[test]
    fn details_hide_repeated_prefixes_and_keep_distinct_diagnostics_and_recovery() {
        let repeated = "Failed: Choose a microphone in Settings → Recording";
        assert_eq!(
            problem(repeated),
            "Choose a microphone in Settings → Recording"
        );
        assert_eq!(detail(repeated), None);
        assert_eq!(recovery(repeated, repeated), None);
        assert_eq!(recovery("Ready", repeated), None);

        let private = "Failed: SQLITE_BUSY: /private/library/meeting.db is locked";
        assert_eq!(
            problem(private),
            "Open Details for more information about what went wrong."
        );
        assert_eq!(
            detail(private).as_deref(),
            Some("SQLITE_BUSY: /private/library/meeting.db is locked")
        );
        assert_eq!(
            recovery("Storage inspection failed; no files changed", private).as_deref(),
            Some("Storage inspection failed; no files changed")
        );
        assert_eq!(
            recovery(
                "Failed: SQLITE_BUSY: /private/library/meeting.db is locked",
                private
            ),
            None
        );

        let dictation = "Dictation stopped. Check your microphone and local model, then try again.";
        assert_eq!(
            problem(dictation),
            "Check your microphone and local model, then try again."
        );
        assert_eq!(detail(dictation), None);
    }
}
