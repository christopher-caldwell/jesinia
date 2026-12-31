use super::*;
pub(super) use jesinia_presentation::Document;

/// Assumed height of a row not yet drawn. The list adds up row heights to
/// scroll, and counts a row without one as zero.
const ROW_HEIGHT_HINT: f32 = 96.;

/// The segment at the top of the reader, to find again after its data changes.
pub(super) struct ReaderAnchor {
    recording: String,
    segment: String,
    offset: Pixels,
}

impl Workbench {
    pub(super) fn refresh_reader_matches(&mut self) {
        self.reader_matches = self
            .detail
            .as_ref()
            .map(|d| d.matching(&self.transcript_query))
            .unwrap_or_default();
        self.reset_reader_rows(true);
    }
    /// Where a segment sits among the rows the reader is showing.
    pub(super) fn reader_row(&self, segment_id: &str) -> Option<usize> {
        let detail = self.detail.as_ref()?;
        let index = detail.segments.iter().position(|s| s.id == segment_id)?;
        self.reader_matches.binary_search(&index).ok()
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

    /// Bring a row into view. Revealing measures against the rows above, so it
    /// is used only when the previous row is on screen; a far row goes to the top.
    pub(super) fn show_reader_row(&mut self, row: usize) {
        let viewport = self.reader_list.viewport_bounds();
        let follows_on_screen = row
            .checked_sub(1)
            .filter(|previous| *previous >= self.reader_list.logical_scroll_top().item_ix)
            .and_then(|previous| self.reader_list.bounds_for_item(previous))
            .is_some_and(|bounds| bounds.top() < viewport.bottom());
        if follows_on_screen {
            self.reader_list.scroll_to_reveal_item(row);
        } else {
            self.reader_list.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
        }
    }

    /// Page Up, Page Down, Home and End move through the transcript.
    pub(super) fn reader_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.recording_tab != library::RecordingTab::Transcript
            || self.editing_segment.is_some()
            || self.editing_title
        {
            return false;
        }
        let page = self.reader_list.viewport_bounds().size.height * 0.9;
        match key {
            "pageup" => self.reader_list.scroll_by(-page),
            "pagedown" => self.reader_list.scroll_by(page),
            "home" => self.reader_list.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            }),
            "end" => self.reader_list.scroll_to_end(),
            _ => return false,
        }
        self.suspend_playback_follow(cx);
        cx.notify();
        true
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
}
