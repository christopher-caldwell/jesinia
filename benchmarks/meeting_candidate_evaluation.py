#!/usr/bin/env python3
"""Compare meeting review candidates with independent public turn annotations."""

import argparse
import collections
import json
import sys
import wave
import zipfile
from pathlib import Path
from xml.etree import ElementTree

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from prepare_speaker_evaluation import CHANNELS, RATE, file_digest, manual_turns, read_frames, wave_bytes, write_json

MODEL = "speakrs-community-1-coreml"
VARIANTS = ("current", "trim_overlap", "several_excerpts")


def read(path):
    return json.loads(path.read_text())


def source_turns(archive, session):
    if session not in CHANNELS:
        metadata = ElementTree.fromstring(archive.read("corpusResources/meetings.xml"))
        meeting, = [item for item in metadata.findall("meeting") if item.get("observation") == session]
        CHANNELS[session] = {s.attrib["global_name"]: int(s.attrib["channel"]) for s in meeting.findall("speaker")}
    return manual_turns(archive, session)


def prepare(root, primary, transfer):
    output = root / "windows"
    output.mkdir(parents=True, exist_ok=True)
    entries = []
    for dataset, data in (("ami-original-group", primary), ("ami-independent-group", transfer)):
        manifest = read(data / "manifest.json")
        session = "ES2002d" if data == primary else "ES2003d"
        used = [(row["start_sample"], row["end_sample"]) for row in manifest["fixtures"]
                if row["recording"] == session]
        if data == primary:
            used.extend((second * RATE, (second + 75) * RATE) for second in (120, 300, 480))
        with zipfile.ZipFile(primary / "source/annotations.zip") as archive:
            all_turns = source_turns(archive, session)
        path = data / "source" / f"{session}.Mix-Headset.wav"
        count = 0
        with wave.open(str(path), "rb") as audio:
            for second in range(90, audio.getnframes() // RATE - 75, 90):
                start, end = second * RATE, (second + 75) * RATE
                if any(a < end and start < b for a, b in used):
                    continue
                turns = [{"speaker": name, "start_ms": (max(start, a) - start) // 16,
                          "end_ms": (min(end, b) - start) // 16}
                         for a, b, name in all_turns if a < end and start < b]
                if len({turn["speaker"] for turn in turns}) < 2:
                    continue
                key = f"{session}-{second:04}"
                wav = output / f"{key}.wav"
                ref = output / f"{key}.json"
                wav.write_bytes(wave_bytes(read_frames(audio, start, end)))
                write_json(ref, turns)
                entries.append({"id": key, "audio": str(wav), "reference": str(ref),
                                "reference_text": None})
                count += 1
                if count == 3:
                    break
        if count != 3:
            raise ValueError(f"missing fresh {dataset} windows")
    write_json(root / "ami-suite.json", {
        "id": "ami-meeting-candidate-new-windows", "dataset": "AMI headset mix",
        "split": "holdout", "labels": "verified_public", "entries": entries, "models": [MODEL],
        "score_overlap": True, "collar_ms": 0,
    })
    media = read(primary / "voxconverse-regression/suite.json")
    media["models"] = [MODEL]
    write_json(root / "vox-suite.json", media)
    write_json(root / "selector-config.json", {
        "source_audio_sha256": {row["id"]: file_digest(Path(row["audio"])) for row in entries},
        "rule_sha256": file_digest(Path(__file__)),
        "reviewable": ">=80% dominant annotated speaker time, <=10% any other speaker time",
        "limit": 12, "trim_ms": 250, "minimum_clip_ms": 3000,
        "fragments": {"minimum_ms": 1200, "maximum_fragments": 3, "maximum_listen_ms": 12000},
    })
    print([row["id"] for row in entries])


def current(intervals):
    grouped = collections.defaultdict(list)
    for start, end, speaker in intervals:
        if end - start < 4000 or any(name != speaker and a < end and start < b for a, b, name in intervals):
            continue
        grouped[speaker].append([(start + 500, min(end - 500, start + 20500))])
    return {speaker: max(clips, key=duration) for speaker, clips in grouped.items()}


def duration(clips):
    return sum(end - start for start, end in clips)


def subtract(start, end, obstacles):
    position = start
    for a, b in obstacles:
        if position >= end:
            break
        if b <= position:
            continue
        if a > position:
            yield position, min(a, end)
        position = max(position, b)
    if position < end:
        yield position, end


def trim(intervals):
    grouped = collections.defaultdict(list)
    for start, end, speaker in intervals:
        obstacles = sorted((a - 250, b + 250) for a, b, name in intervals if name != speaker)
        for a, b in subtract(start + 250, end - 250, obstacles):
            if b - a >= 1200:
                grouped[speaker].append((a, min(b, a + 12000)))
    return grouped


def select(intervals, variant):
    if variant == "current":
        return dict(sorted(current(intervals).items())[:12])
    grouped = trim(intervals)
    selected = {}
    for speaker, fragments in sorted(grouped.items()):
        ordered = sorted(set(fragments), key=lambda pair: (pair[0] - pair[1], pair[0]))
        if variant == "trim_overlap":
            excerpts = ordered[:1]
        else:
            excerpts = []
            for start, end in ordered:
                remaining = 12000 - duration(excerpts)
                if remaining < 1200 or len(excerpts) == 3:
                    break
                if any(a < end and start < b for a, b in excerpts):
                    continue
                excerpts.append((start, min(end, start + remaining)))
        if duration(excerpts) >= 3000:
            selected[speaker] = sorted(excerpts)
    return dict(list(selected.items())[:12])


def reference_coverage(ref, clips):
    counts = collections.Counter()
    for start, end in clips:
        for row in ref:
            overlap = min(row["end_ms"], end) - max(row["start_ms"], start)
            if overlap > 0:
                counts[row["speaker"]] += overlap
    ranked = counts.most_common()
    length = duration(clips)
    if ranked and ranked[0][1] >= 0.8 * length and all(ms <= 0.1 * length for _, ms in ranked[1:]):
        return ranked[0][0]
    return None


def score(root):
    expected = read(root / "selector-config.json")
    if expected["rule_sha256"] != file_digest(Path(__file__)):
        raise ValueError("selector code changed after fixture selection")
    scored = {}
    for corpus in ("ami", "vox"):
        report = read(root / f"{corpus}-run.json")["data"]
        entries = {row["id"]: row for row in report["suite"]["entries"]}
        scored[corpus] = []
        for row in report["results"]:
            key = row["entry"]
            ref = read(Path(entries[key]["reference"]))
            result = {"window": key, "reference_speakers": len({x["speaker"] for x in ref})}
            if "failure" in row:
                result["failure"] = row["failure"]
            else:
                intervals = row["processing_run"]["result"]["intervals"]
                intervals = [(x["start_ms"], x["end_ms"], x["speaker"]) for x in intervals]
                result["variants"] = {
                    variant: [{"speaker_cluster": cluster, "excerpts_ms": clips,
                               "reference_speaker": reference_coverage(ref, clips),
                               "listen_ms": duration(clips)}
                              for cluster, clips in select(intervals, variant).items()]
                    for variant in VARIANTS
                }
            scored[corpus].append(result)
    write_json(root / "candidate-comparison.json", scored)
    for corpus, windows in scored.items():
        for variant in VARIANTS:
            rows = [x.get("variants", {}).get(variant, []) for x in windows]
            print(corpus, variant, "reviewable windows", sum(any(x["reference_speaker"] for x in y) for y in rows),
                  "clean candidates", sum(bool(x["reference_speaker"]) for y in rows for x in y),
                  "ambiguous", sum(not x["reference_speaker"] for y in rows for x in y),
                  "seconds", sum(x["listen_ms"] for y in rows for x in y) / 1000)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=("prepare", "score"))
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--primary", type=Path)
    parser.add_argument("--transfer", type=Path)
    args = parser.parse_args()
    if args.stage == "prepare":
        prepare(args.root.resolve(), args.primary.resolve(), args.transfer.resolve())
    else:
        score(args.root.resolve())


if __name__ == "__main__":
    main()
