//! CLI presentation and composition for the existing reviewed workflows.
use super::*;
use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) mod recognition;
pub(super) mod recordings;
pub(super) mod speakers;

#[derive(Debug)]
pub(super) struct ReviewRefused(pub &'static str, pub String);

impl std::fmt::Display for ReviewRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

impl std::error::Error for ReviewRefused {}

/// Some core receipts are deliberately process-local. Present and approve the
/// same receipt in this invocation, leaving stdout for the final JSON result.
async fn confirm(action: &'static str, shown: Value) -> anyhow::Result<bool> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        return Err(ReviewRefused(
            "confirmation_required",
            "Open an interactive terminal to review and confirm this operation.".into(),
        )
        .into());
    }
    tokio::task::spawn_blocking(move || {
        let mut stderr = std::io::stderr().lock();
        writeln!(stderr, "{}", serde_json::to_string_pretty(&shown)?)?;
        write!(stderr, "{action}? Type yes to confirm: ")?;
        stderr.flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        Ok(answer.trim() == "yes")
    })
    .await?
}

fn declined() -> Value {
    json!({"cancelled": true})
}

/// Let the application settle a cancelled command instead of dropping its future.
async fn cancellable<T>(
    cancel: impl FnOnce(),
    work: impl std::future::Future<Output = T>,
) -> anyhow::Result<T> {
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    tokio::pin!(work);
    tokio::select! {
        result = &mut work => Ok(result),
        _ = interrupt.recv() => {
            cancel();
            Ok(work.await)
        }
    }
}

fn stop(flag: &AtomicBool) {
    flag.store(true, Ordering::SeqCst);
}
