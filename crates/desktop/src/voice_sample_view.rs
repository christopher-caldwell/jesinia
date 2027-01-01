//! Listening to screened samples of one saved person label and saving the ones
//! the user confirms, one clip at a time. At most one finished audition is held,
//! and anything that could make it untrue drops it.
use super::*;
use jesinia_application::source_labels::source_evidence;
use jesinia_application::speakers::TeachAuditionedSampleInput;
use jesinia_application::voice_review::*;
use jesinia_domain::voice_samples::{AudioRejection, VoiceSkip};
use std::collections::BTreeSet;

pub(super) struct View {
    screening: VoiceScreeningService,
    auditions: VoiceAuditionService,
    pub(super) open: Option<Open>,
    /// Advance when a screening or an audition still on its way is unwanted.
    screen_generation: u64,
    audition_generation: u64,
    /// A confirmed save is being written; no other may be submitted.
    saving: bool,
}

pub(super) struct Open {
    pub(super) request: SelectVoiceSamplesInput,
    /// The records on screen when these samples were asked for.
    evidence: String,
    pub(super) screened: Option<ScreenedVoiceReview>,
    loading: bool,
    pub(super) skipped: BTreeSet<String>,
    /// The turn being played now.
    pub(super) playing: Option<String>,
    /// The one clip that played to the end and may be saved.
    pub(super) heard: Option<VoiceSampleAudition>,
    note: Option<String>,
}

pub(super) enum Change {
    Screened(u64, Result<Box<ScreenedVoiceReview>, (bool, String)>),
    Heard(u64, Result<Box<VoiceSampleAudition>, (bool, String)>),
    Saved {
        generation: u64,
        name: String,
        result: Result<(), (bool, String)>,
    },
}

/// Every source's shown records: speech on another source disqualifies a clip.
fn evidence(detail: &RecordingDetail) -> String {
    detail
        .tracks
        .iter()
        .map(|track| source_evidence(detail, &track.id).unwrap_or_default())
        .collect()
}

impl View {
    pub(super) fn new(screening: VoiceScreeningService, auditions: VoiceAuditionService) -> Self {
        Self {
            screening,
            auditions,
            open: None,
            screen_generation: 0,
            audition_generation: 0,
            saving: false,
        }
    }

    #[cfg(test)]
    pub(super) fn diagnostic(&self) -> String {
        match &self.open {
            Some(open) => format!(
                "panel open, loading={} screened={} note={:?}",
                open.loading,
                open.screened.is_some(),
                open.note
            ),
            None => "panel closed".into(),
        }
    }

    pub(super) fn is_open_for(&self, batch: &str) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.request.batch_id == batch)
    }

    pub(super) fn is_playing(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| open.playing.is_some())
    }

    /// A clip still playing or already heard no longer counts.
    pub(super) fn discard_audition(&mut self) {
        if let Some(open) = self.open.as_mut()
            && (open.playing.is_some() || open.heard.is_some())
        {
            open.playing = None;
            open.heard = None;
            self.audition_generation += 1;
        }
    }

    pub(super) fn close(&mut self) {
        self.screen_generation += 1;
        self.audition_generation += 1;
        self.open = None;
    }

    /// Nothing screened from older records stays on screen.
    fn invalidate(&mut self, note: &str) {
        self.discard_audition();
        self.screen_generation += 1;
        if let Some(open) = self.open.as_mut() {
            open.screened = None;
            open.loading = false;
            open.note = Some(note.into());
        }
    }

    pub(super) fn detail_changed(&mut self, detail: &RecordingDetail) {
        let Some(open) = &self.open else {
            return;
        };
        if open.request.recording_id != detail.recording.id {
            self.close();
        } else if open.evidence != evidence(detail) {
            self.invalidate("The recording changed. Screen again to continue.");
            if let Some(open) = self.open.as_mut() {
                open.evidence = evidence(detail);
            }
        }
    }
}

fn skip_reason(skip: VoiceSkip) -> &'static str {
    match skip {
        VoiceSkip::NotCurrent => "not in the Current transcript",
        VoiceSkip::NoLongerAssigned => "no longer labeled as this person",
        VoiceSkip::UnreliableTiming => "without reliable timing",
        VoiceSkip::NoFullDetection => "without speaker detection of the whole source",
        VoiceSkip::DamagedDetection => "with damaged speaker detection",
        VoiceSkip::NoDetectedVoice => "with no detected voice",
        VoiceSkip::PartialCoverage => "only partly covered by a detected voice",
        VoiceSkip::SeveralVoices => "with several voices",
        VoiceSkip::OverlappingVoices => "with overlapping voices",
        VoiceSkip::CompetingSpeech => "with other speech at the same time",
        VoiceSkip::TooShort => "shorter than 3 seconds",
        VoiceSkip::TooLong => "longer than 30 seconds",
        VoiceSkip::AlreadyTaught => "already saved as a voice example",
        VoiceSkip::Audio(AudioRejection::Silent) => "silent",
        VoiceSkip::Audio(AudioRejection::TooQuiet | AudioRejection::MostlyQuiet) => "too quiet",
        VoiceSkip::Audio(AudioRejection::NotScreened) => "not screened",
        VoiceSkip::Audio(_) => "with unreadable audio",
        VoiceSkip::TooCloseToSample => "close to another sample",
        VoiceSkip::SampleLimit => "beyond the sample limit",
    }
}

impl Workbench {
    pub(super) fn toggle_voice_samples(
        &mut self,
        track: String,
        batch: String,
        cx: &mut Context<Self>,
    ) {
        if self.voice_samples.is_open_for(&batch) {
            self.close_voice_samples(cx);
            cx.notify();
            return;
        }
        self.close_voice_samples(cx);
        let Some(detail) = &self.detail else {
            return;
        };
        // The person is the one the saved label names, never a guess.
        let Some(profile_id) = detail
            .corrections
            .iter()
            .find(|c| c.batch.as_ref().is_some_and(|b| b.id == batch))
            .and_then(|c| c.profile_id.clone())
        else {
            return;
        };
        self.voice_samples.open = Some(Open {
            request: SelectVoiceSamplesInput {
                profile_id,
                recording_id: detail.recording.id.clone(),
                track_id: track,
                batch_id: batch,
            },
            evidence: evidence(detail),
            screened: None,
            loading: false,
            skipped: BTreeSet::new(),
            playing: None,
            heard: None,
            note: None,
        });
        self.screen_voice_samples(cx);
    }

    pub(super) fn close_voice_samples(&mut self, cx: &mut Context<Self>) {
        self.leave_voice_audition(cx);
        self.voice_samples.close();
    }

    /// Stops a clip that is playing and forgets one that was heard.
    pub(super) fn leave_voice_audition(&mut self, cx: &mut Context<Self>) {
        if self.voice_samples.is_playing() {
            self.stop_playback(cx);
        }
        self.voice_samples.discard_audition();
    }

    pub(super) fn screen_voice_samples(&mut self, cx: &mut Context<Self>) {
        self.leave_voice_audition(cx);
        let view = &mut self.voice_samples;
        let Some(open) = view.open.as_mut() else {
            return;
        };
        open.screened = None;
        open.loading = true;
        view.screen_generation += 1;
        let generation = view.screen_generation;
        let request = open.request.clone();
        let service = view.screening.clone();
        self.task(
            "Checking voice sample levels",
            async move {
                let result = service
                    .screen(request)
                    .await
                    .map(Box::new)
                    .map_err(|error| {
                        (
                            matches!(error, ScreenVoiceSamplesError::Conflict(_)),
                            error.to_string(),
                        )
                    });
                Ok(Update::VoiceSamples(Box::new(Change::Screened(
                    generation, result,
                ))))
            },
            cx,
        );
    }

    /// Saved examples were added or removed, so every sample is judged again
    /// and must be played again.
    pub(super) fn voice_examples_changed(&mut self, cx: &mut Context<Self>) {
        self.speaker_eligibility.reset();
        if self.voice_samples.open.is_some() {
            self.voice_samples
                .invalidate("Voice examples changed. Play a clip again before saving it.");
            self.screen_voice_samples(cx);
        }
    }

    fn play_voice_sample(&mut self, segment: String, cx: &mut Context<Self>) {
        // Ends whatever was playing and drops an earlier audition.
        self.stop_playback(cx);
        let view = &mut self.voice_samples;
        let Some(open) = view.open.as_mut() else {
            return;
        };
        let Some(screened) = open.screened.clone() else {
            return;
        };
        open.note = None;
        view.audition_generation += 1;
        let generation = view.audition_generation;
        let service = view.auditions.clone();
        let turn = segment.clone();
        self.playback_task(
            "Playing a voice sample",
            async move {
                let result = service
                    .audition(&screened, &turn)
                    .await
                    .map(Box::new)
                    .map_err(|error| {
                        (
                            matches!(error, AuditionVoiceSampleError::Conflict(_)),
                            error.to_string(),
                        )
                    });
                Ok(Update::VoiceSamples(Box::new(Change::Heard(
                    generation, result,
                ))))
            },
            cx,
        );
        if let Some(open) = self.voice_samples.open.as_mut() {
            open.playing = Some(segment);
        }
    }

    fn skip_voice_sample(&mut self, segment: String, cx: &mut Context<Self>) {
        let Some(open) = self.voice_samples.open.as_ref() else {
            return;
        };
        let active = open.playing.as_ref() == Some(&segment)
            || open
                .heard
                .as_ref()
                .is_some_and(|heard| heard.segment_id() == segment);
        if active {
            self.leave_voice_audition(cx);
        }
        if let Some(open) = self.voice_samples.open.as_mut()
            && !open.skipped.remove(&segment)
        {
            open.skipped.insert(segment);
        }
    }

    /// A person was renamed or removed, or may have been: names on screen are
    /// read again and any clip must be played again.
    pub(super) fn voice_people_changed(&mut self, cx: &mut Context<Self>) {
        let Some(open) = self.voice_samples.open.as_ref() else {
            return;
        };
        let person = self
            .profiles
            .iter()
            .find(|person| person.id == open.request.profile_id);
        let Some(person) = person else {
            self.close_voice_samples(cx);
            return;
        };
        let renamed = open
            .screened
            .as_ref()
            .is_some_and(|screened| screened.review().person_name != person.name);
        // A screening in flight may have read the earlier name.
        if renamed || open.loading {
            self.voice_samples
                .invalidate("This person changed. Play a clip again before saving it.");
            self.source_label_history.outdate();
            self.refresh_source_label_history(cx);
            self.screen_voice_samples(cx);
        }
    }

    /// Saves the clip that was heard, once, if the control that asked was drawn
    /// for that same label, turn and records. The audition is used up.
    pub(super) fn save_voice_sample(
        &mut self,
        batch: &str,
        segment: &str,
        revision: &str,
        cx: &mut Context<Self>,
    ) {
        if self.voice_samples.saving || self.busy() {
            return;
        }
        let view = &mut self.voice_samples;
        let Some(open) = view.open.as_mut() else {
            return;
        };
        if open.request.batch_id != batch {
            return;
        }
        let Some(audition) = open
            .heard
            .take_if(|heard| heard.segment_id() == segment && heard.review_revision() == revision)
        else {
            return;
        };
        let name = open
            .screened
            .as_ref()
            .map(|screened| screened.review().person_name.clone())
            .unwrap_or_default();
        view.saving = true;
        let generation = view.screen_generation;
        let service = self.speakers.clone();
        self.task(
            "Saving the verified voice example",
            async move {
                let result = service
                    .teach_audition(TeachAuditionedSampleInput {
                        audition,
                        confirmed: true,
                    })
                    .await
                    .map(|_| ())
                    .map_err(|error| {
                        (
                            matches!(error, TeachSpeakerTurnError::Conflict(_)),
                            error.to_string(),
                        )
                    });
                Ok(Update::VoiceSamples(Box::new(Change::Saved {
                    generation,
                    name,
                    result,
                })))
            },
            cx,
        );
    }

    /// Returns true when the status it set should stay.
    pub(super) fn apply_voice_samples(&mut self, change: Change, cx: &mut Context<Self>) -> bool {
        let view = &mut self.voice_samples;
        match change {
            Change::Screened(generation, result) => {
                if generation != view.screen_generation {
                    return false;
                }
                let Some(open) = view.open.as_mut() else {
                    return false;
                };
                open.loading = false;
                match result {
                    Ok(screened) => open.screened = Some(*screened),
                    Err((stale, message)) => {
                        open.note = Some(message);
                        self.reload_after_voice_conflict(stale, cx);
                    }
                }
                false
            }
            Change::Heard(generation, result) => {
                if generation != view.audition_generation {
                    return false;
                }
                let Some(open) = view.open.as_mut() else {
                    return false;
                };
                open.playing = None;
                match result {
                    Ok(audition) => {
                        open.heard = Some(*audition);
                        self.status = "Clip finished".into();
                    }
                    Err((stale, message)) => {
                        self.status = "The clip didn’t play to the end".into();
                        if stale {
                            view.invalidate(&message);
                            self.reload_after_voice_conflict(stale, cx);
                        } else {
                            open.note = Some(message);
                        }
                    }
                }
                true
            }
            Change::Saved {
                generation,
                name,
                result,
            } => {
                view.saving = false;
                let current = generation == view.screen_generation && view.open.is_some();
                match result {
                    Ok(()) => {
                        self.status = format!("Saved a verified voice example for {name}");
                        self.voice_examples_changed(cx);
                        self.load_example_counts(cx);
                        self.load_examples(cx);
                    }
                    Err((stale, message)) => {
                        self.status = "The voice example wasn’t saved".into();
                        let message = format!("Nothing was saved. {message}");
                        if !current {
                            self.last_error = Some(format!("{name}: {message}"));
                        } else if stale {
                            view.invalidate(&message);
                            self.reload_after_voice_conflict(stale, cx);
                        } else if let Some(open) = view.open.as_mut() {
                            open.note = Some(message);
                        }
                    }
                }
                true
            }
        }
    }

    /// A conflict means the records on screen may be behind the saved ones.
    fn reload_after_voice_conflict(&mut self, stale: bool, cx: &mut Context<Self>) {
        if stale && let Some(id) = self.requested_recording.clone() {
            self.source_label_history.outdate();
            self.reload_labeled_recording(id, cx);
        }
    }

    pub(super) fn voice_sample_panel(
        &self,
        detail: &reader::Document,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let open = self.voice_samples.open.as_ref()?;
        let mut panel = div()
            .debug_selector(|| "voice-samples".into())
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(rgb(ACCENT))
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            // Only a name read with these samples is ever shown.
            .child(
                label(match &open.screened {
                    Some(screened) => {
                        format!("Voice samples for {}", screened.review().person_name)
                    }
                    None => "Voice samples".into(),
                })
                .whitespace_normal(),
            )
            .child(
                caption(
                    "Listen, then save only clips where this person speaks alone. Each save is one clip. Only levels were checked, so noise or another voice can still be there.",
                )
                .whitespace_normal(),
            );
        if let Some(note) = &open.note {
            panel = panel.child(
                supporting(note.clone())
                    .debug_selector(|| "voice-note".into())
                    .whitespace_normal(),
            );
        }
        if self.voice_samples.saving {
            return Some(panel.child(caption("Saving…")));
        }
        if open.loading {
            return Some(panel.child(caption("Checking clip levels…")));
        }
        let Some(screened) = &open.screened else {
            return Some(panel.child(div().flex().flex_wrap().child(gated(
                "voice-screen-again",
                button("voice-screen-again", "Screen again").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.screen_voice_samples(cx);
                        cx.notify();
                    },
                )),
                self.busy_blocker(),
            ))));
        };
        let review = screened.review();
        if review.samples.is_empty() {
            panel = panel.child(supporting("No clip from this label can be offered."));
        }
        for (number, sample) in review.samples.iter().enumerate() {
            let segment = detail.segments.iter().find(|s| s.id == sample.segment_id);
            let time = segment
                .and_then(|s| s.start_ms.zip(s.end_ms))
                .map(|(start, end)| clock::range(start, end))
                .unwrap_or_else(|| "No time".into());
            let skipped = open.skipped.contains(&sample.segment_id);
            let playing = open.playing.as_ref() == Some(&sample.segment_id);
            let heard = open
                .heard
                .as_ref()
                .is_some_and(|heard| heard.segment_id() == sample.segment_id);
            let selector = format!("voice-sample-{number}");
            let mut row = div()
                .debug_selector(move || selector.clone())
                .flex()
                .flex_col()
                .gap_1()
                .py_2()
                .min_w_0()
                .border_t_1()
                .border_color(rgb(BORDER))
                .child(caption(match (skipped, heard) {
                    (true, _) => format!("{time} · Skipped"),
                    (false, true) => format!("{time} · Played to the end"),
                    _ => time,
                }));
            if let Some(segment) = segment {
                row = row.child(supporting(segment.text.clone()).whitespace_normal());
            }
            let mut actions = div().flex().flex_wrap().items_center().gap_2();
            if !skipped {
                let turn = sample.segment_id.clone();
                let id = format!("voice-play-{number}");
                actions = actions.child(gated(
                    id.clone(),
                    button(id, if playing { "Stop" } else { "Play clip" }).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if playing {
                                this.stop_playback(cx);
                            } else {
                                this.play_voice_sample(turn.clone(), cx);
                            }
                            cx.notify();
                        },
                    )),
                    self.busy_blocker()
                        .filter(|blocker| *blocker != Blocker::PlayingAudio),
                ));
                let id = format!("voice-save-{number}");
                let (batch, turn, revision) = (
                    open.request.batch_id.clone(),
                    sample.segment_id.clone(),
                    review.review_revision.clone(),
                );
                actions = actions.child(gated(
                    id.clone(),
                    primary(id, format!("Save: only {} is speaking", review.person_name)).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.save_voice_sample(&batch, &turn, &revision, cx)
                        }),
                    ),
                    (!heard)
                        .then_some(Blocker::VoiceNotHeard)
                        .or_else(|| self.busy_blocker()),
                ));
            }
            let turn = sample.segment_id.clone();
            let id = format!("voice-skip-{number}");
            actions = actions.child(
                div().debug_selector(move || id.clone()).child(
                    quiet(
                        SharedString::from(format!("voice-skip-{number}")),
                        if skipped { "Undo skip" } else { "Skip" },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.skip_voice_sample(turn.clone(), cx);
                        cx.notify();
                    })),
                ),
            );
            panel = panel.child(row.child(actions));
        }
        if !review.skipped_counts.is_empty() {
            let left_out: Vec<_> = review
                .skipped_counts
                .iter()
                .map(|(reason, count)| format!("{count} {}", skip_reason(*reason)))
                .collect();
            panel = panel.child(
                caption(format!("Not offered: {}.", left_out.join(", "))).whitespace_normal(),
            );
        }
        Some(panel)
    }
}
