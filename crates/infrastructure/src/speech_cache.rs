use parakeet_application::DictationResidency;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

pub const IDLE_TTL: Duration = Duration::from_secs(60);
pub struct Cached<T> {
    pub key: String,
    pub model: T,
    pub last_used: Instant,
}
pub enum AsrContext {
    Whisper(whisper_rs::WhisperContext),
    Parakeet(Box<parakeet_rs::ParakeetTDT>),
}
pub enum EmbeddingContext {
    Wespeaker(speakrs::inference::EmbeddingModel),
    RedimNet(crate::redimnet::RedimNet),
}
#[derive(Default)]
pub struct SpeechCache {
    pub asr: Mutex<Option<Cached<AsrContext>>>,
    pub embedding: Mutex<Option<Cached<EmbeddingContext>>>,
    cleanup_started: AtomicBool,
    /// The dictation model and how long to keep it, once something has said.
    residency: Mutex<Option<(String, DictationResidency)>>,
    pub whisper_idle_evictions: AtomicU64,
    pub asr_idle_evictions: AtomicU64,
}
/// Cache keys begin with the model ID.
pub fn holds_model(key: &str, model: &str) -> bool {
    key.split(':').next() == Some(model)
}
impl SpeechCache {
    /// How long an ASR context may sit unused; `None` keeps it.
    pub fn idle_limit(&self, key: &str) -> Option<Duration> {
        match self.residency.lock().ok().as_deref() {
            Some(Some((model, residency))) if holds_model(key, model) => residency.idle_timeout(),
            _ => Some(IDLE_TTL),
        }
    }
    /// Returns a context that dictation no longer selects, so that the caller
    /// can drop it. A busy slot is left to the sweep.
    pub fn set_residency(
        &self,
        model: &str,
        residency: DictationResidency,
    ) -> Option<Cached<AsrContext>> {
        let previous = self
            .residency
            .lock()
            .ok()?
            .replace((model.to_owned(), residency));
        let (previous, _) = previous.filter(|(previous, _)| previous != model)?;
        let mut slot = self.asr.try_lock().ok()?;
        slot.take_if(|cached| holds_model(&cached.key, &previous))
    }
    pub fn start_cleanup(this: &Arc<Self>) {
        if this.cleanup_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(this);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                let Some(cache) = weak.upgrade() else { break };
                let _ = tokio::task::spawn_blocking(move || {
                    // Never wait for inference, and drop SDK resources off the UI
                    // thread and outside the cache locks.
                    let asr = cache.asr.try_lock().ok().and_then(|mut slot| {
                        let limit = cache.idle_limit(&slot.as_ref()?.key);
                        take_expired(&mut slot, limit, Instant::now())
                    });
                    if matches!(asr.as_ref().map(|c| &c.model), Some(AsrContext::Whisper(_))) {
                        cache.whisper_idle_evictions.fetch_add(1, Ordering::Relaxed);
                    }
                    if asr.is_some() {
                        cache.asr_idle_evictions.fetch_add(1, Ordering::Relaxed);
                    }
                    let embedding = cache.embedding.try_lock().ok().and_then(|mut slot| {
                        take_expired(&mut slot, Some(IDLE_TTL), Instant::now())
                    });
                    drop((asr, embedding));
                })
                .await;
            }
        });
    }
}
fn take_expired<T>(
    slot: &mut Option<Cached<T>>,
    limit: Option<Duration>,
    now: Instant,
) -> Option<Cached<T>> {
    let limit = limit?;
    slot.take_if(|cached| now.saturating_duration_since(cached.last_used) >= limit)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn expires(limit: Option<Duration>, idle_seconds: u64) -> bool {
        let used = Instant::now();
        let mut slot = Some(Cached {
            key: "fixture".into(),
            model: (),
            last_used: used,
        });
        let now = used + Duration::from_secs(idle_seconds);
        let taken = take_expired(&mut slot, limit, now).is_some();
        assert_eq!(slot.is_none(), taken);
        taken
    }

    #[test]
    fn residency_decides_expiry_from_the_last_use() {
        let cache = SpeechCache::default();
        let key = "whisper-base.en:revision:{}";
        // No owner: the plain idle timeout.
        assert_eq!(cache.idle_limit(key), Some(IDLE_TTL));
        for (residency, kept, released) in [
            (DictationResidency::SaveMemory, 59, Some(60)),
            (DictationResidency::TenMinutes, 599, Some(600)),
            (DictationResidency::Always, 86_400, None),
        ] {
            cache.set_residency("whisper-base.en", residency);
            let limit = cache.idle_limit(key);
            assert!(!expires(limit, kept), "{residency:?}");
            if let Some(released) = released {
                assert!(expires(limit, released), "{residency:?}");
            }
            // Another model in the slot, such as a file's, keeps the usual timeout.
            assert_eq!(cache.idle_limit("whisper-small.en:r:{}"), Some(IDLE_TTL));
        }
        // A model that is no longer selected returns to the usual timeout.
        cache.set_residency("whisper-small.en", DictationResidency::Always);
        assert!(expires(cache.idle_limit(key), 60));
    }
}
