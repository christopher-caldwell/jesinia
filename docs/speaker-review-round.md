# Jesinia post-release review · 31 December 2026

A person reviewing hundreds of transcript segments should be able to listen, name a voice once, find more matches, and repeat without leaving the recording. They can stop at any time. A call within the meeting may introduce a stranger on the same track. Never assign a whole source by assumption.

## Feedback and acceptance

1. Remove the static green local-processing footer. Preserve real activity status.
2. Flatten speaker suggestion settings. Provide one clear enable action with defensible tested defaults and actionable prerequisites. Use plain-language choices explaining how often suggestions appear and the risk of mistakes. Keep numeric tuning optional. Preserve custom settings. Never imply a calibrated probability.
3. Replace speaker diagnostics on transcript rows with short explanations and useful listen/identify actions. Put raw evidence in optional details. Distinguish speech coverage, similarity and identity.
4. Keep the stable header. Use an accessible play/pause icon button outside the scrubber surface.
5. Wrap long tooltips at about 200 logical pixels, keep them onscreen and shorten copy without hiding consequential warnings.
6. One menu immediately after Export replaces the expandable Actions row and More. Retain Finder, copy path, management, reload and red Delete with existing availability, confirmations and keyboard behavior.
7. Use yellow for dictation’s incomplete setup status.
8. Simplify People for many speakers and recordings. Summarize examples and recordings, progressively disclose clips and technical detail. Explore honest per-person readiness, reserving confidence claims for measured evidence.
9. Offer speaker-only rematching from Library using updated verified profiles and existing audio, including the first recording. Preserve original results, corrections, prior decisions, transcript, title and timing. No retranscription or repeated setup. Exclude self-matches and overlapping evidence. Keep guesses separate, reviewable and reversible. Show new suggestions, confirmed and unresolved counts per pass, with clear denominators. Retain compatible examples across meetings. No promises of monotonic improvement.
10. Inline play/replay in segment editing and review plays only the original source interval and stops at its end. Use existing playback safeguards, offsets and leases. No per-segment files or extra scrubbers. Explain unavailable audio or timing.
11. Allow one profile to be designated Me, with simple enrollment and preferred display name. A microphone can pick up others. Consider preference only with evidence it does not increase false owner matches.
12. Segments (default), Reading and Speaker review share Current, corrections and position. Reading groups uninterrupted speech with clickable paragraph times, source tint, source-only fallback, anonymous labels and confirmed names. Speaker review filters pending, uncertain and unknown speech with inline play, confirm, reject, correct and next. Retain search, follow and continuous scrolling.
13. Explicitly naming an individual voice once updates the transcript and teaches from eligible isolated audio. Make this effect clear up front. Disable predictable failures before naming, prevent duplicates, and invalidate linked evidence on undo or reassignment. Never learn from guesses, bulk source labels or previously saved corrections without explicit review.
14. Stage several clips, audition individually and confirm selected examples together. Combine short contiguous verified same-person speech only with reliable timing, same source and no intervening voice or overlap. Report saved, skipped and retryable items locally.
15. Unrelated edits must not invalidate pending examples. Recheck relevant identity, segment, selected audio and speaker evidence at save including concurrent changes. Preserve pending work and offer a targeted retry. The reported conflict cause remains a hypothesis until reproduced.
16. Hide Details when it repeats the banner. Otherwise explain what changed, what was saved and how to recover. Keep diagnostics private.

## Realignment after testing 608cb5b

These criteria supersede conflicting earlier acceptance rules, including saving a new name when the app already knows teaching cannot work. Existing corrections and independent evidence remain protected.

### First priority

- Check eligibility from available facts without inference or a blocking per-row read. Apply the same decision to individual, batch, suggestion and reassignment actions. Disable predictable failures before recording a decision. Give a short, keyboard-accessible tooltip such as “More than one person is speaking here. Choose a clearer section.” Keep listening and text editing available. Evaluate short clips together when a valid group is selected. Never silently apply part of a blocked selection.
- Accept 50 mixed speaker decisions continuously while the first slow job is still busy. Distinguish queued from confirmed. Show one progress summary. Preserve work across navigation and relaunch, cancel safely, deduplicate retries and prevent stale writes after correction, undo or deletion. Recheck eligibility at execution and commit. Offer targeted recovery for unexpected failures. Respect recording and dictation priority. Coalesce requested rematching after the queue settles and leave suggestions for human review.
- Actions → Delete recording → one explicit confirmation. Name the target and consequences. Stop related jobs safely and discard pending previews as part of deletion, including when both exist. Prevent late writes. Protect external originals, shared profiles and unrelated work. Resolve genuine blockers in place without sending people through other screens.

### Interaction and layout

- Align every Actions label at the left edge, including disabled items. Suppress underlying tooltips. Keep Reading quiet. Show time, speaker, text and Edit in collapsed Segments. Expand to play, name, inspect details or edit. Avoid repeated controls on every row.
- In Speaker review, keep the active controls ready for the next decision. Advance immediately without losing position or waiting for processing. Support selected groups and preserve drafts. Follow with keyboard shortcuts and range selection.
- At wide widths use two toolbar rows. Pair modes and counts with Re-identify, then primary filters with source choice. Keep secondary filters accessible. Audit horizontal space across the desktop. Avoid stacked short lines beside large empty areas, nested cards and clipped actions.
- Verify actual synthetic screens at 560 × 420, 700, 850 and wide widths with the UI review skill. Measure row count, reachability, clicks and waits. Review the images independently. Exercise hundreds of segments, slow processing, relaunch, stale decisions, two recordings and deletion during pending and active work. Keep main on hold through acceptance.

## Delivery sequence

First parallel submissions cover Reading reconciliation, header and menu, teaching freshness, and status/tooltip/error presentation. Next integrate bounded playback, speaker explanations, reversible teaching, recognition policy and profile improvements. Then connect staged review, rematching and progress to the shared reader. Each worker starts a new branch from the reviewed integration head. Only the coordinator merges after reviewing diffs and evidence.

Use disposable fixtures for short, mixed and overlapping voices, a stranger mid-call, two sources with offsets, a second recording, concurrent edits and retries. Exercise the full loop twice, including undo, refresh and reopen. Check narrow and wide windows, keyboard navigation and long transcripts. Run focused tests and workspace Clippy. Report actual model, native audio, interactive and human verification separately. Never use personal recordings for worker tests.
