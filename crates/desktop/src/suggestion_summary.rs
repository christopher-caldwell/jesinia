//! What opted-in voice matching found for the open meeting, on its transcript,
//! with the way to review it. Reading it decides and changes nothing.
use super::*;
use jesinia_application::speakers::{SpeakerSuggestion, SpeakerSuggestionReview};
use jesinia_domain::recognition::IdentityDecision;

#[derive(Default)]
pub(super) struct View {
    /// The reader revision last read for.
    read_revision: Option<u64>,
    recording: Option<String>,
    reviews: Vec<SpeakerSuggestionReview>,
    people: Vec<SpeakerProfile>,
    error: Option<String>,
}

pub(super) type Summary = (Vec<SpeakerSuggestionReview>, Vec<SpeakerProfile>);

/// Why pinned rules named nobody, as far as the saved decision shows.
pub(super) fn no_name_reason(
    decision: &IdentityDecision,
    minimum_score: f64,
    minimum_margin: f64,
    minimum_recordings: usize,
) -> String {
    match decision.reason.as_str() {
        "unknown_no_compatible_references" => "No verified voice from another recording can be compared with this one. It needs the same kind of audio and the same voice model.".into(),
        "unknown_single_candidate_without_floor" => "Only one person has enough verified recordings, and no one-person minimum is set.".into(),
        "unknown_single_candidate_below_floor_or_evidence" => "Only one person has enough verified recordings, and the similarity is below the one-person minimum.".into(),
        "unknown_tied_candidates" => "Two people match equally.".into(),
        _ => match decision.candidates.as_slice() {
            [best, ..] if best.examples < minimum_recordings => format!(
                "The closest person doesn’t have enough verified recordings. {minimum_recordings} are needed."
            ),
            [best, second, ..] if best.score - second.score < minimum_margin => {
                "The two closest people are too near each other.".into()
            }
            [best, ..] if best.score < minimum_score => {
                "Nobody reaches the minimum similarity.".into()
            }
            _ => "The evidence isn’t clear enough.".into(),
        },
    }
}

/// People and the recordings behind them, for a pinned comparison.
pub(super) fn recordings_of_evidence(count: usize) -> String {
    let noun = if count == 1 {
        "recording"
    } else {
        "recordings"
    };
    format!("verified clips from {count} {noun}")
}

pub(super) fn person_name<'a>(people: &'a [SpeakerProfile], id: &str) -> &'a str {
    people
        .iter()
        .find(|person| person.id == id)
        .map_or("Deleted profile", |person| person.name.as_str())
}

pub(super) fn reason_for(suggestion: &SpeakerSuggestion) -> Option<String> {
    let recognition = suggestion.recognition.as_ref()?;
    suggestion.decision.suggested_profile.is_none().then(|| {
        no_name_reason(
            &suggestion.decision,
            recognition.policy.minimum_score,
            recognition.policy.minimum_margin,
            recognition.policy.minimum_examples,
        )
    })
}

impl Workbench {
    /// Reads again whenever the reader received new detail.
    pub(super) fn watch_suggestion_summary(&mut self, cx: &mut Context<Self>) {
        cx.observe_self(|this, cx| {
            let revision = this.meeting_work.reader_revision;
            if this.detail.is_some() && this.suggestion_summary.read_revision != Some(revision) {
                this.suggestion_summary.read_revision = Some(revision);
                this.read_suggestion_summary(cx);
            }
        })
        .detach();
    }

    /// Names may have changed while the reader was away.
    pub(super) fn suggestion_summary_outdated(&mut self) {
        self.suggestion_summary.read_revision = None;
    }

    fn read_suggestion_summary(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else { return };
        let recording = detail.recording.id.clone();
        if self.suggestion_summary.recording.as_ref() != Some(&recording) {
            self.suggestion_summary.reviews.clear();
            self.suggestion_summary.error = None;
        }
        self.suggestion_summary.recording = Some(recording.clone());
        let ids: Vec<String> = match &detail.analysis {
            Ok(Some(plan)) if plan.recognition.is_some() => {
                plan.suggestions.values().cloned().collect()
            }
            _ => vec![],
        };
        if ids.is_empty() {
            self.suggestion_summary.reviews.clear();
            return;
        }
        let service = self.speakers.clone();
        let revision = self.meeting_work.reader_revision;
        self.quiet_task(
            async move {
                let read = async {
                    let mut reviews = Vec::with_capacity(ids.len());
                    for id in ids {
                        reviews.push(service.review_suggestion(&id).await?);
                    }
                    reviews.sort_by_key(|review| {
                        (
                            review.suggestion.start_ms,
                            review.suggestion.track_id.clone(),
                        )
                    });
                    anyhow::Ok((reviews, service.profiles().await?))
                };
                Ok(Update::SuggestionSummary(
                    recording,
                    revision,
                    read.await.map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    pub(super) fn receive_suggestion_summary(
        &mut self,
        recording: String,
        revision: u64,
        result: Result<Summary, String>,
    ) {
        // A newer read is on its way.
        if self.suggestion_summary.recording.as_ref() != Some(&recording)
            || self.meeting_work.reader_revision != revision
        {
            return;
        }
        let view = &mut self.suggestion_summary;
        match result {
            Ok((reviews, people)) => {
                view.reviews = reviews;
                view.people = people;
                view.error = None;
            }
            Err(error) => {
                view.reviews.clear();
                view.error = Some(error);
            }
        }
    }

    /// Opens the existing comparison review on one saved result.
    fn review_from_transcript(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(recording) = self.detail.as_ref().map(|d| d.recording.id.clone()) else {
            return;
        };
        self.speaker_mode = SpeakerMode::Comparisons;
        self.suggestion_review = None;
        self.replacement_profile = None;
        self.navigate(Area::Speakers, cx);
        let service = self.speakers.clone();
        self.task(
            "Reading comparison and covered speech",
            async move {
                Ok(Update::Suggestions(
                    recording.clone(),
                    service.suggestions(Some(&recording)).await?,
                ))
            },
            cx,
        );
        let service = self.speakers.clone();
        self.task(
            "Reading comparison and covered speech",
            async move {
                Ok(Update::SuggestionReview(
                    service.review_suggestion(&id).await?,
                ))
            },
            cx,
        );
    }

    pub(super) fn suggestion_summary(
        &self,
        detail: &reader::Document,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let Ok(Some(plan)) = &detail.analysis else {
            return None;
        };
        plan.recognition.as_ref()?;
        let view = &self.suggestion_summary;
        let mut card = div()
            .id("suggestion-summary")
            .debug_selector(|| "suggestion-summary".into())
            .flex_shrink_0()
            .mx_5()
            .mt_2()
            .p_3()
            .max_h(px(if self.short_window { 90. } else { 200. }))
            .overflow_y_scroll()
            .rounded_lg()
            .border_1()
            .border_color(rgb(BORDER))
            .flex()
            .flex_col()
            .gap_2()
            .child(label("Speaker name suggestions"));
        let note = |selector: &'static str, text: String| {
            div()
                .debug_selector(move || selector.into())
                .child(supporting(text))
        };
        if let Some(error) = &view.error {
            return Some(card.child(note(
                "suggestions-unread",
                format!("Couldn’t read the saved comparisons. {error}"),
            )));
        }
        if plan.suggestions.is_empty() {
            let (selector, text) = match plan.status.as_str() {
                "completed" => (
                    "suggestions-none",
                    "No voice was heard alone, clearly and for long enough to compare.",
                ),
                "running" => ("suggestions-pending", "Voices haven’t been compared yet."),
                _ => (
                    "suggestions-unfinished",
                    "Voices weren’t compared because the analysis didn’t finish. See Processing.",
                ),
            };
            return Some(card.child(note(selector, text.into())));
        }
        if plan.status != "completed" {
            card = card.child(note(
                "suggestions-partial",
                "The analysis didn’t finish, so some voices may be missing. See Processing.".into(),
            ));
        }
        for (index, review) in view
            .reviews
            .iter()
            .enumerate()
            .filter(|_| view.recording.as_ref() == Some(&detail.recording.id))
        {
            let suggestion = &review.suggestion;
            let source = detail
                .tracks
                .iter()
                .find(|track| track.id == suggestion.track_id)
                .map_or("Source", |track| library::track_name(&track.kind));
            let proposed = suggestion.decision.suggested_profile.as_deref();
            let heading = match proposed {
                Some(id) => format!("Possible match: {}", person_name(&view.people, id)),
                None => "No name suggested".into(),
            };
            let decided = suggestion
                .resolutions
                .last()
                .filter(|resolution| resolution.action != "undo");
            let state = if let Some(resolution) = decided {
                Some(if resolution.action == "reject" {
                    "You rejected this comparison."
                } else {
                    "You reviewed this comparison."
                })
            } else {
                review.eligible_segments.is_empty().then_some(
                    "No speech here is left to confirm. Speakers you already chose are kept.",
                )
            };
            // The person suggested, or else the closest one.
            let evidence = proposed
                .and_then(|id| {
                    suggestion
                        .decision
                        .candidates
                        .iter()
                        .find(|candidate| candidate.profile_id == id)
                })
                .or_else(|| suggestion.decision.candidates.first())
                .map(|candidate| {
                    format!(
                        "{}: {}",
                        person_name(&view.people, &candidate.profile_id),
                        recordings_of_evidence(candidate.examples)
                    )
                });
            let id = suggestion.id.clone();
            card = card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(label(heading))
                            .child(caption(format!(
                                "{source} · {}",
                                clock::range(suggestion.start_ms, suggestion.end_ms)
                            )))
                            .children(reason_for(suggestion).map(caption))
                            .children(evidence.map(caption))
                            .children(state.map(caption)),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("review-suggestion-{index}"))
                            .child(
                                button(("review-suggestion", index), "Review")
                                    .accessibility_label(format!("Review {source} voice"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.review_from_transcript(id.clone(), cx)
                                    })),
                            ),
                    ),
            );
        }
        Some(card)
    }
}

#[cfg(test)]
mod tests {
    use super::no_name_reason;
    use jesinia_domain::recognition::{IdentityCandidate, IdentityDecision};

    #[test]
    fn every_abstention_says_why() {
        let reason = |reason: &str, candidates: &[(f64, usize)]| {
            let decision = IdentityDecision {
                suggested_profile: None,
                candidates: candidates
                    .iter()
                    .map(|&(score, examples)| IdentityCandidate {
                        profile_id: "p".into(),
                        score,
                        examples,
                    })
                    .collect(),
                reason: reason.into(),
                reference_scoring: Default::default(),
            };
            no_name_reason(&decision, 0.8, 0.1, 2)
        };
        let unclear = "unknown_insufficient_or_ambiguous_evidence";
        assert!(reason("unknown_no_compatible_references", &[]).contains("same kind of audio"));
        assert!(
            reason("unknown_single_candidate_without_floor", &[(0.9, 2)])
                .contains("no one-person minimum")
        );
        assert!(
            reason(
                "unknown_single_candidate_below_floor_or_evidence",
                &[(0.8, 2)]
            )
            .contains("below the one-person minimum")
        );
        assert!(reason("unknown_tied_candidates", &[(0.9, 2), (0.9, 2)]).contains("equally"));
        assert!(reason(unclear, &[(0.9, 1)]).contains("2 are needed"));
        assert!(reason(unclear, &[(0.9, 2), (0.85, 2)]).contains("too near"));
        assert!(reason(unclear, &[(0.7, 2), (0.1, 2)]).contains("minimum similarity"));
    }
}
