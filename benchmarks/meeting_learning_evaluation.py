#!/usr/bin/env python3
"""Replay confirmed references across distinct meetings and score app selected audio."""

import argparse
import collections
import json
import math
import shutil
import statistics
import wave
import zipfile
from pathlib import Path

from meeting_candidate_evaluation import RATE, read, read_frames, source_turns, wave_bytes, write_json
from prepare_speaker_evaluation import file_digest, select_ranges

COREML = "speakrs-community-1-coreml"
B2 = "redimnet2-b2"


def prepare(root, candidate_root, primary, transfer):
    target = root / "clips"
    target.mkdir(parents=True, exist_ok=True)
    fixtures = []
    with zipfile.ZipFile(primary / "source/annotations.zip") as archive:
        for group, base in (("ES2002", primary), ("ES2003", transfer)):
            early = [row for row in read(base / "manifest.json")["fixtures"]
                     if row["split"] == "enrollment" and row["domain"] == "file"]
            never_enrolled = max(row["speakers"][0] for row in early)
            for row in early:
                if row["speakers"][0] != never_enrolled:
                    path = target / Path(row["path"]).name
                    shutil.copyfile(base / row["path"], path)
                    fixtures.append({**row, "path": f"clips/{path.name}", "group": group})
            session = group + "c"
            audio = base / "source" / f"{session}.Mix-Headset.wav"
            with wave.open(str(audio), "rb") as wav:
                turns = source_turns(archive, session)
                for start, end, speakers, selection in select_ranges(turns, "enrollment", wav.getnframes()):
                    if speakers[0] == never_enrolled:
                        continue
                    name = f"{session}-{start}-{end}-reference"
                    path = target / f"{name}.wav"
                    path.write_bytes(wave_bytes(read_frames(wav, start, end)))
                    fixtures.append({
                        "id": name, "path": f"clips/{path.name}", "group": group, "recording": session,
                        "start_sample": start, "end_sample": end, "split": "enrollment", "domain": "file",
                        "condition": selection, "speakers": speakers, "sha256": file_digest(path),
                        "recognition_eligible": True,
                    })
    candidate_results = read(candidate_root / "candidate-comparison.json")
    for suite_name, windows in candidate_results.items():
        suite = {row["id"]: row for row in read(candidate_root / f"{suite_name}-suite.json")["entries"]}
        for window in windows:
            key = window["window"]
            # VoxConverse has recording-local labels. It only contributes selection coverage.
            if suite_name != "ami" or "variants" not in window:
                continue
            source = suite[key]["audio"]
            session, anchor = key.split("-")
            with wave.open(source, "rb") as wav:
                for variant, candidates in window["variants"].items():
                    for number, candidate in enumerate(candidates):
                        name = f"{key}-{variant}-{number}"
                        path = target / f"{name}.wav"
                        payload = [read_frames(wav, start * 16, end * 16)
                                   for start, end in candidate["excerpts_ms"]]
                        path.write_bytes(wave_bytes((b"\0\0" * 2400).join(payload)))
                        duration = sum(len(chunk) // 2 for chunk in payload) + 2400 * (len(payload) - 1)
                        truth = candidate["reference_speaker"]
                        fixtures.append({
                            "id": name, "path": f"clips/{path.name}", "group": session[:-1],
                            "recording": session, "window": key, "split": "holdout", "domain": "file",
                            "condition": variant, "speakers": [truth] if truth else [],
                            "recognition_eligible": True, "start_sample": 0, "end_sample": duration,
                            "source_excerpts_ms": [[int(anchor)*1000 + a, int(anchor)*1000 + b]
                                                   for a, b in candidate["excerpts_ms"]],
                            "sha256": file_digest(path),
                        })
    counts = collections.Counter((row["group"], row["speakers"][0]) for row in fixtures if row["split"] == "enrollment")
    if len(counts) != 6 or set(counts.values()) != {3}:
        raise ValueError(f"expected three distinct public enrollment sessions per profile: {counts}")
    write_json(root / "manifest.json", {"dataset": "AMI public meetings", "fixtures": fixtures})
    print("learning replay fixture rows", len(fixtures))


def summarize(root):
    manifest = read(root / "manifest.json")
    policies = read(root / "frozen.json")["policies"]
    results = {}
    receipts = []
    for model in (COREML, B2):
        lines = (json.loads(line) for line in (root / f"holdout-{model}.jsonl").open())
        vectors = {}
        for row in lines:
            if "embedding" in row:
                vector = row["embedding"]["vector"]
                norm = math.hypot(*vector)
                vectors[row["id"]] = [x / norm for x in vector]
        gallery = collections.defaultdict(lambda: collections.defaultdict(list))
        for row in manifest["fixtures"]:
            if row["split"] == "enrollment" and row["id"] in vectors:
                gallery[row["group"]][row["speakers"][0]].append(row)
        cutoff = policies[model]["file"]["multiple"]["selected"]
        variants = collections.defaultdict(dict)
        for amount in range(4):
            for row in manifest["fixtures"]:
                if row["split"] != "holdout":
                    continue
                label = row["speakers"][0] if row["speakers"] else None
                roster = gallery[row["group"]]
                key = f'{row["group"]}/{row["condition"]}'
                counts = variants[key].setdefault(str(amount), collections.Counter())
                counts["review_actions"] += 1
                counts["listen_samples"] += row["end_sample"]
                condition = "known" if label in roster else "stranger" if label else "ambiguous"
                counts[condition] += 1
                vector = vectors.get(row["id"])
                ranked = []
                if amount and vector is not None:
                    for person, entries in roster.items():
                        refs = sorted(entries, key=lambda item: item["recording"])[:amount]
                        if len(refs) == amount:
                            scores = [math.fsum(x*y for x,y in zip(vector, vectors[r["id"]], strict=True))
                                      for r in refs]
                            ranked.append((statistics.fmean(scores), person))
                ranked.sort(reverse=True)
                suggestion = None
                if ranked and ranked[0][0] >= cutoff["score"] and (
                    len(ranked) == 1 or ranked[0][0] - ranked[1][0] >= cutoff["margin"]
                ):
                    suggestion = ranked[0][1]
                counts["correct" if suggestion and suggestion == label else
                       f"{condition}_named_wrong" if suggestion else f"{condition}_unknown"] += 1
                if vector is None:
                    counts["embedding_error"] += 1
                receipts.append({
                    "id": row["id"], "group": row["group"], "selector": row["condition"],
                    "model": model, "reference_count": amount, "condition": condition,
                    "reference_speaker": label, "suggestion": suggestion,
                    "profile_scores": {name: value for value, name in ranked},
                    "embedding_available": vector is not None,
                })
        results[model] = variants
    write_json(root / "learning-results.json", results)
    write_json(root / "learning-trials.json", receipts)
    for model, data in results.items():
        for key, series in data.items():
            print(model, key, json.dumps(series))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=("prepare", "report"))
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--candidate-root", type=Path)
    parser.add_argument("--primary", type=Path)
    parser.add_argument("--transfer", type=Path)
    args = parser.parse_args()
    if args.stage == "prepare":
        prepare(args.root.resolve(), args.candidate_root.resolve(), args.primary.resolve(), args.transfer.resolve())
    else:
        summarize(args.root.resolve())


if __name__ == "__main__":
    main()
