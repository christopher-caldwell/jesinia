//! Re-identify speakers: one pass over the open recording's existing transcript,
//! saved as a snapshot. It transcribes and assigns nothing.
use super::*;
use jesinia_domain::recognition::ReviewUnresolved;
use std::{collections::HashMap, rc::Rc};

/// The pass in progress.
pub(super) struct RunningRematch {
    pub(super) recording: String,
    cancel: Arc<AtomicBool>,
    /// Taken once, by whichever comes first: Cancel or the save.
    claimed: Arc<AtomicBool>,
}

#[derive(Default)]
pub(super) struct Rematch {
    /// At most one pass runs, whichever recording is open.
    pub(super) running: Option<RunningRematch>,
    /// The saved snapshots of one recording.
    pub(super) history: Option<(String, RematchHistory)>,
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
    /// Holds a finished pass before its save.
    #[cfg(test)]
    pub(super) hold: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    pub(super) held: Arc<AtomicBool>,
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

/// What to do when a pass suggested nobody because something it needs is
/// missing. Each entry is a selector and its sentence.
fn next_steps(pass: &SavedRematchPass) -> Vec<(&'static str, &'static str)> {
    let counts = pass.counts();
    let mut steps = vec![];
    if counts.suggested > 0 {
        return steps;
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
            "No verified voice example fits this audio and voice model. Add one in Speakers > People, then re-identify.",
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
    /// A change to what the pass read makes its save refuse.
    pub(super) fn start_rematch(&mut self, cx: &mut Context<Self>) {
        if self.rematch.running.is_some()
            || self.update_installing
            || self.rematch_blocker().is_some()
        {
            return;
        }
        let Some(recording) = self.detail.as_ref().map(|d| d.recording.id.clone()) else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let claimed = Arc::new(AtomicBool::new(false));
        self.rematch.running = Some(RunningRematch {
            recording: recording.clone(),
            cancel: cancel.clone(),
            claimed: claimed.clone(),
        });
        self.rematch.note = None;
        let rematch = self.rematch_service.clone();
        let history = self.rematch_history_service.clone();
        #[cfg(test)]
        let hold = self.rematch.hold.clone();
        #[cfg(test)]
        let held = self.rematch.held.clone();
        let handle = self.runtime.spawn(async move {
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
                return Ok(());
            }
            history
                .save(&report)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.unwrap_or_else(|error| Err(error.to_string()));
            let _ = this.update(cx, |this, cx| this.finish_rematch(result, cx));
        })
        .detach();
        cx.notify();
    }

    fn finish_rematch(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        let Some(finished) = self.rematch.running.take() else {
            return;
        };
        let note = if finished.cancel.load(Ordering::SeqCst) {
            Some("Stopped. Nothing was saved.".to_owned())
        } else {
            result
                .err()
                .map(|error| format!("{error}. Nothing was saved."))
        };
        self.rematch.note = note.map(|note| (finished.recording.clone(), note));
        if self.requested_recording.as_ref() == Some(&finished.recording) {
            self.load_rematch_history(cx);
            self.rematch_candidates_stale();
        }
        cx.notify();
    }

    /// Once saving has begun it is too late to cancel.
    pub(super) fn cancel_rematch(&mut self, cx: &mut Context<Self>) {
        if let Some(running) = &self.rematch.running
            && !running.claimed.swap(true, Ordering::SeqCst)
        {
            running.cancel.store(true, Ordering::SeqCst);
        }
        cx.notify();
    }

    /// Reads the open recording's two newest snapshots. A failed read keeps the
    /// ones already shown.
    pub(super) fn load_rematch_history(&mut self, cx: &mut Context<Self>) {
        let Some(recording) = self.requested_recording.clone() else {
            return;
        };
        self.rematch.history_generation += 1;
        let generation = self.rematch.history_generation;
        if matches!(&self.rematch.history, Some((shown, _)) if *shown != recording) {
            self.rematch.history = None;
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
                    Ok(history) => this.rematch.history = Some((recording, history)),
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
    pub(super) fn reject_rematch(&mut self, candidate: RematchCandidate, cx: &mut Context<Self>) {
        let recording = candidate.recording_id.clone();
        if self.requested_recording.as_ref() != Some(&recording) {
            return;
        }
        let segment = candidate.segment_id.clone();
        self.naming.forget(&recording, &segment);
        let service = self.rematch_review_service.clone();
        let library = self.library.clone();
        let navigation = self.navigation_generation;
        self.task(
            "Rejecting suggestion",
            async move {
                let saved = match service.reject(RejectRematchInput { candidate }).await {
                    Ok(_) => library
                        .show(&recording)
                        .await
                        .map(reader::Document::new)
                        .map_err(|e| e.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                Ok(Update::RematchDecided(navigation, segment, saved))
            },
            cx,
        );
    }

    fn undo_rematch_rejection(&mut self, rejection: RematchRejection, cx: &mut Context<Self>) {
        self.naming
            .forget(&rejection.recording_id, &rejection.segment_id);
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
        let recording = candidate.recording_id.clone();
        if self.busy_blocker().is_some()
            || self.requested_recording.as_ref() != Some(&recording)
            || self
                .suggestion_eligibility_blocker(&profile_id, &candidate.segment_id)
                .is_some()
        {
            cx.notify();
            return;
        }
        let segment = candidate.segment_id.clone();
        self.naming.forget(&recording, &segment);
        self.rematch.choosing = None;
        // The row stays, with what came of it and any retry.
        self.speaker_review.kept = Some(segment.clone());
        let navigation = self.navigation_generation;
        let service = self.rematch_confirm_service.clone();
        let library = self.library.clone();
        self.task(
            "Naming the speaker",
            async move {
                let result = service
                    .confirm(ConfirmRematchInput {
                        candidate,
                        profile_id: profile_id.clone(),
                        confirmed: true,
                    })
                    .await
                    .map_err(|error| error.to_string());
                let detail = library
                    .show(&recording)
                    .await
                    .map(reader::Document::new)
                    .map_err(|error| error.to_string());
                Ok(Update::TurnNamed(Box::new(naming::NamedTurn {
                    navigation,
                    recording,
                    segment,
                    profile_id,
                    result,
                    detail,
                })))
            },
            cx,
        );
    }

    /// Confirm, someone else and Reject for one displayed suggestion.
    fn rematch_actions(
        &self,
        candidate: &RematchCandidate,
        name: &str,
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
            self.busy_blocker()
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
            self.busy_blocker(),
        );
        let selector = format!("review-reject-{segment}");
        let rejected = candidate.clone();
        let control = self.review_control(&segment, selector.clone(), cx);
        let action = button(format!("{selector}-{shown_as}"), "Reject suggestion")
            .on_click(cx.listener(move |this, _, _, cx| this.reject_rematch(rejected.clone(), cx)));
        let reject = gated(
            selector.clone(),
            Self::tracked_review_control(&control, action),
            self.busy_blocker(),
        );
        let mut actions = div().flex().flex_col().gap_1().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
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
                        self.busy_blocker()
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
    }

    /// A row's live suggestion with Reject, or the rejection with its Undo.
    pub(super) fn rematch_row(
        &self,
        detail: &reader::Document,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let segment = &detail.segments[index].id;
        let recording = &detail.recording.id;
        let card = div().flex().flex_col().items_start().gap_1();
        if detail.row_corrections[index].speaker.is_none() {
            let candidate = self.rematch_candidate(recording, segment)?;
            let profile = &candidate.profile_id;
            let name = self
                .profiles
                .iter()
                .find(|person| person.id == *profile)
                .map_or(&candidate.profile_name, |person| &person.name);
            let newly = candidate.newly;
            let shown_name = self.named_with_me(profile, name);
            let age = if newly {
                "New suggestion"
            } else {
                "Also in the previous comparison"
            };
            return Some(
                card.debug_selector(move || format!("review-live-{index}"))
                    .child(caption(format!("Suggested: {shown_name}")))
                    .child(
                        div()
                            .debug_selector(move || {
                                format!("review-{}-{index}", if newly { "new" } else { "prior" })
                            })
                            .child(caption(age)),
                    )
                    .child(caption(naming::DISCLOSURE).whitespace_normal())
                    .child(
                        caption(
                            "Rejecting marks this speaker Unknown until you undo it or name someone. No voice is trained.",
                        )
                        .whitespace_normal(),
                    )
                    .child(self.rematch_actions(candidate, name, cx)),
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

    /// The Re-identify controls, and what earlier passes found. Only the first
    /// takes input, so the second may scroll when the window is short.
    pub(super) fn rematch_panel(
        &self,
        detail: &reader::Document,
        cx: &mut Context<Self>,
    ) -> (Div, Option<Stateful<Div>>) {
        let recording = &detail.recording.id;
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        actions = match &self.rematch.running {
            None => actions.child(gated(
                "rematch-start",
                button("rematch-start", "Re-identify speakers")
                    .on_click(cx.listener(|this, _, _, cx| this.start_rematch(cx))),
                self.rematch_blocker(),
            )),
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
        let saved = !snapshots.is_empty();
        let shown = note.is_some() || !next.is_empty() || saved;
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
            .children(next.into_iter().map(|(selector, step)| {
                div()
                    .debug_selector(move || selector.into())
                    .child(caption(step).text_color(rgb(WARNING)))
            }))
            .children(snapshots)
            .when(saved, |panel| {
                panel.child(caption(
                    "Snapshots from when each comparison ran. Later changes aren't shown, and nothing was assigned.",
                ))
            });
        (actions, shown.then_some(details))
    }
}
