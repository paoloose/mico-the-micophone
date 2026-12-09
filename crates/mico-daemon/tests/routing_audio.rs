//! Recorded routing acceptance against the actual daemon, host, and a private PipeWire.
#![cfg(all(feature = "pipewire", target_os = "linux"))]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use mico_graph::{CALL, Endpoint, Graph, Link, MIC, Node, NodeKind};
use mico_ipc::{Client, EffectStatus, Event, GraphInfo, Request, Response, Topic};
use mico_testkit::fixtures::{self, GATE_OFF, GATE_ON};
use mico_testkit::signal::{sine, tone_db};
use mico_testkit::stack::{Micod, wait_until};
use mico_testkit::{AudioStack, StackOptions};

// The first tone is at 8.5 wavelengths per 256-frame quantum. Additional frequencies
// distinguish a delay mismatch even if the bridge grows its cushion past one block.
const TONES_HZ: [f32; 3] = [1594.0, 1937.0, 2561.0];
const INPUT_DB: f32 = -18.0;
const HALF_DB: f32 = -6.020_6;

fn build_effects() {
    let success = std::process::Command::new(env!("CARGO"))
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "build",
            "--locked",
            "-q",
            "-p",
            "mico-fx-host",
            "-p",
            "mico-input-sensitivity",
        ])
        .status()
        .expect("build the actual plugin host and fixture plugin")
        .success();
    assert!(success);
}

fn start(stack: &AudioStack, bin: &Path, config: &str) -> (Micod, Client) {
    let daemon = stack
        .spawn_micod_with(bin, config, &[("MICO_PLUGIN_PATH_ONLY", "1")])
        .expect("start daemon");
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut client = Client::connect(&daemon.socket, "routing-audio").unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || {
            matches!(client.request(Request::ListEffects), Ok(Response::Effects { effects })
                if [GATE_ON, GATE_OFF].iter().all(|id| effects.iter().any(|fx|
                    fx.id == *id && fx.status == EffectStatus::Running)))
        }),
        "migrated plugins never started:\n{}",
        daemon.log()
    );
    let Response::Effects { effects } = client.request(Request::ListEffects).unwrap() else {
        panic!("expected the migrated effects");
    };
    for (id, threshold) in [(GATE_ON, -60.0), (GATE_OFF, -6.0)] {
        let fx = effects.iter().find(|fx| fx.id == id).unwrap();
        let index = fx.params.iter().position(|param| param.key == "0").unwrap();
        assert_eq!(fx.values[index], threshold, "migrated threshold for {id}");
    }
    (daemon, client)
}

fn routing(client: &mut Client) -> GraphInfo {
    match client.request(Request::GetGraph).unwrap() {
        Response::Graph(info) => info,
        reply => panic!("expected a routing snapshot, received {reply:?}"),
    }
}

fn apply(client: &mut Client, graph: Graph) -> Graph {
    let base_revision = graph.revision;
    match client
        .request(Request::ApplyGraph {
            base_revision,
            graph,
            accept_warnings: false,
        })
        .unwrap()
    {
        Response::Graph(info) => {
            assert_eq!(info.graph.revision, base_revision + 1);
            info.graph
        }
        reply => panic!("expected applied routing, received {reply:?}"),
    }
}

fn assert_recorded_level(stack: &AudioStack, expected_db: f32, phase: &str) {
    let recorded = stack.record("mico_mic", 2.5, false).unwrap();
    assert_eq!(recorded.len(), 2);
    for (channel, samples) in recorded.iter().enumerate() {
        assert!(
            samples.len() > 48_000 * 2,
            "{phase}: channel {channel} too short"
        );
        for hz in TONES_HZ {
            // Measure short windows independently. An isolated missing quantum changes the
            // phase for later windows but must not hide their actual signal level.
            let mut levels: Vec<f32> = samples[48_000..96_000]
                .chunks_exact(4800)
                .map(|window| tone_db(window, hz))
                .collect();
            levels.sort_by(f32::total_cmp);
            let level = levels[levels.len() / 2];
            assert!(
                (level - expected_db).abs() < 0.8,
                "{phase}: channel {channel}, {hz} Hz is {level:.2} dBFS, expected {expected_db:.2}"
            );
        }
    }
}

#[test]
fn application_node_taps_only_the_selected_app_and_reconnects() {
    let options = StackOptions::default();
    if std::env::var_os("MICO_SKIP_ITEST").is_some() || !AudioStack::available(options.kind) {
        eprintln!("PipeWire tools not available; skipping integration test");
        return;
    }
    let stack = AudioStack::start(options).expect("private PipeWire stack");
    let _speakers = stack.fake_mic("speakers", &[0.0; 256]).unwrap();
    let cfg = "[audio]\nmic = 'none'\nmonitor = 'none'\n";
    let bin = Path::new(env!("CARGO_BIN_EXE_micod-pipewire"));
    let mut daemon = stack
        .spawn_micod_with(bin, cfg, &[("MICO_PLUGIN_PATH_ONLY", "1")])
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut client = Client::connect(&daemon.socket, "application-routing").unwrap();

    let start_player = |id: &str, name: &str, title: &str, hz| {
        let file = stack.dir().join(format!("{title}.wav"));
        mico_testkit::wav::write_mono(&file, &sine(hz, -18.0, 48_000 * 30)).unwrap();
        stack
            .cmd("pw-cat")
            .args(["--playback", "--target", "speakers_feed", "--properties"])
            .arg(format!(
                r#"{{ application.id = {id} application.name = "{name}" media.name = "{title}" }}"#
            ))
            .arg(file)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut fallback = start_player(
        "mico.test.selected",
        "Selected Player",
        "Fallback window",
        2250.0,
    );
    let mut selected = start_player(
        "mico.test.selected",
        "Selected Player",
        "Preferred window",
        750.0,
    );
    let mut other = start_player("mico.test.other", "Other Player", "Other window", 1500.0);
    assert!(
        wait_until(Duration::from_secs(5), || {
            routing(&mut client)
                .applications
                .iter()
                .any(|app| app.title.as_deref() == Some("Preferred window"))
        }),
        "playback application was not listed: {:?}",
        routing(&mut client).applications
    );
    let mut snapshot = routing(&mut client);
    let application = snapshot
        .applications
        .into_iter()
        .find(|app| app.title.as_deref() == Some("Preferred window"))
        .unwrap();
    let selected_id = application.id.clone();
    assert_eq!(application.name, "Selected Player");
    snapshot.graph.nodes.push(Node::new(
        "selected-player",
        NodeKind::Application {
            application,
            exclusive: false,
        },
    ));
    let mut graph = apply(&mut client, snapshot.graph);
    client
        .request(Request::Subscribe {
            topics: vec![Topic::Meters],
        })
        .unwrap();
    let output = Endpoint::new("selected-player", "out");
    assert!(
        wait_until(Duration::from_secs(3), || matches!(
            client.next_event(Some(Duration::from_millis(100))),
            Ok(Some(Event::Meters(meters))) if meters.ports.get(&output).is_some_and(|meter| meter.rms > -25.0)
                && meters.output.rms < -75.0
        )),
        "an unconnected application should meter its output without reaching Mico Mic"
    );
    client
        .request(Request::Subscribe { topics: vec![] })
        .unwrap();
    graph.links.push(Link::new(
        "app-call",
        ("selected-player", "out"),
        (CALL, "in"),
    ));
    let applied = apply(&mut client, graph);

    let assert_call = |phase, hz, excluded| {
        let recording = stack.record("mico_mic", 1.7, false).unwrap();
        for channel in &recording {
            let samples = &channel[48_000..];
            let selected = tone_db(samples, hz);
            assert!(
                (-20.0..=-16.0).contains(&selected),
                "{phase}, app level {selected:.1} dBFS\n{}",
                daemon.log()
            );
            assert!(
                tone_db(samples, 1500.0) < -55.0,
                "an unrelated app leaked into Mico Mic"
            );
            assert!(
                tone_db(samples, excluded) < -55.0,
                "{phase}, wrong instance captured"
            );
        }
    };
    assert_call("preferred window", 750.0, 2250.0);
    let output = stack.record("speakers_feed", 1.5, true).unwrap();
    for hz in [750.0, 1500.0] {
        assert!(
            tone_db(&output[0][24_000..], hz) > -24.0,
            "the original output should still play {hz} Hz"
        );
    }

    selected.kill().unwrap();
    selected.wait().unwrap();
    assert_call("fallback window", 2250.0, 750.0);
    fallback.kill().unwrap();
    fallback.wait().unwrap();
    assert!(wait_until(Duration::from_secs(5), || {
        !routing(&mut client)
            .applications
            .iter()
            .any(|app| app.id == selected_id)
    }));
    let recording = stack.record("mico_mic", 1.3, false).unwrap();
    assert!(tone_db(&recording[0][24_000..], 750.0) < -75.0);
    assert_eq!(routing(&mut client).graph, applied);

    let mut selected = start_player(
        "mico.test.selected",
        "Selected Player",
        "Preferred window",
        750.0,
    );
    assert_call("after the application restarts", 750.0, 2250.0);
    selected.kill().unwrap();
    selected.wait().unwrap();
    other.kill().unwrap();
    other.wait().unwrap();

    client.request(Request::Shutdown).unwrap();
    assert_eq!(daemon.wait_exit(Duration::from_secs(5)), Some(0));
    let reopened = stack
        .spawn_micod_with(bin, cfg, &[("MICO_PLUGIN_PATH_ONLY", "1")])
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut client = Client::connect(&reopened.socket, "application-routing-reopened").unwrap();
    assert_eq!(routing(&mut client).graph, applied);
    let recording = stack.record("mico_mic", 1.3, false).unwrap();
    assert!(tone_db(&recording[0][24_000..], 750.0) < -75.0);
}

#[test]
fn an_application_only_to_mico_leaves_the_speakers_and_comes_back() {
    let options = StackOptions::default();
    if std::env::var_os("MICO_SKIP_ITEST").is_some() || !AudioStack::available(options.kind) {
        eprintln!("PipeWire tools not available; skipping integration test");
        return;
    }
    let stack = AudioStack::start(options).expect("private PipeWire stack");
    // the "speakers": a sink whose monitor we record
    stack.null_sink("speakers").unwrap();
    stack.set_default("audio.sink", "speakers").unwrap();
    let cfg = "[audio]\nmic = 'none'\nmonitor = 'none'\n";
    let bin = Path::new(env!("CARGO_BIN_EXE_micod-pipewire"));
    let mut daemon = stack
        .spawn_micod_with(bin, cfg, &[("MICO_PLUGIN_PATH_ONLY", "1")])
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut client = Client::connect(&daemon.socket, "exclusive-application").unwrap();
    let file = stack.dir().join("player.wav");
    mico_testkit::wav::write_mono(&file, &sine(750.0, -18.0, 48_000 * 60)).unwrap();
    let mut player = stack
        .cmd("pw-cat")
        .args(["--playback", "--properties"])
        .arg(r#"{ application.id = mico.test.player application.name = "Player" media.name = "Song" }"#)
        .arg(&file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(wait_until(Duration::from_secs(5), || {
        routing(&mut client)
            .applications
            .iter()
            .any(|app| app.name == "Player")
    }));
    let mut snapshot = routing(&mut client);
    let application = snapshot
        .applications
        .into_iter()
        .find(|app| app.name == "Player")
        .unwrap();
    snapshot.graph.nodes.push(Node::new(
        "player",
        NodeKind::Application {
            application,
            exclusive: true,
        },
    ));
    snapshot
        .graph
        .links
        .push(Link::new("player-call", ("player", "out"), (CALL, "in")));
    let graph = apply(&mut client, snapshot.graph);
    let heard = |target: &str, sink: bool| {
        let r = stack.record(target, 1.2, sink).unwrap();
        tone_db(&r[0][24_000..], 750.0)
    };
    assert!(
        wait_until(Duration::from_secs(5), || heard("speakers", true) < -60.0),
        "the app still plays on the speakers\n{}",
        daemon.log()
    );
    let call = heard("mico_mic", false);
    assert!(
        (-21.0..=-15.0).contains(&call),
        "Mico Mic hears the app at {call:.1} dBFS\n{}",
        daemon.log()
    );
    // Mico's own output is not offered as a device
    let Response::Devices { devices } = client.request(Request::ListDevices).unwrap() else {
        panic!("no devices")
    };
    assert!(
        devices.iter().all(|d| d.name != "mico_app_sink"),
        "{devices:?}"
    );

    // unchecked: back on the speakers, still on Mico Mic
    let mut graph = graph;
    if let NodeKind::Application { exclusive, .. } = &mut graph.node_mut("player").unwrap().kind {
        *exclusive = false;
    }
    let graph = apply(&mut client, graph);
    assert!(
        wait_until(Duration::from_secs(5), || heard("speakers", true) > -24.0),
        "the app did not come back to the speakers\n{}",
        daemon.log()
    );
    assert!(heard("mico_mic", false) > -21.0);

    // checked again, then Mico stops: the app comes back
    let mut graph = graph;
    if let NodeKind::Application { exclusive, .. } = &mut graph.node_mut("player").unwrap().kind {
        *exclusive = true;
    }
    apply(&mut client, graph);
    assert!(wait_until(Duration::from_secs(5), || heard(
        "speakers", true
    ) < -60.0));
    client.request(Request::Shutdown).unwrap();
    assert_eq!(daemon.wait_exit(Duration::from_secs(5)), Some(0));
    assert!(
        wait_until(Duration::from_secs(5), || heard("speakers", true) > -24.0),
        "the app stayed away from the speakers after Mico stopped"
    );
    player.kill().unwrap();
    player.wait().unwrap();
}

#[test]
fn migrated_routing_aligns_parallel_paths_and_rewiring_survives_restart() {
    let options = StackOptions::default();
    if std::env::var_os("MICO_SKIP_ITEST").is_some() || !AudioStack::available(options.kind) {
        eprintln!("PipeWire tools not available; skipping integration test");
        return;
    }
    build_effects();
    let stack = AudioStack::start(options).expect("private PipeWire stack");
    let mut tones = vec![0.0; 48_000];
    for hz in TONES_HZ {
        for (sample, tone) in tones.iter_mut().zip(sine(hz, INPUT_DB, 48_000)) {
            *sample += tone;
        }
    }
    let _mic = stack.fake_mic("test_mic", &tones).unwrap();
    let config_home = stack.dir().join("config");
    fixtures::install_v0_1(&config_home, &stack.dir().join("data")).unwrap();
    let config_path = config_home.join("mico/config.toml");
    let config = std::fs::read_to_string(&config_path)
        .unwrap()
        .replace("mic = \"default\"", "mic = \"test_mic\"")
        .replace("monitor = \"default\"", "monitor = \"none\"");
    let bin = std::env::var_os("MICO_BIN_DIR").map_or_else(
        || PathBuf::from(env!("CARGO_BIN_EXE_micod-pipewire")),
        |dir| PathBuf::from(dir).join("micod-pipewire"),
    );
    let (mut daemon, mut client) = start(&stack, &bin, &config);
    let mut graph = routing(&mut client).graph;
    assert_eq!(mico_graph::mic_chain(&graph).unwrap(), [GATE_ON, GATE_OFF]);
    let gate_off = graph.node(GATE_OFF).unwrap();
    assert!(!gate_off.enabled);
    assert!(matches!(
        &gate_off.kind,
        NodeKind::Plugin { params, .. } if params["0"] == -6.0
    ));
    let hear = graph.link("hear-myself").unwrap();
    assert_eq!(
        hear.from.node, GATE_OFF,
        "legacy monitoring taps after the plugins"
    );
    assert_eq!(hear.gain_db, -12.0, "the old hear-myself level");
    // the headphones-only and call-only clips got their own boards
    for board in [mico_graph::BOARD_PRIVATE, mico_graph::BOARD_CALL_ONLY] {
        assert!(graph.node(board).is_some(), "{board}");
    }
    let upgraded = mico_config::load_config(&config_path).unwrap();
    assert_eq!(upgraded.value.config_version, mico_config::CONFIG_VERSION);
    assert!(upgraded.value.effects.mic.is_empty());
    assert!(upgraded.value.mix.is_none(), "levels moved onto the patch");
    assert!(config_home.join("mico/routing.toml").is_file());
    assert_recorded_level(&stack, INPUT_DB, "migrated plugin chain");

    let wet = graph
        .links
        .iter_mut()
        .find(|link| link.id == "mic-call")
        .unwrap();
    wet.gain_db = HALF_DB;
    let mut dry = Link::new("dry-parallel", (MIC, "out"), (CALL, "in"));
    dry.gain_db = HALF_DB;
    graph.links.push(dry);
    let mut parallel = apply(&mut client, graph);
    assert_recorded_level(&stack, INPUT_DB, "delay-aligned parallel sum");
    assert!(
        routing(&mut client).latency_ms > 4.0,
        "the real host and bridge must participate in the sum"
    );

    parallel.links.retain(|link| link.id != "mic-call");
    let rewired = apply(&mut client, parallel);
    assert_recorded_level(&stack, INPUT_DB + HALF_DB, "rewired to just the dry branch");
    client.request(Request::Shutdown).unwrap();
    assert_eq!(daemon.wait_exit(Duration::from_secs(5)), Some(0));
    drop(daemon);
    drop(client);

    let updated_config = std::fs::read_to_string(&config_path).unwrap();
    let (_daemon, mut client) = start(&stack, &bin, &updated_config);
    assert_eq!(routing(&mut client).graph, rewired);
    assert_recorded_level(&stack, INPUT_DB + HALF_DB, "rewired graph after restart");
}
