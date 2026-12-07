//! End to end: the real window (driven through AccessKit, like a user or a screen reader)
//! talking to the real `micod` on a private PipeWire, with real plugins. What the window does
//! is checked where it matters: in the daemon's state and in the audio that reaches Mico Mic.
//!
//! Skipped when the PipeWire tools are missing. The LSP part needs
//! `sh scripts/fetch-test-plugins.sh`.

use std::path::Path;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui_kittest::kittest::{By, Queryable};
use mico_gui::{MicoApp, SocketLink};
use mico_ipc::{Client, EffectStatus, Request, Response};
use mico_testkit::signal::{sine, tone_db};
use mico_testkit::{AudioStack, StackOptions, bins};

const CONFIG: &str = "config_version = 1\n[audio]\nmic = \"test_mic\"\nmonitor = \"none\"\n\
                      [mix]\nclips_to_mic_db = 0.0\n[clips]\nnormalize = false\n";

fn window(socket: &Path) -> Harness<'static, MicoApp> {
    let app = MicoApp::new(Box::new(SocketLink::new(socket.to_path_buf())));
    Harness::builder()
        .with_size(egui::Vec2::new(720.0, 1400.0))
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

/// Opens the plugin picker and types into its search box.
fn search_picker(h: &mut Harness<'static, MicoApp>, query: &str) {
    settle(h);
    h.get_by_label("Add section").click();
    settle(h);
    h.get_by_label("Plugin…").click();
    run_until(h, 5, "the picker", |h| {
        h.query_by_label("Search plugins").is_some()
    });
    settle(h);
    let search = h.get_by_label("Search plugins");
    search.click();
    search.type_text(query);
}

fn add_button(name: &str) -> By<'static> {
    let label = format!("{name} Add");
    By::new()
        .role(egui::accesskit::Role::Button)
        .predicate(move |n| n.label().as_deref() == Some(label.as_str()))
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

#[test]
fn the_window_imports_and_plays_a_clip_and_adds_real_effects() {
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
        h.query_by_label("Ready").is_some()
    });

    // --- import a clip by dropping a file on the window, then play it from its pad
    let wav = stack.dir().join("beep.wav");
    mico_testkit::wav::write_mono(&wav, &sine(3000.0, -6.0, 48_000 * 4)).unwrap();
    h.input_mut()
        .dropped_files
        .push(std::sync::Arc::new(Dropped(wav.clone())));
    run_until(&mut h, 15, "the beep pad", |h| {
        h.state()
            .clips
            .iter()
            .any(|clip| clip.name == "beep" && clip.loaded)
            && h.query_by_label("beep").is_some()
    });
    settle(&mut h);
    h.get_by_label("beep").click();
    let mut c = Client::connect(&d.socket, "e2e").unwrap();
    let playing = |c: &mut Client| match c.request(Request::ListPlaybacks).unwrap() {
        Response::Playbacks { playbacks } => playbacks,
        other => panic!("{other:?}"),
    };
    run_until(&mut h, 2, "first pad play", |_| playing(&mut c).len() == 1);
    let first = playing(&mut c)[0].id;
    h.get(
        By::new()
            .role(egui::Role::Button)
            .predicate(|n| n.label().as_deref() == Some("beep")),
    )
    .click();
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

    // --- add Mico's own Input Sensitivity through the picker, searching like a user would
    let gate = "clap:site.paoloose.apps.mico.input-sensitivity";
    assert!(
        c.request(Request::AddEffectWithPreset {
            plugin: gate.into(),
            preset: "unknown".into(),
        })
        .is_err()
    );
    assert!(effects(&mut c).is_empty());
    search_picker(&mut h, "sensitivity");
    run_until(&mut h, 10, "preset menu", |h| {
        h.query_by_label("Presets").is_some()
    });
    settle(&mut h);
    h.get_by_label("Presets").click();
    run_until(&mut h, 5, "automatic preset", |h| {
        h.query_by_label("Automatic threshold").is_some()
    });
    h.get_by_label("Automatic threshold").click();
    run_until(&mut h, 10, "Input Sensitivity running", |_| {
        effects(&mut c).iter().any(|e| {
            e.plugin == gate && e.status == EffectStatus::Running && e.values.get(1) == Some(&1.0)
        })
    });
    run_until(&mut h, 5, "its card", |h| {
        h.query_all_by_label("Threshold").count() > 0
    });

    // --- a real community plugin from a big bundle: LSP Compressor Mono
    search_picker(&mut h, "compressor mono");
    run_until(&mut h, 10, "the install link for a missing effect", |h| {
        h.query_by_label("How to install").is_some()
    });
    let add = add_button("Compressor Mono");
    assert!(h.query(add.clone()).is_none());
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
        run_until(&mut h, 20, "the installed compressor", |h| {
            h.query(add.clone()).is_some()
        });
        settle(&mut h);
        assert_eq!(h.query_all(add.clone()).count(), 1);
        h.get(add).click();
        run_until(&mut h, 15, "Compressor Mono running", |_| {
            effects(&mut c)
                .iter()
                .any(|e| e.name == "Compressor Mono" && e.status == EffectStatus::Running)
        });
        run_until(&mut h, 5, "its controls", |h| {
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
        search_picker(&mut h, "compressor mono");
        run_until(&mut h, 5, "catalog before removal", |h| {
            h.query(add_button("Compressor Mono")).is_some()
        });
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
        run_until(&mut h, 10, "hot removal", |h| {
            let active = effects(&mut c);
            h.query_by_label("How to install").is_some()
                && active.iter().any(|effect| {
                    effect.plugin == "clap:in.lsp-plug.compressor_mono"
                        && effect.status == EffectStatus::Missing
                })
                && active
                    .iter()
                    .any(|effect| effect.plugin == gate && effect.status == EffectStatus::Running)
        });
    }
}

#[test]
fn workspace_arrangement_preserves_audio_and_routing_edits_change_it() {
    use mico_gui::desktop::SectionId;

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
    let mut c = Client::connect(&d.socket, "workspace-routing-e2e").unwrap();
    let mut h = window(&d.socket);
    h.set_size(egui::Vec2::new(1280.0, 800.0));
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
    run_until(&mut h, 10, "gate running", |h| {
        h.state()
            .fx
            .effects
            .iter()
            .any(|e| e.id == id && e.status == EffectStatus::Running)
    });
    let before = |c: &mut Client| match c.request(Request::GetGraph).unwrap() {
        Response::Graph(info) => info.graph,
        other => panic!("{other:?}"),
    };
    let active = before(&mut c);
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
    let section = SectionId::Plugin(id);
    let cell = |h: &Harness<'static, MicoApp>| h.state().layout().get(&section).unwrap().cell;
    let old = cell(&h);
    settle(&mut h);
    h.get_by_label("Input Sensitivity").click();
    h.run_steps(2);
    assert_eq!(h.state().ws.focus.as_ref(), Some(&section));
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::ArrowLeft);
    h.run_steps(2);
    let resized = cell(&h);
    assert_eq!(resized.w + 1, old.w);
    let from = h.get_by_label("Input Sensitivity").rect().center();
    let to = h.get_by_label("Now Playing").rect().center();
    h.hover_at(from);
    h.step();
    h.drag_at(from);
    h.step();
    h.hover_at(from.lerp(to, 0.5));
    h.run_steps(2);
    h.hover_at(to);
    h.run_steps(2);
    h.drop_at(to);
    h.run_steps(2);
    assert_ne!(cell(&h).y, resized.y);
    assert_eq!(before(&mut c), active);
    let rearranged = record();
    assert!(
        (rearranged - original).abs() < 1.0,
        "moving the plugin changed the mic from {original:.1} to {rearranged:.1} dB"
    );
    settle(&mut h);
    h.get_by_label("Routing").click();
    run_until(&mut h, 5, "routing canvas", |h| {
        h.query_by_label("Active routing").is_some()
    });
    h.get_by_label("Cable").click();
    h.run_steps(3);
    h.get_by_label("Call mix · Output to Mico Mic · Input")
        .click();
    h.run_steps(3);
    h.get_by_label("Disconnect / remove").click();
    h.run_steps(3);
    assert_eq!(before(&mut c), active, "the draft changed live routing");
    h.get_by_label("Apply").click();
    run_until(&mut h, 5, "routing applied", |_| {
        before(&mut c).link("call-out").is_none()
    });
    let rewired = record();
    assert!(
        rewired < -60.0,
        "disconnected output still carries mic at {rewired:.1} dB"
    );
}

#[test]
#[ignore = "requires a native Vital VST3 bundle in MICO_TEST_VITAL_VST3"]
fn adds_vital_and_sets_up_the_voice_vocoder_from_the_picker() {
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
    search_picker(&mut h, "Vital");
    let vital = By::new()
        .role(egui::accesskit::Role::Button)
        .predicate(|n| {
            n.label()
                .is_some_and(|label| label.trim_start().starts_with("Vital"))
        });
    run_until(&mut h, 20, "Vital in the picker", |h| {
        h.query(vital.clone()).is_some()
    });
    settle(&mut h);
    h.get(vital).click();
    run_until(&mut h, 10, "Vital controls", |h| {
        h.query_by_label("Set up voice vocoder").is_some()
    });
    settle(&mut h);
    h.get_by_label("Set up voice vocoder").click();
    run_until(&mut h, 10, "vocoder inspector", |h| {
        h.query_by_label("Replace dry mic in call").is_some()
    });
    settle(&mut h);
    h.get_by_label("Replace dry mic in call").click();
    settle(&mut h);
    h.get_by_label("Apply").click();

    let mut c = Client::connect(&d.socket, "vital-gui-test").unwrap();
    run_until(&mut h, 10, "vocoded call routing applied", |_| {
        let Response::Graph(info) = c.request(Request::GetGraph).unwrap() else {
            return false;
        };
        info.graph
            .link("mic-call")
            .and_then(|link| info.graph.node(&link.from.node))
            .is_some_and(|node| matches!(node.kind, mico_graph::NodeKind::Vocoder { .. }))
    });
}
