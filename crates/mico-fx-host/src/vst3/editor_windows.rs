//! VST3 editors on Windows: the plugin's view attached to a Win32 window of ours (an HWND, the
//! same window CLAP editors use). These live on the effects host's main thread, whose message
//! loop runs in `idle`.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;

use vst3::Steinberg::{
    IPlugFrame, IPlugFrameTrait, IPlugView, IPlugViewTrait, ViewRect, kInvalidArgument, kResultOk,
    tresult,
};
use vst3::{Class, ComPtr, ComRef, ComWrapper};

use crate::win32_window::HostWindow;

struct Frame {
    /// The host window's handle, while the view is attached.
    hwnd: Cell<Option<u64>>,
}

impl Class for Frame {
    type Interfaces = (IPlugFrame,);
}

fn dimensions(rect: ViewRect) -> Option<(u32, u32)> {
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    ((1..=16384).contains(&width) && (1..=16384).contains(&height))
        .then_some((width as u32, height as u32))
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, rect: *mut ViewRect) -> tresult {
        let Some(hwnd) = self.hwnd.get() else {
            return kInvalidArgument;
        };
        // SAFETY: these pointers belong to the synchronous VST3 callback.
        let (Some(view), Some(size)) =
            (unsafe { ComRef::from_raw(view) }, unsafe { rect.as_ref() })
        else {
            return kInvalidArgument;
        };
        let Some((width, height)) = dimensions(*size) else {
            return kInvalidArgument;
        };
        crate::win32_window::resize(hwnd, width, height);
        // SAFETY: the view is attached to our window.
        unsafe { view.onSize(rect) }
    }
}

pub(super) struct Editor {
    view: ComPtr<IPlugView>,
    frame: ComWrapper<Frame>,
    window: HostWindow,
    attached: bool,
}

impl Editor {
    pub(super) fn open(view: ComPtr<IPlugView>, title: &str) -> Result<Self, String> {
        let platform = c"HWND".as_ptr();
        // SAFETY: all window and VST3 view operations run on the host's main thread.
        unsafe {
            if view.isPlatformTypeSupported(platform) != kResultOk {
                return Err("the plugin editor does not support Windows windows (HWND)".into());
            }
            let mut rect = std::mem::zeroed();
            super::processor::check(view.getSize(&mut rect), "get editor size")?;
            let (width, height) =
                dimensions(rect).ok_or("the plugin returned an invalid editor size")?;
            let window = HostWindow::open(title, width, height)?;
            let frame = ComWrapper::new(Frame {
                hwnd: Cell::new(Some(window.id())),
            });
            let mut editor = Self {
                view,
                frame,
                window,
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
                    .attached(editor.window.id() as usize as *mut c_void, platform),
                "attach editor",
            )?;
            editor.attached = true;
            Ok(editor)
        }
    }

    pub(super) fn raise(&self) {
        self.window.raise();
    }

    /// Handles window messages; true when the window was closed.
    pub(super) fn idle(&mut self) -> bool {
        self.window.idle()
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        // SAFETY: detach before the frame and the window go.
        unsafe {
            if self.attached {
                self.view.removed();
            }
            self.view.setFrame(ptr::null_mut());
        }
        self.frame.hwnd.set(None);
    }
}
