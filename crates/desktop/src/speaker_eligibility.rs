//! Recording-scoped evidence and model facts for speaker choices. Loading is
//! asynchronous and cached; checking a control or a click only reads what is
//! already in hand and never touches storage, a file or a model.
use super::*;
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

/// What is loaded for the recording on screen. A reply is accepted only for
/// the latest request, while that recording and transcript state remain open.
#[derive(Default)]
pub(super) struct Evidence {
    loaded: Option<Basis>,
    requested: Option<Basis>,
    links: Vec<ExampleAudioLink>,
    generation: u64,
    #[allow(dead_code)]
    error: Option<String>,
    #[cfg(test)]
    hold: Option<Arc<tokio::sync::Semaphore>>,
    #[cfg(test)]
    completed: usize,
}

impl Evidence {
    #[cfg(test)]
    pub(super) fn hold_next(&mut self, hold: Arc<tokio::sync::Semaphore>) {
        self.hold = Some(hold);
    }

    /// Drops what was loaded or asked for and makes every earlier reply stale.
    pub(super) fn reset(&mut self) {
        self.generation += 1;
        self.loaded = None;
        self.requested = None;
        self.links.clear();
        self.error = None;
    }
}

fn blocker(result: SpeakerEligibility) -> Option<Blocker> {
    result.reason().map(Blocker::SpeakerEligibility)
}

impl Workbench {
    /// Reads the model facts once if nothing has loaded them yet. This runs off
    /// the interface and never blocks a control while it is in flight.
    pub(super) fn load_voice_model_facts(&mut self, cx: &mut Context<Self>) {
        if !self.model_list.is_empty() {
            return;
        }
        let models = self.models.clone();
        let handle = self
            .runtime
            .spawn(async move { models.list().await.map_err(|error| error.to_string()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(models)) = handle.await else {
                return;
            };
            if models.is_empty() {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if this.model_list.is_empty() {
                    this.model_list = models;
                    cx.notify();
                }
            });
        })
        .detach();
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
        if self.speaker_eligibility.loaded.as_ref() == Some(&basis)
            || self.speaker_eligibility.requested.as_ref() == Some(&basis)
        {
            return;
        }
        self.speaker_eligibility.generation += 1;
        let generation = self.speaker_eligibility.generation;
        self.speaker_eligibility.loaded = None;
        self.speaker_eligibility.links.clear();
        self.speaker_eligibility.error = None;
        self.speaker_eligibility.requested = Some(basis.clone());
        let service = self.speakers.clone();
        let recording = basis.recording.clone();
        #[cfg(test)]
        let hold = self.speaker_eligibility.hold.take();
        let handle = self.runtime.spawn(async move {
            #[cfg(test)]
            if let Some(hold) = hold {
                let _ = hold.acquire().await;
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
            || self.speaker_eligibility.requested.as_ref() != Some(&basis)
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
                self.speaker_eligibility.links = links;
                self.speaker_eligibility.error = None;
            }
            // A failed read disables nothing it cannot predict.
            Err(error) => {
                self.speaker_eligibility.loaded = None;
                self.speaker_eligibility.links.clear();
                self.speaker_eligibility.error = Some(error);
            }
        }
        cx.notify();
    }

    fn voice_model_ready(&self) -> bool {
        if self.model_list.is_empty() {
            // Model facts are not read yet, so nothing is known to be missing.
            return true;
        }
        self.model_list.iter().any(|model| {
            model.detail["selected_for_embeddings"] == true
                && model.installed
                && model.verified
                && model.detail["provides_voice_embeddings"] == true
        })
    }

    #[cfg(test)]
    pub(super) fn hold_next_speaker_eligibility(&mut self, hold: Arc<tokio::sync::Semaphore>) {
        self.speaker_eligibility.hold_next(hold);
    }

    #[cfg(test)]
    pub(super) fn reset_speaker_eligibility(&mut self) {
        self.speaker_eligibility.reset();
    }

    #[cfg(test)]
    pub(super) fn speaker_eligibility_loaded(&self) -> bool {
        self.detail.as_ref().is_some_and(|detail| {
            self.speaker_eligibility.loaded.as_ref() == Some(&Basis::of(detail))
        })
    }

    #[cfg(test)]
    pub(super) fn speaker_eligibility_requested_recording(&self) -> Option<&str> {
        self.speaker_eligibility
            .requested
            .as_ref()
            .map(|basis| basis.recording.as_str())
    }

    #[cfg(test)]
    pub(super) fn speaker_eligibility_completed(&self) -> usize {
        self.speaker_eligibility.completed
    }

    fn speaker_eligibility_snapshot(&self) -> Option<EligibilitySnapshot<'_>> {
        let detail = self.detail.as_ref()?;
        let basis = Basis::of(detail);
        if self.speaker_eligibility.loaded.as_ref() != Some(&basis) {
            return None;
        }
        Some(EligibilitySnapshot::new(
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
        let snapshot = self.speaker_eligibility_snapshot()?;
        blocker(snapshot.naming(profile_id, segment_id))
    }

    pub(super) fn reassignment_eligibility_blocker(
        &self,
        profile_id: &str,
        segment_id: &str,
    ) -> Option<Blocker> {
        let snapshot = self.speaker_eligibility_snapshot()?;
        blocker(snapshot.reassignment(profile_id, segment_id))
    }

    pub(super) fn suggestion_eligibility_blocker(
        &self,
        profile_id: &str,
        segment_id: &str,
    ) -> Option<Blocker> {
        let snapshot = self.speaker_eligibility_snapshot()?;
        blocker(snapshot.suggestion_confirmation(profile_id, segment_id))
    }

    pub(super) fn group_eligibility_blocker(
        &self,
        profile_id: &str,
        segment_ids: &[String],
    ) -> Option<Blocker> {
        let snapshot = self.speaker_eligibility_snapshot()?;
        blocker(snapshot.selected_group(profile_id, segment_ids))
    }
}
