//! A read-only comparison of one recording's existing transcript against the
//! verified voices, for review. It never transcribes and saves nothing; the
//! service holds no port that could do either. Choosing which speech to compare
//! is separate from automatic recognition and never changes it.
use super::eligibility::ExampleAudioSpan;
use super::*;
use crate::audio_locations::AudioFileIdentity;
use crate::recording_work::{RecordingAdmissionError, RecordingWorkQueries, finish_recording_work};
use jesinia_domain::recognition::{
    ReviewCandidate, ReviewComparison, compare_for_review, embedding_identity,
};
use jesinia_domain::reconciliation::{SpeakerEvidence, reconcile};
use jesinia_domain::{corrections, stable_id};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone)]
pub struct RematchInput {
    pub recording_id: String,
    /// Set to stop the pass. A cancelled pass returns no rows.
    pub cancel: Arc<AtomicBool>,
}
/// Why a Current segment was not compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RematchSkip {
    /// A person, Unknown or a group was already chosen for this speech.
    HumanDecision,
    /// A suggestion for this speech was rejected.
    RejectedSuggestion,
    /// This speech is already a verified voice clip.
    AlreadyVerified,
    NoAudioSource,
    SourceRemoved,
    UnresolvedTiming,
    /// Shorter than 3 seconds or longer than 30.
    OutsideClipLength,
    /// No speaker detection covers the whole source.
    SpeakersNotAnalyzed,
    SpeakerAnalysisDamaged,
    NoVoice,
    PartialCoverage,
    SeveralVoices,
    OverlappingVoices,
    /// Other transcribed or detected speech shares this time.
    CompetingSpeech,
    /// Another source's speaker detection is damaged or can't be placed in
    /// time, so it can't show that this speech is alone.
    OtherSourceUnverifiable,
    /// The audio file is missing or no longer the one that was analyzed.
    SourceChanged,
    EmbeddingFailed,
}
/// What was compared. A save keeps this without the voice data.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RematchEvidence {
    /// The same audio and voice model give the same id on every pass.
    pub id: String,
    pub recording_id: String,
    pub track_id: String,
    /// Times on the source.
    pub start_ms: i64,
    pub end_ms: i64,
    pub source_sha256: String,
    pub transcription_run_id: String,
    pub speaker_run_id: String,
    /// The embedding's vector space and revision.
    pub model: String,
    pub revision: String,
    /// Changes when a verified clip for this model changes, including one from
    /// this recording.
    pub reference_fingerprint: String,
}
#[derive(Debug, Clone)]
pub enum RematchOutcome {
    /// Holds a suggested name exactly when the comparison is not unresolved.
    Compared {
        evidence: Box<RematchEvidence>,
        comparison: Box<ReviewComparison>,
    },
    Skipped(RematchSkip),
}
#[derive(Debug, Clone)]
pub struct RematchRow {
    pub segment_id: String,
    pub outcome: RematchOutcome,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RematchCounts {
    pub suggested: usize,
    pub unresolved: usize,
    pub skipped: usize,
}
#[derive(Debug, Clone)]
pub struct RematchReport {
    /// A new id for each pass, so saving one twice keeps one copy.
    pub pass_id: String,
    pub recording_id: String,
    pub transcript_revision: i64,
    /// One row for each Current segment, in transcript order.
    pub rows: Vec<RematchRow>,
    pub counts: RematchCounts,
    /// Replaced segments holding a human choice that has no timing, so it can't
    /// be matched to Current speech.
    pub unplaced_human_decisions: Vec<String>,
    pub(super) sealed: SealedRematch,
}
operation_error!(RematchError,sources{Persistence:PersistenceError=>"persistence",Model:CapabilityError=>"model",Admission:RecordingAdmissionError=>"recording_admission",RecordingWork:RecordingWorkError=>"recording_work_ownership",Invalid:ValidationError=>"invalid_input"},values{NotFound=>"not_found",ModelUnavailable=>"model_unavailable",EmbeddingFailed=>"embedding_failed",EmbeddingMismatch=>"embedding_mismatch",Cancelled=>"cancelled",Conflict=>"conflict"});

/// The ports a pass reads through. None of them can transcribe or write.
pub struct RematchDependencies {
    pub library: Arc<dyn LibraryQueries>,
    pub speakers: Arc<dyn SpeakerQueries>,
    pub embeddings: Arc<dyn VoiceEmbeddings>,
    pub models: Arc<dyn LocalModels>,
    pub ownership: Arc<dyn RecordingWorkOwnership>,
    pub work: Arc<dyn RecordingWorkQueries>,
    pub files: Arc<dyn AudioFileIdentityReader>,
    pub history: Arc<dyn RematchHistoryQueries>,
}

#[derive(Clone)]
pub struct RematchService {
    library: Arc<dyn LibraryQueries>,
    speakers: Arc<dyn SpeakerQueries>,
    embeddings: Arc<dyn VoiceEmbeddings>,
    models: Arc<dyn LocalModels>,
    admission: RecordingWorkAdmission,
    files: Arc<dyn AudioFileIdentityReader>,
    history: Arc<dyn RematchHistoryQueries>,
}

/// The retained records a pass reads, loaded together.
pub(super) struct Records {
    pub detail: RecordingDetail,
    pub examples: Vec<VoiceExample>,
    pub suggestions: Vec<SpeakerSuggestion>,
}
impl Records {
    pub(super) fn fingerprint(&self) -> Result<String, ValidationError> {
        let runs: Vec<_> = self
            .detail
            .runs
            .iter()
            .filter(|run| run.kind == "diarization")
            .collect();
        digest(&(
            self.detail.transcript_revision,
            &self.detail.tracks,
            &self.detail.segments,
            &self.detail.corrections,
            runs,
            &self.examples,
            &self.suggestions,
        ))
    }
}
/// The selected speaker detection of one source, decoded and checked once.
pub(super) struct SourceSpeakers {
    run_id: String,
    /// False for a bounded run.
    full: bool,
    /// Absent when the run is damaged or its source can't be placed in time.
    intervals: Option<Vec<SpeakerInterval>>,
}
pub(super) fn source_speakers(detail: &RecordingDetail) -> BTreeMap<String, SourceSpeakers> {
    crate::current_speaker_runs(detail, None)
        .into_iter()
        .filter_map(|(track_id, selected)| {
            let track = detail
                .tracks
                .iter()
                .find(|track| track.id == track_id && track.kind != TrackKind::Playback)?;
            let speakers = SourceSpeakers {
                run_id: selected.run.id.clone(),
                full: selected.full,
                intervals: selected.teaching_intervals(track).map(<[_]>::to_vec),
            };
            Some((track_id, speakers))
        })
        .collect()
}
/// One segment whose speech may be compared.
pub(super) struct Window {
    row: usize,
    pub track: AudioTrack,
    pub start_ms: i64,
    pub end_ms: i64,
    pub transcription_run_id: String,
    pub speaker_run_id: String,
}
fn digest(value: &impl serde::Serialize) -> Result<String, ValidationError> {
    let bytes = serde_json::to_vec(value).map_err(|e| ValidationError(e.to_string()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}
fn overlapping(first: (i64, i64), second: (i64, i64)) -> bool {
    first.0 < second.1 && first.1 > second.0
}
fn meeting_span(segment: &TranscriptSegment) -> Option<(i64, i64)> {
    Some((segment.start_ms?, segment.end_ms?))
}
fn check_cancel(cancel: &AtomicBool) -> Result<(), RematchError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(RematchError::Cancelled("The comparison was stopped".into()));
    }
    Ok(())
}
fn changed() -> RematchError {
    RematchError::Conflict("The recording or voice evidence changed. Compare again".into())
}

fn embedding_failure_message(error: &CapabilityError) -> String {
    let message = error.to_string();
    let lower = message.to_lowercase();
    if lower.contains("model") && (lower.contains("busy") || lower.contains("lease")) {
        "Another task is using the model. Try again when it finishes.".into()
    } else {
        message
    }
}

impl RematchService {
    pub fn new(dependencies: RematchDependencies) -> Self {
        let RematchDependencies {
            library,
            speakers,
            embeddings,
            models,
            ownership,
            work,
            files,
            history,
        } = dependencies;
        Self {
            library,
            speakers,
            embeddings,
            models,
            admission: RecordingWorkAdmission::new(ownership, work),
            files,
            history,
        }
    }

    pub async fn rematch(&self, input: RematchInput) -> Result<RematchReport, RematchError> {
        check_cancel(&input.cancel)?;
        let lease = self.admission.admit(&input.recording_id).await?;
        let follows = self
            .history
            .latest_rematch_passes(&input.recording_id)
            .await?
            .into_iter()
            .next()
            .map(|pass| pass.pass_id);
        let records = self.records(&input.recording_id).await?;
        let before = records.fingerprint()?;
        let (replaced, unplaced_human_decisions) = self.replaced_decisions(&records.detail).await?;

        let speakers = source_speakers(&records.detail);
        let mut rows = vec![];
        let mut windows = vec![];
        for segment in &records.detail.segments {
            let skip = match window(
                &records.detail,
                &records.suggestions,
                &records.examples,
                &replaced,
                &speakers,
                segment,
            ) {
                Ok(mut window) => {
                    window.row = rows.len();
                    windows.push(window);
                    // Replaced below once the speech has been compared.
                    RematchSkip::EmbeddingFailed
                }
                Err(skip) => skip,
            };
            rows.push(RematchRow {
                segment_id: segment.id.clone(),
                outcome: RematchOutcome::Skipped(skip),
            });
        }

        let mut voice = None;
        let mut used_sources = vec![];
        if !windows.is_empty() {
            let model = self.models.selection().await?.embedding;
            let revision = self.ready_revision(&model).await?;
            let (space, space_revision) =
                embedding_identity(&model, &revision).ok_or_else(|| {
                    RematchError::ModelUnavailable(format!(
                        "The voice model {model} can't be used for review"
                    ))
                })?;
            let mut references: Vec<_> = records
                .examples
                .iter()
                .filter(|e| e.model == space && e.revision == space_revision)
                .collect();
            references.sort_by(|a, b| a.id.cmp(&b.id));
            let reference_fingerprint = digest(&("rematch-references-v1", references))?;
            let offsets: BTreeMap<String, i64> = records
                .detail
                .tracks
                .iter()
                .filter_map(|track| Some((track.id.clone(), track.meeting_offset_ms()?)))
                .collect();
            let mut sources = BTreeMap::<String, Option<AudioFileIdentity>>::new();
            let mut compared = 0usize;
            let mut failure = None;
            for window in windows {
                check_cancel(&input.cancel)?;
                if !sources.contains_key(&window.track.id) {
                    let identity = enrollment::source_file(&*self.files, &window.track)
                        .await
                        .ok();
                    sources.insert(window.track.id.clone(), identity);
                }
                let Some(source) = &sources[&window.track.id] else {
                    rows[window.row].outcome = RematchOutcome::Skipped(RematchSkip::SourceChanged);
                    continue;
                };
                let request = EmbeddingRequest {
                    track: window.track.clone(),
                    start_ms: window.start_ms,
                    end_ms: window.end_ms,
                    model: model.clone(),
                    yields_to_dictation: true,
                };
                let embeddings = self.embeddings.clone();
                let embedded = finish_recording_work(lease.clone(), move |_lease| async move {
                    embeddings.embed(&request).await
                })
                .await
                .map_err(|e| CapabilityError::message(e.to_string()))?;
                check_cancel(&input.cancel)?;
                let output = match embedded {
                    Ok(output) => output,
                    Err(error) => {
                        failure = Some(embedding_failure_message(&error));
                        continue;
                    }
                };
                if output.model != space || output.revision != space_revision {
                    return Err(RematchError::EmbeddingMismatch(format!(
                        "The voice model {model} returned {} {}, not its verified revision",
                        output.model, output.revision
                    )));
                }
                let domain = capture_domain(&window.track);
                let comparison = match compare_for_review(
                    ReviewCandidate {
                        recording_id: &input.recording_id,
                        track_id: &window.track.id,
                        capture_domain: &domain,
                        start_ms: window.start_ms,
                        end_ms: window.end_ms,
                        model: &output.model,
                        revision: &output.revision,
                        vector: &output.vector,
                    },
                    &offsets,
                    &records.examples,
                ) {
                    Ok(comparison) => comparison,
                    Err(error) => {
                        failure = Some(error.to_string());
                        continue;
                    }
                };
                compared += 1;
                let id = stable_id(
                    "rematch-evidence",
                    &digest(&(
                        &input.recording_id,
                        &window.track.id,
                        window.start_ms,
                        window.end_ms,
                        &source.sha256,
                        &output.model,
                        &output.revision,
                    ))?,
                );
                rows[window.row].outcome = RematchOutcome::Compared {
                    evidence: Box::new(RematchEvidence {
                        id,
                        recording_id: input.recording_id.clone(),
                        track_id: window.track.id,
                        start_ms: window.start_ms,
                        end_ms: window.end_ms,
                        source_sha256: source.sha256.clone(),
                        transcription_run_id: window.transcription_run_id,
                        speaker_run_id: window.speaker_run_id,
                        model: output.model,
                        revision: output.revision,
                        reference_fingerprint: reference_fingerprint.clone(),
                    }),
                    comparison: Box::new(comparison),
                };
            }
            if compared == 0
                && let Some(error) = failure
            {
                return Err(RematchError::EmbeddingFailed(error));
            }
            for track in &records.detail.tracks {
                if let Some(Some(identity)) = sources.get(&track.id) {
                    let current = enrollment::source_file(&*self.files, track).await.ok();
                    if current.is_none_or(|current| current.sha256 != identity.sha256) {
                        return Err(changed());
                    }
                }
            }
            if self.models.selection().await?.embedding != model
                || self.ready_revision(&model).await? != revision
            {
                return Err(changed());
            }
            used_sources = records
                .detail
                .tracks
                .iter()
                .filter_map(|track| {
                    let identity = sources.get(&track.id)?.as_ref()?;
                    Some((track.clone(), identity.sha256.clone()))
                })
                .collect();
            voice = Some(RematchVoice {
                model,
                catalog_revision: revision,
                space: space.into(),
                space_revision,
                reference_fingerprint,
            });
        }

        check_cancel(&input.cancel)?;
        if self.records(&input.recording_id).await?.fingerprint()? != before {
            return Err(changed());
        }
        lease.verify().await?;
        let mut counts = RematchCounts::default();
        for row in &rows {
            match &row.outcome {
                RematchOutcome::Skipped(_) => counts.skipped += 1,
                RematchOutcome::Compared { comparison, .. } if comparison.unresolved.is_none() => {
                    counts.suggested += 1
                }
                RematchOutcome::Compared { .. } => counts.unresolved += 1,
            }
        }
        let pass_id = new_id();
        let sealed = SealedRematch {
            pass: SavedRematchPass {
                pass_id: pass_id.clone(),
                recording_id: input.recording_id.clone(),
                completed_at: now(),
                transcript_revision: records.detail.transcript_revision,
                voice,
                unplaced_human_decisions: unplaced_human_decisions.clone(),
                outcomes: rows
                    .iter()
                    .map(|row| saved_outcome(&records.detail, row))
                    .collect(),
            },
            follows,
            basis: before,
            sources: used_sources,
        };
        Ok(RematchReport {
            pass_id,
            recording_id: input.recording_id,
            transcript_revision: records.detail.transcript_revision,
            rows,
            counts,
            unplaced_human_decisions,
            sealed,
        })
    }

    async fn records(&self, recording_id: &str) -> Result<Records, RematchError> {
        let detail = self
            .library
            .detail(recording_id)
            .await?
            .ok_or_else(|| RematchError::NotFound(recording_id.into()))?;
        Ok(Records {
            detail,
            examples: self.speakers.examples(None).await?,
            suggestions: self.speakers.suggestions(Some(recording_id)).await?,
        })
    }

    /// Human choices left on segments that reprocessing replaced. Returns those
    /// with a time, and the ids of those without one.
    async fn replaced_decisions(
        &self,
        detail: &RecordingDetail,
    ) -> Result<(Vec<TranscriptSegment>, Vec<String>), RematchError> {
        let mut timed = vec![];
        let mut unplaced = vec![];
        for id in replaced_decision_ids(detail) {
            match self.speakers.segment(id).await? {
                Some(segment) if meeting_span(&segment).is_some() => timed.push(segment),
                _ => unplaced.push(id.to_owned()),
            }
        }
        Ok((timed, unplaced))
    }

    async fn ready_revision(&self, model: &str) -> Result<String, RematchError> {
        let info = self.models.readiness(model).await?;
        if !info.installed || !info.verified || info.detail["provides_voice_embeddings"] != true {
            return Err(RematchError::ModelUnavailable(format!(
                "Install and verify the voice model {model} first"
            )));
        }
        Ok(info.revision)
    }
}

/// What a save keeps for one row. `newly` is settled against the previous saved
/// pass when saving.
fn saved_outcome(detail: &RecordingDetail, row: &RematchRow) -> SavedRematchOutcome {
    let confirmed = match corrections::resolve(&row.segment_id, &detail.corrections).speaker {
        Some(SpeakerOverride::Profile(id)) => Some(id),
        _ => None,
    };
    let (profile_id, result) = match (confirmed, &row.outcome) {
        (Some(id), _) => (Some(id), SavedRematchResult::Confirmed),
        (None, RematchOutcome::Skipped(reason)) => {
            (None, SavedRematchResult::Skipped { reason: *reason })
        }
        (
            None,
            RematchOutcome::Compared {
                evidence,
                comparison,
            },
        ) => {
            let candidates = &comparison.decision.candidates;
            let score = candidates.first().map(|best| best.score);
            let margin = candidates
                .get(1)
                .zip(score)
                .map(|(next, best)| best - next.score);
            let evidence = (**evidence).clone();
            match comparison.unresolved {
                Some(reason) => (
                    None,
                    SavedRematchResult::Unresolved {
                        reason,
                        evidence,
                        score,
                        margin,
                    },
                ),
                None => (
                    comparison.decision.suggested_profile.clone(),
                    SavedRematchResult::Suggested {
                        newly: true,
                        evidence,
                        score,
                        margin,
                    },
                ),
            }
        }
    };
    SavedRematchOutcome {
        segment_id: row.segment_id.clone(),
        profile_id,
        result,
    }
}

/// Replaced segments on which a person, Unknown or a group was chosen.
pub(super) fn replaced_decision_ids(detail: &RecordingDetail) -> Vec<&str> {
    let current: BTreeSet<&str> = detail.segments.iter().map(|s| s.id.as_str()).collect();
    let replaced: BTreeSet<&str> = detail
        .corrections
        .iter()
        .map(|c| c.segment_id.as_str())
        .filter(|id| !current.contains(id))
        .collect();
    replaced
        .into_iter()
        .filter(|id| {
            corrections::resolve(id, &detail.corrections)
                .speaker
                .is_some()
        })
        .collect()
}

/// The source interval of one segment, when it can be trusted to hold one voice
/// alone that nobody has decided about. A voice is never carried over from
/// another segment of the same detected cluster.
pub(super) fn window<E: ExampleAudioSpan>(
    detail: &RecordingDetail,
    suggestions: &[SpeakerSuggestion],
    examples: &[E],
    replaced: &[TranscriptSegment],
    speakers: &BTreeMap<String, SourceSpeakers>,
    segment: &TranscriptSegment,
) -> Result<Window, RematchSkip> {
    let span = meeting_span(segment);
    if corrections::resolve(&segment.id, &detail.corrections)
        .speaker
        .is_some()
        || span.is_some_and(|span| {
            replaced.iter().any(|old| {
                (old.track_id.is_none() || old.track_id == segment.track_id)
                    && meeting_span(old).is_some_and(|old| overlapping(span, old))
            })
        })
    {
        return Err(RematchSkip::HumanDecision);
    }
    let track = detail
        .tracks
        .iter()
        .find(|track| {
            Some(&track.id) == segment.track_id.as_ref()
                && track.recording_id == segment.recording_id
                && segment.recording_id == detail.recording.id
                && track.kind != TrackKind::Playback
        })
        .ok_or(RematchSkip::NoAudioSource)?;
    if !track.available || track.intentional_removal_plan_id().is_some() {
        return Err(RematchSkip::SourceRemoved);
    }
    let (start_ms, end_ms) =
        crate::reliable_local_bounds(segment, track).ok_or(RematchSkip::UnresolvedTiming)?;
    let here = (start_ms, end_ms);
    let rejected = suggestions.iter().any(|suggestion| {
        suggestion.track_id == track.id
            && overlapping(here, (suggestion.start_ms, suggestion.end_ms))
            && suggestion
                .resolutions
                .last()
                .is_some_and(|resolution| resolution.action == "reject")
    });
    if rejected {
        return Err(RematchSkip::RejectedSuggestion);
    }
    if examples.iter().any(|example| {
        example.recording_id() == detail.recording.id
            && example.track_id() == track.id
            && overlapping(here, (example.start_ms(), example.end_ms()))
    }) {
        return Err(RematchSkip::AlreadyVerified);
    }
    if !(3_000..=30_000).contains(&(end_ms - start_ms)) {
        return Err(RematchSkip::OutsideClipLength);
    }
    let selected = speakers
        .get(&track.id)
        .filter(|selected| selected.full)
        .ok_or(RematchSkip::SpeakersNotAnalyzed)?;
    let intervals = selected
        .intervals
        .as_deref()
        .ok_or(RematchSkip::SpeakerAnalysisDamaged)?;
    match reconcile(std::slice::from_ref(segment), intervals)
        .remove(0)
        .speaker_evidence
    {
        SpeakerEvidence::OneVoice => {}
        SpeakerEvidence::PartialCoverage => return Err(RematchSkip::PartialCoverage),
        SpeakerEvidence::SpeakerTurns => return Err(RematchSkip::SeveralVoices),
        SpeakerEvidence::OverlappingVoices => return Err(RematchSkip::OverlappingVoices),
        _ => return Err(RematchSkip::NoVoice),
    }
    let span = span.ok_or(RematchSkip::UnresolvedTiming)?;
    let mut unverifiable = false;
    let mut competing = detail.segments.iter().any(|other| {
        other.id != segment.id && meeting_span(other).is_some_and(|other| overlapping(span, other))
    });
    for (_, other) in speakers.iter().filter(|(id, _)| *id != &track.id) {
        match &other.intervals {
            Some(voices) => {
                competing |= voices
                    .iter()
                    .any(|voice| overlapping(span, (voice.start_ms, voice.end_ms)));
            }
            None => unverifiable = true,
        }
    }
    if competing {
        return Err(RematchSkip::CompetingSpeech);
    }
    if unverifiable {
        return Err(RematchSkip::OtherSourceUnverifiable);
    }
    Ok(Window {
        row: 0,
        track: track.clone(),
        start_ms,
        end_ms,
        transcription_run_id: segment.run_id.clone(),
        speaker_run_id: selected.run_id.clone(),
    })
}
