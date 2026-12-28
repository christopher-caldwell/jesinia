use super::*;

pub(super) fn required_flags(provider: MeetingProvider) -> &'static [&'static str] {
    match provider {
        MeetingProvider::Claude => &[
            "--safe-mode",
            "--tools",
            "--strict-mcp-config",
            "--mcp-config",
            "--no-chrome",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--setting-sources",
            "--system-prompt",
            "--settings",
            "--output-format",
            "--model",
        ],
        MeetingProvider::Codex => &[
            "--ignore-user-config",
            "--ignore-rules",
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "--json",
            "--strict-config",
            "--output-schema",
            "--model",
        ],
    }
}

pub(super) async fn configure(
    command: &mut Command,
    directory: &Path,
    route: &MeetingRoute,
    instruction: &str,
    schema: &Value,
) -> Result<(), CapabilityError> {
    match route.provider {
        MeetingProvider::Claude => {
            let instruction = format!(
                "{instruction}\nRespond with only a JSON object matching this schema. Do not wrap it in Markdown.\n{schema}"
            );
            command
                .args([
                    "--print",
                    "--safe-mode",
                    "--tools",
                    "",
                    "--strict-mcp-config",
                    "--mcp-config",
                    r#"{"mcpServers":{}}"#,
                    "--disable-slash-commands",
                    "--no-session-persistence",
                    "--setting-sources",
                    "",
                    "--permission-mode",
                    "dontAsk",
                    "--max-turns",
                    "1",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--no-chrome",
                    "--settings",
                    r#"{"disableAllHooks":true,"autoMemoryEnabled":false,"enableArtifact":false}"#,
                    "--system-prompt",
                    &instruction,
                ])
                .env("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1")
                .env("CLAUDE_CODE_DISABLE_ARTIFACT", "1")
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
            if !route.model.is_empty() {
                command.args(["--model", &route.model]);
            }
        }
        MeetingProvider::Codex => {
            let instructions = directory.join("instructions.txt");
            let output_schema = directory.join("schema.json");
            for (path, text) in [
                (&instructions, instruction.to_owned()),
                (&output_schema, schema.to_string()),
            ] {
                tokio::fs::write(path, text).await.map_err(|_| {
                    CapabilityError::message(
                        "Could not prepare the meeting CLI's text instructions.",
                    )
                })?;
            }
            command
                .args([
                    "exec",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--ephemeral",
                    "--skip-git-repo-check",
                    "--strict-config",
                    "--sandbox",
                    "read-only",
                    "--json",
                    "--color",
                    "never",
                    "--output-schema",
                ])
                .arg(output_schema);
            if !route.model.is_empty() {
                command.args(["--model", &route.model]);
            }
            command.args(["-c", "mcp_servers={}"]);
            for (key, value) in [
                ("model_instructions_file", serde_json::json!(instructions)),
                ("developer_instructions", serde_json::json!("")),
                ("model_reasoning_effort", serde_json::json!("low")),
                ("approval_policy", serde_json::json!("never")),
                ("web_search", serde_json::json!("disabled")),
                ("project_doc_max_bytes", serde_json::json!(0)),
                ("skills.include_instructions", serde_json::json!(false)),
                ("agents.enabled", serde_json::json!(false)),
                ("tools.update_plan.enabled", serde_json::json!(false)),
                (
                    "tools.experimental_request_user_input.enabled",
                    serde_json::json!(false),
                ),
                ("include_environment_context", serde_json::json!(false)),
                ("include_permissions_instructions", serde_json::json!(false)),
                ("include_apps_instructions", serde_json::json!(false)),
                (
                    "include_collaboration_mode_instructions",
                    serde_json::json!(false),
                ),
                (
                    "suppress_unstable_features_warning",
                    serde_json::json!(true),
                ),
            ] {
                command.arg("-c").arg(format!("{key}={value}"));
            }
            for feature in [
                "shell_tool",
                "unified_exec",
                "shell_snapshot",
                "apps",
                "plugins",
                "hooks",
                "multi_agent",
                "multi_agent_v2",
                "code_mode",
                "code_mode_host",
                "browser_use",
                "computer_use",
                "image_generation",
                "view_image",
                "memories",
                "skill_search",
                "tool_suggest",
                "sleep_tool",
                "goals",
                "workspace_dependencies",
                "remote_plugin",
                "skill_mcp_dependency_install",
            ] {
                command.arg("-c").arg(format!("features.{feature}=false"));
            }
            command.args(["-c", "features.skip_host_skill_discovery=true", "-"]);
        }
    }
    Ok(())
}

pub(super) fn answer(provider: MeetingProvider, bytes: &[u8]) -> Result<Value, CapabilityError> {
    let mut verified = false;
    let mut completed = false;
    let mut result = None;
    for line in bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
    {
        let frame: Value = serde_json::from_slice(line).map_err(|_| invalid_output())?;
        match provider {
            MeetingProvider::Claude => {
                let kind = frame["type"].as_str().unwrap_or_default();
                let subtype = frame["subtype"].as_str().unwrap_or_default();
                if subtype.starts_with("hook_")
                    || frame["message"]["content"]
                        .as_array()
                        .is_some_and(|content| {
                            content.iter().any(|item| {
                                matches!(
                                    item["type"].as_str(),
                                    Some(
                                        "tool_use"
                                            | "server_tool_use"
                                            | "mcp_tool_use"
                                            | "tool_result"
                                    )
                                )
                            })
                        })
                {
                    return Err(isolation_error());
                }
                match (kind, subtype) {
                    ("system", "init") if !verified => {
                        if !frame["tools"]
                            .as_array()
                            .is_some_and(|tools| tools.is_empty())
                            || !frame["mcp_servers"]
                                .as_array()
                                .is_some_and(|servers| servers.is_empty())
                        {
                            return Err(isolation_error());
                        }
                        verified = true;
                    }
                    ("assistant" | "rate_limit_event", _) if verified && !completed => {}
                    ("result", "success")
                        if verified && !completed && frame["is_error"] == false =>
                    {
                        completed = true;
                        let text = frame["result"].as_str().ok_or_else(invalid_output)?;
                        result = Some(serde_json::from_str(text).map_err(|_| invalid_output())?);
                    }
                    ("result", _) => {
                        return Err(CapabilityError::message(
                            "Claude Code could not finish. Check CLI sign-in and model access, then try again.",
                        ));
                    }
                    _ => return Err(invalid_output()),
                }
            }
            MeetingProvider::Codex => match frame["type"].as_str() {
                Some("thread.started") if !verified => verified = true,
                Some("turn.started") if verified && !completed => {}
                Some("turn.completed") if verified && !completed => completed = true,
                Some("turn.failed" | "error") => {
                    return Err(CapabilityError::message(
                        "Codex could not finish. Check CLI sign-in and model access, then try again.",
                    ));
                }
                Some("item.started" | "item.updated" | "item.completed")
                    if verified && !completed =>
                {
                    match frame["item"]["type"].as_str() {
                        Some("agent_message") if frame["type"] == "item.completed" => {
                            let text = frame["item"]["text"].as_str().ok_or_else(invalid_output)?;
                            result =
                                Some(serde_json::from_str(text).map_err(|_| invalid_output())?);
                        }
                        Some("agent_message" | "reasoning") => {}
                        _ => return Err(isolation_error()),
                    }
                }
                _ => return Err(invalid_output()),
            },
        }
    }
    if !verified || !completed {
        return Err(invalid_output());
    }
    result.filter(Value::is_object).ok_or_else(invalid_output)
}

fn invalid_output() -> CapabilityError {
    CapabilityError::message(
        "The meeting CLI returned an invalid or incomplete result. Update the CLI or try another model.",
    )
}

fn isolation_error() -> CapabilityError {
    CapabilityError::message(
        "The meeting CLI did not honor text-only isolation. Check the installed CLI and try again.",
    )
}
