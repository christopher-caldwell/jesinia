//! Restarting a comparison whose verified references changed before it
//! finished. Only a reviewed click starts it, bound to the recording and
//! analysis that were on screen.
use super::*;
use crate::availability::Blocker;
use jesinia_application::meeting::{RecognitionRestartOffer, RestartRecognitionInput};

#[derive(Default)]
pub(super) struct View {
    offer: Option<RecognitionRestartOffer>,
    /// The latest offer read.
    request: u64,
    /// The offer being confirmed, and the navigation it was opened in.
    reviewing: Option<(RecognitionRestartOffer, u64)>,
    running: Option<u64>,
    /// The recording a restart failed or was refused for, and why.
    notice: Option<(String, String)>,
    /// A recording a restart couldn't read back, and the reader revision
    /// that predates it.
    unread: Option<(String, u64)>,
    #[cfg(test)]
    fail_next_reread: bool,
}

#[cfg(test)]
impl View {
    pub(super) fn fail_next_reread(&mut self) {
        self.fail_next_reread = true;
    }
}

const IMPACT: &str = "Jesinia compares the voices in this meeting again, using the voices you have verified now and the models and thresholds saved with the meeting. Your transcript, corrections, earlier decisions and voice examples are kept, and earlier results stay under Speakers › Compare voices. Nobody is named or enrolled automatically.";
const UNREAD: &str =
    "Jesinia couldn’t read the meeting back after the restart. Refresh to see what was saved.";

impl Workbench {
    /// Called whenever the reader receives new detail.
    pub(super) fn read_restart_offer(&mut self, cx: &mut Context<Self>) {
        let revision = self.meeting_work.reader_revision;
        let Some(detail) = &self.detail else { return };
        let recording = detail.recording.id.clone();
        let unfinished = matches!(&detail.analysis, Ok(Some(plan))
            if plan.recognition.is_some() && plan.status != "completed");
        let view = &mut self.recognition_restart;
        view.request += 1;
        // This detail is newer than the restart that couldn't be read back.
        if view
            .unread
            .as_ref()
            .is_some_and(|(unread, before)| *unread == recording && revision > *before)
        {
            view.unread = None;
        }
        view.offer = None;
        if !unfinished {
            view.reviewing = None;
            if view.notice.as_ref().is_some_and(|(id, _)| *id == recording) {
                view.notice = None;
            }
            return;
        }
        let request = view.request;
        let meeting = self.meeting.clone();
        self.quiet_task(
            async move {
                Ok(Update::RestartOffer(
                    request,
                    meeting
                        .recognition_restart_offer(&recording)
                        .await
                        .map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    pub(super) fn receive_restart_offer(
        &mut self,
        request: u64,
        result: Result<Option<RecognitionRestartOffer>, String>,
    ) {
        if self.recognition_restart.request != request {
            return;
        }
        let view = &mut self.recognition_restart;
        view.offer = result.ok().flatten();
        if view
            .reviewing
            .as_ref()
            .is_some_and(|(old, _)| Some(old) != view.offer.as_ref())
        {
            view.reviewing = None;
        }
    }

    /// The offer, only while it matches the recording and analysis on screen.
    fn current_offer(&self) -> Option<&RecognitionRestartOffer> {
        let detail = self.detail.as_ref()?;
        let shown = match &detail.analysis {
            Ok(Some(plan)) => &plan.id,
            _ => return None,
        };
        self.recognition_restart.offer.as_ref().filter(|offer| {
            offer.recording_id == detail.recording.id
                && offer.analysis_id == *shown
                && self.requested_recording.as_ref() == Some(&offer.recording_id)
        })
    }

    fn reviewing_restart(&self) -> Option<&RecognitionRestartOffer> {
        let (reviewed, navigation) = self.recognition_restart.reviewing.as_ref()?;
        self.current_offer()
            .filter(|current| *current == reviewed && *navigation == self.navigation_generation)
    }

    /// The open recording's restart couldn't be read back.
    pub(super) fn restart_unread(&self) -> bool {
        self.recognition_restart
            .unread
            .as_ref()
            .is_some_and(|(recording, _)| self.requested_recording.as_ref() == Some(recording))
    }

    fn restart_blocker(&self) -> Option<Blocker> {
        self.shutdown_blocker().or_else(|| {
            let busy = self.recognition_restart.running.is_some()
                || self
                    .requested_recording
                    .as_deref()
                    .is_some_and(|id| self.recording_work(id).is_some());
            busy.then_some(Blocker::ProcessingRecording)
        })
    }

    pub(super) fn confirm_restart(&mut self, cx: &mut Context<Self>) {
        if self.restart_blocker().is_some() {
            return;
        }
        let Some(offer) = self.reviewing_restart().cloned() else {
            return;
        };
        let view = &mut self.recognition_restart;
        view.running = Some(self.meeting_work.reader_revision);
        view.reviewing = None;
        view.notice = None;
        #[cfg(test)]
        let fail_reread = std::mem::take(&mut view.fail_next_reread);
        let meeting = self.meeting.clone();
        let library = self.library.clone();
        let recording = offer.recording_id.clone();
        self.processing_task(
            recording.clone(),
            "Comparing voices again",
            None,
            async move {
                let restarted = meeting
                    .restart_recognition(RestartRecognitionInput {
                        recording_id: recording.clone(),
                        expected_analysis_id: offer.analysis_id.clone(),
                    })
                    .await
                    .map(drop)
                    .map_err(|error| error.to_string());
                let reread = async {
                    #[cfg(test)]
                    anyhow::ensure!(!fail_reread, "synthetic reread failure");
                    anyhow::Ok(reader::Document::new(library.show(&recording).await?))
                };
                Ok(Update::RecognitionRestarted(
                    offer,
                    restarted,
                    reread.await.map_err(|error| error.to_string()),
                ))
            },
            cx,
        );
    }

    pub(super) fn receive_restarted(
        &mut self,
        offer: RecognitionRestartOffer,
        restarted: Result<(), String>,
        detail: Result<reader::Document, String>,
        cx: &mut Context<Self>,
    ) {
        let recording = offer.recording_id.clone();
        let view = &mut self.recognition_restart;
        let started = view.running.take();
        // A different open recording may already have its own offer. Never
        // invalidate that read or replace a newer document with an old one.
        if self.requested_recording.as_ref() != Some(&recording) {
            if let Err(error) = restarted {
                self.last_error = Some(format!("Couldn’t restart the earlier meeting. {error}"));
            }
            self.meeting_recording_changed(recording, cx);
            cx.notify();
            return;
        }
        view.offer = None;
        view.request += 1;
        match detail {
            Ok(detail) => {
                if let Err(error) = restarted {
                    let next = match &detail.analysis {
                        Ok(Some(plan)) if plan.status == "completed" => {
                            " The current analysis is complete."
                        }
                        Ok(Some(plan)) if plan.id != offer.analysis_id => {
                            " The current comparison is unfinished. Resume it under Processing."
                        }
                        _ => " Check the current analysis under Processing.",
                    };
                    let message = format!("Couldn’t compare the voices again. {error}.{next}");
                    self.last_error = Some(message.clone());
                    view.notice = Some((recording.clone(), message));
                }
                if started == Some(self.meeting_work.reader_revision)
                    && !self.editing_title
                    && self.editing_segment.is_none()
                    && !self.transcript_review.writing
                {
                    self.receive_detail(detail);
                }
            }
            Err(error) => {
                view.unread = Some((recording.clone(), self.meeting_work.reader_revision));
                if self
                    .suggestion_review
                    .as_ref()
                    .is_some_and(|review| review.suggestion.recording_id == recording)
                {
                    self.suggestion_review = None;
                }
                self.last_error = Some(format!("{UNREAD} {error}"));
            }
        }
        self.meeting_recording_changed(recording, cx);
        cx.notify();
    }

    /// Whatever there is to say or do about restarting the open recording.
    pub(super) fn restart_section(&self, cx: &mut Context<Self>) -> Option<Div> {
        let open = self.requested_recording.as_ref()?;
        let section = div().flex().flex_col().gap_1();
        let note = |selector: &'static str, text: &str| {
            div()
                .debug_selector(move || selector.into())
                .child(supporting(text.to_owned()).text_color(rgb(WARNING)))
        };
        if self.restart_unread() {
            let recording = open.clone();
            return Some(
                section.child(note("restart-unrefreshed", UNREAD)).child(
                    button("refresh-restart", "Refresh")
                        .debug_selector(|| "refresh-restart".into())
                        .self_start()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.meeting_recording_changed(recording.clone(), cx);
                        })),
                ),
            );
        }
        let notice = self
            .recognition_restart
            .notice
            .as_ref()
            .filter(|(recording, _)| recording == open);
        let offer = self.current_offer().cloned();
        if notice.is_none() && offer.is_none() {
            return None;
        }
        let section = section.children(notice.map(|(_, text)| note("restart-notice", text)));
        let Some(offer) = offer else {
            return Some(section);
        };
        let section = section.child(note(
            "restart-offered",
            "Your verified voices changed before this comparison finished, so it can’t continue.",
        ));
        if self.reviewing_restart().is_none() {
            return Some(
                section.child(
                    gated(
                        "restart-review",
                        button("restart-review", "Review restart").on_click(cx.listener(
                            move |this, _, _, cx| {
                                this.recognition_restart.reviewing =
                                    Some((offer.clone(), this.navigation_generation));
                                cx.notify();
                            },
                        )),
                        self.restart_blocker(),
                    )
                    .self_start(),
                ),
            );
        }
        Some(
            section.child(supporting(IMPACT)).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(gated(
                        "restart-confirm",
                        button("restart-confirm", "Compare voices again")
                            .on_click(cx.listener(|this, _, _, cx| this.confirm_restart(cx))),
                        self.restart_blocker(),
                    ))
                    .child(
                        quiet("restart-cancel", "Cancel")
                            .debug_selector(|| "restart-cancel".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recognition_restart.reviewing = None;
                                cx.notify();
                            })),
                    ),
            ),
        )
    }
}
