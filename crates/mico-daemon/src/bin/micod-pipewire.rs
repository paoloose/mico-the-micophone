//! `micod` variant using the native PipeWire backend. Normally started by `micod`.
//! Linux only.

#[cfg(feature = "rt-check")]
#[global_allocator]
static ALLOC: assert_no_alloc::AllocDisabler = assert_no_alloc::AllocDisabler;

#[cfg(target_os = "linux")]
mod linux {
    use mico_backend::{BackendConfig, BackendError, BackendKind, BackendRequest, EventSink};
    use mico_backend_pipewire::PipeWireBackend;
    use mico_core::engine::EngineRt;
    use mico_daemon::{Backend, DaemonOptions};

    struct Pw(PipeWireBackend);

    impl Backend for Pw {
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
        Ok(Box::new(Pw(PipeWireBackend::start(cfg, rt, events)?)))
    }

    pub fn main() {
        let paths = mico_config::Paths::from_env();
        mico_daemon::init_logging(Some(&paths.log_file()));
        let opts = DaemonOptions {
            paths,
            backend: BackendKind::PipeWire,
            backend_reason: std::env::var("MICO_BACKEND_REASON")
                .unwrap_or_else(|_| "started directly".into()),
        };
        std::process::exit(mico_daemon::run(opts, start));
    }
}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("micod-pipewire: PipeWire is only supported on Linux");
    std::process::exit(mico_daemon::exit::NO_BACKEND);
}
