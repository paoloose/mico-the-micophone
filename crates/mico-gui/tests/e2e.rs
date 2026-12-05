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

/// Opens the plugin picker, types `query` into its search box and picks `name`.
fn add_effect(h: &mut Harness<'static, MicoApp>, query: &str, name: &str) {
    settle(h);
    h.get_by_label("Add effect…").click();
    run_until(h, 5, "the picker", |h| {
        h.query_by_role(egui::accesskit::Role::TextInput).is_some()
    });
    settle(h);
    let search = h.get_by_role(egui::accesskit::Role::TextInput);
    search.click();
    search.type_text(query);
    // a picker entry reads "<name> <vendor>"
    let prefix = format!("{name} ");
    let exact = By::new()
        .role(egui::accesskit::Role::Button)
        .predicate(move |n| n.label().is_some_and(|l| l.starts_with(&prefix)));
    run_until(h, 30, &format!("{name} in the picker"), |h| {
        h.query(exact.clone()).is_some()
    });
    settle(h);
    h.get(exact).click();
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
    // a quiet mic, so the clip stands out
    let _mic = stack
        .fake_mic("test_mic", &sine(1000.0, -40.0, 48_000))
        .unwrap();
    let plugin_path = lsp
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let d = stack
        .spawn_micod_with(
            &bins::micod(),
            CONFIG,
            &[
                ("MICO_PLUGIN_PATH", &plugin_path),
                ("MICO_PLUGIN_PATH_ONLY", "1"),
            ],
        )
        .unwrap();
    assert!(stack.wait_node("mico_mic", Duration::from_secs(10)));
    let mut h = window(&d.socket);
    run_until(&mut h, 10, "connected", |h| {
        h.query_by_label("READY").is_some()
    });

    // --- import a clip by dropping a file on the window, then play it from its pad
    let wav = stack.dir().join("beep.wav");
    mico_testkit::wav::write_mono(&wav, &sine(3000.0, -6.0, 48_000 * 4)).unwrap();
    h.input_mut()
        .dropped_files
        .push(std::sync::Arc::new(Dropped(wav.clone())));
    run_until(&mut h, 15, "the beep pad", |h| {
        h.query_by_label("beep").is_some()
    });
    settle(&mut h);
    h.get_by_label("beep").click();
    run_until(&mut h, 2, "click sent", |_| true);
    let rec = stack.record("mico_mic", 1.0, false).unwrap();
    let clip = tone_db(&rec[0], 3000.0);
    assert!(
        clip > -12.0,
        "the clip reaches Mico Mic at {clip:.1} dB\n{}",
        d.log()
    );

    // --- add Mico's own Input Sensitivity through the picker, searching like a user would
    let mut c = Client::connect(&d.socket, "e2e").unwrap();
    add_effect(&mut h, "sensitivity", "Input Sensitivity");
    run_until(&mut h, 10, "Input Sensitivity running", |_| {
        effects(&mut c)
            .iter()
            .any(|e| e.name == "Input Sensitivity" && e.status == EffectStatus::Running)
    });
    run_until(&mut h, 5, "its card", |h| {
        h.query_all_by_label("Threshold").count() > 0
    });

    // --- a real community plugin from a big bundle: LSP Compressor Mono
    if lsp.is_some() {
        add_effect(&mut h, "compressor mono", "Compressor Mono");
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
}
