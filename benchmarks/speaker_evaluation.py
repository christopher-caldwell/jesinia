#!/usr/bin/env python3
"""Run the public speaker embedding comparisons in stages, retaining exact trial evidence."""

import argparse
import hashlib
import json
import math
import statistics
import subprocess
import sys
import time
import wave
from collections import Counter, defaultdict
from pathlib import Path

RATE = 16_000
SPEAKRS = "speakrs-community-1-coreml"
SPEAKRS_CPU = "speakrs-community-1-cpu"
MODELS = (SPEAKRS, "camplus-lm", "redimnet2-b2")
HISTORICAL = {"score": 0.90, "margin": 0.05, "count": 2, "preference": 0.0}
MODEL_FILES = {
    "camplus.onnx": "1068e4ac3a76bb9c769e6816ef30bf89363f6e966f1d938210cb8ed4038f8e93",
    "redimnet2-b2.pt": "0545a29679a87fe1c662d2bbd05e3b3fe0d1b392832729abaa135e4079a2f77a",
    "redimnet2-v1.tar.gz": "1e7e59975ad7eef7be510641be3db3611b9b76133af37d873768d4ce40460af6",
}


def sha(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def write_json(path, value):
    with path.open("x") as file:
        json.dump(value, file, indent=2, sort_keys=True, allow_nan=False)
        file.write("\n")


def load_json(path):
    return json.loads(path.read_text())


def records(path):
    return [json.loads(line) for line in path.read_text().splitlines()]


def clip_inputs(root, split):
    rows = load_json(root / "manifest.json")["fixtures"]
    domains = {"file": "file", "microphone": "microphone", "microphone_other": "microphone",
               "system": "system"}
    results = []
    for row in rows:
        if row["split"] not in (split, "enrollment") or not row["recognition_eligible"]:
            continue
        path = (root / row["path"]).resolve()
        if not path.is_relative_to(root) or sha(path) != row["sha256"]:
            raise ValueError(f"fixture checksum mismatch: {row['id']}")
        results.append({
            "id": row["id"], "recording": row["recording"], "path": str(path),
            "duration_ms": (row["end_sample"] - row["start_sample"]) * 1000 // RATE,
            "domain": domains[row["domain"]], "sha256": row["sha256"],
        })
    return results


def candidate_engine(model, assets):
    import torch

    torch.set_num_threads(1)
    if model == "camplus-lm":
        import onnxruntime as ort
        from torchaudio.compliance.kaldi import fbank

        weight = assets / "camplus.onnx"
        if sha(weight) != MODEL_FILES[weight.name]:
            raise ValueError("CAM++ weight checksum mismatch")
        options = ort.SessionOptions()
        options.intra_op_num_threads = options.inter_op_num_threads = 1
        session = ort.InferenceSession(str(weight), sess_options=options,
                                       providers=["CPUExecutionProvider"])

        def embed(waveform):
            features = fbank(waveform * 32768, num_mel_bins=80, frame_length=25, frame_shift=10,
                             dither=0, sample_frequency=RATE, window_type="hamming", use_energy=False)
            features = (features - features.mean(dim=0)).unsqueeze(0).numpy()
            return session.run(["embs"], {"feats": features})[0].reshape(-1)

        return embed, "voxceleb_CAM++_LM/c5e01c6", f"ONNX Runtime {ort.__version__} CPU"

    weight = assets / "redimnet2-b2.pt"
    archive = assets / "redimnet2-v1.tar.gz"
    if any(sha(path) != MODEL_FILES[path.name] for path in (weight, archive)):
        raise ValueError("ReDimNet2 release checksum mismatch")
    sys.path.insert(0, str(assets / "redimnet2-1.0.0"))
    from redimnet2.redimnet2 import ReDimNet2Wrap

    checkpoint = torch.load(weight, map_location="cpu", weights_only=True)
    engine = ReDimNet2Wrap(**checkpoint["model_config"])
    engine.load_state_dict(checkpoint["state_dict"], strict=True)
    engine.eval()

    def embed(waveform):
        with torch.inference_mode():
            return engine(waveform).reshape(-1).numpy()

    return embed, "b2-vox2-lm/v1.0.0", f"PyTorch {torch.__version__} CPU"


def candidate_extract(model, assets, rows, output):
    import numpy as np
    import torch

    started = time.perf_counter()
    embed, revision, runtime = candidate_engine(model, assets)
    setup_ms = (time.perf_counter() - started) * 1000
    first = True
    with output.open("x") as handle:
        for row in rows:
            started = time.perf_counter()
            with wave.open(row["path"], "rb") as wav:
                if (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) != (RATE, 1, 2):
                    raise ValueError(f"unsupported audio for {row['id']}")
                samples = np.frombuffer(wav.readframes(wav.getnframes()), dtype="<i2")
            waveform = torch.from_numpy(samples.astype(np.float32) / 32768).unsqueeze(0)
            vector = embed(waveform)
            elapsed = time.perf_counter() - started
            norm = np.linalg.norm(vector)
            if vector.size == 0 or not np.isfinite(vector).all() or norm <= 0:
                raise ValueError(f"invalid vector for {row['id']}")
            if first and not np.allclose(vector, embed(waveform), atol=1e-6, rtol=1e-6):
                raise ValueError("repeated embedding differs")
            result = {"id": row["id"], "embedding": {
                "model": model, "revision": revision, "vector": (vector / norm).tolist(),
                "metrics": {"wall_seconds": elapsed, "model_context_reused": not first,
                            "setup_ms": setup_ms if first else None, "runtime": runtime},
            }}
            handle.write(json.dumps(result, allow_nan=False) + "\n")
            first = False


def extract(root, split, model, native, model_base):
    if split == "holdout":
        frozen = load_json(root / "frozen.json")
        if (frozen["manifest_sha256"] != sha(root / "manifest.json")
            or frozen["method_sha256"] != sha(Path(__file__).resolve())
            or model not in frozen["models"]):
            raise ValueError("holdout model and fixture manifest must match the freeze record")
    rows = clip_inputs(root, split)
    # Rotating the owner can intentionally produce the exact same waveform. Infer once.
    unique = {row["sha256"]: row for row in reversed(rows)}
    raw = root / f"{split}-{model}-unique.jsonl"
    output = root / f"{split}-{model}.jsonl"
    if model in (SPEAKRS, SPEAKRS_CPU):
        path = root / f"{split}-{model}-inputs.jsonl"
        path.write_text("".join(json.dumps(row) + "\n" for row in unique.values()))
        subprocess.run([native, model_base / "library/models", model, path, raw], check=True)
    else:
        candidate_extract(model, model_base / "models-candidates", unique.values(), raw)
    by_id = {row["id"]: row for row in records(raw)}
    with output.open("x") as handle:
        for row in rows:
            original = by_id[unique[row["sha256"]]["id"]]
            handle.write(json.dumps({**original, "id": row["id"]}, allow_nan=False) + "\n")
    print(f"{model}: {len(unique)} unique waveforms, {len(rows)} fixture rows")


def gallery_key(row):
    if row["domain"] == "system":
        return ("system", row["owner"])
    if row["domain"] in ("microphone", "microphone_other"):
        return ("microphone", None)
    return ("file", None)


def trial_scores(root, split, model):
    fixture = load_json(root / "manifest.json")["fixtures"]
    output = records(root / f"{split}-{model}.jsonl")
    vectors = {}
    for row in output:
        if "embedding" in row:
            vector = row["embedding"]["vector"]
            norm = math.hypot(*vector)
            if math.isfinite(norm) and norm > 0:
                vectors[row["id"]] = [value / norm for value in vector]
    gallery = defaultdict(lambda: defaultdict(list))
    for row in fixture:
        if row["split"] == "enrollment" and row["id"] in vectors:
            gallery[gallery_key(row)][row["speakers"][0]].append(row)

    rows = []
    for clip in fixture:
        if clip["split"] != split:
            continue
        key = gallery_key(clip)
        truth = clip["speakers"][0] if len(clip["speakers"]) == 1 else None
        if not clip["recognition_eligible"] or clip["id"] not in vectors:
            reason = "overlap" if truth is None else "underlength_or_source_excluded"
            if clip["recognition_eligible"]:
                reason = "embedding_failed_or_missing"
            rows.append({"id": clip["id"], "lineage": clip["lineage"], "domain": key[0],
                         "condition": clip["condition"], "excluded": reason})
            continue

        query = vectors[clip["id"]]
        profiles = {
            profile: [
                {"id": example["id"], "score": math.fsum(x * y for x, y in
                    zip(query, vectors[example["id"]], strict=True))}
                for example in sorted(examples, key=lambda row: (row["recording"], row["id"]))
            ]
            for profile, examples in gallery[key].items()
        }
        rows.append({
            "id": clip["id"], "lineage": clip["lineage"], "domain": key[0],
            "simulated_route": clip["domain"], "condition": clip["condition"],
            "owner": clip["owner"], "truth": truth, "profiles": profiles,
        })
    return rows


def decision(row, policy, arm, cap, historical=False):
    owner = row["owner"]
    profiles = row["profiles"]
    if arm == "owner_only":
        profiles = {name: refs for name, refs in profiles.items() if name == owner}
    elif arm == "unfamiliar":
        profiles = {name: refs for name, refs in profiles.items() if name != row["truth"]}
    ranked = sorted(
        ((name, statistics.fmean(ref["score"] for ref in refs[:cap]), len(refs[:cap]))
         for name, refs in profiles.items() if refs and (historical or len(refs[:cap]) >= policy["count"])),
        key=lambda item: (-item[1], item[0]),
    )
    if not ranked:
        return {"suggestion": None, "gate_failures": ["references"], "preference_eligible": False,
                "preference_applied": False, "genuine_runner_up": False, "scores": ranked}

    raw_best = ranked[0]
    owner_score = next((score for name, score, count in ranked if name == owner and
                        count >= policy["count"] and score >= policy["score"]), None)
    eligible = (row["domain"] == "microphone" and owner_score is not None and len(ranked) > 1
                and raw_best[1] - owner_score < policy["margin"] and arm != "owner_only")
    applied = eligible and policy["preference"] > 0
    adjusted = sorted(
        ((name, min(1, score + (policy["preference"] if applied and name == owner else 0)),
          count, score) for name, score, count in ranked),
        key=lambda item: (-item[1], item[0]),
    )
    name, score, count, raw_score = adjusted[0]
    margin = score - adjusted[1][1] if len(adjusted) > 1 else score + 1 if historical else None
    failures = []
    if count < policy["count"]:
        failures.append("references")
    if raw_score < policy["score"]:
        failures.append("similarity")
    if margin is not None and margin < policy["margin"]:
        failures.append("margin")
    return {"suggestion": name if not failures else None, "gate_failures": failures,
            "preference_eligible": eligible, "preference_applied": applied,
            "genuine_runner_up": len(ranked) > 1, "margin": margin, "scores": ranked}


def totals(trials):
    summary = Counter()
    lineages = set()
    for trial in trials:
        lineages.add(trial["lineage"])
        name, truth, owner = trial["suggestion"], trial["truth"], trial["owner"]
        summary["trials"] += 1
        summary["known" if truth else "unfamiliar"] += 1
        if name is None:
            summary["known_unknown" if truth else "unfamiliar_unknown"] += 1
        elif name == truth:
            summary["correct"] += 1
        else:
            summary["wrong"] += 1
        if owner is not None:
            summary["owner" if truth == owner else "nonowner"] += 1
            if name == owner:
                summary["owner_recovered" if name == truth else "false_owner"] += 1
        for key in ("preference_eligible", "preference_applied", "decision_changed", "added_false_owner"):
            summary[key] += bool(trial.get(key))
    return {**summary, "source_intervals": len(lineages)}


def apply(rows, policy, arm, cap, historical=False):
    for row in rows:
        actual = row["truth"]
        truth = actual if actual in row["profiles"] else None
        if arm == "unfamiliar" or (arm == "owner_only" and actual != row["owner"]):
            truth = None
        result = decision(row, policy, arm, cap, historical)
        if policy["preference"]:
            base = decision(row, {**policy, "preference": 0}, arm, cap)["suggestion"]
            after = result["suggestion"]
            result["decision_changed"] = base != after
            result["added_false_owner"] = base != row["owner"] == after and after != truth
        yield {**row, **result, "truth": truth, "reference_speaker": actual}


def with_owners(rows):
    for row in rows:
        if row["domain"] == "file":
            for owner in sorted(row["profiles"]):
                yield {**row, "owner": owner}
        else:
            yield row


def calibrate(rows, arm):
    threshold_grid = [round(value / 40, 3) for value in range(-8, 41)]
    base = totals(apply(rows, HISTORICAL, arm, 2, historical=True))
    positives = {row["owner"] for row in rows if row["owner"] == row["truth"]}
    system_gallery = arm == "multiple" and rows and rows[0]["domain"] == "system"
    if system_gallery:
        negatives = list({r["id"]: {**r, "owner": None} for r in rows}.values())
        base_unfamiliar = totals(apply(negatives, HISTORICAL, "unfamiliar", 2, historical=True))
    options = []
    for threshold in threshold_grid:
        policy = {**HISTORICAL, "score": threshold, "margin": 0 if arm == "owner_only" else 0.05}
        trials = list(apply(rows, policy, arm, 2))
        summary = totals(trials)
        recovered = {trial["owner"] for trial in trials if
                     trial["owner"] == trial["truth"] == trial["suggestion"]}
        if system_gallery:
            unfamiliar = totals(apply(negatives, policy, "unfamiliar", 2))
            summary["unknown_voice_wrong"] = unfamiliar.get("wrong", 0)
            accepted = summary.get("correct", 0) > 0 and summary["unknown_voice_wrong"] <= base_unfamiliar.get("wrong", 0)
        else:
            accepted = bool(positives) and recovered == positives and summary.get("false_owner", 0) <= base.get("false_owner", 0)
        options.append({"policy": policy, "counts": summary, "meets_development_gate": accepted})
    accepted = [option for option in options if option["meets_development_gate"]]
    if not accepted:
        return {"selected": None, "sweep": options}
    primary = "correct" if system_gallery else "owner_recovered"
    secondary = "unknown_voice_wrong" if system_gallery else "false_owner"
    best = max(accepted, key=lambda option: (option["counts"].get(primary, 0),
                                            -option["counts"].get(secondary, 0),
                                            option["policy"]["score"]))
    return {"selected": best["policy"], "sweep": options}


def summarize(root, split, model, frozen=None):
    scored = trial_scores(root, split, model)
    results = {}
    calibration = {}
    trial_rows = []
    for domain in ("file", "microphone", "system"):
        candidate_rows = [r for r in scored if r["domain"] == domain and "excluded" not in r]
        rows = list(with_owners(candidate_rows))
        results[domain] = {
            "excluded": dict(Counter(r["excluded"] for r in scored if
                                     r["domain"] == domain and "excluded" in r)),
        }
        calibration[domain] = {}
        for arm in ("owner_only", "multiple", "unfamiliar"):
            if frozen is None:
                choices = calibrate(rows, arm) if arm != "unfamiliar" else {"selected": None}
            else:
                choices = frozen[domain][arm]
            calibration[domain][arm] = choices
            if arm == "unfamiliar":
                # Score each recording interval once for the open set gallery.
                arm_rows = list({r["id"]: {**r, "owner": None} for r in rows}.values())
                selected = calibration[domain]["multiple"]["selected"]
            else:
                arm_rows, selected = rows, choices["selected"]
            variants = [
                ("historical", HISTORICAL, 2, True),
                ("one_reference_diagnostic", {**HISTORICAL, "count": 1}, 1, True),
            ]
            if selected is not None:
                variants.append(("calibrated", selected, 2, False))
                if domain == "microphone" and arm == "multiple":
                    variants.append(("preference", {**selected, "preference": 0.025}, 2, False))
            results[domain][arm] = {}
            for name, policy, cap, historical in variants:
                trials = list(apply(arm_rows, policy, arm, cap, historical))
                counts = totals(trials)
                negatives = counts.get("nonowner", 0)
                if negatives:
                    rate = counts.get("false_owner", 0) / negatives
                    z = 1.959963984540054
                    scale = 1 + z * z / negatives
                    center = rate + z * z / (2 * negatives)
                    radius = z * math.sqrt(rate * (1 - rate) / negatives + z * z / (4 * negatives * negatives))
                    counts["false_owner_interval_naive_95"] = [
                        max(0, (center - radius) / scale), min(1, (center + radius) / scale)
                    ]
                results[domain][arm][name] = counts
                trial_rows.extend({"arm": arm, "variant": name, **item} for item in trials)
    native = records(root / f"{split}-{model}-unique.jsonl")
    elapsed = [float(row["embedding"]["metrics"]["wall_seconds"]) for row in native if "embedding" in row]
    runtime = {
        "embeddings": len(elapsed), "failures": len(native) - len(elapsed),
        "first_ms": round(elapsed[0] * 1000, 2) if elapsed else None,
        "median_following_ms": round(statistics.median(elapsed[1:]) * 1000, 2) if len(elapsed) > 1 else None,
    }
    saved = {"model": model, "split": split, "counts": results, "runtime": runtime}
    write_json(root / f"{split}-{model}-results.json", saved)
    with (root / f"{split}-{model}-trials.jsonl").open("x") as file:
        for row in trial_rows:
            file.write(json.dumps(row, allow_nan=False) + "\n")
    return saved, calibration


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("extract", "freeze", "inherit-freeze", "report"))
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--split", choices=("development", "holdout"), default="development")
    parser.add_argument("--models", nargs="+", choices=(*MODELS, SPEAKRS_CPU), default=MODELS)
    parser.add_argument("--native", type=Path, default=Path("target/debug/examples/speaker_evaluation"))
    parser.add_argument("--model-base", type=Path)
    parser.add_argument("--prior-freeze", type=Path)
    parser.add_argument("--diarization-development", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    if args.action == "extract":
        for model in args.models:
            extract(root, args.split, model, args.native.resolve(), (args.model_base or root).resolve())
    elif args.action == "freeze":
        if args.diarization_development is None:
            parser.error("provide developmental diarization evidence before freezing")
        diarization = load_json(args.diarization_development)
        if not diarization.get("selected"):
            raise ValueError("developmental diarization evidence must identify selected configuration")
        policies = {model: summarize(root, "development", model)[1] for model in args.models}
        write_json(root / "frozen.json", {
            "manifest_sha256": sha(root / "manifest.json"), "models": list(args.models),
            "policies": policies, "diarization": diarization,
            "diarization_development_sha256": sha(args.diarization_development),
            "candidate_weight_sha256": MODEL_FILES,
            "preference": 0.025, "reference_cap": 2,
            "method_sha256": sha(Path(__file__).resolve()),
        })
    elif args.action == "inherit-freeze":
        if args.prior_freeze is None:
            parser.error("provide the canonical freeze record for a separate public corpus")
        freeze = load_json(args.prior_freeze)
        if freeze["method_sha256"] != sha(Path(__file__).resolve()):
            raise ValueError("scoring method differs from the canonical freeze")
        freeze["prior_freeze_sha256"] = sha(args.prior_freeze)
        freeze["manifest_sha256"] = sha(root / "manifest.json")
        freeze["models"] = [model for model in freeze["models"] if model in args.models]
        write_json(root / "frozen.json", freeze)
    else:
        freeze = load_json(root / "frozen.json")
        if freeze["manifest_sha256"] != sha(root / "manifest.json") or freeze["method_sha256"] != sha(Path(__file__).resolve()):
            raise ValueError("frozen inputs or scoring method changed")
        output = [summarize(root, "holdout", model, freeze["policies"][model])[0]
                  for model in freeze["models"]]
        write_json(root / "holdout-results.json", output)
        print(json.dumps(output, indent=2))


if __name__ == "__main__":
    main()
