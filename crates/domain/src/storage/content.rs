//! Retention policy for saved recordings, separate from processing scratch.
use crate::ValidationError;
use serde::{Deserialize, Serialize};

const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct RetentionAgeDays(u16);

impl TryFrom<u16> for RetentionAgeDays {
    type Error = ValidationError;

    fn try_from(days: u16) -> Result<Self, Self::Error> {
        if (1..=3650).contains(&days) {
            Ok(Self(days))
        } else {
            Err(ValidationError(
                "content retention age must be 1–3650 elapsed days".into(),
            ))
        }
    }
}

impl From<RetentionAgeDays> for u16 {
    fn from(days: RetentionAgeDays) -> Self {
        days.0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum AudioRetentionRule {
    #[default]
    KeepIndefinitely,
    AfterAge {
        days: RetentionAgeDays,
    },
    AfterSuccessfulOutcome,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum TranscriptRetentionRule {
    #[default]
    KeepIndefinitely,
    AfterAge {
        days: RetentionAgeDays,
    },
}

impl From<TranscriptRetentionRule> for AudioRetentionRule {
    fn from(rule: TranscriptRetentionRule) -> Self {
        match rule {
            TranscriptRetentionRule::KeepIndefinitely => Self::KeepIndefinitely,
            TranscriptRetentionRule::AfterAge { days } => Self::AfterAge { days },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRetentionDefaults {
    pub audio: AudioRetentionRule,
    pub transcript: TranscriptRetentionRule,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRetentionOverrides {
    pub audio: Option<AudioRetentionRule>,
    pub transcript: Option<TranscriptRetentionRule>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRetentionPolicy {
    pub defaults: ContentRetentionDefaults,
    pub meeting: ContentRetentionOverrides,
    pub dictation: ContentRetentionOverrides,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentCategory {
    Meeting,
    Dictation,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentKind {
    Audio,
    Transcript,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SuccessfulContentOutcome {
    VerifiedTranscription,
    ConfirmedDictationDelivery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentWork {
    Unknown,
    Incomplete,
    Failed,
    Complete {
        outcome: Option<SuccessfulContentOutcome>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct ContentRetentionEvidence {
    pub category: ContentCategory,
    pub protected: bool,
    pub recorded_at_ms: Option<i64>,
    pub work: ContentWork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentRetentionSource {
    RecordingProtection,
    MeetingOverride,
    DictationOverride,
    AppDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ContentRetentionReason {
    RecordingProtected,
    KeepIndefinitely,
    UnknownWork,
    IncompleteWork,
    FailedWork,
    UnverifiedOutcome,
    InvalidClock,
    MissingOrInvalidRecordingTime,
    FutureRecordingTime,
    AgeNotReached { eligible_at_ms: i64 },
    AgeReached { eligible_at_ms: i64 },
    SuccessfulOutcome { outcome: SuccessfulContentOutcome },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentRetentionDecision {
    pub source: ContentRetentionSource,
    pub reason: ContentRetentionReason,
}

impl ContentRetentionDecision {
    /// Policy eligibility still requires ownership and dependency checks before
    /// any future removal operation.
    pub fn is_eligible(self) -> bool {
        matches!(
            self.reason,
            ContentRetentionReason::AgeReached { .. }
                | ContentRetentionReason::SuccessfulOutcome { .. }
        )
    }
}

impl ContentRetentionPolicy {
    pub fn resolve(
        &self,
        kind: ContentKind,
        evidence: ContentRetentionEvidence,
        now_ms: i64,
    ) -> ContentRetentionDecision {
        use ContentRetentionSource::*;
        if evidence.protected {
            return ContentRetentionDecision {
                source: RecordingProtection,
                reason: ContentRetentionReason::RecordingProtected,
            };
        }
        let (overrides, category_source) = match evidence.category {
            ContentCategory::Meeting => (self.meeting, MeetingOverride),
            ContentCategory::Dictation => (self.dictation, DictationOverride),
            ContentCategory::Other => (ContentRetentionOverrides::default(), AppDefault),
        };
        let (default, category_rule) = match kind {
            ContentKind::Audio => (self.defaults.audio, overrides.audio),
            ContentKind::Transcript => (
                self.defaults.transcript.into(),
                overrides.transcript.map(Into::into),
            ),
        };
        ContentRetentionDecision {
            source: category_rule.map_or(AppDefault, |_| category_source),
            reason: eligibility(category_rule.unwrap_or(default), evidence, now_ms),
        }
    }
}

fn eligibility(
    rule: AudioRetentionRule,
    evidence: ContentRetentionEvidence,
    now_ms: i64,
) -> ContentRetentionReason {
    use ContentRetentionReason::*;
    if rule == AudioRetentionRule::KeepIndefinitely {
        return KeepIndefinitely;
    }
    if now_ms < 0 {
        return InvalidClock;
    }
    let outcome = match evidence.work {
        ContentWork::Unknown => return UnknownWork,
        ContentWork::Incomplete => return IncompleteWork,
        ContentWork::Failed => return FailedWork,
        ContentWork::Complete { outcome } => outcome,
    };
    let required_outcome = match evidence.category {
        ContentCategory::Dictation => SuccessfulContentOutcome::ConfirmedDictationDelivery,
        ContentCategory::Meeting | ContentCategory::Other => {
            SuccessfulContentOutcome::VerifiedTranscription
        }
    };
    if outcome != Some(required_outcome) {
        return UnverifiedOutcome;
    }
    let recorded_at_ms = match evidence.recorded_at_ms {
        Some(time) if time > now_ms => return FutureRecordingTime,
        Some(time) if time < 0 => return MissingOrInvalidRecordingTime,
        time => time,
    };
    let AudioRetentionRule::AfterAge { days } = rule else {
        return SuccessfulOutcome {
            outcome: required_outcome,
        };
    };
    let Some(eligible_at_ms) =
        recorded_at_ms.and_then(|time| time.checked_add(i64::from(days.0) * DAY_MS))
    else {
        return MissingOrInvalidRecordingTime;
    };
    if now_ms < eligible_at_ms {
        return AgeNotReached { eligible_at_ms };
    }
    AgeReached { eligible_at_ms }
}

#[cfg(test)]
mod tests;
