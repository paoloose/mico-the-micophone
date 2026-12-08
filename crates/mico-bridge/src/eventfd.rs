//! A wake-up signal for the host's audio thread, once per block.
//!
//! Linux uses an eventfd. Other Unix systems (macOS) use a non-blocking pipe: the daemon
//! keeps both ends and writes, the host inherits the read end ([`EventFd::as_fd`]) and waits.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::time::Duration;

#[derive(Debug)]
pub struct EventFd {
    /// The end that is waited on and handed to the host.
    fd: OwnedFd,
    /// The pipe's write end (not on Linux, where the eventfd is both ends; not in the host).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    tx: Option<OwnedFd>,
}

impl EventFd {
    /// A non-blocking, close-on-exec eventfd.
    #[cfg(target_os = "linux")]
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscall with checked result.
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: freshly created fd.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        Ok(Self { fd, tx: None })
    }

    /// A non-blocking, close-on-exec pipe.
    #[cfg(not(target_os = "linux"))]
    pub fn new() -> io::Result<Self> {
        let mut fds = [0; 2];
        // SAFETY: `fds` holds two ints; the results are checked.
        unsafe {
            if libc::pipe(fds.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let (rx, tx) = (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]));
            for fd in fds {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0
                    || libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) != 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(Self {
                fd: rx,
                tx: Some(tx),
            })
        }
    }

    /// The waiting end, inherited from the daemon.
    pub fn from_fd(fd: OwnedFd) -> Self {
        Self { fd, tx: None }
    }

    /// Wakes the waiter. Real-time safe: one non-blocking `write`; never fails visibly (a
    /// saturated counter or a full pipe still means "wake up").
    #[inline]
    pub fn notify(&self) {
        #[cfg(target_os = "linux")]
        let (fd, len) = (self.fd.as_raw_fd(), 8);
        #[cfg(not(target_os = "linux"))]
        let (fd, len) = match &self.tx {
            Some(tx) => (tx.as_raw_fd(), 1),
            None => return,
        };
        let one: u64 = 1;
        // SAFETY: writing at most 8 bytes from a valid u64.
        unsafe {
            libc::write(fd, (&one as *const u64).cast(), len);
        }
    }

    /// Waits until notified or `timeout` passes, then resets the counter. Returns whether it
    /// was notified.
    pub fn wait(&self, timeout: Duration) -> bool {
        let mut pfd = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, ms) };
        if r <= 0 {
            return false;
        }
        // An eventfd resets in one read; a pipe is drained.
        let mut buf = [0u8; 64];
        // SAFETY: reading into a valid buffer of its own length.
        while unsafe { libc::read(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) }
            == buf.len() as isize
        {}
        true
    }
}

impl AsFd for EventFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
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
        assert!(!e.wait(Duration::from_millis(1)), "counter was reset");
    }
}
