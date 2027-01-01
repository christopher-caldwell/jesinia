use super::*;
use gpui_base::{Slider, SliderIndicator, SliderThumb, SliderTrack};
use jesinia_application::playback::{
    ConversationStart, PlayConversationInput, PlaybackClock, PlaybackMode, PlaybackProgress,
};

pub(super) struct View {
    pub(super) seek: Entity<SliderState>,
    pub(super) running: bool,
    scrubbing: bool,
    finished: bool,
    follow: bool,
    pub(super) active_row: Option<usize>,
    pub(super) progress: PlaybackProgress,
}

impl View {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            seek: cx.new(|_| SliderState::new().max(1000.)),
            running: false,
            scrubbing: false,
            finished: false,
            follow: true,
            active_row: None,
            progress: PlaybackProgress::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn following(&self) -> bool {
        self.follow
    }

    pub(super) fn reset_selection(&mut self) {
        self.progress = PlaybackProgress::default();
        self.follow = true;
        self.finished = false;
        self.stop();
    }

    pub(super) fn stop(&mut self) {
        self.running = false;
        self.active_row = None;
        self.scrubbing = false;
    }
}

impl Workbench {
    pub(super) fn subscribe_conversation(&mut self, cx: &mut Context<Self>) {
        cx.subscribe(&self.conversation.seek, |this, _, event, cx| {
            this.conversation.scrubbing = matches!(event, SliderEvent::Change(_));
            this.conversation.finished = false;
            if matches!(event, SliderEvent::Release(_)) && this.conversation.running {
                this.play_recording(cx);
            }
            cx.notify();
        })
        .detach();
        for list in [
            &self.reader_list,
            &self.paragraph_list,
            &self.speaker_review.list,
        ] {
            let owner = cx.entity().downgrade();
            list.set_scroll_handler(move |_, _, cx| {
                let _ = owner.update(cx, |this, cx| this.suspend_playback_follow(cx));
            });
        }
    }

    pub(super) fn suspend_playback_follow(&mut self, cx: &mut Context<Self>) {
        if self.conversation.running && self.conversation.follow {
            self.conversation.follow = false;
            cx.notify();
        }
    }

    pub(super) fn play_recording(&mut self, cx: &mut Context<Self>) {
        let duration = self.conversation_duration();
        let fraction = if self.conversation.finished {
            0.
        } else {
            f64::from(self.conversation.seek.read(cx).value().end()) / 1000.
        };
        let start = (duration.saturating_sub(1).max(0) as f64 * fraction).round() as i64;
        self.play_conversation_at(ConversationStart::Time(start), cx);
    }

    pub(super) fn play_conversation_at(
        &mut self,
        position: ConversationStart,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self
            .requested_recording
            .clone()
            .filter(|_| self.detail.is_some())
        else {
            return;
        };
        let service = self.playback.clone();
        let (progress, mut receive) = tokio::sync::watch::channel(PlaybackProgress::default());
        let request = PlayConversationInput {
            recording_id: id.clone(),
            position,
            duration_ms: None,
        };
        self.playback_task(
            "Playing conversation",
            async move {
                let played = service.play_conversation(request, Some(progress)).await?;
                Ok(Update::ConversationFinished(
                    played
                        .plan
                        .progress_at(played.start_ms + played.played_duration_ms),
                ))
            },
            cx,
        );
        if self.playback_abort.is_none() {
            return;
        }
        self.conversation.running = true;
        self.conversation.finished = false;
        let generation = self.playback_generation;
        cx.spawn(async move |view, cx| {
            while receive.changed().await.is_ok() {
                let progress = *receive.borrow_and_update();
                let result = view.update(cx, |this, cx| {
                    if this.playback_generation != generation
                        || this.requested_recording.as_ref() != Some(&id)
                        || !this.conversation.running
                    {
                        return false;
                    }
                    this.conversation_progress(progress, cx);
                    true
                });
                if !matches!(result, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn conversation_finished(
        &mut self,
        progress: PlaybackProgress,
        cx: &mut Context<Self>,
    ) {
        self.conversation_progress(progress, cx);
        self.conversation.finished = true;
        self.status = "Playback finished".into();
    }

    fn conversation_progress(&mut self, progress: PlaybackProgress, cx: &mut Context<Self>) {
        self.conversation.progress = progress;
        let active =
            if self.conversation.running && progress.clock == Some(PlaybackClock::Recording) {
                self.detail
                    .as_ref()
                    .and_then(|detail| detail.row_playing_at(progress.position_ms))
            } else {
                None
            };
        if self.conversation.active_row != active {
            self.conversation.active_row = active;
            self.reveal_playing_row();
        }
        if !self.conversation.scrubbing && progress.duration_ms > 0 {
            let position =
                (progress.position_ms as f64 / progress.duration_ms as f64 * 1000.) as f32;
            let seek = self.conversation.seek.clone();
            let _ = cx.update_window(self.main_window, |_, window, cx| {
                seek.update(cx, |seek, cx| seek.set_value(position, window, cx));
            });
        }
        cx.notify();
    }

    pub(super) fn reveal_playing_row(&mut self) {
        if !self.conversation.follow
            || !self.reader_visible()
            || self.recording_tab != library::RecordingTab::Transcript
            || (!self.showing_reading() && self.editing_segment.is_some())
            || self.transcript_review.retained.is_open()
        {
            return;
        }
        let Some(index) = self.conversation.active_row else {
            return;
        };
        if self.showing_reading() {
            self.reveal_playing_paragraph(index);
            return;
        }
        if self.showing_review() {
            if let Ok(found) = self.speaker_review.rows.binary_search(&index) {
                self.show_review_row(found);
            }
            return;
        }
        let Ok(found) = self.reader_matches.binary_search(&index) else {
            return;
        };
        self.show_reader_row(found);
    }

    pub(super) fn conversation_duration(&self) -> i64 {
        if self.conversation.progress.duration_ms > 0 {
            return self.conversation.progress.duration_ms;
        }
        let Some(detail) = &self.detail else { return 0 };
        detail
            .tracks
            .iter()
            .filter(|track| track.available)
            .filter_map(|track| {
                track
                    .duration_ms?
                    .checked_add(track.meeting_offset_ms().unwrap_or(0))
            })
            .max()
            .unwrap_or(0)
    }

    pub(super) fn conversation_bar(&self, cx: &mut Context<Self>) -> Div {
        let running = self.conversation.running;
        let progress = self.conversation.progress;
        let state = &self.conversation.seek;
        let position = (state.read(cx).value().end() / 1000.).clamp(0., 1.);
        let duration = self.conversation_duration();
        let shown = if running {
            progress.position_ms
        } else {
            (duration as f64 * f64::from(position)).round() as i64
        };
        let mode = match (progress.mode, progress.clock) {
            (Some(PlaybackMode::SavedMix), _) => "Saved mix",
            (Some(PlaybackMode::AlignedSources), _) => "Aligned sources",
            (_, Some(PlaybackClock::SourceLocal)) => "One source · local time",
            (Some(PlaybackMode::SingleSource), _) => "One source",
            _ => "",
        };
        // Stopping is always possible.
        let blocker = self
            .detail
            .as_ref()
            .filter(|_| !running)
            .and_then(Self::conversation_blocker);
        let play_label = if running {
            "Pause conversation"
        } else {
            "Play conversation"
        };
        let play_glyph = if running { "pause" } else { "play" };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(gated(
                "play-conversation",
                quiet("play-conversation", "")
                    .accessibility_label(play_label)
                    .tooltip(text_tooltip(play_label))
                    .size(px(28.))
                    .px_0()
                    .py_0()
                    .justify_center()
                    .items_center()
                    .child(icon(play_glyph).size(px(15.)).text_color(rgb(TEXT)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if running {
                            this.stop_playback(cx);
                        } else {
                            this.play_recording(cx);
                        }
                    })),
                blocker,
            ))
            // Without readable audio there is nothing to seek.
            .when(duration > 0 && blocker.is_none(), |bar| {
                bar.child(
                    div()
                        .debug_selector(|| "conversation-scrubber".into())
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(PANEL))
                        .child(caption(library::time_label(Some(shown))))
                        .child(
                            div()
                                .debug_selector(|| "conversation-seek".into())
                                .flex_1()
                                .min_w(px(36.))
                                .child(
                                    Slider::new(state)
                                        .accessibility_label("Seek conversation")
                                        .w_full()
                                        .child(
                                            SliderTrack::new(state).h(px(20.)).px_2().child(
                                                SliderIndicator::new(state)
                                                    .relative()
                                                    .size_full()
                                                    .child(
                                                        div()
                                                            .absolute()
                                                            .top(px(8.))
                                                            .h(px(4.))
                                                            .w_full()
                                                            .rounded_full()
                                                            .bg(rgb(BORDER)),
                                                    )
                                                    .child(
                                                        SliderThumb::new(state)
                                                            .absolute()
                                                            .top(px(5.))
                                                            .left(relative(position))
                                                            .ml(px(-5.))
                                                            .size(px(10.))
                                                            .rounded_full()
                                                            .bg(rgb(ACCENT)),
                                                    ),
                                            ),
                                        ),
                                ),
                        )
                        .child(caption(library::time_label(Some(duration)))),
                )
            })
            .when(!mode.is_empty(), |bar| {
                bar.child(
                    caption(if progress.incomplete_sources {
                        format!("{mode} · some sources unavailable")
                    } else {
                        mode.into()
                    })
                    .id("conversation-mode")
                    .truncate()
                    .max_w(px(125.))
                    .tooltip(text_tooltip(if progress.incomplete_sources {
                        "Some sources are missing, changed, or have no reliable alignment."
                    } else {
                        mode
                    })),
                )
            })
    }

    pub(super) fn follow_control(&self, cx: &mut Context<Self>) -> Option<Div> {
        (self.conversation.running
            && self.conversation.progress.clock == Some(PlaybackClock::Recording))
        .then(|| {
            let follow = self.conversation.follow;
            div().debug_selector(|| "playback-follow".into()).child(
                quiet(
                    "playback-follow",
                    if follow {
                        "Pause follow"
                    } else {
                        "Follow playback"
                    },
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.conversation.follow = !follow;
                    this.reveal_playing_row();
                    cx.notify();
                })),
            )
        })
    }
}
