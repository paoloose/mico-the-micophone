//! `mico`: control the Mico daemon from a terminal, scripts or desktop keyboard shortcuts.
//!
//! Exit codes: 0 ok, 1 error reported by the daemon, 2 usage, 3 daemon not reachable.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use clap::Parser;

mod args;
mod download;
mod playback;
use args::*;
use mico_config::Paths;
use mico_ipc::{
    Client, ClientError, ClipInfo, ClipPatch, EffectInfo, EffectStatus, Event, ParamKind,
    PluginList, Request, Response, Status, Switch, Target, Topic,
};

const CLIENT: &str = concat!("mico-cli/", env!("CARGO_PKG_VERSION"));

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
        .and_then(|p| {
            p.parent()
                .map(|d| d.join(format!("micod{}", std::env::consts::EXE_SUFFIX)))
        })
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("micod"))
}

fn has_user_unit() -> bool {
    if cfg!(windows) {
        return false;
    }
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
        let mut cmd = std::process::Command::new(micod_path());
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        // detached, without a console window
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0000_0008 | 0x0000_0200 | 0x0800_0000);
        }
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
        "micod did not start within 5 s (see `mico logs`, or run `micod` to watch it start)".into(),
    ))
}

fn connect(paths: &Paths, autostart: bool) -> Res<Client> {
    match Client::connect(&paths.socket(), CLIENT) {
        Ok(c) => Ok(c),
        Err(ClientError::NotRunning(_)) if autostart => {
            start_daemon(&paths.socket())?;
            Ok(Client::connect(&paths.socket(), CLIENT)?)
        }
        Err(ClientError::Incompatible(why)) if autostart => {
            replace_daemon(&paths.socket(), &why)?;
            Ok(Client::connect(&paths.socket(), CLIENT)?)
        }
        Err(e) => Err(e.into()),
    }
}

/// Stops a daemon of another version (it cannot serve this client) and starts this one.
fn replace_daemon(socket: &Path, why: &str) -> Res<()> {
    eprintln!("mico: replacing the running Mico daemon of another version ({why})");
    stop_any_daemon(socket)?;
    start_daemon(socket)
}

/// Asks any daemon on `socket` to stop, whatever its version, and waits until it is gone.
/// Returns whether one was running.
fn stop_any_daemon(socket: &Path) -> Res<bool> {
    match mico_ipc::client::shutdown(socket) {
        Ok(()) => {}
        Err(ClientError::NotRunning(_)) => return Ok(false),
        Err(e) => return Err(e.into()),
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if matches!(
            Client::connect(socket, CLIENT),
            Err(ClientError::NotRunning(_))
        ) {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(Failure::Unreachable(
        "the running daemon did not stop within 5 s; see `mico logs`".into(),
    ))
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

fn print_picks(list: &PluginList, query: Option<&str>) {
    let query = query.map(str::to_lowercase);
    let mut matched = false;
    for pick in &list.picks {
        if query.as_ref().is_some_and(|q| {
            [&pick.id, &pick.name, &pick.publisher, &pick.reference]
                .into_iter()
                .all(|field| !field.to_lowercase().contains(q))
        }) {
            continue;
        }
        matched = true;
        let installed = list.installed(&pick.reference);
        let status = match installed {
            Some(plugin) => plugin.unsupported.as_deref().unwrap_or("installed"),
            None if list.scanning => "checking installed plugins",
            None => "not installed",
        };
        println!("{} · {} ({status})", pick.name, pick.publisher);
        println!("  {}", pick.description);
        println!(
            "  {} · tested version {}",
            pick.reference, pick.tested_version
        );
        if installed.is_none() && !list.scanning {
            if pick.download().is_some() {
                println!("  mico plugin get {}", pick.id);
            }
            for source in &pick.sources {
                println!("  {}  {}", source.label, source.url);
            }
            if pick.bundled {
                println!("  Install the bundled effect with Mico.");
            }
        }
        for preset in &pick.presets {
            println!("  Preset: {} ({})", preset.name, preset.id);
        }
    }
    if !matched {
        println!("No matching Mico Picks.");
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
            c.board,
            format!("{:?}", c.retrigger).to_lowercase(),
            c.hotkey.as_deref().unwrap_or("-"),
            state,
        );
    }
}

fn print_status(s: &Status) {
    if s.virtual_mic_available == Some(false) {
        println!("Virtual mic:  {}  (unavailable)", s.virtual_mic);
    } else {
        println!(
            "Virtual mic:  {}  ({} app(s) using it)",
            s.virtual_mic, s.consumers
        );
    }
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
        Cmd::Plugin { action } => return plugin(&paths.plugins_dir, action, json),
        Cmd::Logs { follow, lines } => return logs(&paths, follow, lines),
        Cmd::Debug {
            action: DebugCmd::Record { secs, file },
        } => return record(secs, file, json),
        _ => {}
    }
    let mut c = connect(&paths, autostart)?;
    let req = |c: &mut Client, r: Request| -> Res<Response> { Ok(c.request(r)?) };
    match cli.cmd {
        Cmd::Play { clip, gain, board } => {
            let reply = req(
                &mut c,
                Request::Play {
                    clip,
                    gain_db: gain,
                    board,
                },
            )?;
            if json {
                print_json(&reply);
            }
        }
        Cmd::Playing => playback::playing(&mut c, json)?,
        Cmd::Transport { playback, action } => playback::transport(&mut c, playback, action, json)?,
        Cmd::CancelImport { clip } => {
            req(&mut c, Request::CancelImport { clip })?;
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
            // Long files are prepared in a worker and may take minutes.
            c.set_timeout(None)?;
            let mut failed = 0;
            for f in files {
                let abs = std::fs::canonicalize(&f).unwrap_or(f.clone());
                match c.request(Request::ImportClip {
                    path: abs.display().to_string(),
                    name: name.clone(),
                    board: None,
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
            board,
            retrigger,
            hotkey,
            color,
        } => {
            let opt = |s: Option<String>| s.map(|v| if v.is_empty() { None } else { Some(v) });
            let patch = ClipPatch {
                name,
                gain_db: gain,
                board,
                retrigger: retrigger.map(Into::into),
                hotkey: opt(hotkey),
                color: opt(color),
                emoji: None,
                favorite: None,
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
        Cmd::Settings {
            mic_open,
            mic_channel,
            tempo,
            meter,
        } => {
            let meter = match meter.as_deref().map(|m| {
                m.split_once('/').and_then(|(a, b)| {
                    Some((a.trim().parse::<u8>().ok()?, b.trim().parse::<u8>().ok()?))
                })
            }) {
                Some(None) => {
                    return Err(Failure::Usage(
                        "the meter is beats/unit, e.g. 4/4, 3/4 or 6/8".into(),
                    ));
                }
                Some(Some(m)) => Some(m),
                None => None,
            };
            let request = if mic_open.is_none()
                && mic_channel.is_none()
                && tempo.is_none()
                && meter.is_none()
            {
                Request::GetSettings
            } else {
                Request::SetSettings {
                    patch: mico_ipc::SettingsPatch {
                        mic_open,
                        mic_channel_mode: mic_channel,
                        tempo_bpm: tempo,
                        beats_per_bar: meter.map(|m| m.0),
                        beat_unit: meter.map(|m| m.1),
                    },
                }
            };
            if let Response::Settings(s) = req(&mut c, request)? {
                if json {
                    print_json(&s)
                } else {
                    println!("mic open:      {}", s.mic_open);
                    println!("mic channel:   {}", s.mic_channel_mode);
                    println!(
                        "tempo:         {} BPM, {}/{}",
                        s.tempo_bpm, s.beats_per_bar, s.beat_unit
                    );
                    println!("log level:     {}", s.log_level);
                    println!("config file:   {}", s.config_file);
                    if let Some(log) = &s.log_file {
                        println!("log file:      {log}");
                    }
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
        Cmd::Plugins {
            query,
            rescan,
            all,
            catalog,
        } => {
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
            if let Response::Plugins(mut l) = req(&mut c, Request::ListPlugins)? {
                if json {
                    if !catalog {
                        l.picks.clear();
                    }
                    print_json(&l)
                } else if catalog {
                    print_picks(&l, query.as_deref())
                } else {
                    print_plugins(&l, query.as_deref(), all)
                }
            }
        }
        Cmd::Fx { action } => {
            let action = action.unwrap_or(FxCmd::List);
            let r = match action {
                FxCmd::List => req(&mut c, Request::ListEffects)?,
                FxCmd::Add { plugin, preset } => {
                    let request = match preset {
                        Some(preset) => Request::AddEffectWithPreset { plugin, preset },
                        None => Request::AddEffect { plugin },
                    };
                    req(&mut c, request)?
                }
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
                FxCmd::Editor { effect } => req(&mut c, Request::OpenPluginEditor { effect })?,
                FxCmd::Note {
                    effect,
                    pitch,
                    velocity,
                } => req(
                    &mut c,
                    Request::InstrumentNote {
                        effect,
                        pitch,
                        velocity,
                    },
                )?,
                FxCmd::Vocoder { effect } => req(&mut c, Request::AddVoiceVocoder { effect })?,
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
        Cmd::Route { action } => route(&mut c, action, json)?,
        Cmd::Node { action } => node(&mut c, action, json)?,
        Cmd::Debug {
            action: DebugCmd::Level { filter },
        } => {
            req(&mut c, Request::SetLogLevel { filter })?;
            println!("Log level changed. See it with: mico logs -f");
        }
        Cmd::Daemon { .. }
        | Cmd::Plugin { .. }
        | Cmd::Doctor { .. }
        | Cmd::Logs { .. }
        | Cmd::Debug {
            action: DebugCmd::Record { .. },
        } => unreachable!("handled above"),
    }
    Ok(())
}

/// Reads a routing file: TOML (as `routing.toml`) or JSON (a graph, or `mico route --json`).
fn read_graph(file: &Path) -> Res<mico_graph::Graph> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| Failure::Usage(format!("cannot read {}: {e}", file.display())))?;
    let bad = |e: String| Failure::Usage(format!("{} is not a routing graph: {e}", file.display()));
    if text.trim_start().starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| bad(e.to_string()))?;
        let v = v.get("graph").cloned().unwrap_or(v);
        serde_json::from_value(v).map_err(|e| bad(e.to_string()))
    } else {
        toml::from_str(&text).map_err(|e| bad(e.to_string()))
    }
}

fn print_problems(problems: &[mico_graph::Problem]) {
    for p in problems {
        let level = match p.severity {
            mico_graph::Severity::Error => "error",
            mico_graph::Severity::Warning => "warning",
        };
        println!("{level}: {p}");
    }
}

fn print_graph(info: &mico_ipc::GraphInfo) {
    let g = &info.graph;
    println!(
        "Routing revision {}   ({:.1} ms from the mic to Mico Mic)",
        g.revision, info.latency_ms
    );
    println!("Nodes:");
    let w = g.nodes.iter().map(|n| n.id.len()).max().unwrap_or(4).max(4);
    for n in &g.nodes {
        let what = match &n.kind {
            mico_graph::NodeKind::Plugin { plugin, .. } => format!("Plugin {plugin}"),
            mico_graph::NodeKind::Pan { pan } => format!("Pan {pan:+.2}"),
            k => match k.gain_db() {
                Some(db) => format!("{} {}", k.label(), fmt_db(db)),
                None => k.label().to_string(),
            },
        };
        let what = if n.enabled {
            what
        } else {
            format!("{what} [off]")
        };
        let label = n
            .label
            .as_deref()
            .map(|l| format!("  \"{l}\""))
            .unwrap_or_default();
        println!("  {:w$}  {what}{label}", n.id);
    }
    println!("Cables:");
    let w = g.links.iter().map(|l| l.id.len()).max().unwrap_or(4).max(4);
    for l in &g.links {
        let gain = if l.gain_db == 0.0 {
            String::new()
        } else {
            format!("  {}", fmt_db(l.gain_db))
        };
        println!("  {:w$}  {} → {}{gain}", l.id, l.from, l.to);
    }
    print_problems(&info.problems);
}

/// Finds an installed plugin by reference, or by unique name or reference suffix.
fn resolve_plugin(l: &PluginList, q: &str) -> Res<String> {
    if l.installed(q).is_some() {
        return Ok(q.to_string());
    }
    let ql = q.to_lowercase();
    let m: Vec<_> = l
        .plugins
        .iter()
        .filter(|p| {
            p.name.to_lowercase() == ql
                || p.name.to_lowercase().replace(' ', "-") == ql
                || p.reference.to_lowercase().ends_with(&ql)
        })
        .collect();
    match m.as_slice() {
        [p] => Ok(p.reference.clone()),
        [] => Err(Failure::Usage(format!(
            "no installed plugin '{q}' (see `mico plugins`)"
        ))),
        _ => Err(Failure::Usage(format!(
            "'{q}' matches {} plugins; use its reference (see `mico plugins`)",
            m.len()
        ))),
    }
}

/// `mico node`: lists the patch's nodes, or changes one node's live settings.
fn node(c: &mut Client, action: Option<NodeCmd>, json: bool) -> Res<()> {
    let (node, patch) = match action {
        None => {
            let Response::Graph(info) = c.request(Request::GetGraph)? else {
                return Err(Failure::Daemon("unexpected reply".into()));
            };
            if json {
                print_json(&info.graph.nodes);
            } else {
                print_graph(&info);
            }
            return Ok(());
        }
        Some(NodeCmd::Set {
            node,
            gain,
            pan,
            name,
        }) => {
            if gain.is_none() && pan.is_none() && name.is_none() {
                return Err(Failure::Usage(
                    "say what to change: --gain, --pan or --name".into(),
                ));
            }
            let patch = mico_ipc::NodePatch {
                gain_db: gain,
                pan,
                label: name.map(|n| (!n.trim().is_empty()).then_some(n)),
                ..Default::default()
            };
            (node, patch)
        }
        Some(NodeCmd::On { node }) => (
            node,
            mico_ipc::NodePatch {
                enabled: Some(true),
                ..Default::default()
            },
        ),
        Some(NodeCmd::Off { node }) => (
            node,
            mico_ipc::NodePatch {
                enabled: Some(false),
                ..Default::default()
            },
        ),
    };
    let reply = c.request(Request::SetNode { node, patch })?;
    if json {
        print_json(&reply);
    }
    Ok(())
}

fn route(c: &mut Client, action: Option<RouteCmd>, json: bool) -> Res<()> {
    let applied = |r: Response| {
        if let Response::Graph(info) = r {
            if json {
                print_json(&info)
            } else {
                println!("Applied: routing revision {}", info.graph.revision);
                print_problems(&info.problems);
            }
        }
    };
    match action {
        None => match c.request(Request::GetGraph)? {
            Response::Graph(info) if json => print_json(&info),
            Response::Graph(info) => print_graph(&info),
            other => return Err(Failure::Daemon(format!("unexpected reply {other:?}"))),
        },
        Some(RouteCmd::Check { file }) => {
            let graph = read_graph(&file)?;
            let Response::GraphCheck { problems } = c.request(Request::CheckGraph { graph })?
            else {
                return Err(Failure::Daemon("unexpected reply".into()));
            };
            if json {
                print_json(&problems);
            } else if problems.is_empty() {
                println!("No problems.");
            } else {
                print_problems(&problems);
            }
            if problems
                .iter()
                .any(|p| p.severity == mico_graph::Severity::Error)
            {
                return Err(Failure::Daemon("the graph has errors".into()));
            }
        }
        Some(RouteCmd::Apply {
            file,
            accept_warnings,
        }) => {
            let graph = read_graph(&file)?;
            let r = c.request(Request::ApplyGraph {
                base_revision: graph.revision,
                graph,
                accept_warnings,
            })?;
            applied(r);
        }
        Some(RouteCmd::Insert { plugin, on }) => {
            let Response::Plugins(list) = c.request(Request::ListPlugins)? else {
                return Err(Failure::Daemon("unexpected reply".into()));
            };
            let reference = resolve_plugin(&list, &plugin)?;
            let metadata = list.installed(&reference).expect("resolved plugin");
            if let Some(reason) = &metadata.unsupported {
                return Err(Failure::Usage(format!(
                    "{} cannot be used: {reason}",
                    metadata.name
                )));
            }
            let Response::Graph(info) = c.request(Request::GetGraph)? else {
                return Err(Failure::Daemon("unexpected reply".into()));
            };
            let mut graph = info.graph;
            let node = mico_graph::Node::new(
                mico_fx::new_id(),
                mico_graph::NodeKind::Plugin {
                    plugin: reference,
                    source: Some(metadata.audio_inputs == 0),
                    sidechain: metadata.sidechain_inputs > 0,
                    notes: metadata.note_input,
                    params: Default::default(),
                },
            );
            mico_graph::insert_on_link(&mut graph, &on, node)
                .map_err(|e| Failure::Usage(format!("{e} (see `mico route`)")))?;
            let r = c.request(Request::ApplyGraph {
                base_revision: graph.revision,
                graph,
                accept_warnings: false,
            })?;
            applied(r);
        }
    }
    Ok(())
}

fn plugin(root: &Path, action: PluginCmd, json: bool) -> Res<()> {
    use mico_config::plugins;
    let print_path = |path: &Path| {
        if json {
            print_json(&path.to_string_lossy());
        } else {
            println!("{}", path.display());
        }
    };
    let plugin_error = |err: std::io::Error| Failure::Usage(err.to_string());
    match action {
        PluginCmd::Dir => print_path(root),
        PluginCmd::List => {
            let paths = plugins::artifacts(root).map_err(plugin_error)?;
            if json {
                print_json(
                    &paths
                        .iter()
                        .map(|path| path.to_string_lossy())
                        .collect::<Vec<_>>(),
                );
            } else {
                for path in paths {
                    print_path(&path);
                }
            }
        }
        PluginCmd::Catalog => {
            let catalog = mico_fx::picks::bundled();
            if json {
                print_json(&*catalog);
            } else {
                for pick in &catalog.plugins {
                    let action = if pick.bundled {
                        "included with Mico".into()
                    } else if pick.download().is_some() {
                        format!("mico plugin get {}", pick.id)
                    } else {
                        pick.sources[0].url.clone()
                    };
                    println!("{} · {} · {action}", pick.id, pick.name);
                }
            }
        }
        PluginCmd::Get { id } => {
            print_path(&download::get(root, &id).map_err(|err| Failure::Usage(format!("{err:#}")))?)
        }
        PluginCmd::Install { path }
            if path.to_str().is_some_and(|value| {
                mico_fx::picks::bundled()
                    .plugins
                    .iter()
                    .any(|pick| pick.id == value)
            }) =>
        {
            print_path(
                &download::get(root, &path.to_string_lossy())
                    .map_err(|err| Failure::Usage(format!("{err:#}")))?,
            );
        }
        PluginCmd::Install { path } => {
            print_path(&plugins::install(root, &path).map_err(plugin_error)?);
        }
        PluginCmd::Remove { name } => {
            plugins::remove(root, &name).map_err(plugin_error)?;
            if json {
                print_json(&name.to_string_lossy());
            }
        }
    }
    Ok(())
}

fn daemon(paths: &Paths, action: DaemonAction) -> Res<()> {
    let stop = || stop_any_daemon(&paths.socket());
    match action {
        DaemonAction::Start => {
            match Client::connect(&paths.socket(), CLIENT) {
                Ok(_) => {
                    println!("micod is already running");
                    return Ok(());
                }
                Err(ClientError::Incompatible(why)) => replace_daemon(&paths.socket(), &why)?,
                Err(_) => start_daemon(&paths.socket())?,
            }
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
    let mut c = match Client::connect(&paths.socket(), CLIENT) {
        Ok(c) => c,
        Err(ClientError::Incompatible(why)) => {
            return Some(serde_json::json!({ "incompatible": why }));
        }
        Err(_) => return None,
    };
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

fn doctor(paths: &Paths, json: bool, report_file: Option<Option<PathBuf>>) -> Res<()> {
    let backend = launcher_backend();
    let report = daemon_report(paths);
    if let Some(file) = report_file {
        let file = file.unwrap_or_else(|| PathBuf::from(format!("mico-report-{}.txt", now_secs())));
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
    if let Some(why) = r["incompatible"].as_str() {
        println!(
            "✗ Daemon: another version is running ({why}); replace it with `mico daemon restart`"
        );
        return Ok(());
    }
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

#[cfg(not(windows))]
fn record_to_file(file: &Path, duration: Duration) -> Res<()> {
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
        .arg(file)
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
                .arg(file)
                .stderr(std::process::Stdio::piped())
                .spawn()
        })
        .map_err(|e| Failure::Daemon(format!("need pw-record or parecord: {e}")))?;
    std::thread::sleep(duration);
    // stop our own recorder politely so it finishes the WAV header
    // SAFETY: kill(2) on the PID of the child we just spawned.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let _ = child.wait();
    Ok(())
}

#[cfg(windows)]
fn record_to_file(file: &Path, duration: Duration) -> Res<()> {
    let save_error = |e: &dyn std::fmt::Display| {
        Failure::Daemon(format!(
            "could not save recording to {}: {e}",
            file.display()
        ))
    };
    let parent = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut partial = tempfile::NamedTempFile::new_in(parent).map_err(|e| save_error(&e))?;
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let buffered = std::io::BufWriter::with_capacity(64 * 1024, partial.as_file_mut());
    let mut writer = hound::WavWriter::new(buffered, spec).map_err(|e| save_error(&e))?;
    mico_backend_wasapi::record_mico_mic(duration, |samples| {
        for sample in samples {
            writer
                .write_sample(*sample)
                .map_err(std::io::Error::other)?;
        }
        Ok(())
    })
    .map_err(Failure::Daemon)?;
    writer.finalize().map_err(|e| save_error(&e))?;
    partial.persist(file).map_err(|e| save_error(&e))?;
    Ok(())
}

/// Records Mico Mic and prints levels and dropouts.
fn record(secs: f32, file: Option<PathBuf>, json: bool) -> Res<()> {
    if !secs.is_finite() || secs < 0.0 {
        return Err(Failure::Daemon(
            "recording duration must be finite and nonnegative".into(),
        ));
    }
    let duration = Duration::try_from_secs_f32(secs.max(0.5))
        .map_err(|e| Failure::Daemon(format!("invalid recording duration: {e}")))?;
    let file = file.unwrap_or_else(|| PathBuf::from(format!("mico-mic-{}.wav", now_secs())));
    if !json {
        eprintln!("Recording Mico Mic for {} s…", duration.as_secs_f32());
    }
    record_to_file(&file, duration)?;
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
