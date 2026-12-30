# Jesinia

<img src="assets/Jesinia.png" width="112" alt="Ivory quill shaped like a J on a plum background" align="right">

Jesinia is a free Mac app for dictation and meeting transcription. Record conversations, search transcripts, and teach Jesinia to recognize speakers. Speech processing runs locally on Apple Silicon. You can choose different models for dictation and meetings.

Previously called **Parakeet Local**. Releases through v0.0.2 use the old name. [Switching to Jesinia](docs/releases.md#switching-from-parakeet-local)

See the [macOS release guide](docs/releases.md) for installing a packaged build, checking for updates, or publishing a release.

The [core implementation plan](docs/core-build-plan.md) sets out the next six milestones and their acceptance checks.

## Start on a fresh Mac

Clone the repository and follow the [Mac mini development handoff](docs/mac-mini-handoff.md) to install build prerequisites, create a separate library and run the app. Each checkout starts without a library or model weights. The command examples below use `.local/jesinia`; substitute the data root of the library you want to open.

Jesinia uses `~/Library/Application Support/Jesinia/jesinia.db` by default. To open an existing Jesinia development library, run `scripts/run-desktop .local/jesinia` with its data directory. Keep each library in its own directory.

[Meeting assistance](docs/meeting-assistance.md) explains how to enable generated titles and notes with an installed Claude Code or Codex CLI. Meeting transcript sharing is off by default.

## Useful commands

See the [desktop-to-CLI action map and repeatable speech test](docs/cli-parity.md).

All normal results are JSON envelopes (`schema_version: 1`, `ok`, `data` or `error`). Progress is stderr. Help/version are plain text. Exit codes: 0 success, 2 invalid input, 3 missing entity, 4 confirmation required, 5 conflict, 6 cancelled processing, 1 other failure. Use `--data-root` and optionally `--database` to isolate experiments. `--json` is accepted; JSON is already the default.

```sh
target/debug/jesinia --data-root .local/jesinia meetings discover
target/debug/jesinia meetings import /path/to/audio-or-artifacts --dry-run
target/debug/jesinia --data-root .local/jesinia meetings import /path/to/artifacts
target/debug/jesinia --data-root .local/jesinia meetings import-source-db /path/to/macparakeet.db
target/debug/jesinia --data-root .local/jesinia meetings show RECORDING_ID
target/debug/jesinia --data-root .local/jesinia meetings tracks RECORDING_ID
target/debug/jesinia --data-root .local/jesinia meetings fingerprint RECORDING_ID --track TRACK_ID
target/debug/jesinia --data-root .local/jesinia meetings relink RECORDING_ID --track TRACK_ID /path/to/moved-audio --dry-run
target/debug/jesinia --data-root .local/jesinia meetings rename RECORDING_ID 'My title'
target/debug/jesinia --data-root .local/jesinia meetings export RECORDING_ID --format markdown
target/debug/jesinia --data-root .local/jesinia meetings play RECORDING_ID --track TRACK_ID --start-ms 10000 --duration-ms 5000
target/debug/jesinia --data-root .local/jesinia transcribe RECORDING_ID --track TRACK_ID --model selected-asr
target/debug/jesinia --data-root .local/jesinia transcribe-all RECORDING_ID --model selected-diarization
# Explicit experimental model-estimated word evidence, separate from corrections:
target/debug/jesinia --data-root .local/jesinia transcribe RECORDING_ID --track TRACK_ID --word-timestamps
# Read-only anonymous speaker-word evaluation, without a database:
target/debug/jesinia benchmark score-speakers reference.json prediction.json
```

`meetings import --dry-run` inspects candidates without opening or creating a destination database. Mutating imports are additive and idempotent. Re-import does not refresh or overwrite local overrides. Processing creates new runs and retains old output/corrections. `transcribe-all` attempts every available authoritative source, preserves partial results, and reports failure if any source fails. Relinking is explicit and requires a matching saved content hash (or a still-readable unchanged original to establish one). Dry-run leaves saved locators untouched. Fingerprint legacy references before moving them; a missing source without an identity hash is refused. Native Library controls use the same operations. Playback and exports are deliberate side effects; exports are returned in JSON rather than silently writing arbitrary files.

`meetings analyze RECORDING_ID` runs/resumes local ASR, diarization and clean voice preparation; `meetings analysis RECORDING_ID` inspects its saved receipt. The native Processing tab invokes the same workflow. Identity comparison requires all three explicit thresholds; guesses never enroll themselves. `capture record --analyze-speakers` and the default-off after-Stop preference request automatic anonymous analysis. See [integrated workflow and evidence](docs/meeting-analysis.md).

Models expose `list`, `install`, `verify`, `remove`, `selected`, `select`, and `select-embedding`. Explicit verification hashes against the pinned checksum catalog and updates a verification receipt. Ordinary readiness checks validate that receipt against file size/mtime; failed verification invalidates old receipts. Installation, inference and removal share a process/file lease and fail explicitly when busy.

Speakers expose profile creation/rename/deletion, verified `enroll`, `examples`, `remove-example`, `candidates`, `suggest`, `suggestions`, `resolve-suggestion`, individual `assign`/`unknown`/`text`/`undo`, and `split-cluster`/`merge-clusters`/`undo-cluster-edit`. Run `speakers COMMAND --help` for inputs. Suggestions require explicit score, margin and sample-count policies, write inspectable receipts, and never enroll themselves. `resolve-suggestion --action accept --segment SEGMENT_ID` requires an explicit segment; undo is recorded separately. `speakers clusters RECORDING_ID --track TRACK_ID [--run RUN_ID]` inspects anonymous activity and safe previews. GPUI supports source-scoped split/merge and undo. Cluster edits derive new diarization results without changing raw predictions.

`speakers review-suggestion ID` returns a saved comparison and its fully covered current transcript segments. GPUI also supports comparison creation, evidence playback, explicit confirmation/replacement, rejection and undo. No comparison decision becomes verified enrollment data.

`jobs pending` and `jobs show RUN_ID` are read-only. `jobs cancel RUN_ID` durably requests cancellation; ownership remains active until the worker exits. CLI and native controls expose observed progress and preserve source audio/completed chunk evidence. See [control semantics and verification](docs/processing-control.md). `jobs recover` explicitly marks abandoned ownership-aware runs interrupted while preserving active/older unmanaged runs and original evidence. `jobs retry RUN_ID` creates a linked new speech run from a failed/interrupted request with the same pinned model revision. Compatible Whisper chunks are validated and reused; older/incompatible evidence and other engines restart the interval. See [chunk continuation](docs/chunk-resume.md). GPUI has a Processing jobs screen and retry controls in recent recording history. See [recovery semantics and evidence](docs/processing-recovery.md).

`storage usage`, `storage policy` and `storage preview` inspect local file usage and conservative retention candidates. `storage preview --completed-scratch-days 30` is hypothetical; `storage set-policy --completed-scratch-days 30 --expected-revision N` saves only the preview threshold. Keep all is the default. No cleanup executor or automatic removal is enabled. Schema 4 requires explicit `db migrate`. See [scope, commands and protection rules](docs/storage.md).

**Parakeet v3 · Multilingual** is available in Settings → Local models. Download it (660 MB), then choose **Use for dictation** or **Use for meetings**. From the CLI, use `models install parakeet-tdt-0.6b-v3`, then `models select parakeet-tdt-0.6b-v3` or `models meeting-asr parakeet-tdt-0.6b-v3` with your existing data root. [Model details and short-clip measurements](docs/audio-models.md#parakeet-v3).

**Meeting transcription model** in Settings → Recording follows the dictation model until you choose one. Dictation also sets the model for files. `models meeting-asr follow|MODEL` does the same from the CLI. A meeting with a different model loads it for each audio source and releases it afterwards, so both can be in memory for a while. A saved meeting plan keeps the model it started with.

**Keep dictation model loaded** in Settings → Dictation offers three choices. **Always ready** (default) loads the model when the library opens, even with shortcuts off. **Keep for 10 minutes** and **Save memory** load it at first use and unload it after 10 minutes or one minute without use. Use `models dictation-residency always|ten-minutes|save-memory` and check `models selected`; `models dictation-preload on|off` remains an alias for always and save-memory. Each process has its own cache. Older builds drop the meeting choice and the 10-minute setting if they rewrite the preferences.

`capture devices`, `permissions` and `recoverable` are inspections. `capture record` accepts `--saved` or an explicit microphone UID and/or `--system`; `capture recover --session-id ID` imports retained audio explicitly. Inspect, dismiss and restore by session ID, or use the desktop’s **Processing → Interrupted captures**. The legacy directory form is restricted to this library’s own capture folders. See the [capture recovery JSON contract](docs/cli-parity.md#interrupted-captures). `dictation listen` starts the configured native hold bindings. `dictation history` and `dictation show ID` expose retained results. `dictation audio-settings` without flags is read-only; `--microphone-uid UID`, `--clear-microphone` and `--system true|false` change only the requested preferences. Shortcut settings accept editable JSON through `shortcuts set FILE` and are also editable in GPUI. Meeting finalization and analysis on the same data root give way to dictation at [model-specific safe points](docs/architecture.md#dictation-priority). `meetings play-segment RECORDING_ID SEGMENT_ID` resolves playback from the shared timeline service.

`prompts put FILE` saves a disabled authorization state unless `--authorize` is explicitly supplied; `prompts revoke ID` revokes it. Profiles specify an exact bundle identifier, user prompt, absolute CLI executable, argument array, declared local/remote route and timeout. `prompts test BUNDLE_ID TEXT --dry-run` resolves without execution. No remote route has been authorized during development.

`media inspect URL` reads metadata, `media import URL` downloads locally, and `media transcribe URL` also runs selected local ASR. Configure `JESINIA_YT_DLP` if yt-dlp is not on PATH. The desktop additionally checks the existing MacParakeet bundled executable. Reliable source titles and explicit title overrides survive reprocessing. An ASR failure returns `ok: false`, exit 1 and a `retained_result` identifying the saved import, rather than reporting complete success or discarding the download.

## Evidence and next checkpoint

See [verification](docs/verification.md), [audio models](docs/audio-models.md), [speaker recognition](docs/speaker-recognition.md), and [the human checkpoint](docs/human-checkpoints.md). [Benchmark preparation and recognition probes](benchmarks/README.md) live in `scripts/` and `benchmarks/`. Public numeric summaries contain no personal transcript content; complete local run receipts remain in ignored storage.

Native screen/audio permissions, physical keyboard delivery, supported target editors, and human voice identity are separate acceptance checks. The current direct Accessibility insertion adapter works with TextEdit; unsupported editors retain text and report failure. Clipboard fallback and interrupted-paste recovery are implemented with bounded typed snapshots, target checks and readback, but actual fallback event delivery into a real editor is unverified. `dictation recover-clipboard` recovers only owned journaled transactions and does not initialize a database; the native Dictation screen has the same action. See [clipboard privacy and limits](docs/privacy.md). This project does not yet establish better personal transcription or speaker accuracy than MacParakeet.

The [speaker-word evaluation report](docs/speaker-word-evaluation.md) records cpWER, paired segment/experimental-word results and their limits. Experimental word estimates stay off by default and do not certify named identity or timestamp accuracy.

The [native UI guide](docs/ui-ux.md) describes the persistent library/reader, source and processing tabs, inline corrections, native import picker, keyboard shortcuts and playback controls. `meetings export RECORDING_ID --format text` returns the same corrected chronological text used by Copy transcript.

The [native performance guide](docs/ui-performance.md) follows Smaller Talk's local benchmarking approach. `scripts/build-app --release` builds an optimized ordinary bundle; add `--performance` only for explicit local observation. Repeated scrolling, input latency and resource measurements are recorded with their limits in the [numeric UI report](benchmarks/results/2026-10-27-native-ui.json).

The [meeting workflow](docs/meeting-workflow.md) adds explicit automatic local transcription after Stop, durable per-source progress and resume. `meetings finalize ID` resumes saved work without repeating completed sources; `meetings pending-transcriptions` lists unfinished plans. CLI recording opts in with `capture record --transcribe`; `capture settings --transcribe-after-stop true` changes the preference used by the desktop and `capture record --saved`.

The [reviewed cleanup guide](docs/cleanup.md) covers concrete file reviews, reversible staging and no-overwrite restore through Storage or `storage cleanup`. Staging retains all bytes and frees no space; no automatic or permanent removal is enabled.
