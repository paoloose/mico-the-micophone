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
        std::fs::copy(
            target.join("debug/libmico_fx_testplugins.so"),
            dir.join("mico-tests.clap"),
        )
        .unwrap();
        Env {
            exe: target.join("debug/mico-fx-host"),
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

struct Driver {
    p: Box<dyn Processor>,
    clock: u64,
}

impl Driver {
    fn new(fx: &Fx) -> Self {
        let mut p = fx.processor();
        p.prepare(&ProcessConfig {
            sample_rate: 48_000,
            max_block: 8192,
            channels: 1,
        });
        Driver { p, clock: 0 }
    }

    /// Runs `blocks` blocks of 256 samples of a ramp signal, roughly in real time.
    fn run(&mut self, fx: &mut Fx, blocks: usize) -> (Vec<f32>, Vec<f32>) {
        let (mut ins, mut outs) = (Vec::new(), Vec::new());
        for _ in 0..blocks {
            let mut buf = [0.0f32; 256];
            for (i, x) in buf.iter_mut().enumerate() {
                *x = (((self.clock + i as u64) % 1000) as f32 + 1.0) / 1000.0;
            }
            ins.extend_from_slice(&buf);
            {
                let mut chans: [&mut [f32]; 1] = [&mut buf];
                let mut b = AudioBlock::new(&mut chans, 256);
                let ctx = ProcessContext {
                    frames: 256,
                    frame_clock: self.clock,
                    sidechain: None,
                };
                let p = &mut self.p;
                assert_no_alloc(|| p.process(&mut b, &ctx));
            }
            outs.extend_from_slice(&buf);
            self.clock += 256;
            fx.poll();
            std::thread::sleep(Duration::from_micros(1500));
        }
        (ins, outs)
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
    let id = fx.add("clap:mico.test.gain").unwrap();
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
        fx.stats().wet.load(Ordering::Relaxed),
        "processed audio is playing"
    );
    let (ins, outs) = d.run(&mut fx, 50);
    let lat = fx.stats().latency.load(Ordering::Relaxed) as usize;
    assert!((256..=4096).contains(&lat), "latency {lat}");
    for t in lat..outs.len() {
        let want = ins[t - lat] * 0.5;
        assert!(
            (outs[t] - want).abs() < 1e-4,
            "t={t}: {} vs {want}",
            outs[t]
        );
    }
    let m = fx.meters();
    assert_eq!(m.len(), 1);
    assert!(m[0].input_rms > -20.0 && m[0].input_rms < 0.0, "{:?}", m[0]);
    fx.shutdown();
}

#[test]
fn without_a_host_the_mic_passes_dry() {
    let mut fx = fx();
    let mut d = Driver::new(&fx);
    let (ins, outs) = d.run(&mut fx, 20);
    assert_eq!(ins, outs);
}

#[test]
fn a_crashing_plugin_falls_back_to_dry_and_is_turned_off() {
    let mut fx = fx();
    fx.add("clap:mico.test.crash").unwrap();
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
    // the failed effect is not run any more: no host, the mic passes through untouched
    d.run(&mut fx, 10);
    assert_eq!(fx.host_pid(), None);
    let (ins, outs) = d.run(&mut fx, 20);
    assert_eq!(ins, outs);
}

#[test]
fn a_hanging_plugin_is_killed_and_the_mic_stays_alive() {
    let mut fx = fx();
    fx.add("clap:mico.test.hang").unwrap();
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
            // meanwhile the mic passes dry (after a short de-click)
            assert_eq!(ins[256..], outs[256..]);
            break;
        }
    }
    assert!(restarted, "{:?}", fx.info()[0].status);
    fx.shutdown();
}
