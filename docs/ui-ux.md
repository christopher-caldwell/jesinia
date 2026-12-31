# Native UI and usability pass

The October 27 pass inspected the installed Slack and MacParakeet interfaces through native accessibility/screenshot controls, MacParakeet's checked-out library/meeting screenshots and reader source, and Smaller Talk's current GPUI/theme implementation. Slack and MacParakeet were used for read-only design inspection; no messages were sent or source recordings edited.

## Review every desktop change

Check the whole affected workflow, including nearby screens that display the same data. Look at populated, empty, busy, failed and interrupted states. Read each screen as someone trying to finish a task. Make the result, what is active now and the next safe action clear. A saved shortcut and an active listener are different states. When an insertion is uncertain, ask the person to check the destination before pasting again.

Use local dates and times, recognizable app and model names, readable durations and plain-language outcomes. Preserve user-written titles and transcripts. Keep bundle identifiers, serialized states, hashes, run IDs, internal paths and raw errors in Details unless the user needs a specific value to make a decision, such as confirming a file deletion. Check shared formatters and similar views whenever one of these leaks through. Keep stored values and CLI output intact.

## Design and interaction

Slack informed the persistent navigation, visible active destination, compact rows, subdued secondary actions and separation between a list and its content. MacParakeet informed source categories, recording metadata, the transcript-first reader and deliberate processing/playback actions. The implementation remains native GPUI, using the existing GPUI Base dependency and system font; it does not embed either reference application.

The window can shrink to 560 × 420 points. The sidebar button or Command-B toggles a 44-point icon strip. macOS remembers that choice across launches. Expanded navigation uses 196 points, or 76 points below 960 points wide. Library shows the list or the reader below 824 points with labels, or below 792 points with icons alone. Back to Library returns to the filtered list. Resizing preserves the selected recording. Check the narrow layout whenever adding a row of controls. Below 600 points of height, banners and the reader header compact so that content keeps scrollable room.

While something is missing, the Dictation page starts with **Set up dictation**: a hold key, a microphone, the selected model and any permission macOS has refused, each with its own control, and history below. The status reads **Not set up**; **Off** means dictation is ready and switched off. A microphone permission macOS hasn’t asked for yet is a one-line note, because the first recording asks. Permission buttons only open System Settings, and models download only when you choose Download.

Dictation groups recent entries by local day. Command-F searches the latest 100 entries by original text or destination app, including entries beyond the first ten shown. Open recording leads to playback and transcript controls in Library. Copy text stays beside the entry.

At full width the Library shows navigation, a recordings drawer, and a reader. The drawer has its own collapse button and remembers its state on macOS. Collapsing it gives the reader more room and keeps recordings selectable by their icons. Hover over an icon to see the title. The search button or Command-Shift-F opens the drawer and focuses search. All/Meetings/Dictations/Media filters, date/duration summaries and a debounced library search make recordings easier to find. Search generations discard stale results. The reader separates Transcript, Audio & sources, and Processing. Source paths, relinking, raw word evidence and run history stay available without occupying the ordinary reading view.

Record a meeting starts and stops capture from the page header. It shows the selected defaults, the current recording when active, and the five most recent saved meetings. Meeting rows open the existing Library reader. **View all in Library** opens the Meetings filter.

Settings groups **Recording**, **Dictation**, **Local models**, **Privacy & AI**, and **Storage**. Recording settings own the preferred sources, microphone, and after-recording behavior. The microphone opens a macOS menu and is shared with Dictation. Dictation history lives in the workspace. Both the workspace and shortcut settings can turn dictation on or off. Processing keeps unfinished work and recovery actions together.

Storage opens Audio & transcripts retention settings. App defaults, Meetings and Dictation show independent audio and transcript rules. Inherited rules display the effective default. Preview reviews one page with separate audio and transcript blockers and measurements. Use **Save reviewed settings** to save the draft. State changes require another preview and preserve the draft. The Processing scratch tab contains the separate usage and recovery workflow.

Privacy & AI shows the saved meeting destination and sharing state apart from the pending choice. Provider and Model are macOS menus. The custom model field appears only for Custom. Connection status belongs to the exact provider and model selected, and neither testing nor changing the choice grants consent. Apps with writing assistance are listed as rows under **Add app**.

Transcript rows show source and audio time beside a distinct anonymous, Unknown or confirmed speaker label. Microphone rows have a faint cool background tint. System audio uses the plain reader background. Yellow marks Unknown speakers and warnings such as possible overlapping voices on one track. Use **Timing details** to see intersecting timestamps across tracks and any estimated word timing. Timestamps stay in one column. Text can be selected, copied per segment or copied as a corrected chronological transcript. Each row opens its own multiline correction editor. Save closes it after success; Undo restores saved evidence and closes the stale editor. A manual Unknown choice remains Unknown through text edits; the same Domain correction resolver is used by the reader and text/Markdown exports. No correction enrolls a voice example.

The recording reader opens on **Current transcript**. **Search transcript** filters the corrected text as you type. **Actions → Show in Finder** and **Copy Path** open or copy the owned recording folder after preparing a [local snapshot](recording-folder.md#library-actions). **Export** saves the full transcript as plain text, [JSONL or XML](transcript-export.md). It can also copy either structured format to the clipboard. A pending result adds a **Preview** tab after local processing or when reopening a recording. Preview shows the pinned model, its source and time labels, any acceptance blockers, and up to 40 raw segments at a time. **Accept Preview** becomes available when the candidate is ready. **Discard Preview** releases the temporary result and keeps Current. Review the confirmation before either decision. Accept and **Actions → Restore Original** show how many currently corrected segments would fall outside the proposed transcript. The library keeps those edits. Save or cancel an open title or segment edit before changing the selection.

The recording header shows the local date and time of the recording beside its kind, whatever its title. **Actions** has its own row and opens sideways, so playback and the transcript stay where they are. What doesn’t fit the row is listed under **More…**, over the reader. Escape closes the list, then the actions. While a Preview waits, **Restore Original** stays disabled and says why.

**Actions → Reload saved transcript** reads the saved transcript and its options again after processing or edits from another process. A changed or already-decided Preview, or a newer correction revision, refreshes the decision state so the reader can review again. Accepted and restored text reaches the ordinary Current reader through its normal reload, and saved notes refresh against the new Current. The Processing reminder keeps its separate restore action.

**Actions → Manage audio** opens the selected recording’s protection and removal controls. Dictation history offers the same panel on each recording. **Keep indefinitely** protects the recording. **Review removal** shows the owned file count, sizes and blockers before the separate **Remove audio** confirmation. **Cancel review** leaves the recording alone. Reopen the panel after interruption for status and the available Restore or Resume action. The transcript remains searchable and exportable after audio removal. [Audio workflow and recovery](storage.md#4d-manual-recording-audio)

**Actions → Review saved edits** opens the exact targets outside Current, including segments whose edits were fully undone. Review affected edits from Preview, Restore Original, or a decision confirmation to see only active edits that would newly leave Current. Selecting a target opens its original wording and source speaker label, saved text and speaker override, and newest-first edit history. History marks undone edits and preserves a saved Unknown speaker. The review pages 20 targets or 20 events at a time. Closing it returns to the same reader tab and leaves drafts in place.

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
| Escape | Close transcript review or cancel a decision first, then dismiss Find or the open editor |
| Tab / Shift-Tab | Move between enabled controls |

Transcript confirmations focus Cancel first and return focus to their action on cancellation. Retained edits focus Close while changing pages or opening a saved target. Back to edits and history page controls stay above the scrolling text and saved events. Command-F closes transcript review and opens Find in Current. Closing review, a decision confirmation or Find preserves an open title or transcript draft. Normal Return inserts a newline in a transcript editor and saves an inline title. Navigation and application work remain separate: all persistence, processing and correction actions call the existing application services on background tasks.

**Play conversation** uses a valid saved mix when available. Otherwise it plays reliable aligned sources together. The position and seek control use the active playback clock. If only one original can play without reliable alignment, the reader labels the time as source-local. **Audio & sources** keeps independent source playback and bounded clips. Select a timed transcript row to play the conversation from that turn. During recording-clock playback, the reader highlights the passage and follows it across pages. Manual scrolling and paging suspend follow, and **Follow playback** resumes it. The persistent **Stop playback** action stays reachable after navigation.

Conversation playback streams bounded buffers to the native output without saving a duplicate mix. Stop or a seek cancels and reaps the previous stream before the next playback starts. The individual clip path still removes its owned temporary WAV. Missing audio, uncertain alignment and intentional removal never acquire invented timing. [Playback verification](verification.md#core-slice-5--playback-and-read-only-import)

Models show human-readable names, footprint, readiness and selected roles. Download/removal remain deliberate; model, person and verified-example removal require a visible confirmation with Cancel. Recording settings offer explicit microphone selection and refresh. Dictation and AI settings preserve their existing consent boundaries. Enrollment shows the prepared recording/source and editable track-local bounds; unavailable enrollment/playback actions are disabled.


The quill-shaped **J** in the macOS menu bar stays available after the window closes. It shows dictation and meeting status, including listening, recording, saving and failures. Use **Show Jesinia** to return to the same window. The menu can enable or disable dictation, start a meeting with saved recording preferences, or stop and save the current meeting while other work runs. **Stop & save** is also available in the window's activity bar outside Record.

Recording becomes active after the first audio buffer. Saving ends when the audio and any requested processing plan are durable. The window shows transcription progress and cancellation in Processing while the menu permits another recording. **Quit Jesinia** offers **Stop and Save** during a meeting. Confirming closes processing admission and waits for capture, the listener and any dispatched local finalization to settle. Saved plans that have not started are available after reopening the library.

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

People shows the list beside the selected person when there is room. A narrower window shows one at a time, with **‹ All people** to return to the list.

Each row in the list counts that person’s verified examples and the distinct recordings they came from. From eight people, **Find a person** filters the list by name. A profile states what its examples can’t show: everything from one recording, no two recordings comparable by kind of audio and voice model, or clips under three seconds that matching skips. These are counts, never accuracy or confidence.

Clips are grouped by recording and start folded, except when a person has a single clip. **Show technical details** adds each clip’s voice model and verification date. Playback, **Show in transcript**, rebuilding and removal stay on the clip.

### Settings and recovery consistency

Use the [desktop design system](desktop-design.md) for new layouts and the migration of all five Settings tabs. Keep the workflow and keyboard guarantees above. Check wrapping at the narrowest window width with either sidebar state.

Processing and the recording’s Processing tab share one meeting card. Explain what stopped, keep available sources reachable, and offer a retry only when the missing work can still be done. Dismiss hides a reminder while preserving the recording and progress. Restore it from Library. A completed transcription attempt can return no text, so check the actual segments before promising a transcript. Listening for dictation shortcuts must leave ordinary actions available.

**Interrupted captures** in Processing handles retained audio from captures that stopped before save. The activity bar links to the count. Inspect a session to see missing sources, reported coverage and unresolved timing. **Recover…** asks for confirmation before importing retained audio. Use **Show dismissed** to inspect and restore a dismissed session. When another process holds the capture lease, wait for it to finish and select **Refresh**. See the [interrupted capture workflow](meeting-workflow.md#interrupted-native-capture).

### Login and listener restoration

In **Settings → Dictation → Startup**, use **Use this library at login** to select the currently open library and request macOS login registration. The saved request and observed macOS registration are displayed separately. Use **Refresh status** after changing approval in System Settings. App launches without a library argument use the saved library after selection. If you move or replace it, open that library explicitly with `--data-root` and select it again.

If an update is required while login launch is enabled, open Jesinia and choose **Review Database Update**. The next screen asks for confirmation before updating the saved library. Once login launch is off and macOS confirms deregistration, normal startup can show the database confirmation directly and can resume automatic clipboard recovery.

Use **Restore clipboard after an interrupted paste** on the **Dictation** page to recover an interrupted paste after an unattended launch.

Turn on **Restore previously enabled dictation** to apply this library’s last Enable request on restart. It works independently of login registration. Use **Disable dictation** or **Clear enable request** to leave dictation off on the next launch. Settings and the menu show whether the listener is starting, listening, or needs attention. A missing microphone, shortcut, permission or verified model requires attention before restoration can succeed. Login opens the application without starting a meeting.
