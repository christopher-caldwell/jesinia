use super::*;
use gpui_base::Tabs;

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
    fn save_voice_example(&mut self, cx: &mut Context<Self>) {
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
                service.enroll(input).await?;
                let examples = service.examples(Some(&profile_id)).await?;
                Ok(Update::Examples(profile_id, examples))
            },
            cx,
        );
    }

    fn verified_examples(&self, cx: &mut Context<Self>) -> Div {
        let mut content = div().flex().flex_col().gap_2();
        for (index, example) in self.examples.iter().enumerate() {
            let e = example.clone();
            let remove = example.id.clone();
            let profile = example.profile_id.clone();
            let rebuild = example.id.clone();
            let rebuild_profile = profile.clone();
            let may_rebuild = self.using_redimnet()
                && example.model != parakeet_application::speakers::REDIMNET2_B2;
            content = content.child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .pt_3()
                    .gap_2()
                    .child(format!(
                        "{} · {} · {:.1}–{:.1}s",
                        model_name(&example.model),
                        display::label(&example.capture_domain),
                        example.start_ms as f64 / 1000.,
                        example.end_ms as f64 / 1000.
                    ))
                    .child(
                        button(("example-play", index), "Play")
                            .self_start()
                            .on_click(cx.listener(move |this, _, _, cx| {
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
                                        Ok(Update::Message("Reference playback completed".into()))
                                    },
                                    cx,
                                );
                            })),
                    )
                    .when(may_rebuild, |actions| {
                        actions.child(
                            button(("example-rebuild", index), "Use with ReDimNet2")
                                .disabled(self.busy())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let service = this.speakers.clone();
                                    let id = rebuild.clone();
                                    let profile = rebuild_profile.clone();
                                    this.task("Rebuilding verified voice example", async move {
                                        service.rebuild_example(&id).await?;
                                        Ok(Update::Examples(profile.clone(), service.examples(Some(&profile)).await?))
                                    }, cx);
                                })),
                        )
                    })
                    .child(
                        button(("example-remove", index), "Remove…")
                            .self_start()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_action = Some(shell::ConfirmAction::RemoveExample {
                                    id: remove.clone(),
                                    profile: profile.clone(),
                                });
                                cx.notify();
                            })),
                    ),
            );
        }

        content
    }
    fn edit_person(&mut self, form: PersonForm, window: &mut Window, cx: &mut Context<Self>) {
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

    fn save_person(&mut self, cx: &mut Context<Self>) {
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
                let id = match form {
                    PersonForm::Add => service.create(&name).await?.id,
                    PersonForm::Rename(id) => {
                        service
                            .rename(RenameSpeakerInput {
                                id: id.clone(),
                                name,
                            })
                            .await?;
                        id
                    }
                };
                Ok(Update::PersonSaved(id, service.profiles().await?))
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
        let mut view = div()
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
        let mut people = content_surface().flex().flex_col().p_4().gap_3();
        let title = if self.profiles.is_empty() {
            "Add your first speaker"
        } else {
            "People"
        };
        let mut actions = div().flex().items_center().gap_2().child(
            quiet("refresh-people", "Refresh")
                .on_click(cx.listener(|this, _, _, cx| this.refresh_profiles(cx))),
        );
        if self.person_form.is_none() {
            actions = actions.child(primary("add-person", "Add person").on_click(cx.listener(
                |this, _, window, cx| {
                    this.edit_person(PersonForm::Add, window, cx);
                },
            )));
        }
        people = people.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(section_heading(title))
                .child(actions),
        );
        if self.profiles.is_empty() {
            people = people.child(caption(
                "Give a speaker a name to label transcripts. You can add voice examples later.",
            ));
        } else {
            people = people.child(div().flex().flex_wrap().gap_2().children(
                self.profiles.iter().map(|p| {
                    let id = p.id.clone();
                    choice(
                        id.clone(),
                        p.name.clone(),
                        self.selected_profile.as_ref() == Some(&id),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.person_form = None;
                        this.selected_profile = Some(id.clone());
                        this.examples.clear();
                        this.load_examples(id.clone(), cx);
                        cx.notify();
                    }))
                }),
            ));
        }
        if let Some(form) = &self.person_form {
            let label = match form {
                PersonForm::Add => "Create person",
                PersonForm::Rename(_) => "Save name",
            };
            people = people.child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(field(&self.person_name).flex_1())
                    .child(
                        primary("save-person", label)
                            .on_click(cx.listener(|this, _, _, cx| this.save_person(cx))),
                    )
                    .child(quiet("cancel-person", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.person_form = None;
                            cx.notify();
                        },
                    ))),
            );
        }
        view = view.child(people);
        let Some(person) = self
            .profiles
            .iter()
            .find(|p| Some(&p.id) == self.selected_profile.as_ref())
        else {
            if !self.profiles.is_empty() {
                view = view.child(caption("Select a person to review or add voice examples."));
            }
            return view;
        };
        let rename = person.id.clone();
        let delete = person.id.clone();
        let mut profile = content_surface().p_4().flex().flex_col().gap_3().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(section_heading(person.name.clone()).flex_1())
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
                ),
        );
        profile = profile
            .child(caption(match self.examples.len() {
                0 => "No verified voice examples yet.".to_owned(),
                1 => "1 verified voice example".to_owned(),
                n => format!("{n} verified voice examples"),
            }))
            .child(self.verified_examples(cx));
        view.child(profile).child(self.voice_clip(&person.name, cx))
    }

    fn voice_clip(&self, name: &str, cx: &mut Context<Self>) -> Div {
        let mut card = content_surface().flex().flex_col().p_4().gap_3().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(section_heading("Add a voice example"))
                .child(
                    quiet("open-example-library", "Choose recording")
                        .on_click(cx.listener(|this, _, _, cx| this.navigate(Area::Library, cx))),
                ),
        );
        let Some(detail) = &self.detail else {
            return card.child(caption(
                "Open a recording in the library, then return here to choose a clip.",
            ));
        };
        let Some(track) = detail
            .tracks
            .iter()
            .find(|t| Some(&t.id) == self.selected_track.as_ref() && t.available)
        else {
            return card.child(caption(
                "Choose a recording with an available audio source.",
            ));
        };
        card = card.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(display::title(&detail.recording))
                .child(pill(library::track_name(&track.kind), MUTED)),
        );
        if !self.candidates.is_empty() {
            card = card
                .child(caption("Choose a suggested clip or enter your own times."))
                .child(div().flex().flex_wrap().gap_2().children(
                    self.candidates.iter().enumerate().map(|(index, c)| {
                        let c = c.clone();
                        button(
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
                                this.selected_track = Some(c.track_id.clone());
                                this.start.update(cx, |s, cx| {
                                    s.set_value(seconds(c.local_start_ms), window, cx)
                                });
                                this.end.update(cx, |s, cx| {
                                    s.set_value(seconds(c.local_end_ms), window, cx)
                                });
                                cx.notify();
                            },
                        ))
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
        .child(caption(format!(
            "Listen first. Only save a clip if you hear {} speaking alone.",
            name
        )))
        .child(
            primary("enroll", "I verified this voice · Save example")
                .self_start()
                .disabled(self.busy())
                .on_click(cx.listener(|this, _, _, cx| this.save_voice_example(cx))),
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
