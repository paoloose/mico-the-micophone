//! Golden-audio tests: scenario files in `tests/scenarios/*.toml` are rendered and compared
//! against committed 4-channel WAV files in `tests/golden/` (virtual mic L/R, monitor L/R).
//!
//! Regenerate after an intended change with `MICO_BLESS=1 cargo test -p mico-core --test golden`
//! (or `cargo xtask golden-bless`), then listen to / inspect the diff before committing.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::*;
use mico_core::clip::{ClipData, ClipId};
use mico_core::dsp::{db_to_lin, lin_to_db};
use mico_core::engine::graph::{LanePlan, Slots, compile, lanes};
use mico_core::engine::{Command, EngineConfig, MUTE_RAMP_FRAMES, Retrigger, VoiceKey, new_engine};
use mico_core::fx::registry;
use mico_graph::{Graph, Node, NodeKind};
use serde::Deserialize;

/// Maximum allowed sample difference (−100 dBFS).
const TOLERANCE: f32 = 1e-5;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    description: String,
    frames: usize,
    #[serde(default = "default_block")]
    block: usize,
    #[serde(default)]
    max_voices: Option<usize>,
    #[serde(default)]
    reserve_voices: Option<usize>,
    mic: Option<Signal>,
    #[serde(default)]
    clips: BTreeMap<String, Signal>,
    #[serde(default)]
    events: Vec<Event>,
}

fn default_block() -> usize {
    256
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "snake_case")]
enum Signal {
    Sine {
        freq: f32,
        db: f32,
        frames: Option<usize>,
    },
    Noise {
        seed: u64,
        db: f32,
        frames: Option<usize>,
    },
    Dc {
        value: f32,
        frames: Option<usize>,
    },
    StereoSine {
        left_freq: f32,
        right_freq: f32,
        db: f32,
        frames: Option<usize>,
    },
}

impl Signal {
    fn render(&self, default_frames: usize) -> (Vec<f32>, Option<Vec<f32>>) {
        match *self {
            Signal::Sine { freq, db, frames } => (
                sine(freq, db_to_lin(db), frames.unwrap_or(default_frames)),
                None,
            ),
            Signal::Noise { seed, db, frames } => (
                noise(seed, db_to_lin(db), frames.unwrap_or(default_frames)),
                None,
            ),
            Signal::Dc { value, frames } => (vec![value; frames.unwrap_or(default_frames)], None),
            Signal::StereoSine {
                left_freq,
                right_freq,
                db,
                frames,
            } => {
                let n = frames.unwrap_or(default_frames);
                (
                    sine(left_freq, db_to_lin(db), n),
                    Some(sine(right_freq, db_to_lin(db), n)),
                )
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    at: usize,
    #[serde(flatten)]
    action: Action,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Play {
        clip: String,
        key: u64,
        #[serde(default)]
        gain_db: f32,
        #[serde(default)]
        retrigger: Option<String>,
        #[serde(default)]
        route: Option<String>,
    },
    Stop {
        key: u64,
    },
    StopAll(#[allow(dead_code)] bool),
    Gain {
        target: String,
        db: f32,
        #[serde(default)]
        ramp_ms: f32,
    },
    Mute {
        target: String,
        muted: bool,
    },
    MicPresent(bool),
    /// Switches to the golden patch with one plugin on cable `on` (none: the golden patch),
    /// run by a fresh processor of `type` in lane slot `slot`.
    Graph {
        on: Option<String>,
        #[serde(default)]
        slot: u8,
        r#type: Option<String>,
        #[serde(default)]
        params: BTreeMap<String, f32>,
    },
}

/// The patch the scenarios play through. Each level the scenarios name is the gain slot of a
/// node: the Microphone (`mic_in`), Mico Mic (`master`), the Output (`monitor_master`), and
/// Gain nodes after the clips' sums (`clips_to_mic`, `clips_to_monitor`) and on the dry mic
/// into the headphones (`mic_to_monitor`, off at first). Clips play on the board of their
/// route: `board` (both), `private` (monitor) or `callonly` (mic).
fn golden_patch() -> Graph {
    let mut g = Graph {
        revision: 1,
        nodes: Vec::new(),
        links: Vec::new(),
    };
    for (id, kind) in [
        ("mic", NodeKind::microphone()),
        ("board", NodeKind::soundboard()),
        ("private", NodeKind::soundboard()),
        ("callonly", NodeKind::soundboard()),
        ("clips-call", NodeKind::Mix),
        ("clips-mon", NodeKind::Mix),
        ("clips_to_mic", NodeKind::gain()),
        ("clips_to_monitor", NodeKind::gain()),
        ("mic_to_monitor", NodeKind::gain()),
        ("call", NodeKind::mico_mic()),
        ("headphones", NodeKind::output()),
    ] {
        g.nodes.push(Node::new(id, kind));
    }
    for (id, from, to) in [
        ("mic-call", "mic", "call"),
        ("both-call", "board", "clips-call"),
        ("mic-only", "callonly", "clips-call"),
        ("clips-call-level", "clips-call", "clips_to_mic"),
        ("board-call", "clips_to_mic", "call"),
        ("both-mon", "board", "clips-mon"),
        ("mon-only", "private", "clips-mon"),
        ("clips-mon-level", "clips-mon", "clips_to_monitor"),
        ("board-headphones", "clips_to_monitor", "headphones"),
        ("hear", "mic", "mic_to_monitor"),
        ("hear-out", "mic_to_monitor", "headphones"),
    ] {
        let to_port = "in";
        g.links
            .push(mico_graph::Link::new(id, (from, "out"), (to, to_port)));
    }
    assert_eq!(mico_graph::validate(&g), vec![]);
    g
}

/// The node whose gain slot a scenario's level `name` is.
fn target(name: &str) -> &'static str {
    match name {
        "mic_in" => "mic",
        "clips_to_mic" => "clips_to_mic",
        "clips_to_monitor" => "clips_to_monitor",
        "mic_to_monitor" => "mic_to_monitor",
        "master" => "call",
        "monitor_master" => "headphones",
        other => panic!("unknown gain target {other:?}"),
    }
}

/// Levels and mutes as the scenario set them, per node.
#[derive(Default)]
struct Levels(BTreeMap<&'static str, (f32, bool)>);

impl Levels {
    fn set(
        &mut self,
        h: &mut Harness,
        node: &'static str,
        level: Option<f32>,
        muted: Option<bool>,
        ramp: u32,
    ) {
        let e = self.0.entry(node).or_insert((1.0, false));
        if let Some(l) = level {
            e.0 = l;
        }
        if let Some(m) = muted {
            e.1 = m;
        }
        let v = if e.1 { 0.0 } else { e.0 };
        h.send(Command::SetSlot {
            slot: Slots::for_graph(&golden_patch())
                .gain(node)
                .expect("a level"),
            gains: [v; 2],
            ramp_frames: ramp,
        });
    }
}

fn golden_with(on: Option<&str>, slot: Option<u8>) -> mico_core::engine::graph::CompiledGraph {
    let mut g = golden_patch();
    if let Some(cable) = on {
        mico_graph::insert_on_link(&mut g, cable, Node::new("fx", NodeKind::plugin("test:fx")))
            .expect("cable exists");
    }
    let plans: Vec<LanePlan> = lanes(&g)
        .into_iter()
        .map(|plugins| LanePlan {
            plugins,
            slot,
            max_latency: 1024,
        })
        .collect();
    compile(&g, &plans, &Slots::for_graph(&g)).expect("compiles")
}

fn render(sc: &Scenario) -> Rendered {
    let mut cfg = EngineConfig {
        patch: golden_patch(),
        ..EngineConfig::default()
    };
    if let Some(v) = sc.max_voices {
        cfg.max_voices = v;
    }
    if let Some(v) = sc.reserve_voices {
        cfg.reserve_voices = v;
    }
    let mut h = Harness::new(new_engine(cfg));
    let mut levels = Levels::default();
    levels.set(&mut h, "mic_to_monitor", Some(0.0), None, 0);
    let clips: BTreeMap<&str, Arc<ClipData>> = sc
        .clips
        .iter()
        .enumerate()
        .map(|(i, (name, sig))| {
            let (l, r) = sig.render(sc.frames);
            let data = match r {
                Some(r) => ClipData::stereo(ClipId(i as u64), l, r),
                None => ClipData::mono(ClipId(i as u64), l),
            };
            (name.as_str(), Arc::new(data))
        })
        .collect();
    let mic = sc.mic.as_ref().map(|m| {
        let mut v = m.render(sc.frames).0;
        v.resize(sc.frames, 0.0);
        v
    });

    let mut bounds: Vec<usize> = (sc.block..sc.frames).step_by(sc.block).collect();
    bounds.extend(
        sc.events
            .iter()
            .map(|e| e.at)
            .filter(|&f| f > 0 && f < sc.frames),
    );
    bounds.push(sc.frames);
    bounds.sort_unstable();
    bounds.dedup();

    let mut start = 0;
    let mut events = sc.events.iter().peekable();
    for end in bounds {
        while let Some(e) = events.peek() {
            if e.at > start {
                break;
            }
            apply(&mut h, &mut levels, &clips, &e.action);
            events.next();
        }
        match &mic {
            Some(m) => h.block(Some(&m[start..end]), end - start),
            None => h.block(None, end - start),
        }
        start = end;
    }
    h.out
}

fn apply(h: &mut Harness, levels: &mut Levels, clips: &BTreeMap<&str, Arc<ClipData>>, a: &Action) {
    match a {
        Action::Play {
            clip,
            key,
            gain_db,
            retrigger,
            route,
        } => h.send(Command::Play {
            key: VoiceKey(*key),
            playback: 0,
            source: clips
                .get(clip.as_str())
                .unwrap_or_else(|| panic!("unknown clip {clip}"))
                .clone()
                .into(),
            gain: db_to_lin(*gain_db),
            retrigger: match retrigger.as_deref() {
                None | Some("restart") => Retrigger::Restart,
                Some("overlap") => Retrigger::Overlap,
                Some("toggle") => Retrigger::Toggle,
                Some(o) => panic!("unknown retrigger {o}"),
            },
            board: Slots::for_graph(&golden_patch())
                .board(match route.as_deref() {
                    None | Some("both") => "board",
                    Some("mic") => "callonly",
                    Some("monitor") => "private",
                    Some(o) => panic!("unknown route {o}"),
                })
                .expect("a board"),
        }),
        Action::Stop { key } => h.send(Command::Stop {
            key: VoiceKey(*key),
        }),
        Action::StopAll(_) => h.send(Command::StopAll),
        Action::Gain {
            target: t,
            db,
            ramp_ms,
        } => levels.set(
            h,
            target(t),
            Some(db_to_lin(*db)),
            None,
            mico_core::ms_to_frames(*ramp_ms),
        ),
        Action::Mute { target: t, muted } => {
            levels.set(h, target(t), None, Some(*muted), MUTE_RAMP_FRAMES)
        }
        Action::MicPresent(p) => h.send(Command::SetMicPresent(*p)),
        Action::Graph {
            on,
            slot,
            r#type,
            params,
        } => {
            if let Some(t) = r#type {
                let mut p = registry::create(t).unwrap_or_else(|| panic!("unknown processor {t}"));
                for (k, v) in params {
                    let id = p
                        .descriptor()
                        .param(k)
                        .unwrap_or_else(|| panic!("unknown param {k}"))
                        .id;
                    p.set_param(id, *v);
                }
                h.ctl.set_lane(*slot, Some(p)).expect("queue");
            }
            let slot = r#type.is_some().then_some(*slot);
            h.ctl
                .set_graph(golden_with(on.as_deref(), slot))
                .expect("queue");
        }
    }
}

fn dir(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(sub)
}

fn write_wav(path: &Path, r: &Rendered) {
    let spec = hound::WavSpec {
        channels: 4,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).expect("create golden");
    for i in 0..r.len() {
        for ch in [&r.mic[0], &r.mic[1], &r.mon[0], &r.mon[1]] {
            w.write_sample(ch[i]).unwrap();
        }
    }
    w.finalize().unwrap();
}

fn read_wav(path: &Path) -> Rendered {
    let mut rd = hound::WavReader::open(path).expect("open golden");
    assert_eq!(rd.spec().channels, 4);
    let samples: Vec<f32> = rd.samples::<f32>().map(Result::unwrap).collect();
    let mut r = Rendered::default();
    for frame in samples.chunks_exact(4) {
        r.mic[0].push(frame[0]);
        r.mic[1].push(frame[1]);
        r.mon[0].push(frame[2]);
        r.mon[1].push(frame[3]);
    }
    r
}

/// Human-readable level summary per 50 ms segment, snapshotted with insta.
fn metrics(r: &Rendered) -> String {
    let fmt = |x: f32| {
        let db = lin_to_db(x);
        if db < -120.0 {
            "  -inf".to_string()
        } else {
            format!("{db:6.1}")
        }
    };
    let seg = 2400;
    let mut out = String::from(
        "segment  | mic L peak/rms | mic R peak/rms | mon L peak/rms | mon R peak/rms\n",
    );
    for (i, start) in (0..r.len()).step_by(seg).enumerate() {
        let end = (start + seg).min(r.len());
        out.push_str(&format!("{:>4}ms   |", i * 50));
        for ch in [&r.mic[0], &r.mic[1], &r.mon[0], &r.mon[1]] {
            let s = &ch[start..end];
            out.push_str(&format!(" {} {}  |", fmt(peak(s)), fmt(rms(s))));
        }
        out.push('\n');
    }
    out
}

#[test]
fn golden_scenarios() {
    let bless = std::env::var_os("MICO_BLESS").is_some();
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir("scenarios"))
        .expect("scenarios dir")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml"))
        .collect();
    names.sort();
    assert!(names.len() >= 12, "expected at least 12 golden scenarios");
    std::fs::create_dir_all(dir("golden")).unwrap();

    let mut failures = Vec::new();
    for path in names {
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        let sc: Scenario = toml::from_str(&std::fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let out = render(&sc);
        assert!(out.all_finite(), "{name}: non-finite output");

        // the same scenario must render identically with a different block size
        let alt = render(&Scenario {
            block: 97,
            ..toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
        });
        let d = out.max_abs_diff(&alt);
        assert!(d <= 1e-6, "{name}: block size changes output by {d}");

        let wav = dir("golden").join(format!("{name}.wav"));
        if bless || !wav.exists() {
            if !bless {
                failures.push(format!("{name}: golden missing (run with MICO_BLESS=1)"));
                continue;
            }
            write_wav(&wav, &out);
        } else {
            let golden = read_wav(&wav);
            if golden.len() != out.len() {
                failures.push(format!(
                    "{name}: length {} != golden {}",
                    out.len(),
                    golden.len()
                ));
            } else {
                let d = out.max_abs_diff(&golden);
                if d > TOLERANCE {
                    failures.push(format!(
                        "{name}: max difference {d} ({:.1} dBFS) — {}",
                        lin_to_db(d),
                        sc.description
                    ));
                }
            }
        }
        insta::with_settings!({ snapshot_suffix => name.clone(), description => sc.description.clone(), omit_expression => true }, {
            insta::assert_snapshot!(metrics(&out));
        });
    }
    assert!(
        failures.is_empty(),
        "golden mismatches:\n{}",
        failures.join("\n")
    );
}
