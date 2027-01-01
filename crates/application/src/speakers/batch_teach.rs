//! The single-turn action over turns a person picked one by one. Each is named
//! and taught in turn, so one row never undoes or blocks another.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone)]
pub struct AssignAndTeachBatchInput {
    /// Exactly the turns picked, all from one recording. Nothing is added.
    pub turns: Vec<ReviewedTurn>,
    pub profile_id: String,
    /// The person confirms who is speaking in every picked turn and that naming
    /// them also teaches their voice.
    pub confirmed: bool,
    /// Set to stop before the next turn. A turn already started finishes.
    pub cancel: Arc<AtomicBool>,
}

/// One row for each picked turn, in the order given.
#[derive(Debug)]
pub struct AssignAndTeachBatchResult {
    pub rows: Vec<BatchTurn>,
    /// Short turns taught together. Their rows report one shared outcome, so
    /// count its example once.
    pub joined: Vec<JoinedTurns>,
}

impl AssignAndTeachBatchResult {
    /// Whether cancellation left any turn or join untouched.
    pub fn cancelled(&self) -> bool {
        self.rows
            .iter()
            .any(|row| matches!(row.outcome, BatchTurnOutcome::NotAttempted))
            || self.joined.iter().any(|joined| joined.stopped)
    }
}

#[derive(Debug)]
pub struct BatchTurn {
    pub segment_id: String,
    pub outcome: BatchTurnOutcome,
}

#[derive(Debug)]
pub enum BatchTurnOutcome {
    /// The name was saved. `teaching` says what happened to the example.
    Named(Box<AssignAndTeachResult>),
    /// Nothing was saved for this turn.
    NotSaved(AssignSpeakerError),
    /// Cancelled before this turn was started.
    NotAttempted,
}

operation_error!(BatchAssignError,sources{Persistence:PersistenceError=>"persistence"},values{NoTurns=>"no_turns",DuplicateTurn=>"duplicate_turn",MixedRecordings=>"mixed_recordings",NotFound=>"not_found",ConfirmationRequired=>"confirmation_required"});

impl SpeakerService {
    /// Name each picked turn as one person, teaching where it is safe. An error
    /// means nothing was saved for any turn.
    pub async fn assign_and_teach_batch(
        &self,
        input: AssignAndTeachBatchInput,
    ) -> Result<AssignAndTeachBatchResult, BatchAssignError> {
        if !input.confirmed {
            return Err(BatchAssignError::ConfirmationRequired(
                "Confirm who is speaking before naming and teaching this voice".into(),
            ));
        }
        let Some(first) = input.turns.first() else {
            return Err(BatchAssignError::NoTurns("Pick at least one turn".into()));
        };
        let mut picked = std::collections::BTreeSet::new();
        for turn in &input.turns {
            if turn.recording_id() != first.recording_id() {
                return Err(BatchAssignError::MixedRecordings(
                    "Pick turns from one recording".into(),
                ));
            }
            if !picked.insert(turn.segment_id()) {
                return Err(BatchAssignError::DuplicateTurn(turn.segment_id().into()));
            }
        }
        if !self
            .queries
            .profiles()
            .await?
            .iter()
            .any(|profile| profile.id == input.profile_id)
        {
            return Err(BatchAssignError::NotFound(input.profile_id));
        }
        let mut rows = Vec::with_capacity(input.turns.len());
        let mut short = vec![];
        for turn in input.turns {
            let segment_id = turn.segment_id().to_owned();
            let outcome = if input.cancel.load(Ordering::SeqCst) {
                BatchTurnOutcome::NotAttempted
            } else {
                match self
                    .assign_and_teach(AssignAndTeachInput {
                        turn: turn.clone(),
                        profile_id: input.profile_id.clone(),
                        confirmed: true,
                    })
                    .await
                {
                    Ok(result) => {
                        if matches!(
                            result.teaching,
                            TeachingOutcome::Skipped(TeachingSkip::TooShort)
                        ) {
                            short.push(join_teach::Member {
                                turn,
                                decision_id: result.correction_id.clone(),
                            });
                        }
                        BatchTurnOutcome::Named(Box::new(result))
                    }
                    Err(error) => BatchTurnOutcome::NotSaved(error),
                }
            };
            rows.push(BatchTurn {
                segment_id,
                outcome,
            });
        }
        let joined = self
            .join_short_turns(&mut rows, short, &input.profile_id, &input.cancel)
            .await;
        Ok(AssignAndTeachBatchResult { rows, joined })
    }
}
