//! Shared status/tooltip presentation through synthetic GPUI visuals.
use super::transcript_review_checks::{click, context};
use super::*;
use crate::ui::text_tooltip;
// Named imports only: a `gpui::*` glob would shadow `#[test]` with `gpui::test`.
use gpui::{
    Context, Entity, IntoElement, Modifiers, Render, TestAppContext, VisualTestContext, Window,
    div, point, prelude::*, px, size,
};
use std::time::Duration;

struct TooltipHarness(&'static str);

impl Render for TooltipHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("tooltip-hit")
            .debug_selector(|| "tooltip-hit".into())
            .size_full()
            .tooltip(text_tooltip(self.0))
    }
}

struct BlockerHarness;

impl Render for BlockerHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("blocker-parent")
            .size_full()
            .flex()
            .items_end()
            .justify_end()
            .p_2()
            .child(crate::availability::gated(
                "blocked-tooltip",
                crate::ui::button("blocked-tooltip", "Record"),
                Some(crate::availability::Blocker::MissingRecordingFolder),
            ))
    }
}

fn assert_tooltip_geometry(
    visual: &mut VisualTestContext,
    selector: &'static str,
    viewport: gpui::Size<gpui::Pixels>,
) {
    let tooltip = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} tooltip should appear"));
    let limit = (viewport.width - px(8.)).min(px(crate::ui::TOOLTIP_WIDTH));
    assert!(
        tooltip.size.width <= limit + px(1.),
        "{selector}: {tooltip:?} exceeded {limit:?} in {viewport:?}"
    );
    assert!(
        tooltip.left() >= px(0.)
            && tooltip.top() >= px(0.)
            && tooltip.right() <= viewport.width + px(1.)
            && tooltip.bottom() <= viewport.height + px(1.),
        "{selector}: tooltip {tooltip:?} escaped viewport {viewport:?}"
    );
    assert!(
        tooltip.size.height > px(36.),
        "{selector}: long text should wrap onto more than one line: {tooltip:?}"
    );
}

#[test]
fn long_shared_tooltips_wrap_and_stay_within_the_viewport() {
    let long = "Saves a snapshot of Current in the recording folder. Anyone with folder access can read it. Later actions, deletion or retention can replace or remove it.";
    for (viewport, position) in [
        (size(px(560.), px(420.)), point(px(40.), px(40.))),
        (size(px(560.), px(420.)), point(px(554.), px(414.))),
        (size(px(180.), px(240.)), point(px(176.), px(236.))),
    ] {
        // A shown tooltip keeps its anchor, so each position needs a new window.
        let mut cx = context();
        let (_, visual) = cx.add_window_view(|_, _| TooltipHarness(long));
        visual.simulate_resize(viewport);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        for _ in 0..2 {
            visual.simulate_mouse_move(position, None, Modifiers::none());
            visual.executor().advance_clock(Duration::from_secs(1));
            visual.run_until_parked();
        }
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert_tooltip_geometry(visual, "text-tooltip", viewport);
    }
}

#[test]
fn blocker_tooltips_wrap_and_stay_within_the_viewport() {
    let mut cx = context();
    let (_, visual) = cx.add_window_view(|_, _| BlockerHarness);
    let viewport = size(px(560.), px(420.));
    visual.simulate_resize(viewport);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let target = visual
        .debug_bounds("blocked-tooltip")
        .expect("blocked control");
    for _ in 0..2 {
        visual.simulate_mouse_move(target.center(), None, Modifiers::none());
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
    }
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_tooltip_geometry(visual, "reason:MissingRecordingFolder", viewport);
}

fn launch_status_fixture() -> (
    TestAppContext,
    Entity<Workbench>,
    VisualTestContext,
    tempfile::TempDir,
    crate::lifecycle::desktop_tests::ReleaseOnDrop,
) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    let bridge = helper(root);
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    fixture_library(root, &runtime);
    verified_model_fixture(root);
    let reservation =
        jesinia_infrastructure::priority::select_reservation(Some("local"), None, false, root)
            .unwrap();
    let (_events, launch) = prepare_desktop(
        root.to_path_buf(),
        runtime,
        reservation,
        #[cfg(feature = "performance")]
        None,
        #[cfg(not(feature = "performance"))]
        (),
        bridge.into(),
        None,
        false,
    )
    .unwrap();
    let cx = context();
    let release = crate::lifecycle::desktop_tests::release_on_drop(&cx);
    cx.update(|cx| launch(cx, false));
    let (window, view) = cx.update(|cx| {
        let desktop = cx.global::<Desktop>();
        (desktop.window, desktop.view.clone())
    });
    let visual = VisualTestContext::from_window(window, &cx);
    visual.simulate_resize(size(px(1100.), px(900.)));
    until(&cx, |_| cx.update(|cx| !view.read(cx).busy()));
    (cx, view, visual, fixture, release)
}

fn set_error(
    cx: &TestAppContext,
    view: &Entity<Workbench>,
    visual: &mut VisualTestContext,
    error: Option<&str>,
    status: &str,
    expanded: bool,
) {
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.last_error = error.map(str::to_owned);
            view.status = status.into();
            view.show_status_details = expanded;
            cx.notify();
        });
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn report_failure(
    cx: &TestAppContext,
    view: &Entity<Workbench>,
    visual: &mut VisualTestContext,
    error: &str,
    recovery: &str,
) {
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.report_failure(error.into(), recovery);
            view.show_status_details = false;
            cx.notify();
        });
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

#[test]
fn only_a_failures_own_recovery_is_shown_with_it() {
    let (cx, view, mut visual, _root, _release) = launch_status_fixture();
    let plain = "No shortcut received in 10 seconds. Choose a key directly.";
    let unrelated = "Transcript copied";

    // Earlier success text is neither recovery nor a reason to offer Details.
    set_error(&cx, &view, &mut visual, Some(plain), unrelated, true);
    assert!(visual.debug_bounds("error-text").is_some());
    assert!(visual.debug_bounds("error-details").is_none());
    assert!(visual.debug_bounds("activity-details").is_none());
    assert!(visual.debug_bounds("error-recovery").is_none());

    // A real diagnostic stays available, without the unrelated text.
    let private = "Failed: SQLITE_BUSY: /private/library/meeting.db is locked";
    set_error(&cx, &view, &mut visual, Some(private), unrelated, true);
    assert!(visual.debug_bounds("error-diagnostic").is_some());
    assert!(visual.debug_bounds("error-recovery").is_none());

    let recovery = "Storage inspection failed; no files changed";
    report_failure(&cx, &view, &mut visual, plain, recovery);
    click(&mut visual, "error-details");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("error-recovery").is_some());

    // Replacing the error drops it, even if the first error later returns.
    set_error(&cx, &view, &mut visual, Some(private), recovery, true);
    assert!(visual.debug_bounds("error-recovery").is_none());
    set_error(&cx, &view, &mut visual, Some(plain), recovery, true);
    assert!(visual.debug_bounds("error-recovery").is_none());
    assert!(visual.debug_bounds("error-details").is_none());

    // So does dismissing it.
    report_failure(&cx, &view, &mut visual, plain, recovery);
    click(&mut visual, "dismiss-error");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    set_error(&cx, &view, &mut visual, Some(plain), recovery, true);
    assert!(visual.debug_bounds("error-recovery").is_none());
    assert!(visual.debug_bounds("error-details").is_none());
}

#[test]
fn duplicate_error_details_are_hidden_but_distinct_recovery_stays_private_and_available() {
    let (cx, view, mut visual, _root, _release) = launch_status_fixture();
    let repeated = "Failed: Choose a microphone in Settings → Recording";
    set_error(&cx, &view, &mut visual, Some(repeated), repeated, false);
    assert!(visual.debug_bounds("error-text").is_some());
    assert!(
        visual.debug_bounds("error-details").is_none(),
        "Details would only repeat the banner"
    );
    assert!(
        visual.debug_bounds("activity-details").is_none(),
        "empty status details must not open a blank panel"
    );
    set_error(&cx, &view, &mut visual, Some(repeated), repeated, true);
    assert!(
        visual.debug_bounds("activity-detail-body").is_none(),
        "an already-expanded empty body stays hidden"
    );
    assert!(visual.debug_bounds("error-diagnostic").is_none());
    assert!(visual.debug_bounds("error-recovery").is_none());

    let private = "Failed: SQLITE_BUSY: /private/library/meeting.db is locked";
    let recovery = "Storage inspection failed; no files changed";
    report_failure(&cx, &view, &mut visual, private, recovery);
    assert!(visual.debug_bounds("error-details").is_some());
    assert!(
        visual.debug_bounds("activity-details").is_none(),
        "the banner already offers Details"
    );
    click(&mut visual, "error-details");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        visual.debug_bounds("activity-details").is_some(),
        "the status row offers Hide details"
    );
    assert!(visual.debug_bounds("activity-detail-body").is_some());
    assert!(visual.debug_bounds("error-recovery").is_some());
    assert!(visual.debug_bounds("error-diagnostic").is_some());

    click(&mut visual, "dismiss-error");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("error-text").is_none());
    assert!(visual.debug_bounds("error-details").is_none());

    // Metrics are genuine extra content even when the status text repeats.
    set_error(&cx, &view, &mut visual, None, "Ready", false);
    assert!(visual.debug_bounds("activity-details").is_none());
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.metrics_path = Some(_root.path().join("metrics.json"));
            cx.notify();
        });
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("activity-details").is_some());
    click(&mut visual, "activity-details");
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("activity-detail-body").is_some());

    // The truncated status line stays readable on hover.
    let line = visual
        .debug_bounds("activity-message")
        .expect("status line");
    for _ in 0..2 {
        visual.simulate_mouse_move(line.center(), None, Modifiers::none());
        visual.executor().advance_clock(Duration::from_secs(1));
        visual.run_until_parked();
    }
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("text-tooltip").is_some());
}
