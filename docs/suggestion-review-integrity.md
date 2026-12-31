# Suggestion review revisions

Each suggestion review includes a `review_revision`. The digest binds the stored
comparison and decision history to the Current transcript revision, source
track and timing, retained runs, and correction history. The review and submit
paths share segment eligibility. An accept or replacement targets a covered
Current segment with consistent source timing and no existing human speaker
decision, including explicit Unknown. Undo checks the original segment and
requires its suggestion correction to remain at the top of that segment's
history.

The desktop action carries the revision and replacement profile from the
rendered review. A successful action displays the resulting review. A conflict
requires reopening the comparison. CLI callers obtain the revision from
`speakers review-suggestion <id>` and pass the reviewed value to
`speakers resolve-suggestion <id> --review-revision <revision> --action <action>`.
An accept also takes `--segment <id>`. A replacement additionally takes
`--profile <id>`.

## Verification boundary

Issue 19a checks the revision before dispatching the write. The existing
transaction still compares the decision and correction counts. Issue 19b needs
a writer-side snapshot and comparison for Current membership, retained runs,
and source changes after preflight. The digest uses retained source metadata,
so it provides no independent proof of file bytes. Run and correction history
are included conservatively. Unrelated changes in the recording can require
review again.

The synthetic persistence test rejects a review after an Unknown decision is
added and undone, after a new speaker run, and after a suggestion decision is
accepted and undone. It also checks fresh acceptance, undo and rejection,
partial-interval exclusion, and preservation of the existing voice examples.

The final synthetic suites passed 77 application and persistence tests, 34 CLI
tests with a simulated native bridge, and 58 desktop tests with 2 ignored.
Scoped Clippy with warnings denied and formatting checks passed.
