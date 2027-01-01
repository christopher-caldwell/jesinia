# Reviewing parallel changes

Use linked workers only within the user's delegation instructions. Keep their requested provider, model, effort and permissions. If the provider fails, check the saved selection, actual turn start and any preflight failure separately. A catalog lookup naming a model does not prove a turn ran on it. Preserve failed edits before recovery. A paused chat may occupy a slot.

## Assignment

Record the integration branch and full base SHA. Split independent changes by owned files or contract. For example, separate queue execution from UI admission and from recovery on restart. Settle the shared types and test owner before parallelizing. Give each worker a fresh branch and worktree off the accepted base. Reuse an available worker after approval if requested.

> Start from [base SHA] in [worktree] on [worker branch]. Deliver [one observable behavior]. Preserve [invariants]. Own [files or contract]. Verify [specific action and expected result] with [isolated target or no build]. Commit locally and report HEAD, checks actually run, gaps and any uncommitted changes. Leave merging and pushing to the coordinator.

## Receiving a report

1. Read the current chat state when available. Check the reported worktree with `git -C <worktree> status -sb` and `git -C <worktree> log -1 --oneline`. A completed turn can be a plan or unfinished work. Check tracked, staged and untracked edits before moving or retiring a worktree.
2. In the integration worktree run `python3 .agents/skills/jesinia-development/scripts/check-reports.py SHA [SHA ...]` with the reported commit hashes. This reads local Git only. Compare newer branch heads separately. An ancestor needs no duplicate merge. A later revert can still remove its behavior. A non-ancestor can be a cherry-pick or squash, so inspect `git cherry HEAD <worker-branch>` and the actual diff.
3. Check base ancestry, diff, tests and behavior. Request corrections with reproduction steps, expected result and a targeted regression. For a stalled worker preserve its branch and working files. A binary Git diff alone omits untracked files. Never expose patches, secrets or private fixtures in a handoff.
4. Only the coordinator merges approved changes into the agreed integration branch. Recheck conflicts semantically, particularly shared handlers and verification notes. Run affected tests together and verify the integrated window. Record the SHA and evidence before reassigning. Do not infer authorization to publish or modify main.
