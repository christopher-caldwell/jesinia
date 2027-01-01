---
name: jesinia-development
description: Plan, implement, resume or review Jesinia changes across Rust, GPUI and local model adapters. Use for choosing the right checkout, coordinating authorized parallel work, checking submissions and verifying an integrated feature. Publishing uses jesinia-release.
---

# Jesinia development

Start in the worktree that contains the requested feature. A new chat may open on an older branch while the signed development app and newest changes live in a different worktree. Run these read-only checks from the intended checkout.

```sh
git worktree list
git status --short --branch
git log -1 --oneline
```

Read the checkout’s AGENTS.md and follow its project documents and Rust Playbook. Resolve skill paths against that checkout too. Preserve local edits and previous checkpoints. For feedback gathering or a question, investigate without implementing. For implementation, define the shortest real user journey, what must survive it, and the observable failure before editing.

- For linked work or delayed completion reports, use [worker review](references/workers.md). A local ancestry check is available even without the chat tools.
- For desktop changes use [Jesinia UI review](../jesinia-ui-review/SKILL.md) early enough to reproduce the problem and again on the integrated build. For speaker workflows use its [iteration checks](../jesinia-ui-review/references/speaker-loop.md).
- For build isolation, tests and failures use [verification](references/verification.md). Keep the receipt tied to a specific checkout, revision and build.
- For publication only when requested, use [Jesinia release](../jesinia-release/SKILL.md).

## Review the transitions

Trace a choice from the rendered control through its handler, application policy, persisted outcome and the next rendered state. Check the same decision by keyboard, alternate menu and batch route when applicable. Keep policy in the existing service, with lightweight UI eligibility and a final authoritative check before writes. Preserve the user's work when a later request supersedes an earlier one.

For background jobs distinguish accepted, running, saved, failed and cancelled. Delay one operation and try a second. Check switching recordings, cancellation, a late result, retry after a newer edit and reopen. Never use an unbounded test wait. Avoid reading an entire library or loading vectors to draw a count. Keep expensive audio verification outside the writer, then validate the source again at commit.

Report what is integrated, what was exercised and where evidence stops. A green suite covers only its assertions. Keep review and publication separate.
