# Build and test evidence

Use the repo wrappers from the worktree root. Before a large build check `df -H .` and free space on the target volume. Prior debug targets ranged from roughly 4 to 12 GB. Allow for native products, model clones and overlapping workers. Keep the project reserve and record the disposable target for cleanup.

Reuse a known compatible idle cache. For a new isolated build, keep this prefix in the same shell as the commands or carry the exact exported path into later calls.

```sh
export CARGO_TARGET_DIR="$(mktemp -d /private/tmp/jesinia-review.XXXXXXXX)"
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
```

Give concurrent builds separate writable targets or serialize them. Let a workspace run finish through doctests before rebuilding dependencies. A stale branch binary can make new selectors appear absent. Confirm the executable path, package and number of matching tests. A zero-test filter proves nothing.

```sh
scripts/cargo test -p jesinia-desktop --bin jesinia-desktop -- --list
scripts/cargo test -p jesinia-desktop --bin jesinia-desktop speaker_review_checks
scripts/cargo test -p jesinia-database --test analysis
scripts/cargo fmt --check
scripts/cargo clippy --workspace --all-targets -- -D warnings
```

Choose relevant targets. For broad integration run `scripts/cargo test --workspace --no-fail-fast`. For SQL or schema changes use `scripts/prepare-sql`, inspect the SQLx metadata and verify offline builds. Use `scripts/build-app` before inspecting native changes. The signed app lives under the checkout's target directory even with a separate Cargo cache.

## When checks disagree

- Inspect the first failure. Rerun the exact case, its whole target and affected neighbors. Record intermittent failures even after a green rerun. Keep ignored tests separate and count each target once across reruns.
- Use explicit GPUI debug selectors. Ordinary IDs alone may not expose bounds. Draw the window, perform the click, and verify the effect. For a tooltip during a short-lived state, hold the fake until the tooltip draws. Use a bounded gate that releases on test failure.
- Wait for admission to finish and the displayed queue generation to catch the controller before declaring settlement. The prior snapshot can already look idle. Test restart over the same disposable database with a fresh runner.
- Keep numerical edge cases as rejection tests. Use unambiguous positive examples for unrelated workflow checks. A displayed rounded score can straddle a threshold.
- Distinguish native rendering requirements from logic failures. Report compiler warnings separately from failed checks. Before cleaning, ensure no active job, binary or receipt depends on the target. Clean only a confirmed task-owned disposable target and measure free space again.
