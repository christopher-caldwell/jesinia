---
name: jesinia-ui-review
description: Review Jesinia desktop UX changes in the signed Mac app with synthetic fixtures. Use for native interaction, speaker identification, repeated review, transcript readability, queue behavior, accessibility and responsive layout acceptance.
---

# Jesinia UI review

Use this skill for every change to desktop layout, spacing, cards, controls, menus, overlays, labels, status text, icons, colors, wrapping, focus or visual states. A passing unit test, debug selector assertion or layout calculation is not rendered-screen evidence. Look at the rendered pixels at more than one width before finishing.

## Start with the user journey

Turn the request into a sequence of visible actions, expected outcomes and state that must survive. Reproduce the original friction before changing it when possible. For an inspection-only request, report findings without editing. During implementation, repair mismatches and repeat the affected journey before handoff.

- For naming, recognition, transcript playback or queue changes, follow the relevant paths in [speaker iteration](references/speaker-loop.md). Include a second pass. The first pass alone misses most iteration problems.
- For fixture setup, native windows, safe aggregate checks and a short receipt, use [running a review](references/native-review.md).
- For worker integration or misleading test results use [Jesinia development](../jesinia-development/SKILL.md).

## 1. Protect private data

- Use only a disposable library with synthetic data. The output of `scripts/prepare-ui-fixture.py` is a text import artifact, without audio or a database. Never launch or capture the personal library, the original MacParakeet folders, private recordings, transcripts, names, microphone names or enrollment clips for a UI review.
- Keep screenshots and review receipts under ignored `.local/ui-review/<change>/` with restrictive permissions. Never stage, commit, attach or paste screenshots or receipts into issues, chats or upstream services.
- Before each capture, confirm the foreground window is the disposable Jesinia window and no unrelated notification, personal path, tab or app is visible. Capture the Jesinia window itself rather than the whole desktop when possible.
- Clean up disposable data if it is no longer needed; leave the selected library untouched.

## 2. Capture actual rendered screens

1. Build or reuse the desktop app as appropriate for the change, then launch it with `scripts/run-desktop <disposable-data-root>` (or the explicit disposable app bundle) so the real GPUI/AppKit window is rendered.
2. Open the affected workflow and nearby screens that show the same data or shared component. Use synthetic fixtures for long, empty and populated cases.
3. Capture a screenshot of the actual window at representative sizes. At minimum cover:
   - **Narrow:** target 560 × 420 points. Record the actual native bounds. If AppKit clamps the height (452 points was observed), inspect that minimum and supplement it with the requested GPUI size.
   - **Wide:** a wide window such as 1200 × 900 or the widest supported size for that surface.
   - **Intermediate:** 700 and 850 widths when the change affects responsive wrapping, sidebar breakpoints, lists or the Library reader.
   - **Sidebar:** expanded and collapsed when navigation width changes the layout.
4. Capture the representative states for each affected surface: default/populated, empty, busy or loading, failed or disabled with its explanation, long text or names, and any confirmation, menu, tooltip or overlay the change touches. Capture focus/selection states when keyboard or editing behavior changed.
5. For a focused paint or contrast claim, a headless GPUI `capture_screenshot` pixel test may supplement the images, but it does not replace inspecting the affected screen at narrow and wide widths. Open and look at the saved PNGs or the real rendered window; do not infer appearance from source or DOM selectors.

## 3. Check what the screen actually shows

Run the primary path with visible controls. Count clicks, waits, complete rows and actions reachable before scrolling. Inspect after a choice settles, after reopening and after a second iteration. Check whether the next action stays under the pointer or keyboard focus. A worker report, selector or database result alone cannot establish ease of use.

For compact controls inspect both sidebar states. Open the menu near window edges, hover underlying content, then try Escape and outside dismissal with an unsaved draft. Confirm the overlay paints above transcript text and dismisses before the editor. Try long lists with accessibility active, including recycling and scrolling while focus moves. For destructive actions use only recoverable synthetic copies. Check duplicate titles, cancellation, one confirmation, pending previews, queued work, unrelated survivors and relaunch.

- **Wasted horizontal space:** on a wide card, short lines should use the available width. Do not leave four short 30–40%-width lines stacked vertically in one narrow column while most of the card is blank; use an aligned label/value layout, a balanced grid or a sensible two-column grouping. Check for similarly underused space beside controls, short cards stretched across a wide pane, and long captions forced into a narrow column.
- **Readable grouping:** each object's state and next action belong together; one shared leading edge; related controls aligned; clear section headings and spacing. At 560 width, text wraps without clipping, controls stay reachable, buttons do not orphan, and scrolling reaches content without hiding the primary action. Labels do not overlap values or controls.
- **Plain language:** task-oriented headings, recognizable names, short outcomes in plain words. Explain what happened, what is active or saved, and the next safe action. Keep bundle IDs, serialized states, hashes, run IDs, internal paths and raw errors in optional technical details unless a decision needs a specific value. Preserve consent, privacy, deletion and uncertainty warnings.
- **States and accessibility:** disabled controls have an adjacent or discoverable reason; busy, empty, failed and recovered states are distinguishable without relying on color alone; focus is visible; keyboard order matches reading order.
- **Consistency:** compare with the design rules in `docs/desktop-design.md` and the workflows in `docs/ui-ux.md`; check nearby shared surfaces for the same problem.

When implementing a fix, correct the source, rebuild or relaunch the disposable app, and recapture the affected narrow and wide states. Do not record a fixed issue as verified from the old screenshot.

## 4. Record results

For each change, write a short receipt under `.local/ui-review/<change>/review.md` that records:

- the synthetic fixture/data root and build or revision observed;
- each saved screenshot filename or direct window observation, actual window size, sidebar state and screen/state;
- what you actually saw in each image, including any defect found and the fix or remaining gap;
- checks that were not exercised (for example VoiceOver, real keyboard delivery, very long private transcripts, or a platform limitation).

Add the concise observed result and any remaining gap to the change summary or `docs/verification.md` when the project workflow asks for a verification record. Distinguish rendered screenshot inspection from automated layout tests and simulated states. If a required width or state was not captured, say so rather than implying it was reviewed.

## Before finishing

- [ ] Actual rendered screenshots were inspected at the actual native minimum and wide widths for every affected surface.
- [ ] Sidebar and responsive states were checked where they change the layout.
- [ ] Populated, empty, busy and failed/disabled states the change affects were checked.
- [ ] Short lines on wide cards use space deliberately; no four short 30–40%-width lines are stacked in a mostly empty wide card.
- [ ] Grouping, wrapping, focus and plain-language wording were checked; no internal identifiers leaked into ordinary text.
- [ ] Results and remaining gaps were recorded privately in `.local/ui-review/<change>/review.md` and summarized without private data.
- [ ] No private screenshots, transcripts, names, audio or personal paths were added to Git or shared externally.
