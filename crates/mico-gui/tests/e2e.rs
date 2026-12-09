//! End to end: the real window (driven through AccessKit, like a user or a screen reader)
//! talking to the real `micod` on a private PipeWire, with real plugins. What the window does
//! is checked where it matters: in the daemon's state and in the audio that reaches Mico Mic.
//! Controls on the Patch canvas are activated through their accessibility actions (the canvas
//! zooms, and egui reports their positions before its transform).
//!
//! Skipped when the PipeWire tools are missing. The LSP part needs
//! `sh scripts/fetch-test-plugins.sh`.
#![cfg(unix)]

use std::path::Path;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use mico_gui::{MicoApp, SocketLink};
use mico_ipc::{Client, EffectStatus, Request, Response};
use mico_testkit::signal::{sine, tone_db};
use mico_testkit::{AudioStack, StackOptions, bins};

const CONFIG: &str = "config_version = 1\n[audio]\nmic = \"test_mic\"\nmonitor = \"none\"\n\
                      [mix]\nclips_to_mic_db = 0.0\n[clips]\nnormalize = false\n";

fn window(socket: &Path) -> Harness<'static, MicoApp> {
    let app = MicoApp::new(Box::new(SocketLink::new(socket.to_path_buf())));
    Harness::builder()
        .with_size(egui::Vec2::new(1280.0, 900.0))
        .build_ui_state(|ui, app: &mut MicoApp| app.draw(ui), app)
}

/// Runs the window like the real event loop would (a frame every ~30 ms) until `done`.
fn run_until(
    h: &mut Harness<'static, MicoApp>,
    secs: u64,
    what: &str,
    mut done: impl FnMut(&Harness<'static, MicoApp>) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        h.step();
        if done(h) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// A file dropped on the window, as the desktop integration (egui-winit) would hand it over.
#[derive(Debug)]
struct Dropped(std::path::PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// Opens the add menu and types into its search box.
fn search_add_menu(h: &mut Harness<'static, MicoApp>, query: &str) {
    settle(h);
    show_tab(h, "Patch");
    h.get_by_label("Add").click();
    run_until(h, 5, "the add menu", |h| {
        h.query_by_label("Search modules").is_some()
    });
    settle(h);
    h.get_by_label("Search modules").type_text(query);
    settle(h);
}

/// A row of the add menu whose name starts with `name`.
fn menu_entry(name: &str) -> By<'static> {
    let name = name.to_string();
    By::new()
        .role(egui::accesskit::Role::Button)
        .predicate(move |n| n.label().is_some_and(|l| l.starts_with(&name)))
}

fn show_tab(h: &mut Harness<'static, MicoApp>, name: &str) {
    h.get(By::new().role(egui::accesskit::Role::Tab).label(name))
        .click();
    settle(h);
}

/// Lets the window catch up with what the daemon sent, as a person looks at the screen before
/// clicking: a click is three frames (move, press, release), and a layout change in between
/// (an app starts recording Mico Mic, a clip ends) would move the target under the pointer.
fn settle(h: &mut Harness<'static, MicoApp>) {
    let until = Instant::now() + Duration::from_millis(150);
    while Instant::now() < until {
        h.step();
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn effects(c: &mut Client) -> Vec<mico_ipc::EffectInfo> {
    match c.request(Request::ListEffects).unwrap() {
        Response::Effects { effects } => effects,
        other => panic!("{other:?}"),
    }
}

fn graph(c: &mut Client) -> mico_graph::Graph {
    match c.request(Request::GetGraph).unwrap() {
        Response::Graph(info) => info.graph,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_window_imports_and_plays_a_clip_and_patches_real_effects() {
    if !AudioStack::available(StackOptions::default().kind) {
        eprintln!("PipeWire tools not available; skipping");
        return;
    }
    let stack = AudioStack::start(StackOptions::default()).expect("private PipeWire");
    let lsp = bins::fetched("lsp-1.2.37/extracted/usr/lib/clap");
    let test_lsp = lsp.is_some();
    // a quiet mic, so the clip stands out
    let _mic = stack
        .fake_mic("test_mic", &sine(1000.0, -40.0, 48_000))
        .unwrap();
    let d = stack
        .spawn_micod_with(
            &bins::micod(),
            CONFIG,
            &[("MICO_PLUGIN_PATH", ""), ("MICO_PLUGIN_PATH_ONLY", "1")],
        )
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut h = window(&d.socket);
    run_until(&mut h, 10, "connected", |h| {
        h.query_by_label("Ready").is_some() && h.query_by_label("Microphone module").is_some()
    });

    // --- import a clip by dropping a file on the window, then play it from its pad
    let wav = stack.dir().join("beep.wav");
    mico_testkit::wav::write_mono(&wav, &sine(3000.0, -6.0, 48_000 * 8)).unwrap();
    h.input_mut()
        .dropped_files
        .push(std::sync::Arc::new(Dropped(wav.clone())));
    show_tab(&mut h, "Soundboard");
    run_until(&mut h, 15, "the beep pad", |h| {
        h.state()
            .clips
            .iter()
            .any(|clip| clip.name == "beep" && clip.loaded)
            && h.query_by_label("beep").is_some()
    });
    settle(&mut h);
    let pad = By::new()
        .role(egui::Role::Button)
        .predicate(|n| n.label().as_deref() == Some("beep"));
    h.get(pad.clone()).click();
    let mut c = Client::connect(&d.socket, "e2e").unwrap();
    let playing = |c: &mut Client| match c.request(Request::ListPlaybacks).unwrap() {
        Response::Playbacks { playbacks } => playbacks,
        other => panic!("{other:?}"),
    };
    run_until(&mut h, 2, "first pad play", |_| playing(&mut c).len() == 1);
    let first = playing(&mut c)[0].id;
    settle(&mut h);
    h.get(pad).click();
    run_until(&mut h, 2, "both pad instances", |_| {
        let voices = playing(&mut c);
        voices.len() == 2 && voices.iter().any(|v| v.id == first)
    });
    let rec = stack.record("mico_mic", 1.0, false).unwrap();
    let clip = tone_db(&rec[0], 3000.0);
    assert!(
        clip > -12.0,
        "the clip reaches Mico Mic at {clip:.1} dB\n{}",
        d.log()
    );

    // --- the deck has a card per instance; Fade all fades both out and they end
    run_until(&mut h, 5, "two deck cards", |h| {
        h.query_all_by_label("Seek beep").count() == 2
    });
    h.get_by_label("Fade all").click();
    run_until(&mut h, 2, "both instances fading", |_| {
        let voices = playing(&mut c);
        voices.len() == 2
            && voices
                .iter()
                .all(|v| v.state == mico_ipc::PlaybackState::Stopping)
    });
    run_until(&mut h, 5, "faded out", |_| playing(&mut c).is_empty());

    // --- add Mico's Input Sensitivity from the add menu (once: its presets are settings of
    // the module, not modules of their own), then put it on the microphone's cable from its
    // module menu
    let gate = "clap:site.paoloose.apps.mico.input-sensitivity";
    assert!(effects(&mut c).is_empty());
    search_add_menu(&mut h, "input sensitivity");
    run_until(&mut h, 10, "the plugin in the add menu", |h| {
        h.query(menu_entry("Input Sensitivity")).is_some()
    });
    assert!(
        h.query(menu_entry("Input Sensitivity · Automatic threshold"))
            .is_none(),
        "a preset is not a second module"
    );
    h.key_press(egui::Key::Enter);
    run_until(&mut h, 10, "Input Sensitivity running", |_| {
        effects(&mut c)
            .iter()
            .any(|e| e.plugin == gate && e.status == EffectStatus::Running)
    });
    let id = effects(&mut c)[0].id.clone();
    assert!(
        graph(&mut c)
            .links
            .iter()
            .all(|l| l.from.node != id && l.to.node != id),
        "added unconnected"
    );
    run_until(&mut h, 5, "its module", |h| {
        h.query_by_label("Input Sensitivity actions").is_some()
    });
    settle(&mut h);
    h.get_by_label("Input Sensitivity actions")
        .click_accesskit();
    settle(&mut h);
    h.get_by_label("Put on a cable").click();
    settle(&mut h);
    h.get_by_label("Microphone to Mico Mic").click();
    run_until(&mut h, 5, "the gate on the mic's cable", |_| {
        let g = graph(&mut c);
        g.reaches(&mico_graph::Endpoint::new("mic", "out"), &id)
            && g.reaches(&mico_graph::Endpoint::new(&id, "out"), mico_graph::CALL)
            && mico_graph::mic_chain(&g).is_ok_and(|chain| chain == [id.clone()])
    });

    // --- a real community plugin from a big bundle: LSP Compressor Mono
    search_add_menu(&mut h, "compressor mono");
    run_until(&mut h, 10, "the install link for a missing effect", |h| {
        h.query(menu_entry("Compressor Mono")).is_some_and(|n| {
            n.accesskit_node()
                .label()
                .is_some_and(|l| l.contains("how to install"))
        })
    });
    h.key_press(egui::Key::Escape);
    settle(&mut h);
    if let Some(lsp) = lsp {
        let cli = bins::mico_bin_dir().join("mico");
        let result = stack
            .cmd(&cli)
            .args(["plugin", "install"])
            .arg(lsp.join("lsp-plugins.clap"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        search_add_menu(&mut h, "compressor mono");
        run_until(&mut h, 20, "the installed compressor", |h| {
            h.query(menu_entry("Compressor Mono")).is_some_and(|n| {
                n.accesskit_node()
                    .label()
                    .is_some_and(|l| !l.contains("how to install"))
            })
        });
        h.key_press(egui::Key::Enter);
        run_until(&mut h, 15, "Compressor Mono running", |_| {
            effects(&mut c)
                .iter()
                .any(|e| e.name == "Compressor Mono" && e.status == EffectStatus::Running)
        });
        run_until(&mut h, 5, "its controls in its module", |h| {
            h.query_all_by_label("Ratio").count() > 0
        });
    }
    let report = match c.request(Request::Doctor).unwrap() {
        Response::Doctor { report } => report,
        other => panic!("{other:?}"),
    };
    assert_eq!(report["effects"]["underruns"], 0, "{:#}", report["effects"]);
    if test_lsp {
        let cli = bins::mico_bin_dir().join("mico");
        let result = stack
            .cmd(&cli)
            .args(["plugin", "remove", "lsp-plugins.clap"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        run_until(&mut h, 10, "hot removal", |_| {
            let active = effects(&mut c);
            active.iter().any(|effect| {
                effect.plugin == "clap:in.lsp-plug.compressor_mono"
                    && effect.status == EffectStatus::Missing
            }) && active
                .iter()
                .any(|effect| effect.plugin == gate && effect.status == EffectStatus::Running)
        });
    }
}

#[test]
fn moving_modules_keeps_the_sound_and_live_edits_change_it() {
    if !AudioStack::available(StackOptions::default().kind) {
        eprintln!("PipeWire tools not available; skipping");
        return;
    }
    let stack = AudioStack::start(StackOptions::default()).expect("private PipeWire");
    let _mic = stack
        .fake_mic("test_mic", &sine(1000.0, -12.0, 48_000))
        .unwrap();
    let d = stack
        .spawn_micod_with(&bins::micod(), CONFIG, &[("MICO_PLUGIN_PATH_ONLY", "1")])
        .unwrap();
    let mut c = Client::connect(&d.socket, "patch-e2e").unwrap();
    let mut h = window(&d.socket);
    run_until(&mut h, 10, "connected", |h| {
        h.query_by_label("Ready").is_some()
    });
    let end = Instant::now() + Duration::from_secs(10);
    let id = loop {
        match c.request(Request::AddEffect {
            plugin: mico_fx::hints::INPUT_SENSITIVITY.into(),
        }) {
            Ok(Response::Effect(effect)) => break effect.id,
            Err(error)
                if error.code() == Some(mico_ipc::ErrorCode::PluginNotFound)
                    && Instant::now() < end =>
            {
                std::thread::sleep(Duration::from_millis(50))
            }
            other => panic!("cannot add Input Sensitivity: {other:?}\n{}", d.log()),
        }
    };
    run_until(&mut h, 10, "gate module", |h| {
        h.state()
            .fx
            .effects
            .iter()
            .any(|e| e.id == id && e.status == EffectStatus::Running)
            && h.query_by_label("Input Sensitivity module").is_some()
    });
    let active = graph(&mut c);
    let record = || {
        let samples = stack.record("mico_mic", 0.8, false).unwrap();
        let samples = &samples[0];
        tone_db(&samples[samples.len() / 2..], 1000.0)
    };
    let original = record();
    assert!(
        original > -18.0,
        "expected audible mic, got {original:.1} dB"
    );

    // move the module with the keyboard: presentation only
    settle(&mut h);
    h.get_by_label("Input Sensitivity module").click_accesskit();
    settle(&mut h);
    let at = |h: &Harness<'static, MicoApp>| h.state().patch_position(&id);
    let old = at(&h);
    h.key_press(egui::Key::ArrowRight);
    h.key_press(egui::Key::ArrowDown);
    settle(&mut h);
    let moved = at(&h);
    assert_eq!(moved - old, egui::vec2(10.0, 10.0));
    assert_eq!(graph(&mut c), active);
    let rearranged = record();
    assert!(
        (rearranged - original).abs() < 1.0,
        "moving the module changed the mic from {original:.1} to {rearranged:.1} dB"
    );

    // turn the microphone off with its light: live, no new revision
    h.get_by_label("Microphone on").click_accesskit();
    run_until(&mut h, 5, "microphone off", |_| {
        graph(&mut c).node("mic").is_some_and(|n| !n.enabled)
    });
    assert_eq!(graph(&mut c).revision, active.revision);
    let muted = record();
    assert!(
        muted < -60.0,
        "a disabled microphone still sounds at {muted:.1} dB"
    );
    h.get_by_label("Undo").click();
    run_until(&mut h, 5, "microphone on again", |_| {
        graph(&mut c).node("mic").is_some_and(|n| n.enabled)
    });

    // disconnect the gate from its module menu: the mic no longer reaches Mico Mic
    settle(&mut h);
    h.get_by_label("Input Sensitivity actions")
        .click_accesskit();
    settle(&mut h);
    h.get_by_label("Disconnect").click();
    run_until(&mut h, 5, "gate disconnected", |_| {
        !graph(&mut c).reaches(&mico_graph::Endpoint::new("mic", "out"), mico_graph::CALL)
    });
    let rewired = record();
    assert!(
        rewired < -60.0,
        "a disconnected mic still reaches Mico Mic at {rewired:.1} dB"
    );
}

#[test]
#[ignore = "requires a native Vital VST3 bundle in MICO_TEST_VITAL_VST3"]
fn adds_vital_and_sets_up_the_voice_vocoder() {
    let bundle = std::path::PathBuf::from(
        std::env::var_os("MICO_TEST_VITAL_VST3").expect("set the path to Vital.vst3"),
    );
    let stack = AudioStack::start(StackOptions::default()).expect("private PipeWire");
    let _mic = stack
        .fake_mic("test_mic", &sine(145.0, -12.0, 48_000))
        .unwrap();
    let d = stack
        .spawn_micod_with(
            &bins::micod(),
            CONFIG,
            &[
                (
                    "MICO_PLUGIN_PATH",
                    bundle.parent().unwrap().to_str().unwrap(),
                ),
                ("MICO_PLUGIN_PATH_ONLY", "1"),
            ],
        )
        .unwrap();
    let mut h = window(&d.socket);
    run_until(&mut h, 10, "connected", |h| {
        h.query_by_label("Ready").is_some()
    });
    search_add_menu(&mut h, "Vital");
    run_until(&mut h, 20, "Vital in the add menu", |h| {
        h.query(menu_entry("Vital")).is_some()
    });
    h.key_press(egui::Key::Enter);
    run_until(&mut h, 10, "Vital controls", |h| {
        h.query_by_label("Set up voice vocoder").is_some()
    });
    settle(&mut h);
    h.get_by_label("Set up voice vocoder").click_accesskit();
    let mut c = Client::connect(&d.socket, "vital-gui-test").unwrap();
    run_until(&mut h, 10, "the vocoder patch", |_| {
        let g = graph(&mut c);
        g.nodes.iter().any(|n| {
            matches!(n.kind, mico_graph::NodeKind::Vocoder { .. })
                && g.links_to(&n.id).any(|l| l.to.port == "carrier")
        })
    });
}

#[test]
fn a_stale_patch_edit_comes_back_as_a_conflict() {
    use mico_gui::{DaemonLink, Incoming};

    if !AudioStack::available(StackOptions::default().kind) {
        eprintln!("PipeWire tools not available; skipping");
        return;
    }
    let stack = AudioStack::start(StackOptions::default()).expect("private PipeWire");
    let d = stack.spawn_micod(&bins::micod(), CONFIG).unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut c = Client::connect(&d.socket, "e2e").unwrap();
    let mut g = graph(&mut c);
    let mut link = SocketLink::new(d.socket.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !matches!(link.state(), mico_gui::LinkState::Connected { .. }) {
        assert!(
            Instant::now() < deadline,
            "the window's link never connected"
        );
        link.poll();
        std::thread::sleep(Duration::from_millis(20));
    }
    let stale = g.revision;
    g.add_node(mico_graph::NodeKind::meter());
    // someone else changes the patch first
    let mut other = graph(&mut c);
    other.add_node(mico_graph::NodeKind::Note {
        text: "theirs".into(),
    });
    c.request(Request::ApplyGraph {
        base_revision: stale,
        graph: other,
        accept_warnings: false,
    })
    .unwrap();
    link.send(Request::ApplyGraph {
        base_revision: stale,
        graph: g,
        accept_warnings: false,
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "no reply to the stale edit");
        let got = link.poll();
        if got.iter().any(|i| matches!(i, Incoming::GraphConflict)) {
            break;
        }
        assert!(
            !got.iter().any(|i| matches!(i, Incoming::GraphApplied(_))),
            "{got:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
