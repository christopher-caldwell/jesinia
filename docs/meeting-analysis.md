# Integrated meeting and speaker analysis

CLI and GPUI now use `MeetingAnalysisService` for the same durable ASR → diarization → clean voice-candidate workflow. This prepares review material; it does not establish a person's identity. Source categories remain independent of people.

## Usage

```sh
# Uses deliberately installed/verified selections; downloads nothing.
jesinia --data-root /existing/root meetings analyze RECORDING_ID
# Inspect without running or initializing storage.
jesinia --data-root /existing/root meetings analysis RECORDING_ID
# Optional comparison, only after deliberately choosing all three thresholds:
jesinia --data-root /existing/root meetings analyze RECORDING_ID --new-run \
  --minimum-score SCORE --minimum-margin MARGIN --minimum-examples COUNT
# Automatic anonymous analysis after a future recording:
jesinia --data-root /existing/root capture record --system --analyze-speakers
jesinia --data-root /existing/root capture settings --analyze-after-stop true
```

The score/margin/count above are placeholders, not an approved personal policy. No numerical default is supplied. Default analysis makes no embedding requests or comparisons. An explicit policy yields saved suggestions or Unknown, never verified examples. Existing human-confirmed examples are unchanged.

Each recording's **Processing → Meeting & speakers** panel provides analyze/resume, new anonymous analysis, explicit-policy analysis and review of prepared voices. Review opens the exact saved candidates in People and examples, where selecting a candidate prepares its track-local interval for playback. Enrollment still requires a separate selected person and explicit confirmation. Existing Identity comparisons supports accepting/replacing/rejecting suggestions and correction history.

**Record a meeting** has a separate default-off after-Stop speaker option. Enabling it also enables final transcription; disabling final transcription disables speaker analysis. CLI `--analyze-speakers` explicitly requests the whole pipeline for that capture. Both ASR and diarization readiness are checked before capture. An unavailable model does not silently download weights or begin a supposedly ready analysis.

## Evidence and persistence

A versioned recipe pins catalog IDs/revisions. Sources retain exact track snapshots, content SHA-256 and actual offsets. Current full ASR is reused only when model/revision, source hash and track snapshot match. Otherwise all needed source runs share a fixed publication group; partial completion cannot replace a full transcript. New analysis archives the earlier recipe/receipt and retains original runs, title overrides and corrections. Starting a new recipe does not force duplicate ASR when compatible current full results exist.

Diarization runs are correlated to the analysis. Clean candidates use those exact runs, skip overlap and unknown meeting timing, and retain anonymous source-scoped identity. No candidate-count target is forced. The current candidate selector remains a conservative heuristic, with at most 12 longest eligible intervals; this is not an acoustic quality guarantee.

The analysis receipt lives in recording metadata, with conditional feature-local SQL updating only that field. This avoids another table for a single recording-owned checkpoint. Separate current source results, prior recipes, suggestions and user corrections remain inspectable. Stable suggestion IDs support a crash between suggestion persistence and checkpoint publication. Suggestions save the runtime catalog identity separately from the embedding vector-space identity; CPU/Core ML compatibility remains governed by the existing vector revision and capture-domain checks.

Per-recording file leases serialize controllers across CLI/desktop. An owned Tokio driver retains ownership if its caller disappears. Source and stage checkpoints permit resume without repeating completed work. Typed cancellation records Interrupted. Source replacement, changed model revisions, a conflicting recipe/policy or missing completion evidence causes a visible refusal. A still-running correlated source row requires inspection and explicit `jobs recover` after owner death; resume does not start duplicate work over it. Active owners remain protected by that existing recovery protocol.

After-Stop intent is saved in the existing capture/finalization sidecar before capture. Final ASR completion can remain durable while analysis needs attention. `meetings finalize` and native resume continue requested analysis; pending-meeting inspection includes this state. Storage cleanup protects unfinished analysis, including the gap after ASR completion before the first analysis checkpoint. No automatic cleanup or new retention permission is introduced.

## Pinned recognition for new meeting plans

`RecordMeetingInput.recognition` accepts an optional `RecognitionConfig`. It is off when absent and requires `analyze_speakers`.

The saved recording preference `meeting_recognition` supplies it to new meetings started with the saved settings, in the desktop and `capture record --saved`. It is set under **Settings › Recording › Speaker name suggestions** in the desktop; no CLI command sets it. `MeetingRecognitionSettingsService::enable` takes the explicit policy and optional floor, the preference revision and the voice model and revision the user was shown. It requires speaker analysis to be on and that model to still be selected, installed and verified, and binds it with the model's scoring method. It installs nothing and refuses rather than substituting another model or revision. `disable` clears the preference from the latest preferences and needs no model. Turning speaker analysis or transcription off also clears it, so turning them back on leaves recognition off. Older settings load as off.

`status` is read-only and reports the selected voice model's readiness and, while recognition is on, whether the saved model is still usable. The desktop reads it when Recording settings or Record opens, after preference or model changes, and when the window becomes active. It shows a saved model that can't be used by the Start recording button. The form offers [named starting points](speaker-recognition.md#suggestion-strictness) or custom values. To change them, turn suggestions off and on again. Turning off keeps the last values, and custom values separately, so the form returns with them; neither ever turns suggestions on.

For a meeting that opted in, its transcript shows each saved comparison: a possible name or why there is none, the verified recordings behind the closest or suggested person, and **Review**, which opens that comparison under Speakers › Compare voices with a way back. Results are placed and ordered by meeting time; a source that isn’t lined up with the meeting is listed last with its own audio times. Reading them decides nothing. A name is applied to speech only when the user confirms it, speech with an existing speaker decision (including Unknown) is not offered, and confirming adds no voice reference.

Review offers confirm, assign a picked person, reject and undo. The card and the review report what the decision means now (`outcome` in `speakers review-suggestion`): applied, rejected, changed by a later edit, or applied to a line that is no longer in the transcript. A newer edit to the line must be undone before its decision. If the assignment was already undone from the transcript, the decision can still be undone and edits nothing. If a decision is saved but can't be read back, the old state is removed and both screens ask for a refresh. A decision whose line has left the transcript can't be undone.

Recording preferences carry a `revision`. A save succeeds only against the revision it was read at, in one SQLite statement, and returns the saved state; a stale save or enable is refused as `conflict` and changes nothing, so an old form cannot restore recognition or speaker analysis. The desktop reloads after a refused save. Before starting a meeting it re-reads the preferences, and before starting the dictation listener the saved microphone; if they differ from what was shown, nothing starts.

Selecting another voice model later does not change the saved binding. If the bound model is missing or its revision changes, a meeting with saved settings is refused before capture until recognition is set up again or turned off. Saved meeting plans are unaffected by preference changes.

```json
{"version":1,"embedding":{"id":"MODEL","revision":"REVISION"},"scoring":"mean",
 "policy":{"minimum_score":SCORE,"minimum_margin":MARGIN,"minimum_examples":COUNT},
 "single_candidate_minimum_score":FLOOR}
```

The saved configuration has no implicit values. `single_candidate_minimum_score` is optional; when present it must be a finite cosine from −1 to 1 and no lower than `minimum_score`. `scoring` must be the model's existing method: `strongest_independent` with at least two references for ReDimNet2 B2, `mean` with at least one otherwise. The model must be installed, verified, at the stated revision and supply voice embeddings. Invalid settings are refused before capture.

The configuration is saved as `speaker_analysis.recognition` in the finalization plan and capture sidecar, then as `recognition` in the analysis receipt. Resume and recovery use that copy regardless of later model selections. A plan that opted in runs its comparisons when its analysis runs, including after Stop. Results are suggestions or Unknown and never enroll a voice.

Version 1 compares only verified references of the same capture domain and embedding space, excludes the recording under analysis and counts each contributing recording once toward `minimum_examples`. For `mean`, every compatible clip is scored, except one overlapping a longer admitted clip on the same track. Scores are averaged within each person's recording, then those recording means are weighted equally. Clip length does not change a clip's weight. Manual comparisons and analyses without recognition keep their clip-weighted mean.

Before the first comparison, the analysis saves `reference_evidence`: the embedding space and a SHA-256 of the verified references that can count for this recording. It covers membership and content, ignores order, and excludes the analyzed recording and incompatible clips. No vectors or audio are copied. One run scores every candidate against the set it read at the start of comparison, including if references change while it runs. Each receipt records that fingerprint.

An interrupted analysis continues, or reuses a receipt, only when the current references give the same fingerprint. Otherwise it stops and asks for a new analysis; saved suggestions stay as they were and removed examples stay removed. Completed analyses are not rechecked. A new analysis started from the CLI or desktop is not pinned: it is anonymous or uses the thresholds entered then.

For both models, a person is supported when their independent evidence meets the minimum, whatever their score. The first matching row applies:

| Situation | Suggestion | Saved reason |
| --- | --- | --- |
| Nobody has compatible references | Unknown | `unknown_no_compatible_references` |
| Two best scores exactly equal | Unknown, even with `minimum_margin` 0 | `unknown_tied_candidates` |
| Leader unsupported, or within `minimum_margin` of the next person | Unknown | `unknown_insufficient_or_ambiguous_evidence` |
| Fewer than two supported people, no floor | Unknown | `unknown_single_candidate_without_floor` |
| Fewer than two supported people, with floor | Leader must reach the floor | `meets_single_candidate_floor` or `unknown_single_candidate_below_floor_or_evidence` |
| Two or more supported people | Leader must reach `minimum_score`; the floor does not apply | `meets_explicit_policy` or `unknown_insufficient_or_ambiguous_evidence` |

Unsupported people cannot be suggested and do not waive the floor, but they still compete for the lead, ties and margin. Margin is measured only against a real person, so a lone person has none. Each pinned suggestion saves its configuration, and retry reuses it only when that configuration matches. Manual comparisons and analyses without recognition still measure a lone candidate's margin against −1.

Without recognition, saved plans have the same shape as before. A build that predates this field ignores it: it would finalize such a plan without comparisons, or resume an existing analysis receipt under the older reference rules.

### Restarting after references change

`MeetingService::restart_recognition` is the only way to replace a stopped pinned analysis while keeping the meeting's settings. When verified references change during an unfinished comparison, the transcript and Processing tab offer **Review restart**. Only **Compare voices again** confirms it. Cancel or leave the recording to dismiss the review. Resume and finalization never restart automatically. Completed comparisons keep their original evidence.

```rust
restart_recognition(RestartRecognitionInput { recording_id, expected_analysis_id })
    -> Result<MeetingAnalysis, RestartRecognitionError>
```

`expected_analysis_id` is the `id` from `MeetingAnalysisService::show`. The call takes finalization and analysis ownership and writes nothing unless all of these hold: the meeting's transcription completed with a recognition recipe; the saved analysis has that ID, is not completed and matches the recipe; its sources and all three pinned models are unchanged; and none of its jobs is still marked running.

It creates a new analysis from the saved recipe and the references verified now, whether or not they changed. Matching transcripts and finished speaker runs are reused. The replaced analysis moves to `analysis_history`, and its suggestions and review decisions stay. Once the new analysis completes, the meeting is no longer pending and finalizing it again changes nothing. If it stops instead, finalization resumes the new analysis, or it can be restarted using its new ID.

`kind()` reports `not_found`, `conflict`, `persistence`, `capability` or `invalid_input`. An `Analysis` error keeps the analysis kinds, including `model` for an unavailable model and `incomplete` when the new analysis was saved but stopped.

## Verification and limits

Twelve new tests exercise actual SQLite, external SQL, filesystem identity and ownership with deterministic inference. They cover anonymous defaults, compatible synthetic identities, Unknown, explicit policy conflict, partial-source publication, manual job retry/correlation, resume, orphan recovery, caller abort, typed cancellation, source/model changes, archived recipes/corrections and automatic after-Stop failures. An additional CLI contract test verifies read-only behavior, complete thresholds and opt-in preference dependencies. These tests do not prove acoustic quality or actual capture.

Real local Whisper, Nemotron and WeSpeaker ran on a public synthetic two-source fixture (11.0 and 53.856 seconds, 0/1250 ms offsets). Initial analysis completed four runs, produced 20 transcript segments and one clean candidate in 3.942 seconds. Idempotent verification took 14.8 ms. A new diarization/comparison recipe reused ASR, completed two more runs and one Unknown comparison in 1.439 seconds. CLI maximum RSS observations were approximately 518/427 MB; native helper/process-tree memory is not fully accounted for. These are individual observations, not throughput or memory guarantees.

A retained 764.941-second personal meeting also completed four source runs in an isolated destination in 42.917 seconds, preserving 0/2884 ms offsets and producing 226 segments/two candidates. No identity comparison was requested. This is real-recording diagnostic evidence, with no new ground-truth accuracy claim. Existing three confirmed examples remained exactly unchanged.

Native checks exercised analysis launch/completion, blank-policy refusal, prepared candidate selection/playback and the after-Stop preference dependency/restoration. No real capture was started. The final schema 5→6 migration used a SQLite backup and isolated rehearsal: all 15 existing table hashes, 18 personal recordings, exact three confirmed examples and 48 original artifact fingerprints/JSON hashes remained unchanged. Keep all/revision 0, selected models and both default-off after-Stop preferences were preserved.

No remote AI was used. Microphone approval, physical keyboards/editor insertion, Bluetooth, M3 and additional personal identity validation remain outstanding. Live transcript preview, job scheduling and calibrated personal recognition are separate remaining work. Analysis now gives way to dictation at safe points; see [dictation priority](architecture.md#dictation-priority).
