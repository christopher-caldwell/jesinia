//! Explicit synthetic fixture replay for the instrumented desktop only.
use super::*;

impl Workbench {
    pub(super) fn replay_fixture(&self, window: &Window, cx: &mut Context<Self>) {
        let Ok(Some(dir)) = setting() else { return };
        let Ok(marker) = std::fs::read_to_string(dir.join("replay-fixture")) else {
            return;
        };
        let [short_count, long_count] = if marker.trim().is_empty() {
            [60, 2000]
        } else if let Ok(counts) = serde_json::from_str::<[usize; 2]>(&marker) {
            counts
        } else {
            return;
        };
        let fixture = |count| {
            let key = format!("macparakeet:meeting:parakeet-ui-performance-v1-{count}");
            self.records
                .iter()
                .find(|r| r.source_key == key)
                .map(|r| r.id.clone())
        };
        let (Some(short), Some(long)) = (fixture(short_count), fixture(long_count)) else {
            return;
        };
        if self.records.len() != 2 {
            return;
        }
        cx.spawn_in(window, async move |view, cx| {
            let mut phases = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(dir.join("phase-events.jsonl"))?;
            let mut phase = |kind: &str, name: &str| {
                writeln!(
                    phases,
                    "{}",
                    json!({"kind":kind,"name":name,"at_unix_s":unix_seconds()})
                )
            };
            macro_rules! pause {
                ($ms:expr) => {
                    cx.background_executor()
                        .timer(Duration::from_millis($ms))
                        .await
                };
            }
            macro_rules! key {
                ($k:expr) => {
                    cx.update(|window, cx| {
                        window.dispatch_keystroke(Keystroke::parse($k).unwrap(), cx)
                    })?
                };
            }
            pause!(3000);
            phase("idle", "library")?;
            pause!(5000);
            phase("open", "open-short-0")?;
            view.update_in(cx, |this, window, cx| this.open(short.clone(), window, cx))?;
            pause!(1200);
            phase("idle", "settle-0")?;
            pause!(6000);
            for cycle in 1..=3 {
                phase("open", &format!("navigate-{cycle}"))?;
                for _ in 0..3 {
                    for shortcut in ["cmd-2", "cmd-3", "cmd-4", "cmd-,", "cmd-1"] {
                        key!(shortcut);
                        pause!(280);
                    }
                    view.update(cx, |this, cx| this.navigate(Area::Jobs, cx))?;
                    pause!(280);
                    key!("cmd-1");
                    pause!(280);
                }
                phase("open", &format!("open-long-{cycle}"))?;
                view.update_in(cx, |this, window, cx| this.open(long.clone(), window, cx))?;
                pause!(1800);
                phase("scroll", &format!("scroll-{cycle}"))?;
                for i in 0..32 {
                    cx.update(|window, cx| {
                        let size = window.viewport_size();
                        window.dispatch_event(
                            PlatformInput::ScrollWheel(ScrollWheelEvent {
                                position: point(size.width * 0.75, size.height * 0.7),
                                delta: ScrollDelta::Pixels(point(
                                    px(0.),
                                    px(if i % 8 < 4 { -220. } else { 220. }),
                                )),
                                ..Default::default()
                            }),
                            cx,
                        );
                    })?;
                    pause!(125);
                }
                pause!(300);
                phase("find", &format!("find-{cycle}"))?;
                key!("cmd-f");
                pause!(200);
                let keys = if marker.trim().is_empty() {
                    [
                        "i", "n", "t", "e", "r", "v", "a", "l", "space", "1", "9", "9",
                    ]
                } else {
                    [
                        "t", "h", "e", "space", "t", "i", "m", "e", "space", "f", "o", "r",
                    ]
                };
                for ch in keys {
                    key!(ch);
                    pause!(130);
                }
                pause!(400);
                key!("escape");
                pause!(450);
                phase("open", &format!("open-short-{cycle}"))?;
                view.update_in(cx, |this, window, cx| this.open(short.clone(), window, cx))?;
                pause!(1200);
                phase("idle", &format!("settle-{cycle}"))?;
                pause!(6000);
            }
            std::fs::write(dir.join("stop"), b"")?;
            pause!(800);
            cx.update(|_, cx| cx.quit())?;
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }
}
