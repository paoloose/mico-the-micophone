//! X11 windows and the VST3 event loop. These live on the effects host's main thread.

use std::cell::{Cell, RefCell};
use std::ffi::{CString, c_long, c_void};
use std::ptr;
use std::time::{Duration, Instant};

use vst3::Steinberg::Linux::{
    IEventHandler, IEventHandlerTrait, IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait,
};
use vst3::Steinberg::{
    IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewTrait, ViewRect, kInvalidArgument, kResultOk,
    tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};
use x11_dl::xlib;

// XEmbed protocol messages. The host window is the embedder.
const EMBEDDED_NOTIFY: c_long = 0;
const WINDOW_ACTIVATE: c_long = 1;
const WINDOW_DEACTIVATE: c_long = 2;
const REQUEST_FOCUS: c_long = 3;
const FOCUS_IN: c_long = 4;
const FOCUS_OUT: c_long = 5;

struct Timer {
    handler: ComPtr<ITimerHandler>,
    period: Duration,
    deadline: Instant,
}

struct Frame {
    x11: xlib::Xlib,
    display: *mut xlib::Display,
    window: xlib::Window,
    open: Cell<bool>,
    timers: RefCell<Vec<Timer>>,
    events: RefCell<Vec<(i32, ComPtr<IEventHandler>)>>,
}

impl Class for Frame {
    type Interfaces = (IPlugFrame, IRunLoop);
}

fn dimensions(rect: ViewRect) -> Option<(u32, u32)> {
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    ((1..=16384).contains(&width) && (1..=16384).contains(&height))
        .then_some((width as u32, height as u32))
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, rect: *mut ViewRect) -> tresult {
        if !self.open.get() {
            return kInvalidArgument;
        }
        // SAFETY: These pointers belong to the synchronous VST3 callback.
        let (Some(view), Some(size)) =
            (unsafe { ComRef::from_raw(view) }, unsafe { rect.as_ref() })
        else {
            return kInvalidArgument;
        };
        let Some((width, height)) = dimensions(*size) else {
            return kInvalidArgument;
        };
        // SAFETY: The display and window live as long as the attached view.
        unsafe {
            (self.x11.XResizeWindow)(self.display, self.window, width, height);
            (self.x11.XFlush)(self.display);
            view.onSize(rect)
        }
    }
}

impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(&self, handler: *mut IEventHandler, fd: i32) -> tresult {
        if !self.open.get() {
            return kInvalidArgument;
        }
        // SAFETY: The callback supplies a valid interface; keep an owned reference.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else {
            return kInvalidArgument;
        };
        self.events.borrow_mut().push((fd, handler.to_com_ptr()));
        kResultOk
    }

    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        self.events
            .borrow_mut()
            .retain(|(_, item)| item.as_ptr() != handler);
        kResultOk
    }

    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, milliseconds: u64) -> tresult {
        if !self.open.get() {
            return kInvalidArgument;
        }
        // SAFETY: The callback supplies a valid interface; keep an owned reference.
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else {
            return kInvalidArgument;
        };
        let period = Duration::from_millis(milliseconds.clamp(1, u64::from(u32::MAX)));
        self.timers.borrow_mut().push(Timer {
            handler: handler.to_com_ptr(),
            period,
            deadline: Instant::now() + period,
        });
        kResultOk
    }

    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        self.timers
            .borrow_mut()
            .retain(|timer| timer.handler.as_ptr() != handler);
        kResultOk
    }
}

impl Frame {
    fn dispatch(&self) {
        let events = self.events.borrow().clone();
        // Readiness can persist after one callback. Drain a short burst so a press and
        // release aren't left across idle ticks. Bound the work so timers and IPC still run.
        for _ in 0..8 {
            let mut dispatched = false;
            for (fd, handler) in &events {
                if !self
                    .events
                    .borrow()
                    .iter()
                    .any(|(f, h)| f == fd && h.as_ptr() == handler.as_ptr())
                {
                    continue;
                }
                let mut ready = libc::pollfd {
                    fd: *fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: Nonblocking poll followed by a registered main-thread callback.
                unsafe {
                    if libc::poll(&mut ready, 1, 0) > 0 && ready.revents & libc::POLLIN != 0 {
                        handler.onFDIsSet(*fd);
                        dispatched = true;
                    }
                }
            }
            if !dispatched {
                break;
            }
        }
        let now = Instant::now();
        let due: Vec<_> = self
            .timers
            .borrow_mut()
            .iter_mut()
            .filter_map(|timer| {
                if timer.deadline > now {
                    return None;
                }
                timer.deadline = now + timer.period;
                Some(timer.handler.clone())
            })
            .collect();
        for handler in due {
            if self
                .timers
                .borrow()
                .iter()
                .any(|timer| timer.handler.as_ptr() == handler.as_ptr())
            {
                // SAFETY: Registration is still active and callbacks run on the main thread.
                unsafe { handler.onTimer() };
            }
        }
    }
}

impl Frame {
    fn close(&self) {
        if self.open.replace(false) {
            // A plugin can retain its COM frame or hold a cycle through a run-loop handler.
            // Release registrations outside the borrow and close the X connection explicitly.
            drop(self.timers.take());
            drop(self.events.take());
            // SAFETY: The editor detached, and this takes ownership of the connection once.
            // Closing it also removes the windows created by this connection.
            unsafe { (self.x11.XCloseDisplay)(self.display) };
        }
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.close();
    }
}

pub(super) struct Editor {
    view: ComPtr<IPlugView>,
    frame: ComWrapper<Frame>,
    protocols: xlib::Atom,
    close: xlib::Atom,
    xembed: xlib::Atom,
    xembed_info: xlib::Atom,
    child: xlib::Window,
    focused: bool,
    attached: bool,
}

impl Editor {
    pub(super) fn open(view: ComPtr<IPlugView>, title: &str) -> Result<Self, String> {
        let platform = c"X11EmbedWindowID".as_ptr();
        // SAFETY: All X11 and VST3 window operations run on the host main thread.
        unsafe {
            if view.isPlatformTypeSupported(platform) != kResultOk {
                return Err("the plugin editor does not support X11".into());
            }
            let mut rect = std::mem::zeroed();
            super::processor::check(view.getSize(&mut rect), "get editor size")?;
            let (width, height) =
                dimensions(rect).ok_or("the plugin returned an invalid editor size")?;
            let x11 = xlib::Xlib::open().map_err(|err| err.to_string())?;
            crate::x11_window::keep_running_on_x_errors(&x11);
            let display = (x11.XOpenDisplay)(ptr::null());
            if display.is_null() {
                return Err("the plugin editor needs an X11 or XWayland display".into());
            }
            let root = (x11.XDefaultRootWindow)(display);
            let window = (x11.XCreateSimpleWindow)(display, root, 0, 0, width, height, 0, 0, 0);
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
            let frame = ComWrapper::new(Frame {
                x11,
                display,
                window,
                open: Cell::new(true),
                timers: RefCell::default(),
                events: RefCell::default(),
            });
            let mut editor = Self {
                view,
                frame,
                protocols,
                close,
                xembed,
                xembed_info,
                child: 0,
                focused: false,
                attached: false,
            };
            let frame = editor
                .frame
                .to_com_ptr::<IPlugFrame>()
                .expect("frame interface");
            super::processor::check(editor.view.setFrame(frame.as_ptr()), "set editor frame")?;
            super::processor::check(
                editor
                    .view
                    .attached(window as usize as *mut c_void, platform),
                "attach editor",
            )?;
            editor.attached = true;
            Ok(editor)
        }
    }

    pub(super) fn raise(&self) {
        // SAFETY: The window belongs to this open display.
        unsafe {
            (self.frame.x11.XMapRaised)(self.frame.display, self.frame.window);
            (self.frame.x11.XFlush)(self.frame.display);
        }
    }

    fn handle_child_map(&mut self, child: xlib::Window) {
        let mut actual_type = 0;
        let mut format = 0;
        let mut count = 0;
        let mut remaining = 0;
        let mut data = ptr::null_mut();
        // SAFETY: The arguments are valid outputs. Xlib allocates the property value.
        let supports_embed = unsafe {
            let status = (self.frame.x11.XGetWindowProperty)(
                self.frame.display,
                child,
                self.xembed_info,
                0,
                2,
                xlib::False,
                self.xembed_info,
                &mut actual_type,
                &mut format,
                &mut count,
                &mut remaining,
                &mut data,
            );
            if !data.is_null() {
                (self.frame.x11.XFree)(data.cast());
            }
            status == i32::from(xlib::Success)
                && actual_type == self.xembed_info
                && format == 32
                && count >= 2
        };
        if supports_embed {
            self.child = child;
            self.send_xembed(EMBEDDED_NOTIFY, self.frame.window as c_long);
            if self.focused {
                self.send_xembed(WINDOW_ACTIVATE, 0);
                self.send_xembed(FOCUS_IN, 0);
            }
        }
    }

    fn send_xembed(&self, message: c_long, data: c_long) {
        if self.child == 0 {
            return;
        }
        let frame = &self.frame;
        let mut event = xlib::XEvent {
            client_message: xlib::XClientMessageEvent {
                type_: xlib::ClientMessage,
                serial: 0,
                send_event: xlib::True,
                display: frame.display,
                window: self.child,
                message_type: self.xembed,
                format: 32,
                data: [xlib::CurrentTime as c_long, message, 0, data, 0].into(),
            },
        };
        // SAFETY: Send an XEmbed message over the live connection to the active child.
        unsafe {
            (frame.x11.XSendEvent)(frame.display, self.child, xlib::False, 0, &mut event);
            (frame.x11.XFlush)(frame.display);
        }
    }

    /// True if the window manager closed or asked to close the editor.
    pub(super) fn idle(&mut self) -> bool {
        // SAFETY: Events are read from this window's display on the main thread.
        unsafe {
            while (self.frame.x11.XPending)(self.frame.display) > 0 {
                let mut event = std::mem::zeroed::<xlib::XEvent>();
                (self.frame.x11.XNextEvent)(self.frame.display, &mut event);
                match event.get_type() {
                    xlib::ClientMessage => {
                        let message = event.client_message;
                        if message.window == self.frame.window && message.format == 32 {
                            if message.message_type == self.protocols
                                && message.data.get_long(0) as xlib::Atom == self.close
                            {
                                return true;
                            }
                            if message.message_type == self.xembed
                                && message.data.get_long(1) == REQUEST_FOCUS
                                && self.focused
                            {
                                self.send_xembed(FOCUS_IN, 0);
                            }
                        }
                    }
                    xlib::MapNotify if event.map.window != self.frame.window && self.child == 0 => {
                        self.handle_child_map(event.map.window);
                    }
                    xlib::DestroyNotify if event.destroy_window.window == self.frame.window => {
                        return true;
                    }
                    xlib::DestroyNotify if event.destroy_window.window == self.child => {
                        self.child = 0;
                    }
                    xlib::FocusIn
                        if event.focus_change.window == self.frame.window
                            && event.focus_change.mode == xlib::NotifyNormal =>
                    {
                        self.focused = true;
                        self.send_xembed(WINDOW_ACTIVATE, 0);
                        self.send_xembed(FOCUS_IN, 0);
                    }
                    xlib::FocusOut
                        if event.focus_change.window == self.frame.window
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
        self.frame.dispatch();
        false
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        // SAFETY: Detach before the frame and its window are destroyed.
        unsafe {
            if self.attached {
                self.view.removed();
            }
            self.view.setFrame(ptr::null_mut());
        }
        self.frame.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated X11 display"]
    fn closing_a_frame_removes_its_window_even_if_the_plugin_retains_the_frame() {
        let x11 = xlib::Xlib::open().unwrap();
        // SAFETY: Both private X11 connections are closed by this test. Window queries use
        // the second connection, so they can still observe the server after Frame::close.
        unsafe {
            let observer = (x11.XOpenDisplay)(ptr::null());
            let display = (x11.XOpenDisplay)(ptr::null());
            assert!(!observer.is_null() && !display.is_null());
            let root = (x11.XDefaultRootWindow)(display);
            let window = (x11.XCreateSimpleWindow)(display, root, 0, 0, 32, 32, 0, 0, 0);
            let frame = ComWrapper::new(Frame {
                x11,
                display,
                window,
                open: Cell::new(true),
                events: RefCell::default(),
                timers: RefCell::default(),
            });
            let retained = frame.to_com_ptr::<IRunLoop>().unwrap();
            (frame.x11.XMapWindow)(display, window);
            (frame.x11.XSync)(display, xlib::False);
            let root_contains_window = || {
                let (mut root_out, mut parent, mut children, mut count) =
                    (0, 0, ptr::null_mut(), 0);
                assert_ne!(
                    (frame.x11.XQueryTree)(
                        observer,
                        root,
                        &mut root_out,
                        &mut parent,
                        &mut children,
                        &mut count,
                    ),
                    0
                );
                if children.is_null() {
                    return false;
                }
                let found = std::slice::from_raw_parts(children, count as usize).contains(&window);
                (frame.x11.XFree)(children.cast());
                found
            };
            assert!(root_contains_window());
            frame.close();
            assert!(!root_contains_window());
            assert_eq!(retained.unregisterTimer(ptr::null_mut()), kResultOk);
            (frame.x11.XCloseDisplay)(observer);
        }
    }
}
