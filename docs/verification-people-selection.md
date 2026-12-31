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
