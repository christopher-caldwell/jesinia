use std::cell::Cell;

use gpui::{Bounds, Pixels, Window};
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, sel,
};
use objc2_app_kit::{NSControlStateValueOn, NSMenu, NSMenuItem, NSView};
use objc2_foundation::{NSObject, NSPoint, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ParakeetPopupSelection"]
    #[ivars = Cell<Option<usize>>]
    struct PopupSelection;

    impl PopupSelection {
        #[unsafe(method(chooseItem:))]
        fn choose_item(&self, item: &NSMenuItem) {
            self.ivars().set(usize::try_from(item.tag()).ok());
        }
    }
);

pub(super) struct PopupAnchor {
    view: Retained<NSView>,
    location: NSPoint,
}

impl PopupAnchor {
    pub(super) fn below(window: &Window, bounds: Bounds<Pixels>) -> Option<Self> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return None;
        };
        // The AppKit handle points to GPUI's NSView. Retain it while the menu is pending.
        let view = unsafe { Retained::<NSView>::retain(handle.ns_view.as_ptr().cast()) }?;
        let origin = view.bounds();
        let point = bounds.bottom_left();
        let y = f64::from(point.y) + 2.;
        let location = NSPoint::new(
            origin.origin.x + f64::from(point.x),
            origin.origin.y
                + if view.isFlipped() {
                    y
                } else {
                    origin.size.height - y
                },
        );
        Some(Self { view, location })
    }

    pub(super) fn select(
        self,
        labels: impl Iterator<Item = String>,
        selected: Option<usize>,
    ) -> Option<usize> {
        let mtm = MainThreadMarker::new()?;
        self.view.window()?;

        let menu = NSMenu::new(mtm);
        menu.setAutoenablesItems(false);
        let target = PopupSelection::alloc(mtm).set_ivars(Cell::new(None));
        // The menu holds a weak target. This retained target lives through AppKit's menu loop.
        let target: Retained<PopupSelection> = unsafe { msg_send![super(target), init] };
        let empty = NSString::from_str("");
        for (index, label) in labels.enumerate() {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(&label),
                    Some(sel!(chooseItem:)),
                    &empty,
                )
            };
            unsafe { item.setTarget(Some(&target)) };
            item.setTag(index as isize);
            if selected == Some(index) {
                item.setState(NSControlStateValueOn);
            }
            menu.addItem(&item);
        }

        menu.popUpMenuPositioningItem_atLocation_inView(None, self.location, Some(&self.view));
        target.ivars().get()
    }
}
