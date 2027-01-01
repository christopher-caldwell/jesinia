#!/usr/bin/env python3
"""Classify local worker commit reports relative to the current worktree HEAD."""
import argparse
import re
import subprocess


def git(*args):
    return subprocess.run(["git", *args], capture_output=True, text=True, check=False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("commits", nargs="+")
    args = parser.parse_args()
    head = git("rev-parse", "--verify", "HEAD")
    if head.returncode:
        parser.error("Run from the integration worktree with an existing HEAD")
    base = head.stdout.strip()
    print("Integration HEAD", base)
    seen = set()
    status = 0
    for ref in args.commits:
        if not re.fullmatch(r"[0-9a-fA-F]{7,64}", ref):
            parser.error("Expected only hexadecimal commit hashes of at least seven characters")
        result = git("rev-parse", "--verify", "--quiet", ref + "^{commit}")
        if result.returncode:
            print(ref, "missing or ambiguous")
            status = 2
            continue
        sha = result.stdout.strip()
        if sha in seen:
            print(ref, "duplicate report")
            continue
        seen.add(sha)
        code = git("merge-base", "--is-ancestor", sha, base).returncode
        label = {0: "ancestor", 1: "inspect diff"}.get(code, "ancestry check failed")
        print(sha, label)
        status = max(status, min(code, 2))
    return status


if __name__ == "__main__":
    raise SystemExit(main())
