//! Recorded routing acceptance against the actual daemon, host, and a private PipeWire.
#![cfg(feature = "pipewire")]

use std::path::{Path, PathBuf};
use std::time::Duration;

use mico_graph::{CALL_MIX, Graph, Link, MIC, NodeKind};
use mico_ipc::{Client, EffectStatus, GraphInfo, Request, Response};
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
    assert!(matches!(
        &graph.node(GATE_OFF).unwrap().kind,
        NodeKind::Plugin { enabled: false, params, .. } if params["0"] == -6.0
    ));
    assert_eq!(
        graph.link(mico_graph::HEAR_MYSELF).unwrap().from.node,
        GATE_OFF,
        "legacy monitoring taps after the plugins"
    );
    let upgraded = mico_config::load_config(&config_path).unwrap();
    assert_eq!(upgraded.value.config_version, 3);
    assert!(upgraded.value.effects.mic.is_empty());
    assert!(config_home.join("mico/routing.toml").is_file());
    assert_recorded_level(&stack, INPUT_DB, "migrated plugin chain");

    let wet = graph
        .links
        .iter_mut()
        .find(|link| link.id == "mic-call")
        .unwrap();
    wet.gain_db = HALF_DB;
    let mut dry = Link::new("dry-parallel", (MIC, "out"), (CALL_MIX, "in"));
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
