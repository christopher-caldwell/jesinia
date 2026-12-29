# Using the desktop workflows from the CLI

Both entry points open the same SQLite library and call the same Rust application services. Use the same explicit data root for both. Refresh or reopen a desktop view after editing from another process. The desktop caches some views and preferences.

## Try a recording

Build with `scripts/cargo build -p parakeet-cli`. These commands assume an existing library and a verified transcription model. Replace the paths and IDs with your own. Each successful command returns its value under `data`.

```sh
parakeet_cli() { target/debug/parakeet --data-root "$library" "$@"; }
library=/path/to/library
parakeet_cli meetings import /path/to/speech.wav
# Use data.recordings[0] from import.
parakeet_cli meetings finalize RECORDING_ID
parakeet_cli meetings reader RECORDING_ID --search bicycle --offset 0 --limit 40
# Use data.rows[0].segment.id from the reader.
parakeet_cli speakers text SEGMENT_ID "Edited wording"
parakeet_cli meetings export RECORDING_ID --format text
parakeet_cli speakers undo SEGMENT_ID
```

Use `meetings export RECORDING_ID --format jsonl` or `--format xml` for a [structured transcript](transcript-export.md). The CLI returns the string as `data.jsonl` or `data.xml`.

The reader searches corrected text case-insensitively. Each row includes displayed `text`, the original `segment`, the active `correction`, model attribution and up to 100 word attributions. Use `meetings show` for complete evidence. The offset counts matching rows. Use segment IDs for edits because positions can change.

## Desktop action map

| Desktop action | CLI commands | Shared code |
|---|---|---|
| [Meeting assistance](meeting-assistance.md) | `meetings assistance`, `meetings generate-title`, `meetings notes` | MeetingAssistanceService |
| Set up or upgrade a library | `db create`, `db migrate`, `db verify` | Database lifecycle |
| Import, browse, search, rename, export | `meetings import`, `list --search`, `recent`, `show`, `reader`, `rename`, `export` | LibraryService and presentation Document |
| Play from a position, play a clip or a transcript row | `meetings play ID --track TRACK --start-ms MS --to-end`, replace `--to-end` with `--duration-ms MS` for a clip, or use `meetings play-segment ID SEGMENT` | PlaybackService |
| Inspect or repair audio links | `meetings tracks`, `fingerprint`, `relink --dry-run`, `relink` | LibraryService and AudioLocationService |
| Install, verify, choose or remove models | `models list`, `install`, `verify`, `selected`, `select`, `select-embedding`, `remove` | ModelService |
| Dismiss or restore a Processing reminder without deleting audio or progress | `meetings dismiss-transcription ID`, `meetings restore-transcription ID` | MeetingService |
| Inspect or decide which transcript is Current | `meetings transcript inspect`, `accept`, `discard`, `restore-original` | TranscriptDecisionService |
| Transcribe or resume a whole recording | `meetings finalize ID`, `meetings pending-transcriptions` | MeetingService |
| Process one source or run a fresh pass | `transcribe ID --track TRACK` with optional `--word-timestamps`, `speakers diarize`, `transcribe-all` | ProcessingService |
| Analyze a meeting and inspect evidence | `meetings analyze`, `meetings analysis`, `speakers candidates` | MeetingAnalysisService and SpeakerService |
| Edit transcript or speaker | `speakers text`, `assign`, `unknown`, `reject`, `undo` | SpeakerService |
| Manage voices and references | `speakers list`, `create`, `rename`, `delete`, `examples`, `enroll`, `remove-example` | SpeakerService |
| Compare voices and review suggestions | `speakers suggest`, `suggestions`, `review-suggestion`, `resolve-suggestion` | SpeakerService |
| Inspect and edit anonymous clusters | `speakers clusters`, `split-cluster`, `merge-clusters`, `undo-cluster-edit` | ClusterEditingService |
| Track, cancel, recover or retry work | `jobs pending`, `show`, `cancel`, `recover`, `retry` | ProcessingControlService, ProcessingRecoveryService and ProcessingService |
| Import and transcribe a video | `media inspect`, `import`, `transcribe` | MediaService and MediaTranscriptionService |
| Select inputs and record | `capture devices`, `permissions`, `settings`, `record --saved --health` | AudioInspectionService, AudioSettingsService, CaptureService and MeetingService |
| Inspect, recover, dismiss or restore interrupted captures | `capture recoverable [--dismissed]`, `inspect SESSION_ID`, `recover --session-id SESSION_ID`, `dismiss SESSION_ID`, `restore SESSION_ID` | CaptureRecoveryService |
| Keep dictation model loaded | `models dictation-residency always|ten-minutes|save-memory`, `models dictation-preload on|off`, `models selected` | ModelService and one readiness loop per process |
| Meeting transcription model | `models meeting-asr follow|MODEL`, `models selected`, `models list` | ModelService and `ModelSelection::meeting_asr_id` |
| Configure and run dictation | `dictation audio-settings --microphone-uid UID`, `listen --saved`, `history`, `show`, `recover-clipboard` | DictationListener, DictationService, history and recovery services |
| Configure shortcuts or prompt routes | `shortcuts list`, `set FILE`, `prompts list`, `put FILE`, `test --dry-run`, `revoke` | SettingsService |
| Read, preview or save content retention settings | `storage content policy`, `preview`, `set-policy` | ContentRetentionService and ContentPreviewService |
| Remove or protect audio for a meeting or dictation | `storage audio status`, `review`, `confirm`, `cancel`, `pending`, `resume`, `restore`, `protect` | RecordingAudioWorkflow |
| Inspect scratch storage or review reversible cleanup | `storage usage`, `policy`, `preview`, `set-policy`, `storage cleanup review`, `list`, `show`, `apply`, `restore` | StorageService and CleanupService |

Run each subcommand with `--help` for IDs and required options. A desktop download-and-transcribe action is two explicit CLI calls. Install or verify the chosen model, then use `meetings finalize ID --model MODEL` or `transcribe ID --track TRACK --model MODEL`. Existing plans retain their pinned model. Only enroll a human-verified identity. Shortcut files replace the entire list. Prompt authorization requires an explicit flag.

Use `capture settings --sources microphone_and_system`, `microphone` or `system`. The saved microphone comes from `dictation audio-settings`. Set `--transcribe-after-stop true` or `--analyze-after-stop true` on `capture settings`. Inspect the settings before using `capture record --saved --seconds 7200 --health`. The default CLI limit is 60 seconds. Ctrl-C requests Stop, then the process waits for saving and any configured processing. Health updates go to stderr. Use job cancellation for active inference.

## Conversation playback

```sh
parakeet_cli meetings play RECORDING --plan
parakeet_cli meetings play RECORDING
parakeet_cli meetings play RECORDING --start-ms 105000
parakeet_cli meetings play RECORDING --segment SEGMENT_ID
parakeet_cli meetings play RECORDING --track TRACK_ID --start-ms 2000 --to-end
```

Without a track selection, playback uses the complete recording clock where there is a valid mix or aligned original audio. `--plan` returns the selected sources, their verified-for-playback offsets and durations, omitted tracks and the time basis without starting output. When only an unaligned original can play, the clock is source-local and segment seeking is unavailable. `--duration-ms` bounds a conversation interval. The existing `--track` and `play-segment` commands retain track-local playback and the source-linked clip behavior.

`meetings reader` includes `speaker_provenance`, `timing_confidence`, and an exact `source` when known. Source entries distinguish saved availability from intentional removal. Imported labels appear as unverified until manually assigned or explicitly marked Unknown. `meetings import-source-db PATH [--dry-run]` reads the source SQLite catalog without changing it, and `meetings import PATH` reads artifact folders. [Import and timing details](source-import.md#import-from-library-or-cli)

## Delete transcript

Use `parakeet storage delete-transcript review RECORDING` to review a native meeting or dictation. Confirm with `parakeet storage delete-transcript confirm RECORDING --review-id REVIEW --operation-id OPERATION --expected-revision REVISION --confirm` using the exact values from the review. The same IDs work with `cancel` before erasure starts. After interruption, use `status RECORDING` to recover the selection and repeat the exact confirmation. A committed retry returns the original receipt.

Deletion clears Original, Current, Preview, edits, generated notes and attributable copies. The recording, audio and user title remain. The command requires an explicit schema 0026 migration. External and unresolved source evidence can block this action. [Verification](verification.md#delete-transcript--native-meetings-and-dictations)

## Delete recording

Use `parakeet storage delete-recording review RECORDING` for a native meeting or dictation. Confirm the exact review with `parakeet storage delete-recording confirm RECORDING --review-id REVIEW --operation-id OPERATION --expected-revision REVISION --confirm`. Use `cancel` with the same selection before erasure starts. If interrupted, obtain the active selection with `status RECORDING` and retry the exact confirmation. The command requires explicit schema 0027 migration.

The review lists the recording content and totals for owned audio and other attributable files. Confirmation deletes the recording, its owned audio and transcript copies, and retires its terminal removal receipts. Independent profiles, other recordings, and external originals stay. A minimal receipt and capture exclusion survive for exact retry and to prevent the same capture from being recovered. [Verification](verification.md#delete-recording--native-meetings-and-dictations)

## Automatic retention

After explicit schema 0028 migration, `parakeet storage content automatic status` shows whether saved rules are active. Use a current `storage content preview` of the saved settings, then run `storage content automatic enable --policy-revision POLICY --evidence-revision EVIDENCE --confirm` with the preview revisions. Saving rules returns to preview-only mode. Use `storage content automatic disable` at any time.

`storage content automatic run` examines up to four recordings under the current saved rules. Pass the returned `next` as `--after` to continue the sweep with fresh evidence. Results distinguish removal, preservation, changed evidence, and operations needing attention. The command uses the same guarded audio and transcript operations as desktop. It preserves whole recording rows. [Verification and limits](verification.md#automatic-retention--opt-in-maintenance)

## Content retention

Run `storage content --help` to discover the commands. Existing libraries need the explicit schema 0017 migration to use preview cursors. Select the same library and storage root throughout. Content commands use the usual schema-version-1 JSON envelope. The policy read returns `data.policy` and `data.revision`.

```sh
parakeet_cli storage content policy
parakeet_cli storage content preview --limit 20
parakeet_cli storage content preview --policy-file retention.json --at-ms 1798416000000
parakeet_cli storage content preview --cursor "$next_cursor"
parakeet_cli storage content set-policy --policy-file retention.json --expected-revision "$revision"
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
parakeet_cli storage audio status RECORDING
parakeet_cli storage audio protect RECORDING --keep-indefinitely true --expected-revision PROTECTION_REVISION
parakeet_cli storage audio review RECORDING
parakeet_cli storage audio confirm PLAN --review-digest DIGEST --expected-policy-revision POLICY --expected-evidence-revision EVIDENCE --confirm
```

Use the revision under `status.data.protection` for `protect`. Pass `false` to return to saved rules. Use both revision fields from the saved review or operation for `confirm`, `cancel`, `resume`, and `restore`. `cancel` takes the same review flags without `--confirm`. `resume` requires `--confirm` and can only continue an already committed operation. `restore` returns pending staged files before locator settlement. At most 40 pending intents are returned per page. Pass `next_after_plan_id` to `pending --after-plan-id`, then use `show PLAN` to reopen an exact receipt.

A blocked review is a successful diagnostic read. A stale confirmation returns `revision_conflict` or `conflict` with exit status 5. An interrupted execution returns `incomplete` with status 1 and its available progress under `error.details`. Use `can_restore` and `can_resume` on the operation to choose recovery. Restore a partially staged recording before making a new review. A settled operation can only resume release, and `verified_unlinks` and `absent_after_intent` are reported separately. Reads use the selected existing library without provisioning or model loading. [Desktop and shared workflow](storage.md#4d-manual-recording-audio)

## Transcript inspection and decisions

```sh
parakeet_cli meetings transcript inspect RECORDING_ID
parakeet_cli meetings transcript inspect RECORDING_ID --offset 40 --limit 40
parakeet_cli meetings transcript accept RECORDING_ID CANDIDATE_ID --expected-revision REVISION
parakeet_cli meetings transcript discard RECORDING_ID CANDIDATE_ID --expected-revision REVISION
parakeet_cli meetings transcript restore-original RECORDING_ID --expected-revision REVISION
```

Read `data.selection.revision` for the expected revision and `data.preview.candidate.id` for the exact Preview. The selection also reports `correction_sequence`, availability and ambiguity. `current` and `original` summarize the exact selected evidence and active corrections. `preview.candidate` gives the pinned model, base revision, readiness state and authoritative source slots with their attached attempt IDs. `preview.blockers` names the impediments to Accept. `preview.attempts` includes each attached run's request and receipt even if that attempt has no segments on the current page. `restore` is `ready`, `already_selected`, `preview_pending` or `original_absent`.

Inspect defaults to 40 Preview segments across all sources, with a maximum page size of 500. Segments are grouped by track ID and ordered by time within each source. Continue with `preview.page.next_offset` while it has a value. Comparison of pages should check the same selection revision, candidate ID and attached attempt IDs and statuses because a worker can advance Preview at the same selection revision. The impact objects carry full counts and paged exact-ID lists for unresolved, newly unresolved and already unresolved active correction targets. Use `--correction-offset` to page each list at the requested limit. `newly_unresolved_correction_targets` is the warning set for the proposed decision. It includes manual Unknown and other active overrides that would stop applying to Current. Full run diagnostics remain available through `jobs show`. Corrected Current text remains available through `meetings reader` and `meetings export`.

Accept and Discard return historical receipts with `recording_id`, `candidate_id`, `decision`, `expected_revision`, `resulting_revision`, ordered `run_ids`, and nullable `finalization_id` and `analysis_id`. Repeating the exact request returns the same receipt after later work. Use Inspect to read Current. Restore returns `revision` and `changed`. `meetings restore-transcription` still returns a dismissed workflow to Processing.

Errors use the schema-version-1 JSON envelope. Exit status 5 covers `revision_conflict` with `error.details.actual_revision`, `candidate_changed`, `already_decided`, `ineligible_preview` with `error.details.state`, `preview_pending`, and `original_absent`. A missing recording returns `not_found` with exit status 3. Re-inspect on a revision or candidate conflict. Resolve an existing Preview explicitly before Restore.

Successful generation can add `transcript_publication` to the existing result shape. In `transcribe-all` it appears on each returned run. `initialized` records the first-publication revision and exact runs. `preview` identifies the pending candidate, its state and base revision. A historical finalization or analysis replay may report `accepted` or `discarded` with its receipt. `unresolved` identifies marked evidence whose reservation and durable outcome could not be established. Jobs and workflows without marked generation evidence omit the field. Read Current independently through Inspect.

## Interrupted captures

Pass the same `--data-root` to every command. Use the canonical native session UUID from discovery for these operations. The recording ID is available after recovery and is used with `meetings show`.

```sh
parakeet_cli capture recoverable
parakeet_cli capture inspect SESSION_ID
parakeet_cli capture recover --session-id SESSION_ID
parakeet_cli capture dismiss ANOTHER_SESSION_ID
parakeet_cli capture recoverable --dismissed
parakeet_cli capture restore ANOTHER_SESSION_ID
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
scripts/cargo test -p parakeet-cli --test contract
scripts/cargo build -p parakeet-cli
python3 scripts/test-cli-parity.py --model-dir /path/to/models/whisper-base.en
```

Alternatively, use `--install` instead of `--model-dir` to download about 148 MB into the disposable library. The script uses macOS Samantha speech synthesis, FFmpeg, FFprobe and real local Whisper. It deletes its temporary library, model copy and generated audio on exit. The native recording and playback bridge is simulated. The script sends a process-group interrupt to exercise graceful Stop.

The table maps available operations. The checks exercise selected workflows. They do not drive GPUI controls, test physical audio devices or shortcuts, establish speaker identity, or run external prompt routes. Desktop window management, the signed app updater and OS permission dialogs remain native. CLI maintenance and benchmark tools have no corresponding desktop controls.

### Hold shortcuts

Use `shortcuts list` before replacing the list with `shortcuts set FILE`. A single Right Control binding looks like this.

```json
[{"id":"right-control","key":"right_ctrl","modifiers":[],"enabled":true}]
```

For Fn / Globe use `"key":"fn"` with empty modifiers. For Control + 1 use `"key":"1","modifiers":["ctrl"]`. The numbered keys require a modifier so typing a number alone cannot trigger dictation. Fn and Right Control can each be used alone. When Right Control is assigned to dictation, use Left Control for Control chords.

Standalone right-side keys also include `right_cmd`, `right_alt` and `right_shift`. You can bind F1–F20. Letters A–Z need Control, Option or Command, optionally with Shift. Arrows, Tab, Enter, Backspace and Delete require a modifier. Escape is reserved for cancellation.
