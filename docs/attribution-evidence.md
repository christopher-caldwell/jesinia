# Attribution evidence (issue 16, F06–08)

Attribution is derived each time a recording is read, from the transcript rows and the speaker intervals saved by completed runs. It is never persisted, never names a person and never replaces a correction.

## Reasons

`speaker_evidence` records why a span has, or lacks, one anonymous voice. `state` and the 0.8 coverage rule are unchanged.

| `speaker_evidence` | Meaning | `state` |
| --- | --- | --- |
| `untimed` | No source or no reliable time | `unknown` |
| `not_analyzed` | No interval here, and no completed speaker detection covers the whole source | `unknown` |
| `no_speech` | The whole source was analyzed and speaker detection marked no voice at this time | `unknown` |
| `partial_coverage` | One voice over less than 80% of the span | `ambiguous` |
| `speaker_turns` | Several voices that never coincide inside the span | `ambiguous` |
| `overlapping_voices` | At least two voices active at once inside the span | `ambiguous` |
| `one_voice` | One voice over at least 80% of the span | `anonymous_model_attribution` |
| `uncertain_speech` | Estimated word inside uncertain speech | `unknown` |

A source with only bounded (start or duration limited) runs counts as not analyzed wherever those runs marked nothing. A reason reports the model output; it does not establish what is audible.

Overlap means voices on one source. Sound at the same time on another source stays in `overlapping_source_audio`.

## Reader

- Anonymous labels name their source: `Microphone speaker 1`, `System audio speaker 1`. A second track of one kind is numbered, such as `Microphone 2 speaker 1`. Matching numbers on two sources are unrelated, and neither a source nor a voice count says who spoke.
- Unresolved rows give their reason and, where voices were found, list them.
- A manual speaker or explicit Unknown removes the reason. The existing overlap and duplicate warnings remain.
- Rows with an imported speaker claim keep that label. Recordings without any speaker detection show no new text.
- `jesinia meetings reader` adds `speaker_label` and `speaker_explanation` to each row. `attribution.speaker_evidence` is also in `meetings show`.

Exports and meeting assistance already number anonymous voices per source and are unchanged. Voice matching, enrollment candidates and teaching eligibility are unchanged.

## Investigating a split microphone

One person split into several microphone voices reads as `speaker_turns` or `overlapping_voices` with both labels listed. The row's time button starts the existing synchronized listening at that speech. **Audio & sources** plays one source alone, and the cluster review lists each voice's intervals with a preview. Merging stays a manual, reversible edit. The reason alone does not show whether it was one person or two.

## Replaying saved intervals

No rerun, migration or model is needed. Work on a consistent copy so the library is only read. Set `ROOT` to the library and `SCRATCH` to a new private directory outside Git.

```sh
sqlite3 -readonly "$ROOT/jesinia.db" ".backup '$SCRATCH/jesinia.db'"
```

```sh
target/debug/jesinia --data-root "$SCRATCH" meetings reader "$RECORDING" --limit 40
```

Page with `--offset`. The copy holds private transcripts; delete it after review.

The same commands with a build of `635236f` should give identical `state`, `anonymous_speakers`, coverage, overlap flags, timing and corrections. The new fields are `speaker_evidence`, `speaker_label` and `speaker_explanation`.

## Evidence and limitations

- Exercised with synthetic intervals and rows: domain, application, presentation, database, CLI and desktop tests. No model, real recording, listening or human review.
- The desktop test measures the longest label (`System audio 2 speaker 1`) and an overlap reason at window widths 560, 720, 900, 1100 and 1440 with the real macOS text system. Labels wrap inside the speaker column.
- The CLI contract suite ran against a simulated native helper; this worktree did not build the real one.
- Overlap and turns are what the speaker model reported. A missed or invented interval changes the reason.
- Any coinciding time between two voices counts as overlap, as before.
- Segment timing cannot place individual words within a turn.
- Not exercised: visual review in the running app.

## Teaching and candidates use the shown run

Displayed attribution and enrollment candidates share one run selection per source: completed runs in recorded order, skipping a run made for a transcript that is not Current, and never letting a bounded run replace a full-source one.

- Candidates come only from a full-source run. A source with only bounded analysis still shows it in the reader but offers no candidate. An analysis preview compares voices from its own full-source runs even before its transcript becomes Current.
- Teaching a turn rechecks the clip against the shown attribution, before and after the voice embedding is computed. Multiple or overlapping voices in the shown run block it, including when that run is bounded.
- Teaching does not require speaker detection. A turn with no analysis, or only bounded analysis, can be taught from an explicit assignment and confirmation; the missing analysis is never read as evidence that one person speaks.
- Not yet covered: a correction, transcript selection or new run that lands between the last recheck and the write. Only the source track is compared inside the write transaction.
- Cluster inspection keeps its own run choice and does not skip runs for a replaced transcript.
