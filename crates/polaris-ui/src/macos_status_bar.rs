//! Native macOS menu bar indicator for background execution.
//!
//! Keeps a subtle template icon in the macOS status bar so users always have
//! clear visibility when Polaris is running in the background after closing the
//! main window, with quick actions to reopen the window or explicitly quit.

use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
use tao::event_loop::EventLoopProxy;

use crate::DesktopEvent;

static STATUS_PROXY: OnceLock<EventLoopProxy<DesktopEvent>> = OnceLock::new();

struct TargetIvars;

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PolarisStatusBarTarget"]
    #[ivars = TargetIvars]
    struct StatusBarTarget;

    unsafe impl NSObjectProtocol for StatusBarTarget {}

    impl StatusBarTarget {
        #[unsafe(method(openPolaris:))]
        fn open_polaris(&self, _sender: Option<&AnyObject>) {
            if let Some(proxy) = STATUS_PROXY.get() {
                let _ = proxy.send_event(DesktopEvent::ShowWindow);
            }
        }

        #[unsafe(method(quitPolaris:))]
        fn quit_polaris(&self, _sender: Option<&AnyObject>) {
            if let Some(proxy) = STATUS_PROXY.get() {
                let _ = proxy.send_event(DesktopEvent::QuitApp);
            }
        }
    }
);

impl StatusBarTarget {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(TargetIvars);
        unsafe { msg_send![super(this), init] }
    }
}

pub(crate) struct MacStatusBar {
    item: Retained<NSStatusItem>,
    status_item: Retained<NSMenuItem>,
    _target: Retained<StatusBarTarget>,
}

impl MacStatusBar {
    pub(crate) fn install(proxy: EventLoopProxy<DesktopEvent>, window_visible: bool) -> Self {
        let _ = STATUS_PROXY.set(proxy);
        let mtm = MainThreadMarker::new().expect("install status bar on main thread");
        let bar = NSStatusBar::systemStatusBar();
        let item = bar.statusItemWithLength(NSVariableStatusItemLength);

        if let Some(button) = item.button(mtm) {
            let symbol = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str("sparkles"),
                Some(&NSString::from_str("Polaris")),
            );
            if let Some(image) = symbol {
                image.setTemplate(true);
                button.setImage(Some(&image));
            } else {
                button.setTitle(&NSString::from_str("Polaris"));
            }
            button.setToolTip(Some(&NSString::from_str(status_label(window_visible))));
        }

        let target = StatusBarTarget::new();
        let target_obj: &AnyObject = target.as_ref();

        let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Polaris"));
        let status_item = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(status_label(window_visible)),
                None,
                &NSString::from_str(""),
            )
        };
        status_item.setEnabled(false);

        let open_item = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str("Open Polaris"),
                Some(sel!(openPolaris:)),
                &NSString::from_str(""),
            )
        };
        unsafe {
            open_item.setTarget(Some(target_obj));
        }

        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let quit_item = unsafe {
            menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str("Quit Polaris"),
                Some(sel!(quitPolaris:)),
                &NSString::from_str(""),
            )
        };
        unsafe {
            quit_item.setTarget(Some(target_obj));
        }

        item.setMenu(Some(&menu));

        Self {
            item,
            status_item,
            _target: target,
        }
    }

    pub(crate) fn set_window_visible(&self, visible: bool) {
        let label = status_label(visible);
        self.status_item.setTitle(&NSString::from_str(label));
        if let Some(mtm) = MainThreadMarker::new() {
            if let Some(button) = self.item.button(mtm) {
                button.setToolTip(Some(&NSString::from_str(label)));
            }
        }
    }

    pub(crate) fn remove(&self) {
        NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
    }
}

fn status_label(window_visible: bool) -> &'static str {
    if window_visible {
        "Polaris"
    } else {
        "Polaris — Running in Background"
    }
}

#[allow(deprecated)]
pub(crate) fn activate_app() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    }
}
