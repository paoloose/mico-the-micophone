//! Private sound servers for tests.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Which server to boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackKind {
    /// PipeWire + WirePlumber, optionally with pipewire-pulse.
    PipeWire { pulse: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackOptions {
    pub kind: StackKind,
    pub rate: u32,
    pub quantum: u32,
}

impl Default for StackOptions {
    fn default() -> Self {
        Self {
            kind: StackKind::PipeWire { pulse: true },
            rate: 48_000,
            quantum: 256,
        }
    }
}

fn which(prog: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(prog).is_file()))
}

fn kill(child: &mut Child, sig: i32) {
    #[allow(unsafe_code)]
    // SAFETY: sending a signal to a child we spawned and have not reaped yet.
    unsafe {
        libc::kill(child.id() as libc::pid_t, sig);
    }
}

/// Stops a child: SIGTERM, then SIGKILL after `grace`.
fn stop(child: &mut Child, grace: Duration) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    kill(child, libc::SIGTERM);
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Polls `f` until it returns true or `timeout` passes.
pub fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if f() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A private audio server and the processes around it.
pub struct AudioStack {
    dir: tempfile::TempDir,
    opts: StackOptions,
    servers: Vec<(String, Child)>,
    env: Vec<(OsString, OsString)>,
    _slot: Slot,
}

/// How many private stacks may run at once in one test process. Each is a sound server plus
/// WirePlumber, a daemon and recorders; with one per test thread the machine gets so busy
/// that audio-quality checks fail now and then. `MICO_MAX_STACKS` overrides it.
fn max_stacks() -> usize {
    std::env::var("MICO_MAX_STACKS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| (n.get() / 3).max(2)))
}

static RUNNING: std::sync::Mutex<usize> = std::sync::Mutex::new(0);
static FREED: std::sync::Condvar = std::sync::Condvar::new();

/// One of the [`max_stacks`] places, held for the life of an [`AudioStack`].
struct Slot;

impl Slot {
    fn take() -> Slot {
        let max = max_stacks();
        let mut n = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        while *n >= max {
            n = FREED.wait(n).unwrap_or_else(|e| e.into_inner());
        }
        *n += 1;
        Slot
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        FREED.notify_one();
    }
}

impl std::fmt::Debug for AudioStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioStack")
            .field("dir", &self.dir.path())
            .field("opts", &self.opts)
            .finish()
    }
}

impl AudioStack {
    /// Whether the binaries for `kind` are installed (tests skip otherwise).
    pub fn available(kind: StackKind) -> bool {
        match kind {
            StackKind::PipeWire { pulse } => {
                which("pipewire")
                    && which("wireplumber")
                    && which("pw-cli")
                    && which("pw-dump")
                    && which("pw-loopback")
                    && which("pw-cat")
                    && (!pulse || (which("pipewire-pulse") && which("pactl")))
            }
        }
    }

    pub fn start(opts: StackOptions) -> io::Result<Self> {
        let slot = Slot::take();
        // Unix socket paths are limited to 108 bytes: keep the directory short.
        let dir = tempfile::Builder::new()
            .prefix("mico-")
            .tempdir_in("/tmp")?;
        let p = dir.path();
        for d in ["run", "config", "data", "cache", "state", "logs"] {
            std::fs::create_dir_all(p.join(d))?;
        }
        std::fs::set_permissions(
            p.join("run"),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )?;
        let env: Vec<(OsString, OsString)> = vec![
            ("XDG_RUNTIME_DIR".into(), p.join("run").into()),
            ("PIPEWIRE_RUNTIME_DIR".into(), p.join("run").into()),
            ("PULSE_RUNTIME_PATH".into(), p.join("run/pulse").into()),
            ("XDG_CONFIG_HOME".into(), p.join("config").into()),
            ("XDG_DATA_HOME".into(), p.join("data").into()),
            ("XDG_CACHE_HOME".into(), p.join("cache").into()),
            ("XDG_STATE_HOME".into(), p.join("state").into()),
            ("DBUS_SESSION_BUS_ADDRESS".into(), "disabled:".into()),
            ("PIPEWIRE_LOG_SYSTEMD".into(), "false".into()),
            ("MICO_LOG".into(), "debug".into()),
        ];
        let mut s = Self {
            dir,
            opts,
            servers: Vec::new(),
            env,
            _slot: slot,
        };
        s.write_configs()?;
        s.start_servers()?;
        Ok(s)
    }

    fn write_configs(&self) -> io::Result<()> {
        let c = self.dir.path().join("config");
        std::fs::create_dir_all(c.join("pipewire/pipewire.conf.d"))?;
        std::fs::create_dir_all(c.join("pipewire/pipewire-pulse.conf.d"))?;
        std::fs::create_dir_all(c.join("wireplumber/wireplumber.conf.d"))?;
        std::fs::write(
            c.join("pipewire/pipewire.conf.d/90-mico-test.conf"),
            format!(
                "context.properties = {{\n  default.clock.rate = {r}\n  default.clock.allowed-rates = [ {r} ]\n  default.clock.quantum = {q}\n  default.clock.min-quantum = 32\n  default.clock.max-quantum = 2048\n}}\n",
                r = self.opts.rate,
                q = self.opts.quantum
            ),
        )?;
        // No hardware, no D-Bus: the graph runs from the dummy driver.
        std::fs::write(
            c.join("wireplumber/wireplumber.conf.d/90-mico-test.conf"),
            "wireplumber.profiles = {\n  main = {\n    monitor.alsa = disabled\n    monitor.alsa-midi = disabled\n    monitor.bluez = disabled\n    monitor.bluez.midi = disabled\n    monitor.v4l2 = disabled\n    monitor.libcamera = disabled\n    support.reserve-device = disabled\n    support.portal-permissionstore = disabled\n    support.dbus = disabled\n  }\n}\n",
        )?;
        Ok(())
    }

    fn spawn_server(&mut self, name: &str, prog: &str) -> io::Result<()> {
        let log = std::fs::File::create(self.dir.path().join("logs").join(format!("{name}.log")))?;
        let child = self
            .cmd(prog)
            .stdout(log.try_clone()?)
            .stderr(log)
            .stdin(Stdio::null())
            .spawn()?;
        self.servers.push((name.to_string(), child));
        Ok(())
    }

    fn start_servers(&mut self) -> io::Result<()> {
        let StackKind::PipeWire { pulse } = self.opts.kind;
        self.spawn_server("pipewire", "pipewire")?;
        let sock = self.runtime().join("pipewire-0");
        if !wait_until(Duration::from_secs(10), || sock.exists()) {
            return Err(io::Error::other(format!(
                "pipewire did not start; log:\n{}",
                self.log("pipewire")
            )));
        }
        self.spawn_server("wireplumber", "wireplumber")?;
        if pulse {
            self.spawn_server("pipewire-pulse", "pipewire-pulse")?;
            let psock = self.runtime().join("pulse/native");
            if !wait_until(Duration::from_secs(10), || psock.exists()) {
                return Err(io::Error::other("pipewire-pulse did not start"));
            }
        }
        // WirePlumber is ready once it published its settings metadata (the `default`
        // metadata only appears when a component needs it, e.g. pipewire-pulse).
        let ok = wait_until(Duration::from_secs(15), || {
            self.pw_dump().is_some_and(|v| {
                v.as_array().is_some_and(|a| {
                    a.iter().any(|o| {
                        o["type"] == "PipeWire:Interface:Metadata"
                            && (o["props"]["metadata.name"] == "sm-settings"
                                || o["props"]["metadata.name"] == "default")
                    })
                })
            })
        });
        if !ok {
            return Err(io::Error::other(format!(
                "wireplumber did not become ready; log:\n{}",
                self.log("wireplumber")
            )));
        }
        Ok(())
    }

    /// Kills and restarts the sound servers (simulates `systemctl --user restart pipewire`).
    pub fn restart_servers(&mut self) -> io::Result<()> {
        for (_, mut c) in self.servers.drain(..).rev() {
            stop(&mut c, Duration::from_secs(2));
        }
        self.start_servers()
    }

    /// Stops the servers without restarting them.
    pub fn stop_servers(&mut self) {
        for (_, mut c) in self.servers.drain(..).rev() {
            stop(&mut c, Duration::from_secs(2));
        }
    }

    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    pub fn runtime(&self) -> PathBuf {
        self.dir.path().join("run")
    }

    pub fn options(&self) -> StackOptions {
        self.opts
    }

    /// A server log (for failure messages).
    pub fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join("logs").join(format!("{name}.log")))
            .unwrap_or_default()
    }

    /// A command running against this stack.
    pub fn cmd(&self, prog: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(prog);
        for k in [
            "PULSE_SERVER",
            "PIPEWIRE_REMOTE",
            "PIPEWIRE_CORE",
            "MICO_BACKEND",
            "MICO_HOME",
            "NOTIFY_SOCKET",
        ] {
            c.env_remove(k);
        }
        c.envs(self.env.iter().map(|(k, v)| (k, v)));
        c
    }

    pub fn run(&self, prog: &str, args: &[&str]) -> io::Result<Output> {
        self.cmd(prog).args(args).stdin(Stdio::null()).output()
    }

    /// `pw-dump` output.
    pub fn pw_dump(&self) -> Option<serde_json::Value> {
        let out = self.run("pw-dump", &[]).ok()?;
        if !out.status.success() {
            return None;
        }
        serde_json::from_slice(&out.stdout).ok()
    }

    /// Properties of every node, from `pw-dump`.
    pub fn nodes(&self) -> Vec<serde_json::Value> {
        self.pw_dump()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|o| o["type"] == "PipeWire:Interface:Node")
            .map(|o| o["info"]["props"].clone())
            .collect()
    }

    pub fn node(&self, name: &str) -> Option<serde_json::Value> {
        self.nodes().into_iter().find(|p| p["node.name"] == name)
    }

    pub fn has_node(&self, name: &str) -> bool {
        self.node(name).is_some()
    }

    pub fn wait_node(&self, name: &str, timeout: Duration) -> bool {
        wait_until(timeout, || self.has_node(name))
    }

    pub fn wait_no_node(&self, name: &str, timeout: Duration) -> bool {
        wait_until(timeout, || !self.has_node(name))
    }

    /// Creates a null sink (a fake speaker/headphones) that outlives `pw-cli`.
    pub fn null_sink(&self, name: &str) -> io::Result<()> {
        let props = format!(
            "{{ factory.name=support.null-audio-sink node.name={name} node.description=\"{name}\" media.class=Audio/Sink object.linger=true audio.position=[FL FR] }}"
        );
        let out = self.run("pw-cli", &["create-node", "adapter", &props])?;
        if !out.status.success() {
            return Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ));
        }
        if !self.wait_node(name, Duration::from_secs(5)) {
            return Err(io::Error::other(format!("sink {name} did not appear")));
        }
        Ok(())
    }

    /// Sets the default input or output (`audio.source` / `audio.sink`) like a user would.
    pub fn set_default(&self, what: &str, node: &str) -> io::Result<()> {
        let out = self.run(
            "pw-metadata",
            &[
                "-n",
                "default",
                "0",
                &format!("default.configured.{what}"),
                &format!("{{ \"name\": \"{node}\" }}"),
                "Spa:String:JSON",
            ],
        )?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).into_owned(),
            ))
        }
    }

    /// Current default source/sink name as resolved by WirePlumber.
    pub fn default_node(&self, what: &str) -> Option<String> {
        let out = self
            .run(
                "pw-metadata",
                &["-n", "default", "0", &format!("default.{what}")],
            )
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout);
        let i = s.find("\"name\"")?;
        let rest = &s[i + 6..];
        let start = rest.find('"')? + 1;
        let end = start + rest[start..].find('"')?;
        Some(rest[start..end].to_string())
    }

    /// Starts a fake microphone `name` that plays `signal` (mono, 48 kHz) in a loop.
    pub fn fake_mic(&self, name: &str, signal: &[f32]) -> io::Result<FakeMic> {
        let wav = self.dir.path().join(format!("{name}.wav"));
        // long enough for any test; pw-cat does not loop
        let mut long = Vec::with_capacity(signal.len() * 4);
        while long.len() < 48_000 * 120 {
            long.extend_from_slice(signal);
        }
        crate::wav::write_mono(&wav, &long)?;
        let mut m = FakeMic {
            name: name.to_string(),
            wav,
            loopback: None,
            player: None,
        };
        m.plug(self)?;
        Ok(m)
    }

    /// Records `secs` seconds from `target` (a source, or a sink's monitor when `sink` is set).
    /// Returns one vector per channel (stereo).
    pub fn record(&self, target: &str, secs: f32, sink: bool) -> io::Result<Vec<Vec<f32>>> {
        let out = self.dir.path().join(format!(
            "rec-{target}-{}.wav",
            std::process::id() ^ rand_u32()
        ));
        let mut c = self.cmd("pw-record");
        c.args([
            "--target",
            target,
            "--rate",
            "48000",
            "--channels",
            "2",
            "--format",
            "f32",
        ]);
        if sink {
            c.args(["-P", "{ stream.capture.sink = true }"]);
        }
        let mut child = c
            .arg(&out)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_secs_f32(secs));
        kill(&mut child, libc::SIGINT);
        let _ = child.wait();
        crate::wav::read_planar(&out)
    }

    /// Starts a recording in the background; call [`Recording::finish`] to get the audio.
    pub fn start_recording(&self, target: &str) -> io::Result<Recording> {
        let out = self
            .dir
            .path()
            .join(format!("rec-{target}-{}.wav", rand_u32()));
        let child = self
            .cmd("pw-record")
            .args([
                "--target",
                target,
                "--rate",
                "48000",
                "--channels",
                "2",
                "--format",
                "f32",
            ])
            .arg(&out)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Recording { child, path: out })
    }

    /// Starts a daemon binary with `config` (contents of config.toml) against this stack.
    pub fn spawn_micod(&self, bin: &Path, config: &str) -> io::Result<Micod> {
        self.spawn_micod_with(bin, config, &[])
    }

    /// [`AudioStack::spawn_micod`] with extra environment variables.
    pub fn spawn_micod_with(
        &self,
        bin: &Path,
        config: &str,
        env: &[(&str, &str)],
    ) -> io::Result<Micod> {
        let cfg = self.dir.path().join("config/mico/config.toml");
        std::fs::create_dir_all(cfg.parent().expect("has parent"))?;
        std::fs::write(&cfg, config)?;
        let log_path = self
            .dir
            .path()
            .join("logs")
            .join(format!("micod-{}.log", rand_u32()));
        let log = std::fs::File::create(&log_path)?;
        let child = self
            .cmd(bin)
            .envs(env.iter().copied())
            .stdout(log.try_clone()?)
            .stderr(log)
            .stdin(Stdio::null())
            .spawn()?;
        let socket = self.runtime().join("mico/micod.sock");
        let mut m = Micod {
            child: Some(child),
            log: log_path,
            socket,
        };
        if !wait_until(Duration::from_secs(10), || m.socket.exists() || m.exited()) || m.exited() {
            return Err(io::Error::other(format!(
                "micod did not start; log:\n{}",
                m.log()
            )));
        }
        Ok(m)
    }
}

fn rand_u32() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    N.fetch_add(1, Ordering::Relaxed) ^ (std::process::id() << 8)
}

impl Drop for AudioStack {
    fn drop(&mut self) {
        for (_, mut c) in self.servers.drain(..).rev() {
            stop(&mut c, Duration::from_secs(2));
        }
        if std::env::var_os("MICO_KEEP_STACK").is_some() {
            eprintln!("keeping test stack at {}", self.dir.path().display());
            self.dir.disable_cleanup(true);
        }
    }
}

/// A fake microphone: a loopback whose capture side is a sink fed by `pw-cat`, and whose
/// playback side is an `Audio/Source` named like a real mic.
pub struct FakeMic {
    pub name: String,
    wav: PathBuf,
    loopback: Option<Child>,
    player: Option<Child>,
}

impl std::fmt::Debug for FakeMic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeMic")
            .field("name", &self.name)
            .field("plugged", &self.loopback.is_some())
            .finish()
    }
}

impl FakeMic {
    /// Connects the fake mic (again).
    pub fn plug(&mut self, stack: &AudioStack) -> io::Result<()> {
        let feed = format!("{}_feed", self.name);
        let lb = stack
            .cmd("pw-loopback")
            .args(["-n", &format!("{}_loopback", self.name), "-c", "1", "-m", "[ MONO ]"])
            .arg("--capture-props")
            .arg(format!("media.class=Audio/Sink node.name={feed} node.description=\"{feed}\" audio.position=[MONO]"))
            .arg("--playback-props")
            .arg(format!(
                "media.class=Audio/Source node.name={n} node.description=\"Test Mic {n}\" audio.position=[MONO] priority.session=2000",
                n = self.name
            ))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        self.loopback = Some(lb);
        if !stack.wait_node(&feed, Duration::from_secs(5))
            || !stack.wait_node(&self.name, Duration::from_secs(5))
        {
            return Err(io::Error::other("fake mic loopback did not appear"));
        }
        let player = stack
            .cmd("pw-cat")
            .args(["--playback", "--target", &feed])
            .arg(&self.wav)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        self.player = Some(player);
        Ok(())
    }

    /// Disconnects the fake mic (simulates unplugging a USB microphone).
    pub fn unplug(&mut self) {
        if let Some(mut p) = self.player.take() {
            stop(&mut p, Duration::from_secs(1));
        }
        if let Some(mut l) = self.loopback.take() {
            stop(&mut l, Duration::from_secs(1));
        }
    }
}

impl Drop for FakeMic {
    fn drop(&mut self) {
        self.unplug();
    }
}

/// A recording in progress.
pub struct Recording {
    child: Child,
    path: PathBuf,
}

impl std::fmt::Debug for Recording {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recording")
            .field("path", &self.path)
            .finish()
    }
}

impl Recording {
    pub fn finish(mut self) -> io::Result<Vec<Vec<f32>>> {
        kill(&mut self.child, libc::SIGINT);
        let _ = self.child.wait();
        crate::wav::read_planar(&self.path)
    }
}

/// A running daemon.
pub struct Micod {
    child: Option<Child>,
    log: PathBuf,
    pub socket: PathBuf,
}

impl std::fmt::Debug for Micod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Micod")
            .field("socket", &self.socket)
            .finish()
    }
}

impl Micod {
    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(|c| c.id())
    }

    pub fn exited(&mut self) -> bool {
        self.child
            .as_mut()
            .is_none_or(|c| matches!(c.try_wait(), Ok(Some(_))))
    }

    /// Waits for the process to exit and returns its exit code.
    pub fn wait_exit(&mut self, timeout: Duration) -> Option<i32> {
        let c = self.child.as_mut()?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(Some(s)) = c.try_wait() {
                return s.code();
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Graceful stop (SIGTERM).
    pub fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            stop(&mut c, Duration::from_secs(5));
        }
    }

    /// Hard kill (simulates a crash).
    pub fn kill9(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Micod {
    fn drop(&mut self) {
        self.stop();
    }
}
