//! Ownership contract for the transcript snapshot in a recording folder.
//!
//! The writer and removal review share this. A reserved name alone owns
//! nothing: the file must also begin with the header for the same session and
//! recording. A writer must make that header durable in the temporary file
//! before it writes any transcript content.
use crate::capture::CaptureSessionId;

/// The published snapshot, directly inside a capture folder.
pub const TRANSCRIPT_SNAPSHOT_FILE: &str = "current-transcript.jsonl";
/// The only name a writer may use before renaming over the published one.
pub const TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE: &str = "current-transcript.jsonl.tmp";

/// Line 1 of a version 1 snapshot, newline included. It holds nothing that
/// changes between writes, so it is compared byte for byte.
pub fn transcript_snapshot_header(session: &CaptureSessionId) -> String {
    format!(
        "{{\"type\":\"jesinia.transcript_snapshot\",\"version\":1,\"session_id\":\"{}\",\"recording_id\":\"{}\"}}\n",
        session.as_str(),
        session.recording_id(),
    )
}

#[derive(Debug, PartialEq, Eq)]
pub enum TranscriptSnapshotContent {
    /// Jesinia's snapshot of this recording, complete or partly written.
    Owned,
    /// A temporary file cut off before its header was complete. It can hold no
    /// transcript content and nothing proves it is ours.
    NotStarted,
    /// Anything else. It must not be removed or overwritten.
    Unowned,
}

/// `start` is the file's first bytes: as many as the header has, or the whole
/// file when it is shorter.
pub fn classify_transcript_snapshot(
    name: &str,
    start: &[u8],
    session: &CaptureSessionId,
) -> TranscriptSnapshotContent {
    use TranscriptSnapshotContent::*;
    let header = transcript_snapshot_header(session);
    let header = header.as_bytes();
    match name {
        TRANSCRIPT_SNAPSHOT_FILE | TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE
            if start.starts_with(header) =>
        {
            Owned
        }
        TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE if header.starts_with(start) => NotStarted,
        _ => Unowned,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_header_on_a_reserved_name_is_owned() {
        use TranscriptSnapshotContent::*;
        let session = CaptureSessionId::parse("11111111-1111-4111-8111-111111111111").unwrap();
        let other = CaptureSessionId::parse("22222222-2222-4222-8222-222222222222").unwrap();
        let header = transcript_snapshot_header(&session);
        assert_eq!(header.lines().count(), 1);
        let value: serde_json::Value = serde_json::from_str(&header).unwrap();
        assert_eq!(value["recording_id"], session.recording_id());
        let body = format!("{header}{{\"text\":\"half");
        for name in [TRANSCRIPT_SNAPSHOT_FILE, TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE] {
            for start in [header.as_str(), &body] {
                assert_eq!(
                    classify_transcript_snapshot(name, start.as_bytes(), &session),
                    Owned
                );
            }
            for start in [
                transcript_snapshot_header(&other),
                header.replace("\"version\":1", "\"version\":2"),
                header.replace(&session.recording_id(), &other.recording_id()),
                "{\"text\":\"mine\"}\n".into(),
                "\0".repeat(header.len()),
            ] {
                assert_eq!(
                    classify_transcript_snapshot(name, start.as_bytes(), &session),
                    Unowned,
                    "{start}"
                );
            }
        }
        for start in ["", "{", header.trim_end()] {
            assert_eq!(
                classify_transcript_snapshot(
                    TRANSCRIPT_SNAPSHOT_TEMPORARY_FILE,
                    start.as_bytes(),
                    &session
                ),
                NotStarted
            );
            // A published snapshot is never left half written.
            assert_eq!(
                classify_transcript_snapshot(TRANSCRIPT_SNAPSHOT_FILE, start.as_bytes(), &session),
                Unowned
            );
        }
        assert_eq!(
            classify_transcript_snapshot("transcript.json", header.as_bytes(), &session),
            Unowned
        );
    }
}
