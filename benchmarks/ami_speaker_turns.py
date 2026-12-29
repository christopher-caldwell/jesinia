#!/usr/bin/env python3
"""Build fixed public AMI turn scoring suites for Parakeet's benchmark CLI."""

import argparse
import json
import sys
import wave
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
from prepare_speaker_evaluation import RATE, manual_turns, read_frames, replace_bytes, wave_bytes, write_json


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("split", choices=("development", "holdout"))
    args = parser.parse_args()
    root = args.root.resolve()
    recorded = "ES2002c" if args.split == "development" else "ES2002d"
    source = root / "source"
    target = root / f"turns-{args.split}"
    target.mkdir(exist_ok=True)
    with zipfile.ZipFile(source / "annotations.zip") as archive:
        turns = manual_turns(archive, recorded)
    models = ["nemotron3-fast128", "speakrs-community-1-coreml"]
    if args.split == "holdout":
        freeze = json.loads((root / "frozen.json").read_text())
        models = [freeze["diarization"]["selected"]]
    entries = []
    with wave.open(str(source / f"{recorded}.Mix-Headset.wav"), "rb") as audio:
        for second in (120, 300, 480):
            start, end = second * RATE, (second + 75) * RATE
            key = f"{recorded}-{second:03d}"
            turns_path = target / f"{key}.reference.json"
            audio_path = target / f"{key}.wav"
            replace_bytes(audio_path, wave_bytes(read_frames(audio, start, end)))
            reference = [
                {"speaker": speaker, "start_ms": (max(begin, start) - start) * 1000 // RATE,
                 "end_ms": (min(finish, end) - start) * 1000 // RATE}
                for begin, finish, speaker in turns if begin < end and finish > start
            ]
            write_json(turns_path, reference)
            entries.append({"id": key, "audio": str(audio_path), "reference": str(turns_path),
                            "reference_text": None})
    write_json(target / "suite.json", {
        "id": f"ami-{recorded}-75s-x3", "dataset": "AMI manual v1.6.2 mixed headset",
        "split": args.split, "labels": "verified_public", "entries": entries,
        "models": models, "collar_ms": 0, "score_overlap": True,
    })


if __name__ == "__main__":
    main()
