use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::process::{Output, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use tokio::process::Command;

use crate::config::{validate_focus_target_identifier, EmergencyStopHotkey};

const LSAPPINFO_TIMEOUT: Duration = Duration::from_secs(5);
const SCREENCAPTURE_TIMEOUT: Duration = Duration::from_secs(15);
const OPEN_APP_TIMEOUT: Duration = Duration::from_secs(10);

async fn run_command_with_timeout(program: &str, args: &[&str], limit: Duration) -> Result<Output> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = cmd
        .spawn()
        .with_context(|| format!("Failed to spawn {program}"))?;
    match tokio::time::timeout(limit, child.wait_with_output()).await {
        Ok(result) => result.with_context(|| format!("Failed while running {program}")),
        Err(_) => bail!("{program} timed out after {}ms", limit.as_millis()),
    }
}
use crate::coords::{display_for_point, select_display, DisplayInfo, LogicalRect};
use crate::platform::{
    encode_resized_jpeg, format_screenshot_summary, AppInfo, DesktopBackend, FocusAppRequest,
    KeyboardRequest, MouseActionKind, MouseRequest, PermissionStatus, ScreenshotRequest,
    ScreenshotResult, UiNode, UiTreeResult, WindowInfo, ACCESSIBILITY_SETTINGS_URL,
    SCREEN_RECORDING_SETTINGS_URL,
};
use crate::safety::EmergencyStopFlag;

type CFTypeRef = *const c_void;
type CFTypeID = usize;
type CFIndex = isize;
type CFStringEncoding = u32;
type CFNumberType = isize;
type CGDirectDisplayID = u32;
type CGError = i32;
type AXError = i32;
type AXValueType = u32;

const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: CFNumberType = 3;
const K_CF_NUMBER_SINT64_TYPE: CFNumberType = 4;
const K_CF_NUMBER_FLOAT64_TYPE: CFNumberType = 6;

const K_CG_ERROR_SUCCESS: CGError = 0;
const K_AX_ERROR_SUCCESS: AXError = 0;
const K_AX_VALUE_TYPE_CGPOINT: AXValueType = 1;
const K_AX_VALUE_TYPE_CGSIZE: AXValueType = 2;

const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const K_CG_NULL_WINDOW_ID: u32 = 0;

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;

const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_KEY_DOWN: u32 = 10;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
const K_CG_MOUSE_BUTTON_CENTER: u32 = 2;
const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
const K_CG_SCROLL_EVENT_UNIT_LINE: u32 = 1;

const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 1 << 17;
const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 1 << 18;
const K_CG_EVENT_FLAG_MASK_ALTERNATE: u64 = 1 << 19;
const K_CG_EVENT_FLAG_MASK_COMMAND: u64 = 1 << 20;

const KEYCODE_ESCAPE: i64 = 53;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type CGEventTapCallBack = extern "C" fn(
    proxy: CFTypeRef,
    event_type: u32,
    event: CFTypeRef,
    user_info: *mut c_void,
) -> CFTypeRef;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: CFTypeRef;

    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> CFTypeID;
    fn CFStringGetTypeID() -> CFTypeID;
    fn CFBooleanGetTypeID() -> CFTypeID;
    fn CFNumberGetTypeID() -> CFTypeID;
    fn CFArrayGetTypeID() -> CFTypeID;
    fn CFDictionaryGetTypeID() -> CFTypeID;

    fn CFStringCreateWithBytes(
        alloc: CFTypeRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: CFStringEncoding,
        is_external_representation: u8,
    ) -> CFTypeRef;
    fn CFStringGetLength(the_string: CFTypeRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: CFStringEncoding) -> CFIndex;
    fn CFStringGetCString(
        the_string: CFTypeRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: CFStringEncoding,
    ) -> u8;

    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFNumberGetValue(
        number: CFTypeRef,
        the_type: CFNumberType,
        value_ptr: *mut c_void,
    ) -> u8;

    fn CFArrayGetCount(the_array: CFTypeRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(the_array: CFTypeRef, idx: CFIndex) -> CFTypeRef;
    fn CFDictionaryGetValue(the_dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;

    fn CFMachPortCreateRunLoopSource(
        allocator: CFTypeRef,
        port: CFTypeRef,
        order: CFIndex,
    ) -> CFTypeRef;
    fn CFMachPortInvalidate(port: CFTypeRef);
    fn CFRunLoopGetCurrent() -> CFTypeRef;
    fn CFRunLoopAddSource(rl: CFTypeRef, source: CFTypeRef, mode: CFTypeRef);
    fn CFRunLoopRemoveSource(rl: CFTypeRef, source: CFTypeRef, mode: CFTypeRef);
    fn CFRunLoopRun();
    fn CFRunLoopStop(rl: CFTypeRef);
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;

    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut CGDirectDisplayID,
        display_count: *mut u32,
    ) -> CGError;
    fn CGMainDisplayID() -> CGDirectDisplayID;
    fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
    fn CGDisplayCopyDisplayMode(display: CGDirectDisplayID) -> CFTypeRef;
    fn CGDisplayModeGetPixelWidth(mode: CFTypeRef) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: CFTypeRef) -> usize;
    fn CGDisplayModeRelease(mode: CFTypeRef);

    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFTypeRef;

    fn CGEventCreate(source: CFTypeRef) -> CFTypeRef;
    fn CGEventGetLocation(event: CFTypeRef) -> CGPoint;
    fn CGEventCreateMouseEvent(
        source: CFTypeRef,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> CFTypeRef;
    fn CGEventCreateScrollWheelEvent(
        source: CFTypeRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        ...
    ) -> CFTypeRef;
    fn CGEventCreateKeyboardEvent(
        source: CFTypeRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CFTypeRef;
    fn CGEventKeyboardSetUnicodeString(
        event: CFTypeRef,
        string_length: usize,
        unicode_string: *const u16,
    );
    fn CGEventSetFlags(event: CFTypeRef, flags: u64);
    fn CGEventGetFlags(event: CFTypeRef) -> u64;
    fn CGEventSetIntegerValueField(event: CFTypeRef, field: u32, value: i64);
    fn CGEventGetIntegerValueField(event: CFTypeRef, field: u32) -> i64;
    fn CGEventPost(tap: u32, event: CFTypeRef);

    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFTypeRef;
    fn CGEventTapEnable(tap: CFTypeRef, enable: bool);
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> CFTypeRef;
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXValueGetTypeID() -> CFTypeID;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFTypeRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementGetPid(element: CFTypeRef, pid: *mut i32) -> AXError;
    fn AXValueGetValue(
        value: CFTypeRef,
        value_type: AXValueType,
        value_ptr: *mut c_void,
    ) -> bool;
}

/// RAII wrapper for owned CoreFoundation / CoreGraphics / Accessibility objects.
struct CfRef(CFTypeRef);

impl CfRef {
    fn from_owned(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    fn from_borrowed(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            unsafe {
                CFRetain(ptr);
            }
            Some(Self(ptr))
        }
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CFRelease(self.0);
            }
        }
    }
}

struct DisplayModeRef(CFTypeRef);

impl DisplayModeRef {
    fn from_owned(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for DisplayModeRef {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CGDisplayModeRelease(self.0);
            }
        }
    }
}

fn cf_string(s: &str) -> Result<CfRef> {
    let ptr = unsafe {
        CFStringCreateWithBytes(
            ptr::null(),
            s.as_ptr(),
            s.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    CfRef::from_owned(ptr).context("CFStringCreateWithBytes returned null")
}

fn cf_to_string(ptr: CFTypeRef) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != CFStringGetTypeID() {
            return None;
        }
        let len = CFStringGetLength(ptr);
        if len <= 0 {
            return Some(String::new());
        }
        let max_size = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        if max_size <= 0 {
            return None;
        }
        let mut buf = vec![0i8; max_size as usize];
        if CFStringGetCString(ptr, buf.as_mut_ptr(), max_size, K_CF_STRING_ENCODING_UTF8) == 0 {
            return None;
        }
        let cstr = CStr::from_ptr(buf.as_ptr());
        Some(cstr.to_string_lossy().into_owned())
    }
}

fn cf_to_bool(ptr: CFTypeRef) -> Option<bool> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != CFBooleanGetTypeID() {
            return None;
        }
        Some(CFBooleanGetValue(ptr) != 0)
    }
}

fn cf_to_i32(ptr: CFTypeRef) -> Option<i32> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: i32 = 0;
        if CFNumberGetValue(ptr, K_CF_NUMBER_SINT32_TYPE, (&mut out as *mut i32).cast()) != 0 {
            return Some(out);
        }
        let mut out64: i64 = 0;
        if CFNumberGetValue(
            ptr,
            K_CF_NUMBER_SINT64_TYPE,
            (&mut out64 as *mut i64).cast(),
        ) != 0
        {
            return i32::try_from(out64).ok();
        }
        None
    }
}

fn cf_to_f64(ptr: CFTypeRef) -> Option<f64> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: f64 = 0.0;
        if CFNumberGetValue(
            ptr,
            K_CF_NUMBER_FLOAT64_TYPE,
            (&mut out as *mut f64).cast(),
        ) != 0
        {
            Some(out)
        } else {
            None
        }
    }
}

fn cf_dict_get(dict: CFTypeRef, key: &str) -> Option<CFTypeRef> {
    if dict.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(dict) != CFDictionaryGetTypeID() {
            return None;
        }
    }
    let cf_key = cf_string(key).ok()?;
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_ptr()) };
    if val.is_null() {
        None
    } else {
        Some(val)
    }
}

fn ax_copy_attr(element: CFTypeRef, attr: &str) -> Option<CfRef> {
    let key = cf_string(attr).ok()?;
    let mut out: CFTypeRef = ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(element, key.as_ptr(), &mut out) };
    if err == K_AX_ERROR_SUCCESS {
        CfRef::from_owned(out)
    } else {
        None
    }
}

fn ax_value_to_point(ptr: CFTypeRef) -> Option<CGPoint> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != AXValueGetTypeID() {
            return None;
        }
        let mut pt = CGPoint::default();
        if AXValueGetValue(ptr, K_AX_VALUE_TYPE_CGPOINT, (&mut pt as *mut CGPoint).cast()) {
            Some(pt)
        } else {
            None
        }
    }
}

fn ax_value_to_size(ptr: CFTypeRef) -> Option<CGSize> {
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if CFGetTypeID(ptr) != AXValueGetTypeID() {
            return None;
        }
        let mut sz = CGSize::default();
        if AXValueGetValue(ptr, K_AX_VALUE_TYPE_CGSIZE, (&mut sz as *mut CGSize).cast()) {
            Some(sz)
        } else {
            None
        }
    }
}

fn truncate_text(s: String, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn current_mouse_location() -> CGPoint {
    let Some(ev) = CfRef::from_owned(unsafe { CGEventCreate(ptr::null()) }) else {
        return CGPoint::default();
    };
    unsafe { CGEventGetLocation(ev.as_ptr()) }
}

fn focused_application_pid_ax() -> Option<i32> {
    if !unsafe { AXIsProcessTrusted() } {
        return None;
    }
    let system = CfRef::from_owned(unsafe { AXUIElementCreateSystemWide() })?;
    let focused = ax_copy_attr(system.as_ptr(), "AXFocusedApplication")?;
    let mut pid: i32 = 0;
    let err = unsafe { AXUIElementGetPid(focused.as_ptr(), &mut pid) };
    if err == K_AX_ERROR_SUCCESS && pid > 0 {
        Some(pid)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct LsAppEntry {
    name: String,
    bundle_id: Option<String>,
    pid: i32,
    frontmost: bool,
}

fn parse_lsappinfo_list(output: &str) -> HashMap<i32, LsAppEntry> {
    let mut map = HashMap::new();
    let mut cur_name: Option<String> = None;
    let mut cur_bundle: Option<String> = None;
    let mut cur_pid: Option<i32> = None;
    let mut cur_front = false;

    let flush = |map: &mut HashMap<i32, LsAppEntry>,
                 name: &mut Option<String>,
                 bundle: &mut Option<String>,
                 pid: &mut Option<i32>,
                 front: &mut bool| {
        if let (Some(n), Some(p)) = (name.take(), pid.take()) {
            map.insert(
                p,
                LsAppEntry {
                    name: n,
                    bundle_id: bundle.take(),
                    pid: p,
                    frontmost: *front,
                },
            );
        } else {
            *name = None;
            *bundle = None;
            *pid = None;
        }
        *front = false;
    };

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(after_paren) = trimmed.split_once(") \"") {
            if after_paren.0.chars().all(|c| c.is_ascii_digit()) {
                flush(&mut map, &mut cur_name, &mut cur_bundle, &mut cur_pid, &mut cur_front);
                if let Some((app_name, rest)) = after_paren.1.split_once('"') {
                    cur_name = Some(app_name.to_owned());
                    cur_front = rest.contains("(in front)");
                }
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("bundleID=") {
            if let Some(quoted) = rest.strip_prefix('"') {
                if let Some((bid, _)) = quoted.split_once('"') {
                    if !bid.is_empty() {
                        cur_bundle = Some(bid.to_owned());
                    }
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("pid = ") {
            if let Some(token) = rest.split_whitespace().next() {
                if let Ok(parsed) = token.parse::<i32>() {
                    cur_pid = Some(parsed);
                }
            }
        }
    }
    flush(&mut map, &mut cur_name, &mut cur_bundle, &mut cur_pid, &mut cur_front);
    map
}

fn list_displays_sync() -> Result<Vec<DisplayInfo>> {
    let mut count: u32 = 0;
    let err = unsafe { CGGetActiveDisplayList(0, ptr::null_mut(), &mut count) };
    if err != K_CG_ERROR_SUCCESS {
        bail!("CGGetActiveDisplayList failed with CGError {err}");
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut ids = vec![0u32; count as usize];
    let err = unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut count) };
    if err != K_CG_ERROR_SUCCESS {
        bail!("CGGetActiveDisplayList(list) failed with CGError {err}");
    }
    ids.truncate(count as usize);

    let main_id = unsafe { CGMainDisplayID() };
    let mut displays = Vec::with_capacity(ids.len());
    for (idx, id) in ids.into_iter().enumerate() {
        let bounds = unsafe { CGDisplayBounds(id) };
        let logical_w = bounds.size.width.max(1.0);
        let logical_h = bounds.size.height.max(1.0);
        let (pixel_w, pixel_h) = match DisplayModeRef::from_owned(unsafe {
            CGDisplayCopyDisplayMode(id)
        }) {
            Some(mode) => {
                let pw = unsafe { CGDisplayModeGetPixelWidth(mode.as_ptr()) } as u32;
                let ph = unsafe { CGDisplayModeGetPixelHeight(mode.as_ptr()) } as u32;
                (pw.max(1), ph.max(1))
            }
            None => (logical_w.round() as u32, logical_h.round() as u32),
        };
        let scale = f64::from(pixel_w) / logical_w;
        let is_main = id == main_id;
        let name = if is_main {
            format!("Display {} (Main)", idx + 1)
        } else {
            format!("Display {}", idx + 1)
        };
        displays.push(DisplayInfo {
            id,
            name,
            is_main,
            origin_x: bounds.origin.x,
            origin_y: bounds.origin.y,
            logical_width: logical_w,
            logical_height: logical_h,
            pixel_width: pixel_w,
            pixel_height: pixel_h,
            backing_scale_factor: (scale * 100.0).round() / 100.0,
        });
    }
    // Keep main display first for predictable ordering while retaining active display list order
    displays.sort_by_key(|d| (!d.is_main, d.id));
    Ok(displays)
}

fn collect_onscreen_windows() -> Vec<(i32, String, WindowInfo)> {
    let mut out = Vec::new();
    let Some(array) = CfRef::from_owned(unsafe {
        CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            K_CG_NULL_WINDOW_ID,
        )
    }) else {
        return out;
    };

    unsafe {
        if CFGetTypeID(array.as_ptr()) != CFArrayGetTypeID() {
            return out;
        }
        let count = CFArrayGetCount(array.as_ptr());
        for i in 0..count {
            let dict = CFArrayGetValueAtIndex(array.as_ptr(), i);
            let Some(pid) = cf_dict_get(dict, "kCGWindowOwnerPID").and_then(cf_to_i32) else {
                continue;
            };
            let owner_name = cf_dict_get(dict, "kCGWindowOwnerName")
                .and_then(cf_to_string)
                .unwrap_or_default();
            if owner_name.is_empty() {
                continue;
            }
            let layer = cf_dict_get(dict, "kCGWindowLayer")
                .and_then(cf_to_i32)
                .unwrap_or(0);
            // Skip desktop/menu overlays outside regular application layers (keep layer 0 and dialogs)
            if !(0..=25).contains(&layer) {
                continue;
            }
            let window_id = cf_dict_get(dict, "kCGWindowNumber")
                .and_then(cf_to_i32)
                .unwrap_or(0)
                .max(0) as u32;
            let title = cf_dict_get(dict, "kCGWindowName")
                .and_then(cf_to_string)
                .unwrap_or_default();
            let on_screen = cf_dict_get(dict, "kCGWindowIsOnscreen")
                .and_then(cf_to_bool)
                .unwrap_or(true);
            let bounds = cf_dict_get(dict, "kCGWindowBounds")
                .map(|bdict| LogicalRect {
                    x: cf_dict_get(bdict, "X").and_then(cf_to_f64).unwrap_or(0.0),
                    y: cf_dict_get(bdict, "Y").and_then(cf_to_f64).unwrap_or(0.0),
                    width: cf_dict_get(bdict, "Width")
                        .and_then(cf_to_f64)
                        .unwrap_or(0.0),
                    height: cf_dict_get(bdict, "Height")
                        .and_then(cf_to_f64)
                        .unwrap_or(0.0),
                })
                .unwrap_or(LogicalRect {
                    x: 0.0,
                    y: 0.0,
                    width: 0.0,
                    height: 0.0,
                });
            if bounds.width < 2.0 || bounds.height < 2.0 {
                continue;
            }
            let z_order = u32::try_from(out.len()).unwrap_or(u32::MAX);
            out.push((
                pid,
                owner_name,
                WindowInfo {
                    window_id,
                    title,
                    bounds,
                    layer,
                    on_screen,
                    z_order: Some(z_order),
                },
            ));
        }
    }
    out
}

async fn query_lsappinfo_map() -> Result<HashMap<i32, LsAppEntry>> {
    let output = run_command_with_timeout("/usr/bin/lsappinfo", &["list"], LSAPPINFO_TIMEOUT)
        .await
        .context("Failed to execute /usr/bin/lsappinfo")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "/usr/bin/lsappinfo failed with status {}: {}",
            output.status,
            stderr.trim()
        );
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_lsappinfo_list(&text))
}

async fn list_apps_and_windows_impl() -> Result<Vec<AppInfo>> {
    let (windows, ls_map) = tokio::join!(
        tokio::task::spawn_blocking(collect_onscreen_windows),
        query_lsappinfo_map()
    );
    let windows = windows.context("Failed to join window collection task")?;
    let ls_map = ls_map?;
    let ax_front_pid = tokio::task::spawn_blocking(focused_application_pid_ax)
        .await
        .ok()
        .flatten();
    let ls_front_pid = ls_map
        .values()
        .find(|entry| entry.frontmost)
        .map(|entry| entry.pid);
    let front_pid = ax_front_pid.or(ls_front_pid);

    let mut by_pid: HashMap<i32, AppInfo> = HashMap::new();
    let mut order: Vec<i32> = Vec::new();

    for (pid, owner_name, win) in windows {
        let entry = by_pid.entry(pid).or_insert_with(|| {
            order.push(pid);
            let ls = ls_map.get(&pid);
            let name = ls
                .map(|e| e.name.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or(owner_name);
            let bundle_id = ls.and_then(|e| e.bundle_id.clone());
            AppInfo {
                name,
                pid,
                bundle_id,
                frontmost: front_pid == Some(pid),
                windows: Vec::new(),
            }
        });
        entry.windows.push(win);
    }

    // Ensure the frontmost app appears even if it currently has no normal on-screen windows.
    if let Some(fpid) = front_pid {
        if let std::collections::hash_map::Entry::Vacant(entry) = by_pid.entry(fpid) {
            if let Some(ls) = ls_map.get(&fpid) {
                order.insert(0, fpid);
                entry.insert(AppInfo {
                    name: ls.name.clone(),
                    pid: fpid,
                    bundle_id: ls.bundle_id.clone(),
                    frontmost: true,
                    windows: Vec::new(),
                });
            }
        }
    }

    let mut apps: Vec<AppInfo> = order
        .into_iter()
        .filter_map(|pid| by_pid.remove(&pid))
        .collect();
    apps.sort_by_key(|a| !a.frontmost);
    Ok(apps)
}

fn is_secure_text_field(role: &str, subrole: Option<&str>) -> bool {
    role == "AXSecureTextField" || subrole == Some("AXSecureTextField")
}

fn sanitize_ax_value(
    role: &str,
    subrole: Option<&str>,
    raw_value: Option<String>,
) -> Option<String> {
    let val = raw_value.filter(|s| !s.is_empty())?;
    if is_secure_text_field(role, subrole) {
        Some("[REDACTED]".into())
    } else {
        Some(val)
    }
}

fn traverse_ax_element(
    element: CFTypeRef,
    depth: u32,
    max_depth: u32,
    max_nodes: usize,
    displays: &[DisplayInfo],
    count: &mut usize,
    truncated: &mut bool,
) -> Option<UiNode> {
    if *count >= max_nodes {
        *truncated = true;
        return None;
    }
    if element.is_null() {
        return None;
    }
    *count += 1;

    let role = ax_copy_attr(element, "AXRole")
        .and_then(|r| cf_to_string(r.as_ptr()))
        .unwrap_or_else(|| "AXUnknown".into());
    let subrole = ax_copy_attr(element, "AXSubrole").and_then(|r| cf_to_string(r.as_ptr()));
    let title = ax_copy_attr(element, "AXTitle")
        .and_then(|r| cf_to_string(r.as_ptr()))
        .filter(|s| !s.is_empty())
        .map(|s| truncate_text(s, 200));
    let description = ax_copy_attr(element, "AXDescription")
        .and_then(|r| cf_to_string(r.as_ptr()))
        .filter(|s| !s.is_empty())
        .map(|s| truncate_text(s, 200));
    let is_secure = is_secure_text_field(&role, subrole.as_deref());
    let value = ax_copy_attr(element, "AXValue").and_then(|r| {
        let extracted = if let Some(s) = cf_to_string(r.as_ptr()) {
            if s.is_empty() {
                None
            } else if is_secure {
                Some("[REDACTED]".into())
            } else {
                Some(truncate_text(s, 200))
            }
        } else if let Some(b) = cf_to_bool(r.as_ptr()) {
            Some(b.to_string())
        } else {
            cf_to_f64(r.as_ptr()).map(|n| format!("{n}"))
        };
        sanitize_ax_value(&role, subrole.as_deref(), extracted)
    });
    let enabled = ax_copy_attr(element, "AXEnabled").and_then(|r| cf_to_bool(r.as_ptr()));
    let focused = ax_copy_attr(element, "AXFocused").and_then(|r| cf_to_bool(r.as_ptr()));

    let pos = ax_copy_attr(element, "AXPosition").and_then(|r| ax_value_to_point(r.as_ptr()));
    let size = ax_copy_attr(element, "AXSize").and_then(|r| ax_value_to_size(r.as_ptr()));
    let bounds = match (pos, size) {
        (Some(p), Some(s)) if s.width >= 0.0 && s.height >= 0.0 => Some(LogicalRect {
            x: p.x,
            y: p.y,
            width: s.width,
            height: s.height,
        }),
        _ => None,
    };
    let center_logical = bounds.map(LogicalRect::center);
    let center_normalized = center_logical.and_then(|pt| {
        display_for_point(displays, pt).map(|disp| disp.logical_to_normalized(pt))
    });

    let mut children = Vec::new();
    if depth < max_depth {
        if let Some(arr) = ax_copy_attr(element, "AXChildren") {
            unsafe {
                if CFGetTypeID(arr.as_ptr()) == CFArrayGetTypeID() {
                    let n = CFArrayGetCount(arr.as_ptr());
                    for i in 0..n {
                        if *count >= max_nodes {
                            *truncated = true;
                            break;
                        }
                        let child_ptr = CFArrayGetValueAtIndex(arr.as_ptr(), i);
                        if child_ptr.is_null()
                            || CFGetTypeID(child_ptr) != AXUIElementGetTypeID()
                        {
                            continue;
                        }
                        if let Some(child_ref) = CfRef::from_borrowed(child_ptr) {
                            if let Some(node) = traverse_ax_element(
                                child_ref.as_ptr(),
                                depth + 1,
                                max_depth,
                                max_nodes,
                                displays,
                                count,
                                truncated,
                            ) {
                                children.push(node);
                            }
                        }
                    }
                }
            }
        }
    }

    Some(UiNode {
        role,
        title,
        description,
        value,
        enabled,
        focused,
        bounds,
        center_logical,
        center_normalized,
        children,
    })
}

fn inspect_ui_tree_sync(
    pid: i32,
    app_name: String,
    bundle_id: Option<String>,
    max_depth: u32,
    max_nodes: u32,
    displays: &[DisplayInfo],
) -> Result<UiTreeResult> {
    if !unsafe { AXIsProcessTrusted() } {
        bail!(
            "Accessibility permission is required to inspect UI elements. Open {} and enable Polaris.",
            ACCESSIBILITY_SETTINGS_URL
        );
    }
    let app_el = CfRef::from_owned(unsafe { AXUIElementCreateApplication(pid) })
        .context("AXUIElementCreateApplication returned null")?;

    let mut count = 0usize;
    let mut truncated = false;
    let limit = max_nodes.max(1) as usize;
    let mut nodes = Vec::new();

    if let Some(windows) = ax_copy_attr(app_el.as_ptr(), "AXWindows") {
        unsafe {
            if CFGetTypeID(windows.as_ptr()) == CFArrayGetTypeID() {
                let win_count = CFArrayGetCount(windows.as_ptr());
                for i in 0..win_count {
                    if count >= limit {
                        truncated = true;
                        break;
                    }
                    let win_ptr = CFArrayGetValueAtIndex(windows.as_ptr(), i);
                    if win_ptr.is_null() || CFGetTypeID(win_ptr) != AXUIElementGetTypeID() {
                        continue;
                    }
                    if let Some(win_ref) = CfRef::from_borrowed(win_ptr) {
                        if let Some(node) = traverse_ax_element(
                            win_ref.as_ptr(),
                            0,
                            max_depth,
                            limit,
                            displays,
                            &mut count,
                            &mut truncated,
                        ) {
                            nodes.push(node);
                        }
                    }
                }
            }
        }
    }

    // Fallback: inspect focused window or application root if AXWindows returned empty
    if nodes.is_empty() {
        if let Some(focused_win) = ax_copy_attr(app_el.as_ptr(), "AXFocusedWindow") {
            if let Some(node) = traverse_ax_element(
                focused_win.as_ptr(),
                0,
                max_depth,
                limit,
                displays,
                &mut count,
                &mut truncated,
            ) {
                nodes.push(node);
            }
        } else if let Some(node) = traverse_ax_element(
            app_el.as_ptr(),
            0,
            max_depth,
            limit,
            displays,
            &mut count,
            &mut truncated,
        ) {
            nodes.push(node);
        }
    }

    Ok(UiTreeResult {
        app_name,
        pid,
        bundle_id,
        total_nodes: count,
        truncated,
        nodes,
    })
}

fn post_mouse_event(
    event_type: u32,
    pos: CGPoint,
    button: u32,
    click_state: Option<i64>,
) -> Result<()> {
    let ev = CfRef::from_owned(unsafe {
        CGEventCreateMouseEvent(ptr::null(), event_type, pos, button)
    })
    .context("CGEventCreateMouseEvent returned null")?;
    if let Some(state) = click_state {
        unsafe {
            CGEventSetIntegerValueField(ev.as_ptr(), K_CG_MOUSE_EVENT_CLICK_STATE, state);
        }
    }
    unsafe {
        CGEventPost(K_CG_HID_EVENT_TAP, ev.as_ptr());
    }
    Ok(())
}

fn execute_mouse_sync(req: MouseRequest) -> Result<String> {
    if !unsafe { AXIsProcessTrusted() } {
        bail!(
            "Accessibility permission is required to control the mouse. Open {} and enable Polaris.",
            ACCESSIBILITY_SETTINGS_URL
        );
    }
    let pos = req
        .point
        .map(|p| CGPoint { x: p.x, y: p.y })
        .unwrap_or_else(current_mouse_location);

    match req.action {
        MouseActionKind::Move => {
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pos, K_CG_MOUSE_BUTTON_LEFT, None)?;
            Ok(format!("Moved cursor to logical ({:.1}, {:.1})", pos.x, pos.y))
        }
        MouseActionKind::LeftClick => {
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pos, K_CG_MOUSE_BUTTON_LEFT, None)?;
            post_mouse_event(
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                pos,
                K_CG_MOUSE_BUTTON_LEFT,
                Some(1),
            )?;
            thread::sleep(Duration::from_millis(15));
            post_mouse_event(
                K_CG_EVENT_LEFT_MOUSE_UP,
                pos,
                K_CG_MOUSE_BUTTON_LEFT,
                Some(1),
            )?;
            Ok(format!("Left-clicked at logical ({:.1}, {:.1})", pos.x, pos.y))
        }
        MouseActionKind::RightClick => {
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pos, K_CG_MOUSE_BUTTON_LEFT, None)?;
            post_mouse_event(
                K_CG_EVENT_RIGHT_MOUSE_DOWN,
                pos,
                K_CG_MOUSE_BUTTON_RIGHT,
                Some(1),
            )?;
            thread::sleep(Duration::from_millis(15));
            post_mouse_event(
                K_CG_EVENT_RIGHT_MOUSE_UP,
                pos,
                K_CG_MOUSE_BUTTON_RIGHT,
                Some(1),
            )?;
            Ok(format!("Right-clicked at logical ({:.1}, {:.1})", pos.x, pos.y))
        }
        MouseActionKind::DoubleClick => {
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pos, K_CG_MOUSE_BUTTON_LEFT, None)?;
            for click_state in [1i64, 2i64] {
                post_mouse_event(
                    K_CG_EVENT_LEFT_MOUSE_DOWN,
                    pos,
                    K_CG_MOUSE_BUTTON_LEFT,
                    Some(click_state),
                )?;
                thread::sleep(Duration::from_millis(12));
                post_mouse_event(
                    K_CG_EVENT_LEFT_MOUSE_UP,
                    pos,
                    K_CG_MOUSE_BUTTON_LEFT,
                    Some(click_state),
                )?;
                thread::sleep(Duration::from_millis(20));
            }
            Ok(format!("Double-clicked at logical ({:.1}, {:.1})", pos.x, pos.y))
        }
        MouseActionKind::TripleClick => {
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pos, K_CG_MOUSE_BUTTON_LEFT, None)?;
            for click_state in [1i64, 2i64, 3i64] {
                post_mouse_event(
                    K_CG_EVENT_LEFT_MOUSE_DOWN,
                    pos,
                    K_CG_MOUSE_BUTTON_LEFT,
                    Some(click_state),
                )?;
                thread::sleep(Duration::from_millis(12));
                post_mouse_event(
                    K_CG_EVENT_LEFT_MOUSE_UP,
                    pos,
                    K_CG_MOUSE_BUTTON_LEFT,
                    Some(click_state),
                )?;
                thread::sleep(Duration::from_millis(20));
            }
            Ok(format!("Triple-clicked at logical ({:.1}, {:.1})", pos.x, pos.y))
        }
        MouseActionKind::MiddleClick => {
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pos, K_CG_MOUSE_BUTTON_LEFT, None)?;
            post_mouse_event(
                K_CG_EVENT_OTHER_MOUSE_DOWN,
                pos,
                K_CG_MOUSE_BUTTON_CENTER,
                Some(1),
            )?;
            thread::sleep(Duration::from_millis(15));
            post_mouse_event(
                K_CG_EVENT_OTHER_MOUSE_UP,
                pos,
                K_CG_MOUSE_BUTTON_CENTER,
                Some(1),
            )?;
            Ok(format!(
                "Middle-clicked at logical ({:.1}, {:.1})",
                pos.x, pos.y
            ))
        }
        MouseActionKind::MouseDown => {
            post_mouse_event(
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                pos,
                K_CG_MOUSE_BUTTON_LEFT,
                Some(1),
            )?;
            Ok(format!("Mouse down at logical ({:.1}, {:.1})", pos.x, pos.y))
        }
        MouseActionKind::MouseUp => {
            post_mouse_event(
                K_CG_EVENT_LEFT_MOUSE_UP,
                pos,
                K_CG_MOUSE_BUTTON_LEFT,
                Some(1),
            )?;
            Ok(format!("Mouse up at logical ({:.1}, {:.1})", pos.x, pos.y))
        }
        MouseActionKind::Drag => {
            let target = req
                .to_point
                .map(|p| CGPoint { x: p.x, y: p.y })
                .ok_or_else(|| anyhow!("drag action requires to_x and to_y"))?;
            post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pos, K_CG_MOUSE_BUTTON_LEFT, None)?;
            thread::sleep(Duration::from_millis(15));
            post_mouse_event(
                K_CG_EVENT_LEFT_MOUSE_DOWN,
                pos,
                K_CG_MOUSE_BUTTON_LEFT,
                Some(1),
            )?;
            let steps = 12usize;
            for step in 1..=steps {
                let t = step as f64 / steps as f64;
                let cur = CGPoint {
                    x: pos.x + (target.x - pos.x) * t,
                    y: pos.y + (target.y - pos.y) * t,
                };
                post_mouse_event(
                    K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                    cur,
                    K_CG_MOUSE_BUTTON_LEFT,
                    None,
                )?;
                thread::sleep(Duration::from_millis(12));
            }
            post_mouse_event(
                K_CG_EVENT_LEFT_MOUSE_UP,
                target,
                K_CG_MOUSE_BUTTON_LEFT,
                Some(1),
            )?;
            Ok(format!(
                "Dragged from logical ({:.1}, {:.1}) to ({:.1}, {:.1})",
                pos.x, pos.y, target.x, target.y
            ))
        }
        MouseActionKind::Scroll => {
            if req.point.is_some() {
                post_mouse_event(K_CG_EVENT_MOUSE_MOVED, pos, K_CG_MOUSE_BUTTON_LEFT, None)?;
                thread::sleep(Duration::from_millis(10));
            }
            let ev = CfRef::from_owned(unsafe {
                CGEventCreateScrollWheelEvent(
                    ptr::null(),
                    K_CG_SCROLL_EVENT_UNIT_LINE,
                    2,
                    req.delta_y,
                    req.delta_x,
                )
            })
            .context("CGEventCreateScrollWheelEvent returned null")?;
            unsafe {
                CGEventPost(K_CG_HID_EVENT_TAP, ev.as_ptr());
            }
            Ok(format!(
                "Scrolled (delta_x={}, delta_y={}) at logical ({:.1}, {:.1})",
                req.delta_x, req.delta_y, pos.x, pos.y
            ))
        }
    }
}

pub fn lookup_macos_keycode(key: &str) -> Option<u16> {
    let lower = key.trim().to_ascii_lowercase();
    Some(match lower.as_str() {
        "a" => 0,
        "s" => 1,
        "d" => 2,
        "f" => 3,
        "h" => 4,
        "g" => 5,
        "z" => 6,
        "x" => 7,
        "c" => 8,
        "v" => 9,
        "b" => 11,
        "q" => 12,
        "w" => 13,
        "e" => 14,
        "r" => 15,
        "y" => 16,
        "t" => 17,
        "1" => 18,
        "2" => 19,
        "3" => 20,
        "4" => 21,
        "6" => 22,
        "5" => 23,
        "=" | "equal" | "equals" => 24,
        "9" => 25,
        "7" => 26,
        "-" | "minus" => 27,
        "8" => 28,
        "0" => 29,
        "]" | "right_bracket" | "rightbracket" => 30,
        "o" => 31,
        "u" => 32,
        "[" | "left_bracket" | "leftbracket" => 33,
        "i" => 34,
        "p" => 35,
        "return" | "enter" | "kp_enter" => 36,
        "l" => 37,
        "j" => 38,
        "'" | "quote" | "apostrophe" => 39,
        "k" => 40,
        ";" | "semicolon" => 41,
        "\\" | "backslash" => 42,
        "," | "comma" => 43,
        "/" | "slash" => 44,
        "n" => 45,
        "m" => 46,
        "." | "period" => 47,
        "tab" => 48,
        "space" | " " => 49,
        "`" | "grave" | "backtick" => 50,
        "delete" | "backspace" | "del" => 51,
        "escape" | "esc" => 53,
        "cmd" | "command" | "meta" | "super" => 55,
        "shift" => 56,
        "caps_lock" | "capslock" => 57,
        "opt" | "option" | "alt" => 58,
        "ctrl" | "control" => 59,
        "f5" => 96,
        "f6" => 97,
        "f7" => 98,
        "f3" => 99,
        "f8" => 100,
        "f9" => 101,
        "f11" => 103,
        "f10" => 109,
        "f12" => 111,
        "home" => 115,
        "page_up" | "pageup" => 116,
        "forward_delete" | "forwarddelete" => 117,
        "f4" => 118,
        "end" => 119,
        "f2" => 120,
        "page_down" | "pagedown" => 121,
        "f1" => 122,
        "left" | "arrow_left" | "arrowleft" => 123,
        "right" | "arrow_right" | "arrowright" => 124,
        "down" | "arrow_down" | "arrowdown" => 125,
        "up" | "arrow_up" | "arrowup" => 126,
        _ => return None,
    })
}

fn modifier_flag(token: &str) -> Option<u64> {
    match token.trim().to_ascii_lowercase().as_str() {
        "cmd" | "command" | "meta" | "super" | "⌘" => Some(K_CG_EVENT_FLAG_MASK_COMMAND),
        "shift" | "⇧" => Some(K_CG_EVENT_FLAG_MASK_SHIFT),
        "opt" | "option" | "alt" | "⌥" => Some(K_CG_EVENT_FLAG_MASK_ALTERNATE),
        "ctrl" | "control" | "⌃" => Some(K_CG_EVENT_FLAG_MASK_CONTROL),
        _ => None,
    }
}

fn post_key_with_flags(keycode: u16, flags: u64) -> Result<()> {
    let down = CfRef::from_owned(unsafe { CGEventCreateKeyboardEvent(ptr::null(), keycode, true) })
        .context("CGEventCreateKeyboardEvent(down) returned null")?;
    let up = CfRef::from_owned(unsafe { CGEventCreateKeyboardEvent(ptr::null(), keycode, false) })
        .context("CGEventCreateKeyboardEvent(up) returned null")?;
    unsafe {
        if flags != 0 {
            CGEventSetFlags(down.as_ptr(), flags);
            CGEventSetFlags(up.as_ptr(), flags);
        }
        CGEventPost(K_CG_HID_EVENT_TAP, down.as_ptr());
    }
    thread::sleep(Duration::from_millis(12));
    unsafe {
        CGEventPost(K_CG_HID_EVENT_TAP, up.as_ptr());
    }
    Ok(())
}

fn post_unicode_chunk(utf16: &[u16]) -> Result<()> {
    if utf16.is_empty() {
        return Ok(());
    }
    let down = CfRef::from_owned(unsafe { CGEventCreateKeyboardEvent(ptr::null(), 0, true) })
        .context("CGEventCreateKeyboardEvent(unicode down) returned null")?;
    let up = CfRef::from_owned(unsafe { CGEventCreateKeyboardEvent(ptr::null(), 0, false) })
        .context("CGEventCreateKeyboardEvent(unicode up) returned null")?;
    unsafe {
        CGEventKeyboardSetUnicodeString(down.as_ptr(), utf16.len(), utf16.as_ptr());
        CGEventKeyboardSetUnicodeString(up.as_ptr(), utf16.len(), utf16.as_ptr());
        CGEventPost(K_CG_HID_EVENT_TAP, down.as_ptr());
    }
    thread::sleep(Duration::from_millis(5));
    unsafe {
        CGEventPost(K_CG_HID_EVENT_TAP, up.as_ptr());
    }
    thread::sleep(Duration::from_millis(5));
    Ok(())
}

const MAX_UNICODE_CHUNK_UNITS: usize = 20;
const KEYCODE_RETURN: u16 = 36;
const KEYCODE_TAB: u16 = 48;

#[derive(Debug, Clone, PartialEq, Eq)]
enum TypeTextSegment {
    Unicode(Vec<u16>),
    Key(u16),
}

/// Splits text into UTF-16 Unicode chunks (at most 20 code units each) and special
/// key events, normalizing `\r\n`, standalone `\r`, and `\n` to a single Return press
/// (keycode 36) and `\t` to Tab (keycode 48).
fn segment_type_text(text: &str) -> Vec<TypeTextSegment> {
    let mut segments = Vec::new();
    let mut chunk: Vec<u16> = Vec::with_capacity(MAX_UNICODE_CHUNK_UNITS);
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                if !chunk.is_empty() {
                    segments.push(TypeTextSegment::Unicode(std::mem::take(&mut chunk)));
                }
                segments.push(TypeTextSegment::Key(KEYCODE_RETURN));
            }
            '\n' => {
                if !chunk.is_empty() {
                    segments.push(TypeTextSegment::Unicode(std::mem::take(&mut chunk)));
                }
                segments.push(TypeTextSegment::Key(KEYCODE_RETURN));
            }
            '\t' => {
                if !chunk.is_empty() {
                    segments.push(TypeTextSegment::Unicode(std::mem::take(&mut chunk)));
                }
                segments.push(TypeTextSegment::Key(KEYCODE_TAB));
            }
            other => {
                let mut buf = [0u16; 2];
                let encoded = other.encode_utf16(&mut buf);
                if chunk.len() + encoded.len() > MAX_UNICODE_CHUNK_UNITS {
                    segments.push(TypeTextSegment::Unicode(std::mem::take(&mut chunk)));
                }
                chunk.extend_from_slice(encoded);
            }
        }
    }
    if !chunk.is_empty() {
        segments.push(TypeTextSegment::Unicode(chunk));
    }
    segments
}

fn execute_keyboard_sync(req: KeyboardRequest) -> Result<String> {
    if !unsafe { AXIsProcessTrusted() } {
        bail!(
            "Accessibility permission is required to control the keyboard. Open {} and enable Polaris.",
            ACCESSIBILITY_SETTINGS_URL
        );
    }

    match req {
        KeyboardRequest::TypeText { text } => {
            for segment in segment_type_text(&text) {
                match segment {
                    TypeTextSegment::Unicode(units) => post_unicode_chunk(&units)?,
                    TypeTextSegment::Key(keycode) => post_key_with_flags(keycode, 0)?,
                }
            }
            Ok(format!("Typed {} characters", text.chars().count()))
        }
        KeyboardRequest::KeyPress { key, modifiers } => {
            let mut flags = 0u64;
            for m in &modifiers {
                let flag = modifier_flag(m)
                    .ok_or_else(|| anyhow!("Unsupported modifier key '{m}'"))?;
                flags |= flag;
            }
            let keycode = lookup_macos_keycode(&key)
                .ok_or_else(|| anyhow!("Unsupported key name '{key}'"))?;
            post_key_with_flags(keycode, flags)?;
            if modifiers.is_empty() {
                Ok(format!("Pressed key '{key}'"))
            } else {
                Ok(format!("Pressed {}+{key}", modifiers.join("+")))
            }
        }
        KeyboardRequest::Hotkey { keys } => {
            if keys.is_empty() {
                bail!("hotkey requires at least one key");
            }
            let mut flags = 0u64;
            let mut primary_key: Option<String> = None;
            for token in &keys {
                if let Some(flag) = modifier_flag(token) {
                    flags |= flag;
                } else {
                    if primary_key.is_some() {
                        bail!(
                            "hotkey accepts modifiers plus one primary key; got extra key '{token}'"
                        );
                    }
                    primary_key = Some(token.clone());
                }
            }
            let primary = primary_key.unwrap_or_else(|| keys[keys.len() - 1].clone());
            let keycode = lookup_macos_keycode(&primary)
                .ok_or_else(|| anyhow!("Unsupported hotkey key '{primary}'"))?;
            post_key_with_flags(keycode, flags)?;
            Ok(format!("Pressed hotkey {}", keys.join("+")))
        }
    }
}

struct TapCallbackState {
    flag: EmergencyStopFlag,
    tap_port: usize,
}

extern "C" fn emergency_stop_tap_callback(
    _proxy: CFTypeRef,
    event_type: u32,
    event: CFTypeRef,
    user_info: *mut c_void,
) -> CFTypeRef {
    if user_info.is_null() {
        return event;
    }
    let state = unsafe { &*(user_info as *const TapCallbackState) };
    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT
        || event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT
    {
        if state.tap_port != 0 {
            unsafe {
                CGEventTapEnable(state.tap_port as CFTypeRef, true);
            }
        }
        return event;
    }
    if event_type == K_CG_EVENT_KEY_DOWN && !event.is_null() {
        let keycode = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) };
        let flags = unsafe { CGEventGetFlags(event) };
        let has_cmd = (flags & K_CG_EVENT_FLAG_MASK_COMMAND) != 0;
        let has_shift = (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0;
        if keycode == KEYCODE_ESCAPE && has_cmd && has_shift {
            state.flag.trigger();
        }
    }
    event
}

struct EmergencyStopMonitor {
    stopped: Arc<AtomicBool>,
    run_loop: Arc<Mutex<Option<usize>>>,
    handle: Option<JoinHandle<()>>,
}

impl EmergencyStopMonitor {
    fn stop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Ok(guard) = self.run_loop.lock() {
            if let Some(rl_addr) = *guard {
                unsafe {
                    CFRunLoopStop(rl_addr as CFTypeRef);
                }
            }
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for EmergencyStopMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct MacOsBackend {
    monitor: Mutex<Option<EmergencyStopMonitor>>,
}

impl MacOsBackend {
    pub fn new() -> Self {
        Self {
            monitor: Mutex::new(None),
        }
    }

    fn stop_monitor(&self) {
        if let Ok(mut guard) = self.monitor.lock() {
            if let Some(mut mon) = guard.take() {
                mon.stop();
            }
        }
    }
}

#[async_trait]
impl DesktopBackend for MacOsBackend {
    async fn permission_status(&self) -> Result<PermissionStatus> {
        let (screen_recording, accessibility) = tokio::task::spawn_blocking(|| unsafe {
            (CGPreflightScreenCaptureAccess(), AXIsProcessTrusted())
        })
        .await
        .context("Failed to probe macOS permissions")?;

        let mut guidance = Vec::new();
        if !screen_recording {
            guidance.push(format!(
                "Grant Screen Recording permission in System Settings: {}",
                SCREEN_RECORDING_SETTINGS_URL
            ));
        }
        if !accessibility {
            guidance.push(format!(
                "Grant Accessibility permission in System Settings: {}",
                ACCESSIBILITY_SETTINGS_URL
            ));
        }
        if guidance.is_empty() {
            guidance.push("Screen Recording and Accessibility permissions are granted.".into());
        }

        Ok(PermissionStatus {
            platform: "macos".into(),
            supported: true,
            screen_recording,
            accessibility,
            screen_recording_settings_url: SCREEN_RECORDING_SETTINGS_URL.into(),
            accessibility_settings_url: ACCESSIBILITY_SETTINGS_URL.into(),
            guidance,
        })
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>> {
        tokio::task::spawn_blocking(list_displays_sync)
            .await
            .context("Failed to join display enumeration task")?
    }

    async fn list_apps_and_windows(&self) -> Result<Vec<AppInfo>> {
        list_apps_and_windows_impl().await
    }

    async fn capture_screenshot(&self, request: ScreenshotRequest) -> Result<ScreenshotResult> {
        let screen_ok = tokio::task::spawn_blocking(|| unsafe { CGPreflightScreenCaptureAccess() })
            .await
            .unwrap_or(false);
        if !screen_ok {
            bail!(
                "Screen Recording permission is required to capture screenshots. Open {} and enable Polaris.",
                SCREEN_RECORDING_SETTINGS_URL
            );
        }

        let displays = self.list_displays().await?;
        let display = select_display(&displays, request.display_id)
            .cloned()
            .ok_or_else(|| anyhow!("No active macOS displays found"))?;
        let display_index_1based = displays
            .iter()
            .position(|d| d.id == display.id)
            .map(|i| i + 1)
            .unwrap_or(1);

        let temp = tempfile::Builder::new()
            .prefix("polaris-cu-")
            .suffix(".png")
            .tempfile()
            .context("Failed to create temporary screenshot file")?;
        let temp_path = temp.path().to_path_buf();

        let mut args: Vec<String> = vec!["-x".into(), "-t".into(), "png".into()];
        if let Some(region) = request.region {
            let x = region.x.round() as i64;
            let y = region.y.round() as i64;
            let w = region.width.round().max(1.0) as i64;
            let h = region.height.round().max(1.0) as i64;
            args.push("-R".into());
            args.push(format!("{x},{y},{w},{h}"));
        } else if displays.len() > 1 || request.display_id.is_some() {
            args.push("-D".into());
            args.push(display_index_1based.to_string());
        }
        let temp_path_str = temp_path
            .to_str()
            .context("Temporary screenshot path is not valid UTF-8")?
            .to_owned();
        args.push(temp_path_str);
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();

        let output =
            run_command_with_timeout("/usr/sbin/screencapture", &arg_refs, SCREENCAPTURE_TIMEOUT)
                .await
                .context("Failed to invoke /usr/sbin/screencapture")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "screencapture failed with status {}: {}",
                output.status,
                stderr.trim()
            );
        }

        let frontmost_app = self
            .list_apps_and_windows()
            .await
            .ok()
            .and_then(|apps| apps.into_iter().find(|a| a.frontmost).map(|a| a.name));

        let max_width = request.max_width;
        let quality = request.quality;
        let (attachment, image_width, image_height) =
            tokio::task::spawn_blocking(move || -> Result<_> {
                let img = image::open(&temp_path)
                    .with_context(|| format!("Failed to decode screenshot {}", temp_path.display()))?;
                encode_resized_jpeg(img, max_width, quality)
            })
            .await
            .context("Failed to join screenshot encoding task")??;
        drop(temp);

        let summary = format_screenshot_summary(
            image_width,
            image_height,
            &display,
            request.region,
            frontmost_app.as_deref(),
        );

        Ok(ScreenshotResult {
            image: attachment,
            summary,
            image_width,
            image_height,
            display,
            region: request.region,
            frontmost_app,
        })
    }

    async fn inspect_ui_tree(
        &self,
        app_name: Option<String>,
        pid: Option<i32>,
        max_depth: u32,
        max_nodes: u32,
    ) -> Result<UiTreeResult> {
        let displays = self.list_displays().await.unwrap_or_default();
        let apps = self.list_apps_and_windows().await.unwrap_or_default();

        let (target_pid, resolved_name, bundle_id) = if let Some(explicit_pid) = pid {
            let found = apps.iter().find(|a| a.pid == explicit_pid);
            (
                explicit_pid,
                found
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| format!("PID {explicit_pid}")),
                found.and_then(|a| a.bundle_id.clone()),
            )
        } else if let Some(name) = app_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let found = apps
                .iter()
                .find(|a| {
                    crate::config::app_names_match(&a.name, name)
                        || a.bundle_id
                            .as_deref()
                            .is_some_and(|b| b.eq_ignore_ascii_case(name))
                })
                .ok_or_else(|| anyhow!("Running application '{name}' was not found"))?;
            (found.pid, found.name.clone(), found.bundle_id.clone())
        } else if let Some(front) = apps.iter().find(|a| a.frontmost) {
            (front.pid, front.name.clone(), front.bundle_id.clone())
        } else if let Some(fpid) = tokio::task::spawn_blocking(focused_application_pid_ax)
            .await
            .ok()
            .flatten()
        {
            (fpid, format!("PID {fpid}"), None)
        } else {
            bail!("Unable to determine target application for ui_tree");
        };

        tokio::task::spawn_blocking(move || {
            inspect_ui_tree_sync(
                target_pid,
                resolved_name,
                bundle_id,
                max_depth,
                max_nodes,
                &displays,
            )
        })
        .await
        .context("Failed to join ui_tree inspection task")?
    }

    async fn mouse_action(&self, request: MouseRequest) -> Result<String> {
        tokio::task::spawn_blocking(move || execute_mouse_sync(request))
            .await
            .context("Failed to join mouse_action task")?
    }

    async fn keyboard_action(&self, request: KeyboardRequest) -> Result<String> {
        tokio::task::spawn_blocking(move || execute_keyboard_sync(request))
            .await
            .context("Failed to join keyboard_action task")?
    }

    async fn focus_app(&self, request: FocusAppRequest) -> Result<String> {
        let bundle_id = match request.bundle_id {
            Some(raw) => Some(validate_focus_target_identifier(&raw, "bundle_id")?),
            None => None,
        };
        let app_name = match request.app_name {
            Some(raw) => Some(validate_focus_target_identifier(&raw, "app_name")?),
            None => None,
        };
        let (flag, target, label) = match (bundle_id, app_name) {
            (Some(_), Some(_)) => {
                bail!("focus_app accepts either app_name or bundle_id, not both");
            }
            (Some(bundle_id), None) => ("-b", bundle_id.clone(), format!("bundle '{bundle_id}'")),
            (None, Some(app_name)) => ("-a", app_name.clone(), format!("application '{app_name}'")),
            (None, None) => bail!("focus_app requires either app_name or bundle_id"),
        };

        let output =
            run_command_with_timeout("/usr/bin/open", &[flag, target.as_str()], OPEN_APP_TIMEOUT)
                .await
                .context("Failed to execute /usr/bin/open")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "Failed to focus {label}: {}",
                if stderr.trim().is_empty() {
                    output.status.to_string()
                } else {
                    stderr.trim().to_owned()
                }
            );
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
        Ok(format!("Focused {label}"))
    }

    fn start_emergency_stop_monitor(
        &self,
        flag: EmergencyStopFlag,
        hotkey: EmergencyStopHotkey,
    ) -> Result<bool> {
        self.stop_monitor();
        if hotkey == EmergencyStopHotkey::Disabled {
            return Ok(false);
        }
        // Gracefully degrade when Accessibility permission is not yet granted.
        if !unsafe { AXIsProcessTrusted() } {
            return Ok(false);
        }

        let stopped = Arc::new(AtomicBool::new(false));
        let run_loop = Arc::new(Mutex::new(None::<usize>));
        let stopped_bg = Arc::clone(&stopped);
        let run_loop_bg = Arc::clone(&run_loop);

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();

        let handle = thread::Builder::new()
            .name("polaris-cu-estop".into())
            .spawn(move || {
                let mut state = Box::new(TapCallbackState { flag, tap_port: 0 });
                let state_ptr: *mut TapCallbackState = &mut *state;
                let mask: u64 = 1u64 << K_CG_EVENT_KEY_DOWN;
                let tap_ptr = unsafe {
                    CGEventTapCreate(
                        K_CG_HID_EVENT_TAP,
                        K_CG_HEAD_INSERT_EVENT_TAP,
                        K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                        mask,
                        emergency_stop_tap_callback,
                        state_ptr.cast(),
                    )
                };
                let Some(tap) = CfRef::from_owned(tap_ptr) else {
                    let _ = ready_tx.send(false);
                    return;
                };
                state.tap_port = tap.as_ptr() as usize;

                let source_ptr =
                    unsafe { CFMachPortCreateRunLoopSource(ptr::null(), tap.as_ptr(), 0) };
                let Some(source) = CfRef::from_owned(source_ptr) else {
                    unsafe {
                        CFMachPortInvalidate(tap.as_ptr());
                    }
                    let _ = ready_tx.send(false);
                    return;
                };

                let rl = unsafe { CFRunLoopGetCurrent() };
                unsafe {
                    CFRunLoopAddSource(rl, source.as_ptr(), kCFRunLoopCommonModes);
                    CGEventTapEnable(tap.as_ptr(), true);
                }

                if let Ok(mut guard) = run_loop_bg.lock() {
                    *guard = Some(rl as usize);
                }
                let _ = ready_tx.send(true);

                if !stopped_bg.load(Ordering::Acquire) {
                    unsafe {
                        CFRunLoopRun();
                    }
                }

                if let Ok(mut guard) = run_loop_bg.lock() {
                    *guard = None;
                }
                unsafe {
                    CGEventTapEnable(tap.as_ptr(), false);
                    CFRunLoopRemoveSource(rl, source.as_ptr(), kCFRunLoopCommonModes);
                    CFMachPortInvalidate(tap.as_ptr());
                }
                drop(source);
                drop(tap);
                drop(state);
            })
            .context("Failed to spawn emergency stop monitor thread")?;

        let started = ready_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or(false);
        if started {
            if let Ok(mut guard) = self.monitor.lock() {
                *guard = Some(EmergencyStopMonitor {
                    stopped,
                    run_loop,
                    handle: Some(handle),
                });
            }
            Ok(true)
        } else {
            let _ = handle.join();
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lsappinfo_list_entries() {
        let sample = r#"
 1) "Finder" ASN:0x0-0x1001: 
    bundleID="com.apple.finder"
    pid = 512 token=[sess=100015 pid=512]
 2) "Safari" ASN:0x0-0x2002: (in front) 
    bundleID="com.apple.Safari"
    pid = 1234 token=[sess=100015 pid=1234]
 3) "NoBundle" ASN:0x0-0x3003: 
    bundleID=[ NULL ] 
    pid = 9999 token=[sess=100015 pid=9999]
"#;
        let parsed = parse_lsappinfo_list(sample);
        assert_eq!(parsed.len(), 3);
        let safari = parsed.get(&1234).unwrap();
        assert_eq!(safari.name, "Safari");
        assert_eq!(safari.bundle_id.as_deref(), Some("com.apple.Safari"));
        assert!(safari.frontmost);
        let nobundle = parsed.get(&9999).unwrap();
        assert_eq!(nobundle.bundle_id, None);
        assert!(!nobundle.frontmost);
    }

    #[test]
    fn keycode_table_covers_core_keys() {
        assert_eq!(lookup_macos_keycode("a"), Some(0));
        assert_eq!(lookup_macos_keycode("return"), Some(36));
        assert_eq!(lookup_macos_keycode("enter"), Some(36));
        assert_eq!(lookup_macos_keycode("tab"), Some(48));
        assert_eq!(lookup_macos_keycode("space"), Some(49));
        assert_eq!(lookup_macos_keycode("delete"), Some(51));
        assert_eq!(lookup_macos_keycode("escape"), Some(53));
        assert_eq!(lookup_macos_keycode("left"), Some(123));
        assert_eq!(lookup_macos_keycode("right"), Some(124));
        assert_eq!(lookup_macos_keycode("down"), Some(125));
        assert_eq!(lookup_macos_keycode("up"), Some(126));
        assert_eq!(lookup_macos_keycode("f1"), Some(122));
        assert_eq!(lookup_macos_keycode("f12"), Some(111));
        assert_eq!(lookup_macos_keycode("unknown_key_xyz"), None);
    }

    #[test]
    fn sanitize_ax_value_redacts_secure_text_fields() {
        assert_eq!(
            sanitize_ax_value("AXSecureTextField", None, Some("s3cr3t".into())),
            Some("[REDACTED]".into())
        );
        assert_eq!(
            sanitize_ax_value("AXSecureTextField", None, Some(String::new())),
            None
        );
        assert_eq!(sanitize_ax_value("AXSecureTextField", None, None), None);
        assert_eq!(
            sanitize_ax_value(
                "AXTextField",
                Some("AXSecureTextField"),
                Some("hunter2".into())
            ),
            Some("[REDACTED]".into())
        );
        assert_eq!(
            sanitize_ax_value("AXTextField", Some("AXSecureTextField"), Some(String::new())),
            None
        );
        assert_eq!(
            sanitize_ax_value("AXTextField", None, Some("visible text".into())),
            Some("visible text".into())
        );
    }

    #[test]
    fn segment_type_text_normalizes_crlf_and_cr_to_single_return() {
        let u = |s: &str| TypeTextSegment::Unicode(s.encode_utf16().collect());

        assert_eq!(
            segment_type_text("a\r\nb"),
            vec![u("a"), TypeTextSegment::Key(KEYCODE_RETURN), u("b")]
        );
        assert_eq!(
            segment_type_text("a\rb"),
            vec![u("a"), TypeTextSegment::Key(KEYCODE_RETURN), u("b")]
        );
        assert_eq!(
            segment_type_text("a\nb"),
            vec![u("a"), TypeTextSegment::Key(KEYCODE_RETURN), u("b")]
        );
        assert_eq!(
            segment_type_text("\r\n\r\n"),
            vec![
                TypeTextSegment::Key(KEYCODE_RETURN),
                TypeTextSegment::Key(KEYCODE_RETURN),
            ]
        );
        assert_eq!(
            segment_type_text("\r\r\n"),
            vec![
                TypeTextSegment::Key(KEYCODE_RETURN),
                TypeTextSegment::Key(KEYCODE_RETURN),
            ]
        );
        assert_eq!(
            segment_type_text("hi\tthere\r\nline2"),
            vec![
                u("hi"),
                TypeTextSegment::Key(KEYCODE_TAB),
                u("there"),
                TypeTextSegment::Key(KEYCODE_RETURN),
                u("line2"),
            ]
        );
        // Ensure no raw CR (0x000D) ever leaks into Unicode chunks.
        for seg in segment_type_text("line1\r\nline2\rline3\n") {
            if let TypeTextSegment::Unicode(units) = seg {
                assert!(!units.contains(&0x000D));
                assert!(!units.contains(&0x000A));
            }
        }
        // Chunking respects 20 UTF-16 code units without splitting surrogate pairs.
        let emojis = "😀".repeat(12); // 24 UTF-16 code units
        let segs = segment_type_text(&emojis);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0], u(&"😀".repeat(10)));
        assert_eq!(segs[1], u(&"😀".repeat(2)));
    }

    #[tokio::test]
    async fn run_command_with_timeout_enforces_deadline_and_null_stdin() {
        // /bin/cat exits immediately when stdin is Stdio::null() instead of hanging.
        let out = run_command_with_timeout("/bin/cat", &[], Duration::from_secs(2))
            .await
            .expect("/bin/cat with null stdin must exit promptly");
        assert!(out.status.success());
        assert!(out.stdout.is_empty());

        // /bin/sleep 30 must time out promptly and kill the child on drop.
        let started = std::time::Instant::now();
        let err = run_command_with_timeout("/bin/sleep", &["30"], Duration::from_millis(80))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn macos_focus_app_rejects_mixed_targets_and_unsafe_identifiers() {
        let backend = MacOsBackend::new();
        assert!(backend
            .focus_app(FocusAppRequest {
                app_name: Some("Safari".into()),
                bundle_id: Some("com.apple.Safari".into()),
            })
            .await
            .is_err());
        assert!(backend
            .focus_app(FocusAppRequest {
                app_name: Some("/Applications/Safari.app".into()),
                bundle_id: None,
            })
            .await
            .is_err());
        assert!(backend
            .focus_app(FocusAppRequest {
                app_name: None,
                bundle_id: Some("-a".into()),
            })
            .await
            .is_err());
    }
}
