# Jesinia capability matrix and CLI workflows

Both entry points open the same SQLite library and call the same Rust application services. Use the same explicit data root for both. Refresh or reopen a desktop view after editing from another process. The desktop caches some views and preferences.

## Try a recording

Build with `scripts/cargo build -p jesinia-cli`. These commands assume an existing library and a verified transcription model. Replace the paths and IDs with your own. Each successful command returns its value under `data`.

```sh
jesinia_cli() { target/debug/jesinia --data-root "$library" "$@"; }
library=/path/to/library
jesinia_cli meetings import /path/to/speech.wav
# Use data.recordings[0] from import.
jesinia_cli meetings finalize RECORDING_ID
jesinia_cli meetings reader RECORDING_ID --search bicycle --offset 0 --limit 40
# Use data.rows[0].segment.id from the reader.
jesinia_cli speakers text SEGMENT_ID "Edited wording"
jesinia_cli meetings export RECORDING_ID --format text
jesinia_cli speakers undo SEGMENT_ID
```

Use `meetings export RECORDING_ID --format jsonl` or `--format xml` for a [structured transcript](transcript-export.md). The CLI returns the string as `data.jsonl` or `data.xml`.

The reader searches corrected text case-insensitively. Each row includes displayed `text`, the original `segment`, the active `correction`, model attribution and up to 100 word attributions. Use `meetings show` for complete evidence. The offset counts matching rows. Use segment IDs for edits because positions can change.

## Capability matrix

This matrix follows the desktop workflows inventoried at `be86914` and includes the CLI commands added for those workflows. **Both** means the operation is reachable through both entry points, with any difference noted in the last column. **Desktop** and **CLI** mark operations exposed on one surface. **Native UI** marks macOS app interactions. A dash means there is no direct counterpart. The matrix covers product operations, including diagnostic commands and desktop workflows that combine several operations.

### Library, import and playback

| Capability | CLI | Desktop UI | Coverage and boundary |
|---|---|---|---|
| Select a library | `--data-root` and optional `--database` | Launch with `--data-root` or use the saved launch library | Both. The separate database-file override is CLI-only. |
| Create or migrate a library | `db create`, `db migrate` | Set Up or Update Database confirmation on launch | Both use the database lifecycle. |
| Check database integrity and runtime prerequisites | `db verify`, `doctor` | — | CLI. Desktop startup checks library readiness. The CLI reports SQLite integrity, schema, and environment diagnostics. |
| Import local audio or artifact folders | `meetings import` | Library → Import audio or Import path | Both use `LibraryService`. |
| Import an original MacParakeet database | `meetings import-source-db` | Library’s MacParakeet database picker | Both use the read-only source import service. |
| Discover or audit source artifacts and preview imports | `meetings discover` with optional `--details`; local and source DB import with `--dry-run` | — | CLI. Desktop imports are explicit writes to the Jesinia library. |
| Import and transcribe YouTube audio | `media transcribe` | Library → YouTube → Download & transcribe | Both use `MediaTranscriptionService`. The CLI accepts a model override. |
| Inspect YouTube metadata or download without ASR | `media inspect`, `media import` | — | CLI. Metadata inspection runs without opening the library. `MediaService` handles import. |
| Browse and search recordings | `meetings list` with optional `--search`, `meetings recent` | Library search and All/Meetings/Dictations/Media filters; recent meetings on the capture page | Both use the indexed library. Category filters are desktop controls. |
| Read detail, source and timing evidence | `meetings show`, `meetings tracks`, `meetings reader` | Transcript, Audio & sources and Processing tabs | Both. The CLI exposes raw detail and paged reader JSON. The desktop presents source history, timing details and word evidence. |
| Rename a recording | `meetings rename` | Library title editor | Both use the same persistent title override. |
| Play the conversation or a transcript row | `meetings play` with a position or `--segment`, `meetings play-segment` | Conversation player, scrubber and row-level playback | Both use `PlaybackService`. Playback following and interactive stop are desktop controls. |
| Play a source interval or continue from an offset | `meetings play --track` with `--duration-ms` or `--to-end` | Audio & sources → Play source or Play clip | Both use source-local playback. |
| Request a standalone playback plan | `meetings play --plan` | Player shows the clock and source availability | CLI exposes the full plan as JSON. Desktop presents selected facts. |
| Fingerprint or relink audio | `meetings fingerprint`, `meetings relink` with optional `--dry-run` | Audio & sources → Save content fingerprint, test replacement and relink | Both use `AudioLocationService`. |
| Prepare the owned recording folder and publish a Current transcript snapshot | `meetings prepare-folder` | Actions → Show in Finder or Copy Path | Both use `PrepareRecordingFolderService`. The CLI returns the checked path and snapshot outcome. [Folder workflow](recording-folder.md#library-actions) |

Source paths [CLI library and media dispatch](../crates/cli/src/main.rs), [desktop Library](../crates/desktop/src/library.rs), [conversation player](../crates/desktop/src/conversation.rs), [folder actions](../crates/desktop/src/folder_actions.rs).

### Capture, dictation and local models

| Capability | CLI | Desktop UI | Coverage and boundary |
|---|---|---|---|
| Inspect audio devices and permissions | `capture devices`, `capture permissions` | Recording input menus and Dictation setup checks | Both use the native inspection adapter. Desktop can open the affected macOS permission pane. |
| Set capture sources, preferred and backup microphones, and after-Stop work | `capture settings`, `dictation audio-settings` | Settings → Recording | Both. Saved requests use the same source and microphone resolution. |
| Record a meeting and monitor source health | `capture record --saved --health` or explicit capture flags; Ctrl-C stops | Record a meeting → Start/Stop and source health; status menu controls | Both use `MeetingService`. CLI capture has a time limit. Desktop continues until Stop and uses a background worker for saved work. |
| Inspect, recover, dismiss or restore an interrupted capture | `capture recoverable`, `inspect`, `recover`, `dismiss`, `restore` | Processing → Interrupted captures | Both use `CaptureRecoveryService`. CLI also keeps the legacy directory form of recovery. |
| Configure shortcuts and run hold-to-dictate | `shortcuts list`, `shortcuts set`, `dictation listen --saved` or `--microphone-uid` | Dictation setup, shortcut editor and Enable/Disable controls | Both use the same shortcut validation and listener service. CLI replaces the list from JSON and owns a foreground listener. Desktop records keys and owns the listener for the app session. |
| Read retained dictation text and insertion outcomes | `dictation history`, `dictation show` | Dictation history with search, Copy text and Open recording | Both read the same saved receipts. Desktop history search and clipboard actions are presentation features. |
| Recover an interrupted clipboard paste | `dictation recover-clipboard` | Dictation recovery action and eligible interactive startup | Both use `InsertionRecoveryService`. |
| Launch at login and restore the saved listener request | — | Settings → Dictation → Startup | Native UI. Two separate opt-ins govern login registration and listener restoration. |
| List, download, verify or remove models | `models list`, `install`, `verify`, `remove` | Settings → Local models | Both use `ModelService`. |
| Choose ASR, diarization and embedding models | `models selected`, `select`, `meeting-asr`, `select-embedding` | Recording, Dictation and Local models selectors | Both. The meeting ASR can follow dictation or use an override. |
| Control dictation model residency | `models dictation-residency`; `dictation-preload` alias | Dictation model residency choices | Both. The desktop maintains readiness while the library is open. The CLI maintains it while listening. |

Source paths [CLI capture and dictation dispatch](../crates/cli/src/main.rs), [recording controls](../crates/desktop/src/capture_view.rs), [dictation and startup settings](../crates/desktop/src/settings_view.rs), [model controls](../crates/desktop/src/local_models.rs).

### Processing and transcript decisions

| Capability | CLI | Desktop UI | Coverage and boundary |
|---|---|---|---|
| Finalize or resume a recording transcript | `meetings finalize`, `meetings pending-transcriptions` | Library → Transcribe; Processing → Resume | Both reach `MeetingService::finalize`. The desktop may download or verify the model from the same action. The CLI uses a separate model command. |
| Dismiss or restore an unfinished transcription reminder | `meetings dismiss-transcription`, `meetings restore-transcription` | Processing → Dismiss; Library → Restore to Processing | Both preserve the saved recording and progress. |
| Transcribe or diarize a selected source | `transcribe` with optional `--word-timestamps`, `speakers diarize` | Audio & sources → Transcribe, Transcribe with word estimates, or Detect speakers | Both use `ProcessingService`. Desktop runs these actions over the selected source. |
| Process an explicit source interval or run direct whole-recording ASR | `transcribe` or `speakers diarize` with `--start-ms` and `--duration-ms`; `transcribe-all` | Whole source actions, meeting finalization and Analyze | CLI exposes bounds and direct `ProcessingService::recording` as separate operations. |
| Analyze a meeting and inspect results | `meetings analyze`, `meetings analysis`, `speakers candidates` | Library → Processing analysis, with optional matching and playable candidates | Both use `MeetingAnalysisService` and `SpeakerService`. |
| Inspect, cancel, recover or retry jobs | `jobs pending`, `show`, `cancel`, `recover`, `retry` | Processing screen and recording run history | Both share durable processing control, recovery and retry services. |
| Inspect or decide between Current, Preview and Original | `meetings transcript inspect`, `accept`, `discard`, `restore-original` | Current/Preview reader and Restore Original | Both use revision-checked `TranscriptDecisionService` decisions. |
| Search or edit Current and undo the latest correction | `meetings reader --search`, `speakers text`, `speakers unknown`, `speakers undo` | In-transcript search, Edit, Unknown and Undo | Both share the reader projection, correction resolver and `SpeakerService`. |
| Inspect retained correction history outside Current | `meetings transcript inspect`, `meetings transcript history` | Review saved edits or Review affected edits | Both use `retained_correction_history` for the original wording, resolved edit and paged events. |
| Export the corrected transcript | `meetings export --format text\|jsonl\|xml` | Save text, JSONL or XML; copy Current or structured text | Both use the same export services. |
| Export raw detail or Markdown | `meetings export --format json\|markdown` | — | CLI. JSON detail includes underlying recording and transcript evidence. |

Source paths [CLI transcript decisions](../crates/cli/src/transcript_commands.rs), [desktop meeting worker](../crates/desktop/src/meeting_processing.rs), [desktop transcript review](../crates/desktop/src/transcript_review.rs), [retained edits](../crates/desktop/src/retained_edits.rs).

### People, attribution and speaker review

| Capability | CLI | Desktop UI | Coverage and boundary |
|---|---|---|---|
| Inspect, split, merge and undo anonymous clusters | `speakers clusters`, `split-cluster`, `merge-clusters`, `undo-cluster-edit` | Anonymous voice cluster controls | Both use `ClusterEditingService`. |
| Create, list, rename or delete people | `speakers create`, `list`, `rename`, `delete` | People → profile actions | Both use `SpeakerService`. |
| Read voice examples, enroll a verified interval, rebuild or remove an example | `speakers examples`, `enroll --confirmed`, `rebuild-example`, `remove-example` | People → example list, clip audition and verified enrollment | Both use `SpeakerService`. The CLI takes exact source bounds and explicit human confirmation. |
| Inspect profile readiness from verified examples | `speakers example-counts`, `speakers examples` | People shows per-profile counts, distinct recordings, compatibility limits and grouped clips with a transcript jump | Both expose core counts and examples. The desktop’s presentation of compatibility limits remains desktop-specific. |
| Read, mark or clear the person designated Me | `speakers me show`, `mark`, `clear` | People → This is me / Remove Me label | Both use `SpeakerService`. |
| Save a speaker label without teaching | `speakers assign` or `resolve-suggestion` for a reviewed comparison | Existing comparison confirmation | Both expose a label-only path. The current Speaker review naming action also attempts guarded teaching. |
| Compare one interval and decide on the saved comparison | `speakers suggest`, `suggestions`, `review-suggestion`, `resolve-suggestion` | Identity comparisons, playback and evidence-checked decisions | Both use the existing interval suggestion workflow. |
| Enable, disable or tune saved meeting recognition | `speakers recognition status`, `enable`, `disable` | Settings → Recording → speaker suggestion opt-in with named or custom strictness | Both use `MeetingRecognitionSettingsService`. `capture record --saved` consumes the same settings. |
| Review and restart recognition for an unfinished meeting | `speakers recognition restart-offer`, `restart` | Processing → reviewed recognition restart | Both use `MeetingService` and confirm the exact analysis ID. |
| Re-identify speakers across an existing recording | `speakers rematch run`, `history` | Speaker review → Re-identify speakers, cancel and saved pass history | Both invoke `RematchService` and the guarded `RematchHistoryService` save. Ctrl-C stops a CLI comparison before save. |
| Review, reject, undo or confirm a live rematch suggestion | `speakers rematch candidates`, `confirm`, `reject`, `undo-rejection` | Speaker review → Confirm, Choose someone else, Reject or Undo | Both use the existing rematch review and confirmation services. The CLI confirms the live candidate in the same terminal session. |
| Name and teach one turn, with a checked retry | `speakers teach` with one segment and optional `--retry-once` | Speaker review → Identify speaker and retry teaching | Both invoke `SpeakerService::assign_and_teach` and `retry_teaching`. CLI retry uses the core receipt during the same invocation. |
| Name selected turns and teach from eligible individual or joined clips | `speakers teach` with multiple segment IDs and optional `--retry-once` | Speaker review selection → name the picked turns and retry eligible failures | Both use `SpeakerService::assign_and_teach_batch`. The CLI returns per-turn and joined outcomes. |
| Preview, apply and undo a source-scoped person or group label | `speakers source-label preview`, `apply`, `history`, `review-undo`, `undo` | Audio & sources → source labeling and saved-label history | Both use `SourceLabelService`. The CLI uses a request file and the exact revision. |
| Screen and audition reviewed voice samples before teaching | `speakers voice-samples screen`, `audition`, `teach` | Voice samples for a saved person label | Both use voice screening, audition and guarded teaching. CLI teaching plays the clip before asking for verification in the same session. |

Source paths [CLI speaker commands](../crates/cli/src/main.rs), [People and voice evidence](../crates/desktop/src/speaker_view.rs), [recognition settings](../crates/desktop/src/recognition_view.rs), [recognition restart](../crates/desktop/src/recognition_restart.rs), [rematch](../crates/desktop/src/rematch_view.rs), [turn naming](../crates/desktop/src/naming.rs), [batch naming](../crates/desktop/src/batch_naming.rs), [source labeling](../crates/desktop/src/source_label_view.rs), [voice samples](../crates/desktop/src/voice_sample_view.rs).

### Storage and deletion

| Capability | CLI | Desktop UI | Coverage and boundary |
|---|---|---|---|
| Inspect usage and preview or save scratch policy | `storage usage`, `policy`, `preview`, `set-policy` | Settings → Storage → Processing scratch | Both use `StorageService`. |
| Review, stage or restore scratch cleanup | `storage cleanup review`, `list`, `show`, `apply`, `restore` | Scratch cleanup review, staging and recovered files | Both use `CleanupService`. Staging is reversible. |
| Preview and save audio and transcript retention rules | `storage content policy`, `preview`, `set-policy` | Storage → Audio & transcripts, review draft and Save reviewed settings | Both share content policy and preview services. CLI provides a policy file, cursor and optional preview clock. |
| Enable, disable or run automatic retention | `storage content automatic status`, `enable`, `disable`, `run` | Automatic retention controls and Check due recordings | Both share guarded retention services. Desktop schedules eligible work. CLI runs a bounded page per invocation. |
| Protect or remove a recording’s audio and recover from interruption | `storage audio status`, `protect`, `review`, `confirm`, `cancel`, `pending`, `show`, `resume`, `restore` | Library or Dictation → Manage audio | Both use `RecordingAudioWorkflow`. CLI also enumerates pending intents across the library. |
| Delete the transcript while keeping audio | `storage delete-transcript review`, `status`, `confirm`, `cancel` | Review and confirm Delete transcript | Both use exact, guarded single-recording deletion. |
| Delete one recording and its owned files | `storage delete-recording review`, `status`, `confirm`, `cancel` | Library actions or row menu → Delete recording | Both use exact, guarded single-recording deletion. |
| Review and delete a selected set with one approval | `storage bulk-delete` with exact recording IDs, or `--review-only` | Library multi-selection → Review deletion, confirm, stop and view per-recording outcomes | Both use `BulkDeletionReviewService`. Interactive CLI confirmation uses the exact in-memory review. |

Source paths [CLI storage dispatch](../crates/cli/src/main.rs), [audio removal commands](../crates/cli/src/audio_commands.rs), [single-recording deletion](../crates/cli/src/transcript_deletion.rs), [desktop retention](../crates/desktop/src/storage/content.rs), [recording audio and deletion](../crates/desktop/src/recording_audio.rs), [bulk deletion](../crates/desktop/src/bulk_deletion.rs).

### Assistance, evaluation and macOS integration

| Capability | CLI | Desktop UI | Coverage and boundary |
|---|---|---|---|
| Configure meeting transcript sharing, provider/model and automatic title or notes generation | `meetings assistance show`, `providers`, `configure`, `disable`, `test` | Privacy & AI → Meeting assistance, destination and test connection | Both use `MeetingAssistanceService`. Sharing requires explicit consent. |
| Generate a title or notes, read note history, export Markdown and edit templates | `meetings generate-title`; `meetings notes generate`, `history`, `export`, `templates`, `save-template` | Library title action and Notes tab with history, export and templates | Both use `MeetingAssistanceService`. |
| Manage per-app dictation rewriting | `prompts list`, `put`, `revoke` | Privacy & AI → Writing assistance | Both use `SettingsService`. CLI accepts the full profile, including timeout. Desktop saves a 60-second timeout. |
| Test a specific writing-assistance route directly | `prompts test` with optional `--dry-run` | — | CLI. The desktop connection test above targets meeting assistance. |
| Run offline evaluation suites, score supplied results or read an evaluation report | `benchmark run`, `score`, `score-speakers`, `report` | — | CLI. This includes diarization and speaker-word scoring. A report can be read by path without opening the library. |
| Check and install a signed application update | — | Desktop updater with review and restart | Native UI. |
| Manage window, clipboard and Finder interactions | — | Menu bar, window show/hide, app navigation, copy/save controls, Finder reveal | Native UI. Data operations behind these controls are covered in their own rows. |

Source paths [CLI assistance, prompts and benchmark commands](../crates/cli/src/main.rs), [desktop assistance](../crates/desktop/src/meeting_assistance.rs), [writing assistance editor](../crates/desktop/src/settings_view.rs), [desktop updater](../crates/desktop/src/updates.rs).

### Service boundaries and verification

Both entry points explicitly compose the shared Application services and their SQLite and native adapters. For the core paths traced here, Application owns the persistence and capability ports. The existing `media inspect` entry point calls the media adapter directly. The CLI and desktop still call the rematch and guarded save as separate Application operations. Consolidating that workflow belongs to a separate Application change. [CLI composition](../crates/cli/src/main.rs#L908) · [Desktop rematch](../crates/desktop/src/rematch_view.rs#L109)

The matrix was checked against desktop call sites and the rebuilt CLI’s `--help` for all 166 executable commands. The desktop inventory audit passed 45 CLI tests and workspace Clippy with warnings denied. A real local Parakeet run verified import, transcription, edit, export and undo on a disposable SQLite library. A headless GPUI test invoked the built CLI against the desktop fixture’s library and matched Current transcript rows, speaker corrections, exports, notes history and the title. The broader headless desktop run had 146 passes, two skips and one recording-tooltip failure that passed in isolation. Desktop controls, native permissions and hardware behavior have separate evidence in [verification.md](verification.md).

The CLI parity pass passed 48 CLI tests on main with disposable SQLite libraries. The new checks cover retained edit history, Me and example counts, stale recognition settings, rematch history, source label apply and undo, voice-sample screening and stale audition refusal, folder preparation, and both declining and confirming a terminal review for batch teaching and deletion. The new CLI checks used synthetic inputs. They did not enroll a real voice, run a live audition, or exercise changed-reference recognition restart to completion.

Run a subcommand with `--help` for required arguments and flags. Use `capture settings --sources microphone_and_system`, `microphone` or `system`, and set the preferred microphone with `dictation audio-settings`. For saved recording, `capture record --saved --seconds 7200 --health` sets a two-hour limit and reports progress on stderr. The default CLI limit is 60 seconds. Ctrl-C requests Stop and waits for saving and any configured processing. Use job cancellation for active inference.

## Reviewed CLI workflows

`speakers rematch run RECORDING` compares the saved transcript and attempts the existing guarded save. Use `history` to read saved passes and `candidates` for live suggestions. `confirm` and `reject` take the recording and segment IDs plus the shown `--pass-id`. Confirmation accepts an optional `--profile` for a different person. To listen first, pass the candidate’s interval to `meetings play`. Undo a rejection with its exact recording, segment and correction IDs.

`speakers teach RECORDING PROFILE SEGMENT [SEGMENT ...]` prints the selected Current turns to the terminal and asks before saving names or teaching. `--retry-once` applies only to retryable outcomes from that invocation. The core does not expose a serializable retry receipt for use by a subsequent process. `speakers assign` continues to save only a speaker label.

For source labels, supply a JSON object with `recording_id`, `track_id`, `target`, `scope` and `exceptions`. A group target is `{"group":{"label":"Example group"}}`. A person target is `{"person":{"profile_id":"PROFILE","confirmed_voices":[]}}`. The scope is `"whole_source"` or `{"turns":["SEGMENT"]}`. Exceptions use meeting-clock `start_ms` and `end_ms`. Run `speakers source-label preview REQUEST.json`, review the result, and pass its `review_revision` to `apply REQUEST.json --review-revision REVISION --confirm`. Use `review-undo RECORDING BATCH` before `undo` with its own revision and confirmation.

`speakers voice-samples screen RECORDING TRACK BATCH PROFILE` prepares eligible samples from one saved person label. For `audition` or `teach`, add the segment and `--review-revision` from screening. Teaching plays that clip again and prompts afterward. The audition receipt is held only in that process. Declining leaves the examples alone.

`speakers recognition status` reports the preferences revision and selected model ID and revision. Use those with `enable --expected-revision N --model MODEL --model-revision REVISION` and either `--preset` or the explicit matching thresholds. For a recording-specific restart, use `restart-offer RECORDING` followed by `restart RECORDING --expected-analysis-id ANALYSIS --confirm`.

`meetings prepare-folder RECORDING` returns the owned path and one of `snapshot`, `no_current` or `no_text`. `meetings transcript history RECORDING SEGMENT` reads retained history outside Current. Add `--candidate-id` or `--before-restore` for those decision scopes.

`storage bulk-delete RECORDING [RECORDING ...] --review-only` returns the review and retires its receipts. To delete, run without that flag in a terminal and confirm the newly displayed review. Ctrl-C during execution stops before the next recording. If an item needs recovery, use its receipt with the existing single-recording deletion status and confirmation commands.

## Conversation playback

```sh
jesinia_cli meetings play RECORDING --plan
jesinia_cli meetings play RECORDING
jesinia_cli meetings play RECORDING --start-ms 105000
jesinia_cli meetings play RECORDING --segment SEGMENT_ID
jesinia_cli meetings play RECORDING --track TRACK_ID --start-ms 2000 --to-end
```

Without a track selection, playback uses the complete recording clock where there is a valid mix or aligned original audio. `--plan` returns the selected sources, their verified-for-playback offsets and durations, omitted tracks and the time basis without starting output. When only an unaligned original can play, the clock is source-local and segment seeking is unavailable. `--duration-ms` bounds a conversation interval. The existing `--track` and `play-segment` commands retain track-local playback and the source-linked clip behavior.

`meetings reader` includes `speaker_provenance`, `timing_confidence`, and an exact `source` when known. Source entries distinguish saved availability from intentional removal. Imported labels appear as unverified until manually assigned or explicitly marked Unknown. `meetings import-source-db PATH [--dry-run]` reads the source SQLite catalog without changing it, and `meetings import PATH` reads artifact folders. [Import and timing details](source-import.md#import-from-library-or-cli)

## Delete transcript

Use `jesinia storage delete-transcript review RECORDING` to review a native meeting or dictation. Confirm with `jesinia storage delete-transcript confirm RECORDING --review-id REVIEW --operation-id OPERATION --expected-revision REVISION --confirm` using the exact values from the review. The same IDs work with `cancel` before erasure starts. After interruption, use `status RECORDING` to recover the selection and repeat the exact confirmation. A committed retry returns the original receipt.

Deletion clears Original, Current, Preview, edits, generated notes and attributable copies. The recording, audio and user title remain. The command requires an explicit schema 0026 migration. External and unresolved source evidence can block this action. [Verification](verification.md#delete-transcript--native-meetings-and-dictations)

## Delete recording

Use `jesinia storage delete-recording review RECORDING` for a native meeting or dictation. Confirm the exact review with `jesinia storage delete-recording confirm RECORDING --review-id REVIEW --operation-id OPERATION --expected-revision REVISION --confirm`. Use `cancel` with the same selection before erasure starts. If interrupted, obtain the active selection with `status RECORDING` and retry the exact confirmation. The command requires explicit schema 0027 migration.

The review lists the recording content and totals for owned audio and other attributable files. Confirmation deletes the recording, its owned audio and transcript copies, and retires its terminal removal receipts. Independent profiles, other recordings, and external originals stay. A minimal receipt and capture exclusion survive for exact retry and to prevent the same capture from being recovered. [Verification](verification.md#delete-recording--native-meetings-and-dictations)

## Automatic retention

After explicit schema 0028 migration, `jesinia storage content automatic status` shows whether saved rules are active. Use a current `storage content preview` of the saved settings, then run `storage content automatic enable --policy-revision POLICY --evidence-revision EVIDENCE --confirm` with the preview revisions. Saving rules returns to preview-only mode. Use `storage content automatic disable` at any time.

`storage content automatic run` examines up to four recordings under the current saved rules. Pass the returned `next` as `--after` to continue the sweep with fresh evidence. Results distinguish removal, preservation, changed evidence, and operations needing attention. The command uses the same guarded audio and transcript operations as desktop. It preserves whole recording rows. [Verification and limits](verification.md#automatic-retention--opt-in-maintenance)

## Content retention

Run `storage content --help` to discover the commands. Existing libraries need the explicit schema 0017 migration to use preview cursors. Select the same library and storage root throughout. Content commands use the usual schema-version-1 JSON envelope. The policy read returns `data.policy` and `data.revision`.

```sh
jesinia_cli storage content policy
jesinia_cli storage content preview --limit 20
jesinia_cli storage content preview --policy-file retention.json --at-ms 1798416000000
jesinia_cli storage content preview --cursor "$next_cursor"
jesinia_cli storage content set-policy --policy-file retention.json --expected-revision "$revision"
```

Use the full `data.policy` shape for the JSON file. For example, this proposes outcome-based audio retention for meetings and file imports, 90-day transcript retention by default, and indefinite audio retention for dictation.

```json
{
  "defaults": {
    "audio": {"rule": "after_successful_outcome"},
    "transcript": {"rule": "after_age", "days": 90}
  },
  "meeting": {"audio": null, "transcript": null},
  "dictation": {"audio": {"rule": "keep_indefinitely"}, "transcript": null}
}
```

Each category and content kind inherits independently when its override is null or omitted. Explicit `keep_indefinitely` overrides an expiry rule. `after_age` accepts 1–3650 elapsed days. `after_successful_outcome` is audio-only. Policy files are limited to 16 KiB. Without a policy file, preview uses the saved policy. Saving replaces the entire content policy at the expected revision. Existing `storage policy`, `storage preview`, and `storage set-policy` still work with scratch settings.

Preview defaults to 40 recordings per page and accepts limits from 1 through 40. `--at-ms` fixes the Unix-millisecond clock for age evaluation. Lease and filesystem observations happen when each page is read. If `data.next_cursor` is a string, pass it back unchanged as the only preview option. It preserves the page size, clock, policy selection, recording boundary and policy/evidence revisions across invocations.

Each row reports separate audio and transcript policy decisions and blockers. `data.totals` counts candidates on this page. Audio estimates are deduplicated verified file sizes in logical and allocated bytes. The transcript estimate is scoped raw Current UTF-8 text. `coverage.more_recordings` indicates another page. The per-kind incomplete flags and `estimate_overflow` describe the quality of the current page estimates. Results omit saved paths and transcript text. Count these as candidate estimates only. [Storage preview evidence and limits](storage.md#4a2b2-combined-read-only-preview)

Malformed or modified cursors and invalid policy files return `invalid_input` with exit status 2. Conflicting options return `invalid_arguments` with the same status. A stale policy save returns `conflict` with status 5. A stale preview returns `revision_conflict` with status 5 and the expected and actual revision pairs under `error.details`. Start a fresh preview and discard totals from the previous pass. Library or inspection failures return status 1. Policy reads and previews use the existing library read-only. The explicit save writes preview-only settings. Use the separate automatic retention commands to activate the reviewed rules.

## Manual recording audio

Use `storage audio` with the recording ID from the Library or `dictation history`. Run `status RECORDING` to read item protection and any live or settled removal. `review RECORDING` returns either blockers or an ordered list of reviewed track IDs and file sizes, with `selection.plan_id`, `selection.digest` and `selection.revision`. These receipts omit paths, inode numbers and file hashes. Review leaves every file in place.

```sh
jesinia_cli storage audio status RECORDING
jesinia_cli storage audio protect RECORDING --keep-indefinitely true --expected-revision PROTECTION_REVISION
jesinia_cli storage audio review RECORDING
jesinia_cli storage audio confirm PLAN --review-digest DIGEST --expected-policy-revision POLICY --expected-evidence-revision EVIDENCE --confirm
```

Use the revision under `status.data.protection` for `protect`. Pass `false` to return to saved rules. Use both revision fields from the saved review or operation for `confirm`, `cancel`, `resume`, and `restore`. `cancel` takes the same review flags without `--confirm`. `resume` requires `--confirm` and can only continue an already committed operation. `restore` returns pending staged files before locator settlement. At most 40 pending intents are returned per page. Pass `next_after_plan_id` to `pending --after-plan-id`, then use `show PLAN` to reopen an exact receipt.

A blocked review is a successful diagnostic read. A stale confirmation returns `revision_conflict` or `conflict` with exit status 5. An interrupted execution returns `incomplete` with status 1 and its available progress under `error.details`. Use `can_restore` and `can_resume` on the operation to choose recovery. Restore a partially staged recording before making a new review. A settled operation can only resume release, and `verified_unlinks` and `absent_after_intent` are reported separately. Reads use the selected existing library without provisioning or model loading. [Desktop and shared workflow](storage.md#4d-manual-recording-audio)

## Transcript inspection and decisions

```sh
jesinia_cli meetings transcript inspect RECORDING_ID
jesinia_cli meetings transcript inspect RECORDING_ID --offset 40 --limit 40
jesinia_cli meetings transcript accept RECORDING_ID CANDIDATE_ID --expected-revision REVISION
jesinia_cli meetings transcript discard RECORDING_ID CANDIDATE_ID --expected-revision REVISION
jesinia_cli meetings transcript restore-original RECORDING_ID --expected-revision REVISION
```

Read `data.selection.revision` for the expected revision and `data.preview.candidate.id` for the exact Preview. The selection also reports `correction_sequence`, availability and ambiguity. `current` and `original` summarize the exact selected evidence and active corrections. `preview.candidate` gives the pinned model, base revision, readiness state and authoritative source slots with their attached attempt IDs. `preview.blockers` names the impediments to Accept. `preview.attempts` includes each attached run's request and receipt even if that attempt has no segments on the current page. `restore` is `ready`, `already_selected`, `preview_pending` or `original_absent`.

Inspect defaults to 40 Preview segments across all sources, with a maximum page size of 500. Segments are grouped by track ID and ordered by time within each source. Continue with `preview.page.next_offset` while it has a value. Comparison of pages should check the same selection revision, candidate ID and attached attempt IDs and statuses because a worker can advance Preview at the same selection revision. The impact objects carry full counts and paged exact-ID lists for unresolved, newly unresolved and already unresolved active correction targets. Use `--correction-offset` to page each list at the requested limit. `newly_unresolved_correction_targets` is the warning set for the proposed decision. It includes manual Unknown and other active overrides that would stop applying to Current. Full run diagnostics remain available through `jobs show`. Corrected Current text remains available through `meetings reader` and `meetings export`.

Accept and Discard return historical receipts with `recording_id`, `candidate_id`, `decision`, `expected_revision`, `resulting_revision`, ordered `run_ids`, and nullable `finalization_id` and `analysis_id`. Repeating the exact request returns the same receipt after later work. Use Inspect to read Current. Restore returns `revision` and `changed`. `meetings restore-transcription` still returns a dismissed workflow to Processing.

Errors use the schema-version-1 JSON envelope. Exit status 5 covers `revision_conflict` with `error.details.actual_revision`, `candidate_changed`, `already_decided`, `ineligible_preview` with `error.details.state`, `preview_pending`, and `original_absent`. A missing recording returns `not_found` with exit status 3. Re-inspect on a revision or candidate conflict. Resolve an existing Preview explicitly before Restore.

Successful generation can add `transcript_publication` to the existing result shape. In `transcribe-all` it appears on each returned run. `initialized` records the first-publication revision and exact runs. `preview` identifies the pending candidate, its state and base revision. A historical finalization or analysis replay may report `accepted` or `discarded` with its receipt. `unresolved` identifies marked evidence whose reservation and durable outcome could not be established. Jobs and workflows without marked generation evidence omit the field. Read Current independently through Inspect.

## Interrupted captures

Pass the same `--data-root` to every command. Use the canonical native session UUID from discovery for these operations. The recording ID is available after recovery and is used with `meetings show`.

```sh
jesinia_cli capture recoverable
jesinia_cli capture inspect SESSION_ID
jesinia_cli capture recover --session-id SESSION_ID
jesinia_cli capture dismiss ANOTHER_SESSION_ID
jesinia_cli capture recoverable --dismissed
jesinia_cli capture restore ANOTHER_SESSION_ID
```

All commands use the existing JSON envelope with `schema_version: 1`.

- `recoverable` returns `data.capture_busy` and `data.sessions`, ordered by session ID. If the lease is busy, the session list is empty and `capture_busy` is true. An empty idle result has `capture_busy: false`. `--dismissed` selects the reversible dismissals. Live, imported and deliberately removed sessions are excluded.
- `inspect` returns `data.session` and `data.dismissed` for an eligible session. Absent, ineligible, imported and removed sessions return `data: null`. Timing fields use milliseconds and can be null. Coverage and source facts describe the retained evidence before explicit audio validation.
- `dismiss` and `restore` return `data.session_id`, `data.dismissed` and `data.changed`. Repeating a successful request returns `changed: false`.
- `recover --session-id` returns `data.session_id`, `data.recording_id` and `data.outcome`. A new import returns `imported`. Repeating it returns `already_imported` with the same recording ID. The legacy `capture recover OWNED_DIRECTORY` retains its existing import bundle and repeated-import response. Supply exactly one target.
- Invalid command syntax and malformed IDs exit 2 with `invalid_arguments` and `invalid_input` respectively. Capture-specific failures exit 1 with a stable `error.kind`, including `capture_active`, `session_not_found`, `session_dismissed`, `session_imported`, `session_removed`, `session_changed`, `source` and `persistence` as applicable.

Recovery imports retained audio and evidence only. It leaves the original files in place and any recovered plan available for explicit finalization.

## Reproduce the checks

```sh
scripts/cargo test -p jesinia-cli --test contract
scripts/cargo build -p jesinia-cli
python3 scripts/test-cli-parity.py --model-dir /path/to/models/whisper-base.en
```

Alternatively, use `--install` instead of `--model-dir` to download about 148 MB into the disposable library. The script uses macOS Samantha speech synthesis, FFmpeg, FFprobe and real local Whisper. It deletes its temporary library, model copy and generated audio on exit. The native recording and playback bridge is simulated. The script sends a process-group interrupt to exercise graceful Stop.

The speech test exercises the CLI, local ASR and the simulated device boundary. See [verification](#service-boundaries-and-verification) for the separate desktop and shared-library checks.

### Hold shortcuts

Use `shortcuts list` before replacing the list with `shortcuts set FILE`. A single Right Control binding looks like this.

```json
[{"id":"right-control","key":"right_ctrl","modifiers":[],"enabled":true}]
```

For Fn / Globe use `"key":"fn"` with empty modifiers. For Control + 1 use `"key":"1","modifiers":["ctrl"]`. The numbered keys require a modifier so typing a number alone cannot trigger dictation. Fn and Right Control can each be used alone. When Right Control is assigned to dictation, use Left Control for Control chords.

Standalone right-side keys also include `right_cmd`, `right_alt` and `right_shift`. You can bind F1–F20. Letters A–Z need Control, Option or Command, optionally with Shift. Arrows, Tab, Enter, Backspace and Delete require a modifier. Escape is reserved for cancellation.
