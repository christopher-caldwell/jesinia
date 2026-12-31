//! Choosing what to label on one audio source, reviewing the preview and saving
//! it. Only the confirmation writes, and only what was reviewed.
use super::*;
use jesinia_application::source_labels::*;
use jesinia_domain::source_labels::{SkipReason, SourceLabelTarget, TimeException, VoiceSample};
use std::collections::{BTreeMap, BTreeSet};

const PAGE: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Person,
    Group,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    Whole,
    Chosen,
}

pub(super) struct View {
    service: Arc<SourceLabelService>,
    pub(super) form: Option<Form>,
    /// Advances with every change, so an older preview result is dropped.
    generation: u64,
    pub(super) group_name: Entity<InputState>,
    pub(super) except_start: Entity<InputState>,
    pub(super) except_end: Entity<InputState>,
    /// A confirmed label is being written; no other may be submitted.
    applying: bool,
    pub(super) saved: Option<Saved>,
}

pub(super) struct Saved {
    recording: String,
    track: String,
    message: String,
}

pub(super) struct Form {
    recording: String,
    track: String,
    pub(super) kind: Option<Kind>,
    pub(super) person: Option<String>,
    pub(super) scope: Option<Scope>,
    pub(super) chosen: BTreeSet<String>,
    pub(super) exceptions: BTreeSet<TimeException>,
    /// Voices the last preview found, kept while the reviewer confirms them.
    pub(super) detected: BTreeMap<String, usize>,
    pub(super) samples: BTreeMap<String, VoiceSample>,
    pub(super) confirmed: BTreeSet<String>,
    pub(super) preview: Option<SourceLabelPreview>,
    pub(super) running: bool,
    /// The reviewer asked to save the preview and hasn't answered yet.
    pub(super) confirming: bool,
    error: Option<String>,
    /// The retained records moved on from what is shown.
    pub(super) stale: bool,
    #[cfg(test)]
    pub(super) heard: Option<String>,
    show_skipped: bool,
    turn_page: usize,
    result_page: usize,
    /// [`source_evidence`] of the records on screen.
    evidence: String,
}

impl Form {
    fn refused(&mut self, failure: Failure) {
        // Voices heard against older records can't stay confirmed.
        if failure.stale {
            self.stale = true;
            self.confirmed.clear();
            self.detected.clear();
            self.samples.clear();
        }
        self.error = Some(failure.message);
    }
}

pub(super) struct Change {
    generation: u64,
    result: Result<SourceLabelPreview, Failure>,
}

/// How a confirmed label ended, with enough to report it wherever the reviewer
/// has gone since.
pub(super) struct Outcome {
    generation: u64,
    recording: String,
    track: String,
    title: String,
    name: String,
    result: Result<usize, Failure>,
}

struct Failure {
    stale: bool,
    message: String,
}

impl View {
    pub(super) fn new(service: Arc<SourceLabelService>, window: &mut Window, cx: &mut App) -> Self {
        Self {
            service,
            form: None,
            generation: 0,
            group_name: input(window, cx, "", "Group name, e.g. Meeting room"),
            except_start: input(window, cx, "", "m:ss"),
            except_end: input(window, cx, "", "m:ss"),
            applying: false,
            saved: None,
        }
    }

    pub(super) fn close(&mut self) {
        self.generation += 1;
        self.form = None;
        self.saved = None;
    }

    pub(super) fn dismiss_confirmation(&mut self) {
        if let Some(form) = self.form.as_mut() {
            form.confirming = false;
        }
    }

    pub(super) fn is_open_for(&self, recording: &str, track: &str) -> bool {
        self.form
            .as_ref()
            .is_some_and(|form| form.recording == recording && form.track == track)
    }

    /// The request changed, so any preview and one still running are stale.
    fn changed(&mut self, voices: Voices) {
        self.generation += 1;
        if let Some(form) = self.form.as_mut() {
            form.preview = None;
            form.running = false;
            form.confirming = false;
            form.error = None;
            form.stale = false;
            form.result_page = 0;
            if voices != Voices::Keep {
                form.confirmed.clear();
            }
            if voices == Voices::Forget {
                form.detected.clear();
                form.samples.clear();
            }
        }
    }

    /// Drop results when the records on screen change underneath the form.
    pub(super) fn detail_changed(&mut self, detail: &RecordingDetail) {
        let Some(form) = self.form.as_mut() else {
            return;
        };
        if form.recording != detail.recording.id
            || !detail.tracks.iter().any(|track| track.id == form.track)
        {
            self.close();
            return;
        }
        let evidence = source_evidence(detail, &form.track).unwrap_or_default();
        if form.evidence == evidence {
            // A reload that shows the same records answers a stale warning.
            if form.stale {
                form.stale = false;
                form.error = None;
            }
            return;
        }
        form.evidence = evidence;
        form.chosen.retain(|id| {
            detail
                .segments
                .iter()
                .any(|segment| &segment.id == id && segment.track_id.as_ref() == Some(&form.track))
        });
        form.turn_page = 0;
        self.changed(Voices::Forget);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Voices {
    /// Only the confirmation changed.
    Keep,
    /// Another target: confirm again.
    Unconfirm,
    /// Other turns: the voices may differ.
    Forget,
}

fn reason_label(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::UnreliableTiming => "No reliable time on this source",
        SkipReason::TimeException => "Inside a time you left out",
        SkipReason::ExplicitUnknown => "You marked it Unknown",
        SkipReason::ManualAssignment => "Already has your speaker label",
        SkipReason::DamagedSpeakerEvidence => "Speaker detection is damaged",
        SkipReason::OverlappingVoices => "Voices overlap",
        SkipReason::SpeakerTurns => "Several voices take turns",
        SkipReason::UnconfirmedVoice => "Voice not confirmed as this person",
        SkipReason::NoVoiceEvidence => "No voice detected, and the source has several",
    }
}

fn section(title: &'static str) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .min_w_0()
        .child(label(title).w(px(96.)).flex_shrink_0())
}

impl Workbench {
    pub(super) fn subscribe_source_label(&mut self, cx: &mut Context<Self>) {
        let fields = [
            self.source_label.group_name.clone(),
            self.source_label.except_start.clone(),
            self.source_label.except_end.clone(),
        ];
        for (index, field) in fields.iter().enumerate() {
            cx.subscribe(field, move |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    // Exclusion fields only matter once added.
                    if index == 0 {
                        this.source_label.changed(Voices::Unconfirm);
                    }
                    cx.notify();
                }
            })
            .detach();
        }
    }

    pub(super) fn toggle_source_label(
        &mut self,
        track: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = &self.detail else {
            return;
        };
        if self.source_label.is_open_for(&detail.recording.id, &track) {
            self.source_label.close();
        } else {
            let form = Form {
                recording: detail.recording.id.clone(),
                track: track.clone(),
                kind: None,
                person: None,
                scope: None,
                chosen: Default::default(),
                exceptions: Default::default(),
                detected: Default::default(),
                samples: Default::default(),
                confirmed: Default::default(),
                preview: None,
                running: false,
                confirming: false,
                error: None,
                stale: false,
                #[cfg(test)]
                heard: None,
                show_skipped: false,
                turn_page: 0,
                result_page: 0,
                evidence: source_evidence(detail, &track).unwrap_or_default(),
            };
            self.source_label.close();
            self.source_label.form = Some(form);
            for field in [
                &self.source_label.group_name,
                &self.source_label.except_start,
                &self.source_label.except_end,
            ] {
                field.update(cx, |state, cx| state.set_value("", window, cx));
            }
        }
        cx.notify();
    }

    fn source_label_edit(&mut self, voices: Voices, edit: impl FnOnce(&mut Form)) {
        if let Some(form) = self.source_label.form.as_mut() {
            edit(form);
        }
        self.source_label.changed(voices);
    }

    fn typed_exception(&self, cx: &App) -> Option<TimeException> {
        let start_ms = clock::parse(&self.source_label.except_start.read(cx).value())?;
        let end_ms = clock::parse(&self.source_label.except_end.read(cx).value())?;
        (end_ms > start_ms).then_some(TimeException { start_ms, end_ms })
    }

    fn source_label_request(&self, cx: &App) -> Result<PreviewSourceLabelInput, Blocker> {
        let form = self
            .source_label
            .form
            .as_ref()
            .ok_or(Blocker::NoSourceSelected)?;
        let target = match form.kind.ok_or(Blocker::NoLabelKind)? {
            Kind::Person => SourceLabelTarget::Person {
                profile_id: form
                    .person
                    .clone()
                    .filter(|id| self.profiles.iter().any(|p| &p.id == id))
                    .ok_or(Blocker::NoLabelPerson)?,
                confirmed_voices: form.confirmed.clone(),
            },
            Kind::Group => {
                let label = self.source_label.group_name.read(cx).value().to_string();
                if label.trim().is_empty() {
                    return Err(Blocker::NoLabelName);
                }
                SourceLabelTarget::Group { label }
            }
        };
        let scope = match form.scope.ok_or(Blocker::NoLabelScope)? {
            Scope::Whole => SourceLabelScope::WholeSource,
            Scope::Chosen if form.chosen.is_empty() => return Err(Blocker::NoLabelTurns),
            Scope::Chosen => SourceLabelScope::Turns(form.chosen.clone()),
        };
        if [
            &self.source_label.except_start,
            &self.source_label.except_end,
        ]
        .iter()
        .any(|field| !field.read(cx).value().trim().is_empty())
        {
            return Err(Blocker::UnaddedExclusion);
        }
        Ok(PreviewSourceLabelInput {
            recording_id: form.recording.clone(),
            track_id: form.track.clone(),
            target,
            scope,
            exceptions: form.exceptions.iter().copied().collect(),
        })
    }

    pub(super) fn preview_source_label(&mut self, cx: &mut Context<Self>) {
        let Ok(request) = self.source_label_request(cx) else {
            return;
        };
        self.source_label.changed(Voices::Keep);
        let Some(form) = self.source_label.form.as_mut() else {
            return;
        };
        form.running = true;
        let shown = form.evidence.clone();
        let generation = self.source_label.generation;
        let service = self.source_label.service.clone();
        self.task(
            "Previewing source label",
            async move {
                Ok(Update::SourceLabel(Box::new(Change {
                    generation,
                    result: service
                        .preview_shown(request, &shown)
                        .await
                        .map_err(|error| Failure {
                            stale: matches!(error, PreviewSourceLabelError::Conflict(_)),
                            message: error.to_string(),
                        }),
                })))
            },
            cx,
        );
    }

    pub(super) fn apply_source_label_preview(&mut self, change: Change) {
        if change.generation != self.source_label.generation {
            return;
        }
        let Some(form) = self.source_label.form.as_mut() else {
            return;
        };
        form.running = false;
        match change.result {
            Ok(preview) => {
                form.detected = preview.selection.voices.clone();
                form.samples = preview.selection.samples.clone();
                form.preview = Some(preview);
            }
            Err(failure) => form.refused(failure),
        }
    }

    pub(super) fn confirm_source_label(&mut self, cx: &mut Context<Self>) {
        if self.source_label.applying || self.source_label_request(cx).is_err() {
            return;
        }
        let Some(form) = self.source_label.form.as_ref() else {
            return;
        };
        let Some(preview) = form
            .preview
            .as_ref()
            .filter(|preview| form.confirming && !preview.selection.proposed.is_empty())
        else {
            return;
        };
        let input = ApplySourceLabelInput {
            request: preview.request.clone(),
            review_revision: preview.review_revision.clone(),
            confirmed: true,
        };
        let recording = form.recording.clone();
        let track = form.track.clone();
        let title = self.labeled_recording_title();
        let name = self.label_target_name(&preview.request.target);
        let generation = self.source_label.generation;
        let service = self.source_label.service.clone();
        self.source_label.applying = true;
        self.task(
            "Saving source label",
            async move {
                Ok(Update::SourceLabelSaved(Box::new(Outcome {
                    generation,
                    recording,
                    track,
                    title,
                    name,
                    result: service
                        .apply(input)
                        .await
                        .map(|batch| batch.turns.len())
                        .map_err(|error| Failure {
                            stale: matches!(error, ApplySourceLabelError::Conflict(_)),
                            message: error.to_string(),
                        }),
                })))
            },
            cx,
        );
    }

    pub(super) fn finish_source_label(&mut self, outcome: Outcome, cx: &mut Context<Self>) {
        self.source_label.applying = false;
        let current = outcome.generation == self.source_label.generation;
        match outcome.result {
            Ok(count) => {
                let message = format!("Labeled {count} turns as {}", outcome.name);
                if self
                    .source_label
                    .is_open_for(&outcome.recording, &outcome.track)
                {
                    self.source_label.close();
                }
                self.status = format!("{message} in {}", outcome.title);
                // Only the recording on screen is read again, never swapped.
                if self.requested_recording.as_ref() == Some(&outcome.recording) {
                    self.reload_labeled_recording(outcome.recording.clone(), cx);
                }
                // Its undo is reviewed in the list, opened once reloaded.
                if self.requested_recording.as_ref() == Some(&outcome.recording) {
                    self.source_label_history
                        .open_for(outcome.recording.clone(), outcome.track.clone());
                }
                self.source_label.saved = Some(Saved {
                    recording: outcome.recording,
                    track: outcome.track,
                    message,
                });
            }
            Err(failure) => {
                match self.source_label.form.as_mut().filter(|_| current) {
                    Some(form) => {
                        form.confirming = false;
                        form.preview = None;
                        form.refused(failure);
                    }
                    None => {
                        self.last_error = Some(format!(
                            "The label for {} wasn’t saved: {}",
                            outcome.title, failure.message
                        ));
                    }
                }
                self.status = "The source label wasn’t saved".into();
            }
        }
    }

    fn labeled_recording_title(&self) -> String {
        self.detail
            .as_ref()
            .map(|detail| display::title(&detail.recording))
            .unwrap_or_default()
    }

    fn label_target_name(&self, target: &SourceLabelTarget) -> String {
        match target {
            SourceLabelTarget::Person { profile_id, .. } => self
                .profiles
                .iter()
                .find(|profile| &profile.id == profile_id)
                .map(|profile| profile.name.clone())
                .unwrap_or_else(|| "a saved person".into()),
            SourceLabelTarget::Group { label } => format!("Group: {label}"),
        }
    }

    pub(super) fn reload_labeled_recording(&mut self, id: String, cx: &mut Context<Self>) {
        let library = self.library.clone();
        let navigation = self.navigation_generation;
        self.task(
            "Reloading recording",
            async move {
                Ok(Update::OpenDetail(
                    navigation,
                    library.show(&id).await.map(reader::Document::new),
                ))
            },
            cx,
        );
    }

    /// Plays one turn from its own source only.
    fn hear_turn(&mut self, recording: String, segment: String, cx: &mut Context<Self>) {
        #[cfg(test)]
        if let Some(form) = self.source_label.form.as_mut() {
            form.heard = Some(segment.clone());
        }
        let service = self.playback.clone();
        self.playback_task(
            "Playing source audio · up to 30 seconds",
            async move {
                service
                    .play_segment(PlaySegmentInput {
                        recording_id: recording,
                        segment_id: segment,
                    })
                    .await?;
                Ok(Update::Message("Playback finished".into()))
            },
            cx,
        );
    }

    fn label_turn_row(
        &self,
        detail: &reader::Document,
        form: &Form,
        id: &str,
        note: String,
        leading: Option<Stateful<Div>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let index = detail.segments.iter().position(|segment| segment.id == id);
        let row = div()
            .flex()
            .flex_wrap()
            .items_start()
            .gap_2()
            .py_1()
            .min_w_0()
            .border_t_1()
            .border_color(rgb(BORDER))
            .children(leading);
        let Some(index) = index else {
            return row.child(caption("This turn is no longer shown. Preview again."));
        };
        let segment = &detail.segments[index];
        let time = segment
            .start_ms
            .zip(segment.end_ms)
            .map(|(start, end)| clock::range(start, end))
            .unwrap_or_else(|| "No time".into());
        let playable = detail.tracks.iter().any(|track| {
            track.id == form.track && track.available && track.meeting_offset_ms().is_some()
        });
        let recording = form.recording.clone();
        let segment_id = segment.id.clone();
        let hear = format!("label-hear-{id}");
        row.child(gated(
            hear.clone(),
            quiet(hear, "Play").on_click(cx.listener(move |this, _, _, cx| {
                this.hear_turn(recording.clone(), segment_id.clone(), cx)
            })),
            (!playable).then_some(Blocker::AudioMissing).or_else(|| {
                segment
                    .start_ms
                    .is_none()
                    .then_some(Blocker::NoSpeechTiming)
            }),
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(220.))
                .flex()
                .flex_col()
                .child(caption(if note.is_empty() {
                    time
                } else {
                    format!("{time} · {note}")
                }))
                .child(supporting(detail.text(index).to_owned()).whitespace_normal()),
        )
    }

    fn pager(
        &self,
        prefix: &'static str,
        page: usize,
        total: usize,
        set: fn(&mut Form, usize),
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        (total > PAGE).then(|| {
            let step =
                |id: String, label: &'static str, to: usize, blocker, cx: &mut Context<Self>| {
                    gated(
                        id.clone(),
                        button(id, label).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = this.source_label.form.as_mut() {
                                set(form, to);
                            }
                            cx.notify();
                        })),
                        blocker,
                    )
                };
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(step(
                    format!("{prefix}-previous"),
                    "Previous",
                    page.saturating_sub(1),
                    (page == 0).then_some(Blocker::FirstPage),
                    cx,
                ))
                .child(caption(format!(
                    "{}–{} of {total}",
                    page * PAGE + 1,
                    ((page + 1) * PAGE).min(total)
                )))
                .child(step(
                    format!("{prefix}-next"),
                    "Next",
                    page + 1,
                    ((page + 1) * PAGE >= total).then_some(Blocker::LastPage),
                    cx,
                ))
        })
    }

    pub(super) fn source_label_panel(
        &self,
        detail: &reader::Document,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let Some(form) = self.source_label.form.as_ref().filter(|form| {
            form.recording == detail.recording.id
                && self.selected_track.as_ref() == Some(&form.track)
        }) else {
            return self.source_label_saved(detail, cx);
        };
        if self.source_label.applying {
            return Some(div().child(caption("Saving label…")));
        }
        let turns: Vec<&TranscriptSegment> = detail
            .segments
            .iter()
            .filter(|segment| segment.track_id.as_ref() == Some(&form.track))
            .collect();
        let mut panel = div()
            .debug_selector(|| "source-label-form".into())
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Label this source"))
            .child(
                caption(
                    "A source label doesn’t teach or match voices. Nothing is saved until you confirm.",
                )
                .whitespace_normal(),
            );

        let kind = |id, text, value, cx: &mut Context<Self>| {
            choice(id, text, form.kind == Some(value)).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.source_label_edit(Voices::Unconfirm, |form| form.kind = Some(value));
                    cx.notify();
                },
            ))
        };
        panel = panel.child(
            section("Label as")
                .child(div().debug_selector(|| "label-person".into()).child(kind(
                    "label-person",
                    "Saved person",
                    Kind::Person,
                    cx,
                )))
                .child(div().debug_selector(|| "label-group".into()).child(kind(
                    "label-group",
                    "Group",
                    Kind::Group,
                    cx,
                ))),
        );
        match form.kind {
            Some(Kind::Person) => {
                let mut people = section("Person");
                if self.profiles.is_empty() {
                    people = people.child(supporting("No saved people yet. Add one in Speakers."));
                }
                for profile in &self.profiles {
                    let id = profile.id.clone();
                    let selector = format!("label-person-{}", profile.id);
                    people = people.child(
                        div().debug_selector(move || selector.clone()).child(
                            choice(
                                format!("label-person-{}", profile.id),
                                profile.name.clone(),
                                form.person.as_ref() == Some(&profile.id),
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let id = id.clone();
                                    this.source_label_edit(Voices::Unconfirm, |form| {
                                        form.person = Some(id)
                                    });
                                    cx.notify();
                                },
                            )),
                        ),
                    );
                }
                panel = panel.child(people);
            }
            Some(Kind::Group) => {
                panel = panel.child(
                    section("Group").child(
                        field(&self.source_label.group_name)
                            .w(px(280.))
                            .max_w_full(),
                    ),
                );
            }
            None => {}
        }

        let scope = |id: &'static str, text: String, value, cx: &mut Context<Self>| {
            div().debug_selector(move || id.into()).child(
                choice(id, text, form.scope == Some(value)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.source_label_edit(Voices::Forget, |form| form.scope = Some(value));
                        cx.notify();
                    },
                )),
            )
        };
        panel = panel.child(
            section("Turns")
                .child(scope(
                    "label-whole",
                    format!("Whole source ({})", turns.len()),
                    Scope::Whole,
                    cx,
                ))
                .child(scope(
                    "label-chosen",
                    format!("Chosen turns ({})", form.chosen.len()),
                    Scope::Chosen,
                    cx,
                )),
        );
        if form.scope == Some(Scope::Chosen) {
            let page = form.turn_page.min(turns.len().saturating_sub(1) / PAGE);
            for segment in turns.iter().skip(page * PAGE).take(PAGE) {
                let id = segment.id.clone();
                let chosen = form.chosen.contains(&segment.id);
                let selector = format!("label-turn-{}", segment.id);
                let toggle = div()
                    .id(selector.clone())
                    .debug_selector(move || selector.clone())
                    .child(
                        choice(
                            format!("label-turn-choice-{}", segment.id),
                            if chosen { "Chosen" } else { "Choose" },
                            chosen,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let id = id.clone();
                            this.source_label_edit(Voices::Forget, |form| {
                                if !form.chosen.remove(&id) {
                                    form.chosen.insert(id);
                                }
                            });
                            cx.notify();
                        })),
                    );
                panel = panel.child(self.label_turn_row(
                    detail,
                    form,
                    &segment.id,
                    String::new(),
                    Some(toggle),
                    cx,
                ));
            }
            panel = panel.children(self.pager(
                "label-turns",
                page,
                turns.len(),
                |form, page| form.turn_page = page,
                cx,
            ));
        }

        let mut leave_out = section("Leave out");
        for exception in &form.exceptions {
            let exception = *exception;
            let id = format!(
                "label-unexclude-{}-{}",
                exception.start_ms, exception.end_ms
            );
            let selector = id.clone();
            leave_out = leave_out.child(
                div().debug_selector(move || selector.clone()).child(
                    button(
                        id,
                        format!(
                            "{} · Remove",
                            clock::range(exception.start_ms, exception.end_ms)
                        ),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.source_label_edit(Voices::Forget, |form| {
                            form.exceptions.remove(&exception);
                        });
                        cx.notify();
                    })),
                ),
            );
        }
        leave_out = leave_out
            .child(field(&self.source_label.except_start).w(px(100.)))
            .child(caption("to"))
            .child(field(&self.source_label.except_end).w(px(100.)))
            .child(gated(
                "label-exclude",
                button("label-exclude", "Leave out this time").on_click(cx.listener(
                    |this, _, window, cx| {
                        let Some(exception) = this.typed_exception(cx) else {
                            return;
                        };
                        this.source_label_edit(Voices::Forget, |form| {
                            form.exceptions.insert(exception);
                        });
                        for field in [
                            &this.source_label.except_start,
                            &this.source_label.except_end,
                        ] {
                            field.update(cx, |state, cx| state.set_value("", window, cx));
                        }
                        cx.notify();
                    },
                )),
                self.typed_exception(cx)
                    .is_none()
                    .then_some(Blocker::InvalidExclusion),
            ))
            .child(caption("Meeting time, as shown in the transcript."));
        panel = panel.child(leave_out);

        if form.kind == Some(Kind::Person) && !form.detected.is_empty() {
            let mut voices = section("Voices");
            let by_id: BTreeMap<&str, &TranscriptSegment> =
                turns.iter().map(|turn| (turn.id.as_str(), *turn)).collect();
            let available = detail.tracks.iter().any(|track| {
                track.id == form.track && track.available && track.meeting_offset_ms().is_some()
            });
            if form.detected.len() > 1 && form.confirmed.is_empty() {
                voices = voices.child(
                    supporting(
                        "Several voices were detected. Listen, choose which are this person, then preview again.",
                    )
                    .whitespace_normal(),
                );
            }
            for (number, (voice, count)) in form.detected.iter().enumerate() {
                let name = detail.anonymous_speaker_label(Some(&form.track), voice);
                let confirmed = form.confirmed.contains(voice);
                let id = voice.clone();
                let selector = format!("label-voice-{number}");
                let sample = form.samples.get(voice);
                let mut entry = div().flex().items_center().gap_1().child(
                    div().debug_selector(move || selector.clone()).child(
                        choice(
                            format!("label-voice-{number}"),
                            format!("{name} · {count} turns"),
                            confirmed,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let id = id.clone();
                            this.source_label_edit(Voices::Keep, |form| {
                                if !form.confirmed.remove(&id) {
                                    form.confirmed.insert(id);
                                }
                            });
                            cx.notify();
                        })),
                    ),
                );
                // Only a turn the preview itself counted for this voice.
                if let Some(sample) = sample {
                    let recording = form.recording.clone();
                    let segment = sample.segment_id.clone();
                    let at = by_id
                        .get(sample.segment_id.as_str())
                        .and_then(|turn| turn.start_ms)
                        .map(clock::format);
                    let others = if sample.alone { "" } else { " with others" };
                    let blocker = (!available)
                        .then_some(Blocker::AudioMissing)
                        .or_else(|| at.is_none().then_some(Blocker::NoSpeechTiming));
                    // Two voices can share one sample turn.
                    let hear = format!("label-voice-hear-{number}-{}", sample.segment_id);
                    entry = entry.child(gated(
                        hear.clone(),
                        quiet(
                            hear,
                            format!(
                                "Hear at {}{others}",
                                at.unwrap_or_else(|| "an untimed turn".into())
                            ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.hear_turn(recording.clone(), segment.clone(), cx)
                        })),
                        blocker,
                    ));
                }
                voices = voices.child(entry);
            }
            panel = panel.child(voices);
        }

        let blocker = self
            .source_label_request(cx)
            .err()
            .or_else(|| self.busy_blocker());
        panel = panel.child(
            div().flex().flex_wrap().items_center().gap_2().child(gated(
                "label-preview",
                primary("label-preview", "Preview label")
                    .on_click(cx.listener(|this, _, _, cx| this.preview_source_label(cx))),
                blocker,
            )),
        );
        if form.confirming
            && let Some(preview) = &form.preview
        {
            panel = panel.child(self.source_label_confirmation(detail, form, preview, cx));
        } else if let Some(preview) = &form.preview {
            let count = preview.selection.proposed.len();
            let blocker = (count == 0)
                .then_some(Blocker::NothingToLabel)
                .or_else(|| self.source_label_request(cx).err())
                .or_else(|| self.busy_blocker());
            panel = panel.child(div().flex().flex_wrap().child(gated(
                "label-apply",
                primary("label-apply", format!("Label {count} turns…")).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(form) = this.source_label.form.as_mut() {
                            form.confirming = true;
                        }
                        cx.notify();
                    },
                )),
                blocker,
            )));
        }
        if form.running {
            panel = panel.child(caption("Previewing…"));
        }
        if let Some(error) = &form.error {
            panel = panel.child(inline_error("The preview wasn’t made.", error.clone()));
        }
        if form.stale {
            panel = panel.child(div().flex().flex_wrap().child(gated(
                "label-reload",
                button("label-reload", "Reload recording").on_click(cx.listener(
                    |this, _, _, cx| {
                        let id = this.detail.as_ref().map(|d| d.recording.id.clone());
                        if let Some(id) = id {
                            this.reload_labeled_recording(id, cx);
                        }
                    },
                )),
                self.busy_blocker(),
            )));
        }
        if let Some(preview) = &form.preview {
            panel = panel.child(self.source_label_result(detail, form, preview, cx));
        }
        Some(panel)
    }

    fn source_label_confirmation(
        &self,
        detail: &reader::Document,
        form: &Form,
        preview: &SourceLabelPreview,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = preview.selection.proposed.len();
        let source = detail
            .tracks
            .iter()
            .find(|track| track.id == form.track)
            .map(|track| library::track_name(&track.kind))
            .unwrap_or("Audio source");
        let target = match &preview.request.target {
            SourceLabelTarget::Person { .. } => format!(
                "Person: {}",
                self.label_target_name(&preview.request.target)
            ),
            SourceLabelTarget::Group { .. } => format!(
                "{} (not a saved person)",
                self.label_target_name(&preview.request.target)
            ),
        };
        let scope = match &preview.request.scope {
            SourceLabelScope::WholeSource => "Whole source".to_string(),
            SourceLabelScope::Turns(ids) => format!("{} chosen turns", ids.len()),
        };
        let left_out = preview
            .request
            .exceptions
            .iter()
            .map(|e| clock::range(e.start_ms, e.end_ms))
            .collect::<Vec<_>>()
            .join(", ");
        let mut view = div()
            .debug_selector(|| "label-confirmation".into())
            .p_3()
            .rounded_lg()
            .border_1()
            .border_color(rgb(ACCENT))
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            .child(label(format!("Label {count} turns?")))
            .child(
                supporting(format!("{} · {source}", self.labeled_recording_title()))
                    .whitespace_normal(),
            )
            .child(supporting(target).whitespace_normal())
            .child(caption(format!(
                "{scope} · {} skipped",
                preview.selection.skipped.len()
            )));
        if !left_out.is_empty() {
            view = view.child(caption(format!("Left out: {left_out}")).whitespace_normal());
        }
        for (reason, count) in &preview.skipped_counts {
            view = view.child(caption(format!("{count} · {}", reason_label(*reason))));
        }
        view.child(
            caption("This labels these transcript turns only. It doesn’t teach or match voices.")
                .whitespace_normal(),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(gated(
                    "label-confirm",
                    primary("label-confirm", format!("Label {count} turns"))
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_source_label(cx))),
                    self.busy_blocker(),
                ))
                .child(div().debug_selector(|| "label-cancel".into()).child(
                    button("label-cancel", "Cancel").on_click(cx.listener(|this, _, _, cx| {
                        this.source_label.dismiss_confirmation();
                        cx.notify();
                    })),
                )),
        )
    }

    /// What was just saved from this source, and how to take it back.
    fn source_label_saved(&self, detail: &reader::Document, cx: &mut Context<Self>) -> Option<Div> {
        let saved = self.source_label.saved.as_ref().filter(|saved| {
            saved.recording == detail.recording.id
                && self.selected_track.as_ref() == Some(&saved.track)
        })?;
        Some(
            div()
                .debug_selector(|| "label-saved".into())
                .flex()
                .flex_col()
                .gap_2()
                .min_w_0()
                .child(status_tag(saved.message.clone(), SUCCESS))
                .child(
                    supporting("To take it back, choose Review undo under Saved source labels.")
                        .whitespace_normal(),
                )
                .child(
                    div().flex().flex_wrap().child(
                        div()
                            .debug_selector(|| "label-show-transcript".into())
                            .child(button("label-show-transcript", "Show transcript").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.recording_tab = library::RecordingTab::Transcript;
                                    this.reset_reader_rows(true);
                                    cx.notify();
                                }),
                            )),
                    ),
                ),
        )
    }

    fn source_label_result(
        &self,
        detail: &reader::Document,
        form: &Form,
        preview: &SourceLabelPreview,
        cx: &mut Context<Self>,
    ) -> Div {
        let selection = &preview.selection;
        let warning = |text: String| {
            supporting(text)
                .text_color(rgb(WARNING))
                .whitespace_normal()
        };
        let mut result = div()
            .debug_selector(|| "label-result".into())
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            .child(label(format!(
                "{} turns would be labeled · {} skipped",
                selection.proposed.len(),
                selection.skipped.len()
            )));
        if preview.speaker_run_id.is_none() {
            result = result.child(warning(
                "This source has no speaker detection, so another voice can’t be flagged. Only your chosen turns and left-out times limit the label.".into(),
            ));
        } else if !preview.full_source_analysis {
            result = result.child(warning(
                "Speaker detection covered only part of this source. Voices elsewhere aren’t flagged.".into(),
            ));
        }
        let silent = selection
            .proposed
            .iter()
            .filter(|turn| turn.voice.is_none())
            .count();
        if preview.speaker_run_id.is_some() && silent > 0 {
            result = result.child(warning(format!(
                "{silent} proposed turns have no detected voice. Check them by listening."
            )));
        }
        for (reason, count) in &preview.skipped_counts {
            result = result.child(caption(format!("{count} · {}", reason_label(*reason))));
        }
        let tab = |id: &'static str, text: String, skipped, cx: &mut Context<Self>| {
            div().debug_selector(move || id.into()).child(
                choice(id, text, form.show_skipped == skipped).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(form) = this.source_label.form.as_mut() {
                            form.show_skipped = skipped;
                            form.result_page = 0;
                        }
                        cx.notify();
                    },
                )),
            )
        };
        result = result.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(tab(
                    "label-show-proposed",
                    format!("Proposed ({})", selection.proposed.len()),
                    false,
                    cx,
                ))
                .child(tab(
                    "label-show-skipped",
                    format!("Skipped ({})", selection.skipped.len()),
                    true,
                    cx,
                )),
        );
        let rows: Vec<(&str, String)> = if form.show_skipped {
            selection
                .skipped
                .iter()
                .map(|turn| (turn.segment_id.as_str(), reason_label(turn.reason).into()))
                .collect()
        } else {
            selection
                .proposed
                .iter()
                .map(|turn| {
                    let voice = turn
                        .voice
                        .as_ref()
                        .map(|voice| detail.anonymous_speaker_label(Some(&form.track), voice))
                        .unwrap_or_else(|| "No detected voice".into());
                    (turn.segment_id.as_str(), voice)
                })
                .collect()
        };
        for (id, note) in rows.iter().skip(form.result_page * PAGE).take(PAGE) {
            result = result.child(self.label_turn_row(detail, form, id, note.clone(), None, cx));
        }
        result.children(self.pager(
            "label-results",
            form.result_page,
            rows.len(),
            |form, page| form.result_page = page,
            cx,
        ))
    }
}
