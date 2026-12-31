# Controlled scoring of harness embeddings (issue 24b)

`benchmarks/controlled_speaker_scoring.py` turns rows from the existing embedding harness into inputs for the [paired comparison](speaker-paired-comparison.md). It is local, ships in nothing and needs only Python 3.9 or later. **Only synthetic harness-shaped rows have been run through it.** No model was run or downloaded and no policy, matching or teaching behavior changed.

## What the harness writes

`benchmarks/speaker_evaluation.py extract` writes `<split>-<model>.jsonl`, one row per recognition-eligible fixture:

- `{"id": …, "embedding": {"model": …, "revision": …, "vector": […], "metrics": {…}}}`
- `{"id": …, "error": "…"}` from the native adapter. The Python adapter stops instead of writing an error row.

| Family | `model` in rows | `revision` in rows | Size |
| --- | --- | --- | --- |
| `wespeaker` | `wespeaker-voxceleb-resnet34` | `<rev>:speakrs-0.7.0:masked-window-v1:<backend>` | 256 |
| `redimnet2` (native) | `redimnet2-b2` | `<rev>:onnx-cpu:waveform16k-v1` | 192 |
| `redimnet2` (Python) | `redimnet2-b2` | `b2-vox2-lm/v1.0.0` | 192 |

Rows carry **no audio digest, weight hash or preprocessing**. The digest comes from the harness `manifest.json` (`fixtures[].sha256`); the other pins are declared in the spec. The binding between a vector and its audio is therefore as declared, not verified. Overlap and short clips are not extracted at all.

## Inputs

`windows.json` is the preselection. It has no evaluation labels; only verified references carry an identity.

```json
{"version": 1, "targets": ["p1"], "windows": [
  {"id": "ref-1", "split": "enrollment", "meeting_id": "m1", "recording_id": "r1", "domain": "microphone",
   "start_ms": 0, "end_ms": 4000, "audio_sha256": "<64 hex>", "speaker_id": "p1", "verified_by": "human"},
  {"id": "w1", "split": "evaluation", "meeting_id": "m2", "recording_id": "r2", "domain": "microphone",
   "start_ms": 0, "end_ms": 4000, "audio_sha256": "<64 hex>"}
]}
```

`spec.json`, one per model:

```json
{"run_id": "wespeaker-060", "domain": "microphone",
 "model": {"family": "wespeaker", "model_id": "wespeaker-voxceleb-resnet34", "revision": "<exact row revision>",
           "runtime": "<runtime>", "preprocessing": "<version>", "weights_sha256": "<64 hex>"},
 "embeddings_sha256": "<sha256 of the rows file>", "clips_sha256": "<sha256 of the clips file>",
 "diagnostic_threshold": 0.60, "minimum_references": 1}
```

`diagnostic_threshold` is required and has no default. 0.60 and 0.65 are examples for diagnosis only; neither is a production or recommended value. Optional `tuning_window_ids` records tuning-split windows actually used.

`labels.json` is read only by `join`, with exactly one row for every evaluation and tuning window:

```json
{"version": 1, "labels": [{"id": "w1", "label": "other_only", "label_source": "human"}]}
```

## Steps

Choose the windows, references and threshold before looking at any score, and keep all files outside Git. Window `id`s must equal harness fixture IDs.

1. Extract with the existing harness (a separate, model-running step not done here). Include every preselected ID. For a preselected window the harness did not extract, such as overlap, append `{"id": "<id>", "error": "not_extracted"}`.
2. Hash the files for the spec:

```sh
shasum -a 256 manifest.json evaluation-rows.jsonl
```

3. Score each model. Neither command takes labels.

```sh
python3 -I -B benchmarks/controlled_speaker_scoring.py score --windows windows.json --spec wespeaker-spec.json --clips manifest.json --embeddings wespeaker-rows.jsonl --output wespeaker-scored.json
```

```sh
python3 -I -B benchmarks/controlled_speaker_scoring.py score --windows windows.json --spec redimnet2-spec.json --clips manifest.json --embeddings redimnet2-rows.jsonl --output redimnet2-scored.json
```

4. Join the labels into a new directory, then compare.

```sh
python3 -I -B benchmarks/controlled_speaker_scoring.py join --windows windows.json --labels labels.json --baseline wespeaker-scored.json --candidate redimnet2-scored.json --output-dir joined
```

```sh
python3 -I -B benchmarks/paired_speaker_comparison.py --manifest joined/manifest.json --baseline joined/baseline.json --candidate joined/candidate.json --output report.json
```

The harness keeps enrollment and held-out rows in one file per split, so `holdout-<model>.jsonl` already holds both. Use `manifest.json` for `--clips`: the native `*-inputs.jsonl` lists each repeated waveform once and the Python adapter writes none.

## Scoring rule

Score = mean cosine between the window and every declared reference. `named` when it is at least the threshold, otherwise `abstain`. A harness error row becomes `error` / `embedding_failed`; a zero or non-finite vector becomes `error` / `invalid_vector`. Neither is dropped.

This is a diagnostic rule, **not what the app does**: no margin or runner-up gate, mean scoring for ReDimNet2 too (the app uses its strongest independent clip and requires two recordings), and no handling of overlapping references.

## Rejected

A selected window with no clip or row; repeated IDs; a different model, revision or vector size; files that differ from the spec hashes; a clip digest, length or domain that differs from its window; a window outside the spec's domain; a harness recording in two splits, or a harness split that does not match the role (`enrollment`, `development` as tuning, `holdout` as evaluation); shared meetings or audio across splits; an unverified or failed reference; missing or extra labels; and scores made from a different preselection. Outputs are never overwritten.

Harness rows for IDs outside the preselection are ignored and counted in `unselected_embedding_rows_ignored`.

Scored files, runs, receipt and report contain no vectors, scores, error text, names, transcripts or paths. They do contain the opaque IDs.

## Checks and limits

```sh
python3 -I -B benchmarks/test_controlled_speaker_scoring.py
```

Six synthetic tests cover the end-to-end path through the comparison, with abstentions, errors, same-domain negatives and no negatives, and the rejections above. They pass on Python 3.9 and 3.14.

- No real harness output has been converted. The row shapes are taken from the harness source.
- One target, one domain per comparison. Run other domains separately.
- Pins and human verification are trusted as declared. Weights and audio are not opened.
- A clips file without `split` gets no role check, only the recording and digest guards.
