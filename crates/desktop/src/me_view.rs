//! The one person the user marked as themselves. A label only: nothing here
//! enrolls, recognizes or attributes a voice.
use super::*;
use jesinia_domain::corrections::SpeakerOverride;

impl Workbench {
    /// Reads Me again. A read still on its way no longer applies.
    pub(super) fn load_me(&mut self, cx: &mut Context<Self>) {
        self.me_generation += 1;
        let generation = self.me_generation;
        let service = self.speakers.clone();
        self.quiet_task(
            async move {
                let me = service.me().await;
                Ok(Update::Me(
                    generation,
                    me.map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    /// A designation that could not be read is not shown or offered.
    pub(super) fn receive_me(&mut self, generation: u64, me: Result<Option<String>, String>) {
        if generation != self.me_generation {
            return;
        }
        let me = match me {
            Ok(me) => Some(me),
            Err(error) => {
                self.last_error = Some(error);
                None
            }
        };
        if me != self.me {
            self.me = me;
            // The mark can change how a transcript row wraps.
            self.reset_reader_rows(false);
            self.reset_paragraph_rows(false);
        }
    }

    pub(super) fn is_me(&self, profile_id: &str) -> bool {
        matches!(&self.me, Some(Some(me)) if me == profile_id)
    }

    /// Whether this person's name needs the Me mark beside it. A name that is
    /// already "Me" says so itself.
    pub(super) fn marks_me(&self, profile_id: &str, name: &str) -> bool {
        self.is_me(profile_id) && !name.trim().eq_ignore_ascii_case("me")
    }

    /// The name for use inside a sentence.
    pub(super) fn named_with_me(&self, profile_id: &str, name: &str) -> String {
        if self.marks_me(profile_id, name) {
            format!("{name} (Me)")
        } else {
            name.into()
        }
    }

    /// Whether a transcript row's confirmed speaker needs the mark. Suggested,
    /// imported and anonymous names never do.
    pub(super) fn row_marks_me(&self, detail: &reader::Document, index: usize) -> bool {
        matches!(
            &detail.row_corrections[index].speaker,
            Some(SpeakerOverride::Profile(id))
                if self
                    .profiles
                    .iter()
                    .any(|person| person.id == *id && self.marks_me(id, &person.name))
        )
    }

    fn change_me(&mut self, profile_id: String, mark: bool, cx: &mut Context<Self>) {
        let service = self.speakers.clone();
        self.task(
            "Saving Me",
            async move {
                if mark {
                    service.mark_me(&profile_id).await?;
                } else {
                    service.clear_me(&profile_id).await?;
                }
                Ok(Update::MeChanged)
            },
            cx,
        );
    }

    /// The Me controls for the person on screen.
    pub(super) fn me_panel(&self, person: &SpeakerProfile, cx: &mut Context<Self>) -> Div {
        let panel = div().flex().flex_col().items_start().gap_1();
        let Some(me) = &self.me else { return panel };
        let id = person.id.clone();
        if self.is_me(&person.id) {
            return panel
                .when(self.marks_me(&person.id, &person.name), |panel| {
                    panel.child(me_mark("person-me".into()))
                })
                .child(
                    supporting(me_note(self.person_has_examples(&person.id)))
                        .whitespace_normal()
                        .debug_selector(|| "me-note".into()),
                )
                .child(gated(
                    "clear-me",
                    quiet("clear-me", "Remove Me label").on_click(
                        cx.listener(move |this, _, _, cx| this.change_me(id.clone(), false, cx)),
                    ),
                    self.busy_blocker(),
                ));
        }
        let current = me
            .as_ref()
            .and_then(|me| self.profiles.iter().find(|other| other.id == *me));
        panel
            .when_some(current, |panel, other| {
                panel.child(
                    supporting(format!("{} is marked as you.", other.name)).whitespace_normal(),
                )
            })
            .child(gated(
                "this-is-me",
                quiet(
                    "this-is-me",
                    if current.is_some() {
                        "This is me instead"
                    } else {
                        "This is me"
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| this.change_me(id.clone(), true, cx))),
                self.busy_blocker(),
            ))
    }
}

/// What marking someone as Me means for their existing voice evidence.
pub(super) fn me_note(has_examples: bool) -> &'static str {
    if has_examples {
        "Me is only a label. Saved voice examples are unchanged."
    } else {
        "Me is only a label. To teach your voice, add a voice example from a recording where you are speaking alone."
    }
}

/// The compact mark shown beside the designated person's name.
pub(super) fn me_mark(selector: String) -> Div {
    div()
        .flex_shrink_0()
        .debug_selector(move || selector)
        .child(pill("Me", MUTED))
}

/// What assistive technology hears for a name and its mark.
pub(super) fn spoken_name(name: &str, me: bool) -> String {
    if me {
        format!("{name}, marked as Me")
    } else {
        name.into()
    }
}
