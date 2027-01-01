use super::*;
pub(super) use jesinia_presentation::Document;

/// Assumed height of a row not yet drawn. The list adds up row heights to
/// scroll, and counts a row without one as zero.
const ROW_HEIGHT_HINT: f32 = 96.;
const PARAGRAPH_HEIGHT_HINT: f32 = 96.;

/// The segment at the top of the reader, to find again after its data changes.
pub(super) struct ReaderAnchor {
    recording: String,
    segment: String,
    offset: Pixels,
}

/// The paragraph at the top of Reading, anchored by its first segment.
pub(super) struct ParagraphAnchor {
    recording: String,
    segment: String,
    offset: Pixels,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TranscriptMode {
    Reading,
    Segments,
    Review,
}

impl Workbench {
    pub(super) fn refresh_reader_matches(&mut self) {
        self.invalidate_review_range_anchor();
        self.reader_matches = self
            .detail
            .as_ref()
            .map(|d| d.matching(&self.transcript_query))
            .unwrap_or_default();
        self.paragraph_matches = self
            .detail
            .as_ref()
            .map(|d| d.matching_paragraphs(&self.transcript_query))
            .unwrap_or_default();
        self.reset_reader_rows(true);
        self.reset_paragraph_rows(true);
        self.refresh_review_rows(None);
    }

    pub(super) fn showing_reading(&self) -> bool {
        self.transcript_mode == TranscriptMode::Reading
            && self.detail.as_ref().is_some_and(|d| !d.segments.is_empty())
    }

    /// Where a segment sits among the rows the reader is showing.
    pub(super) fn reader_row(&self, segment_id: &str) -> Option<usize> {
        let detail = self.detail.as_ref()?;
        let index = detail.segments.iter().position(|s| s.id == segment_id)?;
        self.reader_matches.binary_search(&index).ok()
    }

    /// Where the paragraph containing a segment sits among the shown paragraphs.
    pub(super) fn paragraph_row_for_segment(&self, segment_id: &str) -> Option<usize> {
        let detail = self.detail.as_ref()?;
        let index = detail.segments.iter().position(|s| s.id == segment_id)?;
        let paragraph = detail.paragraph_at_segment(index)?;
        self.paragraph_matches.binary_search(&paragraph).ok()
    }

    /// Invalidate every measurement after data, filter or presentation changes.
    /// Preserve the logical top when only the rows' content changed.
    pub(super) fn reset_reader_rows(&self, from_top: bool) {
        let offset = self.reader_list.logical_scroll_top();
        self.reader_list
            .reset_with_uniform_height(self.reader_matches.len(), px(ROW_HEIGHT_HINT));
        // A focused editor stays rendered when it is scrolled away.
        if let Some(row) = self
            .editing_segment
            .as_deref()
            .and_then(|id| self.reader_row(id))
        {
            self.reader_list
                .splice_focusable(row..row + 1, [Some(self.reader_editor_focus.clone())]);
        }
        if !from_top {
            self.reader_list.scroll_to(offset);
        }
        self.reset_review_list(from_top);
    }

    pub(super) fn reset_paragraph_rows(&mut self, from_top: bool) {
        let offset = self.paragraph_list.logical_scroll_top();
        self.paragraph_list
            .reset_with_uniform_height(self.paragraph_matches.len(), px(PARAGRAPH_HEIGHT_HINT));
        if !from_top {
            self.paragraph_list.scroll_to(offset);
        }
    }

    /// Typing changes one row's height; the others keep their measurements.
    pub(super) fn remeasure_editing_row(&self) {
        if let Some(row) = self
            .editing_segment
            .as_deref()
            .and_then(|id| self.reader_row(id))
        {
            self.reader_list.remeasure_items(row..row + 1);
        }
        if let Some(row) = self
            .editing_segment
            .as_deref()
            .and_then(|id| self.review_row(id))
        {
            self.speaker_review.list.remeasure_items(row..row + 1);
        }
    }

    pub(super) fn reader_anchor(&self) -> Option<ReaderAnchor> {
        let detail = self.detail.as_ref()?;
        let top = self.reader_list.logical_scroll_top();
        let segment = detail
            .segments
            .get(*self.reader_matches.get(top.item_ix)?)?;
        Some(ReaderAnchor {
            recording: detail.recording.id.clone(),
            segment: segment.id.clone(),
            offset: top.offset_in_item,
        })
    }

    /// Put the anchored segment back at the top. If it is gone or filtered out,
    /// the same row position is kept.
    pub(super) fn restore_reader_anchor(&self, anchor: Option<ReaderAnchor>, row: usize) {
        let Some(anchor) = anchor.filter(|anchor| {
            self.detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == anchor.recording)
        }) else {
            return;
        };
        let (item_ix, offset_in_item) = match self.reader_row(&anchor.segment) {
            Some(row) => (row, anchor.offset),
            None => (row, px(0.)),
        };
        self.reader_list.scroll_to(ListOffset {
            item_ix,
            offset_in_item,
        });
    }

    pub(super) fn paragraph_anchor(&self) -> Option<ParagraphAnchor> {
        let detail = self.detail.as_ref()?;
        let top = self.paragraph_list.logical_scroll_top();
        let paragraph = detail
            .paragraphs
            .get(*self.paragraph_matches.get(top.item_ix)?)?;
        let segment = detail.segments.get(paragraph.first)?;
        Some(ParagraphAnchor {
            recording: detail.recording.id.clone(),
            segment: segment.id.clone(),
            offset: top.offset_in_item,
        })
    }

    /// Keep the segment's paragraph at the top. If it is gone or filtered out,
    /// the same paragraph position is kept.
    pub(super) fn restore_paragraph_anchor(&self, anchor: Option<ParagraphAnchor>, row: usize) {
        let Some(anchor) = anchor.filter(|anchor| {
            self.detail
                .as_ref()
                .is_some_and(|detail| detail.recording.id == anchor.recording)
        }) else {
            return;
        };
        let (item_ix, offset_in_item) = match self.paragraph_row_for_segment(&anchor.segment) {
            Some(row) => (row, anchor.offset),
            None => (row, px(0.)),
        };
        self.paragraph_list.scroll_to(ListOffset {
            item_ix,
            offset_in_item,
        });
    }

    fn top_visible_segment(&self) -> Option<String> {
        let detail = self.detail.as_ref()?;
        if self.showing_review() {
            let top = self.speaker_review.list.logical_scroll_top();
            let index = *self.speaker_review.rows.get(top.item_ix)?;
            Some(detail.segments.get(index)?.id.clone())
        } else if self.showing_reading() {
            let top = self.paragraph_list.logical_scroll_top();
            let paragraph = detail
                .paragraphs
                .get(*self.paragraph_matches.get(top.item_ix)?)?;
            Some(detail.segments.get(paragraph.first)?.id.clone())
        } else {
            let top = self.reader_list.logical_scroll_top();
            let index = *self.reader_matches.get(top.item_ix)?;
            Some(detail.segments.get(index)?.id.clone())
        }
    }

    /// Switching views keeps the same place in the transcript.
    pub(super) fn switch_transcript_mode(&mut self, mode: TranscriptMode, cx: &mut Context<Self>) {
        if self.transcript_mode == mode {
            return;
        }
        self.speaker_review.source_picker_open = false;
        let mut top = self.top_visible_segment();
        // Leaving review without moving returns to where it was opened from.
        if self.showing_review()
            && let Some((origin, opened_at)) = self.speaker_review.entry.take()
            && opened_at == top
        {
            top = Some(origin);
        }
        self.transcript_mode = mode;
        if self.showing_review() {
            self.refresh_review_rows(None);
            // Files and voice examples may have changed since the last visit.
            self.rematch_candidates_stale();
            if let Some(segment) = top {
                self.show_review_from(&segment);
                let opened_at = self.top_visible_segment();
                self.speaker_review.entry = Some((segment, opened_at));
            }
        } else if let Some(segment) = top {
            if self.showing_reading() {
                if let Some(row) = self.paragraph_row_for_segment(&segment) {
                    self.paragraph_list.scroll_to(ListOffset {
                        item_ix: row,
                        offset_in_item: px(0.),
                    });
                }
            } else if let Some(row) = self.reader_row(&segment) {
                self.reader_list.scroll_to(ListOffset {
                    item_ix: row,
                    offset_in_item: px(0.),
                });
            }
        }
        self.reveal_playing_row();
        cx.notify();
    }

    /// Bring a row into view. Revealing measures against the rows above, so it
    /// is used only when the previous row is on screen; a far row goes to the top.
    fn show_list_row(list: &ListState, row: usize) {
        let viewport = list.viewport_bounds();
        let follows_on_screen = row
            .checked_sub(1)
            .filter(|previous| *previous >= list.logical_scroll_top().item_ix)
            .and_then(|previous| list.bounds_for_item(previous))
            .is_some_and(|bounds| bounds.top() < viewport.bottom());
        if follows_on_screen {
            list.scroll_to_reveal_item(row);
        } else {
            list.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
        }
    }

    pub(super) fn show_reader_row(&mut self, row: usize) {
        Self::show_list_row(&self.reader_list, row);
    }

    pub(super) fn show_review_row(&mut self, row: usize) {
        Self::show_list_row(&self.speaker_review.list, row);
    }

    pub(super) fn show_paragraph_row(&mut self, row: usize) {
        Self::show_list_row(&self.paragraph_list, row);
    }

    pub(super) fn reveal_playing_paragraph(&mut self, row: usize) {
        let Some(paragraph) = self
            .detail
            .as_ref()
            .and_then(|doc| doc.paragraph_at_segment(row))
        else {
            return;
        };
        let Ok(found) = self.paragraph_matches.binary_search(&paragraph) else {
            return;
        };
        self.show_paragraph_row(found);
    }

    /// Page Up, Page Down, Home and End move through the transcript.
    pub(super) fn reader_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.recording_tab != library::RecordingTab::Transcript
            || self.editing_title
            || (!self.showing_reading() && self.editing_segment.is_some())
        {
            return false;
        }
        let list = if self.showing_review() {
            &self.speaker_review.list
        } else if self.showing_reading() {
            &self.paragraph_list
        } else {
            &self.reader_list
        };
        let page = list.viewport_bounds().size.height * 0.9;
        match key {
            "pageup" => list.scroll_by(-page),
            "pagedown" => list.scroll_by(page),
            "home" => list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            }),
            "end" => list.scroll_to_end(),
            _ => return false,
        }
        self.suspend_playback_follow(cx);
        cx.notify();
        true
    }

    pub(super) fn transcript_modes(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_0p5()
            .rounded_md()
            .bg(rgb(PANEL))
            .p_0p5()
            .children(
                [
                    ("reading-view", "Reading", TranscriptMode::Reading),
                    ("segments-view", "Segments", TranscriptMode::Segments),
                    (
                        "speaker-review-view",
                        "Speaker review",
                        TranscriptMode::Review,
                    ),
                ]
                .map(|(id, label, mode)| {
                    div().debug_selector(move || id.into()).child(
                        choice(id, label, self.transcript_mode == mode).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.switch_transcript_mode(mode, cx)
                            }),
                        ),
                    )
                }),
            )
    }

    pub(super) fn reading_content(&self, detail: &Document, cx: &mut Context<Self>) -> AnyElement {
        let matches = self.paragraph_matches.clone();
        let weak = cx.entity().downgrade();
        let recording_id = detail.recording.id.clone();
        list(self.paragraph_list.clone(), move |i, _, cx| {
            weak.update(cx, |this, cx| {
                let Some(detail) = this
                    .detail
                    .as_ref()
                    .filter(|d| d.recording.id == recording_id)
                else {
                    return div().into_any_element();
                };
                let Some(&index) = matches.get(i) else {
                    return div().into_any_element();
                };
                let Some(paragraph) = detail.paragraphs.get(index) else {
                    return div().into_any_element();
                };
                let new_context = i == 0 || matches[i - 1] + 1 != index;
                this.reading_paragraph(detail, paragraph, index, new_context, cx)
                    .into_any_element()
            })
            .unwrap_or_else(|_| div().into_any_element())
        })
        .flex_1()
        .min_h_0()
        .pb_6()
        .into_any_element()
    }

    fn reading_paragraph(
        &self,
        detail: &Document,
        paragraph: &jesinia_presentation::Paragraph,
        index: usize,
        new_context: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        use jesinia_presentation::ReadingVoice;
        #[cfg(test)]
        self.rows_built.set(self.rows_built.get() + 1);
        let track = paragraph.track(detail);
        let source = track
            .map(|track| library::track_name(&track.kind))
            .unwrap_or("Unresolved source");
        let mic = track.is_some_and(|track| track.kind == TrackKind::Microphone);
        let first_segment = &detail.segments[paragraph.first];
        let (label, color, confirmed) = match &paragraph.voice {
            ReadingVoice::SourceOnly => (source.into(), MUTED, false),
            ReadingVoice::Unknown => ("Unknown speaker".into(), WARNING, false),
            ReadingVoice::Anonymous(id) => (
                detail.anonymous_speaker_label(first_segment.track_id.as_deref(), id),
                library::voice_color(id),
                false,
            ),
            ReadingVoice::ImportedUnverified(label) => {
                (format!("{label} · unverified"), WARNING, false)
            }
            ReadingVoice::Profile(id) => match self.profiles.iter().find(|p| p.id == *id) {
                Some(profile) => (profile.name.clone(), library::voice_color(id), true),
                None => ("Unknown · profile removed".into(), WARNING, false),
            },
            ReadingVoice::Group(label) => (format!("Group: {label}"), MUTED, false),
        };
        let me = matches!(
            &paragraph.voice,
            ReadingVoice::Profile(id)
                if self
                    .profiles
                    .iter()
                    .any(|person| person.id == *id && self.marks_me(id, &person.name))
        );
        let names_source = matches!(
            paragraph.voice,
            ReadingVoice::SourceOnly | ReadingVoice::Anonymous(_)
        );
        let local = detail.timing_confidence(paragraph.first) == "source_local_only";
        let time = if local {
            "Source only".into()
        } else {
            library::time_label(
                jesinia_application::playback::recording_interval(first_segment)
                    .map(|(start, _)| start),
            )
        };
        let recording = detail.recording.id.clone();
        let play_segment = first_segment.id.clone();
        let button_id = format!("play-paragraph-{index}");
        let timestamp = gated(
            button_id.clone(),
            quiet(button_id, time.clone())
                .px_1()
                .accessibility_label(format!("Play speech · {time}"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.play_speech(recording.clone(), play_segment.clone(), cx);
                })),
            (!library::speech_is_playable(detail, paragraph.first))
                .then(|| Self::unplayable_speech(detail, first_segment, local)),
        );
        let revealed = self.revealed_segment.as_deref().is_some_and(|id| {
            detail.segments[paragraph.segment_range()]
                .iter()
                .any(|segment| segment.id == id)
        });
        let playing = self
            .conversation
            .active_row
            .is_some_and(|row| paragraph.contains_segment(row));
        let show_header = paragraph.starts_block || new_context;
        div()
            .debug_selector(move || format!("reading-paragraph-{index}"))
            .w_full()
            .px_5()
            .pt(px(if paragraph.starts_block && !new_context {
                15.
            } else {
                3.
            }))
            .child(
                div()
                    .w_full()
                    .max_w(px(PROSE_WIDTH + 80.))
                    .mx_auto()
                    .flex()
                    .items_start()
                    .gap_3()
                    .px_3()
                    .py(px(10.))
                    .rounded_md()
                    .when(mic, |row| row.bg(rgb(MICROPHONE_TINT)))
                    .when(playing || revealed, |row| row.bg(rgb(PLAYING_TINT)))
                    .child(timestamp.w(px(61.)).flex_shrink_0())
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .when(show_header, |body| {
                                body.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            caption(label.clone())
                                                .id(("reading-speaker", index))
                                                .role(Role::Label)
                                                .aria_label(me_view::spoken_name(&label, me))
                                                .text_color(rgb(color))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .min_w_0(),
                                        )
                                        .when(me, |header| {
                                            header.child(me_view::me_mark(format!(
                                                "reading-me-{index}"
                                            )))
                                        })
                                        .when(confirmed, |header| {
                                            header.child(status_tag("Confirmed", SUCCESS))
                                        })
                                        .when(!names_source, |header| header.child(caption(source)))
                                        .when(paragraph.uncertain, |header| {
                                            header.child(
                                                caption("Uncertain audio").text_color(rgb(WARNING)),
                                            )
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .debug_selector(move || format!("paragraph-text-{index}"))
                                    .text_size(px(15.))
                                    .line_height(px(23.))
                                    .child(
                                        gpui_base::SelectableText::new(
                                            format!("paragraph-{index}"),
                                            paragraph.text.clone(),
                                        )
                                        .document_order(index as u64),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn detail() -> RecordingDetail {
        serde_json::from_value(serde_json::json!({
            "recording":{"id":"r","source_key":"fixture","source_kind":"meeting","source_title":"Fixture","title_override":null,"created_at":"2026-01-01","duration_ms":10000,"metadata":{}},
            "tracks":[],"runs":[],"corrections":[],"attributions":[],"word_attributions":[],"unmapped_corrected_segments":[],
            "segments":[{"id":"first","recording_id":"r","run_id":"run","track_id":null,"ordinal":0,"start_ms":0,"end_ms":1000,"text":"Original words","speaker_claim":null,"evidence":{}},
                        {"id":"second","recording_id":"r","run_id":"run","track_id":null,"ordinal":1,"start_ms":2000,"end_ms":3000,"text":"Other speech","speaker_claim":null,"evidence":{}}]
        })).unwrap()
    }
    #[::core::prelude::v1::test]
    fn search_tracks_corrections_and_undo_without_overwriting_source_evidence() {
        let mut raw = detail();
        raw.corrections = vec![Correction {
            id: "c".into(),
            segment_id: "first".into(),
            profile_id: None,
            replacement_text: Some("Corrected wording".into()),
            action: "text".into(),
            created_at: "fixture".into(),
            batch: None,
        }];
        let prepared = Document::new(raw.clone());
        assert_eq!(&*prepared.matching("CORRECTED"), &[0]);
        assert!(prepared.matching("original").is_empty());
        assert_eq!(prepared.segments[0].text, "Original words");
        assert_eq!(&*prepared.matching(""), &[0, 1]);
        raw.corrections.push(Correction {
            id: "undo".into(),
            segment_id: "first".into(),
            profile_id: None,
            replacement_text: None,
            action: "undo".into(),
            created_at: "fixture".into(),
            batch: None,
        });
        let refreshed = Document::new(raw);
        assert_eq!(&*refreshed.matching("original"), &[0]);
        assert!(refreshed.matching("corrected").is_empty());
        assert_eq!(&*refreshed.matching("OTHER"), &[1]);
    }

    #[::core::prelude::v1::test]
    fn evidence_indices_keep_source_order_and_bounds_without_losing_raw_words() {
        use jesinia_domain::{reconciliation::SegmentAttribution, word_timing::*};
        let mut raw = detail();
        let attribution = |id: &str| SegmentAttribution {
            segment_id: id.into(),
            state: "unknown".into(),
            speaker_evidence: jesinia_domain::reconciliation::SpeakerEvidence::NotAnalyzed,
            anonymous_speakers: vec![],
            speech_coverage: 0.,
            overlapping_speech: false,
            overlapping_source_audio: false,
            possible_cross_source_duplicate: false,
        };
        raw.attributions = vec![
            attribution("second"),
            attribution("missing"),
            attribution("second"),
        ];
        let word = |id: &str, ordinal| WordAttribution {
            segment_id: id.into(),
            ordinal,
            word: RecognizedWord {
                text: format!("word {ordinal}"),
                local_start_ms: None,
                local_end_ms: None,
                start_ms: None,
                end_ms: None,
                timing_quality: "unknown".into(),
            },
            attribution: attribution(id),
        };
        raw.word_attributions = vec![
            word("missing", 0),
            word("second", 5),
            word("first", 8),
            word("second", 1),
        ];
        raw.word_attributions
            .extend((0..105).map(|n| word("first", n)));
        let doc = Document::new(raw);
        assert_eq!(doc.row_attributions, vec![None, Some(0)]);
        assert_eq!(doc.row_word_indices[1], vec![1, 3]);
        assert_eq!(doc.row_word_indices[0].len(), 100);
        assert_eq!(doc.row_word_indices[0][0], 2);
        assert_eq!(doc.row_word_indices[0][99], 102);
        assert_eq!(doc.word_attributions.len(), 109);
        assert_eq!(doc.word_attributions[2].word.timing_quality, "unknown");
        assert_eq!(doc.word_attributions[1].ordinal, 5);
        assert_eq!(doc.word_attributions[3].ordinal, 1);
    }

    #[::core::prelude::v1::test]
    fn reading_groups_continuous_speech_and_respects_source_and_speaker_changes() {
        use jesinia_domain::reconciliation::SegmentAttribution;
        use jesinia_presentation::ReadingVoice;

        let mut raw = detail();
        for (id, kind) in [("system", "system"), ("mic", "microphone")] {
            raw.tracks.push(
                serde_json::from_value(serde_json::json!({
                    "id": id, "recording_id": "r", "kind": kind, "path": "",
                    "start_offset_ms": 0, "duration_ms": 10000, "available": true,
                    "provenance": {}
                }))
                .unwrap(),
            );
        }
        for segment in &mut raw.segments {
            segment.track_id = Some("system".into());
        }
        let mut mic = raw.segments[1].clone();
        mic.id = "third".into();
        mic.ordinal = 2;
        mic.start_ms = Some(3000);
        mic.end_ms = Some(4000);
        mic.track_id = Some("mic".into());
        raw.segments.push(mic);

        raw.attributions = jesinia_domain::reconciliation::reconcile(&raw.segments, &[]);
        let document = Document::new(raw.clone());
        assert_eq!(document.paragraphs.len(), 2);
        assert_eq!(document.paragraphs[0].voice, ReadingVoice::SourceOnly);
        assert_eq!(document.paragraphs[0].text, "Original words Other speech");
        assert_eq!(&*document.matching_paragraphs("words other"), &[0]);
        assert_eq!(document.paragraph_at_segment(1), Some(0));
        assert_eq!(document.paragraph_at_segment(2), Some(1));
        assert_eq!(document.paragraph_at_segment(3), None);
        assert_eq!(
            document.paragraphs[1].track(&document).unwrap().kind,
            TrackKind::Microphone
        );

        raw.attributions = [("first", "a"), ("second", "b")]
            .map(|(segment_id, speaker)| SegmentAttribution {
                segment_id: segment_id.into(),
                state: "anonymous_model_attribution".into(),
                speaker_evidence: jesinia_domain::reconciliation::SpeakerEvidence::OneVoice,
                anonymous_speakers: vec![speaker.into()],
                speech_coverage: 1.,
                overlapping_speech: false,
                overlapping_source_audio: false,
                possible_cross_source_duplicate: false,
            })
            .to_vec();
        let document = Document::new(raw);
        assert_eq!(document.paragraphs.len(), 3);
        assert_eq!(
            document.paragraphs[0].voice,
            ReadingVoice::Anonymous("a".into())
        );
        assert_eq!(
            document.paragraphs[1].voice,
            ReadingVoice::Anonymous("b".into())
        );
    }

    #[::core::prelude::v1::test]
    fn reading_keeps_imported_names_unverified_and_source_local_time_separate() {
        use jesinia_presentation::ReadingVoice;

        let mut raw = detail();
        raw.tracks.push(
            serde_json::from_value(serde_json::json!({
                "id": "system", "recording_id": "r", "kind": "system", "path": "",
                "start_offset_ms": 0, "duration_ms": 10000, "available": true,
                "provenance": {}
            }))
            .unwrap(),
        );
        for segment in &mut raw.segments {
            segment.track_id = Some("system".into());
            segment.run_id = "import:fixture".into();
            segment.speaker_claim = Some("Guest".into());
        }
        raw.segments[1].evidence = serde_json::json!({
            "timing_space": "track_local_only", "local_start_ms": 2000, "local_end_ms": 3000
        });
        let document = Document::new(raw.clone());
        assert_eq!(document.paragraphs.len(), 2);
        assert_eq!(
            document.paragraphs[0].voice,
            ReadingVoice::ImportedUnverified("Guest".into())
        );
        assert_eq!(document.timing_confidence(1), "source_local_only");
        assert!(library::speech_is_playable(&document, 0));
        assert!(library::speech_is_playable(&document, 1));
        raw.tracks[0].available = false;
        let unavailable = Document::new(raw);
        assert!(!library::speech_is_playable(&unavailable, 0));
        assert!(!library::speech_is_playable(&unavailable, 1));
    }
}
