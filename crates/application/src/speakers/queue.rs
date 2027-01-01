//! Durable queue requests for reviewed speaker decisions.
//!
//! A queue entry keeps only the exact reviewed target identities and freshness
//! evidence needed to recheck and execute the decision later. It never carries a
//! copy of the meeting transcript, selected audio or voice vectors.
use super::*;
use jesinia_domain::corrections::{SpeakerOverride, resolve, speaker_decision};
use sha2::{Digest, Sha256};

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
        suggestion_id: String,
        review_revision: String,
        action: SuggestionQueueAction,
        segment_id: Option<String>,
        profile_id: Option<String>,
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
                action, profile_id, ..
            } => match action {
                SuggestionQueueAction::Reject => None,
                SuggestionQueueAction::Accept | SuggestionQueueAction::Replace => {
                    profile_id.as_deref()
                }
            },
        }
    }
}

/// The minimal retained identity of one target turn at review time.
///
/// IDs and small counters only: no transcript text, segment body, correction
/// history copy, audio or embedding vector is persisted here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerDecisionTargetEvidence {
    pub segment_id: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
    pub correction_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_profile_id: Option<String>,
}

/// Freshness evidence for the exact reviewed targets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeakerDecisionEvidence {
    /// Recording-wide transcript revision when the decision was reviewed.
    pub transcript_revision: i64,
    pub targets: Vec<SpeakerDecisionTargetEvidence>,
    /// The suggestion's resolution count when a suggestion decision was queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion_resolution_count: Option<i64>,
}

impl SpeakerDecisionEvidence {
    /// Capture only the target identities from a reviewed detail snapshot.
    pub fn review(
        detail: &RecordingDetail,
        target_ids: &[String],
        suggestion_resolution_count: Option<i64>,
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
            targets.push(SpeakerDecisionTargetEvidence {
                segment_id: id.clone(),
                run_id: segment.run_id.clone(),
                track_id: segment.track_id.clone(),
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
            suggestion_resolution_count,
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
}

/// The recorded result of a completed queue attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SpeakerDecisionOutcome {
    Applied {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        correction_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suggestion_resolution_id: Option<String>,
    },
    AlreadyApplied,
    Skipped {
        reason: String,
    },
    Conflict {
        reason: String,
    },
    Failed {
        reason: String,
    },
}

impl SpeakerDecisionOutcome {
    /// Only a claimed application needs the target evidence to still be fresh.
    /// A worker may always record a skip, conflict or failure it observed.
    pub fn requires_fresh_target(&self) -> bool {
        matches!(self, Self::Applied { .. } | Self::AlreadyApplied)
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

/// A new queue request. The adapter computes its stable dedupe key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueSpeakerDecision {
    pub id: String,
    pub recording_id: String,
    pub decision: SpeakerDecisionKind,
    pub evidence: SpeakerDecisionEvidence,
    pub enqueued_at: String,
}

impl EnqueueSpeakerDecision {
    /// Retries of the same reviewed target and decision share one active entry.
    /// The recording-wide revision is deliberately not part of this key, so an
    /// unrelated edit does not create a second copy of the same pending work.
    pub fn dedupe_key(&self) -> Result<String, ValidationError> {
        #[derive(Serialize)]
        struct Identity<'a> {
            recording_id: &'a str,
            decision: SpeakerDecisionKind,
            targets: Vec<&'a SpeakerDecisionTargetEvidence>,
            suggestion_resolution_count: Option<i64>,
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
            suggestion_resolution_count: self.evidence.suggestion_resolution_count,
        };
        let encoded =
            serde_json::to_vec(&identity).map_err(|error| ValidationError(error.to_string()))?;
        Ok(format!("{:x}", Sha256::digest(encoded)))
    }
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
    pub outcome: SpeakerDecisionOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettleSpeakerDecisionOutcome {
    Settled(SpeakerDecisionQueueEntry),
    /// The target evidence changed first. The entry is settled as Conflict.
    StaleTarget(SpeakerDecisionQueueEntry),
    ClaimLost,
    Cancelled,
    AlreadySettled,
    NotFound,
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
}

#[async_trait]
pub trait SpeakerDecisionQueueWrites: Send + Sync {
    /// Add one reviewed decision without inference or assignment. An active
    /// duplicate returns its existing entry instead of inserting another.
    async fn enqueue_speaker_decision(
        &self,
        item: &EnqueueSpeakerDecision,
    ) -> Result<EnqueueSpeakerDecisionOutcome, PersistenceError>;

    /// Claim the oldest queued entry, or None when nothing is waiting.
    async fn claim_next_speaker_decision(
        &self,
        owner: &str,
        claimed_at: &str,
    ) -> Result<Option<SpeakerDecisionQueueEntry>, PersistenceError>;

    /// Requeue claims left by an earlier process. Their old claim tokens can no
    /// longer settle the reclaimed entries.
    async fn recover_claimed_speaker_decisions(&self) -> Result<usize, PersistenceError>;

    async fn cancel_speaker_decision(
        &self,
        id: &str,
        cancelled_at: &str,
    ) -> Result<CancelSpeakerDecisionOutcome, PersistenceError>;

    /// Settle an actively claimed entry with its exact claim token. Applied
    /// outcomes also require the reviewed target identities to still match.
    async fn settle_speaker_decision(
        &self,
        settlement: &SettleSpeakerDecisionInput,
    ) -> Result<SettleSpeakerDecisionOutcome, PersistenceError>;
}
