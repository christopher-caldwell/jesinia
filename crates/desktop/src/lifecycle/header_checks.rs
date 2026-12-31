//! The recording header: opening Actions moves neither playback nor the reader,
//! and a waiting Preview still guards Restore.
use super::availability_checks::{hover_explains, shown};
use super::transcript_review_checks::{bounds, click, open_actions, press};
use super::*;
use gpui::{Bounds, Entity, Pixels, px, size};

const ACTIONS: [&str; 7] = [
    "show-recording-folder",
    "copy-recording-path",
    "restore-original",
    "recording-audio-actions",
    "refresh-transcript-options",
    "review-restore-edits",
    "review-retained-edits",
];

/// Everything that must stay where it is.
fn fixed(visual: &mut VisualTestContext) -> Vec<Bounds<Pixels>> {
    [
        "recording-actions",
        "recording-actions-row",
        "play-conversation",
        "current-transcript-tab",
    ]
    .into_iter()
    .map(|selector| bounds(visual, selector))
    .collect()
}

fn on_screen(visual: &mut VisualTestContext) -> Vec<&'static str> {
    ACTIONS
        .into_iter()
        .filter(|action| shown(visual, action))
        .collect()
}

/// Wide and narrow, tall and short. Leaves the actions closed.
pub(super) fn actions_hold_still(visual: &mut VisualTestContext) {
    for (width, height) in [
        (1600., 900.),
        (1240., 900.),
        (850., 900.),
        (560., 900.),
        (1240., 420.),
        (560., 420.),
    ] {
        let case = format!("{width}x{height}");
        visual.simulate_resize(size(px(width), px(height)));
        if !on_screen(visual).is_empty() || shown(visual, "more-actions") {
            click(visual, "recording-actions");
        }
        let closed = fixed(visual);
        assert_eq!(on_screen(visual), Vec::<&str>::new(), "{case}");

        click(visual, "recording-actions");
        assert_eq!(fixed(visual), closed, "{case} open");
        let row = bounds(visual, "recording-actions-row");
        let inline = on_screen(visual);
        assert!(inline.contains(&"recording-audio-actions") || shown(visual, "more-actions"));
        let mut right = bounds(visual, "recording-actions").right();
        for action in inline
            .iter()
            .chain(shown(visual, "more-actions").then_some(&"more-actions"))
        {
            let rect = bounds(visual, action);
            // One horizontal line, in order, inside the reader.
            assert!(rect.left() >= right, "{case} {action} overlaps");
            assert!(rect.right() <= row.right(), "{case} {action} spills");
            assert!(rect.top() >= row.top() && rect.bottom() <= row.bottom() + px(1.));
            right = rect.right();
        }

        let mut all = inline;
        if shown(visual, "more-actions") {
            click(visual, "more-actions");
            assert_eq!(fixed(visual), closed, "{case} more");
            let list = bounds(visual, "more-actions-list");
            assert!(list.left() >= px(0.) && list.right() <= px(width), "{case}");
            assert!(list.bottom() <= px(height), "{case} {list:?}");
            all = on_screen(visual);
            // Escape closes the list first, then the actions.
            press(visual, "escape");
            assert!(!shown(visual, "more-actions-list"), "{case}");
            assert!(shown(visual, "more-actions"), "{case}");
        }
        // Whatever fits or not, the same actions are reachable.
        assert!(all.contains(&"show-recording-folder"));
        assert!(all.contains(&"copy-recording-path"));
        assert!(all.contains(&"recording-audio-actions"), "{case} {all:?}");
        assert!(
            all.contains(&"refresh-transcript-options"),
            "{case} {all:?}"
        );

        press(visual, "escape");
        assert!(on_screen(visual).is_empty(), "{case}");
        assert!(!shown(visual, "more-actions"), "{case}");
        // Focus returned to the toggle, so the keyboard reopens it.
        press(visual, "enter");
        assert!(shown(visual, "recording-actions-row"));
        assert!(
            !on_screen(visual).is_empty() || shown(visual, "more-actions"),
            "{case}"
        );
        click(visual, "recording-actions");
        assert_eq!(fixed(visual), closed, "{case} closed again");
    }
}

/// With a Preview waiting, Restore is shown disabled with its reason.
pub(super) fn restore_waits_for_preview(
    cx: &TestAppContext,
    view: &Entity<Workbench>,
    visual: &mut VisualTestContext,
) {
    visual.simulate_resize(size(px(1240.), px(900.)));
    open_actions(visual, "restore-original");
    hover_explains(visual, "restore-original", "reason:PreviewWaiting");
    click(visual, "restore-original");
    cx.run_until_parked();
    assert!(cx.update(|cx| view.read(cx).confirm_action.is_none()));
    click(visual, "recording-actions");
}
