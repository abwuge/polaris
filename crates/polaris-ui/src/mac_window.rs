//! macOS window helpers — drives AppKit directly because Slint/winit's
//! cross-platform set-position misbehaves on multi-display setups with
//! negative-coordinate screens.
//!
//! Lifted near-verbatim from the openai-business reference project; both
//! apps need the same "open at center on whichever display the cursor
//! is on" behaviour without the default-origin flash.

#![cfg(target_os = "macos")]

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSEvent, NSScreen, NSView, NSWindow};
use objc2_foundation::{NSPoint, NSRect};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Center the window on the screen under the cursor; returns false if the
/// underlying NSWindow isn't ready yet (caller should retry on the next tick).
pub fn center_on_active_display(window: &slint::Window) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("center_on_active_display called off the main thread");
        return false;
    };

    let Some(ns_window) = ns_window_for(window) else {
        return false;
    };

    // Pick the screen under the mouse (NSEvent::mouseLocation is bottom-up,
    // matching NSScreen.frame), with sensible fallbacks.
    let mouse = NSEvent::mouseLocation();
    let screens = NSScreen::screens(mtm);
    let target = screen_containing(&screens, mouse)
        .or_else(|| ns_window.screen())
        .or_else(|| NSScreen::mainScreen(mtm));

    let Some(target) = target else {
        tracing::warn!("no NSScreen available to center on");
        return false;
    };

    let visible = target.visibleFrame();
    let frame = ns_window.frame();

    // Center the OUTER frame in the visible area; NSWindow uses bottom-left
    // origin in screen-space points.
    let mut new_x = visible.origin.x + (visible.size.width - frame.size.width) / 2.0;
    let mut new_y = visible.origin.y + (visible.size.height - frame.size.height) / 2.0;
    // Clamp so an oversized window stays anchored at the visible-frame
    // origin instead of drifting off-screen.
    let max_x = visible.origin.x + (visible.size.width - frame.size.width).max(0.0);
    let max_y = visible.origin.y + (visible.size.height - frame.size.height).max(0.0);
    new_x = new_x.clamp(visible.origin.x, max_x);
    new_y = new_y.clamp(visible.origin.y, max_y);

    ns_window.setFrameOrigin(NSPoint { x: new_x, y: new_y });
    true
}

fn ns_window_for(window: &slint::Window) -> Option<Retained<NSWindow>> {
    let handle = window.window_handle();
    let raw = handle.window_handle().ok()?;
    let RawWindowHandle::AppKit(appkit) = raw.as_raw() else {
        return None;
    };
    // SAFETY: AppKit guarantees ns_view points at a valid NSView for as long
    // as Slint owns the window. Only used on the main thread.
    let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    view.window()
}

fn screen_containing(
    screens: &objc2_foundation::NSArray<NSScreen>,
    point: NSPoint,
) -> Option<Retained<NSScreen>> {
    for screen in screens.iter() {
        let frame: NSRect = screen.frame();
        let x0 = frame.origin.x;
        let y0 = frame.origin.y;
        let x1 = x0 + frame.size.width;
        let y1 = y0 + frame.size.height;
        if point.x >= x0 && point.x < x1 && point.y >= y0 && point.y < y1 {
            return Some(screen);
        }
    }
    None
}
