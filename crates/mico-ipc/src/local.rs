//! The local socket between the daemon and its clients: a Unix socket everywhere. On Windows
//! (10 1803 and later) Unix sockets come from `uds_windows`, with the same API as std's.

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
pub use uds_windows::{UnixListener, UnixStream};
