use super::*;
use parakeet_application::storage::content::{
    evidence::{RetentionRecordingCategory, RetentionRecordingTime},
    preview::{ContentPreviewBlocker, ContentPreviewRecording},
};
use parakeet_domain::storage::content::{ContentRetentionDecision, ContentRetentionReason};
use std::collections::BTreeSet;

impl Workbench {
    pub(super) fn content_preview_view(&self, cx: &mut Context<Self>) -> Div {
        let view = &self.content_storage.view;
        let mut body = div().flex().flex_col().gap_3().child(section_heading(
            match view.page.as_ref().map(|page| &page.selection) {
                Some(ContentPolicySelection::Saved) => "Saved settings preview",
                Some(ContentPolicySelection::Hypothetical { .. }) => "Draft preview",
                None => "Content retention preview",
            },
        ));
        let mut actions = toolbar().child(content_control(
            "back-content-settings",
            quiet("back-content-settings", "Back to settings")
                .track_focus(&view.back_focus)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.content_storage.view.close_preview();
                    this.content_storage
                        .scroll
                        .set_offset(point(px(0.), px(0.)));
                    window.focus(&this.content_storage.view.preview_focus, cx);
                    cx.notify();
                })),
        ));
        let Some(page) = &view.page else {
            return body
                .child(actions)
                .child(supporting("Checking the first page…"));
        };
        if matches!(page.selection, ContentPolicySelection::Hypothetical { .. }) {
            actions = actions.child(content_control(
                "save-content-policy",
                primary("save-content-policy", "Save reviewed settings")
                    .disabled(view.pending)
                    .on_click(cx.listener(|this, _, _, cx| this.save_content_preview(cx))),
            ));
        }
        if matches!(page.selection, ContentPolicySelection::Saved)
            && view
                .automatic
                .as_ref()
                .is_some_and(|status| !status.enabled && status.has_expiring_rules)
        {
            body = body.child(supporting("Enable these saved rules to permanently remove eligible audio or transcripts as they come due. Protected recordings and entire recording rows are kept."));
            actions = actions.child(content_control(
                "enable-auto-retention",
                danger("enable-auto-retention", "Enable automatic deletion")
                    .disabled(view.pending)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.change_automatic_retention(true, cx)),
                    ),
            ));
        }
        let paging = toolbar()
            .child(caption(format!("Page {}", view.page_number)))
            .when(view.page_number > 1, |paging| {
                paging.child(content_control(
                    "first-content-page",
                    quiet("first-content-page", "First page")
                        .disabled(view.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.move_content_page(true, cx))),
                ))
            })
            .when(page.coverage.more_recordings, |paging| {
                paging.child(content_control(
                    "next-content-page",
                    button("next-content-page", "Next page")
                        .disabled(view.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.move_content_page(false, cx))),
                ))
            });
        let totals = &page.totals;
        let summary = settings_panel()
            .debug_selector(|| "content-page-totals".into())
            .child(label("Candidates on this page"))
            .child(supporting(format!(
                "Audio · {} {} · {} logical · {} allocated",
                totals.audio_candidate_files,
                if totals.audio_candidate_files == 1 {
                    "file"
                } else {
                    "files"
                },
                size_label(totals.audio_logical_bytes),
                size_label(totals.audio_allocated_bytes),
            )))
            .child(supporting(format!(
                "Transcripts · {} {} · {} of raw Current text",
                totals.transcript_candidate_recordings,
                if totals.transcript_candidate_recordings == 1 {
                    "recording"
                } else {
                    "recordings"
                },
                size_label(totals.transcript_current_logical_bytes),
            )))
            .child(caption(
                "Estimates cover candidates only. Saving settings does not remove content.",
            ))
            .when(page.coverage.incomplete_audio, |summary| {
                summary.child(status_tag(
                    "Audio proof is incomplete on this page",
                    WARNING,
                ))
            })
            .when(page.coverage.incomplete_transcript, |summary| {
                summary.child(status_tag(
                    "Transcript proof is incomplete on this page",
                    WARNING,
                ))
            })
            .when(page.coverage.estimate_overflow, |summary| {
                summary.child(status_tag(
                    "Byte estimates exceeded the measurement limit",
                    WARNING,
                ))
            });
        body = body.child(actions).child(paging);
        if view.pending {
            return body.child(supporting("Checking content retention…"));
        }
        body.child(summary)
            .when(page.recordings.is_empty(), |body| {
                body.child(supporting("No recordings on this page."))
            })
            .child(group(
                page.recordings
                    .iter()
                    .map(|row| recording(row, self.show_status_details)),
            ))
    }
}

fn recording(row: &ContentPreviewRecording, details: bool) -> Div {
    let category = match row.category {
        RetentionRecordingCategory::NativeMeeting | RetentionRecordingCategory::ImportedMeeting => {
            "Meeting"
        }
        RetentionRecordingCategory::Dictation => "Dictation",
        RetentionRecordingCategory::File => "File import",
        RetentionRecordingCategory::YouTube => "YouTube",
        RetentionRecordingCategory::Unknown | RetentionRecordingCategory::Contradictory => {
            "Recording"
        }
    };
    let when = match row.recorded_at {
        RetentionRecordingTime::Known { unix_ms } => {
            chrono::DateTime::from_timestamp_millis(unix_ms)
                .map(|time| display::when(&time.to_rfc3339()))
        }
        RetentionRecordingTime::Missing | RetentionRecordingTime::Invalid => None,
    };
    let audio: BTreeSet<_> = row
        .audio
        .blockers
        .iter()
        .copied()
        .chain(
            row.audio
                .tracks
                .iter()
                .flat_map(|track| track.blockers.iter().copied()),
        )
        .collect();
    let audio_candidates = row
        .audio
        .tracks
        .iter()
        .filter(|track| track.candidate.is_some())
        .count();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .py_2()
        .min_w_0()
        .debug_selector(|| "content-recording-row".into())
        .child(label(when.map_or_else(
            || category.into(),
            |when| format!("{category} · {when}"),
        )))
        .child(supporting(format!(
            "Audio · {}",
            rule_reason(row.audio.policy, audio_candidates > 0)
        )))
        .when(!audio.is_empty(), |row| row.child(blocker_line(&audio)))
        .child(supporting(format!(
            "Transcript · {}",
            rule_reason(row.transcript.policy, row.transcript.candidate)
        )))
        .when(!row.transcript.blockers.is_empty(), |view| {
            view.child(blocker_line(&row.transcript.blockers))
        })
        .when(details, |view| {
            view.child(caption(row.recording_id.clone()))
        })
}

fn rule_reason(decision: Option<ContentRetentionDecision>, candidate: bool) -> &'static str {
    use ContentRetentionReason::*;
    if candidate {
        return "Candidate";
    }
    match decision.map(|decision| decision.reason) {
        None => "Recording category could not be verified",
        Some(RecordingProtected) => "Protected recording",
        Some(KeepIndefinitely) => "Keep indefinitely",
        Some(UnknownWork | UnverifiedOutcome) => "Successful outcome could not be verified",
        Some(IncompleteWork) => "Work is unfinished",
        Some(FailedWork) => "Work failed",
        Some(InvalidClock | FutureRecordingTime | MissingOrInvalidRecordingTime) => {
            "Recording age could not be verified"
        }
        Some(AgeNotReached { .. }) => "Retention age has not been reached",
        Some(AgeReached { .. } | SuccessfulOutcome { .. }) => "Held by the checks below",
    }
}

fn blocker_line(blockers: &BTreeSet<ContentPreviewBlocker>) -> Div {
    use ContentPreviewBlocker::*;
    caption(
        blockers
            .iter()
            .map(|blocker| match blocker {
                ConfirmedEnrollment => "Confirmed speaker example",
                UncertainEnrollment => "Speaker example could not be verified",
                ActiveProcessing => "Processing is active",
                ProcessingEvidenceIncomplete => "Processing evidence is incomplete",
                ActivePlayback => "Playback is active",
                PlaybackEvidenceUnknown => "Playback state could not be verified",
                ActiveModels => "A local model is in use",
                ModelEvidenceUnknown => "Model use could not be verified",
                ActiveStorageOperation => "A storage operation is active",
                StorageEvidenceUnknown => "Storage activity could not be verified",
                SavedCorrections => "Saved corrections",
                SavedNotes => "Saved notes",
                DictationReceipt => "Saved dictation receipt",
                UnsupportedTranscriptSource => {
                    "Automatic transcript removal requires a native recording"
                }
                UnfinishedAssistance => "Meeting assistance is unfinished",
                NoTranscript => "No Current transcript",
                TranscriptAccountingIncomplete => "Current text could not be fully measured",
                NoSavedAudio => "No saved audio",
                MissingAudio => "Audio file is missing",
                ExternalAudio => "External original",
                AudioLocatorUncertain => "Audio ownership could not be verified",
                SharedAudio => "Audio is referenced elsewhere",
                MultipleHardLinks => "Audio has multiple file links",
                AudioReferencesIncomplete => "Audio references could not be fully checked",
            })
            .collect::<Vec<_>>()
            .join(" · "),
    )
    .debug_selector(|| "content-blockers".into())
}
