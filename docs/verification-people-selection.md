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

## Issue 15a — Historical capture device in Audio & sources

A native recording's microphone row shows the device name saved alongside the effective input UID. The view reads recording metadata only. Older recordings, external imports and captures without usable name evidence retain the generic source label. A report that explicitly records no microphone stays authoritative. On recovery, the latest binding event supplies the device when the report contains no effective-input fields. When the report identifies a device but omits its name, only an event for the same UID can supply that name. A switch with no completed backup startup clears the earlier binding.

Source rows show source type, saved device name where available, duration and problems such as missing audio or unresolved timing. File details holds the selected source's sample rate and routine alignment status. The work uses the existing capture metadata and leaves capture routing and timing decisions alone.

Synthetic verification passed on the local Apple Silicon Mac. The native capture-health self-test verified the primary and backup names with simulated devices, including a device name change after startup and separate devices with identical names. Eight capture recovery integration tests passed, including event-only recovery, a switch without a bound backup, matching and conflicting report/event UIDs, and explicit null report fields. The desktop and startup suites passed 76 tests with two ignored desktop tests. Seven presentation tests passed, including missing and blank names, legacy and external import fallback, and a zero-frame source. The desktop synthetic capture test checks the saved source name and duration through the normal saved-recording path. Scoped Clippy with warnings denied and the format check passed. The first offline Rust link attempt needed the existing cached ONNX Runtime archive explicitly selected through `ORT_LIB_PATH`.

The native self-test used disposable synthetic audio and simulated routing. Live hardware, real recordings and rendered appearance were not verified. The temporary Swift build and fixtures were removed. The existing lane cache was retained for review.

## Issue 15b — Responsive Audio & sources

Source cards wrap using the reader panel's width. A single card fills its row, multiple cards share a row when each has room, and additional sources wrap in order. Historical device names wrap inside the card. Source selection and availability are independent, so a missing source can still be selected for its file details and relinking. Transcribe, Play a clip, File details and the speaker actions share a wrapping action row. Play source and the timeline stay above the expandable panels. The scrubber has its own full-width row with start and end times below it. Opening either panel keeps the selected source and scrub position. The redundant source button that led back to the already open Audio tab was removed.

### Desktop layout audit

- Current recording stacks microphone and system status in its live health panel. Those parallel statuses are the closest candidate for the same width-based wrapping. Keep warnings and saving feedback on full-width rows so they remain visible during capture.
- People and Compare voices share a clip form whose labels and inputs are individual wrap items. Keeping each label with its field would prevent orphaned labels at narrow widths, as in the Library clip form.
- Dictation history and processing actions already wrap. The Library transcript already switches between columns and stacked rows. Changes to these surfaces were outside this slice.

### Verification

The synthetic GPUI fixture measures rendered element bounds at 1280 and 470 pixels, with a long historical microphone name, a second available source and a third source with missing audio and metadata. It checks card and action wrapping, the full-width timeline, a pointer seek near the end, and stable action bounds and playback position while revealing file details. Clicking the second card and playing a clip records the correct source ID, start at 1125 ms and duration of 1250 ms. Selecting the missing source keeps File details available and shows Detect speakers as blocked. The existing hover test verifies the missing-audio reason. The one-source fixture verifies that its card fills the player width and checks the existing invalid-time path.

GPUI checks use computed bounds and simulated input. They do not exercise rendered pixels on a live window, physical keyboards or audio playback.

The final offline desktop run passed 74 desktop tests and 3 startup tests, with 2 desktop tests ignored. Scoped Clippy with warnings denied, pinned formatting and Git whitespace checks passed. The existing lane cache was retained, with 91 GB free on the volume.
