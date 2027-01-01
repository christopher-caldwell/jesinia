//! The recording header: one actions menu sits immediately after Export,
//! opening it moves neither playback nor the reader, and a waiting Preview
//! still guards Restore.
use super::availability_checks::{hover_explains, shown};
use super::transcript_review_checks::{bounds, click, close_actions, open_actions, press};
use super::*;
use gpui::{Bounds, Entity, Pixels, px, size};

const ACTIONS: [&str; 8] = [
    "show-recording-folder",
    "copy-recording-path",
    "restore-original",
    "recording-audio-actions",
    "refresh-transcript-options",
    "review-restore-edits",
    "review-retained-edits",
    "delete-recording",
];

/// Everything that must stay where it is.
fn fixed(visual: &mut VisualTestContext) -> Vec<Bounds<Pixels>> {
    [
        "recording-title",
        "rename-recording",
        "export-transcript",
        "recording-actions",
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

/// Wide and narrow, tall and short. Leaves the menu closed.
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
        close_actions(visual);
        let closed = fixed(visual);
        assert_eq!(on_screen(visual), Vec::<&str>::new(), "{case}");

        // The one trigger sits immediately after Export on the title row.
        let export = bounds(visual, "export-transcript");
        let trigger = bounds(visual, "recording-actions");
        assert!(trigger.left() >= export.right(), "{case} {trigger:?}");
        assert!(
            trigger.left() - export.right() <= px(16.),
            "{case} {trigger:?} {export:?}"
        );
        assert!(
            trigger.top() < export.bottom() && trigger.bottom() > export.top(),
            "{case} {trigger:?} {export:?}"
        );

        let title = bounds(visual, "recording-title");
        visual.simulate_mouse_move(title.center(), None, gpui::Modifiers::none());
        visual
            .executor()
            .advance_clock(std::time::Duration::from_secs(1));
        visual.run_until_parked();
        click(visual, "recording-actions");
        assert_eq!(fixed(visual), closed, "{case} open");
        assert!(
            visual.debug_bounds("text-tooltip").is_none(),
            "{case} title tooltip remained visible under Actions"
        );
        let menu = bounds(visual, "recording-actions-menu");
        assert!(
            menu.left() >= px(0.) && menu.right() <= px(width),
            "{case} menu horizontally {menu:?}"
        );
        assert!(
            menu.top() >= px(0.) && menu.bottom() <= px(height),
            "{case} menu vertically {menu:?}"
        );
        assert!(
            menu.top() >= trigger.bottom() && menu.top() <= trigger.bottom() + px(8.),
            "{case} menu is not below its trigger: {menu:?} {trigger:?}"
        );
        let listed = on_screen(visual);
        for required in [
            "show-recording-folder",
            "copy-recording-path",
            "recording-audio-actions",
            "refresh-transcript-options",
            "delete-recording",
        ] {
            assert!(
                listed.contains(&required),
                "{case} missing {required}: {listed:?}"
            );
        }
        for action in listed {
            let rect = bounds(visual, action);
            assert!(
                rect.left() >= menu.left()
                    && rect.right() <= menu.right()
                    && rect.top() >= menu.top()
                    && rect.bottom() <= menu.bottom(),
                "{case} {action} is outside the menu: {rect:?} in {menu:?}"
            );
        }
        let aligned = [
            "show-recording-folder",
            "copy-recording-path",
            "restore-original",
            "recording-audio-actions",
            "refresh-transcript-options",
            "review-restore-edits",
            "review-retained-edits",
            "delete-recording",
        ]
        .into_iter()
        .filter(|action| shown(visual, action))
        .map(|action| (action, bounds(visual, action).left()))
        .collect::<Vec<_>>();
        if let Some((first, leading)) = aligned.first().copied() {
            for (action, actual) in aligned.iter().copied().skip(1) {
                assert_eq!(
                    actual, leading,
                    "{case} {action} is not aligned with {first}"
                );
            }
        }

        // Escape closes the menu and returns focus to the trigger, so the
        // keyboard reopens it.
        press(visual, "escape");
        assert!(!shown(visual, "recording-actions-menu"), "{case}");
        assert!(on_screen(visual).is_empty(), "{case}");
        assert_eq!(fixed(visual), closed, "{case} closed");
        press(visual, "enter");
        assert!(shown(visual, "recording-actions-menu"), "{case}");
        assert_eq!(fixed(visual), closed, "{case} keyboard open");
        // Clicking outside also dismisses it.
        let title = bounds(visual, "recording-title");
        visual.simulate_click(title.center(), gpui::Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!shown(visual, "recording-actions-menu"), "{case} outside");
        click(visual, "recording-actions");
        assert_eq!(fixed(visual), closed, "{case} reopened");
        close_actions(visual);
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
    close_actions(visual);
}

/// The play/pause icon is a separate control, not part of the scrubber.
pub(super) fn play_button_is_outside_the_scrubber(visual: &mut VisualTestContext) {
    let play = bounds(visual, "play-conversation");
    let scrubber = bounds(visual, "conversation-scrubber");
    assert!(
        play.right() <= scrubber.left(),
        "play {play:?} overlaps scrubber {scrubber:?}"
    );
    assert!(
        play.top() < scrubber.bottom() && play.bottom() > scrubber.top(),
        "play {play:?} is not on the playback row with {scrubber:?}"
    );
}
