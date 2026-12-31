#!/usr/bin/env python3
"""Turn the embedding harness's rows into inputs for the paired comparison.

`score` matches one target by mean cosine at an explicit diagnostic threshold and
cannot be given evaluation labels. `join` adds the labels afterwards. No model,
audio or network is used. See docs/speaker-controlled-scoring.md.
"""

import argparse
import importlib.util
import json
import math
import sys
from pathlib import Path


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


paired = load_module("paired_speaker_comparison",
                     Path(__file__).resolve().with_name("paired_speaker_comparison.py"))
ContractError, require, fields = paired.ContractError, paired.require, paired.fields
opaque, digest, one_of, items = paired.opaque, paired.digest, paired.one_of, paired.items

# Row model names and vector sizes written by the two harness adapters.
FAMILIES = {"wespeaker": ("wespeaker-voxceleb-resnet34", 256), "redimnet2": ("redimnet2-b2", 192)}
WINDOW = ("id", "split", "meeting_id", "recording_id", "domain", "start_ms", "end_ms", "audio_sha256")


def check_windows(windows_file):
    """Validate the unlabeled preselection. Only enrollment rows carry an identity."""
    fields(windows_file, "windows", ("version", "targets", "windows"))
    require(windows_file["version"] == 1, "windows: unsupported version")
    targets = items(windows_file["targets"], "targets")
    require(len(targets) == 1, "windows: controlled scoring takes exactly one target")
    target = opaque(targets[0], "target")
    windows = items(windows_file["windows"], "windows")
    for window in windows:
        enrolled = isinstance(window, dict) and window.get("split") == "enrollment"
        fields(window, "window", WINDOW + (("speaker_id", "verified_by") if enrolled else ()))
        name = opaque(window["id"], "window id")
        one_of(window["split"], paired.SPLITS, f"{name} split")
        one_of(window["domain"], paired.DOMAINS, f"{name} domain")
        opaque(window["meeting_id"], f"{name} meeting_id")
        opaque(window["recording_id"], f"{name} recording_id")
        digest(window["audio_sha256"], f"{name} audio_sha256")
        start, end = window["start_ms"], window["end_ms"]
        require(type(start) is int and type(end) is int and 0 <= start < end, f"{name}: invalid bounds")
        if enrolled:
            require(window["speaker_id"] == target, f"{name}: a reference must be the target")
            require(window["verified_by"] == "human", f"{name}: a reference needs verified_by human")
    paired.unique([w["id"] for w in windows], "window ids")
    paired.check_independence(windows)
    return target, {w["id"]: w for w in windows}


def read_jsonl(path, what):
    try:
        lines = path.read_text().splitlines()
    except (OSError, UnicodeDecodeError) as error:
        raise ContractError(f"{what}: cannot read ({type(error).__name__})") from None

    def keys(pairs):
        require(len({key for key, _ in pairs}) == len(pairs), f"{what}: repeated JSON key")
        return dict(pairs)

    rows = []
    for number, line in enumerate(lines, 1):
        if line.strip():
            try:
                rows.append(json.loads(line, object_pairs_hook=keys))
            except json.JSONDecodeError:
                raise ContractError(f"{what} line {number}: invalid JSON") from None
    return rows


def by_id(rows, what):
    for row in rows:
        require(isinstance(row, dict), f"{what}: expected objects")
        opaque(row.get("id"), f"{what} id")
    paired.unique([row["id"] for row in rows], f"{what} ids")
    return {row["id"]: row for row in rows}


def read_clips(path):
    """The harness `manifest.json` or its `*-inputs.jsonl`; only digests and lengths are used."""
    if path.suffix == ".json":
        document = paired.read_json(path, "clips")
        require(isinstance(document, dict), "clips: expected a harness manifest")
        return by_id(items(document.get("fixtures"), "clip fixtures"), "clips")
    return by_id(read_jsonl(path, "clips"), "clips")


def check_clip(window, clip):
    name = window["id"]
    require(clip.get("sha256") == window["audio_sha256"], f"{name}: clip digest differs")
    domain = clip.get("domain")
    domain = "microphone" if domain == "microphone_other" else domain
    require(domain == window["domain"], f"{name}: clip domain differs")
    if "duration_ms" in clip:
        length = clip["duration_ms"]
    else:
        start, end = clip.get("start_sample"), clip.get("end_sample")
        require(type(start) is int and type(end) is int, f"{name}: clip has no length")
        length = (end - start) * 1000 // paired.prep.RATE
    require(type(length) is int and abs(length - (window["end_ms"] - window["start_ms"])) <= 1,
            f"{name}: clip length differs")


def check_harness_splits(windows, clips):
    """Opaque IDs cannot move a harness recording or split into another role."""
    roles = {"enrollment": "enrollment", "development": "tuning", "holdout": "evaluation"}
    recordings = {}
    for name, window in windows.items():
        split, recording = clips[name].get("split"), clips[name].get("recording")
        if split is not None:
            require(isinstance(split, str) and roles.get(split) == window["split"],
                    f"{name}: harness split does not allow this role")
        require(isinstance(recording, str) and recording, f"{name}: clip has no recording")
        require(recordings.setdefault(recording, window["split"]) == window["split"],
                f"{name}: harness recording is used by more than one split")


def unit_vector(row, model, dimensions):
    """A unit vector, or the reason this window has none. Harness text is never kept."""
    name = row["id"]
    if "error" in row:
        fields(row, f"{name} row", ("id", "error"))
        return None, "embedding_failed"
    fields(row, f"{name} row", ("id", "embedding"))
    embedding = fields(row["embedding"], f"{name} embedding", ("model", "revision", "vector"), ("metrics",))
    require(embedding["model"] == model["model_id"] and embedding["revision"] == model["revision"],
            f"{name}: embedding came from a different model or revision")
    vector = embedding["vector"]
    require(isinstance(vector, list) and len(vector) == dimensions,
            f"{name}: vector size does not match the model family")
    if not all(type(value) in (int, float) and math.isfinite(value) for value in vector):
        return None, "invalid_vector"
    norm = math.hypot(*vector)
    if not math.isfinite(norm) or norm <= 0:
        return None, "invalid_vector"
    return [value / norm for value in vector], None


def check_spec(spec, windows):
    fields(spec, "spec", ("run_id", "domain", "model", "embeddings_sha256", "clips_sha256",
                          "diagnostic_threshold", "minimum_references"), ("tuning_window_ids",))
    opaque(spec["run_id"], "run_id")
    domain = one_of(spec["domain"], paired.DOMAINS, "spec domain")
    model = fields(spec["model"], "spec model",
                   ("family", "model_id", "revision", "runtime", "preprocessing", "weights_sha256"))
    name, _ = FAMILIES[one_of(model["family"], tuple(FAMILIES), "model family")]
    require(model["model_id"] == name, "spec: model_id does not belong to the family")
    for key in ("revision", "runtime", "preprocessing"):
        require(isinstance(model[key], str) and model[key].strip(), f"spec: unpinned {key}")
    digest(model["weights_sha256"], "spec weights_sha256")
    digest(spec["embeddings_sha256"], "spec embeddings_sha256")
    digest(spec["clips_sha256"], "spec clips_sha256")
    threshold = spec["diagnostic_threshold"]
    require(type(threshold) in (int, float) and -1 <= threshold <= 1,
            "spec: diagnostic_threshold must be a number from -1 to 1")
    require(type(spec["minimum_references"]) is int and spec["minimum_references"] > 0,
            "spec: minimum_references must be a positive integer")
    for window in windows.values():
        require(window["domain"] == domain, f"{window['id']}: outside the pinned domain")
    tuning = items(spec.get("tuning_window_ids", []), "tuning_window_ids")
    for name in tuning:
        opaque(name, "tuning id")
        require(name in windows and windows[name]["split"] == "tuning", f"{name} is not a tuning window")
    return model, sorted(paired.unique(tuning, "tuning ids"))


def score(windows_path, spec_path, clips_path, embeddings_path):
    target, windows = check_windows(paired.read_json(windows_path, "windows"))
    spec = paired.read_json(spec_path, "spec")
    model, tuning = check_spec(spec, windows)
    for path, key in ((clips_path, "clips_sha256"), (embeddings_path, "embeddings_sha256")):
        require(path.is_file() and paired.file_sha256(path) == spec[key], f"{key}: file differs from the spec")
    clips = read_clips(clips_path)
    rows = by_id(read_jsonl(embeddings_path, "embeddings"), "embeddings")
    for label, source in (("clip", clips), ("embedding row", rows)):
        missing = sorted(set(windows) - set(source))
        require(not missing, f"no {label} for {', '.join(missing[:5])}; a failure needs an explicit row")
    dimensions = FAMILIES[model["family"]][1]
    vectors = {}
    for name, window in windows.items():
        check_clip(window, clips[name])
        vectors[name] = unit_vector(rows[name], model, dimensions)
    check_harness_splits(windows, clips)

    references = sorted(n for n, w in windows.items() if w["split"] == "enrollment")
    require(len(references) >= spec["minimum_references"], "spec: too few verified references")
    for name in references:
        require(vectors[name][0] is not None, f"{name}: a verified reference has no usable embedding")

    predictions = []
    for name in sorted(n for n, w in windows.items() if w["split"] == "evaluation"):
        vector, failure = vectors[name]
        prediction = {"window_id": name, "audio_sha256": windows[name]["audio_sha256"]}
        if failure:
            prediction.update(outcome="error", reason=failure)
        else:
            similarity = math.fsum(
                math.fsum(a * b for a, b in zip(vector, vectors[r][0])) for r in references
            ) / len(references)
            if similarity >= spec["diagnostic_threshold"]:
                prediction.update(outcome="named", target_id=target)
            else:
                prediction.update(outcome="abstain", reason="below_diagnostic_threshold")
        predictions.append(prediction)
    require(predictions, "windows: nothing to evaluate")
    return {
        "windows_sha256": paired.file_sha256(windows_path),
        "spec_sha256": paired.file_sha256(spec_path),
        "embeddings_sha256": spec["embeddings_sha256"],
        "clips_sha256": spec["clips_sha256"],
        "domain": spec["domain"],
        "unselected_embedding_rows_ignored": len(set(rows) - set(windows)),
        "run": {
            "run_id": spec["run_id"], "mode": "controlled_matching", "model": model,
            "policy": {"minimum_score": spec["diagnostic_threshold"], "minimum_margin": 0.0,
                       "minimum_examples": spec["minimum_references"], "reference_scoring": "mean"},
            "enrollment_window_ids": references, "tuning_window_ids": tuning,
        },
        "predictions": predictions,
    }


def join(windows_path, labels_path, scored_paths):
    """Build the labeled manifest and both runs. Labels are read only here."""
    target, windows = check_windows(paired.read_json(windows_path, "windows"))
    labels_file = fields(paired.read_json(labels_path, "labels"), "labels", ("version", "labels"))
    require(labels_file["version"] == 1, "labels: unsupported version")
    rows = items(labels_file["labels"], "labels")
    for row in rows:
        fields(row, "label", ("id", "label"), ("speaker_id", "label_source"))
    labels = by_id(rows, "labels")
    expected = {n for n, w in windows.items() if w["split"] != "enrollment"}
    for kind, names in (("missing", expected - set(labels)), ("extra", set(labels) - expected)):
        require(not names, f"labels: {kind} for {', '.join(sorted(names)[:5])}")

    manifest = {"version": 1, "targets": [target], "windows": []}
    for name, window in windows.items():
        row = {key: window[key] for key in WINDOW}
        if window["split"] == "enrollment":
            row.update(label="target_only", speaker_id=target, label_source="human")
        else:
            row.update(labels[name])
        manifest["windows"].append(row)
    paired.check_manifest(manifest)

    scored = []
    for path in scored_paths:
        value = fields(paired.read_json(path, "scored"), "scored",
                       ("windows_sha256", "spec_sha256", "embeddings_sha256", "clips_sha256", "domain",
                        "unselected_embedding_rows_ignored", "run", "predictions"))
        require(value["windows_sha256"] == paired.file_sha256(windows_path),
                "scored: made from a different window preselection")
        scored.append(value)
    return manifest, scored


def write_new(path, value):
    try:
        with path.open("x") as file:
            file.write(json.dumps(value, indent=2, sort_keys=True) + "\n")
    except OSError as error:
        raise ContractError(f"output: cannot create ({type(error).__name__})") from None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    stages = parser.add_subparsers(dest="stage", required=True)
    scoring = stages.add_parser("score")
    for name in ("windows", "spec", "clips", "embeddings", "output"):
        scoring.add_argument(f"--{name}", required=True, type=Path)
    joining = stages.add_parser("join")
    for name in ("windows", "labels", "baseline", "candidate", "output-dir"):
        joining.add_argument(f"--{name}", required=True, type=Path)
    args = parser.parse_args(argv)
    try:
        if args.stage == "score":
            write_new(args.output, score(args.windows, args.spec, args.clips, args.embeddings))
            return 0
        manifest, scored = join(args.windows, args.labels, (args.baseline, args.candidate))
        try:
            args.output_dir.mkdir()
        except OSError as error:
            raise ContractError(f"output: needs a new directory ({type(error).__name__})") from None
        write_new(args.output_dir / "manifest.json", manifest)
        manifest_sha256 = paired.file_sha256(args.output_dir / "manifest.json")
        for name, value in zip(("baseline", "candidate"), scored):
            run = {"run": {**value["run"], "manifest_sha256": manifest_sha256},
                   "predictions": value["predictions"]}
            write_new(args.output_dir / f"{name}.json", run)
        write_new(args.output_dir / "receipt.json", {
            "windows_sha256": paired.file_sha256(args.windows),
            "labels_sha256": paired.file_sha256(args.labels),
            "manifest_sha256": manifest_sha256,
            **{name: {key: value[key] for key in
                      ("spec_sha256", "embeddings_sha256", "clips_sha256", "domain",
                       "unselected_embedding_rows_ignored")}
               for name, value in zip(("baseline", "candidate"), scored)},
        })
    except ContractError as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    raise SystemExit(main())
