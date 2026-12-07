//! The controller: single owner of all daemon state.

#[path = "playback.rs"]
mod playback;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};

use mico_backend::{
    BackendConfig, BackendEvent, BackendRequest, DeviceClass, DeviceInfo, DeviceSelector,
    MicChannelMode, MicOpen,
};
use mico_bridge::Catalog;
use mico_clip::ImportOptions;
use mico_config::Config;
use mico_core::ENGINE_RATE;
use mico_core::dsp::db_to_lin;
use mico_core::engine::{
    Command, EngineConfig, EngineController, Event as EngineEvent, GainTarget, new_engine,
    ramp_frames,
};
use mico_fx::{EffectSpec, Fx};
use mico_ipc::{
    Device, ErrorCode, Event, Level, MeterPair, Meters, MuteTarget, PROTO, PluginInfo, PluginList,
    PluginProblem, Request, Response, ServerEnvelope, Status, Switch, Target, Topic,
};
use mico_soundboard::Soundboard;

use crate::routing::Routing;
use crate::server::ClientId;
use crate::{Backend, DaemonOptions, StartBackend};

/// Ramp for level changes made by users.
const LEVEL_RAMP_MS: f32 = 30.0;

pub enum Msg {
    Connected {
        client: ClientId,
        tx: mpsc::Sender<ServerEnvelope>,
    },
    Disconnected(ClientId),
    Request {
        client: ClientId,
        id: u64,
        req: Request,
    },
    Backend(BackendEvent),
    ClipLoaded {
        clip: String,
        result: mico_soundboard::LoadResult,
    },
    /// A slow clip load (a long file) is progressing.
    ClipProgress {
        clip: String,
        progress: mico_ipc::Preparing,
    },
    PluginsScanned(Result<Catalog, String>),
    Tick,
    Shutdown,
}

struct Client {
    protocol_minor: u32,
    tx: mpsc::Sender<ServerEnvelope>,
    topics: HashSet<Topic>,
}

pub struct Controller {
    opts: DaemonOptions,
    start: StartBackend,
    tx: mpsc::Sender<Msg>,
    config: Config,
    config_writable: bool,
    soundboard: Soundboard,
    engine: EngineController,
    backend: Option<Box<dyn Backend>>,
    restart_at: Option<Instant>,
    backoff: Duration,
    server: String,
    clients: HashMap<ClientId, Client>,
    devices: Vec<DeviceInfo>,
    applications: Vec<mico_backend::Application>,
    mic: Option<DeviceInfo>,
    monitor: Option<DeviceInfo>,
    consumers: u32,
    /// Imports waiting for their clip to load: clip id -> (client, request id).
    pending_imports: HashMap<String, (ClientId, u64)>,
    warnings_extra: Vec<String>,
    state_dirty: bool,
    running: bool,
    started: Instant,
    /// Effects supervisor (None when the effects host is not installed: `fx_error` says why).
    fx: Option<Fx>,
    fx_error: Option<String>,
    fx_plugin_path: Option<std::ffi::OsString>,
    /// The routing graph (`routing.toml`) and how the engine runs it.
    routing: Routing,
    scanning: bool,
    managed_revision: Option<SystemTime>,
    scan_revision: Option<SystemTime>,
    next_plugin_check: Instant,
    /// Clients holding the mic open ("Test mic").
    mic_holders: HashSet<ClientId>,
    /// Playback instances (Now Playing).
    playbacks: playback::Playbacks,
}

/// Exposes Cargo's development libraries as CLAP bundles for the scanner.
fn dev_plugin_dir(cache_dir: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?;
    let dir = cache_dir.join("dev-plugins");
    let mut found = false;
    for (lib, name) in [
        (
            "libmico_input_sensitivity.so",
            "mico-input-sensitivity.clap",
        ),
        ("libmico_delay.so", "mico-delay.clap"),
    ] {
        let lib = bin.join(lib);
        let link = dir.join(name);
        let _ = std::fs::remove_file(&link);
        if lib.is_file() && std::fs::create_dir_all(&dir).is_ok() {
            found |= std::os::unix::fs::symlink(lib, link).is_ok();
        }
    }
    found.then_some(dir)
}

fn setup_fx(
    paths: &mico_config::Paths,
    specs: Vec<EffectSpec>,
) -> (Option<Fx>, Option<String>, Option<std::ffi::OsString>) {
    let Some(exe) = crate::find_helper("mico-fx-host") else {
        return (
            None,
            Some("the effects host (mico-fx-host) is not installed".into()),
            None,
        );
    };
    let mut dirs: Vec<PathBuf> = std::env::var_os("MICO_PLUGIN_PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    dirs.insert(0, paths.plugins_dir.clone());
    if let Ok(exe) = std::env::current_exe()
        && let Some(bin) = exe.parent()
    {
        dirs.push(bin.join("plugins"));
    }
    if let Some(d) = dev_plugin_dir(&paths.cache_dir) {
        dirs.push(d);
    }
    let plugin_path = (!dirs.is_empty())
        .then(|| std::env::join_paths(dirs).ok())
        .flatten();
    match Fx::new(exe, plugin_path.clone()) {
        Ok(mut fx) => {
            if let Some(log) = crate::log_path() {
                fx.set_log_file(log.to_path_buf());
            }
            fx.set_plugin_state_dir(paths.state_dir.join("plugins"));
            fx.load(specs);
            (Some(fx), None, plugin_path)
        }
        Err(e) => (None, Some(format!("effects unavailable: {e}")), None),
    }
}

fn device(d: &DeviceInfo) -> Device {
    Device {
        name: d.name.clone(),
        description: d.description.clone(),
        class: match d.class {
            DeviceClass::Source => "source".into(),
            DeviceClass::Sink => "sink".into(),
        },
        api: d.api.clone(),
        is_default: d.is_default,
    }
}

fn selector(s: &str) -> DeviceSelector {
    match s {
        "" | "default" => DeviceSelector::Default,
        "none" => DeviceSelector::None,
        name => DeviceSelector::Named(name.to_string()),
    }
}

fn channel_mode(s: &str) -> MicChannelMode {
    match s {
        "left" => MicChannelMode::Left,
        "right" => MicChannelMode::Right,
        _ => MicChannelMode::MonoMix,
    }
}

fn import_options(c: &Config) -> ImportOptions {
    ImportOptions {
        normalize: c.clips.normalize,
        target_lufs: c.clips.target_lufs,
        ..ImportOptions::default()
    }
}

fn mic_open(s: &str) -> MicOpen {
    if s == "always" {
        MicOpen::Always
    } else {
        MicOpen::OnDemand
    }
}

impl Controller {
    pub fn new(
        opts: DaemonOptions,
        start: StartBackend,
        tx: mpsc::Sender<Msg>,
    ) -> Result<Self, String> {
        let mut warnings = Vec::new();
        let (mut config, config_writable) = match mico_config::load_config(&opts.paths.config_file)
        {
            Ok(l) => {
                if l.migrated
                    && let Err(e) = mico_config::save_config(&opts.paths.config_file, &l.value)
                {
                    warnings.push(e.to_string());
                }
                (l.value, true)
            }
            Err(e) => {
                tracing::error!(error = %e, "configuration not loaded; using defaults");
                warnings.push(format!("{e} — using default settings"));
                (Config::default(), false)
            }
        };
        let loaded_tx = tx.clone();
        let progress_tx = tx.clone();
        let (soundboard, library_warning) = Soundboard::open_with(
            &opts.paths,
            import_options(&config),
            Box::new(move |clip, result| loaded_tx.send(Msg::ClipLoaded { clip, result }).is_ok()),
            Some(Box::new(move |clip, progress| {
                let _ = progress_tx.send(Msg::ClipProgress { clip, progress });
            })),
        );
        warnings.extend(library_warning);

        // the graph, migrated from the v0.1 mic effects on the first start
        let (routing, took_over, routing_warning) = Routing::load(
            opts.paths.routing_file.clone(),
            &config.effects.mic,
            config_writable,
        );
        warnings.extend(routing_warning);
        if took_over {
            config.effects.mic.clear();
            if let Err(e) = mico_config::save_config(&opts.paths.config_file, &config) {
                warnings.push(e.to_string());
            }
        }
        let (fx, fx_error, fx_plugin_path) =
            setup_fx(&opts.paths, crate::routing::specs(routing.graph()));
        let managed_revision = mico_config::plugins::revision(&opts.paths.plugins_dir);
        let (engine, rt) = new_engine(Self::engine_config(&config));
        let mut c = Self {
            opts,
            start,
            tx,
            config,
            config_writable,
            soundboard,
            engine,
            backend: None,
            restart_at: None,
            backoff: Duration::from_millis(500),
            server: String::new(),
            clients: HashMap::new(),
            devices: Vec::new(),
            applications: Vec::new(),
            mic: None,
            monitor: None,
            consumers: 0,
            pending_imports: HashMap::new(),
            warnings_extra: warnings,
            state_dirty: true,
            running: true,
            started: Instant::now(),
            fx,
            fx_error,
            fx_plugin_path,
            routing,
            scanning: false,
            managed_revision,
            scan_revision: managed_revision,
            next_plugin_check: Instant::now(),
            mic_holders: HashSet::new(),
            playbacks: playback::Playbacks::default(),
        };
        c.start_scan();
        c.apply_levels(0);
        c.routing.engine_started(&mut c.engine, c.fx.as_mut());
        c.start_backend(rt)?;
        Ok(c)
    }

    fn engine_config(c: &Config) -> EngineConfig {
        EngineConfig {
            max_voices: c.clips.max_voices.clamp(1, 256),
            ..EngineConfig::default()
        }
    }

    fn backend_config(&self) -> BackendConfig {
        let a = &self.config.audio;
        BackendConfig {
            description: a.virtual_mic_name.clone(),
            latency_frames: a.latency_frames.clamp(32, 4096),
            mic: selector(&a.mic),
            monitor: selector(&a.monitor),
            mic_channel_mode: channel_mode(&a.mic_channel_mode),
            mic_open: self.mic_open_policy(),
            make_default: a.make_default,
            application_sources: self.routing.application_sources(),
            instance: format!("{}-{}", std::process::id(), ulid::Ulid::generate()),
            ..BackendConfig::default()
        }
    }

    fn start_backend(&mut self, rt: mico_core::engine::EngineRt) -> Result<(), String> {
        let tx = self.tx.clone();
        let sink: mico_backend::EventSink = Box::new(move |e| {
            let _ = tx.send(Msg::Backend(e));
        });
        match (self.start)(self.backend_config(), rt, sink) {
            Ok(b) => {
                self.backend = Some(b);
                self.restart_at = None;
                self.backoff = Duration::from_millis(500);
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Sends every level and mute from the config to the engine.
    fn apply_levels(&mut self, ramp: u32) {
        let m = self.config.mix.clone();
        let levels = [
            (GainTarget::MicIn, m.mic_db),
            (GainTarget::ClipsToMic, m.clips_to_mic_db),
            (GainTarget::ClipsToMonitor, m.clips_to_monitor_db),
            (GainTarget::MicToMonitor, m.mic_to_monitor_db),
            (GainTarget::Master, m.master_db),
            (GainTarget::MonitorMaster, m.monitor_db),
        ];
        for (t, db) in levels {
            let _ = self.engine.send(Command::SetGain {
                target: t,
                linear: db_to_lin(db),
                ramp_frames: ramp,
            });
        }
        for (t, muted) in [
            (GainTarget::MicIn, m.mic_muted),
            (GainTarget::ClipsToMic, m.clips_muted),
            (GainTarget::ClipsToMonitor, m.clips_muted),
            (GainTarget::MonitorMaster, m.monitor_muted),
        ] {
            let _ = self.engine.send(Command::SetMute { target: t, muted });
        }
    }

    pub fn run(&mut self, rx: mpsc::Receiver<Msg>) {
        while self.running {
            let Ok(msg) = rx.recv() else { break };
            self.handle(msg);
            // handle bursts before publishing state
            while let Ok(msg) = rx.try_recv() {
                self.handle(msg);
                if !self.running {
                    break;
                }
            }
            if self.state_dirty {
                self.state_dirty = false;
                self.broadcast(Topic::State, Event::Status(self.status()));
            }
        }
        if let Some(b) = self.backend.take() {
            b.shutdown();
        }
        if let Some(fx) = self.fx.as_mut() {
            fx.shutdown();
        }
        self.routing.tick(true);
        self.engine.collect_garbage();
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Connected { client, tx } => {
                self.clients.insert(
                    client,
                    Client {
                        protocol_minor: 0,
                        tx,
                        topics: HashSet::new(),
                    },
                );
            }
            Msg::Disconnected(client) => {
                self.clients.remove(&client);
                if self.mic_holders.remove(&client) {
                    self.mic_hold_changed();
                }
            }
            Msg::Request { client, id, req } => {
                if let Some(reply) = self.request(client, id, req) {
                    self.send_to(client, reply);
                }
            }
            Msg::Backend(e) => self.backend_event(e),
            Msg::ClipLoaded { clip, result } => self.clip_loaded(clip, result),
            Msg::ClipProgress { clip, progress } => self.clip_progress(clip, progress),
            Msg::PluginsScanned(r) => self.plugins_scanned(r),
            Msg::Tick => self.tick(),
            Msg::Shutdown => self.running = false,
        }
    }

    fn send_to(&self, client: ClientId, env: ServerEnvelope) {
        if let Some(c) = self.clients.get(&client) {
            let _ = c.tx.send(env);
        }
    }

    fn broadcast(&self, topic: Topic, e: Event) {
        for c in self.clients.values().filter(|c| c.topics.contains(&topic)) {
            let _ = c.tx.send(ServerEnvelope::event(e.clone()));
        }
    }

    // ------------------------------------------------------------ periodic work

    fn tick(&mut self) {
        self.engine.collect_garbage();
        if self.fx.is_some() && !self.scanning && Instant::now() >= self.next_plugin_check {
            self.next_plugin_check = Instant::now() + Duration::from_millis(500);
            if mico_config::plugins::revision(&self.opts.paths.plugins_dir) != self.managed_revision
            {
                self.start_scan();
            }
        }
        self.fx_tick();
        let mut events = Vec::new();
        self.engine.poll_events(|e| events.push(e));
        for e in events {
            self.engine_event(e);
        }
        self.playback_tick();
        if self
            .clients
            .values()
            .any(|c| c.topics.contains(&Topic::Meters))
        {
            let m = self.engine.meters();
            let pair = |r: mico_core::dsp::MeterReading| MeterPair {
                peak: r.peak_db[0].max(r.peak_db[1]),
                rms: r.rms_db[0].max(r.rms_db[1]),
            };
            self.broadcast(
                Topic::Meters,
                Event::Meters(Meters {
                    mic: pair(m.mic),
                    clips: pair(m.clips),
                    output: pair(m.output),
                    monitor: pair(m.monitor),
                    mixes: self
                        .engine
                        .mix_meters()
                        .map(|(id, level)| (id.to_owned(), pair(level)))
                        .collect(),
                    mix_inputs: self
                        .engine
                        .mix_input_meters()
                        .map(|(id, level)| (id.to_owned(), pair(level)))
                        .collect(),
                    ports: self
                        .engine
                        .port_meters()
                        .map(|(port, level)| (port.clone(), pair(level)))
                        .collect(),
                    limiter_gr_db: m.limiter_gr_db,
                    effects: self
                        .fx
                        .as_ref()
                        .map(|fx| self.routing.meters(fx))
                        .unwrap_or_default(),
                }),
            );
        }
        // supervise the backend
        if self.backend.as_ref().is_some_and(|b| b.is_finished()) {
            tracing::warn!("audio backend stopped; restarting");
            if let Some(b) = self.backend.take() {
                b.shutdown();
            }
            self.restart_at = Some(Instant::now() + self.backoff);
            self.state_dirty = true;
        }
        if let Some(at) = self.restart_at
            && Instant::now() >= at
        {
            self.restart_backend();
        }
    }

    fn restart_backend(&mut self) {
        // A fresh engine: the old real-time half died with the backend thread.
        let (engine, rt) = new_engine(Self::engine_config(&self.config));
        self.engine = engine;
        self.routing
            .engine_started(&mut self.engine, self.fx.as_mut());
        self.soundboard.engine_restarted();
        self.playbacks_restarted();
        self.apply_levels(0);
        match self.start_backend(rt) {
            Ok(()) => tracing::info!("audio backend restarted"),
            Err(e) => {
                self.backoff = (self.backoff * 2).min(Duration::from_secs(5));
                self.restart_at = Some(Instant::now() + self.backoff);
                tracing::warn!(error = %e, retry_in = ?self.backoff, "backend restart failed");
            }
        }
        self.state_dirty = true;
    }

    fn engine_event(&mut self, e: EngineEvent) {
        self.playback_engine_event(&e);
        match self.soundboard.engine_event(&e) {
            Some((clip, true)) => self.broadcast(Topic::Voices, Event::ClipStarted { clip }),
            Some((clip, false)) => self.broadcast(Topic::Voices, Event::ClipEnded { clip }),
            None => {}
        }
    }

    fn backend_event(&mut self, e: BackendEvent) {
        match e {
            BackendEvent::Ready { server } => self.server = server,
            BackendEvent::Devices(d) => {
                self.devices = d;
                self.broadcast(
                    Topic::State,
                    Event::Devices {
                        devices: self.devices.iter().map(device).collect(),
                    },
                );
            }
            BackendEvent::MicConnected(d) => {
                self.mic = Some(d);
                let _ = self.engine.send(Command::SetMicPresent(true));
            }
            BackendEvent::Applications(applications) => {
                self.applications = applications;
                self.broadcast(
                    Topic::State,
                    Event::Graph(self.routing.info(
                        &self.engine,
                        self.fx.as_ref(),
                        &self.applications,
                    )),
                );
            }
            BackendEvent::MicLost { .. } => {
                self.mic = None;
                let _ = self.engine.send(Command::SetMicPresent(false));
            }
            BackendEvent::MonitorConnected(d) => {
                self.monitor = d;
                self.mic_hold_changed();
            }
            BackendEvent::Consumers(n) => self.consumers = n,
            BackendEvent::Disconnected { reason } => {
                self.applications.clear();
                self.broadcast(
                    Topic::State,
                    Event::Graph(self.routing.info(
                        &self.engine,
                        self.fx.as_ref(),
                        &self.applications,
                    )),
                );
                tracing::warn!(%reason, "sound server connection lost");
            }
        }
        self.state_dirty = true;
    }

    fn save_config(&mut self) {
        if !self.config_writable {
            return;
        }
        if let Err(e) = mico_config::save_config(&self.opts.paths.config_file, &self.config) {
            tracing::error!(error = %e, "cannot save the configuration");
        }
    }

    // ------------------------------------------------------------ clips

    fn clip_loaded(&mut self, clip: String, result: mico_soundboard::LoadResult) {
        self.soundboard.clip_loaded(&clip, result);
        if let Some((client, id)) = self.pending_imports.remove(&clip) {
            let reply = match self.soundboard.finish_import(&mut self.engine, &clip) {
                Ok(info) => ServerEnvelope::ok(id, Response::Clip(info)),
                Err(e) => clip_error(id, e),
            };
            self.send_to(client, reply);
        }
        self.broadcast_clips();
    }

    fn broadcast_clips(&self) {
        self.broadcast(
            Topic::State,
            Event::Clips {
                clips: self.soundboard.list(),
            },
        );
    }

    // ------------------------------------------------------------ requests

    fn request(&mut self, client: ClientId, rid: u64, req: Request) -> Option<ServerEnvelope> {
        let ok = |r| Some(ServerEnvelope::ok(rid, r));
        match req {
            Request::Hello {
                proto,
                client: name,
            } => {
                tracing::debug!(client = %name, "client connected");
                if proto.major != PROTO.major {
                    return Some(ServerEnvelope::err(
                        rid,
                        ErrorCode::ProtocolMismatch,
                        format!(
                            "daemon speaks protocol {}.x, client {}.x",
                            PROTO.major, proto.major
                        ),
                    ));
                }
                if let Some(connection) = self.clients.get_mut(&client) {
                    connection.protocol_minor = proto.minor;
                }
                ok(Response::Welcome {
                    proto: PROTO,
                    daemon: env!("CARGO_PKG_VERSION").into(),
                    backend: self.opts.backend.to_string(),
                })
            }
            Request::Status => ok(Response::Status(self.status())),
            Request::Subscribe { topics } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.topics.extend(topics.iter().copied());
                }
                // playback instances: a reconnecting window snaps to this snapshot
                let voices = topics
                    .contains(&Topic::Voices)
                    .then(|| ServerEnvelope::event(self.playbacks_event()));
                // initial snapshot
                if topics.contains(&Topic::State) {
                    let st = self.status();
                    let clips = self.soundboard.list();
                    let devices = self.devices.iter().map(device).collect();
                    self.send_to(client, ServerEnvelope::ok(rid, Response::Ok));
                    self.send_to(client, ServerEnvelope::event(Event::Status(st)));
                    self.send_to(client, ServerEnvelope::event(Event::Clips { clips }));
                    self.send_to(
                        client,
                        ServerEnvelope::event(Event::Banks {
                            names: self.soundboard.banks().to_vec(),
                        }),
                    );
                    self.send_to(client, ServerEnvelope::event(Event::Devices { devices }));
                    if let Some(fx) = &self.fx {
                        let effects = fx.info();
                        self.send_to(client, ServerEnvelope::event(Event::Effects { effects }));
                    }
                    let graph =
                        self.routing
                            .info(&self.engine, self.fx.as_ref(), &self.applications);
                    self.send_to(client, ServerEnvelope::event(Event::Graph(graph)));
                    if let Some(v) = voices {
                        self.send_to(client, v);
                    }
                    return None;
                }
                if let Some(v) = voices {
                    self.send_to(client, ServerEnvelope::ok(rid, Response::Ok));
                    self.send_to(client, v);
                    return None;
                }
                ok(Response::Ok)
            }
            Request::ListClips => ok(Response::Clips {
                clips: self.soundboard.list(),
            }),
            Request::EditBoard { edit } => match self.soundboard.edit_board(edit) {
                Ok(()) => {
                    self.broadcast(
                        Topic::State,
                        Event::Banks {
                            names: self.soundboard.banks().to_vec(),
                        },
                    );
                    self.broadcast_clips();
                    ok(Response::Ok)
                }
                Err(e) => Some(clip_error(rid, e)),
            },
            Request::ImportToBank { path, bank } => {
                match self.soundboard.import_to_bank(&path, None, &bank) {
                    Ok(id) => {
                        self.pending_imports.insert(id, (client, rid));
                        self.broadcast_clips();
                        None
                    }
                    Err(e) => Some(clip_error(rid, e)),
                }
            }
            Request::ImportClip { path, name } => match self.soundboard.import(&path, name) {
                Ok(id) => {
                    self.pending_imports.insert(id, (client, rid));
                    self.broadcast_clips();
                    None
                }
                Err(e) => Some(clip_error(rid, e)),
            },
            Request::UpdateClip { clip, patch } => match self.soundboard.update(&clip, patch) {
                Ok(info) => {
                    self.broadcast_clips();
                    ok(Response::Clip(info))
                }
                Err(e) => Some(clip_error(rid, e)),
            },
            Request::RemoveClip { clip } => {
                if let Err(e) = self.soundboard.remove(&mut self.engine, &clip) {
                    return Some(clip_error(rid, e));
                }
                self.broadcast_clips();
                ok(Response::Ok)
            }
            Request::Play {
                clip,
                gain_db,
                route,
            } => {
                let reply = self.request_play(rid, &clip, gain_db, route);
                if self
                    .clients
                    .get(&client)
                    .is_some_and(|c| c.protocol_minor < 2)
                    && matches!(reply.ok, Some(Response::Played { .. }))
                {
                    ok(Response::Ok)
                } else {
                    Some(reply)
                }
            }
            Request::Stop { clip } => match self.soundboard.stop(&mut self.engine, &clip) {
                Ok(()) => {
                    self.playbacks_stopped(Some(&clip));
                    ok(Response::Ok)
                }
                Err(e) => Some(clip_error(rid, e)),
            },
            Request::StopAll => match self.soundboard.stop_all(&mut self.engine) {
                Ok(()) => {
                    self.playbacks_stopped(None);
                    ok(Response::Ok)
                }
                Err(e) => Some(clip_error(rid, e)),
            },
            Request::ListPlaybacks => Some(self.request_list_playbacks(rid)),
            Request::Transport { playback, action } => {
                Some(self.request_transport(rid, playback, action))
            }
            Request::CancelImport { clip } => Some(self.request_cancel_import(rid, &clip)),
            Request::SetLevel { target, db } => {
                let db = if db.is_nan() {
                    0.0
                } else {
                    db.clamp(-200.0, 24.0)
                };
                let (gt, field) = match target {
                    Target::Mic => (GainTarget::MicIn, &mut self.config.mix.mic_db),
                    Target::ClipsToMic => {
                        (GainTarget::ClipsToMic, &mut self.config.mix.clips_to_mic_db)
                    }
                    Target::ClipsToMonitor => (
                        GainTarget::ClipsToMonitor,
                        &mut self.config.mix.clips_to_monitor_db,
                    ),
                    Target::MicToMonitor => (
                        GainTarget::MicToMonitor,
                        &mut self.config.mix.mic_to_monitor_db,
                    ),
                    Target::Master => (GainTarget::Master, &mut self.config.mix.master_db),
                    Target::Monitor => (GainTarget::MonitorMaster, &mut self.config.mix.monitor_db),
                };
                *field = if db <= -120.0 { f32::NEG_INFINITY } else { db };
                let _ = self.engine.send(Command::SetGain {
                    target: gt,
                    linear: db_to_lin(*field),
                    ramp_frames: ramp_frames(LEVEL_RAMP_MS),
                });
                if matches!(target, Target::MicToMonitor | Target::Monitor) {
                    self.mic_hold_changed();
                }
                self.save_config();
                self.state_dirty = true;
                ok(Response::Ok)
            }
            Request::SetMute { target, state } => {
                let m = &mut self.config.mix;
                let flag = match target {
                    MuteTarget::Mic => &mut m.mic_muted,
                    MuteTarget::Clips => &mut m.clips_muted,
                    MuteTarget::Monitor => &mut m.monitor_muted,
                };
                *flag = match state {
                    Switch::On => true,
                    Switch::Off => false,
                    Switch::Toggle => !*flag,
                };
                let muted = *flag;
                let targets: &[GainTarget] = match target {
                    MuteTarget::Mic => &[GainTarget::MicIn],
                    MuteTarget::Clips => &[GainTarget::ClipsToMic, GainTarget::ClipsToMonitor],
                    MuteTarget::Monitor => &[GainTarget::MonitorMaster],
                };
                for t in targets {
                    let _ = self.engine.send(Command::SetMute { target: *t, muted });
                }
                if matches!(target, MuteTarget::Monitor) {
                    self.mic_hold_changed();
                }
                self.save_config();
                self.state_dirty = true;
                ok(Response::Ok)
            }
            Request::ListDevices => ok(Response::Devices {
                devices: self.devices.iter().map(device).collect(),
            }),
            Request::SetMic { device } => {
                if let Some(e) = self.check_device(rid, &device, DeviceClass::Source) {
                    return Some(e);
                }
                self.config.audio.mic = device.clone();
                self.backend_request(BackendRequest::SetMic(selector(&device)));
                self.save_config();
                ok(Response::Ok)
            }
            Request::SetMonitor { device } => {
                if let Some(e) = self.check_device(rid, &device, DeviceClass::Sink) {
                    return Some(e);
                }
                self.config.audio.monitor = device.clone();
                self.backend_request(BackendRequest::SetMonitor(selector(&device)));
                self.save_config();
                ok(Response::Ok)
            }
            Request::Doctor => ok(Response::Doctor {
                report: self.doctor(),
            }),
            Request::Shutdown => {
                self.running = false;
                ok(Response::Ok)
            }
            Request::ListPlugins => ok(Response::Plugins(self.plugin_list())),
            Request::RescanPlugins => {
                self.start_scan();
                ok(Response::Ok)
            }
            Request::ListEffects => ok(Response::Effects {
                effects: self.fx.as_ref().map(|f| f.info()).unwrap_or_default(),
            }),
            Request::GetGraph
            | Request::CheckGraph { .. }
            | Request::ApplyGraph { .. }
            | Request::AddEffect { .. }
            | Request::AddEffectWithPreset { .. }
            | Request::RemoveEffect { .. }
            | Request::MoveEffect { .. }
            | Request::SetEffectEnabled { .. }
            | Request::SetEffectParam { .. }
            | Request::AddVoiceVocoder { .. }
            | Request::OpenPluginEditor { .. }
            | Request::InstrumentNote { .. } => Some(self.routing_request(rid, &req)),
            Request::SetLogLevel { filter } => match crate::set_log_level(&filter) {
                Ok(()) => ok(Response::Ok),
                Err(e) => Some(ServerEnvelope::err(rid, ErrorCode::BadRequest, e)),
            },
            Request::HoldMic { on } => {
                let changed = if on {
                    self.mic_holders.insert(client)
                } else {
                    self.mic_holders.remove(&client)
                };
                if changed {
                    self.mic_hold_changed();
                }
                ok(Response::Ok)
            }
        }
    }

    fn check_device(&self, rid: u64, name: &str, class: DeviceClass) -> Option<ServerEnvelope> {
        if matches!(name, "" | "default" | "none")
            || self
                .devices
                .iter()
                .any(|d| d.class == class && d.name == name)
        {
            return None;
        }
        Some(ServerEnvelope::err(
            rid,
            ErrorCode::DeviceNotFound,
            format!("no device named '{name}'"),
        ))
    }

    fn backend_request(&mut self, r: BackendRequest) {
        if let Some(b) = &self.backend {
            let _ = b.request(r);
        }
        self.state_dirty = true;
    }

    // ------------------------------------------------------------ effects

    fn start_scan(&mut self) {
        let Some(fx) = &self.fx else { return };
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.scan_revision = mico_config::plugins::revision(&self.opts.paths.plugins_dir);
        let exe = fx.exe().to_path_buf();
        let path = self.fx_plugin_path.clone();
        let cache = self.opts.paths.cache_dir.join("plugins.json");
        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("mico-plugin-scan".into())
            .spawn(move || {
                let r = Fx::scan(&exe, path.as_deref(), &cache);
                let _ = tx.send(Msg::PluginsScanned(r));
            })
            .expect("spawn scanner");
    }

    fn plugins_scanned(&mut self, r: Result<Catalog, String>) {
        self.scanning = false;
        match r {
            Ok(cat) => {
                tracing::info!(
                    plugins = cat.plugins.len(),
                    problems = cat.problems.len(),
                    "plugin scan finished"
                );
                if let Some(fx) = self.fx.as_mut() {
                    let root = &self.opts.paths.plugins_dir;
                    let changed = self.scan_revision != self.managed_revision;
                    let was_managed = changed && fx.uses_plugins_in(root);
                    fx.set_catalog(cat);
                    if changed && (was_managed || fx.uses_plugins_in(root)) {
                        fx.reload_host();
                    }
                }
                self.managed_revision = self.scan_revision;
            }
            Err(e) => tracing::warn!(error = %e, "plugin scan failed"),
        }
        self.broadcast(Topic::State, Event::PluginsScanned);
    }

    fn plugin_list(&self) -> PluginList {
        let picks = mico_fx::picks::bundled().picks.clone();
        let Some(fx) = &self.fx else {
            let mut l = PluginList {
                picks,
                ..PluginList::default()
            };
            if let Some(e) = &self.fx_error {
                l.unavailable.insert("all".into(), e.clone());
            }
            return l;
        };
        let cat = fx.catalog();
        PluginList {
            picks,
            plugins: cat
                .plugins
                .iter()
                .map(|p| PluginInfo {
                    params: Vec::new(),
                    meters: Vec::new(),
                    ..p.clone()
                })
                .collect(),
            problems: cat
                .problems
                .iter()
                .map(|p| PluginProblem {
                    path: p.path.clone(),
                    error: p.error.clone(),
                })
                .collect(),
            unavailable: cat.unavailable.clone(),
            scanning: self.scanning,
        }
    }

    /// Routing and effect requests (`routing.rs`), then the broadcasts they call for.
    fn routing_request(&mut self, rid: u64, req: &Request) -> ServerEnvelope {
        let previous_applications =
            matches!(req, Request::ApplyGraph { .. }).then(|| self.routing.application_sources());
        let Some((reply, changed)) = crate::routing::request(
            &mut self.routing,
            rid,
            req,
            &mut self.engine,
            self.fx.as_mut(),
            self.fx_error.as_deref(),
            &self.applications,
        ) else {
            return ServerEnvelope::err(rid, ErrorCode::BadRequest, "not a routing request");
        };
        self.fx_tick();
        if changed {
            self.mic_hold_changed();
            if let Some(previous) = previous_applications {
                let applications = self.routing.application_sources();
                if applications != previous {
                    self.backend_request(BackendRequest::SetApplications(applications));
                }
            }
            let graph = self
                .routing
                .info(&self.engine, self.fx.as_ref(), &self.applications);
            self.broadcast(Topic::State, Event::Graph(graph));
            self.state_dirty = true;
        }
        reply
    }

    /// Effect housekeeping: supervisor, lanes in the engine, broadcasts, saving.
    fn fx_tick(&mut self) {
        if let Some(fx) = self.fx.as_mut() {
            fx.poll();
            let editor_errors = fx.take_editor_errors();
            let changed = fx.take_changed();
            if changed || self.routing.sync_pending() {
                self.routing.sync(&mut self.engine, Some(fx));
            }
            if changed {
                let effects = fx.info();
                let graph = self
                    .routing
                    .info(&self.engine, Some(fx), &self.applications);
                self.broadcast(Topic::State, Event::Effects { effects });
                self.broadcast(Topic::State, Event::Graph(graph));
                self.state_dirty = true;
            }
            for (plugin, error) in editor_errors {
                self.broadcast(Topic::State, Event::PluginEditorFailed { plugin, error });
            }
        }
        self.routing.tick(false);
    }

    fn mic_open_policy(&self) -> MicOpen {
        use mico_graph::{Endpoint, HEADPHONES, LinkLevel, MIC};

        let mix = &self.config.mix;
        let monitor_needs_mic = self.monitor.is_some()
            && !mix.monitor_muted
            && mix.monitor_db.is_finite()
            && self.routing.graph().reaches_through(
                &Endpoint::new(MIC, "out"),
                HEADPHONES,
                |link| {
                    link.gain_db.is_finite()
                        && (link.level != Some(LinkLevel::MicToMonitor)
                            || mix.mic_to_monitor_db.is_finite())
                },
            );
        if !self.mic_holders.is_empty() || monitor_needs_mic {
            MicOpen::Always
        } else {
            mic_open(&self.config.audio.mic_open)
        }
    }

    fn mic_hold_changed(&mut self) {
        self.backend_request(BackendRequest::SetMicOpen(self.mic_open_policy()));
        self.state_dirty = true;
    }

    // ------------------------------------------------------------ reporting

    fn warnings(&self) -> Vec<String> {
        let mut w = self.warnings_extra.clone();
        if self.backend.is_none() {
            w.push("Not connected to the sound server; retrying.".into());
        }
        if self.mic.is_none() && self.config.audio.mic != "none" {
            w.push(match self.config.audio.mic.as_str() {
                "default" => "No microphone found.".to_string(),
                name => format!("Microphone '{name}' is not connected."),
            });
        }
        let failed = self.soundboard.counts().failed;
        if failed > 0 {
            w.push(format!("{failed} clip(s) could not be loaded."));
        }
        w
    }

    fn status(&self) -> Status {
        let m = &self.config.mix;
        Status {
            daemon_version: env!("CARGO_PKG_VERSION").into(),
            backend: self.opts.backend.to_string(),
            server: self.server.clone(),
            virtual_mic: self.config.audio.virtual_mic_name.clone(),
            virtual_mic_node: BackendConfig::default().node_name,
            mic: self.mic.as_ref().map(device),
            monitor: self.monitor.as_ref().map(device),
            mic_muted: m.mic_muted,
            clips_muted: m.clips_muted,
            monitor_muted: m.monitor_muted,
            levels: vec![
                Level {
                    target: Target::Mic,
                    db: m.mic_db,
                },
                Level {
                    target: Target::ClipsToMic,
                    db: m.clips_to_mic_db,
                },
                Level {
                    target: Target::ClipsToMonitor,
                    db: m.clips_to_monitor_db,
                },
                Level {
                    target: Target::MicToMonitor,
                    db: m.mic_to_monitor_db,
                },
                Level {
                    target: Target::Master,
                    db: m.master_db,
                },
                Level {
                    target: Target::Monitor,
                    db: m.monitor_db,
                },
            ],
            consumers: self.consumers,
            latency_ms: (self.engine.latency_frames() + self.config.audio.latency_frames) as f32
                * 1000.0
                / ENGINE_RATE as f32,
            playing: self.soundboard.playing_ids(),
            warnings: self.warnings(),
            mic_held: !self.mic_holders.is_empty(),
        }
    }

    /// Things worth knowing that are not problems (shown by `mico doctor` only).
    fn notes(&self) -> Vec<String> {
        let mut n = Vec::new();
        if let Some(m) = &self.monitor
            && m.is_bluetooth()
        {
            n.push(format!(
                "Monitor output '{}' is Bluetooth: you hear clips later than the call does. Wired headphones avoid this.",
                m.description
            ));
        }
        n
    }

    /// A checklist for `mico doctor` and the window: `{level: ok|warn|fail, what, detail}`.
    fn checks(&self) -> Vec<serde_json::Value> {
        let mut v = Vec::new();
        let mut add = |level: &str, what: &str, detail: String| {
            v.push(serde_json::json!({ "level": level, "what": what, "detail": detail }));
        };
        let running = self.backend.as_ref().is_some_and(|b| !b.is_finished());
        if running {
            add("ok", "Sound server", format!("connected ({})", self.server));
            add(
                "ok",
                "Virtual microphone",
                format!(
                    "'{}' exists; {} app(s) using it",
                    self.config.audio.virtual_mic_name, self.consumers
                ),
            );
        } else {
            add(
                "fail",
                "Sound server",
                "not connected; Mico keeps retrying. Is PipeWire running? (systemctl --user status pipewire)".into(),
            );
        }
        match (&self.mic, self.config.audio.mic.as_str()) {
            (_, "none") => add("ok", "Microphone", "none chosen (clips only)".into()),
            (Some(m), _) => add("ok", "Microphone", m.description.clone()),
            (None, "default") => add("warn", "Microphone", "no microphone found".into()),
            (None, name) => add("warn", "Microphone", format!("'{name}' is not connected")),
        }
        match &self.monitor {
            Some(m) if m.is_bluetooth() => add(
                "warn",
                "Headphones",
                format!(
                    "{} is Bluetooth: you hear clips ~200 ms late",
                    m.description
                ),
            ),
            Some(m) => add("ok", "Headphones", m.description.clone()),
            None if self.config.audio.monitor == "none" => {
                add("ok", "Headphones", "off (you do not hear clips)".into())
            }
            None => add("warn", "Headphones", "output device not found".into()),
        }
        if !self.config_writable {
            add(
                "fail",
                "Settings",
                format!(
                    "{} could not be read; changes are not saved",
                    self.opts.paths.config_file.display()
                ),
            );
        }
        let clips = self.soundboard.counts();
        if clips.failed > 0 {
            add(
                "warn",
                "Clips",
                format!("{} clip(s) could not be loaded", clips.failed),
            );
        } else {
            add("ok", "Clips", format!("{} loaded", clips.tracked));
        }
        if self.engine.leaked() > 0 {
            add(
                "warn",
                "Audio engine",
                format!(
                    "{} value(s) leaked by the real-time thread",
                    self.engine.leaked()
                ),
            );
        }
        match &self.fx {
            None => add(
                "warn",
                "Effects",
                self.fx_error
                    .clone()
                    .unwrap_or_else(|| "unavailable".into()),
            ),
            Some(fx) => {
                let cat = fx.catalog();
                let usable = cat
                    .plugins
                    .iter()
                    .filter(|p| p.unsupported.is_none())
                    .count();
                add(
                    "ok",
                    "Plugins",
                    if self.scanning {
                        "scanning…".to_string()
                    } else {
                        format!("{usable} usable ({} found)", cat.plugins.len())
                    },
                );
                for (f, why) in &cat.unavailable {
                    add("warn", "Plugins", format!("{}: {why}", f.to_uppercase()));
                }
                for e in fx.info() {
                    match &e.status {
                        mico_ipc::EffectStatus::Failed { reason } => {
                            add("warn", "Effect", format!("{}: {reason}", e.name))
                        }
                        mico_ipc::EffectStatus::Missing => add(
                            "warn",
                            "Effect",
                            format!("{}: plugin not installed", e.name),
                        ),
                        _ => {}
                    }
                }
                if fx.host_pid().is_some() {
                    match fx.realtime() {
                        Some(false) => add(
                            "warn",
                            "Effects priority",
                            "no real-time priority: effects may crackle when the computer is busy (allow rtprio for your user, e.g. via the 'pipewire' or 'audio' group)".into(),
                        ),
                        Some(true) => add("ok", "Effects priority", "real-time".into()),
                        None => {}
                    }
                    let under = fx.underruns();
                    let lat = fx.cushion();
                    add(
                        if under > 0 { "warn" } else { "ok" },
                        "Effects timing",
                        format!(
                            "{:.1} ms added; {under} late block(s) since start",
                            lat as f32 * 1000.0 / ENGINE_RATE as f32
                        ),
                    );
                }
            }
        }
        v
    }

    fn fx_doctor(&self) -> serde_json::Value {
        let Some(fx) = &self.fx else {
            return serde_json::json!({ "available": false, "reason": self.fx_error });
        };
        let cat = fx.catalog();
        serde_json::json!({
            "available": true,
            "host": fx.exe(),
            "host_pid": fx.host_pid(),
            "realtime": fx.realtime(),
            "plugins_found": cat.plugins.len(),
            "plugins_unsupported": cat.plugins.iter().filter(|p| p.unsupported.is_some()).count(),
            "scan_problems": cat.problems.len(),
            "unavailable_formats": cat.unavailable,
            "bridge_active": (0..mico_bridge::shm::MAX_LANES)
                .any(|k| fx.stats(k).active.load(std::sync::atomic::Ordering::Relaxed)),
            "bridge_latency_samples": fx.cushion(),
            "underruns": fx.underruns(),
            "routing_revision": self.routing.graph().revision,
            "effects": fx.info(),
        })
    }

    fn doctor(&self) -> serde_json::Value {
        let probe = mico_backend::detect::probe_system(None);
        let clips = self.soundboard.counts();
        serde_json::json!({
            "daemon_version": env!("CARGO_PKG_VERSION"),
            "backend": self.opts.backend.to_string(),
            "backend_reason": self.opts.backend_reason,
            "backend_running": self.backend.as_ref().is_some_and(|b| !b.is_finished()),
            "server": self.server,
            "probe": {
                "pulse_server": probe.pulse_server,
                "pipewire_socket": probe.pipewire_socket,
                "libpipewire": probe.libpipewire.map(|(a, b, c)| format!("{a}.{b}.{c}")),
                "libpulse": probe.libpulse,
            },
            "virtual_mic": self.config.audio.virtual_mic_name,
            "mic": self.mic.as_ref().map(device),
            "monitor": self.monitor.as_ref().map(device),
            "consumers": self.consumers,
            "devices": self.devices.iter().map(device).collect::<Vec<_>>(),
            "clips": { "total": clips.total, "loaded": clips.loaded },
            "paths": {
                "config": self.opts.paths.config_file,
                "library": self.opts.paths.library_file,
                "clips": self.opts.paths.clips_dir,
                "socket": self.opts.paths.socket(),
            },
            "config_writable": self.config_writable,
            "leaked_rt_values": self.engine.leaked(),
            "warnings": self.warnings(),
            "notes": self.notes(),
            "effects": self.fx_doctor(),
            "checks": self.checks(),
            "log_file": crate::log_path(),
            "uptime_secs": self.started.elapsed().as_secs(),
        })
    }
}

/// A soundboard error as a protocol reply.
fn clip_error(rid: u64, e: mico_soundboard::Error) -> ServerEnvelope {
    use mico_soundboard::Error as E;
    let code = match &e {
        E::NotFound(_) | E::NotPlayable(_) => ErrorCode::ClipNotFound,
        E::BadRequest(_) | E::NotPreparing(_) => ErrorCode::BadRequest,
        E::ImportFailed(_) => ErrorCode::ImportFailed,
        E::Busy => ErrorCode::Busy,
        E::Internal(_) => ErrorCode::Internal,
    };
    ServerEnvelope::err(rid, code, e.to_string())
}
