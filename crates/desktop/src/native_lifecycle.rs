//! AppKit requests that arrive before GPUI's irreversible shutdown callback.
use super::{
    activity::Activity,
    availability::Blocker,
    lifecycle::{AppEvent, Control},
};
use anyhow::{Context as _, Result, ensure};
use gpui::Window;
use objc2::{
    AnyThread, MainThreadMarker, MainThreadOnly, define_class,
    ffi::{class_addMethod, class_replaceMethod},
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, Imp, Sel},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationTerminateReply, NSCellImagePosition, NSImage, NSMenu, NSMenuItem,
    NSStatusBar, NSStatusBarButton, NSStatusItem, NSVariableStatusItemLength, NSView, NSWindow,
};
use objc2_foundation::{NSData, NSObject, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::cell::{Cell, RefCell};
use tokio::sync::mpsc;

const STATUS_ROW_HELP: &str = "Status only. It isn’t a command.";

thread_local! {
    static EVENTS: RefCell<Option<mpsc::UnboundedSender<AppEvent>>> = const { RefCell::new(None) };
    static TERMINATION_APPROVED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn install(events: mpsc::UnboundedSender<AppEvent>) -> Result<()> {
    let class =
        AnyClass::get(c"GPUIApplicationDelegate").context("GPUI macOS delegate is missing")?;
    let terminate = sel!(applicationShouldTerminate:);
    let reopen = sel!(applicationShouldHandleReopen:hasVisibleWindows:);
    ensure!(
        class.instance_method(terminate).is_none() && class.instance_method(reopen).is_some(),
        "Unexpected GPUI macOS lifecycle hooks"
    );
    // GPUI 0.3.9 creates this delegate when run() starts. Install before AppKit
    // caches its optional delegate selectors. Leave GPUI's WillTerminate intact.
    let class = std::ptr::from_ref(class).cast_mut();
    unsafe {
        let terminate_imp: Imp = std::mem::transmute(should_terminate as TerminateMethod);
        ensure!(
            class_addMethod(class, terminate, terminate_imp, c"Q@:@".as_ptr()).as_bool(),
            "Couldn’t install the macOS Quit handler"
        );
        // The stock callback skips reopen whenever any window is visible. A
        // dictation popup can be visible while the main window is ordered out.
        let reopen_imp: Imp = std::mem::transmute(should_reopen as ReopenMethod);
        let encoding = if cfg!(target_arch = "aarch64") {
            c"B@:@B"
        } else {
            c"c@:@c"
        };
        class_replaceMethod(class, reopen, reopen_imp, encoding.as_ptr());
    }
    EVENTS.with(|slot| slot.replace(Some(events)));
    Ok(())
}

type TerminateMethod = extern "C-unwind" fn(
    *const AnyObject,
    Sel,
    *const NSApplication,
) -> NSApplicationTerminateReply;
type ReopenMethod = extern "C-unwind" fn(*const AnyObject, Sel, *const NSApplication, Bool) -> Bool;

extern "C-unwind" fn should_terminate(
    _: *const AnyObject,
    _: Sel,
    _: *const NSApplication,
) -> NSApplicationTerminateReply {
    if TERMINATION_APPROVED.with(|approved| approved.replace(false)) {
        NSApplicationTerminateReply::TerminateNow
    } else {
        send(AppEvent::Control(Control::Quit));
        NSApplicationTerminateReply::TerminateCancel
    }
}

extern "C-unwind" fn should_reopen(
    _: *const AnyObject,
    _: Sel,
    _: *const NSApplication,
    _: Bool,
) -> Bool {
    send(AppEvent::Control(Control::Show));
    Bool::NO
}

fn send(event: AppEvent) {
    EVENTS.with_borrow(|sender| {
        if let Some(sender) = sender {
            let _ = sender.send(event);
        }
    });
}

pub(super) fn approve_termination() {
    TERMINATION_APPROVED.set(true);
}

pub(super) fn native_window(window: &Window) -> Option<Retained<NSWindow>> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // GPUI owns this NSView for the lifetime of the borrowed window.
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.window()
}

/// Whether a command is shown and, when shown, what blocks it.
fn command_state(activity: Activity, command: Control) -> (bool, Option<Blocker>) {
    match command {
        Control::Show => (true, None),
        Control::EnableDictation => (!activity.has_listener, activity.enable_dictation),
        Control::DisableDictation => (activity.has_listener, activity.disable_dictation),
        Control::StartMeeting => (!activity.meeting.active(), activity.start_meeting),
        Control::StopMeeting => (activity.meeting.active(), activity.stop_meeting),
        Control::Quit => (true, activity.quit),
    }
}

/// AppKit shows a menu item's tooltip while the item is disabled and offers it
/// to accessibility clients as help.
fn apply_command_state(row: &NSMenuItem, (visible, blocker): (bool, Option<Blocker>)) {
    row.setHidden(!visible);
    row.setEnabled(blocker.is_none());
    let explanation = blocker.map(|blocker| NSString::from_str(&blocker.explanation()));
    row.setToolTip(explanation.as_deref());
}

const COMMANDS: [(Control, &str); 6] = [
    (Control::Show, "Show Jesinia"),
    (Control::EnableDictation, "Enable dictation"),
    (Control::DisableDictation, "Disable dictation"),
    (Control::StartMeeting, "Start meeting recording"),
    (Control::StopMeeting, "Stop & save meeting"),
    (Control::Quit, "Quit Jesinia"),
];

define_class!(
    // NSObject imposes no additional subclass requirements. This target is
    // retained by StatusItem because NSMenuItem holds its target weakly.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct StatusTarget;

    impl StatusTarget {
        #[unsafe(method(jesiniaStatusCommand:))]
        fn command(&self, sender: &NSMenuItem) {
            dispatch_status_command(sender.tag());
        }
    }
);

fn dispatch_status_command(tag: isize) {
    if let Ok(index) = usize::try_from(tag)
        && let Some(&(control, _)) = COMMANDS.get(index)
    {
        send(AppEvent::Control(control));
    }
}

#[cfg(test)]
pub(super) fn simulate_status_command(events: &mpsc::UnboundedSender<AppEvent>, control: Control) {
    let tag = COMMANDS
        .iter()
        .position(|&(command, _)| command == control)
        .unwrap();
    EVENTS.with(|slot| {
        let previous = slot.replace(Some(events.clone()));
        dispatch_status_command(tag as isize);
        slot.replace(previous);
    });
}

pub(super) struct StatusItem {
    item: Retained<NSStatusItem>,
    button: Retained<NSStatusBarButton>,
    _target: Retained<StatusTarget>,
    meeting: Retained<NSMenuItem>,
    dictation: Retained<NSMenuItem>,
    attention: Retained<NSMenuItem>,
    commands: [Retained<NSMenuItem>; COMMANDS.len()],
    previous: Cell<Option<Activity>>,
}

impl StatusItem {
    pub(super) fn new() -> Self {
        let mtm =
            MainThreadMarker::new().expect("status item must be created on the AppKit thread");
        // NSObject's initializer is valid for this subclass, which has no ivars.
        let target: Retained<StatusTarget> = unsafe { msg_send![StatusTarget::alloc(mtm), init] };
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let button = item
            .button(mtm)
            .expect("new status item has a status bar button");
        let data = NSData::with_bytes(include_bytes!("../../../assets/JesiniaTemplate.svg"));
        if let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) {
            image.setTemplate(true);
            image.setAccessibilityDescription(Some(&NSString::from_str("Jesinia")));
            button.setImage(Some(&image));
            button.setImagePosition(NSCellImagePosition::ImageLeft);
        }
        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let meeting = NSMenuItem::new(mtm);
        let dictation = NSMenuItem::new(mtm);
        let attention = NSMenuItem::new(mtm);
        attention.setTitle(&NSString::from_str(
            "Needs attention · Open Jesinia for details",
        ));
        for row in [&meeting, &dictation, &attention] {
            row.setEnabled(false);
            row.setToolTip(Some(&NSString::from_str(STATUS_ROW_HELP)));
            menu.addItem(row);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let commands = std::array::from_fn(|index| {
            let row = NSMenuItem::new(mtm);
            row.setTitle(&NSString::from_str(COMMANDS[index].1));
            row.setTag(index as isize);
            // The selector is implemented by this target and only accepts NSMenuItem.
            unsafe {
                row.setTarget(Some(&target));
                row.setAction(Some(sel!(jesiniaStatusCommand:)));
            }
            menu.addItem(&row);
            row
        });
        item.setMenu(Some(&menu));
        Self {
            item,
            button,
            _target: target,
            meeting,
            dictation,
            attention,
            commands,
            previous: Cell::new(None),
        }
    }

    pub(super) fn refresh(&self, activity: Activity) {
        if self.previous.replace(Some(activity)) == Some(activity) {
            return;
        }
        let title = if activity.needs_attention() && activity.status_title() != "Attention" {
            format!("{} · !", activity.status_title())
        } else {
            activity.status_title().to_owned()
        };
        let label = if title.is_empty() && self.button.image().is_none() {
            "Jesinia"
        } else {
            &title
        };
        self.button.setTitle(&NSString::from_str(label));
        self.button.setToolTip(Some(&NSString::from_str(&format!(
            "Jesinia. {}. {}.",
            activity.meeting.label(),
            activity.dictation_label()
        ))));
        self.meeting
            .setTitle(&NSString::from_str(activity.meeting.label()));
        self.dictation
            .setTitle(&NSString::from_str(activity.dictation_label()));
        self.attention.setHidden(!activity.needs_attention());
        for (&(command, _), row) in COMMANDS.iter().zip(&self.commands) {
            apply_command_state(row, command_state(activity, command));
        }
    }
}

impl Drop for StatusItem {
    fn drop(&mut self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_menu_rows_take_visibility_and_blocker_from_activity() {
        use crate::activity::{DictationStatus, MeetingStatus};

        let idle = Activity {
            dictation_needs_setup: false,
            meeting: MeetingStatus::Idle,
            dictation: DictationStatus::Off,
            has_listener: false,
            failed: false,
            capture_attention: false,
            recovery_attention: false,
            enable_dictation: Some(Blocker::NoShortcut),
            disable_dictation: Some(Blocker::DictationOff),
            start_meeting: Some(Blocker::NoMicrophoneFound),
            stop_meeting: Some(Blocker::NoActiveMeeting),
            quit: None,
        };
        let states = |activity| COMMANDS.map(|(command, _)| command_state(activity, command));
        assert_eq!(
            states(idle),
            [
                (true, None),
                (true, Some(Blocker::NoShortcut)),
                (false, Some(Blocker::DictationOff)),
                (true, Some(Blocker::NoMicrophoneFound)),
                (false, Some(Blocker::NoActiveMeeting)),
                (true, None),
            ]
        );
        let saving = Activity {
            meeting: MeetingStatus::Saving,
            has_listener: true,
            disable_dictation: None,
            stop_meeting: Some(Blocker::SavingMeeting),
            quit: Some(Blocker::InstallingUpdate),
            ..idle
        };
        assert_eq!(
            states(saving),
            [
                (true, None),
                (false, Some(Blocker::NoShortcut)),
                (true, None),
                (false, Some(Blocker::NoMicrophoneFound)),
                (true, Some(Blocker::SavingMeeting)),
                (true, Some(Blocker::InstallingUpdate)),
            ]
        );
    }

    #[test]
    fn status_menu_target_registers_the_action_and_routes_every_command() {
        use objc2::ClassType;

        assert!(
            StatusTarget::class()
                .instance_method(sel!(jesiniaStatusCommand:))
                .is_some()
        );
        let (sender, mut events) = mpsc::unbounded_channel();
        for (command, _) in COMMANDS {
            simulate_status_command(&sender, command);
            assert!(
                matches!(events.try_recv(), Ok(AppEvent::Control(received)) if received == command)
            );
        }
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn appkit_delegate_routes_repeated_reopens_and_gates_termination() {
        let (sender, mut events) = mpsc::unbounded_channel();
        install(sender).unwrap();
        let class = AnyClass::get(c"GPUIApplicationDelegate").unwrap();
        let reopen = sel!(applicationShouldHandleReopen:hasVisibleWindows:);
        let quit = sel!(applicationShouldTerminate:);
        // Invoke the registered IMPs with an unused receiver and sender. This
        // checks selector wiring without launching any NSApplication or Dock.
        let reopen_imp: ReopenMethod =
            unsafe { std::mem::transmute(class.instance_method(reopen).unwrap().implementation()) };
        let quit_imp: TerminateMethod =
            unsafe { std::mem::transmute(class.instance_method(quit).unwrap().implementation()) };
        let null = std::ptr::null();
        for visible_window in [Bool::NO, Bool::YES, Bool::NO, Bool::YES] {
            send(AppEvent::Hide);
            assert!(!reopen_imp(null, reopen, std::ptr::null(), visible_window).as_bool());
            assert!(matches!(events.try_recv(), Ok(AppEvent::Hide)));
            assert!(matches!(
                events.try_recv(),
                Ok(AppEvent::Control(Control::Show))
            ));
        }
        assert_eq!(
            quit_imp(null, quit, std::ptr::null()),
            NSApplicationTerminateReply::TerminateCancel
        );
        assert!(matches!(
            events.try_recv(),
            Ok(AppEvent::Control(Control::Quit))
        ));
        approve_termination();
        assert_eq!(
            quit_imp(null, quit, std::ptr::null()),
            NSApplicationTerminateReply::TerminateNow
        );
        assert!(events.try_recv().is_err());
        assert_eq!(
            quit_imp(null, quit, std::ptr::null()),
            NSApplicationTerminateReply::TerminateCancel
        );
    }
}
