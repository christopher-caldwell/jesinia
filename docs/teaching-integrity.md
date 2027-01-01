# Teaching from a transcript turn

Teaching requires an explicit person assignment and confirmation that the person
speaks alone. A source can be reviewed without speaker detection or with bounded
detection. Known multi-voice evidence blocks teaching. Automatic enrollment
candidates require full-source evidence. Invalid, unreadable or wrong-track
speaker intervals block teaching and candidate generation for their source.
The reader retains its fallback for unreadable run payloads.

A review binds the Current transcript revision and segment, correction history,
track and source interval, and the selected Current-compatible speaker run.
Restoring an earlier selection or assignment still advances the transcript
revision and requires a fresh review. A new qualifying speaker run also requires
a fresh review, even when it reports the same voice.

Before embedding, the service checks the source file against its retained
fingerprint and metadata where available. The embedding runs outside the SQLite
transaction. At save time, the application checks the same review on the
connection holding `BEGIN IMMEDIATE`, compares the file's fingerprint again,
and inserts the verified example before releasing the writer. Repeating a valid
teach returns the already saved example when its identity matches.

The SQLite transaction protects retained evidence. The recording work lease
coordinates Jesinia operations. Filesystem fingerprinting detects missing files
and differing bytes at the checks. An external editor can still change a file
between reads. Without retained fingerprint metadata, there is no byte identity
from the original review to compare against before embedding. The final streamed
fingerprint holds the database writer and adds time proportional to source size.
The fixtures do not measure that cost on long recordings.

## Where taught evidence comes from

An example taught from a transcript turn, including an auditioned sample, saves that turn and the correction that named the person, in the same writer as the example. Schema 32 keeps each turn and correction as a row in `voice_example_sources`, carrying over the two columns added by migration 0029. A rebuilt vector copies every row from the example it rebuilds, and the rebuild fails if that example has gone.

Every saved correction works out who the turn now belongs to and, in the same transaction, deletes examples it contributed to for anyone else. This covers edits, undo, comparison decisions and source-label apply and undo. Text changes, restating the same person and edits to other turns keep the evidence. A stale or failed correction saves neither. Restoring an assignment does not restore the evidence; teach it again.

Examples verified by hand and examples saved before 0029 have no source and are never linked afterwards or retired this way. Teaching a clip that is already saved returns it unchanged. Verifying a taught clip by hand removes its source. A clip already taught from one turn stays tied to that turn when another turn with the same interval is taught.

Replacing or deleting a transcript is not a change of attribution and retires nothing. Retired examples are deleted without a separate history. The reader does not yet say that evidence was retired.

### An example resting on several turns

`LinkedExampleWriter::save_linked_example` saves one already extracted example and two or more contributing turns in one transaction. Batch teaching uses the guarded writer, which also checks the audio fingerprint, cancellation and eligibility of the full interval before saving.

It writes only if the source record and profile are unchanged, and every turn is Current on that source, still holds the given decision for that person, and lies inside the example's 3–30 second interval. It refuses a source removed on purpose, an interval past the source's known end, audio that overlaps another person's example, and an ID already naming a different person, audio or voice model. If this person already has the same audio and model, that example is returned with its own basis untouched. The lower-level unguarded write alone does not validate the audio or detect overlapping speech.

Changing any one contributor to anyone else, Unknown, rejected or undone removes the example, including each rebuilt vector. Verifying the same clip by hand clears all of its contributors.

## Naming one turn and teaching from it

The name buttons in the desktop transcript editor call this, in Segments and Speaker review. The editor says beforehand that choosing a name also teaches from the turn, and passes the turn as the reader drew it. The result stays beside that turn, with a retry when teaching didn't finish, until the turn is changed again, the person's examples are removed or the app closes. Marking Unknown, undo and other ordinary corrections only label.

- `RecordingDetail::reviewed_turn(segment_id)` captures the turn, its source record and its edit history. Any Current turn has one, including a turn that can't teach.
- `SpeakerService::assign_and_teach(AssignAndTeachInput { turn, profile_id, confirmed })` saves the name under the enrollment writer only if all of that is unchanged, then tries to teach. An error means nothing was saved. A result means the name was saved and carries its `correction_id`.
- `TeachingOutcome` is `Saved`, `AlreadyPresent`, `Skipped(TeachingSkip)` or `Retryable { retry, reason }`.
- `SpeakerService::retry_teaching(&retry)` never writes a correction. It applies only while the same decision stands and the turn and source are unchanged. A later text edit does not block it. A later speaker decision does, even one naming the same person.

Nobody has to listen on this path, so it is stricter than teaching from a reviewed clip. It also skips a turn that other speech overlaps, a turn that can't be shown to be alone because another source's speaker detection is damaged or can't be placed in time, and audio already verified for someone else. All three are checked again when the example is written. Without speaker detection, a turn can still teach, and speech that has no timing can't be checked. A retry is held in memory and is lost when the app closes.

## Naming several picked turns

`SpeakerService::assign_and_teach_batch(AssignAndTeachBatchInput { turns, profile_id, confirmed, cancel })` runs the single-turn action over the `ReviewedTurn` values given, in order and one at a time. It never adds turns. An empty list, a repeated turn, turns from two recordings, an unknown profile or a missing confirmation reject the whole request before any write.

Each row is `Named` with its own teaching result, `NotSaved` with its error, or `NotAttempted`. A failed or stale row does not stop or reverse the others. Setting `cancel` lets the current turn finish and starts no more. Each name is its own correction. After naming, consecutive selected turns under three seconds can contribute one shared example lasting 3–30 seconds. They must share an original source with reliable timing and have no overlap or gap over one second. A full valid speaker-detection run must support one voice throughout the turns and show no competing detected speech in the intervening audio. A gap of up to one second with no detected speech is accepted as a pause; that absence is not proof of literal silence. Another untimed transcript segment blocks the join when overlap cannot be ruled out, including when its source cannot be placed in time. Reliable source-local bounds showing it lies outside the joined interval do not block the rest of the meeting. Ineligible turns keep their names. Retrying a joined example from any contributor retries the whole group without renaming anyone. The desktop counts the example once.

The desktop offers this only on the selection in Speaker review. The person picks one name, sees the count and the teaching effect, and commits. The turns are those shown when the name was picked; changing the picks, or a reload that changes one, drops the choice. Named turns leave the selection. Turns not saved or not attempted stay picked. Stop ends the run before the next turn, and unfinished teaching is retried from its row without naming it again.

## Verification

The synthetic SQLite race fixture pauses the worker during embedding or before
writer acquisition. It changes and restores an assignment, changes and restores
Current membership, publishes replacement speaker evidence or overlap, changes
segment timing, replaces audio bytes, or removes the source file. It checks that
each rejected teach leaves the example table empty, and that an unchanged review
saves one verified example. The persistence tests also exercise fresh review
after changed speaker evidence and reject malformed and wrong-track intervals.

Run the race fixture from the worktree with the pinned toolchain.

```sh
scripts/cargo test --offline -p jesinia-database --test content_preview enrollment_admission -- --test-threads=2
```

The final synthetic run passed 5 enrollment admission tests, 117 focused
application and database tests, 34 CLI tests with a simulated native bridge,
and 58 desktop tests with 2 ignored. Offline SQLx metadata, scoped Clippy with
warnings denied, formatting, and the staged diff check passed.
