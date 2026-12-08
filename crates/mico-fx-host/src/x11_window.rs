//! A top-level X11 window that hosts a plugin's editor (embedded with XEmbed), on the effects
//! host's main thread. Used by CLAP editors; the VST3 editor (`vst3::editor`) has its own,
//! because its run loop owns the display connection.

use std::ffi::{CString, c_int, c_long};
use std::ptr;
use std::sync::Once;

use x11_dl::xlib;

// XEmbed protocol messages. This window is the embedder.
const EMBEDDED_NOTIFY: c_long = 0;
const WINDOW_ACTIVATE: c_long = 1;
const WINDOW_DEACTIVATE: c_long = 2;
const REQUEST_FOCUS: c_long = 3;
const FOCUS_IN: c_long = 4;
const FOCUS_OUT: c_long = 5;

/// Xlib's default error handler exits the process: one plugin editor's X error would take
/// down every plugin of the effects host (and its audio). Log it instead. Process-wide, so it
/// covers the connections plugins open themselves.
pub(crate) fn keep_running_on_x_errors(x11: &xlib::Xlib) {
    static ONCE: Once = Once::new();
    unsafe extern "C" fn on_error(_d: *mut xlib::Display, e: *mut xlib::XErrorEvent) -> c_int {
        // SAFETY: Xlib passes a valid event.
        let e = unsafe { &*e };
        eprintln!(
            "mico-fx-host: X error in a plugin editor (code {}, request {}.{}); ignored",
            e.error_code, e.request_code, e.minor_code
        );
        0
    }
    ONCE.call_once(|| {
        // SAFETY: installing a handler is allowed at any time; it is a plain function.
        unsafe { (x11.XSetErrorHandler)(Some(on_error)) };
    });
}

pub(crate) struct HostWindow {
    x11: xlib::Xlib,
    display: *mut xlib::Display,
    window: xlib::Window,
    protocols: xlib::Atom,
    close: xlib::Atom,
    xembed: xlib::Atom,
    xembed_info: xlib::Atom,
    child: xlib::Window,
    focused: bool,
}

impl HostWindow {
    pub(crate) fn open(title: &str, width: u32, height: u32) -> Result<Self, String> {
        // SAFETY: X11 calls on the host's main thread with a connection of our own.
        unsafe {
            let x11 = xlib::Xlib::open().map_err(|err| err.to_string())?;
            keep_running_on_x_errors(&x11);
            let display = (x11.XOpenDisplay)(ptr::null());
            if display.is_null() {
                return Err("the plugin editor needs an X11 or XWayland display".into());
            }
            let root = (x11.XDefaultRootWindow)(display);
            let window = (x11.XCreateSimpleWindow)(
                display,
                root,
                0,
                0,
                width.max(1),
                height.max(1),
                0,
                0,
                0,
            );
            if window == 0 {
                (x11.XCloseDisplay)(display);
                return Err("could not create the plugin editor window".into());
            }
            let title = CString::new(title).unwrap_or_else(|_| CString::from(c"Plugin — Mico"));
            (x11.XStoreName)(display, window, title.as_ptr());
            let mut close = (x11.XInternAtom)(display, c"WM_DELETE_WINDOW".as_ptr(), 0);
            (x11.XSetWMProtocols)(display, window, &mut close, 1);
            let protocols = (x11.XInternAtom)(display, c"WM_PROTOCOLS".as_ptr(), 0);
            let xembed = (x11.XInternAtom)(display, c"_XEMBED".as_ptr(), 0);
            let xembed_info = (x11.XInternAtom)(display, c"_XEMBED_INFO".as_ptr(), 0);
            (x11.XSelectInput)(
                display,
                window,
                xlib::FocusChangeMask | xlib::StructureNotifyMask | xlib::SubstructureNotifyMask,
            );
            (x11.XMapRaised)(display, window);
            (x11.XSync)(display, 0);
            Ok(Self {
                x11,
                display,
                window,
                protocols,
                close,
                xembed,
                xembed_info,
                child: 0,
                focused: false,
            })
        }
    }

    /// The X11 window id the plugin embeds into.
    pub(crate) fn id(&self) -> u64 {
        self.window
    }

    pub(crate) fn resize(&self, width: u32, height: u32) {
        // SAFETY: the window belongs to this open display.
        unsafe {
            (self.x11.XResizeWindow)(self.display, self.window, width.max(1), height.max(1));
            (self.x11.XFlush)(self.display);
        }
    }

    pub(crate) fn raise(&self) {
        // SAFETY: the window belongs to this open display.
        unsafe {
            (self.x11.XMapRaised)(self.display, self.window);
            (self.x11.XFlush)(self.display);
        }
    }

    fn send_xembed(&self, message: c_long, data: c_long) {
        if self.child == 0 {
            return;
        }
        let mut event = xlib::XEvent {
            client_message: xlib::XClientMessageEvent {
                type_: xlib::ClientMessage,
                serial: 0,
                send_event: xlib::True,
                display: self.display,
                window: self.child,
                message_type: self.xembed,
                format: 32,
                data: [xlib::CurrentTime as c_long, message, 0, data, 0].into(),
            },
        };
        // SAFETY: an XEmbed message over the live connection to the embedded child.
        unsafe {
            (self.x11.XSendEvent)(self.display, self.child, xlib::False, 0, &mut event);
            (self.x11.XFlush)(self.display);
        }
    }

    fn embeds(&self, child: xlib::Window) -> bool {
        let (mut actual, mut format, mut count, mut remaining) = (0, 0, 0, 0);
        let mut data = ptr::null_mut();
        // SAFETY: valid outputs; Xlib allocates the property value.
        unsafe {
            let status = (self.x11.XGetWindowProperty)(
                self.display,
                child,
                self.xembed_info,
                0,
                2,
                xlib::False,
                self.xembed_info,
                &mut actual,
                &mut format,
                &mut count,
                &mut remaining,
                &mut data,
            );
            if !data.is_null() {
                (self.x11.XFree)(data.cast());
            }
            status == i32::from(xlib::Success)
                && actual == self.xembed_info
                && format == 32
                && count >= 2
        }
    }

    /// Handles pending window events. True when the window was closed.
    pub(crate) fn idle(&mut self) -> bool {
        // SAFETY: events read from this window's display on the main thread.
        unsafe {
            while (self.x11.XPending)(self.display) > 0 {
                let mut event = std::mem::zeroed::<xlib::XEvent>();
                (self.x11.XNextEvent)(self.display, &mut event);
                match event.get_type() {
                    xlib::ClientMessage => {
                        let m = event.client_message;
                        if m.window == self.window && m.format == 32 {
                            if m.message_type == self.protocols
                                && m.data.get_long(0) as xlib::Atom == self.close
                            {
                                return true;
                            }
                            if m.message_type == self.xembed
                                && m.data.get_long(1) == REQUEST_FOCUS
                                && self.focused
                            {
                                self.send_xembed(FOCUS_IN, 0);
                            }
                        }
                    }
                    xlib::MapNotify if event.map.window != self.window && self.child == 0 => {
                        let child = event.map.window;
                        if self.embeds(child) {
                            self.child = child;
                            self.send_xembed(EMBEDDED_NOTIFY, self.window as c_long);
                            if self.focused {
                                self.send_xembed(WINDOW_ACTIVATE, 0);
                                self.send_xembed(FOCUS_IN, 0);
                            }
                        }
                    }
                    xlib::DestroyNotify if event.destroy_window.window == self.window => {
                        return true;
                    }
                    xlib::DestroyNotify if event.destroy_window.window == self.child => {
                        self.child = 0;
                    }
                    xlib::FocusIn
                        if event.focus_change.window == self.window
                            && event.focus_change.mode == xlib::NotifyNormal =>
                    {
                        self.focused = true;
                        self.send_xembed(WINDOW_ACTIVATE, 0);
                        self.send_xembed(FOCUS_IN, 0);
                    }
                    xlib::FocusOut
                        if event.focus_change.window == self.window
                            && event.focus_change.mode == xlib::NotifyNormal
                            && event.focus_change.detail != xlib::NotifyInferior =>
                    {
                        self.focused = false;
                        self.send_xembed(FOCUS_OUT, 0);
                        self.send_xembed(WINDOW_DEACTIVATE, 0);
                    }
                    _ => {}
                }
            }
        }
        false
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        // SAFETY: closing our own connection removes the windows it created.
        unsafe {
            (self.x11.XDestroyWindow)(self.display, self.window);
            (self.x11.XCloseDisplay)(self.display);
        }
    }
}
