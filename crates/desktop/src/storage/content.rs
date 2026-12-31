use super::*;
use jesinia_application::storage::content::{
    ContentRetentionPolicySnapshot, ContentRetentionService, SaveContentRetentionPolicyError,
    audio::ContentAudioService,
    automatic::{
        AutomaticRecordingResult, AutomaticResult, AutomaticRetentionBatch,
        AutomaticRetentionError, AutomaticRetentionService, AutomaticRetentionStatus,
    },
    evidence::{ContentFactsPageInput, ContentFactsService, ContentPolicySelection},
    preview::{ContentPreviewService, ContentRetentionPreview, ReadContentPreviewError},
    removal_review::{ContentRemovalReviewPlanner, ContentRemovalReviewService},
};
use jesinia_domain::storage::content::{
    AudioRetentionRule, ContentRetentionDefaults, ContentRetentionOverrides,
    ContentRetentionPolicy, RetentionAgeDays, TranscriptRetentionRule,
};
use jesinia_infrastructure::{
    native::NativeBridge,
    storage::{LocalContentActivity, LocalExactOwnedFileInspection, LocalStorageInspection},
};
use std::path::Path;

const PAGE_SIZE: u32 = 20;
const STORAGE: Area = Area::Settings(SettingsTab::Storage);

#[derive(Clone)]
pub(crate) struct Services {
    policy: Arc<ContentRetentionService>,
    preview: Arc<ContentPreviewService>,
    automatic: Arc<AutomaticRetentionService<SqliteStore>>,
    wake: tokio::sync::watch::Sender<()>,
    report: tokio::sync::watch::Receiver<Option<AutomaticRetentionBatch>>,
}

impl Services {
    pub(crate) fn new(
        store: &Arc<SqliteStore>,
        root: &Path,
        database: &Path,
        audio: Arc<recording_audio::Service>,
        bridge: &Path,
        runtime: &tokio::runtime::Runtime,
    ) -> Self {
        let scope = Arc::new(LocalStorageInspection {
            root: root.into(),
            database: database.into(),
        });
        let inspection = Arc::new(LocalExactOwnedFileInspection {
            root: root.canonicalize().unwrap_or_else(|_| root.into()),
            database: database.canonicalize().unwrap_or_else(|_| database.into()),
        });
        let content = ContentRemovalReviewService::new(
            store.clone(),
            ContentRemovalReviewPlanner::new(store.clone(), inspection.for_automatic_retention()),
            inspection.clone(),
        );
        let automatic = Arc::new(AutomaticRetentionService::new(
            store.clone(),
            audio,
            content,
            scope,
            Arc::new(NativeBridge::new(bridge.into(), root.into())),
            inspection,
        ));
        let (wake, trigger) = tokio::sync::watch::channel(());
        let (reports, report) = tokio::sync::watch::channel(None);
        let worker = automatic.clone();
        runtime.spawn(async move {
            worker.schedule(trigger, reports).await;
        });
        Self {
            automatic,
            wake,
            report,
            policy: Arc::new(ContentRetentionService::new(store.clone(), store.clone())),
            preview: Arc::new(ContentPreviewService::new(
                ContentFactsService::new(store.clone()),
                ContentAudioService::new(
                    store.clone(),
                    Arc::new(LocalStorageInspection {
                        root: root.into(),
                        database: database.into(),
                    }),
                ),
                store.clone(),
                Arc::new(LocalContentActivity {
                    root: root.into(),
                    database: database.into(),
                }),
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Inherit,
    Keep,
    Age,
    Outcome,
}

impl Rule {
    fn label(self) -> &'static str {
        match self {
            Self::Inherit => "Inherit",
            Self::Keep => "Keep indefinitely",
            Self::Age => "After age",
            Self::Outcome => "After success",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Defaults,
    Meeting,
    Dictation,
}

impl Scope {
    fn label(self) -> &'static str {
        match self {
            Self::Defaults => "App defaults",
            Self::Meeting => "Meetings",
            Self::Dictation => "Dictation",
        }
    }

    fn slot(self, audio: bool) -> usize {
        (match self {
            Self::Defaults => 0,
            Self::Meeting => 2,
            Self::Dictation => 4,
        }) + usize::from(!audio)
    }

    fn saved(self, policy: &ContentRetentionPolicy, audio: bool) -> Option<AudioRetentionRule> {
        let (audio_rule, transcript) = match self {
            Self::Defaults => (
                Some(policy.defaults.audio),
                Some(policy.defaults.transcript),
            ),
            Self::Meeting => (policy.meeting.audio, policy.meeting.transcript),
            Self::Dictation => (policy.dictation.audio, policy.dictation.transcript),
        };
        if audio {
            audio_rule
        } else {
            transcript.map(Into::into)
        }
    }
}

pub(in crate::storage) struct ContentView {
    services: Services,
    saved: Option<ContentRetentionPolicySnapshot>,
    automatic: Option<AutomaticRetentionStatus>,
    modes: [Rule; 6],
    ages: [Entity<InputState>; 6],
    reset_fields: bool,
    edited: bool,
    scope: Scope,
    previewing: bool,
    page: Option<ContentRetentionPreview>,
    page_number: usize,
    generation: u64,
    pending: bool,
    message: Option<&'static str>,
    error: Option<&'static str>,
    preview_focus: FocusHandle,
    back_focus: FocusHandle,
}

impl ContentView {
    pub(in crate::storage) fn new(services: Services, window: &mut Window, cx: &mut App) -> Self {
        Self {
            services,
            saved: None,
            automatic: None,
            modes: [
                Rule::Keep,
                Rule::Keep,
                Rule::Inherit,
                Rule::Inherit,
                Rule::Inherit,
                Rule::Inherit,
            ],
            ages: std::array::from_fn(|_| input(window, cx, "30", "Days, 1–3650")),
            reset_fields: false,
            edited: false,
            scope: Scope::Defaults,
            previewing: false,
            page: None,
            page_number: 1,
            generation: 0,
            pending: false,
            message: None,
            error: None,
            preview_focus: cx.focus_handle(),
            back_focus: cx.focus_handle(),
        }
    }

    fn age(&self, slot: usize, cx: &App) -> Result<RetentionAgeDays, &'static str> {
        self.ages[slot]
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .ok()
            .and_then(|days| days.try_into().ok())
            .ok_or("Enter a whole number from 1 to 3650 days.")
    }

    fn draft(&self, cx: &App) -> Result<ContentRetentionPolicy, &'static str> {
        let audio = |scope: Scope| match self.modes[scope.slot(true)] {
            Rule::Inherit => Ok(None),
            Rule::Keep => Ok(Some(AudioRetentionRule::KeepIndefinitely)),
            Rule::Age => self
                .age(scope.slot(true), cx)
                .map(|days| Some(AudioRetentionRule::AfterAge { days })),
            Rule::Outcome => Ok(Some(AudioRetentionRule::AfterSuccessfulOutcome)),
        };
        let transcript = |scope: Scope| match self.modes[scope.slot(false)] {
            Rule::Inherit => Ok(None),
            Rule::Age => self
                .age(scope.slot(false), cx)
                .map(|days| Some(TranscriptRetentionRule::AfterAge { days })),
            Rule::Keep | Rule::Outcome => Ok(Some(TranscriptRetentionRule::KeepIndefinitely)),
        };
        let overrides = |scope| -> Result<_, &'static str> {
            Ok(ContentRetentionOverrides {
                audio: audio(scope)?,
                transcript: transcript(scope)?,
            })
        };
        Ok(ContentRetentionPolicy {
            defaults: ContentRetentionDefaults {
                audio: audio(Scope::Defaults)?.unwrap_or_default(),
                transcript: transcript(Scope::Defaults)?.unwrap_or_default(),
            },
            meeting: overrides(Scope::Meeting)?,
            dictation: overrides(Scope::Dictation)?,
        })
    }

    pub(in crate::storage) fn sync_fields(&mut self, window: &mut Window, cx: &mut App) {
        if !std::mem::take(&mut self.reset_fields) {
            return;
        }
        let Some(saved) = &self.saved else { return };
        for scope in [Scope::Defaults, Scope::Meeting, Scope::Dictation] {
            for audio in [true, false] {
                let slot = scope.slot(audio);
                let (mode, days) = match scope.saved(&saved.policy, audio) {
                    None => (Rule::Inherit, 30),
                    Some(AudioRetentionRule::KeepIndefinitely) => (Rule::Keep, 30),
                    Some(AudioRetentionRule::AfterAge { days }) => (Rule::Age, days.into()),
                    Some(AudioRetentionRule::AfterSuccessfulOutcome) => (Rule::Outcome, 30),
                };
                self.modes[slot] = mode;
                self.ages[slot].update(cx, |input, cx| {
                    input.set_value(days.to_string(), window, cx)
                });
            }
        }
    }

    fn install_saved(&mut self, saved: ContentRetentionPolicySnapshot) {
        self.saved = Some(saved);
        self.reset_fields = !self.edited;
    }

    fn edited(&mut self) {
        self.edited = true;
        self.page = None;
        self.generation += 1;
        self.error = None;
        self.message = None;
    }

    pub(in crate::storage) fn close_preview(&mut self) {
        self.previewing = false;
        self.page = None;
        self.generation += 1;
        self.error = None;
        self.message = None;
    }
}

enum ContentResult {
    Policy(Result<(ContentRetentionPolicySnapshot, AutomaticRetentionStatus), ()>),
    Automatic(Result<AutomaticRetentionStatus, AutomaticRetentionError>),
    Preview {
        result: Result<ContentRetentionPreview, PageError>,
        number: usize,
    },
    Saved(Result<ContentRetentionPolicySnapshot, SaveError>),
}

enum PageError {
    Stale(Option<ContentRetentionPolicySnapshot>),
    Inspection,
}

enum SaveError {
    Conflict(Option<ContentRetentionPolicySnapshot>),
    Persistence,
}

impl Workbench {
    fn content_request_blocker(&self) -> Option<Blocker> {
        self.content_storage
            .view
            .pending
            .then_some(Blocker::ContentSettingsBusy)
    }

    /// The check only runs once maintenance reports expiring rules.
    fn due_check_blocker(&self) -> Option<Blocker> {
        if self.automatic_retention_waker().is_some() {
            return None;
        }
        let expiring = self
            .content_storage
            .view
            .automatic
            .as_ref()
            .is_some_and(|status| status.has_expiring_rules);
        Some(if expiring {
            Blocker::MaintenancePending
        } else {
            Blocker::NoExpiringRules
        })
    }

    pub(crate) fn subscribe_content_fields(&mut self, cx: &mut Context<Self>) {
        let mut reports = self.content_storage.view.services.report.clone();
        cx.spawn(async move |view, cx| {
            while reports.changed().await.is_ok() {
                let removed = reports
                    .borrow_and_update()
                    .as_ref()
                    .map(|batch| {
                        batch
                            .results
                            .iter()
                            .filter(|row| matches!(row.result, AutomaticResult::Removed))
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                if view
                    .update(cx, |this, cx| {
                        use jesinia_domain::storage::content::ContentKind;
                        let mut any_text = false;
                        for result in &removed {
                            if result.kind == ContentKind::Transcript {
                                any_text = true;
                                this.clear_deleted_transcript(&result.recording_id, cx);
                            }
                            this.refresh_meeting_reader(&result.recording_id, cx);
                        }
                        if any_text {
                            this.reload_dictation_history(cx);
                            this.reload(cx);
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        for age in self.content_storage.view.ages.clone() {
            cx.subscribe(&age, |this, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    this.content_storage.view.edited();
                    cx.notify();
                }
            })
            .detach();
        }
    }

    fn content_task(
        &mut self,
        work: impl Future<Output = ContentResult> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let view = &mut self.content_storage.view;
        view.pending = true;
        view.error = None;
        view.message = None;
        let generation = view.generation;
        let visit = self.navigation_generation;
        let task = self.runtime.spawn(work);
        cx.spawn(async move |this, cx| {
            let result = task.await.ok();
            let _ = this.update(cx, |this, cx| {
                this.finish_content_storage(generation, visit, result, cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn load_content_policy(&mut self, cx: &mut Context<Self>) {
        if self.content_storage.view.pending || self.update_installing {
            return;
        }
        let services = self.content_storage.view.services.clone();
        self.content_task(
            async move {
                let result = async {
                    let policy = services.policy.policy().await.map_err(|_| ())?;
                    let status = services.automatic.status().await.map_err(|_| ())?;
                    Ok((policy, status))
                }
                .await;
                ContentResult::Policy(result)
            },
            cx,
        );
    }

    pub(crate) fn automatic_retention_waker(&self) -> Option<tokio::sync::watch::Sender<()>> {
        let services = &self.content_storage.view.services;
        services
            .report
            .borrow()
            .as_ref()
            .is_some_and(|batch| batch.status.enabled && batch.status.has_expiring_rules)
            .then(|| services.wake.clone())
    }

    pub(crate) fn wake_automatic_retention(&self) {
        if let Some(wake) = self.automatic_retention_waker() {
            wake.send_replace(());
        }
    }

    fn change_automatic_retention(&mut self, enable: bool, cx: &mut Context<Self>) {
        let view = &self.content_storage.view;
        if view.pending || self.update_installing {
            return;
        }
        let preview = view
            .page
            .as_ref()
            .filter(|page| matches!(page.selection, ContentPolicySelection::Saved))
            .map(|page| page.revision);
        if enable && preview.is_none() {
            return;
        }
        let services = view.services.clone();
        self.content_task(
            async move {
                let result = if enable {
                    services
                        .automatic
                        .enable(preview.expect("saved preview was checked"))
                        .await
                } else {
                    services.automatic.disable().await
                };
                if result.is_ok() {
                    services.wake.send_replace(());
                }
                ContentResult::Automatic(result)
            },
            cx,
        );
    }

    pub(super) fn begin_content_preview(&mut self, cx: &mut Context<Self>) {
        let view = &mut self.content_storage.view;
        if view.pending || self.update_installing {
            return;
        }
        let Some(saved) = &view.saved else { return };
        let Ok(draft) = view.draft(cx) else { return };
        let revision = saved.revision;
        let selection = if draft == saved.policy {
            ContentPolicySelection::Saved
        } else {
            ContentPolicySelection::Hypothetical { policy: draft }
        };
        view.previewing = true;
        view.page = None;
        self.content_storage
            .scroll
            .set_offset(point(px(0.), px(0.)));
        self.content_page(
            ContentFactsPageInput {
                selection,
                now_ms: chrono::Utc::now().timestamp_millis(),
                limit: PAGE_SIZE,
                after: None,
                expected_revision: None,
            },
            revision,
            1,
            cx,
        );
    }

    fn move_content_page(&mut self, first: bool, cx: &mut Context<Self>) {
        let view = &self.content_storage.view;
        if view.pending || self.update_installing {
            return;
        }
        let Some(page) = &view.page else { return };
        let after = if first {
            None
        } else {
            let Some(next) = &page.next else { return };
            Some(next.clone())
        };
        let number = if first { 1 } else { view.page_number + 1 };
        self.content_page(
            ContentFactsPageInput {
                selection: page.selection.clone(),
                now_ms: page.evaluated_at_ms,
                limit: PAGE_SIZE,
                after,
                expected_revision: Some(page.revision),
            },
            page.revision.policy,
            number,
            cx,
        );
    }

    fn content_page(
        &mut self,
        input: ContentFactsPageInput,
        policy_revision: u64,
        number: usize,
        cx: &mut Context<Self>,
    ) {
        let services = self.content_storage.view.services.clone();
        self.content_task(
            async move {
                let result = match services.preview.page(input).await {
                    Ok(page) if page.revision.policy == policy_revision => Ok(page),
                    Ok(_) | Err(ReadContentPreviewError::Stale { .. }) => {
                        Err(PageError::Stale(services.policy.policy().await.ok()))
                    }
                    Err(_) => Err(PageError::Inspection),
                };
                ContentResult::Preview { result, number }
            },
            cx,
        );
    }

    fn save_content_preview(&mut self, cx: &mut Context<Self>) {
        let view = &self.content_storage.view;
        if view.pending || self.update_installing {
            return;
        }
        let Some(page) = &view.page else { return };
        let ContentPolicySelection::Hypothetical { policy } = &page.selection else {
            return;
        };
        if view.draft(cx).as_ref() != Ok(policy) {
            return;
        }
        let revision = page.revision;
        let policy = policy.clone();
        let service = view.services.policy.clone();
        let wake = view.services.wake.clone();
        self.content_task(
            async move {
                let result = match service.save_previewed_policy(policy, revision).await {
                    Ok(saved) => {
                        wake.send_replace(());
                        Ok(saved)
                    }
                    Err(SaveContentRetentionPolicyError::Conflict(_)) => {
                        Err(SaveError::Conflict(service.policy().await.ok()))
                    }
                    Err(_) => Err(SaveError::Persistence),
                };
                ContentResult::Saved(result)
            },
            cx,
        );
    }

    fn finish_content_storage(
        &mut self,
        generation: u64,
        visit: u64,
        result: Option<ContentResult>,
        cx: &mut Context<Self>,
    ) {
        let view = &mut self.content_storage.view;
        view.pending = false;
        if self.area != STORAGE
            || self.content_storage.scratch
            || visit != self.navigation_generation
            || generation != view.generation
        {
            if self.area == STORAGE
                && !self.content_storage.scratch
                && self.navigation_generation != visit
            {
                self.load_content_policy(cx);
            }
            cx.notify();
            return;
        }
        let Some(result) = result else {
            view.close_preview();
            view.error =
                Some("Could not complete the settings request. Refresh the saved settings.");
            cx.notify();
            return;
        };
        match result {
            ContentResult::Policy(Ok((saved, automatic))) => {
                view.install_saved(saved);
                view.automatic = Some(automatic);
            }
            ContentResult::Automatic(Ok(status)) => {
                view.close_preview();
                view.message = Some(if status.enabled {
                    "Automatic retention enabled."
                } else {
                    "Automatic retention is off."
                });
                view.automatic = Some(status);
            }
            ContentResult::Automatic(Err(error)) => {
                view.error = Some(match error {
                    AutomaticRetentionError::AllKeep => {
                        "All saved rules keep content indefinitely."
                    }
                    AutomaticRetentionError::StalePreview => {
                        "The saved preview changed. Preview again before enabling."
                    }
                    AutomaticRetentionError::Persistence(_)
                    | AutomaticRetentionError::Worker(_) => "Could not change automatic retention.",
                });
            }
            ContentResult::Policy(Err(())) => {
                view.error = Some("Could not read saved content retention settings.")
            }
            ContentResult::Preview {
                result: Ok(page),
                number,
            } => {
                view.page = Some(page);
                view.page_number = number;
            }
            ContentResult::Preview {
                result: Err(error), ..
            } => {
                view.close_preview();
                view.error = Some(match error {
                    PageError::Stale(saved) => {
                        if let Some(saved) = saved {
                            view.install_saved(saved);
                        }
                        "Settings or recording evidence changed. Preview again."
                    }
                    PageError::Inspection => "Could not complete the preview. Try again.",
                });
            }
            ContentResult::Saved(Ok(saved)) => {
                view.close_preview();
                view.edited = false;
                view.automatic = Some(AutomaticRetentionStatus::preview_only(&saved.policy));
                view.install_saved(saved);
                view.message = Some("Content retention settings saved in preview-only mode.");
            }
            ContentResult::Saved(Err(error)) => {
                view.close_preview();
                view.error = Some(match error {
                    SaveError::Conflict(saved) => {
                        if let Some(saved) = saved {
                            view.install_saved(saved);
                        }
                        "Settings or recording evidence changed. Your draft is kept. Preview again before saving."
                    }
                    SaveError::Persistence => {
                        "Could not save content retention settings. Your draft is kept."
                    }
                });
            }
        }
        cx.notify();
    }
}

mod report;

impl Workbench {
    pub(in crate::storage) fn content_view(&self, cx: &mut Context<Self>) -> Div {
        let view = &self.content_storage.view;
        let mut body = div().flex().flex_col().gap_3();
        if let Some(error) = view.error {
            body = body.child(status_tag(error, WARNING).debug_selector(|| "content-error".into()));
        }
        if let Some(message) = view.message {
            body = body.child(supporting(message));
        }
        if view.previewing {
            return body.child(self.content_preview_view(cx));
        }

        let Some(saved) = &view.saved else {
            return body.child(gated(
                "reload-content-policy",
                button(
                    "reload-content-policy",
                    if view.pending {
                        "Reading settings…"
                    } else {
                        "Read saved settings"
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| this.load_content_policy(cx))),
                self.content_request_blocker(),
            ));
        };

        let draft = view.draft(cx);
        let changed = draft.as_ref() != Ok(&saved.policy);
        let blocked = self.content_request_blocker();
        let preview_blocked =
            blocked.or_else(|| draft.is_err().then_some(Blocker::InvalidRetentionAge));
        let actions = toolbar()
            .child(gated(
                "preview-content-policy",
                primary(
                    "preview-content-policy",
                    if changed {
                        "Preview draft"
                    } else {
                        "Preview saved settings"
                    },
                )
                .track_focus(&view.preview_focus)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.begin_content_preview(cx);
                    if this.content_storage.view.previewing {
                        window.focus(&this.content_storage.view.back_focus, cx);
                    }
                })),
                preview_blocked,
            ))
            .child(gated(
                "reload-content-policy",
                quiet(
                    "reload-content-policy",
                    if view.pending {
                        "Reading…"
                    } else {
                        "Refresh saved"
                    },
                )
                .on_click(cx.listener(|this, _, _, cx| this.load_content_policy(cx))),
                blocked,
            ))
            .when(changed, |actions| {
                actions.child(gated(
                    "reset-content-draft",
                    quiet("reset-content-draft", "Use saved settings").on_click(cx.listener(
                        |this, _, window, cx| {
                            let view = &mut this.content_storage.view;
                            view.close_preview();
                            view.edited = false;
                            view.reset_fields = true;
                            view.sync_fields(window, cx);
                            cx.notify();
                        },
                    )),
                    blocked,
                ))
            });
        let scope = toolbar().children(
            [Scope::Defaults, Scope::Meeting, Scope::Dictation]
                .into_iter()
                .enumerate()
                .map(|(index, scope)| {
                    let selector = match scope {
                        Scope::Defaults => "content-defaults",
                        Scope::Meeting => "content-meeting",
                        Scope::Dictation => "content-dictation",
                    };
                    content_control(
                        selector,
                        choice(("content-scope", index), scope.label(), view.scope == scope)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.content_storage.view.scope = scope;
                                cx.notify();
                            })),
                    )
                }),
        );
        body.child(section_heading(if changed {
            "Content retention draft"
        } else {
            "Saved content retention"
        }))
        .child(actions)
        .child(self.automatic_retention_controls(cx))
        .when(draft.is_err(), |body| {
            body.child(status_tag(
                "Enter a valid age in each rule using After age.",
                WARNING,
            ))
        })
        .child(scope)
        .child(group([
            self.content_rule_row(true, cx),
            self.content_rule_row(false, cx),
        ]))
        .child(supporting(
            "Saving settings does not remove audio or transcripts.",
        ))
    }

    fn automatic_retention_controls(&self, cx: &mut Context<Self>) -> Div {
        let view = &self.content_storage.view;
        let report = view.services.report.borrow();
        let enabled = view.automatic.as_ref().is_some_and(|status| status.enabled);
        let mut area = settings_panel().child(label(if enabled {
            "Automatic retention active"
        } else {
            "Preview only"
        }));
        if enabled {
            area = area.child(
                toolbar()
                    .child(gated(
                        "disable-auto-retention",
                        quiet("disable-auto-retention", "Disable automatic retention").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.change_automatic_retention(false, cx)
                            }),
                        ),
                        self.content_request_blocker(),
                    ))
                    .child(gated(
                        "run-auto-retention",
                        quiet("run-auto-retention", "Check due recordings").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.wake_automatic_retention();
                                cx.notify();
                            },
                        )),
                        self.due_check_blocker(),
                    )),
            );
            if let Some(batch) = report.as_ref() {
                if batch.capture_busy {
                    area = area.child(supporting("Maintenance will wait for the current capture."));
                } else if batch.worker_busy {
                    area = area.child(supporting("Another maintenance pass is active."));
                } else {
                    let removed = batch
                        .results
                        .iter()
                        .filter(|AutomaticRecordingResult { result, .. }| {
                            matches!(result, AutomaticResult::Removed)
                        })
                        .count();
                    let skipped = batch
                        .results
                        .iter()
                        .filter(|row| {
                            !matches!(
                                row.result,
                                AutomaticResult::Removed
                                    | AutomaticResult::AlreadyRemoved
                                    | AutomaticResult::Preserved
                            )
                        })
                        .count();
                    area = area.child(supporting(format!(
                        "Latest batch · {} checked · {removed} removed · {skipped} deferred",
                        batch.examined
                    )));
                    if batch
                        .results
                        .iter()
                        .any(|row| matches!(row.result, AutomaticResult::Interrupted))
                    {
                        area = area.child(supporting("A removal was interrupted. Check the recording’s storage actions before trying again."));
                    } else if batch
                        .results
                        .iter()
                        .any(|row| matches!(row.result, AutomaticResult::WaitingForReview))
                    {
                        area =
                            area.child(supporting("An existing removal review needs attention."));
                    }
                }
            }
        } else {
            area = area.child(supporting(
                "Preview the saved settings to enable automatic deletion.",
            ));
        }
        area
    }

    fn content_rule_row(&self, audio: bool, cx: &mut Context<Self>) -> Div {
        let view = &self.content_storage.view;
        let scope = view.scope;
        let slot = scope.slot(audio);
        let mode = view.modes[slot];
        let saved = view.saved.as_ref().expect("editor requires saved settings");
        let saved = match scope.saved(&saved.policy, audio) {
            Some(rule) => audio_rule_label(rule),
            None => "Inherit".into(),
        };
        let title = if audio { "Audio" } else { "Transcript" };
        let mut row = div()
            .flex()
            .flex_col()
            .gap_2()
            .py_2()
            .min_w_0()
            .child(label(title))
            .child(caption(format!("Saved rule · {saved}")));
        let effective = match mode {
            Rule::Inherit => {
                let default = Scope::Defaults.slot(audio);
                let value = match view.modes[default] {
                    Rule::Age => view
                        .age(default, cx)
                        .map(|days| format!("After {} days", u16::from(days)))
                        .unwrap_or_else(|_| "Enter a valid age in App defaults".into()),
                    rule => rule.label().into(),
                };
                Some(format!("From app defaults · {value}"))
            }
            Rule::Outcome => {
                Some("After verified transcription, or confirmed insertion for dictation.".into())
            }
            _ => None,
        };
        let options = [Rule::Inherit, Rule::Keep, Rule::Age, Rule::Outcome];
        row = row.child(
            toolbar().children(options.into_iter().enumerate().filter_map(|(index, rule)| {
                if (rule == Rule::Inherit && scope == Scope::Defaults)
                    || (rule == Rule::Outcome && !audio)
                {
                    return None;
                }
                let id = match (audio, rule) {
                    (true, Rule::Inherit) => "content-audio-inherit",
                    (true, Rule::Keep) => "content-audio-keep",
                    (true, Rule::Age) => "content-audio-age",
                    (true, Rule::Outcome) => "content-audio-outcome",
                    (false, Rule::Inherit) => "content-text-inherit",
                    (false, Rule::Keep) => "content-text-keep",
                    (false, Rule::Age) => "content-text-age",
                    (false, Rule::Outcome) => unreachable!(),
                };
                Some(content_control(
                    id,
                    choice(
                        ("content-rule", slot * options.len() + index),
                        rule.label(),
                        mode == rule,
                    )
                    .accessibility_label(format!("{title}, {}", rule.label()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let view = &mut this.content_storage.view;
                        if view.modes[slot] != rule {
                            view.modes[slot] = rule;
                            view.edited();
                            cx.notify();
                        }
                    })),
                ))
            })),
        );
        row.when_some(effective, |row, text| row.child(supporting(text)))
            .when(mode == Rule::Age, |row| {
                row.child(
                    toolbar()
                        .child(label("Elapsed days"))
                        .child(field(&view.ages[slot]).w(px(106.)).debug_selector(move || {
                            if audio {
                                "content-audio-days"
                            } else {
                                "content-text-days"
                            }
                            .into()
                        }))
                        .when(view.age(slot, cx).is_err(), |row| {
                            row.child(caption("Enter 1–3650 whole days.").text_color(rgb(WARNING)))
                        }),
                )
            })
    }
}

fn toolbar() -> Div {
    div().flex().flex_wrap().items_center().gap_2().min_w_0()
}

fn content_control(id: &'static str, control: Button) -> Div {
    div().debug_selector(move || id.into()).child(control)
}

fn audio_rule_label(rule: AudioRetentionRule) -> String {
    match rule {
        AudioRetentionRule::KeepIndefinitely => Rule::Keep.label().into(),
        AudioRetentionRule::AfterSuccessfulOutcome => Rule::Outcome.label().into(),
        AudioRetentionRule::AfterAge { days } => format!("After {} days", u16::from(days)),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
