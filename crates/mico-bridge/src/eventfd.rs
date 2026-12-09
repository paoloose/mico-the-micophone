//! A wake-up signal for the host's audio thread, once per block: an eventfd on Linux, a
//! non-blocking pipe on other Unix systems, an auto-reset event on Windows.

#[cfg(unix)]
#[path = "eventfd_unix.rs"]
mod imp;
#[cfg(windows)]
#[path = "eventfd_windows.rs"]
mod imp;

pub use imp::EventFd;
