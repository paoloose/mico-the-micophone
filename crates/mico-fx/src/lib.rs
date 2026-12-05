//! Daemon side of Mico's effects.
//!
//! - [`bridge::BridgeProcessor`] sits in the engine's mic insert chain and exchanges audio with
//!   the effects host through shared memory, never waiting for it.
//! - [`Fx`] (the supervisor) owns the effect list, starts `mico-fx-host`, sends it the chain,
//!   restarts it when it crashes or hangs, and turns off a plugin that keeps crashing.

pub mod bridge;
pub mod hints;
pub mod picks;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use mico_bridge::{
    API_VERSION, Catalog, ENV_BRIDGE, EventFd, FromHost, Region, ToHost, decode, encode,
};
use mico_core::fx::Processor;
use mico_ipc::{EffectInfo, EffectMeters, EffectStatus, PluginInfo};

pub use bridge::{BridgeProcessor, BridgeStats};

const CRASH_WINDOW: Duration = Duration::from_secs(60);
const CRASH_LIMIT: usize = 3;
const HANG_AFTER: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(8);

/// An effect as stored in the configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectSpec {
    pub id: String,
    pub plugin: String,
    pub enabled: bool,
    pub params: BTreeMap<String, f32>,
}

struct Effect {
    spec: EffectSpec,
    info: Option<PluginInfo>,
    values: Vec<f32>,
    slot: Option<usize>,
    status: EffectStatus,
    loading: bool,
    crashes: Vec<Instant>,
}

impl Effect {
    fn failed(&self) -> bool {
        matches!(
            self.status,
            EffectStatus::Failed { .. } | EffectStatus::Missing
        )
    }
}

struct Host {
    child: Child,
    writer: UnixStream,
    rx: mpsc::Receiver<Option<FromHost>>,
    started: Instant,
    last_input: u64,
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
    stats: Arc<BridgeStats>,
    catalog: Catalog,
    effects: Vec<Effect>,
    host: Option<Host>,
    restart_at: Option<Instant>,
    backoff: Duration,
    realtime: Option<bool>,
    changed: bool,
    log_file: Option<PathBuf>,
}

impl std::fmt::Debug for Fx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fx")
            .field("effects", &self.effects.len())
            .field("host", &self.host.as_ref().map(|h| h.child.id()))
            .finish_non_exhaustive()
    }
}

fn new_id() -> String {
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
            stats: Arc::new(BridgeStats::default()),
            catalog: Catalog::default(),
            effects: Vec::new(),
            host: None,
            restart_at: None,
            backoff: Duration::from_millis(250),
            realtime: None,
            changed: true,
            log_file: None,
        })
    }

    /// Sends the host's (and its plugins') stderr to this file instead of the daemon's stderr.
    pub fn set_log_file(&mut self, p: PathBuf) {
        self.log_file = Some(p);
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

    /// Replaces the effect list (start-up, from the configuration).
    pub fn load(&mut self, specs: Vec<EffectSpec>) {
        self.stop_host();
        self.effects = specs
            .into_iter()
            .map(|spec| Effect {
                spec,
                info: None,
                values: Vec::new(),
                slot: None,
                status: EffectStatus::Starting,
                loading: false,
                crashes: Vec::new(),
            })
            .collect();
        self.changed = true;
        self.resync();
    }

    /// The effect list in configuration form.
    pub fn specs(&self) -> Vec<EffectSpec> {
        self.effects.iter().map(|e| e.spec.clone()).collect()
    }

    /// Whether the engine should have a [`BridgeProcessor`] in its mic chain.
    pub fn wants_bridge(&self) -> bool {
        self.effects.iter().any(|e| e.spec.enabled && !e.failed())
    }

    /// A processor for the engine's mic chain (one per engine).
    pub fn processor(&self) -> Box<dyn Processor> {
        Box::new(BridgeProcessor::new(
            self.region.clone(),
            self.wake.clone(),
            self.stats.clone(),
        ))
    }

    pub fn stats(&self) -> &BridgeStats {
        &self.stats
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

    fn add_msg(&self, i: usize) -> ToHost {
        let e = &self.effects[i];
        let index = self.effects[..i].iter().filter(|x| !x.failed()).count();
        ToHost::Add {
            id: e.spec.id.clone(),
            plugin: e.spec.plugin.clone(),
            path: self
                .catalog
                .find(&e.spec.plugin)
                .map(|p| p.path.clone())
                .unwrap_or_default(),
            index,
            enabled: e.spec.enabled,
            params: e.spec.params.clone(),
        }
    }

    /// Adds `plugin` (a reference or a unique, case-insensitive name) at the end of the chain.
    pub fn add(&mut self, plugin: &str) -> Result<String, String> {
        self.add_with_preset(plugin, None)
    }

    pub fn add_with_preset(
        &mut self,
        plugin: &str,
        preset: Option<&str>,
    ) -> Result<String, String> {
        let info = self
            .resolve(plugin)
            .ok_or_else(|| format!("no installed plugin '{plugin}' (try `mico plugins`)"))?;
        if let Some(r) = &info.unsupported {
            return Err(format!("{} cannot be used: {r}", info.name));
        }
        if self.effects.len() >= mico_bridge::shm::MAX_EFFECTS {
            return Err("too many effects".into());
        }
        let params = match preset {
            Some(id) => picks::bundled().preset_values(&info, id)?,
            None => BTreeMap::new(),
        };
        let id = new_id();
        self.effects.push(Effect {
            spec: EffectSpec {
                id: id.clone(),
                plugin: info.reference.clone(),
                enabled: true,
                params,
            },
            info: Some(info),
            values: Vec::new(),
            slot: None,
            status: EffectStatus::Starting,
            loading: false,
            crashes: Vec::new(),
        });
        let i = self.effects.len() - 1;
        if self.host.is_some() {
            let m = self.add_msg(i);
            self.effects[i].loading = true;
            self.send(m);
        }
        self.changed = true;
        self.resync();
        Ok(id)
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

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        let i = self.index_of(id)?;
        self.effects.remove(i);
        self.send(ToHost::Remove { id: id.to_string() });
        self.changed = true;
        self.resync();
        Ok(())
    }

    pub fn move_to(&mut self, id: &str, to: usize) -> Result<(), String> {
        let i = self.index_of(id)?;
        let e = self.effects.remove(i);
        let to = to.min(self.effects.len());
        self.effects.insert(to, e);
        let index = self.effects[..to].iter().filter(|x| !x.failed()).count();
        self.send(ToHost::Move {
            id: id.to_string(),
            to: index,
        });
        self.changed = true;
        Ok(())
    }

    pub fn enable(&mut self, id: &str, on: bool) -> Result<(), String> {
        let i = self.index_of(id)?;
        let e = &mut self.effects[i];
        e.spec.enabled = on;
        if on && matches!(e.status, EffectStatus::Failed { .. }) {
            // give it another chance
            e.crashes.clear();
            e.status = EffectStatus::Starting;
            if self.host.is_some() {
                let m = self.add_msg(i);
                self.effects[i].loading = true;
                self.send(m);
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

    pub fn set_param(&mut self, id: &str, key: &str, value: f32) -> Result<(), String> {
        let i = self.index_of(id)?;
        let e = &mut self.effects[i];
        let info = e.info.as_ref().ok_or("the effect has not loaded yet")?;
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
                    enabled: e.spec.enabled,
                    status: e.status.clone(),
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
        let (ours, theirs) = UnixStream::pair()?;
        let ctl = theirs.as_raw_fd();
        let shm = self.region.fd().as_raw_fd();
        let wake = self.wake.as_fd().as_raw_fd();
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
                // the host dies with the daemon
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        let child = cmd.spawn()?;
        drop(theirs);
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
            rx,
            started: Instant::now(),
            last_input: self.region.input().write_pos(),
            last_beat: self.region.heartbeat(),
            stalled_since: None,
        });
        self.send(ToHost::Hello {
            api: API_VERSION,
            sample_rate: mico_core::ENGINE_RATE,
            max_block: mico_core::MAX_BLOCK as u32,
        });
        for i in 0..self.effects.len() {
            let e = &self.effects[i];
            if e.failed() || self.catalog.find(&e.spec.plugin).is_none() {
                continue;
            }
            let m = self.add_msg(i);
            self.effects[i].loading = true;
            self.effects[i].status = EffectStatus::Starting;
            self.send(m);
        }
        self.changed = true;
        Ok(())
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
            // hang detection: audio waits in the input ring, the heartbeat does not move
            // (the input position alone is not enough: it stops once the ring is full)
            let input = self.region.input().write_pos();
            let beat = self.region.heartbeat();
            let waiting = self.region.input().available() > 0;
            if beat != h.last_beat || !waiting {
                h.stalled_since = None;
            } else if h.stalled_since.is_none() {
                h.stalled_since = Some(Instant::now());
            }
            if h.stalled_since.is_some_and(|t| t.elapsed() > HANG_AFTER) {
                died = Some("stopped responding");
            }
            h.last_beat = beat;
            h.last_input = input;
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
            FromHost::Loading { .. } | FromHost::Log { .. } | FromHost::Latency { .. } => {}
            FromHost::Added {
                id,
                slot,
                mut info,
                values,
                ..
            } => {
                hints::apply(&mut info);
                if let Some(e) = self.effects.iter_mut().find(|e| e.spec.id == id) {
                    e.loading = false;
                    e.slot = Some(slot);
                    e.values = values;
                    e.info = Some(info);
                    e.status = EffectStatus::Running;
                    self.changed = true;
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
