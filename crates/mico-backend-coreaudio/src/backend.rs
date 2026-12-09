//! The backend thread: answers requests, polls the devices, and rebuilds the aggregate when
//! the plan changes.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mico_backend::rt::{TickControl, TickSide};
use mico_backend::{
    BackendConfig, BackendError, BackendEvent, BackendRequest, DeviceInfo, EventSink,
};
use mico_core::engine::EngineRt;

use crate::hal::{AggregateDevice, IoState, Running};
use crate::plan::{Aggregate, Plan, decide};

/// How often devices are read again (Core Audio has listeners, but a poll is simpler and
/// device changes are rare).
const POLL: Duration = Duration::from_millis(500);
/// How often returned ring halves are freed.
const TICK: Duration = Duration::from_millis(50);

/// Handle to a running Core Audio backend thread.
pub struct CoreAudioBackend {
    tx: mpsc::Sender<BackendRequest>,
    thread: Option<JoinHandle<Result<(), BackendError>>>,
}

impl CoreAudioBackend {
    /// Starts the backend; returns once Mico Mic runs (or why it cannot).
    pub fn start(
        cfg: BackendConfig,
        engine: EngineRt,
        events: EventSink,
    ) -> Result<Self, BackendError> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("mico-coreaudio".into())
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

    pub fn request(&self, r: BackendRequest) -> Result<(), BackendError> {
        self.tx.send(r).map_err(|_| BackendError::NotRunning)
    }

    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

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

impl Drop for CoreAudioBackend {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// What was last reported, so events go out on changes only.
#[derive(Default)]
struct Reported {
    devices: Option<Vec<DeviceInfo>>,
    consumers: Option<u32>,
    mic: Option<Option<String>>,
    monitor: Option<Option<String>>,
}

struct State {
    cfg: BackendConfig,
    events: EventSink,
    tick_ctl: TickControl,
    /// The tick while no aggregate runs.
    idle_tick: Option<TickSide>,
    running: Option<(Running, Aggregate, mico_backend::MicChannelMode)>,
    reported: Reported,
    /// Applications being captured, by source key.
    captures: std::collections::BTreeMap<String, AppCapture>,
    reported_apps: Option<Vec<mico_backend::Application>>,
    /// Numbers the capture aggregates apart.
    next_capture: u32,
    warned_no_taps: bool,
}

/// One captured application: what its tap holds, and the engine feed it fills.
struct AppCapture {
    capture: crate::taps::Capture,
    slot: usize,
    objects: Vec<u32>,
    muted: bool,
}

impl State {
    fn emit(&self, e: BackendEvent) {
        (self.events)(e);
    }

    fn report(&mut self, plan: &Plan, consumers: u32) {
        if self.reported.devices.as_ref() != Some(&plan.devices) {
            self.reported.devices = Some(plan.devices.clone());
            self.emit(BackendEvent::Devices(plan.devices.clone()));
        }
        if self.reported.consumers != Some(consumers) {
            self.reported.consumers = Some(consumers);
            self.emit(BackendEvent::Consumers(consumers));
        }
        let mic = plan.mic.as_ref().map(|d| d.name.clone());
        if self.reported.mic.as_ref() != Some(&mic) {
            self.reported.mic = Some(mic);
            match &plan.mic {
                Some(d) => self.emit(BackendEvent::MicConnected(d.clone())),
                None => self.emit(BackendEvent::MicLost {
                    name: match &self.cfg.mic {
                        mico_backend::DeviceSelector::Named(n) => Some(n.clone()),
                        _ => None,
                    },
                }),
            }
        }
        let monitor = plan.monitor.as_ref().map(|d| d.name.clone());
        if self.reported.monitor.as_ref() != Some(&monitor) {
            self.reported.monitor = Some(monitor);
            self.emit(BackendEvent::MonitorConnected(plan.monitor.clone()));
        }
    }

    /// Stops the running aggregate (if any) and takes the tick back.
    fn halt(&mut self) {
        if let Some((running, _, _)) = self.running.take() {
            let state = running.stop();
            self.idle_tick = Some(state.tick);
            // the feeds' other halves come back through the tick and are freed by `collect`
            self.tick_ctl.clear_mic_feed();
            self.tick_ctl.clear_monitor_feed();
        }
    }

    /// Makes the running aggregate match `plan`.
    fn apply(&mut self, plan: &Plan) -> Result<(), String> {
        let current = self.running.as_ref().map(|(_, a, m)| (a, *m));
        if current == Some((&plan.aggregate, plan.mic_mode)) {
            return Ok(());
        }
        self.halt();
        tracing::info!(aggregate = ?plan.aggregate, "building the aggregate device");
        let device = AggregateDevice::create(&plan.aggregate, self.cfg.latency_frames)
            .map_err(|e| format!("cannot create the aggregate device: {e}"))?;
        let capture = plan
            .aggregate
            .mic
            .is_some()
            .then(|| self.tick_ctl.new_mic_feed(plan.mic_mode));
        let monitor = plan
            .aggregate
            .monitor
            .is_some()
            .then(|| self.tick_ctl.new_monitor_feed());
        let tick = self
            .idle_tick
            .take()
            .expect("the tick is idle while halted");
        // apps record what goes into the shared region: Mico Mic's own output is ducked
        // while an app records with voice processing (Meet, Zoom, FaceTime)
        let shared = match mico_mic_driver::shared::Writer::open() {
            Ok(w) => Some(w),
            Err(e) => {
                tracing::warn!(error = %e, "no shared memory from the Mico Mic driver: calls that use voice processing will hear Mico Mic faintly (reinstall the driver)");
                None
            }
        };
        let io = IoState::new(tick, capture, monitor, shared, &plan.aggregate);
        match Running::start(device, io) {
            Ok(running) => {
                self.running = Some((running, plan.aggregate.clone(), plan.mic_mode));
                Ok(())
            }
            Err((e, io)) => {
                self.idle_tick = Some(io.tick);
                self.tick_ctl.clear_mic_feed();
                self.tick_ctl.clear_monitor_feed();
                Err(format!("cannot start audio: {e}"))
            }
        }
    }

    fn on_request(&mut self, r: BackendRequest) {
        match r {
            BackendRequest::SetMic(s) => self.cfg.mic = s,
            BackendRequest::SetMonitor(s) => self.cfg.monitor = s,
            BackendRequest::SetMicChannelMode(m) => self.cfg.mic_channel_mode = m,
            BackendRequest::SetMicOpen(o) => self.cfg.mic_open = o,
            BackendRequest::SetApplications(apps, exclusive) => {
                self.cfg.application_sources = apps;
                self.cfg.exclusive_applications = exclusive;
            }
            BackendRequest::Refresh => {
                self.reported = Reported::default();
                self.reported_apps = None;
            }
            BackendRequest::Shutdown => {}
        }
    }

    /// Reads the devices and applies the plan; errors are logged and retried next poll.
    fn reconcile(&mut self) {
        let (snap, _) = crate::hal::snapshot();
        match decide(&self.cfg, &snap) {
            Ok(plan) => {
                self.report(&plan, snap.consumers);
                if let Err(e) = self.apply(&plan) {
                    tracing::error!(error = %e, "audio setup failed");
                }
            }
            Err(e) => {
                self.halt();
                tracing::error!(error = %e, "Mico Mic is unavailable");
            }
        }
        self.reconcile_applications();
    }

    /// Lists the apps playing audio and keeps one tap per application source: rebuilt when
    /// the app's processes or "Only to Mico" change, removed when the source goes.
    fn reconcile_applications(&mut self) {
        if !crate::taps::available() {
            if !self.cfg.application_sources.is_empty() && !self.warned_no_taps {
                self.warned_no_taps = true;
                tracing::warn!("capturing applications needs macOS 14.2 or later");
            }
            return;
        }
        let processes = crate::taps::processes();
        let apps = mico_backend::apps::applications(&processes);
        if self.reported_apps.as_ref() != Some(&apps) {
            self.reported_apps = Some(apps.clone());
            self.emit(BackendEvent::Applications(apps));
        }
        let wanted: std::collections::BTreeMap<String, (Vec<u32>, bool, String)> = self
            .cfg
            .application_sources
            .iter()
            .filter_map(|source| {
                let objects = mico_backend::apps::objects_of(&processes, source);
                let key = source.source_key();
                let muted = self.cfg.exclusive_applications.contains(&key);
                (!objects.is_empty()).then(|| (key, (objects, muted, source.name.clone())))
            })
            .collect();
        // a change of processes updates the running tap in place (no gap); a change of muting,
        // what cannot be updated and what went away are dropped (the loop below builds them
        // again)
        let mut stale: Vec<String> = self
            .captures
            .keys()
            .filter(|key| !wanted.contains_key(*key))
            .cloned()
            .collect();
        for (key, c) in &mut self.captures {
            let Some((objects, muted, name)) = wanted.get(key) else {
                continue;
            };
            if *objects == c.objects && *muted == c.muted {
                continue;
            }
            if *muted != c.muted {
                stale.push(key.clone());
                continue;
            }
            match c.capture.update(objects) {
                Ok(()) => {
                    tracing::debug!(app = %name, "application capture follows its processes");
                    c.objects = objects.clone();
                }
                Err(e) => {
                    tracing::warn!(error = %e, app = %name, "rebuilding the application capture");
                    stale.push(key.clone());
                }
            }
        }
        for key in stale {
            if let Some(c) = self.captures.remove(&key) {
                drop(c.capture);
                self.tick_ctl.clear_application_feed(c.slot);
            }
        }
        for (key, (objects, muted, name)) in wanted {
            if self.captures.contains_key(&key) {
                continue;
            }
            let Some(slot) = (0..mico_backend::rt::MAX_APPLICATION_STREAMS)
                .find(|s| !self.captures.values().any(|c| c.slot == *s))
            else {
                break;
            };
            let Some(feed) = self.tick_ctl.new_application_feed(slot, key.clone()) else {
                break;
            };
            self.next_capture += 1;
            match crate::taps::Capture::start(&objects, muted, &name, feed, self.next_capture) {
                Ok(capture) => {
                    tracing::info!(app = %name, muted, "capturing application");
                    self.captures.insert(
                        key,
                        AppCapture {
                            capture,
                            slot,
                            objects,
                            muted,
                        },
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, app = %name, "cannot capture application");
                    self.tick_ctl.clear_application_feed(slot);
                }
            }
        }
    }

    /// Stops every application capture.
    fn clear_applications(&mut self) {
        for (_, c) in std::mem::take(&mut self.captures) {
            drop(c.capture);
            self.tick_ctl.clear_application_feed(c.slot);
        }
    }
}

fn run(
    cfg: BackendConfig,
    engine: EngineRt,
    events: EventSink,
    rx: mpsc::Receiver<BackendRequest>,
    ready: mpsc::Sender<Result<(), BackendError>>,
) -> Result<(), BackendError> {
    let (tick, tick_ctl) = mico_backend::rt::tick(engine);
    let mut state = State {
        cfg,
        events,
        tick_ctl,
        idle_tick: Some(tick),
        running: None,
        reported: Reported::default(),
        captures: Default::default(),
        reported_apps: None,
        next_capture: 0,
        warned_no_taps: false,
    };

    crate::hal::claim_driver();
    // the first plan decides whether the backend can start at all
    let (snap, _) = crate::hal::snapshot();
    let started = decide(&state.cfg, &snap)
        .map_err(|e| BackendError::Connect(e.to_string()))
        .and_then(|plan| {
            state.report(&plan, snap.consumers);
            state.apply(&plan).map_err(BackendError::Server)
        });
    if let Err(e) = started {
        let _ = ready.send(Err(BackendError::Connect(e.to_string())));
        return Err(e);
    }
    let _ = ready.send(Ok(()));
    state.emit(BackendEvent::Ready {
        server: "Core Audio".into(),
    });

    let mut next_poll = Instant::now() + POLL;
    loop {
        match rx.recv_timeout(TICK) {
            Ok(BackendRequest::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(r) => {
                state.on_request(r);
                next_poll = Instant::now();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        state.tick_ctl.collect();
        if Instant::now() >= next_poll {
            state.reconcile();
            next_poll = Instant::now() + POLL;
        }
    }
    state.clear_applications();
    state.halt();
    state.tick_ctl.collect();
    Ok(())
}
