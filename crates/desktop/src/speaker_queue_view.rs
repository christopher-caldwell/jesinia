//! The workbench side of durable individual speaker choices.
//!
//! One subscription and one watched recording are kept at a time. A click
//! prepares only its exact target evidence on the UI thread and queues on
//! Tokio; the runner performs inference without making the workbench busy.
//! Pending notes can be cancelled, durable outcomes refresh the current reader
//! safely, and confirmed notes remain tied to their surviving correction.
use super::*;
use crate::speaker_queue::{
    QueueRefresh, QueueRefreshTicket, RecordingQueueStatus, RetrySpeakerDecisionOutcome,
};
use jesinia_application::speakers::{
    CancelSpeakerDecisionOutcome, EnqueueSpeakerDecision, EnqueueSpeakerDecisionOutcome,
    SpeakerDecisionKind, SpeakerDecisionOutcome, SpeakerDecisionQueueEntry,
    SpeakerDecisionQueueStatus,
};
use jesinia_domain::corrections::speaker_decision;
use std::collections::{HashMap, HashSet};
use tokio::sync::broadcast;

#[derive(Default)]
pub(super) struct View {
    pub(super) recording: Option<String>,
    pub(super) status: Option<RecordingQueueStatus>,
    status_refreshing: bool,
    status_failed: bool,
    refresh_ticket: Option<QueueRefreshTicket>,
    detail_refreshing: bool,
    detail_generation: u64,
    pending_detail_corrections: Vec<String>,
    pending_detail_conflict: bool,
}

/// One compact, recording-scoped count of durable speaker choices. It counts
/// every decision kind by status and outcome, never only the individual rows
/// that currently have inline controls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct QueueProgress {
    pub(super) queued: usize,
    pub(super) working: usize,
    pub(super) saved: usize,
    pub(super) not_saved: usize,
    pub(super) cancelled: usize,
}

impl QueueProgress {
    pub(super) fn from_status(status: &RecordingQueueStatus) -> Self {
        let mut progress = Self::default();
        for entry in &status.entries {
            match entry.status {
                SpeakerDecisionQueueStatus::Queued => progress.queued += 1,
                SpeakerDecisionQueueStatus::Claimed => progress.working += 1,
                SpeakerDecisionQueueStatus::Cancelled => progress.cancelled += 1,
                SpeakerDecisionQueueStatus::Settled => match entry.outcome {
                    Some(SpeakerDecisionOutcome::Applied { .. }) => progress.saved += 1,
                    Some(_) | None => progress.not_saved += 1,
                },
            }
        }
        progress
    }

    pub(super) fn total(&self) -> usize {
        self.queued + self.working + self.saved + self.not_saved + self.cancelled
    }

    pub(super) fn pending(&self) -> usize {
        self.queued + self.working
    }

    pub(super) fn text(&self) -> Option<String> {
        if self.total() == 0 {
            return None;
        }
        let mut parts = Vec::new();
        for (count, label) in [
            (self.queued, "queued"),
            (self.working, "working"),
            (self.saved, "saved"),
            (self.not_saved, "not saved"),
            (self.cancelled, "cancelled"),
        ] {
            if count > 0 {
                parts.push(format!("{count} {label}"));
            }
        }
        Some(parts.join(" · "))
    }
}

#[derive(Clone)]
struct RetryBinding {
    decision_id: String,
    recording_id: String,
    segment_id: String,
    profile_id: Option<String>,
}

struct NoteSpec {
    text: String,
    color: u32,
    pending: Option<String>,
    retry: Option<RetryBinding>,
}

fn suggestion_action_label(action: SuggestionQueueAction) -> &'static str {
    match action {
        SuggestionQueueAction::Accept => "Accepting suggestion for",
        SuggestionQueueAction::Replace => "Choosing another person for",
        SuggestionQueueAction::Reject => "Rejecting suggestion for",
    }
}

impl View {
    /// Whether the current view still has pending durable choices or has not
    /// finished reading them, so Re-identify should wait for durable truth.
    pub(super) fn needs_deferred_rematch(&self, recording: &str) -> bool {
        if self.recording.as_deref() != Some(recording)
            || self.status_refreshing
            || self.status_failed
        {
            return true;
        }
        self.status
            .as_ref()
            .filter(|status| status.recording_id == recording)
            .is_none_or(|status| QueueProgress::from_status(status).pending() > 0)
    }

    #[cfg(test)]
    fn busy(&self) -> bool {
        self.status_refreshing || self.detail_refreshing
    }

    #[cfg(test)]
    pub(super) fn settled(&self) -> bool {
        let Some(recording) = self.recording.as_deref() else {
            return true;
        };
        if self.busy() {
            return false;
        }
        if self.status_failed {
            return true;
        }
        self.status.as_ref().is_some_and(|status| {
            status.recording_id == recording
                && status.entries.iter().all(|entry| {
                    !matches!(
                        entry.status,
                        SpeakerDecisionQueueStatus::Queued | SpeakerDecisionQueueStatus::Claimed
                    )
                })
        })
    }
}

impl Workbench {
    /// Start the workbench's one bounded subscription for watched status and
    /// runner progress. Runner events are only wake-ups for deferred requests;
    /// durable queue rows decide settlement.
    pub(super) fn start_speaker_queue_updates(&mut self, cx: &mut Context<Self>) {
        let mut updates = self.speaker_queue.subscribe();
        let mut runner_events = self.speaker_queue.subscribe_runner_events();
        cx.spawn(async move |this, cx| {
            loop {
                tokio::select! {
                    update = updates.recv() => match update {
                        Ok(status) => {
                            if this
                                .update(cx, |this, cx| {
                                    this.receive_speaker_queue_status(status, cx);
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            let Ok((controller, runtime, recording, snapshot)) =
                                this.update(cx, |this, _| {
                                    let recording = this.speaker_queue_view.recording.clone();
                                    let snapshot = recording
                                        .as_deref()
                                        .and_then(|recording| this.speaker_queue.snapshot(recording));
                                    (
                                        this.speaker_queue.clone(),
                                        this.runtime.clone(),
                                        recording,
                                        snapshot,
                                    )
                                })
                            else {
                                return;
                            };
                            let Some(recording) = recording else {
                                continue;
                            };
                            if let Some(snapshot) = snapshot
                                && this
                                    .update(cx, |this, cx| {
                                        this.receive_speaker_queue_status(snapshot, cx);
                                    })
                                    .is_err()
                            {
                                return;
                            }
                            let handle = runtime.spawn(async move {
                                controller.refresh_recording(&recording).await
                            });
                            let result = handle.await;
                            if this
                                .update(cx, |this, cx| {
                                    if let Ok(Ok(QueueRefresh::Current(status))) = result {
                                        this.receive_speaker_queue_status(status, cx);
                                    }
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    },
                    event = runner_events.recv() => match event {
                        Ok(event) => {
                            if this
                                .update(cx, |this, cx| {
                                    this.receive_speaker_queue_runner_event(event, cx);
                                })
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if this
                                .update(cx, |this, cx| this.wake_all_requested_rematches(cx))
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            }
        })
        .detach();
    }

    /// A queue enqueue starts on the click thread, before storage acknowledges
    /// it. Deferred Re-identify waits for this gap and for durable settlement.
    fn begin_speaker_queue_enqueue(&mut self, recording: &str, cx: &mut Context<Self>) {
        *self
            .speaker_queue_enqueues
            .entry(recording.to_owned())
            .or_default() += 1;
        if !self.rematch.requested.is_empty() {
            self.wake_deferred_rematch(cx);
        }
    }

    fn finish_speaker_queue_enqueue(&mut self, recording: &str, cx: &mut Context<Self>) {
        if let Some(count) = self.speaker_queue_enqueues.get_mut(recording) {
            if *count <= 1 {
                self.speaker_queue_enqueues.remove(recording);
            } else {
                *count -= 1;
            }
        }
        if self.rematch.requested.contains(recording) {
            self.wake_deferred_rematch(cx);
        }
    }

    pub(super) fn queue_needs_deferred_rematch(&self, recording: &str) -> bool {
        self.speaker_queue_enqueues
            .get(recording)
            .copied()
            .unwrap_or(0)
            > 0
            || self.speaker_queue_view.needs_deferred_rematch(recording)
    }

    pub(super) fn queue_progress(&self, recording: &str) -> Option<QueueProgress> {
        let status = self.speaker_queue_view.status.as_ref()?;
        if self.speaker_queue_view.recording.as_deref() != Some(recording)
            || status.recording_id != recording
        {
            return None;
        }
        let progress = QueueProgress::from_status(status);
        (progress.total() > 0).then_some(progress)
    }

    pub(super) fn queue_progress_text(&self, recording: &str) -> Option<String> {
        self.queue_progress(recording)
            .and_then(|progress| progress.text())
    }

    /// Bind queue status to the current recording, evicting any previous
    /// recording's snapshot and reading the durable rows once.
    pub(super) fn bind_speaker_queue_recording(
        &mut self,
        recording_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.speaker_queue_view.recording.as_deref() == Some(recording_id) {
            return;
        }
        if let Some(old) = self.speaker_queue_view.recording.take() {
            self.speaker_queue.unwatch_recording(&old);
        }
        self.speaker_queue_view = View {
            recording: Some(recording_id.to_owned()),
            // A read from a previous visit must never match the next visit.
            detail_generation: self.speaker_queue_view.detail_generation + 1,
            ..Default::default()
        };
        let ticket = self.speaker_queue.watch_recording(recording_id);
        self.spawn_speaker_queue_refresh(ticket, cx);
    }

    /// Leave the current recording: evict its snapshot and make late reads
    /// stale so they cannot resurrect it.
    pub(super) fn unbind_speaker_queue_recording(&mut self, recording_id: &str) {
        if self.speaker_queue_view.recording.as_deref() != Some(recording_id) {
            return;
        }
        self.speaker_queue.unwatch_recording(recording_id);
        self.speaker_queue_view = View {
            detail_generation: self.speaker_queue_view.detail_generation + 1,
            ..Default::default()
        };
    }

    fn spawn_speaker_queue_refresh(&mut self, ticket: QueueRefreshTicket, cx: &mut Context<Self>) {
        self.speaker_queue_view.status_refreshing = true;
        self.speaker_queue_view.status_failed = false;
        self.speaker_queue_view.refresh_ticket = Some(ticket.clone());
        let controller = self.speaker_queue.clone();
        let task_ticket = ticket.clone();
        let handle = self
            .runtime
            .spawn(async move { controller.read_refresh(task_ticket).await });
        cx.spawn(async move |this, cx| {
            let result = handle.await;
            let recording = ticket.recording_id().to_owned();
            let _ = this.update(cx, |this, cx| {
                if this.speaker_queue_view.recording.as_deref() != Some(recording.as_str()) {
                    return;
                }
                if this.speaker_queue_view.refresh_ticket.as_ref() == Some(&ticket) {
                    this.speaker_queue_view.status_refreshing = false;
                }
                match result {
                    Ok(Ok(QueueRefresh::Current(status))) => {
                        this.receive_speaker_queue_status(status, cx);
                    }
                    Ok(Ok(QueueRefresh::Stale)) => {}
                    Ok(Err(error)) => {
                        this.speaker_queue_view.status_failed = true;
                        this.report_failure(
                            format!("Couldn’t read pending speaker choices. {error}"),
                            "Reopen the recording or try again.",
                        );
                    }
                    Err(error) => {
                        this.speaker_queue_view.status_failed = true;
                        this.report_failure(
                            format!("Reading pending speaker choices stopped. {error}"),
                            "Reopen the recording or try again.",
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn receive_speaker_queue_status(
        &mut self,
        status: RecordingQueueStatus,
        cx: &mut Context<Self>,
    ) {
        if self.speaker_queue_view.recording.as_deref() != Some(status.recording_id.as_str())
            || self
                .requested_recording
                .as_deref()
                .is_some_and(|id| id != status.recording_id)
        {
            return;
        }
        if self
            .detail
            .as_ref()
            .is_some_and(|detail| detail.recording.id != status.recording_id)
        {
            return;
        }
        if self
            .speaker_queue_view
            .status
            .as_ref()
            .is_some_and(|current| current.generation >= status.generation)
        {
            return;
        }
        if self
            .speaker_queue_view
            .refresh_ticket
            .as_ref()
            .is_some_and(|ticket| status.generation < ticket.generation())
        {
            return;
        }
        let recording = status.recording_id.clone();
        let previous = self.speaker_queue_view.status.take();
        let previous_entries: HashMap<&str, &SpeakerDecisionQueueEntry> = previous
            .as_ref()
            .map(|previous| {
                previous
                    .entries
                    .iter()
                    .map(|entry| (entry.id.as_str(), entry))
                    .collect()
            })
            .unwrap_or_default();
        let current_detail = self
            .detail
            .as_ref()
            .filter(|detail| detail.recording.id == recording);
        let current_corrections: HashSet<&str> = current_detail
            .map(|detail| {
                detail
                    .corrections
                    .iter()
                    .map(|correction| correction.id.as_str())
                    .collect()
            })
            .unwrap_or_default();
        let mut newly_applied = false;
        let mut suggestion_terminal = false;
        let mut needs_detail = false;
        let mut missing_corrections = Vec::new();
        for entry in &status.entries {
            let old = previous_entries.get(entry.id.as_str()).copied();
            let newly_terminal = entry.status == SpeakerDecisionQueueStatus::Settled
                && old.is_none_or(|old| {
                    old.status != SpeakerDecisionQueueStatus::Settled
                        || old.outcome != entry.outcome
                });
            if newly_terminal && matches!(entry.decision, SpeakerDecisionKind::Suggestion { .. }) {
                suggestion_terminal = true;
            }
            match &entry.outcome {
                Some(SpeakerDecisionOutcome::Applied { correction_ids })
                    if entry.status == SpeakerDecisionQueueStatus::Settled =>
                {
                    if newly_terminal {
                        newly_applied = true;
                    }
                    if current_detail.is_some() {
                        for id in correction_ids {
                            if !current_corrections.contains(id.as_str()) {
                                missing_corrections.push(id.clone());
                            }
                        }
                    }
                }
                Some(SpeakerDecisionOutcome::Conflict { .. }) if newly_terminal => {
                    needs_detail = true;
                }
                _ => {}
            }
        }
        self.speaker_queue_view.status = Some(status);
        if newly_applied {
            self.speaker_evidence_changed(cx);
        }
        self.wake_requested_rematch_for(&recording, cx);
        if suggestion_terminal {
            self.rematch_candidates_stale();
            self.follow_rematch_candidates(cx);
        }
        if !missing_corrections.is_empty() || needs_detail {
            self.request_speaker_detail_refresh(recording, missing_corrections, needs_detail, cx);
        }
        self.sync_batch_queue(cx);
        cx.notify();
    }

    /// Coalesce detail reads while one is in flight. Repeated status updates
    /// only extend the pending correction set instead of spawning another read.
    fn request_speaker_detail_refresh(
        &mut self,
        recording: String,
        expected_corrections: Vec<String>,
        needs_conflict_refresh: bool,
        cx: &mut Context<Self>,
    ) {
        if self.speaker_queue_view.recording.as_deref() != Some(recording.as_str())
            || self.requested_recording.as_deref() != Some(recording.as_str())
        {
            return;
        }
        if self.speaker_queue_view.detail_refreshing {
            self.speaker_queue_view.pending_detail_conflict |= needs_conflict_refresh;
            for id in expected_corrections {
                if !self
                    .speaker_queue_view
                    .pending_detail_corrections
                    .contains(&id)
                {
                    self.speaker_queue_view.pending_detail_corrections.push(id);
                }
            }
            return;
        }
        self.start_speaker_detail_refresh(recording, expected_corrections, cx);
    }

    fn start_speaker_detail_refresh(
        &mut self,
        recording: String,
        expected_corrections: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        self.speaker_queue_view.detail_generation += 1;
        let generation = self.speaker_queue_view.detail_generation;
        self.speaker_queue_view.detail_refreshing = true;
        let expected_revision = self.meeting_work.reader_revision;
        let library = self.library.clone();
        let target = recording.clone();
        let handle = self
            .runtime
            .spawn(async move { library.show(&target).await.map(reader::Document::new) });
        cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |this, cx| {
                if generation != this.speaker_queue_view.detail_generation {
                    return;
                }
                this.speaker_queue_view.detail_refreshing = false;
                if this.requested_recording.as_deref() != Some(recording.as_str()) {
                    return;
                }
                match result {
                    Ok(Ok(detail)) => {
                        if this.meeting_work.reader_revision != expected_revision {
                            let missing = expected_corrections.iter().any(|id| {
                                !this.detail.as_ref().is_some_and(|detail| {
                                    detail
                                        .corrections
                                        .iter()
                                        .any(|correction| &correction.id == id)
                                })
                            });
                            if missing {
                                this.start_speaker_detail_refresh(
                                    recording,
                                    expected_corrections,
                                    cx,
                                );
                                return;
                            }
                        } else {
                            this.receive_detail(detail);
                            this.refresh_transcript_review(&recording, cx);
                        }
                    }
                    Ok(Err(error)) => this.report_failure(
                        format!("The speaker choice was saved, but this transcript couldn’t reload. {error}"),
                        "Reopen the recording to see the saved speaker.",
                    ),
                    Err(error) => this.report_failure(
                        format!("Reloading this transcript stopped. {error}"),
                        "Reopen the recording to see the saved speaker.",
                    ),
                }
                let pending: Vec<String> = std::mem::take(
                    &mut this
                        .speaker_queue_view
                        .pending_detail_corrections,
                )
                .into_iter()
                .filter(|id| {
                    !this.detail.as_ref().is_some_and(|detail| {
                        detail
                            .corrections
                            .iter()
                            .any(|correction| &correction.id == id)
                    })
                })
                .collect();
                let pending_conflict = std::mem::take(
                    &mut this.speaker_queue_view.pending_detail_conflict,
                );
                if !pending.is_empty() || pending_conflict {
                    this.start_speaker_detail_refresh(recording, pending, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Queue one prepared decision without waiting for execution or making the
    /// rest of the workbench busy.
    pub(super) fn queue_speaker_decision(
        &mut self,
        item: EnqueueSpeakerDecision,
        cx: &mut Context<Self>,
    ) {
        self.queue_speaker_decision_with(item, cx, |_, _, _| {});
    }

    /// Queue one prepared decision and hand its durable admission result to a
    /// caller that tracks the admitted queue ID. Failures are reported here.
    pub(super) fn queue_speaker_decision_with(
        &mut self,
        item: EnqueueSpeakerDecision,
        cx: &mut Context<Self>,
        on_result: impl FnOnce(&mut Self, Result<EnqueueSpeakerDecisionOutcome, ()>, &mut Context<Self>)
        + Send
        + 'static,
    ) {
        let recording = item.recording_id.clone();
        self.bind_speaker_queue_recording(&recording, cx);
        self.begin_speaker_queue_enqueue(&recording, cx);
        let controller = self.speaker_queue.clone();
        #[cfg(test)]
        let hold = self.speaker_queue_enqueue_hold.clone();
        let handle = self.runtime.spawn(async move {
            #[cfg(test)]
            if let Some(hold) = hold {
                let _released = hold.acquire().await;
            }
            controller.enqueue_prepared(item).await
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |this, cx| {
                this.finish_speaker_queue_enqueue(&recording, cx);
                match result {
                    Ok(Ok(outcome)) => on_result(this, Ok(outcome), cx),
                    Ok(Err(error)) => {
                        this.report_failure(
                            format!("Couldn’t queue this speaker choice. {error}"),
                            "Check this turn and try again.",
                        );
                        on_result(this, Err(()), cx);
                    }
                    Err(error) => {
                        this.report_failure(
                            format!("Queueing this speaker choice stopped. {error}"),
                            "Check this turn and try again.",
                        );
                        on_result(this, Err(()), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Cancel one pending individual decision without waiting for in-flight
    /// extraction to finish.
    pub(super) fn cancel_speaker_queue_decision(
        &mut self,
        decision_id: String,
        cx: &mut Context<Self>,
    ) {
        let controller = self.speaker_queue.clone();
        let handle = self
            .runtime
            .spawn(async move { controller.cancel_decision(&decision_id).await });
        cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(CancelSpeakerDecisionOutcome::Cancelled(_)))
                    | Ok(Ok(CancelSpeakerDecisionOutcome::AlreadyCancelled(_))) => {
                        this.status = "Cancelled the pending speaker choice.".into();
                    }
                    Ok(Ok(CancelSpeakerDecisionOutcome::AlreadySettled(_))) => {
                        this.status = "That speaker choice was already saved.".into();
                    }
                    Ok(Ok(CancelSpeakerDecisionOutcome::NotFound)) => this.report_failure(
                        "That pending speaker choice is no longer in the queue.".into(),
                        "The row will refresh to its current state.",
                    ),
                    Ok(Err(error)) => this.report_failure(
                        format!("Couldn’t cancel the pending speaker choice. {error}"),
                        "The choice may still run. Check the row before choosing again.",
                    ),
                    Err(error) => this.report_failure(
                        format!("Cancelling the pending speaker choice stopped. {error}"),
                        "Check the row before choosing again.",
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether this turn already has an admitted individual choice waiting.
    pub(super) fn segment_has_active_individual_choice(
        &self,
        recording: &str,
        segment_id: &str,
    ) -> bool {
        let Some(status) = self.speaker_queue_view.status.as_ref() else {
            return false;
        };
        if self.speaker_queue_view.recording.as_deref() != Some(recording)
            || status.recording_id != recording
        {
            return false;
        }
        status.entries.iter().any(|entry| {
            matches!(
                entry.status,
                SpeakerDecisionQueueStatus::Queued | SpeakerDecisionQueueStatus::Claimed
            ) && matches!(
                &entry.decision,
                SpeakerDecisionKind::Individual {
                    segment_id: target,
                    ..
                } if target == segment_id
            )
        })
    }

    fn individual_entry<'a>(
        &'a self,
        detail: &RecordingDetail,
        segment: &str,
    ) -> Option<&'a SpeakerDecisionQueueEntry> {
        let status = self.speaker_queue_view.status.as_ref()?;
        if self.speaker_queue_view.recording.as_deref() != Some(detail.recording.id.as_str())
            || status.recording_id != detail.recording.id
        {
            return None;
        }
        let current_candidate = self.rematch_candidate(&detail.recording.id, segment);
        let is_target = |entry: &&SpeakerDecisionQueueEntry| {
            matches!(
                &entry.decision,
                SpeakerDecisionKind::Individual { segment_id, .. } if segment_id == segment
            ) || matches!(&entry.decision, SpeakerDecisionKind::SelectedGroup { .. })
                && entry
                    .evidence
                    .targets
                    .iter()
                    .any(|target| target.segment_id == segment)
                || matches!(
                    &entry.decision,
                    SpeakerDecisionKind::Suggestion { candidate, .. }
                        if candidate.segment_id == segment
                            && (matches!(entry.outcome,Some(SpeakerDecisionOutcome::Applied{..})) || current_candidate.is_some_and(|current| {
                                candidate.pass_id == current.pass_id
                                    && candidate.proposed_profile_id == current.profile_id
                                    && candidate.evidence == current.evidence
                            }))
                )
        };
        let active = status.entries.iter().rev().find(|entry| {
            is_target(entry)
                && matches!(
                    entry.status,
                    SpeakerDecisionQueueStatus::Queued | SpeakerDecisionQueueStatus::Claimed
                )
        });
        active.or_else(|| status.entries.iter().rev().find(is_target))
    }

    pub(super) fn suggestion_decision_pending(&self, recording: &str, segment: &str) -> bool {
        self.speaker_queue_view
            .status
            .as_ref()
            .is_some_and(|status| {
                status.recording_id == recording
                    && status.entries.iter().any(|entry| {
                        matches!(
                            entry.status,
                            SpeakerDecisionQueueStatus::Queued
                                | SpeakerDecisionQueueStatus::Claimed
                        ) && matches!(&entry.decision,
                            SpeakerDecisionKind::Suggestion { candidate, .. }
                                if candidate.segment_id == segment
                        )
                    })
            })
    }

    fn queue_note_spec(&self, detail: &RecordingDetail, segment: &str) -> Option<NoteSpec> {
        let entry = self.individual_entry(detail, segment)?;
        let (profile_id, action, retryable) = match &entry.decision {
            SpeakerDecisionKind::Individual { profile_id, .. } => (profile_id.clone(), None, true),
            SpeakerDecisionKind::Suggestion {
                candidate,
                action,
                replacement_profile_id,
            } => {
                let profile_id = match action {
                    SuggestionQueueAction::Accept => Some(candidate.proposed_profile_id.clone()),
                    SuggestionQueueAction::Replace => replacement_profile_id.clone(),
                    SuggestionQueueAction::Reject => Some(candidate.proposed_profile_id.clone()),
                };
                (profile_id, Some(*action), false)
            }
            SpeakerDecisionKind::SelectedGroup { .. } => return None,
        };
        let name = profile_id.as_deref().and_then(|id| {
            self.profiles
                .iter()
                .find(|profile| profile.id == id)
                .map(|profile| profile.name.as_str())
        });
        match entry.status {
            SpeakerDecisionQueueStatus::Queued | SpeakerDecisionQueueStatus::Claimed => {
                let (action, text) = match profile_id {
                    Some(_) => (
                        format!(
                            "{} {}",
                            action.map_or("Naming", suggestion_action_label),
                            name.unwrap_or("selected person")
                        ),
                        if entry.status == SpeakerDecisionQueueStatus::Queued {
                            "queued"
                        } else {
                            "working"
                        },
                    ),
                    None => (
                        "Marking Unknown".to_owned(),
                        if entry.status == SpeakerDecisionQueueStatus::Queued {
                            "queued"
                        } else {
                            "working"
                        },
                    ),
                };
                Some(NoteSpec {
                    text: if text == "queued" {
                        format!("{action} · queued")
                    } else {
                        format!("{action}…")
                    },
                    color: ACCENT,
                    pending: Some(entry.id.clone()),
                    retry: None,
                })
            }
            SpeakerDecisionQueueStatus::Cancelled => None,
            SpeakerDecisionQueueStatus::Settled => match &entry.outcome {
                Some(SpeakerDecisionOutcome::Applied { correction_ids }) => {
                    if action == Some(SuggestionQueueAction::Reject) {
                        return None;
                    }
                    let name = name?;
                    let [correction_id] = correction_ids.as_slice() else {
                        return None;
                    };
                    let current = speaker_decision(segment, &detail.corrections)
                        .map(|correction| correction.id.as_str());
                    if current != Some(correction_id.as_str()) {
                        return None;
                    }
                    Some(NoteSpec {
                        text: format!("Named {name}. Voice example saved."),
                        color: SUCCESS,
                        pending: None,
                        retry: None,
                    })
                }
                Some(SpeakerDecisionOutcome::Failed { reason }) => {
                    // A later decision or turn change supersedes this failed
                    // row; do not keep offering a retry that could overwrite it.
                    if !entry
                        .evidence
                        .targets
                        .iter()
                        .all(|target| target.matches_detail(detail))
                    {
                        return None;
                    }
                    Some(NoteSpec {
                        text: format!("Not saved: {reason}"),
                        color: WARNING,
                        pending: None,
                        retry: retryable.then(|| RetryBinding {
                            decision_id: entry.id.clone(),
                            recording_id: entry.recording_id.clone(),
                            segment_id: segment.to_owned(),
                            profile_id: profile_id.clone(),
                        }),
                    })
                }
                Some(SpeakerDecisionOutcome::Skipped { reason })
                | Some(SpeakerDecisionOutcome::Conflict { reason }) => Some(NoteSpec {
                    text: format!("Not saved: {reason}"),
                    color: WARNING,
                    pending: None,
                    retry: None,
                }),
                None => None,
            },
        }
    }

    #[cfg(test)]
    pub(super) fn queue_note_text(
        &self,
        detail: &RecordingDetail,
        segment: &str,
    ) -> Option<String> {
        self.queue_note_spec(detail, segment).map(|note| note.text)
    }

    /// The pending or durable result for one segment, shown in both Segments
    /// and Speaker review. Pending choices offer cancellation.
    pub(super) fn queue_decision_note(
        &self,
        detail: &reader::Document,
        segment: &str,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let note = self.queue_note_spec(detail, segment)?;
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .debug_selector(move || format!("naming-note-{index}"));
        if let Some(decision_id) = note.pending {
            row = row.child(
                div()
                    .debug_selector(move || format!("queue-pending-{index}"))
                    .child(
                        caption(note.text)
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(rgb(note.color)),
                    ),
            );
            let selector = format!("queue-cancel-{segment}");
            let control = self
                .showing_review()
                .then(|| self.review_control(segment, selector.clone(), cx));
            let action =
                button(selector.clone(), "Cancel").on_click(cx.listener(move |this, _, _, cx| {
                    this.cancel_speaker_queue_decision(decision_id.clone(), cx)
                }));
            let action = match &control {
                Some(control) => Self::tracked_review_control(control, action),
                None => action,
            };
            row = row.child(gated(selector, action, self.shutdown_blocker()));
        } else {
            row = row.child(
                div()
                    .debug_selector(move || format!("queue-outcome-{index}"))
                    .child(
                        caption(note.text)
                            .min_w_0()
                            .whitespace_normal()
                            .text_color(rgb(note.color)),
                    ),
            );
        }
        if let Some(binding) = note.retry {
            let selector = format!("retry-queue-{segment}");
            let blocker = self.speaker_choice_blocker().or_else(|| {
                binding
                    .profile_id
                    .as_deref()
                    .and_then(|profile_id| self.naming_eligibility_blocker(profile_id, segment))
            });
            let control = self
                .showing_review()
                .then(|| self.review_control(segment, selector.clone(), cx));
            let action = button(selector.clone(), "Try again").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.retry_failed_choice(binding.clone(), cx);
                },
            ));
            let action = match &control {
                Some(control) => Self::tracked_review_control(control, action),
                None => action,
            };
            row = row.child(gated(selector, action, blocker));
        }
        Some(row)
    }

    fn failed_retry_is_current(&self, binding: &RetryBinding, detail: &RecordingDetail) -> bool {
        let Some(status) = self.speaker_queue_view.status.as_ref() else {
            return false;
        };
        if self.speaker_queue_view.recording.as_deref() != Some(binding.recording_id.as_str())
            || status.recording_id != binding.recording_id
            || detail.recording.id != binding.recording_id
        {
            return false;
        }
        let Some(entry) = self.individual_entry(detail, &binding.segment_id) else {
            return false;
        };
        entry.id == binding.decision_id
            && entry.recording_id == binding.recording_id
            && entry.status == SpeakerDecisionQueueStatus::Settled
            && matches!(entry.outcome, Some(SpeakerDecisionOutcome::Failed { .. }))
            && entry
                .evidence
                .targets
                .iter()
                .all(|target| target.matches_detail(detail))
    }

    fn retry_failed_choice(&mut self, binding: RetryBinding, cx: &mut Context<Self>) {
        let current = self
            .detail
            .as_ref()
            .filter(|detail| detail.recording.id == binding.recording_id)
            .is_some_and(|detail| self.failed_retry_is_current(&binding, detail));
        if self.speaker_choice_blocker().is_some()
            || self.requested_recording.as_deref() != Some(binding.recording_id.as_str())
            || !current
            || binding.profile_id.as_deref().is_some_and(|profile| {
                self.naming_eligibility_blocker(profile, &binding.segment_id)
                    .is_some()
            })
        {
            cx.notify();
            return;
        }
        let navigation = self.navigation_generation;
        let controller = self.speaker_queue.clone();
        let failed_id = binding.decision_id.clone();
        let recording_id = binding.recording_id.clone();
        let handle = self.runtime.spawn(async move {
            controller
                .retry_failed_individual(&failed_id, &recording_id)
                .await
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(Ok(RetrySpeakerDecisionOutcome::Enqueued)) => {
                        this.advance_review_after_choice(
                            &binding.recording_id,
                            &binding.segment_id,
                            navigation,
                            false,
                            cx,
                        );
                    }
                    Ok(Ok(RetrySpeakerDecisionOutcome::Stale)) => {
                        let recording = binding.recording_id.clone();
                        this.report_failure(
                            "That speaker choice was not retried because the turn changed.".into(),
                            "Review the turn and choose a speaker again.",
                        );
                        this.request_speaker_detail_refresh(recording, Vec::new(), false, cx);
                    }
                    Ok(Err(error)) => this.report_failure(
                        format!("Couldn’t retry this speaker choice. {error}"),
                        "Check the turn and try again.",
                    ),
                    Err(error) => this.report_failure(
                        format!("Retrying this speaker choice stopped. {error}"),
                        "Check the turn and try again.",
                    ),
                }
                cx.notify();
            });
        })
        .detach();
    }
}
