//! A person's explicit answer to one rematch suggestion: name the suggested
//! person or a different one. The turn is named and then taught from exactly as
//! naming it by hand does.
use super::*;

#[derive(Debug, Clone)]
pub struct ConfirmRematchInput {
    /// As it was listed to the reviewer.
    pub candidate: RematchCandidate,
    /// The suggested person, or whoever the reviewer says is speaking instead.
    pub profile_id: String,
    /// The reviewer confirms who is speaking and that naming them also teaches
    /// their voice from this turn.
    pub confirmed: bool,
}
operation_error!(ConfirmRematchError,sources{Persistence:PersistenceError=>"persistence",List:ListRematchCandidatesError=>"nested",Assignment:AssignSpeakerError=>"assignment"},values{Conflict=>"conflict",ConfirmationRequired=>"confirmation_required"});

pub(super) fn suggestion_changed() -> ConfirmRematchError {
    ConfirmRematchError::Conflict("This suggestion changed. Review it again".into())
}

#[derive(Clone)]
pub struct RematchConfirmService {
    review: RematchReviewService,
    speakers: SpeakerService,
}

impl RematchConfirmService {
    pub fn new(review: RematchReviewService, speakers: SpeakerService) -> Self {
        Self { review, speakers }
    }

    /// An error means nothing was saved. A result means the name was saved,
    /// whatever happened to teaching; a retryable teaching outcome goes to
    /// `SpeakerService::retry_teaching`.
    pub async fn confirm(
        &self,
        input: ConfirmRematchInput,
    ) -> Result<AssignAndTeachResult, ConfirmRematchError> {
        if !input.confirmed {
            return Err(ConfirmRematchError::ConfirmationRequired(
                "Confirm who is speaking before naming and teaching this voice".into(),
            ));
        }
        let (turn, correction_id) = self
            .review
            .assign_reviewed(&input.candidate, &input.profile_id)
            .await?;
        Ok(self
            .speakers
            .teach_named(turn, input.profile_id, correction_id)
            .await)
    }
}
