#!/usr/bin/env python3
"""Read aggregate outcomes in a synthetic Jesinia review library, without identifiers."""
import argparse
import json
from pathlib import Path
import sqlite3


def summarize(db):
    db.execute("PRAGMA query_only=ON")
    db.execute("BEGIN")
    result = []
    for number, (recording,) in enumerate(
        db.execute("SELECT id FROM recordings ORDER BY created_at, id"), 1
    ):
        segments, examples = db.execute("""
            SELECT (SELECT count(*) FROM segments WHERE recording_id=?),
                   (SELECT count(*) FROM voice_examples
                    WHERE json_extract(data,'$.recording_id')=?)
        """, (recording, recording)).fetchone()
        queue = db.execute("""
            SELECT count(*), coalesce(sum(status IN ('queued','claimed')),0),
                coalesce(sum(status='cancelled'),0),
                coalesce(sum(json_extract(outcome,'$.state')='applied'),0),
                coalesce(sum(status='settled' AND
                    json_extract(outcome,'$.state') IS NOT 'applied'),0),
                coalesce(sum(attempts>1),0)
            FROM speaker_decision_queue WHERE recording_id=?
        """, (recording,)).fetchone()
        targets = db.execute("""
            SELECT count(DISTINCT json_extract(t.value,'$.segment_id'))
            FROM speaker_decision_queue q, json_each(q.data,'$.evidence.targets') t
            WHERE q.recording_id=? AND json_extract(q.outcome,'$.state')='applied'
        """, (recording,)).fetchone()[0]
        passes = db.execute("""
            SELECT count(*), sum(state='confirmed'), sum(state='suggested'),
                   sum(state='suggested' AND coalesce(newly,0)),
                   sum(state='unresolved'), sum(state='skipped')
            FROM (
              SELECT p.sequence, json_extract(o.data,'$.outcome') state,
                     json_extract(o.data,'$.newly') newly
              FROM rematch_passes p JOIN rematch_outcomes o ON o.pass_id=p.id
              WHERE p.recording_id=?
            ) GROUP BY sequence ORDER BY sequence DESC LIMIT 2
        """, (recording,))
        result.append({
            "recording_number": number,
            "stored_segments": segments,
            "current_examples": examples,
            "historical_jobs": dict(zip(
                ("total", "pending", "cancelled", "applied", "other_settled", "retried"),
                queue, strict=True)),
            "distinct_historical_applied_targets": targets,
            "passes_newest_first": [dict(zip(
                ("total", "confirmed", "suggested", "new", "unresolved", "skipped"),
                row, strict=True)) for row in passes],
        })
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("synthetic_root", type=Path)
    parser.add_argument("--require-idle", action="store_true",
                        help="Exit 1 if any choice is queued or claimed")
    args = parser.parse_args()
    review = Path(__file__).resolve().parents[4] / ".local/ui-review"
    path = args.synthetic_root.absolute() / "jesinia.db"
    if path.resolve() != path or not path.is_relative_to(review) or not path.is_file():
        parser.error("Use a disposable library under this checkout's .local/ui-review without symlinks")
    try:
        db = sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)
        try:
            rows = summarize(db)
        finally:
            db.close()
    except sqlite3.Error:
        parser.error("Cannot read this schema. Check the fixture and checkout. No migration was attempted")
    print(json.dumps(rows, indent=2))
    return int(args.require_idle and any(row["historical_jobs"]["pending"] for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
