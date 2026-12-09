//! The soundboard against a real engine (no sound server): import, load, play, stop, rename,
//! remove.

use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use mico_clip::ImportOptions;
use mico_config::Paths;
use mico_core::engine::{EngineConfig, EngineController, EngineIo, EngineRt, Event, new_engine};
use mico_ipc::ClipPatch;
use mico_soundboard::{Error, LoadResult, PlayOutcome, Soundboard};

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
        Rig::with(ImportOptions {
            normalize: false,
            ..ImportOptions::default()
        })
    }

    fn with(opts: ImportOptions) -> Rig {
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
        let (sb, warning) = Soundboard::open(
            &paths,
            opts,
            Box::new(move |clip, result| tx.send((clip, result)).is_ok()),
        );
        assert_eq!(warning, None);
        // the default patch at unity plus a board only you hear
        let mut patch = mico_graph::default_graph();
        for l in &mut patch.links {
            l.gain_db = 0.0;
        }
        patch.nodes.push(mico_graph::Node::new(
            "private",
            mico_graph::NodeKind::soundboard(),
        ));
        patch.connect(
            &mico_graph::Endpoint::new("private", "out"),
            &mico_graph::Endpoint::new(mico_graph::HEADPHONES, "in"),
        );
        let slots = mico_core::engine::graph::Slots::for_graph(&patch);
        let mut sb = sb;
        sb.set_boards(
            patch
                .boards()
                .map(|b| (b.id.clone(), slots.board(&b.id).unwrap()))
                .collect(),
        );
        let (ctl, rt) = new_engine(EngineConfig {
            patch,
            ..EngineConfig::default()
        });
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
        self.run_paced(blocks, false)
    }

    /// [`Rig::run`], in real time when `paced` (streams are read by other threads).
    fn run_paced(&mut self, blocks: usize, paced: bool) -> Vec<(String, bool)> {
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
            if paced {
                std::thread::sleep(Duration::from_micros(BLOCK as u64 * 1_000_000 / 48_000));
            }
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

    r.sb.play(&mut r.ctl, "bee", None, None, 1, &|_| false)
        .unwrap();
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
fn board_override_and_stop() {
    let mut r = Rig::new();
    let id = r.import("long", 2.0);
    r.sb.play(&mut r.ctl, &id, None, Some("private"), 1, &|_| false)
        .unwrap();
    r.run(8);
    assert_eq!(r.mic_peak, 0.0, "headphones only");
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
        r.sb.play(&mut r.ctl, &id, None, None, 1, &|_| false),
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
    r.sb.play(&mut r.ctl, "charlie", None, None, 1, &|_| false)
        .unwrap();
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

fn long_rig(stream_secs: f64) -> Rig {
    Rig::with(ImportOptions {
        normalize: false,
        stream_secs,
        ..ImportOptions::default()
    })
}

#[test]
fn long_clips_are_streamed_and_play_as_separate_instances() {
    let mut r = long_rig(1.0);
    let id = r.import("long", 3.0);
    let info = r.sb.info(&id).unwrap();
    assert!(
        info.streamed && info.loaded && info.preparing.is_none(),
        "{info:?}"
    );
    assert!((info.duration_secs - 3.0).abs() < 1e-6);
    let short = r.import("short", 0.5);
    assert!(!r.sb.info(&short).unwrap().streamed);
    assert_eq!(info.retrigger, mico_ipc::RetriggerName::Overlap);

    for playback in [1, 2] {
        let out =
            r.sb.play(&mut r.ctl, "long", Some(-6.0), None, playback, &|_| false)
                .unwrap();
        let PlayOutcome::Started(s) = out else {
            panic!("{out:?}")
        };
        assert!(s.streamed);
        assert_eq!(s.gain_db, -6.0);
    }
    let ev = r.run_paced(40, true);
    assert_eq!(ev, vec![(id.clone(), true), (id.clone(), true)]);
    // two instances of 0.5 * 0.5 (-6 dB) each, in phase
    assert!((r.mic_peak - 0.5).abs() < 0.02, "{}", r.mic_peak);
    let mut heads = Vec::new();
    r.ctl.playheads(&mut heads);
    assert_eq!(heads.len(), 2);
    assert!(heads.iter().all(|h| h.underruns == 0), "{heads:?}");

    // removing it stops both and deletes the decoded audio and its waveform
    let dir = r.paths.cache_dir.clone();
    let cache_files = |ext: &str| {
        std::fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|x| x == ext)
            })
            .count()
    };
    assert_eq!(cache_files("pcm"), 2);
    assert_eq!(cache_files("peaks"), 1, "the long clip keeps its waveform");
    assert_eq!(r.sb.waveform("long").map(|p| p.len()), Some(256));
    r.sb.remove(&mut r.ctl, "long").unwrap();
    r.run(8);
    let mut heads = Vec::new();
    r.ctl.playheads(&mut heads);
    assert!(heads.is_empty());
    assert_eq!(cache_files("pcm"), 1);
    assert_eq!(cache_files("peaks"), 0);
}

#[test]
fn toggle_clips_stop_when_live_and_report_it() {
    let mut r = Rig::new();
    let id = r.import("pad", 1.0);
    r.sb.update(
        &id,
        ClipPatch {
            retrigger: Some(mico_ipc::RetriggerName::Toggle),
            ..ClipPatch::default()
        },
    )
    .unwrap();
    let out =
        r.sb.play(&mut r.ctl, "pad", None, None, 1, &|c| c == id)
            .unwrap();
    assert_eq!(out, PlayOutcome::Toggled(id.clone()));
    assert!(r.run(4).is_empty(), "nothing started");
    let out =
        r.sb.play(&mut r.ctl, "pad", None, None, 2, &|_| false)
            .unwrap();
    assert!(matches!(out, PlayOutcome::Started(_)));
}

#[test]
fn an_import_can_be_cancelled_while_it_is_prepared() {
    let mut r = Rig::new();
    let src = r._dir.path().join("big.wav");
    write_tone(&src, 120.0);
    let id = r.sb.import(src.to_str().unwrap(), None).unwrap();
    let info = r.sb.info(&id).unwrap();
    assert!(info.preparing.is_some() && !info.loaded, "{info:?}");
    r.sb.cancel_import(&id).unwrap();
    r.next_load();
    match r.sb.finish_import(&mut r.ctl, &id) {
        Err(Error::ImportFailed(m)) => assert!(m.contains("cancelled"), "{m}"),
        other => panic!("{other:?}"),
    }
    assert!(r.sb.list().is_empty());
    assert!(matches!(
        r.sb.cancel_import("nope"),
        Err(Error::NotFound(_))
    ));
    let done = r.import("done", 0.1);
    assert!(matches!(
        r.sb.cancel_import(&done),
        Err(Error::NotPreparing(_))
    ));
    // nothing half-written is left in the cache
    let names: Vec<String> = std::fs::read_dir(&r.paths.cache_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(names.iter().all(|n| n.ends_with(".pcm")), "{names:?}");
}

#[test]
fn an_unwritable_cache_fails_long_imports_but_short_clips_still_load() {
    let mut r = long_rig(1.0);
    let cache = r.paths.cache_dir.clone();
    std::fs::create_dir_all(&cache).unwrap();
    let mut perm = std::fs::metadata(&cache).unwrap().permissions();
    #[cfg(unix)]
    std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o555);
    // (Windows ignores read-only on folders: the check below then skips the rest)
    #[cfg(windows)]
    perm.set_readonly(true);
    std::fs::set_permissions(&cache, perm).unwrap();
    if std::fs::File::create(cache.join("probe")).is_ok() {
        eprintln!("running as root: cannot test an unwritable directory");
        return;
    }
    let short = r.import("short", 0.5);
    assert!(r.sb.info(&short).unwrap().loaded);

    let src = r._dir.path().join("long.wav");
    write_tone(&src, 3.0);
    let id = r.sb.import(src.to_str().unwrap(), None).unwrap();
    r.next_load();
    match r.sb.finish_import(&mut r.ctl, &id) {
        Err(Error::ImportFailed(m)) => {
            assert!(m.contains("cannot write the decoded audio"), "{m}")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn pad_banks_and_emoji_survive_a_library_reopen() {
    use mico_ipc::BoardEdit;

    let mut rig = Rig::new();
    let first = rig.import("first", 0.1);
    let second = rig.import("second", 0.1);
    rig.sb
        .edit_board(BoardEdit::Create {
            name: "Cues".into(),
        })
        .unwrap();
    rig.sb
        .edit_board(BoardEdit::Create {
            name: "Music".into(),
        })
        .unwrap();
    rig.sb
        .edit_board(BoardEdit::MoveBank {
            bank: "Music".into(),
            before: Some("Cues".into()),
        })
        .unwrap();
    for (clip, before) in [(&first, None), (&second, Some(first.clone()))] {
        rig.sb
            .edit_board(BoardEdit::MovePad {
                clip: clip.clone(),
                bank: "Cues".into(),
                before,
            })
            .unwrap();
    }
    let emoji = "👩🏽‍🎤";
    rig.sb
        .update(
            &second,
            ClipPatch {
                emoji: Some(Some(emoji.into())),
                ..Default::default()
            },
        )
        .unwrap();
    let (mut reopened, warn) =
        Soundboard::open(&rig.paths, ImportOptions::default(), Box::new(|_, _| true));
    assert_eq!(warn, None);
    assert_eq!(reopened.banks(), ["Music", "Cues"]);
    let clips = reopened.list();
    assert_eq!((&clips[0].id, &clips[1].id), (&second, &first));
    assert_eq!(clips[0].emoji.as_deref(), Some(emoji));
    assert_eq!(clips[0].bank, "Cues");
    reopened
        .edit_board(BoardEdit::Delete {
            bank: "Cues".into(),
        })
        .unwrap();
    assert!(reopened.list().iter().all(|clip| clip.bank.is_empty()));
}

#[test]
fn favorites_keep_their_order_and_move_by_drag() {
    use mico_ipc::BoardEdit;

    let mut rig = Rig::new();
    let ids: Vec<String> = ["a", "b", "c"].iter().map(|n| rig.import(n, 0.1)).collect();
    let fav = |rig: &mut Rig, id: &str, on: bool| {
        rig.sb
            .update(
                id,
                ClipPatch {
                    favorite: Some(on),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    for id in &ids {
        fav(&mut rig, id, true);
    }
    let order = |sb: &Soundboard| {
        let mut f: Vec<(u32, String)> = sb
            .list()
            .into_iter()
            .filter_map(|c| Some((c.favorite?, c.name)))
            .collect();
        f.sort();
        f.into_iter().map(|(_, n)| n).collect::<Vec<_>>()
    };
    assert_eq!(order(&rig.sb), ["a", "b", "c"]);
    // c before a, then b to the end
    rig.sb
        .edit_board(BoardEdit::MoveFavorite {
            clip: ids[2].clone(),
            before: Some(ids[0].clone()),
        })
        .unwrap();
    rig.sb
        .edit_board(BoardEdit::MoveFavorite {
            clip: ids[1].clone(),
            before: None,
        })
        .unwrap();
    assert_eq!(order(&rig.sb), ["c", "a", "b"]);
    // unmarking takes it out; marking again puts it last
    fav(&mut rig, &ids[2], false);
    fav(&mut rig, &ids[2], true);
    let (reopened, _) =
        Soundboard::open(&rig.paths, ImportOptions::default(), Box::new(|_, _| true));
    assert_eq!(order(&reopened), ["a", "b", "c"]);
    assert!(
        rig.sb
            .edit_board(BoardEdit::MoveFavorite {
                clip: "nope".into(),
                before: None,
            })
            .is_err()
    );
}
