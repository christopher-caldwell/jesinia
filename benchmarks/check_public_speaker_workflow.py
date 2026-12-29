#!/usr/bin/env python3
"""Verify the real CLI enrollment and suggestion path in the public AMI library."""

import argparse
import hashlib
import json
import subprocess
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--cli", type=Path, default=Path("target/debug/parakeet"))
    args = parser.parse_args()
    root = args.root.resolve()
    library = root / "library"
    cli = args.cli.resolve()
    fixture = json.loads((root / "manifest.json").read_text())
    rows = [row for row in fixture["fixtures"] if row["domain"] == "file"
            and row["recognition_eligible"] and row["speakers"] == ["MEE006"]]
    enrollment = [row for row in rows if row["split"] == "enrollment"]
    probe = next(row for row in rows if row["split"] == "development")

    def run(*command):
        output = subprocess.check_output([cli, "--data-root", library, *command], text=True)
        return json.loads(output)["data"]

    def attach(clip):
        path = root / clip["path"]
        assert hashlib.sha256(path.read_bytes()).hexdigest() == clip["sha256"]
        recording, = run("meetings", "import", path)["recordings"]
        track, = run("meetings", "show", recording)["tracks"]
        assert track["kind"] == "file"
        milliseconds = (clip["end_sample"] - clip["start_sample"]) * 1000 // fixture["rate"]
        return recording, track["id"], str(milliseconds)

    profile = run("speakers", "create", "Public AMI fixture MEE006")["id"]
    for sample in enrollment:
        recording, track, end = attach(sample)
        run("speakers", "enroll", profile, recording, "--track", track, "--start-ms", "0",
            "--end-ms", end, "--confirmed")
    before = run("speakers", "examples", profile)
    assert len(before) == 2 and all(ref["capture_domain"] == "file" for ref in before)
    recording, track, end = attach(probe)
    result = run("speakers", "suggest", recording, "--track", track, "--start-ms", "0",
                 "--end-ms", end, "--minimum-score", "0.90", "--minimum-margin", "0.05",
                 "--minimum-examples", "2")
    review = run("speakers", "review-suggestion", result["id"])
    assert review["suggestion"]["id"] == result["id"]
    after = run("speakers", "examples", profile)
    assert before == after
    candidates = result["decision"]["candidates"]
    assert len(candidates) == 1 and candidates[0]["examples"] == 2
    print(json.dumps({"split": "development", "fixture": probe["id"], "references_before": len(before),
                      "references_after": len(after), "score": candidates[0]["score"],
                      "suggested": result["decision"]["suggested_profile"] is not None,
                      "comparison_reloaded": True}))


if __name__ == "__main__":
    main()
