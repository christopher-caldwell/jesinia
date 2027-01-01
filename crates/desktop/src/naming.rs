//! Queue a reviewed voice choice and refresh its evidence after settlement.
use super::*;

/// Said before the person picks a name.
pub(super) const DISCLOSURE: &str = "Choosing a name saves it on this turn and, when the audio \
                                     is clear enough, teaches their voice from this turn. \
                                     Unknown teaches nothing.";

impl Workbench {
    /// One click names the turn exactly as the reader drew it.
    pub(super) fn name_turn(
        &mut self,
        turn: ReviewedTurn,
        profile_id: String,
        cx: &mut Context<Self>,
    ) {
        let recording = turn.recording_id().to_owned();
        let segment = turn.segment_id().to_owned();
        if self.requested_recording.as_deref() != Some(recording.as_str())
            || self.speaker_choice_blocker().is_some()
            || self
                .naming_eligibility_blocker(&profile_id, &segment)
                .is_some()
        {
            cx.notify();
            return;
        }
        let item = {
            let Some(detail) = self.detail.as_ref() else {
                return;
            };
            if detail.recording.id != recording
                || detail.reviewed_turn(&segment).as_ref() != Some(&turn)
            {
                self.report_failure(
                    "This turn changed after it was shown.".into(),
                    "Review the turn and choose the speaker again.",
                );
                cx.notify();
                return;
            }
            match self
                .speaker_queue
                .prepare_individual(detail, &segment, Some(&profile_id))
            {
                Ok(item) => item,
                Err(error) => {
                    self.report_failure(
                        format!("Couldn’t prepare this speaker choice. {error}"),
                        "Check the turn and try again.",
                    );
                    cx.notify();
                    return;
                }
            }
        };
        let navigation = self.navigation_generation;
        let admitted_recording = recording.clone();
        let admitted_segment = segment.clone();
        self.queue_speaker_decision_with(item, cx, move |this, result, cx| {
            if result.is_ok() {
                this.advance_review_after_choice(
                    &admitted_recording,
                    &admitted_segment,
                    navigation,
                    true,
                    cx,
                );
            }
        });
    }

    /// Counts and examples follow any change to who is on a turn.
    pub(super) fn speaker_evidence_changed(&mut self, cx: &mut Context<Self>) {
        self.rematch_candidates_stale();
        self.voice_examples_changed(cx);
        self.load_example_counts(cx);
        if self.area == Area::Speakers {
            self.load_examples(cx);
        }
    }
}
