# Disabled controls

A disabled control says why and what to do. One `Blocker` (`crates/desktop/src/availability.rs`)
decides both: `gated(id, control, blocker)` disables the control, shows the explanation on hover
and gives it to accessibility clients. The native status menu uses the same blockers. Handlers
keep their guards and use the same decision where one exists.

A disabled GPUI button ignores input, so a transparent layer above it receives the pointer. Put
sizing and alignment on the wrapper that `gated` returns, not on the control. A disabled control
is not a keyboard stop, so keyboard-only users do not see the hover text.

## Migrated (parts 7a, 7b and 7c)

| Where | Controls |
|---|---|
| Meetings | Start recording, Stop & save, retry recent meetings |
| Recording settings | Sources, preferred and backup microphone, refresh, after recording, meeting model choices |
| Dictation and its settings | Enable and disable dictation, shortcut enable/remove/presets/record, keep-model-loaded choices, restoration, clear request, login item buttons |
| Native status menu | Enable and disable dictation, start and stop meeting, Quit. Status rows say they are not commands |
| Library and reader | Transcribe, YouTube import, save title, line playback, speaker assignment, teach voice and its clip, save and undo correction, detect speakers, word estimates, retry run |
| Transcript review | Accept, discard, restore, reload, preview pages, review of saved edits and its pages and history buttons |
| Analysis and speakers | Prepared voices, analysis runs, pilot settings, rebuild and save voice example, inspect, split, merge and undo clusters |
| Processing | Cancel, resume, dismiss and restore |
| Confirmation dialog | The confirm button, for every action it confirms |
| Recording audio and deletion | Protect, review, cancel, remove, resume, restore, refresh, delete transcript or recording, and the deletion review, confirm and cancel |
| Processing scratch | Refresh usage, previews, save policy, review files, saved reviews, move to recovery, restore |
| Content retention | Read and refresh saved settings, preview, use saved settings, save, enable and disable automatic deletion, first and next page |

The application menu and native pop-up menus have no disabled items.

Line playback distinguishes removed audio, a missing file, a line without a reliable time and
audio that isn't lined up with it. Transcript decisions report their own reason from the same
function that builds the request.

Handler refusals in this scope:

- Cluster inspect, split, merge and undo are now disabled with a reason instead of refusing or
  doing nothing after a click.
- Text input is still checked on click and answered with a message: clip times, a cluster split
  time, matching thresholds and an empty name.
- Enrollment `Play clip`, `Play source` and the sliders only appear with available audio. The
  conversation seek bar and `Play conversation` report a playback error if audio can't be read.

Recording audio controls wait while the panel is working. Delete transcript and Delete
recording also wait for an open removal review; a blocked review has no Cancel button, so the
reason points to Refresh. Scratch review needs a current measurement, which saving the policy
discards. Preview content retention needs every After age value to be valid.

While an update installs, the window shows only its progress message, so these screens have no
installing reason. Page buttons that lead nowhere are hidden. Out-of-date previews are closed
with a message and nothing is left disabled.

Left as they were:

- `Preview by age` checks its number on click and answers with a message.
- `Check due recordings` stays enabled. It does nothing until a maintenance report shows enabled,
  expiring rules.

## Remaining

Sites still using a bare `.disabled(...)` with no explanation.

| Part | File | Controls | Current condition |
|---|---|---|---|
| 7d | `local_models.rs` | Model pickers; download, use for detection or matching, check, remove | busy, platform, no checked model |
| 7d | `meeting_assistance.rs` | Sharing, automatic titles, provider and model pickers, test connection, allow sharing, generate title and notes, save template | settings busy, invalid draft, incompatible CLI, already generating, no transcript |
| 7d | `main.rs` | Fallback picker without a native menu | always |

Also for 7d: a native pop-up picker with no options ignores the click (`popup_menu`), and a final
audit of handlers that return early without a message.

Part 8: Enable dictation with no chosen microphone still turns into an error after the click.
Interrupted-capture actions are hidden, not disabled, during discovery or recording; their handler
also refuses while quit is being confirmed.
