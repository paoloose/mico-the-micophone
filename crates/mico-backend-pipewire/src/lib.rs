//! Native PipeWire backend.
//!
//! Runs a PipeWire main loop on its own thread and owns three streams (see `mico_backend`):
//! the "Mico Mic" `Audio/Source` whose callback runs the engine, a capture stream bound to the
//! real microphone, and a monitor playback stream. All three share one `node.group`, so the
//! graph schedules them from the same driver and they never drift apart.
//!
//! The thread exits when asked to or when the server connection breaks; the daemon then
//! creates a fresh engine and backend (state is replayed from its configuration).
//!
//! Linux only: elsewhere the crate is empty.

#![cfg(target_os = "linux")]

mod format;
mod graph;
mod streams;

mod applications;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use mico_backend::{BackendConfig, BackendError, BackendEvent, BackendRequest, EventSink};
use mico_core::engine::EngineRt;
use pipewire as pw;

use graph::Graph;

/// How often the control timer runs (device reconciliation, freeing returned buffers).
const TIMER_INTERVAL: Duration = Duration::from_millis(50);

/// Handle to a running PipeWire backend thread.
pub struct PipeWireBackend {
    tx: pw::channel::Sender<BackendRequest>,
    thread: Option<JoinHandle<Result<(), BackendError>>>,
}

impl std::fmt::Debug for PipeWireBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PipeWireBackend")
            .field("running", &!self.is_finished())
            .finish()
    }
}

impl PipeWireBackend {
    /// Connects to PipeWire, publishes the virtual microphone and starts processing.
    /// Returns once the virtual microphone has been created (or connecting failed).
    pub fn start(
        cfg: BackendConfig,
        engine: EngineRt,
        events: EventSink,
    ) -> Result<Self, BackendError> {
        let (tx, rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("mico-pipewire".into())
            .spawn(move || run(cfg, engine, events, rx, ready_tx))
            .map_err(|e| BackendError::Connect(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => match thread.join() {
                Ok(Err(e)) => Err(e),
                _ => Err(BackendError::Connect(
                    "backend thread ended unexpectedly".into(),
                )),
            },
        }
    }

    /// Sends a request to the backend thread.
    pub fn request(&self, r: BackendRequest) -> Result<(), BackendError> {
        self.tx.send(r).map_err(|_| BackendError::NotRunning)
    }

    /// Whether the backend thread has stopped (e.g. the server went away).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Stops the backend, removing the virtual microphone.
    pub fn shutdown(mut self) -> Result<(), BackendError> {
        self.stop()
    }

    fn stop(&mut self) -> Result<(), BackendError> {
        let _ = self.tx.send(BackendRequest::Shutdown);
        match self.thread.take() {
            Some(t) => t
                .join()
                .unwrap_or_else(|_| Err(BackendError::Server("backend thread panicked".into()))),
            None => Ok(()),
        }
    }
}

impl Drop for PipeWireBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Version of the PipeWire library loaded at runtime.
pub fn library_version() -> String {
    #[allow(unsafe_code)]
    // SAFETY: returns a pointer to a static NUL-terminated string owned by libpipewire.
    unsafe {
        let p = pw::sys::pw_get_library_version();
        if p.is_null() {
            return String::from("unknown");
        }
        std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

fn run(
    cfg: BackendConfig,
    engine: EngineRt,
    events: EventSink,
    rx: pw::channel::Receiver<BackendRequest>,
    ready: mpsc::Sender<Result<(), BackendError>>,
) -> Result<(), BackendError> {
    pw::init();
    let fail = |e: pw::Error| BackendError::Connect(e.to_string());
    let setup = || -> Result<_, BackendError> {
        let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(fail)?;
        let context = pw::context::ContextRc::new(&mainloop, None).map_err(fail)?;
        let core = context.connect_rc(None).map_err(fail)?;
        let registry = core.get_registry_rc().map_err(fail)?;
        Ok((mainloop, context, core, registry))
    };
    let (mainloop, _context, core, registry) = match setup() {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(BackendError::Connect(e.to_string())));
            return Err(e);
        }
    };

    let (tick, tick_ctl) = mico_backend::rt::tick(engine);
    let graph = Rc::new(RefCell::new(Graph::new(
        cfg.clone(),
        core.clone(),
        registry.downgrade(),
        tick_ctl,
        events,
    )));
    graph.borrow_mut().set_self(Rc::downgrade(&graph));

    let source = match streams::create_source(&core, &cfg, tick, Rc::downgrade(&graph)) {
        Ok(s) => s,
        Err(e) => {
            let e = BackendError::Server(format!("cannot create the virtual microphone: {e}"));
            let _ = ready.send(Err(BackendError::Server(e.to_string())));
            return Err(e);
        }
    };

    // Connection errors: the server restarted or went away.
    let disconnected = Rc::new(RefCell::new(None::<String>));
    let _core_listener = {
        let ml = mainloop.downgrade();
        let disc = disconnected.clone();
        core.add_listener_local()
            .error(move |id, _seq, res, msg| {
                tracing::warn!(id, res, msg, "pipewire error");
                if id == pw::core::PW_ID_CORE {
                    *disc.borrow_mut() = Some(format!("{msg} ({res})"));
                    if let Some(ml) = ml.upgrade() {
                        ml.quit();
                    }
                }
            })
            .register()
    };

    let _registry_listener = {
        let g_add = Rc::downgrade(&graph);
        let g_rm = Rc::downgrade(&graph);
        registry
            .add_listener_local()
            .global(move |obj| {
                if let Some(g) = g_add.upgrade() {
                    g.borrow_mut().on_global(obj);
                }
            })
            .global_remove(move |id| {
                if let Some(g) = g_rm.upgrade() {
                    g.borrow_mut().on_global_remove(id);
                }
            })
            .register()
    };

    let timer = {
        let g = Rc::downgrade(&graph);
        mainloop.loop_().add_timer(move |_| {
            if let Some(g) = g.upgrade() {
                g.borrow_mut().on_timer();
            }
        })
    };
    timer.update_timer(Some(TIMER_INTERVAL), Some(TIMER_INTERVAL));

    let _requests = {
        let g = Rc::downgrade(&graph);
        let ml = mainloop.downgrade();
        rx.attach(mainloop.loop_(), move |req| match req {
            BackendRequest::Shutdown => {
                if let Some(ml) = ml.upgrade() {
                    ml.quit();
                }
            }
            other => {
                if let Some(g) = g.upgrade() {
                    g.borrow_mut().on_request(other);
                }
            }
        })
    };

    let _ = ready.send(Ok(()));
    graph.borrow().emit(BackendEvent::Ready {
        server: format!("PipeWire {}", library_version()),
    });

    mainloop.run();

    // Tear down: capture and monitor first, then the virtual microphone.
    timer.update_timer(None, None);
    graph.borrow_mut().teardown();
    drop(source);
    let reason = disconnected.borrow_mut().take();
    if let Some(reason) = reason {
        graph.borrow().emit(BackendEvent::Disconnected {
            reason: reason.clone(),
        });
        return Err(BackendError::Server(reason));
    }
    Ok(())
}
