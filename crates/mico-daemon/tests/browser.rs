//! Browser end-to-end test: the closest automated stand-in for Google Meet / Discord web.
//!
//! A real Chrome (or Firefox) running against a private sound server lists "Mico Mic",
//! captures it with `getUserMedia` — with processing off, with Meet-style echo cancellation /
//! noise suppression / auto gain, and sent through a WebRTC (Opus) connection — and reports
//! the tones it receives: the fake microphone's 1 kHz and a 3 kHz clip played mid-capture.
//!
//! Needs Node.js, `npm install` in `e2e/browser`, and a browser (`MICO_BROWSER`, default
//! `chrome`). Skipped otherwise.

#![cfg(feature = "pipewire")]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use mico_ipc::{Client, Request, Response};
use mico_testkit::signal::sine;
use mico_testkit::{AudioStack, StackOptions};
use serde_json::Value;

fn e2e_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../e2e/browser")
}

fn have(prog: &str) -> bool {
    std::process::Command::new(prog)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok()
}

fn browser_available(which: &str) -> bool {
    match which {
        "chrome" => have("google-chrome") || have("google-chrome-stable"),
        // Playwright's own builds live in its cache
        _ => true,
    }
}

#[test]
fn browser_captures_mico_mic_like_a_video_call() {
    let which = std::env::var("MICO_BROWSER").unwrap_or_else(|_| "chrome".into());
    if std::env::var_os("MICO_SKIP_ITEST").is_some()
        || !AudioStack::available(mico_testkit::StackKind::PipeWire { pulse: true })
        || !have("node")
        || !e2e_dir().join("node_modules/playwright").exists()
        || !browser_available(&which)
    {
        eprintln!(
            "browser test prerequisites missing (node, e2e/browser/node_modules, {which}); skipping"
        );
        return;
    }

    let stack = AudioStack::start(StackOptions::default()).unwrap();
    let _mic = stack
        .fake_mic("test_mic", &sine(1000.0, -12.0, 48_000))
        .unwrap();
    let d = stack
        .spawn_micod(
            Path::new(env!("CARGO_BIN_EXE_micod-pipewire")),
            "config_version = 1\n[audio]\nmic = \"test_mic\"\nmonitor = \"none\"\n[mix]\nclips_to_mic_db = 0.0\n[clips]\nnormalize = false\n",
        )
        .unwrap();
    let mut c = Client::connect(&d.socket, "browser-test").unwrap();
    let clip = stack.dir().join("beep.wav");
    mico_testkit::wav::write_mono(&clip, &sine(3000.0, -6.0, 48_000 * 2)).unwrap();
    c.set_timeout(Some(Duration::from_secs(30))).unwrap();
    assert!(matches!(
        c.request(Request::ImportClip {
            path: clip.display().to_string(),
            name: Some("beep".into())
        })
        .unwrap(),
        Response::Clip(_)
    ));

    let mut node = stack
        .cmd("node")
        .arg("capture.mjs")
        .current_dir(e2e_dir())
        .env(
            "PULSE_SERVER",
            format!("unix:{}", stack.runtime().join("pulse/native").display()),
        )
        .env("MICO_BROWSER", &which)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("node");
    let mut stdin = node.stdin.take().unwrap();
    let stdout = BufReader::new(node.stdout.take().unwrap());

    let mut measures = std::collections::HashMap::new();
    for line in stdout.lines() {
        let line = line.unwrap();
        let v: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("bad line {line:?}: {e}"));
        eprintln!("{v}");
        match v["event"].as_str() {
            Some("devices") => {
                let labels: Vec<&str> = v["devices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|d| d.as_str())
                    .collect();
                assert!(
                    labels.contains(&"Mico Mic"),
                    "Mico Mic not offered by {which}: {labels:?}"
                );
                assert!(
                    !labels.iter().any(|l| l.contains("Monitor of Mico")),
                    "{labels:?}"
                );
            }
            Some("measure") => {
                measures.insert(v["phase"].as_str().unwrap().to_string(), v.clone());
            }
            Some("ready_for_clip") => {
                assert!(matches!(
                    c.request(Request::Play {
                        clip: "beep".into(),
                        gain_db: None,
                        route: None
                    })
                    .unwrap(),
                    Response::Played { playback: Some(_) }
                ));
                writeln!(stdin, "go").unwrap();
            }
            Some("error") => panic!("browser script failed: {}", v["message"]),
            Some("done") => break,
            _ => {}
        }
    }
    let status = node.wait().unwrap();
    assert!(status.success(), "capture script exited with {status}");

    let tone = |phase: &str, f: &str| measures[phase]["tones"][f].as_f64().unwrap();
    // unprocessed capture: the mic tone arrives at its level, nothing else
    let mic = tone("mic", "1000");
    assert!(
        (mic - -12.0).abs() < 1.5,
        "mic tone in browser: {mic:.1} dBFS"
    );
    assert!(tone("mic", "3000") < -50.0);
    // the clip triggered mid-capture is heard by the page
    let clip_db = tone("clip", "3000");
    assert!(clip_db > -12.0, "clip in browser: {clip_db:.1} dBFS");
    // Meet-style processing (AEC/NS/AGC) must not silence the virtual mic
    let rms = measures["meet_processing"]["rms_db"].as_f64().unwrap();
    assert!(
        rms > -45.0,
        "with echo cancellation/noise suppression the page got {rms:.1} dB RMS"
    );
    // and it survives an Opus WebRTC hop, like a real call
    let rtc = tone("webrtc", "1000");
    assert!(rtc > -30.0, "after WebRTC the mic tone is {rtc:.1} dBFS");
}
