//! The one person the user marked as themselves. A label only: nothing here
//! enrolls, recognizes or attributes a voice.
use super::*;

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
        match me {
            Ok(me) => self.me = Some(me),
            Err(error) => {
                self.me = None;
                self.last_error = Some(error);
            }
        }
    }

    pub(super) fn is_me(&self, profile_id: &str) -> bool {
        matches!(&self.me, Some(Some(me)) if me == profile_id)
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
                .child(
                    div()
                        .debug_selector(|| "person-me".into())
                        .child(pill("Me", MUTED)),
                )
                .child(
                    supporting(
                        "Me is only a label. To teach your voice, add a voice example below from a recording where you are speaking alone.",
                    )
                    .whitespace_normal(),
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
                    supporting(format!("Me is currently {}.", other.name)).whitespace_normal(),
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
