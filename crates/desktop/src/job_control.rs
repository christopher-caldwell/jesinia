use super::*;
use crate::library::time_label;
impl Workbench {
    pub(super) fn monitor_jobs(&mut self, cx: &mut Context<Self>) {
        if self.job_monitor_running {
            return;
        }
        self.job_monitor_running = true;
        let service = self.recovery.clone();
        let library = self.library.clone();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let mut first = true;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                let keep = this.update(cx, |this, _| {
                    if first {
                        first = false;
                        return true;
                    }
                    if this.pending == 0 && this.area != Area::Jobs && this.pending_jobs.is_empty() {
                        this.job_monitor_running = false;
                        false
                    } else {
                        true
                    }
                });
                if !matches!(keep, Ok(true)) { break; }
                let service = service.clone();
                let result = runtime.spawn(async move { service.pending().await }).await;
                let Ok(Ok(jobs)) = result else {
                    let _ = this.update(cx, |this, cx| {
                        this.job_monitor_running = false;
                        this.last_error = Some("Unable to refresh processing progress; choose Refresh to try again".into());
                        cx.notify();
                    });
                    break;
                };
                let ended = this.update(cx, |this, cx| {
                    if serde_json::to_value(&jobs).ok() == serde_json::to_value(&this.pending_jobs).ok() {
                        return None;
                    }
                    let ended = this.detail.as_ref().filter(|detail| {
                        this.pending_jobs.iter().any(|run| run.recording_id == detail.recording.id && !jobs.iter().any(|job| job.id == run.id))
                    }).map(|detail| detail.recording.id.clone());
                    this.pending_jobs = jobs;
                    cx.notify();
                    ended
                });
                match ended {
                    Ok(Some(id)) => {
                        let library = library.clone();
                        let result = runtime.spawn(async move { library.show(&id).await.map(reader::Document::new) }).await;
                        let _ = this.update(cx, |this, cx| {
                            match result {
                                Ok(Ok(detail)) => this.receive_detail(detail),
                                _ => this.last_error = Some("Processing stopped, but its recording could not be refreshed. Reopen the recording to retry.".into()),
                            }
                            // A background refresh must preserve cancellation/failure feedback.
                            cx.notify();
                        });
                    },
                    Ok(None) => {},
                    Err(_) => break,
                }
            }
        }).detach();
    }
    pub(super) fn processing_job(&self, run: &ProcessingRun, cx: &mut Context<Self>) -> Div {
        let p = &run.result["progress"];
        let requested = run.configuration["cancellation_requested_at"].is_string();
        let stage = if requested {
            "Cancellation requested · waiting for the worker to stop"
        } else {
            p["stage"].as_str().unwrap_or("preparing")
        };
        let id = run.id.clone();
        content_surface()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading(
                self.records
                    .iter()
                    .find(|r| r.id == run.recording_id)
                    .map(display::title)
                    .unwrap_or_else(|| "Recording".into()),
            ))
            .child(format!(
                "{} · {}",
                model_name(&run.model),
                display::label(stage)
            ))
            .child(caption(format!(
                "{} · Started {}",
                display::label(&run.kind),
                display::when(&run.started_at)
            )))
            .when(self.show_status_details, |row| {
                row.child(caption(format!("Run {}", run.id)))
            })
            .child(caption(format!(
                "{} of {} processed · {} sections saved{}",
                time_label(p["audio_completed_ms"].as_i64()),
                time_label(p["audio_total_ms"].as_i64()),
                p["completed_chunks"].as_u64().unwrap_or(0),
                p["current_chunk_percent"]
                    .as_u64()
                    .map(|n| format!(" · current section {n}%"))
                    .unwrap_or_default()
            )))
            .when(
                run.configuration["cancellation_mode"] == "at_engine_boundary",
                |row| row.child(caption("Processing will stop after the current step.")),
            )
            .child(
                button(
                    format!("cancel-job-{}", run.id),
                    if requested {
                        "Cancellation requested"
                    } else {
                        "Cancel processing"
                    },
                )
                .self_start()
                .disabled(requested)
                .on_click(cx.listener(move |this, _, _, cx| {
                    let service = this.job_control.clone();
                    let id = id.clone();
                    this.task(
                        "Requesting cancellation",
                        async move {
                            let r = service.cancel(&id).await?;
                            Ok(Update::Message(if r.requested {
                                "Cancellation requested. Source audio and saved work are retained."
                                    .into()
                            } else {
                                format!("Processing · {}", display::label(&r.status))
                            }))
                        },
                        cx,
                    );
                })),
            )
    }
}

use parakeet_application::meeting::{FinalizeMeetingInput, MeetingFinalization};

#[derive(Clone, Copy)]
enum MeetingAction {
    Resume,
    Dismiss,
    Restore,
}

fn missing_capture(recording: &Recording, plan: &MeetingFinalization) -> Option<&'static str> {
    if plan.completed.len() + 1 != plan.track_ids.len()
        || plan.status != "failed"
        || !plan
            .failures
            .iter()
            .any(|f| f.message.contains("source track unavailable or changed"))
    {
        return None;
    }
    let capture = &recording.metadata["capture"];
    let empty =
        |name: &str| capture["sourceAlignment"][name]["writtenFrameCount"].as_u64() == Some(0);
    if capture["requestedSystemAudio"] == true && empty("system") {
        return Some(
            if capture["errors"].as_array().is_some_and(|errors| {
                errors
                    .iter()
                    .any(|e| e.as_str().is_some_and(|v| v.contains("declined TCCs")))
            }) {
                "macOS blocked system audio. No system sound was recorded. Allow screen and system audio recording in System Settings before your next meeting."
            } else {
                "No system audio was recorded. Retrying can’t recover missing sound."
            },
        );
    }
    if capture["requestedMicrophoneUID"].is_string() && empty("microphone") {
        return Some(
            "No microphone audio was recorded. Check the microphone before your next meeting.",
        );
    }
    None
}

impl Workbench {
    fn meeting_action(&mut self, id: String, action: MeetingAction, cx: &mut Context<Self>) {
        let service = self.meeting.clone();
        let library = self.library.clone();
        let label = match action {
            MeetingAction::Resume => "Continuing the meeting transcript",
            MeetingAction::Dismiss => "Removing the reminder from Processing",
            MeetingAction::Restore => "Returning the meeting to Processing",
        };
        self.task(
            label,
            async move {
                let result = match action {
                    MeetingAction::Resume => {
                        service
                            .finalize(FinalizeMeetingInput {
                                id: id.clone(),
                                model: None,
                            })
                            .await
                    }
                    MeetingAction::Dismiss | MeetingAction::Restore => {
                        service
                            .set_dismissed(&id, matches!(action, MeetingAction::Dismiss))
                            .await
                    }
                };
                let detail = library
                    .show(&id)
                    .await
                    .map(reader::Document::new)
                    .map_err(|e| e.to_string());
                Ok(Update::MeetingFinalized(
                    detail,
                    result.err().map(|e| e.to_string()),
                ))
            },
            cx,
        );
    }

    pub(super) fn meeting_card(
        &self,
        recording: &Recording,
        plan: &MeetingFinalization,
        in_queue: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = &recording.id;
        let dismissed = plan.dismissed_at.is_some();
        let unfinished = plan.needs_attention(recording);
        let running = self
            .pending_jobs
            .iter()
            .any(|r| r.recording_id == *id && r.status == "running");
        let missing = missing_capture(recording, plan);
        let mut card = content_surface()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_heading(if in_queue {
                display::title(recording)
            } else {
                "Meeting transcript".into()
            }))
            .child(caption(format!(
                "{} · {} of {} sources processed · {}",
                if in_queue
                    && recording.title_override.is_none()
                    && display::generated_title(&recording.source_title).is_some()
                {
                    display::day_time(&recording.created_at).0
                } else {
                    display::when(&recording.created_at)
                },
                plan.completed.len(),
                plan.track_ids.len(),
                model_name(&plan.model)
            )));
        let note = if !unfinished {
            "Transcription complete."
        } else if running {
            "Processing this recording…"
        } else if let Some(reason) = missing {
            reason
        } else if plan.status == "completed" {
            "Transcription finished. Speaker analysis is unfinished."
        } else if plan.status == "failed" {
            "Transcription stopped. Retrying keeps completed work."
        } else {
            "Continue from the last saved step."
        };
        card = card.child(caption(note).text_color(rgb(if unfinished && !running {
            WARNING
        } else {
            MUTED
        })));
        for failure in &plan.failures {
            if self.show_status_details {
                card = card.child(caption(failure.message.clone()));
            } else if missing.is_none() {
                let message = if failure
                    .message
                    .contains("source track unavailable or changed")
                {
                    "An audio file is missing or has changed. Check Audio & sources before retrying.".into()
                } else {
                    display::problem(&failure.message)
                };
                card = card.child(caption(message));
            }
        }
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        if in_queue {
            let target = id.clone();
            actions = actions.child(
                button(format!("open-finalization-{}", plan.id), "Open recording").on_click(
                    cx.listener(move |this, _, window, cx| this.open(target.clone(), window, cx)),
                ),
            );
            let target = id.clone();
            actions = actions.child(
                quiet(format!("sources-{}", plan.id), "Audio & sources").on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.open(target.clone(), window, cx);
                        this.recording_tab = library::RecordingTab::Audio;
                    },
                )),
            );
        }
        if unfinished && !running {
            if missing.is_none() {
                let target = id.clone();
                let label = match plan.status.as_str() {
                    "completed" => "Continue speaker analysis",
                    "failed" => "Retry transcription",
                    _ => "Resume transcription",
                };
                actions = actions.child(
                    primary(format!("resume-{}", plan.id), label)
                        .disabled(self.busy())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.meeting_action(target.clone(), MeetingAction::Resume, cx)
                        })),
                );
            }
            let target = id.clone();
            let (label, action) = if dismissed {
                ("Restore to Processing", MeetingAction::Restore)
            } else {
                ("Dismiss", MeetingAction::Dismiss)
            };
            actions = actions.child(
                quiet(format!("dismiss-{}", plan.id), label)
                    .disabled(self.busy())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.meeting_action(target.clone(), action, cx)
                    })),
            );
            card = card.child(actions).child(caption(if dismissed {
                "Dismissed from Processing. The recording and any saved text stay in Library."
            } else { "Dismiss removes this reminder only. Restore it from the recording’s Processing tab in Library." }));
        } else if in_queue {
            card = card.child(actions);
        }
        card
    }
}
