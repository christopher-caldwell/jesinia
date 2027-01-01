use super::*;
use crate::processing_activity::WAITING;
use gpui_base::{ElementExt as _, Slider, SliderIndicator, SliderThumb, SliderTrack};
use jesinia_application::processing::uses_meeting_asr;
use jesinia_domain::corrections::{self, SpeakerOverride};

#[cfg(target_os = "macos")]
const DRAWER_KEY: &str = "JesiniaLibraryDrawerCollapsed";

pub(super) fn saved_drawer_state() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_foundation::NSUserDefaults::standardUserDefaults()
            .boolForKey(&objc2_foundation::NSString::from_str(DRAWER_KEY))
    }
    #[cfg(not(target_os = "macos"))]
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LibraryFilter {
    All,
    Meetings,
    Dictations,
    Media,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RecordingTab {
    Transcript,
    Preview,
    Notes,
    Cleanup,
    Audio,
    Processing,
}
#[derive(Clone, Copy)]
enum ImportSource {
    AudioOrFolder,
    MacParakeetDatabase,
}
#[derive(Clone, Copy)]
enum TranscriptExport {
    CopyJsonl,
    CopyXml,
    SaveText,
    SaveJsonl,
    SaveXml,
}
fn recording_kind(recording: &Recording) -> &'static str {
    match recording.source_kind.as_str() {
        "meeting" if jesinia_presentation::is_dictation(recording) => "Dictation",
        "meeting" => "Meeting",
        "youtube" => "YouTube",
        "file" => "Audio file",
        _ => "Recording",
    }
}
pub(super) fn track_name(kind: &TrackKind) -> &'static str {
    match kind {
        TrackKind::Microphone => "Microphone",
        TrackKind::System => "System audio",
        TrackKind::Playback => "Playback mix",
        TrackKind::File => "Audio file",
    }
}
pub(super) fn audio_source_name<'a>(recording: &'a Recording, track: &AudioTrack) -> &'a str {
    jesinia_presentation::capture_health::recorded_microphone_name(recording, track)
        .unwrap_or_else(|| track_name(&track.kind))
}

pub(super) fn audio_source_details(track: &AudioTrack) -> String {
    let mut details = track
        .duration_ms
        .filter(|duration| *duration >= 0)
        .map_or_else(
            || "Duration unknown".into(),
            |duration| time_label(Some(duration)),
        );
    if track.available && track.meeting_offset_ms().is_none() {
        details.push_str(" · Timing unresolved");
    }
    details
}

pub(super) fn time_label(ms: Option<i64>) -> String {
    match ms {
        Some(ms) if ms >= 0 => {
            let sec = ms / 1000;
            if sec >= 3600 {
                format!("{}:{:02}:{:02}", sec / 3600, sec / 60 % 60, sec % 60)
            } else {
                format!("{}:{:02}", sec / 60, sec % 60)
            }
        }
        _ => "Untimed".into(),
    }
}
pub(super) fn date_label(raw: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%b %-d, %Y")
                .to_string()
        })
        .unwrap_or_else(|_| display::when(raw))
}
pub(super) fn voice_color(id: &str) -> u32 {
    [0x91b6ff, 0xc4a7ec, 0x90d0b1, 0xe5bc7c, 0xefabab, 0x92cdd4][id
        .bytes()
        .fold(0usize, |sum, b| sum.wrapping_add(b as usize))
        % 6]
}

pub(super) fn speech_is_playable(detail: &reader::Document, index: usize) -> bool {
    let segment = &detail.segments[index];
    let recorded = jesinia_application::playback::recording_interval(segment).is_some();
    let local = detail.timing_confidence(index) == "source_local_only";
    detail.tracks.iter().any(|track| {
        track.available
            && ((recorded && track.meeting_offset_ms().is_some())
                || (local && segment.track_id.as_ref() == Some(&track.id)))
    })
}

impl Workbench {
    fn set_library_drawer_collapsed(&mut self, collapsed: bool) {
        if self.library_drawer_collapsed == collapsed {
            return;
        }
        self.library_drawer_collapsed = collapsed;
        #[cfg(target_os = "macos")]
        objc2_foundation::NSUserDefaults::standardUserDefaults()
            .setBool_forKey(collapsed, &objc2_foundation::NSString::from_str(DRAWER_KEY));
        self.reset_reader_rows(false);
    }

    pub(super) fn focus_library_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.advance_navigation();
        self.dismiss_transcript_overlay();
        self.area = Area::Library;
        self.library_list_only = true;
        if !single_library_pane(window.viewport_size().width, self.sidebar_collapsed) {
            self.set_library_drawer_collapsed(false);
        }
        self.search.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn choose_audio(&mut self, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Import audio or recording folder".into()),
        });
        cx.spawn(async move |this, cx| match prompt.await {
            Ok(Ok(Some(paths))) => {
                if let Some(path) = paths.into_iter().next() {
                    let _ = this.update(cx, |this, cx| this.import_audio(path, cx));
                }
            }
            Ok(Ok(None)) => {}
            other => {
                let _ = this.update(cx, |this, cx| {
                    this.last_error = Some(format!("Couldn’t open file picker: {other:?}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }
    fn choose_macparakeet_database(&mut self, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Select a MacParakeet source database (read-only)".into()),
        });
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(paths))) = prompt.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = view.update(cx, |this, cx| this.import_macparakeet_database(path, cx));
            }
        })
        .detach();
    }

    pub(super) fn import_macparakeet_database(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let importer = self.legacy_import.clone();
        let previous = self.requested_recording.clone();
        self.task(
            "Reading the MacParakeet source database",
            async move {
                let report = importer
                    .import(ImportLegacyInput {
                        path,
                        dry_run: false,
                    })
                    .await?;
                Ok(Update::Imported(report, previous))
            },
            cx,
        );
    }

    fn import_audio(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let library = self.library.clone();
        let previous = self.requested_recording.clone();
        self.task(
            "Importing audio into the library",
            async move {
                Ok(Update::Imported(
                    library
                        .import_path(ImportRecordingsInput {
                            path,
                            dry_run: false,
                        })
                        .await?,
                    previous,
                ))
            },
            cx,
        );
    }
    pub(super) fn finish_audio_import(
        &mut self,
        report: ImportReport,
        previous: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let [id] = report.recordings.as_slice()
            && self.area == Area::Library
            && self.requested_recording == previous
        {
            let id = id.clone();
            self.library_filter = LibraryFilter::All;
            self.show_import_path = false;
            let _ = cx.update_window(self.main_window, |_, window, cx| {
                self.search
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.reset_recording_inputs(&id, window, cx);
            });
            self.open_recording(id, cx);
        }
        self.reload(cx);
        self.status = if report.warnings.is_empty() {
            format!(
                "{} imported · {} already in library",
                report.imported, report.existing
            )
        } else {
            format!(
                "{} imported · {} already in library · {}",
                report.imported,
                report.existing,
                report.warnings.join("; ")
            )
        };
        cx.notify();
    }
    pub(super) fn refresh_models(&mut self, cx: &mut Context<Self>) {
        let models = self.models.clone();
        self.task(
            "Checking transcription models",
            async move {
                Ok(Update::Preferences(
                    models.selection().await?,
                    models.list().await?,
                ))
            },
            cx,
        );
    }

    pub(super) fn reset_playback_position(&mut self, window: &mut Window, cx: &mut App) {
        self.playback_position
            .update(cx, |state, cx| state.set_value(0., window, cx));
        self.clip_start
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.clip_end
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.show_clip = false;
    }
    pub(super) fn playback_source(&self) -> Option<&AudioTrack> {
        let detail = self.detail.as_ref()?;
        detail
            .tracks
            .iter()
            .find(|track| track.available && Some(&track.id) == self.selected_track.as_ref())
            .or_else(|| detail.tracks.iter().find(|track| track.available))
    }
    fn playback_start(&self, track: &AudioTrack, cx: &App) -> i64 {
        let duration = track.duration_ms.unwrap_or(0).saturating_sub(1).max(0);
        (duration as f64 * f64::from(self.playback_position.read(cx).value().end()) / 1000.).round()
            as i64
    }
    pub(super) fn play_selected_source(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.playback_source() else {
            return;
        };
        let start = self.playback_start(track, cx);
        let (recording, track) = (track.recording_id.clone(), track.id.clone());
        let playing = track.clone();
        let player = self.playback.clone();
        self.playback_task(
            "Playing recording",
            async move {
                player.play_from(&recording, &track, start).await?;
                Ok(Update::Message("Playback finished".into()))
            },
            cx,
        );
        if self.playback_abort.is_some() {
            self.playing_source = Some(playing);
        }
    }
    fn play_clip(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.playback_source() else {
            return;
        };
        let from = self.clip_start.read(cx).value();
        let to = self.clip_end.read(cx).value();
        let start = if from.trim().is_empty() {
            Some(0)
        } else {
            clock::parse(&from)
        };
        let end = if to.trim().is_empty() {
            start
                .and_then(|start| start.checked_add(30_000))
                .map(|max| track.duration_ms.map_or(max, |duration| duration.min(max)))
        } else {
            clock::parse(&to)
        };
        let (Some(start), Some(end)) = (start, end) else {
            self.status = "Enter clip times as m:ss or h:mm:ss, for example 1:05.25".into();
            cx.notify();
            return;
        };
        if end <= start
            || end - start > 30_000
            || track.duration_ms.is_some_and(|duration| end > duration)
        {
            self.status = "Choose a clip up to 30 seconds within the audio".into();
            cx.notify();
            return;
        }
        let input = PlayAudioInput {
            recording_id: track.recording_id.clone(),
            track_id: track.id.clone(),
            start_ms: start,
            duration_ms: end - start,
        };
        #[cfg(test)]
        {
            self.test_plays.push(input);
            cx.notify();
        }
        #[cfg(not(test))]
        let player = self.playback.clone();
        #[cfg(not(test))]
        self.playback_task(
            "Playing clip",
            async move {
                player.play(input).await?;
                Ok(Update::Message("Playback finished".into()))
            },
            cx,
        );
    }

    fn source_playback_bar(&self, track: &AudioTrack, cx: &mut Context<Self>) -> Div {
        let state = &self.playback_position;
        let position = state.read(cx).value().end() / 1000.;
        let playing = self.playing_source.as_ref() == Some(&track.id);
        div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(rgb(PANEL))
            .debug_selector(|| "source-player".into())
            .child(
                div()
                    .debug_selector(|| "play-source-audio".into())
                    .self_start()
                    .child(
                        button(
                            "play-source-audio",
                            if playing { "Stop" } else { "Play source" },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if playing {
                                this.stop_playback(cx);
                            } else {
                                this.play_selected_source(cx);
                            }
                        })),
                    ),
            )
            .when_some(
                track.duration_ms.filter(|duration| *duration > 0),
                |row, duration| {
                    row.child(
                        div()
                            .w_full()
                            .debug_selector(|| "source-timeline".into())
                            .child(
                                Slider::new(state)
                                    .accessibility_label("Playback start position")
                                    .w_full()
                                    .min_w_0()
                                    .cursor_pointer()
                                    .child(
                                        SliderTrack::new(state).h(px(20.)).px_2().child(
                                            SliderIndicator::new(state)
                                                .relative()
                                                .size_full()
                                                .child(
                                                    div()
                                                        .absolute()
                                                        .top(px(8.))
                                                        .h(px(4.))
                                                        .w_full()
                                                        .rounded_full()
                                                        .bg(rgb(BORDER)),
                                                )
                                                .child(
                                                    div()
                                                        .absolute()
                                                        .top(px(8.))
                                                        .h(px(4.))
                                                        .w(relative(position))
                                                        .rounded_full()
                                                        .bg(rgb(ACCENT)),
                                                )
                                                .child(
                                                    SliderThumb::new(state)
                                                        .absolute()
                                                        .top(px(4.))
                                                        .left(relative(position))
                                                        .ml(px(-6.))
                                                        .size(px(12.))
                                                        .rounded_full()
                                                        .bg(rgb(ACCENT)),
                                                ),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap_2()
                            .child(caption(time_label(Some(self.playback_start(track, cx)))))
                            .child(caption(time_label(Some(duration)))),
                    )
                },
            )
    }

    fn transcription_action(
        &self,
        detail: &RecordingDetail,
        track: Option<&AudioTrack>,
        label: &str,
        cx: &mut Context<Self>,
    ) -> Div {
        let plan = &detail.recording.metadata["meeting_finalization"];
        let work = self.recording_work(&detail.recording.id);
        let running = work.map(|work| {
            if work.stage == crate::processing_activity::WAITING {
                Blocker::WaitingForProcessing
            } else {
                Blocker::ProcessingRecording
            }
        });
        let pinned = plan["model"].as_str();
        let selected = if track.is_none() || uses_meeting_asr(&detail.recording) {
            "selected_for_meetings"
        } else {
            "selected"
        };
        let model = self.model_list.iter().find(|model| {
            model.category == "asr"
                && match (track, pinned) {
                    (None, Some(id)) => model.id == id,
                    _ => model.detail[selected] == true,
                }
        });
        let Some(model) = model else {
            return div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(caption("Choose a local transcription model to continue."))
                .child(
                    button("open-transcription-models", "Local models").on_click(cx.listener(
                        |this, _, _, cx| this.navigate(Area::Settings(SettingsTab::Models), cx),
                    )),
                );
        };
        let id = detail.recording.id.clone();
        let track = track.map(|track| track.id.clone());
        let model_id = model.id.clone();
        let download = !model.installed;
        let verify = model.installed && !model.verified;
        let action_label = if download {
            "Download & transcribe"
        } else if verify {
            "Verify & transcribe"
        } else {
            label
        };
        let model_name = ui::model_name(&model.id);
        let info = if download {
            match model.bytes {
                Some(bytes) => format!(
                    "One-time download · {model_name} · {} MB",
                    bytes.div_ceil(1_000_000)
                ),
                None => format!("One-time download · {model_name}"),
            }
        } else if verify {
            format!("Verify {model_name} before transcribing")
        } else {
            format!("On this Mac · {model_name}")
        };
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .child({
                let blocker = self
                    .shutdown_blocker()
                    .or(running)
                    .or_else(|| track.is_some().then(|| self.busy_blocker()).flatten());
                gated(
                    "transcribe-recording",
                    primary("transcribe-recording", action_label.to_owned()).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.transcribe_from_library(
                                id.clone(),
                                track.clone(),
                                model_id.clone(),
                                download,
                                verify,
                                cx,
                            );
                        },
                    )),
                    blocker,
                )
            })
            .child(caption(info))
    }

    fn transcribe_from_library(
        &mut self,
        id: String,
        track: Option<String>,
        model: String,
        download: bool,
        verify: bool,
        cx: &mut Context<Self>,
    ) {
        if self.quit.in_progress() {
            return;
        }
        if track.is_none() && !download && !verify {
            self.resume_meeting(id, cx);
            return;
        }
        let models = self.models.clone();
        let processing = self.processing.clone();
        let library = self.library.clone();
        let downloading = download.then(|| model.clone());
        let status = if download {
            "Downloading a local model, then transcribing"
        } else if verify {
            "Verifying the local model, then transcribing"
        } else {
            "Transcribing on this Mac"
        };
        self.processing_task(
            id.clone(),
            status,
            downloading,
            async move {
                let result = async {
                    if download {
                        models.install(&model).await.map_err(|error| {
                            format!("Couldn’t download {}. {error}", ui::model_name(&model))
                        })?;
                    } else if verify {
                        let verified = models.verify(&model).await.map_err(|error| {
                            format!("Couldn’t verify {}. {error}", ui::model_name(&model))
                        })?;
                        if !verified.verified {
                            return Err(format!(
                                "Couldn’t verify {}. Check the model in Local models.",
                                ui::model_name(&model)
                            ));
                        }
                    }
                    if let Some(track_id) = track {
                        processing
                            .run(RunProcessingInput {
                                recording_id: id.clone(),
                                track_id,
                                model,
                                start_ms: 0,
                                duration_ms: None,
                                word_timestamps: false,
                            })
                            .await
                            .map_err(|error| error.to_string())?;
                    } else {
                        return Ok(None);
                    }
                    library
                        .show(&id)
                        .await
                        .map(|detail| Some(!detail.segments.is_empty()))
                        .map_err(|error| error.to_string())
                }
                .await;
                let models = models.list().await.ok();
                match result {
                    Ok(None) => Ok(Update::ResumeMeeting(id, models)),
                    Ok(Some(has_transcript)) => {
                        Ok(Update::Transcribed(id, Ok(has_transcript), models))
                    }
                    Err(error) => Ok(Update::Transcribed(id, Err(error), models)),
                }
            },
            cx,
        );
    }
    /// Selects the whole title once, on entering; later renders leave it alone.
    fn begin_title_edit(&mut self, title: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_title = true;
        self.title.update(cx, |input, cx| {
            input.set_value(title, window, cx);
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }
    /// Only moves focus that is still in the field being closed.
    pub(super) fn restore_rename_focus(&mut self, cx: &mut Context<Self>) {
        if !self.editing_title {
            return;
        }
        let (title, rename) = (self.title.focus_handle(cx), self.rename_focus.clone());
        let _ = cx.update_window(self.main_window, |_, window, cx| {
            if title.is_focused(window) {
                rename.focus(window, cx);
            }
        });
    }
    /// Keys reach this even while the Save button is disabled.
    pub(super) fn save_title(&mut self, cx: &mut Context<Self>) {
        if self.busy_blocker().is_some() {
            return;
        }
        let Some(detail) = &self.detail else { return };
        let id = detail.recording.id.clone();
        let title = self.title.read(cx).value().to_string();
        let library = self.library.clone();
        self.task(
            "Saving recording title",
            async move {
                library
                    .rename(RenameRecordingInput {
                        id: id.clone(),
                        title,
                    })
                    .await?;
                Ok(Update::title_saved(library.show(&id).await?))
            },
            cx,
        );
    }
    /// Keys reach this even while the Save button is disabled.
    pub(super) fn save_segment_text(&mut self, cx: &mut Context<Self>) {
        if self.busy_blocker().is_some() {
            return;
        }
        let Some(segment_id) = self.editing_segment.clone() else {
            return;
        };
        let text = self.edit_text.read(cx).value().to_string();
        let service = self.speakers.clone();
        self.task(
            "Saving transcript correction",
            async move {
                service
                    .correct(CorrectSegmentInput {
                        segment_id: segment_id.clone(),
                        profile_id: None,
                        text: Some(text),
                        action: "text".into(),
                    })
                    .await?;
                Ok(Update::SegmentSaved(segment_id))
            },
            cx,
        );
    }
    /// Marking a turn Unknown names nobody and uses the durable queue.
    fn unknown_segment(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(recording) = self.requested_recording.clone() else {
            return;
        };
        if self.speaker_choice_blocker().is_some() {
            cx.notify();
            return;
        }
        let item = {
            let Some(detail) = self.detail.as_ref() else {
                return;
            };
            if detail.recording.id != recording
                || !detail.segments.iter().any(|segment| segment.id == id)
            {
                self.report_failure(
                    "This turn changed after it was shown.".into(),
                    "Review the turn and try again.",
                );
                cx.notify();
                return;
            }
            match self.speaker_queue.prepare_individual(detail, &id, None) {
                Ok(item) => item,
                Err(error) => {
                    self.report_failure(
                        format!("Couldn’t prepare this speaker choice. {error}"),
                        "Check the turn and try again.",
                    );
                    cx.notify();
                    return;
                }
            }
        };
        let navigation = self.navigation_generation;
        let admitted_recording = recording.clone();
        let admitted_segment = id.clone();
        self.queue_speaker_decision_with(item, cx, move |this, result, cx| {
            if result.is_ok() {
                this.advance_review_after_choice(
                    &admitted_recording,
                    &admitted_segment,
                    navigation,
                    true,
                    cx,
                );
            }
        });
        cx.notify();
    }
    /// An editor holding unsaved words stays open through an undo.
    fn undo_segment(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(recording) = self.requested_recording.clone() else {
            return;
        };
        let drafting = self.editing_segment.as_deref() == Some(id.as_str())
            && *self.edit_text.read(cx).value() != *self.edit_baseline;
        let navigation = self.navigation_generation;
        let service = self.speakers.clone();
        let library = self.library.clone();
        self.task(
            "Undoing latest correction",
            async move {
                service.undo(&id).await?;
                if !drafting {
                    return Ok(Update::SegmentSaved(id));
                }
                let detail = library.show(&recording).await?;
                Ok(Update::SpeakerAssigned(
                    navigation,
                    reader::Document::new(detail),
                ))
            },
            cx,
        );
    }
    pub(super) fn play_speech(
        &mut self,
        recording: String,
        segment: String,
        cx: &mut Context<Self>,
    ) {
        if self.detail.as_ref().is_some_and(|detail| {
            detail
                .tracks
                .iter()
                .any(|track| track.available && track.meeting_offset_ms().is_some())
                && detail
                    .segments
                    .iter()
                    .find(|row| row.id == segment)
                    .and_then(jesinia_application::playback::recording_interval)
                    .is_some()
        }) {
            self.play_conversation_at(
                jesinia_application::playback::ConversationStart::Segment(segment),
                cx,
            );
            return;
        }
        let service = self.playback.clone();
        self.playback_task(
            "Playing source audio",
            async move {
                service
                    .play_segment(PlaySegmentInput {
                        recording_id: recording,
                        segment_id: segment,
                    })
                    .await?;
                Ok(Update::Message("Playback finished".into()))
            },
            cx,
        );
    }
    /// The open recording's reader is on screen. A narrow window can show the
    /// list instead, while a wide one keeps the reader beside it.
    pub(super) fn reader_visible(&self) -> bool {
        self.area == Area::Library
            && self.requested_recording.is_some()
            && !(self.single_pane && self.library_list_only)
            && self.selection.is_empty()
            && !self.recording_audio.is_open()
            && !self.bulk_deletion.is_open()
    }

    pub(super) fn library_view(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let single = single_library_pane(window.viewport_size().width, self.sidebar_collapsed);
        let short = self.short_window;
        if single && !self.library_list_only && self.requested_recording.is_some() {
            let inline_back = short && self.detail.is_some();
            return div()
                .size_full()
                .min_h_0()
                .flex()
                .flex_col()
                .when(!inline_back, |view| {
                    view.child(
                        self.back_to_library("‹ Back to Library", cx)
                            .self_start()
                            .ml_2(),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .child(self.recording_reader(inline_back, cx)),
                );
        }
        let header = div()
            .min_h(px(if single || short { 40. } else { 64. }))
            .flex_shrink_0()
            .flex_wrap()
            .map(|header| if short { header.py_1() } else { header.py_2() })
            .px_5()
            .border_b_1()
            .border_color(rgb(BORDER))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(page_title("Library"))
                    .when(!single && !short, |v| {
                        v.child(caption("Recordings, meetings, and imported media"))
                    }),
            )
            .child(
                quiet("show-import-path", "From path…").on_click(cx.listener(|this, _, _, cx| {
                    this.show_import_path = !this.show_import_path;
                    this.show_media_import = false;
                    cx.notify();
                })),
            )
            .child(
                button("show-media-import", "YouTube URL").on_click(cx.listener(
                    |this, _, window, cx| {
                        this.show_media_import = !this.show_media_import;
                        this.show_import_path = false;
                        if this.show_media_import {
                            this.media_url.focus_handle(cx).focus(window, cx);
                        }
                        cx.notify();
                    },
                )),
            )
            .child(popup_menu(
                "import-file",
                primary("import-file", "Import…"),
                None,
                cx,
                |_, _| {
                    (
                        vec![
                            (
                                ImportSource::AudioOrFolder,
                                "Audio or recording folder…".into(),
                            ),
                            (
                                ImportSource::MacParakeetDatabase,
                                "MacParakeet database (read-only)…".into(),
                            ),
                        ],
                        None,
                    )
                },
                |this, choice, _, cx| match choice {
                    ImportSource::AudioOrFolder => this.choose_audio(cx),
                    ImportSource::MacParakeetDatabase => this.choose_macparakeet_database(cx),
                },
            ));
        let mut view = div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(header);
        if self.show_import_path {
            view = view.child(
                div()
                    .px_5()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .bg(rgb(PANEL))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(200.))
                            .child(field(&self.import_path)),
                    )
                    .child(
                        primary("import-from-path", "Import path").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.import_audio(
                                    PathBuf::from(this.import_path.read(cx).value().to_string()),
                                    cx,
                                )
                            },
                        )),
                    )
                    .child(quiet("close-import-path", "Cancel").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.show_import_path = false;
                            cx.notify();
                        },
                    ))),
            );
        }
        if self.show_media_import {
            let model = self
                .model_selection
                .as_ref()
                .map(|selection| model_name(selection.meeting_asr_id()))
                .unwrap_or("Selected meeting model");
            view=view.child(div().px_5().py_3().border_b_1().border_color(rgb(BORDER)).bg(rgb(PANEL)).flex().flex_col().gap_2()
                .child(caption(format!("YouTube · Local meeting model · {model}")))
                .child(div().flex().flex_wrap().items_center().gap_2().child(div().flex_1().min_w(px(200.)).child(field(&self.media_url)))
                    .child(gated("import-youtube",primary("import-youtube","Download & transcribe").on_click(cx.listener(|this,_,_,cx|{
                        let service = this.media.clone();
                        let library = this.library.clone();
                        let url = this.media_url.read(cx).value().to_string();
                        let generation = this.search_generation;
                        let query = this.search.read(cx).value().to_string();
                        let retention = this.automatic_retention_waker();
                        this.task(
                            "Downloading and transcribing media",
                            async move {
                                let result = service.transcribe(TranscribeMediaInput {
                                    url,
                                    model: "selected-asr".into(),
                                }).await?;
                                if let Some(error) = result.transcription_failure {
                                    anyhow::bail!("Audio was saved as {}. Transcription failed: {error}", display::title(&result.recording));
                                }
                                if let Some(retention) = retention {
                                    retention.send_replace(());
                                }
                                let search = (!query.is_empty()).then_some(query.as_str());
                                let rows = library.list(search).await;
                                Ok(Update::LibrarySearch(generation, query, rows))
                            },
                            cx,
                        );
                    })),self.busy_blocker()))
                    .child(quiet("close-media-import","Cancel").on_click(cx.listener(|this,_,_,cx|{this.show_media_import=false;cx.notify();})))));
        }
        view.child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(self.recording_list(single, cx))
                .when(!single, |v| v.child(self.recording_reader(false, cx))),
        )
    }
    fn recording_list(&self, single: bool, cx: &mut Context<Self>) -> Div {
        let collapsed = !single && self.library_drawer_collapsed;
        let visible = self.visible_recordings();
        let selecting = !self.selection.is_empty();
        let mut filters = div().flex().flex_wrap().gap_0p5();
        for (i, (filter, label)) in [
            (LibraryFilter::All, "All"),
            (LibraryFilter::Meetings, "Meetings"),
            (LibraryFilter::Dictations, "Dictations"),
            (LibraryFilter::Media, "Media"),
        ]
        .into_iter()
        .enumerate()
        {
            filters = filters.child(
                choice(("library-filter", i), label, self.library_filter == filter)
                    .px_1p5()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.library_filter = filter;
                        cx.notify();
                    })),
            );
        }
        let mut rows = div()
            .id("library-recordings")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(if collapsed { 5. } else { 8. }))
            .pb_2()
            .flex()
            .flex_col()
            .gap_1();
        for (index, recording) in visible.iter().enumerate() {
            let id = recording.id.clone();
            let active = if selecting {
                self.selection.contains(&id)
            } else {
                self.requested_recording.as_deref() == Some(id.as_str())
            };
            let title = display::title(recording);
            let glyph = match recording.source_kind.as_str() {
                "meeting" if jesinia_presentation::is_dictation(recording) => "keyboard",
                "meeting" => "mic",
                "youtube" => "link",
                _ => "file",
            };
            let item = choice(format!("recording-{id}"), "", active)
                .accessibility_label(if selecting && active {
                    format!("{title}, selected")
                } else {
                    title.clone()
                })
                .w_full()
                .when(collapsed, |item| {
                    item.h(px(32.))
                        .px_0()
                        .py_0()
                        .justify_center()
                        .items_center()
                })
                .when(!collapsed, |item| {
                    item.py_3().px_3().justify_start().gap_2()
                })
                .child(icon(glyph).text_color(rgb(if active { ACCENT } else { MUTED })))
                .when(!collapsed, |item| {
                    item.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .w_full()
                                    .text_size(px(13.))
                                    .font_weight(if active {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .truncate()
                                    .child(title.clone()),
                            )
                            .child(caption(format!(
                                "{} · {}",
                                date_label(&recording.created_at),
                                if let Some(duration) = recording.duration_ms {
                                    time_label(Some(duration))
                                } else {
                                    recording_kind(recording).into()
                                }
                            ))),
                    )
                })
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.click_recording(id.clone(), event.modifiers(), window, cx);
                }));
            let target = recording.id.clone();
            let selector = format!("recording-row:{target}");
            let row = div()
                .id(("recording-row", index))
                .debug_selector(move || selector)
                .flex_shrink_0()
                .when(collapsed, |row| row.tooltip(text_tooltip(title)))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.open_recording_menu(target.clone(), event.position, window, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(item);
            rows = rows.child(row);
        }
        if !collapsed && visible.is_empty() {
            rows = rows.child(
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(supporting(if !self.records.is_empty() {
                        "No recordings in this category."
                    } else if !self.search.read(cx).value().is_empty() {
                        "No recordings match this search."
                    } else {
                        "No recordings yet. Import audio to start."
                    }))
                    .child(
                        quiet("clear-library-filters", "Show all recordings")
                            .self_start()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.library_filter = LibraryFilter::All;
                                this.search
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                this.reload(cx);
                            })),
                    ),
            )
        }
        let toggle_label = if collapsed {
            "Expand recordings"
        } else {
            "Collapse recordings"
        };
        let controls = div()
            .flex()
            .gap_1()
            .when(collapsed, |bar| bar.flex_col().items_center().px(px(5.)))
            .when(!collapsed, |bar| bar.items_center().pl(px(5.)).pr_3())
            .py_2()
            .when(!single, |bar| {
                bar.child(
                    div()
                        .id("library-drawer-hint")
                        .tooltip(text_tooltip(toggle_label))
                        .child(
                            sidebar_icon_button("toggle-library-drawer", toggle_label, "sidebar")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_library_drawer_collapsed(
                                        !this.library_drawer_collapsed,
                                    );
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when(collapsed, |bar| {
                bar.child(
                    div()
                        .id("collapsed-library-search-hint")
                        .tooltip(text_tooltip("Search library (⌘⇧F)"))
                        .child(
                            sidebar_icon_button(
                                "collapsed-library-search",
                                "Search library",
                                "search",
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.focus_library_search(window, cx);
                                },
                            )),
                        ),
                )
            })
            .when(!collapsed, |bar| {
                bar.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(single, |row| {
                            row.pl_2().child(icon("search").text_color(rgb(MUTED)))
                        })
                        .child(field(&self.search).flex_1())
                        .child(caption("⌘⇧F")),
                )
            });
        div()
            .when(single, |v| v.w_full())
            .when(!single, |v| v.w(library_drawer_width(collapsed)))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(rgb(BORDER))
            .bg(rgb(0x1d2026))
            .flex()
            .flex_col()
            .child(controls)
            .when(!collapsed, |drawer| {
                drawer.child(div().px_3().pb_3().child(filters))
            })
            .child(rows)
            .when(!collapsed || selecting, |drawer| {
                drawer.child(self.list_footer(visible.len(), collapsed, single, cx))
            })
    }
    /// The recordings the list shows, in the order it shows them.
    pub(super) fn visible_recordings(&self) -> Vec<&Recording> {
        self.records
            .iter()
            .filter(|r| match self.library_filter {
                LibraryFilter::All => true,
                LibraryFilter::Meetings => {
                    r.source_kind == "meeting" && !jesinia_presentation::is_dictation(r)
                }
                LibraryFilter::Dictations => jesinia_presentation::is_dictation(r),
                LibraryFilter::Media => r.source_kind != "meeting",
            })
            .collect()
    }
    pub(super) fn back_to_library(&self, label: &'static str, cx: &mut Context<Self>) -> Button {
        quiet("back-to-recordings", label)
            .accessibility_label("Back to Library")
            .on_click(cx.listener(|this, _, _, cx| {
                this.advance_navigation();
                this.dismiss_transcript_overlay();
                this.library_list_only = true;
                cx.notify();
            }))
    }
    fn export_transcript(&mut self, format: TranscriptExport, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else {
            return;
        };
        let id = detail.recording.id.clone();
        let library = self.library.clone();
        let speakers = self.speakers.clone();
        let filename = match format {
            TranscriptExport::CopyJsonl | TranscriptExport::CopyXml => None,
            TranscriptExport::SaveText => Some("Transcript.txt"),
            TranscriptExport::SaveJsonl => Some("Transcript.jsonl"),
            TranscriptExport::SaveXml => Some("Transcript.xml"),
        };
        let prompt = filename.map(|filename| {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp"));
            cx.prompt_for_new_path(&home, Some(filename))
        });
        self.task(
            "Exporting transcript",
            async move {
                let path = match prompt {
                    Some(prompt) => {
                        let Some(path) = prompt.await?? else {
                            return Ok(Update::Message("Export cancelled".into()));
                        };
                        Some(path)
                    }
                    None => None,
                };
                let text = match format {
                    TranscriptExport::SaveText => library.export_text(&id).await?,
                    TranscriptExport::CopyJsonl | TranscriptExport::SaveJsonl => {
                        let profiles = speakers.profiles().await?;
                        library.export_jsonl(&id, &profiles).await?
                    }
                    TranscriptExport::CopyXml | TranscriptExport::SaveXml => {
                        let profiles = speakers.profiles().await?;
                        library.export_xml(&id, &profiles).await?
                    }
                };
                if let Some(path) = path {
                    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                        use std::io::Write;
                        let directory = path
                            .parent()
                            .filter(|parent| !parent.as_os_str().is_empty())
                            .unwrap_or_else(|| std::path::Path::new("."));
                        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
                        temporary.write_all(text.as_bytes())?;
                        temporary.as_file().sync_all()?;
                        temporary.persist_noclobber(path)?;
                        Ok(())
                    })
                    .await??;
                    Ok(Update::Message("Transcript exported".into()))
                } else {
                    Ok(Update::CopyText(text))
                }
            },
            cx,
        );
    }

    fn recording_reader(&self, back: bool, cx: &mut Context<Self>) -> Div {
        let mut reader = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                // Fn stays allowed: Mac laptops type these keys with it.
                let held = event.keystroke.modifiers;
                if !(held.control || held.alt || held.shift || held.platform)
                    && this.reader_key(&event.keystroke.key, cx)
                {
                    cx.stop_propagation();
                }
            }));
        if !self.selection.is_empty() {
            return self.selection_summary(back, cx);
        }
        let Some(detail) = &self.detail else {
            let loading = self.requested_recording.is_some() && self.busy();
            return reader.items_center().justify_center().gap_3().p_8()
                .child(div().size(px(58.)).rounded_xl().bg(rgb(PANEL)).text_color(rgb(ACCENT)).flex().items_center().justify_center().child(icon("wave").size(px(30.))))
                .child(div().text_size(px(21.)).font_weight(FontWeight::SEMIBOLD).child(if loading{"Opening recording…"}else{"A place for every conversation"}))
                .child(div().max_w(px(340.)).text_center().text_color(rgb(MUTED)).child(if loading{"Loading the saved transcript and source details."}else{"Select a recording to read its transcript, listen to the original audio, or review its speakers."}))
                .when(!loading,|view|view.child(primary("empty-import","Import audio…").on_click(cx.listener(|this,_,_,cx|this.choose_audio(cx)))))
                .child(caption("⌘O  Import audio     ⌘F  Find words"));
        };
        let short = self.short_window;
        let mut heading = div()
            .map(|heading| {
                if short {
                    heading.px_3().gap_0p5()
                } else {
                    heading.px_5().pt_3().pb_2().gap_2()
                }
            })
            .flex_shrink_0()
            .flex()
            .flex_col();
        let reviewing_edits = self.transcript_review.retained.is_open();
        if self.editing_title {
            heading = heading.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(back, |row| row.child(self.back_to_library("‹ Back", cx)))
                    .child(
                        div()
                            .debug_selector(|| "title-field".into())
                            .flex_1()
                            .min_w_0()
                            .child(field(&self.title).border_color(rgb(ACCENT))),
                    )
                    .child(gated(
                        "save-title",
                        primary("save-title", "Save title")
                            .on_click(cx.listener(|this, _, _, cx| this.save_title(cx))),
                        self.busy_blocker(),
                    ))
                    .child(div().debug_selector(|| "cancel-title".into()).child(
                        quiet("cancel-title", "Cancel").on_click(cx.listener(
                            |this, _, window, cx| {
                                this.editing_title = false;
                                this.rename_focus.focus(window, cx);
                                cx.notify();
                            },
                        )),
                    )),
            );
        } else {
            let title = display::title(&detail.recording);
            let copy = title.clone();
            heading = heading.child(
                div()
                    .flex()
                    .when(!short, |row| row.flex_wrap().gap_2())
                    .when(short, |row| row.gap_1())
                    .items_center()
                    .when(back, |row| row.child(self.back_to_library("‹ Back", cx)))
                    .child(
                        div()
                            .id("recording-title")
                            .debug_selector(|| "recording-title".into())
                            .flex_1()
                            .min_w(px(if short { 60. } else { 160. }))
                            .text_size(px(if short { 16. } else { 23. }))
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!self.transcript_review.actions_open, |title_view| {
                                title_view.tooltip(text_tooltip(title.clone()))
                            })
                            .child(title),
                    )
                    .child(
                        div().debug_selector(|| "rename-recording".into()).child(
                            quiet("rename-recording", "Rename")
                                .track_focus(&self.rename_focus)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.begin_title_edit(copy.clone(), window, cx);
                                })),
                        ),
                    )
                    .when(!detail.segments.is_empty(), |row| {
                        row.child(popup_menu(
                            "export-transcript",
                            quiet("export-transcript", "Export")
                                .accessibility_label("Export current transcript"),
                            None,
                            cx,
                            |_, _| {
                                (
                                    vec![
                                        (TranscriptExport::SaveText, "Save plain text…".into()),
                                        (
                                            TranscriptExport::SaveJsonl,
                                            "Save for AI (JSONL)…".into(),
                                        ),
                                        (TranscriptExport::CopyJsonl, "Copy for AI (JSONL)".into()),
                                        (TranscriptExport::SaveXml, "Save for AI (XML)…".into()),
                                        (TranscriptExport::CopyXml, "Copy for AI (XML)".into()),
                                    ],
                                    None,
                                )
                            },
                            |this, format, _, cx| this.export_transcript(format, cx),
                        ))
                    })
                    .when(!reviewing_edits, |row| {
                        row.child(self.transcript_actions_menu(cx))
                    }),
            );
        }
        let metadata = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(pill(recording_kind(&detail.recording), ACCENT))
            .child({
                let recorded = display::recorded_at(&detail.recording.created_at);
                let selector = format!("recorded-at:{recorded}");
                div()
                    .debug_selector(move || selector)
                    .flex_shrink_0()
                    .child(caption(recorded))
            })
            .child(self.generated_title_control(detail, cx))
            .when(!detail.tracks.iter().any(|t| t.available), |row| {
                let removed = !detail.tracks.is_empty()
                    && detail
                        .tracks
                        .iter()
                        .all(|track| track.intentional_removal_plan_id().is_some());
                row.child(if removed {
                    pill("Audio removed", ACCENT)
                } else {
                    pill("Source unavailable", WARNING)
                })
            });
        heading = heading.child(div().flex().items_center().gap_2().child(metadata).when(
            self.recording_tab == RecordingTab::Transcript
                && !reviewing_edits
                && !detail.segments.is_empty(),
            |row| {
                row.child(
                    field(&self.transcript_find)
                        .w(px(if self.group_width < px(600.) {
                            160.
                        } else {
                            230.
                        }))
                        .flex_shrink_0(),
                )
            },
        ));
        if !reviewing_edits {
            heading = heading.when_some(self.transcript_actions_feedback(), |heading, feedback| {
                heading.child(feedback)
            });
        }
        // A text-only recording never had a conversation to play.
        if !detail.tracks.is_empty() {
            heading = heading.child(self.conversation_bar(cx));
        }
        let mut tabs = div()
            .map(|tabs| {
                if short {
                    tabs.px_3()
                } else {
                    tabs.px_5().pb_2()
                }
            })
            .flex_shrink_0()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(rgb(BORDER));
        for (i, (tab, label)) in [
            (RecordingTab::Transcript, "Current transcript"),
            (RecordingTab::Preview, "Preview"),
            (RecordingTab::Notes, "Notes"),
            (RecordingTab::Cleanup, "Cleanup"),
            (RecordingTab::Audio, "Audio & sources"),
            (RecordingTab::Processing, "Processing"),
        ]
        .into_iter()
        .enumerate()
        {
            if tab == RecordingTab::Preview && !self.transcript_review.has_preview() {
                continue;
            }
            if tab == RecordingTab::Notes
                && !jesinia_application::meeting_assistance::is_meeting(&detail.recording)
            {
                continue;
            }
            let tab_id: ElementId = if tab == RecordingTab::Preview {
                "preview-tab".into()
            } else {
                ("recording-tab", i).into()
            };
            let tab_button = choice(tab_id, label, self.recording_tab == tab)
                .when(tab == RecordingTab::Transcript, |button| {
                    button.track_focus(&self.transcript_review.current_focus)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.recording_tab = tab;
                    this.source_label.dismiss_confirmation();
                    this.source_label_history.dismiss_review();
                    this.leave_voice_audition(cx);
                    this.dismiss_transcript_overlay();
                    if tab == RecordingTab::Preview
                        && let Some(id) = this.requested_recording.clone()
                    {
                        this.refresh_transcript_review(&id, cx);
                    }
                    if tab == RecordingTab::Notes
                        && let Some(id) = this.requested_recording.clone()
                    {
                        this.refresh_meeting_notes(id, cx);
                    }
                    if tab == RecordingTab::Cleanup
                        && let Some(id) = this.requested_recording.clone()
                    {
                        let selected = this.transcript_cleanup.selected_for(&id);
                        this.refresh_transcript_cleanup(id, selected, cx);
                    }
                    this.reset_reader_rows(true);
                    cx.notify();
                }));
            tabs = if tab == RecordingTab::Preview {
                tabs.child(transcript_review::transcript_control(
                    "preview-tab",
                    tab_button,
                ))
            } else {
                tabs.child(transcript_review::transcript_control(
                    match tab {
                        RecordingTab::Transcript => "current-transcript-tab",
                        RecordingTab::Notes => "notes-tab",
                        RecordingTab::Cleanup => "cleanup-tab",
                        RecordingTab::Audio => "audio-tab",
                        RecordingTab::Processing => "processing-tab",
                        RecordingTab::Preview => unreachable!(),
                    },
                    tab_button,
                ))
            };
        }
        reader = reader.child(heading).child(tabs);
        if reviewing_edits {
            return reader.child(self.retained_edits_view(cx));
        }
        match self.recording_tab {
            RecordingTab::Transcript => reader.child(self.transcript_view(detail, cx)),
            RecordingTab::Preview => reader.child(self.transcript_preview_view(cx)),
            RecordingTab::Notes => reader.child(self.meeting_notes_view(detail, cx)),
            RecordingTab::Cleanup => reader.child(self.transcript_cleanup_view(detail, cx)),
            RecordingTab::Audio => reader.child(self.audio_view(detail, cx)),
            RecordingTab::Processing => reader.child(self.processing_view(detail, cx)),
        }
    }
    fn transcript_view(&self, detail: &reader::Document, cx: &mut Context<Self>) -> Div {
        let segments = &self.reader_matches;
        let reading = self.showing_reading();
        let reviewing = self.showing_review();
        let shown_matches = if reading {
            &self.paragraph_matches
        } else {
            segments
        };
        let (review_action, review_details) = if reviewing && !self.speaker_review.selected_only {
            let (action, details) = self.rematch_panel(detail, cx);
            (Some(action), details)
        } else {
            (None, None)
        };
        let toolbar = div()
            .flex_shrink_0()
            .px_5()
            .map(|bar| {
                if self.short_window {
                    bar.py_0()
                } else {
                    bar.py_2()
                }
            })
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(self.transcript_modes(cx))
            .child(
                caption(if reviewing {
                    if self.speaker_review.selected_only {
                        format!("{} in selection", self.speaker_review.rows.len())
                    } else {
                        // Count matches, excluding extra rows retained for undo or a draft.
                        let [open, _, _, _, confirmed, grouped, unknown] =
                            self.speaker_review.counts;
                        let total = open + confirmed + grouped + unknown;
                        format!("{confirmed} of {total} confirmed")
                    }
                } else if reading {
                    match (shown_matches.len(), self.transcript_query.is_empty()) {
                        (0, _) => "No matching paragraphs".into(),
                        (1, true) => "1 paragraph".into(),
                        (count, true) => format!("{count} paragraphs · All sources"),
                        (1, false) => "1 matching paragraph".into(),
                        (count, false) => format!("{count} matching paragraphs"),
                    }
                } else {
                    match (shown_matches.len(), self.transcript_query.is_empty()) {
                        (0, _) => "No matching speech".into(),
                        (1, true) => "1 segment".into(),
                        (count, true) => format!("{count} segments · All sources"),
                        (1, false) => "1 matching segment".into(),
                        (count, false) => format!("{count} matching segments"),
                    }
                })
                .flex_1(),
            )
            .when_some(review_action, |row, action| {
                row.child(
                    div()
                        .debug_selector(|| "review-mode-action-row".into())
                        .child(action),
                )
            })
            .when(
                !reading
                    && !reviewing
                    && (!detail.word_attributions.is_empty()
                        || detail
                            .attributions
                            .iter()
                            .any(|a| a.overlapping_source_audio)),
                |row| {
                    row.child(
                        quiet(
                            "timing-details",
                            if self.show_timing_details {
                                "Hide timing details"
                            } else {
                                "Timing details"
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_timing_details = !this.show_timing_details;
                            this.reset_reader_rows(false);
                            cx.notify();
                        })),
                    )
                },
            )
            .children(self.follow_control(cx));
        let content = if reviewing {
            self.review_content(detail, review_details, cx)
                .into_any_element()
        } else if reading {
            self.reading_content(detail, cx)
        } else {
            let indices = std::rc::Rc::clone(segments);
            let weak = cx.entity().downgrade();
            let recording_id = detail.recording.id.clone();
            list(self.reader_list.clone(), move |i, _, cx| {
                weak.update(cx, |this, cx| {
                    let Some(detail) = this
                        .detail
                        .as_ref()
                        .filter(|d| d.recording.id == recording_id)
                    else {
                        return div().into_any_element();
                    };
                    let Some(index) = indices.get(i) else {
                        return div().into_any_element();
                    };
                    let Some(segment) = detail.segments.get(*index) else {
                        return div().into_any_element();
                    };
                    div()
                        .w_full()
                        .px_5()
                        .child(this.transcript_row(detail, segment, *index, cx))
                        .into_any_element()
                })
                .unwrap_or_else(|_| div().into_any_element())
            })
            .flex_1()
            .min_h_0()
            .pb_5()
            .into_any_element()
        };
        let mut rows = div()
            .id("transcript-reader")
            .debug_selector(|| "current-reader-body".into())
            .map(|rows| {
                if detail.segments.is_empty() {
                    rows.overflow_y_scroll()
                } else {
                    rows.overflow_hidden()
                }
            })
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col();
        if !reading
            && !reviewing
            && self.show_timing_details
            && !detail.word_attributions.is_empty()
        {
            rows = rows.child(caption("Original estimated word timing is separate from your corrections. Unknown words remain unattributed.").px_5().py_3());
        }
        rows = rows.children(self.suggestion_summary(detail, cx));
        let work = self.recording_work(&detail.recording.id);
        // A rerun keeps the current transcript readable and says what is happening.
        if let Some(work) = &work
            && !detail.segments.is_empty()
        {
            rows = rows.child(
                div()
                    .debug_selector(|| "reader-processing-banner".into())
                    .flex_shrink_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .py_2()
                    .child(status_tag(work.stage.clone(), ACCENT))
                    .child(caption("The current transcript stays available.").flex_1())
                    .child(
                        quiet("reader-processing-details", "Processing details").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.recording_tab = RecordingTab::Processing;
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }
        // Review keeps its filters when nothing matches them.
        let has_matches = if reviewing {
            true
        } else if reading {
            !self.paragraph_matches.is_empty()
        } else {
            !segments.is_empty()
        };
        if has_matches {
            rows = rows.child(content);
        }
        if detail.segments.is_empty()
            && let Some(work) = &work
        {
            // Running work replaces the empty state and its Transcribe action.
            rows = rows.child(
                div()
                    .debug_selector(|| "reader-processing".into())
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .map(|card| {
                        if self.short_window {
                            card.p_3()
                        } else {
                            card.p_5()
                        }
                    })
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if work.stage == WAITING {
                                "Waiting to transcribe"
                            } else {
                                "Processing this recording"
                            }),
                    )
                    .when(work.runs.is_empty(), |card| {
                        card.child(status_tag(work.stage.clone(), ACCENT))
                    })
                    .children(work.runs.iter().map(|run| self.processing_job(run, cx))),
            );
        } else if detail.segments.is_empty() {
            let mut available = detail
                .tracks
                .iter()
                .filter(|track| track.available && track.kind != TrackKind::Playback);
            let first = available.next();
            let multiple = available.next().is_some();
            let all_saved = detail
                .tracks
                .iter()
                .filter(|track| track.kind != TrackKind::Playback)
                .all(|track| track.available);
            let whole_recording = multiple && all_saved;
            let track = self
                .selected_track
                .as_ref()
                .and_then(|id| {
                    detail.tracks.iter().find(|track| {
                        track.available && track.kind != TrackKind::Playback && &track.id == id
                    })
                })
                .or(first);
            // The newest attempt decides between failed, cancelled and empty.
            let unfinished = crate::processing_activity::unfinished_transcription(&detail.runs);
            let processed = unfinished.is_none()
                && detail
                    .runs
                    .iter()
                    .any(|run| run.kind == "transcription" && run.status == "completed");
            let mut next = div()
                .flex_shrink_0()
                .map(|card| {
                    if self.short_window {
                        card.p_3().mx_3().my_2()
                    } else {
                        card.p_5().mx_5().my_4()
                    }
                })
                .rounded_lg()
                .bg(rgb(PANEL))
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(unfinished.unwrap_or(if processed {
                            "Transcription returned no text"
                        } else {
                            "No transcript yet"
                        })),
                );
            if first.is_none() || (processed && multiple) {
                next = next
                    .child(caption(if first.is_none() {
                        "Check which audio files are missing before trying again."
                    } else {
                        "Listen to each source and choose one to transcribe again."
                    }))
                    .child(
                        button("open-audio-tab", "Show audio sources")
                            .self_start()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.recording_tab = RecordingTab::Audio;
                                cx.notify();
                            })),
                    );
            } else {
                let description = if unfinished.is_some() {
                    "The saved audio is retained. You can try again."
                } else if processed {
                    "Check the sound in Audio & sources. You can transcribe the available audio again."
                } else if whole_recording {
                    "Turn the saved audio sources into a transcript on this Mac."
                } else {
                    "Turn the saved audio into a transcript on this Mac."
                };
                next = next
                    .child(caption(description))
                    .child(self.transcription_action(
                        detail,
                        if whole_recording { None } else { track },
                        if unfinished.is_some() {
                            "Try again"
                        } else if processed {
                            "Transcribe again"
                        } else {
                            "Transcribe"
                        },
                        cx,
                    ));
            }
            rows = rows.child(next);
        } else if !has_matches {
            rows = rows.child(
                div()
                    .py_8()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .child(icon("search").size(px(28.)).text_color(rgb(MUTED)))
                    .child(div().text_size(px(16.)).child("No matching words"))
                    .child(caption(
                        "Try another search. Your saved transcript is unchanged.",
                    )),
            );
        }
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .when(!detail.segments.is_empty(), |view| view.child(toolbar))
            .child(rows)
    }
    /// The speaker a segment shows: the name, whether a person confirmed it,
    /// and its color.
    pub(super) fn speaker_caption(
        &self,
        detail: &reader::Document,
        segment: &TranscriptSegment,
        index: usize,
    ) -> (String, bool, u32) {
        let attribution = detail.row_attributions[index].map(|i| &detail.attributions[i]);
        match &detail.row_corrections[index].speaker {
            Some(SpeakerOverride::Profile(id)) => {
                match self.profiles.iter().find(|p| &p.id == id) {
                    Some(profile) => (profile.name.clone(), true, voice_color(id)),
                    None => ("Unknown · profile removed".into(), false, WARNING),
                }
            }
            Some(SpeakerOverride::Unknown) if detail.speaker_profile_removed(index) => {
                ("Unknown · profile removed".into(), false, WARNING)
            }
            Some(SpeakerOverride::Unknown) => ("Unknown · reviewed".into(), false, WARNING),
            Some(SpeakerOverride::Group(name)) => (format!("Group: {name}"), false, MUTED),
            None => match detail.speaker_provenance(index) {
                jesinia_application::playback::ReaderSpeaker::ImportedUnverified { label } => {
                    (format!("{label} · unverified"), false, WARNING)
                }
                jesinia_application::playback::ReaderSpeaker::AnonymousModel => {
                    let attribution = attribution.expect("anonymous speaker has attribution");
                    (
                        attribution
                            .anonymous_speakers
                            .iter()
                            .map(|id| {
                                detail.anonymous_speaker_label(segment.track_id.as_deref(), id)
                            })
                            .collect::<Vec<_>>()
                            .join(", "),
                        false,
                        voice_color(
                            attribution
                                .anonymous_speakers
                                .first()
                                .map(String::as_str)
                                .unwrap_or("unknown"),
                        ),
                    )
                }
                _ => ("Unknown speaker".into(), false, WARNING),
            },
        }
    }
    pub(super) fn transcript_row(
        &self,
        detail: &reader::Document,
        segment: &TranscriptSegment,
        index: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        #[cfg(test)]
        self.rows_built.set(self.rows_built.get() + 1);
        let correction = &detail.row_corrections[index];
        let words = detail.text(index).to_owned();
        let (label, confirmed, color) = self.speaker_caption(detail, segment, index);
        let track_kind = segment
            .track_id
            .as_ref()
            .and_then(|id| detail.tracks.iter().find(|t| &t.id == id))
            .map(|track| &track.kind);
        let source = track_kind.map(track_name).unwrap_or("Unresolved source");
        let is_microphone = track_kind == Some(&TrackKind::Microphone);
        let segment_id = segment.id.clone();
        let edit_text = words.clone();
        let editing = self.editing_segment.as_deref() == Some(segment.id.as_str());
        // Time and speaker get their own columns when the reader has room.
        let columns = self.group_width >= px(720.);
        // An anonymous label already names its source.
        let names_source = correction.speaker.is_none()
            && matches!(
                detail.speaker_provenance(index),
                jesinia_application::playback::ReaderSpeaker::AnonymousModel
            );
        let me = self.row_marks_me(detail, index);
        let speaker = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .id(format!("speaker-label-{}", segment.id))
                    .role(Role::Label)
                    .aria_label(me_view::spoken_name(&label, me))
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(color))
                    // Source-qualified names wrap inside the speaker column.
                    .min_w_0()
                    .max_w_full()
                    .debug_selector(move || format!("speaker-label-{index}"))
                    .child(label.clone()),
            )
            .when(me, |row| {
                row.child(me_view::me_mark(format!("segment-me-{index}")))
            })
            .when(confirmed, |row| row.child(status_tag("Confirmed", SUCCESS)))
            .when(editing && !names_source, |row| row.child(caption(source)));
        let local = detail.timing_confidence(index) == "source_local_only";
        let time_text = if local {
            "Source only".into()
        } else {
            time_label(segment.start_ms)
        };
        let time = div()
            .id(format!("segment-time-{index}"))
            .w(px(60.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_start()
            .pt_0p5()
            .debug_selector(move || format!("segment-time-{index}"))
            .child(caption(time_text));
        let edit = gated(
            format!("edit-segment-{}", segment.id),
            quiet(
                format!("edit-segment-{}", segment.id),
                if editing { "Close" } else { "Edit" },
            )
            .accessibility_label(if editing {
                "Close segment editor"
            } else {
                "Edit segment, play it, identify the speaker or inspect details"
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.editing_segment.as_deref() == Some(segment_id.as_str()) {
                    this.close_segment_editor(cx);
                } else {
                    this.open_segment_editor(&segment_id, &edit_text, window, cx);
                }
            })),
            None,
        );
        let text = div()
            .id(format!("segment-accessibility-{}", segment.id))
            .role(Role::Label)
            .aria_label(words.clone())
            .w_full()
            .text_size(px(14.))
            .line_height(px(21.))
            .debug_selector(move || format!("current-segment-{index}"))
            .child(
                gpui_base::SelectableText::new(format!("segment-text-{}", segment.id), words)
                    .document_order(index as u64),
            );
        let header = if columns {
            div()
                .id(format!("segment-row-header-{index}"))
                .debug_selector(move || format!("segment-row-header-{index}"))
                .flex()
                .w_full()
                .items_start()
                .gap_3()
                .child(time)
                .child(speaker.w(px(140.)).flex_shrink_0().pt_0p5())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().max_w(px(PROSE_WIDTH)).child(text)),
                )
                .child(edit)
        } else {
            div()
                .id(format!("segment-row-header-{index}"))
                .debug_selector(move || format!("segment-row-header-{index}"))
                .flex()
                .w_full()
                .items_start()
                .gap_3()
                .child(time)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(speaker)
                                .child(edit),
                        )
                        .child(text),
                )
        };
        div()
            .debug_selector(move || format!("segment-row-{index}"))
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .py_3()
            .border_b_1()
            .border_color(rgb(BORDER))
            .when(is_microphone, |row| row.bg(rgb(MICROPHONE_TINT)))
            .when(
                self.conversation.active_row == Some(index)
                    || self.revealed_segment.as_ref() == Some(&segment.id),
                |row| row.bg(rgb(PLAYING_TINT)),
            )
            .child(header)
            .children(self.edit_blocked_note(&segment.id, index, cx))
            .when(editing, |row| {
                row.child(self.segment_editor(detail, segment, correction, Some(index), cx))
            })
    }
    /// Why this segment's editor didn't open, while that is still true.
    pub(super) fn edit_blocked_note(
        &self,
        segment_id: &str,
        index: usize,
        cx: &App,
    ) -> Option<Div> {
        if self.edit_blocked.as_deref() != Some(segment_id) {
            return None;
        }
        let draft = self.draft_elsewhere(segment_id, cx)?;
        Some(
            caption(format!(
                "You have unsaved text on the segment at {}. Save it, or choose Close there, then try again.",
                time_label(draft.start_ms)
            ))
            .text_color(rgb(WARNING))
            .debug_selector(move || format!("edit-blocked-{index}")),
        )
    }

    // Speaker review has a separate row playback control after the editor closes.
    fn stop_hidden_editor_clip(&mut self, cx: &mut Context<Self>) {
        if !self.showing_review()
            && self
                .playing_segment()
                .is_some_and(|id| self.editing_segment.as_deref() == Some(id))
        {
            self.stop_playback(cx);
        }
    }

    /// Explicitly closes the editor, discarding its draft.
    pub(super) fn close_segment_editor(&mut self, cx: &mut Context<Self>) {
        let anchor = self.review_anchor();
        self.stop_hidden_editor_clip(cx);
        self.editor_focus.borrow_mut().clear();
        self.editor_scroll_request.replace(None);
        self.editing_segment = None;
        self.edit_blocked = None;
        self.reset_reader_rows(false);
        self.refresh_review_rows(anchor);
        cx.notify();
    }

    /// The other segment whose unsaved words opening `target` would replace.
    fn draft_elsewhere(&self, target: &str, cx: &App) -> Option<&TranscriptSegment> {
        let editing = self.editing_segment.as_deref().filter(|id| *id != target)?;
        if *self.edit_text.read(cx).value() == *self.edit_baseline {
            return None;
        }
        self.detail
            .as_ref()?
            .segments
            .iter()
            .find(|segment| segment.id == editing)
    }

    /// Opens a segment's editor with its current words. An editor already open
    /// on this segment keeps its draft, and a draft on another segment stays
    /// open until it is saved or closed.
    pub(super) fn open_segment_editor(
        &mut self,
        segment_id: &str,
        words: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft_elsewhere(segment_id, cx).is_some() {
            self.edit_blocked = Some(segment_id.to_owned());
            self.reset_reader_rows(false);
            cx.notify();
            return;
        }
        self.edit_blocked = None;
        if self.editing_segment.as_deref() != Some(segment_id) {
            self.stop_hidden_editor_clip(cx);
            self.editor_focus.borrow_mut().clear();
            self.editor_scroll_request.replace(None);
            self.editing_segment = Some(segment_id.to_owned());
            let words = words.to_owned();
            self.edit_text
                .update(cx, |input, cx| input.set_value(words, window, cx));
            self.edit_baseline = self.edit_text.read(cx).value().to_string();
            let anchor = self.review_anchor();
            self.reset_reader_rows(false);
            // A row queued only for the previous editor leaves.
            self.refresh_review_rows(anchor);
        }
        self.edit_text.focus_handle(cx).focus(window, cx);
        self.editor_scroll_request
            .replace(Some("transcript-input-context".into()));
        cx.notify();
    }

    /// Opens the next turn's editor after a speaker choice was admitted. The
    /// first speaker choice receives focus and is scrolled into view, so the
    /// next decision is ready without another click.
    pub(super) fn open_segment_editor_for_review_choice(
        &mut self,
        segment_id: &str,
        words: &str,
        cx: &mut Context<Self>,
    ) {
        if self.draft_elsewhere(segment_id, cx).is_some() {
            self.edit_blocked = Some(segment_id.to_owned());
            self.reset_reader_rows(false);
            cx.notify();
            return;
        }
        self.edit_blocked = None;
        let choice_selector = format!("unknown-{segment_id}");
        if self.editing_segment.as_deref() != Some(segment_id) {
            self.stop_hidden_editor_clip(cx);
            self.editor_focus.borrow_mut().clear();
            self.editor_scroll_request.replace(None);
            self.editing_segment = Some(segment_id.to_owned());
            let choice_focus = self.editor_control_focus(choice_selector.clone(), cx);
            let words = words.to_owned();
            let edit_text = self.edit_text.clone();
            let _ = cx.update_window(self.main_window, |_, window, cx| {
                edit_text.update(cx, |input, cx| input.set_value(words, window, cx));
                choice_focus.focus(window, cx);
            });
            self.edit_baseline = self.edit_text.read(cx).value().to_string();
            let anchor = self.review_anchor();
            self.reset_reader_rows(false);
            self.refresh_review_rows(anchor);
        }
        self.editor_scroll_request.replace(Some(choice_selector));
        cx.notify();
    }

    fn editor_control_focus(&self, key: String, cx: &mut Context<Self>) -> FocusHandle {
        let mut handles = self.editor_focus.borrow_mut();
        handles
            .entry(key)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn autoscroll_editor_control(
        &self,
        key: String,
        focus: FocusHandle,
        control: Stateful<Div>,
    ) -> Stateful<Div> {
        let request = self.editor_scroll_request.clone();
        control.on_prepaint(move |rect, window, _| {
            let wanted = request.borrow().as_deref() == Some(key.as_str());
            if wanted && focus.is_focused(window) {
                request.replace(None);
                window.request_autoscroll(rect);
            }
        })
    }

    pub(super) fn inline_person_open(&self) -> bool {
        self.area == Area::Library
            && self.recording_tab == RecordingTab::Transcript
            && !self.showing_reading()
            && matches!(self.person_form, Some(speaker_view::PersonForm::Add))
            && self
                .inline_person_segment
                .as_ref()
                .is_some_and(|(recording, segment)| {
                    self.requested_recording.as_ref() == Some(recording)
                        && self.editing_segment.as_ref() == Some(segment)
                })
    }

    pub(super) fn segment_editor(
        &self,
        detail: &reader::Document,
        segment: &TranscriptSegment,
        correction: &corrections::CorrectionState,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = segment.id.clone();
        let segments = index.is_some();
        let notice = self.speaker_eligibility_failure_notice(
            "eligibility-retry-editor",
            "eligibility-retry-editor-button",
            cx,
        );
        let disclosed = self.speaker_details.as_deref() == Some(id.as_str());
        let details = index
            .map(|index| detail.speaker_evidence_details(index))
            .unwrap_or_default();
        let play_selector = format!("play-segment-{id}");
        let play_focus = self.editor_control_focus(play_selector.clone(), cx);
        let play = self.autoscroll_editor_control(
            play_selector.clone(),
            play_focus.clone(),
            self.segment_playback_control(
                detail,
                segment,
                play_selector,
                None,
                Some(&play_focus),
                cx,
            ),
        );
        let mut tools = div().flex().flex_wrap().items_center().gap_2().child(play);
        if let Some(index) = index {
            let copy = detail.text(index).to_owned();
            let selector = format!("copy-segment-{id}");
            let focus = self.editor_control_focus(selector.clone(), cx);
            let copy_button = quiet(selector.clone(), "Copy")
                .track_focus(&focus)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                });
            tools = tools.child(self.autoscroll_editor_control(
                selector.clone(),
                focus,
                gated(selector, copy_button, None),
            ));
        }
        if !details.is_empty() {
            let details_id = id.clone();
            let details_selector = format!("speaker-details-{id}");
            let focus = self.editor_control_focus(details_selector.clone(), cx);
            let details_button = quiet(
                details_selector.clone(),
                if disclosed { "Hide details" } else { "Details" },
            )
            .accessibility_label(if disclosed {
                "Hide speaker evidence"
            } else {
                "Show speaker evidence"
            })
            .track_focus(&focus)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.speaker_details = (this.speaker_details.as_deref()
                    != Some(details_id.as_str()))
                .then(|| details_id.clone());
                this.reset_reader_rows(false);
                cx.notify();
            }));
            tools = tools.child(self.autoscroll_editor_control(
                details_selector.clone(),
                focus,
                gated(details_selector, details_button, None),
            ));
        }
        let pending_group_review =
            index.is_none() && self.segment_in_pending_group(&detail.recording.id, &id);
        let mut people = div().flex().flex_wrap().items_center().gap_2();
        if pending_group_review {
            people = people.child(
                caption("This segment is waiting for a pending group choice.").whitespace_normal(),
            );
        } else {
            people = people.child(caption("Speaker").py_1());
            // The turn as this frame shows it. A click names exactly this.
            let shown = detail.reviewed_turn(&id);
            let unknown_id = id.clone();
            let selector = format!("unknown-{id}");
            let focus = self.editor_control_focus(selector.clone(), cx);
            let unknown_button = button(selector.clone(), "Unknown")
                .track_focus(&focus)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.unknown_segment(unknown_id.clone(), cx);
                }));
            people = people.child(self.autoscroll_editor_control(
                selector.clone(),
                focus,
                gated(selector, unknown_button, self.speaker_choice_blocker()),
            ));
            for profile in &self.profiles {
                let profile_id = profile.id.clone();
                let turn = shown.clone();
                let me = self.marks_me(&profile.id, &profile.name);
                let mark = me.then(|| me_view::me_mark(format!("assign-me-{}-{}", id, profile.id)));
                let eligibility = if correction.speaker.is_some() {
                    self.reassignment_eligibility_blocker(&profile.id, &id)
                } else {
                    self.naming_eligibility_blocker(&profile.id, &id)
                };
                let selector = format!("assign-{}-{}", id, profile.id);
                let focus = self.editor_control_focus(selector.clone(), cx);
                let assign_button = button(selector.clone(), profile.name.clone())
                    .accessibility_label(me_view::spoken_name(&profile.name, me))
                    .gap_1()
                    .children(mark)
                    .track_focus(&focus)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(turn) = turn.clone() {
                            this.name_turn(turn, profile_id.clone(), cx)
                        }
                    }));
                let assign = self.eligibility_gated(
                    selector,
                    assign_button,
                    self.speaker_choice_blocker().or(eligibility),
                    cx,
                );
                people = people.child(self.autoscroll_editor_control(
                    format!("assign-{}-{}", id, profile.id),
                    focus,
                    assign,
                ));
            }
            if !self.inline_person_open()
                && !matches!(self.person_form, Some(speaker_view::PersonForm::Rename(_)))
            {
                let target = (detail.recording.id.clone(), id.clone());
                let label = if self.person_form.is_some() {
                    "Continue adding person"
                } else {
                    "Add person"
                };
                people = people.child(
                    quiet("inline-add-person", label)
                        .debug_selector(|| "inline-add-person".into())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if this.person_form.is_none() {
                                this.edit_person(speaker_view::PersonForm::Add, window, cx);
                            } else if matches!(
                                this.person_form,
                                Some(speaker_view::PersonForm::Add)
                            ) {
                                this.person_name.focus_handle(cx).focus(window, cx);
                            } else {
                                return;
                            }
                            this.inline_person_segment = Some(target.clone());
                            this.reset_reader_rows(false);
                            cx.notify();
                        })),
                );
            }
        }
        let disclosure = if segments {
            "Choosing a name teaches Jesinia that voice."
        } else {
            naming::DISCLOSURE
        };
        let undo_id = id.clone();
        let editor_selector = format!("segment-editor-{id}");
        let mut editor = div()
            .debug_selector(move || editor_selector)
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3();
        editor = if segments {
            editor.gap_1()
        } else {
            editor
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(rgb(BORDER))
                .bg(rgb(PANEL))
        };
        if segments {
            editor = editor
                .when_some(notice, |column, notice| column.child(notice))
                .child(tools.child(people))
                .child(
                    caption(disclosure)
                        .whitespace_normal()
                        .debug_selector(|| "naming-disclosure".into()),
                );
            if let Some(index) = index {
                editor = editor.children(self.queue_decision_note(detail, &id, index, cx));
            }
        } else {
            editor = editor
                .child(tools)
                .child(
                    caption(disclosure)
                        .whitespace_normal()
                        .debug_selector(|| "naming-disclosure".into()),
                )
                .when_some(notice, |column, notice| column.child(notice))
                .child(people);
        }
        if self.inline_person_open() && !pending_group_review {
            editor = editor
                .child(self.person_form_view(&speaker_view::PersonForm::Add, cx))
                .child(
                    caption("After creating the person, choose their name to teach this voice.")
                        .whitespace_normal(),
                );
        }
        if let Some(index) = index {
            if let Some(attribution) =
                detail.row_attributions[index].map(|i| &detail.attributions[i])
            {
                let uncertain = segment.evidence["uncertain_speech"] == true;
                let reason_notice = detail.speaker_notice(index);
                let timing_overlap =
                    self.show_timing_details && attribution.overlapping_source_audio;
                let mut evidence = div().flex().flex_wrap().gap_2();
                // An unresolved row's notice already says voices may overlap.
                if attribution.overlapping_speech && reason_notice.is_none() {
                    evidence = evidence.child(pill("Possible overlapping voices", WARNING));
                }
                if attribution.possible_cross_source_duplicate {
                    evidence = evidence.child(pill("Possible duplicate across sources", WARNING));
                }
                if uncertain {
                    evidence = evidence.child(pill("Uncertain speech", WARNING));
                }
                if let Some(reason_notice) = reason_notice {
                    evidence = evidence.child(
                        caption(reason_notice)
                            .w_full()
                            .min_w_0()
                            .debug_selector(move || format!("speaker-explanation-{index}")),
                    );
                }
                if timing_overlap {
                    evidence = evidence.child(caption("Timing overlaps another audio source"));
                }
                if attribution.overlapping_speech
                    || attribution.possible_cross_source_duplicate
                    || uncertain
                    || reason_notice.is_some()
                    || timing_overlap
                {
                    editor = editor.child(evidence);
                }
            }
            if disclosed && !details.is_empty() {
                editor = editor.child(
                    div()
                        .debug_selector(move || format!("speaker-evidence-{index}"))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(details.into_iter().map(caption)),
                );
            }
            if self.show_timing_details {
                let estimated = detail.row_word_indices[index]
                    .iter()
                    .map(|i| &detail.word_attributions[*i])
                    .map(|w| {
                        format!(
                            "{} [{} · {}]",
                            w.word.text,
                            time_label(w.word.start_ms),
                            if w.attribution.state == "anonymous_model_attribution" {
                                w.attribution
                                    .anonymous_speakers
                                    .iter()
                                    .map(|s| {
                                        detail
                                            .anonymous_speaker_label(segment.track_id.as_deref(), s)
                                    })
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            } else {
                                "Unknown".into()
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                if !estimated.is_empty() {
                    editor = editor.child(
                        caption(estimated)
                            .min_w_0()
                            .whitespace_normal()
                            .debug_selector(move || format!("segment-word-timing-{index}")),
                    );
                }
            }
        }
        let input_focus = self.edit_text.focus_handle(cx);
        self.editor_focus
            .borrow_mut()
            .entry("transcript-input-context".into())
            .or_insert_with(|| input_focus.clone());
        let save_selector = format!("save-text-{id}");
        let save_focus = self.editor_control_focus(save_selector.clone(), cx);
        let save_button = primary(save_selector.clone(), "Save text")
            .track_focus(&save_focus)
            .on_click(cx.listener(|this, _, _, cx| this.save_segment_text(cx)));
        let undo_selector = format!("undo-{id}");
        let undo_focus = self.editor_control_focus(undo_selector.clone(), cx);
        let undo_button = quiet(undo_selector.clone(), "Undo latest correction")
            .track_focus(&undo_focus)
            .on_click(cx.listener(move |this, _, _, cx| this.undo_segment(undo_id.clone(), cx)));
        editor
            .child(
                self.autoscroll_editor_control(
                    "transcript-input-context".into(),
                    input_focus,
                    div()
                        .id("transcript-input-context")
                        .debug_selector(|| "transcript-input-context".into())
                        .key_context("TranscriptEditor")
                        .p_3()
                        .rounded_md()
                        .bg(rgb(SIDEBAR))
                        .border_1()
                        .border_color(rgb(BORDER))
                        .child(Textarea::new(&self.edit_text)),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(self.autoscroll_editor_control(
                        save_selector.clone(),
                        save_focus,
                        gated(save_selector, save_button, self.busy_blocker()),
                    ))
                    .child(
                        self.autoscroll_editor_control(
                            undo_selector.clone(),
                            undo_focus,
                            gated(
                                undo_selector,
                                undo_button,
                                (!correction.can_undo)
                                    .then_some(Blocker::NothingToUndo)
                                    .or_else(|| self.busy_blocker()),
                            ),
                        ),
                    )
                    .child(caption("⌘↵ to save text")),
            )
    }
    fn audio_view(&self, detail: &reader::Document, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut view = div()
            .p_5()
            .max_w(px(TASK_WIDTH))
            .flex()
            .flex_col()
            .gap_3()
            .child(settings_group(
                "Audio sources",
                "Select a source to listen to it, transcribe it or identify speakers.",
                div(),
            ));
        if !detail.capture_warnings.is_empty() {
            view = view.child(
                settings_panel()
                    .child(label("Capture coverage"))
                    .children(detail.capture_warnings.iter().cloned().map(supporting)),
            );
        }
        let source_count = detail
            .tracks
            .iter()
            .filter(|track| track.kind != TrackKind::Playback)
            .count();
        if source_count > 1
            && detail.recording.metadata["meeting_finalization"]["status"] != "completed"
            && detail
                .tracks
                .iter()
                .filter(|track| track.kind != TrackKind::Playback)
                .all(|track| track.available)
        {
            view =
                view.child(self.transcription_action(detail, None, "Transcribe all sources", cx));
        }
        for run in self
            .pending_jobs
            .iter()
            .filter(|r| r.recording_id == detail.recording.id)
        {
            view = view.child(self.processing_job(run, cx));
        }
        let mut sources = div().flex().flex_wrap().gap_2();
        for track in &detail.tracks {
            let id = track.id.clone();
            let selected = self.selected_track.as_deref() == Some(id.as_str());
            let source_name = audio_source_name(&detail.recording, track).to_owned();
            let selector = format!("source-card-{id}");
            let card = button(format!("source-{id}"), "")
                .accessibility_label(format!("Select {source_name}"))
                .aria_selected(selected)
                .w_full()
                .min_w_0()
                .items_start()
                .justify_start()
                .p_3()
                .gap_3()
                .when(selected, |b| b.bg(rgb(SELECTED)).border_color(rgb(ACCENT)))
                .child(
                    icon(if track.kind == TrackKind::Microphone {
                        "mic"
                    } else {
                        "wave"
                    })
                    .text_color(rgb(ACCENT)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(track_name(&track.kind))
                        .when_some(
                            jesinia_presentation::capture_health::recorded_microphone_name(
                                &detail.recording,
                                track,
                            ),
                            |labels, name| labels.child(caption(name.to_owned()).overflow_hidden()),
                        )
                        .child(caption(audio_source_details(track)))
                        .when(!track.available, |labels| {
                            labels.child(div().self_start().child(pill(
                                if track.intentional_removal_plan_id().is_some() {
                                    "Audio removed"
                                } else {
                                    "Source missing"
                                },
                                WARNING,
                            )))
                        }),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.selected_track.as_ref() != Some(&id) {
                        this.reset_playback_position(window, cx);
                        this.source_label.close();
                        this.source_label_history.close();
                        this.close_voice_samples(cx);
                    }
                    this.selected_track = Some(id.clone());
                    this.cluster_review = None;
                    this.selected_clusters.clear();
                    cx.notify();
                }));
            sources = sources.child(
                div()
                    .debug_selector(move || selector.clone())
                    .w(px(232.))
                    .max_w_full()
                    .min_w_0()
                    .flex_grow_1()
                    .flex()
                    .child(card),
            );
        }
        view = view.child(sources);
        if let Some(track) = self
            .selected_track
            .as_ref()
            .and_then(|id| detail.tracks.iter().find(|t| &t.id == id))
        {
            let mut actions = div().flex().flex_wrap().items_center().gap_2();
            if track.available {
                actions = actions
                    .child(self.transcription_action(
                        detail,
                        Some(track),
                        if source_count > 1 {
                            "Transcribe this source"
                        } else {
                            "Transcribe"
                        },
                        cx,
                    ))
                    .child(
                        div().debug_selector(|| "show-clip".into()).child(
                            quiet("show-clip", "Play a clip…")
                                .accessibility_label(if self.show_clip {
                                    "Hide clip controls"
                                } else {
                                    "Play a clip…"
                                })
                                .child(div().w(px(10.)).child(if self.show_clip {
                                    "▾"
                                } else {
                                    "▸"
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_clip = !this.show_clip;
                                    cx.notify();
                                })),
                        ),
                    );
            }
            actions =
                actions
                    .child(
                        div().debug_selector(|| "audio-locations".into()).child(
                            quiet("audio-locations", "File details & moved audio")
                                .accessibility_label(if self.show_location_tools {
                                    "Hide file details"
                                } else {
                                    "File details & moved audio"
                                })
                                .child(div().w(px(10.)).child(if self.show_location_tools {
                                    "▾"
                                } else {
                                    "▸"
                                }))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_location_tools = !this.show_location_tools;
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(gated(
                        "diarize-source",
                        button("diarize-source", "Detect speakers")
                            .on_click(cx.listener(|this, _, _, cx| this.process(true, false, cx))),
                        Self::source_blocker(track).or_else(|| self.busy_blocker()),
                    ))
                    .child(quiet("review-source-clusters", "Review clusters").on_click(
                        cx.listener(|this, _, _, cx| {
                            this.speaker_mode = SpeakerMode::Clusters;
                            this.navigate(Area::Speakers, cx);
                            this.inspect_clusters(cx);
                        }),
                    ));
            if track.kind != TrackKind::Playback {
                let labeling = self
                    .source_label
                    .is_open_for(&detail.recording.id, &track.id);
                let source = track.id.clone();
                let has_turns = detail
                    .segments
                    .iter()
                    .any(|segment| segment.track_id.as_ref() == Some(&track.id));
                actions = actions.child(
                    gated(
                        "label-source",
                        button(
                            "label-source",
                            if labeling {
                                "Close source label"
                            } else {
                                "Label this source…"
                            },
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.toggle_source_label(source.clone(), window, cx)
                            },
                        )),
                        (!has_turns).then_some(Blocker::NoTranscript),
                    )
                    .self_start(),
                );
                if detail.corrections.iter().any(|c| c.batch.is_some()) {
                    let source = track.id.clone();
                    let showing = self.source_label_history.open.is_some();
                    actions = actions.child(
                        div().flex().flex_wrap().child(
                            div()
                                .debug_selector(|| "label-history-toggle".into())
                                .child(
                                    button(
                                        "label-history-toggle",
                                        if showing {
                                            "Hide saved source labels"
                                        } else {
                                            "Saved source labels · Undo…"
                                        },
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.toggle_source_label_history(source.clone(), cx)
                                        },
                                    )),
                                ),
                        ),
                    );
                }
            }
            view = view
                .child(caption(format!("Selected source: {}", track_name(&track.kind))))
                .when(track.available, |view| view.child(self.source_playback_bar(track, cx)))
                .child(actions)
                .child(caption("Processing creates a new result. Existing audio, title, and corrections are retained."));
            if track.kind != TrackKind::Playback {
                view = view.children(self.source_label_panel(detail, cx));
                view = view.children(self.source_label_history_panel(detail, cx));
            }
            if self.show_clip && track.available {
                view = view.child(
                    div()
                        .mt_3()
                        .p_4()
                        .rounded_lg()
                        .bg(rgb(PANEL))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Play a clip"))
                        .child(caption(
                            "From the start of this source: m:ss or h:mm:ss, such as 1:05.25. Leave the end blank to play up to 30 seconds.",
                        ))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(div().flex().items_center().gap_2()
                                    .child(caption("Start"))
                                    .child(field(&self.clip_start).w(px(110.))))
                                .child(div().flex().items_center().gap_2()
                                    .child(caption("End"))
                                    .child(field(&self.clip_end).w(px(110.))))
                                .child(
                                    div().debug_selector(|| "play-interval".into()).child(
                                        button("play-interval", "Play clip").on_click(
                                            cx.listener(|this, _, _, cx| this.play_clip(cx)),
                                        ),
                                    ),
                                ),
                        ),
                );
            }
            if self.show_location_tools {
                view=view.child(div().p_4().bg(rgb(PANEL)).rounded_lg().flex().flex_col().gap_2()
                    .child(caption(track.path.clone()))
                    .child(caption(track.sample_rate.map_or_else(|| "Sample rate unknown".into(), |rate| format!("{rate} Hz"))))
                    .when(track.meeting_offset_ms().is_some(), |panel| panel.child(caption("Aligned to recording")))
                    .child(button("fingerprint-audio","Save content fingerprint").self_start().on_click(cx.listener(|this,_,_,cx|this.fingerprint_audio(cx))))
                    .child(caption("A moved file must be byte-identical. Relinking updates this library only."))
                    .child(field(&self.relink_path))
                    .child(div().flex().flex_wrap().gap_2().child(button("check-replacement","Check replacement").on_click(cx.listener(|this,_,_,cx|this.relink_audio(true,cx))))
                        .child(button("relink-audio","Relink audio").on_click(cx.listener(|this,_,_,cx|this.relink_audio(false,cx))))));
            }
            view=view.child(div().mt_3().p_4().rounded_lg().border_1().border_color(rgb(BORDER)).flex().flex_col().gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Experimental word timing"))
                .child(caption("Whisper and Parakeet can retain estimated word times for speaker review. These estimates are not verified alignments."))
                .child(gated("transcribe-estimated-words",button("transcribe-estimated-words","Transcribe with word estimates").on_click(cx.listener(|this,_,_,cx|this.process(false,true,cx))),Self::source_blocker(track).or_else(||self.busy_blocker())).self_start()));
        }
        div()
            .id("recording-audio")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .child(view)
    }
    fn processing_view(&self, detail: &reader::Document, cx: &mut Context<Self>) -> Stateful<Div> {
        let mut view = div().p_5().max_w(px(TASK_WIDTH)).flex().flex_col().gap_3();
        if let Some(raw) = detail
            .recording
            .metadata
            .get("meeting_finalization")
            .filter(|v| !v.is_null())
        {
            match serde_json::from_value::<jesinia_application::meeting::MeetingFinalization>(raw.clone()) {
                Ok(plan) => view = view.child(self.meeting_card(&detail.recording, &plan, false, cx)),
                Err(_) => view = view.child(caption("The saved transcription status couldn’t be read. Your audio is still in Audio & sources.").text_color(rgb(WARNING))),
            }
        }
        for run in self
            .pending_jobs
            .iter()
            .filter(|r| r.recording_id == detail.recording.id)
        {
            view = view.child(self.processing_job(run, cx));
        }
        view = view.child(self.analysis_panel(detail, cx));
        view = view.child(section_heading("Processing history"));
        view = view.children(self.retained_review_button(
            jesinia_application::transcripts::RetainedCorrectionScope::OutsideCurrent,
            "review-processing-edits",
            cx,
        ));
        if detail.runs.is_empty() {
            view = view.child(caption(
                "No processing runs yet. Imported transcript evidence remains available.",
            ));
        }
        for run in detail.runs.iter().rev().take(if self.show_run_history {
            usize::MAX
        } else {
            10
        }) {
            let id = run.id.clone();
            let color = match run.status.as_str() {
                "completed" => SUCCESS,
                "failed" => DANGER,
                _ => WARNING,
            };
            view = view.child(
                div()
                    .py_3()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(label(model_name(&run.model).to_owned()).flex_1())
                            .child(status_tag(display::label(&run.status), color)),
                    )
                    .child(caption(format!(
                        "{} · {}{}",
                        display::when(&run.started_at),
                        display::label(&run.kind),
                        if run.configuration["human_edit"].is_object() {
                            " · Manual cluster edit"
                        } else {
                            ""
                        }
                    )))
                    .when(self.show_status_details, |row| row.child(caption(format!("Run {}", run.id))))
                    .when(run.result["metrics"]["resume"]["status"] == "reused", |row| {
                        let resume=&run.result["metrics"]["resume"];
                        row.child(caption(format!("Continued from {} saved sections · {} already transcribed · {} new sections",resume["reused_chunks"].as_u64().unwrap_or(0),time_label(resume["reused_audio_ms"].as_i64()),run.result["metrics"]["inference_chunks"].as_u64().unwrap_or(0))))
                    })
                    .when(run.result["metrics"]["resume"]["status"] == "restart_required", |row| {
                        row.child(caption(format!("Transcription restarted. {}",if self.show_status_details {run.result["metrics"]["resume"]["reason"].as_str().unwrap_or_default()} else {"The previous progress was incompatible with this recording."})))
                    })
                    .when_some(run.error.clone(), |row, error| {
                        row.child(
                            div()
                                .text_color(rgb(if run.status == "interrupted" {
                                    WARNING
                                } else {
                                    DANGER
                                }))
                                .child(if self.show_status_details {error} else {display::problem(&error)}),
                        )
                    })
                    .when(
                        ["failed", "interrupted"].contains(&run.status.as_str())
                            && run.configuration["request"].is_object()
                            && !run.configuration["meeting_finalization_id"].as_str().is_some_and(|id| Some(id) == detail.recording.metadata["meeting_finalization"]["id"].as_str()),
                        |row| {
                            let transcription = run.kind == "transcription";
                            let recording_id = run.recording_id.clone();
                            row.child(gated(
                                format!("retry-{}", run.id),
                                button(format!("retry-{}", run.id), "Retry with saved audio")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        let service = this.processing.clone();
                                        let library = this.library.clone();
                                        let id = id.clone();
                                        let recording_id = recording_id.clone();
                                        this.processing_task(
                                            recording_id.clone(),
                                            "Retrying retained audio",
                                            None,
                                            async move {
                                                let result = service.retry(&id).await;
                                                if transcription {
                                                    return Ok(Update::SourceProcessingSettled(recording_id,
                                                        result.map(|_| ()).map_err(Into::into)));
                                                }
                                                let run = result?;
                                                Ok(Update::detail(
                                                    library.show(&run.recording_id).await?,
                                                ))
                                            },
                                            cx,
                                        );
                                    })),self.busy_blocker(),).self_start())
                        },
                    ),
            );
        }
        if detail.runs.len() > 10 {
            view = view.child(
                quiet(
                    "all-processing-runs",
                    if self.show_run_history {
                        "Show recent runs"
                    } else {
                        "Show all runs"
                    },
                )
                .self_start()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_run_history = !this.show_run_history;
                    cx.notify();
                })),
            );
        }
        div()
            .id("recording-processing")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .child(view)
    }
}
