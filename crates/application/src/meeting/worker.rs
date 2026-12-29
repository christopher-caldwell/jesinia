//! One event-driven consumer for the meeting plans saved by this desktop.
use super::*;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

pub const MEETING_DISCOVERY_PAGE_SIZE: usize = 32;

/// The durable plan snapshot that will be checked again while holding ownership.
pub struct MeetingDiscoveryCandidate {
    pub recording_id: String,
    pub plan: Result<MeetingFinalization, ValidationError>,
}

#[async_trait]
pub trait MeetingDiscoveryQueries: Send + Sync {
    /// Return up to one page of unstarted background plans in recording ID order.
    /// The exclusive cursor is the last recording ID from the previous page.
    async fn unstarted_page(
        &self,
        after: Option<&str>,
    ) -> Result<Vec<MeetingDiscoveryCandidate>, PersistenceError>;
}

#[derive(Debug)]
pub enum MeetingProcessingEvent {
    DiscoveryFailed(PersistenceError),
    Dispatching {
        recording_id: String,
    },
    Finished {
        recording_id: String,
        outcome: Result<MeetingProcessingOutcome, FinalizeMeetingError>,
    },
}

#[derive(Debug)]
pub enum MeetingProcessingOutcome {
    Finalized(Box<MeetingFinalization>),
    NoLongerEligible,
    OwnedElsewhere,
}

#[derive(Debug, thiserror::Error)]
pub enum QueueMeetingResumeError {
    #[error("a meeting resume is already queued or running")]
    Busy,
    #[error("the meeting processing worker has stopped")]
    Closed,
}

struct ResumeRequest {
    recording_id: String,
    slot: OwnedSemaphorePermit,
}

/// Keep one handle and drain its events for the lifetime of the open library.
/// Dropping the handle stops new dispatches. A dispatched finalization settles
/// normally, and the event receiver closes when the worker exits.
pub struct MeetingProcessingWorker {
    wake: mpsc::Sender<()>,
    resume: mpsc::Sender<ResumeRequest>,
    resume_slot: Arc<Semaphore>,
}

impl MeetingProcessingWorker {
    /// Start on the application's Tokio runtime. Discovery runs once on startup
    /// and again after notifications. Events apply backpressure to dispatch.
    pub fn start(
        meetings: Arc<MeetingService>,
        discovery: Arc<dyn MeetingDiscoveryQueries>,
    ) -> (Self, mpsc::Receiver<MeetingProcessingEvent>) {
        let (wake, requests) = mpsc::channel(1);
        let (resume, resumes) = mpsc::channel(1);
        let (events, receiver) = mpsc::channel(16);
        let worker = Self {
            wake,
            resume,
            resume_slot: Arc::new(Semaphore::new(1)),
        };
        // A notification is just a request to re-read committed plans. A single
        // buffered slot also preserves a wake arriving during discovery or inference.
        let _ = worker.wake.try_send(());
        tokio::spawn(Self::run(meetings, discovery, requests, resumes, events));
        (worker, receiver)
    }

    /// Call after a successful capture_and_save. The saved plan, rather than the
    /// receipt or an in-memory task, is the authority for dispatch.
    pub fn notify_saved(&self, saved: &SavedMeeting) {
        if saved.pending_work {
            let _ = self.wake.try_send(());
        }
    }

    /// Queue one explicit, pinned Resume using the same finalization slot as
    /// automatic work. The worker checks for this request between automatic
    /// dispatches. The caller still performs any needed run recovery first.
    pub fn try_resume(&self, recording_id: String) -> Result<(), QueueMeetingResumeError> {
        let slot = self
            .resume_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| QueueMeetingResumeError::Busy)?;
        self.resume
            .try_send(ResumeRequest { recording_id, slot })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Closed(_) => QueueMeetingResumeError::Closed,
                mpsc::error::TrySendError::Full(_) => QueueMeetingResumeError::Busy,
            })
    }

    async fn run(
        meetings: Arc<MeetingService>,
        discovery: Arc<dyn MeetingDiscoveryQueries>,
        mut requests: mpsc::Receiver<()>,
        mut resumes: mpsc::Receiver<ResumeRequest>,
        events: mpsc::Sender<MeetingProcessingEvent>,
    ) {
        loop {
            tokio::select! {
                biased;
                _ = events.closed() => return,
                resume = resumes.recv() => {
                    let Some(resume) = resume else { return };
                    if !Self::resume(&meetings, &requests, &events, resume).await {
                        return;
                    }
                    continue;
                }
                wake = requests.recv() => {
                    if wake.is_none() || requests.is_closed() {
                        return;
                    }
                }
            }
            if !Self::discover(
                &meetings,
                discovery.as_ref(),
                &requests,
                &mut resumes,
                &events,
            )
            .await
            {
                return;
            }
        }
    }

    async fn discover(
        meetings: &MeetingService,
        discovery: &dyn MeetingDiscoveryQueries,
        requests: &mpsc::Receiver<()>,
        resumes: &mut mpsc::Receiver<ResumeRequest>,
        events: &mpsc::Sender<MeetingProcessingEvent>,
    ) -> bool {
        let mut after = None;
        loop {
            if requests.is_closed() || events.is_closed() {
                return false;
            }
            let page = match discovery.unstarted_page(after.as_deref()).await {
                Ok(page) => page,
                Err(error) => {
                    return events
                        .send(MeetingProcessingEvent::DiscoveryFailed(error))
                        .await
                        .is_ok();
                }
            };
            let full = page.len() == MEETING_DISCOVERY_PAGE_SIZE;
            // Advance past every candidate, including those skipped under ownership.
            after = page.last().map(|candidate| candidate.recording_id.clone());
            for MeetingDiscoveryCandidate { recording_id, plan } in page {
                if requests.is_closed() || events.is_closed() {
                    return false;
                }
                if let Ok(resume) = resumes.try_recv()
                    && !Self::resume(meetings, requests, events, resume).await
                {
                    return false;
                }
                let keep_running = match plan.and_then(|plan| {
                    plan.validate_for_recording(&recording_id)?;
                    Ok(plan)
                }) {
                    Ok(plan) if is_unstarted(&plan) => {
                        Self::dispatch(
                            requests,
                            events,
                            recording_id,
                            meetings.finalize_unstarted(plan),
                        )
                        .await
                    }
                    Ok(_) => continue,
                    Err(error) => events
                        .send(MeetingProcessingEvent::Finished {
                            recording_id,
                            outcome: Err(error.into()),
                        })
                        .await
                        .is_ok(),
                };
                if !keep_running {
                    return false;
                }
            }
            if !full {
                return true;
            }
        }
    }

    async fn resume(
        meetings: &MeetingService,
        requests: &mpsc::Receiver<()>,
        events: &mpsc::Sender<MeetingProcessingEvent>,
        ResumeRequest { recording_id, slot }: ResumeRequest,
    ) -> bool {
        let input = FinalizeMeetingInput {
            id: recording_id.clone(),
            model: None,
        };
        Self::dispatch(requests, events, recording_id, async {
            let outcome = meetings
                .finalize(input)
                .await
                .map(Box::new)
                .map(MeetingProcessingOutcome::Finalized);
            drop(slot);
            outcome
        })
        .await
    }

    async fn dispatch(
        requests: &mpsc::Receiver<()>,
        events: &mpsc::Sender<MeetingProcessingEvent>,
        recording_id: String,
        work: impl std::future::Future<Output = Result<MeetingProcessingOutcome, FinalizeMeetingError>>,
    ) -> bool {
        if requests.is_closed()
            || events
                .send(MeetingProcessingEvent::Dispatching {
                    recording_id: recording_id.clone(),
                })
                .await
                .is_err()
            || requests.is_closed()
        {
            return false;
        }
        let outcome = work.await;
        events
            .send(MeetingProcessingEvent::Finished {
                recording_id,
                outcome,
            })
            .await
            .is_ok()
    }
}

fn is_unstarted(plan: &MeetingFinalization) -> bool {
    plan.background_dispatch
        && plan.status == "pending"
        && plan.attempts == 0
        && plan.dismissed_at.is_none()
        && plan.completed.is_empty()
        && plan.failures.is_empty()
}

impl MeetingService {
    async fn finalize_unstarted(
        &self,
        expected: MeetingFinalization,
    ) -> Result<MeetingProcessingOutcome, FinalizeMeetingError> {
        let Some(lease) = self.ownership.try_acquire(&expected.id).await? else {
            return Ok(MeetingProcessingOutcome::OwnedElsewhere);
        };
        // A snapshot may have waited behind another recording. Check the exact
        // saved intent and run evidence while holding the same lease as Resume.
        let Some(detail) = self.queries.detail(&expected.recording_id).await? else {
            return Ok(MeetingProcessingOutcome::NoLongerEligible);
        };
        if Self::read_plan(&detail.recording)?.as_ref() != Some(&expected)
            || detail
                .runs
                .iter()
                .any(|run| run.configuration["meeting_finalization_id"] == expected.id)
        {
            return Ok(MeetingProcessingOutcome::NoLongerEligible);
        }
        self.finalize_owned(detail, expected, lease)
            .await
            .map(Box::new)
            .map(MeetingProcessingOutcome::Finalized)
    }
}
