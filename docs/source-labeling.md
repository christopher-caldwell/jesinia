# Source labeling preview

Issue 20a previews labeling one original audio source of one recording. It reads
Current and saves nothing. There is no apply step, command or screen yet, and no
voice example is read, created or changed.

## Request

`SourceLabelService::preview` takes a recording, one of its original sources, a
target, a scope and time exceptions. Nothing is inferred from the source kind or
device, and the playback mix cannot be chosen.

- A **person** target is a saved profile. A **group** target is a free label for
  a mixed source and claims no identity.
- The scope is the whole source or an explicit set of turns. A chosen turn that
  is not a Current turn of that source is a conflict.
- Exceptions are half-open `[start_ms, end_ms)` intervals on the **meeting
  clock**, the clock transcript turns carry. Source offsets were applied when the
  turns were recorded and are not applied again. A turn that shares any time with
  an exception is skipped. Touching a boundary is not sharing time.

## Skipped turns

The first matching reason is reported for each turn in scope.

| Reason | Meaning |
| --- | --- |
| `unreliable_timing` | No time, unknown source offset, or retained times disagree |
| `time_exception` | Shares time with an exception |
| `explicit_unknown` | The person marked it Unknown |
| `manual_assignment` | The person already assigned a speaker, even the same one |
| `damaged_speaker_evidence` | Speaker intervals are unreadable, invalid or for another source |
| `overlapping_voices` | Two detected voices are active at once |
| `speaker_turns` | Several detected voices take turns |
| `unconfirmed_voice` | Person target: the voice was not confirmed |
| `no_voice_evidence` | Person target: several voices exist and this turn has none |

Text edits do not block a turn. An assignment that was undone does not either.

## One person and several voices

The preview lists the voices detected on reliably timed turns in scope outside
every exception. With two or more, a person target proposes nothing until the
reviewer confirms which voices are that person, and then proposes only turns with
those voices. Confirming two voices covers a split voice. With one voice or none,
turns without detected voices are proposed too. Speaker detection uses the same
run selection as the reader, and `full_source_analysis` is false when voices may
be missing from part of the source.

## Revision

`review_revision` binds the request (target, scope, sorted exceptions), the
recording's transcript revision, the source, its Current turns and their
correction history, and the retained speaker runs. A later apply step (20b) must
recompute it and the selection on the SQLite writer, keep replacement text, and
record the label so that it can be reversed.

## Limits

- Group labels follow the same per-turn skips, so turns where several voices
  were detected are not covered by a group label either.
- Imported speaker labels on turns are not treated as voice evidence.
- Sound from another source that bled into this one is only noticed if speaker
  detection marked it as a second voice.
- A source with no speaker detection has no competing evidence to skip on. The
  reviewer's scope is all that limits a person label there.
- Group labels are not stored anywhere yet.

## Verification

Synthetic tests cover a brief other voice, turns and overlap, split voices,
exception boundaries, offset handling, source isolation, stale turn choices,
protected decisions, unreliable timing, unreadable detection and revision
changes. One test on a disposable SQLite library checks that previewing writes
nothing and that restored transcript and assignment states change the revision.

```sh
scripts/cargo test --offline -p jesinia-application source_labels -- --test-threads=2
scripts/cargo test --offline -p jesinia-database --test content_preview source_label -- --test-threads=2
```

The domain, application and database suites passed 388 tests with 1 ignored.
Formatting passed, as did Clippy with warnings denied on those three crates, the
CLI and desktop. The CLI and desktop tests were not rerun.
