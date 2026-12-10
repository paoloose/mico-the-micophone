//! Integration tests against a private PipeWire stack (no real devices are touched).
//!
//! Each test boots PipeWire + WirePlumber + pipewire-pulse in a temporary directory, creates a
//! fake microphone that plays a 1 kHz tone, runs the real `micod-pipewire` binary and records
//! the virtual microphone with `pw-record`, then analyses the audio.
//!
//! Skipped (with a message) when the PipeWire tools are not installed. Set `MICO_KEEP_STACK=1`
//! to keep the temporary directory (logs, recordings) for debugging.

#![cfg(all(feature = "pipewire", target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use mico_ipc::{Client, ErrorCode, MuteTarget, Request, Response, Switch, Target};
use mico_testkit::signal::{glitches, peak, sine, tone_db};
use mico_testkit::stack::wait_until;
use mico_testkit::{AudioStack, StackKind, StackOptions};

const MIC_HZ: f32 = 1000.0;
const MIC_DB: f32 = -12.0;
const CLIP_HZ: f32 = 3000.0;
const CLIP_DB: f32 = -6.0;

fn micod_bin() -> PathBuf {
    if let Some(dir) = std::env::var_os("MICO_BIN_DIR") {
        return Path::new(&dir).join("micod-pipewire");
    }
    PathBuf::from(env!("CARGO_BIN_EXE_micod-pipewire"))
}

fn stack_with(opts: StackOptions) -> Option<AudioStack> {
    if std::env::var_os("MICO_SKIP_ITEST").is_some() || !AudioStack::available(opts.kind) {
        eprintln!("PipeWire tools not available; skipping integration test");
        return None;
    }
    Some(AudioStack::start(opts).expect("private PipeWire stack"))
}

fn stack() -> Option<AudioStack> {
    stack_with(StackOptions::default())
}

fn config(extra: &str) -> String {
    format!(
        "config_version = 1\n[audio]\nmic = \"test_mic\"\nmonitor = \"none\"\n{extra}\n[mix]\nclips_to_mic_db = 0.0\nclips_to_monitor_db = 0.0\n[clips]\nnormalize = false\n"
    )
}

/// Adds a Soundboard `private` wired only to the headphones.
fn add_private_board(c: &mut Client) {
    let Response::Graph(info) = c.request(Request::GetGraph).unwrap() else {
        panic!("expected routing snapshot");
    };
    let mut graph = info.graph.clone();
    graph.nodes.push(mico_graph::Node::new(
        "private",
        mico_graph::NodeKind::soundboard(),
    ));
    graph.connect(
        &mico_graph::Endpoint::new("private", "out"),
        &mico_graph::Endpoint::new(mico_graph::HEADPHONES, "in"),
    );
    c.request(Request::ApplyGraph {
        base_revision: info.graph.revision,
        graph,
        accept_warnings: false,
    })
    .unwrap();
}

fn connect(socket: &Path) -> Client {
    let mut last = None;
    for _ in 0..50 {
        match Client::connect(socket, "itest") {
            Ok(c) => return c,
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("cannot connect to micod: {last:?}");
}

fn mic_signal() -> Vec<f32> {
    sine(MIC_HZ, MIC_DB, 48_000)
}

fn write_clip(dir: &Path, name: &str, freq: f32, dbfs: f32, secs: f32) -> PathBuf {
    let p = dir.join(format!("{name}.wav"));
    mico_testkit::wav::write_mono(&p, &sine(freq, dbfs, (48_000.0 * secs) as usize)).unwrap();
    p
}

/// The effects bridge ran without underruns, or (on a loaded machine, e.g. the whole test
/// suite in parallel) missed one block, grew its cushion and holds from there.
fn assert_cushion_holds(stack: &AudioStack, c: &mut Client, report: &serde_json::Value) {
    let underruns = report["effects"]["underruns"].as_u64().unwrap();
    assert!(underruns <= 1, "{:#}", report["effects"]);
    stack.record("mico_mic", 2.0, false).unwrap();
    let later = match c.request(Request::Doctor).unwrap() {
        Response::Doctor { report } => report["effects"]["underruns"].as_u64().unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(later, underruns, "the cushion held after adapting");
}

fn import(c: &mut Client, path: &Path, name: &str) {
    c.set_timeout(Some(Duration::from_secs(30))).unwrap();
    match c.request(Request::ImportClip {
        path: path.display().to_string(),
        name: Some(name.into()),
        board: None,
    }) {
        Ok(Response::Clip(info)) => assert!(info.loaded, "{info:?}"),
        other => panic!("import failed: {other:?}"),
    }
}

fn status(c: &mut Client) -> mico_ipc::Status {
    match c.request(Request::Status).unwrap() {
        Response::Status(s) => s,
        other => panic!("{other:?}"),
    }
}

/// Skips the first second (priming, limiter delay) and checks a clean mic tone on both channels.
fn assert_clean_mic(rec: &[Vec<f32>], what: &str) {
    assert_eq!(rec.len(), 2, "{what}: stereo recording");
    for (c, ch) in rec.iter().enumerate() {
        assert!(
            ch.len() > 48_000 * 2,
            "{what}: recording too short ({} frames)",
            ch.len()
        );
        let body = &ch[48_000..ch.len() - 4800];
        let level = tone_db(body, MIC_HZ);
        assert!(
            (level - MIC_DB).abs() < 0.5,
            "{what}: channel {c} mic tone at {level:.2} dBFS"
        );
        let g = glitches(body, MIC_HZ, 0.01);
        assert_eq!(g, 0, "{what}: channel {c} has {g} glitchy 10 ms windows");
    }
}

fn passthrough_at(opts: StackOptions) {
    let Some(stack) = stack_with(opts) else {
        return;
    };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(
        stack.wait_node("mico_mic", Duration::from_secs(10)),
        "virtual mic missing\n{}",
        d.log()
    );
    let rec = stack.record("mico_mic", 3.5, false).unwrap();
    assert_clean_mic(&rec, &format!("{opts:?}"));
}

#[test]
fn mic_passes_through_cleanly_at_quantum_256() {
    passthrough_at(StackOptions::default());
}

#[test]
fn mic_passes_through_cleanly_at_quantum_64() {
    passthrough_at(StackOptions {
        quantum: 64,
        ..Default::default()
    });
}

#[test]
fn mic_passes_through_cleanly_at_quantum_1024() {
    passthrough_at(StackOptions {
        quantum: 1024,
        ..Default::default()
    });
}

#[test]
fn mic_passes_through_cleanly_at_quantum_2048() {
    passthrough_at(StackOptions {
        quantum: 2048,
        ..Default::default()
    });
}

#[test]
fn mic_passes_through_on_a_44k1_graph() {
    passthrough_at(StackOptions {
        rate: 44_100,
        ..Default::default()
    });
}

#[test]
fn works_without_the_pulseaudio_shim() {
    passthrough_at(StackOptions {
        kind: StackKind::PipeWire { pulse: false },
        ..Default::default()
    });
}

#[test]
fn virtual_mic_looks_like_a_normal_microphone_to_pulse_apps() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    stack.set_default("audio.source", "test_mic").unwrap();
    let _d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let out = stack.run("pactl", &["list", "sources"]).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let block = text
        .split("\n\n")
        .find(|b| b.contains("Name: mico_mic"))
        .expect("mico_mic listed by pactl");
    assert!(block.contains("Description: Mico Mic"), "{block}");
    // Chromium refuses monitor sources: ours must not be one.
    assert!(block.contains("Monitor of Sink: n/a"), "{block}");
    // Starting Mico must not steal the default input.
    assert!(wait_until(Duration::from_secs(2), || stack
        .default_node("audio.source")
        .as_deref()
        == Some("test_mic")));
}

#[test]
fn clips_play_into_the_virtual_mic() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    let mut c = connect(&d.socket);
    let clip = write_clip(stack.dir(), "beep", CLIP_HZ, CLIP_DB, 1.0);
    import(&mut c, &clip, "beep");
    let rec = stack.start_recording("mico_mic").unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    assert!(matches!(
        c.request(Request::Play {
            clip: "beep".into(),
            gain_db: None,
            board: None
        })
        .unwrap(),
        Response::Played { playback: Some(_) }
    ));
    std::thread::sleep(Duration::from_millis(1600));
    let audio = rec.finish().unwrap();
    let l = &audio[0];
    let (start, end) = mico_testkit::signal::tone_span(l, CLIP_HZ, -30.0)
        .expect("clip audible in the virtual mic");
    let dur = (end - start) as f32 / 48_000.0;
    assert!((dur - 1.0).abs() < 0.05, "clip lasted {dur:.3} s");
    let mid = &l[start + 4800..end - 4800];
    let level = tone_db(mid, CLIP_HZ);
    assert!((level - CLIP_DB).abs() < 0.5, "clip at {level:.2} dBFS");
    // the voice keeps going underneath
    assert!((tone_db(mid, MIC_HZ) - MIC_DB).abs() < 0.5);
}

#[test]
fn unknown_clip_is_reported() {
    let Some(stack) = stack() else { return };
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    let mut c = connect(&d.socket);
    let e = c
        .request(Request::Play {
            clip: "nope".into(),
            gain_db: None,
            board: None,
        })
        .unwrap_err();
    assert_eq!(e.code(), Some(ErrorCode::ClipNotFound));
}

#[test]
fn monitor_hears_clips_but_not_the_voice_and_a_private_board_stays_off_the_call() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    stack.null_sink("test_phones").unwrap();
    let d = stack
        .spawn_micod(
            &micod_bin(),
            &config("").replace("monitor = \"none\"", "monitor = \"test_phones\""),
        )
        .unwrap();
    let mut c = connect(&d.socket);
    add_private_board(&mut c);
    let clip = write_clip(stack.dir(), "beep", CLIP_HZ, CLIP_DB, 1.5);
    import(&mut c, &clip, "beep");
    assert!(
        stack.wait_node("mico_monitor", Duration::from_secs(5)),
        "monitor stream missing\n{}",
        d.log()
    );

    let mic_rec = stack.start_recording("mico_mic").unwrap();
    std::thread::sleep(Duration::from_millis(800));
    c.request(Request::Play {
        clip: "beep".into(),
        gain_db: None,
        board: Some("private".into()),
    })
    .unwrap();
    let phones_audio = stack.record("test_phones", 1.5, true).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let mic_audio = mic_rec.finish().unwrap();

    let heard = &phones_audio[0][4800..];
    assert!(
        tone_db(heard, CLIP_HZ) > CLIP_DB - 6.0,
        "clip not heard in monitor: {:.1}",
        tone_db(heard, CLIP_HZ)
    );
    assert!(
        tone_db(heard, MIC_HZ) < -60.0,
        "own voice leaked into the monitor"
    );
    assert!(
        tone_db(&mic_audio[0], CLIP_HZ) < -60.0,
        "private clip leaked into the call"
    );
}

#[test]
fn limiter_keeps_the_virtual_mic_below_minus_one_dbfs() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    let mut c = connect(&d.socket);
    // mic at -12 dBFS + 18 dB = +6 dBFS before the limiter
    c.request(Request::SetLevel {
        target: Target::Mic,
        db: 18.0,
    })
    .unwrap();
    let rec = stack.record("mico_mic", 2.5, false).unwrap();
    let body = &rec[0][48_000..];
    let p = mico_testkit::signal::db(peak(body));
    assert!(p <= -1.0 + 0.05, "peak {p:.2} dBFS");
    assert!(p > -3.0, "limiter is far too aggressive: {p:.2} dBFS");
}

#[test]
fn mute_silences_the_voice_but_not_clips() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    let mut c = connect(&d.socket);
    c.request(Request::SetMute {
        target: MuteTarget::Mic,
        state: Switch::On,
    })
    .unwrap();
    assert!(status(&mut c).mic_muted);
    let rec = stack.record("mico_mic", 2.0, false).unwrap();
    assert!(tone_db(&rec[0][24_000..], MIC_HZ) < -80.0);
    c.request(Request::SetMute {
        target: MuteTarget::Mic,
        state: Switch::Toggle,
    })
    .unwrap();
    assert!(!status(&mut c).mic_muted);
}

#[test]
fn default_mic_never_resolves_to_the_virtual_mic() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack
        .spawn_micod(
            &micod_bin(),
            &config("").replace("mic = \"test_mic\"", "mic = \"default\""),
        )
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    // a user (or another app) makes the virtual mic the default input
    stack.set_default("audio.source", "mico_mic").unwrap();
    std::thread::sleep(Duration::from_millis(800));
    let mut c = connect(&d.socket);
    let s = status(&mut c);
    assert_eq!(
        s.mic.as_ref().map(|m| m.name.as_str()),
        Some("test_mic"),
        "{s:?}"
    );
    let rec = stack.record("mico_mic", 3.0, false).unwrap();
    assert_clean_mic(&rec, "default = mico_mic");
}

#[test]
fn unplugging_the_mic_keeps_the_virtual_mic_and_replugging_restores_it() {
    let Some(stack) = stack() else { return };
    let mut mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack
        .spawn_micod(&micod_bin(), &config("mic_open = \"always\""))
        .unwrap();
    let mut c = connect(&d.socket);
    let clip = write_clip(stack.dir(), "beep", CLIP_HZ, CLIP_DB, 1.0);
    import(&mut c, &clip, "beep");
    assert!(stack.wait_node("mico_capture", Duration::from_secs(5)));

    mic.unplug();
    assert!(
        wait_until(Duration::from_secs(3), || status(&mut c).mic.is_none()),
        "mic still reported"
    );
    assert!(
        status(&mut c)
            .warnings
            .iter()
            .any(|w| w.contains("test_mic")),
        "no warning about the missing mic"
    );
    assert!(
        stack.has_node("mico_mic"),
        "virtual mic must survive the unplug"
    );
    // clips still work
    let rec = stack.start_recording("mico_mic").unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    c.request(Request::Play {
        clip: "beep".into(),
        gain_db: None,
        board: None,
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(1300));
    let a = rec.finish().unwrap();
    assert!(
        tone_db(&a[0], CLIP_HZ) > -20.0,
        "clip not heard while the mic is unplugged"
    );

    mic.plug(&stack).unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || status(&mut c).mic.is_some()),
        "mic not restored"
    );
    std::thread::sleep(Duration::from_millis(500));
    let rec = stack.record("mico_mic", 3.0, false).unwrap();
    assert_clean_mic(&rec, "after replug");
}

#[test]
fn mic_is_opened_only_while_an_app_records_the_virtual_mic() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        !stack.has_node("mico_capture"),
        "mic opened without consumers\n{}",
        d.log()
    );
    let rec = stack.start_recording("mico_mic").unwrap();
    assert!(
        stack.wait_node("mico_capture", Duration::from_secs(5)),
        "mic not opened for a consumer"
    );
    let mut c = connect(&d.socket);
    assert!(wait_until(Duration::from_secs(3), || status(&mut c)
        .consumers
        == 1));
    let _ = rec.finish();
    assert!(
        stack.wait_no_node("mico_capture", Duration::from_secs(5)),
        "mic left open"
    );
}

#[test]
fn virtual_mic_survives_a_sound_server_restart() {
    let Some(mut stack) = stack() else { return };
    let mut mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    mic.unplug();
    stack.restart_servers().unwrap();
    mic.plug(&stack).unwrap();
    assert!(
        stack.wait_node("mico_mic", Duration::from_secs(15)),
        "virtual mic not recreated\n{}",
        d.log()
    );
    std::thread::sleep(Duration::from_millis(500));
    let rec = stack.record("mico_mic", 3.0, false).unwrap();
    assert_clean_mic(&rec, "after server restart");
}

#[test]
fn only_one_daemon_runs_at_a_time() {
    let Some(stack) = stack() else { return };
    let _first = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    let out = stack.cmd(micod_bin()).output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(mico_daemon::exit::ALREADY_RUNNING),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stack.has_node("mico_mic"));
}

#[test]
fn stopping_or_killing_the_daemon_removes_the_virtual_mic() {
    let Some(stack) = stack() else { return };
    let mut d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    d.stop();
    assert!(stack.wait_no_node("mico_mic", Duration::from_secs(5)));
    assert!(!d.socket.exists(), "socket left behind after a clean stop");
    let mut d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    d.kill9();
    assert!(
        stack.wait_no_node("mico_mic", Duration::from_secs(5)),
        "PipeWire did not clean up after a crash"
    );
    // and a new daemon starts fine over the stale socket
    let _d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
}

#[test]
fn settings_persist_across_restarts() {
    let Some(stack) = stack() else { return };
    let mut d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    let mut c = connect(&d.socket);
    let clip = write_clip(stack.dir(), "beep", CLIP_HZ, CLIP_DB, 0.5);
    import(&mut c, &clip, "beep");
    c.request(Request::SetLevel {
        target: Target::Master,
        db: -4.5,
    })
    .unwrap();
    drop(c);
    d.stop();
    // restart without overwriting the config file this time
    let cfg = std::fs::read_to_string(stack.dir().join("config/mico/config.toml")).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &cfg).unwrap();
    let mut c = connect(&d.socket);
    let s = status(&mut c);
    assert_eq!(s.level(Target::Master), -4.5);
    match c.request(Request::ListClips).unwrap() {
        Response::Clips { clips } => {
            assert_eq!(clips.len(), 1);
            assert!(wait_until(Duration::from_secs(5), || matches!(
                c.request(Request::ListClips),
                Ok(Response::Clips { ref clips }) if clips[0].loaded
            )));
        }
        other => panic!("{other:?}"),
    }
}

// ------------------------------------------------------------------ effects

/// Builds the effects host and Mico's plugins next to `micod-pipewire` (where the daemon
/// looks for them in a development build).
fn build_effects() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let st = std::process::Command::new(env!("CARGO"))
            .args([
                "build",
                "-q",
                "-p",
                "mico-fx-host",
                "-p",
                "mico-input-sensitivity",
            ])
            .current_dir(root)
            .status()
            .unwrap();
        assert!(st.success());
    });
}

fn wait_plugin(c: &mut Client, reference: &str) {
    let ok = wait_until(Duration::from_secs(30), || {
        matches!(c.request(Request::ListPlugins),
            Ok(Response::Plugins(l)) if l.plugins.iter().any(|p| p.reference == reference))
    });
    assert!(ok, "plugin {reference} not found by the scan");
}

fn effect(c: &mut Client, id: &str) -> mico_ipc::EffectInfo {
    match c.request(Request::ListEffects).unwrap() {
        Response::Effects { effects } => effects.into_iter().find(|e| e.id == id).unwrap(),
        other => panic!("{other:?}"),
    }
}

fn host_pid(c: &mut Client) -> Option<u32> {
    match c.request(Request::Doctor).unwrap() {
        Response::Doctor { report } => report["effects"]["host_pid"].as_u64().map(|p| p as u32),
        _ => None,
    }
}

const QUIET_DB: f32 = -60.0;

#[test]
fn input_sensitivity_gates_the_mic_live_and_survives_a_host_crash() {
    let Some(stack) = stack() else { return };
    build_effects();
    let _mic = stack
        .fake_mic("test_mic", &sine(MIC_HZ, QUIET_DB, 48_000))
        .unwrap();
    let d = stack
        .spawn_micod_with(&micod_bin(), &config(""), &[("MICO_PLUGIN_PATH_ONLY", "1")])
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    wait_plugin(&mut c, mico_fx::hints::INPUT_SENSITIVITY);

    let id = match c
        .request(Request::AddEffect {
            plugin: "Input Sensitivity".into(),
        })
        .unwrap()
    {
        Response::Effect(e) => e.id,
        other => panic!("{other:?}"),
    };
    c.request(Request::SetEffectParam {
        effect: id.clone(),
        key: "threshold".into(),
        value: -45.0,
    })
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || effect(&mut c, &id).status
            == mico_ipc::EffectStatus::Running),
        "effect not running: {:?}\n{}",
        effect(&mut c, &id),
        d.log()
    );

    // the quiet mic is below the threshold: silence
    let rec = stack.record("mico_mic", 3.0, false).unwrap();
    let body = &rec[0][48_000..rec[0].len() - 4800];
    assert!(
        tone_db(body, MIC_HZ) < -100.0,
        "gate closed: {} dB\n{}",
        tone_db(body, MIC_HZ),
        d.log()
    );

    // lower the threshold while running: the quiet mic now passes, unchanged in level
    c.request(Request::SetEffectParam {
        effect: id.clone(),
        key: "Threshold".into(),
        value: -70.0,
    })
    .unwrap();
    let rec = stack.record("mico_mic", 3.0, false).unwrap();
    let body = &rec[0][48_000..rec[0].len() - 4800];
    let level = tone_db(body, MIC_HZ);
    assert!((level - QUIET_DB).abs() < 0.5, "gate open: {level} dB");
    assert_eq!(glitches(body, MIC_HZ, 0.01), 0);

    // the setting was saved
    let saved = std::fs::read_to_string(stack.dir().join("config/mico/routing.toml")).unwrap();
    assert!(saved.contains("input-sensitivity"), "{saved}");

    // kill the effects host (our own grandchild, found through micod): the virtual mic keeps
    // working and the effect comes back
    let pid = host_pid(&mut c).expect("host running");
    let recording = stack.start_recording("mico_mic").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: plain kill(2) of a process this test started (through micod).
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    assert!(
        wait_until(Duration::from_secs(10), || host_pid(&mut c)
            .is_some_and(|p| p != pid)
            && effect(&mut c, &id).status == mico_ipc::EffectStatus::Running),
        "host not restarted: {:?}\n{}",
        effect(&mut c, &id),
        d.log()
    );
    std::thread::sleep(Duration::from_millis(1000));
    let rec = recording.finish().unwrap();
    // throughout: the quiet tone is present (dry while the host was down, gated-open after)
    let body = &rec[0][48_000..rec[0].len() - 4800];
    let level = tone_db(body, MIC_HZ);
    assert!(
        (level - QUIET_DB).abs() < 1.0,
        "mic kept flowing: {level} dB"
    );
}

#[test]
fn holding_the_mic_opens_it_until_the_client_leaves() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!stack.has_node("mico_capture"));
    c.request(Request::HoldMic { on: true }).unwrap();
    assert!(
        stack.wait_node("mico_capture", Duration::from_secs(5)),
        "mic not opened for the test\n{}",
        d.log()
    );
    assert!(status(&mut c).mic_held);
    drop(c);
    assert!(
        stack.wait_no_node("mico_capture", Duration::from_secs(5)),
        "mic left open after the client left"
    );
}

#[test]
fn settings_open_the_mic_always_and_are_saved() {
    use mico_ipc::SettingsPatch;

    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    let Response::Settings(s) = c.request(Request::GetSettings).unwrap() else {
        panic!("no settings")
    };
    assert_eq!(
        (s.mic_open.as_str(), s.mic_channel_mode.as_str()),
        ("on-demand", "mono-mix")
    );
    assert!(!s.log_level.is_empty());
    std::thread::sleep(Duration::from_millis(500));
    assert!(!stack.has_node("mico_capture"));

    let refused = c.request(Request::SetSettings {
        patch: SettingsPatch {
            mic_open: Some("sometimes".into()),
            ..Default::default()
        },
    });
    assert!(refused.is_err(), "{refused:?}");
    let Response::Settings(s) = c
        .request(Request::SetSettings {
            patch: SettingsPatch {
                mic_open: Some("always".into()),
                mic_channel_mode: Some("left".into()),
                ..Default::default()
            },
        })
        .unwrap()
    else {
        panic!("no settings")
    };
    assert_eq!(
        (s.mic_open.as_str(), s.mic_channel_mode.as_str()),
        ("always", "left")
    );
    assert!(
        stack.wait_node("mico_capture", Duration::from_secs(5)),
        "mic not opened with mic_open = always\n{}",
        d.log()
    );
    let refused = c.request(Request::SetSettings {
        patch: SettingsPatch {
            tempo_bpm: Some(500.0),
            ..Default::default()
        },
    });
    assert!(refused.is_err(), "{refused:?}");
    let Response::Settings(s) = c
        .request(Request::SetSettings {
            patch: SettingsPatch {
                tempo_bpm: Some(90.0),
                beats_per_bar: Some(3),
                beat_unit: Some(4),
                ..Default::default()
            },
        })
        .unwrap()
    else {
        panic!("no settings")
    };
    assert_eq!((s.tempo_bpm, s.beats_per_bar, s.beat_unit), (90.0, 3, 4));
    let saved = std::fs::read_to_string(&s.config_file).unwrap();
    assert!(saved.contains("tempo_bpm = 90.0"), "{saved}");
    assert!(
        saved.contains("mic_open = \"always\"") && saved.contains("mic_channel_mode = \"left\""),
        "{saved}"
    );
}

#[test]
fn diagnostics_checks_log_file_and_log_level() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    let mut doctor = || match c.request(Request::Doctor).unwrap() {
        Response::Doctor { report } => report,
        other => panic!("{other:?}"),
    };
    // devices are discovered shortly after the virtual mic appears
    let mut report = doctor();
    wait_until(Duration::from_secs(3), || {
        report = doctor();
        report["mic"].is_object()
    });
    let checks = report["checks"].as_array().expect("checks");
    let level = |what: &str| {
        checks
            .iter()
            .find(|c| c["what"] == what)
            .and_then(|c| c["level"].as_str())
            .map(str::to_string)
    };
    assert_eq!(level("Sound server").as_deref(), Some("ok"), "{report:#}");
    assert_eq!(level("Microphone").as_deref(), Some("ok"), "{report:#}");
    // the log goes to a file even though nobody reads micod's stderr
    let log = stack.dir().join("state/mico/micod.log");
    assert_eq!(report["log_file"].as_str(), log.to_str());
    assert!(
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("micod ready")
    );
    // log level can be changed while running; nonsense is refused
    c.request(Request::SetLogLevel {
        filter: "debug".into(),
    })
    .unwrap();
    assert!(wait_until(Duration::from_secs(2), || {
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("log level changed")
    }));
    match c.request(Request::SetLogLevel {
        filter: "info,=[".into(),
    }) {
        Err(e) => assert_eq!(e.code(), Some(ErrorCode::BadRequest)),
        Ok(r) => panic!("accepted a bad filter: {r:?}"),
    }
}

/// RNNoise "noise-suppression-for-voice" v1.22 (a real community plugin, LV2 build, loaded
/// as-is) on the live mic. Needs `sh scripts/fetch-test-plugins.sh`; skipped otherwise.
#[test]
fn rnnoise_lv2_denoises_the_live_mic() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-plugins/rnnoise-1.22/extracted/linux-rnnoise");
    if !dir.join("rnnoise_mono.lv2/manifest.ttl").exists() {
        eprintln!("RNNoise not fetched (sh scripts/fetch-test-plugins.sh); skipping");
        return;
    }
    let Some(stack) = stack() else { return };
    build_effects();
    const RNNOISE: &str = "lv2:https://github.com/werman/noise-suppression-for-voice#mono";
    // steady white noise at -30 dBFS rms (deterministic)
    let mut state = 7u32;
    let noise: Vec<f32> = (0..48_000)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0) * 0.0548
        })
        .collect();
    let _mic = stack.fake_mic("test_mic", &noise).unwrap();
    let dir_s = dir.display().to_string();
    let d = stack
        .spawn_micod_with(
            &micod_bin(),
            &config(""),
            &[("MICO_PLUGIN_PATH", &dir_s), ("MICO_PLUGIN_PATH_ONLY", "1")],
        )
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    wait_plugin(&mut c, RNNOISE);
    let rms = |rec: &[Vec<f32>]| {
        let x = &rec[0][48_000..rec[0].len() - 4800];
        10.0 * (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).log10()
    };
    let before = rms(&stack.record("mico_mic", 3.0, false).unwrap());
    assert!(
        (before + 30.0).abs() < 1.5,
        "noise reaches Mico Mic at {before:.1} dB"
    );

    let id = match c
        .request(Request::AddEffect {
            plugin: RNNOISE.into(),
        })
        .unwrap()
    {
        Response::Effect(e) => e.id,
        other => panic!("{other:?}"),
    };
    assert!(
        wait_until(Duration::from_secs(10), || effect(&mut c, &id).status
            == mico_ipc::EffectStatus::Running),
        "{:?}\n{}",
        effect(&mut c, &id),
        d.log()
    );
    let e = effect(&mut c, &id);
    assert!(e.params.iter().any(|p| p.key == "vad_threshold"), "{e:?}");
    let after = rms(&stack.record("mico_mic", 4.0, false).unwrap());
    assert!(
        after < before - 20.0,
        "RNNoise attenuates noise: {before:.1} -> {after:.1} dB\n{}",
        d.log()
    );

    // a control set through Mico reaches the plugin (LV2 patch:Set): mix 0 = dry
    c.request(Request::SetEffectParam {
        effect: id.clone(),
        key: "mix".into(),
        value: 0.0,
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let dry = rms(&stack.record("mico_mic", 3.0, false).unwrap());
    assert!(
        (dry - before).abs() < 1.0,
        "mix 0 is dry: {dry:.1} vs {before:.1} dB"
    );

    let report = match c.request(Request::Doctor).unwrap() {
        Response::Doctor { report } => report,
        other => panic!("{other:?}"),
    };
    eprintln!(
        "RNNoise live: noise {before:.1} dB -> {after:.1} dB; mix 0: {dry:.1} dB; effects {:#}",
        serde_json::json!({
            "bridge_latency_samples": report["effects"]["bridge_latency_samples"],
            "underruns": report["effects"]["underruns"],
            "realtime": report["effects"]["realtime"],
        })
    );
    assert_cushion_holds(&stack, &mut c, &report);
}

/// LSP Plugins 1.2.37 (a real community CLAP bundle with 198 plugins in one file, loaded
/// as-is): the daemon's scan lists the whole bundle (its 10 MB scan output once made the
/// scanner report it as hung) and LSP Compressor Mono compresses the live mic. Needs
/// `sh scripts/fetch-test-plugins.sh`; skipped otherwise.
#[test]
fn lsp_clap_bundle_is_scanned_and_compresses_the_live_mic() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-plugins/lsp-1.2.37/extracted/usr/lib/clap");
    if !dir.join("lsp-plugins.clap").exists() {
        eprintln!("LSP not fetched (sh scripts/fetch-test-plugins.sh); skipping");
        return;
    }
    let Some(stack) = stack() else { return };
    build_effects();
    const COMP: &str = "clap:in.lsp-plug.compressor_mono";
    // CLAP param ids of LSP Compressor Mono
    const ATTACK_THRESHOLD: &str = "1494456044";
    const RATIO: &str = "1503151474";
    // a loud steady tone: -9 dBFS rms
    let tone = sine(440.0, -6.0, 48_000);
    let _mic = stack.fake_mic("test_mic", &tone).unwrap();
    let dir_s = dir.display().to_string();
    let d = stack
        .spawn_micod_with(
            &micod_bin(),
            &config(""),
            &[("MICO_PLUGIN_PATH", &dir_s), ("MICO_PLUGIN_PATH_ONLY", "1")],
        )
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    wait_plugin(&mut c, COMP);
    let list = match c.request(Request::ListPlugins).unwrap() {
        Response::Plugins(l) => l,
        other => panic!("{other:?}"),
    };
    let lsp = list
        .plugins
        .iter()
        .filter(|p| p.reference.starts_with("clap:in.lsp-plug."))
        .count();
    assert!(lsp >= 150, "the whole bundle is listed: {lsp} LSP plugins");
    assert!(
        !list.problems.iter().any(|p| p.path.contains("lsp-plugins")),
        "{:?}",
        list.problems
    );

    let rms = |rec: &[Vec<f32>]| {
        let x = &rec[0][48_000..rec[0].len() - 4800];
        10.0 * (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).log10()
    };
    let before = rms(&stack.record("mico_mic", 3.0, false).unwrap());
    assert!(
        (before + 9.0).abs() < 1.5,
        "tone reaches Mico Mic at {before:.1} dB"
    );

    let id = match c
        .request(Request::AddEffect {
            plugin: COMP.into(),
        })
        .unwrap()
    {
        Response::Effect(e) => e.id,
        other => panic!("{other:?}"),
    };
    assert!(
        wait_until(Duration::from_secs(10), || effect(&mut c, &id).status
            == mico_ipc::EffectStatus::Running),
        "{:?}\n{}",
        effect(&mut c, &id),
        d.log()
    );
    for (key, value) in [(ATTACK_THRESHOLD, -40.0), (RATIO, 1.0)] {
        c.request(Request::SetEffectParam {
            effect: id.clone(),
            key: key.into(),
            value,
        })
        .unwrap();
    }
    std::thread::sleep(Duration::from_millis(500));
    let after = rms(&stack.record("mico_mic", 3.0, false).unwrap());
    assert!(
        after < before - 10.0,
        "LSP Compressor compresses: {before:.1} -> {after:.1} dB\n{}",
        d.log()
    );
    let report = match c.request(Request::Doctor).unwrap() {
        Response::Doctor { report } => report,
        other => panic!("{other:?}"),
    };
    eprintln!(
        "LSP live: {lsp} plugins listed; tone {before:.1} dB -> {after:.1} dB; effects {:#}",
        serde_json::json!({
            "bridge_latency_samples": report["effects"]["bridge_latency_samples"],
            "underruns": report["effects"]["underruns"],
            "realtime": report["effects"]["realtime"],
        })
    );
    assert_cushion_holds(&stack, &mut c, &report);
}

#[test]
fn streamed_playback_instances_keep_independent_transport() {
    use mico_ipc::{Event, PlaybackState, Topic, Transport};

    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    let mut c = connect(&d.socket);
    add_private_board(&mut c);
    let bg = write_clip(stack.dir(), "bed", CLIP_HZ, CLIP_DB - 6.0, 62.0);
    import(&mut c, &bg, "bed");
    let Response::Waveform { peaks, .. } =
        c.request(Request::Waveform { clip: "bed".into() }).unwrap()
    else {
        panic!("no waveform")
    };
    assert_eq!(peaks.len(), 256);
    assert!(
        peaks.iter().all(|&p| p > 0),
        "a steady tone fills every slice: {peaks:?}"
    );
    c.request(Request::UpdateClip {
        clip: "bed".into(),
        patch: mico_ipc::ClipPatch {
            retrigger: Some(mico_ipc::RetriggerName::Overlap),
            ..Default::default()
        },
    })
    .unwrap();

    let start = |c: &mut Client, board: Option<&str>| match c
        .request(Request::Play {
            clip: "bed".into(),
            gain_db: None,
            board: board.map(Into::into),
        })
        .unwrap()
    {
        Response::Played { playback: Some(id) } => id,
        reply => panic!("unexpected reply {reply:?}"),
    };
    let change = |c: &mut Client, id, action| match c
        .request(Request::Transport {
            playback: id,
            action,
        })
        .unwrap()
    {
        Response::Playbacks { playbacks } => playbacks,
        reply => panic!("unexpected reply {reply:?}"),
    };
    let mic = start(&mut c, None);
    let local = start(&mut c, Some("private"));
    assert_ne!(mic, local);
    change(&mut c, local, Transport::Pause);
    change(&mut c, local, Transport::Seek { secs: 37.5 });
    change(&mut c, mic, Transport::Seek { secs: 61.75 });
    change(&mut c, mic, Transport::Loop { on: true });
    change(&mut c, mic, Transport::Gain { db: -4.0 });

    // A reconnect gets the full snapshot, including the paused instance's seek.
    let mut second = connect(&d.socket);
    second
        .request(Request::Subscribe {
            topics: vec![Topic::Voices],
        })
        .unwrap();
    let Some(Event::Playbacks { playbacks }) =
        second.next_event(Some(Duration::from_secs(3))).unwrap()
    else {
        panic!("missing playback snapshot")
    };
    assert_eq!(playbacks.len(), 2);
    let a = playbacks.iter().find(|p| p.id == mic).unwrap();
    assert_eq!(a.gain_db, -4.0);
    assert_eq!(a.board, "board");
    assert!(a.looping);
    let b = playbacks.iter().find(|p| p.id == local).unwrap();
    assert_eq!(b.state, PlaybackState::Paused);
    assert_eq!(b.board, "private");
    assert_eq!(b.position_secs, 37.5);
    let end = std::time::Instant::now() + Duration::from_secs(4);
    loop {
        assert!(
            std::time::Instant::now() < end,
            "no playhead advanced after the loop"
        );
        if let Some(Event::Positions { positions }) =
            second.next_event(Some(Duration::from_millis(500))).unwrap()
            && positions
                .iter()
                .any(|p| p.id == mic && (0.1..6.0).contains(&p.secs))
        {
            assert!(
                positions.iter().all(|p| p.id != local),
                "paused instance advanced"
            );
            break;
        }
    }

    change(&mut c, local, Transport::Resume);
    let fading = change(&mut c, mic, Transport::FadeOut { secs: 1.0 });
    assert!(
        fading
            .iter()
            .any(|p| p.id == mic && p.state == PlaybackState::Stopping),
        "a fading instance is listed as stopping: {fading:?}"
    );
    assert!(wait_until(
        Duration::from_secs(3),
        || matches!(c.request(Request::ListPlaybacks).unwrap(), Response::Playbacks {playbacks}
            if playbacks.len() == 1 && playbacks[0].id == local
                && playbacks[0].position_secs > 37.5)
    ));

    if let Some(cli) = std::env::var_os("MICO_CLI_BIN") {
        let listing = stack
            .cmd(&cli)
            .args(["--no-start", "--json", "playing"])
            .output()
            .unwrap();
        assert!(listing.status.success(), "{listing:?}");
        let inspected: Vec<mico_ipc::PlaybackInfo> =
            serde_json::from_slice(&listing.stdout).unwrap();
        assert_eq!(inspected[0].id, local);
        let stopped = stack
            .cmd(cli)
            .args(["--no-start", "transport", &local.to_string(), "fade", "0.3"])
            .output()
            .unwrap();
        assert!(stopped.status.success(), "{stopped:?}");
    } else {
        change(&mut c, local, Transport::Stop);
    }
    assert!(wait_until(
        Duration::from_secs(3),
        || matches!(c.request(Request::ListPlaybacks).unwrap(), Response::Playbacks {playbacks}
            if playbacks.is_empty())
    ));
}

#[test]
fn protocol_1_clients_are_told_to_update() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    use mico_ipc::{ENVELOPE_VERSION, Proto, RequestEnvelope, ServerEnvelope, decode, encode};

    let Some(stack) = stack() else { return };
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    let _c = connect(&d.socket);
    let mut old = BufReader::new(UnixStream::connect(&d.socket).unwrap());
    old.get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        old.get_mut(),
        "{}",
        encode(&RequestEnvelope {
            v: ENVELOPE_VERSION,
            id: 1,
            req: Request::Hello {
                proto: Proto { major: 1, minor: 5 },
                client: "legacy".into(),
            },
        })
        .trim_end()
    )
    .unwrap();
    let mut line = String::new();
    old.read_line(&mut line).unwrap();
    let reply = decode::<ServerEnvelope>(&line).unwrap();
    assert_eq!(reply.err.map(|e| e.code), Some(ErrorCode::ProtocolMismatch));
}

#[test]
fn a_private_board_stays_private_through_apply_and_host_crash() {
    let Some(stack) = stack() else { return };
    build_effects();
    stack.null_sink("test_phones").unwrap();
    let quiet = sine(MIC_HZ, QUIET_DB, 48_000);
    let _mic = stack.fake_mic("test_mic", &quiet).unwrap();
    let config = config("").replace("monitor = \"none\"", "monitor = \"test_phones\"");
    let d = stack
        .spawn_micod_with(&micod_bin(), &config, &[("MICO_PLUGIN_PATH_ONLY", "1")])
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    let plugin = mico_fx::hints::INPUT_SENSITIVITY;
    wait_plugin(&mut c, plugin);
    add_private_board(&mut c);
    let Response::Graph(original) = c.request(Request::GetGraph).unwrap() else {
        panic!("expected routing snapshot");
    };
    let revision = original.graph.revision;
    let mut graph = original.graph.clone();
    let private_cable = graph.links_from("private").next().unwrap().id.clone();
    mico_graph::insert_on_link(
        &mut graph,
        &private_cable,
        mico_graph::Node::new("board-gate", mico_graph::NodeKind::plugin(plugin)),
    )
    .unwrap();
    let apply = |graph, base_revision| Request::ApplyGraph {
        graph,
        base_revision,
        accept_warnings: false,
    };
    let Response::Graph(applied) = c.request(apply(graph, revision)).unwrap() else {
        panic!("expected applied graph")
    };
    assert!(applied.graph.revision > revision);
    assert_eq!(
        c.request(apply(original.graph, revision))
            .unwrap_err()
            .code(),
        Some(ErrorCode::Conflict)
    );
    let mut invalid = applied.graph.clone();
    invalid.links.push(mico_graph::Link::new(
        "into-nothing",
        ("private", "out"),
        ("nowhere", "in"),
    ));
    assert_eq!(
        c.request(apply(invalid, applied.graph.revision))
            .unwrap_err()
            .code(),
        Some(ErrorCode::InvalidGraph)
    );
    assert!(
        wait_until(Duration::from_secs(10), || {
            effect(&mut c, "board-gate").status == mico_ipc::EffectStatus::Running
        }),
        "private gate not running: {}",
        d.log()
    );

    let clip = write_clip(stack.dir(), "private tone", CLIP_HZ, CLIP_DB, 5.0);
    import(&mut c, &clip, "private tone");
    let capture = stack.start_recording("mico_mic").unwrap();
    std::thread::sleep(Duration::from_millis(800));
    c.request(Request::Play {
        clip: "private tone".into(),
        gain_db: None,
        board: Some("private".into()),
    })
    .unwrap();
    let headphones = stack.record("test_phones", 0.9, true).unwrap();
    assert!(tone_db(&headphones[0][4800..], CLIP_HZ) > CLIP_DB - 3.0);
    let pid = host_pid(&mut c).expect("host running");
    // SAFETY: signal only the host created by this private test daemon.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
    assert!(
        wait_until(Duration::from_secs(2), || {
            host_pid(&mut c).is_some_and(|now| now != pid)
        }),
        "host did not restart: {}",
        d.log()
    );

    let audio = capture.finish().unwrap();
    assert!(audio[0].len() > 48_000);
    for channel in &audio {
        assert!(
            channel
                .chunks_exact(4800)
                .all(|window| tone_db(window, CLIP_HZ) < -75.0),
            "private clip leaked into the call"
        );
    }
    let Response::Graph(active) = c.request(Request::GetGraph).unwrap() else {
        panic!("expected routing snapshot");
    };
    assert_eq!(active.graph, applied.graph);
}

#[test]
#[ignore = "requires a native Vital VST3 bundle in MICO_TEST_VITAL_VST3"]
fn vital_vocoder_routes_live_voice_and_carrier_to_mico_mic() {
    use mico_ipc::{Event, Topic};

    let bundle =
        PathBuf::from(std::env::var_os("MICO_TEST_VITAL_VST3").expect("set Vital.vst3 path"));
    let stack = stack().expect("private PipeWire tools are required");
    build_effects();
    stack.null_sink("test_phones").unwrap();
    let _mic = stack
        .fake_mic("test_mic", &sine(145.0, MIC_DB, 48_000))
        .unwrap();
    let path = bundle.parent().unwrap().to_str().unwrap();
    let d = stack
        .spawn_micod_with(
            &micod_bin(),
            &config("").replace("monitor = \"none\"", "monitor = \"test_phones\""),
            &[
                ("MICO_PLUGIN_PATH", path),
                ("MICO_PLUGIN_PATH_ONLY", "1"),
                ("DISPLAY", ""),
            ],
        )
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    wait_plugin(&mut c, "vst3:56535456697461766974616c00000000");
    let Response::Effect(vital) = c
        .request(Request::AddEffect {
            plugin: "Vital".into(),
        })
        .unwrap()
    else {
        panic!("could not add Vital: {}", d.log())
    };
    assert!(
        wait_until(Duration::from_secs(10), || {
            effect(&mut c, &vital.id).status == mico_ipc::EffectStatus::Running
        }),
        "Vital did not start: {}",
        d.log()
    );
    c.request(Request::Subscribe {
        topics: vec![Topic::State, Topic::Meters],
    })
    .unwrap();
    assert!(matches!(
        c.request(Request::OpenPluginEditor {
            effect: vital.id.clone(),
        })
        .unwrap(),
        Response::Ok
    ));
    assert!(
        wait_until(Duration::from_secs(5), || {
            matches!(
                c.next_event(Some(Duration::from_millis(100))).unwrap(),
                Some(Event::PluginEditorFailed { plugin, error })
                    if plugin == "Vital" && error.contains("X11")
            )
        }),
        "the editor failure did not reach the client"
    );
    assert!(matches!(
        c.request(Request::AddVoiceVocoder {
            effect: vital.id.clone()
        })
        .unwrap(),
        Response::Ok
    ));
    let Response::Graph(mut info) = c.request(Request::GetGraph).unwrap() else {
        panic!("no graph")
    };
    let vocoder = info
        .graph
        .nodes
        .iter()
        .find(|node| matches!(node.kind, mico_graph::NodeKind::Vocoder { .. }))
        .unwrap();
    assert!(
        info.graph
            .links_to(&vocoder.id)
            .any(|link| link.from.node == vital.id && link.to.port == "carrier")
    );
    assert!(
        info.graph
            .links_to(&vocoder.id)
            .any(|link| link.from.node == mico_graph::MIC && link.to.port == "voice")
    );
    let note = |velocity| Request::InstrumentNote {
        effect: vital.id.clone(),
        pitch: 48,
        velocity,
    };
    assert!(info.graph.reaches(
        &mico_graph::Endpoint::new(&vocoder.id, "out"),
        mico_graph::HEADPHONES
    ));
    assert!(
        stack.wait_node("mico_capture", Duration::from_secs(10)),
        "a live microphone route to the headphones should open capture: {}",
        d.log()
    );
    let voice_port = mico_graph::Endpoint::new(&vocoder.id, "voice");
    assert!(
        wait_until(Duration::from_secs(5), || {
            matches!(
                c.next_event(Some(Duration::from_millis(100))).unwrap(),
                Some(Event::Meters(meters))
                    if meters.ports.get(&voice_port).is_some_and(|level| level.peak > -30.0)
            )
        }),
        "the vocoder did not receive voice audio: {}",
        d.log()
    );
    assert!(matches!(c.request(note(100)).unwrap(), Response::Ok));
    // Record the sink's monitor, with no app recording Mico Mic and without Test mic.
    let headphones = stack.record("test_phones", 2.0, true).unwrap();
    let headphone_peak = peak(&headphones[0][24_000..]);
    assert!(
        headphone_peak > 0.005,
        "vocoder headphone preview peak {headphone_peak}: {}",
        d.log()
    );
    assert!(matches!(c.request(note(0)).unwrap(), Response::Ok));
    let vocoder_id = vocoder.id.clone();
    let mico_graph::NodeKind::Vocoder { settings } =
        &mut info.graph.node_mut(&vocoder_id).unwrap().kind
    else {
        unreachable!();
    };
    settings.bands = 24;
    settings.low_hz = 110;
    settings.high_hz = 8500;
    let revision = info.graph.revision;
    let dry = info
        .graph
        .links
        .iter_mut()
        .find(|link| link.id == "mic-call")
        .unwrap();
    dry.from = mico_graph::Endpoint::new(&vocoder_id, "out");
    assert!(matches!(
        c.request(Request::ApplyGraph {
            graph: info.graph,
            base_revision: revision,
            accept_warnings: false,
        })
        .unwrap(),
        Response::Graph(_)
    ));
    let silent = stack.record("mico_mic", 2.0, false).unwrap();
    assert!(
        peak(&silent[0][48_000..]) < 0.001,
        "voice leaked without a carrier"
    );
    assert!(matches!(c.request(note(100)).unwrap(), Response::Ok));
    let sounding = stack.record("mico_mic", 2.0, false).unwrap();
    let signal = &sounding[0][48_000..];
    assert!(peak(signal) > 0.005, "vocoder stayed silent: {}", d.log());
    assert!(
        tone_db(signal, 145.0) < MIC_DB - 20.0,
        "dry microphone leaked into the call"
    );
    assert!(matches!(c.request(note(0)).unwrap(), Response::Ok));
    let released = stack.record("mico_mic", 2.0, false).unwrap();
    assert!(
        peak(&released[0][48_000..]) < 0.001,
        "carrier note did not release"
    );

    let initial = effect(&mut c, &vital.id);
    let volume = initial
        .params
        .iter()
        .find(|p| {
            p.name.eq_ignore_ascii_case("volume") || p.name.eq_ignore_ascii_case("master volume")
        })
        .expect("Vital's master volume");
    c.request(Request::SetEffectParam {
        effect: vital.id.clone(),
        key: volume.key.clone(),
        value: 0.0,
    })
    .unwrap();
    let state = stack.dir().join("state/mico/plugins").join(format!(
        "{}-56535456697461766974616c00000000.state",
        vital.id
    ));
    assert!(
        wait_until(Duration::from_secs(5), || state.is_file()),
        "plugin state file missing"
    );
    let pid = host_pid(&mut c).expect("private effects host");
    // SAFETY: This is the effect host spawned by this test's private daemon.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    assert!(wait_until(Duration::from_secs(10), || {
        host_pid(&mut c).is_some_and(|current| current != pid)
            && effect(&mut c, &vital.id).status == mico_ipc::EffectStatus::Running
    }));
    assert!(matches!(c.request(note(100)).unwrap(), Response::Ok));
    let restored = stack.record("mico_mic", 2.0, false).unwrap();
    assert!(
        peak(&restored[0][48_000..]) < 0.001,
        "Vital lost the saved volume after host restart"
    );
}

#[test]
#[ignore = "requires the Steinberg again.vst3 test bundle in MICO_TEST_AGAIN_VST3"]
fn vst3_sidechain_receives_its_own_routing_cable() {
    let bundle =
        PathBuf::from(std::env::var_os("MICO_TEST_AGAIN_VST3").expect("set again.vst3 path"));
    let stack = stack().expect("private PipeWire tools are required");
    build_effects();
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack
        .spawn_micod_with(
            &micod_bin(),
            &config(""),
            &[
                (
                    "MICO_PLUGIN_PATH",
                    bundle.parent().unwrap().to_str().unwrap(),
                ),
                ("MICO_PLUGIN_PATH_ONLY", "1"),
            ],
        )
        .unwrap();
    let mut c = connect(&d.socket);
    const SIDECHAIN: &str = "vst3:41347fd6fed64094afbb12b7dba1d441";
    wait_plugin(&mut c, SIDECHAIN);
    let Response::Effect(plugin) = c
        .request(Request::AddEffect {
            plugin: SIDECHAIN.into(),
        })
        .unwrap()
    else {
        panic!("could not add AGain SideChain: {}", d.log())
    };
    assert!(
        wait_until(Duration::from_secs(10), || {
            effect(&mut c, &plugin.id).status == mico_ipc::EffectStatus::Running
        }),
        "AGain did not start: {}",
        d.log()
    );
    let Response::Graph(mut info) = c.request(Request::GetGraph).unwrap() else {
        panic!("expected graph");
    };
    assert!(
        info.graph
            .node(&plugin.id)
            .unwrap()
            .kind
            .inputs()
            .iter()
            .any(|p| p.name == "sidechain")
    );
    info.graph
        .links
        .iter_mut()
        .find(|link| link.id == "board-call")
        .unwrap()
        .to = mico_graph::Endpoint::new(&plugin.id, "sidechain");
    assert!(matches!(
        c.request(Request::ApplyGraph {
            base_revision: info.graph.revision,
            graph: info.graph,
            accept_warnings: false,
        })
        .unwrap(),
        Response::Graph(_)
    ));

    let clip = write_clip(stack.dir(), "aux", CLIP_HZ, -18.0, 2.0);
    import(&mut c, &clip, "aux");
    let capture = stack.start_recording("mico_mic").unwrap();
    std::thread::sleep(Duration::from_millis(1_000));
    c.request(Request::Play {
        clip: "aux".into(),
        gain_db: None,
        board: None,
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(2_200));
    let audio = capture.finish().unwrap();
    let signal = &audio[0];
    let (start, end) = mico_testkit::signal::tone_span(signal, CLIP_HZ, -40.0)
        .unwrap_or_else(|| panic!("sidechain was silent: {}", d.log()));
    let during = &signal[start + 4800..end - 4800];
    assert!((tone_db(during, CLIP_HZ) + 18.0).abs() < 1.0);
    assert!((tone_db(during, MIC_HZ) - MIC_DB).abs() < 1.0);
    let before = &signal[start - 12_000..start - 4_800];
    assert!(tone_db(before, CLIP_HZ) < -55.0);
}

/// A profile as Mico 0.1 with routing version 1 wrote it (config version 3 with its mixer
/// levels, a routing file whose board `call` send also feeds the headphones): the daemon
/// starts, migrates it once and keeps the levels.
#[test]
fn a_routing_version_1_profile_starts_and_migrates() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let config = "config_version = 3\n[audio]\nmic = \"test_mic\"\nmonitor = \"none\"\n\
                  [mix]\nmic_db = 6.0\nclips_to_mic_db = 0.0\nclips_to_monitor_db = -3.5\n\
                  mic_to_monitor_db = 6.0\n[clips]\nnormalize = false\n[effects]\nmic = []\n";
    let routing = stack.dir().join("config/mico/routing.toml");
    std::fs::create_dir_all(routing.parent().unwrap()).unwrap();
    std::fs::write(
        &routing,
        "routing_version = 1\nrevision = 91\n\
         [[node]]\nid = \"mic\"\nkind = \"microphone\"\n\
         [[node]]\nid = \"board\"\nkind = \"soundboard\"\n\
         [[node]]\nid = \"call\"\nkind = \"mico_mic\"\n\
         [[node]]\nid = \"headphones\"\nkind = \"headphones\"\n\
         [[link]]\nid = \"link-2\"\nfrom = \"board:call\"\nto = \"headphones:in\"\ngain_db = 0.0\n\
         [[link]]\nid = \"link-3\"\nfrom = \"board:call\"\nto = \"call:in\"\ngain_db = 0.0\n",
    )
    .unwrap();
    let d = stack
        .spawn_micod(&micod_bin(), config)
        .unwrap_or_else(|e| panic!("{e}"));
    let mut c = connect(&d.socket);
    let Response::Graph(info) = c.request(Request::GetGraph).unwrap() else {
        panic!("expected routing snapshot");
    };
    assert_eq!(
        mico_graph::validate(&info.graph),
        vec![],
        "{:#?}",
        info.graph
    );
    assert_eq!(info.graph.node("mic").unwrap().kind.gain_db(), Some(6.0));
    assert!(
        std::fs::read_to_string(&routing)
            .unwrap()
            .starts_with("routing_version = 2")
    );
    let _ = d.log();
}

/// Mico's test plugins (`mico-fx-testplugins`) as a CLAP bundle in a folder of the stack.
fn test_plugins(stack: &AudioStack) -> PathBuf {
    build_effects();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let st = std::process::Command::new(env!("CARGO"))
        .args(["build", "-q", "-p", "mico-fx-testplugins"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(st.success());
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let plugins = stack.dir().join("test-plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::copy(
        target.join("debug/libmico_fx_testplugins.so"),
        plugins.join("mico-tests.clap"),
    )
    .unwrap();
    plugins
}

#[test]
fn an_lfo_moves_a_plugin_control_and_lets_go_when_off() {
    let Some(stack) = stack() else { return };
    let plugins = test_plugins(&stack);
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack
        .spawn_micod_with(
            &micod_bin(),
            &config(""),
            &[
                ("MICO_PLUGIN_PATH", plugins.to_str().unwrap()),
                ("MICO_PLUGIN_PATH_ONLY", "1"),
            ],
        )
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    wait_plugin(&mut c, "clap:mico.test.gain");
    let Response::Effect(gain) = c
        .request(Request::AddEffect {
            plugin: "clap:mico.test.gain".into(),
        })
        .unwrap()
    else {
        panic!("no effect")
    };
    assert!(wait_until(Duration::from_secs(10), || effect(
        &mut c, &gain.id
    )
    .status
        == mico_ipc::EffectStatus::Running));
    let Response::Graph(info) = c.request(Request::GetGraph).unwrap() else {
        panic!("no graph")
    };
    let mut g = info.graph;
    let lfo = g.add_node(mico_graph::NodeKind::Lfo {
        target: mico_graph::ModTarget {
            target_node: Some(gain.id.clone()),
            target_param: Some("0".into()),
            min: -40.0,
            max: 0.0,
        },
        rate_hz: 2.0,
        shape: mico_graph::LfoShape::Square,
        phase: 0.0,
        skew: 0.5,
    });
    c.request(Request::ApplyGraph {
        base_revision: g.revision,
        graph: g.clone(),
        accept_warnings: true,
    })
    .unwrap();
    // the mic tone, in 50 ms windows, swings between loud and 40 dB quieter
    let rec = stack.record("mico_mic", 2.0, false).unwrap();
    let levels: Vec<f32> = rec[0][24_000..]
        .chunks(2400)
        .map(|w| tone_db(w, MIC_HZ))
        .collect();
    let (lo, hi) = levels
        .iter()
        .fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
    assert!(
        hi - lo > 20.0,
        "the LFO moves the gain: {levels:?}\n{}",
        d.log()
    );

    // turned off, the control goes back to its own value (0 dB): steady again
    let Response::Graph(info) = c.request(Request::GetGraph).unwrap() else {
        panic!("no graph")
    };
    let mut g = info.graph;
    g.node_mut(&lfo).unwrap().enabled = false;
    c.request(Request::ApplyGraph {
        base_revision: g.revision,
        graph: g,
        accept_warnings: true,
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let rec = stack.record("mico_mic", 1.5, false).unwrap();
    let levels: Vec<f32> = rec[0][24_000..]
        .chunks(2400)
        .map(|w| tone_db(w, MIC_HZ))
        .collect();
    let (lo, hi) = levels
        .iter()
        .fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
    assert!(hi - lo < 3.0, "steady once the LFO is off: {levels:?}");
    assert!(lo > MIC_DB - 6.0, "at the gain's own level: {levels:?}");
}

#[test]
fn a_clap_instrument_plays_notes_into_mico_mic() {
    let Some(stack) = stack() else { return };
    let plugins = test_plugins(&stack);
    let _mic = stack
        .fake_mic("test_mic", &sine(MIC_HZ, QUIET_DB, 48_000))
        .unwrap();
    let d = stack
        .spawn_micod_with(
            &micod_bin(),
            &config(""),
            &[
                ("MICO_PLUGIN_PATH", plugins.to_str().unwrap()),
                ("MICO_PLUGIN_PATH_ONLY", "1"),
            ],
        )
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    wait_plugin(&mut c, "clap:mico.test.synth");
    let Response::Effect(synth) = c
        .request(Request::AddEffect {
            plugin: "clap:mico.test.synth".into(),
        })
        .unwrap()
    else {
        panic!("no effect")
    };
    assert!(
        wait_until(Duration::from_secs(10), || effect(&mut c, &synth.id).status
            == mico_ipc::EffectStatus::Running),
        "{}",
        d.log()
    );
    // an instrument is a source: put it on Mico Mic
    let Response::Graph(info) = c.request(Request::GetGraph).unwrap() else {
        panic!("no graph")
    };
    let mut g = info.graph;
    assert!(g.node(&synth.id).unwrap().kind.is_plugin_source());
    g.connect(
        &mico_graph::Endpoint::new(&synth.id, "out"),
        &mico_graph::Endpoint::new(mico_graph::CALL, "in"),
    );
    c.request(Request::ApplyGraph {
        base_revision: g.revision,
        graph: g,
        accept_warnings: true,
    })
    .unwrap();
    let note = |pitch: u8, velocity: u8| Request::InstrumentNote {
        effect: synth.id.clone(),
        pitch,
        velocity,
    };
    let silent = stack.record("mico_mic", 1.0, false).unwrap();
    assert!(
        tone_db(&silent[0][4800..], 440.0) < -60.0,
        "silent before a note"
    );
    c.request(note(69, 100)).unwrap();
    c.request(note(76, 100)).unwrap();
    let playing = stack.record("mico_mic", 2.0, false).unwrap();
    let a4 = tone_db(&playing[0][24_000..], 440.0);
    let e5 = tone_db(&playing[0][24_000..], 659.26);
    assert!(
        a4 > -30.0 && e5 > -30.0,
        "both notes sound: {a4:.1} / {e5:.1} dB\n{}",
        d.log()
    );
    assert_eq!(effect(&mut c, &synth.id).held_notes, vec![69, 76]);
    c.request(note(69, 0)).unwrap();
    assert_eq!(effect(&mut c, &synth.id).held_notes, vec![76]);
    let one = stack.record("mico_mic", 2.0, false).unwrap();
    assert!(tone_db(&one[0][24_000..], 440.0) < -60.0, "A4 released");
    assert!(tone_db(&one[0][24_000..], 659.26) > -30.0, "E5 still held");
    c.request(note(76, 0)).unwrap();
    assert!(effect(&mut c, &synth.id).held_notes.is_empty());

    // switching the instrument off releases what it holds
    c.request(note(60, 100)).unwrap();
    c.request(Request::SetEffectEnabled {
        effect: synth.id.clone(),
        on: false,
    })
    .unwrap();
    assert!(effect(&mut c, &synth.id).held_notes.is_empty());
    c.request(Request::SetEffectEnabled {
        effect: synth.id.clone(),
        on: true,
    })
    .unwrap();

    // a Keyboard on the patch plays it through a notes cable
    let Response::Graph(info) = c.request(Request::GetGraph).unwrap() else {
        panic!("no graph")
    };
    let mut g = info.graph;
    let keys = g.add_node(mico_graph::NodeKind::Keyboard);
    g.connect(
        &mico_graph::Endpoint::new(&keys, "notes"),
        &mico_graph::Endpoint::new(&synth.id, "notes"),
    );
    c.request(Request::ApplyGraph {
        base_revision: g.revision,
        graph: g,
        accept_warnings: true,
    })
    .unwrap();
    let key = |pitch: u8, velocity: u8| Request::KeyboardNote {
        keyboard: keys.clone(),
        pitch,
        velocity,
    };
    c.request(key(60, 100)).unwrap();
    let c4 = stack.record("mico_mic", 2.0, false).unwrap();
    let level = tone_db(&c4[0][24_000..], 261.63);
    assert!(
        level > -30.0,
        "the keyboard's C4 plays: {level:.1} dB\n{}",
        d.log()
    );
    // the Keyboard's notes count as held, so the instrument's Play button follows them
    assert_eq!(effect(&mut c, &synth.id).held_notes, vec![60]);
    c.request(key(60, 0)).unwrap();
    assert!(effect(&mut c, &synth.id).held_notes.is_empty());
    let off = stack.record("mico_mic", 2.0, false).unwrap();
    assert!(tone_db(&off[0][24_000..], 261.63) < -60.0, "and stops");
}

#[test]
fn a_player_plays_its_tracks_in_turn_and_stops_after_the_last() {
    let Some(stack) = stack() else { return };
    let _mic = stack.fake_mic("test_mic", &[0.0; 256]).unwrap();
    let d = stack.spawn_micod(&micod_bin(), &config("")).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = connect(&d.socket);
    // a Player on Mico Mic, repeat off
    let Response::Graph(info) = c.request(Request::GetGraph).unwrap() else {
        panic!("no graph")
    };
    let mut g = info.graph;
    g.nodes.push(mico_graph::Node::new(
        "player",
        mico_graph::NodeKind::Player {
            gain_db: 0.0,
            settings: mico_graph::PlayerSettings {
                repeat: mico_graph::Repeat::Off,
                ..Default::default()
            },
        },
    ));
    g.connect(
        &mico_graph::Endpoint::new("player", "out"),
        &mico_graph::Endpoint::new(mico_graph::CALL, "in"),
    );
    assert!(matches!(
        c.request(Request::ApplyGraph {
            base_revision: g.revision,
            graph: g,
            accept_warnings: true,
        })
        .unwrap(),
        Response::Graph(_)
    ));
    // three tracks, imported into the Player
    let mut tracks = Vec::new();
    for (name, hz) in [("one", 500.0), ("two", 900.0), ("three", 1300.0)] {
        let path = write_clip(stack.dir(), name, hz, -18.0, 2.5);
        c.set_timeout(Some(Duration::from_secs(30))).unwrap();
        match c.request(Request::ImportClip {
            path: path.display().to_string(),
            name: Some(name.into()),
            board: Some("player".into()),
        }) {
            Ok(Response::Clip(info)) => {
                assert_eq!(info.board, "player");
                tracks.push(info.id);
            }
            other => panic!("import failed: {other:?}"),
        }
    }
    c.request(Request::Subscribe {
        topics: vec![mico_ipc::Topic::Voices],
    })
    .unwrap();
    let player = |action| Request::Player {
        player: "player".into(),
        action,
    };
    // what the Player plays, as its events say
    let playing = |c: &mut Client, want: Option<&str>, secs: u64| {
        wait_until(Duration::from_secs(secs), || {
            matches!(
                c.next_event(Some(Duration::from_millis(100))),
                Ok(Some(mico_ipc::Event::Players { players }))
                    if players.get("player").and_then(|p| p.clip.as_deref()) == want
            )
        })
    };
    // the first listener of Mico Mic takes a moment to start
    stack.record("mico_mic", 1.0, false).unwrap();
    assert!(matches!(
        c.request(player(mico_ipc::PlayerAction::Play { clip: None }))
            .unwrap(),
        Response::Ok
    ));
    let rec = stack.record("mico_mic", 1.0, false).unwrap();
    assert!(
        tone_db(&rec[0][12_000..], 500.0) > -24.0,
        "the first track plays"
    );
    assert!(
        playing(&mut c, Some(&tracks[1]), 5),
        "the second follows the first\n{}",
        d.log()
    );
    // Next skips to the third; after it, with repeat off, the Player stops
    c.request(player(mico_ipc::PlayerAction::Next)).unwrap();
    let rec = stack.record("mico_mic", 0.8, false).unwrap();
    assert!(
        tone_db(&rec[0][12_000..], 1300.0) > -24.0,
        "Next plays the third"
    );
    assert!(
        playing(&mut c, None, 5),
        "it stops after the last\n{}",
        d.log()
    );
    let rec = stack.record("mico_mic", 1.0, false).unwrap();
    assert!(tone_db(&rec[0][12_000..], 500.0) < -60.0);
    // a chosen track, then Stop
    c.request(player(mico_ipc::PlayerAction::Play {
        clip: Some("two".into()),
    }))
    .unwrap();
    assert!(playing(&mut c, Some(&tracks[1]), 3));
    c.request(player(mico_ipc::PlayerAction::Stop)).unwrap();
    assert!(playing(&mut c, None, 3));
    assert!(
        c.request(Request::Player {
            player: "nope".into(),
            action: mico_ipc::PlayerAction::Stop,
        })
        .is_err()
    );
}

/// `mico plugin install` from a registry mirror: the running daemon scans the new plugin and
/// lists the registry's entries from the index the CLI cached.
#[test]
fn a_registry_install_reaches_the_running_daemon() {
    use sha2::Digest;
    let Some(stack) = stack() else { return };
    let built = test_plugins(&stack).join("mico-tests.clap");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let st = std::process::Command::new(env!("CARGO"))
        .args(["build", "-q", "-p", "mico-cli"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(st.success());
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let cli = target.join("debug/mico");

    // A registry with one more plugin, its build served from a folder.
    let mirror = stack.dir().join("mirror");
    std::fs::create_dir_all(&mirror).unwrap();
    let asset = "mico-tests-0.1.0-linux-x86_64.clap";
    std::fs::copy(&built, mirror.join(asset)).unwrap();
    let bytes = std::fs::read(&built).unwrap();
    let sha: String = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut index = (*mico_registry::bundled()).clone();
    let mut pick = index.get("mico-delay").unwrap().clone();
    pick.id = "mico-tests".into();
    pick.name = "Mico Tests".into();
    pick.reference = "clap:mico.test.gain".into();
    pick.bundled = false;
    pick.presets.clear();
    pick.sources = vec![mico_ipc::PluginSource {
        label: "Mico's tests".into(),
        url: "https://github.com/paoloose/mico-the-micophone".into(),
        command: None,
    }];
    pick.downloads = vec![mico_ipc::fx::PluginDownload {
        platform: "linux-x86_64".into(),
        url: format!("{}{asset}", mico_registry::RELEASE_BASE),
        upstream: None,
        sha256: sha,
        archive: mico_ipc::fx::Archive::None,
        path: "mico-tests.clap".into(),
        files: vec![],
    }];
    index.plugins.push(pick);
    index.validate().unwrap();
    let index_file = mirror.join("index.json");
    std::fs::write(&index_file, serde_json::to_string(&index).unwrap()).unwrap();

    let empty = stack.dir().join("no-system-plugins");
    std::fs::create_dir_all(&empty).unwrap();
    let _mic = stack.fake_mic("test_mic", &mic_signal()).unwrap();
    let d = stack
        .spawn_micod_with(
            &micod_bin(),
            &config(""),
            &[
                ("MICO_PLUGIN_PATH", empty.to_str().unwrap()),
                ("MICO_PLUGIN_PATH_ONLY", "1"),
            ],
        )
        .unwrap();
    let mut c = connect(&d.socket);

    let out = stack
        .cmd(&cli)
        .args(["plugin", "install", "mico-tests", "--refresh"])
        .env(
            "MICO_REGISTRY_URL",
            format!("file://{}", index_file.display()),
        )
        .env(
            "MICO_REGISTRY_MIRROR",
            format!("file://{}", mirror.display()),
        )
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    // The daemon notices its plugin directory changed; no rescan needed.
    wait_plugin(&mut c, "clap:mico.test.gain");
    let Response::Plugins(list) = c.request(Request::ListPlugins).unwrap() else {
        panic!("no plugin list")
    };
    assert!(
        list.picks.iter().any(|p| p.id == "mico-tests"),
        "{:?}",
        list.picks
    );

    let out = stack
        .cmd(&cli)
        .args(["--json", "plugin", "list"])
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&out.stdout);
    assert!(listing.contains("\"id\": \"mico-tests\""), "{listing}");

    // Uninstalling by id takes it out of the running daemon too.
    let out = stack
        .cmd(&cli)
        .args(["plugin", "remove", "mico-tests"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let gone = wait_until(Duration::from_secs(30), || {
        matches!(c.request(Request::ListPlugins),
            Ok(Response::Plugins(l)) if !l.scanning && !l.plugins.iter().any(|p| p.reference == "clap:mico.test.gain"))
    });
    assert!(gone, "the daemon still lists the removed plugin");
    let out = stack
        .cmd(&cli)
        .args(["--json", "plugin", "list"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[]");
    let _ = d.log();
}
