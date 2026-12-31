# Source labeling

Labeling one original audio source of one recording is previewed first, then
applied to the previewed Current turns and undone as one batch. There is no
command or source-label form yet, and no voice example is read, created or
changed. Previewing saves nothing.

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
correction history, and the retained speaker runs.

## Apply

`apply` takes the previewed request, its revision and an explicit confirmation.
Under `BEGIN IMMEDIATE` it reads the recording and profiles, repeats the preview
and requires the same revision. It refuses an empty proposed
set. It then appends one assignment per proposed turn, carrying that turn's
effective text, and commits them together. Segment payloads, the original
transcript and skipped turns are not written.

Each saved correction carries `batch: {id, size}` inside its existing record.
There is no separate batch table, so transcript and recording deletion remove the
membership with the corrections. Other corrections have no such field and are
stored as before. The result lists the exact segment and correction IDs.

## Group labels

A group label is saved as a correction with action `group` and no profile. Its
text is `batch.group` on that correction, so it is stored nowhere else and is
deleted with the correction. No profile or voice example is created. A label is
1–500 characters on one line.

It is its own human decision, apart from a person, a detected voice and explicit
Unknown. It survives text edits, and later source labels and voice suggestions
leave the turn alone. A group turn cannot teach a voice. An individual speaker
assignment or Unknown can still replace it, and undoing that brings it back.

| Where | Shown as |
| --- | --- |
| Desktop reader and saved history | `Group: <label>`, without the Confirmed tag |
| CLI reader | `speaker_provenance` kind `manual_group` with `label` |
| JSONL and XML export | speaker `Group: <label>` and `speaker_kind` `group` |
| Markdown export and meeting assistance transcript | `Group: <label>` |

A person with the same name appears without the prefix or `speaker_kind`. Meeting
assistance includes the label in its transcript as it does speaker names. A build
from before this change does not know the `group` action and shows such a turn
with its earlier speaker state, so it does not protect the label.

## Batch undo

`review_undo` can run at any later time, including after reopening the library.
It returns the batch's exact correction IDs and a revision over its turns, their
histories and the transcript revision. `undo` requires that revision and a
confirmation, repeats the review on the writer and appends one undo per turn.

The batch is undone only whole. Every saved correction must be on a Current turn
and be that turn's newest surviving edit, using the domain's last-in, first-out
history. A later text or speaker edit blocks the batch until it is undone. A turn
already undone on its own, or replaced in Current, blocks it too. The remaining
turns can still be undone one at a time.

## Limits

- Group labels follow the same per-turn skips, so turns where several voices
  were detected are not covered by a group label either.
- Imported speaker labels on turns are not treated as voice evidence.
- Sound from another source that bled into this one is only noticed if speaker
  detection marked it as a second voice.
- A source with no speaker detection has no competing evidence to skip on. The
  reviewer's scope is all that limits a person label there.
- Batch IDs are only found on the retained corrections. There is no list of
  batches yet.
- Deleting the labeled profile leaves those turns Unknown, as for any
  assignment.
- The writer is held while the recording is read, hashed and each correction
  inserted. That cost has not been measured on long recordings.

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

Apply and undo tests on disposable SQLite libraries cover protected, excepted and
text-edited turns, unchanged payloads, undo after reopening, unconfirmed,
empty and stale requests, changes made before the writer, a failure on the second
insert of both apply and undo, a second writer waiting, and later, undone and
uncovered edits.

Group tests cover reopening, all three exports, a person of the same name,
protection from later labels, suggestions and teaching, a changed label, a failed
insert, a stale review and undo. A presentation test covers the reader decision,
and the narrow-width desktop test includes a long group label. No running app was
inspected by eye.

The domain, application, presentation, database, CLI and desktop suites passed
502 tests with 3 ignored, using a simulated native bridge for the CLI. Clippy with
warnings denied, offline SQLx metadata and formatting passed.

## Desktop form and preview (20c1)

Library, Audio & sources, **Label this source…** opens the form for the selected
original source (not the mixed playback file). Previewing only reads; saving is
described under 20c2.

- Nothing is preselected. The reviewer chooses a saved person or a group name,
  then the whole source or chosen Current turns (20 per page, with playback).
- Left-out times use the meeting clock (m:ss or h:mm:ss, start included, end
  excluded). A typed time that hasn't been added blocks the preview.
- The preview shows proposed and skipped counts, a count per reason, and both
  lists of turns with playback. It warns when the source has no speaker
  detection, when detection covered only part of it, and when proposed turns
  have no detected voice.
- When several voices are detected, a person label proposes nothing until the
  reviewer confirms voices and previews again. Each voice offers one sample
  turn from those the preview counted for it: in scope, reliably timed and
  outside every left-out time. A turn with that voice alone is preferred, then
  one without a label of the reviewer's. There is no other fallback.
- Any change to the request removes the preview, and a preview that returns
  late is dropped. Changing the turns or left-out times also removes voice
  confirmations. Changing the source or recording closes the form. A change to
  the source's audio, Current turns, speaker detection or corrections removes
  the preview.
- The preview is made only if the retained records still match the ones on
  screen (`source_evidence`). If not, it is rejected, voice confirmations are
  removed and **Reload recording** refreshes the screen.

The meeting clock is the module accepted for recording review (`clock.rs`, copied
unchanged from `d2bd9a3`).

Verified with a synthetic GPUI test
(`lifecycle/source_label_checks.rs`): generated text and speaker intervals, no
audio. It covers disabled states, voice confirmation, exclusions, chosen turns
across pages, a group, a late result, layout at 760 px, which turn each voice
button plays, speaker detection and a correction changing without a reload, and
that the form saves no corrections. Application tests cover sample choice and
what counts as changed evidence.
Playback of these turns, a running app and a real recording were not checked.

## Desktop confirmation and save (20c2)

**Label N turns…** appears under a preview and is disabled when the preview
proposes nothing. It opens a confirmation naming the recording and source, the
person or group, the turn count, the scope, skipped counts by reason, left-out
times, and that nothing teaches or matches voices. Nothing is written until
**Label N turns** there; **Cancel** writes nothing.

- The confirmed request and review revision are the previewed ones, sent to the
  existing atomic apply. If the retained records changed, nothing is saved, voice
  confirmations are removed and **Reload recording** is offered.
- Editing the request, changing source, recording, tab or area, or a change to
  the records on screen withdraws the confirmation.
- Only one label can be in flight. Once submitted it completes even if the
  reviewer moves on. The current screen is never replaced with another
  recording; a failure that no longer has a form is reported as the last error.
- After saving, the recording is read again and the source shows what was
  labeled, with **Show transcript**.

Each voice sample button is identified by voice and turn, since two voices can
share one sample turn.

Verified with a second synthetic GPUI test in the same file: cancel, withdrawn
confirmation, refusal after an outside correction, double submit, person and
group saves, no voice examples created, reopening, opening another recording
during a save, a source without detection and a shared sample. A running app, a
real recording and audible playback were not checked.

## Desktop batch undo (20c3)

Once the recording has a saved source label, Audio & sources offers **Saved
source labels · Undo…** for the selected source. The list opens by itself after a
save. It is read from the retained corrections by recording, source and batch ID
(`SourceLabelService::batches`), so labels with the same name stay separate and
turns that left the Current transcript are still counted on their source.

Each entry shows the person or group, when it was saved, the turn count and the
time span, newest first. **Review undo…** shows the affected turns with their
times and text; only **Undo N labels** writes, through the existing atomic
`review_undo` and `undo`. Each turn returns to its earlier label. Voice examples
are not changed.

- A batch is undone only whole. Turns edited since, already undone, no longer
  Current or no longer retained disable it with that reason; newer edits are
  never reverted. The remaining lines can be undone one at a time.
- A person who is no longer saved is shown as such. The undo still works.
- The list and the review are refused if the retained records differ from those
  on screen (`batches` and `review_undo_shown` compare `source_evidence`), with
  **Reload recording**. The writer checks the review revision again.
- A review is returned only when the selected original source exists and every
  turn of the batch is Current on it. Evidence covers one source, so a batch of
  another source, or one spread across sources, is not found.
- Navigation, a tab change or a change to the records withdraws the review. Only
  one undo can be in flight; it completes if the reviewer moves on, without
  replacing the recording then on screen.

Verified with synthetic tests only: application tests for listing and every
protection, a database test for reading a batch after reopening, and a GPUI test
(`lifecycle/source_label_history_checks.rs`) for the list after saving and
reopening, two groups of one name, cancel, navigation, a newer edit, double
confirmation, a removed person, another recording opened during an undo and
760 px. A replaced transcript was checked only in application tests. A running
app and a real recording were not checked.
