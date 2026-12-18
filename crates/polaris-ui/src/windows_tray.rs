//! Native Windows system tray (notification area) support for background
//! execution when the main window is closed.

use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use tao::event_loop::EventLoopProxy;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, LoadIconW, PostMessageW, RegisterClassW, SetForegroundWindow, TrackPopupMenu,
    IDI_APPLICATION, MF_SEPARATOR, MF_STRING, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_COMMAND,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_USER, WNDCLASSW,
};

use crate::DesktopEvent;

const TRAY_CALLBACK_MSG: u32 = WM_USER + 1;
const TRAY_ICON_ID: u32 = 1;
const CMD_OPEN: usize = 1001;
const CMD_QUIT: usize = 1002;

static TRAY_PROXY: OnceLock<EventLoopProxy<DesktopEvent>> = OnceLock::new();

pub(crate) struct WindowsTray {
    hwnd: HWND,
    nid: NOTIFYICONDATAW,
}

impl WindowsTray {
    pub(crate) fn install(proxy: EventLoopProxy<DesktopEvent>) -> Option<Self> {
        let _ = TRAY_PROXY.set(proxy);
        unsafe {
            let hinstance = GetModuleHandleW(null());
            let class_name = wide_null("PolarisTrayWindowClass");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_wnd_proc),
                hInstance: hinstance,
                lpszClassName: class_name.as_ptr(),
                ..zeroed()
            };
            let _ = RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                wide_null("PolarisTray").as_ptr(),
                0,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                hinstance,
                null(),
            );
            if hwnd.is_null() {
                return None;
            }

            let mut nid: NOTIFYICONDATAW = zeroed();
            nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = TRAY_ICON_ID;
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
            nid.uCallbackMessage = TRAY_CALLBACK_MSG;
            nid.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
            let tip = wide_null("Polaris — Running in Background");
            let len = tip.len().min(nid.szTip.len());
            nid.szTip[..len].copy_from_slice(&tip[..len]);

            if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
                let _ = DestroyWindow(hwnd);
                return None;
            }
            Some(Self { hwnd, nid })
        }
    }

    pub(crate) fn remove(&self) {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.nid);
        }
    }
}

impl Drop for WindowsTray {
    fn drop(&mut self) {
        self.remove();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        TRAY_CALLBACK_MSG => {
            let mouse_msg = (lparam & 0xffff) as u32;
            match mouse_msg {
                WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                    if let Some(proxy) = TRAY_PROXY.get() {
                        let _ = proxy.send_event(DesktopEvent::ShowWindow);
                    }
                }
                WM_RBUTTONUP => {
                    show_context_menu(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            let cmd = wparam & 0xffff;
            if let Some(proxy) = TRAY_PROXY.get() {
                match cmd {
                    CMD_OPEN => {
                        let _ = proxy.send_event(DesktopEvent::ShowWindow);
                    }
                    CMD_QUIT => {
                        let _ = proxy.send_event(DesktopEvent::QuitApp);
                    }
                    _ => {}
                }
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn show_context_menu(hwnd: HWND) {
    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_OPEN,
        wide_null("Open Polaris").as_ptr(),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        CMD_QUIT,
        wide_null("Quit Polaris").as_ptr(),
    );
    let mut pt: POINT = zeroed();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(
        menu,
        TPM_LEFTALIGN | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        null(),
    );
    let _ = PostMessageW(hwnd, WM_NULL, 0, 0);
    let _ = DestroyMenu(menu);
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
