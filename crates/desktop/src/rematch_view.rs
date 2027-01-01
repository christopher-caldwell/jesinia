//! Re-identify speakers: one pass over the open recording's existing transcript,
//! saved as a snapshot. It transcribes and assigns nothing.
use super::*;
use crate::speaker_queue::QueueClaimPause;
use crate::speaker_review::ReviewFilter;
use jesinia_domain::recognition::ReviewUnresolved;
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

/// The pass in progress.
pub(super) struct RunningRematch {
    pub(super) recording: String,
    cancel: Arc<AtomicBool>,
    /// Taken once, by whichever comes first: Cancel or the save.
    claimed: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RematchTask {
    Finished,
    Deferred,
}

#[derive(Default)]
pub(super) struct Rematch {
    /// At most one pass runs, whichever recording is open.
    pub(super) running: Option<RunningRematch>,
    /// The saved snapshots of one recording.
    pub(super) history: Option<(String, RematchHistory)>,
    history_expanded: bool,
    history_expanded_for: Option<String>,
    history_generation: u64,
    /// The open recording's suggestions that still stand, by segment. Read
    /// once per change and kept apart from the saved snapshots.
    pub(super) live: Option<(String, Rc<HashMap<String, RematchCandidate>>)>,
    /// The suggestion, by segment and pass, whose other people are listed.
    choosing: Option<(String, String)>,
    live_generation: u64,
    /// The transcript state the suggestions were last read for.
    live_basis: Option<(String, i64, usize)>,
    /// Why one recording's last pass or history read saved or showed nothing.
    pub(super) note: Option<(String, String)>,
    /// Recordings the person asked to re-identify after their pending speaker
    /// choices finish. One request per recording, however many times clicked.
    pub(super) requested: HashSet<String>,
    /// Changes whenever queue state, a request or a pass may make a deferred
    /// request ready. In-flight checks capture it so stale replies do nothing.
    request_wake: u64,
    pub(super) request_checking: Option<u64>,
    request_checked: u64,
    /// Holds a finished pass before its save.
    #[cfg(test)]
    pub(super) hold: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    pub(super) held: Arc<AtomicBool>,
    /// Holds a deferred queue check before it inspects the shared queue.
    #[cfg(test)]
    pub(super) check_hold: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    pub(super) check_held: Arc<AtomicBool>,
}

/// The counts of one snapshot, each against what it was counted from.
pub(super) fn summary_lines(counts: &RematchPassCounts) -> [String; 2] {
    let segments = match counts.segments {
        1 => "1 segment".to_owned(),
        n => format!("{n} segments"),
    };
    let compared = match counts.compared {
        0 => "None were compared".to_owned(),
        n => format!(
            "Of {n} compared: {} suggested ({} new), {} unresolved",
            counts.suggested, counts.newly_suggested, counts.unresolved
        ),
    };
    [
        format!(
            "{segments}: {} confirmed by you, {} compared, {} skipped",
            counts.confirmed, counts.compared, counts.skipped
        ),
        compared,
    ]
}

/// Keep raw model-lease diagnostics out of the inline comparison note while
/// preserving other specific errors and the recovery wording.
fn rematch_note(error: String) -> String {
    let lower = error.to_lowercase();
    let friendly = if lower.contains("model") && (lower.contains("busy") || lower.contains("lease"))
    {
        "Another task is using the model. Try again when it finishes".to_owned()
    } else {
        error.trim_end_matches('.').to_owned()
    };
    format!("{friendly}. Nothing was saved.")
}

/// What to do when a pass suggested nobody because something it needs is
/// missing. Each entry is a selector and its sentence.
fn next_steps(pass: &SavedRematchPass) -> Vec<(&'static str, &'static str)> {
    let counts = pass.counts();
    let mut steps = vec![];
    if counts.suggested > 0 {
        return steps;
    }
    if pass.outcomes.iter().any(|outcome| {
        matches!(&outcome.result, SavedRematchResult::Unresolved {
            reason: ReviewUnresolved::NotEnoughRecordings,
            evidence,
            ..
        } if evidence.model == jesinia_application::speakers::REDIMNET2_B2)
    }) {
        steps.push((
            "rematch-next-recordings",
            "ReDimNet2 needs examples of the same person from two other recordings.",
        ));
    }
    if pass.outcomes.iter().any(|outcome| {
        matches!(
            outcome.result,
            SavedRematchResult::Skipped {
                reason: RematchSkip::SpeakersNotAnalyzed
            }
        )
    }) {
        steps.push((
            "rematch-next-detect",
            "Speakers haven't been detected for some of this audio. In Audio & sources, select the source, choose Detect speakers, then re-identify.",
        ));
    }
    let unmatched = pass.outcomes.iter().filter(|outcome| {
        matches!(
            outcome.result,
            SavedRematchResult::Unresolved {
                reason: ReviewUnresolved::NoCompatibleReferences,
                ..
            }
        )
    });
    if counts.compared > 0 && unmatched.count() == counts.compared {
        steps.push((
            "rematch-next-examples",
            "Choose Identify speaker on a clear segment, then re-identify. Use Add person for a new voice.",
        ));
    }
    steps
}

impl Workbench {
    fn rematch_blocker(&self) -> Option<Blocker> {
        // Listening doesn't hold a comparison back.
        self.busy_blocker()
            .filter(|blocker| !matches!(blocker, Blocker::PlayingAudio))
    }

    /// Runs beside the app's other work, so reading, playback and editing go on.
    /// A change to what the pass read makes its save refuse. When the shared
    /// speaker queue still has work on any recording, the click becomes one
    /// recording-scoped request that runs after the queue is idle across the
    /// library, with queue claims held for the comparison pass.
    pub(super) fn start_rematch(&mut self, cx: &mut Context<Self>) {
        if self.rematch.running.is_some()
            || self.update_installing
            || self.rematch_blocker().is_some()
            || self.quit.in_progress()
            || self.queue_shutdown_started
        {
            return;
        }
        let Some(recording) = self.detail.as_ref().map(|d| d.recording.id.clone()) else {
            return;
        };
        if self.rematch.request_checking.is_some()
            || !self.rematch.requested.is_empty()
            || self.queue_needs_deferred_rematch(&recording)
        {
            self.request_rematch_after_choices(recording, cx);
            return;
        }
        self.start_rematch_for(recording, None, cx);
        cx.notify();
    }

    fn start_rematch_for(
        &mut self,
        recording: String,
        pause: Option<QueueClaimPause>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.rematch.running.is_some()
            || self.rematch.request_checking.is_some()
            || !self.speaker_queue_enqueues.is_empty()
            || self.update_installing
            || self.rematch_blocker().is_some()
            || self.quit.in_progress()
            || self.queue_shutdown_started
        {
            return false;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let claimed = Arc::new(AtomicBool::new(false));
        self.rematch.running = Some(RunningRematch {
            recording: recording.clone(),
            cancel: cancel.clone(),
            claimed: claimed.clone(),
        });
        if self
            .rematch
            .note
            .as_ref()
            .is_some_and(|(of, _)| of == &recording)
        {
            self.rematch.note = None;
        }
        let rematch = self.rematch_service.clone();
        let history = self.rematch_history_service.clone();
        let controller = self.speaker_queue.clone();
        #[cfg(test)]
        let hold = self.rematch.hold.clone();
        #[cfg(test)]
        let held = self.rematch.held.clone();
        let handle = self.runtime.spawn(async move {
            let _pause = match pause {
                Some(pause) => pause,
                None => match controller.pause_claims_for_rematch_if_idle().await {
                    Ok(Some(pause)) => pause,
                    Ok(None) => return Ok(RematchTask::Deferred),
                    Err(error) => return Err(error.to_string()),
                },
            };
            let input = RematchInput {
                recording_id: recording,
                cancel,
            };
            let report = rematch.rematch(input).await.map_err(|e| e.to_string())?;
            #[cfg(test)]
            if let Some(hold) = hold {
                held.store(true, Ordering::SeqCst);
                let _released = hold.acquire().await;
            }
            if claimed.swap(true, Ordering::SeqCst) {
                return Ok(RematchTask::Finished);
            }
            history
                .save(&report)
                .await
                .map(|_| RematchTask::Finished)
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.unwrap_or_else(|error| Err(error.to_string()));
            let _ = this.update(cx, |this, cx| this.finish_rematch(result, cx));
        })
        .detach();
        true
    }

    fn request_rematch_after_choices(&mut self, recording: String, cx: &mut Context<Self>) {
        if self.quit.in_progress() || self.queue_shutdown_started {
            return;
        }
        if self.rematch.requested.insert(recording.clone()) {
            self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
        }
        if self
            .rematch
            .note
            .as_ref()
            .is_some_and(|(of, _)| of == &recording)
        {
            self.rematch.note = None;
        }
        self.reconcile_requested_rematches(cx);
        cx.notify();
    }

    fn deferred_rematch_requested(&self, recording: &str) -> bool {
        self.rematch.requested.contains(recording)
    }

    /// Queue progress or an enqueue acknowledgement may make a request ready.
    pub(super) fn wake_requested_rematch_for(&mut self, recording: &str, cx: &mut Context<Self>) {
        if self.deferred_rematch_requested(recording) {
            self.wake_deferred_rematch(cx);
        }
    }

    pub(super) fn wake_deferred_rematch(&mut self, cx: &mut Context<Self>) {
        self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
        self.reconcile_requested_rematches(cx);
    }

    pub(super) fn wake_all_requested_rematches(&mut self, cx: &mut Context<Self>) {
        if !self.rematch.requested.is_empty() {
            self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
            self.reconcile_requested_rematches(cx);
            cx.notify();
        }
    }

    /// Any queue runner event is a wake-up because a comparison waits for the
    /// shared voice queue to be idle across every recording, not just its own.
    pub(super) fn receive_speaker_queue_runner_event(
        &mut self,
        event: SpeakerDecisionQueueRunnerEvent,
        cx: &mut Context<Self>,
    ) {
        if self.rematch.requested.is_empty()
            || matches!(event, SpeakerDecisionQueueRunnerEvent::Renewed { .. })
        {
            return;
        }
        self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
        self.reconcile_requested_rematches(cx);
        cx.notify();
    }

    /// Check durable queue truth outside the render thread, once per change.
    /// In-flight enqueue acknowledgements and stale reply generations are
    /// guarded so a comparison cannot race a writer or retarget another meeting.
    /// The returned pause keeps the shared queue from claiming during the pass.
    pub(super) fn reconcile_requested_rematches(&mut self, cx: &mut Context<Self>) {
        if self.rematch.requested.is_empty()
            || self.rematch.running.is_some()
            || self.rematch.request_checking.is_some()
            || self.update_installing
            || self.quit.in_progress()
            || self.queue_shutdown_started
            || self.rematch_blocker().is_some()
            || !self.speaker_queue_enqueues.is_empty()
        {
            return;
        }
        let wake = self.rematch.request_wake;
        if self.rematch.request_checked == wake {
            return;
        }
        self.rematch.request_checking = Some(wake);
        let controller = self.speaker_queue.clone();
        #[cfg(test)]
        let check_hold = self.rematch.check_hold.clone();
        #[cfg(test)]
        let check_held = self.rematch.check_held.clone();
        let handle = self.runtime.spawn(async move {
            #[cfg(test)]
            if let Some(hold) = check_hold {
                check_held.store(true, Ordering::SeqCst);
                let _released = hold.acquire().await;
            }
            controller.pause_claims_for_rematch_if_idle().await
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await;
            let _ = this.update(cx, |this, cx| {
                if this.rematch.request_checking == Some(wake) {
                    this.rematch.request_checking = None;
                }
                let stale = wake != this.rematch.request_wake
                    || !this.speaker_queue_enqueues.is_empty()
                    || this.quit.in_progress()
                    || this.queue_shutdown_started;
                match result {
                    Ok(Ok(Some(pause))) => {
                        if stale {
                            drop(pause);
                            this.reconcile_requested_rematches(cx);
                        } else {
                            this.rematch.request_checked = wake;
                            let Some(recording) = this.rematch.requested.iter().next().cloned()
                            else {
                                drop(pause);
                                cx.notify();
                                return;
                            };
                            if this.start_rematch_for(recording.clone(), Some(pause), cx) {
                                this.rematch.requested.remove(&recording);
                            } else {
                                // Something else took the pass or a blocker began.
                                // Recheck when it clears instead of losing the click.
                                this.rematch.request_wake =
                                    this.rematch.request_wake.wrapping_add(1);
                            }
                        }
                    }
                    Ok(Ok(None)) => {
                        if stale {
                            this.reconcile_requested_rematches(cx);
                        } else {
                            this.rematch.request_checked = wake;
                        }
                    }
                    Ok(Err(error)) => {
                        if stale {
                            this.reconcile_requested_rematches(cx);
                        } else {
                            this.rematch.requested.clear();
                            this.report_failure(
                                format!(
                                    "Couldn’t check pending speaker choices before re-identifying. {error}"
                                ),
                                "Choose Re-identify again after pending choices finish.",
                            );
                        }
                    }
                    Err(error) => {
                        if stale {
                            this.reconcile_requested_rematches(cx);
                        } else {
                            this.rematch.requested.clear();
                            this.report_failure(
                                format!(
                                    "Checking pending speaker choices before re-identifying stopped. {error}"
                                ),
                                "Choose Re-identify again after pending choices finish.",
                            );
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_rematch(&mut self, result: Result<RematchTask, String>, cx: &mut Context<Self>) {
        let Some(finished) = self.rematch.running.take() else {
            return;
        };
        if matches!(&result, Ok(RematchTask::Deferred)) {
            if finished.cancel.load(Ordering::SeqCst) {
                self.rematch.note = Some((
                    finished.recording.clone(),
                    "Stopped. Nothing was saved.".to_owned(),
                ));
            } else if !self.quit.in_progress()
                && !self.queue_shutdown_started
                && self.rematch.requested.insert(finished.recording.clone())
            {
                self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
            }
            self.reconcile_requested_rematches(cx);
            cx.notify();
            return;
        }
        let error = match result {
            Ok(RematchTask::Finished) | Ok(RematchTask::Deferred) => None,
            Err(error) => Some(error),
        };
        let note = if finished.cancel.load(Ordering::SeqCst) {
            Some("Stopped. Nothing was saved.".to_owned())
        } else {
            error.map(rematch_note)
        };
        self.rematch.note = note.map(|note| (finished.recording.clone(), note));
        if self.requested_recording.as_ref() == Some(&finished.recording) {
            // Keep immediate feedback through a failed or cancelled pass. A
            // completed pass starts a fresh queue without pinning the last
            // decision as though it were still a suggestion.
            if self.rematch.note.is_none() {
                self.speaker_review.kept = None;
            }
            self.load_rematch_history(cx);
            self.rematch_candidates_stale();
        }
        self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
        self.reconcile_requested_rematches(cx);
        cx.notify();
    }

    /// Cancels a running pass before saving begins, or withdraws a deferred
    /// request for the open recording. Once saving has begun it is too late.
    pub(super) fn cancel_rematch(&mut self, cx: &mut Context<Self>) {
        if let Some(running) = &self.rematch.running {
            if !running.claimed.swap(true, Ordering::SeqCst) {
                running.cancel.store(true, Ordering::SeqCst);
            }
        } else if let Some(recording) = self.requested_recording.clone()
            && self.rematch.requested.remove(&recording)
        {
            self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
        }
        cx.notify();
    }

    /// Deletion removes any deferred request and stops an active pass before
    /// its save, so no comparison starts or lands after the recording is gone.
    pub(super) fn cancel_rematch_for_deleted(&mut self, recording: &str) {
        let removed = self.rematch.requested.remove(recording);
        let mut cancelled = false;
        if let Some(running) = &self.rematch.running
            && running.recording == recording
            && !running.claimed.swap(true, Ordering::SeqCst)
        {
            running.cancel.store(true, Ordering::SeqCst);
            cancelled = true;
        }
        if removed || cancelled {
            self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
        }
    }

    /// Quit withdraws every deferred request and stops any active pass before
    /// saving can begin.
    pub(super) fn cancel_rematches_for_quit(&mut self, cx: &mut Context<Self>) {
        let removed = !self.rematch.requested.is_empty();
        self.rematch.requested.clear();
        let mut cancelled = false;
        if let Some(running) = &self.rematch.running
            && !running.claimed.swap(true, Ordering::SeqCst)
        {
            running.cancel.store(true, Ordering::SeqCst);
            cancelled = true;
        }
        if removed || cancelled {
            self.rematch.request_wake = self.rematch.request_wake.wrapping_add(1);
        }
        cx.notify();
    }

    /// Reads the open recording's two newest snapshots. A failed read keeps the
    /// ones already shown.
    pub(super) fn load_rematch_history(&mut self, cx: &mut Context<Self>) {
        let Some(recording) = self.requested_recording.clone() else {
            return;
        };
        if self.rematch.history_expanded_for.as_deref() != Some(recording.as_str()) {
            self.rematch.history_expanded_for = Some(recording.clone());
            self.rematch.history_expanded = false;
        }
        self.rematch.history_generation += 1;
        let generation = self.rematch.history_generation;
        if matches!(&self.rematch.history, Some((shown, _)) if *shown != recording) {
            self.rematch.history = None;
            self.rematch.history_expanded = false;
        }
        let service = self.rematch_history_service.clone();
        let id = recording.clone();
        let handle = self
            .runtime
            .spawn(async move { service.load(&id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let result = handle.await.unwrap_or_else(|error| Err(error.to_string()));
            let _ = this.update(cx, |this, cx| {
                if generation != this.rematch.history_generation {
                    return;
                }
                match result {
                    Ok(history) => {
                        // Don't strand someone on an empty New filter after
                        // comparing again. Keep their source, search and draft.
                        if this.speaker_review.filter == ReviewFilter::New
                            && let Some(pass) = history.latest.as_ref()
                        {
                            let counts = pass.counts();
                            if counts.newly_suggested == 0 {
                                let filter = if counts.suggested > 0 {
                                    ReviewFilter::Suggested
                                } else {
                                    ReviewFilter::Open
                                };
                                this.set_review_filter(
                                    filter,
                                    this.speaker_review.source.clone(),
                                    cx,
                                );
                            }
                        }
                        this.rematch.history = Some((recording, history));
                    }
                    Err(error) => {
                        let note = format!("Couldn't read saved comparisons. {error}");
                        this.rematch.note = Some((recording, note));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn rematch_candidate(
        &self,
        recording: &str,
        segment: &str,
    ) -> Option<&RematchCandidate> {
        self.rematch
            .live
            .as_ref()
            .filter(|(of, _)| of == recording)
            .and_then(|(_, live)| live.get(segment))
    }

    pub(super) fn forget_rematch_candidates(&mut self) {
        self.rematch.live = None;
        self.rematch.live_basis = None;
        self.rematch.live_generation += 1;
    }

    /// Something the suggestions rest on may have changed: a pass, a person or
    /// a voice example. They stay shown until the next read replaces them.
    pub(super) fn rematch_candidates_stale(&mut self) {
        self.rematch.live_basis = None;
    }

    /// Reads them when Speaker review shows them and they are stale, or the
    /// transcript or its edits changed. Called for each frame, so it only
    /// compares what was read last.
    pub(super) fn follow_rematch_candidates(&mut self, cx: &mut Context<Self>) {
        if self.area != Area::Library || !self.showing_review() {
            return;
        }
        let Some(detail) = &self.detail else { return };
        let basis = (
            detail.recording.id.clone(),
            detail.transcript_revision,
            detail.corrections.len(),
        );
        if self.rematch.live_basis.as_ref() != Some(&basis) {
            self.rematch.live_basis = Some(basis);
            self.load_rematch_candidates(cx);
        }
    }

    /// Reads which suggestions still stand, away from the interface. A reply
    /// for an earlier request or recording is dropped.
    fn load_rematch_candidates(&mut self, cx: &mut Context<Self>) {
        let Some(recording) = self.requested_recording.clone() else {
            return;
        };
        self.rematch.live_generation += 1;
        let generation = self.rematch.live_generation;
        let service = self.rematch_review_service.clone();
        let id = recording.clone();
        let handle = self
            .runtime
            .spawn(async move { service.candidates(&id).await.map_err(|e| e.to_string()) });
        cx.spawn(async move |this, cx| {
            let result = handle.await.unwrap_or_else(|error| Err(error.to_string()));
            let _ = this.update(cx, |this, cx| {
                if generation != this.rematch.live_generation
                    || this.requested_recording.as_ref() != Some(&recording)
                {
                    return;
                }
                let live = match result {
                    Ok(candidates) => candidates
                        .into_iter()
                        .map(|candidate| (candidate.segment_id.clone(), candidate))
                        .collect(),
                    // Suggestions that can't be checked aren't offered.
                    Err(error) => {
                        let note = format!("Couldn't check the suggestions. {error}");
                        this.rematch.note = Some((recording.clone(), note));
                        HashMap::new()
                    }
                };
                let anchor = this.review_anchor();
                this.rematch.live = Some((recording, Rc::new(live)));
                this.refresh_review_rows(anchor);
                cx.notify();
            });
        })
        .detach();
    }

    /// Rejects exactly the suggestion that was on screen. The service refuses
    /// it if it has since been replaced.
    fn suggestion_queue_blocker(&self) -> Option<Blocker> {
        self.speaker_choice_blocker()
    }

    pub(super) fn reject_rematch(&mut self, candidate: RematchCandidate, cx: &mut Context<Self>) {
        if self.suggestion_queue_blocker().is_some()
            || self.suggestion_decision_pending(&candidate.recording_id, &candidate.segment_id)
        {
            return;
        }
        let recording = candidate.recording_id.clone();
        if self.requested_recording.as_ref() != Some(&recording)
            || self.rematch_candidate(&recording, &candidate.segment_id) != Some(&candidate)
        {
            self.rematch.live_basis = None;
            self.follow_rematch_candidates(cx);
            return;
        }
        let segment = candidate.segment_id.clone();
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        match self.speaker_queue.prepare_suggestion(
            detail,
            &candidate,
            SuggestionQueueAction::Reject,
            None,
        ) {
            Ok(item) => {
                self.speaker_review.kept = Some(segment);
                self.queue_speaker_decision(item, cx);
            }
            Err(error) => self.report_failure(
                format!("Couldn’t queue this rejection. {error}"),
                "Check the suggestion and try again.",
            ),
        }
    }

    fn undo_rematch_rejection(&mut self, rejection: RematchRejection, cx: &mut Context<Self>) {
        let service = self.rematch_review_service.clone();
        let library = self.library.clone();
        let navigation = self.navigation_generation;
        self.task(
            "Undoing rejection",
            async move {
                let saved = match service.undo_rejection(&rejection).await {
                    Ok(()) => library
                        .show(&rejection.recording_id)
                        .await
                        .map(reader::Document::new)
                        .map_err(|e| e.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                Ok(Update::RematchDecided(
                    navigation,
                    rejection.segment_id,
                    saved,
                ))
            },
            cx,
        );
    }

    /// Names the turn from exactly the suggestion that was shown, as the
    /// suggested person or the one picked instead, then teaches as naming by
    /// hand does.
    pub(super) fn confirm_rematch(
        &mut self,
        candidate: RematchCandidate,
        profile_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.suggestion_queue_blocker().is_some()
            || self.suggestion_decision_pending(&candidate.recording_id, &candidate.segment_id)
        {
            return;
        }
        let recording = candidate.recording_id.clone();
        if self.requested_recording.as_ref() != Some(&recording) {
            cx.notify();
            return;
        }
        if self.rematch_candidate(&recording, &candidate.segment_id) != Some(&candidate) {
            self.rematch.live_basis = None;
            self.follow_rematch_candidates(cx);
            return;
        }
        if self
            .suggestion_eligibility_blocker(&profile_id, &candidate.segment_id)
            .is_some()
        {
            cx.notify();
            return;
        }
        let segment = candidate.segment_id.clone();
        let action = if profile_id == candidate.profile_id {
            SuggestionQueueAction::Accept
        } else {
            SuggestionQueueAction::Replace
        };
        let Some(detail) = self.detail.as_ref() else {
            return;
        };
        let item = match self.speaker_queue.prepare_suggestion(
            detail,
            &candidate,
            action,
            (action == SuggestionQueueAction::Replace).then(|| profile_id.clone()),
        ) {
            Ok(item) => item,
            Err(error) => {
                self.report_failure(
                    format!("Couldn’t queue this speaker choice. {error}"),
                    "Check the suggestion and try again.",
                );
                return;
            }
        };
        self.rematch.choosing = None;
        // The row stays, with what came of it and any retry.
        self.speaker_review.kept = Some(segment.clone());
        self.queue_speaker_decision(item, cx);
    }

    /// Confirm, someone else and Reject for one displayed suggestion.
    fn rematch_actions(
        &self,
        candidate: &RematchCandidate,
        name: &str,
        play: Option<Stateful<Div>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let segment = candidate.segment_id.clone();
        // A different suggestion has different buttons, so a click begun on one
        // never lands on its replacement.
        let shown_as = format!("{}-{}", candidate.pass_id, candidate.profile_id);
        let choosing = self
            .rematch
            .choosing
            .as_ref()
            .is_some_and(|(of, pass)| *of == segment && *pass == candidate.pass_id);

        let selector = format!("review-confirm-{segment}");
        let confirmed = candidate.clone();
        let control = self.review_control(&segment, selector.clone(), cx);
        let action = primary(format!("{selector}-{shown_as}"), format!("Confirm {name}"))
            .accessibility_label(format!(
                "Confirm {name} and teach their voice if the audio is clear enough"
            ))
            .on_click(cx.listener(move |this, _, _, cx| {
                let person = confirmed.profile_id.clone();
                this.confirm_rematch(confirmed.clone(), person, cx)
            }));
        let confirm = self.eligibility_gated(
            selector.clone(),
            Self::tracked_review_control(&control, action),
            self.suggestion_queue_blocker()
                .or_else(|| self.suggestion_eligibility_blocker(&candidate.profile_id, &segment)),
            cx,
        );
        let selector = format!("review-other-{segment}");
        let toggled = (segment.clone(), candidate.pass_id.clone());
        let control = self.review_control(&segment, selector.clone(), cx);
        let action = button(format!("{selector}-{shown_as}"), "Someone else…").on_click(
            cx.listener(move |this, _, _, cx| {
                this.rematch.choosing = (!choosing).then(|| toggled.clone());
                this.reset_review_list(false);
                cx.notify();
            }),
        );
        let other = gated(
            selector.clone(),
            Self::tracked_review_control(&control, action),
            self.suggestion_queue_blocker(),
        );
        let selector = format!("review-reject-{segment}");
        let rejected = candidate.clone();
        let control = self.review_control(&segment, selector.clone(), cx);
        let action = button(format!("{selector}-{shown_as}"), "Reject suggestion")
            .on_click(cx.listener(move |this, _, _, cx| this.reject_rematch(rejected.clone(), cx)));
        let reject = gated(
            selector.clone(),
            Self::tracked_review_control(&control, action),
            self.suggestion_queue_blocker(),
        );
        let mut actions = div().flex().flex_col().gap_1().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .children(play)
                .child(confirm)
                .child(other)
                .child(reject),
        );
        if choosing {
            let mut people = div().flex().flex_wrap().items_center().gap_2();
            let mut offered = false;
            for person in &self.profiles {
                if person.id == candidate.profile_id {
                    continue;
                }
                offered = true;
                let selector = format!("review-person-{segment}-{}", person.id);
                let picked = candidate.clone();
                let id = person.id.clone();
                let me = self.marks_me(&person.id, &person.name);
                let control = self.review_control(&segment, selector.clone(), cx);
                let action = button(format!("{selector}-{shown_as}"), person.name.clone())
                    .accessibility_label(me_view::spoken_name(&person.name, me))
                    .gap_1()
                    .children(me.then(|| me_view::me_mark(format!("{selector}-me"))))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_rematch(picked.clone(), id.clone(), cx)
                    }));
                people = people.child(
                    self.eligibility_gated(
                        selector.clone(),
                        Self::tracked_review_control(&control, action),
                        self.suggestion_queue_blocker()
                            .or_else(|| self.suggestion_eligibility_blocker(&person.id, &segment)),
                        cx,
                    ),
                );
            }
            actions = actions.child(if offered {
                people
            } else {
                people.child(caption("Add another person in Speakers > People first."))
            });
        }
        actions
    }

    pub(super) fn receive_rematch_decision(
        &mut self,
        navigation: u64,
        segment: String,
        saved: Result<reader::Document, String>,
        cx: &mut Context<Self>,
    ) {
        if navigation != self.navigation_generation {
            return;
        }
        match saved {
            Ok(detail) => {
                let recording = detail.recording.id.clone();
                // The row stays put, so its Undo is where Reject was.
                self.speaker_review.kept = Some(segment);
                self.receive_detail(detail);
                self.refresh_transcript_review(&recording, cx);
            }
            Err(error) => {
                self.last_error = Some(error);
                self.rematch_candidates_stale();
            }
        }
        self.reconcile_requested_rematches(cx);
    }

    /// A row's live suggestion with Reject, or the rejection with its Undo.
    pub(super) fn rematch_row(
        &self,
        detail: &reader::Document,
        index: usize,
        inline_play: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let segment = &detail.segments[index].id;
        let recording = &detail.recording.id;
        let card = div().flex().flex_col().items_start().gap_1();
        if detail.row_corrections[index].speaker.is_none() {
            let candidate = self.rematch_candidate(recording, segment)?;
            let pending = self.suggestion_decision_pending(recording, segment);
            let profile = &candidate.profile_id;
            let name = self
                .profiles
                .iter()
                .find(|person| person.id == *profile)
                .map_or(&candidate.profile_name, |person| &person.name);
            let newly = candidate.newly;
            let shown_name = self.named_with_me(profile, name);
            let age = if newly { "New" } else { "Previous match" };
            let play = inline_play.then(|| {
                let selector = format!("review-play-{segment}");
                let control = self.review_control(segment, selector.clone(), cx);
                self.segment_playback_control(
                    detail,
                    &detail.segments[index],
                    selector,
                    Some(&control),
                    None,
                    cx,
                )
            });
            return Some(
                card.debug_selector(move || format!("review-live-{index}"))
                    .child(
                        div()
                            .debug_selector(move || {
                                format!("review-{}-{index}", if newly { "new" } else { "prior" })
                            })
                            .child(caption(format!("{age} · {shown_name} · Confirm teaches this voice. Reject marks it Unknown.")).whitespace_normal()),
                    )
                    .when(!pending, |card| card.child(self.rematch_actions(candidate, name, play, cx))),
            );
        }
        let newest = detail
            .corrections
            .iter()
            .rfind(|correction| correction.segment_id == *segment)
            .filter(|correction| correction.action == "reject")?;
        let rejection = RematchRejection {
            recording_id: recording.clone(),
            segment_id: segment.clone(),
            correction_id: newest.id.clone(),
        };
        let id = format!("review-undo-reject-{segment}");
        let control = self.review_control(segment, id.clone(), cx);
        let action =
            button(id.clone(), "Undo rejection").on_click(cx.listener(move |this, _, _, cx| {
                this.undo_rematch_rejection(rejection.clone(), cx)
            }));
        Some(
            card.debug_selector(move || format!("review-rejected-{index}"))
                .child(
                    caption(
                        "Rejected: Unknown until you undo or name someone. No voice was trained.",
                    )
                    .whitespace_normal(),
                )
                .child(gated(
                    id,
                    Self::tracked_review_control(&control, action),
                    self.busy_blocker(),
                )),
        )
    }

    /// The Re-identify controls, and what earlier passes found. History can
    /// expand and scroll independently in a short window.
    pub(super) fn rematch_panel(
        &self,
        detail: &reader::Document,
        cx: &mut Context<Self>,
    ) -> (Div, Option<Stateful<Div>>) {
        let recording = &detail.recording.id;
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        if let Some(progress) = self.queue_progress_text(recording)
            && self
                .queue_progress(recording)
                .is_some_and(|p| p.pending() > 0 || p.not_saved > 0 || p.cancelled > 0)
        {
            actions = actions.child(
                div()
                    .debug_selector(|| "queue-progress".into())
                    .child(caption(progress).min_w_0().whitespace_normal()),
            );
        }
        let requested = self.rematch.requested.contains(recording);
        actions = match &self.rematch.running {
            None => {
                let label = if requested {
                    "Re-identify queued"
                } else {
                    "Re-identify speakers"
                };
                let start = gated(
                    "rematch-start",
                    button("rematch-start", label)
                        .tooltip(text_tooltip("Use your latest voice examples to suggest names. Your words and confirmed speakers stay as they are."))
                        .accessibility_label(if requested {
                            "Re-identify speakers after pending choices finish"
                        } else {
                            "Re-identify speakers"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.start_rematch(cx))),
                    self.rematch_blocker(),
                );
                if requested {
                    let start = div()
                        .debug_selector(|| "rematch-requested".into())
                        .child(start);
                    actions.child(start).child(gated(
                        "rematch-cancel",
                        quiet("rematch-cancel", "Cancel")
                            .accessibility_label("Cancel the requested speaker comparison")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_rematch(cx))),
                        self.shutdown_blocker(),
                    ))
                } else {
                    actions.child(start)
                }
            }
            Some(running) => {
                let stopping = running.cancel.load(Ordering::SeqCst);
                let saving = !stopping && running.claimed.load(Ordering::SeqCst);
                let elsewhere = running.recording != *recording;
                let status = match (stopping, saving, elsewhere) {
                    (true, ..) => "Stopping…",
                    (_, true, _) => "Saving the comparison…",
                    (_, _, true) => "Comparing speakers in another recording…",
                    _ => "Comparing speakers…",
                };
                actions
                    .child(
                        div()
                            .debug_selector(|| "rematch-busy".into())
                            .child(caption(status)),
                    )
                    .when(!stopping && !saving, |actions| {
                        actions.child(gated(
                            "rematch-cancel",
                            quiet("rematch-cancel", "Cancel")
                                .accessibility_label("Cancel the speaker comparison")
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_rematch(cx))),
                            None,
                        ))
                    })
            }
        };
        let note = self
            .rematch
            .note
            .as_ref()
            .filter(|(of, _)| of == recording)
            .map(|(_, note)| {
                div()
                    .debug_selector(|| "rematch-note".into())
                    .child(caption(note.clone()).text_color(rgb(WARNING)))
            });
        let history = self
            .rematch
            .history
            .as_ref()
            .filter(|(of, _)| of == recording)
            .map(|(_, history)| history);
        let next = history
            .and_then(|history| history.latest.as_ref())
            .map(next_steps)
            .unwrap_or_default();
        let snapshots = history.into_iter().flat_map(|history| {
            [
                ("rematch-latest", "Latest comparison", &history.latest),
                ("rematch-previous", "Previous comparison", &history.previous),
            ]
            .into_iter()
            .filter_map(|(selector, title, pass)| {
                let pass = pass.as_ref()?;
                let [all, compared] = summary_lines(&pass.counts());
                Some(
                    div()
                        .debug_selector(move || selector.into())
                        .flex()
                        .flex_col()
                        .child(
                            caption(format!("{title} · {}", display::when(&pass.completed_at)))
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(caption(all))
                        .child(caption(compared)),
                )
            })
        });
        let snapshots: Vec<_> = snapshots.collect();
        let latest_summary = history
            .and_then(|history| history.latest.as_ref())
            .map(|pass| {
                let counts = pass.counts();
                if counts.newly_suggested == 0 {
                    format!(
                        "Last pass · No new suggestions · {} unresolved",
                        counts.unresolved
                    )
                } else {
                    format!(
                        "Last pass · {} suggested · {} unresolved",
                        counts.suggested, counts.unresolved
                    )
                }
            });
        let reviewing_new = self.speaker_review.filter == ReviewFilter::New;
        let new_count = self.speaker_review.new_matches;
        let saved = !snapshots.is_empty();
        let first_pass = !saved && note.is_none() && self.rematch.running.is_none() && !requested;
        let shown = note.is_some() || !next.is_empty() || saved || first_pass;
        let notice = self.speaker_eligibility_failure_notice(
            "eligibility-retry-rematch",
            "eligibility-retry-rematch-button",
            cx,
        );
        let actions = actions.when_some(notice, |actions, notice| actions.child(notice));
        let details = div()
            .id("rematch-details")
            .debug_selector(|| "rematch-details".into())
            .min_h(px(32.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .px_5()
            .pb_1()
            .children(note)
            .when(first_pass, |panel| panel.child(caption(if self.profiles.is_empty() {
                "Play a clear segment, choose Identify speaker, then Add person."
            } else {
                "Name a clear segment to teach a voice. Re-identify to find more matches without changing the words."
            }).whitespace_normal()))
            .children(next.into_iter().map(|(selector, step)| {
                div()
                    .debug_selector(move || selector.into())
                    .child(caption(step).text_color(rgb(WARNING)))
            }))
            .when(saved, |panel| {
                panel
                    .child(div().flex().flex_wrap().items_center().gap_2()
                        .when(new_count > 0 || reviewing_new, |row| {
                            row.child(choice("review-filter-new", format!("Review new ({new_count})"), reviewing_new)
                                .debug_selector(|| "review-filter-new".into())
                                .accessibility_label(format!("Review {new_count} new suggestions"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_review_filter(ReviewFilter::New, this.speaker_review.source.clone(), cx)
                                })))
                        })
                        .when_some(latest_summary, |row, summary| row.child(caption(summary)))
                        .child(button(
                            "rematch-history-toggle",
                            if self.rematch.history_expanded { "Hide history" } else { "History" },
                        ).debug_selector(|| "rematch-history-toggle".into()).on_click(cx.listener(|this, _, _, cx| {
                            this.rematch.history_expanded = !this.rematch.history_expanded;
                            cx.notify();
                        }))))
                    .when(self.rematch.history_expanded, |panel| panel.children(snapshots).child(caption(
                        "Snapshots from when each comparison ran. Later changes aren't shown, and nothing was assigned.",
                    )))
            });
        (actions, shown.then_some(details))
    }
}

#[cfg(test)]
mod guidance_tests {
    use super::{ReviewUnresolved, SavedRematchPass, SavedRematchResult, next_steps};
    use jesinia_application::speakers::{RematchEvidence, SavedRematchOutcome};

    fn evidence(model: &str) -> RematchEvidence {
        RematchEvidence {
            id: "evidence".into(),
            recording_id: "recording".into(),
            track_id: "track".into(),
            start_ms: 0,
            end_ms: 1_000,
            source_sha256: "hash".into(),
            transcription_run_id: "transcript".into(),
            speaker_run_id: "speakers".into(),
            model: model.into(),
            revision: "1".into(),
            reference_fingerprint: "refs".into(),
        }
    }

    fn unresolved(reason: ReviewUnresolved, model: &str) -> SavedRematchOutcome {
        SavedRematchOutcome {
            segment_id: "turn".into(),
            profile_id: None,
            result: SavedRematchResult::Unresolved {
                reason,
                evidence: evidence(model),
                score: None,
                margin: None,
            },
        }
    }

    fn pass(outcomes: Vec<SavedRematchOutcome>) -> SavedRematchPass {
        SavedRematchPass {
            pass_id: "pass".into(),
            recording_id: "recording".into(),
            completed_at: "now".into(),
            transcript_revision: 1,
            voice: None,
            unplaced_human_decisions: vec![],
            outcomes,
        }
    }

    #[test]
    fn recording_guidance_requires_matching_reason_and_redimnet_model_without_suggestions() {
        let guidance = (
            "rematch-next-recordings",
            "ReDimNet2 needs examples of the same person from two other recordings.",
        );
        assert_eq!(
            next_steps(&pass(vec![unresolved(
                ReviewUnresolved::NotEnoughRecordings,
                "redimnet2-b2"
            )])),
            [guidance]
        );
        assert!(
            next_steps(&pass(vec![
                unresolved(ReviewUnresolved::NotEnoughRecordings, "redimnet2-b2"),
                unresolved(ReviewUnresolved::Ambiguous, "redimnet2-b2"),
            ]))
            .contains(&guidance)
        );
        assert!(
            !next_steps(&pass(vec![unresolved(
                ReviewUnresolved::NotEnoughRecordings,
                "wespeaker-voxceleb-resnet34"
            )]))
            .contains(&guidance)
        );
        assert!(
            !next_steps(&pass(vec![unresolved(
                ReviewUnresolved::Ambiguous,
                "redimnet2-b2"
            )]))
            .contains(&guidance)
        );
        let mut suggested = pass(vec![unresolved(
            ReviewUnresolved::NotEnoughRecordings,
            "redimnet2-b2",
        )]);
        suggested.outcomes.push(SavedRematchOutcome {
            segment_id: "other".into(),
            profile_id: Some("person".into()),
            result: SavedRematchResult::Suggested {
                newly: true,
                evidence: evidence("redimnet2-b2"),
                score: Some(0.9),
                margin: Some(0.2),
            },
        });
        assert!(next_steps(&suggested).is_empty());
    }
}
