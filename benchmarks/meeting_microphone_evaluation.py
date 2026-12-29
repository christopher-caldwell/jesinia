#!/usr/bin/env python3
"""Test an owner verification gate on controlled public microphone mixtures."""

import argparse
import collections
import json
import math
import shutil
import statistics
import wave
from array import array
from pathlib import Path

from meeting_candidate_evaluation import RATE, file_digest, read, wave_bytes, write_json

MODELS = ("speakrs-community-1-coreml", "redimnet2-b2")


def samples(path, frames):
    with wave.open(str(path), "rb") as source:
        return array("h", source.readframes(frames))


def prepare(root, primary):
    target = root / "clips"
    target.mkdir(parents=True, exist_ok=True)
    source = read(primary / "manifest.json")["fixtures"]
    output = []
    for row in source:
        if row["split"] == "enrollment" and row["domain"] == "microphone":
            path = target / Path(row["path"]).name
            shutil.copyfile(primary / row["path"], path)
            output.append({**row, "path": f"clips/{path.name}"})
    owners = sorted({row["owner"] for row in output})
    for owner in owners:
        conditions = {
            key: [row for row in source if row["split"] == "holdout" and row["owner"] == owner
                  and row["domain"] == key and row["recognition_eligible"]][:2]
            for key in ("microphone", "microphone_other")
        }
        for index, (speaker, other) in enumerate(zip(*conditions.values(), strict=True)):
            frames = min([4*RATE, *(row["end_sample"] - row["start_sample"] for row in (speaker, other))])
            clean, background = [samples(primary / row["path"], frames) for row in (speaker, other)]
            owner_norm, other_norm = math.hypot(*clean), math.hypot(*background)
            if not owner_norm or not other_norm:
                raise ValueError("invalid interference source")
            level = owner_norm / other_norm
            for name, gain, interference, owner_present in (
                ("owner_clean", 1, 0, True),
                ("quiet_owner", 10**(-24/20), 0, True),
                ("background_only", 0, level * 10**(-12/20), False),
                ("owner_plus_background_minus_12db", 1, level * 10**(-12/20), True),
                ("owner_plus_background_minus_6db", 1, level * 10**(-6/20), True),
                ("owner_plus_other_equal_level", 1, level, True),
            ):
                mixed = [gain*a + interference*b for a,b in zip(clean, background, strict=True)]
                peak = max(abs(value) for value in mixed)
                attenuation = min(1, 32767 / peak) if peak else 1
                clip = array("h", (round(attenuation * value) for value in mixed))
                key = f"{owner}-{index}-{name}"
                path = target / f"{key}.wav"
                path.write_bytes(wave_bytes(clip.tobytes()))
                output.append({
                    "id": key, "path": f"clips/{path.name}", "split": "holdout", "recording": "ES2002d",
                    "domain": "microphone", "recognition_eligible": True, "sha256": file_digest(path),
                    "owner": owner, "owner_present": owner_present, "condition": name,
                    "start_sample": 0, "end_sample": frames,
                    "origins": [speaker["id"], other["id"]], "clip_gain_to_avoid_overflow": attenuation,
                })
    assert len(output) == 56
    write_json(root / "manifest.json", {"dataset": "simulated public mic interference", "fixtures": output})


def report(root):
    data = read(root / "manifest.json")["fixtures"]
    freeze = read(root / "frozen.json")
    results = {}
    receipts = []
    for model in MODELS:
        p = freeze["policies"][model]["microphone"]["owner_only"]["selected"]
        rows = (json.loads(line) for line in (root / f"holdout-{model}.jsonl").open())
        vectors = {}
        for row in rows:
            if "embedding" in row:
                vector = row["embedding"]["vector"]
                norm = math.hypot(*vector)
                vectors[row["id"]] = [v / norm for v in vector]
        metrics = collections.defaultdict(collections.Counter)
        for row in data:
            if row["split"] == "enrollment":
                continue
            owner = row["owner"]
            refs = [vectors[x["id"]] for x in data if x["split"] == "enrollment"
                    and x["owner"] == owner and x["id"] in vectors]
            c = metrics[row["condition"]]
            c["tested"] += 1
            if row["id"] not in vectors or len(refs) != 2:
                c["no_embedding"] += 1
                receipts.append({"id": row["id"], "model": model, "score": None})
                continue
            score = statistics.fmean(math.fsum(a*b for a,b in zip(vectors[row["id"]], ex, strict=True))
                                     for ex in refs)
            c["owner_suggested" if score >= p["score"] else "unknown"] += 1
            receipts.append({
                "id": row["id"], "model": model, "score": score,
                "owner_present": row["owner_present"], "owner_suggested": score >= p["score"],
            })
        results[model] = metrics
    write_json(root / "microphone-results.json", results)
    write_json(root / "microphone-trials.json", receipts)
    print(json.dumps(results))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("stage", choices=("prepare", "report"))
    p.add_argument("--root", type=Path, required=True)
    p.add_argument("--primary", type=Path)
    args = p.parse_args()
    if args.stage == "prepare":
        prepare(args.root.resolve(), args.primary.resolve())
    else:
        report(args.root.resolve())


if __name__ == "__main__":
    main()
