# Dictation memory and meeting model selection

**December 27, 2026 · Sequence steps 1–3 implemented for Whisper and Parakeet v3. Cohere Transcribe (steps 4–5) is not.** See [verification](verification.md#meeting-model-and-dictation-residency-december-27-2026) for what was checked.

Keep short dictations responsive while giving users a choice of local models for accurate transcripts after recording. New libraries use Whisper Base English for dictation and files. Meetings follow that choice until the user chooses a specific model. Preserve existing selections. No live transcription or automatic model downloads.

**Starting point.** The worktree starts at `5030477`. This design also assumes the December 27 preload, diagnostics and Settings work in the active checkout. Integrate against the revision containing those changes before implementation. Keep the existing dictation priority and recovery mechanisms.

## Settings and storage

In **Settings → Recording**, add a meeting picker. First show “Same as dictation” with the current model name, then installed, verified meeting-capable models. Link to Local models for installation. Show an unavailable saved choice with a repair action. Never silently substitute another engine.

Settings → Local models provides **Meetings** and **Dictation** menus above the downloads. Cards show each model’s roles and tradeoffs. Expand Details for guidance, download checks and removal.

In **Settings → Dictation**, replace the preload toggle with three radio choices. Explain that keeping weights loaded uses memory and does not open the microphone. Choosing a separate model can temporarily put both models in memory.

| Choice | When to load | When to release |
|---|---|---|
| Always ready (default) | In the background when the library opens, even with shortcuts off | Model or library change, policy change to an expired timer, or quit |
| Keep for 10 minutes | First use | After 600 seconds idle |
| Save memory | First use | After 60 seconds idle |

Use the existing model commands and add two setters.

```text
models meeting-asr follow
models meeting-asr whisper-small.en
models dictation-residency always|ten-minutes|save-memory
```

Keep `models dictation-preload on|off` as aliases for always and save-memory. `models selected` reports the stored choice, effective meeting ID and residency. Distinguish meeting selection in the model list. Only report a change in the UI after the write succeeds.

Extend `ModelSelection` in Application and its existing `selection.json` representation.

- Keep `asr` for dictation and files. Add optional `meeting_asr`. Missing or null follows `asr`. An explicit ID stays fixed even when equal to today's dictation model.
- Use one effective `DictationResidency` enum. Decode the new field first. If absent, map legacy `dictation_preload=false` to Save memory and true or missing to Always ready. Write the legacy boolean as a compatibility projection, true only for Always ready. Older binaries cannot preserve new fields when rewriting the file. Document that downgrade limitation.
- Extend `ModelService` and the Application-owned `LocalModels` port. Validate an explicit meeting choice for ASR capability, installation and verification. Clearing an override or saving a memory choice works without weights. Keep the existing leased read-modify-write and atomic replacement in `ModelFiles`. Preserve unrelated fields and surface lease contention. No database migration.

Keep the follow and residency decisions in Application. Both entry points compose the same services and render their results. Expose preparation through the existing speech capability. Keep timers that manage SDK resources, verified cache keys and process handles in Infrastructure. Domain stays independent of engines and settings storage.

## Meeting resolution and pinning

Resolve the follow rule once in `ModelSelection::meeting_asr_id()`. Use it in `MeetingService::plan` for the default and in both fresh recipe paths in `MeetingAnalysisService` (after-stop preparation and standalone analysis). The `selected-asr` alias keeps meaning the dictation model for dictation and local files. Meetings and YouTube imports use the meeting choice for initial transcription and retranscription from either client. YouTube stays in the media category and does not enable meeting assistance.

For automatic processing, verify and pin the model ID and revision before capture. Use the same pin for speaker analysis. Keep the preflight conflict check. Recording alone needs no model. First-time manual finalization honors an explicit supported ID, otherwise it resolves the meeting preference then. Resume uses the saved plan, even after settings change. If the pinned revision is unavailable, retain the recording and completed work, explain the problem and allow retry. A different model requires an explicit new run. Preserve earlier results, raw output and corrections.

## Handoff to meeting assistance

Keep the [meeting workflow](meeting-workflow.md) unchanged for users who record audio only. Selecting a speech model never enables after-stop processing, transcript sharing, titles or notes. The local speech model and the optional AI provider remain independent settings.

Use the existing `MeetingService` completion path for both Whisper and Cohere. Release any dedicated speech worker and its model lease before dispatching optional assistance. Only a newly completed finalization with all planned sources and requested speaker analysis can trigger automatic generation. Leave sharing consent, title protection, saved notes and duplicate prevention with meeting assistance. A provider failure must leave the completed local transcript available without rerunning speech recognition.

Verify with a fake provider in both entry points. With sharing disabled, expect zero calls. With consent and automatic notes enabled, fail the second source and verify no call. Change the selected model, resume with the original pin and verify one notes request after success. Reopening or repeating finalization must produce no additional request. Check automatic titles independently, including a manual rename while generation is pending.

## Dictation lifecycle

Move ownership of the existing `ProcessingService::keep_dictation_ready` loop to the desktop library session. A CLI listener owns its own loop for its lifetime. The desktop shortcut listener observes the same diagnostics without launching another loop. Short-lived CLI commands do no startup warming. Stop the owner on library switch or shutdown. A stale load must never repopulate a replaced slot.

Reuse the current selection refresh to observe cross-client changes even in timed modes. React to local saves promptly. Only Always ready requests preparation. Preserve the nonblocking lease, priority reservation check, verification-aware key, unsupported-model behavior, 30-second healthy refresh and five-second failure retry. A missing model leaves the app usable with setup guidance. Do no model work on the UI thread.

Keep one shared Whisper slot per process. In `SpeechCache`, track actual last use separately from readiness checks. While Always ready owns the selected key, skip idle eviction. Otherwise apply the chosen timeout from the last completed inference, or initial load if never used. Recompute on policy changes, including when nothing else runs. Keep the existing ten-second sweep and release outside locks. Switching to an already-expired policy releases on the next sweep. Defer disposal during active inference. Invalidate obsolete keys safely. Leave embedding expiry and unrelated file model behavior unchanged.

## Meeting model lifetime

- Load a distinct model only during post-capture processing. Compare the pinned model with the current verified dictation identity. Matching Whisper weights reuse the shared slot with fresh decoder state. A meeting ending must never clear a shared dictation context.
- For a different Whisper key, use a local context for the existing source processing call. Reuse it across chunks without replacing the shared slot. Drop it on return, error or cancellation. A second source may reload it. Use the existing finalization and analysis call paths to convey meeting intent to the speech adapter. Do not infer intent from the model name. Avoid a second persistent cache or new scheduling service.
- Preserve `ModelTurn`, cross-process priority and run ownership. Yield at existing safe points and revalidate identity before continuing. A yield does not end the source call. Keep source offsets, overlap, unknown attribution, cancellation, Whisper checkpoints and run provenance. Two loaded models do not guarantee simultaneous execution.

## Cohere Transcribe 2 Nano and full

Treat both as optional meeting-only models. Keep them out of dictation, file defaults and general ASR selection. Validate that restriction in Application, including explicit CLI requests.

On a 16 GiB M2 Pro, MLX BF16 in verbatim mode produced the following word error rates (WER) over 1,916 scored word positions from the [AMI Meeting Corpus](https://groups.inf.ed.ac.uk/ami/download/). Each call covered roughly 20 seconds, split near quiet points. Memory figures are process peaks with the free-cache budget enabled.

| Model | WER | Peak memory |
| --- | ---: | ---: |
| Nano | 21.50% | 1230 MiB |
| Full | 20.67% | 4499 MiB |

These were seven distinct conversation excerpts, each scored through headset mix and room audio. Full made 16 fewer errors than Nano. Default MLX caching exceeded 8 GiB across repeated clips. A 128 MiB free-cache budget substantially reduced the peak. It does not cap total memory. The concurrency probes bypassed the application lease. Treat these figures as screening evidence only.

Start with Nano. Test an owned local MLX helper behind the existing speech capability, following the native child-process precedent. Keep runtime and weights in Infrastructure, with executable paths supplied by CLI and desktop entry points. No generic plugin framework. Verify explicit installation, pinned assets, licensing, offline packaging and signed app operation before exposing either choice.

Start the helper after stop for one source. Process bounded windows, initially around 20 seconds near quiet points. Use the existing priority mechanism between calls. Terminate and reap on cancellation, timeout, failure or completion. On interruption restart only the incomplete source until compatible checkpoints exist. Validate returned text and timing against the source window. Preserve verified word starts and ends when supported, mark gaps unresolved and reject invalid output. Record model revision, runtime version, precision, split policy, verbatim mode and cache budget. Keep audio and transcript content out of diagnostics.

## Implementation sequence and acceptance

1. **Preferences and CLI.** Round-trip old, missing and new selections in a disposable library. Verify both aliases, explicit-equal versus follow, unavailable models, busy writes and preservation of unrelated choices.
2. **Meeting routing and lifetime.** Exercise capture-only, follow, override, analysis, manual finalization and retry after a model change. Prove distinct weights leave dictation warm and matching keys reuse it. Check success, failure, cancellation and a claim during a multi-source run. Compare file and media model resolution with the baseline.
3. **Residency and Settings.** Wire the single owner and both controls. Test timed expiry with a controlled clock, changes from another CLI, stale loads, shortcut restarts, startup without shortcuts and shutdown. Verify the three memory profiles with real weights. Check narrow and wide UI, persistence and missing-model guidance.
4. **Nano adapter.** Exercise malformed output, timeouts, cancellation, release and recovery with a fake helper. Then use verified local weights in the packaged app. Check source offsets, word timing, speaker transitions and multi-hour memory growth. Expose Nano only after those checks pass. Apply the same gates to Full.
5. **Full model and comparison.** Reuse the same path. Compare both models on consented complete meetings with names, jargon, overlapping speech and separate mic/system tracks. Measure WER, speaker attribution, processing time, peak and post-job footprint. Check real hotkey release through visible insertion during processing against the existing ten-second deadline. Record missed insertions and retained text. Keep follow as the default.

## Verification and documentation

Run `scripts/cargo fmt --all -- --check`, `scripts/cargo test --workspace` and `scripts/cargo clippy --workspace --all-targets -- -D warnings`. Run `scripts/prepare-sql` if queries or schema change. This spec expects none, since the settings live in `selection.json`. Update `architecture.md` (the preload paragraphs), `verification.md`, `cli-parity.md` and `audio-models.md` with measured results. Label each result as simulated, real model, real recording, hardware or human-verified. M3, microphone, physical keyboard and personal voice checks stay unclaimed.

## Out of scope

Live transcription, a model server shared across processes, a job queue, automatic model recommendation and any change to diarization or embedding selection.
