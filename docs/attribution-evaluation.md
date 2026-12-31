# Segment attribution evaluation (issue 17)

An offline harness compares the current rule with alternatives for one case: a span where a single anonymous voice covers less than 80%. **No production decision, teaching, matching or threshold changed.** Nothing here has been reviewed or adopted.

The harness is `crates/application/examples/attribution_eval`. It attributes through the same `attribute_speakers` path as the library reader, so its `current` column is production behavior.

## Policies

All values were declared before the first run and were not adjusted afterwards. None is fitted to recordings.

| Policy | Attributes a partial span when |
| --- | --- |
| `current` | never (one voice needs 80% of the span) |
| `word_supported` | not uncertain speech; at least 1000 ms voiced; at least 2 words, all timed; each word has that voice alone over at least 80% of the word |
| `tentative_cue` | never. It adds a separate cue at 1500 ms voiced, 50% coverage, internal gaps up to 500 ms and edge gaps up to 1000 ms |
| `control_ratio50` | coverage is at least 50%. A reference point, not a candidate |

No policy reconsiders turns, overlap, silence, unanalyzed or untimed spans, another source, or a human speaker or Unknown decision.

## Synthetic results

```sh
scripts/cargo run --offline -p jesinia-application --example attribution_eval -- synthetic
```

25 labeled spans: 2 are human decisions (kept by every policy), 12 should be attributed and 11 must not be. The set is weighted toward hard partial cases, so these counts are not rates for real meetings. Identity accuracy is not measured: a "correct" attribution is the right anonymous voice on one source.

| Policy | Correct / 12 | Missed / 12 | False / 11 | Wrong voice / 12 | Regressions from current |
| --- | --- | --- | --- | --- | --- |
| `current` | 2 | 10 | 1 | 0 | – |
| `word_supported` | 8 | 4 | 2 | 0 | 1 |
| `tentative_cue` | 2 (+1 cue) | 10 | 1 | 0 | 0 |
| `control_ratio50` | 10 | 2 | 5 | 0 | 4 |

- Two of the 12, the zero-duration and untimed spans, cannot be attributed by any timing rule.
- `current` falsely attributes `unmarked_interjection_in_strong_span`: another person speaks in the unmarked 15%. Every policy inherits it.
- `word_supported` recovers 6 spans (leading or trailing silence, a short pause, another source beside the voice, Parakeet words, a text correction). Its regression is `word_estimates_squeezed_into_voice`: ASR estimates that put all words inside the voiced part hide the unmarked second speaker. Word times are model estimates, so this failure is possible on real audio and its frequency is unknown.
- `missed_speech_same_voice` and `missed_speech_other_voice` have identical intervals and word times with different truths. No interval-only rule can separate them; `word_supported` abstains on both.
- `tentative_cue` gives one correct cue and none on a must-abstain span. Its edge limit rejects ordinary leading and trailing silence, so as declared it helps very little.
- `control_ratio50` shows that lowering the ratio alone is unsafe.
- `tiny_fully_voiced_span`: 40 ms of one voice is attributed today. No policy adds an absolute minimum to already-attributed spans.

## Parakeet word timing

Shared word reconciliation accepts only `experimental_whisper_token_estimate`. Parakeet labels its words `parakeet_tdt_token_estimate`, so **production treats every Parakeet word as untimed and unattributed**. A test records this. The harness reads both labels so `word_supported` can be measured, and reports which was present per row. Changing production is a separate decision.

## Replaying frozen rows

Inputs:

- `--segments`: JSON Lines, one segment per line with `id`, `run_id`, `track_id`, `start_ms`, `end_ms`, and optionally `text` and `evidence`. Other fields are ignored. `text` and `evidence.words` are needed for `word_supported`.
- `--runs`: an array, `{"runs":[…]}` or `jesinia meetings show` output. Each run needs `id`, `kind`, `status`, `configuration` (with `track.id` for diarization) and `result.intervals`. **Keep the recorded order**: the latest eligible run speaks for its source.
- `--tracks` (same shapes, key `tracks`): needed for any word timing.
- `--corrections` (same shapes, key `corrections`): without it, human decisions are not reflected.

On a private copy of a library (see [attribution evidence](attribution-evidence.md#replaying-saved-intervals)), with `OUT` a private directory outside Git:

```sh
target/debug/jesinia --data-root "$SCRATCH" meetings show "$RECORDING" > "$OUT/show.json"
```

```sh
jq -c '.data.segments[]' "$OUT/show.json" > "$OUT/segments.jsonl"
```

```sh
scripts/cargo run --offline -q -p jesinia-application --example attribution_eval -- replay --segments "$OUT/segments.jsonl" --runs "$OUT/show.json" --tracks "$OUT/show.json" --corrections "$OUT/show.json" > "$OUT/decisions.json"
```

The output has, per segment ID, the reason, voices, coverage, available word timing and each policy's decision with why it abstained. `totals.*.changed_from_current` lists IDs whose decision differs. It contains no transcript text, names or profile IDs. It does contain segment and track IDs, so keep it private.

A replay has no labels and therefore no accuracy. A changed count is not an improvement.

## Before adopting anything

- Listen to every changed span, and to a sample of already-attributed spans, and label them without seeing the policy output.
- Report correct and false attributions with those denominators. Do not adjust the values above on the same spans used to report them.
- Measure how often word estimates land inside voiced time when the audio there is someone else.

## Checks

Run with `scripts/cargo test --offline -p jesinia-application`: 11 library tests and 6 harness tests, which pin the counts above, keep alternatives away from every other reason, compare `current` with production and check that replay output and errors quote no transcript text. The 63 database persistence tests pass with the interval selection exposed as `select_speaker_intervals`. Application clippy with all targets and warnings denied is clean.

## Limitations

- Synthetic intervals and word times only. No model, recording, listening or human review.
- One segment per case. Cross-source duplicate text is a separate flag and is not evaluated.
- Parakeet word estimates have not been validated for attribution.
