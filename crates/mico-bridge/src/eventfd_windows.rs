//! The wake-up signal on Windows: an auto-reset event. The daemon sets it; the host inherits
//! the handle ([`EventFd::as_handle`]) and waits on it.

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

#[derive(Debug)]
pub struct EventFd {
    event: OwnedHandle,
}

impl EventFd {
    /// An auto-reset event, not inherited unless the spawner marks it.
    pub fn new() -> io::Result<Self> {
        // SAFETY: no security attributes or name; the result is checked.
        let h = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh handle we own.
        Ok(Self {
            event: unsafe { OwnedHandle::from_raw_handle(h) },
        })
    }

    /// The event, inherited from the daemon.
    pub fn from_handle(event: OwnedHandle) -> Self {
        Self { event }
    }

    /// Wakes the waiter. Real-time safe: one `SetEvent`, which does not block.
    #[inline]
    pub fn notify(&self) {
        // SAFETY: a valid event handle.
        unsafe {
            SetEvent(self.event.as_raw_handle());
        }
    }

    /// Waits until notified or `timeout` passes (the event resets itself). Returns whether it
    /// was notified.
    pub fn wait(&self, timeout: Duration) -> bool {
        let ms = timeout.as_millis().min(u32::MAX as u128 - 1) as u32;
        // SAFETY: a valid event handle.
        unsafe { WaitForSingleObject(self.event.as_raw_handle(), ms) == WAIT_OBJECT_0 }
    }
}

impl AsHandle for EventFd {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        self.event.as_handle()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_then_wait() {
        let e = EventFd::new().unwrap();
        assert!(!e.wait(Duration::from_millis(1)));
        e.notify();
        e.notify();
        assert!(e.wait(Duration::from_millis(100)));
        assert!(!e.wait(Duration::from_millis(1)), "the event reset itself");
    }
}
