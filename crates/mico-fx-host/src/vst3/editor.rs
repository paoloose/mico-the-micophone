//! X11 windows and the VST3 event loop. These live on the effects host's main thread.

use std::cell::RefCell;
use std::ffi::{CString, c_void};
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

struct Timer {
    handler: ComPtr<ITimerHandler>,
    period: Duration,
    deadline: Instant,
}

struct Frame {
    x11: xlib::Xlib,
    display: *mut xlib::Display,
    window: xlib::Window,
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
        for (fd, handler) in events {
            if !self
                .events
                .borrow()
                .iter()
                .any(|(f, h)| *f == fd && h.as_ptr() == handler.as_ptr())
            {
                continue;
            }
            let mut ready = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: Single nonblocking poll followed by a callback on the main thread.
            unsafe {
                if libc::poll(&mut ready, 1, 0) > 0 && ready.revents & libc::POLLIN != 0 {
                    handler.onFDIsSet(fd);
                }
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

impl Drop for Frame {
    fn drop(&mut self) {
        self.timers.get_mut().clear();
        self.events.get_mut().clear();
        // SAFETY: The view was removed before dropping its frame.
        unsafe {
            (self.x11.XDestroyWindow)(self.display, self.window);
            (self.x11.XCloseDisplay)(self.display);
        }
    }
}

pub(super) struct Editor {
    view: ComPtr<IPlugView>,
    frame: ComWrapper<Frame>,
    close: xlib::Atom,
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
            (x11.XMapRaised)(display, window);
            (x11.XSync)(display, 0);
            let frame = ComWrapper::new(Frame {
                x11,
                display,
                window,
                timers: RefCell::default(),
                events: RefCell::default(),
            });
            let mut editor = Self {
                view,
                frame,
                close,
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

    /// True if the window manager asked to close the editor.
    pub(super) fn idle(&self) -> bool {
        // SAFETY: Events are read from this window's display on the main thread.
        unsafe {
            while (self.frame.x11.XPending)(self.frame.display) > 0 {
                let mut event = std::mem::zeroed::<xlib::XEvent>();
                (self.frame.x11.XNextEvent)(self.frame.display, &mut event);
                if event.get_type() == xlib::ClientMessage
                    && event.client_message.data.get_long(0) as xlib::Atom == self.close
                {
                    return true;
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
    }
}
