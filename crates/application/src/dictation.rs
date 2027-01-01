use super::*;
use crate::{
    capture::{CaptureRecordingInput, CaptureService, ReleaseTime},
    processing::{PreloadDiagnostic, ProcessingService},
    processing_control::{ModelPriority, ProcessingControl},
    reservation::EngineReservation,
    settings::{SettingsService, TransformResult},
};
use jesinia_domain::gestures::InsertionTarget;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
/// Seconds after key release during which text may still be inserted automatically.
const INSERTION_WINDOW_SECONDS: f64 = 10.0;
#[derive(Clone, Default)]
pub struct DictationControl {
    pub stop: Arc<AtomicBool>,
    pub cancelled: Arc<AtomicBool>,
    pub release: ReleaseTime,
    /// Last instant automatic insertion may write, on the sleep-inclusive clock of the key release.
    /// Set once, at key release; while unset nothing is inserted.
    pub insert_before: Arc<std::sync::OnceLock<f64>>,
    preload_at_press: Option<PreloadDiagnostic>,
    release_observed: Arc<std::sync::OnceLock<Instant>>,
    cancelled_notice: Arc<tokio::sync::Notify>,
}
impl DictationControl {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
        self.cancelled_notice.notify_waiters();
    }
    async fn wait_cancelled(&self) {
        loop {
            let noticed = self.cancelled_notice.notified();
            tokio::pin!(noticed);
            noticed.as_mut().enable();
            if self.cancelled.load(Ordering::SeqCst) {
                return;
            }
            noticed.await;
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DictationTimings {
    pub preload_at_press: Option<PreloadDiagnostic>,
    /// Starts when the listener receives key-up. Includes capture finalization and import.
    pub release_to_capture_seconds: Option<f64>,
    pub transcription_seconds: Option<f64>,
    pub transform_seconds: Option<f64>,
    pub insertion_seconds: Option<f64>,
    /// Ends before the receipt write, including unsuccessful delivery attempts.
    pub release_to_outcome_seconds: Option<f64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DictationReceipt {
    pub id: String,
    pub recording_id: String,
    pub target: InsertionTarget,
    pub raw: String,
    pub enhanced: Option<String>,
    pub route: Option<String>,
    pub status: String,
    pub failure: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub insertion: Option<InsertionReport>,
    #[serde(default)]
    pub timings: DictationTimings,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InsertionReport {
    pub method: String,
    pub verification: String,
    pub clipboard_status: Option<String>,
}
impl InsertionReport {
    pub fn confirmed(&self) -> bool {
        self.verification == "value_readback"
    }
}
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct InsertionRecoveryReport {
    pub restored: usize,
    pub discarded: usize,
}
#[async_trait]
pub trait TextInsertionRecovery: Send + Sync {
    async fn recover(&self) -> Result<InsertionRecoveryReport, CapabilityError>;
}
operation_error!(RecoverInsertionError,sources{Capability:CapabilityError=>"capability"},values{});
pub struct InsertionRecoveryService {
    recovery: Arc<dyn TextInsertionRecovery>,
}
impl InsertionRecoveryService {
    pub fn new(recovery: Arc<dyn TextInsertionRecovery>) -> Self {
        Self { recovery }
    }
    pub async fn recover(&self) -> Result<InsertionRecoveryReport, RecoverInsertionError> {
        Ok(self.recovery.recover().await?)
    }
}
#[async_trait]
pub trait TextInsertion: Send + Sync {
    async fn insert(
        &self,
        target: &InsertionTarget,
        text: &str,
        expires_at: f64,
    ) -> Result<InsertionReport, CapabilityError>;
}
#[async_trait]
pub trait DictationWrites: Send + Sync {
    async fn save_dictation(&self, receipt: &DictationReceipt) -> Result<(), PersistenceError>;
}
operation_error!(DictateSpeechError,sources{Capture:crate::capture::CaptureRecordingError=>"nested",Persistence:PersistenceError=>"persistence"},values{});
#[derive(Debug, Clone)]
pub struct DictateSpeechInput {
    pub microphone_uid: String,
    pub target: InsertionTarget,
}
pub struct DictationService {
    capture: Arc<CaptureService>,
    processing: Arc<ProcessingService>,
    settings: Arc<SettingsService>,
    insertion: Arc<dyn TextInsertion>,
    writes: Arc<dyn DictationWrites>,
    reservation: Arc<dyn EngineReservation>,
}
impl DictationService {
    pub fn new(
        capture: Arc<CaptureService>,
        processing: Arc<ProcessingService>,
        settings: Arc<SettingsService>,
        insertion: Arc<dyn TextInsertion>,
        writes: Arc<dyn DictationWrites>,
        reservation: Arc<dyn EngineReservation>,
    ) -> Self {
        Self {
            capture,
            processing,
            settings,
            insertion,
            writes,
            reservation,
        }
    }
    pub fn capture_status(&self) -> Value {
        self.capture.status()
    }
    /// Dictate using the current saved primary and backup as one consistent
    /// selection, re-read for each hold so settings changes and a reconnected
    /// primary apply next session. A missing primary UID uses the backup.
    pub async fn dictate_saved(
        &self,
        target: InsertionTarget,
        control: DictationControl,
    ) -> Result<DictationReceipt, DictateSpeechError> {
        let preferences = self.settings.audio_preferences().await.map_err(|error| {
            crate::capture::CaptureRecordingError::Source(CapabilityError::new(error))
        })?;
        let Some((microphone_uid, backup_microphone_uid)) =
            preferences.dictation_capture_microphones()
        else {
            return Err(
                crate::capture::CaptureRecordingError::Source(CapabilityError::message(
                    "Choose a microphone in Settings → Recording",
                ))
                .into(),
            );
        };
        self.dictate_resolved(microphone_uid, backup_microphone_uid, target, control)
            .await
    }

    pub async fn dictate(
        &self,
        input: DictateSpeechInput,
        control: DictationControl,
    ) -> Result<DictationReceipt, DictateSpeechError> {
        let microphone_uid = input.microphone_uid;
        // Read for each hold so a reconnected preferred input is tried again,
        // while a configured backup is offered only when the preferred fails.
        let backup_microphone_uid =
            self.settings
                .audio_preferences()
                .await
                .ok()
                .and_then(|preferences| {
                    preferences
                        .dictation_backup_microphone(&microphone_uid)
                        .map(str::to_owned)
                });
        self.dictate_resolved(microphone_uid, backup_microphone_uid, input.target, control)
            .await
    }

    async fn dictate_resolved(
        &self,
        microphone_uid: String,
        backup_microphone_uid: Option<String>,
        target: InsertionTarget,
        control: DictationControl,
    ) -> Result<DictationReceipt, DictateSpeechError> {
        // Held until transcription ends. Without it dictation still records and
        // waits for the engine; only its priority over meeting work is lost.
        let mut reservation = self.reservation.reserve().await.ok();
        let bundle = self
            .capture
            .record(
                CaptureRecordingInput {
                    microphone_uid: Some(microphone_uid),
                    backup_microphone_uid,
                    system_audio: false,
                    title: format!("Dictation {}", now()),
                    duration: crate::capture::CaptureDuration::Dictation,
                    app_fallback_title: false,
                    final_transcription: None,
                    release: Some(control.release.clone()),
                },
                control.stop.clone(),
            )
            .await?;
        let since_release = || {
            control
                .release_observed
                .get()
                .map(|at| at.elapsed().as_secs_f64())
        };
        let mut receipt = DictationReceipt {
            id: new_id(),
            recording_id: bundle.recording.id.clone(),
            target,
            raw: String::new(),
            enhanced: None,
            route: None,
            status: "cancelled".into(),
            failure: None,
            created_at: now(),
            insertion: None,
            timings: DictationTimings {
                preload_at_press: control.preload_at_press,
                release_to_capture_seconds: since_release(),
                ..Default::default()
            },
        };
        if !control.cancelled.load(Ordering::SeqCst) {
            let result = async {
                let started = Instant::now();
                let turn = ProcessingControl::with_priority(ModelPriority::Foreground);
                let transcription = self.processing.dictation_recording(
                    crate::processing::TranscribeRecordingInput {
                        id: bundle.recording.id.clone(),
                        model: "selected-asr".into(),
                    },
                    turn.clone(),
                );
                tokio::pin!(transcription);
                let runs = tokio::select! {biased;
                    result=&mut transcription=>result,
                    _=control.wait_cancelled()=>{turn.abandon_wait();transcription.await}
                };
                receipt.timings.transcription_seconds = Some(started.elapsed().as_secs_f64());
                // AI transformation and insertion must not stall meeting work.
                drop(reservation.take());
                let transcription = match runs {
                    Ok(transcription) => transcription,
                    Err(_) if control.cancelled.load(Ordering::SeqCst) => {
                        receipt.status = "cancelled".into();
                        return Ok(());
                    }
                    Err(error) => return Err(CapabilityError::new(error)),
                };
                let runs = transcription.runs;
                receipt.raw = runs
                    .iter()
                    .flat_map(|r| r.result["raw"].as_array().into_iter().flatten())
                    .filter_map(|v| v["text"].as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
                    .trim()
                    .to_owned();
                if receipt.raw.is_empty() {
                    return Err(CapabilityError::message(
                        "recognition produced no text; nothing inserted",
                    ));
                }
                if control.cancelled.load(Ordering::SeqCst) {
                    receipt.status = "cancelled".into();
                    return Ok(());
                }
                if !bundle.warnings.is_empty() {
                    return Err(CapabilityError::message("raw text retained for review"));
                }
                if runs.iter().flat_map(|r|r.result["raw"].as_array().into_iter().flatten()).any(|segment|segment["evidence"]["uncertain_speech"]==true){
                    return Err(CapabilityError::message("Recognition includes low-energy or uncertain speech; raw text retained for review instead of automatic insertion"));
                }
                if !transcription.initialized {
                    return Err(CapabilityError::message("staged transcription retained for review"));
                }
                let started = Instant::now();
                let transformed = tokio::select! {biased;
                    _=control.wait_cancelled()=>{receipt.status="cancelled".into();return Ok(());},
                    result=self.settings.transform(crate::settings::TransformTextInput {bundle_id:receipt.target.bundle_id.clone(),raw:receipt.raw.clone(),dry_run:false})=>result.map_err(CapabilityError::new),
                };
                receipt.timings.transform_seconds = Some(started.elapsed().as_secs_f64());
                let TransformResult {enhanced,route,failure,..}=transformed?;
                receipt.enhanced = enhanced;
                receipt.route = route;
                if let Some(failure) = failure {
                    return Err(CapabilityError::message(format!(
                        "AI transformation failed; raw text retained: {failure}"
                    )));
                }
                if control.cancelled.load(Ordering::SeqCst) {
                    receipt.status = "cancelled".into();
                    return Ok(());
                }
                let text = receipt.enhanced.as_deref().unwrap_or(&receipt.raw);
                let Some(&expires_at) = control.insert_before.get() else {
                    return Err(CapabilityError::message(
                        "key release time could not be verified; text retained for copying",
                    ));
                };
                let started = Instant::now();
                let insertion = tokio::select! {biased;
                    _=control.wait_cancelled()=>Err(CapabilityError::message("Insertion cancelled while delivery was in progress; inspect the original target before retrying. Raw text retained.")),
                    result=self.insertion.insert(&receipt.target,text,expires_at)=>result,
                };
                receipt.timings.insertion_seconds = Some(started.elapsed().as_secs_f64());
                let insertion = insertion?;
                receipt.status = if insertion.confirmed() {
                    "inserted"
                } else {
                    "insertion_unverified"
                }
                .into();
                receipt.insertion = Some(insertion);
                Ok::<_, CapabilityError>(())
            }
            .await;
            if let Err(error) = result {
                receipt.status = "retained_after_failure".into();
                receipt.failure = Some(if bundle.warnings.is_empty() {
                    error.to_string()
                } else {
                    format!("Microphone capture was incomplete; nothing was inserted: {error}")
                });
            }
        }
        receipt.timings.release_to_outcome_seconds = since_release();
        self.writes.save_dictation(&receipt).await?;
        Ok(receipt)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ShortcutEvent {
    Down {
        binding: String,
        target: InsertionTarget,
    },
    Up {
        binding: String,
        #[serde(default)]
        released_at: Option<f64>,
        /// The release instant on the clock that keeps counting during sleep.
        #[serde(default)]
        released_continuous: Option<f64>,
    },
    /// A binding was pressed but there is no usable insertion target.
    Unavailable {
        reason: String,
    },
    Cancel {
        reason: String,
    },
}
#[async_trait]
pub trait ShortcutStream: Send {
    async fn next_event(&mut self) -> Result<Option<ShortcutEvent>, CapabilityError>;
}
#[async_trait]
pub trait GlobalShortcuts: Send + Sync {
    async fn listen(
        &self,
        bindings: &[gestures::Shortcut],
    ) -> Result<Box<dyn ShortcutStream>, CapabilityError>;
    async fn listen_without_prompt(
        &self,
        _bindings: &[gestures::Shortcut],
        _microphone_uid: &str,
        _backup_microphone_uid: Option<&str>,
    ) -> Result<Box<dyn ShortcutStream>, CapabilityError> {
        Err(CapabilityError::message(
            "Silent shortcut startup is unavailable",
        ))
    }
}
pub trait DictationObserver: Send + Sync {
    /// Separate from shortcut UI events so refreshes never overwrite a recording or outcome.
    fn preload(&self, _diagnostic: PreloadDiagnostic) {}
    fn event(&self, event: Value);
}
// Dropping the listener (including caller abort) cancels its active session.
// The owned dictation task can settle retained audio/text, but cannot proceed to insertion.
struct ActiveDictation {
    control: DictationControl,
    task: tokio::task::JoinHandle<Result<DictationReceipt, DictateSpeechError>>,
}
impl Drop for ActiveDictation {
    fn drop(&mut self) {
        self.control.cancel();
    }
}
impl ActiveDictation {
    async fn cancel_and_wait(mut self) {
        self.control.cancel();
        let _ = (&mut self.task).await;
    }
}
operation_error!(ListenForDictationError,sources{Settings:crate::settings::ListShortcutsError=>"nested",Source:CapabilityError=>"source"},values{NoBindings=>"invalid_input"});
#[derive(Clone, Debug)]
enum ListenerMicrophoneMode {
    /// An explicitly supplied microphone UID (CLI override or legacy caller).
    Explicit(String),
    /// Read the current saved primary/backup pair for each hold.
    Saved,
}
pub struct DictationListener {
    shortcuts: Arc<dyn GlobalShortcuts>,
    settings: Arc<SettingsService>,
    dictation: Arc<DictationService>,
    observer: Arc<dyn DictationObserver>,
    follows_residency_owner: bool,
}
impl DictationListener {
    pub fn new(
        shortcuts: Arc<dyn GlobalShortcuts>,
        settings: Arc<SettingsService>,
        dictation: Arc<DictationService>,
        observer: Arc<dyn DictationObserver>,
    ) -> Self {
        Self {
            shortcuts,
            settings,
            dictation,
            observer,
            follows_residency_owner: false,
        }
    }
    /// For a process that already runs `keep_dictation_ready` for its library.
    pub fn following_residency_owner(mut self) -> Self {
        self.follows_residency_owner = true;
        self
    }
    // An earlier dictation has stopped recording and has not settled.
    fn busy(current: &Option<ActiveDictation>) -> bool {
        current
            .as_ref()
            .is_some_and(|active| active.control.stop.load(Ordering::SeqCst))
    }
    fn still_working(&self) {
        self.observer
            .event(json!({"state":"busy","message":"still working, not recording"}));
    }
    pub async fn run(
        &self,
        microphone_uid: String,
        stop: Arc<AtomicBool>,
    ) -> Result<(), ListenForDictationError> {
        self.run_until_shutdown(microphone_uid, stop, &AtomicBool::new(false))
            .await
    }

    /// Listen using the saved primary/backup pair, re-read for each hold.
    pub async fn run_saved(&self, stop: Arc<AtomicBool>) -> Result<(), ListenForDictationError> {
        self.run_saved_until_shutdown(stop, &AtomicBool::new(false))
            .await
    }

    pub async fn run_saved_until_shutdown(
        &self,
        stop: Arc<AtomicBool>,
        shutdown: &AtomicBool,
    ) -> Result<(), ListenForDictationError> {
        self.run_listener(ListenerMicrophoneMode::Saved, stop, shutdown, false)
            .await
    }

    /// On application quit, finish an accepted hold and refuse new holds.
    /// Explicitly disabling the listener still cancels its current hold.
    pub async fn run_until_shutdown(
        &self,
        microphone_uid: String,
        stop: Arc<AtomicBool>,
        shutdown: &AtomicBool,
    ) -> Result<(), ListenForDictationError> {
        self.run_listener(
            ListenerMicrophoneMode::Explicit(microphone_uid),
            stop,
            shutdown,
            false,
        )
        .await
    }

    pub async fn restore_until_shutdown(
        &self,
        microphone_uid: String,
        stop: Arc<AtomicBool>,
        shutdown: &AtomicBool,
    ) -> Result<(), ListenForDictationError> {
        self.run_listener(
            ListenerMicrophoneMode::Explicit(microphone_uid),
            stop,
            shutdown,
            true,
        )
        .await
    }

    /// Silent restart using the saved primary/backup pair, including backup-only.
    pub async fn restore_saved_until_shutdown(
        &self,
        stop: Arc<AtomicBool>,
        shutdown: &AtomicBool,
    ) -> Result<(), ListenForDictationError> {
        self.run_listener(ListenerMicrophoneMode::Saved, stop, shutdown, true)
            .await
    }

    async fn run_listener(
        &self,
        microphone_mode: ListenerMicrophoneMode,
        stop: Arc<AtomicBool>,
        shutdown: &AtomicBool,
        silent: bool,
    ) -> Result<(), ListenForDictationError> {
        let mut bindings = self
            .settings
            .shortcuts()
            .await
            .map_err(CapabilityError::new)?;
        // Older libraries may contain Escape. Keep it removable in Settings.
        bindings.retain(|binding| !binding.key.eq_ignore_ascii_case("escape"));
        if !bindings.iter().any(|b| b.enabled) {
            return Err(ListenForDictationError::NoBindings(
                "configure at least one enabled shortcut before listening".into(),
            ));
        }
        if stop.load(Ordering::SeqCst) || shutdown.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut events = if silent {
            bindings.retain(|binding| binding.enabled);
            SettingsService::validate_shortcuts(&bindings).map_err(CapabilityError::new)?;
            let (preferred_microphone, backup_microphone_uid) = match &microphone_mode {
                ListenerMicrophoneMode::Explicit(microphone_uid) => {
                    let backup =
                        self.settings
                            .audio_preferences()
                            .await
                            .ok()
                            .and_then(|preferences| {
                                preferences
                                    .dictation_backup_microphone(microphone_uid)
                                    .map(str::to_owned)
                            });
                    (microphone_uid.clone(), backup)
                }
                ListenerMicrophoneMode::Saved => {
                    let preferences = self
                        .settings
                        .audio_preferences()
                        .await
                        .map_err(CapabilityError::new)?;
                    let Some((preferred, backup)) = preferences.dictation_capture_microphones()
                    else {
                        return Err(CapabilityError::message(
                            "Choose a microphone in Settings → Recording.",
                        )
                        .into());
                    };
                    (preferred, backup)
                }
            };
            self.shortcuts
                .listen_without_prompt(
                    &bindings,
                    &preferred_microphone,
                    backup_microphone_uid.as_deref(),
                )
                .await?
        } else {
            self.shortcuts.listen(&bindings).await?
        };
        let (status, preload) = tokio::sync::watch::channel(None);
        let mut previous = None;
        let report = |diagnostic: PreloadDiagnostic| {
            status.send_replace(Some(diagnostic));
            // Report transitions without printing a line for every periodic refresh.
            if (diagnostic.state != crate::processing::PreloadState::Preparing
                || previous.is_none())
                && previous != Some(diagnostic.state)
            {
                self.observer.preload(diagnostic);
                previous = Some(diagnostic.state);
            }
        };
        let processing = &self.dictation.processing;
        let warmup = async {
            if self.follows_residency_owner {
                processing.follow_dictation_readiness(report).await
            } else {
                processing.keep_dictation_ready(report).await
            }
        };
        tokio::pin!(warmup);
        let mut gesture = gestures::HoldGesture::default();
        let began = std::time::Instant::now();
        let mut current: Option<ActiveDictation> = None;
        self.observer.event(json!({"state":"waiting"}));
        loop {
            if stop.load(Ordering::SeqCst) {
                if let Some(active) = current.take() {
                    active.cancel_and_wait().await;
                }
                return Ok(());
            }
            if shutdown.load(Ordering::SeqCst) && current.is_none() {
                return Ok(());
            }
            tokio::select! {
             _=&mut warmup=>unreachable!("dictation readiness is reported until listener shutdown"),
             event=events.next_event()=>{let event=match event {Ok(Some(event))=>event,other=>{if let Some(active)=current.take(){active.cancel_and_wait().await;}return Err(other.err().unwrap_or_else(||CapabilityError::message("native shortcut stream ended")).into());}};
              match event{
               ShortcutEvent::Down { .. } if shutdown.load(Ordering::SeqCst) => {},
               ShortcutEvent::Down{binding,target}=>{if Self::busy(&current){self.still_working();}else if current.is_none()&& let gestures::GestureEffect::Start(target)=gesture.down(&binding,target,began.elapsed().as_millis() as u64){let control=DictationControl{preload_at_press:*preload.borrow(),..Default::default()};let job_control=control.clone();let service=self.dictation.clone();let mode=microphone_mode.clone();let task=tokio::spawn(async move{match mode{ListenerMicrophoneMode::Explicit(uid)=>service.dictate(DictateSpeechInput{microphone_uid:uid,target},job_control).await,ListenerMicrophoneMode::Saved=>service.dictate_saved(target,job_control).await}});current=Some(ActiveDictation {control,task});self.observer.event(json!({"state":"starting","owner":binding}));}},
               ShortcutEvent::Up{binding,released_at,released_continuous}=>{if matches!(gesture.up(&binding),gestures::GestureEffect::Finish(_))&& let Some(ActiveDictation {control,..})=&current{
               let _=control.release_observed.set(Instant::now());
               if let Some(at)=released_at{let _=control.release.set(at);}
               if let Some(at)=released_continuous{let _=control.insert_before.set(at+INSERTION_WINDOW_SECONDS);}control.stop.store(true,Ordering::SeqCst);self.observer.event(json!({"state":"transcribing"}));}},
               ShortcutEvent::Unavailable{reason}=>{if Self::busy(&current){self.still_working();}else if current.is_none(){self.observer.event(json!({"state":"cancelled","reason":reason}));}},
               ShortcutEvent::Cancel{reason}=>{gesture.cancel();if let Some(ActiveDictation {control,..})=&current{control.cancel();}self.observer.event(json!({"state":"cancelled","reason":reason}));}
              }
             },
             result=async{match current.as_mut(){Some(ActiveDictation {task,..})=>task.await,None=>std::future::pending().await}}=>{
              current=None;
              gesture.cancel();
              match result {
                  Ok(Ok(receipt)) => self.observer.event(json!({"state":receipt.status,"receipt":receipt})),
                  Ok(Err(error)) => {
                      self.observer.event(json!({"state":"failed","message":error.to_string()}));
                      if shutdown.load(Ordering::SeqCst) {
                          return Err(CapabilityError::new(error).into());
                      }
                  }
                  Err(error) => {
                      self.observer.event(json!({"state":"failed","message":error.to_string()}));
                      if shutdown.load(Ordering::SeqCst) {
                          return Err(CapabilityError::new(error).into());
                      }
                  }
              }
             },
             _=tokio::time::sleep(std::time::Duration::from_millis(100))=>{if current.as_ref().is_some_and(|ActiveDictation {control,..}|!control.stop.load(Ordering::SeqCst)){let capture=self.dictation.capture_status();if capture["microphone"]["first_buffer_ready"]==true || (capture["event"]=="first_buffer" && capture["source"]=="microphone"){self.observer.event(json!({"state":"listening","capture":capture}));}}
              if matches!(gesture.tick(began.elapsed().as_millis() as u64),gestures::GestureEffect::Cancel){if let Some(ActiveDictation {control,..})=&current{control.cancel();}self.observer.event(json!({"state":"cancelled","reason":"lost_release_timeout"}));}}
            }
        }
    }
}

#[async_trait]
pub trait DictationQueries: Send + Sync {
    async fn dictations(&self) -> Result<Vec<DictationReceipt>, PersistenceError>;
    async fn dictation(&self, id: &str) -> Result<Option<DictationReceipt>, PersistenceError>;
}
operation_error!(ListDictationsError,sources{Persistence:PersistenceError=>"persistence"},values{});
operation_error!(ShowDictationError,sources{Persistence:PersistenceError=>"persistence"},values{NotFound=>"not_found"});
pub struct DictationHistoryService {
    queries: Arc<dyn DictationQueries>,
}
impl DictationHistoryService {
    pub fn new(queries: Arc<dyn DictationQueries>) -> Self {
        Self { queries }
    }
    pub async fn list(&self) -> Result<Vec<DictationReceipt>, ListDictationsError> {
        Ok(self.queries.dictations().await?)
    }
    pub async fn show(&self, id: &str) -> Result<DictationReceipt, ShowDictationError> {
        self.queries
            .dictation(id)
            .await?
            .ok_or_else(|| ShowDictationError::NotFound(id.into()))
    }
}
