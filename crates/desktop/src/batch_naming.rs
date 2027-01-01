//! Naming the picked segments as one person. Only segments the person picked are
//! sent, as they were shown when the person was chosen. Each row's result is the
//! shared naming note, so teaching is retried there without naming again.
use super::*;
use jesinia_domain::voice_samples::MIN_SAMPLE_MS;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicBool, Ordering},
};

/// A person chosen for the picks, not yet committed.
struct Armed {
    /// New for every choice, so a button drawn for an earlier one does nothing.
    choice: u64,
    recording: String,
    profile_id: String,
    turns: Vec<ReviewedTurn>,
}

struct Running {
    recording: String,
    count: usize,
    cancel: Arc<AtomicBool>,
}

/// What the last batch did, until the selection is left or cleared.
struct Done {
    recording: String,
    /// Every row sent, so named ones stay in view with their results.
    rows: HashSet<String>,
    named: usize,
    not_saved: usize,
    not_attempted: usize,
    /// Why nothing at all was saved.
    refused: Option<String>,
}

#[derive(Default)]
pub(super) struct BatchNaming {
    armed: Option<Armed>,
    /// Counts every choice made, never reused.
    choices: u64,
    running: Option<Running>,
    done: Option<Done>,
    /// Why the chosen person was dropped.
    dropped: bool,
    /// Holds a committed batch before its first row.
    #[cfg(test)]
    pub(super) hold: Option<Arc<tokio::sync::Semaphore>>,
}

/// One finished batch, with the recording as read afterwards.
pub(super) struct FinishedBatch {
    navigation: u64,
    recording: String,
    profile_id: String,
    segments: Vec<String>,
    result: Result<AssignAndTeachBatchResult, String>,
    detail: Result<reader::Document, String>,
}

impl BatchNaming {
    /// The choice its commit button was drawn for.
    #[cfg(test)]
    pub(super) fn armed_choice(&self) -> Option<u64> {
        self.armed.as_ref().map(|armed| armed.choice)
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
    /// named that wasn't shown.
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

    /// Names the picks for exactly the choice whose button was clicked.
    pub(super) fn commit_batch(&mut self, choice: u64, cx: &mut Context<Self>) {
        if self.busy_blocker().is_some() || self.batch_naming.running.is_some() {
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
        let segments: Vec<String> = armed
            .turns
            .iter()
            .map(|t| t.segment_id().to_owned())
            .collect();
        if self
            .group_eligibility_blocker(&armed.profile_id, &segments)
            .is_some()
        {
            cx.notify();
            return;
        }
        let Some(Armed {
            recording,
            profile_id,
            turns,
            ..
        }) = self.batch_naming.armed.take()
        else {
            return;
        };
        for segment in &segments {
            self.naming.forget(&recording, segment);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.batch_naming.done = None;
        self.batch_naming.running = Some(Running {
            recording: recording.clone(),
            count: segments.len(),
            cancel: cancel.clone(),
        });
        let navigation = self.navigation_generation;
        let speakers = self.speakers.clone();
        let library = self.library.clone();
        #[cfg(test)]
        let hold = self.batch_naming.hold.clone();
        self.task(
            "Naming the selected segments",
            async move {
                #[cfg(test)]
                if let Some(hold) = hold {
                    let _released = hold.acquire().await;
                }
                let result = speakers
                    .assign_and_teach_batch(AssignAndTeachBatchInput {
                        turns,
                        profile_id: profile_id.clone(),
                        confirmed: true,
                        cancel,
                    })
                    .await
                    .map_err(|error| error.to_string());
                let detail = library
                    .show(&recording)
                    .await
                    .map(reader::Document::new)
                    .map_err(|error| error.to_string());
                Ok(Update::BatchNamed(Box::new(FinishedBatch {
                    navigation,
                    recording,
                    profile_id,
                    segments,
                    result,
                    detail,
                })))
            },
            cx,
        );
    }

    /// The segment already started finishes; later ones are left alone.
    fn cancel_batch(&mut self, cx: &mut Context<Self>) {
        if let Some(running) = &self.batch_naming.running {
            running.cancel.store(true, Ordering::SeqCst);
        }
        cx.notify();
    }

    pub(super) fn receive_batch(&mut self, finished: FinishedBatch, cx: &mut Context<Self>) {
        let FinishedBatch {
            navigation,
            recording,
            profile_id,
            segments,
            result,
            detail,
        } = finished;
        self.batch_naming.running = None;
        let anchor = self.review_anchor();
        let mut done = Done {
            recording: recording.clone(),
            rows: segments.into_iter().collect(),
            named: 0,
            not_saved: 0,
            not_attempted: 0,
            refused: None,
        };
        let mut named = vec![];
        match result {
            Ok(result) => {
                for row in result.rows {
                    let outcome = match row.outcome {
                        BatchTurnOutcome::Named(result) => {
                            done.named += 1;
                            named.push(row.segment_id.clone());
                            Ok(*result)
                        }
                        BatchTurnOutcome::NotSaved(error) => {
                            done.not_saved += 1;
                            Err(error.to_string())
                        }
                        BatchTurnOutcome::NotAttempted => {
                            done.not_attempted += 1;
                            Err("Stopped before this segment was started.".into())
                        }
                    };
                    self.receive_naming(&recording, &row.segment_id, profile_id.clone(), outcome);
                }
            }
            Err(error) => done.refused = Some(error),
        }
        // Only saved names leave the selection; the rest can be tried again.
        self.deselect_segments(&recording, &named);
        self.batch_naming.done = Some(done);
        match detail {
            Ok(detail) if self.navigation_generation == navigation => {
                self.receive_detail(detail);
                self.refresh_transcript_review(&recording, cx);
            }
            Ok(_) if self.requested_recording.as_ref() == Some(&recording) => {
                self.meeting_recording_changed(recording, cx);
            }
            Ok(_) => {}
            Err(error) => {
                self.refresh_review_rows(anchor);
                self.report_failure(error, "Reopen the recording to see what was saved.");
            }
        }
        if !named.is_empty() {
            self.speaker_evidence_changed(cx);
        }
        self.reconcile_requested_rematches(cx);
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
        if let Some(error) = &done.refused {
            return format!("Nothing was saved: {error}");
        }
        let mut parts = vec![format!("{} named", done.named)];
        // Read from the rows, so a retry is counted.
        let (taught, skipped, unfinished) = self
            .naming
            .teaching_counts(&done.recording, done.rows.iter());
        for (count, what) in [
            (
                taught,
                if taught == 1 {
                    "voice example"
                } else {
                    "voice examples"
                },
            ),
            (skipped, "not taught"),
            (unfinished, "with teaching to retry"),
            (done.not_saved, "not saved"),
            (done.not_attempted, "not attempted"),
        ] {
            if count > 0 {
                parts.push(format!("{count} {what}"));
            }
        }
        let mut summary = parts.join(" · ");
        if done.not_saved + done.not_attempted > 0 {
            summary.push_str(". Segments not saved are still selected.");
        }
        summary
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

    /// Progress, the choice of person and the last result for the picks.
    pub(super) fn batch_panel(&self, recording: &str, cx: &mut Context<Self>) -> Stateful<Div> {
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
        if let Some(running) = &batch.running {
            if running.recording != recording {
                return panel;
            }
            let stopping = running.cancel.load(Ordering::SeqCst);
            return panel.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(caption(if stopping {
                        "Stopping after the segment in progress…".into()
                    } else {
                        format!("Naming {} selected…", running.count)
                    }))
                    .child(gated(
                        "batch-cancel",
                        button("batch-cancel", "Stop")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_batch(cx))),
                        None,
                    )),
            );
        }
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
