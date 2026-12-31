# Paired speaker identity comparison (issue 24a)

`benchmarks/paired_speaker_comparison.py` compares a baseline and a candidate set of identity predictions on the same preselected windows. It is local, ships in nothing and uses only the Python standard library (3.9 or later). This is preparation: **no real audio, model or prediction has been run through it**, and no policy, threshold, matching or teaching behavior changed.

It does not choose windows, extract embeddings, produce predictions or fit anything. `benchmarks/speaker_evaluation.py` remains the public AMI extraction and sweep harness; its raw rows need converting to the files below. The cross-split and duplicate-audio guard is `validate_intervals` from `scripts/prepare_speaker_evaluation.py`.

## Run

```sh
python3 -I -B benchmarks/paired_speaker_comparison.py --manifest manifest.json --baseline baseline.json --candidate candidate.json --output report.json
```

`--output` must not exist; without it the report goes to stdout. Use one invocation per comparison. WeSpeaker against WeSpeaker, ReDimNet2 against ReDimNet2 and one against the other are each a separate report with its own pins, and counts are never pooled between reports. Keep real inputs and reports outside Git.

```sh
python3 -I -B benchmarks/test_paired_speaker_comparison.py
```

## Manifest

```json
{"version": 1,
 "targets": ["p1"],
 "windows": [
  {"id": "w1", "split": "enrollment", "meeting_id": "m1", "recording_id": "r1", "domain": "microphone",
   "start_ms": 0, "end_ms": 6000, "audio_sha256": "<64 hex>", "label": "target_only",
   "speaker_id": "p1", "label_source": "human"},
  {"id": "w2", "split": "evaluation", "meeting_id": "m2", "recording_id": "r2", "domain": "microphone",
   "start_ms": 0, "end_ms": 4000, "audio_sha256": "<64 hex>", "label": "other_only", "label_source": "human"}
 ]}
```

- IDs are opaque: letters, digits and `._:-`, at most 128 characters. The tool cannot tell whether an ID is a disguised name; do not use names, titles or paths.
- `split` is `enrollment`, `tuning` or `evaluation`. `domain` is `microphone`, `system` or `file`.
- `label` is `target_only`, `other_only`, `silence`, `mixed`, `unknown` or `unreviewed`. Every label but `unreviewed` requires `label_source: "human"`. A model prediction is not a label.
- `target_only` needs a `speaker_id` listed in `targets`. `other_only` means no target speaks; its `speaker_id` is optional and only counted. The other labels take none. Enrollment windows must be `target_only`.
- Unknown fields are rejected, so transcripts and names cannot ride along.

Rejected: a meeting in two splits; a recording in two meetings; the same audio hash in two splits or on two evaluation windows; evaluation windows that overlap on one recording and domain; repeated IDs or JSON keys.

## Prediction files

```json
{"run": {
   "run_id": "baseline-1", "mode": "controlled_matching", "manifest_sha256": "<sha256 of the manifest file>",
   "model": {"family": "wespeaker", "model_id": "m", "revision": "r", "runtime": "rt",
             "preprocessing": "p", "weights_sha256": "<64 hex>"},
   "policy": {"minimum_score": 0.5, "minimum_margin": 0.05, "minimum_examples": 2, "reference_scoring": "mean"},
   "enrollment_window_ids": ["w1"], "tuning_window_ids": []},
 "predictions": [
   {"window_id": "w2", "audio_sha256": "<the window's hash>", "outcome": "abstain"}
 ]}
```

- `family` is `wespeaker` or `redimnet2`. `reference_scoring` is `mean` or `strongest_independent`. The values above illustrate the shape and are not a recommended policy.
- `outcome` is `named` (with a listed `target_id`), `abstain` or `error`. An optional `reason` is a short code.
- Exactly one prediction per evaluation window. A window the app did not offer is an `abstain`, and a crash or failed extraction is an `error`; neither may be left out.
- `mode` is `controlled_matching` (matching on the given windows) or `operational_suggestion` (what the app's automatic suggestions did). The two cannot be paired.
- The pair must use this manifest, the same mode and the same enrollment windows. Models and policies may differ, and each is recorded in the report.

## Report

Counts are per source domain only, with no total across domains.

| Label | Reported |
| --- | --- |
| `target_only` | correct, wrong names, recall = correct / all target windows |
| `other_only` | false target names and their rate over all other-only windows |
| `silence` | silent triggers and their rate |
| `mixed`, `unknown`, `unreviewed` | named, abstained and errored; never scored |

Each entry carries `windows` (the denominator, including abstentions and errors), `meetings`, `speakers`, `answered`, `errors` and `abstentions`. `paired` gives outcome transitions, changed window IDs, gains, losses and `new_false_names`, which gains never offset.

- With no answered window, rates and false-name counts are `null` with `status: "not_measured"`. A domain with no evaluation windows is `not_measured`.
- With errors on negatives, false-name counts are lower bounds and are marked so.
- Warnings flag absent positives or negatives, unscored windows, names given on them, errors, and targets with no enrollment in the same domain.
- `verdict` is always `none`.

## Evidence

Eight tests on synthetic fixtures pass on Python 3.9 and 3.14, covering denominators, paired gains and losses, unmeasured negatives, split and label guards, prediction matching, pinned families and modes, deterministic output and refusal to overwrite. The five existing preparation tests pass. The JSON examples above were filled with placeholder hashes and accepted by the command. No Rust code changed, so no Rust check was run.

## Limits

- It trusts the labels, IDs, hashes and pins it is given. It does not open audio, weights or enrollment data, so it cannot prove that a hash matches a file, that two windows with different hashes are different audio, or that a policy was frozen before evaluation.
- Independence covers only what the manifest declares. A speaker's recordings from the same day, undeclared tuning and overlap between a model's training data and these voices are not detected.
- No confidence intervals. Windows from one meeting or voice are not independent; read the meeting and speaker counts, and treat small or zero counts as diagnostic.
- Gains and losses judge the decision per window, not time-weighted speech or review effort.
