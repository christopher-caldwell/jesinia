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

pub(super) fn claude_command(command: &mut Command) {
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
        ])
        .env("CLAUDE_CODE_DISABLE_FILE_MENTIONS", "1")
        .env("CLAUDE_CODE_DISABLE_ARTIFACT", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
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
            claude_command(command);
            // Claude uses the macOS account name for Keychain lookup.
            if let Some(user) = env::var_os("USER") {
                command.env("USER", user);
            }
            command.args(["--system-prompt", &instruction]);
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

// A failed Claude process can report the cause in an assistant envelope.
// Inspect only the structured error code, never the message or stderr.
pub(super) fn authentication_failed(output: &[u8]) -> bool {
    output.split(|b| *b == b'\n').any(|line| {
        serde_json::from_slice::<Value>(line).is_ok_and(|frame| {
            frame["type"] == "assistant" && frame["error"] == "authentication_failed"
        })
    })
}

// Only static, reviewed labels may enter errors and diagnostics. A CLI can put
// arbitrary user text even in a JSON discriminator.
#[derive(Debug, serde::Serialize, thiserror::Error)]
#[error("{reason} (event {position}, {event}, {item})")]
pub(super) struct Rejection {
    reason: &'static str,
    position: usize,
    event: &'static str,
    item: &'static str,
}

fn label(value: &Value) -> &'static str {
    const LABELS: &[&str] = &[
        "thread.started",
        "turn.started",
        "turn.completed",
        "turn.failed",
        "item.started",
        "item.updated",
        "item.completed",
        "error",
        "warning",
        "agent_message",
        "reasoning",
        "command_execution",
        "file_change",
        "mcp_tool_call",
        "web_search",
        "todo_list",
        "plan",
        "collab_tool_call",
        "image_generation",
        "context_compaction",
        "system",
        "init",
        "ui_invalidate",
        "assistant",
        "result",
        "success",
        "rate_limit_event",
        "user",
        "tool_use",
        "tool_result",
    ];
    match value.as_str() {
        Some(name) => LABELS
            .iter()
            .copied()
            .find(|known| *known == name)
            .unwrap_or("unrecognized"),
        None => "missing",
    }
}

// Codex 0.167.2 emits this as an error item before the turn when the
// default model supports Code Mode and we explicitly disable its host.
const CODE_MODE_DISABLED: &str = "Code Mode is unavailable because code-mode host is disabled. Code mode will fail closed; enable `features.code_mode_host` and install `codex-code-mode-host`.";

pub(super) fn answer(provider: MeetingProvider, bytes: &[u8]) -> Result<Value, Rejection> {
    let mut verified = false;
    let mut completed = false;
    let mut turn_started = false;
    let mut result = None;
    let mut position = 0;
    for line in bytes
        .split(|b| *b == b'\n')
        .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
    {
        position += 1;
        let frame: Value = serde_json::from_slice(line).map_err(|_| Rejection {
            reason: "The CLI returned malformed JSON.",
            position,
            event: "invalid",
            item: "missing",
        })?;
        let reject = |reason| Rejection {
            reason,
            position,
            event: label(&frame["type"]),
            item: match provider {
                MeetingProvider::Claude => label(&frame["subtype"]),
                MeetingProvider::Codex => label(&frame["item"]["type"]),
            },
        };
        let invalid_output =
            || reject("Unexpected CLI event or invalid answer. Check the CLI version and model.");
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
                    return Err(reject(
                        "Claude Code reported a hook or tool event. Text-only mode is required.",
                    ));
                }
                match (kind, subtype) {
                    // Claude 2.1.358 emits a UI refresh before its tool inventory.
                    ("system", "ui_invalidate") if !verified => {}
                    ("system", "init") if !verified => {
                        if !frame["tools"]
                            .as_array()
                            .is_some_and(|tools| tools.is_empty())
                            || !frame["mcp_servers"]
                                .as_array()
                                .is_some_and(|servers| servers.is_empty())
                        {
                            return Err(reject(
                                "Claude Code did not confirm empty tool and MCP lists. Text-only mode is required.",
                            ));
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
                        return Err(reject(
                            "Claude Code could not finish. Check CLI sign-in and model access, then try again.",
                        ));
                    }
                    _ => return Err(invalid_output()),
                }
            }
            MeetingProvider::Codex => match frame["type"].as_str() {
                Some("thread.started") if !verified => verified = true,
                Some("turn.started") if verified && !turn_started => turn_started = true,
                Some("turn.completed") if turn_started && !completed => completed = true,
                Some("turn.failed" | "error") => {
                    return Err(reject(
                        "Codex could not finish. Check CLI sign-in and model access, then try again.",
                    ));
                }
                Some("item.started" | "item.updated" | "item.completed")
                    if verified && !completed =>
                {
                    match frame["item"]["type"].as_str() {
                        Some("error")
                            if !turn_started
                                && frame["type"] == "item.completed"
                                && frame["item"]["message"] == CODE_MODE_DISABLED => {}
                        Some("error") => {
                            return Err(reject(
                                "Codex reported a CLI error. Check the model and CLI version.",
                            ));
                        }
                        Some("agent_message" | "reasoning") if !turn_started => {
                            return Err(invalid_output());
                        }
                        Some("agent_message") if frame["type"] == "item.completed" => {
                            let text = frame["item"]["text"].as_str().ok_or_else(invalid_output)?;
                            result =
                                Some(serde_json::from_str(text).map_err(|_| invalid_output())?);
                        }
                        Some("agent_message" | "reasoning") => {}
                        _ => {
                            return Err(reject(
                                "Codex returned an unsupported item. Parakeet blocked the response because it could not verify text-only mode.",
                            ));
                        }
                    }
                }
                _ => return Err(invalid_output()),
            },
        }
    }
    let incomplete = |reason| Rejection {
        reason,
        position,
        event: "end",
        item: "missing",
    };
    if !verified || !completed {
        return Err(incomplete("The CLI stream ended before completion."));
    }
    result
        .filter(Value::is_object)
        .ok_or_else(|| incomplete("The CLI did not return a JSON object."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_specific_disabled_host_notice_is_allowed_before_the_turn() {
        let notice = serde_json::json!({"type":"item.completed","item":{"type":"error","message":CODE_MODE_DISABLED}});
        let start = r#"{"type":"turn.started"}"#;
        let stream = |events: &str| {
            let output = format!(
                r#"{{"type":"thread.started"}}
{events}
{{"type":"item.completed","item":{{"type":"agent_message","text":"{{}}"}}}}
{{"type":"turn.completed"}}"#
            );
            answer(MeetingProvider::Codex, output.as_bytes())
        };
        assert_eq!(
            stream(&format!("{notice}\n{start}")).unwrap(),
            serde_json::json!({})
        );
        assert!(stream(&format!("{start}\n{notice}")).is_err());
        assert!(stream(&format!("{notice}\n{start}").replace("fail closed", "fail open")).is_err());
        assert!(stream(&notice.to_string()).is_err());
    }
}
