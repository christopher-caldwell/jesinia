---
name: jesinia-release
description: Prepare, sign, publish, resume, or verify a Jesinia macOS release on the local Apple Silicon Mac.
---

# Jesinia releases

Use the [agent release runbook](../../../docs/releases.md#agent-release-runbook) for the requested stage. Follow it through public downloads and the updater check when the maintainer authorizes publication. For preparation or verification, stop at the requested stage.

Use the normal signing command from the repository root.

```sh
bash scripts/sign_release.sh <version>
```

It uses the `jesinia` alias in `op-handoff` with the existing 1Password signing Document. If access fails, preserve the packaged DMG and receipt. Use `op-handoff check` and `op-handoff guide signing with-file` to diagnose access before retrying. Keep signing keys and lookup files out of the handoff. Use a disposable library for installer and updater checks.
