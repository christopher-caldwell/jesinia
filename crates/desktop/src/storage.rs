use super::*;

mod content;
pub(super) use content::Services as ContentServices;

pub(super) struct ContentStorage {
    scratch: bool,
    view: content::ContentView,
    pub(super) scroll: ScrollHandle,
}

impl ContentStorage {
    pub(super) fn new(services: ContentServices, window: &mut Window, cx: &mut App) -> Self {
        Self {
            scratch: false,
            view: content::ContentView::new(services, window, cx),
            scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn sync_fields(&mut self, window: &mut Window, cx: &mut App) {
        self.view.sync_fields(window, cx);
    }
}
use jesinia_application::storage::{SaveRetentionPolicyInput, StorageArea};
use jesinia_domain::storage::{RetentionPolicy, StorageProtection};
pub(super) fn size_label(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", bytes as f64 / (1024. * 1024. * 1024.))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024. * 1024.))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{bytes} bytes")
    }
}
fn policy_label(p: &RetentionPolicy) -> String {
    p.completed_scratch_after_days
        .map(|d| format!("Processing files from jobs completed at least {d} days ago"))
        .unwrap_or_else(|| "Keep all processing files".into())
}
fn area_label(area: StorageArea) -> &'static str {
    match area {
        StorageArea::Database => "Library database",
        StorageArea::RecordedAudio => "Recordings and media",
        StorageArea::Models => "Local models",
        StorageArea::Processing => "Processing files",
        StorageArea::Playback => "Playback files",
        StorageArea::Recovery => "Recovery files",
        StorageArea::Evaluations => "Evaluation reports",
        StorageArea::Other => "Other files",
    }
}
fn reason_label(reason: StorageProtection) -> &'static str {
    use StorageProtection::*;
    match reason {
        EligibleCompletedScratch => "Completed processing files",
        KeepAll => "Keep-all policy",
        ActiveRun => "Active processing",
        RecoverableRun => "Interrupted or failed processing",
        UnknownRun => "Unknown processing ownership",
        PendingMeeting => "Unfinished meeting transcription",
        SpeakerReference => "Saved speaker examples",
        ManualCorrection => "Manual corrections",
        CompletionTimeUnknown => "Unknown completion time",
        TooRecentOrFuture => "Recent work or clock discrepancy",
        RecordedAudio => "Recording files",
        Database => "Library database",
        Models => "Local model data",
        Recovery => "Recovery evidence",
        Playback => "Playback may be active",
        OtherFiles => "Other files",
        UncertainArtifact => "Unrecognized or partial files",
        LinkedAudio => "Referenced source audio",
        MultipleHardLinks => "Files with multiple links",
    }
}
pub(super) fn cleanup_state_label(
    state: jesinia_application::cleanup::CleanupState,
) -> &'static str {
    use jesinia_application::cleanup::CleanupState::*;
    match state {
        Reviewed => "Ready to stage",
        Applying => "Moving to recovery",
        Staged => "In recovery",
        Restoring => "Restoring",
        Restored => "Restored",
        NeedsAttention => "Needs attention",
    }
}
impl Workbench {
    pub(super) fn preview_storage(
        &mut self,
        policy: Option<RetentionPolicy>,
        cx: &mut Context<Self>,
    ) {
        if self.storage_busy {
            return;
        }
        self.storage_busy = true;
        let service = self.storage.clone();
        let cleanup = self.cleanup.clone();
        self.task(
            "Measuring local storage without changing files",
            async move {
                let result = async {
                    Ok((
                        Arc::new(service.preview(policy).await.map_err(|e| e.to_string())?),
                        cleanup.list().await.map_err(|e| e.to_string())?,
                    ))
                }
                .await;
                Ok(Update::StoragePreview(result))
            },
            cx,
        );
    }
    pub(super) fn enter_storage(&mut self, cx: &mut Context<Self>) {
        self.content_storage.view.close_preview();
        self.content_storage
            .scroll
            .set_offset(point(px(0.), px(0.)));
        if self.content_storage.scratch {
            self.preview_storage(None, cx);
        } else {
            self.load_content_policy(cx);
        }
    }

    pub(super) fn storage_view(&self, cx: &mut Context<Self>) -> Div {
        let scratch = self.content_storage.scratch;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().flex().flex_wrap().gap_2().children(
                [(false, "Audio & transcripts"), (true, "Processing scratch")].map(
                    |(target, label)| {
                        div()
                            .debug_selector(move || {
                                if target {
                                    "storage-scratch"
                                } else {
                                    "storage-content"
                                }
                                .into()
                            })
                            .child(
                                choice(
                                    ("storage-scope", usize::from(target)),
                                    label,
                                    target == scratch,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if this.content_storage.scratch != target {
                                            this.content_storage.scratch = target;
                                            this.advance_navigation();
                                            this.enter_storage(cx);
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                    },
                ),
            ))
            .child(if scratch {
                self.scratch_storage_view(cx)
            } else {
                self.content_view(cx)
            })
    }

    fn scratch_storage_view(&self, cx: &mut Context<Self>) -> Div {
        let stack = stacked(self.group_width);
        let blocked = self.storage_busy.then_some(Blocker::StorageBusy);
        let mut controls = vec![setting_row(
            "Usage",
            Some(if self.storage_busy {
                "Working…".into()
            } else {
                "Measuring does not change any files.".into()
            }),
            gated(
                "refresh-storage",
                button("refresh-storage", "Refresh storage usage")
                    .on_click(cx.listener(|this, _, _, cx| this.preview_storage(None, cx))),
                blocked,
            ),
            stack,
        )];
        if let Some(policy) = &self.storage_policy {
            controls.push(setting_row(
                "Saved policy",
                None,
                supporting(policy_label(&policy.policy)),
                stack,
            ));
        }
        controls.push(setting_row(
            "Keep everything",
            None,
            gated(
                "preview-keep-all",
                button("preview-keep-all", "Preview keep all").on_click(cx.listener(
                    |this, _, _, cx| this.preview_storage(Some(RetentionPolicy::default()), cx),
                )),
                blocked,
            ),
            stack,
        ));
        let age = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(field(&self.storage_days).w(px(100.)))
            .child(gated(
                "preview-storage-age",
                button("preview-storage-age", "Preview by age").on_click(cx.listener(
                    |this, _, _, cx| match this.storage_days.read(cx).value().parse::<u16>() {
                        Ok(days) => this.preview_storage(
                            Some(RetentionPolicy {
                                completed_scratch_after_days: Some(days),
                            }),
                            cx,
                        ),
                        Err(_) => {
                            this.last_error =
                                Some("Enter a whole number of days from 1 to 3650".into());
                            cx.notify();
                        }
                    },
                )),
                blocked,
            ));
        controls.push(setting_row("Age in days", None, age, stack));
        let groups = div().flex().flex_col().gap_6().child(settings_group(
            "Processing scratch",
            "Preview cleanup of completed processing files.",
            group(controls),
        ));
        let cleanup = settings_group(
            "Review and recovery",
            "Move reviewed files to recovery or restore them. Moving files here does not free disk space.",
            self.cleanup_panel(cx),
        );
        let Some(preview) = &self.storage_preview else {
            return groups
                .child(supporting("Refresh to measure storage."))
                .child(cleanup);
        };
        let mut summary = settings_panel()
            .child(label(format!(
                "{} files · {} total · {} on disk",
                preview.candidate_totals.files,
                size_label(preview.candidate_totals.logical_bytes),
                size_label(preview.candidate_totals.allocated_bytes)
            )))
            .child(supporting("Original audio, models, speaker references, corrections, and active or recoverable work stay protected. This preview does not authorize deletion."));
        if preview.effective_policy != preview.saved_policy.policy {
            let service = self.storage.clone();
            let policy = preview.effective_policy.clone();
            let revision = preview.saved_policy.revision;
            summary = summary.child(
                gated(
                    "save-retention-policy",
                    button("save-retention-policy", "Save this preview policy").on_click(
                        cx.listener(move |this, _, _, cx| {
                            if this.storage_busy {
                                return;
                            }
                            this.storage_busy = true;
                            let service = service.clone();
                            let policy = policy.clone();
                            this.task(
                                "Saving preview policy only",
                                async move {
                                    Ok(Update::StoragePolicySaved(
                                        service
                                            .save_policy(SaveRetentionPolicyInput {
                                                policy,
                                                expected_revision: revision,
                                            })
                                            .await
                                            .map_err(|e| e.to_string()),
                                    ))
                                },
                                cx,
                            );
                        }),
                    ),
                    blocked,
                )
                .self_start(),
            );
        }
        let groups = groups
            .child(settings_group(
                if preview.hypothetical {
                    "Cleanup preview"
                } else {
                    "Files eligible for cleanup"
                },
                policy_label(&preview.effective_policy),
                summary,
            ))
            .child(cleanup);
        let usage = &preview.usage;
        let line = |title: String, value: String| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x_3()
                .py_2()
                .child(label(title))
                .child(supporting(value))
        };
        let mut sizes = vec![line(
            "Total".into(),
            format!(
                "{} in {} files · {} on disk",
                size_label(usage.owned_totals.logical_bytes),
                usage.owned_totals.files,
                size_label(usage.owned_totals.allocated_bytes)
            ),
        )];
        for (area, size) in &usage.areas {
            sizes.push(line(
                area_label(*area).into(),
                format!(
                    "{} · {} unique files",
                    size_label(size.logical_bytes),
                    size.files
                ),
            ));
        }
        sizes.push(line(
            "Audio stored elsewhere".into(),
            format!(
                "{} · {} unavailable · excluded from the library size",
                size_label(usage.referenced_external_file_bytes),
                usage.unresolved_audio_references
            ),
        ));
        if usage.database_outside_root_bytes > 0 {
            sizes.push(line(
                "Library data stored elsewhere".into(),
                size_label(usage.database_outside_root_bytes),
            ));
        }
        if let Some(available) = usage.volume_available_bytes {
            sizes.push(line(
                "Available on this volume".into(),
                size_label(available),
            ));
        }
        let mut view = settings_panel().child(supporting(
            "Some files share space on disk. Removing them may free less than the total shown.",
        ));
        if self.show_status_details {
            view = view.child(caption(usage.root.clone()));
        }
        if !usage.complete {
            view = view.child(status_tag(
                "Some paths could not be measured; totals are incomplete",
                WARNING,
            ));
        }
        if !usage.warnings.is_empty() {
            view = view.child(
                button(
                    "storage-path-warnings",
                    if self.storage_show_warnings {
                        "Hide path warnings"
                    } else {
                        "Show path warnings"
                    },
                )
                .self_start()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.storage_show_warnings = !this.storage_show_warnings;
                    cx.notify();
                })),
            );
            if self.storage_show_warnings {
                for warning in usage.warnings.iter().take(5) {
                    view = view.child(caption(warning.clone()).text_color(rgb(WARNING)));
                }
            }
        }
        for (reason, size) in &preview.protected {
            view = view.child(caption(format!(
                "Protected · {} · {} files · {}",
                reason_label(*reason),
                size.files,
                size_label(size.logical_bytes)
            )));
        }
        for candidate in preview.candidates.iter().take(40) {
            view = view.child(caption(format!(
                "{} · {}",
                candidate.relative_path,
                size_label(candidate.logical_bytes)
            )));
        }
        if preview.candidates.len() > 40 {
            view = view.child(caption(format!(
                "Showing 40 of {} paths. Copy the full preview to inspect every path.",
                preview.candidates.len()
            )));
        }
        let preview = preview.clone();
        let report = view.child(
            button("copy-storage-preview", "Copy full storage report")
                .self_start()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let preview = preview.clone();
                    this.task(
                        "Preparing full storage preview",
                        async move {
                            Ok(Update::CopyText(serde_json::to_string_pretty(
                                preview.as_ref(),
                            )?))
                        },
                        cx,
                    );
                })),
        );
        groups.child(
            settings_group(
                "Library size",
                "Storage used by recordings, models and processing files.",
                group(sizes),
            )
            .child(report),
        )
    }
}

impl Workbench {
    pub(super) fn run_cleanup(
        &mut self,
        id: String,
        digest: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.storage_busy {
            return;
        }
        self.storage_busy = true;
        let service = self.cleanup.clone();
        self.task(
            "Updating reviewed processing files",
            async move {
                let result = async {
                    let review = if let Some(digest) = digest {
                        service
                            .apply(jesinia_application::cleanup::ApplyCleanupInput {
                                id: id.to_string(),
                                review_digest: digest.to_string(),
                                confirmed: true,
                            })
                            .await
                            .map_err(|e| e.to_string())?
                    } else {
                        service.restore(&id).await.map_err(|e| e.to_string())?
                    };
                    Ok((
                        service.list().await.map_err(|e| e.to_string())?,
                        Some(review),
                    ))
                }
                .await;
                Ok(Update::CleanupReviews(result))
            },
            cx,
        );
    }
    fn cleanup_panel(&self, cx: &mut Context<Self>) -> Div {
        use jesinia_application::cleanup::CleanupState;
        let mut view = settings_panel();
        let policy = self
            .storage_preview
            .as_ref()
            .map(|p| p.effective_policy.clone());
        let blocked = self.storage_busy.then_some(Blocker::StorageBusy);
        let review_blocked =
            blocked.or_else(|| policy.is_none().then_some(Blocker::StorageNotMeasured));
        view = view.child(
            gated(
                "review-cleanup",
                button("review-cleanup", "Review up to 40 eligible files").on_click(cx.listener(
                    move |this, _, _, cx| {
                        if this.storage_busy {
                            return;
                        }
                        this.storage_busy = true;
                        let service = this.cleanup.clone();
                        let policy = policy.clone();
                        this.task(
                            "Hashing a concrete cleanup review",
                            async move {
                                let result = async {
                                    let review = service
                                        .review(jesinia_application::cleanup::ReviewCleanupInput {
                                            policy,
                                            limit: 40,
                                        })
                                        .await
                                        .map_err(|e| e.to_string())?;
                                    Ok((service.list().await.map_err(|e| e.to_string())?, review))
                                }
                                .await;
                                Ok(Update::CleanupReviews(result))
                            },
                            cx,
                        );
                    },
                )),
                review_blocked,
            )
            .self_start(),
        );
        if !self.cleanup_reviews.is_empty() {
            view = view.child(supporting(
                "Recent reviews · choose one to inspect its exact file list",
            ));
        }
        for review in &self.cleanup_reviews {
            let id = review.id.clone();
            let label = format!(
                "{} · {} {} · {}",
                cleanup_state_label(review.state),
                review.files.len(),
                if review.files.len() == 1 {
                    "file"
                } else {
                    "files"
                },
                display::when(&review.reviewed_at)
            );
            let selector = SharedString::from(format!("cleanup-{id}"));
            view = view.child(
                gated(
                    selector.clone(),
                    button(selector, label).on_click(cx.listener(move |this, _, _, cx| {
                        this.cleanup_selected =
                            this.cleanup_reviews.iter().find(|r| r.id == id).cloned();
                        this.confirm_action = None;
                        cx.notify();
                    })),
                    blocked,
                )
                .self_start(),
            );
        }
        if let Some(review) = &self.cleanup_selected {
            view = view
                .child(caption(format!(
                    "Reviewed {} · {} · {}",
                    display::when(&review.reviewed_at),
                    cleanup_state_label(review.state),
                    size_label(review.files.iter().map(|f| f.bytes).sum())
                )))
                .when(self.show_status_details, |row| {
                    row.child(caption(format!(
                        "Review {} · SHA-256 {}",
                        review.id, review.digest
                    )))
                });
            for file in &review.files {
                view = view.child(caption(format!(
                    "{} · {}",
                    file.relative_path,
                    size_label(file.bytes)
                )));
            }
            for error in &review.errors {
                view = view.child(
                    caption(if self.show_status_details {
                        error.clone()
                    } else {
                        display::problem(error)
                    })
                    .text_color(rgb(WARNING)),
                );
            }
            let id = review.id.clone();
            let digest = review.digest.clone();
            if review.state == CleanupState::Reviewed {
                view = view.child(
                    gated(
                        "stage-cleanup",
                        button("stage-cleanup", "Move reviewed files to recovery…").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.confirm_action = Some(shell::ConfirmAction::StageCleanup {
                                    id: id.clone(),
                                    digest: digest.clone(),
                                });
                                cx.notify();
                            }),
                        ),
                        blocked,
                    )
                    .self_start(),
                );
            } else if review.state != CleanupState::Restored {
                view = view.child(
                    gated(
                        "restore-cleanup",
                        button("restore-cleanup", "Restore retained files").on_click(cx.listener(
                            move |this, _, _, cx| this.run_cleanup(id.clone(), None, cx),
                        )),
                        blocked,
                    )
                    .self_start(),
                );
            }
        }
        view
    }
}
