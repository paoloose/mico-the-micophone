//! Incremental import into the seekable cache, and streaming from it.

use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use mico_clip::cache::{self, Cached, HEADER_LEN, MAGIC};
use mico_clip::{ClipError, Control, ImportOptions, Prepared};
use mico_core::clip::ClipId;
use mico_core::engine::{
    Command, EngineConfig, EngineController, EngineIo, EngineRt, PlaybackOp, Playhead, Retrigger,
    VoiceKey, new_engine,
};

/// Board slots of [`Rig`]'s patch: both outputs, the headphones only, the call only.
const BOTH: u8 = 0;
const HEADPHONES_ONLY: u8 = 1;
const CALL_ONLY: u8 = 2;

fn write_wav(path: &Path, rate: u32, channels: u16, frames: usize, f: impl Fn(usize, u16) -> f32) {
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..frames {
        for c in 0..channels {
            w.write_sample((f(i, c) * 32767.0) as i16).unwrap();
        }
    }
    w.finalize().unwrap();
}

fn sine(rate: u32, freq: f32, amp: f32) -> impl Fn(usize, u16) -> f32 {
    move |i, _| (i as f32 * freq * std::f32::consts::TAU / rate as f32).sin() * amp
}

fn quiet() -> impl FnMut(f32, &'static str) {
    |_, _| {}
}

fn no_norm() -> ImportOptions {
    ImportOptions {
        normalize: false,
        ..Default::default()
    }
}

#[test]
fn incremental_import_matches_whole_file_conversion() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.wav");
    write_wav(&p, 44_100, 2, 44_100 * 3, |i, c| {
        sine(44_100, 440.0 * (c + 1) as f32, 0.3)(i, c)
    });
    let whole = mico_clip::convert(&p, None, &no_norm()).unwrap();
    let mut stages = Vec::new();
    let mut progress = |f: f32, s: &'static str| stages.push((f, s));
    let mico_clip::Imported { prepared, info, .. } = mico_clip::import(
        &p,
        ClipId(1),
        &dir.path().join("cache"),
        &no_norm(),
        &mut Control {
            cancel: None,
            progress: &mut progress,
        },
    )
    .unwrap();
    let Prepared::Memory(data) = prepared else {
        panic!("a short clip is preloaded")
    };
    assert_eq!(info.channels, 2);
    let n = whole.channels[0].len();
    assert!(
        (data.frames() as i64 - n as i64).abs() <= 1,
        "{} vs {n}",
        data.frames()
    );
    // chunked resampling equals whole-buffer resampling (away from the very end)
    for (a, b) in [
        (&data.left, &whole.channels[0]),
        (&data.right, &whole.channels[1]),
    ] {
        let d = a[..n - 100]
            .iter()
            .zip(&b[..n - 100])
            .fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
        assert!(d < 1e-3, "difference {d}");
    }
    let lufs = info.loudness_lufs.unwrap();
    assert!((lufs - whole.loudness_lufs.unwrap()).abs() < 0.1, "{lufs}");
    assert!((info.peak - 0.3).abs() < 0.01);
    // progress went up to 1 through hashing and decoding
    assert!(stages.windows(2).all(|w| w[0].0 <= w[1].0), "{stages:?}");
    assert_eq!(stages.last(), Some(&(1.0, "decoding")));
    assert!(stages.iter().any(|s| s.1 == "hashing"));
}

#[test]
fn clips_longer_than_the_threshold_are_streamed_and_the_cache_is_reused() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache");
    let p = dir.path().join("long.wav");
    write_wav(&p, 48_000, 1, 48_000 * 3, sine(48_000, 1000.0, 0.5));
    let opts = ImportOptions {
        stream_secs: 2.0,
        ..no_norm()
    };
    let import = |stages: &mut Vec<&'static str>| {
        let mut progress = |_, s| stages.push(s);
        mico_clip::import(
            &p,
            ClipId(1),
            &cache_dir,
            &opts,
            &mut Control {
                cancel: None,
                progress: &mut progress,
            },
        )
        .unwrap()
    };
    let mut first = Vec::new();
    let mico_clip::Imported { prepared, info, .. } = import(&mut first);
    let Prepared::Streamed(s) = prepared else {
        panic!("a 3 s clip is streamed with a 2 s threshold")
    };
    assert_eq!(s.cache.frames, 144_000);
    assert_eq!(info.duration_secs, 3.0);
    assert_eq!(cache::read_header(&s.cache.path), Some(s.cache.clone()));
    let size = std::fs::metadata(&s.cache.path).unwrap().len();
    assert_eq!(size, HEADER_LEN + 144_000 * 4);
    // a second import reads the cache instead of decoding again
    let mut second = Vec::new();
    let again = import(&mut second).prepared;
    assert_eq!(again, Prepared::Streamed(s));
    assert!(first.iter().filter(|s| **s == "decoding").count() > 1);
    assert_eq!(second.iter().filter(|s| **s == "decoding").count(), 1);
    // only the finished file is left
    let files: Vec<_> = std::fs::read_dir(&cache_dir).unwrap().collect();
    assert_eq!(files.len(), 1);
}

#[test]
fn cancelling_stops_the_import_and_leaves_no_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache");
    let p = dir.path().join("long.wav");
    write_wav(&p, 22_050, 1, 22_050 * 20, sine(22_050, 440.0, 0.5));
    let cancel = AtomicBool::new(false);
    let mut progress = |f: f32, _| {
        if f > 0.3 {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    };
    let r = mico_clip::import(
        &p,
        ClipId(1),
        &cache_dir,
        &no_norm(),
        &mut Control {
            cancel: Some(&cancel),
            progress: &mut progress,
        },
    );
    assert!(matches!(r, Err(ClipError::Cancelled)), "{r:?}");
    assert_eq!(std::fs::read_dir(&cache_dir).unwrap().count(), 0);
}

/// Accepts `room` bytes, then fails like a full disk.
struct FullDisk {
    room: usize,
    pos: u64,
}

impl Write for FullDisk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.pos as usize + buf.len() > self.room {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        self.pos += buf.len() as u64;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for FullDisk {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        if let SeekFrom::Start(p) = to {
            self.pos = p;
        }
        Ok(self.pos)
    }
}

#[test]
fn a_full_disk_or_an_unwritable_cache_fails_the_import_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.wav");
    write_wav(&p, 48_000, 1, 48_000 * 4, sine(48_000, 440.0, 0.5));
    let r = cache::decode_into(
        &p,
        FullDisk {
            room: 300_000,
            pos: 0,
        },
        &mut Control {
            cancel: None,
            progress: &mut quiet(),
        },
    );
    match r {
        Err(e @ ClipError::Cache { .. }) => {
            assert!(
                e.to_string().contains("storage") || e.to_string().contains("space"),
                "{e}"
            )
        }
        other => panic!("expected a cache error, got {other:?}"),
    }

    // a cache directory that cannot be written
    let ro = dir.path().join("ro");
    std::fs::create_dir(&ro).unwrap();
    let mut perm = std::fs::metadata(&ro).unwrap().permissions();
    #[cfg(unix)]
    std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o555);
    // (Windows ignores read-only on folders: the check below then skips the rest)
    #[cfg(windows)]
    perm.set_readonly(true);
    std::fs::set_permissions(&ro, perm).unwrap();
    if std::fs::File::create(ro.join("probe")).is_ok() {
        eprintln!("running as root: cannot test an unwritable directory");
        return;
    }
    let r = mico_clip::import(
        &p,
        ClipId(1),
        &ro,
        &no_norm(),
        &mut Control {
            cancel: None,
            progress: &mut quiet(),
        },
    );
    assert!(matches!(r, Err(ClipError::Cache { .. })), "{r:?}");
}

// ------------------------------------------------------------ streaming

struct Rig {
    ctl: EngineController,
    rt: EngineRt,
    out: Vec<f32>,
}

impl Rig {
    fn new() -> Rig {
        use mico_graph::{CALL, Endpoint, HEADPHONES, Node, NodeKind};
        let mut patch = mico_graph::default_graph();
        for l in &mut patch.links {
            l.gain_db = 0.0;
        }
        for (board, to) in [("private", HEADPHONES), ("call-only", CALL)] {
            patch.nodes.push(Node::new(board, NodeKind::soundboard()));
            patch.connect(&Endpoint::new(board, "out"), &Endpoint::new(to, "in"));
        }
        let (ctl, rt) = new_engine(EngineConfig {
            patch,
            ..EngineConfig::default()
        });
        Rig {
            ctl,
            rt,
            out: Vec::new(),
        }
    }

    /// Runs `frames` in real time (so reader threads keep up as they would live).
    fn run(&mut self, frames: usize, block: usize) {
        let mut b = vec![vec![0.0f32; block]; 4];
        let mut left = frames;
        let start = Instant::now();
        let mut done = 0;
        while left > 0 {
            let n = left.min(block);
            let [a, bb, c, d] = &mut b[..] else {
                unreachable!()
            };
            self.rt.process(EngineIo {
                mic: None,
                out_mic: [&mut a[..n], &mut bb[..n]],
                out_monitor: [&mut c[..n], &mut d[..n]],
            });
            self.out.extend_from_slice(&a[..n]);
            left -= n;
            done += n;
            let due = Duration::from_secs_f64(done as f64 / 48_000.0);
            if let Some(wait) = due.checked_sub(start.elapsed()) {
                std::thread::sleep(wait);
            }
            self.ctl.poll_events(|_| {});
            self.ctl.collect_garbage();
        }
    }

    fn playheads(&self) -> Vec<Playhead> {
        let mut v = Vec::new();
        self.ctl.playheads(&mut v);
        v.sort_by_key(|p| p.playback);
        v
    }
}

/// An hour-long mono cache file that costs almost no disk: a sparse file, zeros except for
/// two marked regions where each sample holds `marker + offset * 1e-6`.
fn sparse_hour(path: &Path, marks: &[(u64, f32)], marked_frames: u64) -> Cached {
    let frames = 3600 * 48_000u64;
    let mut f = std::fs::File::create(path).unwrap();
    let mut h = [0u8; HEADER_LEN as usize];
    h[..8].copy_from_slice(MAGIC);
    h[8..12].copy_from_slice(&1u32.to_le_bytes());
    h[12..16].copy_from_slice(&48_000u32.to_le_bytes());
    h[16..24].copy_from_slice(&frames.to_le_bytes());
    h[24..32].copy_from_slice(&f64::NAN.to_le_bytes());
    h[32..36].copy_from_slice(&0.5f32.to_le_bytes());
    f.write_all(&h).unwrap();
    for &(at, marker) in marks {
        f.seek(SeekFrom::Start(HEADER_LEN + at * 4)).unwrap();
        let bytes: Vec<u8> = (0..marked_frames)
            .flat_map(|i| (marker + i as f32 * 1e-6).to_le_bytes())
            .collect();
        f.write_all(&bytes).unwrap();
    }
    f.set_len(HEADER_LEN + frames * 4).unwrap();
    cache::read_header(path).expect("valid cache file")
}

#[test]
fn two_instances_read_one_hour_long_file_at_different_positions() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (10 * 60 * 48_000u64, 50 * 60 * 48_000u64);
    let c = sparse_hour(
        &dir.path().join("hour.pcm"),
        &[(a, 0.1), (b, 0.3)],
        4 * 48_000,
    );
    assert_eq!(c.duration_secs(), 3600.0);

    let mut rig = Rig::new();
    let play = |rig: &mut Rig, playback: u64, at: u64| {
        let src = mico_clip::stream::open(&c, ClipId(1), 1.0, 2 * 48_000).unwrap();
        let cmds = [
            Command::Play {
                key: VoiceKey(1),
                playback,
                source: src.into(),
                gain: 1.0,
                retrigger: Retrigger::Overlap,
                board: BOTH,
            },
            Command::Playback {
                playback,
                op: PlaybackOp::Seek { frame: at },
            },
        ];
        for cmd in cmds {
            rig.ctl.send(cmd).unwrap();
        }
    };
    play(&mut rig, 1, a);
    rig.run(4800, 256);
    play(&mut rig, 2, b);
    rig.run(48_000, 256);

    let p = rig.playheads();
    assert_eq!(p.len(), 2);
    // both advance independently from their own position (after the reader fills each
    // buffer: quick when idle, slower under a fully loaded machine)
    let pa = p[0].frames - a;
    let pb = p[1].frames - b;
    assert!((40_000..=52_800).contains(&pa), "first instance at +{pa}");
    assert!((36_000..=48_000).contains(&pb), "second instance at +{pb}");
    assert_eq!(p[0].underruns + p[1].underruns, 0, "{p:?}");
    // the output is the sum of both regions: 0.1 + 0.3 plus both offsets
    let last = *rig.out.last().unwrap() as f64;
    let want = 0.4 + (pa + pb) as f64 * 1e-6;
    assert!((last - want).abs() < 2e-4, "{last} vs {want}");

    // seeking one does not disturb the other
    rig.ctl
        .send(Command::Playback {
            playback: 1,
            op: PlaybackOp::Seek { frame: a },
        })
        .unwrap();
    rig.run(24_000, 256);
    let p = rig.playheads();
    assert!((22_500..=24_000).contains(&(p[0].frames - a)), "{p:?}");
    assert!((70_500..=72_000).contains(&(p[1].frames - b)), "{p:?}");
    assert_eq!(p[0].underruns + p[1].underruns, 0, "{p:?}");
    let actual = std::fs::metadata(dir.path().join("hour.pcm")).unwrap();
    eprintln!(
        "hour-long cache: {} MB logical, {} kB on disk",
        actual.len() >> 20,
        disk_kb(&actual)
    );
}

#[cfg(unix)]
fn disk_kb(m: &std::fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(m) / 2
}

#[cfg(windows)]
fn disk_kb(m: &std::fs::Metadata) -> u64 {
    m.len() >> 10
}

/// The whole path with a real hour-long source: import (decode, resample 8 → 48 kHz,
/// loudness) into the cache, then two instances at once. Costs about 750 MB of temporary disk
/// (58 MB source, 691 MB cache) and tens of seconds in a debug build, so it is opt-in:
/// `cargo test -p mico-clip --test import -- --ignored`.
#[test]
#[ignore = "slow: imports an hour of audio (~750 MB temporary disk)"]
fn an_hour_long_source_imports_with_bounded_memory_and_streams_twice() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("hour.wav");
    let rate = 8_000u32;
    // a tone whose frequency tells the minute: 200 Hz + 10 Hz per minute
    let t = Instant::now();
    write_wav(&p, rate, 1, rate as usize * 3600, |i, _| {
        let minute = i / (rate as usize * 60);
        let f = 200.0 + 10.0 * minute as f32;
        (i as f32 * f * std::f32::consts::TAU / rate as f32).sin() * 0.25
    });
    eprintln!("source written in {:.1?}", t.elapsed());
    let t = Instant::now();
    let mico_clip::Imported { prepared, info, .. } = mico_clip::import(
        &p,
        ClipId(1),
        &dir.path().join("cache"),
        &no_norm(),
        &mut Control {
            cancel: None,
            progress: &mut quiet(),
        },
    )
    .unwrap();
    eprintln!("imported in {:.1?}", t.elapsed());
    assert!(
        (info.duration_secs - 3600.0).abs() < 0.01,
        "{}",
        info.duration_secs
    );
    let Prepared::Streamed(s) = prepared else {
        panic!("streamed")
    };
    let mut rig = Rig::new();
    for (playback, minute) in [(1u64, 10u64), (2, 50)] {
        let src = mico_clip::stream::open(&s.cache, ClipId(1), 1.0, 2 * 48_000).unwrap();
        rig.ctl
            .send(Command::Play {
                key: VoiceKey(1),
                playback,
                source: src.into(),
                gain: 1.0,
                retrigger: Retrigger::Overlap,
                board: if playback == 1 {
                    CALL_ONLY
                } else {
                    HEADPHONES_ONLY
                },
            })
            .unwrap();
        rig.ctl
            .send(Command::Playback {
                playback,
                op: PlaybackOp::Seek {
                    frame: minute * 60 * 48_000 + 48_000,
                },
            })
            .unwrap();
    }
    rig.run(48_000, 256);
    let p = rig.playheads();
    assert_eq!(p.len(), 2);
    assert_eq!(p[0].underruns + p[1].underruns, 0, "{p:?}");
    // the call hears minute 10 (300 Hz) only
    let tail = &rig.out[24_000..];
    let level = |f: f32| {
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, s) in tail.iter().enumerate() {
            let ph = i as f64 * f as f64 * std::f64::consts::TAU / 48_000.0;
            re += *s as f64 * ph.cos();
            im += *s as f64 * ph.sin();
        }
        2.0 * (re * re + im * im).sqrt() / tail.len() as f64
    };
    assert!((level(300.0) - 0.25).abs() < 0.02, "{}", level(300.0));
    assert!(level(700.0) < 0.01, "{}", level(700.0));
}

#[test]
fn two_workers_preparing_the_same_content_publish_a_valid_cache() {
    use std::sync::Barrier;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("same.wav");
    write_wav(&path, 44_100, 2, 44_100, sine(44_100, 1000.0, 0.2));
    let output = dir.path().join("cache");
    let barrier = Barrier::new(2);
    let (a, b) = std::thread::scope(|scope| {
        let prepare = || {
            barrier.wait();
            cache::prepare(
                &path,
                &output,
                &mut Control {
                    cancel: None,
                    progress: &mut quiet(),
                },
            )
            .unwrap()
        };
        let a = scope.spawn(prepare);
        let b = scope.spawn(prepare);
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(a, b);
    assert_eq!(cache::read_header(&a.path), Some(a));
    assert_eq!(std::fs::read_dir(output).unwrap().count(), 1);
}
