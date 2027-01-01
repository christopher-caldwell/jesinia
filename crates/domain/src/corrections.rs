use crate::Correction;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeakerOverride {
    Profile(String),
    Unknown,
    /// Several people share this source. Not an identity.
    Group(String),
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CorrectionState {
    pub text: Option<String>,
    pub speaker: Option<SpeakerOverride>,
    pub can_undo: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CorrectionEventState {
    Kept,
    Undone,
    Undo,
}

/// Visit one segment's revisions newest first. Undo events cancel preceding
/// edits in LIFO order. Text comes from the newest surviving edit, and
/// speaker state can come from an older surviving edit.
#[derive(Default)]
pub struct CorrectionHistory {
    pending_undos: usize,
    state: CorrectionState,
}

impl CorrectionHistory {
    pub fn visit(&mut self, revision: &Correction) -> CorrectionEventState {
        if revision.action == "undo" {
            self.pending_undos += 1;
            return CorrectionEventState::Undo;
        }
        if self.pending_undos > 0 {
            self.pending_undos -= 1;
            return CorrectionEventState::Undone;
        }
        if !self.state.can_undo {
            self.state.text.clone_from(&revision.replacement_text);
            self.state.can_undo = true;
        }
        if self.state.speaker.is_none() {
            self.state.speaker = match revision.action.as_str() {
                "unknown" | "reject" => Some(SpeakerOverride::Unknown),
                "assign" => Some(
                    revision
                        .profile_id
                        .clone()
                        .map_or(SpeakerOverride::Unknown, SpeakerOverride::Profile),
                ),
                // A group record without its label stays a protected decision.
                "group" => Some(
                    revision
                        .batch
                        .as_ref()
                        .and_then(|batch| batch.group.clone())
                        .map_or(SpeakerOverride::Unknown, SpeakerOverride::Group),
                ),
                _ => None,
            };
        }
        CorrectionEventState::Kept
    }

    pub fn state(&self) -> &CorrectionState {
        &self.state
    }

    pub fn finish(self) -> CorrectionState {
        self.state
    }
}

/// One segment's surviving edits, newest first. `history` is oldest first.
pub fn surviving<'a>(
    segment_id: &'a str,
    history: &'a [Correction],
) -> impl Iterator<Item = &'a Correction> {
    let mut scan = CorrectionHistory::default();
    history
        .iter()
        .rev()
        .filter(move |revision| revision.segment_id == segment_id)
        .filter(move |revision| scan.visit(revision) == CorrectionEventState::Kept)
}

/// The surviving edit that currently says who is speaking.
pub fn speaker_decision<'a>(
    segment_id: &'a str,
    history: &'a [Correction],
) -> Option<&'a Correction> {
    surviving(segment_id, history).find(|revision| {
        matches!(
            revision.action.as_str(),
            "assign" | "unknown" | "reject" | "group"
        )
    })
}

/// The person `next`'s segment is attributed to once `next` follows `history`.
pub fn profile_after(history: &[Correction], next: &Correction) -> Option<String> {
    let mut resolved = CorrectionHistory::default();
    resolved.visit(next);
    for revision in history
        .iter()
        .rev()
        .filter(|revision| revision.segment_id == next.segment_id)
    {
        resolved.visit(revision);
    }
    match resolved.finish().speaker {
        Some(SpeakerOverride::Profile(id)) => Some(id),
        _ => None,
    }
}

pub fn resolve(segment_id: &str, history: &[Correction]) -> CorrectionState {
    let mut resolved = CorrectionHistory::default();
    for revision in history
        .iter()
        .rev()
        .filter(|revision| revision.segment_id == segment_id)
    {
        resolved.visit(revision);
    }
    resolved.finish()
}
#[cfg(test)]
mod tests {
    use super::*;
    fn r(action: &str, profile: Option<&str>, text: Option<&str>) -> Correction {
        Correction {
            id: action.into(),
            segment_id: "segment".into(),
            profile_id: profile.map(str::to_owned),
            replacement_text: text.map(str::to_owned),
            action: action.into(),
            created_at: "fixture".into(),
            batch: None,
        }
    }
    #[test]
    fn unknown_survives_text_edits_and_undo_restores_identity_separately() {
        let mut history = vec![
            r("assign", Some("person"), None),
            r("unknown", None, None),
            r("text", None, Some("corrected")),
        ];
        let state = resolve("segment", &history);
        assert_eq!(state.speaker, Some(SpeakerOverride::Unknown));
        assert_eq!(state.text.as_deref(), Some("corrected"));
        history.push(r("undo", None, None));
        assert_eq!(
            resolve("segment", &history).speaker,
            Some(SpeakerOverride::Unknown)
        );
        history.push(r("undo", Some("person"), None));
        assert_eq!(
            resolve("segment", &history).speaker,
            Some(SpeakerOverride::Profile("person".into()))
        );
        history.push(r("undo", None, None));
        assert!(!resolve("segment", &history).can_undo);
        assert!(resolve("segment", &history).speaker.is_none());
    }
    #[test]
    fn batch_membership_is_absent_from_other_corrections() {
        let stored = serde_json::to_value(r("assign", Some("person"), None)).unwrap();
        assert!(stored.get("batch").is_none());
        assert!(
            serde_json::from_value::<Correction>(stored)
                .unwrap()
                .batch
                .is_none()
        );
    }
    #[test]
    fn a_group_label_is_its_own_decision_and_survives_text_edits() {
        let mut group = r("group", None, None);
        group.batch = Some(crate::CorrectionBatch {
            id: "batch".into(),
            size: 1,
            group: Some("Room".into()),
        });
        let mut history = vec![group, r("text", None, Some("words"))];
        assert_eq!(
            resolve("segment", &history).speaker,
            Some(SpeakerOverride::Group("Room".into()))
        );
        history[0].batch = None;
        assert_eq!(
            resolve("segment", &history).speaker,
            Some(SpeakerOverride::Unknown)
        );
    }
    #[test]
    fn text_alone_does_not_claim_identity_and_other_segments_do_not_leak() {
        let mut unrelated = r("assign", Some("other"), None);
        unrelated.segment_id = "different".into();
        let history = [unrelated, r("text", None, Some("words"))];
        let state = resolve("segment", &history);
        assert!(state.speaker.is_none());
        assert!(state.can_undo);
        assert_eq!(state.text.as_deref(), Some("words"));
    }
    #[test]
    fn reverse_history_marks_undone_rows_without_dropping_older_speaker_state() {
        let history = [
            r("undo", None, None), // There was no edit to undo yet.
            r("assign", Some("person"), None),
            r("unknown", None, None),
            r("text", None, Some("undone text")),
            r("undo", None, None),
            r("undo", None, None),
            r("text", None, Some("current text")),
        ];
        let mut scan = CorrectionHistory::default();
        let effects = history
            .iter()
            .rev()
            .map(|event| scan.visit(event))
            .collect::<Vec<_>>();
        use CorrectionEventState::*;
        assert_eq!(effects, [Kept, Undo, Undo, Undone, Undone, Kept, Undo]);
        let state = scan.finish();
        assert_eq!(state.text.as_deref(), Some("current text"));
        assert_eq!(
            state.speaker,
            Some(SpeakerOverride::Profile("person".into()))
        );
        assert!(state.can_undo);
    }
}
