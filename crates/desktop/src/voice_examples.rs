//! A person's verified examples, grouped by the recording each clip came from.
use super::*;
use std::collections::HashMap;

/// One load of a person's examples with the recordings they name.
pub(super) struct VoiceExamples {
    pub examples: Vec<VoiceExampleSummary>,
    pub recordings: HashMap<String, Recording>,
}

/// Minutes and seconds, with hours when needed and only the fraction the value has.
fn clip_clock(ms: i64) -> String {
    let ms = ms.max(0);
    let (total, fraction) = (ms / 1000, ms % 1000);
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    let mut text = if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    };
    if fraction > 0 {
        text.push('.');
        text.push_str(format!("{fraction:03}").trim_end_matches('0'));
    }
    text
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
            self.example_plays.push(input);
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
        let mut list = div().flex().flex_col().gap_4();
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
            let rows: Vec<_> = clips
                .into_iter()
                .map(|example| {
                    let row = self.example_row(position, example, recording.is_some(), cx);
                    position += 1;
                    row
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
                    .child(caption(date))
                    .child(hairlines(div(), rows)),
            );
        }
        list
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
                    .child(label(format!(
                        "{} – {}",
                        clip_clock(example.start_ms),
                        clip_clock(example.end_ms)
                    )))
                    .child(supporting(format!(
                        "{} long · {}",
                        clip_clock(example.end_ms - example.start_ms),
                        source_name(&example.capture_domain)
                    )))
                    .child(caption(model_name(&example.model)))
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
    use super::{VoiceExampleSummary, clip_clock, grouped, source_name};

    #[::core::prelude::v1::test]
    fn clip_times_keep_only_the_precision_they_have() {
        for (ms, text) in [
            (0, "0:00"),
            (1, "0:00.001"),
            (250, "0:00.25"),
            (1_500, "0:01.5"),
            (59_999, "0:59.999"),
            (60_000, "1:00"),
            (3_599_000, "59:59"),
            (3_600_000, "1:00:00"),
            (3_723_040, "1:02:03.04"),
        ] {
            assert_eq!(clip_clock(ms), text);
        }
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
