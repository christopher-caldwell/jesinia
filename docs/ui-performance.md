# Native UI performance observations

The harness follows Smaller Talk at `19d69563f979a8a80c311fbc0389453f440a390a`: explicit opt-in recording, isolated data, semantic phases, executable hashes, and nonsuspending Darwin `proc_pid_rusage` accounting. It reuses the same vendored GPUI profiler APIs rather than treating application render-construction time as frame latency. No provider, chat or service functionality was copied.

Build with `CARGO_BUILD_JOBS=2 scripts/build-app --release --performance`. The default build remains uninstrumented. Runtime observation requires an explicitly prepared directory; ordinary launches do not open an evidence channel. All output is local, and raw traces belong under ignored `.local/`.

```
python3 scripts/ui-performance.py prepare --out .local/performance/trial
JESINIA_PERFORMANCE_DIR="$PWD/.local/performance/trial" scripts/run-desktop <isolated-existing-data-root>
python3 scripts/ui-performance.py record --out .local/performance/trial \
  --pid <app-pid> --binary '<absolute-bundle>/Contents/MacOS/JesiniaDesktop' \
  --data-root <isolated-existing-data-root> --label baseline
python3 scripts/ui-performance.py phase --out .local/performance/trial --kind idle idle
python3 scripts/ui-performance.py phase --out .local/performance/trial --kind scroll long-transcript-scroll
python3 scripts/ui-performance.py stop --out .local/performance/trial
# Quit the app normally to flush its observer, then:
python3 scripts/ui-performance.py report --out .local/performance/trial
```

The recorder observes; phase commands do not perform UI actions. Native scrolling, navigation, finding and processing use the actual application controls. `JESINIA_APP_BUNDLE` selects a preserved benchmark bundle when using `scripts/run-desktop`. It does not change database provisioning rules. `scripts/prepare-ui-fixture.py --directory <new-path>` generates a deterministic 2,000-segment transcript without audio or identities; import it through the ordinary `meetings import` operation.

Use the same window dimensions, data snapshot, page, text, model settings and scroll sequence on both builds. Mark idle, open, repeated down/up scrolling, find, inference and post-close phases. Wait for content and allow multiple resource samples. Repeat captures; warm filesystem/font caches, host load and trial order can affect the result. The harness is intended for targeted diagnosis, not an automatic release verdict.

Each resource sample records per-process RSS, physical footprint, cumulative user/system CPU time and process start identity. CPU percentages are interval deltas; 100% is one logical CPU. App descendants are tracked separately and observed reparented descendants retain their identity checks. Missing reads are recorded as failures, never zero usage. Summed footprint is accounting rather than deduplicated physical memory. GPU/ANE utilization is not fully observed.

The app records full GPUI draw phases, submission, frame work relative to the real refresh budget, dirty-to-present duration and cumulative input-to-frame latency histograms. Input histogram phase boundaries have up to one observer interval of uncertainty. Sparse input or manual pauses are not low FPS. Actual scrolling must produce at least ten frames and three observed offsets; empty/missing metrics remain null. CPU/frame statistics are instrumented observations, not proof of every displayed pixel or a physical keyboard test.

A bounded background writer handles trace files; the UI observer takes snapshots without forcing a redraw. Transcript text, names, audio and embeddings are not logged by the app observer. Numeric context includes segment/page counts, window bounds, pending work and scroll offset. Process paths and isolated data roots are still private local metadata. No trace is uploaded.

The reader uses GPUI's variable-height `ListState`, with 300 points of overscan. Since December 30, 2026 it holds every matching row instead of a 40-row page ([measurements](verification.md)); the sections below describe the earlier paged reader they measured. It prepares corrected display state and case-folded search text in the background task that receives a recording, then recomputes matching indices only when data or find input changes. New results rebuild this derived state; original segments and corrections stay unchanged. Page/data/editor/word-evidence changes invalidate row measurements, preserving the logical top for content edits. The active editor's focus handle is registered with the list so scrolling does not strand an active input.

Copy transcript still exports the complete corrected recording, and row Copy exports its full segment independently of rendering. Native text selection operates on mounted rows; selection spanning rows while they are recycled and complete VoiceOver traversal need separate verification. A scrolling benchmark does not establish those behaviors.

CPU counters require Mach timebase conversion on Apple Silicon. This sampler converts ticks using `mach_timebase_info`; a controlled calibration compared converted CPU deltas against Python's process CPU clock. The initial baseline capture mislabeled raw Mach ticks as nanoseconds; its original samples remain intact and an explicit `accounting-correction.json` applies the measured 125/3 scale when regenerating that report. Frame/RSS/footprint measurements were unaffected. Apple's [rusage implementation](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/bsd_kern.c#L1187) assigns task power counters to these fields; the installed SDK and local CPU calibration were also inspected. A missing unit declaration now requires an explicit correction receipt rather than silently using the old numbers.

Measured on October 27, 2026 on the available 16 GiB Mac mini (`Mac14,12`), macOS 26.3.1. The [numeric report](../benchmarks/results/2026-10-27-native-ui.json) contains the executable hashes, phase counts, CPU/RSS/footprint percentiles and caveats. Baseline source was `a338ff5`; candidate was `dee5d11`; the final executable adds the Find-dismissal refresh fix. Each started from an isolated backup of the same 19-record library, including a synthetic fixture. The personal library remained at 18 recordings.

Each matched phase used 24 native wheel steps, down/down/up/up repeated six times, at 1240 × 878 points. The personal transcript has 593 current segments; older runs were not counted as current transcript length. The deterministic fixture has 2,000 segments with 80–160 words and variable paragraphs. Pagination remains 40 rows. Baseline has two valid personal repeats and three synthetic repeats; the candidate repeats those, and the final binary adds one repeat of each. An exploratory baseline phase with insufficient observed offsets is excluded.

| Workload | Baseline p95 frame work | Candidate repeats | Final recheck | Baseline → final p95 input latency |
|---|---:|---:|---:|---:|
| Long personal transcript | 13.59–14.69 ms | 3.19–3.36 ms | 3.25 ms | 19.79–19.82 → 9.78 ms |
| 2,000-segment fixture | 9.61–9.93 ms | 2.99–3.12 ms | 3.07 ms | 15.91–16.03 → 8.93 ms |
| Fixture while local ASR runs | 9.94 ms | 3.06 ms | — | 16.36 → 8.69 ms |

All matched baseline scroll frames exceeded GPUI's budget; none did in the candidate or final matched phases. The display reported a 6.944 ms refresh interval; GPUI applies an 8.333 ms budget floor. This does **not** prove sustained 144 Hz presentation. Opening and resizing still contain occasional frames above budget: final warm-open maxima were 11.13 ms for the personal transcript and 13.75 ms for the fixture. There is no claim that every interaction fits one refresh.

Sampled p95 CPU during personal scrolling was 53.1–53.9% of one logical CPU before, 24.5–26.1% in the candidate, and 25.7% in the final recheck. Synthetic scrolling was 34.3–38.2% before versus 12.4–16.0% after. These phases include manual pauses and input cadence changed as rendering became faster. Frame timings are the stronger comparison; CPU percentages are context. The host was busy with unrelated work, trial order was baseline then candidate/final, and no significance test or randomized comparison was performed.

Memory did not materially improve. Personal-scroll p95 footprint stayed approximately 95–96 MiB; synthetic phases were approximately 130 MiB before and 130–132 MiB after. During ASR the sampled phase p95 was approximately 490 MiB before and 505 MiB after. Post-processing small-recording footprint was 134.5 versus 141.5 MiB after different QA histories, with idle p95 CPU around 0.84% in both instrumented captures. These short observations neither establish a leak nor a long-session bound. Both public 634.578-second ASR runs completed with 46 segments, in 19.477 and 19.346 seconds; the reader optimization did not materially change inference throughput.

The resource sampler explicitly retained one baseline and three candidate read failures during inference. Missing reads were excluded, never treated as zero. All three captures finished normally with zero dropped UI samples. The candidate inference phase includes a trailing interval after completion; every drawn frame had a preceding observer sample with pending work, with the stated observation-interval uncertainty. Raw private traces, calibration, reports and build/test receipts are under `.local/performance/`.

Native regression checks covered page 41–80, multiline save, an editor scrolled offscreen while retaining focus, correction-aware search and Undo. They found and repaired stale cached matches when Escape or the Find button cleared the field programmatically. Both dismissal paths were rechecked in the final release. Variable-height wrapping and scrolling were also checked at approximately 920 points wide. Only isolated synthetic content was edited. Full cross-row selection and VoiceOver coverage remain open.

A follow-up removes the application's permanent 100 ms activity timer. The loop starts with work, shuts down after completion, and restarts for later work. Settled idle performs no activity ticks or diagnostic JSON construction. An already scheduled final timer can drain within one interval after a short operation. Explicit `JESINIA_UI_METRICS` observation intentionally keeps the diagnostic loop alive, with at most one asynchronous file write in flight. Capturing, dictation and model-progress feedback retain their active refresh path; actual microphone behavior was not newly exercised.

The [idle follow-up report](../benchmarks/results/2026-10-27-native-idle.json) contains two 25-second ordinary-release observations of the same quiet public transcript in the personal library. Process interrupt wakeups changed from 153.62/s to 144.51/s; CPU from 1.40% to 1.27% of one logical CPU. Memory was approximately 67–69 MiB. Package-idle wakeups increased in the later observation, which depends on other host work. These short sequential samples support a modest reduction in polling, not a battery-life or energy-saving percentage. The pinned macOS GPUI display-link implementation remains subscribed while a visible window is active, so residual regular callbacks require a separate framework-level investigation.

Prepared reader data now also indexes per-segment speaker attribution and the first 100 displayable word-evidence entries, rather than scanning all evidence for every visible row. Index creation runs in the existing background load task. Raw words, order, Unknown decisions and the existing display limit are preserved. A native public fixture retained exactly the same 17 segments, corrections, attributions and 231 words; 24 expanded-evidence scroll frames measured 3.63 ms p95 work, without a matched pre-change speed claim. Two real public-audio ASR jobs verified activity ticks 0 → 93 → quiet → 120 → quiet, with no ticks advancing in the settled idle phases. The instrumented capture finished normally with zero dropped samples; ordinary idle figures came from the separate uninstrumented release.

## Release check

After building the ordinary release bundle, run `python3 scripts/benchmark-release.py` from the repository root on a Mac with a display. The manual tag workflow also runs it and retains the summary as `release-performance` for 30 days. A missing display or Metal device produces a skipped receipt. An incomplete replay fails the check. Timing and memory are observations to compare on matching hardware. They do not gate releases on a single run.

The first measurement uses the ordinary bundle, an empty disposable library, no model and no listener. After five seconds it takes 41 main-process samples over ten seconds. The second measurement copies the bundle, replaces only the copy's desktop executable with an instrumented build and signs the copy locally. It imports synthetic 60- and 2,000-segment transcripts and exercises the three cycles described below. Only the summary survives. The installer and ordinary app stay unchanged.

Compare the ordinary median physical footprint in decimal MB and CPU first. Then compare the replay's settled medians, sampled peak, input latency and late frames. The JSON replay uses MiB and includes observed descendants. Repeat unexpected changes on the same display and inspect individual phases before drawing conclusions.

## Repeating the desktop navigation benchmark

The performance build can replay a fixed workload inside its own GPUI window. It requires the explicit `replay-fixture` marker in a fresh capture directory and a library containing exactly the two fixture recordings generated below. Use a new, disposable root. The ordinary build excludes the driver. Do not interact with the window during replay.

```sh
CARGO_BUILD_JOBS=4 scripts/build-app --release --performance
trial=$(mktemp -d "$PWD/.local/navigation.XXXXXX")
bundle="$PWD/target/Jesinia.app"
cli="$bundle/Contents/MacOS/jesinia"
"$cli" --data-root "$trial/lib" db create
"$cli" --data-root "$trial/lib" db migrate
for count in 60 2000; do
  python3 scripts/prepare-ui-fixture.py --directory "$trial/$count" --segments "$count"
  "$cli" --data-root "$trial/lib" meetings import "$trial/$count"
done
python3 scripts/ui-performance.py prepare --out "$trial/run"
touch "$trial/run/replay-fixture"
JESINIA_APP_BUNDLE="$bundle" JESINIA_PERFORMANCE_DIR="$trial/run" \
  scripts/run-desktop "$trial/lib" &
pid=$!
sleep 1
python3 scripts/ui-performance.py record --out "$trial/run" --pid "$pid" \
  --binary "$bundle/Contents/MacOS/JesiniaDesktop" --data-root "$trial/lib" --label navigation
wait "$pid"
python3 scripts/ui-performance.py report --out "$trial/run"
```

The driver marks phases, signals the sampler to stop and quits after roughly 85 seconds. Each of three cycles navigates Record, Dictation, Speakers, Settings, Library, Processing and Library three times, opens the long recording, scrolls down and up, types “interval 199” into Find, dismisses Find, and returns to the short recording for six seconds. Keyboard and wheel events enter GPUI directly. Processing and recording opens use the same workbench handlers as the UI. No models, recording, provider tests or dictation listener are needed. The report checks navigation order, segment counts, query length and dismissal, observed scroll motion and phase completeness. Inspect validity and read failures before comparing results.

Use an ordinary release with no performance variables for idle targets. A profiler adds allocations and periodic observation. Sample the process tree with the same Darwin counters and distinguish physical footprint from resident size. The sampler reports MiB. Multiply by 1.048576 for decimal MB.

## December 28, 2026 desktop pass

[Numeric results](../benchmarks/results/2026-12-28-desktop.json) cover an Apple Silicon Mac mini (Mac14,12), macOS 26.3.1, 1240 × 883 window including title bar, synthetic transcripts, no model or active listener. The source revision identifies the checkout base. Both builds include uncommitted desktop redesign work. The matched comparison changed only the reader's eager measurement of the 40-row page. GPUI now measures visible variable-height rows and the existing 300-point overscan. The reader has no draggable scrollbar requiring an exact up-front page height. Pagination and focus tracking are unchanged.

| Release profiler workload | Eager measurement | Visible rows and overscan |
| --- | ---: | ---: |
| Frames over the GPUI budget | 21 / 242 | 0 / 242 |
| Long open, maximum frame work per cycle | 12.29–12.71 ms | 3.06–3.75 ms |
| Find, p95 input to frame per cycle | 16.47–17.99 ms | 7.12–7.17 ms |
| Scroll, p95 frame work per cycle | 2.52–3.04 ms | 2.53–2.86 ms |
| Navigation, p95 input to frame per cycle | 10.14–12.91 ms | 10.40–12.58 ms |

The two sequential replays each observed 192 timed inputs and 96 scrolling frames. Each scroll phase spanned 880 points. No frames were drawn during the marked idle phases. Both observers finished with zero dropped UI samples. Two process reads before and one after failed as processes disappeared. These samples were excluded. Frame work during opens excludes background database time. The budget has an 8.33 ms floor even at a 6.94 ms refresh interval. These tests cover GPUI input handling, layout and submission, without measuring physical display latency or sustained refresh rate.

After optimization the instrumented process tree settled at 72.3, 80.0 and 80.0 MB median on the short transcript after the three cycles. Its largest sampled workload footprint was 98.5 MB. This is a short observation, insufficient for a long-term leak or memory ceiling claim. The two-record fixture stresses long transcripts but does not exercise libraries with thousands of recordings.

### Rendered release comparison (December 28, 2026)

[Launch measurements and replay](../benchmarks/results/2026-12-28-release-footprints.json) cover fresh disposable databases on the same Mac. Each launch had five seconds to settle before 41 samples at 250 ms intervals. The numbers below are medians across launch medians in decimal MB of physical footprint. CPU is the median of whole-window CPU averages, as a percentage of one logical core. No children were observed at sample time.

| Ordinary release executable | Launches | Idle MB | Idle CPU |
| --- | ---: | ---: | ---: |
| Smaller Talk 0.9.3, offline benchmark startup | 3 | 71.47 | 0.646% |
| Earlier Jesinia bundle, empty Library | 2 | 67.81 | 0.643% |
| Current Jesinia, empty Library | 3 | 72.43 | 0.792% |

The Smaller Talk benchmark window used its local playback fixture, seeded history and unsent draft. No provider request was submitted. Jesinia used the default window with no loaded model or active listener. The earlier local bundle predates the day's integration changes. The current build used pinned Cargo release settings without the performance feature, packaged separately. The toolchain reported a debug-symbol stripping warning. Default window sizes and initial screens differ. Host activity was uncontrolled. These short samples measure startup idle only.

Jesinia's two main Metal surfaces each requested 17,252,352 bytes in both builds. The macOS footprint snapshots attributed about 33 MiB to IOSurface in both, compared with about 27 MiB for Smaller Talk. Jesinia's small-allocation footprint rose from roughly 16 to 20 MiB. Separate allocation traces showed more SQLite schema and cache allocations and more ColorSync curve allocations. These are allocation sizes, so they cannot be summed to explain physical footprint exactly. Keep the two-drawable limit, compare the same window dimensions, and check repeated navigation before attributing growth to retained content.

### Retained memory after navigation

The separate performance build replayed three cycles on 60 and 2,000 segments. Both runs passed the workload checks. The second included diagnostic snapshots during idle phases. Each had three failed process reads, excluded from footprint summaries.

| Instrumented release, decimal MB | First short transcript | Return 1 | Return 2 | Return 3 | Sampled peak |
| --- | ---: | ---: | ---: | ---: | ---: |
| Replay | 80.12 | 111.33 | 114.69 | 103.07 | 125.83 |
| Diagnostic repeat | 80.36 | 110.77 | 109.41 | 103.58 | 124.52 |

Both retained about 23 MB over the first short-transcript view. IOSurface stayed at 33 MiB. At the final snapshot, empty small and large allocator regions still held 3,008 and 4,176 KiB of dirty pages respectively. That accounts for part of the footprint, without identifying all retained objects. The three returns showed no steady climb. A longer run is needed to judge leaks.

The first run exceeded GPUI's frame budget on 10 of 240 measured frames and the repeat on 13 of 242. Navigation accounted for 8 and 10 misses respectively. The previous December 28 optimized replay had zero.### December 29 isolation and release follow-up

On the same synthetic library, repeated Settings and Library switches moved the short-view median from 80.68 to 83.67 MB. Opening the long transcript and switching back raised it to 110.56 MB. Reversing the order gave 80.72 → 108.56 → 109.53 MB. IOSurface stayed at 33 MiB. Across the long-open step the default allocator's dirty pages rose from 30.5 to 52.1 MiB while reported allocated bytes rose from 40.3 to 43.1 MiB. This points to reuse of heap pages after transient allocations. It does not explain every retained byte or establish a leak.

Sixteen of the 18 navigation misses in the two earlier traces occurred around Recording settings. Sampling showed repeated flex layout. Giving bounded pages their already calculated width reduced navigation p95 frame work from 9.55–13.39 ms to 5.35–7.54 ms in the width-only replay. Two of 235 measured frames exceeded budget.

The long fixture contains 2.02 million text characters in 4.99 million characters of stored segment JSON. The reader now decodes rows as they arrive instead of collecting all JSON strings first. SQLite still uses a temporary sort for the ordered membership query. The reader retains decoded evidence and a search index while open.

[Two release checks](../benchmarks/results/2026-12-29-navigation.json) measured 72.8 MB at ordinary idle. The first overlapped database tests. The separate repeat averaged 0.39% of one CPU at idle. The instrumented replays had 0/239 and 1/236 late frames. First returns measured 105.53 and 104.50 MB, sampled peaks 119.47 and 116.80 MB, and final returns 103.25 and 101.66 MB. The benefit was clearest on first return. Final memory was close to earlier results. Both runs completed with zero dropped UI samples and excluded two and three failed process reads respectively. Local testing used temporary bundles with existing native helpers. Hosted CI and the signed installer were not exercised.

### Headless memory measurement caveat (December 28, 2026)

Milestone 6's 116.67 MB idle observation used a performance-feature debug test binary inside Cargo's `target/debug/deps`. A controlled repeat used the same binary (verified with `cmp`), working directory, temporary idle hold and synthetic retention upgrade test. Only the executable location changed. Median physical footprint in the 4–12 second window was 119.36 and 119.03 decimal MB in Cargo's directory versus 22.17 and 22.61 MB in a temporary directory containing three executables. All four runs passed. Neither headless result estimates rendered app memory.

On a separate allocation-traced run, CoreText font registration called CoreFoundation's `_CFBundleReadDirectory`. One string allocation path ran 182,978 times, matching the directory entry count exactly. Heap snapshots taken without stack logging showed 744,033 versus 33,450 live allocations. The allocator reported 71.1 versus 12.8 MiB of live bytes. Allocator slack and dirty empty regions also contributed to footprint. The directory effect alone accounts for roughly 97 MB in this fixture. No app behavior changed.

For headless comparisons put the same test executable in a small dedicated directory and match the test, feature flags and phase. For the 70 MB target use the ordinary release bundle and repeat the Library journey below.

Ordinary release Library footprint medians were 65.7 MB before and 61.3 MB after, measured at 0.5-second intervals over 25 seconds after a five-second warmup. CPU averaged 0.70% and 0.46% of one logical core. The empty reader does not exercise the changed code, so the difference should be treated as run variation. The optimized release reached 69.8 MB after opening the 2,000-segment recording, paging to 41–80, scrolling and returning to the 60-segment recording. Native accessibility observations confirmed newly visible segments. A running Smaller Talk instance was busy, precluding an idle comparison. The target is approximately 70 decimal MB of physical footprint. Resident size is a separate measurement.

### Text-only meeting replay

For an isolated two-record benchmark, the marker can instead contain a JSON pair of segment counts, smaller first. Use distinct fixture IDs of the form `jesinia-ui-performance-v1-<count>`. The driver checks those identities, uses a generic twelve-character English search and the report checks the observed segment counts. Keep private artifacts, database files and raw traces outside version control.

Eight original MacParakeet meeting sidecars were ranked by whitespace-delimited transcript word count. This measures text volume independently of capture gaps. A disposable library contained the longest text (9,678 words, 643 segments) and a combined copy with the second longest (17,018 words, 1,338 segments total). The second timeline started at an offset of the first meeting's last end time plus one second. Titles and IDs were synthetic, speaker IDs were mapped to neutral labels, and no audio or model data was copied. Text and timings were compared segment by segment after import. All eight source sidecars retained their hashes and modification times. This measures reading imported transcripts, excluding transcription, playback, word evidence and inference.

The instrumented meeting replay measured 243 frames. Only the first single-meeting open exceeded budget (8.70 ms of frame work). The combined transcript produced two frame submissions per open, the second 12.4–15.6 ms after the open request. This is a submission timestamp, not a verified screen presentation. Across three cycles, p95 input to frame was 10.5–11.4 ms navigating, 9.4–9.6 ms scrolling and 9.3–10.7 ms in Find. Median footprints after returning to the single meeting were 70.7, 70.7 and 70.8 MB. Five process reads failed and were excluded, with no dropped UI samples. Raw benchmark data stays local.

The final ordinary release was also measured with the combined recording open on page two. Native accessibility checks found the transcript reader and populated rows before and after paging. In 51 half-second samples across 25 seconds, the main process had a median physical footprint of **66.9 MB** and averaged **0.52% of one logical CPU**. The sampler did not retain any transcript content. This meets the approximate 70 MB idle target on this machine with the listener off and no model loaded.

### Reader endurance, December 29

A temporary release profiler workload alternated the synthetic 2,000- and 60-segment imports 100 times per run. Each switch waited for the expected segment count, checked every 20 ms, then held for 160 ms. The process was sampled every 50 ms with three-second short-view pauses at cycles 0, 1, 20, 40, 60, 80 and 100. All 800 measured switches completed across four runs. One incomplete sampler trial was excluded. No frames were presented during these switches, so these numbers cover data loading only. Use the rendered release check for idle, layout and input comparisons.

| Run order | Sampled peak MB | Final short view MB | Process CPU seconds |
| --- | ---: | ---: | ---: |
| SQLite sort | 93.13 | 78.50 | 6.50 |
| In-place sort | 86.13 | 83.59 | 11.65 |
| In-place sort | 86.13 | 78.74 | 7.21 |
| SQLite sort | 91.47 | 82.82 | 9.64 |

The old plan used a temporary B-tree to sort full JSON rows. Current detail now sorts decoded rows in place by timed status, start, ordinal and ID. Original already applies domain ordering. This reduced peak footprint in both pairs. CPU varied in opposite directions and final footprints overlapped. There is no demonstrated idle or speed improvement.

At the short-view checkpoints, vmmap reported 36.9 MiB allocated in the default zone initially, 43.3 MiB at cycle 20 and 43.8–43.9 MiB at cycle 100. The small remaining increase is unexplained. These observations rule out retaining a full long transcript on every switch in this workload. They cannot rule out slow growth over longer sessions. The active document keeps raw evidence, corrected text and a lowercase search index for immediate Find.
