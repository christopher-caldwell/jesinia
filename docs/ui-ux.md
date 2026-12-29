# Native UI and usability pass

The October 27 pass inspected the installed Slack and MacParakeet interfaces through native accessibility/screenshot controls, MacParakeet's checked-out library/meeting screenshots and reader source, and Smaller Talk's current GPUI/theme implementation. Slack and MacParakeet were used for read-only design inspection; no messages were sent or source recordings edited.

## Review every desktop change

Check the whole affected workflow, including nearby screens that display the same data. Look at populated, empty, busy, failed and interrupted states. Read each screen as someone trying to finish a task. Make the result, what is active now and the next safe action clear. A saved shortcut and an active listener are different states. When an insertion is uncertain, ask the person to check the destination before pasting again.

Use local dates and times, recognizable app and model names, readable durations and plain-language outcomes. Preserve user-written titles and transcripts. Keep bundle identifiers, serialized states, hashes, run IDs, internal paths and raw errors in Details unless the user needs a specific value to make a decision, such as confirming a file deletion. Check shared formatters and similar views whenever one of these leaks through. Keep stored values and CLI output intact.

## Design and interaction

Slack informed the persistent navigation, visible active destination, compact rows, subdued secondary actions and separation between a list and its content. MacParakeet informed source categories, recording metadata, the transcript-first reader and deliberate processing/playback actions. The implementation remains native GPUI, using the existing GPUI Base dependency and system font; it does not embed either reference application.

The window can shrink to 560 × 420 points. The sidebar button or Command-B toggles a 44-point icon strip. macOS remembers that choice across launches. Expanded navigation uses 196 points, or 76 points below 960 points wide. Library shows the list or the reader below 824 points with labels, or below 792 points with icons alone. Back to Library returns to the filtered list. Resizing preserves the selected recording. Check the narrow layout whenever adding a row of controls.

Dictation groups recent entries by local day. Command-F searches the latest 100 entries by original text or destination app, including entries beyond the first ten shown. Open recording leads to playback and transcript controls in Library. Copy text stays beside the entry.

At full width the Library has three regions: grouped navigation, a persistent recording list, and a reader. All/Meetings/Dictations/Media filters, date/duration summaries and a debounced library search make recordings easier to find. Search generations discard stale results. The reader separates Transcript, Audio & sources, and Processing. Source paths, relinking, raw word evidence and run history stay available without occupying the ordinary reading view.

Record a meeting starts and stops capture from the page header. It shows the selected defaults, the current recording when active, and the five most recent saved meetings. Meeting rows open the existing Library reader. **View all in Library** opens the Meetings filter.

Settings groups **Recording**, **Dictation**, **Local models**, **Privacy & AI**, and **Storage**. Recording settings own the preferred sources, microphone, and after-recording behavior. The microphone opens a macOS menu and is shared with Dictation. Dictation history lives in the workspace. Both the workspace and shortcut settings can turn dictation on or off. Processing keeps unfinished work and recovery actions together.

Transcript rows show source and audio time beside a distinct anonymous, Unknown or confirmed speaker label. Text can be selected, copied per segment or copied as a corrected chronological transcript. **Export** saves the full transcript as plain text, [JSONL or XML](transcript-export.md). It can also copy either structured format to the clipboard. Each row opens its own multiline correction editor. Save closes it after success; Undo restores saved evidence and closes the stale editor. A manual Unknown choice remains Unknown through text edits; the same Domain correction resolver is used by the reader and text/Markdown exports. No correction enrolls a voice example.

Recording titles are edited inline with Save/Cancel and survive reopening. Import audio opens the native file/folder picker; explicit path and YouTube inputs remain available. Cancelling the picker does not import anything. Reimport uses the existing idempotent application operation. Import warnings remain in the activity message rather than being discarded.

All shared controls use GPUI Base's focusable, keyboard-aware Button. Selected rows retain their active background on hover; disabled actions communicate unavailable operations. Transcript text and speaker labels are exposed in the accessibility tree. This is not a complete VoiceOver certification.

| Shortcut | Action |
| --- | --- |
| Command-1 / 2 / 3 / 4 | Library / meeting recording / dictation / speakers |
| Command-, | Open Settings |
| Command-Shift-F | Search library |
| Command-F | Find within the current transcript, or search library |
| Command-O | Import audio picker |
| Command-Return | Save the focused transcript correction without inserting a newline |
| Escape | Close an editor, find field or transient panel without saving |
| Tab / Shift-Tab | Move between enabled controls |

Keyboard focus is restored when a transient control disappears, using GPUI's focus-lost subscription. Normal Return remains a newline in a transcript editor and saves an inline title. Navigation and application work remain separate: all persistence, processing and correction actions call the existing application services on background tasks.

A persistent playback strip exposes Stop from every area. Starting another clip stops the previous one. The owned playback task is cancelled, its afplay child uses kill-on-drop, and a scoped owner removes only its generated temporary WAV, including cancellation while the blocking writer finishes. Source audio and capture recovery files are not cleanup targets.

Models show human-readable names, footprint, readiness and selected roles. Download/removal remain deliberate; model, person and verified-example removal require a visible confirmation with Cancel. Recording settings offer explicit microphone selection and refresh. Dictation and AI settings preserve their existing consent boundaries. Enrollment shows the prepared recording/source and editable track-local bounds; unavailable enrollment/playback actions are disabled.

## Verification and remaining limits

Native checks use `.local/ui-pass/app`, a SQLite backup of the new application's database and local model copies. The original MacParakeet database is not used as a test target. A public WAV was imported through the actual macOS picker, renamed and transcribed locally. Corrections and title changes were made only in the isolated library. Private receipts and screenshots remain under `.local/ui-pass`.

Checked through the native app: library search and empty state, transcript find, inline title saving, multiline correction saving, Unknown persistence, Undo, Command-Return, navigation shortcuts, playback/Stop, source/processing tabs and model-removal cancellation. The reader was resized to approximately the 920-point minimum width and retained its find, reader and navigation controls. Settings and profile screens were inspected without enabling dictation, recording audio, enrolling voices or authorizing an AI route.

The automated gate includes 59 workspace tests (Application 2, CLI 7, Database 15, Domain 22, Infrastructure 13), Clippy with warnings denied, checked offline SQLx metadata and the native signed bundle build. Two new Domain tests cover identity/text/undo isolation; the CLI integration test covers corrected text export and restoration. The opt-in model cache test remains separate and is not counted as an ordinary passing test.

The library currently renders its returned recording rows directly and pages transcripts at 40 segments. Large-library virtualization, full VoiceOver navigation, continuous playback/waveform seeking, sustained resource stress and a measured comparison with Slack or MacParakeet are not established by this pass. Existing microphone permission, physical keyboard/dictation, M3 and real-editor fallback limitations still apply. Visual improvements do not establish better ASR or speaker accuracy.

The public load probe processed 634.578 seconds of retained Big Buck Bunny audio through Whisper Base in 21.360832 seconds, producing 46 segments. While that job was running, native navigation to Models succeeded and model mutation controls were visibly disabled. At the captured running-state observation, render construction peaked at 2.31025 ms and the largest interval of the nominal 100 ms UI heartbeat was 267.758958 ms. These are construction/heartbeat measurements, not end-to-end frame latency or a sustained performance guarantee. An RSS observation was 524,608 KiB for the desktop process, excluding some device allocations; it is not peak memory. Complete receipts: `.local/ui-pass/load-observation.json` and `ui-report.json`.

## Hold keys and voice examples

In Settings → Dictation, choose Right Control or Fn / Globe directly, or choose Record shortcut. Release Fn or a right-side modifier to save it. If no shortcut arrives within ten seconds the recorder closes with a retry hint. Pressing another key first records the chord instead. Escape always cancels and cannot be assigned, even with modifiers. A keyboard that handles Fn in firmware may never send it to macOS. Use Right Control in that case. Adding a shortcut preserves existing bindings. Changing shortcuts stops an active listener, so enable dictation again when ready.

An idle listener has no floating window. The feedback window appears during capture and transcription. The × in its upper-right corner dismisses feedback without disabling dictation. When insertion needs review, the indicator stays for ten seconds and offers Copy text if a transcript exists. Other results disappear after two seconds. To stop the listener, use Dictation → Disable dictation.

Speakers → People starts with adding a person. Selecting someone shows their verified examples and the controls to rename or delete them. Choose a recording from the library to prepare a clip. Start and end are seconds relative to that source, with up to three decimal places. Listen before confirming an example. Anonymous voices and comparisons remain separate tabs.

### Settings and recovery consistency

All five Settings tabs use the same section structure. Put the heading and optional guidance above the panel with `settings_group`, and keep related controls together inside it. Check wrapping at the narrowest window width with the sidebar collapsed.

Processing and the recording’s Processing tab share one meeting card. Explain what stopped, keep available sources reachable, and offer a retry only when the missing work can still be done. Dismiss hides a reminder while preserving the recording and progress. Restore it from Library. A completed transcription attempt can return no text, so check the actual segments before promising a transcript. Listening for dictation shortcuts must leave ordinary actions available.
