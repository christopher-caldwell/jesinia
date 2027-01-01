//! Inline playback of one transcript segment from its original source.
//!
//! The reusable control is shared by segment editing now and speaker review
//! later. Playback always resolves the exact source-local interval through the
//! application playback service, so existing source offsets, leases,
//! cancellation and end-of-clip stopping apply.
use super::*;
use crate::speaker_review::ReviewControl;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SegmentPlayback {
    recording: String,
    segment: String,
    completed: bool,
}

impl SegmentPlayback {
    pub(super) fn new(recording: String, segment: String) -> Self {
        Self {
            recording,
            segment,
            completed: false,
        }
    }

    fn matches(&self, recording: &str, segment: &str) -> bool {
        self.recording == recording && self.segment == segment
    }

    pub(super) fn completed(&self) -> bool {
        self.completed
    }

    fn complete(&mut self, recording: &str, segment: &str) {
        if self.matches(recording, segment) {
            self.completed = true;
        }
    }
}

impl Workbench {
    pub(super) fn segment_playback_label(&self, recording: &str, segment: &str) -> &'static str {
        match self
            .segment_playback
            .as_ref()
            .filter(|state| state.matches(recording, segment))
        {
            Some(state) if state.completed() => "Replay",
            Some(_) if self.playback_abort.is_some() => "Stop",
            _ => "Play",
        }
    }

    /// The segment being heard on its own, if one is. Conversation and other
    /// playback don't count.
    pub(super) fn playing_segment(&self) -> Option<&str> {
        self.segment_playback
            .as_ref()
            .filter(|state| !state.completed() && self.playback_abort.is_some())
            .map(|state| state.segment.as_str())
    }

    /// One inline Play / Replay / Stop action for a segment's original source.
    /// Callers choose the element id so editing and later review can keep
    /// distinct testable controls while sharing exact availability and state.
    pub(super) fn segment_playback_control(
        &self,
        detail: &reader::Document,
        segment: &TranscriptSegment,
        id: String,
        tracked: Option<&ReviewControl>,
        focus: Option<&FocusHandle>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let recording = detail.recording.id.clone();
        let segment_id = segment.id.clone();
        let label = self.segment_playback_label(&recording, &segment_id);
        let playing = label == "Stop";
        let blocker = if playing {
            None
        } else {
            Self::segment_playback_blocker(detail, segment)
        };
        let accessibility_label = match label {
            "Stop" => "Stop playing segment",
            "Replay" => "Replay segment from its original source",
            _ => "Play segment from its original source",
        };
        let play_recording = recording.clone();
        let play_segment = segment_id;
        let action = button(id.clone(), label)
            .accessibility_label(accessibility_label)
            .when_some(focus, |button, focus| button.track_focus(focus))
            .on_click(cx.listener(move |this, _, _, cx| {
                if playing {
                    this.stop_playback(cx);
                } else {
                    this.play_segment_from_source(play_recording.clone(), play_segment.clone(), cx);
                }
            }));
        let action = match tracked {
            Some(tracked) => Self::tracked_review_control(tracked, action),
            None => action,
        };
        gated(id, action, blocker)
    }

    fn play_segment_from_source(
        &mut self,
        recording: String,
        segment: String,
        cx: &mut Context<Self>,
    ) {
        if self.update_installing {
            return;
        }
        self.stop_playback(cx);
        self.segment_playback = Some(SegmentPlayback::new(recording.clone(), segment.clone()));
        let service = self.playback.clone();
        let request = PlaySegmentInput {
            recording_id: recording.clone(),
            segment_id: segment.clone(),
        };
        let played_recording = recording;
        let played_segment = segment;
        let label = "Playing segment from original source";
        self.playback_label = label.into();
        let future = async move {
            service.play_segment(request).await?;
            Ok::<Update, anyhow::Error>(Update::SegmentPlayed(played_recording, played_segment))
        };
        self.launch(label, Box::pin(future), WorkKind::Playback, cx);
    }

    pub(super) fn finish_segment_playback(&mut self, recording: &str, segment: &str) {
        if let Some(playback) = &mut self.segment_playback {
            playback.complete(recording, segment);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SegmentPlayback;

    #[test]
    fn completion_only_applies_to_the_same_segment_and_stays_replayable() {
        let mut playback = SegmentPlayback::new("r".into(), "s".into());
        assert!(!playback.completed());
        playback.complete("other", "s");
        assert!(!playback.completed());
        playback.complete("r", "other");
        assert!(!playback.completed());
        playback.complete("r", "s");
        assert!(playback.completed());
        playback.complete("r", "s");
        assert!(playback.completed());
    }
}
