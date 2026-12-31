# Suggestion review revisions

Each suggestion review includes a `review_revision`. The digest binds the stored
comparison and decision history to the Current transcript revision, source
track and timing, retained runs, and correction history. The review and submit
paths share segment eligibility. An accept or replacement targets a covered
Current segment with consistent source timing and no existing human speaker
decision, including explicit Unknown. Undo checks the original segment and
requires its suggestion correction to be the newest surviving correction on that
segment. Undo events cancel earlier edits in last-in, first-out order, so a later
edit that was undone does not block it. A live newer edit, including Unknown,
does, and so does an already-undone suggestion correction. Each of these changes
still needs a fresh review.

The desktop action carries the revision and replacement profile from the
rendered review. A successful action displays the resulting review. A conflict
requires reopening the comparison. CLI callers obtain the revision from
`speakers review-suggestion <id>` and pass the reviewed value to
`speakers resolve-suggestion <id> --review-revision <revision> --action <action>`.
An accept also takes `--segment <id>`. A replacement additionally takes
`--profile <id>`.

## Writer check

A decision takes the SQLite writer with `BEGIN IMMEDIATE`, then reads the
comparison, its decision history, the recording's retained records and the
speaker profiles on that connection. The application compares the revision and
applies eligibility to those records, and the decision and any correction are
saved before the writer is released. There is no earlier check at submit time,
so nothing can change between the check and the save. A refusal or a failed
insert drops the transaction and saves neither record. Decisions never add voice
examples.

## Verification boundary

The digest covers retained records. It does not read audio files, so a file
removed or replaced on disk is not detected until the recording's retained
records say so. A source changed and then restored to identical metadata yields
the same revision. Profile names are not part of it, so a rename after review
does not require another review. Run and correction history are included
conservatively, and unrelated changes in the recording can require review again.
The writer is held while the recording's records are read and hashed. That cost
has not been measured on long recordings.

The synthetic race fixture pauses a decision before writer acquisition, for
accept, replace, reject and undo. It then adds an Unknown or manual assignment,
adds and undoes a decision, replaces and restores Current, publishes new or
overlapping speaker evidence, changes timing, or marks the source unavailable.
Each attempt is refused with the saved records unchanged. It also removes the
replacement profile, checks that another writer waits while a checked decision
is being saved, forces the correction insert to fail, and saves unchanged
reviews.

```sh
scripts/cargo test --offline -p jesinia-database --test content_preview suggestion_admission -- --test-threads=2
```

The final synthetic run of the application, database, CLI and desktop crates
passed 438 tests with 3 ignored. The CLI tests used a simulated native bridge.
Scoped Clippy with warnings denied, offline SQLx metadata and formatting passed.

A later fix made suggestion undo use the domain correction history. Its
regression failed before the change. It covers accept and replace with single and
nested later edits that were undone, a stale review, live newer text, assignment
and Unknown edits, and an already-undone suggestion correction. Earlier
corrected text survives and no voice example is added. The domain, application
and database suites then passed 380 tests with 1 ignored, and scoped Clippy and
formatting passed. The CLI and desktop suites were linted but not rerun.
