//! Clip import: decode an audio file, convert it to the engine format (48 kHz, mono or stereo
//! f32) and measure its loudness so clips play at a consistent level.
//!
//! [`import`] does this incrementally into a seekable cache file keyed by the file content
//! ([`cache`]), with bounded memory whatever the length. Clips up to
//! [`ImportOptions::stream_secs`] (default [`STREAM_SECS`]) are then read into memory for
//! instant triggering; longer ones are played from the cache by a reader thread per instance
//! ([`stream`]).

pub mod cache;
pub mod peaks;
pub mod stream;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use mico_core::ENGINE_RATE;
use mico_core::clip::{ClipData, ClipId};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

pub use cache::{Cached, Control};

/// Clips longer than this (seconds) are streamed from disk instead of held in memory.
pub const STREAM_SECS: f64 = 60.0;

#[derive(Debug, thiserror::Error)]
pub enum ClipError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("unsupported or corrupt audio file {path}: {reason}")]
    Decode { path: PathBuf, reason: String },
    #[error("{path} contains no audio")]
    Empty { path: PathBuf },
    #[error("{path} is too long ({seconds:.0} s, the limit is {limit:.0} s)")]
    TooLong {
        path: PathBuf,
        seconds: f64,
        limit: f64,
    },
    #[error("resampling failed: {0}")]
    Resample(String),
    #[error("cannot write the decoded audio to {path}: {source}")]
    Cache {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("import cancelled")]
    Cancelled,
}

/// Import settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImportOptions {
    /// Normalise every clip to `target_lufs`.
    pub normalize: bool,
    pub target_lufs: f64,
    /// Largest boost/cut normalisation may apply, in dB.
    pub max_gain_db: f64,
    /// Longest clip [`convert`] and [`load`] accept, in seconds: they hold the whole clip
    /// in memory. [`import`] has no limit (long clips are streamed).
    pub max_seconds: f64,
    /// Clips longer than this (seconds) are streamed by [`import`].
    pub stream_secs: f64,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            normalize: true,
            target_lufs: -18.0,
            max_gain_db: 12.0,
            max_seconds: 300.0,
            stream_secs: STREAM_SECS,
        }
    }
}

/// Decoded audio at its original rate.
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    pub rate: u32,
    /// One vector per channel.
    pub channels: Vec<Vec<f32>>,
}

/// Facts about an imported clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipInfo {
    pub frames: usize,
    pub channels: u8,
    pub duration_secs: f64,
    /// Integrated loudness (EBU R128) if measurable (≥ 400 ms of non-silent audio).
    pub loudness_lufs: Option<f64>,
    /// Gain applied on playback by normalisation, in dB.
    pub norm_gain_db: f64,
    /// Sample peak before normalisation.
    pub peak: f32,
}

/// Decodes any supported file (WAV, FLAC, MP3, Ogg Vorbis).
pub fn decode(path: &Path) -> Result<Decoded, ClipError> {
    let derr = |reason: String| ClipError::Decode {
        path: path.to_owned(),
        reason,
    };
    let file = File::open(path).map_err(|source| ClipError::Io {
        path: path.to_owned(),
        source,
    })?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| derr(e.to_string()))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| derr("no audio track".into()))?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| derr("not an audio track".into()))?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| derr(e.to_string()))?;

    let mut rate = 0u32;
    let mut planes: Vec<Vec<f32>> = Vec::new();
    let mut interleaved: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(derr(e.to_string())),
        };
        if packet.track_id != track_id {
            continue;
        }
        let buf = match decoder.decode(&packet) {
            Ok(b) => b,
            // a corrupt frame: skip it, keep decoding
            Err(SymError::DecodeError(_)) => continue,
            Err(e) => return Err(derr(e.to_string())),
        };
        let spec = buf.spec();
        let ch = spec.channels().count().max(1);
        if planes.is_empty() {
            rate = spec.rate();
            planes = vec![Vec::new(); ch];
        }
        if ch != planes.len() {
            return Err(derr("channel count changes mid-stream".into()));
        }
        interleaved.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut interleaved);
        for frame in interleaved.chunks_exact(ch) {
            for (p, s) in planes.iter_mut().zip(frame) {
                p.push(*s);
            }
        }
    }
    if planes.is_empty() || planes[0].is_empty() || rate == 0 {
        return Err(ClipError::Empty {
            path: path.to_owned(),
        });
    }
    Ok(Decoded {
        rate,
        channels: planes,
    })
}

/// Reduces to at most two channels (front left/right) and resamples to the engine rate.
pub fn to_engine_format(d: Decoded) -> Result<Vec<Vec<f32>>, ClipError> {
    let mut chans = d.channels;
    chans.truncate(2);
    if d.rate == ENGINE_RATE {
        return Ok(chans);
    }
    resample(&chans, d.rate, ENGINE_RATE)
}

/// Offline FFT resampling of whole planar buffers.
pub fn resample(chans: &[Vec<f32>], from: u32, to: u32) -> Result<Vec<Vec<f32>>, ClipError> {
    use rubato::audioadapter::Adapter;
    use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
    use rubato::{Fft, FixedSync, Resampler};

    let channels = chans.len();
    let frames = chans[0].len();
    let rerr = |e: &dyn std::fmt::Display| ClipError::Resample(e.to_string());
    let mut rs = Fft::<f32>::new(from as usize, to as usize, 1024, channels, FixedSync::Input)
        .map_err(|e| rerr(&e))?;
    let input = SequentialSliceOfVecs::new(chans, channels, frames).map_err(|e| rerr(&e))?;
    let out = rs.process_all(&input, frames, None).map_err(|e| rerr(&e))?;
    let n = out.frames();
    Ok((0..channels)
        .map(|c| {
            (0..n)
                .map(|f| out.read_sample(c, f).unwrap_or(0.0))
                .collect()
        })
        .collect())
}

/// Integrated loudness in LUFS (None for silence or audio shorter than one gating block).
pub fn measure_lufs(chans: &[Vec<f32>], rate: u32) -> Option<f64> {
    let mut m = ebur128::EbuR128::new(chans.len() as u32, rate, ebur128::Mode::I).ok()?;
    let refs: Vec<&[f32]> = chans.iter().map(|c| c.as_slice()).collect();
    m.add_frames_planar_f32(&refs).ok()?;
    m.loudness_global().ok().filter(|l| l.is_finite())
}

fn peak(chans: &[Vec<f32>]) -> f32 {
    chans.iter().flatten().fold(0.0f32, |m, s| m.max(s.abs()))
}

/// Normalisation gain for a clip.
pub fn norm_gain_db(lufs: Option<f64>, peak: f32, opts: &ImportOptions) -> f64 {
    if !opts.normalize {
        return 0.0;
    }
    let Some(l) = lufs else { return 0.0 };
    let mut g = (opts.target_lufs - l).clamp(-opts.max_gain_db, opts.max_gain_db);
    // never boost the sample peak above full scale
    if peak > 0.0 {
        let headroom = -20.0 * (peak as f64).log10();
        g = g.min(headroom.max(0.0));
    }
    g
}

/// Cache key of a file: hash of its content.
pub fn content_hash(path: &Path) -> Result<String, ClipError> {
    let mut f = File::open(path).map_err(|source| ClipError::Io {
        path: path.to_owned(),
        source,
    })?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|source| ClipError::Io {
            path: path.to_owned(),
            source,
        })?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().to_hex()[..32].to_string())
}

/// Converted audio plus loudness, as stored in the cache.
#[derive(Debug, Clone, PartialEq)]
pub struct Converted {
    pub channels: Vec<Vec<f32>>,
    pub loudness_lufs: Option<f64>,
}

/// Decodes, converts and measures `path`, using `cache_dir` when given.
pub fn convert(
    path: &Path,
    cache_dir: Option<&Path>,
    opts: &ImportOptions,
) -> Result<Converted, ClipError> {
    if let Some(dir) = cache_dir {
        let c = cache::prepare(
            path,
            dir,
            &mut Control {
                cancel: None,
                progress: &mut |_, _| {},
            },
        )?;
        let seconds = c.duration_secs();
        if seconds > opts.max_seconds {
            return Err(ClipError::TooLong {
                path: path.to_owned(),
                seconds,
                limit: opts.max_seconds,
            });
        }
        let data = cache::load_memory(&c, ClipId(0))?;
        let mut channels = vec![data.left.into_vec()];
        if !data.right.is_empty() {
            channels.push(data.right.into_vec());
        }
        return Ok(Converted {
            channels,
            loudness_lufs: c.loudness_lufs,
        });
    }
    let decoded = decode(path)?;
    let seconds = decoded.channels[0].len() as f64 / decoded.rate as f64;
    if seconds > opts.max_seconds {
        return Err(ClipError::TooLong {
            path: path.to_owned(),
            seconds,
            limit: opts.max_seconds,
        });
    }
    let channels = to_engine_format(decoded)?;
    let loudness_lufs = measure_lufs(&channels, ENGINE_RATE);
    Ok(Converted {
        channels,
        loudness_lufs,
    })
}

/// A clip ready for the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum Prepared {
    /// Preloaded (short clips).
    Memory(ClipData),
    /// Played from the cache file (long clips): see [`stream::open`].
    Streamed(Streamed),
}

/// A long clip in the cache.
#[derive(Debug, Clone, PartialEq)]
pub struct Streamed {
    pub cache: Cached,
    /// Loudness-normalisation gain (linear).
    pub norm_gain: f32,
}

/// The result of [`import`].
#[derive(Debug, Clone, PartialEq)]
pub struct Imported {
    pub prepared: Prepared,
    pub info: ClipInfo,
    /// The cache file holding the decoded audio.
    pub cache: PathBuf,
}

/// Imports `path` through the cache: decodes it incrementally (or reuses the cache), then
/// preloads it when it is short or prepares it for streaming when it is long.
pub fn import(
    path: &Path,
    id: ClipId,
    cache_dir: &Path,
    opts: &ImportOptions,
    ctl: &mut Control,
) -> Result<Imported, ClipError> {
    let c = cache::prepare(path, cache_dir, ctl)?;
    let gain_db = norm_gain_db(c.loudness_lufs, c.peak, opts);
    let norm_gain = 10f64.powf(gain_db / 20.0) as f32;
    let info = ClipInfo {
        frames: c.frames as usize,
        channels: c.channels,
        duration_secs: c.duration_secs(),
        loudness_lufs: c.loudness_lufs,
        norm_gain_db: gain_db,
        peak: c.peak,
    };
    let file = c.path.clone();
    let prepared = if c.duration_secs() > opts.stream_secs {
        Prepared::Streamed(Streamed {
            cache: c,
            norm_gain,
        })
    } else {
        Prepared::Memory(cache::load_memory(&c, id)?.with_norm_gain(norm_gain))
    };
    Ok(Imported {
        prepared,
        info,
        cache: file,
    })
}

/// Fall back to memory if the cache could not be written, only for clips below the streaming threshold.
pub fn preload_short(
    path: &Path,
    id: ClipId,
    opts: &ImportOptions,
    ctl: &mut Control,
) -> Result<(ClipData, ClipInfo), ClipError> {
    let (clip, facts) = cache::prepare_memory(path, id, opts.stream_secs, ctl)?;
    let gain_db = norm_gain_db(facts.loudness_lufs, facts.peak, opts);
    let info = ClipInfo {
        frames: facts.frames as usize,
        channels: facts.channels,
        duration_secs: facts.duration_secs(),
        loudness_lufs: facts.loudness_lufs,
        norm_gain_db: gain_db,
        peak: facts.peak,
    };
    Ok((clip.with_norm_gain(10f64.powf(gain_db / 20.0) as f32), info))
}

/// Loads a clip ready for the engine.
pub fn load(
    path: &Path,
    id: ClipId,
    cache_dir: Option<&Path>,
    opts: &ImportOptions,
) -> Result<(ClipData, ClipInfo), ClipError> {
    let c = convert(path, cache_dir, opts)?;
    Ok(build(c, id, opts))
}

/// Turns converted audio into engine clip data.
pub fn build(c: Converted, id: ClipId, opts: &ImportOptions) -> (ClipData, ClipInfo) {
    let p = peak(&c.channels);
    let gain_db = norm_gain_db(c.loudness_lufs, p, opts);
    let frames = c.channels[0].len();
    let n_ch = c.channels.len() as u8;
    let mut it = c.channels.into_iter();
    let left = it.next().unwrap_or_default();
    let data = match it.next() {
        Some(right) => ClipData::stereo(id, left, right),
        None => ClipData::mono(id, left),
    }
    .with_norm_gain(10f64.powf(gain_db / 20.0) as f32);
    let info = ClipInfo {
        frames,
        channels: n_ch,
        duration_secs: frames as f64 / ENGINE_RATE as f64,
        loudness_lufs: c.loudness_lufs,
        norm_gain_db: gain_db,
        peak: p,
    };
    (data, info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_wav(
        path: &Path,
        rate: u32,
        channels: u16,
        frames: usize,
        f: impl Fn(usize, u16) -> f32,
    ) {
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

    fn zero_crossings(x: &[f32]) -> usize {
        x.windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count()
    }

    #[test]
    fn wav_44k1_is_resampled_to_48k_preserving_pitch() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("tone.wav");
        write_wav(&p, 44_100, 1, 44_100, sine(44_100, 1000.0, 0.1));
        let c = convert(&p, None, &ImportOptions::default()).unwrap();
        assert_eq!(c.channels.len(), 1);
        let n = c.channels[0].len();
        assert!((n as i64 - 48_000).abs() <= 2, "frames {n}");
        // 1 kHz -> ~2000 zero crossings per second
        let zc =
            zero_crossings(&c.channels[0][1000..n - 1000]) as f64 / ((n - 2000) as f64 / 48_000.0);
        assert!((zc - 2000.0).abs() < 10.0, "zero crossings/s {zc}");
    }

    #[test]
    fn a_cached_clip_overview_matches_memory_and_is_kept_beside_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("tone.wav");
        write_wav(&p, 48_000, 2, 48_000, |i, c| {
            if c == 1 && i > 24_000 { 0.8 } else { 0.2 }
        });
        let cache_dir = dir.path().join("cache");
        let i = import(
            &p,
            ClipId(1),
            &cache_dir,
            &ImportOptions::default(),
            &mut Control {
                cancel: None,
                progress: &mut |_, _| {},
            },
        )
        .unwrap();
        let cached = cache::read_header(&i.cache).unwrap();
        let memory = cache::load_memory(&cached, ClipId(1)).unwrap();
        let from_file = peaks::of_cache(&cached).unwrap();
        assert_eq!(from_file, peaks::of_memory(&memory));
        assert!(from_file[10] < from_file[200], "{from_file:?}");
        assert!(peaks::sidecar(&i.cache).exists());
        std::fs::write(&i.cache, b"gone").unwrap();
        assert_eq!(
            peaks::of_cache(&cached).unwrap(),
            from_file,
            "read from the sidecar"
        );
    }

    #[test]
    fn loudness_of_reference_sine() {
        // 1 kHz sine at -20 dBFS peak in mono: -23.0 LUFS (EBU R128 reference behaviour)
        let rate = 48_000;
        let amp = 10f32.powf(-20.0 / 20.0);
        let x: Vec<f32> = (0..rate * 3)
            .map(|i| sine(rate as u32, 1000.0, amp)(i, 0))
            .collect();
        let l = measure_lufs(&[x], rate as u32).unwrap();
        assert!((l - (-23.0)).abs() < 0.5, "lufs {l}");
    }

    #[test]
    fn normalisation_targets_lufs_within_limits() {
        let opts = ImportOptions::default();
        assert!((norm_gain_db(Some(-23.0), 0.1, &opts) - 5.0).abs() < 1e-9);
        // capped by max gain
        assert_eq!(norm_gain_db(Some(-60.0), 0.001, &opts), 12.0);
        // capped by sample-peak headroom
        assert!((norm_gain_db(Some(-30.0), 0.5, &opts) - 6.0206).abs() < 1e-3);
        // loud clips are turned down
        assert_eq!(norm_gain_db(Some(-5.0), 1.0, &opts), -12.0);
        assert_eq!(norm_gain_db(None, 0.5, &opts), 0.0);
        let off = ImportOptions {
            normalize: false,
            ..opts
        };
        assert_eq!(norm_gain_db(Some(-40.0), 0.1, &off), 0.0);
    }

    #[test]
    fn stereo_and_multichannel_become_stereo() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("multi.wav");
        write_wav(&p, 48_000, 4, 4800, |_, c| 0.1 * (c as f32 + 1.0));
        let (data, info) = load(
            &p,
            ClipId(1),
            None,
            &ImportOptions {
                normalize: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(info.channels, 2);
        assert!(!data.is_mono());
        assert!((data.left[100] - 0.1).abs() < 1e-3 && (data.right[100] - 0.2).abs() < 1e-3);
        assert_eq!(data.frames(), 4800);
    }

    #[test]
    fn cache_round_trips_and_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let p = dir.path().join("a.wav");
        write_wav(&p, 22_050, 2, 22_050, sine(22_050, 440.0, 0.3));
        let a = convert(&p, Some(&cache), &ImportOptions::default()).unwrap();
        let files: Vec<_> = std::fs::read_dir(&cache).unwrap().collect();
        assert_eq!(files.len(), 1);
        let b = convert(&p, Some(&cache), &ImportOptions::default()).unwrap();
        assert_eq!(a, b);
        // corrupt cache is ignored and rewritten
        let f = files[0].as_ref().unwrap().path();
        std::fs::write(&f, b"garbage").unwrap();
        let c = convert(&p, Some(&cache), &ImportOptions::default()).unwrap();
        assert_eq!(a, c);
    }

    #[test]
    fn rejects_garbage_and_empty_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.mp3");
        std::fs::write(&p, b"this is not audio at all").unwrap();
        assert!(matches!(decode(&p), Err(ClipError::Decode { .. })));
        let e = dir.path().join("empty.wav");
        write_wav(&e, 48_000, 1, 0, |_, _| 0.0);
        assert!(matches!(
            decode(&e),
            Err(ClipError::Empty { .. }) | Err(ClipError::Decode { .. })
        ));
        assert!(matches!(
            decode(&dir.path().join("missing.wav")),
            Err(ClipError::Io { .. })
        ));
    }

    #[test]
    fn too_long_clips_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("long.wav");
        write_wav(&p, 8000, 1, 8000 * 3, |_, _| 0.0);
        let opts = ImportOptions {
            max_seconds: 2.0,
            ..Default::default()
        };
        assert!(matches!(
            convert(&p, None, &opts),
            Err(ClipError::TooLong { .. })
        ));
    }

    /// Exercises the compressed decoders when `ffmpeg` is available to make fixtures.
    #[test]
    fn compressed_formats_decode() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            eprintln!("ffmpeg not found; skipping compressed-format decode test");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.wav");
        write_wav(&src, 44_100, 2, 44_100, sine(44_100, 1000.0, 0.25));
        for (ext, codec) in [
            ("flac", "flac"),
            ("mp3", "libmp3lame"),
            ("ogg", "libvorbis"),
        ] {
            let out = dir.path().join(format!("t.{ext}"));
            let ok = std::process::Command::new("ffmpeg")
                .args(["-loglevel", "error", "-y", "-i"])
                .arg(&src)
                .args(["-c:a", codec])
                .arg(&out)
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                eprintln!("ffmpeg cannot encode {ext}; skipping");
                continue;
            }
            let c = convert(&out, None, &ImportOptions::default())
                .unwrap_or_else(|e| panic!("{ext}: {e}"));
            let n = c.channels[0].len();
            assert!((n as i64 - 48_000).abs() < 3000, "{ext}: {n} frames");
            let zc = zero_crossings(&c.channels[0][4000..n - 4000]) as f64
                / ((n - 8000) as f64 / 48_000.0);
            assert!((zc - 2000.0).abs() < 20.0, "{ext}: {zc} crossings/s");
        }
    }
}
