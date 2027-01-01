# Jesinia development

## Releases

The maintainer publishes through an agent. For a requested version, start at the [agent release runbook](docs/releases.md#agent-release-runbook) and follow it through public download and update verification. Build and publish from the local Apple Silicon Mac, following Smaller Talk’s release flow. Use the [Jesinia release skill](.agents/skills/jesinia-release/SKILL.md). Local signing uses the `jesinia` alias in `op-handoff` through `scripts/sign_release.sh`. The runbook covers enrollment and recovery. Use a disposable library for installer and update checks.

## Development

Use [Jesinia development](.agents/skills/jesinia-development/SKILL.md) for project implementation, integration and review. Verify the active worktree first. Linked workers and the current chat can start from different branches.

Read `docs/requirements.md`, `docs/architecture.md`, and `docs/verification.md` before substantial changes. Follow the installed current Rust Playbook. Keep Domain and Application separate, application-owned capability/Queries/Writes ports, SQLx persistence and native/model adapters outside the core. Compose at CLI/desktop entry points. Do not add HTTP, Electron, a second business core, or unrelated Smaller Talk features.

Use `scripts/cargo` (the pinned Rust toolchain), `scripts/build-app`, and `scripts/run-desktop <existing-data-root>`. Runtime state is explicitly selected. Do not silently initialize/migrate storage or install weights. SQL stays in feature-local external files; `.sqlx` is committed and SQLX_OFFLINE defaults true. Regenerate with `scripts/prepare-sql` after query/schema changes.

The original MacParakeet database and recording folders are read-only source evidence. Never rename, repair, modify or delete them. Use the source snapshot importer, never migrate a source database. Keep all audio, transcripts, embeddings, names, local databases and model weights out of Git. The `.local` directory holds current private verification receipts and enrollment clips; `.references` contains inspected upstream repositories.

## UI changes

For desktop changes use [Jesinia UI review](.agents/skills/jesinia-ui-review/SKILL.md). Exercise the requested paths in the signed app on synthetic data, inspect narrow and wide windows, and retain private evidence. For speaker work include [the repeat identification loop](.agents/skills/jesinia-ui-review/references/speaker-loop.md).

## Verification and privacy

Never invoke a remote AI route without the user's explicit configuration/authorization. Do not infer that an arbitrary CLI is local. Predictions and suggested speaker names are not verified training examples. Reprocessing must retain original results, title overrides and corrections; unresolved timing stays unresolved.

Run relevant tests and `scripts/cargo clippy --workspace --all-targets -- -D warnings`. Distinguish simulated logic, real models, real recordings, hardware and human verification. Update measured results and limitations honestly. Microphone approval, physical keyboard behavior, M3 testing and personal voice identity have not been established merely by the existing automated tests.
