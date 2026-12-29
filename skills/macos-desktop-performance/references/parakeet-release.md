# Parakeet Local release measurement

Run from the Parakeet repository root on a Mac with a display and Metal. Follow the project's storage limits. Check free space before a cold build and reuse compatible artifacts. Preserve any release candidate already in the target directory.

## Routine check

Use the ordinary release bundle produced by the release process. For a standalone investigation with no bundle yet, build with `scripts/build-app --release`. Avoid passing a performance build as the idle baseline. Use `--app` for a preserved ordinary bundle and `--out` for a unique report path when comparing builds.

```sh
python3 scripts/test_ui_performance.py
python3 scripts/benchmark-release.py
```

The default report is `target/release-performance.json`. The manual tag workflow in `.github/workflows/release.yml` keeps the summary for 30 days. Check the receipt even when the job is green. A skipped runner needs a local display run. An invalid or incomplete replay needs investigation before comparison. Never infer performance from a missing value.

- **Ordinary idle** uses the app process alone with a disposable empty library, listener off and no model. After five seconds of warmup it takes 41 samples over about ten seconds. Check median decimal MB and average CPU as a percentage of one logical core.
- **Interaction** uses an instrumented desktop executable inside a disposable bundle copy. Three cycles navigate the app, open 2,000 segments, scroll, type and dismiss Find, then return to 60 segments. Check all four short-view medians, sampled maximum, p95 timings by phase and late frames over measured frames. Replay footprint includes observed descendants and uses MiB. Multiply by 1.048576 for decimal MB.

Check observer completion, dropped samples, failed process reads, window dimensions and workload validity. Count slow frames only when timing is available. A draw submission alone does not prove pixels reached the display. For raw local traces follow the manual replay in [UI performance](../../../docs/ui-performance.md#repeating-the-desktop-navigation-benchmark). Keep an ordinary bundle separate because the manual instrumented build replaces the default app bundle.

## Evidence in this checkout

- [Release runbook](../../../docs/releases.md) and [benchmark method](../../../docs/ui-performance.md#release-check)
- [Idle comparison](../../../benchmarks/results/2026-12-28-release-footprints.json) and [navigation runs](../../../benchmarks/results/2026-12-29-navigation.json)
- [Reader endurance](../../../docs/ui-performance.md#reader-endurance-december-29) describes a temporary experiment. The routine three-cycle replay does not perform 200 switches.

Historical measurements include working-tree changes. Match the recorded binary and conditions before calling a difference a regression. The roughly 70 MB idle target came from this user's Mac and workload.
