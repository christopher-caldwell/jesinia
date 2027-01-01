use super::*;
use jesinia_application::meeting::{MeetingService, RestartRecognitionInput};
use jesinia_domain::recognition::{AnalysisModel, SuggestionStrictness};

#[derive(Clone, Copy, clap::ValueEnum)]
enum Preset {
    Cautious,
    Balanced,
    Frequent,
}

#[derive(Args)]
pub(crate) struct RecognitionChoice {
    #[arg(long, value_enum, conflicts_with_all = ["minimum_score", "minimum_margin", "minimum_examples", "single_candidate_minimum_score"])]
    preset: Option<Preset>,
    #[arg(long, required_unless_present = "preset")]
    minimum_score: Option<f64>,
    #[arg(long, required_unless_present = "preset")]
    minimum_margin: Option<f64>,
    #[arg(long, required_unless_present = "preset")]
    minimum_examples: Option<usize>,
    #[arg(long)]
    single_candidate_minimum_score: Option<f64>,
}

impl RecognitionChoice {
    fn rules(self, model: &str) -> anyhow::Result<(MatchPolicy, Option<f64>)> {
        if let Some(preset) = self.preset {
            let strictness = match preset {
                Preset::Cautious => SuggestionStrictness::Cautious,
                Preset::Balanced => SuggestionStrictness::Balanced,
                Preset::Frequent => SuggestionStrictness::Frequent,
            };
            return strictness
                .rules(model)
                .map(|(p, floor)| (p, Some(floor)))
                .ok_or_else(|| {
                    ValidationError(
                        "This preset is unavailable for the selected voice model.".into(),
                    )
                    .into()
                });
        }
        Ok((
            MatchPolicy {
                minimum_score: self.minimum_score.expect("clap requires a score"),
                minimum_margin: self.minimum_margin.expect("clap requires a margin"),
                minimum_examples: self
                    .minimum_examples
                    .expect("clap requires an example count"),
            },
            self.single_candidate_minimum_score,
        ))
    }
}

#[derive(Subcommand)]
pub(crate) enum RecognitionCommand {
    /// Read saved recognition and the selected voice model.
    Status,
    /// Opt future meetings into speaker suggestions.
    Enable {
        #[arg(long)]
        expected_revision: u64,
        #[arg(long)]
        model: String,
        #[arg(long)]
        model_revision: String,
        #[command(flatten)]
        choice: RecognitionChoice,
    },
    Disable,
    RestartOffer {
        recording: String,
    },
    Restart {
        recording: String,
        #[arg(long)]
        expected_analysis_id: String,
        #[arg(long, required = true)]
        confirm: bool,
    },
}

impl RecognitionCommand {
    pub(crate) fn writes(&self) -> bool {
        matches!(
            self,
            Self::Enable { .. } | Self::Disable | Self::Restart { .. }
        )
    }

    pub(crate) async fn execute(
        self,
        store: Arc<SqliteStore>,
        models: Arc<dyn LocalModels>,
        meeting: &MeetingService,
    ) -> anyhow::Result<Value> {
        let settings = MeetingRecognitionSettingsService::new(store.clone(), store, models);
        match self {
            Self::Status => {
                let status = settings.status().await?;
                Ok(json!({"revision": status.preferences.revision, "preferences": status.preferences, "selected": {
                    "model": status.selected.model, "ready": status.selected.ready,
                }, "saved_ready": status.saved_ready}))
            }
            Self::Enable { expected_revision, model, model_revision, choice } => {
                let (policy, single_candidate_minimum_score) = choice.rules(&model)?;
                value(settings.enable(EnableMeetingRecognitionInput {
                    shown_revision: expected_revision,
                    shown_model: AnalysisModel { id: model, revision: model_revision },
                    policy,
                    single_candidate_minimum_score,
                }).await?)
            }
            Self::Disable => value(settings.disable().await?),
            Self::RestartOffer { recording } => Ok(meeting.recognition_restart_offer(&recording).await?.map_or(Value::Null, |offer| {
                json!({"recording_id": offer.recording_id, "analysis_id": offer.analysis_id})
            })),
            Self::Restart { recording, expected_analysis_id, confirm } => {
                if !confirm {
                    return Err(ReviewRefused("confirmation_required", "Confirm the reviewed analysis restart.".into()).into());
                }
                value(meeting.restart_recognition(RestartRecognitionInput {
                    recording_id: recording,
                    expected_analysis_id,
                }).await?)
            }
        }
    }
}
