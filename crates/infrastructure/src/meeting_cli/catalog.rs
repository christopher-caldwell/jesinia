//! Local suggestions only. Discovery never submits a user turn.
use super::*;

const CATALOG_LIMIT: u64 = 4 * 1024 * 1024;
const INITIALIZE: &[u8] = b"{\"type\":\"control_request\",\"request_id\":\"initialize\",\"request\":{\"subtype\":\"initialize\"}}\n";

impl InstalledMeetingCli {
    pub(super) async fn discover_models(
        &self,
        provider: MeetingProvider,
        executable: &Path,
        directory: &Path,
    ) -> Vec<String> {
        let mut command = self.command(executable, directory, directory);
        let input = match provider {
            MeetingProvider::Claude => {
                protocol::claude_command(&mut command);
                command.args(["--input-format", "stream-json"]);
                INITIALIZE
            }
            MeetingProvider::Codex => {
                // Prefer the CLI's last account catalog. --bundled is offline
                // and also works before the first successful refresh.
                if let Some(home) = &self.home {
                    let models = cached_models(&home.join(".codex/models_cache.json")).await;
                    if !models.is_empty() {
                        return models;
                    }
                }
                command.args(["debug", "models", "--bundled"]);
                &[][..]
            }
        };
        run(command, input, CATALOG_LIMIT, HELP_TIMEOUT)
            .await
            .map(|output| models(provider, &output))
            .unwrap_or_default()
    }
}

async fn cached_models(path: &Path) -> Vec<String> {
    let Ok(metadata) = tokio::fs::symlink_metadata(path).await else {
        return vec![];
    };
    if !metadata.is_file() || metadata.len() > CATALOG_LIMIT {
        return vec![];
    }
    let Ok(file) = tokio::fs::File::open(path).await else {
        return vec![];
    };
    let mut bytes = Vec::new();
    if file
        .take(CATALOG_LIMIT)
        .read_to_end(&mut bytes)
        .await
        .is_err()
    {
        return vec![];
    }
    models(MeetingProvider::Codex, &bytes)
}

fn models(provider: MeetingProvider, bytes: &[u8]) -> Vec<String> {
    let catalog = match provider {
        MeetingProvider::Codex => serde_json::from_slice::<Value>(bytes).ok(),
        MeetingProvider::Claude => bytes.split(|b| *b == b'\n').find_map(|line| {
            let mut frame = serde_json::from_slice::<Value>(line).ok()?;
            if frame["type"] != "control_response" {
                return None;
            }
            let response = frame.get_mut("response")?;
            (response["request_id"] == "initialize" && response["subtype"] == "success")
                .then(|| response["response"].take())
        }),
    };
    let Some(items) = catalog.as_ref().and_then(|v| v["models"].as_array()) else {
        return vec![];
    };
    let mut result = vec![];
    for item in items {
        let id = match provider {
            MeetingProvider::Codex if item["visibility"] == "list" => item["slug"].as_str(),
            MeetingProvider::Codex => None,
            MeetingProvider::Claude => item["resolvedModel"]
                .as_str()
                .or_else(|| item["value"].as_str()),
        };
        if let Some(id) = id.filter(|id| !id.is_empty() && *id != "default") {
            let route = MeetingRoute {
                provider,
                model: id.to_owned(),
            };
            if route.validate().is_ok() && !result.contains(&route.model) {
                result.push(route.model);
                if result.len() == 64 {
                    break;
                }
            }
        }
    }
    result
}
