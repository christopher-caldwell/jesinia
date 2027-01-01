//! From a verified example to the line of the Current transcript it overlaps.
use super::*;
use std::cmp::Reverse;

/// What the screen looked like when a transcript was asked for.
pub(super) struct JumpRequest {
    generation: u64,
    navigation: u64,
    reader_revision: u64,
    example: VoiceExampleSummary,
}

/// The line from the clip's own source that shares the most time with it, then
/// the earliest. Clip times are source-local and transcript times are on the
/// recording's timeline, so the source's offset is added here and nowhere else.
fn target_segment<'a>(
    detail: &'a RecordingDetail,
    example: &VoiceExampleSummary,
) -> Result<&'a str, &'static str> {
    if detail.segments.is_empty() {
        return Err("This recording has no transcript yet. Transcribe it first.");
    }
    let track = detail
        .tracks
        .iter()
        .find(|track| track.id == example.track_id)
        .ok_or("This clip’s audio source is no longer part of the recording.")?;
    let unaligned = "This clip’s source isn’t lined up with the recording’s timeline, so its line can’t be found.";
    let offset = track.meeting_offset_ms().ok_or(unaligned)?;
    let start = example.start_ms.checked_add(offset).ok_or(unaligned)?;
    let end = example.end_ms.checked_add(offset).ok_or(unaligned)?;
    let mut same_source = detail
        .segments
        .iter()
        .filter(|segment| {
            segment.recording_id == example.recording_id
                && segment.track_id.as_ref() == Some(&example.track_id)
        })
        .peekable();
    if same_source.peek().is_none() {
        return Err("The transcript has no lines from this clip’s source.");
    }
    let mut timed = same_source
        .filter_map(|segment| {
            Some((
                segment,
                jesinia_application::playback::recording_interval(segment)?,
            ))
        })
        .peekable();
    if timed.peek().is_none() {
        return Err("No line from this clip’s source has a reliable time.");
    }
    timed
        .filter_map(|(segment, (from, to))| {
            let shared = to.min(end) - from.max(start);
            (shared > 0).then_some((shared, Reverse((from, segment.ordinal, &segment.id))))
        })
        .max()
        .map(|(_, Reverse((_, _, id)))| id.as_str())
        .ok_or("No line from this clip’s source overlaps its time.")
}

impl Workbench {
    /// Drops any transcript still on its way for an earlier click.
    pub(super) fn cancel_example_jump(&mut self) {
        self.example_jump_generation += 1;
        self.example_jump_note = None;
    }

    pub(super) fn show_example_in_transcript(
        &mut self,
        example: VoiceExampleSummary,
        cx: &mut Context<Self>,
    ) {
        self.cancel_example_jump();
        let request = JumpRequest {
            generation: self.example_jump_generation,
            navigation: self.navigation_generation,
            reader_revision: self.meeting_work.reader_revision,
            example,
        };
        let library = self.library.clone();
        self.task(
            "Finding the line in the transcript",
            async move {
                let detail = library.show(&request.example.recording_id).await;
                Ok(Update::ExampleTranscript(
                    Box::new(request),
                    detail.map(reader::Document::new),
                ))
            },
            cx,
        );
    }

    pub(super) fn receive_example_transcript(
        &mut self,
        request: JumpRequest,
        result: Result<reader::Document, ShowRecordingError>,
        cx: &mut Context<Self>,
    ) {
        let example = request.example;
        // Anything the user did since the click wins over this answer.
        if request.generation != self.example_jump_generation
            || request.navigation != self.navigation_generation
            || self.area != Area::Speakers
            || self.speaker_mode != SpeakerMode::Profiles
            || self.confirm_action.is_some()
            || !self.examples.iter().any(|shown| shown.id == example.id)
        {
            return;
        }
        let document = match result {
            Ok(document) => document,
            Err(error) => {
                self.example_jump_note =
                    Some((example.id, "This recording can’t be opened.".into()));
                self.last_error = Some(error.to_string());
                return;
            }
        };
        let id = document.recording.id.clone();
        let open = self.requested_recording.as_ref() == Some(&id) && self.detail.is_some();
        // A refresh since the click is newer than the answer being held.
        let newer = open && request.reader_revision != self.meeting_work.reader_revision;
        let current = match &self.detail {
            Some(detail) if newer => detail,
            _ => &document,
        };
        let segment = match target_segment(current, &example) {
            Ok(segment) => segment.to_owned(),
            Err(reason) => {
                self.example_jump_note = Some((example.id, reason.into()));
                return;
            }
        };
        let blocked = if open {
            self.transcript_review
                .retained
                .is_open()
                .then_some(Blocker::ReviewingSavedEdits)
        } else {
            // Opening another recording would discard these.
            (self.editing_segment.is_some()
                || self.editing_title
                || self.assistance.editing_template())
            .then_some(Blocker::UnsavedEdit)
        };
        if let Some(blocker) = blocked {
            self.example_jump_note = Some((example.id, blocker.explanation()));
            return;
        }
        self.navigate(Area::Library, cx);
        self.library_list_only = false;
        if open {
            if !newer {
                self.receive_detail(document);
            }
            self.recording_tab = library::RecordingTab::Transcript;
            self.suspend_playback_follow(cx);
        } else {
            let title = display::title(&document.recording);
            let _ = cx.update_window(self.main_window, |_, window, cx| {
                self.reset_recording_inputs(&id, window, cx);
                self.title
                    .update(cx, |input, cx| input.set_value(title, window, cx));
            });
            self.begin_recording(id, cx);
            self.receive_detail(document);
        }
        self.reveal_segment(segment, cx);
    }

    fn reveal_segment(&mut self, segment: String, cx: &mut Context<Self>) {
        // A linked line may not be queued for review.
        if self.showing_review() {
            self.transcript_mode = reader::TranscriptMode::Segments;
        }
        let row = if self.showing_reading() {
            self.paragraph_row_for_segment(&segment)
        } else {
            self.reader_row(&segment)
        };
        if row.is_none() {
            // The search hides the line, so it goes.
            self.transcript_query.clear();
            let _ = cx.update_window(self.main_window, |_, window, cx| {
                self.transcript_find
                    .update(cx, |input, cx| input.set_value("", window, cx));
            });
            self.refresh_reader_matches();
        }
        let row = if self.showing_reading() {
            self.paragraph_row_for_segment(&segment)
        } else {
            self.reader_row(&segment)
        };
        if let Some(row) = row {
            if self.showing_reading() {
                self.paragraph_list.scroll_to(ListOffset {
                    item_ix: row,
                    offset_in_item: px(0.),
                });
            } else {
                self.reader_list.scroll_to(ListOffset {
                    item_ix: row,
                    offset_in_item: px(0.),
                });
            }
            self.revealed_segment = Some(segment);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{RecordingDetail, VoiceExampleSummary, target_segment};
    use serde_json::{Value, json};

    fn line(id: &str, track: &str, start: i64, end: i64) -> Value {
        json!({"id":id,"recording_id":"r","run_id":"run","track_id":track,"ordinal":0,
            "start_ms":start,"end_ms":end,"text":"Synthetic","speaker_claim":null,"evidence":{}})
    }

    fn detail(offset: Option<i64>, segments: Vec<Value>) -> RecordingDetail {
        serde_json::from_value(json!({
            "recording":{"id":"r","source_key":"fixture","source_kind":"meeting","source_title":"Fixture","title_override":null,"created_at":"2026-01-01","duration_ms":90000,"metadata":{}},
            "tracks":[{"id":"mic","recording_id":"r","kind":"microphone","path":"/nonexistent","start_offset_ms":offset,"sample_rate":16000,"duration_ms":90000,"available":true,"size_bytes":null,"modified_unix_ms":null,"provenance":{}}],
            "runs":[],"corrections":[],"attributions":[],"word_attributions":[],"unmapped_corrected_segments":[],
            "segments":segments
        }))
        .unwrap()
    }

    fn clip(start_ms: i64, end_ms: i64) -> VoiceExampleSummary {
        VoiceExampleSummary {
            id: "clip".into(),
            profile_id: "person".into(),
            recording_id: "r".into(),
            track_id: "mic".into(),
            start_ms,
            end_ms,
            model: "synthetic".into(),
            revision: "1".into(),
            capture_domain: "microphone".into(),
            verified_at: "2026-01-01".into(),
            vector_dimensions: 2,
        }
    }

    #[::core::prelude::v1::test]
    fn the_offset_is_applied_once_and_the_largest_same_source_overlap_wins() {
        let lines = vec![
            line("unshifted", "mic", 1_000, 5_000),
            line("other-source", "system", 11_000, 15_000),
            line("sliver", "mic", 10_000, 11_500),
            line("later-tie", "mic", 13_000, 15_000),
            line("tie", "mic", 11_500, 13_500),
            line("twice", "mic", 21_000, 25_000),
        ];
        let detail = detail(Some(10_000), lines);
        assert_eq!(target_segment(&detail, &clip(1_000, 5_000)), Ok("tie"));
    }

    #[::core::prelude::v1::test]
    fn unplaceable_clips_say_why() {
        let reason = |detail: &RecordingDetail, clip| target_segment(detail, &clip).unwrap_err();
        let mut local_only = line("local", "mic", 0, 1_000);
        local_only["evidence"] = json!({"timing_space":"track_local_only"});
        for (detail, clip, expected) in [
            (detail(Some(0), vec![]), clip(0, 1_000), "no transcript"),
            (
                detail(None, vec![line("a", "mic", 0, 1_000)]),
                clip(0, 1_000),
                "isn’t lined up",
            ),
            (
                detail(Some(0), vec![line("a", "system", 0, 1_000)]),
                clip(0, 1_000),
                "no lines from this clip’s source",
            ),
            (
                detail(Some(0), vec![local_only]),
                clip(0, 1_000),
                "reliable time",
            ),
            (
                // Touching at a boundary is not overlap.
                detail(Some(0), vec![line("a", "mic", 1_000, 2_000)]),
                clip(0, 1_000),
                "overlaps",
            ),
        ] {
            let said = reason(&detail, clip);
            assert!(said.contains(expected), "{said}");
        }
    }
}
