//! `micod` variant using the WASAPI backend (Windows). Normally started by `micod`.

// no console window when it starts at sign-in (output still reaches a parent that reads it)
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "rt-check")]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

#[cfg(windows)]
mod windows {
    use mico_backend::{BackendConfig, BackendError, BackendKind, BackendRequest, EventSink};
    use mico_backend_wasapi::WasapiBackend;
    use mico_core::engine::EngineRt;
    use mico_daemon::{Backend, DaemonOptions};

    struct Wasapi(WasapiBackend);

    impl Backend for Wasapi {
        fn request(&self, r: BackendRequest) -> Result<(), BackendError> {
            self.0.request(r)
        }
        fn is_finished(&self) -> bool {
            self.0.is_finished()
        }
        fn shutdown(self: Box<Self>) {
            let _ = self.0.shutdown();
        }
    }

    fn start(
        cfg: BackendConfig,
        rt: EngineRt,
        events: EventSink,
    ) -> Result<Box<dyn Backend>, BackendError> {
        Ok(Box::new(Wasapi(WasapiBackend::start(cfg, rt, events)?)))
    }

    pub fn main() {
        let paths = mico_config::Paths::from_env();
        mico_daemon::init_logging(Some(&paths.log_file()));
        let opts = DaemonOptions {
            paths,
            backend: BackendKind::Wasapi,
            backend_reason: std::env::var("MICO_BACKEND_REASON")
                .unwrap_or_else(|_| "started directly".into()),
        };
        std::process::exit(mico_daemon::run(opts, start));
    }
}

#[cfg(windows)]
fn main() {
    windows::main();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("micod-wasapi: WASAPI is only available on Windows");
    std::process::exit(mico_daemon::exit::NO_BACKEND);
}
