//! Naming the picked segments as one person through the durable speaker queue.
//! Only segments the person picked are sent, exactly as they were shown. The
//! panel follows the queue's pending and terminal group status without making
//! the rest of the workbench busy.
use super::*;
use jesinia_application::speakers::{
    EnqueueSpeakerDecisionOutcome, SpeakerDecisionKind, SpeakerDecisionOutcome,
    SpeakerDecisionQueueStatus,
};
use jesinia_domain::voice_samples::MIN_SAMPLE_MS;
use std::collections::{HashMap, HashSet};

/// A person chosen for the picks, not yet committed.
struct Armed {
    /// New for every choice, so a button drawn for an earlier one does nothing.
    choice: u64,
    recording: String,
    profile_id: String,
    turns: Vec<ReviewedTurn>,
}

/// A submitted selected-group decision followed by its durable queue ID.
#[derive(Clone)]
struct PendingGroup {
    recording: String,
    profile_id: String,
    segment_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DoneOutcome {
    Applied,
    Cancelled,
    NotSaved(String),
}

/// What the last group did, until the selection is left or cleared.
struct Done {
    recording: String,
    /// Every row sent, so named ones stay in view with their results.
    rows: HashSet<String>,
    profile_id: String,
    named: usize,
    /// Saved segment/correction pairs, checked again after detail refreshes.
    corrections: Vec<(String, String)>,
    /// Whether the group's saved teaching still covers every saved row.
    teaching_saved: bool,
    outcome: DoneOutcome,
}

#[derive(Clone)]
struct PendingBatch {
    id: String,
    profile_id: String,
    segment_ids: Vec<String>,
    status: SpeakerDecisionQueueStatus,
}

#[derive(Default)]
pub(super) struct BatchNaming {
    armed: Option<Armed>,
    /// Counts every choice made, never reused.
    choices: u64,
    done: Option<Done>,
    /// Submitted group decisions waiting for their durable terminal state.
    tracked: HashMap<String, PendingGroup>,
    /// Why the chosen person was dropped.
    dropped: bool,
}

impl BatchNaming {
    /// The choice its commit button was drawn for.
    #[cfg(test)]
    pub(super) fn armed_choice(&self) -> Option<u64> {
        self.armed.as_ref().map(|armed| armed.choice)
    }

    #[cfg(test)]
    pub(super) fn tracked_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.tracked.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// The rows the last batch sent from this recording.
    pub(super) fn rows(&self, recording: &str) -> Option<&HashSet<String>> {
        self.done
            .as_ref()
            .filter(|done| done.recording == recording)
            .map(|done| &done.rows)
    }

    /// The picks changed, so the chosen person no longer covers them.
    pub(super) fn disarm(&mut self) {
        self.armed = None;
        self.dropped = false;
    }

    /// The selection was opened, left or cleared.
    pub(super) fn reset(&mut self) {
        self.disarm();
        self.done = None;
    }

    /// A reload that changed a pick drops the chosen person, so nothing is
    /// named that wasn't shown. Saved group feedback only counts corrections
    /// that are still the current speaker decision.
    pub(super) fn detail_changed(&mut self, detail: &RecordingDetail) {
        let changed = self.armed.as_ref().is_some_and(|armed| {
            armed.recording == detail.recording.id
                && armed
                    .turns
                    .iter()
                    .any(|turn| detail.reviewed_turn(turn.segment_id()).as_ref() != Some(turn))
        });
        if changed {
            self.armed = None;
            self.dropped = true;
        }
        if let Some(done) = self.done.as_mut()
            && done.recording == detail.recording.id
            && done.outcome == DoneOutcome::Applied
        {
            let current = done
                .corrections
                .iter()
                .filter(|(segment, correction)| {
                    jesinia_domain::corrections::speaker_decision(segment, &detail.corrections)
                        .is_some_and(|current| &current.id == correction)
                })
                .count();
            if current == 0 {
                self.done = None;
            } else {
                if current < done.corrections.len() {
                    // Reassigning a contributor can retire a joined example.
                    done.teaching_saved = false;
                }
                done.named = current;
            }
        }
    }
}

impl Workbench {
    /// Chooses the person and keeps the picked turns as this frame shows them.
    fn arm_batch(&mut self, seen: u64, profile_id: String, cx: &mut Context<Self>) {
        // A reload since the frame was drawn: let the person look again.
        if seen != self.meeting_work.reader_revision {
            cx.notify();
            return;
        }
        let Some(selected) = self.selected_segments() else {
            return;
        };
        let Some(detail) = &self.detail else {
            return;
        };
        let turns = detail
            .segments
            .iter()
            .filter(|segment| selected.contains(&segment.id))
            .filter_map(|segment| detail.reviewed_turn(&segment.id))
            .collect();
        self.batch_naming.choices += 1;
        self.batch_naming.armed = Some(Armed {
            choice: self.batch_naming.choices,
            recording: detail.recording.id.clone(),
            profile_id,
            turns,
        });
        self.batch_naming.dropped = false;
        cx.notify();
    }

    /// Whether the choice still covers what the selection view shows.
    fn covers_selection(&self, armed: &Armed) -> bool {
        let shown = self.speaker_review.selected_only
            && self.showing_review()
            && self.requested_recording.as_ref() == Some(&armed.recording)
            && self
                .detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == armed.recording);
        shown
            && self.profiles.iter().any(|p| p.id == armed.profile_id)
            && self.selected_segments().is_some_and(|selected| {
                selected.len() == armed.turns.len()
                    && armed
                        .turns
                        .iter()
                        .all(|turn| selected.contains(turn.segment_id()))
            })
    }

    /// Every durable group still waiting for this recording, in queue order,
    /// including admitted submissions whose status snapshot has not arrived yet.
    fn pending_batch_groups(&self, recording: &str) -> Vec<PendingBatch> {
        let status = self.speaker_queue_view.status.as_ref().filter(|status| {
            self.speaker_queue_view.recording.as_deref() == Some(recording)
                && status.recording_id == recording
        });
        let mut pending = Vec::new();
        if let Some(status) = status {
            for entry in &status.entries {
                let SpeakerDecisionKind::SelectedGroup {
                    profile_id,
                    segment_ids,
                } = &entry.decision
                else {
                    continue;
                };
                if matches!(
                    entry.status,
                    SpeakerDecisionQueueStatus::Queued | SpeakerDecisionQueueStatus::Claimed
                ) {
                    pending.push(PendingBatch {
                        id: entry.id.clone(),
                        profile_id: profile_id.clone(),
                        segment_ids: segment_ids.clone(),
                        status: entry.status,
                    });
                }
            }
        }
        for (id, group) in &self.batch_naming.tracked {
            if group.recording != recording || pending.iter().any(|pending| &pending.id == id) {
                continue;
            }
            let terminal = status.is_some_and(|status| {
                status.entries.iter().any(|entry| {
                    &entry.id == id
                        && matches!(
                            entry.status,
                            SpeakerDecisionQueueStatus::Settled
                                | SpeakerDecisionQueueStatus::Cancelled
                        )
                })
            });
            if !terminal {
                pending.push(PendingBatch {
                    id: id.clone(),
                    profile_id: group.profile_id.clone(),
                    segment_ids: group.segment_ids.clone(),
                    status: SpeakerDecisionQueueStatus::Queued,
                });
            }
        }
        pending
    }

    /// Whether this turn already belongs to a durable or admitting group.
    pub(super) fn segment_in_pending_group(&self, recording: &str, segment_id: &str) -> bool {
        self.pending_batch_groups(recording)
            .iter()
            .any(|group| group.segment_ids.iter().any(|id| id == segment_id))
    }

    fn receive_batch_admission(
        &mut self,
        item_id: String,
        pending: PendingGroup,
        result: Result<EnqueueSpeakerDecisionOutcome, ()>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(EnqueueSpeakerDecisionOutcome::Enqueued(entry))
            | Ok(EnqueueSpeakerDecisionOutcome::Duplicate(entry)) => {
                // A duplicate resolves to the existing durable entry's ID.
                self.batch_naming.tracked.remove(&item_id);
                self.batch_naming.tracked.insert(entry.id, pending);
                self.batch_naming.done = None;
                self.sync_batch_queue(cx);
            }
            Err(()) => {
                self.batch_naming.tracked.remove(&item_id);
            }
        }
        cx.notify();
    }

    /// Names the picks for exactly the choice whose button was clicked.
    pub(super) fn commit_batch(&mut self, choice: u64, cx: &mut Context<Self>) {
        if self.busy_blocker().is_some() {
            return;
        }
        // A button from an earlier choice leaves the newer one alone.
        let Some(armed) = self
            .batch_naming
            .armed
            .as_ref()
            .filter(|armed| armed.choice == choice)
        else {
            return;
        };
        if !self.covers_selection(armed) {
            self.batch_naming.disarm();
            cx.notify();
            return;
        }
        let recording = armed.recording.clone();
        let profile_id = armed.profile_id.clone();
        let segments: Vec<String> = armed
            .turns
            .iter()
            .map(|turn| turn.segment_id().to_owned())
            .collect();
        let pending_groups = self.pending_batch_groups(&recording);
        if pending_groups.iter().any(|pending| {
            pending
                .segment_ids
                .iter()
                .any(|segment| segments.contains(segment))
        }) {
            cx.notify();
            return;
        }
        if self
            .group_eligibility_blocker(&profile_id, &segments)
            .is_some()
        {
            cx.notify();
            return;
        }
        let stale = {
            let Some(detail) = self
                .detail
                .as_ref()
                .filter(|detail| detail.recording.id == recording)
            else {
                self.batch_naming.disarm();
                cx.notify();
                return;
            };
            self.batch_naming.armed.as_ref().is_some_and(|armed| {
                armed
                    .turns
                    .iter()
                    .any(|turn| detail.reviewed_turn(turn.segment_id()).as_ref() != Some(turn))
            })
        };
        if stale {
            self.batch_naming.armed = None;
            self.batch_naming.dropped = true;
            cx.notify();
            return;
        }
        let item = {
            let Some(detail) = self.detail.as_ref() else {
                return;
            };
            match self
                .speaker_queue
                .prepare_group(detail, &profile_id, &segments)
            {
                Ok(item) => item,
                Err(error) => {
                    self.report_failure(
                        format!("Couldn’t prepare this batch. {error}"),
                        "Check the selection and try again.",
                    );
                    cx.notify();
                    return;
                }
            }
        };
        self.batch_naming.armed = None;
        for segment in &segments {
            self.naming.forget(&recording, segment);
        }
        let item_id = item.id.clone();
        let pending = PendingGroup {
            recording,
            profile_id,
            segment_ids: segments,
        };
        self.queue_speaker_decision_with(item, cx, move |this, result, cx| {
            this.receive_batch_admission(item_id, pending, result, cx);
        });
        cx.notify();
    }

    /// Apply durable group outcomes to selection and concise batch feedback.
    pub(super) fn sync_batch_queue(&mut self, cx: &mut Context<Self>) {
        if self.batch_naming.tracked.is_empty() {
            return;
        }
        let relevant: Vec<(
            String,
            SpeakerDecisionQueueStatus,
            Option<SpeakerDecisionOutcome>,
        )> = {
            let Some(status) = self.speaker_queue_view.status.as_ref() else {
                return;
            };
            if self.speaker_queue_view.recording.as_deref() != Some(status.recording_id.as_str()) {
                return;
            }
            status
                .entries
                .iter()
                .filter_map(|entry| {
                    let pending = self.batch_naming.tracked.get(&entry.id)?;
                    if pending.recording != status.recording_id {
                        return None;
                    }
                    match entry.status {
                        SpeakerDecisionQueueStatus::Queued
                        | SpeakerDecisionQueueStatus::Claimed => None,
                        SpeakerDecisionQueueStatus::Cancelled
                        | SpeakerDecisionQueueStatus::Settled => {
                            Some((entry.id.clone(), entry.status, entry.outcome.clone()))
                        }
                    }
                })
                .collect()
        };
        if relevant.is_empty() {
            return;
        }
        let mut changed = false;
        let mut changed_recording = None;
        for (id, state, outcome) in relevant {
            let Some(pending) = self.batch_naming.tracked.get(&id).cloned() else {
                continue;
            };
            let (done, applied) = match state {
                SpeakerDecisionQueueStatus::Cancelled => (
                    Done {
                        recording: pending.recording.clone(),
                        rows: pending.segment_ids.iter().cloned().collect(),
                        profile_id: pending.profile_id.clone(),
                        named: 0,
                        corrections: vec![],
                        teaching_saved: false,
                        outcome: DoneOutcome::Cancelled,
                    },
                    false,
                ),
                SpeakerDecisionQueueStatus::Settled => match outcome {
                    Some(SpeakerDecisionOutcome::Applied { correction_ids }) => {
                        let corrections = pending
                            .segment_ids
                            .iter()
                            .cloned()
                            .zip(correction_ids.iter().cloned())
                            .collect();
                        (
                            Done {
                                recording: pending.recording.clone(),
                                rows: pending.segment_ids.iter().cloned().collect(),
                                profile_id: pending.profile_id.clone(),
                                named: correction_ids.len(),
                                corrections,
                                teaching_saved: true,
                                outcome: DoneOutcome::Applied,
                            },
                            true,
                        )
                    }
                    Some(SpeakerDecisionOutcome::Failed { reason })
                    | Some(SpeakerDecisionOutcome::Skipped { reason })
                    | Some(SpeakerDecisionOutcome::Conflict { reason }) => (
                        Done {
                            recording: pending.recording.clone(),
                            rows: pending.segment_ids.iter().cloned().collect(),
                            profile_id: pending.profile_id.clone(),
                            named: 0,
                            corrections: vec![],
                            teaching_saved: false,
                            outcome: DoneOutcome::NotSaved(reason),
                        },
                        false,
                    ),
                    None => (
                        Done {
                            recording: pending.recording.clone(),
                            rows: pending.segment_ids.iter().cloned().collect(),
                            profile_id: pending.profile_id.clone(),
                            named: 0,
                            corrections: vec![],
                            teaching_saved: false,
                            outcome: DoneOutcome::NotSaved(
                                "The batch finished without an outcome.".into(),
                            ),
                        },
                        false,
                    ),
                },
                SpeakerDecisionQueueStatus::Queued | SpeakerDecisionQueueStatus::Claimed => {
                    continue;
                }
            };
            self.batch_naming.tracked.remove(&id);
            if applied {
                self.deselect_segments(&pending.recording, &pending.segment_ids);
            }
            changed_recording = Some(pending.recording);
            self.batch_naming.done = Some(done);
            changed = true;
        }
        if changed {
            let recording = changed_recording.unwrap_or_default();
            if self
                .detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == recording)
            {
                let anchor = self.review_anchor();
                self.refresh_review_rows(anchor);
            }
            self.stop_hidden_row_playback(cx);
            cx.notify();
        }
    }

    /// Said on a picked row before anything is named.
    pub(super) fn short_turn_label(
        &self,
        segment: &TranscriptSegment,
        index: usize,
    ) -> Option<Div> {
        let (start, end) = segment.start_ms.zip(segment.end_ms)?;
        (end - start < MIN_SAMPLE_MS).then(|| {
            div()
                .debug_selector(move || format!("review-short-{index}"))
                .child(caption(format!(
                    "{} Select adjacent short segments by the same person to try teaching them together.",
                    TeachingSkip::TooShort.explanation()
                )))
        })
    }

    fn batch_summary(&self, done: &Done) -> String {
        match &done.outcome {
            DoneOutcome::Applied => {
                let name = self
                    .profiles
                    .iter()
                    .find(|profile| profile.id == done.profile_id)
                    .map(|profile| profile.name.clone())
                    .unwrap_or_else(|| "selected person".into());
                let named = format!("{} named as {name}.", done.named);
                if done.teaching_saved {
                    format!("{named} Voice teaching saved.")
                } else {
                    named
                }
            }
            DoneOutcome::Cancelled => "Nothing was saved. The batch was cancelled.".into(),
            DoneOutcome::NotSaved(reason) => format!("Nothing was saved: {reason}"),
        }
    }

    /// The summary shown for the last batch on this recording.
    #[cfg(test)]
    pub(super) fn batch_summary_text(&self, recording: &str) -> Option<String> {
        let done = self
            .batch_naming
            .done
            .as_ref()
            .filter(|done| done.recording == recording)?;
        Some(self.batch_summary(done))
    }

    fn batch_pending_row(&self, index: usize, group: PendingBatch, cx: &mut Context<Self>) -> Div {
        let name = self
            .profiles
            .iter()
            .find(|profile| profile.id == group.profile_id)
            .map(|profile| profile.name.clone())
            .unwrap_or_else(|| "selected person".into());
        let count = group.segment_ids.len();
        let noun = if count == 1 { "segment" } else { "segments" };
        let first = group.segment_ids.first().and_then(|id| {
            self.detail
                .as_ref()?
                .segments
                .iter()
                .find(|row| &row.id == id)
        });
        let start = first
            .and_then(|row| row.start_ms)
            .map(|ms| format!(" from {}", library::time_label(Some(ms))))
            .unwrap_or_default();
        let state = if group.status == SpeakerDecisionQueueStatus::Queued {
            "Queued"
        } else {
            "Working"
        };
        let text = format!("{name} · {count} {noun}{start} · {state}");
        let cancel_label = format!("Cancel {count} {noun}{start} for {name}");
        let decision_id = group.id.clone();
        let button_id = format!("batch-cancel-{}", group.id);
        let cancel = gated(
            button_id.clone(),
            button(button_id.clone(), "Cancel")
                .accessibility_label(cancel_label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.cancel_speaker_queue_decision(decision_id.clone(), cx)
                })),
            self.shutdown_blocker(),
        );
        let index_selector = format!("batch-cancel-{index}");
        let cancel = div()
            .debug_selector(move || index_selector.clone())
            .flex()
            .flex_shrink_0()
            .child(cancel);
        let cancel = if index == 0 {
            div()
                .debug_selector(|| "batch-cancel".into())
                .flex()
                .flex_shrink_0()
                .child(cancel)
        } else {
            cancel
        };
        let row_id = format!("batch-pending-{}", group.id);
        let row = div()
            .debug_selector(move || row_id.clone())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(caption(text).min_w_0().whitespace_normal())
            .child(cancel);
        let index_selector = format!("batch-pending-{index}");
        div()
            .debug_selector(move || index_selector.clone())
            .child(row)
    }

    /// Progress, the choice of person and the last result for the picks.
    pub(super) fn batch_panel(&self, recording: &str, cx: &mut Context<Self>) -> Stateful<Div> {
        let pending = self.pending_batch_groups(recording);
        let overlaps = self.selected_segments().is_some_and(|selected| {
            pending
                .iter()
                .any(|group| group.segment_ids.iter().any(|id| selected.contains(id)))
        });
        let batch = &self.batch_naming;
        let panel = div()
            .id("batch-naming")
            .debug_selector(|| "batch-naming".into())
            .min_h_0()
            .max_h(px(200.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .px_5();
        let pending = (!pending.is_empty()).then(|| {
            div()
                .debug_selector(|| "batch-pending".into())
                .flex()
                .flex_wrap()
                .gap_x_5()
                .gap_y_2()
                .flex_shrink_0()
                .children(
                    pending
                        .into_iter()
                        .enumerate()
                        .map(|(index, group)| self.batch_pending_row(index, group, cx)),
                )
        });
        let panel = panel.when_some(pending, |panel, pending| panel.child(pending));
        let short = self.short_window;
        let summary = batch
            .done
            .as_ref()
            .filter(|d| d.recording == recording)
            .map(|done| {
                div()
                    .debug_selector(|| "batch-summary".into())
                    .child(caption(self.batch_summary(done)).whitespace_normal())
            });
        let count = self.selected_segments().map_or(0, HashSet::len);
        if !self.speaker_review.selected_only || count == 0 {
            return panel.children(summary);
        }
        if overlaps {
            return panel.child(
                caption("Already queued. Clear the selection to pick another group.")
                    .whitespace_normal(),
            );
        }
        let armed = batch.armed.as_ref().filter(|a| a.recording == recording);
        let seen = self.meeting_work.reader_revision;
        let noun = if count == 1 { "segment" } else { "segments" };
        let disclosure = div().debug_selector(|| "batch-disclosure".into()).child(
            caption(format!(
                "Choose one person for the {count} selected {noun}. Clear audio teaches their voice. Adjacent short segments may share one example."
            ))
            .whitespace_normal(),
        );
        let dropped = batch
            .dropped
            .then(|| caption("A selected segment changed. Look again, then choose the person."));
        let people = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(self.profiles.iter().map(|profile| {
                let id = format!("batch-person-{}", profile.id);
                let profile_id = profile.id.clone();
                let chosen = armed.is_some_and(|armed| armed.profile_id == profile.id);
                let me = self.marks_me(&profile.id, &profile.name);
                let mark = me.then(|| me_view::me_mark(format!("batch-me-{}", profile.id)));
                gated(
                    id.clone(),
                    choice(id, profile.name.clone(), chosen)
                        .accessibility_label(me_view::spoken_name(&profile.name, me))
                        .gap_1()
                        .children(mark)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.arm_batch(seen, profile_id.clone(), cx)
                        })),
                    self.busy_blocker(),
                )
            }));
        let commit = armed.and_then(|armed| {
            let person = self.profiles.iter().find(|p| p.id == armed.profile_id)?;
            let id = format!("batch-commit-{}", armed.choice);
            let shown = armed.choice;
            let name = self.named_with_me(&person.id, &person.name);
            let segments: Vec<String> = armed
                .turns
                .iter()
                .map(|turn| turn.segment_id().to_owned())
                .collect();
            let blocker = self
                .busy_blocker()
                .or_else(|| self.group_eligibility_blocker(&armed.profile_id, &segments));
            Some(
                self.eligibility_gated(
                    id.clone(),
                    primary(id, format!("Name {} {noun} as {name}", armed.turns.len()))
                        .on_click(cx.listener(move |this, _, _, cx| this.commit_batch(shown, cx))),
                    blocker,
                    cx,
                ),
            )
        });
        // The panel scrolls, so a short window shows what takes input first.
        if short {
            let notice = self.speaker_eligibility_failure_notice(
                "eligibility-retry-batch",
                "eligibility-retry-batch-button",
                cx,
            );
            panel
                .children(commit)
                .child(people)
                .children(dropped)
                .child(disclosure)
                .when_some(notice, |panel, notice| panel.child(notice))
                .children(summary)
        } else {
            let notice = self.speaker_eligibility_failure_notice(
                "eligibility-retry-batch",
                "eligibility-retry-batch-button",
                cx,
            );
            panel
                .children(summary)
                .child(disclosure)
                .children(dropped)
                .child(people)
                .children(commit.map(|commit| div().flex().child(commit)))
                .when_some(notice, |panel, notice| panel.child(notice))
        }
    }
}
