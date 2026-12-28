//! Text-only Claude Code and Codex adapters for explicitly authorized meeting work.
use async_trait::async_trait;
use parakeet_application::{CapabilityError, meeting_assistance::MeetingTextGeneration};
use parakeet_domain::meeting_assistance::{MeetingProvider, MeetingRoute};
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

mod protocol;

const HELP_LIMIT: u64 = 256 * 1024;
const OUTPUT_LIMIT: u64 = 512 * 1024;
const HELP_TIMEOUT: Duration = Duration::from_secs(8);
const GENERATION_TIMEOUT: Duration = Duration::from_secs(90);

pub struct InstalledMeetingCli {
    home: Option<PathBuf>,
    search: Vec<PathBuf>,
    path: OsString,
    generation_timeout: Duration,
}
impl Default for InstalledMeetingCli {
    fn default() -> Self {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute());
        let usual = home
            .iter()
            .map(|home| home.join(".local/bin"))
            .chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
        let search: Vec<_> = usual
            .clone()
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default()))
            .filter(|path| path.is_absolute())
            .collect();
        // A signed-in native install, or a Node wrapper with Node on the standard paths.
        // Don't forward package-manager hooks or settings from the parent app.
        let path = env::join_paths(usual).unwrap_or_else(|_| OsString::from("/usr/bin:/bin"));
        Self {
            home,
            search,
            path,
            generation_timeout: GENERATION_TIMEOUT,
        }
    }
}

impl InstalledMeetingCli {
    fn executable(&self, provider: MeetingProvider) -> Result<PathBuf, CapabilityError> {
        let name = match provider {
            MeetingProvider::Claude => "claude",
            MeetingProvider::Codex => "codex",
        };
        self.search
            .iter()
            .map(|dir| dir.join(name))
            .find(|path| crate::executables::executable(path))
            .ok_or_else(|| {
                CapabilityError::message(format!(
                    "{} was not found. Install it and sign in using its CLI.",
                    provider.label()
                ))
            })
    }

    fn ensure_unmanaged(&self, provider: MeetingProvider) -> Result<(), CapabilityError> {
        let paths: &[&str] = match provider {
            MeetingProvider::Claude => &[
                "/Library/Application Support/ClaudeCode/managed-settings.json",
                "/Library/Application Support/ClaudeCode/managed-settings.d",
                "/Library/Application Support/ClaudeCode/managed-mcp.json",
                "/Library/Managed Preferences/com.anthropic.claudecode.plist",
                "/etc/claude-code",
            ],
            MeetingProvider::Codex => &[
                "/etc/codex/config.toml",
                "/etc/codex/requirements.toml",
                "/Library/Managed Preferences/com.openai.codex.plist",
            ],
        };
        let managed_path = paths.iter().map(Path::new).map(Path::symlink_metadata);
        let per_user_path = self
            .home
            .as_deref()
            .and_then(Path::file_name)
            .map(|username| {
                Path::new("/Library/Managed Preferences")
                    .join(username)
                    .join(match provider {
                        MeetingProvider::Claude => "com.anthropic.claudecode.plist",
                        MeetingProvider::Codex => "com.openai.codex.plist",
                    })
                    .symlink_metadata()
            });
        if managed_path
            .chain(per_user_path)
            .any(|result| match result {
                Ok(_) => true,
                Err(error) => error.kind() != io::ErrorKind::NotFound,
            })
        {
            return Err(CapabilityError::message(format!(
                "{} has managed configuration. The app cannot verify text-only isolation with managed settings.",
                provider.label()
            )));
        }
        Ok(())
    }

    fn command(&self, executable: &Path, directory: &Path, home: &Path) -> Command {
        let mut command = Command::new(executable);
        command
            .env_clear()
            .env("HOME", home)
            .env("PATH", &self.path)
            .env("TMPDIR", directory)
            .env("LANG", "en_US.UTF-8")
            .current_dir(directory)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    async fn verify(
        &self,
        executable: &Path,
        provider: MeetingProvider,
        directory: &Path,
    ) -> Result<(), CapabilityError> {
        self.ensure_unmanaged(provider)?;
        let mut command = self.command(executable, directory, directory);
        if provider == MeetingProvider::Codex {
            command.arg("exec");
        }
        command.arg("--help");
        let output = run(command, &[], HELP_LIMIT, HELP_TIMEOUT)
            .await
            .map_err(|_| {
                CapabilityError::message(format!(
                    "Could not check {}. Make sure the CLI starts from Terminal and is up to date.",
                    provider.label()
                ))
            })?;
        let help = String::from_utf8_lossy(&output);
        let required = protocol::required_flags(provider);
        if required.iter().any(|flag| {
            !help
                .split(|c: char| c.is_whitespace() || matches!(c, ',' | '='))
                .any(|word| word == *flag)
        }) {
            return Err(CapabilityError::message(format!(
                "Update {}. This version does not advertise the required isolation controls.",
                provider.label()
            )));
        }
        Ok(())
    }

    fn temporary_directory(&self) -> Result<tempfile::TempDir, CapabilityError> {
        tempfile::Builder::new()
            .prefix("parakeet-meeting-")
            .tempdir_in("/tmp")
            .map_err(|_| {
                CapabilityError::message(
                    "Could not create a private temporary directory for the meeting CLI.",
                )
            })
    }
}

#[async_trait]
impl MeetingTextGeneration for InstalledMeetingCli {
    async fn check(&self, provider: MeetingProvider) -> Result<(), CapabilityError> {
        let path = self.executable(provider)?;
        let directory = self.temporary_directory()?;
        self.verify(&path, provider, directory.path()).await
    }

    async fn generate(
        &self,
        route: &MeetingRoute,
        instruction: &str,
        data: &Value,
        schema: &Value,
    ) -> Result<Value, CapabilityError> {
        route.validate().map_err(CapabilityError::new)?;
        let executable = self.executable(route.provider)?;
        let home = self.home.as_ref().ok_or_else(|| {
            CapabilityError::message("The user home folder was not available to the meeting CLI.")
        })?;
        let probe_directory = self.temporary_directory()?;
        self.verify(&executable, route.provider, probe_directory.path())
            .await?;
        let directory = self.temporary_directory()?;
        let mut command = self.command(&executable, directory.path(), home);
        protocol::configure(&mut command, directory.path(), route, instruction, schema).await?;
        let prompt = serde_json::to_vec(data)
            .map_err(|_| CapabilityError::message("Could not encode the meeting text."))?;
        let output = run(command, &prompt, OUTPUT_LIMIT, self.generation_timeout).await.map_err(|error| {
            let message = match error {
                RunError::TimedOut => "The meeting CLI timed out. Check your connection and try again.",
                RunError::OutputLimit => "The meeting CLI returned too much data. Try another model.",
                RunError::Process => "The meeting CLI failed. Check CLI sign-in and model access in Terminal, then try again.",
            };
            CapabilityError::message(message)
        })?;
        protocol::answer(route.provider, &output)
    }
}

enum RunError {
    TimedOut,
    OutputLimit,
    Process,
}

/// Stop the owned process group on cancellation, pipe failure or timeout. The
/// provider is not allowed to spawn tools; the group also covers CLI wrappers.
struct ProcessGroup(Option<u32>);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0 {
            // SAFETY: the child was started as the leader of a new group.
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
    }
}

async fn run(
    mut command: Command,
    input: &[u8],
    limit: u64,
    deadline: Duration,
) -> Result<Vec<u8>, RunError> {
    if !input.is_empty() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(|_| RunError::Process)?;
    let mut group = ProcessGroup(child.id());
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().expect("piped stdout");
    let collect = async {
        let write = async {
            if let Some(mut stdin) = stdin {
                stdin
                    .write_all(input)
                    .await
                    .map_err(|_| RunError::Process)?;
                stdin.shutdown().await.map_err(|_| RunError::Process)?;
            }
            Ok(())
        };
        let read = async {
            let mut output = Vec::new();
            stdout
                .take(limit + 1)
                .read_to_end(&mut output)
                .await
                .map_err(|_| RunError::Process)?;
            if output.len() as u64 > limit {
                return Err(RunError::OutputLimit);
            }
            Ok(output)
        };
        let wait = async { child.wait().await.map_err(|_| RunError::Process) };
        let (_, output, status) = tokio::try_join!(write, read, wait)?;
        group.0 = None;
        if status.success() {
            Ok(output)
        } else {
            Err(RunError::Process)
        }
    };
    timeout(deadline, collect)
        .await
        .map_err(|_| RunError::TimedOut)?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn cli() -> (tempfile::TempDir, InstalledMeetingCli) {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cli = InstalledMeetingCli {
            home: Some(home.path().to_owned()),
            search: vec![bin],
            path: "/usr/bin:/bin".into(),
            generation_timeout: Duration::from_secs(2),
        };
        (home, cli)
    }

    fn install(cli: &InstalledMeetingCli, provider: MeetingProvider, body: &str) {
        let name = if provider == MeetingProvider::Claude {
            "claude"
        } else {
            "codex"
        };
        let binary = cli.search[0].join(name);
        let flags = protocol::required_flags(provider).join(" ");
        std::fs::write(
            &binary,
            format!("#!/bin/sh\ncase \"$*\" in *--help*) printf '%s\\n' '{flags}'; exit 0;; esac\n{body}"),
        ).unwrap();
        std::fs::set_permissions(binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    async fn request(
        cli: &InstalledMeetingCli,
        provider: MeetingProvider,
        model: &str,
    ) -> Result<Value, CapabilityError> {
        cli.generate(
            &MeetingRoute {
                provider,
                model: model.into(),
            },
            "Fixture instructions",
            &serde_json::json!({"transcript":"fixture-untrusted-text"}),
            &serde_json::json!({"type":"object"}),
        )
        .await
    }

    #[tokio::test]
    async fn isolated_claude_and_codex_commands_read_stdin_and_parse_terminal_frames() {
        let (_home, cli) = cli();
        let input = r#"
case "$PWD" in /tmp/parakeet-meeting-*|/private/tmp/parakeet-meeting-*) ;; *) exit 8;; esac
case "$*" in *fixture-untrusted-text*) exit 9;; esac
[ "$(cat)" = '{"transcript":"fixture-untrusted-text"}' ] || exit 10
"#;
        install(
            &cli,
            MeetingProvider::Claude,
            &format!(
                r#"{input}
case "$*" in *--safe-mode*--tools*--strict-mcp-config*--no-session-persistence*--settings*) ;; *) exit 11;; esac
case "$*" in *--model*) exit 12;; esac
[ "$CLAUDE_CODE_DISABLE_ARTIFACT" = 1 ] || exit 13
printf '%s\n' '{{"type":"system","subtype":"init","tools":[],"mcp_servers":[]}}' '{{"type":"result","subtype":"success","is_error":false,"result":"{{\"title\":\"Fixture title\"}}"}}'
"#
            ),
        );
        install(
            &cli,
            MeetingProvider::Codex,
            &format!(
                r#"{input}
case "$*" in exec*--ignore-user-config*--ignore-rules*--ephemeral*--sandbox\ read-only*--model\ test-model*'mcp_servers={{}}'*'features.shell_tool=false'*) ;; *) exit 11;; esac
printf '%s\n' '{{"type":"thread.started"}}' '{{"type":"turn.started"}}' '{{"type":"item.completed","item":{{"type":"agent_message","text":"{{\"title\":\"Fixture title\"}}"}}}}' '{{"type":"turn.completed"}}'
"#
            ),
        );
        for (provider, model) in [
            (MeetingProvider::Claude, ""),
            (MeetingProvider::Codex, "test-model"),
        ] {
            cli.check(provider).await.unwrap();
            assert_eq!(
                request(&cli, provider, model).await.unwrap()["title"],
                "Fixture title"
            );
        }
    }

    #[tokio::test]
    async fn rejects_tool_output_timeout_and_oversize_without_echoing_diagnostics() {
        let (_home, mut cli) = cli();
        install(
            &cli,
            MeetingProvider::Claude,
            r#"
cat >/dev/null
printf '%s\n' '{"type":"system","subtype":"init","tools":["Read"],"mcp_servers":[]}'
"#,
        );
        assert!(
            request(&cli, MeetingProvider::Claude, "")
                .await
                .unwrap_err()
                .to_string()
                .contains("honor text-only isolation")
        );
        install(
            &cli,
            MeetingProvider::Codex,
            "cat >/dev/null; head -c 600000 /dev/zero",
        );
        assert!(
            request(&cli, MeetingProvider::Codex, "")
                .await
                .unwrap_err()
                .to_string()
                .contains("too much data")
        );
        install(
            &cli,
            MeetingProvider::Codex,
            "cat >/dev/null; echo private-diagnostic >&2; sleep 30",
        );
        cli.generation_timeout = Duration::from_millis(150);
        let error = request(&cli, MeetingProvider::Codex, "")
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("timed out") && !error.contains("private-diagnostic"));
    }

    #[test]
    fn codex_rejects_tool_events_even_with_a_valid_final_message() {
        let output = br#"{"type":"thread.started"}
{"type":"item.completed","item":{"type":"command_execution"}}
{"type":"item.completed","item":{"type":"agent_message","text":"{}"}}
{"type":"turn.completed"}"#;
        assert!(protocol::answer(MeetingProvider::Codex, output).is_err());
    }
}
