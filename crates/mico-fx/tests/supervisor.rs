//! The supervisor and the bridge against the real `mico-fx-host` and the test plugins.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use assert_no_alloc::{AllocDisabler, assert_no_alloc};
use mico_core::fx::{AudioBlock, ProcessConfig, ProcessContext, Processor};
use mico_fx::Fx;
use mico_ipc::EffectStatus;

#[global_allocator]
static ALLOC: AllocDisabler = AllocDisabler;

struct Env {
    exe: PathBuf,
    dir: PathBuf,
}

fn env() -> &'static Env {
    static E: OnceLock<Env> = OnceLock::new();
    E.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let st = std::process::Command::new(env!("CARGO"))
            .args([
                "build",
                "-q",
                "-p",
                "mico-fx-host",
                "-p",
                "mico-fx-testplugins",
                "-p",
                "mico-delay",
            ])
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(st.success());
        let target = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| root.join("target"));
        let dir = std::env::temp_dir().join(format!("mico-fx-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lib = |name: &str| {
            use std::env::consts::{DLL_PREFIX, DLL_SUFFIX};
            target.join(format!("debug/{DLL_PREFIX}{name}{DLL_SUFFIX}"))
        };
        std::fs::copy(lib("mico_fx_testplugins"), dir.join("mico-tests.clap")).unwrap();
        std::fs::copy(lib("mico_delay"), dir.join("mico-delay.clap")).unwrap();
        Env {
            exe: target.join(format!(
                "debug/mico-fx-host{}",
                std::env::consts::EXE_SUFFIX
            )),
            dir,
        }
    })
}

fn fx() -> Fx {
    let e = env();
    // SAFETY: test-only; every test sets the same value.
    unsafe { std::env::set_var("MICO_PLUGIN_PATH_ONLY", "1") };
    let cache = e
        .dir
        .join(format!("cache-{:?}.json", std::thread::current().id()));
    let cat = Fx::scan(&e.exe, Some(e.dir.as_os_str()), &cache).unwrap();
    let mut fx = Fx::new(e.exe.clone(), Some(e.dir.clone().into_os_string())).unwrap();
    fx.set_catalog(cat);
    fx
}

/// Puts plugin `reference` alone in lane 0 and returns its node id.
fn add(fx: &mut Fx, reference: &str) -> String {
    let spec = fx.new_spec(reference, None).unwrap();
    let id = spec.id.clone();
    let mut specs = fx.specs();
    specs.push(spec);
    fx.set_effects(specs);
    fx.set_lanes(vec![vec![id.clone()]]);
    id
}

struct Driver {
    p: Box<dyn Processor>,
    clock: u64,
    /// Right = -left (stereo plugins); otherwise both sides are equal (mono plugins hear the
    /// average of the two).
    stereo: bool,
}

impl Driver {
    fn new(fx: &Fx) -> Self {
        let mut p = fx.lane_processor(0);
        p.prepare(&ProcessConfig {
            sample_rate: 48_000,
            max_block: 8192,
            channels: 2,
        });
        Driver {
            p,
            clock: 0,
            stereo: false,
        }
    }

    /// Runs `blocks` blocks of 256 frames of a ramp signal (right = -left), roughly in real
    /// time. Returns the left input and the left and right outputs.
    fn run(&mut self, fx: &mut Fx, blocks: usize) -> (Vec<f32>, Vec<f32>) {
        let (mut ins, mut outs) = (Vec::new(), Vec::new());
        for _ in 0..blocks {
            let mut l = [0.0f32; 256];
            for (i, x) in l.iter_mut().enumerate() {
                *x = (((self.clock + i as u64) % 1000) as f32 + 1.0) / 1000.0;
            }
            let sign = if self.stereo { -1.0 } else { 1.0 };
            let mut r = l.map(|x| x * sign);
            ins.extend_from_slice(&l);
            {
                let mut chans: [&mut [f32]; 2] = [&mut l, &mut r];
                let mut b = AudioBlock::new(&mut chans, 256);
                let ctx = ProcessContext {
                    frames: 256,
                    frame_clock: self.clock,
                    sidechain: None,
                    routed_sidechain: None,
                };
                let p = &mut self.p;
                assert_no_alloc(|| p.process(&mut b, &ctx));
            }
            for (a, b) in l.iter().zip(&r) {
                assert_eq!(*a, *b * sign, "left and right stay apart");
            }
            outs.extend_from_slice(&l);
            self.clock += 256;
            fx.poll();
            std::thread::sleep(Duration::from_micros(1500));
        }
        (ins, outs)
    }

    fn latency(&self) -> usize {
        self.p.latency() as usize
    }

    /// Runs `blocks` blocks of a constant `value` (both sides); returns the left output.
    fn run_const(&mut self, fx: &mut Fx, blocks: usize, value: f32) -> Vec<f32> {
        let mut outs = Vec::new();
        for _ in 0..blocks {
            let (mut l, mut r) = ([value; 256], [value; 256]);
            {
                let mut chans: [&mut [f32]; 2] = [&mut l, &mut r];
                let mut b = AudioBlock::new(&mut chans, 256);
                let ctx = ProcessContext {
                    frames: 256,
                    frame_clock: self.clock,
                    sidechain: None,
                    routed_sidechain: None,
                };
                self.p.process(&mut b, &ctx);
            }
            outs.extend_from_slice(&l);
            self.clock += 256;
            fx.poll();
            // real time (256 frames at 48 kHz)
            std::thread::sleep(Duration::from_micros(5333));
        }
        outs
    }
}

/// `outs` is `ins` delayed by `lat` frames (times `gain`) from frame `from` on.
fn assert_delayed(ins: &[f32], outs: &[f32], lat: usize, gain: f32, from: usize) {
    for t in from.max(lat)..outs.len() {
        let want = ins[t - lat] * gain;
        assert!(
            (outs[t] - want).abs() < 1e-4,
            "t={t}: {} vs {want} (latency {lat})",
            outs[t]
        );
    }
}

fn wait_status(
    fx: &mut Fx,
    d: &mut Driver,
    want: impl Fn(&EffectStatus) -> bool,
    secs: u64,
) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        d.run(fx, 10);
        if fx.info().first().is_some_and(|e| want(&e.status)) {
            return true;
        }
    }
    false
}

#[test]
fn processed_audio_is_exact_and_delayed_by_the_reported_latency() {
    let mut fx = fx();
    let id = add(&mut fx, "clap:mico.test.gain");
    let mut d = Driver::new(&fx);
    assert!(wait_status(
        &mut fx,
        &mut d,
        |s| *s == EffectStatus::Running,
        5
    ));
    fx.set_param(&id, "Gain", -6.020_6).unwrap();
    d.run(&mut fx, 100);
    assert!(
        fx.stats(0).wet.load(Ordering::Relaxed),
        "processed audio is playing"
    );
    let (ins, outs) = d.run(&mut fx, 50);
    let lat = d.latency();
    assert!((256..=4096).contains(&lat), "latency {lat}");
    assert_delayed(&ins, &outs, lat, 0.5, 0);
    let m = fx.meters();
    assert_eq!(m.len(), 1);
    assert!(m[0].input_rms > -20.0 && m[0].input_rms < 0.0, "{:?}", m[0]);
    let output = m[0].output.as_ref().unwrap();
    assert!((output.rms - m[0].input_rms + 6.0206).abs() < 0.1);
    assert!((output.peak - m[0].input_peak + 6.0206).abs() < 0.1);

    fx.enable(&id, false).unwrap();
    d.run(&mut fx, 100);
    let m = fx.meters();
    let output = m[0].output.as_ref().unwrap();
    assert_eq!(output.rms, m[0].input_rms);
    assert_eq!(output.peak, m[0].input_peak);
    fx.shutdown();
}

#[test]
fn a_stereo_plugin_keeps_left_and_right_apart() {
    let mut fx = fx();
    let id = add(&mut fx, "clap:mico.test.stereo-gain");
    let mut d = Driver::new(&fx);
    d.stereo = true;
    assert!(wait_status(
        &mut fx,
        &mut d,
        |s| *s == EffectStatus::Running,
        5
    ));
    fx.set_param(&id, "Gain", -6.020_6).unwrap();
    d.run(&mut fx, 100);
    let (ins, outs) = d.run(&mut fx, 50);
    assert_delayed(&ins, &outs, d.latency(), 0.5, 0);
    fx.shutdown();
}

#[test]
fn a_plugin_latency_is_part_of_the_lane_latency() {
    let mut fx = fx();
    add(&mut fx, "clap:mico.test.delay");
    let mut d = Driver::new(&fx);
    assert!(wait_status(
        &mut fx,
        &mut d,
        |s| *s == EffectStatus::Running,
        5
    ));
    d.run(&mut fx, 100);
    let (ins, outs) = d.run(&mut fx, 50);
    let lat = d.latency();
    assert_eq!(fx.plugin_latency(&fx.specs()[0].id), 64);
    assert!(lat >= 256 + 64, "latency {lat}");
    assert_delayed(&ins, &outs, lat, 1.0, 0);
    fx.shutdown();
}

#[test]
fn without_a_host_the_lane_passes_its_input_delayed() {
    let mut fx = fx();
    let mut d = Driver::new(&fx);
    let (ins, outs) = d.run(&mut fx, 20);
    assert_eq!(d.latency(), 256);
    assert_delayed(&ins, &outs, 256, 1.0, 0);
}

#[test]
fn a_crashing_plugin_falls_back_to_dry_and_is_turned_off() {
    let mut fx = fx();
    add(&mut fx, "clap:mico.test.crash");
    let mut d = Driver::new(&fx);
    assert!(
        wait_status(
            &mut fx,
            &mut d,
            |s| matches!(s, EffectStatus::Failed { .. }),
            20
        ),
        "{:?}",
        fx.info()[0].status
    );
    let EffectStatus::Failed { reason } = &fx.info()[0].status else {
        unreachable!()
    };
    assert!(reason.contains("crashed"), "{reason}");
    assert!(!fx.usable(&fx.specs()[0].id));
    // the failed effect is not run any more: no host, the input passes unprocessed
    d.run(&mut fx, 10);
    assert_eq!(fx.host_pid(), None);
    let (ins, outs) = d.run(&mut fx, 20);
    assert_delayed(&ins, &outs, d.latency(), 1.0, 0);
}

#[test]
fn a_hanging_plugin_is_killed_and_the_mic_stays_alive() {
    let mut fx = fx();
    add(&mut fx, "clap:mico.test.hang");
    let mut d = Driver::new(&fx);
    assert!(wait_status(
        &mut fx,
        &mut d,
        |s| *s == EffectStatus::Running,
        5
    ));
    let first = fx.host_pid().unwrap();
    // the plugin hangs on its 10th block; the supervisor notices within ~2 s
    let start = Instant::now();
    let mut restarted = false;
    while start.elapsed() < Duration::from_secs(8) {
        let (ins, outs) = d.run(&mut fx, 20);
        if fx.host_pid().is_some_and(|p| p != first)
            || matches!(fx.info()[0].status, EffectStatus::Restarting)
        {
            restarted = true;
            // meanwhile the input passes unprocessed (after a short de-click)
            assert_delayed(&ins, &outs, d.latency(), 1.0, 256);
            break;
        }
    }
    assert!(restarted, "{:?}", fx.info()[0].status);
    fx.shutdown();
}

#[test]
fn clap_plugin_state_survives_a_host_crash() {
    let state = tempfile::tempdir().unwrap();
    let mut fx = fx();
    fx.set_plugin_state_dir(state.path().to_path_buf());
    let id = add(&mut fx, "clap:mico.test.latch");
    let mut d = Driver::new(&fx);
    // quiet input only (the ramp of `wait_status` would latch it)
    let start = Instant::now();
    while fx
        .info()
        .first()
        .is_none_or(|e| e.status != EffectStatus::Running)
    {
        assert!(start.elapsed() < Duration::from_secs(20), "not running");
        d.run_const(&mut fx, 10, 0.2);
    }
    let out = d.run_const(&mut fx, 40, 0.2);
    assert_eq!(*out.last().unwrap(), 0.2, "passes audio before latching");
    d.run_const(&mut fx, 10, 0.9);
    let out = d.run_const(&mut fx, 40, 0.2);
    assert_eq!(*out.last().unwrap(), 0.0, "latched");
    let file = state.path().join(format!("{id}-clap.state"));
    let start = Instant::now();
    while !file.is_file() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "state never saved"
        );
        d.run_const(&mut fx, 10, 0.2);
    }

    let pid = fx.host_pid().expect("a host");
    // SAFETY: the effects host this test started.
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL)
    };
    #[cfg(windows)]
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .status();
    let start = Instant::now();
    while fx.host_pid().is_none_or(|p| p == pid)
        || fx
            .info()
            .first()
            .is_none_or(|e| e.status != EffectStatus::Running)
    {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "host not restarted"
        );
        d.run_const(&mut fx, 10, 0.2);
    }
    let out = d.run_const(&mut fx, 100, 0.2);
    assert_eq!(*out.last().unwrap(), 0.0, "still latched after the restart");
}

#[test]
fn plugins_follow_the_tempo_set_in_mico() {
    let mut fx = fx();
    fx.set_transport(90.0, 4, 4);
    add(&mut fx, "clap:mico.test.tempo");
    let mut d = Driver::new(&fx);
    let start = Instant::now();
    while fx
        .info()
        .first()
        .is_none_or(|e| e.status != EffectStatus::Running)
    {
        assert!(start.elapsed() < Duration::from_secs(20), "not running");
        d.run_const(&mut fx, 10, 0.0);
    }
    let out = d.run_const(&mut fx, 60, 0.0);
    assert!(
        (out.last().unwrap() - 0.09).abs() < 1e-6,
        "{}",
        out.last().unwrap()
    );
    // a change reaches the running host
    fx.set_transport(140.0, 3, 4);
    let out = d.run_const(&mut fx, 60, 0.0);
    assert!(
        (out.last().unwrap() - 0.14).abs() < 1e-6,
        "{}",
        out.last().unwrap()
    );
}

#[test]
fn a_delay_plays_out_what_it_holds_after_the_input_falls_silent() {
    // longer than the second of silence after which an idle lane stops waking the host
    const DELAY_MS: f32 = 1500.0;
    let mut fx = fx();
    let id = add(&mut fx, "clap:site.paoloose.apps.mico.delay");
    let mut d = Driver::new(&fx);
    assert!(wait_status(
        &mut fx,
        &mut d,
        |s| *s == EffectStatus::Running,
        5
    ));
    fx.set_param(&id, "Time", DELAY_MS).unwrap();
    d.run_const(&mut fx, 40, 0.0);
    assert!(fx.stats(0).wet.load(Ordering::Relaxed), "processed audio");

    // a short burst, then silence for longer than the delay plus the idle second
    let burst = d.run_const(&mut fx, 20, 0.5);
    let after = d.run_const(&mut fx, 700, 0.0);
    let out: Vec<f32> = burst.into_iter().chain(after).collect();
    let at = (DELAY_MS * 48.0) as usize + d.latency();
    let heard = out[at..at + 20 * 256]
        .iter()
        .filter(|x| (**x - 0.5).abs() < 1e-3);
    assert!(
        heard.count() > 19 * 256,
        "the burst comes out {DELAY_MS} ms later"
    );
    assert!(
        out[..at - 256].iter().all(|x| x.abs() < 1e-6),
        "and not before"
    );
    // then, with nothing left to play, the lane rests
    assert!(!fx.stats(0).wet.load(Ordering::Relaxed), "idle afterwards");
}
