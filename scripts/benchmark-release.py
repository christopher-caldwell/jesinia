#!/usr/bin/env python3
"""Measure the packaged release at idle and replay navigation on a disposable instrumented copy."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import runpy
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

perf = runpy.run_path(str(Path(__file__).with_name("ui-performance.py")))
APP = Path("target/Parakeet Local.app")
BIN = Path("Contents/MacOS/ParakeetLocal")


@contextmanager
def desktop(executable, library, run=None):
    env = os.environ.copy()
    env.pop("PARAKEET_PERFORMANCE_DIR", None)
    if run:
        env["PARAKEET_PERFORMANCE_DIR"] = str(run)
    process = subprocess.Popen([executable, "--data-root", library], env=env)
    try:
        yield process
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


def idle(executable, library):
    accounting = perf["Accounting"]()
    with desktop(executable, library) as app:
        time.sleep(5)
        samples = []
        for _ in range(41):
            if samples:
                time.sleep(.25)
            if app.poll() is not None:
                raise RuntimeError("Release exited during idle measurement")
            samples.append((time.monotonic(), accounting.read(app.pid)))
    elapsed = samples[-1][0] - samples[0][0]
    cpu_ns = samples[-1][1]["cpu_ns"] - samples[0][1]["cpu_ns"]
    digest = hashlib.sha256()
    with executable.open("rb") as binary:
        for chunk in iter(lambda: binary.read(1024 * 1024), b""):
            digest.update(chunk)
    return dict(binary_sha256=digest.hexdigest(),
                footprint_mb=statistics.median(s["footprint_bytes"] for _, s in samples) / 1e6,
                cpu_percent=cpu_ns / elapsed / 1e7, samples=len(samples), seconds=elapsed)


def replay(root, library, cli, app_bundle, instrumented):
    for count in (60, 2000):
        fixture = root / str(count)
        subprocess.run([sys.executable, "scripts/prepare-ui-fixture.py", "--directory",
                        fixture, "--segments", str(count)], check=True)
        subprocess.run([*cli, "meetings", "import", fixture], check=True, stdout=subprocess.DEVNULL)
    bundle = root / APP.name
    shutil.copytree(app_bundle, bundle)
    executable = bundle / BIN
    shutil.copy2(instrumented, executable)
    subprocess.run(["codesign", "--force", "--sign", "-", bundle], check=True)
    run = root / "run"
    subprocess.run([sys.executable, "scripts/ui-performance.py", "prepare", "--out", run],
                   check=True)
    (run / "replay-fixture").touch()
    with desktop(executable, library, run) as app:
        time.sleep(1)
        subprocess.run([sys.executable, "scripts/ui-performance.py", "record", "--out", run,
                        "--pid", str(app.pid), "--binary", executable, "--data-root", library,
                        "--label", "release"], check=True, timeout=180)
        if app.wait(15):
            raise RuntimeError("Replay exited unsuccessfully")
    subprocess.run([sys.executable, "scripts/ui-performance.py", "report", "--out", run],
                   check=True, stdout=subprocess.DEVNULL)
    return json.loads((run / "report.json").read_text())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=Path("target/release-performance.json"))
    parser.add_argument("--app", type=Path, default=APP)
    args = parser.parse_args()
    if not (args.app / BIN).is_file():
        parser.error("Build the ordinary release bundle first")
    result = {"status": "incomplete"}
    args.out.write_text(json.dumps(result))
    probe = subprocess.check_output(["swift", "-e",
        'import Metal; import AppKit; print(MTLCreateSystemDefaultDevice() == nil || NSScreen.main == nil ? "missing" : "available")'],
        text=True).strip()
    if probe == "missing":
        args.out.write_text(json.dumps({"status": "skipped", "reason": "No Metal device or display"}))
        print("::warning::No Metal device or display. Run the release benchmark on the release Mac.")
        return
    subprocess.run(["scripts/cargo", "build", "--release", "--locked", "-p",
                    "parakeet-desktop", "--features", "performance"], check=True)
    metadata = json.loads(subprocess.check_output(
        ["scripts/cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]))
    instrumented = Path(metadata["target_directory"]) / "release/parakeet-desktop"
    with tempfile.TemporaryDirectory(prefix="parakeet-benchmark-") as temp:
        root = Path(temp).resolve()
        library = root / "library"
        cli = [args.app / BIN.parent / "parakeet", "--data-root", library]
        for action in ("create", "migrate"):
            subprocess.run([*cli, "db", action], check=True, stdout=subprocess.DEVNULL)
        result["release_idle"] = idle(args.app / BIN, library)
        result["instrumented"] = replay(root, library, cli, args.app, instrumented)
    report = result["instrumented"]
    for field in ("data_root", "executable", "pid", "process_identity"):
        report["capture"].pop(field, None)
    result["status"] = report["validity"]
    args.out.write_text(json.dumps(result, indent=2) + "\n")
    if result["status"] != "observed":
        raise SystemExit(f"Invalid release replay: {report['issues']}")
    phases = report["phases"]
    settled = [round(p["footprint_mib"]["p50"] * 1.048576, 1)
               for p in phases if p["name"].startswith("settle-")]
    print(f"Release idle {result['release_idle']['footprint_mb']:.1f} MB, "
          f"{result['release_idle']['cpu_percent']:.2f}% CPU. "
          f"Instrumented replay settled MB {settled}, "
          f"{sum(p['late_frames'] for p in phases)}/{sum(p['measured_frames'] for p in phases)} late frames.")


if __name__ == "__main__":
    main()
