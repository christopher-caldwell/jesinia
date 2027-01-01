use async_trait::async_trait;
use jesinia_application::{CapabilityError, settings::TextTransformation};
use jesinia_domain::PromptProfile;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};
#[derive(Clone, Default)]
pub struct AuthorizedCli;
#[async_trait]
impl TextTransformation for AuthorizedCli {
    async fn transform(&self, p: &PromptProfile, raw: &str) -> Result<String, CapabilityError> {
        p.validate().map_err(CapabilityError::new)?;
        if !p.enabled || !p.authorized {
            return Err(CapabilityError::message("AI route is not authorized"));
        }
        if p.uses_configured_provider() {
            return Err(CapabilityError::message(
                "This app uses the configured provider; legacy CLI rewriting cannot run it",
            ));
        }
        if raw.len() > 1024 * 1024 || p.prompt.len() > 1024 * 1024 {
            return Err(CapabilityError::message("AI text or prompt exceeds 1 MiB"));
        }
        // No shell expansion. The configured CLI receives only this prompt and raw text, never voice profiles.
        let mut child = Command::new(&p.executable)
            .args(&p.arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(CapabilityError::new)?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| CapabilityError::message("AI stdin unavailable"))?;
        let payload = format!("{}\n\n{}", p.prompt, raw);
        let mut writer = tokio::spawn(async move {
            input.write_all(payload.as_bytes()).await?;
            input.shutdown().await
        });
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| CapabilityError::message("AI stdout unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| CapabilityError::message("AI stderr unavailable"))?;
        let work = async {
            let read_out = async {
                let mut b = vec![];
                stdout
                    .take(1024 * 1024 + 1)
                    .read_to_end(&mut b)
                    .await
                    .map(|_| b)
            };
            let read_err = async {
                let mut b = vec![];
                stderr.take(65537).read_to_end(&mut b).await.map(|_| b)
            };
            let (out, err) = tokio::try_join!(read_out, read_err).map_err(CapabilityError::new)?;
            (&mut writer)
                .await
                .map_err(CapabilityError::new)?
                .map_err(CapabilityError::new)?;
            let status = child.wait().await.map_err(CapabilityError::new)?;
            if !status.success() {
                return Err(CapabilityError::message(format!(
                    "authorized CLI failed ({status}): {}",
                    String::from_utf8_lossy(&err)
                )));
            }
            if out.len() > 1024 * 1024 {
                return Err(CapabilityError::message("AI output exceeded 1 MiB"));
            }
            String::from_utf8(out).map_err(CapabilityError::new)
        };
        let result = tokio::time::timeout(Duration::from_secs(p.timeout_seconds), work).await;
        writer.abort();
        result.map_err(CapabilityError::new)?
    }
}
/// Unified transformer for dictation settings: legacy per-app CLI profiles keep
/// their isolated executable path, while new app profiles reuse the configured
/// provider/model with their explicit per-app consent.
pub struct AuthorizedDictation {
    provider: crate::meeting_cli::InstalledMeetingCli,
}

impl AuthorizedDictation {
    pub fn new(library: &std::path::Path) -> Self {
        Self {
            provider: crate::meeting_cli::InstalledMeetingCli::new(library),
        }
    }
}

#[async_trait]
impl TextTransformation for AuthorizedDictation {
    async fn transform(&self, p: &PromptProfile, raw: &str) -> Result<String, CapabilityError> {
        AuthorizedCli.transform(p, raw).await
    }

    async fn transform_configured(
        &self,
        route: &jesinia_domain::meeting_assistance::MeetingRoute,
        instructions: &str,
        raw: &str,
    ) -> Result<String, CapabilityError> {
        self.provider
            .rewrite_dictation(route, instructions, raw)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn profile() -> PromptProfile {
        PromptProfile {
            id: "p".into(),
            bundle_id: "com.example".into(),
            application_name: "Example".into(),
            enabled: true,
            prompt: "prompt".into(),
            executable: "/bin/cat".into(),
            arguments: vec![],
            route: "local".into(),
            authorized: false,
            timeout_seconds: 2,
            authorized_route: None,
        }
    }
    #[tokio::test]
    async fn legacy_cli_adapter_refuses_configured_provider_profiles() {
        let mut p = profile();
        p.authorized = true;
        p.executable.clear();
        p.prompt = "Keep it short.".into();
        p.route = PromptProfile::CONFIGURED_PROVIDER_ROUTE.into();
        p.authorized_route = Some(jesinia_domain::meeting_assistance::MeetingRoute {
            provider: jesinia_domain::meeting_assistance::MeetingProvider::Claude,
            model: "sonnet".into(),
        });
        let error = AuthorizedCli.transform(&p, "raw").await.unwrap_err();
        assert!(error.to_string().contains("configured provider"), "{error}");
    }
    #[tokio::test]
    async fn rejects_unapproved_and_executes_only_explicitly_authorized() {
        let mut p = profile();
        assert!(AuthorizedCli.transform(&p, "raw").await.is_err());
        p.authorized = true;
        assert_eq!(
            AuthorizedCli.transform(&p, "raw").await.unwrap(),
            "prompt\n\nraw"
        );
    }
    #[tokio::test]
    async fn timeout_also_bounds_a_child_that_does_not_read_stdin() {
        let mut p = profile();
        p.authorized = true;
        p.executable = "/bin/sleep".into();
        p.arguments = vec!["10".into()];
        p.timeout_seconds = 1;
        let start = std::time::Instant::now();
        assert!(
            AuthorizedCli
                .transform(&p, &"x".repeat(1024 * 1024))
                .await
                .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(4));
    }
}
