//! Naming the voice on one turn, and what teaching from it came to. A result
//! belongs to one recording's turn and one saved decision, so it is never shown
//! on another turn or after the speaker changes again.
use super::*;
use jesinia_domain::corrections::speaker_decision;
use std::collections::HashMap;

/// Said before the person picks a name.
pub(super) const DISCLOSURE: &str = "Choosing a name saves it on this turn and, when the audio \
                                     is clear enough, teaches their voice from this turn. \
                                     Unknown teaches nothing.";

enum Note {
    Named {
        profile_id: String,
        result: Box<AssignAndTeachResult>,
    },
    NotSaved(String),
}

/// Results by recording and segment.
#[derive(Default)]
pub(super) struct Naming {
    notes: HashMap<(String, String), Note>,
}

impl Naming {
    fn record(&mut self, recording: &str, segment: &str, note: Note) {
        self.notes.insert((recording.into(), segment.into()), note);
    }

    /// A turn changed again here, so its earlier result no longer holds, even
    /// if a later undo restores the same decision.
    pub(super) fn forget(&mut self, recording: &str, segment: &str) {
        let Some(Note::Named { result, .. }) =
            self.notes.remove(&(recording.into(), segment.into()))
        else {
            return;
        };
        self.notes.retain(|(owner, _), note| {
            let Note::Named { result: other, .. } = note else {
                return true;
            };
            if owner != recording {
                return true;
            }
            match (&result.teaching, &other.teaching) {
                (
                    TeachingOutcome::Saved(a) | TeachingOutcome::AlreadyPresent(a),
                    TeachingOutcome::Saved(b) | TeachingOutcome::AlreadyPresent(b),
                ) => a.id != b.id,
                (TeachingOutcome::Retryable { retry, .. }, _) => {
                    !retry.covers_decision(&other.correction_id)
                }
                _ => true,
            }
        });
    }

    /// A refresh showed other speaker decisions, so results for turns that
    /// changed are history. A shared example or retry goes with every turn it
    /// covered; unrelated notes and text-only edits stay.
    pub(super) fn reconcile(&mut self, recording: &str, corrections: &[Correction]) {
        let stale: Vec<String> = self
            .notes
            .iter()
            .filter_map(|((owner, segment), note)| {
                let Note::Named { result, .. } = note else {
                    return None;
                };
                (owner == recording
                    && speaker_decision(segment, corrections).map(|decision| &decision.id)
                        != Some(&result.correction_id))
                .then(|| segment.clone())
            })
            .collect();
        for segment in stale {
            self.forget(recording, &segment);
        }
    }

    /// What is held for one turn.
    #[cfg(test)]
    pub(super) fn held(&self, recording: &str, segment: &str) -> Option<String> {
        Some(match self.notes.get(&(recording.into(), segment.into()))? {
            Note::NotSaved(_) => "not saved".into(),
            Note::Named { profile_id, result } => outcome_text(profile_id, &result.teaching).0,
        })
    }

    /// How these rows' teaching stands: saved, skipped and still to retry.
    #[cfg(test)]
    pub(super) fn teaching_counts<'a>(
        &self,
        recording: &str,
        segments: impl Iterator<Item = &'a String>,
    ) -> (usize, usize, usize) {
        let mut examples = std::collections::HashSet::new();
        let mut counts = (0, 0, 0);
        for segment in segments {
            let key = (recording.to_owned(), segment.clone());
            let Some(Note::Named { result, .. }) = self.notes.get(&key) else {
                continue;
            };
            match &result.teaching {
                TeachingOutcome::Saved(example) | TeachingOutcome::AlreadyPresent(example) => {
                    examples.insert(&example.id);
                }
                TeachingOutcome::Skipped(_) => counts.1 += 1,
                TeachingOutcome::Retryable { .. } => counts.2 += 1,
            }
        }
        counts.0 = examples.len();
        counts
    }

    /// Refusals are about one look at the turn; leaving the recording ends them.
    pub(super) fn forget_refusals(&mut self) {
        self.notes
            .retain(|_, note| matches!(note, Note::Named { .. }));
    }

    /// Examples were removed, so "saved" may no longer be true.
    pub(super) fn forget_examples_of(&mut self, profile: &str) {
        self.notes.retain(|_, note| {
            !matches!(note, Note::Named { profile_id, result }
            if profile_id == profile
                && matches!(
                    result.teaching,
                    TeachingOutcome::Saved(_) | TeachingOutcome::AlreadyPresent(_)
                ))
        });
    }
}

/// The words for a saved name and what teaching from it came to.
fn outcome_text(name: &str, teaching: &TeachingOutcome) -> (String, u32) {
    match teaching {
        TeachingOutcome::Saved(_) => (format!("Named {name}. Voice example saved."), SUCCESS),
        TeachingOutcome::AlreadyPresent(_) => (
            format!("Named {name}. This audio was already one of their voice examples."),
            SUCCESS,
        ),
        TeachingOutcome::Skipped(skip) => (
            format!("Named {name}. Voice not taught: {}", skip.explanation()),
            WARNING,
        ),
        TeachingOutcome::Retryable { reason, .. } => (
            format!("Named {name}. Teaching didn't finish: {reason}"),
            WARNING,
        ),
    }
}

impl Workbench {
    /// One click names the turn exactly as the reader drew it.
    pub(super) fn name_turn(
        &mut self,
        turn: ReviewedTurn,
        profile_id: String,
        cx: &mut Context<Self>,
    ) {
        let recording = turn.recording_id().to_owned();
        let segment = turn.segment_id().to_owned();
        if self.requested_recording.as_deref() != Some(recording.as_str())
            || self.busy_blocker().is_some()
            || self
                .naming_eligibility_blocker(&profile_id, &segment)
                .is_some()
        {
            cx.notify();
            return;
        }
        let item = {
            let Some(detail) = self.detail.as_ref() else {
                return;
            };
            if detail.recording.id != recording
                || detail.reviewed_turn(&segment).as_ref() != Some(&turn)
            {
                self.report_failure(
                    "This turn changed after it was shown.".into(),
                    "Review the turn and choose the speaker again.",
                );
                cx.notify();
                return;
            }
            match self
                .speaker_queue
                .prepare_individual(detail, &segment, Some(&profile_id))
            {
                Ok(item) => item,
                Err(error) => {
                    self.report_failure(
                        format!("Couldn’t prepare this speaker choice. {error}"),
                        "Check the turn and try again.",
                    );
                    cx.notify();
                    return;
                }
            }
        };
        self.naming.forget(&recording, &segment);
        let navigation = self.navigation_generation;
        let admitted_recording = recording.clone();
        let admitted_segment = segment.clone();
        self.queue_speaker_decision_with(item, cx, move |this, result, cx| {
            if result.is_ok() {
                this.advance_review_after_choice(
                    &admitted_recording,
                    &admitted_segment,
                    navigation,
                    true,
                    cx,
                );
            }
        });
    }

    /// The single entry for any route that names a turn and teaches from it.
    pub(super) fn receive_naming(
        &mut self,
        recording: &str,
        segment: &str,
        profile_id: String,
        result: Result<AssignAndTeachResult, String>,
    ) {
        let note = match result {
            Ok(result) => Note::Named {
                profile_id,
                result: Box::new(result),
            },
            Err(error) => Note::NotSaved(error),
        };
        self.naming.record(recording, segment, note);
    }

    pub(super) fn receive_named_turn(&mut self, named: NamedTurn, cx: &mut Context<Self>) {
        let NamedTurn {
            navigation,
            recording,
            segment,
            profile_id,
            result,
            detail,
        } = named;
        let saved = result.is_ok();
        self.receive_naming(&recording, &segment, profile_id, result);
        match detail {
            Ok(detail) if self.navigation_generation == navigation => {
                self.receive_detail(detail);
                self.refresh_transcript_review(&recording, cx);
            }
            // The person left and may have reopened it before the save.
            Ok(_) if self.requested_recording.as_ref() == Some(&recording) => {
                self.meeting_recording_changed(recording, cx);
            }
            Ok(_) => {}
            Err(error) => self.report_failure(
                error,
                if saved {
                    "The name was saved. Reopen the recording to see it."
                } else {
                    "Nothing was saved. Reopen the recording and try again."
                },
            ),
        }
        if saved {
            self.speaker_evidence_changed(cx);
        } else {
            // A refused suggestion is read again.
            self.rematch_candidates_stale();
        }
    }

    /// Counts and examples follow any change to who is on a turn.
    pub(super) fn speaker_evidence_changed(&mut self, cx: &mut Context<Self>) {
        self.rematch_candidates_stale();
        self.voice_examples_changed(cx);
        self.load_example_counts(cx);
        if self.area == Area::Speakers {
            self.load_examples(cx);
        }
    }

    fn retry_naming_teaching(
        &mut self,
        recording: String,
        segment: String,
        cx: &mut Context<Self>,
    ) {
        if self.busy_blocker().is_some() {
            return;
        }
        let Some(Note::Named { result, .. }) =
            self.naming.notes.get(&(recording.clone(), segment.clone()))
        else {
            return;
        };
        let TeachingOutcome::Retryable { retry, .. } = result.teaching.clone() else {
            return;
        };
        let decision = result.correction_id.clone();
        let speakers = self.speakers.clone();
        self.task(
            "Retrying voice teaching",
            async move {
                let teaching = speakers.retry_teaching(&retry).await;
                Ok(Update::TeachingRetried(
                    recording, segment, decision, teaching,
                ))
            },
            cx,
        );
    }

    pub(super) fn receive_teaching_retry(
        &mut self,
        recording: String,
        segment: String,
        decision: String,
        teaching: TeachingOutcome,
        cx: &mut Context<Self>,
    ) {
        let retryable = matches!(
            self.naming.notes.get(&(recording.clone(), segment)),
            Some(Note::Named { result, .. })
                if result.correction_id == decision
                    && matches!(result.teaching, TeachingOutcome::Retryable { .. })
        );
        if retryable {
            for ((owner, _), note) in &mut self.naming.notes {
                if owner == &recording
                    && let Note::Named { result, .. } = note
                    && let TeachingOutcome::Retryable { retry, reason } = &mut result.teaching
                    && retry.covers_decision(&decision)
                {
                    if let TeachingOutcome::Retryable { reason: latest, .. } = &teaching {
                        reason.clone_from(latest);
                    } else {
                        result.teaching = teaching.clone();
                    }
                }
            }
        }
        self.reset_reader_rows(false);
        self.speaker_evidence_changed(cx);
    }

    /// The inline result for one turn of the recording on screen.
    pub(super) fn naming_note(
        &self,
        detail: &reader::Document,
        segment: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if let Some(note) = self.queue_decision_note(detail, segment, index, cx) {
            return Some(note);
        }
        let recording = detail.recording.id.clone();
        let note = self
            .naming
            .notes
            .get(&(recording.clone(), segment.to_owned()))?;
        let (text, color, retry) = match note {
            Note::NotSaved(error) => (format!("Name not saved: {error}"), WARNING, false),
            Note::Named { profile_id, result } => {
                // A later undo or reassignment makes this result history.
                if speaker_decision(segment, &detail.corrections).map(|c| &c.id)
                    != Some(&result.correction_id)
                {
                    return None;
                }
                let name = &self.profiles.iter().find(|p| &p.id == profile_id)?.name;
                let (text, color) = outcome_text(name, &result.teaching);
                let retry = matches!(result.teaching, TeachingOutcome::Retryable { .. });
                (text, color, retry)
            }
        };
        let segment = segment.to_owned();
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .debug_selector(move || format!("naming-note-{index}"))
                .child(
                    caption(text)
                        .min_w_0()
                        .whitespace_normal()
                        .text_color(rgb(color)),
                )
                .when(retry, |row| {
                    let id = format!("retry-teaching-{segment}");
                    let control = self
                        .showing_review()
                        .then(|| self.review_control(&segment, id.clone(), cx));
                    let action = button(id.clone(), "Retry teaching").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.retry_naming_teaching(recording.clone(), segment.clone(), cx)
                        },
                    ));
                    let action = match &control {
                        Some(control) => Self::tracked_review_control(control, action),
                        None => action,
                    };
                    row.child(gated(id, action, self.busy_blocker()))
                }),
        )
    }
}

/// One finished direct suggestion confirmation, with the recording as read
/// afterwards. Individual transcript choices use the durable queue instead.
pub(super) struct NamedTurn {
    pub(super) navigation: u64,
    pub(super) recording: String,
    pub(super) segment: String,
    pub(super) profile_id: String,
    pub(super) result: Result<AssignAndTeachResult, String>,
    pub(super) detail: Result<reader::Document, String>,
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn shared_teaching_counts_once_and_clears_together() {
    let mut notes = Naming::default();
    let segments = [
        "first".to_owned(),
        "second".to_owned(),
        "independent".to_owned(),
    ];
    for segment in &segments {
        let example = VoiceExampleSummary {
            id: if segment == "independent" {
                "solo"
            } else {
                "joined"
            }
            .into(),
            profile_id: "person".into(),
            recording_id: "meeting".into(),
            track_id: "audio".into(),
            start_ms: 0,
            end_ms: 4000,
            model: "test".into(),
            revision: "1".into(),
            capture_domain: "system".into(),
            verified_at: String::new(),
            vector_dimensions: 2,
        };
        notes.record(
            "meeting",
            segment,
            Note::Named {
                profile_id: "person".into(),
                result: Box::new(AssignAndTeachResult {
                    correction_id: segment.clone(),
                    teaching: TeachingOutcome::Saved(example),
                }),
            },
        );
    }
    assert_eq!(notes.teaching_counts("meeting", segments.iter()), (2, 0, 0));
    notes.forget("meeting", "second");
    assert!(notes.held("meeting", "first").is_none());
    assert_eq!(notes.teaching_counts("meeting", segments.iter()), (1, 0, 0));
}
