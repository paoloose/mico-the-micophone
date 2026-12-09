//! `micod` variant using the Core Audio backend. Normally started by `micod`.
//! macOS only; it builds there but has not run on a Mac yet.

#[cfg(feature = "rt-check")]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

#[cfg(target_os = "macos")]
mod macos {
    use mico_backend::{BackendConfig, BackendError, BackendKind, BackendRequest, EventSink};
    use mico_backend_coreaudio::CoreAudioBackend;
    use mico_core::engine::EngineRt;
    use mico_daemon::{Backend, DaemonOptions};

    struct Ca(CoreAudioBackend);

    impl Backend for Ca {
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
        Ok(Box::new(Ca(CoreAudioBackend::start(cfg, rt, events)?)))
    }

    pub fn main() {
        let paths = mico_config::Paths::from_env();
        mico_daemon::init_logging(Some(&paths.log_file()));
        let opts = DaemonOptions {
            paths,
            backend: BackendKind::CoreAudio,
            backend_reason: std::env::var("MICO_BACKEND_REASON")
                .unwrap_or_else(|_| "started directly".into()),
        };
        std::process::exit(mico_daemon::run(opts, start));
    }
}

#[cfg(target_os = "macos")]
fn main() {
    macos::main();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("micod-coreaudio: Core Audio is only available on macOS");
    std::process::exit(mico_daemon::exit::NO_BACKEND);
}
