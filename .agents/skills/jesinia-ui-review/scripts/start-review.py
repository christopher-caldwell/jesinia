#!/usr/bin/env python3
"""Prepare a fresh, ignored Jesinia desktop trial from the checkout's own CLI."""
import argparse
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trial", help="new directory name inside .local/ui-review")
    options = parser.add_mutually_exclusive_group()
    options.add_argument("--segments", type=int, help="40 to 20000 synthetic text segments")
    options.add_argument("--empty", action="store_true")
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,62}", args.trial):
        parser.error("Choose a short trial name without paths")
    count = args.segments if args.segments is not None else 720
    if not 40 <= count <= 20000:
        parser.error("Expected 40 to 20000 segments")
    os.umask(0o077)
    repo = Path(__file__).resolve().parents[4]
    if Path.cwd().resolve() != repo:
        parser.error("Run from the skill's own worktree root")
    pin = Path.home() / "Library/Application Support/Parakeet Local/development-signing.sha1"
    bundle = "Jesinia Dev.app" if pin.is_file() else "Jesinia.app"
    app = Path(os.environ.get("JESINIA_APP_BUNDLE") or repo / "target" / bundle)
    cli = app / "Contents/MacOS/jesinia"
    if not cli.is_file():
        parser.error("Run scripts/build-app in this checkout first")
    trial = repo / ".local/ui-review" / args.trial
    if trial.resolve() != trial or trial.exists():
        parser.error("Use a fresh trial without symlinks")
    subprocess.run(["git", "check-ignore", "-q", str(trial / "review.md")], check=True)
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    dirty = bool(subprocess.check_output(["git", "status", "--porcelain"]))
    trial.mkdir(mode=0o700, parents=True)
    root = trial / "library"
    root.mkdir(mode=0o700)
    command = [str(cli), "--data-root", str(root)]
    with (trial / "setup.log").open("x") as log:
        def run(argv):
            subprocess.run(argv, stdout=log, stderr=subprocess.STDOUT, check=True)

        run(command + ["db", "create"])
        run(command + ["db", "migrate"])
        if not args.empty:
            artifact = str(trial / "text")
            run([sys.executable, "scripts/prepare-ui-fixture.py", "--directory", artifact,
                 "--segments", str(count)])
            run(command + ["meetings", "import", artifact])
        run(command + ["db", "verify"])
    db = sqlite3.connect((root / "jesinia.db").as_uri() + "?mode=ro", uri=True)
    try:
        actual = db.execute("SELECT count(*) FROM segments").fetchone()[0]
    finally:
        db.close()
    expected = 0 if args.empty else count
    if actual != expected:
        parser.error(f"Expected {expected} segments, found {actual}. Inspect the trial's setup.log")
    fixture = "empty" if args.empty else f"{count} synthetic text segments, no audio"
    (trial / "review.md").write_text(
        f"# {args.trial}\n\nCheckout {head}, dirty={dirty}. Confirm the running build separately.\n"
        f"Fixture {fixture}.\n\n## Build, window and sidebar\n\n## Actions, clicks and waits\n"
        "\n## Expected and observed results\n\n## Defects and retests\n\n## Unverified cases\n"
    )
    print(root.relative_to(repo))


if __name__ == "__main__":
    main()
