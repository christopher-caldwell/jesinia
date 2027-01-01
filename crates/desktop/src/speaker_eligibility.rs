//! Recording-scoped evidence and model facts for speaker choices. Loading is
//! asynchronous and cached; checking a control or a click only reads what is
//! already in hand and never touches storage, a file or a model.
use super::*;
use crate::availability::Gate;
use jesinia_application::speakers::{
    EligibilitySetup, EligibilitySnapshot, ExampleAudioLink, SpeakerEligibility,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Basis {
    recording: String,
    revision: i64,
    corrections: usize,
}

impl Basis {
    fn of(detail: &reader::Document) -> Self {
        Self {
            recording: detail.recording.id.clone(),
            revision: detail.transcript_revision,
            corrections: detail.corrections.len(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ModelState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed,
}

/// What is loaded for the recording on screen. A reply is accepted only for
/// the latest request, while that recording and transcript state remain open.
#[derive(Default)]
pub(super) struct Evidence {
    request: Option<Basis>,
    loaded: Option<Basis>,
    failed: Option<Basis>,
    links: Vec<ExampleAudioLink>,
    generation: u64,
    error: Option<String>,
    model: ModelState,
    model_error: Option<String>,
    model_generation: u64,
    #[cfg(test)]
    hold: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    fail_next: bool,
    #[cfg(test)]
    completed: usize,
    #[cfg(test)]
    model_hold: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    model_fail_next: bool,
    #[cfg(test)]
    model_completed: usize,
}

impl Evidence {
    #[cfg(test)]
    pub(super) fn hold_next(&mut self, hold: Arc<tokio::sync::Semaphore>) {
        self.hold = Some(hold);
    }

    #[cfg(test)]
    pub(super) fn fail_next(&mut self) {
        self.fail_next = true;
    }

    #[cfg(test)]
    pub(super) fn hold_next_model(&mut self, hold: Arc<tokio::sync::Semaphore>) {
        self.model_hold = Some(hold);
    }

    #[cfg(test)]
    pub(super) fn fail_next_model(&mut self) {
        self.model_fail_next = true;
    }

    /// Drops what was loaded or asked for and makes every earlier reply stale.
    pub(super) fn reset(&mut self) {
        self.generation += 1;
        self.request = None;
        self.loaded = None;
        self.failed = None;
        self.links.clear();
        self.error = None;
    }

    fn evidence_loaded(&self, basis: &Basis) -> bool {
        self.loaded.as_ref() == Some(basis)
    }

    fn evidence_failed(&self, basis: &Basis) -> bool {
        self.failed.as_ref() == Some(basis)
    }
}

fn blocker(result: SpeakerEligibility) -> Option<Blocker> {
    result.reason().map(Blocker::SpeakerEligibility)
}

impl Workbench {
    /// Reads the model facts once. Reopening a recording or drawing controls
    /// never reloads them; a failed read needs its visible retry.
    pub(super) fn load_voice_model_facts(&mut self, cx: &mut Context<Self>) {
        if self.speaker_eligibility.model != ModelState::Idle {
            return;
        }
        self.start_voice_model_load(cx);
    }

    fn start_voice_model_load(&mut self, cx: &mut Context<Self>) {
        self.speaker_eligibility.model_generation += 1;
        let generation = self.speaker_eligibility.model_generation;
        self.speaker_eligibility.model = ModelState::Loading;
        self.speaker_eligibility.model_error = None;
        let models = self.models.clone();
        #[cfg(test)]
        let hold = self.speaker_eligibility.model_hold.take();
        #[cfg(test)]
        let fail_next = std::mem::take(&mut self.speaker_eligibility.model_fail_next);
        let handle = self.runtime.spawn(async move {
            #[cfg(test)]
            if let Some(hold) = hold {
                let _ = hold.acquire().await;
            }
            #[cfg(test)]
            if fail_next {
                return Err("synthetic model catalog read failure".into());
            }
            models.list().await.map_err(|error| error.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.unwrap_or_else(|error| Err(error.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.receive_voice_model_facts(generation, result, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn receive_voice_model_facts(
        &mut self,
        generation: u64,
        result: Result<Vec<ModelInfo>, String>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        {
            self.speaker_eligibility.model_completed += 1;
        }
        if generation != self.speaker_eligibility.model_generation {
            return;
        }
        match result {
            Ok(models) => {
                self.speaker_eligibility.model = ModelState::Ready;
                self.speaker_eligibility.model_error = None;
                self.model_list = models;
            }
            Err(error) => {
                self.speaker_eligibility.model = ModelState::Failed;
                self.speaker_eligibility.model_error = Some(error);
            }
        }
        cx.notify();
    }

    /// Settings already read the catalog, so speaker setup can use those facts
    /// without another model check.
    pub(super) fn note_voice_model_facts(&mut self, models: Vec<ModelInfo>) {
        self.speaker_eligibility.model_generation += 1;
        self.speaker_eligibility.model = ModelState::Ready;
        self.speaker_eligibility.model_error = None;
        self.model_list = models;
    }

    /// Reads the recording's saved-example links when the open transcript state
    /// changes. The reply carries its recording, basis and generation.
    pub(super) fn follow_speaker_eligibility(&mut self, cx: &mut Context<Self>) {
        if self.area != Area::Library {
            return;
        }
        let Some(detail) = &self.detail else {
            return;
        };
        let basis = Basis::of(detail);
        if self.speaker_eligibility.evidence_loaded(&basis)
            || self.speaker_eligibility.evidence_failed(&basis)
            || self.speaker_eligibility.request.as_ref() == Some(&basis)
        {
            return;
        }
        self.speaker_eligibility.generation += 1;
        let generation = self.speaker_eligibility.generation;
        self.speaker_eligibility.request = Some(basis.clone());
        self.speaker_eligibility.loaded = None;
        self.speaker_eligibility.failed = None;
        self.speaker_eligibility.links.clear();
        self.speaker_eligibility.error = None;
        let service = self.speakers.clone();
        let recording = basis.recording.clone();
        #[cfg(test)]
        let hold = self.speaker_eligibility.hold.take();
        #[cfg(test)]
        let fail_next = std::mem::take(&mut self.speaker_eligibility.fail_next);
        let handle = self.runtime.spawn(async move {
            #[cfg(test)]
            if let Some(hold) = hold {
                let _ = hold.acquire().await;
            }
            #[cfg(test)]
            if fail_next {
                return Err("synthetic saved-example read failure".into());
            }
            service
                .example_audio_links(&recording)
                .await
                .map_err(|error| error.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.unwrap_or_else(|error| Err(error.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.receive_speaker_eligibility(generation, basis, result, cx);
            });
        })
        .detach();
    }

    fn receive_speaker_eligibility(
        &mut self,
        generation: u64,
        basis: Basis,
        result: Result<Vec<ExampleAudioLink>, String>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        {
            self.speaker_eligibility.completed += 1;
        }
        if generation != self.speaker_eligibility.generation
            || self.speaker_eligibility.request.as_ref() != Some(&basis)
        {
            return;
        }
        let current = self.detail.as_ref().map(Basis::of);
        if current.as_ref() != Some(&basis)
            || self.requested_recording.as_deref() != Some(basis.recording.as_str())
        {
            return;
        }
        match result {
            Ok(links) => {
                self.speaker_eligibility.loaded = Some(basis);
                self.speaker_eligibility.failed = None;
                self.speaker_eligibility.links = links;
                self.speaker_eligibility.error = None;
            }
            Err(error) => {
                self.speaker_eligibility.loaded = None;
                self.speaker_eligibility.failed = Some(basis);
                self.speaker_eligibility.links.clear();
                self.speaker_eligibility.error = Some(error);
            }
        }
        cx.notify();
    }

    pub(super) fn retry_speaker_eligibility(&mut self, cx: &mut Context<Self>) {
        let model_failed = self.speaker_eligibility.model == ModelState::Failed;
        let evidence_failed = self.detail.as_ref().is_some_and(|detail| {
            let basis = Basis::of(detail);
            self.speaker_eligibility.evidence_failed(&basis)
        });
        if model_failed {
            self.start_voice_model_load(cx);
        }
        if evidence_failed {
            self.speaker_eligibility.reset();
            self.follow_speaker_eligibility(cx);
        }
        cx.notify();
    }

    fn voice_model_ready(&self) -> bool {
        self.model_list.iter().any(|model| {
            model.detail["selected_for_embeddings"] == true
                && model.installed
                && model.verified
                && model.detail["provides_voice_embeddings"] == true
        })
    }

    fn speaker_eligibility_facts_blocker(&self) -> Option<Blocker> {
        match self.speaker_eligibility.model {
            ModelState::Idle | ModelState::Loading => return Some(Blocker::CheckingVoiceModel),
            ModelState::Failed => return Some(Blocker::VoiceModelCheckFailed),
            ModelState::Ready => {}
        }
        let Some(detail) = self.detail.as_ref() else {
            return Some(Blocker::LoadingTranscript);
        };
        if self.requested_recording.as_deref() != Some(detail.recording.id.as_str()) {
            return Some(Blocker::LoadingTranscript);
        }
        let basis = Basis::of(detail);
        if self.speaker_eligibility.evidence_loaded(&basis) {
            return None;
        }
        if self.speaker_eligibility.evidence_failed(&basis) {
            return Some(Blocker::SpeakerEvidenceFailed);
        }
        Some(Blocker::SpeakerEvidenceLoading)
    }

    fn eligibility_snapshot(&self) -> Result<EligibilitySnapshot<'_>, Blocker> {
        if let Some(blocker) = self.speaker_eligibility_facts_blocker() {
            return Err(blocker);
        }
        let detail = self.detail.as_ref().ok_or(Blocker::LoadingTranscript)?;
        let basis = Basis::of(detail);
        if !self.speaker_eligibility.evidence_loaded(&basis) {
            return Err(Blocker::SpeakerEvidenceLoading);
        }
        Ok(EligibilitySnapshot::new(
            detail,
            &self.profiles,
            &self.speaker_eligibility.links,
            EligibilitySetup {
                voice_model_ready: self.voice_model_ready(),
            },
        ))
    }

    pub(super) fn naming_eligibility_blocker(
        &self,
        profile_id: &str,
        segment_id: &str,
    ) -> Option<Blocker> {
        match self.eligibility_snapshot() {
            Ok(snapshot) => blocker(snapshot.naming(profile_id, segment_id)),
            Err(blocker) => Some(blocker),
        }
    }

    pub(super) fn reassignment_eligibility_blocker(
        &self,
        profile_id: &str,
        segment_id: &str,
    ) -> Option<Blocker> {
        match self.eligibility_snapshot() {
            Ok(snapshot) => blocker(snapshot.reassignment(profile_id, segment_id)),
            Err(blocker) => Some(blocker),
        }
    }

    pub(super) fn suggestion_eligibility_blocker(
        &self,
        profile_id: &str,
        segment_id: &str,
    ) -> Option<Blocker> {
        match self.eligibility_snapshot() {
            Ok(snapshot) => blocker(snapshot.suggestion_confirmation(profile_id, segment_id)),
            Err(blocker) => Some(blocker),
        }
    }

    pub(super) fn group_eligibility_blocker(
        &self,
        profile_id: &str,
        segment_ids: &[String],
    ) -> Option<Blocker> {
        match self.eligibility_snapshot() {
            Ok(snapshot) => blocker(snapshot.selected_group(profile_id, segment_ids)),
            Err(blocker) => Some(blocker),
        }
    }

    fn eligibility_failure_message(&self) -> Option<String> {
        let model_failed = self.speaker_eligibility.model == ModelState::Failed;
        let evidence_failed = self.detail.as_ref().is_some_and(|detail| {
            let basis = Basis::of(detail);
            self.speaker_eligibility.evidence_failed(&basis)
        });
        let mut message = match (model_failed, evidence_failed) {
            (true, true) => {
                "Jesinia couldn’t check the voice model or this recording’s saved voice examples."
                    .to_owned()
            }
            (true, false) => "Jesinia couldn’t check the voice model.".to_owned(),
            (false, true) => {
                "Jesinia couldn’t check this recording’s saved voice examples.".to_owned()
            }
            (false, false) => return None,
        };
        let detail = if model_failed {
            self.speaker_eligibility.model_error.as_deref()
        } else {
            self.speaker_eligibility.error.as_deref()
        };
        if let Some(detail) = detail
            && !detail.is_empty()
        {
            message.push(' ');
            message.push_str(detail);
        }
        Some(message)
    }

    /// A visible reason and retry beside speaker choices when a background read
    /// failed. There is one control in each place a choice can be made.
    pub(super) fn speaker_eligibility_failure_notice(
        &self,
        id: &'static str,
        retry_id: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let message = self.eligibility_failure_message()?;
        Some(
            div()
                .debug_selector(move || id.into())
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .items_start()
                .gap_1()
                .child(
                    caption(message)
                        .min_w_0()
                        .whitespace_normal()
                        .text_color(rgb(WARNING)),
                )
                .child(
                    button(retry_id, "Check again")
                        .debug_selector(move || retry_id.into())
                        .on_click(cx.listener(|this, _, _, cx| this.retry_speaker_eligibility(cx))),
                ),
        )
    }

    /// Speaker eligibility blocks expose the same short reason while focused by
    /// keyboard, not only on hover or to accessibility clients.
    pub(super) fn eligibility_gated<C: Gate>(
        &self,
        id: impl Into<ElementId>,
        control: C,
        blocker: Option<Blocker>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if blocker.is_some() {
            let id = id.into();
            let key = id.to_string();
            let handle = {
                let mut handles = self.eligibility_focus.borrow_mut();
                if let Some(handle) = handles.get(&key) {
                    handle.clone()
                } else {
                    let handle = cx.focus_handle().tab_stop(true).tab_index(0);
                    handles.insert(key.clone(), handle.clone());
                    handle
                }
            };
            let focused = self.eligibility_focused.borrow().as_deref() == Some(key.as_str());
            crate::availability::gated_with_focus(id, control, blocker, Some((handle, focused)))
        } else {
            crate::availability::gated(id, control, blocker)
        }
    }

    pub(super) fn sync_eligibility_focus(&self, window: &Window) {
        let focused = self
            .eligibility_focus
            .borrow()
            .iter()
            .find_map(|(id, handle)| handle.is_focused(window).then(|| id.clone()));
        *self.eligibility_focused.borrow_mut() = focused;
    }

    #[cfg(test)]
    pub(super) fn hold_next_speaker_eligibility(&mut self, hold: Arc<tokio::sync::Semaphore>) {
        self.speaker_eligibility.hold_next(hold);
    }

    #[cfg(test)]
    pub(super) fn fail_next_speaker_eligibility(&mut self) {
        self.speaker_eligibility.fail_next();
    }

    #[cfg(test)]
    pub(super) fn hold_next_voice_model_facts(&mut self, hold: Arc<tokio::sync::Semaphore>) {
        self.speaker_eligibility.hold_next_model(hold);
    }

    #[cfg(test)]
    pub(super) fn fail_next_voice_model_facts(&mut self) {
        self.speaker_eligibility.fail_next_model();
    }

    #[cfg(test)]
    pub(super) fn reset_speaker_eligibility(&mut self) {
        self.speaker_eligibility.reset();
    }

    #[cfg(test)]
    pub(super) fn reload_voice_model_facts_for_test(&mut self, cx: &mut Context<Self>) {
        self.speaker_eligibility.model = ModelState::Idle;
        self.speaker_eligibility.model_error = None;
        self.load_voice_model_facts(cx);
    }

    #[cfg(test)]
    pub(super) fn speaker_eligibility_loaded(&self) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|detail| self.speaker_eligibility.evidence_loaded(&Basis::of(detail)))
    }

    #[cfg(test)]
    pub(super) fn speaker_eligibility_settled(&self) -> bool {
        let Some(detail) = self.detail.as_ref() else {
            return true;
        };
        let model_settled = matches!(
            self.speaker_eligibility.model,
            ModelState::Ready | ModelState::Failed
        );
        model_settled
            && (self.area != Area::Library || {
                let basis = Basis::of(detail);
                self.speaker_eligibility.evidence_loaded(&basis)
                    || self.speaker_eligibility.evidence_failed(&basis)
            })
    }

    #[cfg(test)]
    pub(super) fn speaker_eligibility_requested_recording(&self) -> Option<&str> {
        self.speaker_eligibility
            .request
            .as_ref()
            .map(|basis| basis.recording.as_str())
    }

    #[cfg(test)]
    pub(super) fn speaker_eligibility_completed(&self) -> usize {
        self.speaker_eligibility.completed
    }

    #[cfg(test)]
    pub(super) fn voice_model_facts_completed(&self) -> usize {
        self.speaker_eligibility.model_completed
    }
}
