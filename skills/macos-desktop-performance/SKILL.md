---
name: macos-desktop-performance
description: Benchmark and diagnose native macOS desktop memory, idle CPU, navigation latency and sustained-use regressions. Use for release checks, GPUI frame profiling, or questions about retained memory in Parakeet Local and similar apps.
---

# Native macOS desktop performance

Start with the user's normal workload. Identify what should remain live when it ends. Optimize avoidable work while preserving responsiveness and useful state. A low memory number alone is a poor reason to remove an index, purge a cache or add allocation machinery.

- For a Parakeet release or repeatable navigation benchmark, use [the release procedure](references/parakeet-release.md). Keep profiling out of routine builds.
- For a jump in memory, slow screen or suspected leak, use [the investigation guide](references/diagnosis.md). Pick the smallest experiment that separates the plausible causes.

## Decide what the evidence supports

1. Compare equivalent builds on the same Mac. Separate ordinary launch, instrumented interaction, hidden or headless work, and loaded models. Record window size, display conditions, library size, active services, executable identity and concurrent work.
2. Reproduce with disposable synthetic data first. Check that each intended action completed. Record missing evidence as missing. A process that opened a document without presenting frames can establish load behavior only.
3. Isolate one cost. Repeat in reverse order where host load, warming or memory pressure could change the answer. Compare CPU, latency, correctness and peak and settled footprint together.
4. Prefer removing a redundant copy, query sort or layout pass. Keep a change when its benefit repeats and the tradeoff is acceptable. Leave uncertain causes open. Stop when measurements no longer justify extra complexity.

Report the workload, units, comparable results, remaining uncertainty and decision. Keep raw traces private. Save compact numeric evidence and clean up only the experiment's disposable outputs. A benchmark request does not authorize publishing a release, accessing private libraries or sending data to a provider.
