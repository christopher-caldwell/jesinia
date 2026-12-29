#!/usr/bin/env python3
"""Prepare independent public controls or export actual Parakeet candidate intervals."""

import argparse
import json
import shutil
import subprocess
import sys
import wave
import zipfile
from array import array
from collections import Counter
from pathlib import Path

from public_fixtures import prepare_librispeech

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from prepare_speaker_evaluation import (
    CHANNELS, RATE, digest, file_digest, prepare_session, read_frames, replace_bytes,
    validate_intervals, wave_bytes, write_json,
)


def file_row(root, path, recording, split, speakers, start=0, eligible=True):
    with wave.open(str(path), "rb") as wav:
        frames = wav.getnframes()
    return {
        "id": path.stem, "lineage": f"{recording}-{start}-{start + frames}",
        "recording": recording, "split": split, "start_sample": start,
        "end_sample": start + frames, "channel": "Mix-Headset", "domain": "file",
        "condition": "solo" if eligible else "coverage_or_overlap",
        "owner": None, "speakers": speakers, "recognition_eligible": eligible and frames >= 3 * RATE,
        "path": str(path.relative_to(root)), "sha256": file_digest(path),
    }


def clean_speech(root):
    samples = prepare_librispeech(root)
    rows = []
    for speaker in samples:
        for role, split in (("enroll", "enrollment"), ("tuning", "development"), ("heldout", "holdout")):
            for utterance in speaker[role]:
                target = root / "clips" / f"{utterance['utterance']}.wav"
                if not target.exists():
                    subprocess.run(["ffmpeg", "-v", "error", "-i", utterance["path"],
                                    "-ac", "1", "-ar", str(RATE), str(target)], check=True)
                rows.append(file_row(root, target, utterance["utterance"], split, [speaker["speaker"]]))
    return {"dataset": "LibriSpeech dev-clean historical fixture roles", "fixtures": rows}


def independent_ami(root, primary, group):
    samples = []
    by_meeting = {}
    objects = []
    for part in "abcd":
        meeting = group + part
        with zipfile.ZipFile(primary / "source/annotations.zip") as archive:
            from xml.etree import ElementTree

            metadata = ElementTree.fromstring(archive.read("corpusResources/meetings.xml"))
            item, = [row for row in metadata.findall("meeting") if row.get("observation") == meeting]
            mapping = {s.attrib["global_name"]: int(s.attrib["channel"]) for s in item.findall("speaker")}
            participants = set(mapping)
            if participants & CHANNELS["ES2002a"].keys():
                raise ValueError("additional AMI group shares speakers with ES2002")
            by_meeting[meeting] = sorted(participants)
            CHANNELS[meeting] = mapping
            rows, media, missing = prepare_session(root, root / "source", archive, meeting)
        samples.extend(row for row in rows if row["domain"] == "file")
        objects.extend(media)
        if f"{meeting}.Mix-Headset.wav" in missing:
            print(f"{meeting}: mixed track unavailable; partial result remains explicit")
    if len({tuple(names) for names in by_meeting.values()}) != 1:
        raise ValueError("additional AMI group participant continuity failed")
    return {"dataset": f"AMI independent group {group}, mixed headset", "fixtures": samples,
            "participants": by_meeting, "sources": objects}


def candidate_fixture(root, primary, cli, split):
    source_manifest = json.loads((primary / "manifest.json").read_text())
    rows = []
    for row in source_manifest["fixtures"]:
        if row["split"] == "enrollment" and row["domain"] == "file":
            source_path = primary / row["path"]
            target = root / row["path"]
            if not target.exists():
                shutil.copyfile(source_path, target)
            rows.append(row)
    report = json.loads((primary / f"diarization-{split}-run.json").read_text())["data"]
    entries = {entry["id"]: entry for entry in report["suite"]["entries"]}
    counts = Counter()
    for result in report["results"]:
        if "failure" in result:
            counts["run_failure"] += 1
            continue
        run = result["processing_run"]
        entry = entries[result["entry"]]
        raw = subprocess.check_output(
            [cli, "--data-root", primary / "library", "speakers", "candidates", run["recording_id"]],
            text=True,
        )
        candidates = [row for row in json.loads(raw)["data"] if row["run_id"] == run["id"]]
        counts["windows"] += 1
        if not candidates:
            counts["windows_without_candidates"] += 1
        reference = json.loads(Path(entry["reference"]).read_text())
        with wave.open(entry["audio"], "rb") as audio:
            for item in candidates:
                counts["candidate"] += 1
                start, end = item["local_start_ms"], item["local_end_ms"]
                length = end - start
                coverage = Counter()
                for turn in reference:
                    intersection = min(end, turn["end_ms"]) - max(start, turn["start_ms"])
                    if intersection > 0:
                        coverage[turn["speaker"]] += intersection
                order = coverage.most_common()
                solo = order and order[0][1] >= 0.8 * length and all(
                    value <= 0.1 * length for _, value in order[1:]
                )
                speakers = [order[0][0]] if solo else [name for name, _ in order]
                if not solo:
                    counts["insufficient_reference_coverage"] += 1
                begin, finish = start * RATE // 1000, end * RATE // 1000
                target = root / "clips" / f"{entry['id']}-{item['id']}.wav"
                payload = wave_bytes(read_frames(audio, begin, finish))
                replace_bytes(target, payload)
                parent, offset = entry["id"].rsplit("-", 1)
                row = file_row(root, target, parent, "holdout", speakers, begin + int(offset) * RATE, bool(solo))
                row.update({"candidate_id": item["id"], "run_id": run["id"], "window": entry["id"],
                            "source_coverage_ms": dict(coverage), "sha256": digest(payload)})
                rows.append(row)
    return {"dataset": f"AMI ES2002 app selected turns from {split}",
            "fixtures": rows, "candidate_counts": dict(counts)}


def microphone_stress(root, primary):
    source = json.loads((primary / "manifest.json").read_text())["fixtures"]
    examples = [row for row in source if row["split"] == "enrollment" and row["domain"] == "microphone"]
    for row in examples:
        target = root / row["path"]
        if not target.exists():
            shutil.copyfile(primary / row["path"], target)

    selected = {}
    for row in source:
        if row["split"] == "holdout" and row["domain"] in ("microphone", "microphone_other") and row["recognition_eligible"]:
            selected.setdefault((row["owner"], row["domain"]), row)
    variants = list(examples)
    for row in selected.values():
        with wave.open(str(primary / row["path"]), "rb") as wav:
            samples = array("h", wav.readframes(wav.getnframes()))
        delay = RATE * 120 // 1000
        transformations = {
            "clean": samples,
            "faint_minus_24_db": array("h", (round(value * 0.063095734) for value in samples)),
            "echo_120_ms": array("h", (round(0.75 * value + 0.25 * (samples[index-delay]
                                     if index >= delay else 0)) for index, value in enumerate(samples))),
            "band_limited_channel": array("h", (
                sum(samples[max(index-3, 0):index+1]) // min(index+1, 4)
                for index in range(len(samples))
            )),
        }
        for condition, audio in transformations.items():
            variant = f"{row['id']}-{condition}"
            relative = f"clips/{variant}.wav"
            encoded = wave_bytes(audio.tobytes())
            replace_bytes(root / relative, encoded)
            variants.append({**row, "id": variant, "condition": condition,
                             "path": relative, "sha256": digest(encoded)})
    return {"dataset": "paired AMI holdout microphone stress transforms",
            "fixtures": variants, "independent_test_intervals": len({row["lineage"] for row in selected.values()})}


def podcast_speech(root):
    # Episode offsets for the byte requests are estimates. The labels below are
    # assigned from the publisher's transcript after checking both ends locally.
    selected = {
        "474-dhh-1": ("474", "DHH", 12116, "payout"),
        "474-dhh-2": ("474", "DHH", 12268, "retirement for ambitious"),
        "501-dhh-1": ("501", "DHH", 2775, "state sponsored"),
        "501-dhh-2": ("501", "DHH", 2820, "reviewed the shape"),
        "461-prime-1": ("461", "ThePrimeagen", 10585, "stack variable"),
        "461-prime-2": ("461", "ThePrimeagen", 10623, "second thing"),
        "447-sualeh": ("447", "Aman", 1988, "editing of existing code"),
        "447-arvid": ("447", "Aman", 2083, "degrade latency"),
        "447-additional-guest": ("447", "Arvid", 2153, "hard for you to know"),
    }
    transcripts = {
        "474": "dhh-david-heinemeier-hansson", "501": "dhh-2",
        "461": "theprimeagen", "447": "cursor-team",
    }
    aligned = {}
    for report in ("alignment-run.json", "extra-alignment-run.json"):
        for row in json.loads((root / report).read_text())["data"]["results"]:
            text = " ".join(item["text"] for item in row.get("processing_run", {}).get("result", {}).get("raw", []))
            aligned[row["entry"]] = " ".join(text.lower().replace("-", " ").split())
    rows = []
    for name, (episode, person, seconds, anchor) in selected.items():
        if anchor not in aligned.get(name, ""):
            raise ValueError(f"{name}: did not align with the audited publisher transcript")
        begin = seconds * 12_000
        row = file_row(root, root / "clips" / f"{name}.wav", f"episode-{episode}",
                       "enrollment" if episode == "474" else "holdout", [person], seconds * RATE)
        row.update({"nominal_source_offset_seconds": seconds, "publisher_range_bytes": [begin, begin + 144_000],
                    "publisher_transcript": f"https://lexfridman.com/{transcripts[episode]}-transcript/",
                    "verified_by": "publisher speaker turn labels and local transcript alignment"})
        rows.append(row)
    return {"dataset": "Lex Fridman publisher speech excerpts and transcript labels",
            "fixtures": rows, "training_overlap": "unknown"}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("librispeech", "ami-transfer", "automatic", "microphone-stress", "podcasts"))
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--primary", type=Path)
    parser.add_argument("--cli", type=Path, default=Path("target/debug/parakeet"))
    parser.add_argument("--group", choices=("ES2003", "ES2004"), default="ES2003")
    parser.add_argument("--split", choices=("development", "holdout"), default="holdout")
    args = parser.parse_args()
    root = args.root.resolve()
    (root / "clips").mkdir(parents=True, exist_ok=True)
    if args.action == "librispeech":
        manifest = clean_speech(root)
    elif args.action == "podcasts":
        manifest = podcast_speech(root)
    elif args.primary is None:
        parser.error("--primary is required for AMI controls")
    elif args.action == "ami-transfer":
        manifest = independent_ami(root, args.primary.resolve(), args.group)
    elif args.action == "microphone-stress":
        manifest = microphone_stress(root, args.primary.resolve())
    else:
        manifest = candidate_fixture(root, args.primary.resolve(), args.cli.resolve(), args.split)
    validate_intervals(manifest["fixtures"])
    manifest["counts"] = Counter(row["split"] for row in manifest["fixtures"])
    write_json(root / "manifest.json", manifest)
    print(json.dumps(manifest["counts"]))


if __name__ == "__main__":
    main()
