//! Settings and reader views for versioned AI transcript cleanup.
use super::*;
use jesinia_application::transcripts::{
    CleanupComparison, GenerateCleanupInput, RegenerateCleanupInput, TranscriptCleanupConsent,
    TranscriptCleanupError, TranscriptCleanupService,
};
use jesinia_domain::meeting_assistance::MeetingRoute;
use jesinia_domain::transcript_cleanup::CleanupVersion;
use std::collections::HashMap;

pub(super) struct View {
    service: Arc<TranscriptCleanupService>,
    consent: TranscriptCleanupConsent,
    consent_busy: bool,
    consent_error: Option<String>,
    recording_id: Option<String>,
    versions: Vec<CleanupVersion>,
    selected: Option<String>,
    comparison: Option<CleanupComparison>,
    loading: bool,
    generating: Option<String>,
    regenerating: Option<String>,
    error: Option<String>,
    generation: u64,
}

pub(super) enum Change {
    Saved(Result<TranscriptCleanupConsent, String>),
    ConsentLoaded(Result<TranscriptCleanupConsent, String>),
    Loaded {
        recording_id: String,
        generation: u64,
        selected: Option<String>,
        result: Result<(Vec<CleanupVersion>, Option<CleanupComparison>), String>,
    },
    Generated {
        recording_id: String,
        result: Result<(String, Vec<CleanupVersion>, Option<CleanupComparison>), String>,
    },
    Compared {
        recording_id: String,
        version_id: String,
        result: Result<CleanupComparison, String>,
    },
}

impl View {
    pub(super) fn new(
        service: Arc<TranscriptCleanupService>,
        consent: TranscriptCleanupConsent,
    ) -> Self {
        Self {
            service,
            consent,
            consent_busy: false,
            consent_error: None,
            recording_id: None,
            versions: vec![],
            selected: None,
            comparison: None,
            loading: false,
            generating: None,
            regenerating: None,
            error: None,
            generation: 0,
        }
    }

    pub(super) fn change_recording(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.recording_id = None;
        self.versions.clear();
        self.selected = None;
        self.comparison = None;
        self.loading = false;
        self.error = None;
    }

    pub(super) fn selected_for(&self, recording_id: &str) -> Option<String> {
        if self.recording_id.as_deref() == Some(recording_id) {
            self.selected.clone()
        } else {
            None
        }
    }
}

fn friendly_cleanup_error(error: TranscriptCleanupError) -> String {
    let message = error.to_string();
    display::capability_detail(&message).to_owned()
}

fn cleanup_route_label(route: &MeetingRoute) -> String {
    format!("{} · {}", route.provider, route.model_label())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConsentState {
    Off,
    Ready,
    NeedsReview,
}

fn consent_state(
    consent: &TranscriptCleanupConsent,
    selected_route: Option<&MeetingRoute>,
) -> ConsentState {
    if !consent.authorized {
        ConsentState::Off
    } else if selected_route.is_some() && consent.route.as_ref() == selected_route {
        ConsentState::Ready
    } else {
        ConsentState::NeedsReview
    }
}

struct ComparisonRow {
    segment_id: String,
    speaker_label: String,
    start_ms: Option<i64>,
    original: Option<String>,
    current: Option<String>,
    cleaned: String,
    manual_changed: bool,
    cleanup_changed: bool,
    removed: bool,
}

fn comparison_rows(version: &CleanupVersion, detail: &reader::Document) -> Vec<ComparisonRow> {
    let indexes: HashMap<&str, usize> = detail
        .segments
        .iter()
        .enumerate()
        .map(|(index, segment)| (segment.id.as_str(), index))
        .collect();
    version
        .rows
        .iter()
        .map(|row| {
            let index = indexes.get(row.segment_id.as_str()).copied();
            let original = index.map(|index| detail.segments[index].text.clone());
            let current = index.map(|index| detail.text(index).to_owned());
            let manual_changed = matches!((&original, &current), (Some(original), Some(current)) if original != current);
            ComparisonRow {
                segment_id: row.segment_id.clone(),
                speaker_label: row.speaker_label.clone(),
                start_ms: row.start_ms,
                original,
                current,
                cleaned: row.cleaned_text.clone(),
                manual_changed,
                cleanup_changed: row.changed(),
                removed: row.removed(),
            }
        })
        .collect()
}

impl Workbench {
    pub(super) fn receive_cleanup(&mut self, change: Change, cx: &mut Context<Self>) {
        let state = &mut self.transcript_cleanup;
        match change {
            Change::Saved(result) | Change::ConsentLoaded(result) => {
                state.consent_busy = false;
                match result {
                    Ok(consent) => {
                        state.consent = consent;
                        state.consent_error = None;
                    }
                    Err(error) => state.consent_error = Some(error),
                }
            }
            Change::Loaded {
                recording_id,
                generation,
                selected,
                result,
            } => {
                if state.recording_id.as_deref() != Some(recording_id.as_str())
                    || state.generation != generation
                {
                    return;
                }
                state.loading = false;
                match result {
                    Ok((versions, comparison)) => {
                        state.versions = versions;
                        state.selected = selected;
                        state.comparison = comparison;
                        state.error = None;
                    }
                    Err(error) => state.error = Some(error),
                }
            }
            Change::Generated {
                recording_id,
                result,
            } => {
                state.generating = None;
                state.regenerating = None;
                if state.recording_id.as_deref() != Some(recording_id.as_str()) {
                    return;
                }
                match result {
                    Ok((selected, versions, comparison)) => {
                        state.selected = Some(selected);
                        state.versions = versions;
                        state.comparison = comparison;
                        state.error = None;
                    }
                    Err(error) => state.error = Some(error),
                }
            }
            Change::Compared {
                recording_id,
                version_id,
                result,
            } => {
                if state.recording_id.as_deref() != Some(recording_id.as_str())
                    || state.selected.as_deref() != Some(version_id.as_str())
                {
                    return;
                }
                match result {
                    Ok(comparison) => state.comparison = Some(comparison),
                    Err(error) => state.error = Some(error),
                }
            }
        }
        cx.notify();
    }

    pub(super) fn refresh_transcript_cleanup(
        &mut self,
        recording_id: String,
        prefer_selected: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let service = self.transcript_cleanup.service.clone();
        let state = &mut self.transcript_cleanup;
        if state.recording_id.as_deref() != Some(recording_id.as_str()) {
            state.recording_id = Some(recording_id.clone());
            state.versions.clear();
            state.selected = None;
            state.comparison = None;
            state.error = None;
        }
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        state.loading = true;
        state.error = None;
        self.quiet_task(
            async move {
                let loaded = async {
                    let versions = service
                        .versions(&recording_id)
                        .await
                        .map_err(friendly_cleanup_error)?;
                    let selected = prefer_selected
                        .filter(|id| versions.iter().any(|version| &version.id == id))
                        .or_else(|| versions.first().map(|version| version.id.clone()));
                    let comparison = match &selected {
                        Some(id) => Some(
                            service
                                .compare(&recording_id, id)
                                .await
                                .map_err(friendly_cleanup_error)?,
                        ),
                        None => None,
                    };
                    Ok::<_, String>((selected, (versions, comparison)))
                }
                .await;
                let (selected, result) = match loaded {
                    Ok((selected, data)) => (selected, Ok(data)),
                    Err(error) => (None, Err(error)),
                };
                Ok(Update::Cleanup(Box::new(Change::Loaded {
                    recording_id,
                    generation,
                    selected,
                    result,
                })))
            },
            cx,
        );
    }

    fn select_cleanup_version(
        &mut self,
        recording_id: String,
        version_id: String,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.transcript_cleanup;
        if state.selected.as_deref() == Some(version_id.as_str()) {
            return;
        }
        state.selected = Some(version_id.clone());
        state.comparison = None;
        state.error = None;
        let service = state.service.clone();
        self.quiet_task(
            async move {
                let result = service
                    .compare(&recording_id, &version_id)
                    .await
                    .map_err(friendly_cleanup_error);
                Ok(Update::Cleanup(Box::new(Change::Compared {
                    recording_id,
                    version_id,
                    result,
                })))
            },
            cx,
        );
    }

    fn start_cleanup(&mut self, regenerate_from: Option<String>, cx: &mut Context<Self>) {
        let Some(recording_id) = self
            .detail
            .as_ref()
            .map(|detail| detail.recording.id.clone())
        else {
            return;
        };
        let state = &mut self.transcript_cleanup;
        if state.generating.is_some() || state.regenerating.is_some() {
            return;
        }
        state.error = None;
        if regenerate_from.is_some() {
            state.regenerating = regenerate_from.clone();
        } else {
            state.generating = Some(recording_id.clone());
        }
        let service = state.service.clone();
        let label = if regenerate_from.is_some() {
            "Regenerating cleaned transcript"
        } else {
            "Cleaning transcript"
        };
        self.task(
            label,
            async move {
                let result = async {
                    let source = service
                        .source(&recording_id)
                        .await
                        .map_err(friendly_cleanup_error)?;
                    let version = if let Some(previous) = &regenerate_from {
                        service
                            .regenerate(RegenerateCleanupInput {
                                recording_id: recording_id.clone(),
                                previous_version_id: previous.clone(),
                                expected_revision: source.revision,
                                expected_fingerprint: source.fingerprint,
                            })
                            .await
                    } else {
                        service
                            .generate(GenerateCleanupInput {
                                recording_id: recording_id.clone(),
                                expected_revision: source.revision,
                                expected_fingerprint: source.fingerprint,
                                regenerated_from: None,
                            })
                            .await
                    }
                    .map_err(friendly_cleanup_error)?;
                    let versions = service
                        .versions(&recording_id)
                        .await
                        .map_err(friendly_cleanup_error)?;
                    let comparison = service
                        .compare(&recording_id, &version.id)
                        .await
                        .map_err(friendly_cleanup_error)?;
                    Ok((version.id, versions, Some(comparison)))
                }
                .await;
                Ok(Update::Cleanup(Box::new(Change::Generated {
                    recording_id,
                    result,
                })))
            },
            cx,
        );
    }

    fn refresh_cleanup_consent(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.transcript_cleanup;
        if state.consent_busy {
            return;
        }
        state.consent_busy = true;
        state.consent_error = None;
        let service = state.service.clone();
        self.quiet_task(
            async move {
                let result = service.consent().await.map_err(friendly_cleanup_error);
                Ok(Update::Cleanup(Box::new(Change::ConsentLoaded(result))))
            },
            cx,
        );
    }

    fn save_cleanup_consent(&mut self, authorized: bool, cx: &mut Context<Self>) {
        let selected = self.assistance.rewrite_route();
        if authorized && selected.is_none() {
            return;
        }
        let state = &mut self.transcript_cleanup;
        if state.consent_busy {
            return;
        }
        state.consent_busy = true;
        state.consent_error = None;
        let consent = TranscriptCleanupConsent {
            revision: state.consent.revision,
            authorized,
            route: if authorized { selected } else { None },
        };
        let service = state.service.clone();
        self.task(
            "Saving transcript cleanup settings",
            async move {
                let result = service
                    .save_consent(consent)
                    .await
                    .map_err(friendly_cleanup_error);
                Ok(Update::Cleanup(Box::new(Change::Saved(result))))
            },
            cx,
        );
    }

    pub(super) fn transcript_cleanup_settings(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.transcript_cleanup;
        let selected = self.assistance.rewrite_route();
        let selected_label = selected.as_ref().map(cleanup_route_label);
        let saved_label = state.consent.route.as_ref().map(cleanup_route_label);
        let status = consent_state(&state.consent, selected.as_ref());
        let (tag, color, description) = match status {
            ConsentState::Off => (
                "Off",
                MUTED,
                "Nothing is cleaned until you allow it and choose Clean transcript in a recording. Cleanup never runs automatically.".to_owned(),
            ),
            ConsentState::Ready => (
                "On",
                ACCENT,
                format!(
                    "When on, Clean transcript can send the current corrected text and speaker labels to {}. Audio stays on this Mac. Original words, manual edits, speakers and timing stay unchanged.",
                    selected_label.as_deref().unwrap_or("the selected provider")
                ),
            ),
            ConsentState::NeedsReview => (
                "Needs review",
                WARNING,
                match (&saved_label, &selected_label) {
                    (Some(saved), Some(current)) => format!(
                        "Cleanup was allowed for {saved}. The selected provider is now {current}. Review and allow cleanup again before using it."
                    ),
                    (Some(saved), None) => format!(
                        "Cleanup was allowed for {saved}. Choose and save a meeting provider above before using it."
                    ),
                    _ => "Review the selected provider before using cleanup.".into(),
                },
            ),
        };
        let busy = state.consent_busy;
        let actions = match status {
            ConsentState::Off => div().flex().flex_wrap().gap_2().child(
                primary("allow-transcript-cleanup", "Allow transcript cleanup")
                    .disabled(busy || selected.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.save_cleanup_consent(true, cx))),
            ),
            ConsentState::Ready => div().flex().flex_wrap().gap_2().child(
                button("disable-transcript-cleanup", "Turn off cleanup")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.save_cleanup_consent(false, cx))),
            ),
            ConsentState::NeedsReview => div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(
                    primary("update-transcript-cleanup", "Allow with selected provider")
                        .disabled(busy || selected.is_none())
                        .on_click(
                            cx.listener(|this, _, _, cx| this.save_cleanup_consent(true, cx)),
                        ),
                )
                .child(
                    button("disable-transcript-cleanup", "Turn off cleanup")
                        .disabled(busy)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.save_cleanup_consent(false, cx)),
                        ),
                ),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_header(
                "Transcript cleanup",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(status_tag(tag, color))
                    .child(
                        quiet("refresh-transcript-cleanup", "Refresh").on_click(cx.listener(
                            |this, _, _, cx| this.refresh_cleanup_consent(cx),
                        )),
                    ),
            ))
            .child(supporting(description))
            .child(group([setting_row(
                "Provider and model",
                Some("Uses the same saved destination as Meeting titles & notes. Changing it requires a new cleanup opt-in.".into()),
                if let Some(route_label) = selected_label {
                    div().child(label(route_label)).into_any_element()
                } else {
                    caption("Not chosen. Save a provider above first.").into_any_element()
                },
                stacked(self.group_width),
            )]))
            .when_some(state.consent_error.clone(), |view, error| {
                view.child(inline_error("Couldn’t update cleanup settings", error))
            })
            .child(actions)
            .child(supporting(
                "You choose when to clean a transcript. A cleanup version is separate from the original transcript and your manual edits.",
            ))
    }

    pub(super) fn transcript_cleanup_view(
        &self,
        detail: &reader::Document,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let state = &self.transcript_cleanup;
        let recording_id = detail.recording.id.clone();
        let selected_route = self.assistance.rewrite_route();
        let allowed = consent_state(&state.consent, selected_route.as_ref()) == ConsentState::Ready;
        let busy = state.generating.is_some() || state.regenerating.is_some();
        let generating_here = state.generating.as_deref() == Some(recording_id.as_str());
        let selected_version = state
            .selected
            .as_ref()
            .and_then(|id| state.versions.iter().find(|version| &version.id == id))
            .or_else(|| state.versions.first());
        let comparison = selected_version.and_then(|version| {
            state
                .comparison
                .as_ref()
                .filter(|comparison| comparison.version.id == version.id)
        });
        let stale = selected_version.is_some_and(|version| {
            version.base_revision != detail.transcript_revision
                || comparison.is_some_and(|comparison| comparison.stale)
        });
        let mut actions = div().flex().flex_wrap().items_center().gap_2();
        actions = actions.child(
            primary(
                "clean-transcript",
                if generating_here {
                    "Cleaning…"
                } else if state.versions.is_empty() {
                    "Clean transcript"
                } else {
                    "Clean transcript again"
                },
            )
            .disabled(!allowed || busy || detail.segments.is_empty())
            .on_click(cx.listener(|this, _, _, cx| this.start_cleanup(None, cx))),
        );
        if let Some(version) = selected_version {
            let previous = version.id.clone();
            let regenerating_here = state.regenerating.as_deref() == Some(previous.as_str());
            actions =
                actions.child(
                    button(
                        "regenerate-cleanup",
                        if regenerating_here {
                            "Regenerating…"
                        } else {
                            "Regenerate selected"
                        },
                    )
                    .disabled(!allowed || busy || detail.segments.is_empty())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start_cleanup(Some(previous.clone()), cx)
                    })),
                );
        }
        let refresh_id = recording_id.clone();
        actions = actions.child(quiet("refresh-cleanups", "Refresh").on_click(cx.listener(
            move |this, _, _, cx| {
                let selected = this.transcript_cleanup.selected.clone();
                this.refresh_transcript_cleanup(refresh_id.clone(), selected, cx);
            },
        )));
        let note = if detail.segments.is_empty() {
            "Transcribe this recording before cleaning it.".to_owned()
        } else if !allowed && state.consent.authorized {
            "The selected provider changed. Review transcript cleanup in Privacy & AI before cleaning this transcript.".into()
        } else if !allowed {
            "Turn on transcript cleanup in Privacy & AI before cleaning this transcript.".into()
        } else if let Some(route) = &selected_route {
            format!(
                "Clean transcript sends only the current corrected text and speaker labels to {} when you choose it. Audio stays on this Mac.",
                cleanup_route_label(route)
            )
        } else {
            "Choose a provider before cleaning this transcript.".into()
        };
        let mut view = div()
            .id("cleanup-transcript")
            .debug_selector(|| "cleanup-reader-body".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(actions)
            .child(caption(note));
        if !allowed {
            view = view.child(quiet("open-cleanup-settings", "Open AI settings").on_click(
                cx.listener(|this, _, _, cx| {
                    this.navigate(Area::Settings(SettingsTab::Privacy), cx);
                }),
            ));
        }
        if state.generating.is_some() && !generating_here {
            view = view.child(caption(
                "Cleaning another recording. Wait for it to finish.",
            ));
        }
        if let Some(error) = state.error.clone() {
            view = view
                .child(inline_error("Cleanup didn’t finish", error))
                .child(caption(
                    "Nothing was replaced. Your original transcript and manual edits are safe.",
                ));
        }
        if state.loading && state.versions.is_empty() {
            view = view.child(caption("Loading cleaned versions…"));
        }
        if state.versions.is_empty() {
            view = view.child(caption(
                "No cleaned versions yet. Clean transcript creates a separate version and leaves your current transcript as it is.",
            ));
        } else {
            let versions = state.versions.iter().enumerate().map(|(index, version)| {
                let selected = state.selected.as_deref() == Some(version.id.as_str());
                let removed = version.removed_count();
                let label = if removed > 0 {
                    format!(
                        "{} · {} · {} changed · {} removed",
                        display::when(&version.created_at),
                        cleanup_route_label(&version.route),
                        version.changed_count(),
                        removed
                    )
                } else {
                    format!(
                        "{} · {} · {} changed",
                        display::when(&version.created_at),
                        cleanup_route_label(&version.route),
                        version.changed_count()
                    )
                };
                let version_id = version.id.clone();
                let recording_id = recording_id.clone();
                choice(("cleanup-version", index), label, selected)
                    .w_full()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_cleanup_version(recording_id.clone(), version_id.clone(), cx);
                    }))
            });
            view = view
                .child(section_heading("Cleaned versions"))
                .child(caption(
                    "Choose a version to compare. Versions are saved separately; your current transcript is never replaced.",
                ))
                .child(div().flex().flex_col().gap_1().children(versions));
        }
        let Some(version) = selected_version else {
            return view;
        };
        view = view
            .child(section_heading("Compare versions"))
            .child(caption(
                "Original is the first saved speech result. Current (your edits) includes your manual corrections. Cleaned is this saved version.",
            ));
        if stale {
            view = view
                .child(status_tag("Based on an older transcript", WARNING))
                .child(caption(
                    "Your manual edits are kept. Regenerate to clean the current text before using this version.",
                ));
        }
        let removed = version.removed_count();
        view = view.child(caption(if removed > 0 {
            format!(
                "{} segments · {} changed · {} removed · speaker and timing copied from your transcript",
                version.rows.len(),
                version.changed_count(),
                removed
            )
        } else {
            format!(
                "{} segments · {} changed · speaker and timing copied from your transcript",
                version.rows.len(),
                version.changed_count()
            )
        }));
        let wide = self.group_width >= px(720.);
        let rows = comparison_rows(version, detail);
        let rows = rows.into_iter().enumerate().map(|(index, row)| {
            let meta = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(label(row.speaker_label.clone()))
                .when_some(
                    row.start_ms.map(|ms| crate::library::time_label(Some(ms))),
                    |meta, time| meta.child(caption(time)),
                )
                .when(row.manual_changed, |meta| {
                    meta.child(pill("Manual edit", ACCENT))
                })
                .when(row.removed, |meta| meta.child(pill("Removed", WARNING)))
                .when(row.cleanup_changed && !row.removed, |meta| {
                    meta.child(pill("Cleaned", ACCENT))
                });
            let block = |title: &'static str, text: String| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .min_w_0()
                    .flex_1()
                    .child(caption(title))
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(21.))
                            .whitespace_normal()
                            .child(text),
                    )
            };
            let original = row
                .original
                .unwrap_or_else(|| "Not in current transcript".into());
            let current = row
                .current
                .unwrap_or_else(|| "Not in current transcript".into());
            let cleaned = if row.removed && row.cleaned.trim().is_empty() {
                "Removed (only filler or repetition)".into()
            } else {
                row.cleaned.clone()
            };
            let compare = if wide {
                div()
                    .flex()
                    .gap_3()
                    .items_start()
                    .child(block("Original", original))
                    .child(block("Current (your edits)", current))
                    .child(block("Cleaned", cleaned))
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(block("Original", original))
                    .child(block("Current (your edits)", current))
                    .child(block("Cleaned", cleaned))
            };
            div()
                .id(format!("cleanup-row-{}", row.segment_id))
                .debug_selector(move || format!("cleanup-row-{index}"))
                .flex()
                .flex_col()
                .gap_2()
                .py_3()
                .when(index > 0, |row| row.border_t_1().border_color(rgb(BORDER)))
                .child(meta)
                .child(compare)
        });
        view.child(div().flex().flex_col().children(rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jesinia_domain::meeting_assistance::MeetingProvider;
    use jesinia_domain::transcript_cleanup::CleanupRowResult;
    use jesinia_domain::{Correction, Recording, TranscriptSegment};
    use serde_json::json;

    fn detail() -> reader::Document {
        reader::Document::new(jesinia_application::RecordingDetail {
            recording: Recording {
                id: "rec".into(),
                source_key: "synthetic:rec".into(),
                source_kind: "meeting".into(),
                source_title: "Fixture".into(),
                title_override: None,
                generated_title: None,
                created_at: "2026-01-01T00:00:00Z".into(),
                duration_ms: Some(1000),
                metadata: json!({}),
            },
            tracks: vec![],
            segments: vec![TranscriptSegment {
                id: "seg-1".into(),
                recording_id: "rec".into(),
                run_id: "import:rec".into(),
                track_id: None,
                ordinal: 0,
                start_ms: Some(0),
                end_ms: Some(900),
                text: "Original words".into(),
                speaker_claim: None,
                evidence: json!({}),
            }],
            runs: vec![],
            corrections: vec![Correction {
                id: "c1".into(),
                segment_id: "seg-1".into(),
                profile_id: None,
                replacement_text: Some("Manually edited words".into()),
                action: "text".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                batch: None,
            }],
            attributions: vec![],
            word_attributions: vec![],
            unmapped_corrected_segments: vec![],
            transcript_revision: 2,
        })
    }

    fn route(provider: MeetingProvider, model: &str) -> MeetingRoute {
        MeetingRoute {
            provider,
            model: model.into(),
        }
    }

    #[::core::prelude::v1::test]
    fn cleanup_consent_tracks_the_selected_provider_without_silent_rebind() {
        let selected = route(MeetingProvider::Claude, "sonnet");
        let other = route(MeetingProvider::Codex, "gpt");
        let consent = |authorized, route| TranscriptCleanupConsent {
            revision: 1,
            authorized,
            route: Some(route),
        };
        assert_eq!(
            consent_state(&consent(false, selected.clone()), Some(&selected)),
            ConsentState::Off
        );
        assert_eq!(
            consent_state(&consent(true, selected.clone()), Some(&selected)),
            ConsentState::Ready
        );
        assert_eq!(
            consent_state(&consent(true, selected.clone()), Some(&other)),
            ConsentState::NeedsReview
        );
        assert_eq!(
            consent_state(&consent(true, selected), None),
            ConsentState::NeedsReview
        );
    }

    #[::core::prelude::v1::test]
    fn comparison_shows_original_manual_current_and_cleaned_without_moving_speaker_or_timing() {
        let detail = detail();
        let version = CleanupVersion {
            id: "v1".into(),
            recording_id: "rec".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            base_revision: 2,
            base_correction_sequence: 1,
            base_fingerprint: "fp".into(),
            route: route(MeetingProvider::Claude, "sonnet"),
            prompt_version: "transcript-cleanup-v1".into(),
            regenerated_from: None,
            rows: vec![CleanupRowResult {
                segment_id: "seg-1".into(),
                start_ms: Some(0),
                end_ms: Some(900),
                speaker_id: "unknown".into(),
                speaker_label: "Unknown speaker".into(),
                base_text: "Manually edited words".into(),
                cleaned_text: "Manually edited words, cleaned.".into(),
            }],
        };
        let rows = comparison_rows(&version, &detail);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].original.as_deref(), Some("Original words"));
        assert_eq!(rows[0].current.as_deref(), Some("Manually edited words"));
        assert_eq!(rows[0].cleaned, "Manually edited words, cleaned.");
        assert!(rows[0].manual_changed);
        assert!(rows[0].cleanup_changed);
        assert!(!rows[0].removed);
        assert_eq!(rows[0].speaker_label, "Unknown speaker");
        assert_eq!(rows[0].start_ms, Some(0));
        // Speaker and timing stay from the saved version even if the current row disappears.
        let mut removed = version.clone();
        removed.rows[0].segment_id = "gone".into();
        let missing = comparison_rows(&removed, &detail);
        assert_eq!(missing[0].speaker_label, "Unknown speaker");
        assert_eq!(missing[0].start_ms, Some(0));
        assert!(missing[0].original.is_none());
        assert!(missing[0].current.is_none());
    }
}
