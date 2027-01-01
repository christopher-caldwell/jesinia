//! The Speaker review reading of the Current transcript: a filterable queue of
//! speech whose speaker still needs a person's decision. It shows the same
//! segments, corrections, editor and playback as Segments, and saves nothing of
//! its own.
use super::*;
use crate::library::{time_label, voice_color};
use gpui_base::ElementExt as _;
use jesinia_application::playback::ReaderSpeaker;
use jesinia_domain::corrections::SpeakerOverride;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

const ROW_HEIGHT_HINT: f32 = 128.;
/// Below this group width, the review controls wrap below the transcript.
const WIDE_ROW_GROUP_WIDTH: f32 = 700.;

/// Where one segment's speaker stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReviewState {
    Suggested,
    Uncertain,
    Unresolved,
    /// Named for a person whose profile is gone, so it needs a name again.
    ProfileRemoved,
    /// Named for a person who still has a profile.
    Confirmed,
    /// A group label a person chose. It names nobody.
    Grouped,
    Unknown,
}

impl ReviewState {
    fn tag(self) -> (&'static str, u32) {
        match self {
            Self::Suggested => ("Suggestion pending", ACCENT),
            Self::Uncertain => ("Uncertain", WARNING),
            Self::Unresolved => ("Unconfirmed", MUTED),
            Self::ProfileRemoved => ("Profile removed", WARNING),
            Self::Confirmed => ("Confirmed", SUCCESS),
            Self::Grouped => ("Group label", MUTED),
            Self::Unknown => ("Marked Unknown", MUTED),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ReviewFilter {
    #[default]
    Open,
    New,
    Suggested,
    Uncertain,
    Unresolved,
    Confirmed,
    Grouped,
    Unknown,
}

impl ReviewFilter {
    const ALL: [(Self, &'static str, &'static str); 7] = [
        (Self::Open, "review-filter-open", "To review"),
        (Self::Suggested, "review-filter-suggested", "Suggested"),
        (Self::Uncertain, "review-filter-uncertain", "Uncertain"),
        (Self::Unresolved, "review-filter-unresolved", "Unconfirmed"),
        (Self::Confirmed, "review-filter-confirmed", "Confirmed"),
        (Self::Grouped, "review-filter-grouped", "Group labels"),
        (Self::Unknown, "review-filter-unknown", "Unknown"),
    ];

    fn includes(self, state: ReviewState, new: bool) -> bool {
        match self {
            Self::Open => matches!(
                state,
                ReviewState::Suggested
                    | ReviewState::Uncertain
                    | ReviewState::Unresolved
                    | ReviewState::ProfileRemoved
            ),
            Self::New => new,
            Self::Suggested => state == ReviewState::Suggested,
            Self::Uncertain => state == ReviewState::Uncertain,
            Self::Unresolved => {
                matches!(state, ReviewState::Unresolved | ReviewState::ProfileRemoved)
            }
            Self::Confirmed => state == ReviewState::Confirmed,
            Self::Grouped => state == ReviewState::Grouped,
            Self::Unknown => state == ReviewState::Unknown,
        }
    }
}

/// A saved, undecided suggestion covering a segment. Deciding it happens in the
/// comparison review, which shows everything it covers.
#[derive(Clone, Debug)]
pub(super) struct PendingSuggestion {
    pub(super) id: String,
    pub(super) profile: String,
    pub(super) name: String,
    pub(super) segments: usize,
}

/// The segment at the top of the queue, to find again after it changes.
pub(super) struct ReviewAnchor {
    recording: String,
    segment: String,
    offset: Pixels,
}

/// Where a Shift range starts in the displayed review queue.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReviewRangeAnchor {
    recording: String,
    segment: String,
}

/// One focusable control in a review row, with the bounds last painted.
#[derive(Clone)]
pub(super) struct ReviewControl {
    pub(super) selector: String,
    pub(super) focus: FocusHandle,
    pub(super) bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The row build that last showed this control, and its order within it.
    build: Cell<u64>,
    order: Cell<u64>,
}

#[derive(Clone, Copy)]
struct ReviewFocusSpot {
    item: usize,
}

pub(super) struct SpeakerReview {
    pub(super) filter: ReviewFilter,
    /// Only this audio source, when chosen.
    pub(super) source: Option<String>,
    /// Indices of the queued segments, in transcript order.
    pub(super) rows: Rc<Vec<usize>>,
    pub(super) counts: [usize; 7],
    pub(super) new_matches: usize,
    suggestions: Rc<HashMap<String, PendingSuggestion>>,
    pub(super) list: ListState,
    /// Each shown row's controls, to bring the focused one into view.
    pub(super) row_controls: RefCell<HashMap<String, Vec<ReviewControl>>>,
    row_builds: RefCell<HashMap<String, u64>>,
    next_row_build: Cell<u64>,
    next_control_order: Cell<u64>,
    /// The row "Next" last moved to.
    pub(super) current: Option<String>,
    /// A just rejected or restored row, shown until the filter changes.
    pub(super) kept: Option<String>,
    /// Segments picked individually or by range, by recording and segment ID. Kept in
    /// memory only; it assigns nothing.
    selections: HashMap<String, HashSet<String>>,
    /// The segment a Shift range starts from, in the current queue.
    range_anchor: Option<ReviewRangeAnchor>,
    /// The queue shows only the selection.
    pub(super) selected_only: bool,
    more_filters_open: bool,
    pub(super) source_picker_open: bool,
    source_picker_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Where the queue was when the selection was opened on its own.
    queue_place: Option<ReviewAnchor>,
    /// Selected segments that the rows don't currently include.
    pub(super) selected_hidden: usize,
    /// Selected segments that have left the transcript.
    pub(super) selected_dropped: usize,
    /// The segment the reader was on when review opened, and the queued segment
    /// it opened at.
    pub(super) entry: Option<(String, Option<String>)>,
}

impl SpeakerReview {
    pub(super) fn new() -> Self {
        Self {
            filter: ReviewFilter::default(),
            source: None,
            rows: Default::default(),
            counts: [0; 7],
            new_matches: 0,
            suggestions: Default::default(),
            list: ListState::new(0, ListAlignment::Top, px(300.)),
            row_controls: Default::default(),
            row_builds: Default::default(),
            next_row_build: Cell::new(0),
            next_control_order: Cell::new(0),
            current: None,
            kept: None,
            entry: None,
            selections: Default::default(),
            range_anchor: None,
            selected_only: false,
            more_filters_open: false,
            source_picker_open: false,
            source_picker_bounds: Rc::new(Cell::new(Bounds::default())),
            queue_place: None,
            selected_hidden: 0,
            selected_dropped: 0,
        }
    }

    pub(super) fn clear(&mut self) {
        self.filter = ReviewFilter::default();
        self.source = None;
        self.rows = Default::default();
        self.counts = [0; 7];
        self.new_matches = 0;
        self.suggestions = Default::default();
        self.list.reset(0);
        self.row_controls.get_mut().clear();
        self.row_builds.get_mut().clear();
        self.next_row_build.set(0);
        self.next_control_order.set(0);
        self.current = None;
        self.kept = None;
        self.entry = None;
        // Each recording keeps its own selection.
        self.range_anchor = None;
        self.selected_only = false;
        self.queue_place = None;
        self.selected_hidden = 0;
        self.selected_dropped = 0;
    }

    /// Start recording the controls a row build actually shows, in paint order.
    pub(super) fn begin_row(&self, segment: &str) {
        let build = self.next_row_build.get() + 1;
        self.next_row_build.set(build);
        self.next_control_order.set(0);
        self.row_builds
            .borrow_mut()
            .insert(segment.to_owned(), build);
    }

    fn active_controls(&self, segment: &str) -> Vec<ReviewControl> {
        let build = self.row_builds.borrow().get(segment).copied();
        let Some(build) = build else {
            return Vec::new();
        };
        let rows = self.row_controls.borrow();
        let mut controls: Vec<_> = rows
            .get(segment)
            .into_iter()
            .flatten()
            .filter(|control| control.build.get() == build)
            .cloned()
            .collect();
        drop(rows);
        controls.sort_by_key(|control| control.order.get());
        controls
    }
}

impl Workbench {
    pub(super) fn close_review_source_picker(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.speaker_review.source_picker_open {
            return false;
        }
        self.speaker_review.source_picker_open = false;
        cx.notify();
        true
    }

    /// The open recording's selected segments.
    pub(super) fn selected_segments(&self) -> Option<&HashSet<String>> {
        let detail = self.detail.as_ref()?;
        self.speaker_review.selections.get(&detail.recording.id)
    }

    fn is_selected(&self, segment_id: &str) -> bool {
        self.selected_segments()
            .is_some_and(|selected| selected.contains(segment_id))
    }

    /// Takes saved segments out of a recording's selection.
    pub(super) fn deselect_segments(&mut self, recording: &str, segments: &[String]) {
        let mut removed = false;
        if let Some(selected) = self.speaker_review.selections.get_mut(recording) {
            for segment in segments {
                removed |= selected.remove(segment);
            }
        }
        if removed {
            self.speaker_review.range_anchor = None;
        }
    }

    pub(super) fn invalidate_review_range_anchor(&mut self) {
        self.speaker_review.range_anchor = None;
    }

    /// Forgets selected segments the transcript no longer has. Nothing else
    /// takes their place.
    fn prune_review_selection(&mut self) {
        let Some(detail) = &self.detail else { return };
        let Some(selected) = self
            .speaker_review
            .selections
            .get_mut(&detail.recording.id)
            .filter(|selected| !selected.is_empty())
        else {
            return;
        };
        let present: HashSet<&str> = detail.segments.iter().map(|s| s.id.as_str()).collect();
        let before = selected.len();
        selected.retain(|id| present.contains(id.as_str()));
        let dropped = before - selected.len();
        self.speaker_review.selected_dropped += dropped;
        if dropped > 0 {
            self.speaker_review.range_anchor = None;
        }
    }

    /// A row that left takes its Stop control with it, so its playback stops.
    pub(super) fn stop_hidden_row_playback(&mut self, cx: &mut Context<Self>) {
        if self
            .playing_segment()
            .is_some_and(|segment| self.review_row(segment).is_none())
        {
            self.stop_playback(cx);
        }
    }

    pub(super) fn select_review_segment(
        &mut self,
        segment_id: &str,
        recording: &str,
        range: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(current_recording) = self.detail.as_ref().map(|d| d.recording.id.clone()) else {
            return;
        };
        // A click can outlive the row or recording that built it.
        if current_recording != recording || self.review_row(segment_id).is_none() {
            return;
        }
        let scroll_anchor = self.review_anchor();
        let valid_anchor = self.speaker_review.range_anchor.clone().filter(|anchor| {
            anchor.recording == recording && self.review_row(&anchor.segment).is_some()
        });
        if self.speaker_review.range_anchor.is_some() && valid_anchor.is_none() {
            self.speaker_review.range_anchor = None;
        }
        // In selection review the button is Remove, even with Shift held.
        if range && !self.speaker_review.selected_only {
            if let Some(anchor) = valid_anchor {
                let Some(detail) = self.detail.as_ref() else {
                    return;
                };
                let position = |id: &str| {
                    self.speaker_review.rows.iter().position(|&index| {
                        detail
                            .segments
                            .get(index)
                            .is_some_and(|segment| segment.id == id)
                    })
                };
                let (Some(start), Some(end)) = (position(&anchor.segment), position(segment_id))
                else {
                    return;
                };
                let range_ids: Vec<String> = self.speaker_review.rows
                    [start.min(end)..=start.max(end)]
                    .iter()
                    .filter_map(|&index| {
                        detail.segments.get(index).map(|segment| segment.id.clone())
                    })
                    .collect();
                let selected = self
                    .speaker_review
                    .selections
                    .entry(recording.to_owned())
                    .or_default();
                selected.extend(range_ids);
            } else {
                self.speaker_review
                    .selections
                    .entry(recording.to_owned())
                    .or_default()
                    .insert(segment_id.to_owned());
                self.speaker_review.range_anchor = Some(ReviewRangeAnchor {
                    recording: recording.to_owned(),
                    segment: segment_id.to_owned(),
                });
            }
        } else {
            let selected = self
                .speaker_review
                .selections
                .entry(recording.to_owned())
                .or_default();
            if !selected.remove(segment_id) {
                selected.insert(segment_id.to_owned());
            }
            self.speaker_review.range_anchor = Some(ReviewRangeAnchor {
                recording: recording.to_owned(),
                segment: segment_id.to_owned(),
            });
        }
        self.batch_naming.disarm();
        self.speaker_review.selected_dropped = 0;
        self.refresh_review_rows(scroll_anchor);
        self.stop_hidden_row_playback(cx);
        cx.notify();
    }

    pub(super) fn select_focused_review_range(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(recording) = self.detail.as_ref().map(|d| d.recording.id.clone()) else {
            return;
        };
        let Some(focused) = window.focused(cx) else {
            return;
        };
        let segment = {
            let controls = self.speaker_review.row_controls.borrow();
            controls.iter().find_map(|(segment, controls)| {
                controls
                    .iter()
                    .any(|control| {
                        control.focus == focused
                            && control.selector == format!("review-select-{segment}")
                    })
                    .then(|| segment.clone())
            })
        };
        let Some(segment) = segment else {
            return;
        };
        self.select_review_segment(&segment, &recording, true, cx);
    }

    fn review_selection(&mut self, cx: &mut Context<Self>) {
        self.speaker_review.range_anchor = None;
        self.speaker_review.queue_place = self.review_anchor();
        self.batch_naming.reset();
        self.speaker_review.selected_only = true;
        self.speaker_review.current = None;
        self.refresh_review_rows(None);
        self.stop_hidden_row_playback(cx);
        self.suspend_playback_follow(cx);
        cx.notify();
    }

    fn leave_selection(&mut self, cx: &mut Context<Self>) {
        self.speaker_review.range_anchor = None;
        self.batch_naming.reset();
        self.speaker_review.selected_only = false;
        self.speaker_review.current = None;
        let anchor = self.speaker_review.queue_place.take();
        self.refresh_review_rows(anchor);
        self.stop_hidden_row_playback(cx);
        cx.notify();
    }

    fn clear_selected(&mut self, cx: &mut Context<Self>) {
        let anchor = self.review_anchor();
        self.speaker_review.range_anchor = None;
        if let Some(detail) = &self.detail {
            self.speaker_review.selections.remove(&detail.recording.id);
        }
        self.batch_naming.reset();
        self.speaker_review.selected_dropped = 0;
        self.refresh_review_rows(anchor);
        self.stop_hidden_row_playback(cx);
        cx.notify();
    }

    pub(super) fn showing_review(&self) -> bool {
        self.transcript_mode == reader::TranscriptMode::Review
            && self.detail.as_ref().is_some_and(|d| !d.segments.is_empty())
    }

    pub(super) fn review_state(&self, detail: &reader::Document, index: usize) -> ReviewState {
        match &detail.row_corrections[index].speaker {
            Some(SpeakerOverride::Profile(id))
                if self.profiles.iter().any(|profile| &profile.id == id) =>
            {
                ReviewState::Confirmed
            }
            Some(SpeakerOverride::Profile(_)) => ReviewState::ProfileRemoved,
            Some(SpeakerOverride::Group(_)) => ReviewState::Grouped,
            Some(SpeakerOverride::Unknown) if detail.speaker_profile_removed(index) => {
                ReviewState::ProfileRemoved
            }
            Some(SpeakerOverride::Unknown) => ReviewState::Unknown,
            None if self
                .speaker_review
                .suggestions
                .contains_key(&detail.segments[index].id)
                || self
                    .rematch_candidate(&detail.recording.id, &detail.segments[index].id)
                    .is_some() =>
            {
                ReviewState::Suggested
            }
            None if detail.speaker_uncertain(index) => ReviewState::Uncertain,
            None => ReviewState::Unresolved,
        }
    }

    pub(super) fn review_anchor(&self) -> Option<ReviewAnchor> {
        let detail = self.detail.as_ref()?;
        let top = self.speaker_review.list.logical_scroll_top();
        let segment = detail
            .segments
            .get(*self.speaker_review.rows.get(top.item_ix)?)?;
        Some(ReviewAnchor {
            recording: detail.recording.id.clone(),
            segment: segment.id.clone(),
            offset: top.offset_in_item,
        })
    }

    /// Rebuilds the queue from the Current transcript, search, source and saved
    /// suggestions. With an anchor, the queue stays at that place: on the same
    /// segment, or on the next one after it.
    pub(super) fn refresh_review_rows(&mut self, mut anchor: Option<ReviewAnchor>) {
        self.prune_review_selection();
        let selected = self.selected_segments().cloned().unwrap_or_default();
        // A finished batch keeps its rows, with their results, in the selection.
        let sent = self
            .detail
            .as_ref()
            .and_then(|detail| self.batch_naming.rows(&detail.recording.id))
            .cloned()
            .unwrap_or_default();
        // With nothing left to show, the queue returns to where it was.
        if self.speaker_review.selected_only
            && selected.is_empty()
            && sent.is_empty()
            && self.detail.is_some()
        {
            self.speaker_review.selected_only = false;
            anchor = self.speaker_review.queue_place.take();
        }
        // While saved suggestions are being read again, the last ones stand, so
        // the queue doesn't empty and lose its place.
        if let Some(suggestions) = match &self.detail {
            Some(detail) => self.pending_suggestions(&detail.recording.id),
            None => Some(Default::default()),
        } {
            self.speaker_review.suggestions = Rc::new(suggestions);
        }
        let mut rows = vec![];
        let mut counts = [0; 7];
        let mut new_matches = 0;
        if let Some(detail) = &self.detail {
            for &index in self.reader_matches.iter() {
                let segment = &detail.segments[index];
                // The open editor stays in view, whatever it now matches.
                let editing = self.editing_segment.as_ref() == Some(&segment.id);
                let in_source = self
                    .speaker_review
                    .source
                    .as_ref()
                    .is_none_or(|source| segment.track_id.as_ref() == Some(source));
                let state = self.review_state(detail, index);
                let new = in_source
                    && state == ReviewState::Suggested
                    && self
                        .rematch_candidate(&detail.recording.id, &segment.id)
                        .is_some_and(|candidate| candidate.newly);
                new_matches += usize::from(new);
                if in_source {
                    for (count, (filter, ..)) in counts.iter_mut().zip(ReviewFilter::ALL) {
                        *count += usize::from(filter.includes(state, new));
                    }
                }
                let kept = in_source && self.speaker_review.kept.as_ref() == Some(&segment.id);
                if editing || kept || (in_source && self.speaker_review.filter.includes(state, new))
                {
                    rows.push(index);
                }
            }
            // The selection on its own ignores filter, source and search.
            if self.speaker_review.selected_only {
                rows = detail
                    .segments
                    .iter()
                    .enumerate()
                    .filter(|(_, segment)| {
                        selected.contains(&segment.id)
                            || sent.contains(&segment.id)
                            || self.editing_segment.as_ref() == Some(&segment.id)
                    })
                    .map(|(index, _)| index)
                    .collect();
            }
        }
        let shown = self.detail.as_ref().map_or(0, |detail| {
            rows.iter()
                .filter(|index| selected.contains(&detail.segments[**index].id))
                .count()
        });
        self.speaker_review.selected_hidden = selected.len() - shown;
        self.speaker_review.counts = counts;
        self.speaker_review.new_matches = new_matches;
        let rows = Rc::new(rows);
        if rows.as_slice() != self.speaker_review.rows.as_slice() {
            self.speaker_review.range_anchor = None;
        }
        self.speaker_review.rows = rows;
        self.reset_review_list(true);
        let Some((anchor, detail)) = anchor.zip(self.detail.as_ref()) else {
            return;
        };
        if anchor.recording != detail.recording.id {
            return;
        }
        let Some(index) = detail.segments.iter().position(|s| s.id == anchor.segment) else {
            return;
        };
        let rows = &self.speaker_review.rows;
        let item_ix = rows.partition_point(|row| *row < index);
        let offset_in_item = if rows.get(item_ix) == Some(&index) {
            anchor.offset
        } else {
            px(0.)
        };
        self.speaker_review.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item,
        });
    }

    /// Invalidate the queue's row measurements.
    pub(super) fn reset_review_list(&self, from_top: bool) {
        let review = &self.speaker_review;
        let offset = review.list.logical_scroll_top();
        review
            .list
            .reset_with_uniform_height(review.rows.len(), px(ROW_HEIGHT_HINT));
        if let Some(row) = self
            .editing_segment
            .as_deref()
            .and_then(|id| self.review_row(id))
        {
            review
                .list
                .splice_focusable(row..row + 1, [Some(self.reader_editor_focus.clone())]);
        }
        if !from_top {
            review.list.scroll_to(offset);
        }
    }

    pub(super) fn review_row(&self, segment_id: &str) -> Option<usize> {
        let detail = self.detail.as_ref()?;
        self.speaker_review.rows.iter().position(|index| {
            detail
                .segments
                .get(*index)
                .is_some_and(|segment| segment.id == segment_id)
        })
    }

    /// Opens the queue at this segment, or the first queued one after it.
    pub(super) fn show_review_from(&mut self, segment_id: &str) {
        let Some(index) = self
            .detail
            .as_ref()
            .and_then(|detail| detail.segments.iter().position(|s| s.id == segment_id))
        else {
            return;
        };
        let item_ix = self.speaker_review.rows.partition_point(|row| *row < index);
        self.speaker_review.list.scroll_to(ListOffset {
            item_ix,
            offset_in_item: px(0.),
        });
    }

    pub(super) fn set_review_filter(
        &mut self,
        filter: ReviewFilter,
        source: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let anchor = if filter == ReviewFilter::New && self.editing_segment.is_none() {
            None
        } else {
            self.review_anchor()
        };
        self.speaker_review.range_anchor = None;
        self.speaker_review.filter = filter;
        self.speaker_review.source = source;
        self.speaker_review.source_picker_open = false;
        self.speaker_review.current = None;
        self.speaker_review.kept = None;
        self.refresh_review_rows(anchor);
        cx.notify();
    }

    fn review_next(&mut self, segment_id: &str, cx: &mut Context<Self>) {
        let Some(next) = self.review_row(segment_id).map(|row| row + 1) else {
            return;
        };
        let Some(segment) = self.speaker_review.rows.get(next).and_then(|index| {
            self.detail
                .as_ref()?
                .segments
                .get(*index)
                .map(|segment| segment.id.clone())
        }) else {
            return;
        };
        self.speaker_review.current = Some(segment);
        self.speaker_review.list.scroll_to(ListOffset {
            item_ix: next,
            offset_in_item: px(0.),
        });
        self.suspend_playback_follow(cx);
        cx.notify();
    }

    /// Moves a continuous individual review to the next turn once the choice
    /// is durably queued. An open draft, changed navigation/editor, or a turn
    /// already in a pending group keeps the reader where it is.
    pub(super) fn advance_review_after_choice(
        &mut self,
        recording: &str,
        segment_id: &str,
        navigation: u64,
        from_editor: bool,
        cx: &mut Context<Self>,
    ) {
        if self.navigation_generation != navigation
            || self.area != Area::Library
            || !self.showing_review()
            || self.requested_recording.as_deref() != Some(recording)
        {
            return;
        }
        if from_editor {
            if self.editing_segment.as_deref() != Some(segment_id) {
                return;
            }
            if *self.edit_text.read(cx).value() != *self.edit_baseline {
                // Unsaved words stay in their open editor.
                return;
            }
        } else if self.editing_segment.is_some() {
            return;
        }
        let next = {
            let Some(detail) = self
                .detail
                .as_ref()
                .filter(|detail| detail.recording.id == recording)
            else {
                return;
            };
            let Some(current) = self.review_row(segment_id) else {
                return;
            };
            let rows = Rc::clone(&self.speaker_review.rows);
            (current + 1..rows.len()).find_map(|item| {
                let &index = rows.get(item)?;
                let segment = detail.segments.get(index)?;
                if self.segment_in_pending_group(recording, &segment.id)
                    || self.segment_has_active_individual_choice(recording, &segment.id)
                    || self.suggestion_decision_pending(recording, &segment.id)
                {
                    return None;
                }
                Some((item, segment.id.clone(), detail.text(index).to_owned()))
            })
        };
        let Some((item, next_id, next_words)) = next else {
            if from_editor {
                self.close_segment_editor(cx);
            }
            return;
        };
        self.open_segment_editor_for_review_choice(&next_id, &next_words, cx);
        self.speaker_review.current = Some(next_id);
        self.speaker_review.list.scroll_to(ListOffset {
            item_ix: item,
            offset_in_item: px(0.),
        });
        self.suspend_playback_follow(cx);
        cx.notify();
    }

    pub(super) fn review_content(
        &self,
        detail: &reader::Document,
        details: Option<Stateful<Div>>,
        cx: &mut Context<Self>,
    ) -> Div {
        let review = &self.speaker_review;
        let filters: Vec<_> = ReviewFilter::ALL
            .into_iter()
            .zip(review.counts)
            .map(|((filter, id, label), count)| {
                let source = review.source.clone();
                div().debug_selector(move || id.into()).child(
                    choice(id, format!("{label} {count}"), review.filter == filter)
                        .when(self.short_window, |button| button.px_1())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_review_filter(filter, source.clone(), cx)
                        })),
                )
            })
            .collect();
        let sources: Vec<_> = detail
            .tracks
            .iter()
            .filter(|track| {
                detail
                    .segments
                    .iter()
                    .any(|segment| segment.track_id.as_ref() == Some(&track.id))
            })
            .collect();
        let (primary_filters, secondary_filters): (Vec<_>, Vec<_>) = filters
            .into_iter()
            .enumerate()
            .partition(|(index, _)| *index < 3);
        let primary_filters = primary_filters
            .into_iter()
            .map(|(_, row)| row)
            .collect::<Vec<_>>();
        let secondary_filters = secondary_filters
            .into_iter()
            .map(|(_, row)| row)
            .collect::<Vec<_>>();
        let source_choice = if sources.len() > 1 {
            let options = std::iter::once((None, "All sources".to_owned()))
                .chain(
                    sources
                        .iter()
                        .map(|track| (Some(track.id.clone()), detail.source_name(Some(&track.id)))),
                )
                .collect::<Vec<_>>();
            let full_label = review
                .source
                .as_deref()
                .map(|id| detail.source_name(Some(id)))
                .unwrap_or_else(|| "All sources".to_owned());
            let picker_open = review.source_picker_open;
            let menu_options = options
                .iter()
                .enumerate()
                .map(|(index, (source, label))| {
                    let selected = review.source == *source;
                    let source = source.clone();
                    div()
                        .debug_selector(move || format!("review-source-option-{index}"))
                        .child(
                            quiet(("review-source-option", index), label.clone())
                                .w_full()
                                .justify_start()
                                .when(selected, |button| button.bg(rgb(ELEVATED)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_review_filter(
                                        this.speaker_review.filter,
                                        source.clone(),
                                        cx,
                                    );
                                })),
                        )
                        .into_any_element()
                })
                .collect::<Vec<_>>();
            let anchor_bounds = review.source_picker_bounds.clone();
            let paint_anchor = anchor_bounds.clone();
            Some(
                div()
                    .debug_selector(|| "review-source-picker".into())
                    .border_l_1()
                    .border_color(rgb(BORDER))
                    .pl_1()
                    .relative()
                    .child(
                        quiet("review-source-picker-control", full_label)
                            .when(self.short_window, |button| button.px_1())
                            .accessibility_label("Choose a recording source")
                            .on_prepaint(move |bounds, _, _| paint_anchor.set(bounds))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.speaker_review.source_picker_open =
                                    !this.speaker_review.source_picker_open;
                                cx.notify();
                            })),
                    )
                    .when(picker_open, |picker| {
                        picker.child(
                            deferred(
                                anchored()
                                    .anchor(Anchor::TopLeft)
                                    .position(anchor_bounds.get().bottom_left())
                                    .snap_to_window_with_margin(px(8.))
                                    .child(
                                        div()
                                            .debug_selector(|| "review-source-picker-menu".into())
                                            .occlude()
                                            .w(px(220.))
                                            .p_1()
                                            .flex()
                                            .flex_col()
                                            .gap_1()
                                            .bg(rgb(PANEL))
                                            .border_1()
                                            .border_color(rgb(BORDER))
                                            .rounded_md()
                                            .shadow_lg()
                                            .on_mouse_down_out(cx.listener(
                                                |this, _: &MouseDownEvent, _, cx| {
                                                    this.speaker_review.source_picker_open = false;
                                                    cx.notify();
                                                },
                                            ))
                                            .children(menu_options),
                                    ),
                            )
                            .with_priority(10),
                        )
                    }),
            )
        } else {
            None
        };
        let selected_only = review.selected_only;
        let count = self.selected_segments().map_or(0, HashSet::len);
        let selection = (count > 0 || review.selected_dropped > 0 || selected_only).then(|| {
            let mut summary = format!("{count} selected");
            if review.selected_hidden > 0 {
                summary.push_str(&format!(" · {} not shown here", review.selected_hidden));
            }
            if review.selected_dropped > 0 {
                summary.push_str(&format!(
                    " · {} no longer in this transcript",
                    review.selected_dropped
                ));
            }
            div()
                .debug_selector(|| "review-selection-bar".into())
                .flex_shrink_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_5()
                .when(!self.short_window, |bar| bar.py_1())
                .child(caption(summary))
                .when(count > 0 && !selected_only, |bar| {
                    bar.child(gated(
                        "review-selection",
                        button("review-selection", "Review selection")
                            .on_click(cx.listener(|this, _, _, cx| this.review_selection(cx))),
                        None,
                    ))
                })
                .when(selected_only, |bar| {
                    bar.child(gated(
                        "review-back-to-queue",
                        button("review-back-to-queue", "Back to queue")
                            .on_click(cx.listener(|this, _, _, cx| this.leave_selection(cx))),
                        None,
                    ))
                })
                .when(count > 0, |bar| {
                    bar.child(gated(
                        "review-clear-selection",
                        quiet("review-clear-selection", "Clear")
                            .accessibility_label("Clear the selection")
                            .on_click(cx.listener(|this, _, _, cx| this.clear_selected(cx))),
                        None,
                    ))
                })
        });
        let body = if review.rows.is_empty() {
            div()
                .debug_selector(|| "review-empty".into())
                .px_5()
                .py_3()
                 .child(caption(match review.filter {
                    ReviewFilter::New => "No new suggestions here. Choose Suggested to see earlier matches or To review to name more voices.",
                    ReviewFilter::Suggested => "No suggestions here. Choose To review, name a clear voice, then re-identify speakers.",
                    _ => "No speech matches this filter and search.",
                }).whitespace_normal())
                .into_any_element()
        } else {
            let rows = Rc::clone(&review.rows);
            let weak = cx.entity().downgrade();
            let recording = detail.recording.id.clone();
            list(review.list.clone(), move |i, _, cx| {
                weak.update(cx, |this, cx| {
                    let Some(detail) = this.detail.as_ref().filter(|d| d.recording.id == recording)
                    else {
                        return div().into_any_element();
                    };
                    let Some(&index) = rows.get(i) else {
                        return div().into_any_element();
                    };
                    if detail.segments.get(index).is_none() {
                        return div().into_any_element();
                    }
                    div()
                        .w_full()
                        .px_5()
                        .child(this.review_queue_row(detail, index, i + 1 < rows.len(), cx))
                        .into_any_element()
                })
                .unwrap_or_else(|_| div().into_any_element())
            })
            .flex_1()
            .min_h_0()
            .pb_5()
            .into_any_element()
        };
        let short = self.short_window;
        let more_label = if review.more_filters_open {
            "Less".to_owned()
        } else if ReviewFilter::ALL
            .iter()
            .skip(3)
            .any(|(filter, _, _)| *filter == review.filter)
        {
            let label = ReviewFilter::ALL
                .iter()
                .find(|(filter, _, _)| *filter == review.filter)
                .map(|(_, _, label)| *label)
                .unwrap_or("More");
            format!("More · {label}")
        } else {
            "More".to_owned()
        };
        let mut view = div()
            .debug_selector(|| "speaker-review".into())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden();
        if !selected_only {
            let controls = || {
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .px_5()
            };
            // A short window has no room for a line per group of controls.
            view = if short {
                view.child(
                    controls()
                        .debug_selector(|| "review-toolbar-filters".into())
                        .px_3()
                        .children(primary_filters)
                        .when_some(source_choice, |row, picker| row.child(picker))
                        .child(
                            div().debug_selector(|| "review-more-filters".into()).child(
                                choice(
                                    "review-more-filters",
                                    more_label.clone(),
                                    review.more_filters_open,
                                )
                                .px_1()
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.speaker_review.more_filters_open =
                                            !this.speaker_review.more_filters_open;
                                        cx.notify();
                                    },
                                )),
                            ),
                        )
                        .when(review.more_filters_open, |row| {
                            row.children(secondary_filters)
                        }),
                )
                .children(details)
            } else {
                view.child(
                    controls()
                        .debug_selector(|| "review-toolbar-filters".into())
                        .py_1()
                        .children(primary_filters)
                        .when_some(source_choice, |row, picker| row.child(picker))
                        .child(
                            div().debug_selector(|| "review-more-filters".into()).child(
                                choice(
                                    "review-more-filters",
                                    more_label.clone(),
                                    review.more_filters_open,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.speaker_review.more_filters_open =
                                            !this.speaker_review.more_filters_open;
                                        cx.notify();
                                    },
                                )),
                            ),
                        )
                        .when(review.more_filters_open, |row| {
                            row.children(secondary_filters)
                        }),
                )
                .children(details)
            };
        }
        view.children(selection)
            .child(self.batch_panel(&detail.recording.id, cx))
            // The rows keep some height however much sits above them.
            .child(
                div()
                    .debug_selector(|| "review-list".into())
                    .flex_1()
                    .min_h(px(if short { 48. } else { 96. }))
                    .flex()
                    .flex_col()
                    .child(body),
            )
    }

    /// A row control keeps its focus handle and painted bounds, so Tab can
    /// bring the actual focused button into view even on a tall row.
    pub(super) fn review_control(
        &self,
        segment: &str,
        selector: impl Into<String>,
        cx: &mut Context<Self>,
    ) -> ReviewControl {
        let selector = selector.into();
        let build = self
            .speaker_review
            .row_builds
            .borrow()
            .get(segment)
            .copied()
            .unwrap_or(0);
        let order = self.speaker_review.next_control_order.get();
        self.speaker_review.next_control_order.set(order + 1);
        let mut rows = self.speaker_review.row_controls.borrow_mut();
        let controls = rows.entry(segment.to_owned()).or_default();
        if let Some(control) = controls.iter().find(|control| control.selector == selector) {
            control.build.set(build);
            control.order.set(order);
            return control.clone();
        }
        let control = ReviewControl {
            selector,
            focus: cx.focus_handle(),
            bounds: Rc::new(Cell::new(Bounds::default())),
            build: Cell::new(build),
            order: Cell::new(order),
        };
        controls.push(control.clone());
        control
    }

    pub(super) fn tracked_review_control(control: &ReviewControl, button: Button) -> Button {
        let bounds = control.bounds.clone();
        let focus = control.focus.clone();
        button
            .track_focus(&control.focus)
            .on_prepaint(move |rect, window, _| {
                bounds.set(rect);
                if focus.is_focused(window) {
                    window.request_autoscroll(rect);
                }
            })
    }

    fn review_focus_spot(&self, window: &Window, cx: &App) -> Option<ReviewFocusSpot> {
        let focused = window.focused(cx)?;
        let rows = self.speaker_review.row_controls.borrow();
        rows.iter().find_map(|(segment, controls)| {
            if !controls.iter().any(|control| control.focus == focused) {
                return None;
            }
            Some(ReviewFocusSpot {
                item: self.review_row(segment)?,
            })
        })
    }

    fn registered_review_controls(
        &mut self,
        item: usize,
        cx: &mut Context<Self>,
    ) -> Option<(String, Vec<ReviewControl>)> {
        let (index, segment) = {
            let detail = self.detail.as_ref()?;
            let &index = self.speaker_review.rows.get(item)?;
            (index, detail.segments.get(index)?.id.clone())
        };
        let has_next = item + 1 < self.speaker_review.rows.len();
        let detail = self.detail.as_ref()?;
        let _ = self.review_queue_row(detail, index, has_next, cx);
        let controls = self.speaker_review.active_controls(&segment);
        (!controls.is_empty()).then_some((segment, controls))
    }

    fn focus_review_row_control(
        &mut self,
        item: usize,
        last: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((_, controls)) = self.registered_review_controls(item, cx) else {
            return false;
        };
        let Some(control) = (if last {
            controls.last()
        } else {
            controls.first()
        })
        .cloned() else {
            return false;
        };
        self.speaker_review.list.scroll_to(ListOffset {
            item_ix: item,
            offset_in_item: px(0.),
        });
        window.focus(&control.focus, cx);
        self.suspend_playback_follow(cx);
        cx.notify();
        true
    }

    /// Move to the next/previous focusable element, keeping review rows in
    /// queue order even when the list has not rendered the neighbouring row.
    pub(super) fn focus_step(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.review_focus_spot(window, cx);
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        let redirected = if !self.showing_review() || self.editing_segment.is_some() {
            false
        } else {
            let after = self.review_focus_spot(window, cx);
            if forward {
                match (before, after) {
                    (Some(before), None) => {
                        let next = before.item + 1;
                        next < self.speaker_review.rows.len()
                            && self.focus_review_row_control(next, false, window, cx)
                    }
                    (None, Some(after)) if after.item != 0 => {
                        self.focus_review_row_control(0, false, window, cx)
                    }
                    (Some(before), Some(after)) if after.item > before.item + 1 => {
                        self.focus_review_row_control(before.item + 1, false, window, cx)
                    }
                    _ => false,
                }
            } else {
                match (before, after) {
                    (Some(before), None) if before.item > 0 => {
                        self.focus_review_row_control(before.item - 1, true, window, cx)
                    }
                    (None, Some(after)) => {
                        let last = self.speaker_review.rows.len().saturating_sub(1);
                        after.item != last && self.focus_review_row_control(last, true, window, cx)
                    }
                    (Some(before), Some(after)) if after.item + 1 < before.item => {
                        self.focus_review_row_control(before.item - 1, true, window, cx)
                    }
                    _ => false,
                }
            }
        };
        if !redirected {
            let editor_key = window.focused(cx).and_then(|focused| {
                self.editor_focus
                    .borrow()
                    .iter()
                    .find_map(|(key, handle)| (handle == &focused).then(|| key.clone()))
            });
            if let Some(key) = editor_key {
                self.editor_scroll_request.replace(Some(key));
                cx.notify();
            }
            self.reveal_focused_row(window, cx);
        }
    }

    /// The speaker shown on a review row. The source is already in the row's
    /// leading metadata, so detected voices use a short human voice label.
    fn review_speaker_caption(
        &self,
        detail: &reader::Document,
        segment: &TranscriptSegment,
        index: usize,
    ) -> (String, bool, u32) {
        if !matches!(
            detail.speaker_provenance(index),
            ReaderSpeaker::AnonymousModel
        ) {
            return self.speaker_caption(detail, segment, index);
        }
        let Some(attribution) =
            detail.row_attributions[index].and_then(|index| detail.attributions.get(index))
        else {
            return ("Detected speaker".into(), false, MUTED);
        };
        let label = attribution
            .anonymous_speakers
            .iter()
            .map(|id| super::review_voice_label(id.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let label = if label.is_empty() {
            "Detected speaker".into()
        } else {
            label
        };
        let color = voice_color(
            attribution
                .anonymous_speakers
                .first()
                .map(String::as_str)
                .unwrap_or("unknown"),
        );
        (label, false, color)
    }

    /// Tab can move to a row's controls while they are outside the list.
    pub(super) fn reveal_focused_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.showing_review() {
            return;
        }
        let Some(focused) = window.focused(cx) else {
            return;
        };
        let Some((segment, bounds)) = ({
            let controls = self.speaker_review.row_controls.borrow();
            controls.iter().find_map(|(segment, controls)| {
                controls
                    .iter()
                    .find(|control| control.focus == focused)
                    .map(|control| (segment.clone(), control.bounds.get()))
            })
        }) else {
            return;
        };
        let shown = self.detail.as_ref().is_some_and(|detail| {
            self.speaker_review.rows.iter().any(|&index| {
                detail
                    .segments
                    .get(index)
                    .is_some_and(|item| item.id == segment)
            })
        });
        if !shown || bounds.size.height <= px(0.) {
            return;
        }
        let view = self.speaker_review.list.viewport_bounds();
        if view.size.height <= px(0.) {
            return;
        }
        let margin = px(4.);
        let top = view.top() + margin;
        let bottom = (view.bottom() - margin).max(top);
        let delta = if bounds.top() < top {
            bounds.top() - top
        } else if bounds.bottom() > bottom {
            bounds.bottom() - bottom
        } else {
            return;
        };
        if delta != px(0.) {
            self.speaker_review.list.scroll_by(delta);
            self.suspend_playback_follow(cx);
            cx.notify();
        }
    }

    fn review_queue_row(
        &self,
        detail: &reader::Document,
        index: usize,
        has_next: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let segment = &detail.segments[index];
        let id = segment.id.clone();
        self.speaker_review.begin_row(&id);
        let words = detail.text(index).to_owned();
        let state = self.review_state(detail, index);
        let (speaker, _, color) = self.review_speaker_caption(detail, segment, index);
        let (tag, tag_color) = state.tag();
        let me = self.row_marks_me(detail, index);
        let source = detail.source_name(segment.track_id.as_deref());
        let time = if detail.timing_confidence(index) == "source_local_only" {
            "Source only".into()
        } else {
            time_label(segment.start_ms)
        };
        let decided = matches!(
            state,
            ReviewState::Confirmed | ReviewState::Grouped | ReviewState::Unknown
        );
        let removed = (state == ReviewState::ProfileRemoved)
            .then_some("The named profile was removed. Listen and choose a speaker again.");
        let reason = removed
            .or_else(|| detail.speaker_notice(index))
            .or_else(|| {
                (!decided && segment.evidence["uncertain_speech"] == true)
                    .then_some("The words here are uncertain. Listen before naming.")
            });
        let suggestion = (state == ReviewState::Suggested)
            .then(|| self.speaker_review.suggestions.get(&id).cloned())
            .flatten();
        // A live suggestion speaks for the row; a saved comparison of the same
        // speech stays reachable without naming a second person.
        let live = self.rematch_candidate(&detail.recording.id, &id).is_some();
        let editing = self.editing_segment.as_deref() == Some(id.as_str());
        let pending_group = self.segment_in_pending_group(&detail.recording.id, &id);
        let identify_id = id.clone();
        let identify_words = words.clone();
        let next_id = id.clone();
        let select_id = id.clone();
        let select_recording = detail.recording.id.clone();
        let selected = self.is_selected(&id);
        let selected_only = self.speaker_review.selected_only;
        let identify = if editing {
            "Close"
        } else if decided {
            "Correct speaker"
        } else {
            "Identify speaker"
        };
        // Keep playback next to confirmation, even on short windows. The
        // editor owns playback when open, and queued choices can still play.
        let inline_play = live
            && !editing
            && detail.row_corrections[index].speaker.is_none()
            && !self.suggestion_decision_pending(&detail.recording.id, &id);
        let rematch = self.rematch_row(detail, index, inline_play, cx);
        let suggestion_row = suggestion.map(|suggestion| {
            let covered = match suggestion.segments {
                1 => "1 segment".into(),
                count => format!("{count} segments"),
            };
            let review_id = suggestion.id.clone();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when(!live, |row| {
                    row.child(caption(format!(
                        "Possible match: {}. This suggestion covers {covered}.",
                        self.named_with_me(&suggestion.profile, &suggestion.name)
                    )))
                })
                .child({
                    let selector = format!("review-suggested-{id}");
                    let control = self.review_control(&id, selector.clone(), cx);
                    let action = button(
                        selector.clone(),
                        if live {
                            "Review saved comparison"
                        } else {
                            "Review suggestion"
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.review_from_transcript(review_id.clone(), cx)
                    }));
                    gated(
                        selector,
                        Self::tracked_review_control(&control, action),
                        None,
                    )
                })
        });
        let mut actions = div()
            .debug_selector(move || format!("review-row-actions-{index}"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .max_w_full();
        let select_selector = format!("review-select-{id}");
        let select_control = self.review_control(&id, select_selector.clone(), cx);
        let select_action = choice(
            select_selector.clone(),
            match (selected, selected_only) {
                (true, true) => "Remove",
                (true, false) => "Selected ✓",
                (false, _) => "Select",
            },
            selected,
        )
        .accessibility_label(if selected {
            "Remove this segment from the selection"
        } else {
            "Add this segment to the selection"
        })
        .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
            this.select_review_segment(&select_id, &select_recording, event.modifiers().shift, cx);
        }));
        actions = actions.child(
            gated(
                select_selector,
                Self::tracked_review_control(&select_control, select_action),
                None,
            )
            .key_context("ReviewSelect"),
        );
        // The open editor has its own playback control.
        if !editing && !inline_play {
            let play_selector = format!("review-play-{id}");
            let play_control = self.review_control(&id, play_selector.clone(), cx);
            actions = actions.child(self.segment_playback_control(
                detail,
                segment,
                play_selector,
                Some(&play_control),
                None,
                cx,
            ));
        }
        // A pending group already names these turns; offer no second route.
        if !pending_group || editing {
            let identify_selector = format!("review-identify-{id}");
            let identify_control = self.review_control(&id, identify_selector.clone(), cx);
            let identify_action = button(identify_selector.clone(), identify).on_click(
                cx.listener(move |this, _, window, cx| {
                    if this.editing_segment.as_deref() == Some(identify_id.as_str()) {
                        this.close_segment_editor(cx);
                    } else {
                        this.open_segment_editor(&identify_id, &identify_words, window, cx);
                    }
                }),
            );
            actions = actions.child(gated(
                identify_selector,
                Self::tracked_review_control(&identify_control, identify_action),
                None,
            ));
        }
        if has_next {
            let next_selector = format!("review-next-{id}");
            let next_control = self.review_control(&id, next_selector.clone(), cx);
            let next_action = quiet(next_selector.clone(), "Next")
                .accessibility_label("Go to the next segment in this review")
                .on_click(cx.listener(move |this, _, _, cx| this.review_next(&next_id, cx)));
            actions = actions.child(gated(
                next_selector,
                Self::tracked_review_control(&next_control, next_action),
                None,
            ));
        }
        let source_selector = format!("review-row-source-{index}-{source}");
        let metadata = div()
            .debug_selector(move || format!("review-row-meta-{index}"))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(caption(format!("{time} · {source}")).debug_selector(move || source_selector))
            .child(
                div()
                    .id(("review-speaker", index))
                    .debug_selector(move || format!("review-speaker-{index}"))
                    .role(Role::Label)
                    .aria_label(me_view::spoken_name(&speaker, me))
                    .min_w_0()
                    .max_w_full()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(color))
                    .child(speaker),
            )
            .when(me, |line| {
                line.child(me_view::me_mark(format!("review-me-{index}")))
            })
            .child(
                div()
                    .debug_selector(move || format!("review-state-{index}-{state:?}"))
                    .child(status_tag(tag, tag_color)),
            );
        let text = div()
            .debug_selector(move || format!("review-row-text-{index}"))
            .max_w(px(PROSE_WIDTH))
            .min_w_0()
            .text_size(px(14.))
            .line_height(px(21.))
            .child(
                gpui_base::SelectableText::new(format!("review-text-{id}"), words)
                    .document_order(index as u64),
            );
        let wide = self.group_width >= px(WIDE_ROW_GROUP_WIDTH);
        let mut row = div()
            .debug_selector(move || format!("review-row-{index}"))
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .py_3()
            .when(live && self.short_window, |row| row.py_1().gap_1())
            .border_b_1()
            .border_color(rgb(BORDER))
            .when(
                self.conversation.active_row == Some(index)
                    || self.speaker_review.current.as_ref() == Some(&id),
                |row| row.bg(rgb(PLAYING_TINT)),
            )
            .child(metadata);
        if wide {
            row = row
                .child(
                    div()
                        .debug_selector(move || format!("review-row-main-{index}"))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_start()
                        .gap_3()
                        .child(text.flex_1().min_w_0())
                        .child(actions),
                )
                .children(reason.map(caption))
                .children(
                    (selected || selected_only)
                        .then(|| self.short_turn_label(segment, index))
                        .flatten(),
                )
                .children(rematch)
                .children(suggestion_row);
        } else {
            row = row
                .child(text)
                .children(reason.map(caption))
                .children(
                    (selected || selected_only)
                        .then(|| self.short_turn_label(segment, index))
                        .flatten(),
                )
                .children(rematch)
                .children(suggestion_row)
                .child(actions);
        }
        row.children(self.queue_decision_note(detail, &segment.id, index, cx))
            .children(self.edit_blocked_note(&segment.id, index, cx))
            .when(editing, |row| {
                row.child(self.segment_editor(
                    detail,
                    segment,
                    &detail.row_corrections[index],
                    None,
                    cx,
                ))
            })
    }
}
