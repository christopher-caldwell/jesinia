//! Re-identify speakers: one pass over the open recording's existing transcript,
//! saved as a snapshot. It transcribes and assigns nothing.
use super::*;
use jesinia_domain::recognition::ReviewUnresolved;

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

    pub(super) fn rematch_panel(&self, detail: &reader::Document, cx: &mut Context<Self>) -> Div {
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
        div()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_1()
            .px_5()
            .py_1()
            .child(actions)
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
            })
    }
}
