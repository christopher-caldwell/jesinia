//! What opted-in voice matching found for the open meeting, on its transcript,
//! with the way to review it. Reading it decides and changes nothing.
use super::*;
use jesinia_application::speakers::{SpeakerSuggestion, SpeakerSuggestionReview};
use jesinia_domain::recognition::IdentityDecision;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct View {
    /// The reader revision last read for.
    read_revision: Option<u64>,
    recording: Option<String>,
    reviews: Vec<SpeakerSuggestionReview>,
    people: Vec<SpeakerProfile>,
    error: Option<String>,
    /// The latest summary read, review request and comparison list read.
    request: u64,
    review_request: u64,
    list_request: u64,
}

/// What an asynchronous reply was asked for.
#[derive(Debug, PartialEq)]
pub(super) struct RequestToken {
    request: u64,
    navigation: u64,
    recording: Option<String>,
    analysis: Option<String>,
}

#[cfg(test)]
impl View {
    /// The latest read's number, how many results it holds, and any error.
    pub(super) fn latest(&self) -> (u64, usize, Option<&str>) {
        (self.request, self.reviews.len(), self.error.as_deref())
    }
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

/// Where a source's interval falls in the meeting, if the source is lined up.
fn meeting_time(track: Option<&AudioTrack>, start_ms: i64, end_ms: i64) -> Option<(i64, i64)> {
    let offset = track?.meeting_offset_ms()?;
    Some((offset.checked_add(start_ms)?, offset.checked_add(end_ms)?))
}

/// The reviews of one plan in meeting order. Sources that aren't lined up come
/// last, by their own audio.
fn in_meeting_order<'a>(
    reviews: &'a [SpeakerSuggestionReview],
    saved_by_plan: &BTreeMap<String, String>,
    tracks: &[AudioTrack],
) -> Vec<(&'a SpeakerSuggestionReview, Option<(i64, i64)>)> {
    let mut ordered: Vec<_> = reviews
        .iter()
        .filter(|review| saved_by_plan.values().any(|id| *id == review.suggestion.id))
        .map(|review| {
            let saved = &review.suggestion;
            let track = tracks.iter().find(|track| track.id == saved.track_id);
            (review, meeting_time(track, saved.start_ms, saved.end_ms))
        })
        .collect();
    ordered.sort_by_key(|(review, time)| {
        let saved = &review.suggestion;
        (
            time.is_none(),
            time.map(|(start, _)| start),
            &saved.track_id,
            saved.start_ms,
        )
    });
    ordered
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
        let view = &mut self.suggestion_summary;
        view.read_revision = None;
        view.request += 1;
        view.reviews.clear();
        view.error = None;
    }

    fn read_suggestion_summary(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else { return };
        let recording = detail.recording.id.clone();
        let ids: Vec<String> = match &detail.analysis {
            Ok(Some(plan)) if plan.recognition.is_some() => {
                plan.suggestions.values().cloned().collect()
            }
            _ => vec![],
        };
        let view = &mut self.suggestion_summary;
        // Every read supersedes the ones before it, including an empty one.
        view.request += 1;
        view.error = None;
        if view.recording.as_ref() != Some(&recording) || ids.is_empty() {
            view.reviews.clear();
        }
        view.recording = Some(recording);
        if ids.is_empty() {
            return;
        }
        let request = view.request;
        let service = self.speakers.clone();
        self.quiet_task(
            async move {
                let read = async {
                    let mut reviews = Vec::with_capacity(ids.len());
                    for id in ids {
                        reviews.push(service.review_suggestion(&id).await?);
                    }
                    anyhow::Ok((reviews, service.profiles().await?))
                };
                Ok(Update::SuggestionSummary(
                    request,
                    read.await.map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    pub(super) fn receive_suggestion_summary(
        &mut self,
        request: u64,
        result: Result<Summary, String>,
    ) {
        let view = &mut self.suggestion_summary;
        if view.request != request {
            return;
        }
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

    /// The analysis the open recording currently shows.
    fn shown_analysis(&self) -> Option<&str> {
        match &self.detail.as_ref()?.analysis {
            Ok(Some(plan)) => Some(&plan.id),
            _ => None,
        }
    }

    fn request_token(&self, request: u64) -> RequestToken {
        RequestToken {
            request,
            navigation: self.navigation_generation,
            recording: self.requested_recording.clone(),
            analysis: self.shown_analysis().map(str::to_owned),
        }
    }

    /// Supersedes any comparison review still being read or saved.
    pub(super) fn next_review_request(&mut self) -> RequestToken {
        self.suggestion_summary.review_request += 1;
        self.request_token(self.suggestion_summary.review_request)
    }

    fn next_list_request(&mut self) -> RequestToken {
        self.suggestion_summary.list_request += 1;
        self.request_token(self.suggestion_summary.list_request)
    }

    fn still_wanted(&self, token: &RequestToken, latest: u64) -> bool {
        *token == self.request_token(latest)
    }

    pub(super) fn read_comparisons(&mut self, recording: String, cx: &mut Context<Self>) {
        let token = self.next_list_request();
        let service = self.speakers.clone();
        self.task(
            "Reading saved comparison evidence",
            async move {
                Ok(Update::Suggestions(
                    token,
                    service
                        .suggestions(Some(&recording))
                        .await
                        .map_err(Into::into),
                ))
            },
            cx,
        );
    }

    pub(super) fn read_review(&mut self, id: String, cx: &mut Context<Self>) {
        let token = self.next_review_request();
        let service = self.speakers.clone();
        self.task(
            "Reading comparison and covered speech",
            async move {
                Ok(Update::SuggestionReview(
                    token,
                    false,
                    service
                        .review_suggestion(&id)
                        .await
                        .map(Box::new)
                        .map_err(Into::into),
                ))
            },
            cx,
        );
    }

    pub(super) fn receive_comparisons(
        &mut self,
        token: RequestToken,
        result: anyhow::Result<Vec<SpeakerSuggestion>>,
    ) {
        if !self.still_wanted(&token, self.suggestion_summary.list_request) {
            return;
        }
        match result {
            Ok(suggestions) => self.suggestions = suggestions,
            Err(error) => self.show_task_error(&error),
        }
    }

    /// A reply is shown only if nothing has replaced its request. What was
    /// saved (`wrote`) stays saved, and the recording is reread either way.
    pub(super) fn receive_review(
        &mut self,
        token: RequestToken,
        wrote: bool,
        result: anyhow::Result<Box<SpeakerSuggestionReview>>,
        cx: &mut Context<Self>,
    ) {
        let wanted = self.still_wanted(&token, self.suggestion_summary.review_request);
        let review = match result {
            Ok(review) => *review,
            Err(error) => {
                if wanted {
                    self.show_task_error(&error);
                }
                return;
            }
        };
        let recording = review.suggestion.recording_id.clone();
        if self.requested_recording.as_ref() != Some(&recording) || !(wanted || wrote) {
            return;
        }
        let saved = &review.suggestion;
        match self.suggestions.iter_mut().find(|row| row.id == saved.id) {
            // An older reply never takes a saved decision back off the list.
            Some(row) if row.resolutions.len() > saved.resolutions.len() => {}
            Some(row) => *row = saved.clone(),
            None => self.suggestions.push(saved.clone()),
        }
        if wanted {
            self.suggestion_review = Some(review);
        }
        let library = self.library.clone();
        self.task(
            "Reloading current transcript",
            async move { Ok(Update::detail(library.show(&recording).await?)) },
            cx,
        );
    }

    /// Opens the existing comparison review on one saved result of the analysis
    /// now shown.
    fn review_from_transcript(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else { return };
        let current = matches!(&detail.analysis, Ok(Some(plan))
            if plan.suggestions.values().any(|saved| *saved == id));
        if !current {
            return;
        }
        let recording = detail.recording.id.clone();
        self.speaker_mode = SpeakerMode::Comparisons;
        self.suggestion_review = None;
        self.replacement_profile = None;
        // First, so that the replies belong to the page being opened.
        self.navigate(Area::Speakers, cx);
        self.read_comparisons(recording, cx);
        self.read_review(id, cx);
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
        let reviews = if view.recording.as_ref() == Some(&detail.recording.id) {
            view.reviews.as_slice()
        } else {
            &[]
        };
        for (index, (review, time)) in in_meeting_order(reviews, &plan.suggestions, &detail.tracks)
            .into_iter()
            .enumerate()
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
            let when = match time {
                Some((start, end)) => format!("{source} · {}", clock::range(start, end)),
                None => format!(
                    "{source} · {} in this source’s audio. Its place in the meeting is unknown.",
                    clock::range(suggestion.start_ms, suggestion.end_ms)
                ),
            };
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
                            .child(caption(when))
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
    use super::{SpeakerSuggestionReview, in_meeting_order, no_name_reason};
    use jesinia_domain::{
        AudioTrack, TrackKind,
        recognition::{IdentityCandidate, IdentityDecision},
    };

    fn review(id: &str, track: &str, start_ms: i64) -> SpeakerSuggestionReview {
        serde_json::from_value(serde_json::json!({
            "review_revision": "r",
            "eligible_segments": [],
            "suggestion": {
                "id": id, "recording_id": "meeting", "track_id": track,
                "start_ms": start_ms, "end_ms": start_ms + 4000,
                "model": "m", "revision": "1",
                "policy": {"minimum_score": 0.8, "minimum_margin": 0.1, "minimum_examples": 1},
                "decision": {"suggested_profile": null, "candidates": [], "reason": "unknown_tied_candidates"},
                "created_at": "2026-01-01T00:00:00Z"
            }
        }))
        .unwrap()
    }

    #[test]
    fn results_are_placed_and_ordered_by_meeting_time() {
        let track = |id: &str, kind, start_offset_ms| AudioTrack {
            id: id.into(),
            recording_id: "meeting".into(),
            kind,
            path: "synthetic".into(),
            start_offset_ms,
            sample_rate: None,
            duration_ms: Some(120_000),
            available: true,
            size_bytes: None,
            modified_unix_ms: None,
            provenance: serde_json::Value::Null,
        };
        let tracks = [
            track("microphone", TrackKind::Microphone, Some(60_000)),
            track("system", TrackKind::System, Some(5_000)),
            track("loose", TrackKind::System, None),
        ];
        // Source-local order is the reverse of meeting order.
        let reviews = [
            review("unaligned", "loose", 0),
            review("microphone", "microphone", 1_000),
            review("system", "system", 20_000),
            review("replaced-analysis", "system", 0),
        ];
        let saved = ["unaligned", "microphone", "system"]
            .map(|id| (format!("candidate-{id}"), id.to_owned()))
            .into();
        let placed: Vec<_> = in_meeting_order(&reviews, &saved, &tracks)
            .into_iter()
            .map(|(review, time)| (review.suggestion.id.as_str(), time))
            .collect();
        assert_eq!(
            placed,
            [
                ("system", Some((25_000, 29_000))),
                ("microphone", Some((61_000, 65_000))),
                ("unaligned", None),
            ]
        );
        // Playback still addresses the source's own audio.
        assert_eq!(reviews[2].suggestion.start_ms, 20_000);
    }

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
