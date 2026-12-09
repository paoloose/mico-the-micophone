//! A top-level Win32 window a plugin editor embeds into (CLAP's `win32` window API), the
//! Windows counterpart of `x11_window`: the same small interface.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::sync::Once;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetWindowLongPtrW, MSG, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_RESTORE, SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WM_CLOSE,
    WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
};

const STYLE: u32 = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn class_name() -> Vec<u16> {
    wide("MicoPluginWindow")
}

/// Closing the window only marks it closed (in the `Cell` its user data points to); the
/// editor is torn down by its owner, plugin first, then the window.
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_CLOSE {
        // SAFETY: the user data is the `closed` cell of the HostWindow that owns `hwnd`; it
        // outlives the window (Drop destroys the window first).
        unsafe {
            let closed = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Cell<bool>;
            if let Some(c) = closed.as_ref() {
                c.set(true);
            }
        }
        return 0;
    }
    // SAFETY: default handling of a message for our own window.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The outer size of a window whose inside is `width` × `height`.
fn outer(width: u32, height: u32) -> (i32, i32) {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: width.max(1) as i32,
        bottom: height.max(1) as i32,
    };
    // SAFETY: a valid RECT to adjust.
    unsafe { AdjustWindowRectEx(&mut r, STYLE, 0, 0) };
    (r.right - r.left, r.bottom - r.top)
}

/// Resizes window `hwnd` (one of ours) so its inside is `width` × `height`.
pub(crate) fn resize(hwnd: u64, width: u32, height: u32) {
    let (w, h) = outer(width, height);
    // SAFETY: one of our windows; only its size changes.
    unsafe {
        SetWindowPos(
            hwnd as usize as HWND,
            std::ptr::null_mut(),
            0,
            0,
            w,
            h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

pub(crate) struct HostWindow {
    hwnd: HWND,
    closed: Box<Cell<bool>>,
}

impl HostWindow {
    pub(crate) fn open(title: &str, width: u32, height: u32) -> Result<Self, String> {
        static REGISTER: Once = Once::new();
        let class = class_name();
        // SAFETY: Win32 calls on the host's main thread; every handle is checked.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            REGISTER.call_once(|| {
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance,
                    lpszClassName: class.as_ptr(),
                    // SAFETY: an all-zero WNDCLASSW is valid for the remaining fields.
                    ..std::mem::zeroed()
                };
                RegisterClassW(&wc);
            });
            let (w, h) = outer(width, height);
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                wide(title).as_ptr(),
                STYLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                w,
                h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err(format!(
                    "cannot open a window for the plugin editor: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let closed = Box::new(Cell::new(false));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*closed as *const Cell<bool> as isize);
            ShowWindow(hwnd, SW_SHOW);
            Ok(Self { hwnd, closed })
        }
    }

    /// The window handle the plugin embeds into.
    pub(crate) fn id(&self) -> u64 {
        self.hwnd as u64
    }

    pub(crate) fn resize(&self, width: u32, height: u32) {
        resize(self.hwnd as u64, width, height);
    }

    pub(crate) fn raise(&self) {
        // SAFETY: our own window.
        unsafe {
            ShowWindow(self.hwnd, SW_RESTORE);
            SetForegroundWindow(self.hwnd);
        }
    }

    /// Handles pending window messages of this thread (the plugin's child windows included).
    /// True when the window was closed.
    pub(crate) fn idle(&mut self) -> bool {
        // SAFETY: a standard message loop on the thread that owns the windows.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        self.closed.get()
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        // SAFETY: our own window, destroyed once; its user data goes after it.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
        }
    }
}
