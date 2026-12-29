//! Production consumption of a durable, one-use audio move ticket.
use super::*;

#[derive(Debug, thiserror::Error)]
pub enum AudioStageFileError {
    #[error("the staged destination does not match the approved ticket")]
    InvalidTarget,
    #[error("the selected filesystem scope or its ownership markers changed")]
    ScopeChanged,
    #[error("the reviewed source identity changed")]
    SourceChanged,
    #[error("the staging path is unsafe")]
    UnsafeDestination,
    #[error("the staging destination already exists")]
    DestinationOccupied,
    #[error("the source and staging destination are on different volumes")]
    OtherVolume,
    #[error("could not open or move the reviewed file")]
    Files(#[source] CapabilityError),
    #[error("could not verify the file at the staging destination")]
    DestinationUncertain,
    #[error("could not sync the staged file or its directories")]
    Sync(#[source] CapabilityError),
}

/// Created only while consuming a checked move ticket. An old journal read
/// cannot construct this capability, and it can be passed to one native move.
pub struct AudioStagingTarget<'a> {
    plan_id: &'a str,
    scope: &'a OwnedAudioScope,
    entry: &'a AudioRecoveryEntry,
    track: &'a ReviewedOwnedAudioTrack,
}

impl AudioStagingTarget<'_> {
    pub fn plan_id(&self) -> &str {
        self.plan_id
    }
    pub fn scope(&self) -> &OwnedAudioScope {
        self.scope
    }
    pub fn entry(&self) -> &AudioRecoveryEntry {
        self.entry
    }
    pub fn track(&self) -> &ReviewedOwnedAudioTrack {
        self.track
    }
}

impl AudioMoveAccess {
    pub async fn stage(self) -> Result<(), AudioStageFileError> {
        self.locks()
            .stage_audio(AudioStagingTarget {
                plan_id: &self.committed.plan().evidence.id,
                scope: self.scope(),
                entry: self.entry(),
                track: self.track(),
            })
            .await
    }
}

#[derive(Debug)]
pub struct StagedAudioTrack {
    pub entry: AudioRecoveryEntry,
    pub issue: Option<AudioStageFileError>,
}

impl PreparedAudioMove {
    pub async fn stage<S: AudioRemovalJournalStore + 'static>(
        self,
        store: Arc<S>,
        at_ms: i64,
    ) -> Result<StagedAudioTrack, AudioRemovalMoveError>
    where
        S::Unit: 'static,
    {
        let (entry, issue) = self
            .with_move_receipt(store, at_ms, |access| async move {
                match access.stage().await {
                    Ok(()) => (AudioMoveResult::Staged, None),
                    Err(issue) => (AudioMoveResult::NeedsAttention, Some(issue)),
                }
            })
            .await?;
        Ok(StagedAudioTrack { entry, issue })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StageOwnedAudioError {
    #[error(transparent)]
    Revalidate(#[from] RevalidateAudioRemovalError),
    #[error(transparent)]
    Intent(#[from] RecordAudioRemovalIntentError),
}

#[derive(Debug)]
pub enum AudioStagingStop {
    Boundary(AudioRemovalMoveError),
    Transfer(AudioStageFileError),
}

#[derive(Debug)]
pub struct AudioStagingOutcome {
    pub plan_id: String,
    /// Counts only durably acknowledged transfers under this invocation.
    pub staged_tracks: usize,
    pub stop: Option<AudioStagingStop>,
}

impl<S: AudioRemovalJournalStore + 'static> LockedAudioRemovalService<S> {
    /// Stages an explicitly approved recording in reviewed order. A failed
    /// transfer or journal transition stops the sequence and leaves its
    /// committed intent and recovery rows available by plan ID.
    pub async fn stage_approved(
        &self,
        approval: ApprovedAudioRemoval,
        at_ms: i64,
    ) -> Result<AudioStagingOutcome, StageOwnedAudioError>
    where
        S::Unit: 'static,
    {
        let store = self.store.clone();
        self.with_revalidated(approval, move |checked| async move {
            let intent = checked.record_intent(&*store, at_ms).await?;
            let mut outcome = AudioStagingOutcome {
                plan_id: intent.receipt().evidence.id.clone(),
                staged_tracks: 0,
                stop: None,
            };
            for entry in &intent.receipt().entries {
                let ticket = match intent.prepare_move(&*store, entry.ordinal, at_ms).await {
                    Ok(ticket) => ticket,
                    Err(error) => {
                        outcome.stop = Some(AudioStagingStop::Boundary(error));
                        break;
                    }
                };
                match ticket.stage(store.clone(), at_ms).await {
                    Ok(StagedAudioTrack { issue: None, .. }) => outcome.staged_tracks += 1,
                    Ok(StagedAudioTrack {
                        issue: Some(issue), ..
                    }) => {
                        outcome.stop = Some(AudioStagingStop::Transfer(issue));
                        break;
                    }
                    Err(error) => {
                        outcome.stop = Some(AudioStagingStop::Boundary(error));
                        break;
                    }
                }
            }
            Ok(outcome)
        })
        .await?
    }
}
