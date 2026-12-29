#!/usr/bin/env python3
"""Prepare public AMI speaker fixtures from the manual NXT archive and headset WAVs."""

import argparse
import hashlib
import io
import itertools
import json
import wave
import zipfile
from array import array
from collections import Counter
from contextlib import ExitStack
from decimal import Decimal
from pathlib import Path
from xml.etree import ElementTree

RATE = 16_000
GUARD = RATE // 4
CHANNELS = {
    "ES2002a": {"MEE006": 0, "FEE005": 1, "MEE007": 2, "MEE008": 3},
    "ES2002b": {"MEE006": 0, "FEE005": 1, "MEE007": 2, "MEE008": 3},
    "ES2002c": {"MEE006": 0, "FEE005": 1, "MEE007": 2, "MEE008": 3},
    "ES2002d": {"MEE006": 0, "FEE005": 1, "MEE007": 3, "MEE008": 2},
}
SPLITS = {"a": "enrollment", "b": "enrollment", "c": "development", "d": "holdout"}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def file_digest(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def validate_intervals(rows):
    """Require independent splits and allow exact paired copies on the same lineage."""
    seen = {}
    for x in rows:
        if x["start_sample"] < 0 or x["end_sample"] <= x["start_sample"]:
            raise ValueError("invalid sample bounds")
        for old in seen.setdefault(x["sha256"], []):
            if old["split"] != x["split"]:
                raise ValueError("cross-split duplicate audio")
            if any(old[k] != x[k] for k in ("recording", "start_sample", "end_sample")):
                raise ValueError("cross-channel duplicate audio on different intervals")
        seen[x["sha256"]].append(x)

    ordered = sorted(rows, key=lambda x: (x["recording"], x["start_sample"], x["end_sample"]))
    for recording, group in itertools.groupby(ordered, key=lambda x: x["recording"]):
        active_end = {}
        for row in group:
            if any(end > row["start_sample"] and split != row["split"]
                   for split, end in active_end.items()):
                raise ValueError(f"cross-split interval overlap in {recording}")
            active_end[row["split"]] = max(active_end.get(row["split"], 0), row["end_sample"])


def sample(text):
    return round(Decimal(text) * RATE)


def manual_turns(archive, meeting):
    metadata = ElementTree.fromstring(archive.read("corpusResources/meetings.xml"))
    entry, = [x for x in metadata.findall("meeting") if x.get("observation") == meeting]
    speakers = {s.attrib["global_name"]: (s.attrib["nxt_agent"], int(s.attrib["channel"]))
                for s in entry.findall("speaker")}
    if {name: channel for name, (_, channel) in speakers.items()} != CHANNELS[meeting]:
        raise ValueError(f"{meeting} participant channels differ from the published mapping")
    turns = []
    for name, (agent, channel) in speakers.items():
        document = ElementTree.fromstring(archive.read(f"segments/{meeting}.{agent}.segments.xml"))
        for segment in document.findall("segment"):
            if int(segment.attrib["channel"]) != channel:
                raise ValueError(f"{meeting}.{agent} manual segment channel mismatch")
            start = sample(segment.attrib["transcriber_start"])
            end = sample(segment.attrib["transcriber_end"])
            if end > start:
                turns.append((start, end, name))
    return sorted(turns)


def clean_spans(turns):
    events = {}
    for start, end, speaker in turns:
        events.setdefault(start, Counter())[speaker] += 1
        events.setdefault(end, Counter())[speaker] -= 1
    state = Counter()
    spans = []
    previous = 0
    for instant, changes in sorted(events.items()):
        active = tuple(sorted(speaker for speaker, count in state.items() if count))
        if active and instant > previous:
            if spans and spans[-1][1] == previous and spans[-1][2] == active:
                spans[-1] = (spans[-1][0], instant, active)
            else:
                spans.append((previous, instant, active))
        state.update(changes)
        previous = instant
    return spans


def select_ranges(turns, split, maximum):
    counts = Counter()
    output = []
    enrollment_fallbacks = {}
    for start, end, active in clean_spans(turns):
        start, end = start + GUARD, min(end - GUARD, maximum)
        if end - start < RATE:
            continue
        if len(active) > 1:
            if split != "enrollment" and counts["overlap"] < 6:
                output.append((start, min(end, start + 6 * RATE), active, "overlap"))
                counts["overlap"] += 1
            continue
        duration = end - start
        if split == "enrollment":
            condition, length, limit = "enroll", 6 * RATE, 1
            fallback = enrollment_fallbacks.get(active)
            if duration >= 3 * RATE and (fallback is None or duration > fallback[1] - fallback[0]):
                enrollment_fallbacks[active] = (start, end)
            if duration < length:
                continue
        elif duration < 3 * RATE:
            condition, length, limit = "1-3s", duration, 3
        elif duration < 6 * RATE:
            condition, length, limit = "3-6s", duration, 3
        else:
            condition, length, limit = "6-12s", min(duration, 12 * RATE), 3
        bucket = (active[0], condition)
        if counts[bucket] < limit:
            output.append((start, start + length, active, condition))
            counts[bucket] += 1
    for active, (start, end) in enrollment_fallbacks.items():
        if not counts[(active[0], "enroll")]:
            output.append((start, end, active, "enroll_short_fallback"))
    return sorted(output)


def read_frames(wav, start, end):
    wav.setpos(start)
    frames = wav.readframes(end - start)
    if len(frames) != (end - start) * 2:
        raise ValueError("source clip is truncated")
    return frames


def average(frames):
    return array("h", (sum(samples) // len(frames)
                       for samples in zip(*(array("h", f) for f in frames), strict=True))).tobytes()


def wave_bytes(frames):
    target = io.BytesIO()
    with wave.open(target, "wb") as output:
        output.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
        output.writeframes(frames)
    return target.getvalue()


def select_channels(active, channels):
    yield "file", None, ("Mix-Headset",)
    by_name = {name: f"Headset-{number}" for name, number in channels.items()}
    for owner in sorted(channels):
        if len(active) == 1 and owner != active[0]:
            yield "microphone_other", owner, (by_name[active[0]],)
        else:
            yield "microphone", owner, (by_name[owner],)
        contributors = tuple(sorted(by_name[name] for name in channels if name != owner))
        yield "system", owner, contributors


def replace_bytes(path, data):
    if path.exists() and path.read_bytes() == data:
        return
    temporary = path.with_suffix(path.suffix + ".partial")
    temporary.write_bytes(data)
    temporary.replace(path)


def write_json(path, value):
    replace_bytes(path, (json.dumps(value, indent=2, sort_keys=True) + "\n").encode())


def prepare_session(root, source, archive, meeting):
    channels = CHANNELS[meeting]
    split = SPLITS[meeting[-1]]
    turns = manual_turns(archive, meeting)
    names = ["Mix-Headset", *(f"Headset-{i}" for i in range(4))]
    tracks = {name: source / f"{meeting}.{name}.wav" for name in names}
    present = {name: path for name, path in tracks.items() if path.is_file()}
    object_rows = [
        {"name": path.name, "bytes": path.stat().st_size, "sha256": file_digest(path),
         "url": f"https://groups.inf.ed.ac.uk/ami/AMICorpusMirror/amicorpus/{meeting}/audio/{path.name}"}
        for path in present.values()
    ]
    missing = [path.name for name, path in tracks.items() if name not in present]
    if not present:
        return [], object_rows, missing
    rows = []
    with ExitStack() as stack:
        wavs = {name: stack.enter_context(wave.open(str(path), "rb"))
                for name, path in present.items()}
        if any((wav.getnchannels(), wav.getsampwidth(), wav.getframerate()) != (1, 2, RATE)
               for wav in wavs.values()):
            raise ValueError(f"{meeting}: expected original mono 16 kHz PCM WAVs")
        maximum = min(wav.getnframes() for wav in wavs.values())
        ranges = select_ranges(turns, split, maximum)
        for start, end, speakers, condition in ranges:
            origin = f"{meeting}-{start}-{end}"
            eligible = end - start >= 3 * RATE and len(speakers) == 1
            for domain, owner, sources in select_channels(speakers, channels):
                if any(src not in wavs for src in sources):
                    continue
                if split == "enrollment" and owner is not None and (
                    domain == "microphone_other" or domain == "system" and owner in speakers
                ):
                    continue
                trial = f"{origin}-{domain}-{owner or 'none'}"
                rel_path = f"clips/{trial}.wav"
                frames = [read_frames(wavs[src], start, end) for src in sources]
                audio = wave_bytes(average(frames) if len(frames) > 1 else frames[0])
                replace_bytes(root / rel_path, audio)
                rows.append({
                    "id": trial, "lineage": origin, "recording": meeting, "split": split,
                    "start_sample": start, "end_sample": end, "channel": "+".join(sources),
                    "domain": domain, "owner": owner, "speakers": speakers, "condition": condition,
                    "audible_owner": owner in speakers and domain != "system",
                    "recognition_eligible": eligible and not (domain == "system" and owner in speakers),
                    "source_channels": sources, "path": rel_path, "sha256": digest(audio),
                })
    return rows, object_rows, missing


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-root", required=True, type=Path)
    parser.add_argument("--annotations", type=Path)
    parser.add_argument("--source-dir", type=Path)
    parser.add_argument("--validate-manifest", type=Path)
    args = parser.parse_args()
    root = args.run_root.resolve()
    if args.validate_manifest:
        manifest = json.loads(args.validate_manifest.read_text())
        validate_intervals(manifest["fixtures"])
        for row in manifest["fixtures"]:
            path = (root / row["path"]).resolve()
            if not path.is_relative_to(root) or file_digest(path) != row["sha256"]:
                raise ValueError(f"invalid fixture bytes: {row['id']}")
        print(f"verified {len(manifest['fixtures'])} fixture hashes")
        return
    if args.annotations is None or args.source_dir is None:
        parser.error("--source-dir and --annotations are required for preparation")
    (root / "clips").mkdir(parents=True, exist_ok=True)
    fixtures, sources, missing = [], [], []
    with zipfile.ZipFile(args.annotations) as archive:
        for meeting in CHANNELS:
            session, objects, absent = prepare_session(root, args.source_dir, archive, meeting)
            fixtures.extend(session)
            sources.extend(objects)
            missing.extend(absent)
    validate_intervals(fixtures)
    counts = Counter(f"{row['split']}/{row['domain']}" for row in fixtures)
    enrollment = {(row["recording"], row["speakers"][0]) for row in fixtures if
                  row["split"] == "enrollment" and row["domain"] == "file"}
    unmet = sorted(set((meeting, speaker) for meeting in ("ES2002a", "ES2002b")
                       for speaker in CHANNELS[meeting]) - enrollment)
    annotations = {
        "name": "AMI public manual annotations v1.6.2", "license": "CC-BY-4.0",
        "sha256": file_digest(args.annotations),
        "url": "https://groups.inf.ed.ac.uk/ami/AMICorpusAnnotations/ami_public_manual_1.6.2.zip",
    }
    manifest = {
        "version": 1, "rate": RATE, "annotations": annotations, "sources": sources,
        "fixtures": fixtures, "counts": counts, "missing": missing, "missing_file_references": unmet,
    }
    write_json(root / "manifest.json", manifest)
    print(json.dumps({"counts": counts, "missing": missing, "missing_file_references": unmet}))
    if missing or unmet or any(not any(row["split"] == split and row["domain"] == "file"
                                       for row in fixtures) for split in ("development", "holdout")):
        raise SystemExit("incomplete ES2002 coverage; partial manifest retained")


if __name__ == "__main__":
    main()
