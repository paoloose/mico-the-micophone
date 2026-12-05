//! The soundboard against a real engine (no sound server): import, load, play, stop, rename,
//! remove.

use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use mico_clip::ImportOptions;
use mico_config::Paths;
use mico_core::engine::{EngineConfig, EngineController, EngineIo, EngineRt, Event, new_engine};
use mico_ipc::{ClipPatch, RouteName};
use mico_soundboard::{Error, LoadResult, Soundboard};

const BLOCK: usize = 256;

struct Rig {
    _dir: tempfile::TempDir,
    paths: Paths,
    sb: Soundboard,
    loaded: mpsc::Receiver<(String, LoadResult)>,
    ctl: EngineController,
    rt: EngineRt,
    /// Peak of the virtual-mic and monitor outputs since the last `run`.
    mic_peak: f32,
    monitor_peak: f32,
}

fn write_tone(path: &Path, secs: f32) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..(48_000.0 * secs) as usize {
        let x = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin() * 0.5;
        w.write_sample((x * i16::MAX as f32) as i16).unwrap();
    }
    w.finalize().unwrap();
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let paths = Paths::under(
            &r.join("c"),
            &r.join("d"),
            &r.join("k"),
            &r.join("s"),
            &r.join("r"),
        );
        let (tx, loaded) = mpsc::channel();
        let opts = ImportOptions {
            normalize: false,
            ..ImportOptions::default()
        };
        let (sb, warning) = Soundboard::open(
            &paths,
            opts,
            Box::new(move |clip, result| tx.send((clip, result)).is_ok()),
        );
        assert_eq!(warning, None);
        let (ctl, rt) = new_engine(EngineConfig::default());
        Rig {
            _dir: dir,
            paths,
            sb,
            loaded,
            ctl,
            rt,
            mic_peak: 0.0,
            monitor_peak: 0.0,
        }
    }

    /// Waits for the next background load and hands it to the soundboard.
    fn next_load(&mut self) -> String {
        let (clip, result) = self
            .loaded
            .recv_timeout(Duration::from_secs(10))
            .expect("clip loaded");
        self.sb.clip_loaded(&clip, result);
        clip
    }

    fn import(&mut self, name: &str, secs: f32) -> String {
        let src = self._dir.path().join(format!("{name}.wav"));
        write_tone(&src, secs);
        let id = self.sb.import(src.to_str().unwrap(), None).unwrap();
        assert_eq!(self.next_load(), id);
        let info = self.sb.finish_import(&mut self.ctl, &id).unwrap();
        assert!(info.loaded);
        assert_eq!(info.name, name);
        id
    }

    /// Runs the engine for `blocks` blocks, feeding its events to the soundboard.
    fn run(&mut self, blocks: usize) -> Vec<(String, bool)> {
        let mut seen = Vec::new();
        self.mic_peak = 0.0;
        self.monitor_peak = 0.0;
        for _ in 0..blocks {
            let (mut ml, mut mr, mut nl, mut nr) =
                ([0.0; BLOCK], [0.0; BLOCK], [0.0; BLOCK], [0.0; BLOCK]);
            self.rt.process(EngineIo {
                mic: None,
                out_mic: [&mut ml, &mut mr],
                out_monitor: [&mut nl, &mut nr],
            });
            let peak = |x: &[f32]| x.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            self.mic_peak = self.mic_peak.max(peak(&ml));
            self.monitor_peak = self.monitor_peak.max(peak(&nl));
            let mut events: Vec<Event> = Vec::new();
            self.ctl.poll_events(|e| events.push(e));
            for e in &events {
                seen.extend(self.sb.engine_event(e));
            }
            self.ctl.collect_garbage();
        }
        seen
    }
}

#[test]
fn imported_clip_plays_and_is_tracked_as_playing() {
    let mut r = Rig::new();
    let id = r.import("beep", 0.2);
    assert!(r.paths.library_file.exists(), "library saved");
    assert_eq!(r.sb.counts().loaded, 1);

    r.sb.play(&mut r.ctl, "bee", None, None).unwrap();
    let ev = r.run(4);
    assert_eq!(ev, vec![(id.clone(), true)]);
    assert_eq!(r.sb.playing_ids(), vec![id.clone()]);
    assert!(r.sb.info(&id).unwrap().playing);
    assert!(r.mic_peak > 0.1 && r.monitor_peak > 0.1, "routed to both");

    // 0.2 s is ~38 blocks; it ends on its own
    let ev = r.run(60);
    assert_eq!(ev, vec![(id.clone(), false)]);
    assert!(r.sb.playing_ids().is_empty());
}

#[test]
fn route_override_and_stop() {
    let mut r = Rig::new();
    let id = r.import("long", 2.0);
    r.sb.play(&mut r.ctl, &id, None, Some(RouteName::Monitor))
        .unwrap();
    r.run(8);
    assert_eq!(r.mic_peak, 0.0, "monitor only");
    assert!(r.monitor_peak > 0.1);

    r.sb.stop(&mut r.ctl, "long").unwrap();
    let ev = r.run(8);
    assert_eq!(ev, vec![(id, false)]);
    assert!(matches!(
        r.sb.stop(&mut r.ctl, "nope"),
        Err(Error::NotFound(_))
    ));
}

#[test]
fn a_clip_that_does_not_load_is_not_kept() {
    let mut r = Rig::new();
    let src = r._dir.path().join("broken.wav");
    std::fs::write(&src, b"not audio").unwrap();
    let id = r.sb.import(src.to_str().unwrap(), None).unwrap();
    assert!(matches!(
        r.sb.play(&mut r.ctl, &id, None, None),
        Err(Error::NotPlayable(m)) if m.contains("still loading")
    ));
    r.next_load();
    assert!(matches!(
        r.sb.finish_import(&mut r.ctl, &id),
        Err(Error::ImportFailed(_))
    ));
    assert!(r.sb.list().is_empty());
    assert!(
        !r.paths.clips_dir.join(format!("{id}.wav")).exists(),
        "copy removed"
    );
    assert!(matches!(
        r.sb.import("/nonexistent/x.wav", None),
        Err(Error::ImportFailed(m)) if m.contains("is not a file")
    ));
}

#[test]
fn rename_rules_and_removal() {
    let mut r = Rig::new();
    let a = r.import("alpha", 0.1);
    r.import("bravo", 0.1);

    let rename = |n: &str| ClipPatch {
        name: Some(n.into()),
        ..ClipPatch::default()
    };
    assert!(matches!(
        r.sb.update(&a, rename("  ")),
        Err(Error::BadRequest(_))
    ));
    assert!(
        matches!(r.sb.update(&a, rename("BRAVO")), Err(Error::BadRequest(m)) if m.contains("already named"))
    );
    let info = r.sb.update(&a, rename(" charlie ")).unwrap();
    assert_eq!(info.name, "charlie");
    let info =
        r.sb.update(
            "charlie",
            ClipPatch {
                gain_db: Some(99.0),
                ..ClipPatch::default()
            },
        )
        .unwrap();
    assert_eq!(info.gain_db, 24.0, "clamped");

    // removing a playing clip stops it
    r.sb.play(&mut r.ctl, "charlie", None, None).unwrap();
    r.run(2);
    r.sb.remove(&mut r.ctl, "charlie").unwrap();
    let ev = r.run(8);
    assert_eq!(
        ev,
        Vec::<(String, bool)>::new(),
        "its voice key is forgotten"
    );
    assert_eq!(r.sb.list().len(), 1);
    assert!(matches!(
        r.sb.remove(&mut r.ctl, "charlie"),
        Err(Error::NotFound(_))
    ));

    // the library survives a restart
    drop(r.sb);
    let (tx, _rx) = mpsc::channel();
    let (sb, _) = Soundboard::open(
        &r.paths,
        ImportOptions::default(),
        Box::new(move |c, res| tx.send((c, res)).is_ok()),
    );
    assert_eq!(sb.counts().total, 1);
    assert_eq!(sb.counts().tracked, 1, "queued for loading");
}
