use super::*;
use jesinia_application::recording_work::RecordingWorkOwnership;
use jesinia_application::voice_review::*;
use jesinia_infrastructure::audio::{LocalAudioIdentity, LocalClipScreener};

#[derive(Subcommand)]
pub(crate) enum MeCommand {
    Show,
    Mark { profile: String },
    Clear { profile: String },
}

impl MeCommand {
    pub(crate) fn writes(&self) -> bool {
        !matches!(self, Self::Show)
    }

    pub(crate) async fn execute(self, speakers: &SpeakerService) -> anyhow::Result<Value> {
        match self {
            Self::Show => Ok(json!({"profile_id": speakers.me().await?})),
            Self::Mark { profile } => {
                speakers.mark_me(&profile).await?;
                Ok(json!({"profile_id": profile}))
            }
            Self::Clear { profile } => {
                speakers.clear_me(&profile).await?;
                Ok(json!({"cleared_profile_id": profile}))
            }
        }
    }
}

pub(crate) async fn example_counts(speakers: &SpeakerService) -> anyhow::Result<Value> {
    let counts: std::collections::HashMap<_, _> = speakers
        .example_counts()
        .await?
        .into_iter()
        .map(|count| (count.profile_id, (count.examples, count.recordings)))
        .collect();
    Ok(json!(
        speakers
            .profiles()
            .await?
            .into_iter()
            .map(|person| {
                let (examples, recordings) = counts.get(&person.id).copied().unwrap_or_default();
                json!({"profile_id": person.id, "examples": examples, "recordings": recordings})
            })
            .collect::<Vec<_>>()
    ))
}

#[derive(Args)]
pub(crate) struct TeachTurns {
    recording: String,
    profile: String,
    #[arg(required = true, num_args = 1..)]
    segments: Vec<String>,
    /// Retry a recoverable teaching failure once during this invocation.
    #[arg(long)]
    retry_once: bool,
}

impl TeachTurns {
    pub(crate) async fn execute(
        self,
        library: &LibraryService,
        speakers: &SpeakerService,
    ) -> anyhow::Result<Value> {
        let document = jesinia_presentation::Document::new(library.show(&self.recording).await?);
        let mut turns = Vec::new();
        let mut rows = Vec::new();
        for id in &self.segments {
            let turn = document.reviewed_turn(id).ok_or_else(|| {
                ReviewRefused("not_found", format!("Current segment not found: {id}"))
            })?;
            let index = document
                .segments
                .iter()
                .position(|segment| &segment.id == id)
                .expect("reviewed Current segment has a reader row");
            rows.push(json!({"segment": document.segments[index], "text": document.text(index)}));
            turns.push(turn);
        }
        let person = find_profile(speakers, &self.profile).await?;
        if !confirm(
            "Name the reviewed turns and teach from eligible audio",
            json!({
                "recording_id": self.recording, "person": person, "turns": rows,
            }),
        )
        .await?
        {
            return Ok(declined());
        }
        if turns.len() == 1 {
            let result = speakers
                .assign_and_teach(AssignAndTeachInput {
                    turn: turns.pop().expect("one turn"),
                    profile_id: self.profile,
                    confirmed: true,
                })
                .await?;
            return Ok(assignment_json(speakers, result, self.retry_once).await);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let result = cancellable(
            || stop(&cancel),
            speakers.assign_and_teach_batch(AssignAndTeachBatchInput {
                turns,
                profile_id: self.profile,
                confirmed: true,
                cancel: cancel.clone(),
            }),
        )
        .await??;
        let cancelled = result.cancelled();
        let joined: Vec<_> = result
            .joined
            .iter()
            .map(|join| {
                json!({
                    "segments": join.segment_ids, "stopped": join.stopped,
                })
            })
            .collect();
        let mut rows = Vec::with_capacity(result.rows.len());
        let mut retried: Vec<(Box<TeachingRetry>, Value)> = Vec::new();
        for row in result.rows {
            let outcome = match row.outcome {
                BatchTurnOutcome::Named(result) => {
                    let teaching = match result.teaching {
                        TeachingOutcome::Retryable { retry, .. }
                            if self.retry_once && !cancel.load(Ordering::SeqCst) =>
                        {
                            if let Some((_, tried)) = retried
                                .iter()
                                .find(|(checked, _)| checked.covers_decision(&result.correction_id))
                            {
                                tried.clone()
                            } else {
                                let outcome = teaching_json(speakers.retry_teaching(&retry).await);
                                retried.push((retry, outcome.clone()));
                                outcome
                            }
                        }
                        teaching => teaching_json(teaching),
                    };
                    json!({"status": "named", "correction_id": result.correction_id, "teaching": teaching})
                }
                BatchTurnOutcome::NotSaved(error) => {
                    json!({"status": "not_saved", "kind": error.kind(), "message": error.to_string()})
                }
                BatchTurnOutcome::NotAttempted => json!({"status": "not_attempted"}),
            };
            rows.push(json!({"segment_id": row.segment_id, "outcome": outcome}));
        }
        Ok(json!({"rows": rows, "cancelled": cancelled, "joined": joined}))
    }
}

async fn find_profile(speakers: &SpeakerService, profile: &str) -> anyhow::Result<SpeakerProfile> {
    speakers
        .profiles()
        .await?
        .into_iter()
        .find(|person| person.id == profile)
        .ok_or_else(|| {
            ReviewRefused("not_found", format!("Speaker profile not found: {profile}")).into()
        })
}

fn teaching_json(teaching: TeachingOutcome) -> Value {
    match teaching {
        TeachingOutcome::Saved(example) => json!({"status": "saved", "example": example}),
        TeachingOutcome::AlreadyPresent(example) => {
            json!({"status": "already_present", "example": example})
        }
        TeachingOutcome::Skipped(reason) => {
            json!({"status": "skipped", "reason": reason.explanation()})
        }
        TeachingOutcome::Retryable { reason, .. } => {
            json!({"status": "retryable", "reason": reason})
        }
    }
}

async fn assignment_json(
    speakers: &SpeakerService,
    result: AssignAndTeachResult,
    retry_once: bool,
) -> Value {
    let teaching = match result.teaching {
        TeachingOutcome::Retryable { retry, .. } if retry_once => {
            speakers.retry_teaching(&retry).await
        }
        outcome => outcome,
    };
    json!({"correction_id": result.correction_id, "teaching": teaching_json(teaching)})
}

#[derive(Args)]
pub(crate) struct CandidateKey {
    recording: String,
    segment: String,
    #[arg(long)]
    pass_id: String,
}

#[derive(Subcommand)]
pub(crate) enum RematchCommand {
    /// Compare an existing recording and save the guarded result.
    Run {
        recording: String,
    },
    History {
        recording: String,
    },
    Candidates {
        recording: String,
    },
    Confirm {
        #[command(flatten)]
        key: CandidateKey,
        /// Choose another person instead of the suggested person.
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        retry_once: bool,
    },
    Reject {
        #[command(flatten)]
        key: CandidateKey,
    },
    UndoRejection {
        recording: String,
        segment: String,
        correction: String,
    },
}

fn candidate_json(candidate: &RematchCandidate) -> Value {
    json!({
        "recording_id": candidate.recording_id, "pass_id": candidate.pass_id,
        "segment_id": candidate.segment_id, "profile_id": candidate.profile_id,
        "profile_name": candidate.profile_name, "newly": candidate.newly, "score": candidate.score,
        "margin": candidate.margin, "interval": candidate.interval, "evidence": candidate.evidence,
    })
}

fn saved_pass_json(pass: &SavedRematchPass) -> Value {
    let mut output = json!(pass);
    output["outcomes"] =
        json!(pass.outcomes.iter().map(|row| json!({
        "segment_id": row.segment_id, "profile_id": row.profile_id, "result": row.result,
    })).collect::<Vec<_>>());
    let counts = pass.counts();
    output["counts"] = json!({
        "segments": counts.segments, "confirmed": counts.confirmed, "compared": counts.compared,
        "suggested": counts.suggested, "newly_suggested": counts.newly_suggested,
        "unresolved": counts.unresolved, "skipped": counts.skipped,
        "profiles": counts.profiles.iter().map(|profile| json!({
            "profile_id": profile.profile_id, "confirmed": profile.confirmed,
            "suggested": profile.suggested, "newly_suggested": profile.newly_suggested,
        })).collect::<Vec<_>>(),
    });
    output
}

async fn candidate(
    service: &RematchReviewService,
    key: &CandidateKey,
) -> anyhow::Result<RematchCandidate> {
    service
        .candidates(&key.recording)
        .await?
        .into_iter()
        .find(|candidate| candidate.pass_id == key.pass_id && candidate.segment_id == key.segment)
        .ok_or_else(|| {
            ReviewRefused(
                "conflict",
                "The requested candidate is no longer live. List candidates again.".into(),
            )
            .into()
        })
}

impl RematchCommand {
    pub(crate) fn writes(&self) -> bool {
        !matches!(self, Self::History { .. } | Self::Candidates { .. })
    }

    pub(crate) async fn execute(
        self,
        rematch: RematchService,
        history: RematchHistoryService,
        review: RematchReviewService,
        speakers: &SpeakerService,
    ) -> anyhow::Result<Value> {
        match self {
            Self::Run { recording } => {
                let cancel = Arc::new(AtomicBool::new(false));
                let pass = cancellable(|| stop(&cancel), async {
                    let report = rematch
                        .rematch(RematchInput {
                            recording_id: recording,
                            cancel: cancel.clone(),
                        })
                        .await?;
                    if cancel.load(Ordering::SeqCst) {
                        return Err(anyhow::Error::new(ReviewRefused(
                            "cancelled",
                            "Comparison cancelled before saving.".into(),
                        )));
                    }
                    Ok(saved_pass_json(&history.save(&report).await?))
                })
                .await??;
                Ok(pass)
            }
            Self::History { recording } => {
                let passes = history.load(&recording).await?;
                Ok(
                    json!({"latest": passes.latest.as_ref().map(saved_pass_json), "previous": passes.previous.as_ref().map(saved_pass_json)}),
                )
            }
            Self::Candidates { recording } => Ok(json!(
                review
                    .candidates(&recording)
                    .await?
                    .iter()
                    .map(candidate_json)
                    .collect::<Vec<_>>()
            )),
            Self::Confirm {
                key,
                profile,
                retry_once,
            } => {
                let shown = candidate(&review, &key).await?;
                let profile_id = profile.unwrap_or_else(|| shown.profile_id.clone());
                let person = find_profile(speakers, &profile_id).await?;
                if !confirm(
                    "Name this turn and teach from eligible audio",
                    json!({"candidate": candidate_json(&shown), "person": person}),
                )
                .await?
                {
                    return Ok(declined());
                }
                let service = RematchConfirmService::new(review, speakers.clone());
                let result = service
                    .confirm(ConfirmRematchInput {
                        candidate: shown,
                        profile_id,
                        confirmed: true,
                    })
                    .await?;
                Ok(assignment_json(speakers, result, retry_once).await)
            }
            Self::Reject { key } => {
                let shown = candidate(&review, &key).await?;
                if !confirm("Reject this suggestion", candidate_json(&shown)).await? {
                    return Ok(declined());
                }
                let result = review
                    .reject(RejectRematchInput { candidate: shown })
                    .await?;
                Ok(
                    json!({"recording_id": result.recording_id, "segment_id": result.segment_id, "correction_id": result.correction_id}),
                )
            }
            Self::UndoRejection {
                recording,
                segment,
                correction,
            } => {
                review
                    .undo_rejection(&RematchRejection {
                        recording_id: recording,
                        segment_id: segment,
                        correction_id: correction.clone(),
                    })
                    .await?;
                Ok(json!({"undone": correction}))
            }
        }
    }
}

#[derive(Args)]
pub(crate) struct SampleSelection {
    recording: String,
    track: String,
    batch: String,
    profile: String,
}

impl From<SampleSelection> for SelectVoiceSamplesInput {
    fn from(s: SampleSelection) -> Self {
        Self {
            recording_id: s.recording,
            track_id: s.track,
            batch_id: s.batch,
            profile_id: s.profile,
        }
    }
}

#[derive(Args)]
pub(crate) struct SampleChoice {
    #[command(flatten)]
    selection: SampleSelection,
    segment: String,
    #[arg(long)]
    review_revision: String,
}

#[derive(Subcommand)]
pub(crate) enum VoiceSamplesCommand {
    Screen(SampleSelection),
    Audition(SampleChoice),
    /// Play the reviewed clip, then ask for human verification before teaching.
    Teach(SampleChoice),
}

fn screened_json(review: &VoiceSampleReview) -> Value {
    json!({
        "person_name": review.person_name,
        "review_revision": review.review_revision,
        "speaker_run_id": review.speaker_run_id,
        "samples": review.samples.iter().map(|sample| json!({
            "segment_id": sample.segment_id, "correction_id": sample.correction_id,
            "voice": sample.voice, "interval": sample.clip.interval,
        })).collect::<Vec<_>>(),
        "skipped": review.skipped.iter().map(|(segment, why)| json!({
            "segment_id": segment, "reason": format!("{why:?}"),
        })).collect::<Vec<_>>(),
        "limits": review.limits.iter().map(|limit| format!("{limit:?}")).collect::<Vec<_>>(),
    })
}

impl VoiceSamplesCommand {
    pub(crate) fn writes(&self) -> bool {
        matches!(self, Self::Teach(_))
    }

    pub(crate) async fn execute(
        self,
        store: Arc<SqliteStore>,
        ownership: Arc<dyn RecordingWorkOwnership>,
        player: Arc<dyn AudioPlayback>,
        speakers: &SpeakerService,
    ) -> anyhow::Result<Value> {
        let samples = VoiceSampleService::new(store.clone(), store.clone(), store.clone());
        let files = Arc::new(LocalAudioIdentity);
        let screening = VoiceScreeningService::new(
            samples.clone(),
            ownership.clone(),
            store.clone(),
            Arc::new(LocalClipScreener),
            files.clone(),
        );
        let auditions = VoiceAuditionService::new(samples, ownership, store, player, files);
        let teach = matches!(self, Self::Teach(_));
        if teach && (!std::io::stdin().is_terminal() || !std::io::stderr().is_terminal()) {
            return Err(ReviewRefused(
                "confirmation_required",
                "Voice teaching requires an interactive terminal.".into(),
            )
            .into());
        }
        match self {
            Self::Screen(selection) => Ok(screened_json(
                screening.screen(selection.into()).await?.review(),
            )),
            Self::Audition(choice) | Self::Teach(choice) => {
                let screened = screening.screen(choice.selection.into()).await?;
                if screened.review().review_revision != choice.review_revision {
                    return Err(ReviewRefused(
                        "conflict",
                        "The screened samples changed. Screen them again.".into(),
                    )
                    .into());
                }
                let audition = auditions.audition(&screened, &choice.segment).await?;
                let shown = json!({"person_name": screened.review().person_name,
                    "segment_id": audition.segment_id(), "interval": audition.interval(),
                    "played_at": audition.played_at(), "review_revision": audition.review_revision(),
                });
                if !teach {
                    return Ok(shown);
                }
                if !confirm(
                    "Confirm the named person spoke alone in the clip and save this example",
                    shown,
                )
                .await?
                {
                    return Ok(declined());
                }
                let result = speakers
                    .teach_audition(TeachAuditionedSampleInput {
                        audition,
                        confirmed: true,
                    })
                    .await?;
                value(result)
            }
        }
    }
}
