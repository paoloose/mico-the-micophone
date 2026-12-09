//! Process-level helpers: single-instance lock and termination signals.
#![allow(unsafe_code)]

use std::fs::File;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::mpsc;

use crate::controller::Msg;

/// An exclusive `flock` held for the daemon's lifetime.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// Returns `Ok(None)` if another daemon holds the lock.
    #[cfg(windows)]
    pub fn acquire(path: &Path) -> std::io::Result<Option<Self>> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        match file.try_lock() {
            Ok(()) => {
                use std::io::Write;
                let mut f = &file;
                let _ = file.set_len(0);
                let _ = writeln!(f, "{}", std::process::id());
                Ok(Some(Self { _file: file }))
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// Returns `Ok(None)` if another daemon holds the lock.
    #[cfg(unix)]
    pub fn acquire(path: &Path) -> std::io::Result<Option<Self>> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        // SAFETY: flock on a valid open file descriptor.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            use std::io::Write;
            let mut f = &file;
            let _ = file.set_len(0);
            let _ = writeln!(f, "{}", std::process::id());
            return Ok(Some(Self { _file: file }));
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(None)
        } else {
            Err(err)
        }
    }
}

#[cfg(unix)]
fn termination_set() -> libc::sigset_t {
    // SAFETY: sigset_t is plain data initialised by sigemptyset before use.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigaddset(&mut set, libc::SIGHUP);
        set
    }
}

/// Windows has no signals to block: Ctrl+C and console close arrive through a handler.
#[cfg(windows)]
pub fn block_termination_signals() {}

/// Ctrl+C, Ctrl+Break, closing the console, logging off or shutting down ask the controller
/// to shut down. (Normally the daemon has no console and stops through `mico shutdown`.)
#[cfg(windows)]
pub fn spawn_signal_waiter(tx: mpsc::Sender<Msg>) {
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    static SHUTDOWN: OnceLock<Mutex<mpsc::Sender<Msg>>> = OnceLock::new();

    unsafe extern "system" fn handler(event: u32) -> i32 {
        tracing::info!(event, "console control event received");
        if let Some(Ok(tx)) = SHUTDOWN.get().map(|t| t.lock()) {
            let _ = tx.send(Msg::Shutdown);
        }
        // handled: Windows waits for the daemon (a few seconds) before ending it
        1
    }

    if SHUTDOWN.set(Mutex::new(tx)).is_ok() {
        // SAFETY: registers a handler that only sends on a channel.
        unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
    }
}

/// Blocks SIGTERM/SIGINT/SIGHUP in the calling thread and every thread spawned afterwards.
#[cfg(unix)]
pub fn block_termination_signals() {
    let set = termination_set();
    // SAFETY: valid signal set; old mask not needed.
    unsafe {
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}

/// Waits for a termination signal and asks the controller to shut down.
#[cfg(unix)]
pub fn spawn_signal_waiter(tx: mpsc::Sender<Msg>) {
    std::thread::Builder::new()
        .name("mico-signals".into())
        .spawn(move || {
            let set = termination_set();
            loop {
                let mut sig: libc::c_int = 0;
                // SAFETY: valid set and out-pointer; the signals are blocked in all threads.
                let rc = unsafe { libc::sigwait(&set, &mut sig) };
                if rc == 0 {
                    tracing::info!(signal = sig, "termination signal received");
                    let _ = tx.send(Msg::Shutdown);
                    return;
                }
            }
        })
        .expect("spawn signal thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_exclusive() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("l");
        let a = InstanceLock::acquire(&p).unwrap();
        assert!(a.is_some());
        // flock locks are per open file description: a second open conflicts
        assert!(InstanceLock::acquire(&p).unwrap().is_none());
        drop(a);
        assert!(InstanceLock::acquire(&p).unwrap().is_some());
    }
}
