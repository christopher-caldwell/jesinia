#!/usr/bin/env python3
"""Compare two sets of speaker identity predictions on the same preselected windows.

Reads three JSON files and writes counts. It runs no model, reads no audio, fits no
threshold and gives no pass or fail verdict. See docs/speaker-paired-comparison.md.
"""

import argparse
import hashlib
import importlib.util
import json
import math
import re
import sys
from collections import Counter
from pathlib import Path


def load_module(name, path):
    # Loaded by location so that `python3 -I` still finds the sibling tooling.
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


HERE = Path(__file__).resolve().parent
prep = load_module("prepare_speaker_evaluation", HERE.parent / "scripts" / "prepare_speaker_evaluation.py")

SPLITS = ("enrollment", "tuning", "evaluation")
DOMAINS = ("microphone", "system", "file")
LABELS = ("target_only", "other_only", "silence", "mixed", "unknown", "unreviewed")
NEGATIVES = ("other_only", "silence")
MODES = ("controlled_matching", "operational_suggestion")
FAMILIES = ("wespeaker", "redimnet2")
SCORING = ("mean", "strongest_independent")
OUTCOMES = ("named", "abstain", "error")
OPAQUE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}")
SHA256 = re.compile(r"[0-9a-f]{64}")


class ContractError(ValueError):
    """Messages name a field or an opaque ID and never quote other input."""


def require(condition, message):
    if not condition:
        raise ContractError(message)


def fields(value, what, required, optional=()):
    require(isinstance(value, dict), f"{what}: expected an object")
    missing = sorted(set(required) - set(value))
    require(not missing, f"{what}: missing {', '.join(missing)}")
    require(set(value) <= set(required) | set(optional), f"{what}: unexpected field")
    return value


def opaque(value, what):
    require(isinstance(value, str) and OPAQUE.fullmatch(value), f"{what}: not an opaque ID")
    return value


def one_of(value, choices, what):
    require(isinstance(value, str) and value in choices, f"{what}: must be one of {', '.join(choices)}")
    return value


def digest(value, what):
    require(isinstance(value, str) and SHA256.fullmatch(value), f"{what}: not a lowercase SHA-256")
    return value


def items(value, what):
    require(isinstance(value, list), f"{what}: expected an array")
    return value


def unique(values, what):
    repeated = sorted(key for key, count in Counter(values).items() if count > 1)
    require(not repeated, f"{what}: repeated {', '.join(repeated[:5])}")
    return set(values)


def file_sha256(path):
    # `speaker_evaluation.sha` needs Python 3.11; this also runs on the system 3.9.
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read_json(path, what):
    def reject_duplicate_keys(pairs):
        require(len({key for key, _ in pairs}) == len(pairs), f"{what}: repeated JSON key")
        return dict(pairs)

    try:
        return json.loads(path.read_text(), object_pairs_hook=reject_duplicate_keys)
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ContractError(f"{what}: cannot read JSON ({type(error).__name__})") from None


def check_manifest(manifest):
    fields(manifest, "manifest", ("version", "targets", "windows"))
    require(manifest["version"] == 1, "manifest: unsupported version")
    targets = unique([opaque(t, "target") for t in items(manifest["targets"], "targets")], "targets")
    require(targets, "manifest: no targets")
    windows = items(manifest["windows"], "windows")
    for window in windows:
        fields(window, "window",
               ("id", "split", "meeting_id", "recording_id", "domain", "start_ms", "end_ms",
                "audio_sha256", "label"),
               ("speaker_id", "label_source"))
        name = opaque(window["id"], "window id")
        one_of(window["split"], SPLITS, f"{name} split")
        one_of(window["domain"], DOMAINS, f"{name} domain")
        opaque(window["meeting_id"], f"{name} meeting_id")
        opaque(window["recording_id"], f"{name} recording_id")
        digest(window["audio_sha256"], f"{name} audio_sha256")
        start, end = window["start_ms"], window["end_ms"]
        require(type(start) is int and type(end) is int and 0 <= start < end, f"{name}: invalid bounds")
        label = one_of(window["label"], LABELS, f"{name} label")
        if label != "unreviewed":
            require(window.get("label_source") == "human", f"{name}: a label needs label_source human")
        speaker = window.get("speaker_id")
        if speaker is not None:
            opaque(speaker, f"{name} speaker_id")
        if label == "target_only":
            require(speaker in targets, f"{name}: target_only needs a listed target speaker_id")
        elif label == "other_only":
            require(speaker not in targets, f"{name}: other_only cannot name a target")
        else:
            require(speaker is None, f"{name}: {label} takes no speaker_id")
        if window["split"] == "enrollment":
            require(label == "target_only", f"{name}: enrollment needs a human target_only label")
    unique([w["id"] for w in windows], "window ids")
    check_independence(windows)
    return targets, {w["id"]: w for w in windows}


def check_independence(windows):
    """No meeting or audio may serve two splits, and no evaluation audio counts twice."""
    meeting_split, recording_meeting = {}, {}
    for window in windows:
        meeting, recording = window["meeting_id"], window["recording_id"]
        require(meeting_split.setdefault(meeting, window["split"]) == window["split"],
                f"meeting {meeting}: used by more than one split")
        require(recording_meeting.setdefault(recording, meeting) == meeting,
                f"recording {recording}: belongs to two meetings")
    try:
        prep.validate_intervals([
            {"sha256": w["audio_sha256"], "split": w["split"], "recording": w["recording_id"],
             "start_sample": w["start_ms"], "end_sample": w["end_ms"]}
            for w in windows
        ])
    except ValueError as error:
        raise ContractError(f"manifest: {error}") from None
    scored = [w for w in windows if w["split"] == "evaluation"]
    unique([w["audio_sha256"] for w in scored], "evaluation audio")
    reached = {}
    for window in sorted(scored, key=lambda w: (w["start_ms"], w["end_ms"])):
        key = (window["recording_id"], window["domain"])
        require(window["start_ms"] >= reached.get(key, 0),
                f"{window['id']}: overlaps another evaluation window on the same source")
        reached[key] = window["end_ms"]


def check_run(run, what, manifest_sha256, targets, windows):
    fields(run, what, ("run", "predictions"))
    header = fields(run["run"], f"{what} run",
                    ("run_id", "mode", "manifest_sha256", "model", "policy",
                     "enrollment_window_ids", "tuning_window_ids"))
    opaque(header["run_id"], f"{what} run_id")
    one_of(header["mode"], MODES, f"{what} mode")
    require(header["manifest_sha256"] == manifest_sha256, f"{what}: made for a different manifest")

    model = fields(header["model"], f"{what} model",
                   ("family", "model_id", "revision", "runtime", "preprocessing", "weights_sha256"))
    one_of(model["family"], FAMILIES, f"{what} model family")
    for key in ("model_id", "revision", "runtime", "preprocessing"):
        require(isinstance(model[key], str) and model[key].strip(), f"{what}: unpinned {key}")
    digest(model["weights_sha256"], f"{what} weights_sha256")

    policy = fields(header["policy"], f"{what} policy",
                    ("minimum_score", "minimum_margin", "minimum_examples", "reference_scoring"))
    for key in ("minimum_score", "minimum_margin"):
        require(type(policy[key]) in (int, float) and math.isfinite(policy[key]),
                f"{what}: {key} must be a finite number")
    require(type(policy["minimum_examples"]) is int and policy["minimum_examples"] > 0,
            f"{what}: minimum_examples must be a positive integer")
    one_of(policy["reference_scoring"], SCORING, f"{what} reference_scoring")

    for split in ("enrollment", "tuning"):
        ids = items(header[f"{split}_window_ids"], f"{what} {split}_window_ids")
        unique([opaque(i, f"{what} {split} id") for i in ids], f"{what} {split} ids")
        for i in ids:
            require(i in windows and windows[i]["split"] == split,
                    f"{what}: {i} is not a {split} window")
    enrolled = {windows[i]["speaker_id"] for i in header["enrollment_window_ids"]}
    require(enrolled == targets, f"{what}: every target needs enrollment evidence")

    evaluation_ids = {i for i, w in windows.items() if w["split"] == "evaluation"}
    predictions = items(run["predictions"], f"{what} predictions")
    for prediction in predictions:
        fields(prediction, f"{what} prediction", ("window_id", "audio_sha256", "outcome"),
               ("target_id", "reason"))
        opaque(prediction["window_id"], f"{what} window_id")
    seen = unique([p["window_id"] for p in predictions], f"{what} predictions")
    for label, ids in (("missing", evaluation_ids - seen), ("extra", seen - evaluation_ids)):
        require(not ids, f"{what}: {label} predictions for {', '.join(sorted(ids)[:5])}")
    for prediction in predictions:
        name = prediction["window_id"]
        require(prediction["audio_sha256"] == windows[name]["audio_sha256"],
                f"{what}: {name} was predicted from different audio")
        outcome = one_of(prediction["outcome"], OUTCOMES, f"{what} {name} outcome")
        if outcome == "named":
            require(prediction.get("target_id") in targets, f"{what}: {name} names an unlisted target")
        else:
            require("target_id" not in prediction, f"{what}: {name} has a target without naming")
        if "reason" in prediction:
            opaque(prediction["reason"], f"{what} {name} reason")
    return header, {p["window_id"]: p for p in predictions}


def category(window, prediction):
    if prediction["outcome"] != "named":
        return prediction["outcome"]
    if window["label"] == "target_only":
        return "correct" if prediction["target_id"] == window["speaker_id"] else "wrong_name"
    return "false_name" if window["label"] in NEGATIVES else "named"


def good(label, outcome):
    """Only labels with a known right answer can be good or bad."""
    return outcome == ("correct" if label == "target_only" else "abstain")


def measure(windows, predictions, label, domain_windows):
    selected = [w for w in domain_windows if w["label"] == label]
    counts = Counter(category(w, predictions[w["id"]]) for w in selected)
    total, errors = len(selected), counts["error"]
    result = {
        "windows": total,
        "meetings": len({w["meeting_id"] for w in selected}),
        "speakers": len({w["speaker_id"] for w in selected if w.get("speaker_id")}),
        "answered": total - errors,
        "errors": errors,
        "abstentions": counts["abstain"],
    }
    # A rate with nothing answered would read as safety that was never observed.
    status = "measured" if total - errors else "not_measured"
    rate = lambda n: n / total if status == "measured" else None
    count = lambda n: n if status == "measured" else None
    if label == "target_only":
        result.update(correct=counts["correct"], wrong_names=counts["wrong_name"],
                      recall=rate(counts["correct"]))
    elif label in NEGATIVES:
        key = "silent_triggers" if label == "silence" else "false_target_names"
        result.update({key: count(counts["false_name"]), f"{key}_rate": rate(counts["false_name"])})
        result["lower_bound_because_of_errors"] = errors > 0
    else:
        result.update(named=counts["named"])
    result["status"] = "not_scored" if label not in ("target_only", *NEGATIVES) else status
    return result


def paired(windows, baseline, candidate, domain_windows):
    output = {}
    for label in LABELS:
        selected = sorted((w for w in domain_windows if w["label"] == label), key=lambda w: w["id"])
        transitions, gains, losses, changed = Counter(), [], [], []
        for window in selected:
            before, after = (category(window, run[window["id"]]) for run in (baseline, candidate))
            transitions[f"{before}>{after}"] += 1
            old, new = (run[window["id"]].get("target_id") for run in (baseline, candidate))
            if before != after or old != new:
                changed.append(window["id"])
            if label == "target_only" or label in NEGATIVES:
                was, now = good(label, before), good(label, after)
                if now and not was:
                    gains.append(window["id"])
                if was and not now:
                    losses.append(window["id"])
        entry = {"windows": len(selected), "transitions": dict(sorted(transitions.items())),
                 "changed": changed}
        if label == "target_only" or label in NEGATIVES:
            entry.update(gains=gains, losses=losses)
        if label in NEGATIVES:
            # Listed on their own so that gains elsewhere can never offset them.
            entry["new_false_names"] = [
                w["id"] for w in selected
                if category(w, candidate[w["id"]]) == "false_name"
                and category(w, baseline[w["id"]]) != "false_name"
            ]
        output[label] = entry
    return output


def domain_warnings(domain_windows, windows, header, runs):
    labels = Counter(w["label"] for w in domain_windows)
    warnings = []
    for label in ("target_only", *NEGATIVES):
        if not labels[label]:
            warnings.append(f"{label}_not_measured")
    unscored = labels["unknown"] + labels["unreviewed"]
    if unscored:
        warnings.append("unscored_windows_present")
        if any(predictions[w["id"]]["outcome"] == "named" for predictions in runs
               for w in domain_windows if w["label"] in ("unknown", "unreviewed")):
            warnings.append("names_on_unscored_windows")
    enrolled = {(windows[i]["speaker_id"], windows[i]["domain"]) for i in header["enrollment_window_ids"]}
    if any(w["label"] == "target_only" and (w["speaker_id"], w["domain"]) not in enrolled
           for w in domain_windows):
        warnings.append("target_without_same_domain_enrollment")
    if any(predictions[w["id"]]["outcome"] == "error" for predictions in runs for w in domain_windows):
        warnings.append("errors_present")
    return warnings


def compare(manifest, manifest_sha256, baseline, candidate):
    targets, windows = check_manifest(manifest)
    base_header, base = check_run(baseline, "baseline", manifest_sha256, targets, windows)
    next_header, after = check_run(candidate, "candidate", manifest_sha256, targets, windows)
    require(base_header["mode"] == next_header["mode"],
            "controlled matching and operational suggestions cannot be paired")
    require(set(base_header["enrollment_window_ids"]) == set(next_header["enrollment_window_ids"]),
            "baseline and candidate used different enrollment evidence")

    domains = {}
    for domain in DOMAINS:
        selected = [w for w in windows.values() if w["split"] == "evaluation" and w["domain"] == domain]
        if not selected:
            domains[domain] = {"status": "not_measured", "windows": 0}
            continue
        domains[domain] = {
            "status": "evaluated",
            "windows": len(selected),
            "warnings": domain_warnings(selected, windows, base_header, (base, after)),
            "baseline": {label: measure(windows, base, label, selected) for label in LABELS},
            "candidate": {label: measure(windows, after, label, selected) for label in LABELS},
            "paired": paired(windows, base, after, selected),
        }
    pins = lambda header: {key: header[key] for key in ("run_id", "model", "policy", "tuning_window_ids")}
    return {
        "mode": base_header["mode"],
        "verdict": "none",
        "baseline": pins(base_header),
        "candidate": pins(next_header),
        "domains": domains,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("manifest", "baseline", "candidate"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--output", type=Path, help="new file; an existing one is never replaced")
    args = parser.parse_args(argv)
    try:
        manifest = read_json(args.manifest, "manifest")
        manifest_sha256 = file_sha256(args.manifest)
        report = compare(manifest, manifest_sha256,
                         read_json(args.baseline, "baseline"), read_json(args.candidate, "candidate"))
        report["inputs_sha256"] = {
            name: file_sha256(getattr(args, name)) for name in ("manifest", "baseline", "candidate")
        }
        if args.output:
            try:
                with args.output.open("x") as file:
                    file.write(json.dumps(report, indent=2, sort_keys=True) + "\n")
            except OSError as error:
                raise ContractError(f"output: cannot create ({type(error).__name__})") from None
        else:
            print(json.dumps(report, indent=2, sort_keys=True))
    except ContractError as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    raise SystemExit(main())
