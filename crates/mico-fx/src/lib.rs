//! Daemon side of Mico's effects.
//!
//! - [`bridge::BridgeLane`] runs one plugin lane of the routing graph: the engine's graph
//!   runtime calls it, and it exchanges audio with the effects host through shared memory,
//!   never waiting for it.
//! - [`Fx`] (the supervisor) owns the plugin nodes, starts `mico-fx-host`, sends it the
//!   instances and the lanes they play in, restarts it when it crashes or hangs, and turns off
//!   a plugin that keeps crashing.

pub mod bridge;
pub mod hints;
pub mod picks;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use mico_bridge::shm::MAX_LANES;
use mico_bridge::{
    API_VERSION, Catalog, Control, ENV_BRIDGE, EventFd, FromHost, Region, ToHost, decode, encode,
};
use mico_core::fx::Processor;
use mico_ipc::{EffectInfo, EffectMeters, EffectStatus, PluginInfo};

pub use bridge::{BridgeLane, BridgeStats, MAX_LANE_LATENCY};

const CRASH_WINDOW: Duration = Duration::from_secs(60);
const CRASH_LIMIT: usize = 3;
const HANG_AFTER: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(8);

/// A plugin node of the routing graph, as the supervisor runs it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EffectSpec {
    pub id: String,
    pub plugin: String,
    pub enabled: bool,
    pub params: BTreeMap<String, f32>,
}

struct Effect {
    spec: EffectSpec,
    info: Option<PluginInfo>,
    /// Latency the plugin reported when it loaded (frames).
    latency: u32,
    values: Vec<f32>,
    slot: Option<usize>,
    status: EffectStatus,
    loading: bool,
    /// Control values already sent with the in-flight Add request.
    sent_params: BTreeMap<String, f32>,
    crashes: Vec<Instant>,
    /// Notes held on this instrument (velocity > 0 sent, no release yet), and since when its
    /// output has been silent while holding them.
    held: std::collections::BTreeSet<u8>,
    quiet_since: Option<Instant>,
}

/// A held note whose instrument has been silent this long is released: it has ended.
const NOTE_ENDED_AFTER: Duration = Duration::from_secs(2);
/// Instrument output below this (dBFS) counts as silent.
const NOTE_SILENT_DB: f32 = -70.0;

impl Effect {
    fn failed(&self) -> bool {
        matches!(
            self.status,
            EffectStatus::Failed { .. } | EffectStatus::Missing
        )
    }
}

/// A host process just started, and the daemon's side of its control channel.
struct Started {
    child: Child,
    control: Control,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

/// A job holding `child` that ends it when the job's last handle closes (when the daemon
/// ends, however it ends).
#[cfg(windows)]
fn kill_on_close_job(child: &Child) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    // SAFETY: a fresh unnamed job; the limit structure is plain data, zeroed then set; the
    // process handle is the child's own. Every result is checked.
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return None;
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) != 0
            && AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) != 0;
        ok.then_some(job)
    }
}

struct Host {
    child: Child,
    writer: Control,
    /// Windows: the job the host runs in; closing it (the daemon ending) ends the host.
    #[cfg(windows)]
    _job: Option<std::os::windows::io::OwnedHandle>,
    rx: mpsc::Receiver<Option<FromHost>>,
    started: Instant,
    last_beat: u64,
    stalled_since: Option<Instant>,
}

/// The effects supervisor. Not thread-safe: owned by the daemon's controller, which calls
/// [`Fx::poll`] regularly.
pub struct Fx {
    exe: PathBuf,
    plugin_path: Option<std::ffi::OsString>,
    region: Arc<Region>,
    wake: Arc<EventFd>,
    stats: [Arc<BridgeStats>; MAX_LANES],
    catalog: Catalog,
    effects: Vec<Effect>,
    /// The plugin list of every lane (by node id), as the host should run it.
    lanes: Vec<Vec<String>>,
    host: Option<Host>,
    restart_at: Option<Instant>,
    backoff: Duration,
    realtime: Option<bool>,
    changed: bool,
    log_file: Option<PathBuf>,
    plugin_state_dir: Option<PathBuf>,
    /// Tempo (BPM), beats per bar and beat unit, sent to every host.
    transport: (f64, u8, u8),
    editor_errors: Vec<(String, String)>,
}

impl std::fmt::Debug for Fx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fx")
            .field("effects", &self.effects.len())
            .field("host", &self.host.as_ref().map(|h| h.child.id()))
            .finish_non_exhaustive()
    }
}

/// A fresh node id for a plugin.
pub fn new_id() -> String {
    ulid::Ulid::generate().to_string()
}

impl Fx {
    /// `exe` is the `mico-fx-host` binary; `plugin_path` is passed to it as
    /// `MICO_PLUGIN_PATH`.
    pub fn new(exe: PathBuf, plugin_path: Option<std::ffi::OsString>) -> std::io::Result<Fx> {
        Ok(Fx {
            exe,
            plugin_path,
            region: Arc::new(Region::create(mico_core::ENGINE_RATE)?),
            wake: Arc::new(EventFd::new()?),
            stats: std::array::from_fn(|_| Arc::new(BridgeStats::default())),
            catalog: Catalog::default(),
            effects: Vec::new(),
            lanes: vec![Vec::new(); MAX_LANES],
            host: None,
            restart_at: None,
            backoff: Duration::from_millis(250),
            realtime: None,
            changed: true,
            log_file: None,
            plugin_state_dir: None,
            transport: (120.0, 4, 4),
            editor_errors: Vec::new(),
        })
    }

    /// Sends the host's (and its plugins') stderr to this file instead of the daemon's stderr.
    pub fn set_log_file(&mut self, p: PathBuf) {
        self.log_file = Some(p);
    }

    /// The musical clock tempo-synced plugins follow.
    pub fn set_transport(&mut self, bpm: f64, beats_per_bar: u8, beat_unit: u8) {
        self.transport = (bpm, beats_per_bar, beat_unit);
        if self.host.is_some() {
            self.send_transport();
        }
    }

    fn send_transport(&mut self) {
        let (bpm, beats_per_bar, beat_unit) = self.transport;
        self.send(ToHost::Transport {
            bpm,
            beats_per_bar,
            beat_unit,
        });
    }

    pub fn set_plugin_state_dir(&mut self, path: PathBuf) {
        self.plugin_state_dir = Some(path);
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// Runs the plugin scan (blocking; seconds on first run, then cached). Call it off the
    /// controller thread and hand the result to [`Fx::set_catalog`].
    pub fn scan(
        exe: &Path,
        plugin_path: Option<&std::ffi::OsStr>,
        cache: &Path,
    ) -> Result<Catalog, String> {
        let mut cmd = Command::new(exe);
        cmd.arg("--scan")
            .arg("--cache")
            .arg(cache)
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        if let Some(p) = plugin_path {
            cmd.env("MICO_PLUGIN_PATH", p);
        }
        let out = cmd
            .output()
            .map_err(|e| format!("could not run {}: {e}", exe.display()))?;
        if !out.status.success() {
            return Err(format!("plugin scan failed ({})", out.status));
        }
        let mut cat: Catalog =
            serde_json::from_slice(&out.stdout).map_err(|e| format!("bad scan output: {e}"))?;
        for p in &mut cat.plugins {
            hints::apply(p);
        }
        Ok(cat)
    }

    pub fn set_catalog(&mut self, cat: Catalog) {
        self.catalog = cat;
        for e in &mut self.effects {
            if self.catalog.find(&e.spec.plugin).is_none() {
                e.status = EffectStatus::Missing;
            } else if e.status == EffectStatus::Missing {
                e.status = EffectStatus::Starting;
            }
        }
        self.changed = true;
        self.resync();
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn uses_plugins_in(&self, root: &Path) -> bool {
        self.effects.iter().any(|effect| {
            self.catalog
                .find(&effect.spec.plugin)
                .is_some_and(|plugin| Path::new(&plugin.path).starts_with(root))
        })
    }

    pub fn reload_host(&mut self) {
        self.stop_host();
        self.restart_at = None;
        self.resync();
    }

    /// Recreates the host and audio memory when a lane might expose old private audio.
    /// The engine switches to processors backed by this region together with its new graph.
    pub fn renew_audio(&mut self) -> std::io::Result<()> {
        let region = Region::create(mico_core::ENGINE_RATE)?;
        let wake = EventFd::new()?;
        self.stop_host();
        self.region = Arc::new(region);
        self.wake = Arc::new(wake);
        self.stats = std::array::from_fn(|_| Arc::new(BridgeStats::default()));
        self.restart_at = None;
        Ok(())
    }

    fn new_effect(spec: EffectSpec) -> Effect {
        Effect {
            spec,
            info: None,
            latency: 0,
            values: Vec::new(),
            slot: None,
            status: EffectStatus::Starting,
            loading: false,
            sent_params: BTreeMap::new(),
            crashes: Vec::new(),
            held: Default::default(),
            quiet_since: None,
        }
    }

    /// Replaces the plugin nodes (start-up, from the graph).
    pub fn load(&mut self, specs: Vec<EffectSpec>) {
        self.stop_host();
        self.effects = specs.into_iter().map(Self::new_effect).collect();
        self.lanes = vec![Vec::new(); MAX_LANES];
        self.changed = true;
        self.resync();
    }

    /// Makes the plugin nodes match `specs` (in graph order): loads new ones, unloads
    /// removed ones and applies changed on/off states and controls. Instances that stay keep
    /// their state. Call [`Fx::set_lanes`] afterwards.
    pub fn set_effects(&mut self, specs: Vec<EffectSpec>) {
        let mut old = std::mem::take(&mut self.effects);
        let mut msgs = Vec::new();
        let mut to_load = Vec::new();
        for spec in specs {
            let kept = old
                .iter()
                .position(|e| e.spec.id == spec.id && e.spec.plugin == spec.plugin)
                .map(|i| old.remove(i));
            let e = match kept {
                Some(mut e) => {
                    if e.spec.enabled != spec.enabled {
                        if spec.enabled && matches!(e.status, EffectStatus::Failed { .. }) {
                            // give it another chance
                            e.crashes.clear();
                            e.status = EffectStatus::Starting;
                            to_load.push(self.effects.len());
                        } else {
                            msgs.push(ToHost::Enable {
                                id: spec.id.clone(),
                                on: spec.enabled,
                            });
                        }
                    }
                    for (k, v) in &spec.params {
                        if e.spec.params.get(k) == Some(v) {
                            continue;
                        }
                        if let Some(i) = e
                            .info
                            .as_ref()
                            .and_then(|info| info.params.iter().position(|p| &p.key == k))
                            && let Some(x) = e.values.get_mut(i)
                        {
                            *x = *v;
                        }
                        msgs.push(ToHost::Set {
                            id: spec.id.clone(),
                            key: k.clone(),
                            value: *v,
                        });
                    }
                    e.spec = spec;
                    e
                }
                None => {
                    if let Some(i) = old.iter().position(|e| e.spec.id == spec.id) {
                        // the same node now holds another plugin
                        msgs.push(ToHost::Remove {
                            id: old.remove(i).spec.id,
                        });
                    }
                    let mut e = Self::new_effect(spec);
                    if !self.catalog.plugins.is_empty()
                        && self.catalog.find(&e.spec.plugin).is_none()
                    {
                        e.status = EffectStatus::Missing;
                    }
                    to_load.push(self.effects.len());
                    e
                }
            };
            self.effects.push(e);
        }
        for gone in old {
            msgs.push(ToHost::Remove { id: gone.spec.id });
        }
        for m in msgs {
            self.send(m);
        }
        if self.host.is_some() && !to_load.is_empty() {
            for i in to_load {
                if let Some(m) = self.add_msg(i) {
                    self.effects[i].loading = true;
                    self.send(m);
                }
            }
            self.send_lanes(false);
        }
        self.changed = true;
        self.resync();
    }

    /// Sets the plugins each lane runs (`lanes[k]`, by node id). Lanes that did not change
    /// are left alone.
    pub fn set_lanes(&mut self, lanes: Vec<Vec<String>>) {
        let mut lanes = lanes;
        lanes.resize(MAX_LANES, Vec::new());
        let old = std::mem::replace(&mut self.lanes, lanes);
        // lanes that lose plugins first, so a plugin moving between lanes is never in two
        let mut order: Vec<usize> = (0..MAX_LANES).collect();
        order.sort_by_key(|&k| self.lanes[k].len() >= old[k].len());
        for k in order {
            let source = self.lanes[k].first().is_some_and(|id| {
                self.effects.iter().any(|effect| {
                    effect.spec.id == *id
                        && self
                            .catalog
                            .find(&effect.spec.plugin)
                            .is_some_and(|info| info.audio_inputs == 0 && info.note_input)
                })
            });
            self.stats[k]
                .source
                .store(source, std::sync::atomic::Ordering::Relaxed);
            if self.lanes[k] != old[k] {
                let plugins = self.lanes[k].clone();
                self.send(ToHost::Lane { lane: k, plugins });
            }
        }
    }

    fn send_lanes(&mut self, all: bool) {
        for k in 0..MAX_LANES {
            if all || !self.lanes[k].is_empty() {
                let plugins = self.lanes[k].clone();
                self.send(ToHost::Lane { lane: k, plugins });
            }
        }
    }

    /// The plugin nodes in their configuration form.
    pub fn specs(&self) -> Vec<EffectSpec> {
        self.effects.iter().map(|e| e.spec.clone()).collect()
    }

    /// Whether plugin node `id` can run (installed and not turned off after failing).
    pub fn usable(&self, id: &str) -> bool {
        self.effects
            .iter()
            .any(|e| e.spec.id == id && !e.failed() && self.catalog.find(&e.spec.plugin).is_some())
    }

    /// Latency of plugin node `id` as reported when it loaded (frames).
    pub fn plugin_latency(&self, id: &str) -> u32 {
        self.effects
            .iter()
            .find(|e| e.spec.id == id)
            .map_or(0, |e| e.latency)
    }

    /// The engine processor for lane `k` (`k < MAX_LANES`).
    pub fn lane_processor(&self, k: usize) -> Box<dyn Processor> {
        Box::new(BridgeLane::new(
            self.region.clone(),
            k,
            self.wake.clone(),
            self.stats[k].clone(),
        ))
    }

    /// Readings of lane `k`.
    pub fn stats(&self, k: usize) -> &BridgeStats {
        &self.stats[k]
    }

    /// Late blocks over all lanes since start.
    pub fn underruns(&self) -> u64 {
        self.stats
            .iter()
            .map(|s| s.underruns.load(std::sync::atomic::Ordering::Relaxed))
            .sum()
    }

    /// The largest bridge cushion of the lanes in use (frames).
    pub fn cushion(&self) -> u32 {
        (0..MAX_LANES)
            .filter(|&k| !self.lanes[k].is_empty())
            .map(|k| {
                self.stats[k]
                    .latency
                    .load(std::sync::atomic::Ordering::Relaxed)
            })
            .max()
            .unwrap_or(0)
    }

    /// Whether the host's audio thread runs with real-time priority (None: not running).
    pub fn realtime(&self) -> Option<bool> {
        self.host.as_ref().and(self.realtime)
    }

    /// Returns and clears the "effects changed" flag.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    fn index_of(&self, id: &str) -> Result<usize, String> {
        self.effects
            .iter()
            .position(|e| e.spec.id == id)
            .ok_or_else(|| format!("no effect '{id}'"))
    }

    fn send(&mut self, m: ToHost) {
        if let Some(h) = self.host.as_mut()
            && h.writer.write_all(encode(&m).as_bytes()).is_err()
        {
            tracing::warn!("effects host control socket closed");
        }
    }

    /// The `add` message for effect `i`, unless it cannot be loaded.
    fn add_msg(&mut self, i: usize) -> Option<ToHost> {
        let e = &mut self.effects[i];
        if e.failed() {
            return None;
        }
        let path = self.catalog.find(&e.spec.plugin)?.path.clone();
        e.sent_params.clone_from(&e.spec.params);
        Some(ToHost::Add {
            id: e.spec.id.clone(),
            plugin: e.spec.plugin.clone(),
            path,
            enabled: e.spec.enabled,
            params: e.spec.params.clone(),
        })
    }

    /// A new plugin node for `plugin` (a reference or a unique, case-insensitive name), with
    /// a fresh id and the values of a bundled preset if one is named.
    pub fn new_spec(&self, plugin: &str, preset: Option<&str>) -> Result<EffectSpec, String> {
        let info = self
            .resolve(plugin)
            .ok_or_else(|| format!("no installed plugin '{plugin}' (try `mico plugins`)"))?;
        if let Some(r) = &info.unsupported {
            return Err(format!("{} cannot be used: {r}", info.name));
        }
        let params = match preset {
            Some(id) => picks::preset_values(&picks::current(), &info, id)?,
            None => BTreeMap::new(),
        };
        Ok(EffectSpec {
            id: new_id(),
            plugin: info.reference.clone(),
            enabled: true,
            params,
        })
    }

    /// Finds a plugin by exact reference, or by unique name / reference suffix.
    pub fn resolve(&self, q: &str) -> Option<PluginInfo> {
        if let Some(p) = self.catalog.find(q) {
            return Some(p.clone());
        }
        let ql = q.to_lowercase();
        let m: Vec<&PluginInfo> = self
            .catalog
            .plugins
            .iter()
            .filter(|p| {
                p.name.to_lowercase() == ql
                    || p.name.to_lowercase().replace(' ', "-") == ql
                    || p.reference.to_lowercase().ends_with(&ql)
            })
            .collect();
        (m.len() == 1).then(|| m[0].clone())
    }

    /// Finds an effect by id, unique id prefix, or unique plugin name.
    pub fn find(&self, q: &str) -> Option<String> {
        if self.effects.iter().any(|e| e.spec.id == q) {
            return Some(q.to_string());
        }
        let ql = q.to_lowercase();
        let m: Vec<&Effect> = self
            .effects
            .iter()
            .filter(|e| {
                e.spec.id.to_lowercase().starts_with(&ql)
                    || e.info.as_ref().is_some_and(|i| {
                        i.name.to_lowercase() == ql || i.name.to_lowercase().replace(' ', "-") == ql
                    })
            })
            .collect();
        (m.len() == 1).then(|| m[0].spec.id.clone())
    }

    pub fn enable(&mut self, id: &str, on: bool) -> Result<(), String> {
        let i = self.index_of(id)?;
        if !on {
            self.release_all(i);
        }
        let e = &mut self.effects[i];
        e.spec.enabled = on;
        if on && matches!(e.status, EffectStatus::Failed { .. }) {
            // give it another chance
            e.crashes.clear();
            e.status = EffectStatus::Starting;
            if self.host.is_some()
                && let Some(m) = self.add_msg(i)
            {
                self.effects[i].loading = true;
                self.send(m);
                self.send_lanes(false);
            }
        } else {
            self.send(ToHost::Enable {
                id: id.to_string(),
                on,
            });
        }
        self.changed = true;
        self.resync();
        Ok(())
    }

    /// A modulated value for a control (from an LFO or Follower): sent to the running plugin,
    /// not kept as the control's own value.
    pub fn modulate(&mut self, id: &str, key: &str, value: f32) -> Result<(), String> {
        let i = self.index_of(id)?;
        let e = &self.effects[i];
        let p = e
            .info
            .as_ref()
            .ok_or("the effect has not loaded yet")?
            .params
            .iter()
            .find(|p| p.key == key)
            .ok_or_else(|| format!("no control '{key}'"))?;
        if !value.is_finite() {
            return Err("value must be a number".into());
        }
        let v = value.clamp(p.min.min(p.max), p.max.max(p.min));
        self.send(ToHost::Set {
            id: id.to_string(),
            key: key.to_string(),
            value: v,
        });
        Ok(())
    }

    /// Sends a control's own value again (it is no longer modulated).
    pub fn restore_param(&mut self, id: &str, key: &str) -> Result<(), String> {
        let i = self.index_of(id)?;
        let e = &self.effects[i];
        let k = e
            .info
            .as_ref()
            .and_then(|info| info.params.iter().position(|p| p.key == key))
            .ok_or_else(|| format!("no control '{key}'"))?;
        let value = e.values.get(k).copied().ok_or("no value")?;
        self.send(ToHost::Set {
            id: id.to_string(),
            key: key.to_string(),
            value,
        });
        Ok(())
    }

    pub fn set_param(&mut self, id: &str, key: &str, value: f32) -> Result<(), String> {
        let i = self.index_of(id)?;
        let e = &mut self.effects[i];
        let info = e
            .info
            .as_ref()
            .or_else(|| self.catalog.find(&e.spec.plugin))
            .ok_or("the effect has not loaded yet")?;
        let (k, p) = info
            .params
            .iter()
            .enumerate()
            .find(|(_, p)| p.key == key || p.name.eq_ignore_ascii_case(key))
            .ok_or_else(|| format!("{} has no control '{key}'", info.name))?;
        if !value.is_finite() {
            return Err("value must be a number".into());
        }
        let v = value.clamp(p.min.min(p.max), p.max.max(p.min));
        let key = p.key.clone();
        if let Some(x) = e.values.get_mut(k) {
            *x = v;
        }
        e.spec.params.insert(key.clone(), v);
        self.send(ToHost::Set {
            id: id.to_string(),
            key,
            value: v,
        });
        self.changed = true;
        Ok(())
    }

    pub fn take_editor_errors(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.editor_errors)
    }

    pub fn open_editor(&mut self, id: &str) -> Result<(), String> {
        let effect = &self.effects[self.index_of(id)?];
        if !effect.info.as_ref().is_some_and(|info| info.native_editor) {
            return Err("this plugin has no available native editor".into());
        }
        self.send(ToHost::OpenEditor { id: id.into() });
        Ok(())
    }

    pub fn instrument_note(&mut self, id: &str, pitch: u8, velocity: u8) -> Result<(), String> {
        let e = &self.effects[self.index_of(id)?];
        if pitch > 127 || velocity > 127 {
            return Err("MIDI note and velocity must be between 0 and 127".into());
        }
        if !e.info.as_ref().is_some_and(|info| info.note_input) {
            return Err("this plugin is not an instrument (it has no note input)".into());
        }
        if !e.spec.enabled || !matches!(e.status, mico_ipc::EffectStatus::Running) {
            return Err("the instrument is not running".into());
        }
        self.send(ToHost::Note {
            id: id.into(),
            pitch,
            velocity,
        });
        let i = self.index_of(id)?;
        let e = &mut self.effects[i];
        let changed = if velocity > 0 {
            e.quiet_since = None;
            e.held.insert(pitch)
        } else {
            e.held.remove(&pitch)
        };
        self.changed |= changed;
        Ok(())
    }

    /// Releases every note held on effect `i`.
    fn release_all(&mut self, i: usize) {
        let e = &mut self.effects[i];
        let id = e.spec.id.clone();
        let held = std::mem::take(&mut e.held);
        e.quiet_since = None;
        if held.is_empty() {
            return;
        }
        for pitch in held {
            self.send(ToHost::Note {
                id: id.clone(),
                pitch,
                velocity: 0,
            });
        }
        self.changed = true;
    }

    /// Releases the held notes of instruments that have gone silent: the sound ended (a
    /// plucked or one-shot preset), so the note is shown, and is, released.
    fn release_ended_notes(&mut self) {
        let now = Instant::now();
        for i in 0..self.effects.len() {
            let e = &mut self.effects[i];
            let Some(slot) = e.slot.filter(|_| !e.held.is_empty()) else {
                continue;
            };
            let out = self.region.telemetry(slot, mico_bridge::shm::OUTPUT_PEAK);
            if out > NOTE_SILENT_DB {
                e.quiet_since = None;
            } else if e.quiet_since.get_or_insert(now).elapsed() >= NOTE_ENDED_AFTER {
                self.release_all(i);
            }
        }
    }

    /// The effect list as clients see it.
    pub fn info(&self) -> Vec<EffectInfo> {
        self.effects
            .iter()
            .map(|e| {
                let info = e
                    .info
                    .clone()
                    .or_else(|| self.catalog.find(&e.spec.plugin).cloned());
                let params = info.as_ref().map(|i| i.params.clone()).unwrap_or_default();
                let values = if e.values.len() == params.len() {
                    e.values.clone()
                } else {
                    params
                        .iter()
                        .map(|p| e.spec.params.get(&p.key).copied().unwrap_or(p.default))
                        .collect()
                };
                EffectInfo {
                    id: e.spec.id.clone(),
                    plugin: e.spec.plugin.clone(),
                    name: info
                        .as_ref()
                        .map_or_else(|| e.spec.plugin.clone(), |i| i.name.clone()),
                    note_input: info.as_ref().is_some_and(|info| info.note_input),
                    native_editor: info.as_ref().is_some_and(|info| info.native_editor),
                    enabled: e.spec.enabled,
                    status: e.status.clone(),
                    held_notes: if e.spec.enabled && e.status == EffectStatus::Running {
                        e.held.iter().copied().collect()
                    } else {
                        Vec::new()
                    },
                    meters: info.as_ref().map(|i| i.meters.clone()).unwrap_or_default(),
                    params,
                    values,
                }
            })
            .collect()
    }

    /// Live readings for every running effect.
    pub fn meters(&self) -> Vec<EffectMeters> {
        self.effects
            .iter()
            .filter_map(|e| {
                let slot = e.slot?;
                let n = e.info.as_ref().map_or(0, |i| i.meters.len());
                Some(EffectMeters {
                    id: e.spec.id.clone(),
                    input_rms: self.region.telemetry(slot, 0),
                    input_peak: self.region.telemetry(slot, 1),
                    output: Some(mico_ipc::MeterPair {
                        rms: self.region.telemetry(slot, mico_bridge::shm::OUTPUT_RMS),
                        peak: self.region.telemetry(slot, mico_bridge::shm::OUTPUT_PEAK),
                    }),
                    meters: (0..n.min(mico_bridge::shm::MAX_METERS))
                        .map(|k| self.region.telemetry(slot, 2 + k))
                        .collect(),
                })
            })
            .collect()
    }

    /// Starts or stops the host to match the effect list.
    fn resync(&mut self) {
        let needed = self
            .effects
            .iter()
            .any(|e| !e.failed() && self.catalog.find(&e.spec.plugin).is_some());
        if !needed {
            self.stop_host();
            self.restart_at = None;
        } else if self.host.is_none() && self.restart_at.is_none() {
            self.restart_at = Some(Instant::now());
        }
    }

    fn spawn(&mut self) -> std::io::Result<()> {
        let mut cmd = Command::new(&self.exe);
        cmd.env(ENV_BRIDGE, API_VERSION.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        let log = self.log_file.as_ref().and_then(|p| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .ok()
        });
        match log {
            Some(f) => cmd.stderr(Stdio::from(f)),
            None => cmd.stderr(Stdio::inherit()),
        };
        if let Some(p) = &self.plugin_path {
            cmd.env("MICO_PLUGIN_PATH", p);
        }
        if let Some(path) = &self.plugin_state_dir {
            cmd.env("MICO_PLUGIN_STATE_DIR", path);
        } else {
            cmd.env_remove("MICO_PLUGIN_STATE_DIR");
        }
        let started = self.start_host(cmd)?;
        let child = started.child;
        let ours = started.control;
        let reader = ours.try_clone()?;
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("mico-fx-ctl".into())
            .spawn(move || {
                for line in BufReader::new(reader).lines() {
                    let Ok(line) = line else { break };
                    match decode::<FromHost>(&line) {
                        Ok(m) => {
                            if tx.send(Some(m)).is_err() {
                                return;
                            }
                        }
                        Err(e) => tracing::warn!(error = %e, "bad message from effects host"),
                    }
                }
                let _ = tx.send(None);
            })?;
        tracing::info!(pid = child.id(), "effects host started");
        self.host = Some(Host {
            child,
            writer: ours,
            #[cfg(windows)]
            _job: started.job,
            rx,
            started: Instant::now(),
            last_beat: self.region.heartbeat(),
            stalled_since: None,
        });
        self.send(ToHost::Hello {
            api: API_VERSION,
            sample_rate: mico_core::ENGINE_RATE,
            max_block: mico_core::MAX_BLOCK as u32,
        });
        self.send_transport();
        for i in 0..self.effects.len() {
            if let Some(m) = self.add_msg(i) {
                self.effects[i].loading = true;
                self.effects[i].status = EffectStatus::Starting;
                self.send(m);
            }
        }
        self.send_lanes(false);
        self.changed = true;
        Ok(())
    }

    /// Starts the host process with the bridge on fds 3, 4 and 5.
    #[cfg(unix)]
    fn start_host(&self, mut cmd: Command) -> std::io::Result<Started> {
        let (ours, theirs) = Control::pair()?;
        let ctl = theirs.as_raw_fd();
        let shm = self.region.fd().as_raw_fd();
        let wake = self.wake.as_fd().as_raw_fd();
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                // copy out of the way first (a source may already sit on 3..5); the copies are
                // close-on-exec, the dup2 targets are not
                let a = libc::fcntl(ctl, libc::F_DUPFD_CLOEXEC, 10);
                let b = libc::fcntl(shm, libc::F_DUPFD_CLOEXEC, 10);
                let c = libc::fcntl(wake, libc::F_DUPFD_CLOEXEC, 10);
                if a < 0 || b < 0 || c < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                for (src, dst) in [
                    (a, mico_bridge::CONTROL_FD),
                    (b, mico_bridge::SHM_FD),
                    (c, mico_bridge::WAKE_FD),
                ] {
                    if libc::dup2(src, dst) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                // the host dies with the daemon (elsewhere it exits when the control socket
                // closes)
                #[cfg(target_os = "linux")]
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        drop(theirs);
        Ok(Started {
            child,
            control: ours,
        })
    }

    /// Starts the host process with the bridge as inherited handles, named in
    /// `MICO_BRIDGE_HANDLES`, inside a job that ends it when the daemon ends.
    #[cfg(windows)]
    fn start_host(&self, mut cmd: Command) -> std::io::Result<Started> {
        use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle};
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

        let (ours, theirs) = Control::pair()?;
        let shared: [BorrowedHandle<'_>; 4] = [
            theirs.read.as_handle(),
            theirs.write.as_handle(),
            self.region.handle(),
            self.wake.as_handle(),
        ];
        let inherit = |on: bool| {
            for h in shared {
                // SAFETY: valid handles we hold; only the inherit flag changes.
                unsafe {
                    SetHandleInformation(h.as_raw_handle(), HANDLE_FLAG_INHERIT, u32::from(on))
                };
            }
        };
        let numbers: Vec<String> = shared
            .iter()
            .map(|h| (h.as_raw_handle() as usize).to_string())
            .collect();
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.env(mico_bridge::ENV_HANDLES, numbers.join(","))
            .creation_flags(CREATE_NO_WINDOW);
        // inheritable only while the host starts (another child started at this moment would
        // inherit them too, and only hold them open)
        inherit(true);
        let child = cmd.spawn();
        inherit(false);
        let child = child?;
        drop(theirs);
        let job = kill_on_close_job(&child);
        if job.is_none() {
            tracing::warn!("effects host runs without a job: it may outlive a crashed daemon");
        }
        Ok(Started {
            child,
            control: ours,
            job,
        })
    }

    fn stop_host(&mut self) {
        if let Some(mut h) = self.host.take() {
            let _ = h.writer.write_all(encode(&ToHost::Shutdown).as_bytes());
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                match h.child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    _ => {
                        // our own child, by PID
                        let _ = h.child.kill();
                        let _ = h.child.wait();
                        break;
                    }
                }
            }
            for e in &mut self.effects {
                e.slot = None;
                e.loading = false;
            }
            self.realtime = None;
            tracing::info!("effects host stopped");
        }
    }

    /// The host died (or was killed because it hung): blame, then schedule a restart.
    fn host_died(&mut self, why: &str) {
        let Some(mut h) = self.host.take() else {
            return;
        };
        let _ = h.child.kill();
        let status = h.child.wait().ok();
        let current = self.region.current();
        let now = Instant::now();
        let culprit =
            self.effects.iter().position(|e| e.loading).or_else(|| {
                current.and_then(|s| self.effects.iter().position(|e| e.slot == Some(s)))
            });
        tracing::warn!(?status, why, culprit = ?culprit.map(|i| &self.effects[i].spec.plugin), "effects host stopped unexpectedly");
        for (i, e) in self.effects.iter_mut().enumerate() {
            e.slot = None;
            e.loading = false;
            if Some(i) == culprit {
                e.crashes.retain(|t| now.duration_since(*t) < CRASH_WINDOW);
                e.crashes.push(now);
                if e.crashes.len() >= CRASH_LIMIT {
                    let name = e
                        .info
                        .as_ref()
                        .map_or(e.spec.plugin.as_str(), |i| i.name.as_str());
                    tracing::warn!(plugin = name, "turning off an effect that keeps failing");
                    e.status = EffectStatus::Failed {
                        reason: format!("{why} {} times in a minute; turned off", e.crashes.len()),
                    };
                    continue;
                }
            }
            if !e.failed() {
                e.status = EffectStatus::Restarting;
            }
        }
        if now.duration_since(h.started) > Duration::from_secs(30) {
            self.backoff = Duration::from_millis(250);
        }
        self.restart_at = Some(now + self.backoff);
        self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
        self.changed = true;
        self.resync();
    }

    /// Housekeeping; call ~30 times a second. Returns whether the effect list changed (also
    /// see [`Fx::take_changed`]).
    pub fn poll(&mut self) -> bool {
        // messages from the host
        let mut died = None;
        if let Some(h) = self.host.as_mut() {
            let mut msgs = Vec::new();
            loop {
                match h.rx.try_recv() {
                    Ok(Some(m)) => msgs.push(m),
                    Ok(None) | Err(mpsc::TryRecvError::Disconnected) => {
                        died = Some("crashed");
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if died.is_none() && matches!(h.child.try_wait(), Ok(Some(_))) {
                died = Some("crashed");
            }
            // hang detection: audio waits in an input ring, the heartbeat does not move
            // (the input position alone is not enough: it stops once the ring is full)
            let beat = self.region.heartbeat();
            let waiting = self.region.input_waiting();
            if beat != h.last_beat || !waiting {
                h.stalled_since = None;
            } else if h.stalled_since.is_none() {
                h.stalled_since = Some(Instant::now());
            }
            if h.stalled_since.is_some_and(|t| t.elapsed() > HANG_AFTER) {
                died = Some("stopped responding");
            }
            h.last_beat = beat;
            for m in msgs {
                self.on_message(m);
            }
        }
        if let Some(why) = died {
            self.host_died(why);
        }
        if let Some(at) = self.restart_at
            && Instant::now() >= at
            && self.host.is_none()
        {
            self.restart_at = None;
            if let Err(e) = self.spawn() {
                tracing::warn!(error = %e, exe = %self.exe.display(), "could not start the effects host");
                for e2 in &mut self.effects {
                    if !e2.failed() {
                        e2.status = EffectStatus::Failed {
                            reason: format!("could not start the effects host: {e}"),
                        };
                    }
                }
                self.changed = true;
            }
        }
        self.release_ended_notes();
        self.changed
    }

    fn on_message(&mut self, m: FromHost) {
        match m {
            FromHost::Ready { realtime, .. } => {
                self.realtime = Some(realtime);
                if !realtime {
                    tracing::info!("effects host runs without real-time priority");
                }
            }
            FromHost::Loading { .. } => {}
            FromHost::Log { message } => tracing::warn!("{message}"),
            // the lane's latency moves the graph's delay compensation
            FromHost::Latency { .. } => self.changed = true,
            FromHost::EditorFailed { id, error } => {
                if let Some(info) = self
                    .effects
                    .iter()
                    .find(|e| e.spec.id == id)
                    .and_then(|effect| effect.info.as_ref())
                {
                    tracing::warn!(plugin = %info.name, %error, "could not open plugin editor");
                    self.editor_errors.push((info.name.clone(), error));
                }
            }
            FromHost::Added {
                id,
                slot,
                mut info,
                values,
                latency,
                restored_state,
            } => {
                hints::apply(&mut info);
                if let Some(e) = self.effects.iter_mut().find(|e| e.spec.id == id) {
                    e.loading = false;
                    e.latency = latency;
                    e.slot = Some(slot);
                    e.values = values;
                    let sent_params = std::mem::take(&mut e.sent_params);
                    let pending: Vec<_> = info
                        .params
                        .iter()
                        .zip(&mut e.values)
                        .filter_map(|(param, current)| {
                            let &requested = e.spec.params.get(&param.key)?;
                            if *current == requested
                                || (restored_state
                                    && sent_params.get(&param.key) == Some(&requested))
                            {
                                return None;
                            }
                            *current = requested;
                            Some((param.key.clone(), requested))
                        })
                        .collect();
                    e.info = Some(info);
                    e.status = EffectStatus::Running;
                    // a fresh instance holds no notes
                    e.held.clear();
                    e.quiet_since = None;
                    self.changed = true;
                    for (key, value) in pending {
                        self.send(ToHost::Set {
                            id: id.clone(),
                            key,
                            value,
                        });
                    }
                } else {
                    // removed while loading
                    self.send(ToHost::Remove { id });
                }
            }
            FromHost::Failed { id, error } => {
                if let Some(e) = self.effects.iter_mut().find(|e| e.spec.id == id) {
                    e.loading = false;
                    e.status = EffectStatus::Failed { reason: error };
                    self.changed = true;
                }
                self.resync();
            }
            FromHost::Removed { .. } => {}
        }
    }

    /// Stops the host (daemon shutdown).
    pub fn shutdown(&mut self) {
        self.stop_host();
        self.restart_at = None;
    }

    /// PID of the running host, for tests and `mico doctor`.
    pub fn host_pid(&self) -> Option<u32> {
        self.host.as_ref().map(|h| h.child.id())
    }
}

impl Drop for Fx {
    fn drop(&mut self) {
        self.stop_host();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_state_keeps_editor_values_and_replays_edits_made_during_load() {
        let info: PluginInfo = serde_json::from_value(serde_json::json!({
            "reference": "vst3:test",
            "format": "vst3",
            "name": "Test",
            "path": "/test.vst3",
            "audio_inputs": 2,
            "audio_outputs": 2,
            "params": [
                {"key": "1", "name": "Cutoff", "min": 0.0, "max": 1.0, "default": 0.5},
                {"key": "2", "name": "Resonance", "min": 0.0, "max": 1.0, "default": 0.5}
            ]
        }))
        .unwrap();
        let mut fx = Fx::new(PathBuf::new(), None).unwrap();
        fx.catalog.plugins.push(info.clone());
        fx.effects.push(Fx::new_effect(EffectSpec {
            id: "synth".into(),
            plugin: info.reference.clone(),
            enabled: true,
            params: BTreeMap::from([("1".into(), 0.2), ("2".into(), 0.3)]),
        }));
        assert!(fx.add_msg(0).is_some());
        fx.effects[0].spec.params.insert("2".into(), 0.7);

        fx.on_message(FromHost::Added {
            id: "synth".into(),
            slot: 0,
            info,
            values: vec![0.8, 0.9],
            latency: 0,
            restored_state: true,
        });

        assert_eq!(fx.effects[0].values, vec![0.8, 0.7]);
    }
}
