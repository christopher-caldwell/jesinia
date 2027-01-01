//! Short turns a person named together can teach as one example when they are
//! one uninterrupted stretch of that person alone on one original source.
use super::eligibility::ExampleAudioSpan;
use super::linked_example::JoinGuard;
use super::*;
use crate::recording_work::{RecordingWorkLease, finish_recording_work};
use crate::voice_review::{competing_speech, other_source_voices};
use jesinia_domain::reconciliation::{SpeakerEvidence, reconcile};
use std::sync::atomic::{AtomicBool, Ordering};

/// The longest silence between two turns that still counts as one stretch.
const JOIN_MAX_GAP_MS: i64 = 1_000;

/// One short turn and the decision that named it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Member {
    pub turn: ReviewedTurn,
    pub decision_id: String,
}

/// Turns that were put together, so their shared example is counted once.
#[derive(Debug, Clone)]
pub struct JoinedTurns {
    /// In transcript order.
    pub segment_ids: Vec<String>,
    /// Cancellation stopped this join before it saved anything.
    pub stopped: bool,
}

struct Attempt {
    outcome: TeachingOutcome,
    stopped: bool,
}

/// The source and the interval on it, or why the turns can't teach as one.
type Prepared = Result<(AudioTrack, i64, i64), TeachingSkip>;

/// The source interval these turns cover, if they can teach as one. `TooShort`
/// means nothing else is wrong yet and another turn could still be added.
pub(super) fn joined_interval<E: ExampleAudioSpan>(
    detail: &RecordingDetail,
    members: &[Member],
    profile_id: &str,
    examples: &[E],
) -> Result<(i64, i64), TeachingSkip> {
    let mut positions = Vec::with_capacity(members.len());
    for member in members {
        let id = member.turn.segment_id();
        let position = detail
            .segments
            .iter()
            .position(|segment| segment.id == id)
            .ok_or(TeachingSkip::NotCurrent)?;
        if !super::assign_teach::decision_still_stands(detail, id, &member.decision_id, profile_id)
        {
            return Err(TeachingSkip::AssignmentChanged);
        }
        if !member.turn.still_shows(detail, &detail.segments[position]) {
            return Err(TeachingSkip::TurnChanged);
        }
        positions.push(position);
    }
    joined_interval_for_positions(detail, &positions, profile_id, examples)
}

/// The same interval for turns already at these Current transcript positions,
/// without requiring saved decisions. Preflight uses this before naming.
pub(super) fn joined_interval_for_positions<E: ExampleAudioSpan>(
    detail: &RecordingDetail,
    positions: &[usize],
    profile_id: &str,
    examples: &[E],
) -> Result<(i64, i64), TeachingSkip> {
    if positions.windows(2).any(|pair| pair[0] + 1 != pair[1]) {
        return Err(TeachingSkip::NotContiguous);
    }
    let turns: Option<Vec<_>> = positions
        .iter()
        .map(|index| detail.segments.get(*index))
        .collect();
    let turns = turns.ok_or(TeachingSkip::NotCurrent)?;
    let first = turns.first().ok_or(TeachingSkip::NotCurrent)?;
    let track = detail
        .tracks
        .iter()
        .find(|track| {
            Some(&track.id) == first.track_id.as_ref()
                && track.recording_id == detail.recording.id
                && track.available
                && !track.path.is_empty()
                && track.kind != TrackKind::Playback
        })
        .ok_or(TeachingSkip::NoAudioSource)?;

    let mut bounds: Option<(i64, i64)> = None;
    for turn in &turns {
        if turn.recording_id != detail.recording.id || turn.track_id != first.track_id {
            return Err(TeachingSkip::NotContiguous);
        }
        let (start, end) =
            crate::reliable_local_bounds(turn, track).ok_or(TeachingSkip::UnreliableTiming)?;
        bounds = match bounds {
            None => Some((start, end)),
            Some((_, previous)) if start < previous => {
                return Err(TeachingSkip::OverlappingSpeech);
            }
            Some((_, previous)) if start - previous > JOIN_MAX_GAP_MS => {
                return Err(TeachingSkip::NotContiguous);
            }
            Some((from, _)) => Some((from, end)),
        };
    }
    let (start_ms, end_ms) = bounds.ok_or(TeachingSkip::NotCurrent)?;
    if end_ms - start_ms > 30_000 {
        return Err(TeachingSkip::TooLong);
    }

    let offset = track
        .meeting_offset_ms()
        .ok_or(TeachingSkip::UnreliableTiming)?;
    let span = (start_ms + offset, end_ms + offset);
    let inside = |other: (i64, i64)| other.0 < span.1 && other.1 > span.0;
    let other_overlaps = |other: &TranscriptSegment| {
        if let Some(other_span) = crate::playback::recording_interval(other) {
            return inside(other_span);
        }
        let Some(other_track) = other.track_id.as_ref().and_then(|id| {
            detail.tracks.iter().find(|candidate| {
                &candidate.id == id && candidate.recording_id == detail.recording.id
            })
        }) else {
            return true;
        };
        let Ok((other_start, other_end)) = crate::segment_source_bounds(other, other_track) else {
            return true;
        };
        if other_track.id == track.id {
            return other_start < end_ms && other_end > start_ms;
        }
        let Some(other_offset) = other_track.meeting_offset_ms() else {
            return true;
        };
        let (Some(other_start), Some(other_end)) = (
            other_start.checked_add(other_offset),
            other_end.checked_add(other_offset),
        ) else {
            return true;
        };
        inside((other_start, other_end))
    };
    if detail
        .segments
        .iter()
        .enumerate()
        .any(|(index, other)| !positions.contains(&index) && other_overlaps(other))
    {
        return Err(TeachingSkip::OverlappingSpeech);
    }

    // A full valid detection run with same-speaker turns up to one second apart
    // and no detected speech in the gap is eligible. That pause is not proof of
    // literal silence; only detected speech, and all selected turns, matter.
    let selected = crate::current_speaker_runs(detail, None)
        .remove(&track.id)
        .filter(|selected| selected.full)
        .ok_or(TeachingSkip::VoiceUnconfirmed)?;
    let intervals = selected
        .teaching_intervals(track)
        .ok_or(TeachingSkip::DamagedDetection)?;
    let mut voices = intervals
        .iter()
        .filter(|voice| inside((voice.start_ms, voice.end_ms)))
        .map(|voice| &voice.speaker);
    if let Some(voice) = voices.next()
        && voices.any(|other| other != voice)
    {
        return Err(TeachingSkip::SeveralVoices);
    }
    for turn in &turns {
        if reconcile(std::slice::from_ref(*turn), intervals)
            .first()
            .is_none_or(|found| found.speaker_evidence != SpeakerEvidence::OneVoice)
        {
            return Err(TeachingSkip::VoiceUnconfirmed);
        }
    }

    let others = other_source_voices(detail, &track.id);
    if others.spans.iter().any(|other| inside(*other))
        || turns
            .iter()
            .any(|turn| competing_speech(detail, turn, &others.spans))
    {
        // Turns of one group don't overlap, so any competing speech is foreign.
        return Err(TeachingSkip::OverlappingSpeech);
    }
    if others.unverifiable {
        return Err(TeachingSkip::OtherSourceUnverifiable);
    }
    let segment_ids: Vec<&str> = turns.iter().map(|turn| turn.id.as_str()).collect();
    if examples.iter().any(|example| {
        example.profile_id() != profile_id
            && !example.retired_by(profile_id, &segment_ids)
            && example.recording_id() == detail.recording.id.as_str()
            && example.track_id() == track.id.as_str()
            && example.start_ms() < end_ms
            && example.end_ms() > start_ms
    }) {
        return Err(TeachingSkip::VerifiedForSomeoneElse);
    }
    if turns.len() < 2 || end_ms - start_ms < 3_000 {
        return Err(TeachingSkip::TooShort);
    }
    Ok((start_ms, end_ms))
}

/// Candidate groups from transcript metadata alone, for retry when the full
/// transcript or examples can't be read. Retrying rechecks the full detail.
fn adjacent_groups(short: &[Member]) -> Vec<Vec<Member>> {
    let mut ordered = short.to_vec();
    ordered.sort_by(|a, b| {
        let a = a.turn.segment();
        let b = b.turn.segment();
        (a.start_ms.is_none(), a.start_ms, a.ordinal, a.id.as_str()).cmp(&(
            b.start_ms.is_none(),
            b.start_ms,
            b.ordinal,
            b.id.as_str(),
        ))
    });
    let adjacent = |previous: &Member, next: &Member| {
        let previous = previous.turn.segment();
        let next = next.turn.segment();
        let (Some(previous_end), Some(next_start)) = (previous.end_ms, next.start_ms) else {
            return false;
        };
        previous.recording_id == next.recording_id
            && previous.track_id.is_some()
            && previous.track_id == next.track_id
            && previous.ordinal + 1 == next.ordinal
            && next_start >= previous_end
            && next_start - previous_end <= JOIN_MAX_GAP_MS
    };
    let mut groups: Vec<Vec<Member>> = vec![];
    for member in ordered {
        let joins = groups.last().is_some_and(|group| {
            let within_limit = group.first().is_some_and(|first| {
                first
                    .turn
                    .segment()
                    .start_ms
                    .zip(member.turn.segment().end_ms)
                    .is_some_and(|(start, end)| end - start <= 30_000)
            });
            within_limit
                && group
                    .last()
                    .is_some_and(|previous| adjacent(previous, &member))
        });
        if joins && let Some(group) = groups.last_mut() {
            group.push(member);
        } else {
            groups.push(vec![member]);
        }
    }
    groups
}

/// Put one outcome on every named row of the group.
fn put_group_outcome(
    rows: &mut [BatchTurn],
    group: &[Member],
    mut outcome: impl FnMut(&Member) -> TeachingOutcome,
) {
    for row in rows.iter_mut() {
        if let BatchTurnOutcome::Named(result) = &mut row.outcome
            && let Some(member) = group
                .iter()
                .find(|member| member.turn.segment_id() == row.segment_id)
        {
            result.teaching = outcome(member);
        }
    }
}

/// Whether metadata alone leaves open that a group can teach as one example.
fn plausibly_joinable(group: &[Member]) -> bool {
    let (Some(first), Some(last)) = (group.first(), group.last()) else {
        return false;
    };
    group.len() >= 2
        && first
            .turn
            .segment()
            .start_ms
            .zip(last.turn.segment().end_ms)
            .is_some_and(|(start, end)| (3_000..=30_000).contains(&(end - start)))
}

/// Keep saved names and make every plausibly joinable short group retryable
/// when grouping couldn't read what it needs. Other rows keep their skip.
fn retry_groups(rows: &mut [BatchTurn], short: &[Member], profile_id: &str, reason: &str) {
    for group in adjacent_groups(short) {
        if !plausibly_joinable(&group) {
            continue;
        }
        put_group_outcome(rows, &group, |member| TeachingOutcome::Retryable {
            retry: Box::new(TeachingRetry::joined(member, profile_id, &group)),
            reason: reason.to_owned(),
        });
    }
}

/// Split short turns into the longest usable stretches, in transcript order.
/// Service grouping and preflight share this partition rule.
pub(super) fn partition_short_groups<T>(
    mut short: Vec<T>,
    mut key: impl FnMut(&T) -> Option<usize>,
    mut usable: impl FnMut(&[T]) -> Result<(), TeachingSkip>,
) -> Vec<Vec<T>> {
    short.sort_by_key(|item| key(item));
    let mut groups = vec![];
    let mut group: Vec<T> = vec![];
    for item in short {
        group.push(item);
        if matches!(usable(&group), Ok(()) | Err(TeachingSkip::TooShort)) {
            continue;
        }
        if let Some(item) = group.pop() {
            let finished = std::mem::replace(&mut group, vec![item]);
            if usable(&finished).is_ok() {
                groups.push(finished);
            }
        }
    }
    if usable(&group).is_ok() {
        groups.push(group);
    }
    groups
}

/// Split short turns into the longest usable stretches, in transcript order.
fn joinable_groups(
    detail: &RecordingDetail,
    short: Vec<Member>,
    profile_id: &str,
    examples: &[VoiceExample],
) -> Vec<Vec<Member>> {
    partition_short_groups(
        short,
        |member| {
            detail
                .segments
                .iter()
                .position(|segment| segment.id == member.turn.segment_id())
        },
        |group| joined_interval(detail, group, profile_id, examples).map(|_| ()),
    )
}

impl SpeakerService {
    /// Teach whichever of these newly named short turns belong together, and
    /// put the result on each of their rows. Rows that join nothing keep
    /// `TooShort`. A failed read leaves saved names and retryable rows.
    pub(super) async fn join_short_turns(
        &self,
        rows: &mut [BatchTurn],
        short: Vec<Member>,
        profile_id: &str,
        cancel: &Arc<AtomicBool>,
    ) -> Vec<JoinedTurns> {
        if short.len() < 2 {
            return vec![];
        }
        let recording = short[0].turn.recording_id().to_owned();
        let detail = match self.library.detail(&recording).await {
            Ok(Some(detail)) => detail,
            Ok(None) => {
                retry_groups(
                    rows,
                    &short,
                    profile_id,
                    "The transcript could not be read to check nearby short turns. Retry teaching.",
                );
                return vec![];
            }
            Err(error) => {
                eprintln!("Could not read the transcript to check nearby short turns: {error}");
                retry_groups(
                    rows,
                    &short,
                    profile_id,
                    "The transcript could not be read to check nearby short turns. Retry teaching.",
                );
                return vec![];
            }
        };
        let examples = match self.queries.examples(None).await {
            Ok(examples) => examples,
            Err(error) => {
                eprintln!(
                    "Could not read saved voice examples to check nearby short turns: {error}"
                );
                retry_groups(
                    rows,
                    &short,
                    profile_id,
                    "Saved voice examples could not be read to check nearby short turns. Retry teaching.",
                );
                return vec![];
            }
        };
        let mut joined = vec![];
        for group in joinable_groups(&detail, short, profile_id, &examples) {
            let segment_ids: Vec<String> = group
                .iter()
                .map(|member| member.turn.segment_id().to_owned())
                .collect();
            // One attempt speaks for the whole group.
            let attempt = self
                .teach_joined(&group, &group[0], profile_id, cancel.clone())
                .await;
            put_group_outcome(rows, &group, |member| attempt.outcome.for_member(member));
            joined.push(JoinedTurns {
                segment_ids,
                stopped: attempt.stopped,
            });
        }
        joined
    }

    /// One extraction and one checked write for the whole group. `member` owns
    /// the retry, if one is needed.
    async fn teach_joined(
        &self,
        group: &[Member],
        member: &Member,
        profile_id: &str,
        cancel: Arc<AtomicBool>,
    ) -> Attempt {
        let retry = TeachingRetry::joined(member, profile_id, group);
        let failed = |reason: String, stopped: bool| Attempt {
            outcome: TeachingOutcome::Retryable {
                retry: Box::new(retry.clone()),
                reason,
            },
            stopped,
        };
        if cancel.load(Ordering::SeqCst) {
            return failed(STOPPED.into(), true);
        }
        let recording = member.turn.recording_id();
        let lease = match self.admission.admit(recording).await {
            Ok(lease) => lease,
            Err(error) => return failed(error.to_string(), false),
        };
        let service = self.clone();
        let members = group.to_vec();
        let person = profile_id.to_owned();
        let stop = cancel.clone();
        let (cancelled, waiter) = tokio::sync::oneshot::channel::<()>();
        let result = finish_recording_work(lease, move |lease| async move {
            service
                .extract_joined(members, person, lease, stop, cancelled)
                .await
        })
        .await;
        drop(waiter);
        match result {
            Ok(Ok(outcome)) => Attempt {
                outcome,
                stopped: false,
            },
            Ok(Err(reason)) => failed(reason, cancel.load(Ordering::SeqCst)),
            Err(error) => failed(error.to_string(), false),
        }
    }

    async fn prepare_joined(
        &self,
        members: &[Member],
        profile_id: &str,
    ) -> Result<Prepared, String> {
        let recording = members[0].turn.recording_id();
        let Some(detail) = self
            .library
            .detail(recording)
            .await
            .map_err(|error| error.to_string())?
        else {
            return Ok(Err(TeachingSkip::NotCurrent));
        };
        let examples = self
            .queries
            .examples(None)
            .await
            .map_err(|error| error.to_string())?;
        let interval = joined_interval(&detail, members, profile_id, &examples);
        Ok(interval.and_then(|(start_ms, end_ms)| {
            members[0]
                .turn
                .source()
                .filter(|track| track.duration_ms.is_none_or(|duration| end_ms <= duration))
                .map(|track| (track.clone(), start_ms, end_ms))
                .ok_or(TeachingSkip::UnreliableTiming)
        }))
    }

    async fn extract_joined(
        &self,
        members: Vec<Member>,
        profile_id: String,
        lease: Arc<dyn RecordingWorkLease>,
        cancel: Arc<AtomicBool>,
        cancelled: tokio::sync::oneshot::Sender<()>,
    ) -> Result<TeachingOutcome, String> {
        let stopped = || cancel.load(Ordering::SeqCst) || cancelled.is_closed();
        let text = |error: &dyn std::fmt::Display| error.to_string();
        let (track, start_ms, end_ms) = match self.prepare_joined(&members, &profile_id).await? {
            Ok(prepared) => prepared,
            Err(skip) => return Ok(TeachingOutcome::Skipped(skip)),
        };
        let model = self
            .models
            .selection()
            .await
            .map_err(|e| text(&e))?
            .embedding;
        let heard = enrollment::source_file(self.source_files.as_ref(), &track)
            .await
            .map_err(|e| text(&e))?;
        lease.verify().await.map_err(|e| text(&e))?;
        if stopped() {
            return Err(STOPPED.into());
        }
        let output = self
            .engine
            .embed(&EmbeddingRequest {
                track: track.clone(),
                start_ms,
                end_ms,
                model,
                yields_to_dictation: false,
            })
            .await
            .map_err(|e| text(&e))?;
        if stopped() {
            return Err(STOPPED.into());
        }
        lease.verify().await.map_err(|e| text(&e))?;
        let recording_id = track.recording_id.clone();
        let example = VoiceExample {
            id: enrollment::example_id(
                &profile_id,
                &recording_id,
                &track.id,
                (start_ms, end_ms),
                &output.model,
                &output.revision,
            ),
            profile_id,
            recording_id,
            track_id: track.id.clone(),
            start_ms,
            end_ms,
            model: output.model,
            revision: output.revision,
            capture_domain: format!("{:?}", track.kind).to_lowercase(),
            vector: output.vector,
            verified_at: now(),
        };
        let write = LinkedExample {
            turns: members
                .iter()
                .map(|member| ExampleSource {
                    segment_id: member.turn.segment_id().into(),
                    decision_id: member.decision_id.clone(),
                })
                .collect(),
            example,
            track,
        };
        let guard = JoinGuard {
            members: &members,
            files: self.source_files.as_ref(),
            sha256: &heard.sha256,
            cancel: &cancel,
            waiter: &cancelled,
        };
        match self.joins.save_joined(&write, &guard).await {
            Ok(LinkedSave::Saved(example)) => Ok(TeachingOutcome::Saved(example.into())),
            Ok(LinkedSave::AlreadyPresent(example)) => {
                Ok(TeachingOutcome::AlreadyPresent(example.into()))
            }
            Err(error) => Err(error.to_string()),
        }
    }

    pub(super) async fn retry_joined(&self, retry: &TeachingRetry) -> TeachingOutcome {
        let (group, member, profile_id) = retry.group();
        self.teach_joined(group, member, profile_id, Arc::default())
            .await
            .outcome
    }
}

const STOPPED: &str = "Stopped before the voice example was saved";
