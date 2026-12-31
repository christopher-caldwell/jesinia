//! Optional text work over the current, corrected meeting transcript.
use super::*;
use crate::recording_work::{
    RecordingAdmissionError, RecordingWorkAdmission, RecordingWorkError, RecordingWorkLease,
    RecordingWorkOwnership, RecordingWorkQueries, finish_recording_work,
};
use jesinia_domain::{
    corrections::{SpeakerOverride, resolve},
    meeting_assistance::*,
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};

mod prompts;

operation_error!(MeetingAssistanceSettingsError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{Conflict=>"conflict"});
operation_error!(MeetingConnectionError,sources{Invalid:ValidationError=>"invalid_input",Provider:CapabilityError=>"provider"},values{InvalidOutput=>"invalid_output"});
operation_error!(MeetingNotesHistoryError,sources{Read:ShowRecordingError=>"nested",Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found",NotMeeting=>"not_meeting"});
operation_error!(SaveMeetingTemplateError,sources{Invalid:ValidationError=>"invalid_input",Persistence:PersistenceError=>"persistence"},values{});
operation_error!(MeetingGenerationError,sources{Read:ShowRecordingError=>"nested",Persistence:PersistenceError=>"persistence",Invalid:ValidationError=>"invalid_input",Provider:CapabilityError=>"provider",RecordingWork:RecordingWorkError=>"recording_work_ownership"},values{Disabled=>"assistance_disabled",NotMeeting=>"not_meeting",NoTranscript=>"no_transcript",InvalidOutput=>"invalid_output",NotFound=>"not_found",TooLong=>"transcript_too_long",TimedOut=>"timed_out",RemovalInProgress=>"content_removal_in_progress"});

#[derive(Clone, Debug, Serialize)]
pub struct MeetingProviderStatus {
    pub provider: MeetingProvider,
    pub compatible: bool,
    pub models: Vec<String>,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedMeetingNotes {
    pub id: String,
    pub recording_id: String,
    pub created_at: String,
    pub route: MeetingRoute,
    pub template: Option<NotesTemplate>,
    pub transcript_fingerprint: String,
    pub notes: MeetingNotes,
}
#[derive(Debug, Clone, Serialize)]
pub struct MeetingNotesRevision {
    #[serde(flatten)]
    pub saved: SavedMeetingNotes,
    pub stale: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AutomaticAssistance {
    pub started_at: String,
    pub kind: String,
    pub outcome: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MeetingAssistanceHistory {
    pub revisions: Vec<MeetingNotesRevision>,
    pub automatic: Vec<AutomaticAssistance>,
}

#[derive(Clone, Debug)]
pub struct GenerateMeetingNotesInput {
    pub recording_id: String,
    pub template_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case", tag = "outcome")]
pub enum MeetingTitleResult {
    Generated { title: String },
    PreservedTitle,
}

#[async_trait]
pub trait MeetingTextGeneration: Send + Sync {
    /// Local model suggestions only. Sign-in and model access are checked by a separate, explicit test.
    async fn check(&self, provider: MeetingProvider) -> Result<Vec<String>, CapabilityError>;
    async fn generate(
        &self,
        route: &MeetingRoute,
        instruction: &str,
        data: &Value,
        schema: &Value,
    ) -> Result<Value, CapabilityError>;
}

#[derive(Clone, Copy)]
pub struct AutomaticMeetingPublication<'a> {
    pub recording_id: &'a str,
    pub finalization_id: &'a str,
    pub candidate_id: &'a str,
}

#[async_trait]
pub trait MeetingAssistanceQueries: RecordingWorkQueries {
    async fn assistance_preferences(
        &self,
    ) -> Result<MeetingAssistancePreferences, PersistenceError>;
    async fn notes_templates(&self) -> Result<Vec<NotesTemplate>, PersistenceError>;
    async fn notes_revisions(
        &self,
        recording_id: &str,
    ) -> Result<Vec<SavedMeetingNotes>, PersistenceError>;
    async fn automatic_publication_is_current(
        &self,
        publication: AutomaticMeetingPublication<'_>,
    ) -> Result<bool, PersistenceError>;

    async fn automatic_assistance(
        &self,
        recording_id: &str,
    ) -> Result<Vec<AutomaticAssistance>, PersistenceError>;
}

#[async_trait]
pub trait MeetingAssistanceWrites: Send + Sync {
    async fn save_assistance_preferences(
        &self,
        preferences: &MeetingAssistancePreferences,
    ) -> Result<bool, PersistenceError>;
    async fn save_notes_template(&self, template: &NotesTemplate) -> Result<(), PersistenceError>;
    async fn append_notes(&self, notes: &SavedMeetingNotes) -> Result<(), PersistenceError>;
    /// Preserve any title override published before this statement, and reject a competing generation.
    async fn publish_generated_title(
        &self,
        recording: &Recording,
        title: &str,
    ) -> Result<bool, PersistenceError>;
    /// A durable claim before starting optional generation prevents automatic replay after interruption.
    async fn claim_automatic(
        &self,
        publication: AutomaticMeetingPublication<'_>,
        kind: &str,
        started_at: &str,
    ) -> Result<bool, PersistenceError>;
    async fn settle_automatic(
        &self,
        recording_id: &str,
        finalization_id: &str,
        kind: &str,
        outcome: &str,
    ) -> Result<(), PersistenceError>;
}

pub struct MeetingAssistanceService {
    library: Arc<LibraryService>,
    speakers: Arc<dyn speakers::SpeakerQueries>,
    queries: Arc<dyn MeetingAssistanceQueries>,
    writes: Arc<dyn MeetingAssistanceWrites>,
    generation: Arc<dyn MeetingTextGeneration>,
    recording_work: RecordingWorkAdmission,
}

#[derive(Clone, Copy)]
enum RequestMode<'a> {
    Manual(&'a Arc<dyn RecordingWorkLease>),
    AutomaticTitle(AutomaticMeetingPublication<'a>),
    AutomaticNotes(AutomaticMeetingPublication<'a>),
}
impl RequestMode<'_> {
    fn permitted(self, preferences: &MeetingAssistancePreferences) -> bool {
        preferences.authorized
            && match self {
                Self::Manual(_) => true,
                Self::AutomaticTitle(_) => preferences.automatic_titles,
                Self::AutomaticNotes(_) => preferences.automatic_notes,
            }
    }
}

impl MeetingAssistanceService {
    pub fn new(
        library: Arc<LibraryService>,
        speakers: Arc<dyn speakers::SpeakerQueries>,
        queries: Arc<dyn MeetingAssistanceQueries>,
        writes: Arc<dyn MeetingAssistanceWrites>,
        generation: Arc<dyn MeetingTextGeneration>,
        recording_work: Arc<dyn RecordingWorkOwnership>,
    ) -> Self {
        let recording_work = RecordingWorkAdmission::new(recording_work, queries.clone());
        Self {
            library,
            speakers,
            queries,
            writes,
            generation,
            recording_work,
        }
    }

    pub async fn preferences(
        &self,
    ) -> Result<MeetingAssistancePreferences, MeetingAssistanceSettingsError> {
        Ok(self.queries.assistance_preferences().await?)
    }

    pub async fn save_preferences(
        &self,
        mut preferences: MeetingAssistancePreferences,
    ) -> Result<MeetingAssistancePreferences, MeetingAssistanceSettingsError> {
        preferences.validate()?;
        if !self
            .writes
            .save_assistance_preferences(&preferences)
            .await?
        {
            return Err(MeetingAssistanceSettingsError::Conflict(
                "Meeting assistance settings changed. Reload them and try again.".into(),
            ));
        }
        preferences.revision += 1;
        Ok(preferences)
    }

    pub async fn provider_status(&self) -> Vec<MeetingProviderStatus> {
        let (claude, codex) = tokio::join!(
            self.generation.check(MeetingProvider::Claude),
            self.generation.check(MeetingProvider::Codex),
        );
        [
            (MeetingProvider::Claude, claude),
            (MeetingProvider::Codex, codex),
        ]
        .into_iter()
        .map(|(provider, result)| match result {
            Ok(models) => MeetingProviderStatus {
                provider,
                compatible: true,
                models,
                detail: "Available. Test the connection to check sign-in and model access.".into(),
            },
            Err(error) => MeetingProviderStatus {
                provider,
                compatible: false,
                models: vec![],
                detail: error.to_string(),
            },
        })
        .collect()
    }

    /// This explicit operation never loads a recording or reads/appends meeting history.
    pub async fn test_connection(&self, route: MeetingRoute) -> Result<(), MeetingConnectionError> {
        route.validate()?;
        let value = self.generation.generate(
            &route,
            "Return the JSON property status with the exact value ready. This is a synthetic connection test.",
            &json!({"example": "A synthetic test of calendar planning."}),
            &prompts::object(json!({"status":{"type":"string","enum":["ready"]}}), &["status"]),
        ).await?;
        if value != json!({"status":"ready"}) {
            return Err(MeetingConnectionError::InvalidOutput("The CLI did not return the expected test result. Check the selected model and try again.".into()));
        }
        Ok(())
    }

    pub async fn templates(&self) -> Result<Vec<NotesTemplate>, PersistenceError> {
        self.queries.notes_templates().await
    }

    pub async fn save_template(
        &self,
        mut template: NotesTemplate,
    ) -> Result<NotesTemplate, SaveMeetingTemplateError> {
        if template.id.is_empty() {
            template.id = Uuid::new_v4().to_string();
        }
        template.name = template.name.trim().to_owned();
        template.instructions = template.instructions.trim().to_owned();
        template.validate()?;
        self.writes.save_notes_template(&template).await?;
        Ok(template)
    }

    pub async fn history(
        &self,
        recording_id: &str,
    ) -> Result<MeetingAssistanceHistory, MeetingNotesHistoryError> {
        let detail = self.library.show(recording_id).await?;
        if !is_meeting(&detail.recording) {
            return Err(MeetingNotesHistoryError::NotMeeting(
                "Meeting notes are available for meetings.".into(),
            ));
        }
        let revisions = self.queries.notes_revisions(recording_id).await?;
        let fingerprint = if revisions.is_empty() {
            String::new()
        } else {
            self.transcript(&detail).await?.fingerprint()
        };
        Ok(MeetingAssistanceHistory {
            revisions: revisions
                .into_iter()
                .map(|saved| MeetingNotesRevision {
                    stale: saved.transcript_fingerprint != fingerprint,
                    saved,
                })
                .collect(),
            automatic: self.queries.automatic_assistance(recording_id).await?,
        })
    }

    pub async fn export_notes(
        &self,
        recording_id: &str,
        revision_id: Option<&str>,
    ) -> Result<String, MeetingNotesHistoryError> {
        let revision = self
            .history(recording_id)
            .await?
            .revisions
            .into_iter()
            .find(|revision| revision_id.is_none_or(|id| revision.saved.id == id))
            .ok_or_else(|| {
                MeetingNotesHistoryError::NotFound("No saved notes match this revision.".into())
            })?;
        Ok(revision.saved.notes.markdown())
    }

    pub async fn generate_title(
        &self,
        recording_id: &str,
    ) -> Result<MeetingTitleResult, MeetingGenerationError> {
        let lease = self.admit_manual(recording_id).await?;
        self.title(recording_id, RequestMode::Manual(&lease)).await
    }

    pub async fn generate_notes(
        &self,
        input: GenerateMeetingNotesInput,
    ) -> Result<MeetingNotesRevision, MeetingGenerationError> {
        let lease = self.admit_manual(&input.recording_id).await?;
        self.notes(input, RequestMode::Manual(&lease)).await
    }

    async fn admit_manual(
        &self,
        recording_id: &str,
    ) -> Result<Arc<dyn RecordingWorkLease>, MeetingGenerationError> {
        self.recording_work
            .admit(recording_id)
            .await
            .map_err(|error| match error {
                RecordingAdmissionError::Blocked => {
                    MeetingGenerationError::RemovalInProgress(error.to_string())
                }
                RecordingAdmissionError::Ownership(error) => error.into(),
                RecordingAdmissionError::Persistence(error) => error.into(),
            })
    }

    async fn title(
        &self,
        recording_id: &str,
        mode: RequestMode<'_>,
    ) -> Result<MeetingTitleResult, MeetingGenerationError> {
        let route = self.route(mode).await?;
        let detail = self.meeting(recording_id).await?;
        if !can_generate_title(&detail.recording) {
            return Ok(MeetingTitleResult::PreservedTitle);
        }
        let transcript = self.transcript(&detail).await?;
        if transcript
            .rows
            .iter()
            .flat_map(|row| row.text.split_whitespace())
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .take(12)
            .count()
            < 12
        {
            return Err(MeetingGenerationError::NoTranscript(
                "There is too little transcript text to write a specific title.".into(),
            ));
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Title {
            title: String,
        }
        let request = prompts::OutputRequest {
            instruction: "Write a specific, concise title identifying the main topic. Avoid generic titles such as Team Meeting. Return only the title field.",
            schema: prompts::object(json!({"title":{"type":"string"}}), &["title"]),
            template: None,
        };
        let output = self.process(&route, mode, transcript, request).await?;
        let title = generated_meeting_title(&decode_output::<Title>(output)?.title)?;
        let writes = self.writes.clone();
        let recording = detail.recording;
        let (published, title) = settle_generation(mode, async move {
            let published = writes.publish_generated_title(&recording, &title).await?;
            Ok((published, title))
        })
        .await?;
        if published {
            Ok(MeetingTitleResult::Generated { title })
        } else {
            Ok(MeetingTitleResult::PreservedTitle)
        }
    }

    async fn notes(
        &self,
        input: GenerateMeetingNotesInput,
        mode: RequestMode<'_>,
    ) -> Result<MeetingNotesRevision, MeetingGenerationError> {
        let route = self.route(mode).await?;
        let detail = self.meeting(&input.recording_id).await?;
        let transcript = self.transcript(&detail).await?;
        if transcript.rows.is_empty() {
            return Err(MeetingGenerationError::NoTranscript(
                "Transcribe this meeting before generating notes.".into(),
            ));
        }
        let fingerprint = transcript.fingerprint();
        let template = if let Some(id) = input.template_id {
            Some(
                self.queries
                    .notes_templates()
                    .await?
                    .into_iter()
                    .find(|t| t.id == id)
                    .ok_or_else(|| {
                        MeetingGenerationError::NotFound("The notes template was not found.".into())
                    })?,
            )
        } else {
            None
        };
        let request = prompts::OutputRequest {
            instruction: "Write a factual summary, decisions, assigned or agreed action items, and useful additional notes grouped under headings. Use empty arrays where there is no evidence. Use null for owner and due date when unspecified. Do not infer decisions, owners, deadlines or identities. An optional user template can guide additional notes and emphasis.",
            schema: prompts::notes_schema(),
            template: template.as_ref(),
        };
        let output = self.process(&route, mode, transcript, request).await?;
        let notes: MeetingNotes = decode_output(output)?;
        notes.validate()?;
        let saved = SavedMeetingNotes {
            id: Uuid::new_v4().to_string(),
            recording_id: input.recording_id,
            created_at: now(),
            route,
            template,
            transcript_fingerprint: fingerprint,
            notes,
        };
        let current = self.meeting(&saved.recording_id).await?;
        let stale = self.transcript(&current).await?.fingerprint() != saved.transcript_fingerprint;
        let writes = self.writes.clone();
        let saved = settle_generation(mode, async move {
            writes.append_notes(&saved).await?;
            Ok(saved)
        })
        .await?;
        Ok(MeetingNotesRevision { saved, stale })
    }

    async fn meeting(&self, id: &str) -> Result<RecordingDetail, MeetingGenerationError> {
        let detail = self.library.show(id).await?;
        if !is_meeting(&detail.recording) {
            return Err(MeetingGenerationError::NotMeeting(
                "Meeting assistance is available for meetings.".into(),
            ));
        }
        Ok(detail)
    }

    async fn transcript(&self, detail: &RecordingDetail) -> Result<Transcript, PersistenceError> {
        let profiles = self.speakers.profiles().await?;
        Ok(Transcript::from_detail(detail, &profiles))
    }

    async fn route(&self, mode: RequestMode<'_>) -> Result<MeetingRoute, MeetingGenerationError> {
        let preferences = self.queries.assistance_preferences().await?;
        if mode.permitted(&preferences)
            && let Some(route) = preferences.route
        {
            route.validate()?;
            return Ok(route);
        }
        Err(MeetingGenerationError::Disabled(
            "Enable meeting assistance in Settings → Privacy & AI.".into(),
        ))
    }

    async fn send(
        &self,
        route: &MeetingRoute,
        mode: RequestMode<'_>,
        instruction: &str,
        data: &Value,
        schema: &Value,
    ) -> Result<Value, MeetingGenerationError> {
        if self.route(mode).await? != *route {
            return Err(MeetingGenerationError::Disabled(
                "The meeting CLI or model changed. Generate again with the saved settings.".into(),
            ));
        }
        if let RequestMode::AutomaticTitle(publication) | RequestMode::AutomaticNotes(publication) =
            mode
            && !self
                .queries
                .automatic_publication_is_current(publication)
                .await?
        {
            return Err(MeetingGenerationError::Disabled(
                "The first meeting transcript changed before automatic generation.".into(),
            ));
        }
        if let RequestMode::Manual(lease) = mode {
            lease.verify().await?;
        }
        Ok(self
            .generation
            .generate(route, instruction, data, schema)
            .await?)
    }

    async fn process(
        &self,
        route: &MeetingRoute,
        mode: RequestMode<'_>,
        transcript: Transcript,
        request: prompts::OutputRequest<'_>,
    ) -> Result<Value, MeetingGenerationError> {
        tokio::time::timeout(
            Duration::from_secs(600),
            prompts::generate(self, route, mode, transcript, request),
        )
        .await
        .map_err(|_| {
            MeetingGenerationError::TimedOut(
                "Meeting generation exceeded ten minutes. Try again with a faster model.".into(),
            )
        })?
    }

    pub(crate) async fn automatic_enabled(
        &self,
        plan: &crate::meeting::MeetingFinalization,
        candidate_id: &str,
    ) -> Result<bool, PersistenceError> {
        let preferences = self.queries.assistance_preferences().await?;
        Ok(preferences.authorized
            && preferences.route.is_some()
            && (preferences.automatic_titles || preferences.automatic_notes)
            && self
                .queries
                .automatic_publication_is_current(AutomaticMeetingPublication {
                    recording_id: &plan.recording_id,
                    finalization_id: &plan.id,
                    candidate_id,
                })
                .await?)
    }

    /// Continues the finalization checkpoint after verified first publication.
    pub(crate) async fn after_finalization(
        &self,
        plan: &crate::meeting::MeetingFinalization,
        candidate_id: &str,
    ) -> Result<(), PersistenceError> {
        let publication = AutomaticMeetingPublication {
            recording_id: &plan.recording_id,
            finalization_id: &plan.id,
            candidate_id,
        };
        let detail = match self.library.show(&plan.recording_id).await {
            Ok(detail) => detail,
            Err(ShowRecordingError::Persistence(error)) => return Err(error),
            Err(_) => return Ok(()),
        };
        if !is_meeting(&detail.recording)
            || incomplete_capture(&detail.recording)
            || detail.segments.is_empty()
        {
            return Ok(());
        }
        let preferences = self.queries.assistance_preferences().await?;
        let id = plan.recording_id.as_str();
        for (kind, mode) in [
            ("title", RequestMode::AutomaticTitle(publication)),
            ("notes", RequestMode::AutomaticNotes(publication)),
        ] {
            if !mode.permitted(&preferences)
                || (kind == "title" && !can_generate_title(&detail.recording))
                || !self
                    .writes
                    .claim_automatic(publication, kind, &now())
                    .await?
            {
                continue;
            }
            let result = match mode {
                RequestMode::AutomaticTitle(_) => {
                    self.title(id, mode).await.map(|result| match result {
                        MeetingTitleResult::Generated { .. } => "Title saved.",
                        MeetingTitleResult::PreservedTitle => "Existing title kept.",
                    })
                }
                RequestMode::AutomaticNotes(_) => self
                    .notes(
                        GenerateMeetingNotesInput {
                            recording_id: id.into(),
                            template_id: None,
                        },
                        mode,
                    )
                    .await
                    .map(|_| "Notes saved."),
                RequestMode::Manual(_) => unreachable!(),
            };
            let outcome = result
                .map(str::to_owned)
                .unwrap_or_else(|error| match error {
                    MeetingGenerationError::Persistence(_) | MeetingGenerationError::Read(_) => {
                        "The result could not be saved. Open the meeting to try again.".into()
                    }
                    other => other.to_string(),
                });
            self.writes
                .settle_automatic(id, &plan.id, kind, &outcome)
                .await?;
        }
        Ok(())
    }
}

fn decode_output<T: serde::de::DeserializeOwned>(
    value: Value,
) -> Result<T, MeetingGenerationError> {
    serde_json::from_value(value).map_err(|_| {
        MeetingGenerationError::InvalidOutput(
            "The CLI returned an invalid result. Try again or choose another model.".into(),
        )
    })
}

pub fn is_meeting(recording: &Recording) -> bool {
    recording.source_kind == "meeting"
        && match recording.metadata["capture_mode"].as_str() {
            Some("dictation") => false,
            Some("meeting") => true,
            _ => {
                !(recording.source_key.starts_with("parakeet:capture:")
                    && recording
                        .source_title
                        .strip_prefix("Dictation ")
                        .is_some_and(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).is_ok()))
            }
        }
}

/// SQLite can finish a dispatched write after the awaiting task is cancelled.
/// Once settlement begins, its worker owns the lease until the write returns.
async fn settle_generation<T: Send + 'static>(
    mode: RequestMode<'_>,
    write: impl std::future::Future<Output = Result<T, PersistenceError>> + Send + 'static,
) -> Result<T, MeetingGenerationError> {
    if let RequestMode::Manual(lease) = mode {
        lease.verify().await?;
        let result = finish_recording_work(lease.clone(), |_| write)
            .await
            .map_err(CapabilityError::new)?;
        return result.map_err(Into::into);
    }
    write.await.map_err(Into::into)
}

pub fn can_generate_title(recording: &Recording) -> bool {
    is_meeting(recording)
        && recording.title_override.is_none()
        && (recording.generated_title.is_some()
            || (recording.source_key.starts_with("parakeet:capture:")
                && recording.metadata["app_fallback_title"]
                    .as_bool()
                    .unwrap_or_else(|| {
                        recording
                            .source_title
                            .strip_prefix("Meeting ")
                            .is_some_and(|stamp| {
                                chrono::DateTime::parse_from_rfc3339(stamp).is_ok()
                            })
                    })))
}

fn incomplete_capture(recording: &Recording) -> bool {
    let capture = &recording.metadata["capture"];
    let unhealthy = |source: &str| {
        let report = &capture["sourceAlignment"][source];
        report["writtenFrameCount"].as_u64().unwrap_or(0) == 0
            || report["errors"]
                .as_array()
                .is_some_and(|errors| !errors.is_empty())
    };
    matches!(
        recording.metadata["state"].as_str(),
        Some("recovered_partial" | "partial_needs_inspection")
    ) || capture["recoveredFromCrash"] == true
        || capture["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty())
        || (capture["requestedSystemAudio"] == true && unhealthy("system"))
        || (capture["requestedMicrophoneUID"].is_string() && unhealthy("microphone"))
}

struct Transcript {
    rows: Vec<TranscriptRow>,
}
#[derive(Serialize)]
struct TranscriptRow {
    start_ms: Option<i64>,
    end_ms: Option<i64>,
    speaker: String,
    text: String,
}

impl Transcript {
    fn from_detail(detail: &RecordingDetail, profiles: &[SpeakerProfile]) -> Self {
        let names: BTreeMap<_, _> = profiles
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str()))
            .collect();
        let attributions: BTreeMap<_, _> = detail
            .attributions
            .iter()
            .map(|a| (a.segment_id.as_str(), a))
            .collect();
        let mut anonymous = BTreeMap::new();
        let rows = detail
            .segments
            .iter()
            .filter_map(|segment| {
                let correction = resolve(&segment.id, &detail.corrections);
                let text = correction.text.unwrap_or_else(|| segment.text.clone());
                if text.trim().is_empty() {
                    return None;
                }
                let speaker = match correction.speaker {
                    Some(SpeakerOverride::Unknown) => "Unknown speaker".into(),
                    Some(SpeakerOverride::Group(label)) => format!("Group: {label}"),
                    Some(SpeakerOverride::Profile(id)) => names
                        .get(id.as_str())
                        .copied()
                        .unwrap_or("Unknown speaker")
                        .into(),
                    None => attributions
                        .get(segment.id.as_str())
                        .filter(|a| {
                            a.state == "anonymous_model_attribution"
                                && a.anonymous_speakers.len() == 1
                        })
                        .map(|a| {
                            let next = anonymous.len() + 1;
                            let index = anonymous
                                .entry((
                                    segment.track_id.as_deref(),
                                    a.anonymous_speakers[0].as_str(),
                                ))
                                .or_insert(next);
                            format!("Unidentified speaker {index}")
                        })
                        .unwrap_or_else(|| "Unknown speaker".into()),
                };
                Some(TranscriptRow {
                    start_ms: segment.start_ms,
                    end_ms: segment.end_ms,
                    speaker,
                    text,
                })
            })
            .collect();
        Self { rows }
    }

    fn fingerprint(&self) -> String {
        let data = serde_json::to_vec(&self.rows).expect("transcript fields are JSON serializable");
        format!("{:x}", Sha256::digest(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_provenance_wins_over_title_patterns_and_guards_partial_meetings() {
        let mut recording = Recording {
            id: "fixture".into(),
            source_key: "parakeet:capture:fixture".into(),
            source_kind: "meeting".into(),
            source_title: "Meeting 2026-12-27T12:00:00Z".into(),
            title_override: None,
            generated_title: None,
            created_at: now(),
            duration_ms: None,
            metadata: json!({"capture_mode":"dictation","app_fallback_title":true}),
        };
        assert!(!is_meeting(&recording));
        assert!(!can_generate_title(&recording));
        recording.metadata = json!({"capture_mode":"meeting","app_fallback_title":false});
        assert!(is_meeting(&recording));
        assert!(!can_generate_title(&recording));
        recording.metadata = json!({"capture_mode":"meeting","app_fallback_title":true,"state":"partial_needs_inspection"});
        assert!(can_generate_title(&recording));
        assert!(incomplete_capture(&recording));
        recording.metadata = json!({});
        assert!(can_generate_title(&recording));
        recording.source_key = "macparakeet:meeting:fixture".into();
        assert!(!can_generate_title(&recording));
    }
}
