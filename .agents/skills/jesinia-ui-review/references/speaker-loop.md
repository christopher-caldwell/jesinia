# Speaker identification and repeated review

The product goal is less work on each return to a familiar voice. Test whether the next decision is obvious, the saved result is trustworthy and the user can repeat the loop without leaving Library. Follow the current brief and the relevant sections of [the review scenarios](../../../../docs/speaker-review-round.md). The later realignment overrides conflicting early notes.

## Choose the right evidence

| Claim | Appropriate check |
|---|---|
| Text density, navigation, wrapping | Text-only imported fixture and native window |
| Delayed inference, failure, cancellation, recovery | GPUI clicks with held test adapters and persistent disposable storage |
| Play and stop at exact boundaries | Actual Play, Stop and Replay plus native offline interval test with distinct source offsets |
| Model suggestions | Verified local model and synthetic speech. Report model, source eligibility and known truth separately |
| Real-world quality | Requires separate authorized evidence. Synthetic repetitions cannot establish personal accuracy |

Start with a disposable library, ideally empty People and two meetings. For model testing use a known synthetic fixture with distinct system and microphone voices, a returning voice speaking different words, and an unfamiliar caller on the same source. Include an offset, adjacent short turns and overlap. The previous long case used 722 segments with the caller at 14:00, and a 13-segment follow-up with the caller at 0:25. These values are examples. Do not depend on an old temporary checkout. If only text or simulated voices are available, run those checks and record the missing native/model case. Never substitute personal meetings.

## Walk the loop in the window

1. Open a transcribed meeting. Compare quiet Reading paragraphs with collapsed Segments. Edit one line, listen, close, replay and check the correct source. Save and undo text. Keep an unsaved draft through view switches, search, menus and Escape.
2. From Speaker review play a clear turn, Identify speaker, Add person, create the name and choose it. Creation alone should save no voice. Naming an eligible turn should save one correction and one example. Confirm during playback and check the next eligible action is visible immediately. Repeat with an existing profile.
3. Re-identify immediately, including while work is pending. It should wait automatically and coalesce repeated requests. This compares existing speech against verified examples. Only use the separate transcription workflow when testing word regeneration. Preserve transcript words, edits, original versions, title, time and source.
4. Open Review new. Confirm one, reject one and choose someone else on another. Undo and check linked evidence. Re-identify again. Repeated suggestions stay out of New. If there are no new matches, look for a usable next step with the existing source, search and draft intact. Compare live confirmed counts with History snapshots. A retained undo row and a saved job are neither additional confirmations nor additional people.
5. Repeat in the other meeting. Try switching while a job is active and reopening after quit. Check the unexpected caller independently of totals. If a stranger is suggested, investigate before claiming improvement. Distinguish a verified example, similarity score, speech coverage and identity. Keep model-specific rules in code. Never promote guesses or infer identity from a microphone.
6. At the actual narrow minimum check Play and Confirm together before scrolling. On wide screens inspect both sidebar states, row density, useful line widths and menu layering. Check that empty states, absent models, short clips and overlap explain the next step while playback and editing remain usable.

## Stress the paths affected by the change

For throughput changes, make 50 choices through the signed app’s visible controls and check each intended result after the queue drains. Separately, in the controlled GPUI test, hold the first extraction while admitting 49 further decisions through visible controls. Release it and verify all intended jobs finish unattended. Cancelling all 49 tests cancellation only. Test mixed names and Unknown, two disjoint batches with targeted cancellation, a group of adjacent short turns, later corrections, stale retries and restart separately. Verify no partial writes or duplicates. Measure click to next usable control separately from inference time.

Use `scripts/cargo test -p jesinia-desktop --bin jesinia-desktop <filter>` with relevant filters. Check the test count. Test names can change, so list them when a filter misses.

| Filter | Coverage |
|---|---|
| `loop_checks` | Simulated end-to-end recognition across recordings |
| `speaker_review_checks` | First person, repeated passes, filters, drafts, layouts and selection |
| `speaker_queue_checks` | Admission, playback, 50 choices, batches, retries, relaunch and deferred comparison |
| `recognition_checks` | Prerequisites, presets, custom settings and model switching |
| `reader_checks` | Reading, position, editors and keyboard reachability |

For a disposable synthetic root under the current checkout's ignored review directory, capture aggregate evidence before and after the action.

```sh
python3 .agents/skills/jesinia-ui-review/scripts/speaker-results.py .local/ui-review/TRIAL/library --require-idle
```

This read-only query prints anonymous recording numbers in creation order, stored rows across versions, current example totals, historical jobs and the last two saved passes. Idle means no queued or claimed decisions. Check failures, cancellations, current assignments and actual target identities separately. Undo can retire evidence without deleting the historical job. One joined example can teach several confirmed turns. The helper cannot prove who spoke, that the caller stayed unknown, or that a button was usable.
