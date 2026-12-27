#!/usr/bin/env python3
"""Exercise the built CLI using generated speech and an isolated SQLite library."""
import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time

MODEL = "whisper-base.en"
TEXT = "The blue bicycle is parked outside the library. Our meeting starts at nine tomorrow morning."


def check_transcript(text):
    words = text.lower().replace("9", "nine").replace(".", "").replace(",", "").split()
    assert words == TEXT.lower().replace(".", "").split(), text


def exercise(root, args):
    command = [args.binary, "--data-root", root]

    def run(*parts, bridge=None):
        env = dict(os.environ, PARAKEET_NATIVE_BRIDGE=str(bridge)) if bridge else None
        result = subprocess.run([*command, *parts], capture_output=True, timeout=300, env=env)
        response = json.loads(result.stdout)
        assert result.returncode == 0 and response["ok"], response
        return response["data"]

    run("db", "create")
    run("db", "migrate")
    if args.model_dir:
        destination = root / "models" / MODEL
        destination.mkdir(parents=True)
        for name in ("installed.json", "ggml-base.en.bin"):
            shutil.copyfile(args.model_dir / name, destination / name)
    else:
        run("models", "install", MODEL)
    assert run("models", "verify", MODEL)["verified"]
    run("models", "select", MODEL)

    sample = root / "sample.wav"
    subprocess.run(["say", "-v", "Samantha", "-o", root / "speech.aiff", TEXT], check=True)
    subprocess.run(["ffmpeg", "-loglevel", "error", "-i", root / "speech.aiff",
                    "-ar", "16000", "-ac", "1", sample], check=True)
    recording, = run("meetings", "import", sample)["recordings"]
    assert run("meetings", "import", sample)["existing"] == 1
    run("meetings", "rename", recording, "Synthetic library test")
    plan = run("meetings", "finalize", recording, "--model", MODEL)
    assert plan["status"] == "completed", plan
    assert run("meetings", "finalize", recording) == plan
    reader = run("meetings", "reader", recording)
    output = " ".join(row["text"] for row in reader["rows"])
    check_transcript(output)
    row, = run("meetings", "reader", recording, "--search", "BICYCLE")["rows"]
    segment = row["segment"]["id"]
    run("speakers", "text", segment, "The red bicycle.")
    assert "red bicycle" in run("meetings", "export", recording, "--format", "markdown")["markdown"]
    run("speakers", "undo", segment)
    check_transcript(run("meetings", "export", recording, "--format", "text")["text"])
    detail = run("meetings", "show", recording)
    assert len(detail["runs"]) == 1 and detail["recording"]["title_override"] == "Synthetic library test"
    profile = run("speakers", "create", "Fixture speaker")["id"]
    run("speakers", "rename", profile, "Example speaker")
    run("speakers", "assign", segment, profile)
    assigned = run("meetings", "reader", recording, "--search", "bicycle")["rows"][0]
    assert assigned["correction"]["speaker"] == {"Profile": profile}
    assert run("speakers", "examples", profile) == []
    run("speakers", "undo", segment)
    run("speakers", "delete", profile)
    print("Verified local file transcription, resume, edit, export and undo.", output)

    # Simulate only the device boundary. The real controller must send stop,
    # persist the meeting and complete its saved after-stop action.
    bridge = root / "fixture-bridge"
    bridge.write_text('''#!/bin/sh
set -eu
if test "$1" = play-source; then
    test -f "$2"
    test "$3" = 200
    exit 0
fi
test "$1" = record
d=$(dirname "$2")
cp "$(dirname "$0")/sample.caf" "$d/system-raw.caf"
echo '{"event":"first_buffer","source":"system","system":{"is_receiving":true}}'
read -r action
test "$action" = stop
echo '{"schema":"com.parakeet.local.capture","schemaVersion":1,"meeting":{"id":"fixture"}}' > "$d/manifest.json"
echo '{"requestedSystemAudio":true,"sourceAlignment":{"system":{"startOffsetMs":0,"sampleRate":16000,"writtenFrameCount":FRAMES,"timelineFrameCount":FRAMES,"firstBufferReceived":true,"gaps":[],"errors":[]}}}' > "$d/meeting-recording-metadata.json"
echo '{"event":"completed"}'
'''.replace("FRAMES", str(frames(sample))))
    bridge.chmod(0o700)
    track = detail["tracks"][0]["id"]
    playback = run("meetings", "play", recording, "--track", track, "--start-ms", "200",
                   "--to-end", bridge=bridge)
    assert playback["played_track"] == track and playback["to_end"]
    subprocess.run(["ffmpeg", "-loglevel", "error", "-i", sample, root / "sample.caf"], check=True)
    run("capture", "settings", "--sources", "system", "--transcribe-after-stop", "true")
    with subprocess.Popen([*command, "capture", "record", "--saved", "--health"],
                          env=dict(os.environ, PARAKEET_NATIVE_BRIDGE=str(bridge)),
                          start_new_session=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as child:
        try:
            for _ in range(100):
                if any(p.stat().st_size for p in root.glob("captures/*/events.jsonl")):
                    break
                if child.poll() is not None:
                    raise RuntimeError(child.communicate())
                time.sleep(0.1)
            else:
                raise TimeoutError("Fixture bridge did not start")
            time.sleep(1.1)
            os.killpg(child.pid, signal.SIGINT)
            stdout, stderr = child.communicate(timeout=120)
        finally:
            if child.poll() is None:
                child.kill()
    receipt = json.loads(stdout)
    assert child.returncode == 0 and receipt["ok"], receipt
    assert b'"is_receiving":true' in stderr
    meeting = receipt["data"]["recording_id"]
    assert run("meetings", "recent")[0]["id"] == meeting
    check_transcript(run("meetings", "export", meeting, "--format", "text")["text"])
    print("Verified simulated system capture, health, Ctrl-C and local after-stop transcription.")


def frames(sample):
    import wave
    with wave.open(str(sample)) as audio:
        return audio.getnframes()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O so assertions are enabled.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/debug/parakeet"))
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--model-dir", type=Path, help="Existing installed whisper-base.en directory")
    source.add_argument("--install", action="store_true", help="Download Whisper into the temporary library")
    with tempfile.TemporaryDirectory(prefix="parakeet-cli-") as folder:
        exercise(Path(folder), parser.parse_args())
