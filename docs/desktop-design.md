# Parakeet desktop design system

This is the target for the native GPUI redesign. [UI workflows](ui-ux.md) defines the behavior to preserve. Record actual results separately in verification.md.

## What the first glance should tell you

Each page has one title and an obvious task. Place the current state beside the object it describes, and the next action beside that state. Keep ordinary tasks visible. Reveal technical evidence, exceptional options and long editors on demand. Keep consequences visible before permission, deletion or sending. Use the existing dark palette, system font and GPUI Base controls.

## Layout rules

All dimensions are logical points. Use the space inside the current pane after navigation and gutters. Center constrained columns. Keep one shared leading edge for the title, section labels and groups. Within a group align labels left and controls right. Use vertical scrolling so content remains reachable at 560 × 420.

| Surface | Width and structure |
| --- | --- |
| Settings | 720 maximum. One shallow surface per related group, hairlines between rows. No nested panels. |
| Record | 760 maximum. Start or Stop in the header, source summary, live activity when recording, then five recent rows. |
| Dictation | 760 maximum. Day headers, flat entries with destination, time, outcome and Copy, then readable text. Keep failed or uncertain delivery visible. |
| Processing | Fill the pane. Align title, progress, state and recovery actions. Keep the shared meeting recovery view usable in the narrower Library pane. |
| Speakers | Compact person list and flexible detail. Stack or switch to detail with a return action when space runs out. Preserve selection and separate predictions from verified examples. |
| Library | Keep existing list, reader breakpoints and navigation. Toolbars use the pane. Constrain transcript and notes prose to about 680, allowing separate time and speaker columns. Editors and playback remain reachable. |

Use 20 outer inset, 12 in compact windows. Use 4 between label and detail, 8 between controls, 12 between related blocks, 16 group inset and 24 between sections. Use radius 8 for groups and 6 for controls. Reserve filled panels for related settings, focused editing or exceptional states. Separate ordinary records with spacing or a hairline.

Use 23 semibold page titles, 16 semibold sections, 13 medium labels, 14 body with about 20 line height, 12 supporting text and 11 metadata. Use primary foreground for values and outcomes. Muted text is for context. Use accent for selection and the main action. Pair semantic color with an icon or shape and explicit words. Keep focus, hover, selected and disabled states distinct.

## Shared components

Extend ui.rs and existing helpers. Keep layout decisions in the desktop crate and callbacks in feature views. Use typed variants for recurring differences. Extract only repeated patterns, with no new framework or duplicate business state.

* A page frame chooses width by task. A header pairs title and action, wrapping the action under the title when needed.
* A settings group has a heading and optional short context. A row takes label, optional explanation and control. Target minimum heights of 44 or 56 with help. Allow growth. Use 28–32 high controls, intrinsic buttons and a common 220 wide picker column. Reserve full width for long content such as prompts and paths.
* Below 520 usable group width, stack label above control, left aligned. Stack earlier if content requires it. Wrap action clusters. Long values must remain inspectable. Keep tab order aligned with reading order.
* A list row aligns title, metadata, state and actions. Support a second line and expandable detail. Show a single useful sentence and relevant action for an empty list. Distinguish loading, filtered emptiness and failure.
* Share status and inline error presentation. Show what failed, what remains safe and an actionable recovery when known. Keep diagnostic details available. Never rely on a footer, transient toast, tiny caption or color alone.

## Implementation order and checks

1. Start at main.rs and ui.rs. Introduce width and row rules with Privacy & AI as the first consumer in meeting_assistance.rs and main.rs. Test width decisions at boundaries. Inspect the actual panel before spreading it.
2. Migrate Recording and Dictation settings. Exercise shortcut wrapping and distinguish saved bindings from an active listener. Then migrate Local models and Storage. Check progress, selected roles, long paths, removal confirmation and cancellation.
3. Apply the header and list patterns to Record and Dictation history. Check empty and populated lists, search, copy and failed delivery. Then migrate Processing and its shared recovery view. Confirm interrupted work still has appropriate actions.
4. Adapt Speakers. Verify selection, returning to the list, example management and narrow controls. Then refine Library and notes. Check filter retention through resize, search, multiline correction, cancel, playback controls and readable document flow.
5. Review all surfaces together. Compare rendered views at minimum and wide sizes with both sidebar states, and resize through 700 and 850 widths. Check keyboard focus, long names, busy and error feedback. Fix clipping, orphaned actions and inconsistent alignments. Use synthetic disposable data and keep screenshots private. Record what was actually observed and any gaps.

## Privacy & AI reference

The saved summary answers where corrected transcripts can go right now. When off, say that no meeting transcripts are sent. Keep a different pending choice visibly marked as unsaved. Example during an edit with sharing already enabled

    Meeting titles & notes                   Sharing on
    Saved destination                  Claude Code · CLI default
    ────────────────────────────────────────────────────────────
    Provider                                      [ Codex    ▾ ]
    Model                                         [ Default  ▾ ]
    Connection for Codex                  Untested   [ Test ]
    Testing sends sample text only.
    ────────────────────────────────────────────────────────────
    Unsaved changes                  [ Allow sharing & save ]

Keep revocation reachable when enabled. Keep automatic actions associated with the saved destination. Provide one model picker with CLI default, discovered options and Custom. Reveal the input only for Custom, retaining saved aliases. Test status belongs to the exact edited provider and model. Show Ready only after success. Show failure adjacent to Test with a retry and readable reason. Changing a choice or testing never grants consent. Preserve explicit save, revocation and per-app writing authorization. List configured apps as rows with Add app in the header.
