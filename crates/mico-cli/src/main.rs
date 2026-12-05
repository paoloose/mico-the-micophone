//! `mico`: control the Mico daemon from a terminal, scripts or desktop keyboard shortcuts.
//!
//! Exit codes: 0 ok, 1 error reported by the daemon, 2 usage, 3 daemon not reachable.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use mico_config::Paths;
use mico_ipc::{
    Client, ClientError, ClipInfo, ClipPatch, EffectInfo, EffectStatus, Event, MuteTarget,
    ParamKind, PluginList, Request, Response, RetriggerName, RouteName, Status, Switch, Target,
    Topic,
};

const CLIENT: &str = concat!("mico-cli/", env!("CARGO_PKG_VERSION"));

#[derive(Parser, Debug)]
#[command(
    name = "mico",
    version,
    about = "Control Mico the Micophone: a virtual microphone with a soundboard"
)]
struct Cli {
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Do not start the daemon automatically.
    #[arg(long, global = true)]
    no_start: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Play a clip (by name, id or unique prefix).
    Play {
        clip: String,
        /// Extra gain in dB for this play.
        #[arg(long, allow_hyphen_values = true)]
        gain: Option<f32>,
        #[arg(long, value_enum)]
        route: Option<RouteArg>,
    },
    /// Stop a clip, or every clip when none is given.
    Stop { clip: Option<String> },
    /// List clips in the library.
    #[command(alias = "ls")]
    List,
    /// Import audio files into the library.
    Import {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Name for the clip (only with a single file).
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a clip from the library.
    #[command(alias = "rm")]
    Remove { clip: String },
    /// Change a clip's settings.
    Set {
        clip: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        gain: Option<f32>,
        #[arg(long, value_enum)]
        route: Option<RouteArg>,
        #[arg(long, value_enum)]
        retrigger: Option<RetriggerArg>,
        /// Hotkey such as "Ctrl+Alt+1"; empty string clears it.
        #[arg(long)]
        hotkey: Option<String>,
        /// Pad colour such as "#ff8800"; empty string clears it.
        #[arg(long)]
        color: Option<String>,
    },
    /// Show or set a level in dB (mic, clips, clips-to-monitor, mic-to-monitor, master, monitor).
    Level {
        target: Option<String>,
        /// Level in dB, or "off".
        #[arg(allow_hyphen_values = true)]
        db: Option<String>,
    },
    /// Mute mic, clips or monitor (on, off or toggle; default toggle).
    Mute {
        #[arg(value_enum)]
        target: MuteArg,
        #[arg(value_enum, default_value = "toggle")]
        state: SwitchArg,
    },
    /// Unmute mic, clips or monitor.
    Unmute {
        #[arg(value_enum)]
        target: MuteArg,
    },
    /// List audio devices.
    Devices,
    /// Choose the real microphone: a device name, "default" or "none".
    Mic { device: String },
    /// Choose where you hear clips: a device name, "default" or "none".
    Monitor { device: String },
    /// Show the daemon state.
    Status,
    /// Print events as they happen (meters with --meters).
    Watch {
        #[arg(long)]
        meters: bool,
    },
    /// List installed effect plugins (CLAP, LV2, LADSPA).
    Plugins {
        /// Only plugins whose name contains this.
        query: Option<String>,
        /// Look for newly installed plugins first.
        #[arg(long)]
        rescan: bool,
        /// Also list plugins Mico cannot use, with the reason.
        #[arg(long)]
        all: bool,
    },
    /// Effects on your microphone (list them when no action is given).
    Fx {
        #[command(subcommand)]
        action: Option<FxCmd>,
    },
    /// Diagnose problems (a checklist; --report writes everything to one file for a bug report).
    Doctor {
        /// Write a full report (checks, settings, recent log, sound-server state) to FILE.
        #[arg(long, value_name = "FILE", num_args = 0..=1, default_missing_value = "")]
        report: Option<PathBuf>,
    },
    /// Show the daemon's log.
    Logs {
        /// Keep printing new lines.
        #[arg(short, long)]
        follow: bool,
        /// How many lines to show.
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
    },
    /// Debugging tools.
    Debug {
        #[command(subcommand)]
        action: DebugCmd,
    },
    /// Start, stop or restart the daemon.
    Daemon {
        #[arg(value_enum)]
        action: DaemonAction,
    },
}

#[derive(Subcommand, Debug)]
enum DebugCmd {
    /// Change what the daemon logs while it runs: error, warn, info, debug, trace, or a filter
    /// such as "info,mico_fx=debug".
    Level { filter: String },
    /// Record what the call hears (Mico Mic) to a WAV file and measure it.
    Record {
        /// Seconds to record.
        #[arg(long, default_value_t = 5.0)]
        secs: f32,
        /// Output file (default: mico-mic-<time>.wav).
        file: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
enum FxCmd {
    /// List effects and their controls.
    #[command(alias = "ls")]
    List,
    /// Add an effect at the end of the chain (plugin name or reference, see `mico plugins`).
    Add { plugin: String },
    /// Remove an effect (by name or id).
    #[command(alias = "rm")]
    Remove { effect: String },
    /// Turn an effect on.
    On { effect: String },
    /// Turn an effect off (bypass).
    Off { effect: String },
    /// Set a control: `mico fx set input-sensitivity threshold -45`.
    Set {
        effect: String,
        key: String,
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Move an effect to a position (1 = first).
    Move { effect: String, position: usize },
    /// Keep the mic open and show the level at each effect until Ctrl+C.
    Test,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum RouteArg {
    Both,
    Mic,
    Monitor,
}

impl From<RouteArg> for RouteName {
    fn from(r: RouteArg) -> Self {
        match r {
            RouteArg::Both => RouteName::Both,
            RouteArg::Mic => RouteName::Mic,
            RouteArg::Monitor => RouteName::Monitor,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum RetriggerArg {
    Restart,
    Overlap,
    Toggle,
}

impl From<RetriggerArg> for RetriggerName {
    fn from(r: RetriggerArg) -> Self {
        match r {
            RetriggerArg::Restart => RetriggerName::Restart,
            RetriggerArg::Overlap => RetriggerName::Overlap,
            RetriggerArg::Toggle => RetriggerName::Toggle,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum MuteArg {
    Mic,
    Clips,
    Monitor,
}

impl From<MuteArg> for MuteTarget {
    fn from(m: MuteArg) -> Self {
        match m {
            MuteArg::Mic => MuteTarget::Mic,
            MuteArg::Clips => MuteTarget::Clips,
            MuteArg::Monitor => MuteTarget::Monitor,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SwitchArg {
    On,
    Off,
    Toggle,
}

impl From<SwitchArg> for Switch {
    fn from(s: SwitchArg) -> Self {
        match s {
            SwitchArg::On => Switch::On,
            SwitchArg::Off => Switch::Off,
            SwitchArg::Toggle => Switch::Toggle,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum DaemonAction {
    Start,
    Stop,
    Restart,
}

enum Failure {
    Daemon(String),
    Unreachable(String),
    Usage(String),
}

impl From<ClientError> for Failure {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::NotRunning(_) | ClientError::Closed => Failure::Unreachable(e.to_string()),
            e => Failure::Daemon(e.to_string()),
        }
    }
}

type Res<T> = Result<T, Failure>;

fn fmt_db(db: f32) -> String {
    if db.is_finite() {
        format!("{db:+.1} dB")
    } else {
        "off".into()
    }
}

/// Finds `micod`: next to this executable, else on PATH.
fn micod_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("micod")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("micod"))
}

fn has_user_unit() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "cat", "mico.service"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn start_daemon(socket: &Path) -> Res<()> {
    if has_user_unit() {
        let ok = std::process::Command::new("systemctl")
            .args(["--user", "start", "mico.service"])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return Err(Failure::Unreachable(
                "systemctl --user start mico.service failed".into(),
            ));
        }
    } else {
        use std::os::unix::process::CommandExt;
        let mut cmd = std::process::Command::new(micod_path());
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        cmd.spawn()
            .map_err(|e| Failure::Unreachable(format!("cannot start micod: {e}")))?;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if Client::connect(socket, CLIENT).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(Failure::Unreachable(
        "micod did not start within 5 s (see `journalctl --user -u mico` or run `micod`)".into(),
    ))
}

fn connect(paths: &Paths, autostart: bool) -> Res<Client> {
    match Client::connect(&paths.socket(), CLIENT) {
        Ok(c) => Ok(c),
        Err(ClientError::NotRunning(_)) if autostart => {
            start_daemon(&paths.socket())?;
            Ok(Client::connect(&paths.socket(), CLIENT)?)
        }
        Err(e) => Err(e.into()),
    }
}

fn fmt_value(p: &mico_ipc::ParamInfo, v: f32) -> String {
    match p.kind {
        ParamKind::Toggle => (if v >= 0.5 { "on" } else { "off" }).into(),
        ParamKind::Enum => p
            .choices
            .get((v - p.min).round().max(0.0) as usize)
            .cloned()
            .unwrap_or_else(|| format!("{v:.0}")),
        ParamKind::Int => format!("{v:.0}{}", unit(p)),
        ParamKind::Float => format!("{v:.1}{}", unit(p)),
    }
}

fn unit(p: &mico_ipc::ParamInfo) -> String {
    if p.unit.is_empty() {
        String::new()
    } else {
        format!(" {}", p.unit)
    }
}

fn print_effects(effects: &[EffectInfo]) {
    if effects.is_empty() {
        println!("No effects. Add one with: mico fx add <plugin>   (see: mico plugins)");
        return;
    }
    for (i, e) in effects.iter().enumerate() {
        let status = match &e.status {
            EffectStatus::Running => String::new(),
            EffectStatus::Starting => "  (starting)".into(),
            EffectStatus::Restarting => "  (restarting; mic passes through unprocessed)".into(),
            EffectStatus::Failed { reason } => format!("  (failed: {reason})"),
            EffectStatus::Missing => "  (plugin not installed)".into(),
        };
        println!(
            "{}. {} [{}]{status}   id {}",
            i + 1,
            e.name,
            if e.enabled { "on" } else { "off" },
            e.id
        );
        for (p, v) in e.params.iter().zip(&e.values) {
            println!("     {} = {}   (key {})", p.name, fmt_value(p, *v), p.key);
        }
    }
}

fn print_plugins(l: &PluginList, query: Option<&str>, all: bool) {
    let q = query.map(str::to_lowercase);
    let shown: Vec<_> = l
        .plugins
        .iter()
        .filter(|p| all || p.unsupported.is_none())
        .filter(|p| q.as_ref().is_none_or(|q| p.name.to_lowercase().contains(q)))
        .collect();
    if shown.is_empty() {
        println!("No plugins found.");
    }
    let w = shown.iter().map(|p| p.name.len()).max().unwrap_or(4);
    for p in &shown {
        let extra = p
            .unsupported
            .as_ref()
            .map_or(String::new(), |r| format!("  (cannot use: {r})"));
        println!(
            "{:w$}  {:6}  {}{extra}",
            p.name,
            p.format.label(),
            p.reference
        );
    }
    for (f, why) in &l.unavailable {
        println!("⚠ {f}: {why}");
    }
    if !l.problems.is_empty() {
        println!(
            "⚠ {} file(s) could not be scanned (see `mico plugins --json`)",
            l.problems.len()
        );
    }
    if l.scanning {
        println!("… still scanning");
    }
}

/// Parses "on"/"off"/numbers for `mico fx set`.
fn parse_value(s: &str) -> Res<f32> {
    match s.to_ascii_lowercase().as_str() {
        "on" | "yes" | "true" => Ok(1.0),
        "off" | "no" | "false" => Ok(0.0),
        v => v
            .trim_end_matches("db")
            .trim()
            .parse()
            .map_err(|_| Failure::Usage(format!("'{s}' is not a number, on or off"))),
    }
}

fn print_json(v: &impl serde::Serialize) {
    println!("{}", serde_json::to_string_pretty(v).expect("serialisable"));
}

fn print_clips(clips: &[ClipInfo]) {
    if clips.is_empty() {
        println!("No clips yet. Add some with: mico import <file>");
        return;
    }
    let w = clips.iter().map(|c| c.name.len()).max().unwrap_or(4).max(4);
    for c in clips {
        let state = if c.playing {
            "▶ playing".to_string()
        } else if let Some(e) = &c.error {
            format!("✗ {e}")
        } else if !c.loaded {
            "… loading".to_string()
        } else {
            String::new()
        };
        println!(
            "{:w$}  {:>6.1}s  {:>8}  {:7}  {:8}  {:12}  {}",
            c.name,
            c.duration_secs,
            fmt_db(c.gain_db),
            format!("{:?}", c.route).to_lowercase(),
            format!("{:?}", c.retrigger).to_lowercase(),
            c.hotkey.as_deref().unwrap_or("-"),
            state,
        );
    }
}

fn print_status(s: &Status) {
    println!(
        "Virtual mic:  {}  ({} app(s) using it)",
        s.virtual_mic, s.consumers
    );
    println!(
        "Microphone:   {}{}",
        s.mic
            .as_ref()
            .map_or("none".into(), |d| d.description.clone()),
        if s.mic_muted { "  [MUTED]" } else { "" }
    );
    println!(
        "Monitor:      {}{}",
        s.monitor
            .as_ref()
            .map_or("none".into(), |d| d.description.clone()),
        if s.monitor_muted { "  [MUTED]" } else { "" }
    );
    println!("Backend:      {} ({})", s.backend, s.server);
    println!("Latency:      {:.1} ms", s.latency_ms);
    for l in &s.levels {
        let muted = match l.target {
            Target::Mic => s.mic_muted,
            Target::ClipsToMic | Target::ClipsToMonitor => s.clips_muted,
            Target::Monitor => s.monitor_muted,
            _ => false,
        };
        println!(
            "  {:17} {}{}",
            l.target.key(),
            fmt_db(l.db),
            if muted { "  [muted]" } else { "" }
        );
    }
    if !s.playing.is_empty() {
        println!("Playing:      {} clip(s)", s.playing.len());
    }
    for w in &s.warnings {
        println!("⚠ {w}");
    }
}

fn run(cli: Cli) -> Res<()> {
    let paths = Paths::from_env();
    let autostart = !cli.no_start;
    let json = cli.json;
    match cli.cmd {
        Cmd::Daemon { action } => return daemon(&paths, action),
        Cmd::Doctor { report } => return doctor(&paths, json, report),
        Cmd::Logs { follow, lines } => return logs(&paths, follow, lines),
        Cmd::Debug {
            action: DebugCmd::Record { secs, file },
        } => return record(secs, file, json),
        _ => {}
    }
    let mut c = connect(&paths, autostart)?;
    let req = |c: &mut Client, r: Request| -> Res<Response> { Ok(c.request(r)?) };
    match cli.cmd {
        Cmd::Play { clip, gain, route } => {
            req(
                &mut c,
                Request::Play {
                    clip,
                    gain_db: gain,
                    route: route.map(Into::into),
                },
            )?;
        }
        Cmd::Stop { clip } => {
            req(
                &mut c,
                clip.map_or(Request::StopAll, |clip| Request::Stop { clip }),
            )?;
        }
        Cmd::List => {
            if let Response::Clips { clips } = req(&mut c, Request::ListClips)? {
                if json {
                    print_json(&clips)
                } else {
                    print_clips(&clips)
                }
            }
        }
        Cmd::Import { files, name } => {
            if name.is_some() && files.len() > 1 {
                return Err(Failure::Usage(
                    "--name can only be used with a single file".into(),
                ));
            }
            c.set_timeout(Some(Duration::from_secs(120)))?;
            let mut failed = 0;
            for f in files {
                let abs = std::fs::canonicalize(&f).unwrap_or(f.clone());
                match c.request(Request::ImportClip {
                    path: abs.display().to_string(),
                    name: name.clone(),
                }) {
                    Ok(Response::Clip(info)) => {
                        if json {
                            print_json(&info)
                        } else {
                            println!("Imported '{}' ({:.1} s)", info.name, info.duration_secs)
                        }
                    }
                    Ok(_) => {}
                    Err(e) => {
                        failed += 1;
                        eprintln!("mico: {}: {e}", f.display());
                    }
                }
            }
            if failed > 0 {
                return Err(Failure::Daemon(format!(
                    "{failed} file(s) could not be imported"
                )));
            }
        }
        Cmd::Remove { clip } => {
            req(&mut c, Request::RemoveClip { clip })?;
        }
        Cmd::Set {
            clip,
            name,
            gain,
            route,
            retrigger,
            hotkey,
            color,
        } => {
            let opt = |s: Option<String>| s.map(|v| if v.is_empty() { None } else { Some(v) });
            let patch = ClipPatch {
                name,
                gain_db: gain,
                route: route.map(Into::into),
                retrigger: retrigger.map(Into::into),
                hotkey: opt(hotkey),
                color: opt(color),
            };
            if let Response::Clip(info) = req(&mut c, Request::UpdateClip { clip, patch })? {
                if json {
                    print_json(&info)
                } else {
                    print_clips(&[info])
                }
            }
        }
        Cmd::Level { target, db } => match (target, db) {
            (Some(t), Some(db)) => {
                let target = Target::parse(&t)
                    .ok_or_else(|| Failure::Usage(format!("unknown level '{t}'")))?;
                let db = if db == "off" {
                    f32::NEG_INFINITY
                } else {
                    db.trim_end_matches("dB")
                        .trim()
                        .parse::<f32>()
                        .map_err(|_| Failure::Usage(format!("'{db}' is not a number")))?
                };
                req(&mut c, Request::SetLevel { target, db })?;
            }
            (t, None) => {
                if let Response::Status(s) = req(&mut c, Request::Status)? {
                    let wanted = t.as_deref().map(|t| {
                        Target::parse(t)
                            .ok_or_else(|| Failure::Usage(format!("unknown level '{t}'")))
                    });
                    let wanted = wanted.transpose()?;
                    for l in s
                        .levels
                        .iter()
                        .filter(|l| wanted.is_none_or(|w| w == l.target))
                    {
                        if json {
                            print_json(l)
                        } else {
                            println!("{:17} {}", l.target.key(), fmt_db(l.db))
                        }
                    }
                }
            }
            (None, Some(_)) => unreachable!("clap fills positionals in order"),
        },
        Cmd::Mute { target, state } => {
            req(
                &mut c,
                Request::SetMute {
                    target: target.into(),
                    state: state.into(),
                },
            )?;
        }
        Cmd::Unmute { target } => {
            req(
                &mut c,
                Request::SetMute {
                    target: target.into(),
                    state: Switch::Off,
                },
            )?;
        }
        Cmd::Devices => {
            if let Response::Devices { devices } = req(&mut c, Request::ListDevices)? {
                if json {
                    print_json(&devices);
                } else {
                    for class in ["source", "sink"] {
                        println!(
                            "{}:",
                            if class == "source" {
                                "Microphones"
                            } else {
                                "Outputs"
                            }
                        );
                        for d in devices.iter().filter(|d| d.class == class) {
                            println!(
                                "  {} {}{}\n      {}",
                                if d.is_default { "*" } else { " " },
                                d.description,
                                if d.is_bluetooth() {
                                    "  (Bluetooth)"
                                } else {
                                    ""
                                },
                                d.name
                            );
                        }
                    }
                }
            }
        }
        Cmd::Mic { device } => {
            req(&mut c, Request::SetMic { device })?;
        }
        Cmd::Monitor { device } => {
            req(&mut c, Request::SetMonitor { device })?;
        }
        Cmd::Status => {
            if let Response::Status(s) = req(&mut c, Request::Status)? {
                if json {
                    print_json(&s)
                } else {
                    print_status(&s)
                }
            }
        }
        Cmd::Watch { meters } => {
            let mut topics = vec![Topic::State, Topic::Voices];
            if meters {
                topics.push(Topic::Meters);
            }
            req(&mut c, Request::Subscribe { topics })?;
            loop {
                match c.next_event(None)? {
                    Some(e) if json => {
                        println!("{}", serde_json::to_string(&e).unwrap_or_default())
                    }
                    Some(Event::Meters(m)) => println!(
                        "mic {:>6.1}  clips {:>6.1}  out {:>6.1}  monitor {:>6.1}  limiter {:>5.1} dB",
                        m.mic.peak, m.clips.peak, m.output.peak, m.monitor.peak, m.limiter_gr_db
                    ),
                    Some(Event::ClipStarted { clip }) => println!("▶ {clip}"),
                    Some(Event::ClipEnded { clip }) => println!("■ {clip}"),
                    Some(Event::Status(s)) => println!(
                        "status: mic {:?}, {} consumer(s)",
                        s.mic.map(|d| d.description),
                        s.consumers
                    ),
                    Some(other) => println!("{other:?}"),
                    None => {}
                }
            }
        }
        Cmd::Plugins { query, rescan, all } => {
            if rescan {
                req(
                    &mut c,
                    Request::Subscribe {
                        topics: vec![Topic::State],
                    },
                )?;
                req(&mut c, Request::RescanPlugins)?;
                let deadline = Instant::now() + Duration::from_secs(120);
                while Instant::now() < deadline {
                    if let Some(Event::PluginsScanned) =
                        c.next_event(Some(Duration::from_secs(1)))?
                    {
                        break;
                    }
                }
            }
            if let Response::Plugins(l) = req(&mut c, Request::ListPlugins)? {
                if json {
                    print_json(&l)
                } else {
                    print_plugins(&l, query.as_deref(), all)
                }
            }
        }
        Cmd::Fx { action } => {
            let action = action.unwrap_or(FxCmd::List);
            let r = match action {
                FxCmd::List => req(&mut c, Request::ListEffects)?,
                FxCmd::Add { plugin } => req(&mut c, Request::AddEffect { plugin })?,
                FxCmd::Remove { effect } => req(&mut c, Request::RemoveEffect { effect })?,
                FxCmd::On { effect } => {
                    req(&mut c, Request::SetEffectEnabled { effect, on: true })?
                }
                FxCmd::Off { effect } => {
                    req(&mut c, Request::SetEffectEnabled { effect, on: false })?
                }
                FxCmd::Set { effect, key, value } => {
                    let value = parse_value(&value)?;
                    req(&mut c, Request::SetEffectParam { effect, key, value })?
                }
                FxCmd::Move { effect, position } => req(
                    &mut c,
                    Request::MoveEffect {
                        effect,
                        to: position.saturating_sub(1),
                    },
                )?,
                FxCmd::Test => {
                    req(&mut c, Request::HoldMic { on: true })?;
                    let names: std::collections::HashMap<String, String> =
                        match req(&mut c, Request::ListEffects)? {
                            Response::Effects { effects } => {
                                effects.into_iter().map(|e| (e.id, e.name)).collect()
                            }
                            _ => Default::default(),
                        };
                    req(
                        &mut c,
                        Request::Subscribe {
                            topics: vec![Topic::Meters],
                        },
                    )?;
                    eprintln!("Mic held open; Ctrl+C to stop.");
                    loop {
                        if let Some(Event::Meters(m)) = c.next_event(None)? {
                            if json {
                                println!(
                                    "{}",
                                    serde_json::to_string(&m.effects).unwrap_or_default()
                                );
                                continue;
                            }
                            let mut line = format!("mic {:>6.1} dB", m.mic.rms);
                            for e in &m.effects {
                                let name = names.get(&e.id).map_or(e.id.as_str(), String::as_str);
                                line.push_str(&format!("   {name}: in {:>6.1} dB", e.input_rms));
                            }
                            line.push_str(&format!("   out {:>6.1} dB", m.output.rms));
                            println!("{line}");
                        }
                    }
                }
            };
            match r {
                Response::Effect(e) => {
                    if json {
                        print_json(&e)
                    } else {
                        print_effects(std::slice::from_ref(&e))
                    }
                }
                Response::Effects { effects } => {
                    if json {
                        print_json(&effects)
                    } else {
                        print_effects(&effects)
                    }
                }
                _ => {}
            }
        }
        Cmd::Debug {
            action: DebugCmd::Level { filter },
        } => {
            req(&mut c, Request::SetLogLevel { filter })?;
            println!("Log level changed. See it with: mico logs -f");
        }
        Cmd::Daemon { .. }
        | Cmd::Doctor { .. }
        | Cmd::Logs { .. }
        | Cmd::Debug {
            action: DebugCmd::Record { .. },
        } => unreachable!("handled above"),
    }
    Ok(())
}

fn daemon(paths: &Paths, action: DaemonAction) -> Res<()> {
    let stop = || -> Res<bool> {
        match Client::connect(&paths.socket(), CLIENT) {
            Ok(mut c) => {
                let _ = c.request(Request::Shutdown);
                let deadline = Instant::now() + Duration::from_secs(5);
                while paths.socket().exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Ok(true)
            }
            Err(ClientError::NotRunning(_)) => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    match action {
        DaemonAction::Start => {
            if Client::connect(&paths.socket(), CLIENT).is_ok() {
                println!("micod is already running");
                return Ok(());
            }
            start_daemon(&paths.socket())?;
            println!("micod started");
        }
        DaemonAction::Stop => {
            if stop()? {
                println!("micod stopped")
            } else {
                println!("micod is not running")
            }
        }
        DaemonAction::Restart => {
            stop()?;
            start_daemon(&paths.socket())?;
            println!("micod restarted");
        }
    }
    Ok(())
}

fn launcher_backend() -> String {
    match std::process::Command::new(micod_path())
        .arg("--print-backend")
        .output()
    {
        Ok(o) => String::from_utf8_lossy(if o.status.success() {
            &o.stdout
        } else {
            &o.stderr
        })
        .trim()
        .to_string(),
        Err(e) => format!("cannot run micod: {e}"),
    }
}

fn daemon_report(paths: &Paths) -> Option<serde_json::Value> {
    let mut c = Client::connect(&paths.socket(), CLIENT).ok()?;
    match c.request(Request::Doctor).ok()? {
        Response::Doctor { report } => Some(report),
        _ => None,
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Output of a command, or why it could not run (for reports).
fn capture(prog: &str, args: &[&str]) -> String {
    match std::process::Command::new(prog).args(args).output() {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            s
        }
        Err(e) => format!("({prog} not available: {e})\n"),
    }
}

fn tail_lines(path: &Path, n: usize) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| l.to_string())
        .collect()
}

fn doctor(paths: &Paths, json: bool, report_file: Option<PathBuf>) -> Res<()> {
    let backend = launcher_backend();
    let report = daemon_report(paths);
    if let Some(file) = report_file {
        let file = if file.as_os_str().is_empty() {
            PathBuf::from(format!("mico-report-{}.txt", now_secs()))
        } else {
            file
        };
        let mut out = String::new();
        let section = |out: &mut String, title: &str, body: &str| {
            out.push_str(&format!("\n===== {title} =====\n{body}\n"));
        };
        out.push_str(&format!(
            "Mico the Micophone report\nmico {}\ntime (unix) {}\n",
            env!("CARGO_PKG_VERSION"),
            now_secs()
        ));
        section(&mut out, "system", &capture("uname", &["-srmo"]));
        section(&mut out, "backend choice", &backend);
        section(
            &mut out,
            "daemon",
            &report.as_ref().map_or("not running".into(), |r| {
                serde_json::to_string_pretty(r).unwrap_or_default()
            }),
        );
        section(
            &mut out,
            "config.toml",
            &std::fs::read_to_string(&paths.config_file).unwrap_or_else(|e| format!("({e})")),
        );
        section(
            &mut out,
            "log (last 300 lines)",
            &tail_lines(&paths.log_file(), 300).join("\n"),
        );
        section(&mut out, "wpctl status", &capture("wpctl", &["status"]));
        section(
            &mut out,
            "pactl sources",
            &capture("pactl", &["list", "short", "sources"]),
        );
        std::fs::write(&file, out)
            .map_err(|e| Failure::Daemon(format!("cannot write {}: {e}", file.display())))?;
        println!(
            "Report written to {}\nIt contains your device names and settings; read it before sharing it.",
            file.display()
        );
        return Ok(());
    }
    if json {
        print_json(&serde_json::json!({ "launcher": backend, "daemon": report }));
        return Ok(());
    }
    println!("Backend: {backend}");
    let Some(r) = report else {
        println!("✗ Daemon: not running (start it with `mico daemon start`; see `mico logs`)");
        return Ok(());
    };
    println!(
        "✓ Daemon: running, version {}, up {} s",
        r["daemon_version"].as_str().unwrap_or("?"),
        r["uptime_secs"]
    );
    let mut problems = 0;
    for c in r["checks"].as_array().into_iter().flatten() {
        let mark = match c["level"].as_str() {
            Some("ok") => "✓",
            Some("warn") => {
                problems += 1;
                "!"
            }
            _ => {
                problems += 1;
                "✗"
            }
        };
        println!(
            "{mark} {}: {}",
            c["what"].as_str().unwrap_or("?"),
            c["detail"].as_str().unwrap_or("")
        );
    }
    if let Some(log) = r["log_file"].as_str() {
        println!("  Log: {log}  (mico logs -f)");
    }
    if problems == 0 {
        println!("No problems found.");
    }
    Ok(())
}

fn logs(paths: &Paths, follow: bool, n: usize) -> Res<()> {
    let p = paths.log_file();
    if !p.exists() {
        println!(
            "No log yet ({}). It appears once the daemon has run.",
            p.display()
        );
        return Ok(());
    }
    for l in tail_lines(&p, n) {
        println!("{l}");
    }
    if !follow {
        return Ok(());
    }
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(&p).map_err(|e| Failure::Daemon(e.to_string()))?;
    let mut pos = f.seek(SeekFrom::End(0)).unwrap_or(0);
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let len = std::fs::metadata(&p).map_or(0, |m| m.len());
        if len < pos {
            // rotated or truncated
            f = std::fs::File::open(&p).map_err(|e| Failure::Daemon(e.to_string()))?;
            pos = 0;
        }
        let _ = f.seek(SeekFrom::Start(pos));
        let mut buf = String::new();
        if f.read_to_string(&mut buf).is_ok() && !buf.is_empty() {
            print!("{buf}");
            pos += buf.len() as u64;
        }
    }
}

fn db(x: f64) -> f64 {
    if x <= 1e-10 {
        f64::NEG_INFINITY
    } else {
        20.0 * x.log10()
    }
}

/// Records Mico Mic with pw-record (or parecord) and prints levels and dropouts.
fn record(secs: f32, file: Option<PathBuf>, json: bool) -> Res<()> {
    let file = file.unwrap_or_else(|| PathBuf::from(format!("mico-mic-{}.wav", now_secs())));
    let mut child = std::process::Command::new("pw-record")
        .args([
            "--target",
            "mico_mic",
            "--rate",
            "48000",
            "--channels",
            "2",
            "--format",
            "f32",
        ])
        .arg(&file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .or_else(|_| {
            std::process::Command::new("parecord")
                .args([
                    "--device=mico_mic",
                    "--rate=48000",
                    "--channels=2",
                    "--format=float32le",
                    "--file-format=wav",
                ])
                .arg(&file)
                .stderr(std::process::Stdio::piped())
                .spawn()
        })
        .map_err(|e| Failure::Daemon(format!("need pw-record or parecord: {e}")))?;
    if !json {
        eprintln!("Recording Mico Mic for {secs} s…");
    }
    std::thread::sleep(Duration::from_secs_f32(secs.max(0.5)));
    // stop our own recorder politely so it finishes the WAV header
    // SAFETY: kill(2) on the PID of the child we just spawned.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let _ = child.wait();
    let mut r = hound::WavReader::open(&file)
        .map_err(|e| Failure::Daemon(format!("recording failed ({e}); is Mico running?")))?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .filter_map(Result::ok)
                .map(|v| v as f32 / scale)
                .collect()
        }
    };
    let frames = samples.len() / ch;
    let mut stats = Vec::new();
    for c in 0..ch {
        let x: Vec<f32> = samples.iter().skip(c).step_by(ch).copied().collect();
        let peak = x.iter().fold(0f32, |m, v| m.max(v.abs())) as f64;
        let rms =
            (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len().max(1) as f64).sqrt();
        // gaps: ≥ 2 ms of exact digital silence between sound (leading silence is the mic
        // opening, trailing silence the recorder stopping; neither counts)
        let mut gaps = 0;
        let first = x.iter().position(|v| *v != 0.0);
        let last = x.iter().rposition(|v| *v != 0.0);
        if let (Some(a), Some(b)) = (first, last) {
            let mut run = 0;
            for v in &x[a..=b] {
                if *v == 0.0 {
                    run += 1;
                } else {
                    if run >= 96 {
                        gaps += 1;
                    }
                    run = 0;
                }
            }
        }
        let lead_ms = first.map_or(0.0, |a| a as f64 * 1000.0 / spec.sample_rate as f64);
        stats.push(serde_json::json!({
            "channel": c, "peak_dbfs": db(peak), "rms_dbfs": db(rms), "silent_gaps": gaps,
            "leading_silence_ms": lead_ms
        }));
    }
    if json {
        print_json(&serde_json::json!({
            "file": file, "seconds": frames as f64 / spec.sample_rate as f64,
            "sample_rate": spec.sample_rate, "channels": stats
        }));
        return Ok(());
    }
    println!(
        "{}: {:.1} s, {} Hz, {} channel(s)",
        file.display(),
        frames as f64 / spec.sample_rate as f64,
        spec.sample_rate,
        ch
    );
    for s in &stats {
        let peak = s["peak_dbfs"].as_f64().unwrap_or(f64::NEG_INFINITY);
        let rms = s["rms_dbfs"].as_f64().unwrap_or(f64::NEG_INFINITY);
        let note = if !peak.is_finite() || peak < -90.0 {
            "  (silent)".to_string()
        } else if s["silent_gaps"].as_u64().unwrap_or(0) > 0 {
            format!(
                "  ({} silent gap(s): dropouts, or a gate closing)",
                s["silent_gaps"]
            )
        } else {
            String::new()
        };
        println!(
            "  channel {}: peak {peak:.1} dBFS, rms {rms:.1} dBFS{note}",
            s["channel"]
        );
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure::Daemon(m)) => {
            eprintln!("mico: {m}");
            ExitCode::from(1)
        }
        Err(Failure::Usage(m)) => {
            eprintln!("mico: {m}");
            ExitCode::from(2)
        }
        Err(Failure::Unreachable(m)) => {
            eprintln!("mico: {m}");
            ExitCode::from(3)
        }
    }
}
