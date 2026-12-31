//! A person's verified examples, grouped by the recording each clip came from.
use super::*;
use std::collections::HashMap;

/// One load of a person's examples with the recordings they name.
pub(super) struct VoiceExamples {
    pub examples: Vec<VoiceExampleSummary>,
    pub recordings: HashMap<String, Recording>,
    pub evidence: HashMap<String, VoiceEvidence>,
}

fn source_name(capture_domain: &str) -> String {
    match capture_domain {
        "playback" => "Playback mix".into(),
        "file" => "Audio file".into(),
        other => display::label(other),
    }
}

/// Newest recording first, unknown recordings last, clips in time order.
fn grouped<'a>(
    examples: &'a [VoiceExampleSummary],
    recordings: &HashMap<String, Recording>,
) -> Vec<(&'a str, Vec<&'a VoiceExampleSummary>)> {
    let mut sorted: Vec<_> = examples.iter().collect();
    let created = |id: &str| recordings.get(id).map(|r| r.created_at.as_str());
    sorted.sort_by(|a, b| {
        created(&b.recording_id)
            .cmp(&created(&a.recording_id))
            .then_with(|| a.recording_id.cmp(&b.recording_id))
            .then_with(|| (a.start_ms, &a.track_id, &a.id).cmp(&(b.start_ms, &b.track_id, &b.id)))
    });
    let mut groups: Vec<(&str, Vec<_>)> = Vec::new();
    for example in sorted {
        match groups.last_mut() {
            Some((id, clips)) if *id == example.recording_id => clips.push(example),
            _ => groups.push((&example.recording_id, vec![example])),
        }
    }
    groups
}

impl Workbench {
    fn play_example(&mut self, example: &VoiceExampleSummary, cx: &mut Context<Self>) {
        let input = PlayAudioInput {
            recording_id: example.recording_id.clone(),
            track_id: example.track_id.clone(),
            start_ms: example.start_ms,
            duration_ms: example.end_ms - example.start_ms,
        };
        // Tests record the request so none of them can reach the audio device.
        #[cfg(test)]
        {
            self.test_plays.push(input);
            cx.notify();
        }
        #[cfg(not(test))]
        {
            let player = self.playback.clone();
            self.playback_task(
                "Playing verified reference",
                async move {
                    player.play(input).await?;
                    Ok(Update::Message("Reference playback completed".into()))
                },
                cx,
            );
        }
    }

    pub(super) fn verified_examples(&self, cx: &mut Context<Self>) -> Div {
        let mut position = 0;
        let mut list = div().flex().flex_col().gap_3();
        // A single clip has nothing to fold away.
        let open_by_default = self.examples.len() == 1;
        for (group, (recording_id, clips)) in grouped(&self.examples, &self.example_recordings)
            .into_iter()
            .enumerate()
        {
            let recording = self.example_recordings.get(recording_id);
            let (title, date) = match recording {
                Some(recording) => (
                    display::title(recording),
                    display::when(&recording.created_at),
                ),
                None => (
                    "Recording unavailable".into(),
                    "Its title and date can’t be found.".into(),
                ),
            };
            let open = self
                .example_groups
                .get(recording_id)
                .copied()
                .unwrap_or(open_by_default);
            let count = match clips.len() {
                1 => "1 clip".to_owned(),
                n => format!("{n} clips"),
            };
            let verb = if open { "Hide" } else { "Show" };
            let group_id = recording_id.to_owned();
            let toggle = quiet(
                SharedString::from(format!("example-toggle-{group}")),
                format!("{verb} {count}"),
            )
            .accessibility_label(format!("{verb} {count} from {title}, {date}"))
            .text_color(rgb(ACCENT))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.example_groups.insert(group_id.clone(), !open);
                cx.notify();
            }));
            // Positions count hidden clips too, so a clip keeps its number.
            let first = position;
            position += clips.len();
            let rows: Vec<_> = clips
                .into_iter()
                .enumerate()
                .filter(|_| open)
                .map(|(offset, example)| {
                    self.example_row(first + offset, example, recording.is_some(), cx)
                })
                .collect();
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .debug_selector(move || format!("example-group-{group}"))
                            .min_w_0()
                            .whitespace_normal()
                            .child(label(title)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(caption(date))
                            .child(
                                div()
                                    .debug_selector(move || format!("example-toggle-{group}"))
                                    .child(toggle),
                            ),
                    )
                    .when(open, |column| column.child(hairlines(div(), rows))),
            );
        }
        if self.examples.is_empty() {
            return list;
        }
        let shown = self.show_example_details;
        list.child(
            div()
                .self_start()
                .debug_selector(|| "example-details".into())
                .child(
                    quiet(
                        "example-details",
                        if shown {
                            "Hide technical details"
                        } else {
                            "Show technical details"
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_example_details = !shown;
                        cx.notify();
                    })),
                ),
        )
    }

    fn example_row(
        &self,
        index: usize,
        example: &VoiceExampleSummary,
        found: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let play = example.clone();
        let show = example.clone();
        let show_id = SharedString::from(format!("example-show-{index}"));
        let note = self
            .example_jump_note
            .as_ref()
            .filter(|(id, _)| *id == example.id)
            .map(|(_, note)| note.clone());
        let remove = example.id.clone();
        let profile = example.profile_id.clone();
        let rebuild = example.id.clone();
        let rebuild_profile = profile.clone();
        let may_rebuild =
            self.using_redimnet() && example.model != jesinia_application::speakers::REDIMNET2_B2;
        let missing = (!found).then_some(Blocker::ExampleRecordingMissing);
        let play_id = SharedString::from(format!("example-play-{index}"));
        let rebuild_id = SharedString::from(format!("example-rebuild-{index}"));
        let remove_id = SharedString::from(format!("example-remove-{index}"));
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
                    .child(label(clock::range(example.start_ms, example.end_ms)))
                    .child(supporting(format!(
                        "{} long · {}",
                        clock::format(example.end_ms - example.start_ms),
                        source_name(&example.capture_domain)
                    )))
                    .when(self.show_example_details, |column| {
                        column.child(
                            caption(format!(
                                "{} · verified {}",
                                model_name(&example.model),
                                display::when(&example.verified_at)
                            ))
                            .debug_selector(move || format!("example-technical-{index}"))
                            .whitespace_normal(),
                        )
                    })
                    .when_some(note, |column, note| {
                        column.child(
                            supporting(note)
                                .debug_selector(move || format!("example-note-{index}"))
                                .whitespace_normal(),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(gated(
                        play_id.clone(),
                        button(play_id, "Play").on_click(
                            cx.listener(move |this, _, _, cx| this.play_example(&play, cx)),
                        ),
                        missing,
                    ))
                    .child(gated(
                        show_id.clone(),
                        quiet(show_id, "Show in transcript").on_click(cx.listener(
                            move |this, _, _, cx| this.show_example_in_transcript(show.clone(), cx),
                        )),
                        missing,
                    ))
                    .when(may_rebuild, |actions| {
                        actions.child(gated(
                            rebuild_id.clone(),
                            quiet(rebuild_id, "Use with ReDimNet2").on_click(cx.listener(
                                move |this, _, _, cx| {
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
                                },
                            )),
                            missing.or_else(|| self.busy_blocker()),
                        ))
                    })
                    .child(
                        div()
                            .debug_selector({
                                let id = remove_id.clone();
                                move || id.to_string()
                            })
                            .child(quiet(remove_id, "Remove…").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.confirm_action =
                                        Some(shell::ConfirmAction::RemoveExample {
                                            id: remove.clone(),
                                            profile: profile.clone(),
                                        });
                                    cx.notify();
                                },
                            ))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{VoiceExampleSummary, grouped, source_name};

    #[::core::prelude::v1::test]
    fn sources_are_named_like_tracks() {
        assert_eq!(source_name("system"), "System audio");
        assert_eq!(source_name("microphone"), "Microphone");
        assert_eq!(source_name("playback"), "Playback mix");
    }

    #[::core::prelude::v1::test]
    fn clips_group_by_recording_id_in_time_order() {
        let clip = |id: &str, recording: &str, start| VoiceExampleSummary {
            id: id.into(),
            profile_id: "person".into(),
            recording_id: recording.into(),
            track_id: "track".into(),
            start_ms: start,
            end_ms: start + 1,
            model: "synthetic".into(),
            revision: "1".into(),
            capture_domain: "microphone".into(),
            verified_at: "2026-01-01".into(),
            vector_dimensions: 2,
        };
        let examples = [
            clip("late", "one", 90),
            clip("other", "two", 0),
            clip("early", "one", 10),
        ];
        let groups: Vec<_> = grouped(&examples, &Default::default())
            .into_iter()
            .map(|(id, clips)| (id, clips.iter().map(|c| c.id.as_str()).collect::<Vec<_>>()))
            .collect();
        assert_eq!(
            groups,
            [("one", vec!["early", "late"]), ("two", vec!["other"])]
        );
    }
}
