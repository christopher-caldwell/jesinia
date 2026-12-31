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
    /// Every other unstarted plan this worker will still reach, replacing any
    /// earlier list. Sent in order with dispatch events while work is running.
    Waiting {
        recording_ids: Vec<String>,
    },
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
        let rewake = wake.downgrade();
        let worker = Self {
            wake,
            resume,
            resume_slot: Arc::new(Semaphore::new(1)),
        };
        // A notification is just a request to re-read committed plans. A single
        // buffered slot also preserves a wake arriving during discovery or inference.
        let _ = worker.wake.try_send(());
        let queue = Queue {
            discovery,
            rewake,
            requests,
            events,
            announced: false,
        };
        tokio::spawn(Self::run(meetings, queue, resumes));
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
        mut queue: Queue,
        mut resumes: mpsc::Receiver<ResumeRequest>,
    ) {
        loop {
            tokio::select! {
                biased;
                _ = queue.events.closed() => return,
                resume = resumes.recv() => {
                    let Some(resume) = resume else { return };
                    if !queue.resume(&meetings, resume, None).await {
                        return;
                    }
                    continue;
                }
                wake = queue.requests.recv() => {
                    if wake.is_none() || queue.requests.is_closed() {
                        return;
                    }
                }
            }
            if !queue.discover(&meetings, &mut resumes).await {
                return;
            }
        }
    }
}

/// The worker's side of the channels, plus what it last said was waiting.
struct Queue {
    discovery: Arc<dyn MeetingDiscoveryQueries>,
    rewake: mpsc::WeakSender<()>,
    requests: mpsc::Receiver<()>,
    events: mpsc::Sender<MeetingProcessingEvent>,
    announced: bool,
}

impl Queue {
    fn closed(&self) -> bool {
        self.requests.is_closed() || self.events.is_closed()
    }

    async fn discover(
        &mut self,
        meetings: &MeetingService,
        resumes: &mut mpsc::Receiver<ResumeRequest>,
    ) -> bool {
        let mut after = None;
        // IDs above this one are still ahead of this pass.
        let mut handled = String::new();
        loop {
            if self.closed() {
                return false;
            }
            let page = match self.discovery.unstarted_page(after.as_deref()).await {
                Ok(page) => page,
                Err(error) => {
                    return self
                        .events
                        .send(MeetingProcessingEvent::DiscoveryFailed(error))
                        .await
                        .is_ok();
                }
            };
            let full = page.len() == MEETING_DISCOVERY_PAGE_SIZE;
            // Advance past every candidate, including those skipped under ownership.
            after = page.last().map(|candidate| candidate.recording_id.clone());
            for MeetingDiscoveryCandidate { recording_id, plan } in page {
                if self.closed() {
                    return false;
                }
                if let Ok(resume) = resumes.try_recv()
                    && !self.resume(meetings, resume, Some(handled.clone())).await
                {
                    return false;
                }
                handled.clone_from(&recording_id);
                let keep_running = match plan.and_then(|plan| {
                    plan.validate_for_recording(&recording_id)?;
                    Ok(plan)
                }) {
                    Ok(plan) if is_unstarted(&plan) => {
                        self.dispatch(
                            recording_id,
                            Some(handled.clone()),
                            meetings.finalize_unstarted(plan),
                        )
                        .await
                    }
                    Ok(_) => continue,
                    Err(error) => self
                        .events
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
                // With no further pass due, nothing listed is still waiting.
                if self.announced && self.requests.is_empty() {
                    self.announced = false;
                    let recording_ids = Vec::new();
                    let event = MeetingProcessingEvent::Waiting { recording_ids };
                    return self.events.send(event).await.is_ok();
                }
                return true;
            }
        }
    }

    async fn resume(
        &mut self,
        meetings: &MeetingService,
        ResumeRequest { recording_id, slot }: ResumeRequest,
        ahead: Option<String>,
    ) -> bool {
        let input = FinalizeMeetingInput {
            id: recording_id.clone(),
            model: None,
        };
        self.dispatch(recording_id, ahead, async {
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

    /// `ahead` is the discovery position while a pass is in progress.
    async fn dispatch(
        &mut self,
        recording_id: String,
        ahead: Option<String>,
        work: impl std::future::Future<Output = Result<MeetingProcessingOutcome, FinalizeMeetingError>>,
    ) -> bool {
        if self.requests.is_closed()
            || self
                .events
                .send(MeetingProcessingEvent::Dispatching {
                    recording_id: recording_id.clone(),
                })
                .await
                .is_err()
            || self.requests.is_closed()
        {
            return false;
        }
        // A wake received here means another pass will revisit every plan.
        let mut woken = false;
        let outcome = {
            let Self {
                discovery,
                requests,
                events,
                announced,
                ..
            } = self;
            let observe = async {
                loop {
                    let ids = waiting(discovery.as_ref(), &recording_id, ahead.as_deref(), woken);
                    let ids = ids.await;
                    if !ids.is_empty() || *announced {
                        *announced = !ids.is_empty();
                        let event = MeetingProcessingEvent::Waiting { recording_ids: ids };
                        if events.send(event).await.is_err() {
                            return std::future::pending::<()>().await;
                        }
                    }
                    if requests.recv().await.is_none() {
                        return std::future::pending::<()>().await;
                    }
                    woken = true;
                }
            };
            tokio::pin!(work, observe);
            tokio::select! {
                biased;
                outcome = &mut work => outcome,
                () = &mut observe => unreachable!("observation only ends with the work"),
            }
        };
        if woken && let Some(wake) = self.rewake.upgrade() {
            let _ = wake.try_send(());
        }
        self.events
            .send(MeetingProcessingEvent::Finished {
                recording_id,
                outcome,
            })
            .await
            .is_ok()
    }
}

/// Committed unstarted plans the worker will reach. An unreadable list claims
/// nothing.
async fn waiting(
    discovery: &dyn MeetingDiscoveryQueries,
    current: &str,
    ahead: Option<&str>,
    woken: bool,
) -> Vec<String> {
    let mut found = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let Ok(page) = discovery.unstarted_page(after.as_deref()).await else {
            return Vec::new();
        };
        let full = page.len() == MEETING_DISCOVERY_PAGE_SIZE;
        after = page.last().map(|candidate| candidate.recording_id.clone());
        found.extend(page.into_iter().filter_map(|candidate| {
            let id = candidate.recording_id;
            let plan = candidate.plan.ok()?;
            let reached = woken || ahead.is_some_and(|ahead| id.as_str() > ahead);
            (reached
                && id != current
                && plan.validate_for_recording(&id).is_ok()
                && is_unstarted(&plan))
            .then_some(id)
        }));
        if !full {
            return found;
        }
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
