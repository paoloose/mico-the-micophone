//! The controller: single owner of all daemon state.

#[path = "playback.rs"]
mod playback;
#[path = "player.rs"]
mod player;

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
use mico_core::engine::{
    Command, EngineConfig, EngineController, Event as EngineEvent, new_engine,
};
use mico_fx::{EffectSpec, Fx};
use mico_ipc::{
    Device, ErrorCode, Event, Level, MeterPair, Meters, MuteTarget, PROTO, PluginInfo, PluginList,
    PluginProblem, Request, Response, ServerEnvelope, Status, Target, Topic,
};
use mico_soundboard::Soundboard;

use crate::routing::Routing;
use crate::server::ClientId;
use crate::{Backend, DaemonOptions, StartBackend};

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
    virtual_mic_available: Option<bool>,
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
    players: player::Players,
}

/// Exposes Cargo's development libraries as CLAP bundles for the scanner.
fn dev_plugin_dir(cache_dir: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?;
    let dir = cache_dir.join("dev-plugins");
    let mut found = false;
    #[cfg(unix)]
    let libs = [
        (
            "libmico_input_sensitivity.so",
            "mico-input-sensitivity.clap",
        ),
        ("libmico_delay.so", "mico-delay.clap"),
    ];
    #[cfg(windows)]
    let libs = [
        ("mico_input_sensitivity.dll", "mico-input-sensitivity.clap"),
        ("mico_delay.dll", "mico-delay.clap"),
    ];
    for (lib, name) in libs {
        let lib = bin.join(lib);
        let link = dir.join(name);
        let _ = std::fs::remove_file(&link);
        if lib.is_file() && std::fs::create_dir_all(&dir).is_ok() {
            #[cfg(unix)]
            {
                found |= std::os::unix::fs::symlink(lib, link).is_ok();
            }
            // links need extra rights on Windows: a copy does
            #[cfg(windows)]
            {
                found |= std::fs::copy(lib, link).is_ok();
            }
        }
    }
    found.then_some(dir)
}

fn setup_fx(
    paths: &mico_config::Paths,
    specs: Vec<EffectSpec>,
    transport: &mico_config::TransportConfig,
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
            let t = if transport.valid() {
                transport.clone()
            } else {
                mico_config::TransportConfig::default()
            };
            fx.set_transport(t.tempo_bpm, t.beats_per_bar, t.beat_unit);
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

        // the patch, migrated from what older profiles kept in the config and library
        let legacy = mico_config::routing::LegacyProfile {
            effects: &config.effects.mic,
            levels: config.mix.as_ref().map(Into::into).unwrap_or_default(),
            routes: soundboard.legacy_routes(),
        };
        let (routing, took_over, routing_warning) =
            Routing::load(opts.paths.routing_file.clone(), &legacy, config_writable);
        warnings.extend(routing_warning);
        if took_over && (!config.effects.mic.is_empty() || config.mix.is_some()) {
            config.effects.mic.clear();
            config.mix = None;
            if let Err(e) = mico_config::save_config(&opts.paths.config_file, &config) {
                warnings.push(e.to_string());
            }
        }
        let (fx, fx_error, fx_plugin_path) = setup_fx(
            &opts.paths,
            crate::routing::specs(routing.graph()),
            &config.transport,
        );
        let managed_revision = mico_config::plugins::revision(&opts.paths.plugins_dir);
        let (engine, rt) = new_engine(Self::engine_config(&config));
        let virtual_mic_available =
            (opts.backend == mico_backend::BackendKind::Wasapi).then_some(false);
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
            virtual_mic_available,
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
            players: player::Players::default(),
        };
        c.start_scan();
        c.routing.engine_started(&mut c.engine, c.fx.as_mut());
        c.soundboard.set_boards(c.routing.boards());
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
            exclusive_applications: self.routing.exclusive_applications(),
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
        self.player_tick();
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
                    modulators: self.routing.modulator_meters(),
                    views: self.meter_views(),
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
            if let Some(available) = &mut self.virtual_mic_available {
                *available = false;
                self.consumers = 0;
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
            BackendEvent::VirtualMicAvailable(available) => {
                self.virtual_mic_available = Some(available);
                if !available {
                    self.consumers = 0;
                }
            }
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
                if let Some(available) = &mut self.virtual_mic_available {
                    *available = false;
                    self.consumers = 0;
                }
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
                        self.send_to(client, ServerEnvelope::event(self.players_event()));
                    }
                    return None;
                }
                if let Some(v) = voices {
                    self.send_to(client, ServerEnvelope::ok(rid, Response::Ok));
                    self.send_to(client, v);
                    self.send_to(client, ServerEnvelope::event(self.players_event()));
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
            Request::ImportToBank { path, bank, board } => {
                match self
                    .soundboard
                    .import_to_bank(&path, None, &bank, board.as_deref())
                {
                    Ok(id) => {
                        self.pending_imports.insert(id, (client, rid));
                        self.broadcast_clips();
                        None
                    }
                    Err(e) => Some(clip_error(rid, e)),
                }
            }
            Request::ImportClip { path, name, board } => {
                match self
                    .soundboard
                    .import_to_bank(&path, name, "", board.as_deref())
                {
                    Ok(id) => {
                        self.pending_imports.insert(id, (client, rid));
                        self.broadcast_clips();
                        None
                    }
                    Err(e) => Some(clip_error(rid, e)),
                }
            }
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
                board,
            } => Some(self.request_play(rid, &clip, gain_db, board.as_deref())),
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
            Request::Waveform { clip } => match self.soundboard.waveform(&clip) {
                Some(peaks) => ok(Response::Waveform {
                    clip,
                    peaks: peaks.to_vec(),
                }),
                None => Some(ServerEnvelope::err(
                    rid,
                    ErrorCode::ClipNotFound,
                    format!("no waveform for '{clip}' (not loaded)"),
                )),
            },
            Request::Transport { playback, action } => {
                Some(self.request_transport(rid, playback, action))
            }
            Request::Player { player, action } => Some(self.request_player(rid, &player, action)),
            Request::CancelImport { clip } => Some(self.request_cancel_import(rid, &clip)),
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
            | Request::SetNode { .. }
            | Request::SetLevel { .. }
            | Request::SetMute { .. }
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
            | Request::InstrumentNote { .. }
            | Request::KeyboardNote { .. } => Some(self.routing_request(rid, &req)),
            Request::GetSettings => ok(Response::Settings(self.settings())),
            Request::SetSettings { patch } => {
                use mico_ipc::settings::{MIC_CHANNEL_MODES, MIC_OPEN};
                let bad = |what: &str, v: &str, allowed: &[&str]| {
                    Some(ServerEnvelope::err(
                        rid,
                        ErrorCode::BadRequest,
                        format!("{what} must be one of {}, not '{v}'", allowed.join(", ")),
                    ))
                };
                if let Some(v) = &patch.mic_open
                    && !MIC_OPEN.contains(&v.as_str())
                {
                    return bad("mic_open", v, &MIC_OPEN);
                }
                if let Some(v) = &patch.mic_channel_mode
                    && !MIC_CHANNEL_MODES.contains(&v.as_str())
                {
                    return bad("mic_channel_mode", v, &MIC_CHANNEL_MODES);
                }
                let mut transport = self.config.transport.clone();
                transport.tempo_bpm = patch.tempo_bpm.unwrap_or(transport.tempo_bpm);
                transport.beats_per_bar = patch.beats_per_bar.unwrap_or(transport.beats_per_bar);
                transport.beat_unit = patch.beat_unit.unwrap_or(transport.beat_unit);
                if !transport.valid() {
                    return Some(ServerEnvelope::err(
                        rid,
                        ErrorCode::BadRequest,
                        "tempo must be 20–300 BPM, 1–16 beats per bar, and a beat of 2, 4, 8 or 16",
                    ));
                }
                if transport != self.config.transport {
                    if let Some(fx) = &mut self.fx {
                        fx.set_transport(
                            transport.tempo_bpm,
                            transport.beats_per_bar,
                            transport.beat_unit,
                        );
                    }
                    self.config.transport = transport;
                }
                if let Some(v) = patch.mic_open {
                    self.config.audio.mic_open = v;
                    self.backend_request(BackendRequest::SetMicOpen(self.mic_open_policy()));
                }
                if let Some(v) = patch.mic_channel_mode {
                    self.backend_request(BackendRequest::SetMicChannelMode(channel_mode(&v)));
                    self.config.audio.mic_channel_mode = v;
                }
                self.save_config();
                ok(Response::Settings(self.settings()))
            }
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

    fn settings(&self) -> mico_ipc::Settings {
        mico_ipc::Settings {
            mic_open: self.config.audio.mic_open.clone(),
            mic_channel_mode: self.config.audio.mic_channel_mode.clone(),
            log_level: crate::log_level(),
            config_file: self.opts.paths.config_file.display().to_string(),
            log_file: crate::log_path().map(|p| p.display().to_string()),
            tempo_bpm: self.config.transport.tempo_bpm,
            beats_per_bar: self.config.transport.beats_per_bar,
            beat_unit: self.config.transport.beat_unit,
        }
    }

    fn plugin_list(&self) -> PluginList {
        let picks = mico_fx::picks::current().plugins.clone();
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
            folders: cat.folders.clone(),
        }
    }

    /// Routing and effect requests (`routing.rs`), then the broadcasts they call for.
    fn routing_request(&mut self, rid: u64, req: &Request) -> ServerEnvelope {
        let previous_applications = matches!(req, Request::ApplyGraph { .. }).then(|| {
            (
                self.routing.application_sources(),
                self.routing.exclusive_applications(),
            )
        });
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
        self.soundboard.set_boards(self.routing.boards());
        if changed {
            self.mic_hold_changed();
            if let Some(previous) = previous_applications {
                let applications = (
                    self.routing.application_sources(),
                    self.routing.exclusive_applications(),
                );
                if applications != previous {
                    let (apps, exclusive) = applications;
                    self.backend_request(BackendRequest::SetApplications(apps, exclusive));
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
            self.routing.modulate(&self.engine, fx);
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
        use mico_graph::{Endpoint, HEADPHONES, MIC};

        // you hear yourself: the mic reaches an Output that plays
        let monitor_needs_mic = self.monitor.is_some()
            && self
                .routing
                .graph()
                .audible(&Endpoint::new(MIC, "out"), HEADPHONES);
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
        if self.virtual_mic_available == Some(false) {
            w.push(format!(
                "{}. Check Windows Sound settings and usbip-win2.",
                self.virtual_mic_unavailable()
            ));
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
        let r = &self.routing;
        Status {
            daemon_version: env!("CARGO_PKG_VERSION").into(),
            backend: self.opts.backend.to_string(),
            server: self.server.clone(),
            virtual_mic: self.config.audio.virtual_mic_name.clone(),
            virtual_mic_node: BackendConfig::default().node_name,
            virtual_mic_available: self.virtual_mic_available,
            mic: self.mic.as_ref().map(device),
            monitor: self.monitor.as_ref().map(device),
            mic_muted: r.muted(MuteTarget::Mic),
            clips_muted: r.muted(MuteTarget::Clips),
            monitor_muted: r.muted(MuteTarget::Monitor),
            levels: Target::ALL
                .into_iter()
                .map(|target| Level {
                    target,
                    db: r.level(target),
                })
                .collect(),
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
            if self.virtual_mic_available == Some(false) {
                add("fail", "Virtual microphone", self.virtual_mic_unavailable());
            } else {
                add(
                    "ok",
                    "Virtual microphone",
                    format!(
                        "'{}' exists; {} app(s) using it",
                        self.config.audio.virtual_mic_name, self.consumers
                    ),
                );
            }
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

    fn virtual_mic_unavailable(&self) -> String {
        format!(
            "Windows has no active '{}' endpoint",
            self.config.audio.virtual_mic_name
        )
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

/// Points of a scope or vectorscope, and bands of a spectrum.
const VIEW_POINTS: usize = 256;
const SPECTRUM_BANDS: usize = 48;
/// The quietest level a view reports (dBFS): JSON has no -inf.
const VIEW_FLOOR_DB: f32 = -120.0;

impl Controller {
    /// What each Meter in a view other than levels shows now, from its latest samples.
    fn meter_views(&self) -> std::collections::BTreeMap<String, mico_ipc::MeterViewData> {
        use mico_core::dsp::scope;
        use mico_graph::{MeterView, NodeKind};
        use mico_ipc::MeterViewData;
        let floor = |db: f32| {
            if db.is_finite() {
                db.max(VIEW_FLOOR_DB)
            } else {
                VIEW_FLOOR_DB
            }
        };
        let mut out = std::collections::BTreeMap::new();
        let (mut left, mut right) = (vec![0.0; 2048], vec![0.0; 2048]);
        for (id, window) in self.engine.scopes() {
            let view = match self.routing.graph().node(id).map(|n| &n.kind) {
                Some(NodeKind::Meter { view }) if *view != MeterView::Levels => *view,
                _ => continue,
            };
            window.latest(&mut left, &mut right);
            let data = match view {
                MeterView::Scope => MeterViewData::Scope {
                    wave: scope::wave(&left, &right, VIEW_POINTS)
                        .into_iter()
                        .map(|x| (x.clamp(-1.0, 1.0) * 1000.0).round() / 1000.0)
                        .collect(),
                },
                MeterView::Spectrum => MeterViewData::Spectrum {
                    bands: scope::spectrum(&left, &right, ENGINE_RATE as f32, SPECTRUM_BANDS)
                        .into_iter()
                        .map(|db| (floor(db) * 10.0).round() / 10.0)
                        .collect(),
                },
                MeterView::Stereo => {
                    let s = scope::stereo(&left, &right, VIEW_POINTS);
                    MeterViewData::Stereo {
                        points: s
                            .points
                            .into_iter()
                            .map(|p| p.map(|v| (v.clamp(-1.5, 1.5) * 1000.0).round() / 1000.0))
                            .collect(),
                        correlation: s.correlation,
                        rms_db: s.rms_db.map(floor),
                    }
                }
                MeterView::Levels => continue,
            };
            out.insert(id.to_owned(), data);
        }
        out
    }
}
