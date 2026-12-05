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
    /// Diagnose problems.
    Doctor,
    /// Start, stop or restart the daemon.
    Daemon {
        #[arg(value_enum)]
        action: DaemonAction,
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
        Cmd::Doctor => return doctor(&paths, json),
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
        Cmd::Daemon { .. } | Cmd::Doctor => unreachable!("handled above"),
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

fn doctor(paths: &Paths, json: bool) -> Res<()> {
    let launcher = std::process::Command::new(micod_path())
        .arg("--print-backend")
        .output();
    let backend = match &launcher {
        Ok(o) => String::from_utf8_lossy(if o.status.success() {
            &o.stdout
        } else {
            &o.stderr
        })
        .trim()
        .to_string(),
        Err(e) => format!("cannot run micod: {e}"),
    };
    let report = match Client::connect(&paths.socket(), CLIENT) {
        Ok(mut c) => match c.request(Request::Doctor)? {
            Response::Doctor { report } => Some(report),
            _ => None,
        },
        Err(_) => None,
    };
    if json {
        print_json(&serde_json::json!({ "launcher": backend, "daemon": report }));
        return Ok(());
    }
    println!("Backend choice: {backend}");
    match report {
        None => println!("Daemon: not running (start it with `mico daemon start`)"),
        Some(r) => {
            println!(
                "Daemon: running, version {}",
                r["daemon_version"].as_str().unwrap_or("?")
            );
            println!("Sound server: {}", r["server"].as_str().unwrap_or("?"));
            println!("Virtual mic: {}", r["virtual_mic"].as_str().unwrap_or("?"));
            println!(
                "Microphone: {}",
                r["mic"]["description"].as_str().unwrap_or("none")
            );
            println!(
                "Monitor: {}",
                r["monitor"]["description"].as_str().unwrap_or("none")
            );
            println!(
                "Clips: {}/{} loaded",
                r["clips"]["loaded"], r["clips"]["total"]
            );
            if let Some(ws) = r["warnings"].as_array() {
                for w in ws {
                    println!("⚠ {}", w.as_str().unwrap_or_default());
                }
                if ws.is_empty() {
                    println!("No problems found.");
                }
            }
        }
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
