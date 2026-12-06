//! Manual smoke test: publishes "Mico Mic Demo", passes the default mic through and plays a
//! 1 kHz tone (mic only) from second 2 to 3. Prints backend events.

use std::sync::Arc;
use std::time::Duration;

use mico_backend::{BackendConfig, DeviceSelector};
use mico_backend_pipewire::PipeWireBackend;
use mico_core::clip::{ClipData, ClipId};
use mico_core::engine::{Command, EngineConfig, Retrigger, Route, VoiceKey, new_engine};

fn main() {
    let (mut ctl, rt) = new_engine(EngineConfig::default());
    let cfg = BackendConfig {
        node_name: "mico_demo".into(),
        description: "Mico Mic Demo".into(),
        monitor: DeviceSelector::None,
        ..BackendConfig::default()
    };
    let backend =
        PipeWireBackend::start(cfg, rt, Box::new(|e| eprintln!("event: {e:?}"))).expect("start");
    std::thread::sleep(Duration::from_secs(2));
    let tone: Vec<f32> = (0..48_000)
        .map(|i| (i as f32 * 1000.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.3)
        .collect();
    ctl.send(Command::Play {
        key: VoiceKey(1),
        playback: 0,
        source: Arc::new(ClipData::mono(ClipId(1), tone)).into(),
        gain: 1.0,
        retrigger: Retrigger::Restart,
        route: Route::MIC_ONLY,
    })
    .unwrap();
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        ctl.collect_garbage();
        ctl.poll_events(|e| eprintln!("engine: {e:?}"));
    }
    let m = ctl.meters();
    eprintln!("meters: mic {:?} out {:?}", m.mic.peak_db, m.output.peak_db);
    backend.shutdown().unwrap();
    eprintln!("stopped");
}
