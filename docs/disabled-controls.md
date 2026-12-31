# Disabled controls

A disabled control says why and what to do. One `Blocker` (`crates/desktop/src/availability.rs`)
decides both: `gated(id, control, blocker)` disables the control, shows the explanation on hover
and gives it to accessibility clients. The native status menu uses the same blockers. Handlers
keep their guards and use the same decision where one exists.

A disabled GPUI button ignores input, so a transparent layer above it receives the pointer. Put
sizing and alignment on the wrapper that `gated` returns, not on the control. A disabled control
is not a keyboard stop, so keyboard-only users do not see the hover text.

## Migrated (parts 7a to 7d)

| Where | Controls |
|---|---|
| Meetings | Start recording, Stop & save, retry recent meetings |
| Recording settings | Sources, preferred and backup microphone, refresh, after recording, meeting model choices |
| Dictation and its settings | Enable and disable dictation, shortcut enable/remove/presets/record, keep-model-loaded choices, restoration, clear request, login item buttons |
| Native status menu | Enable and disable dictation, start and stop meeting, Quit. Status rows say they are not commands |
| Library and reader | Transcribe, YouTube import, save title, line playback, speaker assignment, teach voice and its clip, save and undo correction, detect speakers, word estimates, retry run, Show in Finder and Copy Path, Delete recording (Actions and row menu) |
| Transcript review | Accept, discard, restore, reload, preview pages, review of saved edits and its pages and history buttons |
| Analysis and speakers | Prepared voices, analysis runs, pilot settings, rebuild and save voice example, inspect, split, merge and undo clusters |
| Processing | Cancel, resume, dismiss and restore |
| Confirmation dialog | The confirm button, for every action it confirms |
| Recording audio and deletion | Protect, review, cancel, remove, resume, restore, refresh, delete transcript or recording, and the deletion review, confirm and cancel |
| Processing scratch | Refresh usage, previews, save policy, review files, saved reviews, move to recovery, restore |
| Content retention | Read and refresh saved settings, preview, use saved settings, save, enable and disable automatic deletion, check due recordings, first and next page |
| Local models | Meetings and dictation model pickers, download, use for speaker detection or voice matching, check, remove |
| Meeting assistance | Turn off sharing, automatic titles and notes, provider and model pickers, test connection, allow sharing, generate title and notes, save template |
| Conversation playback | Play conversation |
| Every native pop-up picker | Explains a platform without a native menu |

The application menu and native pop-up menus have no disabled items.

Line playback distinguishes removed audio, a missing file, a line without a reliable time and
audio that isn't lined up with it. Transcript decisions report their own reason from the same
function that builds the request.

Handler refusals in this scope:

- Cluster inspect, split, merge and undo are now disabled with a reason instead of refusing or
  doing nothing after a click.
- Text input is still checked on click and answered with a message: clip times, a cluster split
  time, matching thresholds and an empty name.
- Enrollment `Play clip`, `Play source` and their sliders only appear with available audio.
- `Play conversation` is disabled when audio was removed or no source is available, and the
  seek bar is hidden. A recording that never had audio shows neither.

Recording audio controls wait while the panel is working. Delete transcript and Delete
recording also wait for an open removal review; a blocked review has no Cancel button, so the
reason points to Refresh. Scratch review needs a current measurement, which saving the policy
discards. Preview content retention needs every After age value to be valid.

While an update installs, the window shows only its progress message, so these screens have no
installing reason. Page buttons that lead nowhere are hidden. Out-of-date previews are closed
with a message and nothing is left disabled.

`Check due recordings` becomes available when maintenance reports that automatic retention
is enabled and has expiring rules. Until then, the tooltip explains whether to save an
expiring rule or wait for maintenance to catch up.

## Exceptions

No bare `.disabled(...)` call is left outside `Gate` in `availability.rs`. These refusals stay
without a tooltip:

| Refusal | Why |
|---|---|
| Handlers that ignore input while an update installs | The window shows only its progress message |
| Handlers that ignore input while quit is confirmed or finishing, including interrupted-capture actions and transcription | Confirmation is a modal system prompt, and finishing replaces the window |
| Interrupted-capture actions during discovery or recording | The actions are hidden |
| A native menu with no options, or with no window to open from | Pickers that could be empty are disabled first; the rest always have an option |
| Conversation playback of a damaged file, a source without a known duration, or more than 16 sources | Found only on playing, which reports an error |
| `Preview by age`, clip times, split time, thresholds, names, shortcut entry | Checked on click and answered with a message |
| Handlers that return early when nothing is open or selected | Their controls only exist with something open or selected |

## Dictation setup

`Enable dictation`, in the window and the status menu, is also disabled while no microphone is
chosen, the chosen one or every microphone is known to be absent, or the selected dictation model
isn't downloaded and checked. Something not yet read disables nothing. A missing permission
doesn't disable it either, because enabling is how macOS learns of the app. The inline setup on
the Dictation page offers a fix for each of these and waits with a reason while it checks.
