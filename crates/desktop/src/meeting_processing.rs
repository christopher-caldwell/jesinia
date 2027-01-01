//! Workbench ownership and readback for the application meeting worker.
use super::*;
use jesinia_application::meeting::worker::{MeetingProcessingEvent, MeetingProcessingOutcome};
use std::collections::BTreeSet;
use tokio::sync::mpsc;

pub(super) struct MeetingWork {
    store: Arc<SqliteStore>,
    worker: Option<MeetingProcessingWorker>,
    pub(super) open: bool,
    #[cfg(target_os = "macos")]
    restart_waiter: Option<tokio::sync::oneshot::Sender<()>>,
    pub(super) active: Option<String>,
    /// The one explicit Resume the worker has accepted but not yet dispatched.
    pub(super) queued: Option<String>,
    /// Saved automatic work the busy worker says it will still reach.
    pub(super) waiting: BTreeSet<String>,
    /// Saved meetings owing work whose plan hasn't been read back yet.
    pub(super) saved: BTreeSet<String>,
    pub(super) reader_dirty: bool,
    pub(super) reader_revision: u64,
    reading_detail: bool,
    snapshot_requested: bool,
    reading_rows: bool,
    changed_rows: BTreeSet<String>,
    pub(super) library_loading: Option<u64>,
}

impl MeetingWork {
    pub(super) fn new(store: Arc<SqliteStore>, worker: MeetingProcessingWorker) -> Self {
        Self {
            store,
            worker: Some(worker),
            open: true,
            #[cfg(target_os = "macos")]
            restart_waiter: None,
            active: None,
            queued: None,
            waiting: BTreeSet::new(),
            saved: BTreeSet::new(),
            reader_dirty: false,
            reader_revision: 0,
            reading_detail: false,
            snapshot_requested: false,
            reading_rows: false,
            changed_rows: BTreeSet::new(),
            library_loading: None,
        }
    }

    pub(super) fn close_admission(&mut self) {
        self.worker.take();
        self.waiting.clear();
        self.saved.clear();
    }

    #[cfg(target_os = "macos")]
    pub(super) fn drain_for_restart(&mut self) -> tokio::sync::oneshot::Receiver<()> {
        let (done, waiter) = tokio::sync::oneshot::channel();
        self.close_admission();
        if self.open {
            self.restart_waiter = Some(done);
        } else {
            let _ = done.send(());
        }
        waiter
    }
}

impl Workbench {
    pub(super) fn drain_meeting_events(
        &mut self,
        mut events: mpsc::Receiver<MeetingProcessingEvent>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |view, cx| {
            while let Some(event) = events.recv().await {
                if view
                    .update(cx, |this, cx| this.receive_meeting_event(event, cx))
                    .is_err()
                {
                    return;
                }
            }
            let _ = view.update(cx, |this, cx| {
                this.meeting_work.open = false;
                this.meeting_work.active = None;
                this.meeting_work.queued = None;
                this.meeting_work.waiting.clear();
                this.meeting_work.saved.clear();
                #[cfg(target_os = "macos")]
                if let Some(done) = this.meeting_work.restart_waiter.take() {
                    let _ = done.send(());
                }
                this.finish_quit(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn restore_meeting_worker(&mut self, cx: &mut Context<Self>) {
        let (worker, events) = {
            let _entered = self.runtime.enter();
            MeetingProcessingWorker::start(self.meeting.clone(), self.meeting_work.store.clone())
        };
        self.meeting_work.worker = Some(worker);
        self.meeting_work.open = true;
        self.drain_meeting_events(events, cx);
    }

    pub(super) fn resume_meeting(&mut self, id: String, cx: &mut Context<Self>) {
        if self.quit.in_progress() || self.update_installing {
            return;
        }
        if let Some(worker) = &self.meeting_work.worker {
            match worker.try_resume(id.clone()) {
                Ok(()) => {
                    self.meeting_work.queued = Some(id);
                    self.status = "Meeting transcription queued".into();
                }
                Err(error) => self.last_error = Some(error.to_string()),
            }
            cx.notify();
        }
    }

    fn receive_meeting_event(&mut self, event: MeetingProcessingEvent, cx: &mut Context<Self>) {
        match event {
            MeetingProcessingEvent::DiscoveryFailed(error) => {
                self.meeting_work.waiting.clear();
                self.last_error = Some(format!("Couldn’t check saved meeting work. {error}"));
            }
            MeetingProcessingEvent::Waiting { recording_ids } => {
                if self.meeting_work.worker.is_some() {
                    self.meeting_work.waiting = recording_ids.into_iter().collect();
                }
            }
            MeetingProcessingEvent::Dispatching { recording_id } => {
                self.meeting_work.waiting.remove(&recording_id);
                self.meeting_work.saved.remove(&recording_id);
                if self.meeting_work.queued.as_ref() == Some(&recording_id) {
                    self.meeting_work.queued = None;
                }
                self.meeting_work.active = Some(recording_id);
                self.monitor_jobs(cx);
            }
            MeetingProcessingEvent::Finished {
                recording_id,
                outcome,
            } => {
                if self.meeting_work.active.as_ref() == Some(&recording_id) {
                    self.meeting_work.active = None;
                }
                self.meeting_work.waiting.remove(&recording_id);
                self.meeting_work.saved.remove(&recording_id);
                if self.meeting_work.queued.as_ref() == Some(&recording_id) {
                    self.meeting_work.queued = None;
                }
                if self.status == "Meeting transcription queued" {
                    self.status = "Ready".into();
                }
                if self.quit.draining() || self.update_installing {
                    return;
                }
                match outcome {
                    Ok(
                        MeetingProcessingOutcome::Finalized(_)
                        | MeetingProcessingOutcome::NoLongerEligible,
                    ) => self.meeting_recording_changed(recording_id, cx),
                    Ok(MeetingProcessingOutcome::OwnedElsewhere) => {}
                    Err(error) => {
                        self.last_error = Some(error.to_string());
                        self.meeting_recording_changed(recording_id, cx);
                    }
                }
            }
        }
        cx.notify();
    }

    pub(super) fn meeting_saved(
        &mut self,
        saved: SavedMeeting,
        navigation: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(worker) = &self.meeting_work.worker {
            worker.notify_saved(&saved);
        }
        if self.quit.draining() {
            return;
        }
        if saved.pending_work {
            self.meeting_work.saved.insert(saved.recording_id.clone());
        }
        self.capture_setup.saved_warning =
            jesinia_presentation::capture_health::saved_warning(&saved)
                .map(|warning| (saved.recording_id.clone(), warning));
        self.meeting_recording_changed(saved.recording_id.clone(), cx);
        if self.navigation_generation == navigation
            && (self.area == Area::Capture
                || (self.area == Area::Library
                    && self.detail.is_none()
                    && self.requested_recording.is_none()))
            && !self.editing_title
            && self.editing_segment.is_none()
        {
            let id = saved.recording_id;
            let _ = cx.update_window(self.main_window, |_, window, cx| {
                self.reset_recording_inputs(&id, window, cx);
            });
            self.open_recording(id, cx);
        }
        self.status = if self.capture_setup.saved_warning.is_some() {
            "Recording saved with warnings".into()
        } else {
            "Recording saved".into()
        };
    }

    pub(super) fn meeting_recording_changed(&mut self, id: String, cx: &mut Context<Self>) {
        self.speaker_review.source_picker_open = false;
        self.wake_automatic_retention();
        self.refresh_meeting_reader(&id, cx);
        self.meeting_work.changed_rows.insert(id);
        self.read_meeting_rows(cx);
    }

    pub(super) fn load_meeting_plans(&mut self, cx: &mut Context<Self>) {
        self.meeting_work.snapshot_requested = true;
        self.read_meeting_rows(cx);
    }

    pub(super) fn read_meeting_rows(&mut self, cx: &mut Context<Self>) {
        if self.meeting_work.reading_rows || self.quit.draining() || self.update_installing {
            return;
        }

        if std::mem::take(&mut self.meeting_work.snapshot_requested) {
            self.meeting_work.reading_rows = true;
            let service = self.meeting.clone();
            let task = self
                .runtime
                .spawn(async move { service.pending_recordings().await });
            cx.spawn(async move |view, cx| {
                let result = task.await;
                let _ =
                    view.update(cx, |this, cx| {
                        this.meeting_work.reading_rows = false;
                        match result {
                            Ok(Ok(plans)) => this.meeting_plans = plans,
                            _ => this.last_error = Some(
                                "Couldn’t read unfinished meetings. Choose Refresh to try again."
                                    .into(),
                            ),
                        }
                        this.read_meeting_rows(cx);
                        cx.notify();
                    });
            })
            .detach();
            return;
        }

        // A full Library or recent-meetings read may have started before the
        // event. Apply row changes after those snapshots have settled.
        if self.meeting_work.library_loading.is_some() || self.capture_setup.refreshing_recent {
            return;
        }
        let Some(id) = self.meeting_work.changed_rows.pop_first() else {
            return;
        };
        self.meeting_work.reading_rows = true;
        let search_generation = self.search_generation;
        let search = self.search.read(cx).value().to_string();
        let store = self.meeting_work.store.clone();
        let task = self.runtime.spawn({
            let id = id.clone();
            async move {
                store
                    .recording_list_entry(&id, (!search.is_empty()).then_some(search.as_str()))
                    .await
            }
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.meeting_work.reading_rows = false;
                if this.search_generation != search_generation
                    || this.meeting_work.library_loading.is_some()
                    || this.capture_setup.refreshing_recent
                    || this.meeting_work.changed_rows.contains(&id)
                {
                    this.meeting_work.changed_rows.insert(id);
                } else {
                    match result {
                        Ok(Ok(entry)) => this.apply_meeting_row(&id, entry),
                        _ => {
                            this.meeting_work.saved.remove(&id);
                            this.last_error = Some("Couldn’t refresh the saved meeting.".into());
                        }
                    }
                }
                this.read_meeting_rows(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_meeting_row(&mut self, id: &str, entry: Option<RecordingListEntry>) {
        self.meeting_work.saved.remove(id);
        self.records.retain(|row| row.id != id);
        self.meeting_plans
            .retain(|(recording, _)| recording.id != id);
        let Some(RecordingListEntry {
            recording,
            matches_search,
        }) = entry
        else {
            self.capture_setup.update_recent_meeting(id, None);
            return;
        };

        match jesinia_application::meeting::MeetingService::pending_plan(&recording) {
            Ok(Some(plan)) => {
                insert_recording_row(&mut self.meeting_plans, (recording.clone(), plan), |row| {
                    &row.0
                })
            }
            Ok(None) => {}
            Err(error) => self.last_error = Some(error.to_string()),
        }
        self.capture_setup
            .update_recent_meeting(id, Some(&recording));
        if matches_search {
            insert_recording_row(&mut self.records, recording, |row| row);
        }
    }

    pub(super) fn refresh_meeting_reader(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.requested_recording.as_deref() == Some(id) {
            self.refresh_transcript_review(id, cx);
            self.meeting_work.reader_dirty = true;
            self.read_meeting_update(cx);
        }
    }

    /// Whether meeting processing and the reads that follow it have landed.
    /// Those reads aren't counted as pending work, so `busy` can't say.
    #[cfg(test)]
    pub(super) fn meeting_work_idle(&self) -> bool {
        let work = &self.meeting_work;
        work.active.is_none()
            && work.queued.is_none()
            && work.waiting.is_empty()
            && work.saved.is_empty()
            && !work.snapshot_requested
            && !work.reading_rows
            && work.changed_rows.is_empty()
            && !work.reading_detail
            && !(work.reader_dirty && self.can_read_meeting_update())
            && self.pending_jobs.is_empty()
            && !self.busy()
    }

    fn can_read_meeting_update(&self) -> bool {
        self.detail.is_some()
            && self.area == Area::Library
            && !self.editing_title
            && self.editing_segment.is_none()
            && !self.transcript_review.writing
            && !self.quit.draining()
            && !self.update_installing
    }

    pub(super) fn read_meeting_update(&mut self, cx: &mut Context<Self>) {
        if !self.meeting_work.reader_dirty
            || self.meeting_work.reading_detail
            || !self.can_read_meeting_update()
        {
            return;
        }
        let Some(id) = self.requested_recording.clone() else {
            return;
        };
        self.meeting_work.reader_dirty = false;
        self.meeting_work.reading_detail = true;
        let revision = self.meeting_work.reader_revision;
        let library = self.library.clone();
        let task = self.runtime.spawn({
            let id = id.clone();
            async move { library.show(&id).await.map(reader::Document::new) }
        });
        cx.spawn(async move |view, cx| {
            let result = task.await;
            let _ = view.update(cx, |this, cx| {
                this.meeting_work.reading_detail = false;
                if this.requested_recording.as_ref() == Some(&id) {
                    if !this.can_read_meeting_update()
                        || this.meeting_work.reader_revision != revision
                    {
                        this.meeting_work.reader_dirty = true;
                    } else if !this.meeting_work.reader_dirty {
                        match result {
                            Ok(Ok(detail)) => this.receive_detail(detail),
                            _ => this.last_error = Some(
                                "Couldn’t refresh this meeting. Reopen the recording to try again."
                                    .into(),
                            ),
                        }
                    }
                }
                this.read_meeting_update(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

// Match the Library query's newest-first ordering, including its ID tie break.
pub(super) fn insert_recording_row<T>(
    rows: &mut Vec<T>,
    row: T,
    recording: impl Fn(&T) -> &Recording,
) {
    let target = recording(&row);
    let position = rows.partition_point(|item| {
        let item = recording(item);
        item.created_at > target.created_at
            || (item.created_at == target.created_at && item.id < target.id)
    });
    rows.insert(position, row);
}
