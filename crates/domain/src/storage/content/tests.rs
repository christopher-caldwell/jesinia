use super::*;
use ContentKind::{Audio, Transcript};
use ContentRetentionReason::*;
use ContentRetentionSource::*;
use SuccessfulContentOutcome::*;

fn days(value: u16) -> RetentionAgeDays {
    value.try_into().unwrap()
}

fn evidence(category: ContentCategory) -> ContentRetentionEvidence {
    let outcome = match category {
        ContentCategory::Dictation => ConfirmedDictationDelivery,
        _ => VerifiedTranscription,
    };
    ContentRetentionEvidence {
        category,
        protected: false,
        recorded_at_ms: Some(1000),
        work: ContentWork::Complete {
            outcome: Some(outcome),
        },
    }
}

#[test]
fn rules_inherit_per_kind_and_protection_wins() {
    use ContentCategory::*;
    let policy = ContentRetentionPolicy {
        defaults: ContentRetentionDefaults {
            audio: AudioRetentionRule::AfterAge { days: days(1) },
            transcript: TranscriptRetentionRule::AfterAge { days: days(2) },
        },
        meeting: ContentRetentionOverrides {
            audio: Some(AudioRetentionRule::KeepIndefinitely),
            transcript: None,
        },
        dictation: ContentRetentionOverrides {
            audio: None,
            transcript: Some(TranscriptRetentionRule::KeepIndefinitely),
        },
    };
    for (category, kind, source, cutoff) in [
        (Meeting, Audio, MeetingOverride, None),
        (Meeting, Transcript, AppDefault, Some(2)),
        (Dictation, Audio, AppDefault, Some(1)),
        (Dictation, Transcript, DictationOverride, None),
        (Other, Audio, AppDefault, Some(1)),
        (Other, Transcript, AppDefault, Some(2)),
    ] {
        let facts = evidence(category);
        let now = 3 * DAY_MS;
        let reason = cutoff.map_or(KeepIndefinitely, |days| AgeReached {
            eligible_at_ms: 1000 + days * DAY_MS,
        });
        assert_eq!(
            policy.resolve(kind, facts, now),
            ContentRetentionDecision { source, reason },
        );
        assert_eq!(
            policy.resolve(
                kind,
                ContentRetentionEvidence {
                    protected: true,
                    ..facts
                },
                now
            ),
            ContentRetentionDecision {
                source: RecordingProtection,
                reason: RecordingProtected
            },
        );
        assert_eq!(
            ContentRetentionPolicy::default().resolve(kind, facts, now),
            ContentRetentionDecision {
                source: AppDefault,
                reason: KeepIndefinitely
            },
        );
    }
}

#[test]
fn age_uses_inclusive_elapsed_cutoff_and_fails_closed() {
    const CUTOFF: i64 = DAY_MS + 1000;
    let policy = ContentRetentionPolicy {
        defaults: ContentRetentionDefaults {
            audio: AudioRetentionRule::AfterAge { days: days(1) },
            transcript: TranscriptRetentionRule::AfterAge { days: days(1) },
        },
        ..Default::default()
    };
    let complete = evidence(ContentCategory::Other).work;
    for (now, recorded, work, reason, eligible) in [
        (
            CUTOFF - 1,
            Some(1000),
            complete,
            AgeNotReached {
                eligible_at_ms: CUTOFF,
            },
            false,
        ),
        (
            CUTOFF,
            Some(1000),
            complete,
            AgeReached {
                eligible_at_ms: CUTOFF,
            },
            true,
        ),
        (
            CUTOFF + 1,
            Some(1000),
            complete,
            AgeReached {
                eligible_at_ms: CUTOFF,
            },
            true,
        ),
        (CUTOFF, None, complete, MissingOrInvalidRecordingTime, false),
        (
            CUTOFF,
            Some(-1),
            complete,
            MissingOrInvalidRecordingTime,
            false,
        ),
        (
            CUTOFF,
            Some(CUTOFF + 1),
            complete,
            FutureRecordingTime,
            false,
        ),
        (
            i64::MAX,
            Some(i64::MAX - 1),
            complete,
            MissingOrInvalidRecordingTime,
            false,
        ),
        (-1, Some(0), complete, InvalidClock, false),
        (
            CUTOFF,
            Some(1000),
            ContentWork::Incomplete,
            IncompleteWork,
            false,
        ),
        (CUTOFF, Some(1000), ContentWork::Failed, FailedWork, false),
        (CUTOFF, Some(1000), ContentWork::Unknown, UnknownWork, false),
        (
            CUTOFF,
            Some(1000),
            ContentWork::Complete { outcome: None },
            UnverifiedOutcome,
            false,
        ),
    ] {
        for kind in [Audio, Transcript] {
            let result = policy.resolve(
                kind,
                ContentRetentionEvidence {
                    recorded_at_ms: recorded,
                    work,
                    ..evidence(ContentCategory::Other)
                },
                now,
            );
            assert_eq!(result.reason, reason);
            assert_eq!(result.is_eligible(), eligible);
        }
    }
}

#[test]
fn immediate_audio_rule_requires_the_matching_verified_outcome() {
    use ContentCategory::*;
    let policy = ContentRetentionPolicy {
        defaults: ContentRetentionDefaults {
            audio: AudioRetentionRule::AfterSuccessfulOutcome,
            transcript: TranscriptRetentionRule::KeepIndefinitely,
        },
        ..Default::default()
    };
    for (category, work, reason, eligible) in [
        (
            Meeting,
            evidence(Meeting).work,
            SuccessfulOutcome {
                outcome: VerifiedTranscription,
            },
            true,
        ),
        (
            Other,
            evidence(Other).work,
            SuccessfulOutcome {
                outcome: VerifiedTranscription,
            },
            true,
        ),
        (
            Dictation,
            evidence(Dictation).work,
            SuccessfulOutcome {
                outcome: ConfirmedDictationDelivery,
            },
            true,
        ),
        (Dictation, evidence(Other).work, UnverifiedOutcome, false),
        (Meeting, evidence(Dictation).work, UnverifiedOutcome, false),
        (
            Dictation,
            ContentWork::Complete { outcome: None },
            UnverifiedOutcome,
            false,
        ),
        (Dictation, ContentWork::Failed, FailedWork, false),
        (Meeting, ContentWork::Incomplete, IncompleteWork, false),
        (Other, ContentWork::Unknown, UnknownWork, false),
    ] {
        let facts = ContentRetentionEvidence {
            recorded_at_ms: None,
            work,
            ..evidence(category)
        };
        let result = policy.resolve(Audio, facts, 1000);
        assert_eq!(result.reason, reason);
        assert_eq!(result.is_eligible(), eligible);
        assert_eq!(
            policy.resolve(Transcript, facts, 1000).reason,
            KeepIndefinitely
        );
    }
    assert_eq!(
        policy.resolve(Audio, evidence(Meeting), 999).reason,
        FutureRecordingTime,
    );
}

#[test]
fn age_validation_and_audio_only_rule_hold_at_the_serialization_boundary() {
    for (value, valid) in [
        (0, false),
        (1, true),
        (3650, true),
        (3651, false),
        (u16::MAX, false),
    ] {
        assert_eq!(RetentionAgeDays::try_from(value).is_ok(), valid);
        let json = serde_json::json!({"rule":"after_age","days":value});
        assert_eq!(
            serde_json::from_value::<AudioRetentionRule>(json.clone()).is_ok(),
            valid
        );
        assert_eq!(
            serde_json::from_value::<TranscriptRetentionRule>(json).is_ok(),
            valid
        );
    }
    let json = serde_json::json!({"rule":"after_successful_outcome"});
    assert!(serde_json::from_value::<AudioRetentionRule>(json.clone()).is_ok());
    assert!(serde_json::from_value::<TranscriptRetentionRule>(json).is_err());
}
