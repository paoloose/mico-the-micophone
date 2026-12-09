//! The backend thread: starts the engine clock and Mico Mic's USB device, then polls the
//! endpoints and keeps the microphone and headphone streams matching the plan.

use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mico_backend::rt::{FEED_CAPACITY_FRAMES, TickControl};
use mico_backend::{
    BackendConfig, BackendError, BackendEvent, BackendRequest, DeviceInfo, DeviceSelector,
    EventSink, MicChannelMode,
};
use mico_core::engine::EngineRt;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use crate::apps::SessionProcess;
use crate::clock::Clock;
use crate::plan::{Plan, decide};
use crate::policy::{Ledger, Policy};
use crate::streams::{Com, Stream};
use crate::usb::MicoDevice;

/// How often the endpoints are read again.
const POLL: Duration = Duration::from_millis(500);
/// How often returned ring halves are freed.
const TICK: Duration = Duration::from_millis(50);
/// How long Windows may take to make Mico Mic's endpoints after attaching (the first time it
/// installs the device).
const ENDPOINTS_WAIT: Duration = Duration::from_secs(60);

/// Handle to a running WASAPI backend thread.
pub struct WasapiBackend {
    tx: mpsc::Sender<BackendRequest>,
    thread: Option<JoinHandle<Result<(), BackendError>>>,
}

impl WasapiBackend {
    /// Starts the backend; returns once Mico Mic is served and attached (or why not).
    pub fn start(
        cfg: BackendConfig,
        engine: EngineRt,
        events: EventSink,
    ) -> Result<Self, BackendError> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("mico-wasapi".into())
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

impl Drop for WasapiBackend {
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

/// A running stream and what it was started for.
struct Running<K> {
    key: K,
    stream: Stream,
}

/// One captured application: its stream and the engine feed slot it fills.
struct AppCapture {
    stream: Stream,
    slot: usize,
    /// The process tree recorded.
    root: u32,
}

struct State {
    cfg: BackendConfig,
    events: EventSink,
    tick_ctl: TickControl,
    device: MicoDevice,
    mic: Option<Running<(String, MicChannelMode)>>,
    monitor: Option<Running<String>>,
    reported: Reported,
    enumerator: windows::Win32::Media::Audio::IMMDeviceEnumerator,
    warned_no_endpoints: bool,
    /// Applications being captured, by source key.
    captures: BTreeMap<String, AppCapture>,
    reported_apps: Option<Vec<mico_backend::Application>>,
    /// App names by program file.
    names: HashMap<PathBuf, String>,
    /// Mico App Sink's endpoint id, once Windows made it.
    app_sink: Option<String>,
    policy: Option<Policy>,
    ledger: Ledger,
    /// Processes moved to Mico App Sink by this daemon.
    moved: BTreeSet<u32>,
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
                        DeviceSelector::Named(n) => Some(n.clone()),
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

    /// Starts, restarts or stops the microphone to match `plan`.
    fn apply_mic(&mut self, plan: &Plan) {
        let want = plan
            .mic
            .as_ref()
            .filter(|_| plan.mic_open)
            .map(|d| (d.name.clone(), self.cfg.mic_channel_mode));
        let current = self
            .mic
            .as_ref()
            .filter(|r| !r.stream.is_finished())
            .map(|r| r.key.clone());
        if want == current {
            return;
        }
        if self.mic.take().is_some() {
            self.tick_ctl.clear_mic_feed();
        }
        let Some((id, mode)) = want else {
            return;
        };
        let side = self.tick_ctl.new_mic_feed(mode);
        match crate::streams::capture(&id, side) {
            Ok(stream) => {
                tracing::info!(device = %id, "microphone open");
                self.mic = Some(Running {
                    key: (id, mode),
                    stream,
                });
            }
            Err(e) => {
                tracing::warn!(error = %e, "cannot open the microphone");
                self.tick_ctl.clear_mic_feed();
            }
        }
    }

    /// Starts, restarts or stops the headphones to match `plan`.
    fn apply_monitor(&mut self, plan: &Plan) {
        let want = plan.monitor.as_ref().map(|d| d.name.clone());
        let current = self
            .monitor
            .as_ref()
            .filter(|r| !r.stream.is_finished())
            .map(|r| r.key.clone());
        if want == current {
            return;
        }
        if self.monitor.take().is_some() {
            self.tick_ctl.clear_monitor_feed();
        }
        let Some(id) = want else {
            return;
        };
        let side = self.tick_ctl.new_monitor_feed();
        match crate::streams::render(&id, side) {
            Ok(stream) => {
                tracing::info!(device = %id, "headphones playing");
                self.monitor = Some(Running { key: id, stream });
            }
            Err(e) => {
                tracing::warn!(error = %e, "cannot open the headphones");
                self.tick_ctl.clear_monitor_feed();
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

    /// Reads the endpoints and makes the streams match.
    fn reconcile(&mut self) {
        let mut snap = crate::devices::snapshot(&self.enumerator);
        // the device knows at once when an app opens Mico Mic; Windows' sessions say how many
        if snap.consumers == 0 && self.device.status().mic_open.load(Ordering::Relaxed) {
            snap.consumers = 1;
        }
        let plan = decide(&self.cfg, &snap);
        if plan.mico_mic.is_none() && !self.warned_no_endpoints {
            self.warned_no_endpoints = true;
            tracing::warn!("Windows has not made Mico Mic's endpoints yet");
        }
        self.report(&plan, snap.consumers);
        self.apply_mic(&plan);
        self.apply_monitor(&plan);
        self.app_sink = plan.app_sink.clone();
        self.reconcile_applications();
    }

    /// Lists the apps playing audio, keeps one process-loopback capture per application
    /// source, and moves the Only to Mico ones to Mico App Sink (and back).
    fn reconcile_applications(&mut self) {
        let procs = crate::apps::processes(&self.enumerator, &mut self.names);
        let audio: Vec<_> = procs.iter().map(SessionProcess::audio_process).collect();
        let apps = mico_backend::apps::applications(&audio);
        if self.reported_apps.as_ref() != Some(&apps) {
            self.reported_apps = Some(apps.clone());
            self.emit(BackendEvent::Applications(apps));
        }
        // source key -> (the process tree to record, the app's name, only to Mico)
        let wanted: BTreeMap<String, (u32, String, bool)> = self
            .cfg
            .application_sources
            .iter()
            .filter_map(|source| {
                let objects = mico_backend::apps::objects_of(&audio, source);
                let first = procs.iter().find(|p| objects.first() == Some(&p.pid))?;
                let key = source.source_key();
                let only = self.cfg.exclusive_applications.contains(&key);
                Some((key, (first.root, first.app.clone(), only)))
            })
            .collect();
        let stale: Vec<String> = self
            .captures
            .iter()
            .filter(|(key, c)| {
                c.stream.is_finished() || wanted.get(*key).is_none_or(|w| w.0 != c.root)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in stale {
            if let Some(c) = self.captures.remove(&key) {
                drop(c.stream);
                self.tick_ctl.clear_application_feed(c.slot);
            }
        }
        for (key, (root, name, _)) in &wanted {
            if self.captures.contains_key(key) {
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
            match crate::apps::capture(*root, feed) {
                Ok(stream) => {
                    tracing::info!(app = %name, pid = root, "capturing application");
                    self.captures.insert(
                        key.clone(),
                        AppCapture {
                            stream,
                            slot,
                            root: *root,
                        },
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, app = %name, "cannot capture application (needs Windows 10 build 20348 or later)");
                    self.tick_ctl.clear_application_feed(slot);
                }
            }
        }
        let only: BTreeSet<&str> = wanted
            .values()
            .filter(|w| w.2)
            .map(|w| w.1.as_str())
            .collect();
        self.route(&procs, &only);
    }

    /// Moves the processes of `only` apps to Mico App Sink; puts the others Mico moved back.
    fn route(&mut self, procs: &[SessionProcess], only: &BTreeSet<&str>) {
        if (only.is_empty() && self.moved.is_empty() && self.ledger.moved_apps().next().is_none())
            || self.policy.is_none()
        {
            if !only.is_empty() && self.policy.is_none() {
                tracing::warn!("Only to Mico is unavailable: no audio policy interface");
            }
            return;
        }
        let Some(policy) = &self.policy else { return };
        for p in procs {
            let move_it = only.contains(p.app.as_str()) && self.app_sink.is_some();
            if move_it {
                if self.moved.contains(&p.pid) {
                    continue;
                }
                let before = policy.get(p.pid);
                if before.as_deref() == self.app_sink.as_deref() {
                    self.moved.insert(p.pid);
                    continue;
                }
                self.ledger.moved(&p.exe, before);
                match policy.set(p.pid, self.app_sink.as_deref()) {
                    Ok(()) => {
                        tracing::info!(app = %p.app, pid = p.pid, "playing only to Mico");
                        self.moved.insert(p.pid);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, app = %p.app, "cannot move the app to Mico App Sink")
                    }
                }
            } else if self.ledger.contains(&p.exe) {
                let before = self.ledger.restore(&p.exe).flatten();
                match policy.set(p.pid, before.as_deref()) {
                    Ok(()) => {
                        tracing::info!(app = %p.app, "the app plays to its usual output again")
                    }
                    Err(e) => tracing::warn!(error = %e, app = %p.app, "cannot move the app back"),
                }
                let exe = &p.exe;
                self.moved
                    .retain(|pid| !procs.iter().any(|q| q.pid == *pid && &q.exe == exe));
            }
        }
    }

    /// Stops every application capture and puts the apps Mico moved back.
    fn clear_applications(&mut self) {
        for (_, c) in std::mem::take(&mut self.captures) {
            drop(c.stream);
            self.tick_ctl.clear_application_feed(c.slot);
        }
        if self.ledger.moved_apps().next().is_some() {
            let procs = crate::apps::processes(&self.enumerator, &mut self.names);
            self.route(&procs, &BTreeSet::new());
        }
    }

    fn halt(&mut self) {
        if self.mic.take().is_some() {
            self.tick_ctl.clear_mic_feed();
        }
        if self.monitor.take().is_some() {
            self.tick_ctl.clear_monitor_feed();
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
    let fail = |ready: &mpsc::Sender<Result<(), BackendError>>, e: String| {
        let _ = ready.send(Err(BackendError::Connect(e.clone())));
        Err(BackendError::Connect(e))
    };
    let _com = match Com::init() {
        Ok(c) => c,
        Err(e) => return fail(&ready, e),
    };
    let enumerator = match crate::devices::enumerator() {
        Ok(e) => e,
        Err(e) => {
            return fail(
                &ready,
                format!("no audio endpoints (is Windows Audio running?): {e}"),
            );
        }
    };
    let (tick, tick_ctl) = mico_backend::rt::tick(engine);
    let (mico_tx, mico_rx) = mico_backend::jitter::feed(2, FEED_CAPACITY_FRAMES);
    let clock = match Clock::start(tick, mico_tx) {
        Ok(c) => c,
        Err(e) => return fail(&ready, format!("cannot start the engine clock: {e}")),
    };
    let device = match MicoDevice::start(mico_rx) {
        Ok(d) => d,
        Err(e) => return fail(&ready, e),
    };
    let mut state = State {
        cfg,
        events,
        tick_ctl,
        device,
        mic: None,
        monitor: None,
        reported: Reported::default(),
        enumerator,
        warned_no_endpoints: false,
        captures: BTreeMap::new(),
        reported_apps: None,
        names: HashMap::new(),
        app_sink: None,
        policy: Policy::open(),
        ledger: Ledger::load(std::env::temp_dir().join("mico").join("moved-apps.tsv")),
        moved: BTreeSet::new(),
    };
    // Windows makes the endpoints a moment after attaching (longer the first time)
    let deadline = Instant::now() + ENDPOINTS_WAIT;
    while crate::devices::snapshot(&state.enumerator)
        .own(crate::plan::Flow::Capture)
        .is_none()
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(200));
    }
    state.reconcile();
    let _ = ready.send(Ok(()));
    state.emit(BackendEvent::Ready {
        server: "Windows Audio".into(),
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
    drop(clock);
    state.tick_ctl.collect();
    Ok(())
}
