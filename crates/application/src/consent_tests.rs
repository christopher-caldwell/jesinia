use super::*;
use crate::settings::*;
use jesinia_domain::gestures::Shortcut;
use jesinia_domain::meeting_assistance::{MeetingProvider, MeetingRoute};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};
#[derive(Default)]
struct Store(Mutex<Vec<PromptProfile>>, Mutex<Option<MeetingRoute>>);
#[async_trait]
impl SettingsQueries for Store {
    async fn prompts(&self) -> Result<Vec<PromptProfile>, PersistenceError> {
        Ok(self.0.lock().unwrap().clone())
    }
    async fn shortcuts(&self) -> Result<Vec<Shortcut>, PersistenceError> {
        Ok(vec![])
    }
    async fn read_audio_preferences(&self) -> Result<AudioPreferences, PersistenceError> {
        Ok(AudioPreferences::default())
    }
    async fn configured_rewrite_route(&self) -> Result<Option<MeetingRoute>, PersistenceError> {
        Ok(self.1.lock().unwrap().clone())
    }
}
#[async_trait]
impl SettingsWrites for Store {
    async fn save_prompt(&self, p: &PromptProfile) -> Result<(), PersistenceError> {
        let mut prompts = self.0.lock().unwrap();
        if let Some(existing) = prompts.iter_mut().find(|prompt| prompt.id == p.id) {
            *existing = p.clone();
        } else {
            prompts.push(p.clone());
        }
        Ok(())
    }
    async fn replace_shortcuts(&self, _: &[Shortcut]) -> Result<(), PersistenceError> {
        Ok(())
    }
}
#[derive(Default)]
struct Failure(AtomicUsize);
#[async_trait]
impl TextTransformation for Failure {
    async fn transform(&self, _: &PromptProfile, _: &str) -> Result<String, CapabilityError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(CapabilityError::message("deliberate failure"))
    }
}
fn profile() -> PromptProfile {
    PromptProfile {
        id: "p".into(),
        bundle_id: "com.example.target".into(),
        application_name: "Fixture".into(),
        enabled: true,
        prompt: "explicit test".into(),
        executable: "/bin/cat".into(),
        arguments: vec![],
        route: "local".into(),
        authorized: false,
        timeout_seconds: 5,
    }
}
fn input(bundle: &str, dry_run: bool) -> TransformTextInput {
    TransformTextInput {
        bundle_id: bundle.into(),
        raw: "Retain this original speech".into(),
        dry_run,
    }
}
#[tokio::test]
async fn unauthorized_wrong_target_and_dry_run_never_execute() {
    let store = Arc::new(Store::default());
    let adapter = Arc::new(Failure::default());
    let service = SettingsService::new(store.clone(), store.clone(), adapter.clone());
    store.0.lock().unwrap().push(profile());
    let r = service
        .transform(input("com.example.target", false))
        .await
        .unwrap();
    assert!(r.route.is_none());
    assert!(r.enhanced.is_none());
    store.0.lock().unwrap()[0].authorized = true;
    service
        .transform(input("com.example.other", false))
        .await
        .unwrap();
    service
        .transform(input("com.example.target", true))
        .await
        .unwrap();
    assert_eq!(adapter.0.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn failed_authorized_transformation_preserves_raw_text() {
    let store = Arc::new(Store::default());
    let adapter = Arc::new(Failure::default());
    let mut p = profile();
    p.authorized = true;
    store.0.lock().unwrap().push(p);
    let service = SettingsService::new(store.clone(), store, adapter.clone());
    let r = service
        .transform(input("com.example.target", false))
        .await
        .unwrap();
    assert_eq!(r.raw, "Retain this original speech");
    assert!(r.enhanced.is_none());
    assert!(r.failure.as_deref().unwrap().contains("deliberate failure"));
    assert_eq!(adapter.0.load(Ordering::SeqCst), 1);
}

#[derive(Default)]
struct Spy {
    legacy: AtomicUsize,
    configured: Mutex<Vec<(MeetingRoute, String, String)>>,
}
#[async_trait]
impl TextTransformation for Spy {
    async fn transform(&self, _: &PromptProfile, _: &str) -> Result<String, CapabilityError> {
        self.legacy.fetch_add(1, Ordering::SeqCst);
        Ok("legacy output".into())
    }
    async fn transform_configured(
        &self,
        route: &MeetingRoute,
        instructions: &str,
        raw: &str,
    ) -> Result<String, CapabilityError> {
        self.configured.lock().unwrap().push((
            route.clone(),
            instructions.to_owned(),
            raw.to_owned(),
        ));
        Ok(format!("rewritten: {raw}"))
    }
}
#[tokio::test]
async fn configured_app_rewrites_reuse_the_authorized_route_only_with_explicit_app_consent() {
    assert_eq!(
        DICTATION_REWRITE_DESCRIPTION,
        "Rewrite your dictation in targeted apps using custom instructions"
    );
    let store = Arc::new(Store::default());
    let spy = Arc::new(Spy::default());
    let service = SettingsService::new(store.clone(), store.clone(), spy.clone());
    let app = |id: Option<&str>, bundle_id: &str, instructions: &str, authorized: bool| {
        DictationAppInput {
            id: id.map(str::to_owned),
            bundle_id: bundle_id.into(),
            application_name: "Example".into(),
            instructions: instructions.into(),
            authorized,
        }
    };
    // No configured provider/model yet: authorizing is refused before any send.
    let error = service
        .save_dictation_app(app(None, "com.example.mail", "Keep it short.", true))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), "invalid_input");
    let route = MeetingRoute {
        provider: MeetingProvider::Claude,
        model: "sonnet".into(),
    };
    *store.1.lock().unwrap() = Some(route.clone());
    let profile = service
        .save_dictation_app(app(None, "com.example.mail", " Keep it short. ", true))
        .await
        .unwrap();
    assert_eq!(profile.route, PromptProfile::CONFIGURED_PROVIDER_ROUTE);
    assert_eq!(profile.executable, "");
    assert!(profile.arguments.is_empty());
    assert_eq!(profile.prompt, "Keep it short.");
    assert!(profile.authorized && profile.enabled && profile.permits("com.example.mail"));
    let duplicate = service
        .save_dictation_app(app(None, "com.example.mail", "Other.", true))
        .await
        .unwrap_err();
    assert_eq!(duplicate.kind(), "conflict");
    let result = service
        .transform(TransformTextInput {
            bundle_id: "com.example.mail".into(),
            raw: "hello there".into(),
            dry_run: false,
        })
        .await
        .unwrap();
    assert_eq!(result.enhanced.as_deref(), Some("rewritten: hello there"));
    assert_eq!(result.route.as_deref(), Some("configured"));
    assert_eq!(result.profile_id.as_deref(), Some(profile.id.as_str()));
    assert_eq!(spy.legacy.load(Ordering::SeqCst), 0);
    {
        let calls = spy.configured.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, route);
        assert_eq!(calls[0].1, "Keep it short.");
        assert_eq!(calls[0].2, "hello there");
    }
    // Dry run resolves the app and configured route without sending.
    let dry = service
        .transform(TransformTextInput {
            bundle_id: "com.example.mail".into(),
            raw: "hello there".into(),
            dry_run: true,
        })
        .await
        .unwrap();
    assert!(dry.enhanced.is_none() && dry.failure.is_none());
    assert_eq!(spy.configured.lock().unwrap().len(), 1);
    // A disabled app never sends and is not an error.
    let draft = service
        .save_dictation_app(app(None, "com.example.notes", "Tidy.", false))
        .await
        .unwrap();
    assert!(!draft.authorized && !draft.permits("com.example.notes"));
    let inactive = service
        .transform(TransformTextInput {
            bundle_id: "com.example.notes".into(),
            raw: "words".into(),
            dry_run: false,
        })
        .await
        .unwrap();
    assert!(inactive.enhanced.is_none() && inactive.failure.is_none());
    assert_eq!(spy.configured.lock().unwrap().len(), 1);
    // Losing the configured route keeps raw text and does not call the provider.
    *store.1.lock().unwrap() = None;
    let unavailable = service
        .transform(TransformTextInput {
            bundle_id: "com.example.mail".into(),
            raw: "hello there".into(),
            dry_run: false,
        })
        .await
        .unwrap();
    assert!(unavailable.enhanced.is_none());
    assert!(
        unavailable
            .failure
            .as_deref()
            .unwrap()
            .contains("Choose and authorize")
    );
    assert_eq!(spy.configured.lock().unwrap().len(), 1);
    // Revoking per-app consent stops rewriting even when the route returns.
    *store.1.lock().unwrap() = Some(route);
    service.revoke(&profile.id).await.unwrap();
    let revoked = service
        .transform(TransformTextInput {
            bundle_id: "com.example.mail".into(),
            raw: "hello there".into(),
            dry_run: false,
        })
        .await
        .unwrap();
    assert!(revoked.enhanced.is_none() && revoked.failure.is_none());
    assert_eq!(spy.configured.lock().unwrap().len(), 1);
    // Custom instructions are bounded plain text.
    let long = "a".repeat(4001);
    for instructions in ["", long.as_str(), "line\0break"] {
        let error = service
            .save_dictation_app(app(None, "com.example.bad", instructions, false))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "invalid_input");
    }
}
