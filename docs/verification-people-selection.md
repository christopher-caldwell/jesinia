# People selection (issue 13, F17)

## Behavior

- People shows someone whenever a person exists: on first load, after refresh, after adding or deleting, and on returning to Speakers. A valid selection is kept; otherwise the first listed person is taken. With nobody, the onboarding state remains.
- Changing the selection clears the previous person's examples at once. Older profile-list and example responses are discarded.
- After the selected person is removed, a narrow window returns to the list.
- A sole person opens directly in a narrow window. Back to the list survives refresh and returning to Speakers.
- After the selected person is removed, the entered clip cannot be saved as an example until a suggested clip is chosen or the start or end time is edited on People. The shared time values are kept, and a same-person refresh changes nothing.
- Compare voices keeps a separate replacement identity, set only by an explicit click in that list, in People, or by adding a person. Automatic selection never sets it. Clicking a Compare voices identity no longer changes the People selection.

## Evidence

Simulated, with synthetic people and vectors in a disposable library (`crates/desktop/src/lifecycle/people_checks.rs`): single-person first load, refresh, reopening, external and confirmed deletion, empty onboarding with add and delete, late list and example responses, the rendered narrow sole-person entry and Back, and a clip left over from a removed person (disabled button click, suggested clip, typed edit). Disabling either response guard makes the late-response test fail.

`scripts/cargo test --offline -p jesinia-desktop -- --test-threads=2` (after `ulimit -Sn 1024`): 60 unit/GPUI tests passed, 2 ignored (release benchmark, packaged updater), 3 startup tests passed. `scripts/cargo clippy --offline -p jesinia-desktop --all-targets -- -D warnings` passed.

## Limitations

- No live window, hardware, real recording, model or human check.
- The narrow-window return to the list after removal is asserted through state, not rendered output.
- The restored enrollment click stops at the absent voice model, so no embedding is extracted.

## Grouped voice examples (issue 14a)

### Behavior

- Examples are grouped by recording ID, newest recording first, with the current recording title and its date and time. Identical titles stay separate groups. Long titles wrap.
- Each clip shows its time range, length and source. Times use m:ss or h:mm:ss, with a fraction only when the stored milliseconds have one. The model name is a caption.
- Play is the emphasized action. Rebuild and Remove are quiet; removal still asks first. Actions use the example's original track and milliseconds or its ID.
- If a clip's recording can't be found, the group says so and Play and rebuild are disabled with a reason. Removal stays available.
- Each load reads the recording list once, without transcripts, and applies it with the examples under the same stale-response guard.

### Evidence

Synthetic GPUI checks in a 640 px window cover grouping, identical long titles, two sources in one recording, short and hour-long offsets, play requests, removal confirmation, a rename picked up on return, the rebuild target and a missing recording. Unit checks cover time formatting and ordering. Test builds record play requests instead of playing audio.

`scripts/cargo test --offline -p jesinia-desktop -- --test-threads=2` (after `ulimit -Sn 1024`): 64 unit/GPUI tests passed, 2 ignored, 3 startup tests passed. Scoped clippy with `-D warnings` passed.

### Limitations

- No audible playback, live window or visual appearance check. Layout evidence is element bounds.
- The missing-recording case is injected by clearing the loaded recording list; no stored orphan example was created.
- A missing or moved audio file is still reported when playback is attempted, not ahead of it.
- Transcript navigation (14b) and editable times or wider timestamp changes (14c) are not included.

## Example to transcript (issue 14b)

### Behavior

- Each verified example has **Show in transcript**. It loads that recording's Current transcript only when clicked, opens it and marks one line. Nothing plays and nothing is enrolled.
- Only lines from the clip's own recording and audio source count. The clip's source-local times are moved onto the recording timeline by the source's authoritative offset, once. The line sharing the most time wins; ties go to the earliest.
- If no line can be shown, People stays open and says why under the example: no transcript, source not lined up, no lines from the source, no line with a reliable time, no overlap, or a source no longer in the recording. A missing recording disables the button.
- A transcript search that hides the line is cleared. In an already open recording, open edits are kept. Opening a different recording is refused while a transcript line, title or notes template is being edited.
- A late answer is dropped after another click, a change of person, page or People tab, removal of the example or a pending confirmation. If the open recording was refreshed meanwhile, its newer transcript is used.

### Evidence

Synthetic GPUI checks cover a 640 px window, a ten-second source offset, a later row, another source speaking at the same time, a hidden line with an open edit, a different recording with an open edit, unavailable reasons and late answers. Unit checks cover selection and each timing reason. Disabling the late-answer guard or the refreshed-transcript guard makes its test fail.

`scripts/cargo test --offline -p jesinia-desktop -- --test-threads=2` (after `ulimit -Sn 1024`): 70 unit/GPUI tests passed, 2 ignored, 3 startup tests passed. Scoped clippy with `-D warnings` passed.

### Limitations

- No live window or visual check of the row highlight; the tests check the marked line's ID and position.
- Reasons appear after a click, since People does not load transcripts ahead of time.
- The mark stays until you open another recording or change pages.
- Editable times and wider timestamp changes (14c) are not included.

## Human time inputs and labels (issue 14c)

### Behavior

- People, suggested clips, voice comparisons, cluster reviews, the Library's **Play a clip** fields and the teaching confirmation share one formatter: m:ss or h:mm:ss, with a fraction only when the milliseconds have one. Parsing and formatting use whole milliseconds with checked arithmetic.
- The People and Compare voices start and end fields accept clock times and still read a plain number as seconds. The Library clip fields still require a colon, and now also accept hours and a fraction.
- The cluster split field takes a meeting time as m:ss or h:mm:ss. It used to take milliseconds; a plain number is now refused with that explanation, never read in another unit.
- Hints say whether a time counts from the start of one audio source or is meeting time. Stored timing, offsets, exports, CLI and diagnostics are unchanged.

### Evidence

Unit checks cover round trips up to `i64::MAX` milliseconds, hour boundaries, invalid fields, overflow and which fields accept plain seconds. Synthetic GPUI clicks in a 640 px window cover a suggested clip filling the fields and the resulting play request, subsecond typed times, refused and oversized clips, the Library clip request and the cluster split request. Test builds record play and split requests instead of running audio or a diarization.

`scripts/cargo test --offline -p jesinia-desktop -- --test-threads=2` (after `ulimit -Sn 1024`): 73 unit/GPUI tests passed, 2 ignored, 3 startup tests passed. Scoped clippy with `-D warnings` passed. In one earlier full run, the unchanged hover check for `stop-recording` failed once; it passed in the following full runs and three times alone.

### Limitations

- No audio playback, live window or visual check.
- The Compare voices request itself needs a voice model and was not run; it reads the same fields through the same range check as the tested People playback.
- Transcript reading timestamps, processing progress and recovery diagnostics keep their earlier formats.
