//! `micod`: owns the engine, the audio backend, the clip library and the control socket.
//!
//! Threads:
//! - the **controller** (this crate's [`controller`]) owns all mutable state and handles one
//!   message at a time — requests from clients, backend events, finished clip loads, timer
//!   ticks — so no locks are needed;
//! - the **server** accepts clients; each client has a reader and a writer thread;
//! - the **backend** runs the sound-server loop and the real-time callbacks;
//! - a **loader** decodes clips;
//! - a **ticker** wakes the controller ~30×/s (meters, garbage, backend supervision).

pub mod controller;
pub mod notify;
pub mod server;
pub mod sys;

use std::sync::mpsc;
use std::time::Duration;

use mico_backend::{BackendConfig, BackendError, BackendKind, BackendRequest, EventSink};
use mico_config::Paths;
use mico_core::engine::EngineRt;

/// A running audio backend, as seen by the daemon.
pub trait Backend: Send {
    fn request(&self, r: BackendRequest) -> Result<(), BackendError>;
    /// Whether the backend stopped on its own (server gone).
    fn is_finished(&self) -> bool;
    fn shutdown(self: Box<Self>);
}

/// Directories searched for Mico's helper executables (backend variants, the effects host).
pub fn helper_dirs() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("MICO_LIBEXEC") {
        v.push(PathBuf::from(d));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        v.push(dir.to_path_buf());
        v.push(dir.join("../libexec/mico"));
        v.push(dir.join("../lib/mico"));
    }
    v.push("/usr/libexec/mico".into());
    v.push("/usr/lib/mico".into());
    v
}

/// Finds a helper executable by name.
pub fn find_helper(name: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    helper_dirs().into_iter().map(|d| d.join(name)).find(|p| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

/// Starts a backend (PipeWire or PulseAudio).
pub type StartBackend =
    fn(BackendConfig, EngineRt, EventSink) -> Result<Box<dyn Backend>, BackendError>;

/// What the daemon variant was started with.
#[derive(Debug, Clone)]
pub struct DaemonOptions {
    pub paths: Paths,
    pub backend: BackendKind,
    /// Why this backend was chosen (shown by `mico doctor`).
    pub backend_reason: String,
}

/// Exit codes of `micod`.
pub mod exit {
    pub const OK: i32 = 0;
    pub const FAILURE: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const ALREADY_RUNNING: i32 = 3;
    pub const NO_BACKEND: i32 = 4;
}

/// Sets up logging to stderr (journald captures it under systemd).
pub fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("MICO_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

/// Runs the daemon until a shutdown request or SIGTERM/SIGINT. Returns the exit code.
pub fn run(opts: DaemonOptions, start: StartBackend) -> i32 {
    // Block termination signals in every thread; one thread waits for them.
    sys::block_termination_signals();

    if let Err(e) = opts.paths.ensure_runtime_dir() {
        tracing::error!(error = %e, dir = %opts.paths.runtime_dir.display(), "cannot create runtime directory");
        return exit::FAILURE;
    }
    let _lock = match sys::InstanceLock::acquire(&opts.paths.lock_file()) {
        Ok(Some(l)) => l,
        Ok(None) => {
            eprintln!("micod is already running");
            return exit::ALREADY_RUNNING;
        }
        Err(e) => {
            tracing::error!(error = %e, "cannot take the instance lock");
            return exit::FAILURE;
        }
    };

    let (tx, rx) = mpsc::channel();
    let listener = match server::bind(&opts.paths.socket()) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(error = %e, socket = %opts.paths.socket().display(), "cannot listen on the control socket");
            return exit::FAILURE;
        }
    };

    let mut ctl = match controller::Controller::new(opts.clone(), start, tx.clone()) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, "cannot start");
            let _ = std::fs::remove_file(opts.paths.socket());
            return exit::NO_BACKEND;
        }
    };

    server::spawn_accept_loop(listener, tx.clone());
    sys::spawn_signal_waiter(tx.clone());
    {
        let tx = tx.clone();
        std::thread::Builder::new()
            .name("mico-ticker".into())
            .spawn(move || {
                while tx.send(controller::Msg::Tick).is_ok() {
                    std::thread::sleep(Duration::from_millis(33));
                }
            })
            .expect("spawn ticker");
    }

    notify::ready();
    tracing::info!(backend = %opts.backend, socket = %opts.paths.socket().display(), "micod ready");
    ctl.run(rx);
    notify::stopping();
    let _ = std::fs::remove_file(opts.paths.socket());
    tracing::info!("micod stopped");
    exit::OK
}
