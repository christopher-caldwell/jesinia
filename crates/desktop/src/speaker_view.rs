use super::*;
use gpui_base::{Tabs, input::InputEvent};

#[derive(Clone)]
pub(super) enum PersonForm {
    Add,
    Rename(String),
}

pub(super) fn parse_seconds(value: &str) -> Option<i64> {
    let value = value.trim();
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty()
        || fraction.len() > 3
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    whole
        .parse::<i64>()
        .ok()?
        .checked_mul(1000)?
        .checked_add(format!("{fraction:0<3}").parse().ok()?)
}

fn seconds(ms: i64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .into()
}

impl Workbench {
    /// Changes who is shown. The previous person's examples go at once, and any
    /// examples still loading for them no longer apply.
    fn select_person(&mut self, id: Option<String>) {
        self.selected_profile = id;
        self.examples.clear();
        self.examples_generation += 1;
    }

    /// Keeps the selection while that person exists, otherwise takes the first.
    fn show_people(&mut self, profiles: Vec<SpeakerProfile>) {
        self.profiles = profiles;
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

    pub(super) fn refresh_profiles(&mut self, cx: &mut Context<Self>) {
        self.profiles_generation += 1;
        let generation = self.profiles_generation;
        let service = self.speakers.clone();
        self.task(
            "Loading speaker profiles",
            async move { Ok(Update::Profiles(generation, service.profiles().await?)) },
            cx,
        );
    }

    pub(super) fn receive_profiles(
        &mut self,
        generation: u64,
        profiles: Vec<SpeakerProfile>,
        cx: &mut Context<Self>,
    ) {
        if generation == self.profiles_generation {
            self.show_people(profiles);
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
            self.replacement_profile = Some(id.clone());
            self.select_person(Some(id));
            self.speaker_list_only = false;
        } else if matches!(self.person_form, Some(PersonForm::Rename(_))) {
            self.person_form = None;
        }
        self.show_people(profiles);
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
        self.task(
            "Loading verified examples",
            async move {
                let examples = service.examples(Some(&profile_id)).await?;
                Ok(Update::Examples(generation, profile_id, examples))
            },
            cx,
        );
    }

    pub(super) fn receive_examples(
        &mut self,
        generation: u64,
        profile_id: &str,
        examples: Vec<VoiceExampleSummary>,
    ) {
        if generation == self.examples_generation
            && self.selected_profile.as_deref() == Some(profile_id)
        {
            self.examples = examples;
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

    fn verified_examples(&self, cx: &mut Context<Self>) -> Div {
        let rows =
            self.examples.iter().enumerate().map(|(index, example)| {
                let e = example.clone();
                let remove = example.id.clone();
                let profile = example.profile_id.clone();
                let rebuild = example.id.clone();
                let rebuild_profile = profile.clone();
                let may_rebuild = self.using_redimnet()
                    && example.model != jesinia_application::speakers::REDIMNET2_B2;
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .justify_between()
                    .py_2()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(180.))
                            .child(label(format!(
                                "{:.1}–{:.1}s",
                                example.start_ms as f64 / 1000.,
                                example.end_ms as f64 / 1000.
                            )))
                            .child(supporting(format!(
                                "{} · {}",
                                model_name(&example.model),
                                display::label(&example.capture_domain)
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                button(("example-play", index), "Play").on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        let player = this.playback.clone();
                                        let e = e.clone();
                                        this.playback_task(
                                            "Playing verified reference",
                                            async move {
                                                player
                                                    .play(PlayAudioInput {
                                                        recording_id: e.recording_id.to_string(),
                                                        track_id: e.track_id.to_string(),
                                                        start_ms: e.start_ms,
                                                        duration_ms: e.end_ms - e.start_ms,
                                                    })
                                                    .await?;
                                                Ok(Update::Message(
                                                    "Reference playback completed".into(),
                                                ))
                                            },
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .when(may_rebuild, |actions| {
                                actions.child(gated(
                                    ("example-rebuild", index),
                                    button(("example-rebuild", index), "Use with ReDimNet2")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let service = this.speakers.clone();
                                            let id = rebuild.clone();
                                            let profile = rebuild_profile.clone();
                                            this.task(
                                                "Rebuilding verified voice example",
                                                async move {
                                                    service.rebuild_example(&id).await?;
                                                    Ok(Update::ExamplesChanged(profile))
                                                },
                                                cx,
                                            );
                                        })),
                                    self.busy_blocker(),
                                ))
                            })
                            .child(quiet(("example-remove", index), "Remove…").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.confirm_action =
                                        Some(shell::ConfirmAction::RemoveExample {
                                            id: remove.clone(),
                                            profile: profile.clone(),
                                        });
                                    cx.notify();
                                }),
                            )),
                    )
            });
        hairlines(div(), rows)
    }
    pub(super) fn edit_person(
        &mut self,
        form: PersonForm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = match &form {
            PersonForm::Add => String::new(),
            PersonForm::Rename(id) => self
                .profiles
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.name.clone())
                .unwrap_or_default(),
        };
        self.person_form = Some(form);
        self.person_name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.person_name.focus_handle(cx).focus(window, cx);
        cx.notify();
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
                    cx.notify();
                }));
            return view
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

    fn person_form_view(&self, form: &PersonForm, cx: &mut Context<Self>) -> Div {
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
                            .on_click(cx.listener(|this, _, _, cx| this.save_person(cx))),
                    )
                    .child(quiet("cancel-person", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.person_form = None;
                            cx.notify();
                        },
                    ))),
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
        list.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .children(self.profiles.iter().enumerate().map(|(index, p)| {
                    let id = p.id.clone();
                    let row = choice(id.clone(), "", self.selected_profile.as_ref() == Some(&id))
                        .accessibility_label(p.name.clone())
                        .w_full()
                        .justify_start()
                        .child(div().min_w_0().truncate().child(p.name.clone()))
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
            .gap_1()
            .child(quiet("rename-person", "Rename").on_click(cx.listener(
                move |this, _, window, cx| {
                    this.edit_person(PersonForm::Rename(rename.clone()), window, cx);
                },
            )))
            .child(
                quiet("delete-person", "Delete…")
                    .text_color(rgb(DANGER))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_action =
                            Some(shell::ConfirmAction::DeleteProfile(delete.clone()));
                        cx.notify();
                    })),
            );
        let mut profile = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header(person.name.clone(), actions));
        if let Some(form @ PersonForm::Rename(_)) = &self.person_form {
            profile = profile.child(self.person_form_view(form, cx));
        }
        profile = profile
            .child(supporting(match self.examples.len() {
                0 => "No verified voice examples yet.".to_owned(),
                1 => "1 verified voice example".to_owned(),
                n => format!("{n} verified voice examples"),
            }))
            .child(self.verified_examples(cx));
        div()
            .flex()
            .flex_col()
            .gap_6()
            .child(profile)
            .child(self.voice_clip(&person.name, cx))
    }

    fn voice_clip(&self, name: &str, cx: &mut Context<Self>) -> Div {
        let mut card = settings_panel().child(section_header(
            "Add a voice example",
            quiet("open-example-library", "Choose recording")
                .on_click(cx.listener(|this, _, _, cx| this.navigate(Area::Library, cx))),
        ));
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
                                "{} · {}–{} s",
                                anonymous_label(&c.anonymous_speaker),
                                seconds(c.local_start_ms),
                                seconds(c.local_end_ms)
                            ),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.voice_clip_stale = false;
                                this.selected_track = Some(c.track_id.clone());
                                this.start.update(cx, |s, cx| {
                                    s.set_value(seconds(c.local_start_ms), window, cx)
                                });
                                this.end.update(cx, |s, cx| {
                                    s.set_value(seconds(c.local_end_ms), window, cx)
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
        card.child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(caption("Start (s)"))
                .child(field(&self.start).w(px(105.)))
                .child(caption("End (s)"))
                .child(field(&self.end).w(px(105.)))
                .child(
                    button("play-enrollment", "Play clip")
                        .on_click(cx.listener(|this, _, _, cx| this.play(cx))),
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

#[cfg(test)]
mod tests {
    use super::*;
    #[::core::prelude::v1::test]
    fn seconds_preserve_exact_clip_bounds() {
        for ms in [0, 1, 10, 100, 1250, 10000, 3600123, i64::MAX] {
            assert_eq!(parse_seconds(&seconds(ms)), Some(ms));
        }
        for invalid in ["", "-1", "0.1234", "1.0.0", "NaN", "9223372036854776"] {
            assert_eq!(parse_seconds(invalid), None);
        }
    }
}
