//! A real CLAP plugin's own editor (LSP Compressor) opens in a window of Mico's, on a private X
//! display. Own test binary: it sets DISPLAY. Skipped without Xvfb or the fetched LSP bundle
//! (`sh scripts/fetch-test-plugins.sh`).

use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mico_fx_host::bridge::load;

#[test]
fn a_clap_editor_opens_in_its_own_window_and_closes() {
    let lsp = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-plugins/lsp-1.2.37/extracted/usr/lib/clap");
    if !lsp.join("lsp-plugins.clap").exists() {
        eprintln!("LSP not fetched (sh scripts/fetch-test-plugins.sh); skipping");
        return;
    }
    if Command::new("Xvfb")
        .arg("-help")
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        eprintln!("Xvfb not installed; skipping");
        return;
    }
    let display = format!(":{}", 90 + std::process::id() % 9);
    let mut x = Command::new("Xvfb")
        .args([
            display.as_str(),
            "-screen",
            "0",
            "1280x800x24",
            "-nolisten",
            "tcp",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("Xvfb starts");
    // SAFETY: set before this test binary opens any X connection.
    unsafe { std::env::set_var("DISPLAY", &display) };
    let windows = || {
        Command::new("xwininfo")
            .args(["-root", "-tree", "-display", &display])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    };
    let start = Instant::now();
    while !windows().contains("Root window") {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "Xvfb did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    mico_fx_host::clap::mark_main_thread();
    let path = lsp.join("lsp-plugins.clap");
    let mut e = load(
        "clap:in.lsp-plug.compressor_mono",
        path.to_str().unwrap(),
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(e.info().native_editor, "LSP offers an X11 editor");
    let name = e.info().name.clone();
    let mut main = e.take_main_thread_handle().expect("main-thread handle");
    main.open_editor().expect("the editor opens");
    assert!(main.editor_open());
    let start = Instant::now();
    loop {
        main.idle();
        if windows().contains(&format!("\"{name}\"")) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no editor window:\n{}",
            windows()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // the plugin's timers keep running while it is open
    for _ in 0..20 {
        main.idle();
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(main);
    let start = Instant::now();
    while windows().contains(&format!("\"{name}\"")) {
        assert!(start.elapsed() < Duration::from_secs(5), "window left open");
        std::thread::sleep(Duration::from_millis(20));
    }
    e.stop();
    drop(e);
    let _ = x.kill();
    let _ = x.wait();
}
