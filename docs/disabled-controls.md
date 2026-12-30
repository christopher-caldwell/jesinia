# Disabled controls

A disabled control says why and what to do. One `Blocker` (`crates/desktop/src/availability.rs`)
decides both: `gated(id, control, blocker)` disables the control, shows the explanation on hover
and gives it to accessibility clients. The native status menu uses the same blockers. Handlers
keep their guards and use the same decision where one exists.

A disabled GPUI button ignores input, so a transparent layer above it receives the pointer. Put
sizing and alignment on the wrapper that `gated` returns, not on the control. A disabled control
is not a keyboard stop, so keyboard-only users do not see the hover text.

## Migrated (part 7a)

| Where | Controls |
|---|---|
| Meetings | Start recording, Stop & save, retry recent meetings |
| Recording settings | Sources, preferred and backup microphone, refresh, after recording, meeting model choices |
| Dictation and its settings | Enable and disable dictation, shortcut enable/remove/presets/record, keep-model-loaded choices, restoration, clear request, login item buttons |
| Native status menu | Enable and disable dictation, start and stop meeting, Quit. Status rows say they are not commands |

The application menu and native pop-up menus have no disabled items.

## Remaining (part 7b)

Sites still using a bare `.disabled(...)` with no explanation:

| File | Controls | Current condition |
|---|---|---|
| `shell.rs` | Play clip; confirm dialog | busy; storage busy or busy |
| `library.rs` | Transcribe; YouTube import; save title; play speech; speaker assignment (Unknown, each speaker, teach voice); save text; undo correction; detect speakers; word estimates; retry run | running, quitting, busy, track unavailable, no timing, nothing to undo |
| `analysis.rs` | Review prepared voices; analyze; new anonymous; start with matching | no candidates; busy |
| `speaker_view.rs` | Use with ReDimNet2; save verified example | busy |
| `main.rs` | ReDimNet2 pilot settings; fallback picker | busy; no native menu |
| `transcript_review.rs` | Transcript decisions; reload options; previous and next preview | no request, busy, loading, writing, first or last page |
| `retained_edits.rs` | Review edits; previous and next targets and events | loading, writing, first or last page |
| `recording_audio.rs` | Protect, review, restore, resume, cancel, confirm, delete and refresh audio or transcript actions | panel busy; a review is open |
| `job_control.rs` | Cancel job; resume; dismiss | already requested; quitting; busy |
| `local_models.rs` | Model pickers; download, use for detection or matching, check, remove | busy, platform, no checked model |
| `meeting_assistance.rs` | Sharing, automatic titles, provider and model pickers, test connection, allow sharing, generate title and notes, save template | settings busy, invalid draft, incompatible CLI, already generating, no transcript |
| `storage.rs` | Usage, preview, policy, cleanup and restore actions | storage busy; no policy |
| `storage/content.rs`, `storage/content/report.rs` | Content retention load, preview, reset, save, enable, disable and paging | pending; invalid draft |

Indirect states to decide in 7b. These controls look enabled and then refuse or do nothing:

- Speaker cluster edits while busy set a status message and return (`Workbench::edit_clusters`).
- A native pop-up picker with no options ignores the click (`popup_menu`).
- Enable dictation with no chosen microphone turns into an error after the click.
- The playback position and conversation seek sliders have no disabled state; check their
  behaviour with unavailable audio.
- Interrupted-capture actions are hidden during discovery or recording; their handler also
  refuses while quit is being confirmed.
- Other handlers that return early without a message need a pass alongside each file above.
