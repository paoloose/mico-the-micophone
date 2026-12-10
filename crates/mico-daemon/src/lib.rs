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
pub mod routing;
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

/// Finds a helper executable by name (`name.exe` on Windows).
#[cfg(windows)]
pub fn find_helper(name: &str) -> Option<std::path::PathBuf> {
    let file = format!("{name}.exe");
    helper_dirs()
        .into_iter()
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
}

/// Finds a helper executable by name.
#[cfg(unix)]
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

type FilterHandle =
    tracing_subscriber::reload::Handle<tracing_subscriber::EnvFilter, tracing_subscriber::Registry>;

static LOG_FILTER: std::sync::OnceLock<FilterHandle> = std::sync::OnceLock::new();
static LOG_PATH: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Log files bigger than this are rotated to `micod.log.1` at start.
const LOG_ROTATE_BYTES: u64 = 4 << 20;

/// Sets up logging to stderr (journald captures it under systemd) and to `log_file` (so a
/// daemon started by the window, whose stderr goes nowhere, still leaves a trace). The level
/// comes from `MICO_LOG` (default `info`) and can be changed at run time with
/// [`set_log_level`]. Panics are logged too.
pub fn init_logging(log_file: Option<&std::path::Path>) {
    use tracing_subscriber::prelude::*;
    let filter = tracing_subscriber::EnvFilter::try_from_env("MICO_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let (filter, handle) = tracing_subscriber::reload::Layer::new(filter);
    let file = log_file.and_then(|p| {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::metadata(p).is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
            let _ = std::fs::rename(p, p.with_extension("log.1"));
        }
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .ok()?;
        let _ = LOG_PATH.set(p.to_path_buf());
        Some(std::sync::Arc::new(f))
    });
    let file_layer = file.map(|f| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(f)
    });
    let ok = tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(file_layer)
        .try_init()
        .is_ok();
    if ok {
        let _ = LOG_FILTER.set(handle);
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            tracing::error!(%info, "panic");
            default_hook(info);
        }));
    }
}

/// Changes what is logged while running, e.g. `debug` or `info,mico_fx=trace`.
pub fn set_log_level(filter: &str) -> Result<(), String> {
    let f = tracing_subscriber::EnvFilter::try_new(filter).map_err(|e| e.to_string())?;
    LOG_FILTER
        .get()
        .ok_or("logging is not initialised")?
        .reload(f)
        .map_err(|e| e.to_string())?;
    tracing::info!(filter, "log level changed");
    Ok(())
}

/// What is logged now (the filter last set).
pub fn log_level() -> String {
    LOG_FILTER
        .get()
        .and_then(|h| h.with_current(|f| f.to_string()).ok())
        .unwrap_or_else(|| "info".into())
}

/// The log file in use, if any.
pub fn log_path() -> Option<&'static std::path::Path> {
    LOG_PATH.get().map(|p| p.as_path())
}

/// Runs the daemon until a shutdown request or SIGTERM/SIGINT. Returns the exit code.
pub fn run(opts: DaemonOptions, start: StartBackend) -> i32 {
    // Block termination signals in every thread; one thread waits for them.
    sys::block_termination_signals();
    mico_fx::picks::set_cache_dir(opts.paths.cache_dir.clone());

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
