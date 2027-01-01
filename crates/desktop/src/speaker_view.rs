use super::*;
use crate::voice_examples::VoiceExamples;
use gpui_base::{Tabs, input::InputEvent};
use jesinia_presentation::people;
use std::collections::HashMap;

/// A shorter list of people is quicker to scan than to search.
pub(super) const FILTER_FROM: usize = 8;

#[derive(Clone)]
pub(super) enum PersonForm {
    Add,
    Rename(String),
}

impl Workbench {
    /// Changes who is shown. The previous person's examples go at once, and any
    /// examples still loading for them no longer apply.
    pub(super) fn select_person(&mut self, id: Option<String>) {
        self.selected_profile = id;
        self.examples.clear();
        self.example_recordings.clear();
        self.example_groups.clear();
        self.show_example_details = false;
        self.examples_generation += 1;
        self.cancel_example_jump();
    }

    /// Keeps the selection while that person exists, otherwise takes the first.
    fn show_people(&mut self, profiles: Vec<SpeakerProfile>) {
        self.profiles = profiles;
        self.rematch_candidates_stale();
        // Who counts as confirmed depends on who still has a profile.
        let anchor = self.review_anchor();
        self.refresh_review_rows(anchor);
        let profiles = &self.profiles;
        let gone = |id: &String| !profiles.iter().any(|person| person.id == *id);
        if self.replacement_profile.as_ref().is_some_and(gone) {
            self.replacement_profile = None;
        }
        if matches!(&self.person_form, Some(PersonForm::Rename(id)) if gone(id)) {
            self.person_form = None;
        }
        let removed = self.selected_profile.as_ref().is_some_and(gone);
        self.voice_clip_stale |= removed;
        if !removed && self.selected_profile.is_none() && profiles.len() == 1 {
            self.speaker_list_only = false;
        }
        if removed || self.selected_profile.is_none() {
            // A narrow window returns to the list, so someone else's actions
            // never appear where the removed person's were.
            self.speaker_list_only |= removed;
            self.select_person(profiles.first().map(|person| person.id.clone()));
        }
    }

    /// Typing a time on People makes the clip a fresh choice. Filling the shared
    /// fields from elsewhere emits no change.
    pub(super) fn subscribe_voice_clip(&mut self, cx: &mut Context<Self>) {
        for input in [self.start.clone(), self.end.clone()] {
            cx.subscribe(&input, |this, _, event, cx| {
                if matches!(event, InputEvent::Change)
                    && this.area == Area::Speakers
                    && this.speaker_mode == SpeakerMode::Profiles
                {
                    this.voice_clip_stale = false;
                    cx.notify();
                }
            })
            .detach();
        }
    }

    pub(super) fn subscribe_person_filter(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.person_filter.clone(), |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
    }

    pub(super) fn refresh_profiles(&mut self, cx: &mut Context<Self>) {
        self.profiles_generation += 1;
        let generation = self.profiles_generation;
        self.load_example_counts(cx);
        self.load_me(cx);
        let service = self.speakers.clone();
        self.task(
            "Loading speaker profiles",
            async move { Ok(Update::Profiles(generation, service.profiles().await?)) },
            cx,
        );
    }

    /// Whether this person is known to have saved examples, even while their
    /// clips are still loading for the detail page.
    pub(super) fn person_has_examples(&self, profile_id: &str) -> bool {
        (self.selected_profile.as_deref() == Some(profile_id) && !self.examples.is_empty())
            || self
                .voice_counts
                .as_ref()
                .and_then(|counts| counts.get(profile_id))
                .is_some_and(|count| count.examples > 0)
    }

    /// Recounts everyone. A count still on its way no longer applies.
    pub(super) fn load_example_counts(&mut self, cx: &mut Context<Self>) {
        self.counts_generation += 1;
        let generation = self.counts_generation;
        let service = self.speakers.clone();
        self.quiet_task(
            async move {
                let counts = service.example_counts().await;
                Ok(Update::ExampleCounts(
                    generation,
                    counts.map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    /// Totals that could not be read again are not shown.
    pub(super) fn receive_example_counts(
        &mut self,
        generation: u64,
        counts: Result<Vec<VoiceExampleCount>, String>,
    ) {
        if generation != self.counts_generation {
            return;
        }
        match counts {
            Ok(counts) => {
                self.voice_counts = Some(
                    counts
                        .into_iter()
                        .map(|count| (count.profile_id.clone(), count))
                        .collect(),
                );
            }
            Err(error) => {
                self.voice_counts = None;
                self.last_error = Some(error);
            }
        }
    }

    pub(super) fn receive_profiles(
        &mut self,
        generation: u64,
        profiles: Vec<SpeakerProfile>,
        cx: &mut Context<Self>,
    ) {
        if generation == self.profiles_generation {
            self.show_people(profiles);
            self.voice_people_changed(cx);
            self.load_examples(cx);
        }
    }

    pub(super) fn people_changed(
        &mut self,
        added: Option<String>,
        profiles: Vec<SpeakerProfile>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = added {
            self.person_form = None;
            if self.inline_person_segment.take().is_some() {
                self.reset_reader_rows(false);
            }
            self.replacement_profile = Some(id.clone());
            self.select_person(Some(id));
            self.speaker_list_only = false;
        } else if matches!(self.person_form, Some(PersonForm::Rename(_))) {
            self.person_form = None;
        }
        self.show_people(profiles);
        self.voice_people_changed(cx);
        // Another change may have finished first, so read the list once more.
        self.refresh_profiles(cx);
    }

    pub(super) fn load_examples(&mut self, cx: &mut Context<Self>) {
        let Some(profile_id) = self.selected_profile.clone() else {
            return;
        };
        self.examples_generation += 1;
        let generation = self.examples_generation;
        let service = self.speakers.clone();
        let library = self.library.clone();
        self.task(
            "Loading verified examples",
            async move {
                let examples = service.examples(Some(&profile_id)).await?;
                // One metadata read names every clip; no transcript is loaded.
                let mut recordings: HashMap<_, _> = library
                    .list(None)
                    .await?
                    .into_iter()
                    .map(|recording| (recording.id.clone(), recording))
                    .collect();
                recordings.retain(|id, _| examples.iter().any(|e| e.recording_id == *id));
                let loaded = VoiceExamples {
                    examples,
                    recordings,
                };
                Ok(Update::Examples(generation, profile_id, loaded))
            },
            cx,
        );
    }

    pub(super) fn receive_examples(
        &mut self,
        generation: u64,
        profile_id: &str,
        loaded: VoiceExamples,
    ) {
        if generation == self.examples_generation
            && self.selected_profile.as_deref() == Some(profile_id)
        {
            self.examples = loaded.examples;
            self.example_recordings = loaded.recordings;
        }
    }

    fn save_voice_example(&mut self, cx: &mut Context<Self>) {
        if self.voice_clip_stale {
            self.status = Blocker::VoiceClipStale.explanation();
            cx.notify();
            return;
        }
        let (Some(d), Some(track), Some(profile)) = (
            &self.detail,
            self.selected_track.clone(),
            self.selected_profile.clone(),
        ) else {
            self.status = "Select a recording, source, and person first".into();
            cx.notify();
            return;
        };
        let (a, b) = match self.range(cx) {
            Ok(r) => r,
            Err(e) => {
                self.status = e;
                cx.notify();
                return;
            }
        };
        let Some(source) = d.tracks.iter().find(|source| source.id == track).cloned() else {
            return;
        };
        let service = self.speakers.clone();
        let profile_id = profile.clone();
        let input = EnrollSpeakerInput {
            profile_id: profile,
            recording_id: d.recording.id.clone(),
            track_id: track,
            start_ms: a,
            end_ms: b,
            confirmed: true,
        };
        self.task(
            "Extracting local verified embedding",
            async move {
                service.enroll_reviewed(input, source).await?;
                Ok(Update::ExamplesChanged(profile_id))
            },
            cx,
        );
    }

    pub(super) fn edit_person(
        &mut self,
        form: PersonForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Asking again for the rename already open keeps its draft and selection.
        if matches!((&self.person_form, &form), (Some(PersonForm::Rename(open)), PersonForm::Rename(id)) if open == id)
        {
            self.person_name.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        let name = match &form {
            PersonForm::Add => String::new(),
            PersonForm::Rename(id) => self
                .profiles
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.name.clone())
                .unwrap_or_default(),
        };
        if matches!(form, PersonForm::Add) {
            self.person_filter
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.inline_person_segment = None;
        self.person_form = Some(form);
        self.person_name.update(cx, |input, cx| {
            input.set_value(name, window, cx);
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    /// Escape abandons only a form that is on screen. Elsewhere it waits.
    pub(super) fn dismiss_person_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.area != Area::Speakers {
            return;
        }
        if self.person_name.focus_handle(cx).is_focused(window) {
            self.return_person_focus(window, cx);
        }
        self.person_form = None;
    }

    /// Returns focus to Rename when a rename is abandoned.
    pub(super) fn return_person_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.person_form, Some(PersonForm::Rename(_))) {
            self.person_rename_focus.focus(window, cx);
        }
    }

    pub(super) fn save_person(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.person_form.clone() else {
            return;
        };
        let name = self.person_name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.last_error = Some("Enter a name first.".into());
            cx.notify();
            return;
        }
        let service = self.speakers.clone();
        self.task(
            "Saving person",
            async move {
                let added = match form {
                    PersonForm::Add => Some(service.create(&name).await?.id),
                    PersonForm::Rename(id) => {
                        service.rename(RenameSpeakerInput { id, name }).await?;
                        None
                    }
                };
                Ok(Update::PeopleChanged(added, service.profiles().await?))
            },
            cx,
        );
    }

    pub(super) fn speakers_view(&self, cx: &mut Context<Self>) -> Div {
        let pages = [
            (SpeakerMode::Profiles, "People"),
            (SpeakerMode::Clusters, "Anonymous voices"),
            (SpeakerMode::Comparisons, "Compare voices"),
        ];
        let tabs = Tabs::new("speaker-tabs")
            .aria_label("Speakers")
            .flex()
            .flex_wrap()
            .gap_1()
            .pb_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .children(pages.into_iter().enumerate().map(|(i, (mode, label))| {
                choice(("speaker-mode", i), label, self.speaker_mode == mode)
                    .role(Role::Tab)
                    .aria_position_in_set(i + 1)
                    .aria_size_of_set(pages.len())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.speaker_mode = mode;
                        this.person_form = None;
                        cx.notify();
                    }))
            }));
        let view = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(page_title("Speakers"))
            .child(tabs);
        match self.speaker_mode {
            SpeakerMode::Clusters => return view.child(self.cluster_panel(cx)),
            SpeakerMode::Comparisons => return view.child(self.suggestion_panel(cx)),
            SpeakerMode::Profiles => {}
        }
        let person = self
            .profiles
            .iter()
            .find(|p| Some(&p.id) == self.selected_profile.as_ref());
        // The list and detail sit side by side only when both have room.
        let columns = self.group_width >= px(560.);
        let detail_only = !columns && person.is_some() && !self.speaker_list_only;
        if detail_only {
            let Some(person) = person else { return view };
            let back =
                quiet("back-to-people", "‹ All people").on_click(cx.listener(|this, _, _, cx| {
                    this.speaker_list_only = true;
                    this.person_form = None;
                    this.cancel_example_jump();
                    cx.notify();
                }));
            return view
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .self_start()
                        .debug_selector(|| "back-to-people".into())
                        .child(back),
                )
                .child(self.person_detail(person, cx));
        }
        let list = self.people_list(cx);
        if !columns {
            return view.child(list);
        }
        let detail = match person {
            Some(person) => self.person_detail(person, cx),
            None => div().py_2().child(supporting(if self.profiles.is_empty() {
                "Voice examples appear here after you add a person."
            } else {
                "Select a person to review or add voice examples."
            })),
        };
        view.child(
            div()
                .flex()
                .items_start()
                .gap_6()
                .child(list.w(px(240.)).flex_shrink_0())
                .child(detail.flex_1().min_w_0()),
        )
    }

    pub(super) fn person_form_view(&self, form: &PersonForm, cx: &mut Context<Self>) -> Div {
        let title = match form {
            PersonForm::Add => "Create person",
            PersonForm::Rename(_) => "Save name",
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(field(&self.person_name))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        primary("save-person", title)
                            .debug_selector(|| "save-person".into())
                            .on_click(cx.listener(|this, _, _, cx| this.save_person(cx))),
                    )
                    .child(div().debug_selector(|| "cancel-person".into()).child(
                        quiet("cancel-person", "Cancel").on_click(cx.listener(
                            |this, _, window, cx| {
                                if this.inline_person_open() {
                                    this.edit_text.focus_handle(cx).focus(window, cx);
                                    this.reset_reader_rows(false);
                                } else {
                                    this.return_person_focus(window, cx);
                                }
                                this.inline_person_segment = None;
                                this.person_form = None;
                                cx.notify();
                            },
                        )),
                    )),
            )
    }

    fn people_list(&self, cx: &mut Context<Self>) -> Div {
        let title = if self.profiles.is_empty() {
            "Add your first speaker"
        } else {
            "People"
        };
        let mut actions = div().flex().items_center().gap_1().child(
            quiet("refresh-people", "Refresh")
                .on_click(cx.listener(|this, _, _, cx| this.refresh_profiles(cx))),
        );
        if self.person_form.is_none() {
            let add =
                primary("add-person", "Add person").on_click(cx.listener(|this, _, window, cx| {
                    this.edit_person(PersonForm::Add, window, cx);
                }));
            actions = actions.child(div().debug_selector(|| "add-person".into()).child(add));
        }
        let mut list = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header(title, actions));
        if let Some(form @ PersonForm::Add) = &self.person_form {
            list = list.child(self.person_form_view(form, cx));
        }
        if self.profiles.is_empty() {
            return list.child(supporting(
                "Give a speaker a name to label transcripts. You can add voice examples later.",
            ));
        }
        let query = self.person_filter.read(cx).value().trim().to_lowercase();
        if self.profiles.len() >= FILTER_FROM || !query.is_empty() {
            list = list.child(
                div()
                    .debug_selector(|| "person-filter".into())
                    .child(field(&self.person_filter).w_full()),
            );
        }
        // Rows keep their place in the full list while a search hides others.
        let shown: Vec<_> = self
            .profiles
            .iter()
            .enumerate()
            .filter(|(_, p)| p.name.to_lowercase().contains(&query))
            .collect();
        if shown.is_empty() {
            return list.child(supporting("No one has a name like that."));
        }
        list.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(shown.into_iter().map(|(index, p)| {
                    let id = p.id.clone();
                    let brief = self.voice_counts.as_ref().map(|people| {
                        let count = people.get(&p.id);
                        people::brief(
                            count.map_or(0, |c| c.examples),
                            count.map_or(0, |c| c.recordings),
                        )
                    });
                    let me = self.marks_me(&p.id, &p.name);
                    let named = me_view::spoken_name(&p.name, me);
                    let spoken = match &brief {
                        Some(brief) => format!("{named}, {brief}"),
                        None => named,
                    };
                    let row = choice(id.clone(), "", self.selected_profile.as_ref() == Some(&id))
                        .accessibility_label(spoken)
                        .w_full()
                        .justify_start()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_start()
                                .min_w_0()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .max_w_full()
                                        .child(div().min_w_0().truncate().child(p.name.clone()))
                                        .when(me, |line| {
                                            line.child(me_view::me_mark(format!(
                                                "person-row-me-{index}"
                                            )))
                                        }),
                                )
                                .when_some(brief, |column, brief| {
                                    column.child(caption(brief).max_w_full().truncate())
                                }),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.person_form = None;
                            this.replacement_profile = Some(id.clone());
                            this.select_person(Some(id.clone()));
                            this.speaker_list_only = false;
                            this.load_examples(cx);
                            cx.notify();
                        }));
                    div()
                        .debug_selector(move || format!("person-row-{index}"))
                        .child(row)
                })),
        )
    }

    fn person_detail(&self, person: &SpeakerProfile, cx: &mut Context<Self>) -> Div {
        let rename = person.id.clone();
        let delete = person.id.clone();
        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .min_w_0()
            .child(
                div().debug_selector(|| "rename-person".into()).child(
                    quiet("rename-person", "Rename")
                        .track_focus(&self.person_rename_focus)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_person(PersonForm::Rename(rename.clone()), window, cx);
                        })),
                ),
            )
            .child(
                quiet("delete-person", "Delete…")
                    .text_color(rgb(DANGER))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_action =
                            Some(shell::ConfirmAction::DeleteProfile(delete.clone()));
                        cx.notify();
                    })),
            );
        let mut profile = div().w_full().min_w_0().flex().flex_col().gap_2().child(
            div()
                .debug_selector(|| "person-detail-header".into())
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(section_heading(person.name.clone()).min_w_0())
                .child(actions),
        );
        if let Some(form @ PersonForm::Rename(_)) = &self.person_form {
            profile = profile.child(self.person_form_view(form, cx));
        }
        profile = profile.child(self.me_panel(person, cx));
        let me = self.is_me(&person.id);
        let has_examples = self.person_has_examples(&person.id);
        // Saved examples come first when they exist, so marking Me cannot push
        // the evidence and its clips out of the narrow view.
        let clip_first = me && !has_examples;
        if clip_first {
            profile = profile.child(self.voice_clip(&person.name, cx));
        }
        let evidence = VoiceEvidence::of(&self.examples);
        profile = profile
            .child(supporting(evidence.summary()).debug_selector(|| "evidence-summary".into()))
            .children(
                evidence
                    .limits()
                    .into_iter()
                    .enumerate()
                    .map(|(index, limit)| {
                        supporting(limit)
                            .whitespace_normal()
                            .debug_selector(move || format!("evidence-limit-{index}"))
                    }),
            )
            .child(
                supporting(evidence.next_step())
                    .whitespace_normal()
                    .debug_selector(|| "evidence-next-step".into()),
            )
            .child(self.verified_examples(cx));
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_6()
            .child(profile)
            .when(!clip_first, |page| {
                page.child(self.voice_clip(&person.name, cx))
            })
    }

    fn voice_clip(&self, name: &str, cx: &mut Context<Self>) -> Div {
        let mut card = settings_panel().child(section_header(
            "Add a voice example",
            quiet("open-example-library", "Choose recording")
                .on_click(cx.listener(|this, _, _, cx| this.navigate(Area::Library, cx))),
        ));
        card = card.debug_selector(|| "voice-clip".into());
        let Some(detail) = &self.detail else {
            return card.child(supporting(
                "Open a recording in the library, then return here to choose a clip.",
            ));
        };
        let Some(track) = detail
            .tracks
            .iter()
            .find(|t| Some(&t.id) == self.selected_track.as_ref() && t.available)
        else {
            return card.child(supporting(
                "Choose a recording with an available audio source.",
            ));
        };
        card = card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(label(display::title(&detail.recording)).min_w_0())
                .child(pill(library::track_name(&track.kind), MUTED)),
        );
        if !self.candidates.is_empty() {
            card = card
                .child(caption("Choose a suggested clip or enter your own times."))
                .child(div().flex().flex_wrap().gap_2().children(
                    self.candidates.iter().enumerate().map(|(index, c)| {
                        let c = c.clone();
                        let choose = button(
                            ("candidate", index),
                            format!(
                                "{} · {}",
                                anonymous_label(&c.anonymous_speaker),
                                clock::range(c.local_start_ms, c.local_end_ms)
                            ),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.voice_clip_stale = false;
                                this.selected_track = Some(c.track_id.clone());
                                this.start.update(cx, |s, cx| {
                                    s.set_value(clock::format(c.local_start_ms), window, cx)
                                });
                                this.end.update(cx, |s, cx| {
                                    s.set_value(clock::format(c.local_end_ms), window, cx)
                                });
                                cx.notify();
                            },
                        ));
                        div()
                            .debug_selector(move || format!("candidate-{index}"))
                            .child(choose)
                    }),
                ));
        }
        card.child(caption(
            "From the start of this source: m:ss or h:mm:ss, such as 1:05.25. Plain numbers are seconds.",
        ))
        .child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(caption("Start"))
                .child(field(&self.start).w(px(105.)))
                .child(caption("End"))
                .child(field(&self.end).w(px(105.)))
                .child(
                    div().debug_selector(|| "play-enrollment".into()).child(
                        button("play-enrollment", "Play clip")
                            .on_click(cx.listener(|this, _, _, cx| this.play(cx))),
                    ),
                ),
        )
        .child(supporting(if self.voice_clip_stale {
            Blocker::VoiceClipStale.explanation()
        } else {
            format!("Listen first. Only save a clip if you hear {name} speaking alone.")
        }))
        .child(
            gated(
                "enroll",
                primary("enroll", "I verified this voice · Save example")
                    .on_click(cx.listener(|this, _, _, cx| this.save_voice_example(cx))),
                self.voice_clip_stale
                    .then_some(Blocker::VoiceClipStale)
                    .or_else(|| self.busy_blocker()),
            )
            .self_start(),
        )
    }
}
