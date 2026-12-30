use super::*;
pub(super) use jesinia_presentation::Document;
impl Workbench {
    pub(super) fn refresh_reader_matches(&mut self) {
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
        self.segment_page = 0;
        self.paragraph_page = 0;
        self.reset_reader_rows(true);
        self.reset_paragraph_rows(true);
    }
    /// Invalidate variable-height measurements after page/data/editor changes.
    /// Preserve the logical top when only the row's content changed.
    pub(super) fn reset_reader_rows(&self, from_top: bool) {
        let offset = self.reader_list.logical_scroll_top();
        let count = self
            .reader_matches
            .len()
            .saturating_sub(self.segment_page * 40)
            .min(40);
        self.reader_list.reset(0);
        let start = self.segment_page * 40;
        self.reader_list.splice_focusable(
            0..0,
            self.reader_matches
                .iter()
                .skip(start)
                .take(count)
                .map(|index| {
                    let editing = self
                        .detail
                        .as_ref()
                        .and_then(|d| d.segments.get(*index))
                        .is_some_and(|segment| {
                            self.editing_segment.as_deref() == Some(segment.id.as_str())
                        });
                    editing.then(|| self.reader_editor_focus.clone())
                }),
        );
        if !from_top {
            self.reader_list.scroll_to(offset);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TranscriptMode {
    Reading,
    Segments,
}

const PARAGRAPHS_PER_PAGE: usize = 40;

impl Workbench {
    pub(super) fn reset_paragraph_rows(&mut self, from_top: bool) {
        let offset = self.paragraph_list.logical_scroll_top();
        let page = self.paragraph_page.min(self.paragraph_last_page());
        self.paragraph_list.reset(
            self.paragraph_matches
                .len()
                .saturating_sub(page * PARAGRAPHS_PER_PAGE)
                .min(PARAGRAPHS_PER_PAGE),
        );
        if !from_top && self.paragraph_page == page {
            self.paragraph_list.scroll_to(offset);
        }
        self.paragraph_page = page;
    }

    fn paragraph_last_page(&self) -> usize {
        self.paragraph_matches.len().saturating_sub(1) / PARAGRAPHS_PER_PAGE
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
        let page = found / PARAGRAPHS_PER_PAGE;
        if page != self.paragraph_page {
            self.paragraph_page = page;
            self.reset_paragraph_rows(true);
        }
        self.paragraph_list
            .scroll_to_reveal_item(found % PARAGRAPHS_PER_PAGE);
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
                ]
                .map(|(id, label, mode)| {
                    choice(id, label, self.transcript_mode == mode).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.transcript_mode = mode;
                            this.reveal_playing_row();
                            cx.notify();
                        },
                    ))
                }),
            )
    }

    pub(super) fn reading_view(&self, detail: &Document, cx: &mut Context<Self>) -> Div {
        let matches = self.paragraph_matches.clone();
        let begin = self.paragraph_page * PARAGRAPHS_PER_PAGE;
        let end = (begin + PARAGRAPHS_PER_PAGE).min(matches.len());
        let toolbar = div()
            .px_5()
            .py_2()
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(self.transcript_modes(cx))
            .child(div().flex_1())
            .child(caption(if matches.is_empty() {
                "No matching paragraphs".into()
            } else if matches.len() == 1 {
                "1 paragraph".into()
            } else if self.paragraph_last_page() == 0 {
                format!("{} paragraphs", matches.len())
            } else {
                format!("{}–{} of {} paragraphs", begin + 1, end, matches.len())
            }))
            .children(self.follow_control(cx))
            .when(self.paragraph_last_page() > 0, |toolbar| {
                toolbar
                    .child(
                        quiet("previous-paragraphs", "Previous")
                            .disabled(self.paragraph_page == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.suspend_playback_follow(cx);
                                this.paragraph_page = this.paragraph_page.saturating_sub(1);
                                this.reset_paragraph_rows(true);
                                cx.notify();
                            })),
                    )
                    .child(
                        quiet("next-paragraphs", "Next")
                            .disabled(self.paragraph_page == self.paragraph_last_page())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.suspend_playback_follow(cx);
                                this.paragraph_page += 1;
                                this.reset_paragraph_rows(true);
                                cx.notify();
                            })),
                    )
            });
        let view = div().flex_1().min_h_0().flex().flex_col().child(toolbar);
        if matches.is_empty() {
            return view.child(
                div()
                    .pt_10()
                    .text_center()
                    .text_color(rgb(MUTED))
                    .child("No matching words"),
            );
        }
        let weak = cx.entity().downgrade();
        let recording_id = detail.recording.id.clone();
        view.child(
            list(self.paragraph_list.clone(), move |i, _, cx| {
                weak.update(cx, |this, cx| {
                    let Some(detail) = this
                        .detail
                        .as_ref()
                        .filter(|d| d.recording.id == recording_id)
                    else {
                        return div().into_any_element();
                    };
                    let Some(&index) = matches.get(begin + i) else {
                        return div().into_any_element();
                    };
                    let Some(paragraph) = detail.paragraphs.get(index) else {
                        return div().into_any_element();
                    };
                    let new_context = i == 0 || matches[begin + i - 1] + 1 != index;
                    this.reading_paragraph(detail, paragraph, index, new_context, cx)
                        .into_any_element()
                })
                .unwrap_or_else(|_| div().into_any_element())
            })
            .flex_1()
            .min_h_0()
            .pb_6(),
        )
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
        let track = paragraph.track(detail);
        let source = track
            .map(|track| library::track_name(&track.kind))
            .unwrap_or("Unresolved source");
        let mic = track.is_some_and(|track| track.kind == TrackKind::Microphone);
        let (label, color) = match &paragraph.voice {
            ReadingVoice::SourceOnly => (source.into(), MUTED),
            ReadingVoice::Unknown => ("Unknown speaker".into(), WARNING),
            ReadingVoice::Anonymous(id) => (anonymous_label(id), library::voice_color(id)),
            ReadingVoice::ImportedUnverified(label) => (format!("{label} · unverified"), WARNING),
            ReadingVoice::Profile(id) => self
                .profiles
                .iter()
                .find(|p| p.id == *id)
                .map(|p| (p.name.clone(), library::voice_color(id)))
                .unwrap_or_else(|| ("Unknown speaker".into(), WARNING)),
        };
        let segment = &detail.segments[paragraph.first];
        let time = if detail.timing_confidence(paragraph.first) == "source_local_only" {
            "Source only".into()
        } else {
            library::time_label(
                jesinia_application::playback::recording_interval(segment).map(|(start, _)| start),
            )
        };
        let timestamp = if library::speech_is_playable(detail, paragraph.first) {
            let recording = detail.recording.id.clone();
            let segment = segment.id.clone();
            div().child(
                quiet(("paragraph-play", index), time.clone())
                    .px_1()
                    .accessibility_label(format!("Play speech · {time}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.play_speech(recording.clone(), segment.clone(), cx);
                    })),
            )
        } else {
            div().pt_1().pl_1().child(caption(time))
        };
        let show_header = paragraph.starts_block || new_context;
        div()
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
                    .when(
                        self.conversation
                            .active_row
                            .is_some_and(|row| paragraph.contains_segment(row)),
                        |row| row.bg(rgb(PLAYING_TINT)),
                    )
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
                                            caption(label)
                                                .text_color(rgb(color))
                                                .font_weight(FontWeight::SEMIBOLD),
                                        )
                                        .when(
                                            paragraph.voice != ReadingVoice::SourceOnly,
                                            |header| header.child(caption(source)),
                                        )
                                        .when(paragraph.uncertain, |header| {
                                            header.child(
                                                caption("Uncertain audio").text_color(rgb(WARNING)),
                                            )
                                        }),
                                )
                            })
                            .child(
                                div().text_size(px(15.)).line_height(px(23.)).child(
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
        let document = Document::new(raw);
        assert_eq!(document.paragraphs.len(), 2);
        assert_eq!(
            document.paragraphs[0].voice,
            ReadingVoice::ImportedUnverified("Guest".into())
        );
        assert_eq!(document.timing_confidence(1), "source_local_only");
        assert!(library::speech_is_playable(&document, 1));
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
}
