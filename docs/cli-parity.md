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
| Transcribe or resume a whole recording | `meetings finalize ID`, `meetings pending-transcriptions` | MeetingService |
| Process one source or run a fresh pass | `transcribe ID --track TRACK` with optional `--word-timestamps`, `speakers diarize`, `transcribe-all` | ProcessingService |
| Analyze a meeting and inspect evidence | `meetings analyze`, `meetings analysis`, `speakers candidates` | MeetingAnalysisService and SpeakerService |
| Edit transcript or speaker | `speakers text`, `assign`, `unknown`, `reject`, `undo` | SpeakerService |
| Manage voices and references | `speakers list`, `create`, `rename`, `delete`, `examples`, `enroll`, `remove-example` | SpeakerService |
| Compare voices and review suggestions | `speakers suggest`, `suggestions`, `review-suggestion`, `resolve-suggestion` | SpeakerService |
| Inspect and edit anonymous clusters | `speakers clusters`, `split-cluster`, `merge-clusters`, `undo-cluster-edit` | ClusterEditingService |
| Track, cancel, recover or retry work | `jobs pending`, `show`, `cancel`, `recover`, `retry` | ProcessingControlService, ProcessingRecoveryService and ProcessingService |
| Import and transcribe a video | `media inspect`, `import`, `transcribe` | MediaService and MediaTranscriptionService |
| Select inputs and record | `capture devices`, `permissions`, `settings`, `record --saved --health`, `recoverable`, `recover` | AudioInspectionService, AudioSettingsService, CaptureService and MeetingService |
| Keep dictation model loaded | `models dictation-residency always|ten-minutes|save-memory`, `models dictation-preload on|off`, `models selected` | ModelService and one readiness loop per process |
| Meeting transcription model | `models meeting-asr follow|MODEL`, `models selected`, `models list` | ModelService and `ModelSelection::meeting_asr_id` |
| Configure and run dictation | `dictation audio-settings --microphone-uid UID`, `listen --saved`, `history`, `show`, `recover-clipboard` | DictationListener, DictationService, history and recovery services |
| Configure shortcuts or prompt routes | `shortcuts list`, `set FILE`, `prompts list`, `put FILE`, `test --dry-run`, `revoke` | SettingsService |
| Inspect storage or review reversible cleanup | `storage usage`, `policy`, `preview`, `set-policy`, `storage cleanup review`, `list`, `show`, `apply`, `restore` | StorageService and CleanupService |

Run each subcommand with `--help` for IDs and required options. A desktop download-and-transcribe action is two explicit CLI calls. Install or verify the chosen model, then use `meetings finalize ID --model MODEL` or `transcribe ID --track TRACK --model MODEL`. Existing plans retain their pinned model. Only enroll a human-verified identity. Shortcut files replace the entire list. Prompt authorization requires an explicit flag.

Use `capture settings --sources microphone_and_system`, `microphone` or `system`. The saved microphone comes from `dictation audio-settings`. Set `--transcribe-after-stop true` or `--analyze-after-stop true` on `capture settings`. Inspect the settings before using `capture record --saved --seconds 7200 --health`. The default CLI limit is 60 seconds. Ctrl-C requests Stop, then the process waits for saving and any configured processing. Health updates go to stderr. Use job cancellation for active inference.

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
