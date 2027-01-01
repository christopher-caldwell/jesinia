//! Durable queue requests for reviewed speaker decisions.
//!
//! A queue entry keeps only the exact reviewed target identities and freshness
//! evidence needed to recheck and execute the decision later. It never carries a
//! copy of the meeting transcript, selected audio or voice vectors.
use super::*;
use jesinia_domain::corrections::{SpeakerOverride, resolve, speaker_decision};
use sha2::{Digest, Sha256};

fn identity_digest(value: &impl Serialize) -> Result<String, ValidationError> {
    let encoded = serde_json::to_vec(value).map_err(|error| ValidationError(error.to_string()))?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

/// The reviewed rematch candidate identity from `RematchCandidate::same_review`.
///
/// The proposed profile is the pass's original suggestion. A replacement is
/// kept separately on the decision so the two identities can never collapse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedRematchCandidate {
    pub pass_id: String,
    pub segment_id: String,
    pub proposed_profile_id: String,
    pub evidence: RematchEvidence,
    pub interval: PlayAudioInput,
    pub decisions: usize,
}

impl QueuedRematchCandidate {
    /// Persist the exact candidate a reviewer was shown.
    pub fn from_reviewed(candidate: &RematchCandidate) -> Self {
        Self {
            pass_id: candidate.pass_id.clone(),
            segment_id: candidate.segment_id.clone(),
            proposed_profile_id: candidate.profile_id.clone(),
            evidence: candidate.evidence.clone(),
            interval: candidate.interval.clone(),
            decisions: candidate.decisions(),
        }
    }

    fn validate(&self, recording_id: &str) -> Result<(), ValidationError> {
        if self.pass_id.trim().is_empty()
            || self.segment_id.trim().is_empty()
            || self.proposed_profile_id.trim().is_empty()
        {
            return Err(ValidationError(
                "rematch candidate needs a pass, segment and proposed person".into(),
            ));
        }
        let evidence = &self.evidence;
        if evidence.recording_id != recording_id
            || evidence.id.trim().is_empty()
            || evidence.track_id.trim().is_empty()
            || evidence.transcription_run_id.trim().is_empty()
            || evidence.speaker_run_id.trim().is_empty()
            || evidence.model.trim().is_empty()
            || evidence.revision.trim().is_empty()
            || evidence.source_sha256.trim().is_empty()
            || evidence.reference_fingerprint.trim().is_empty()
            || evidence.start_ms < 0
            || evidence.end_ms <= evidence.start_ms
        {
            return Err(ValidationError(
                "rematch candidate evidence does not name an exact valid interval".into(),
            ));
        }
        if self.interval.recording_id != recording_id
            || self.interval.track_id != evidence.track_id
            || self.interval.start_ms != evidence.start_ms
            || self.interval.duration_ms <= 0
            || evidence.start_ms.checked_add(self.interval.duration_ms) != Some(evidence.end_ms)
        {
            return Err(ValidationError(
                "rematch candidate interval does not match its evidence".into(),
            ));
        }
        Ok(())
    }
}

/// One queued speaker decision, including its exact target and chosen outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpeakerDecisionKind {
    Individual {
        segment_id: String,
        /// None records Unknown rather than a person.
        profile_id: Option<String>,
    },
    SelectedGroup {
        profile_id: String,
        segment_ids: Vec<String>,
    },
    Suggestion {
        candidate: Box<QueuedRematchCandidate>,
        action: SuggestionQueueAction,
        /// Only a Replace action names a person different from the proposal.
        replacement_profile_id: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionQueueAction {
    Accept,
    Replace,
    Reject,
}

impl SpeakerDecisionKind {
    /// The stable discriminator stored alongside the JSON payload.
    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Individual { .. } => "individual",
            Self::SelectedGroup { .. } => "selected_group",
            Self::Suggestion { .. } => "suggestion",
        }
    }

    /// The person this decision writes to, if it names one.
    pub fn target_profile_id(&self) -> Option<&str> {
        match self {
            Self::Individual { profile_id, .. } => profile_id.as_deref(),
            Self::SelectedGroup { profile_id, .. } => Some(profile_id),
            Self::Suggestion {
                candidate,
                action,
                replacement_profile_id,
            } => match action {
                SuggestionQueueAction::Accept => Some(candidate.proposed_profile_id.as_str()),
                SuggestionQueueAction::Replace => replacement_profile_id.as_deref(),
                SuggestionQueueAction::Reject => None,
            },
        }
    }
}

/// The reviewed timing and digest of one target turn. The digest covers the
/// whole turn identity without storing its words or body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerDecisionSegmentIdentity {
    pub ordinal: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<i64>,
    pub digest: String,
}

/// The reviewed source track identity and timing. The digest covers the track
/// locator, availability, metadata and provenance without copying an audio file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerDecisionAudioIdentity {
    pub track_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_offset_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub digest: String,
}

/// The minimal retained identity of one target turn at review time.
///
/// IDs, timing, compact digests and small counters only: no transcript text,
/// segment body, correction history copy, audio or embedding vector is
/// persisted here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerDecisionTargetEvidence {
    pub segment_id: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
    pub segment: SpeakerDecisionSegmentIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<SpeakerDecisionAudioIdentity>,
    pub correction_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_profile_id: Option<String>,
}

impl SpeakerDecisionTargetEvidence {
    /// Whether this target still names the same turn, source and decision in a
    /// current detail snapshot.
    pub fn matches_detail(&self, detail: &RecordingDetail) -> bool {
        self.matches_detail_value(detail).unwrap_or(false)
    }

    fn matches_detail_value(&self, detail: &RecordingDetail) -> Result<bool, ValidationError> {
        let Some(segment) = detail
            .segments
            .iter()
            .find(|segment| segment.id == self.segment_id)
        else {
            return Ok(false);
        };
        if segment.recording_id != detail.recording.id
            || segment.run_id != self.run_id
            || segment.track_id != self.track_id
            || segment.ordinal != self.segment.ordinal
            || segment.start_ms != self.segment.start_ms
            || segment.end_ms != self.segment.end_ms
            || identity_digest(segment)? != self.segment.digest
        {
            return Ok(false);
        }
        let history: Vec<_> = detail
            .corrections
            .iter()
            .filter(|correction| correction.segment_id == self.segment_id)
            .collect();
        if i64::try_from(history.len()).ok() != Some(self.correction_count)
            || history.last().map(|correction| correction.id.as_str())
                != self.correction_id.as_deref()
        {
            return Ok(false);
        }
        let decision = speaker_decision(&self.segment_id, &detail.corrections);
        if decision.map(|correction| correction.id.as_str()) != self.decision_id.as_deref() {
            return Ok(false);
        }
        let speaker = resolve(&self.segment_id, &detail.corrections).speaker;
        let profile_id = match speaker {
            Some(SpeakerOverride::Profile(profile_id)) => Some(profile_id),
            _ => None,
        };
        if profile_id != self.decision_profile_id {
            return Ok(false);
        }
        let current_source = segment.track_id.as_ref().and_then(|id| {
            detail
                .tracks
                .iter()
                .find(|track| &track.id == id && track.recording_id == detail.recording.id)
        });
        match &self.source {
            Some(source) => {
                let Some(track) = current_source else {
                    return Ok(false);
                };
                if source.track_id != track.id
                    || source.start_offset_ms != track.start_offset_ms
                    || source.sample_rate != track.sample_rate
                    || source.duration_ms != track.duration_ms
                    || identity_digest(track)? != source.digest
                {
                    return Ok(false);
                }
                Ok(true)
            }
            None => Ok(current_source.is_none()),
        }
    }
}

/// Freshness evidence for the exact reviewed targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerDecisionEvidence {
    /// Recording-wide transcript revision when the decision was reviewed.
    pub transcript_revision: i64,
    pub targets: Vec<SpeakerDecisionTargetEvidence>,
}

impl SpeakerDecisionEvidence {
    /// Capture only the target identities from a reviewed detail snapshot.
    pub fn review(
        detail: &RecordingDetail,
        target_ids: &[String],
    ) -> Result<Self, ValidationError> {
        let mut seen = std::collections::BTreeSet::new();
        let mut targets = Vec::with_capacity(target_ids.len());
        for id in target_ids {
            if !seen.insert(id.as_str()) {
                return Err(ValidationError("duplicate target turn".into()));
            }
            let segment = detail
                .segments
                .iter()
                .find(|segment| &segment.id == id)
                .ok_or_else(|| ValidationError("target turn is not Current".into()))?;
            let history: Vec<_> = detail
                .corrections
                .iter()
                .filter(|correction| &correction.segment_id == id)
                .collect();
            let decision = speaker_decision(id, &detail.corrections);
            let speaker = resolve(id, &detail.corrections).speaker;
            let source = segment.track_id.as_ref().and_then(|track_id| {
                detail.tracks.iter().find(|track| {
                    &track.id == track_id && track.recording_id == detail.recording.id
                })
            });
            let source = match source {
                Some(track) => Some(SpeakerDecisionAudioIdentity {
                    track_id: track.id.clone(),
                    start_offset_ms: track.start_offset_ms,
                    sample_rate: track.sample_rate,
                    duration_ms: track.duration_ms,
                    digest: identity_digest(track)?,
                }),
                None => None,
            };
            targets.push(SpeakerDecisionTargetEvidence {
                segment_id: id.clone(),
                run_id: segment.run_id.clone(),
                track_id: segment.track_id.clone(),
                segment: SpeakerDecisionSegmentIdentity {
                    ordinal: segment.ordinal,
                    start_ms: segment.start_ms,
                    end_ms: segment.end_ms,
                    digest: identity_digest(segment)?,
                },
                source,
                correction_count: i64::try_from(history.len())
                    .map_err(|_| ValidationError("too many corrections".into()))?,
                correction_id: history.last().map(|correction| correction.id.clone()),
                decision_id: decision.map(|correction| correction.id.clone()),
                decision_profile_id: match speaker {
                    Some(SpeakerOverride::Profile(profile)) => Some(profile),
                    _ => None,
                },
            });
        }
        Ok(Self {
            transcript_revision: detail.transcript_revision,
            targets,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerDecisionQueueStatus {
    Queued,
    Claimed,
    Settled,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerDecisionClaim {
    pub owner: String,
    pub token: String,
    pub claimed_at: String,
    pub expires_at: String,
}

/// The recorded result of a completed queue attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SpeakerDecisionOutcome {
    Applied { correction_ids: Vec<String> },
    Skipped { reason: String },
    Conflict { reason: String },
    Failed { reason: String },
}

/// A standalone settlement never claims a mutation happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeakerDecisionSettlement {
    Skipped { reason: String },
    Conflict { reason: String },
    Failed { reason: String },
}

impl From<SpeakerDecisionSettlement> for SpeakerDecisionOutcome {
    fn from(settlement: SpeakerDecisionSettlement) -> Self {
        match settlement {
            SpeakerDecisionSettlement::Skipped { reason } => Self::Skipped { reason },
            SpeakerDecisionSettlement::Conflict { reason } => Self::Conflict { reason },
            SpeakerDecisionSettlement::Failed { reason } => Self::Failed { reason },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerDecisionQueueEntry {
    pub id: String,
    pub recording_id: String,
    pub decision: SpeakerDecisionKind,
    pub evidence: SpeakerDecisionEvidence,
    pub enqueued_at: String,
    pub status: SpeakerDecisionQueueStatus,
    pub attempts: u64,
    pub claim: Option<SpeakerDecisionClaim>,
    pub cancelled_at: Option<String>,
    pub settled_at: Option<String>,
    pub outcome: Option<SpeakerDecisionOutcome>,
}

/// A new queue request. Validation and the adapter guard exact targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueSpeakerDecision {
    pub id: String,
    pub recording_id: String,
    pub decision: SpeakerDecisionKind,
    pub evidence: SpeakerDecisionEvidence,
    pub enqueued_at: String,
}

impl EnqueueSpeakerDecision {
    /// Build one exact suggestion decision from a reviewed rematch candidate.
    #[allow(clippy::too_many_arguments)]
    pub fn from_rematch_candidate(
        id: String,
        recording_id: String,
        candidate: &RematchCandidate,
        action: SuggestionQueueAction,
        replacement_profile_id: Option<String>,
        detail: &RecordingDetail,
        enqueued_at: String,
    ) -> Result<Self, ValidationError> {
        let evidence =
            SpeakerDecisionEvidence::review(detail, std::slice::from_ref(&candidate.segment_id))?;
        let item = Self {
            id,
            recording_id,
            decision: SpeakerDecisionKind::Suggestion {
                candidate: Box::new(QueuedRematchCandidate::from_reviewed(candidate)),
                action,
                replacement_profile_id,
            },
            evidence,
            enqueued_at,
        };
        item.validate()?;
        Ok(item)
    }

    /// Build one exact individual named-speaker decision from a reviewed detail
    /// snapshot, keeping compact turn timing and source identity.
    pub fn from_individual(
        id: String,
        recording_id: String,
        segment_id: String,
        profile_id: String,
        detail: &RecordingDetail,
        enqueued_at: String,
    ) -> Result<Self, ValidationError> {
        let evidence = SpeakerDecisionEvidence::review(detail, std::slice::from_ref(&segment_id))?;
        let item = Self {
            id,
            recording_id,
            decision: SpeakerDecisionKind::Individual {
                segment_id,
                profile_id: Some(profile_id),
            },
            evidence,
            enqueued_at,
        };
        item.validate()?;
        Ok(item)
    }

    /// Validate that the decision and its exact target evidence correspond.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.id.trim().is_empty() || self.recording_id.trim().is_empty() {
            return Err(ValidationError(
                "queue item needs an id and recording".into(),
            ));
        }
        if self.evidence.transcript_revision < 0 || self.evidence.targets.is_empty() {
            return Err(ValidationError(
                "decision needs at least one reviewed target".into(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        for target in &self.evidence.targets {
            if !seen.insert(target.segment_id.as_str()) {
                return Err(ValidationError("duplicate target turn".into()));
            }
            validate_target(target)?;
        }
        match &self.decision {
            SpeakerDecisionKind::Individual {
                segment_id,
                profile_id,
            } => {
                if segment_id.trim().is_empty() {
                    return Err(ValidationError("individual decision needs a turn".into()));
                }
                if let Some(profile) = profile_id
                    && profile.trim().is_empty()
                {
                    return Err(ValidationError("chosen person cannot be empty".into()));
                }
                if self.evidence.targets.len() != 1
                    || self.evidence.targets[0].segment_id != *segment_id
                {
                    return Err(ValidationError(
                        "individual evidence does not name its exact turn".into(),
                    ));
                }
            }
            SpeakerDecisionKind::SelectedGroup {
                profile_id,
                segment_ids,
            } => {
                if profile_id.trim().is_empty() || segment_ids.is_empty() {
                    return Err(ValidationError(
                        "selected group needs a person and exact turns".into(),
                    ));
                }
                let mut group = std::collections::BTreeSet::new();
                for id in segment_ids {
                    if id.trim().is_empty() || !group.insert(id.as_str()) {
                        return Err(ValidationError(
                            "selected group turns must be nonempty and unique".into(),
                        ));
                    }
                }
                if group.len() != self.evidence.targets.len()
                    || self
                        .evidence
                        .targets
                        .iter()
                        .any(|target| !group.contains(target.segment_id.as_str()))
                {
                    return Err(ValidationError(
                        "group evidence does not match its exact turns".into(),
                    ));
                }
            }
            SpeakerDecisionKind::Suggestion {
                candidate,
                action,
                replacement_profile_id,
            } => {
                candidate.validate(&self.recording_id)?;
                match action {
                    SuggestionQueueAction::Accept | SuggestionQueueAction::Reject => {
                        if replacement_profile_id.is_some() {
                            return Err(ValidationError(
                                "only a replacement names another person".into(),
                            ));
                        }
                    }
                    SuggestionQueueAction::Replace => {
                        if replacement_profile_id
                            .as_deref()
                            .is_none_or(|id| id.trim().is_empty())
                        {
                            return Err(ValidationError(
                                "replacement needs an explicitly chosen person".into(),
                            ));
                        }
                        if replacement_profile_id.as_deref()
                            == Some(candidate.proposed_profile_id.as_str())
                        {
                            return Err(ValidationError(
                                "replacement must name someone other than the proposal".into(),
                            ));
                        }
                    }
                }
                if self.evidence.targets.len() != 1
                    || self.evidence.targets[0].segment_id != candidate.segment_id
                    || usize::try_from(self.evidence.targets[0].correction_count).ok()
                        != Some(candidate.decisions)
                {
                    return Err(ValidationError(
                        "suggestion evidence does not match the reviewed candidate".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Retries of the same reviewed target and decision share one active entry.
    /// The recording-wide revision is deliberately not part of this key, so an
    /// unrelated edit does not create a second copy of the same pending work.
    pub fn dedupe_key(&self) -> Result<String, ValidationError> {
        #[derive(Serialize)]
        struct Identity<'a> {
            recording_id: &'a str,
            decision: SpeakerDecisionKind,
            targets: Vec<&'a SpeakerDecisionTargetEvidence>,
        }
        let mut decision = self.decision.clone();
        if let SpeakerDecisionKind::SelectedGroup { segment_ids, .. } = &mut decision {
            segment_ids.sort();
        }
        let mut targets: Vec<_> = self.evidence.targets.iter().collect();
        targets.sort_by(|a, b| a.segment_id.cmp(&b.segment_id));
        let identity = Identity {
            recording_id: &self.recording_id,
            decision,
            targets,
        };
        let encoded =
            serde_json::to_vec(&identity).map_err(|error| ValidationError(error.to_string()))?;
        Ok(format!("{:x}", Sha256::digest(encoded)))
    }
}

fn validate_target(target: &SpeakerDecisionTargetEvidence) -> Result<(), ValidationError> {
    if target.segment_id.trim().is_empty() || target.run_id.trim().is_empty() {
        return Err(ValidationError(
            "target evidence needs a segment and transcript run".into(),
        ));
    }
    if target.segment.digest.trim().is_empty() {
        return Err(ValidationError(
            "target evidence needs a reviewed segment identity".into(),
        ));
    }
    if let (Some(start), Some(end)) = (target.segment.start_ms, target.segment.end_ms)
        && start > end
    {
        return Err(ValidationError(
            "target segment timing cannot end before it starts".into(),
        ));
    }
    if let Some(source) = &target.source {
        if source.track_id.trim().is_empty() || source.digest.trim().is_empty() {
            return Err(ValidationError(
                "target source evidence needs its track and identity".into(),
            ));
        }
        if target.track_id.as_deref() != Some(source.track_id.as_str()) {
            return Err(ValidationError(
                "target source identity does not match its track".into(),
            ));
        }
    }
    if target.correction_count < 0 {
        return Err(ValidationError(
            "target correction count cannot be negative".into(),
        ));
    }
    if target.correction_count == 0 {
        if target.correction_id.is_some()
            || target.decision_id.is_some()
            || target.decision_profile_id.is_some()
        {
            return Err(ValidationError(
                "empty correction history cannot name a correction or decision".into(),
            ));
        }
    } else if target
        .correction_id
        .as_deref()
        .is_none_or(|id| id.trim().is_empty())
    {
        return Err(ValidationError(
            "nonempty correction history needs its latest correction".into(),
        ));
    }
    for id in [
        target.track_id.as_deref(),
        target.correction_id.as_deref(),
        target.decision_id.as_deref(),
        target.decision_profile_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if id.trim().is_empty() {
            return Err(ValidationError("target identities cannot be empty".into()));
        }
    }
    if target.decision_id.is_none() && target.decision_profile_id.is_some() {
        return Err(ValidationError(
            "a person identity needs its surviving speaker decision".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueSpeakerDecisionOutcome {
    Enqueued(SpeakerDecisionQueueEntry),
    /// An identical queued or claimed decision already exists.
    Duplicate(SpeakerDecisionQueueEntry),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelSpeakerDecisionOutcome {
    Cancelled(SpeakerDecisionQueueEntry),
    AlreadyCancelled(SpeakerDecisionQueueEntry),
    AlreadySettled(SpeakerDecisionQueueEntry),
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettleSpeakerDecisionInput {
    pub id: String,
    pub claim_token: String,
    pub settled_at: String,
    pub outcome: SpeakerDecisionSettlement,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleSpeakerDecisionOutcome {
    Settled(Box<SpeakerDecisionQueueEntry>),
    ClaimLost,
    Cancelled,
    AlreadySettled,
    NotFound,
}

/// Pre-write claim and freshness result under the caller's write transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeakerDecisionPreflight {
    Ready(Box<SpeakerDecisionQueueEntry>),
    ClaimLost,
    Cancelled,
    AlreadySettled,
    NotFound,
    StaleTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompleteSpeakerDecisionInput {
    pub id: String,
    pub claim_token: String,
    pub settled_at: String,
    /// Exact correction IDs the mutation wrote, verified against stored rows.
    pub correction_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompleteSpeakerDecisionOutcome {
    Settled(Box<SpeakerDecisionQueueEntry>),
    ClaimLost,
    Cancelled,
    AlreadySettled,
    NotFound,
    StaleTarget,
    /// No actual linked correction matches this job's target, person and history.
    UnlinkedResult,
}

/// The status and claim token only, without loading decision targets or payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeakerDecisionClaimState {
    pub status: SpeakerDecisionQueueStatus,
    pub claim_token: Option<String>,
}

#[async_trait]
pub trait SpeakerDecisionQueueQueries: Send + Sync {
    async fn speaker_decision_entry(
        &self,
        id: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError>;

    /// Every entry for one recording in enqueue order, including terminal rows.
    async fn speaker_decision_queue(
        &self,
        recording_id: &str,
    ) -> Result<Vec<SpeakerDecisionQueueEntry>, PersistenceError>;

    /// Lightweight status and claim token for progress polling.
    async fn speaker_decision_claim_state(
        &self,
        id: &str,
    ) -> Result<Option<SpeakerDecisionClaimState>, PersistenceError>;

    /// Earliest current claim expiry, for scheduling recovery of work that
    /// expires later rather than polling continuously.
    async fn speaker_decision_next_claim_expiry(&self) -> Result<Option<String>, PersistenceError>;

    /// Whether any recording still has queued or claimed speaker decisions.
    /// Used to keep shared model work idle across meetings before a comparison.
    async fn speaker_decision_queue_has_pending(&self) -> Result<bool, PersistenceError>;
}

#[async_trait]
pub trait SpeakerDecisionQueueWrites: Send + Sync {
    /// Add one reviewed decision without inference or assignment. An active
    /// duplicate returns its existing entry instead of inserting another.
    async fn enqueue_speaker_decision(
        &self,
        item: &EnqueueSpeakerDecision,
    ) -> Result<EnqueueSpeakerDecisionOutcome, PersistenceError>;

    /// Claim the oldest queued entry under a bounded lease, or None when
    /// nothing is waiting. A second owner cannot steal a live claim.
    async fn claim_next_speaker_decision(
        &self,
        owner: &str,
        claimed_at: &str,
        expires_at: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError>;

    /// Requeue claims whose lease expired at or before `now`. A live claim is
    /// left untouched; its old token cannot settle after takeover.
    async fn recover_claimed_speaker_decisions(&self, now: &str)
    -> Result<usize, PersistenceError>;

    /// Extend a live claim only while the exact token still owns it.
    async fn renew_speaker_decision_claim(
        &self,
        id: &str,
        claim_token: &str,
        expires_at: &str,
    ) -> Result<bool, PersistenceError>;

    async fn cancel_speaker_decision(
        &self,
        id: &str,
        cancelled_at: &str,
    ) -> Result<CancelSpeakerDecisionOutcome, PersistenceError>;

    /// Settle an actively claimed entry with its exact claim token for a
    /// non-mutating outcome. Applied results require completion proof.
    async fn settle_speaker_decision(
        &self,
        settlement: &SettleSpeakerDecisionInput,
    ) -> Result<SettleSpeakerDecisionOutcome, PersistenceError>;
}

/// Transaction-scoped queue helpers for the execution slice.
#[async_trait]
pub trait SpeakerDecisionQueueStore<U: EnrollmentUnit>: Send + Sync {
    async fn held_speaker_decision_entry(
        &self,
        unit: &mut U,
        id: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError>;

    /// Check claim ownership and exact reviewed evidence on the same writer
    /// transaction that will perform the mutation.
    async fn preflight_speaker_decision(
        &self,
        unit: &mut U,
        id: &str,
        claim_token: &str,
    ) -> Result<SpeakerDecisionPreflight, PersistenceError>;

    /// Complete a mutation on the same writer transaction. The queue verifies
    /// that the actual stored corrections match this job's target, chosen
    /// person and prior history before recording Applied.
    async fn complete_speaker_decision(
        &self,
        unit: &mut U,
        completion: &CompleteSpeakerDecisionInput,
    ) -> Result<CompleteSpeakerDecisionOutcome, PersistenceError>;
}
