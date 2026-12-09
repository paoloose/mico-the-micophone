//! Incremental import into a seekable cache file.
//!
//! [`prepare`] decodes a file packet by packet, resamples it to 48 kHz in fixed chunks and
//! writes it to the cache while measuring loudness and peak in the same pass, so memory stays
//! bounded whatever the length of the file. The result is read back whole for short clips
//! ([`load_memory`]) or streamed for long ones ([`crate::stream::open`]).
//!
//! # Cache format (`<content hash>-48000-v2.pcm`)
//!
//! ```text
//!  0  magic     b"MICOPCM2"
//!  8  channels  u32 LE (1 or 2)
//! 12  rate      u32 LE (48000)
//! 16  frames    u64 LE
//! 24  loudness  f64 LE, integrated LUFS (NaN when not measurable)
//! 32  peak      f32 LE, sample peak before normalisation
//! 36  reserved  zeros up to 64
//! 64  samples   f32 LE, interleaved
//! ```
//!
//! A file is written to a unique temporary path and renamed when complete, so a crash, cancel or
//! full disk never leaves a truncated cache behind.

use std::fs::File;
use std::io::{self, BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use mico_core::ENGINE_RATE;
use mico_core::clip::{ClipData, ClipId};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;

use crate::ClipError;

pub const MAGIC: &[u8; 8] = b"MICOPCM2";
pub const HEADER_LEN: u64 = 64;
/// Bump with the format or the conversion.
const CACHE_VERSION: &str = "v2";

/// Facts stored in a cache file's header.
#[derive(Debug, Clone, PartialEq)]
pub struct Cached {
    pub path: PathBuf,
    pub channels: u8,
    pub frames: u64,
    pub loudness_lufs: Option<f64>,
    pub peak: f32,
}

impl Cached {
    pub fn duration_secs(&self) -> f64 {
        self.frames as f64 / ENGINE_RATE as f64
    }
}

/// Where a file's decoded audio is cached.
pub fn cache_file(dir: &Path, hash: &str) -> PathBuf {
    dir.join(format!("{hash}-{ENGINE_RATE}-{CACHE_VERSION}.pcm"))
}

/// Reads and checks a cache file's header (the size must match: no truncated files).
pub fn read_header(path: &Path) -> Option<Cached> {
    let mut f = File::open(path).ok()?;
    let mut h = [0u8; HEADER_LEN as usize];
    f.read_exact(&mut h).ok()?;
    if &h[..8] != MAGIC {
        return None;
    }
    let channels = u32::from_le_bytes(h[8..12].try_into().ok()?);
    let rate = u32::from_le_bytes(h[12..16].try_into().ok()?);
    let frames = u64::from_le_bytes(h[16..24].try_into().ok()?);
    let lufs = f64::from_le_bytes(h[24..32].try_into().ok()?);
    let peak = f32::from_le_bytes(h[32..36].try_into().ok()?);
    let len = f.metadata().ok()?.len();
    if !(1..=2).contains(&channels)
        || rate != ENGINE_RATE
        || frames == 0
        || frames
            .checked_mul(channels as u64 * 4)
            .and_then(|data| data.checked_add(HEADER_LEN))
            != Some(len)
    {
        return None;
    }
    Some(Cached {
        path: path.to_owned(),
        channels: channels as u8,
        frames,
        loudness_lufs: lufs.is_finite().then_some(lufs),
        peak,
    })
}

/// Reads a whole cache file into memory (short clips).
pub fn load_memory(c: &Cached, id: ClipId) -> Result<ClipData, ClipError> {
    let io = |source| ClipError::Io {
        path: c.path.clone(),
        source,
    };
    let mut f = File::open(&c.path).map_err(io)?;
    f.seek(SeekFrom::Start(HEADER_LEN)).map_err(io)?;
    read_memory(c, id, f).map_err(io)
}

/// Decodes a short clip even when the cache directory is unavailable. The same incremental
/// converter writes to a bounded in-memory buffer, so a long source aborts at the limit.
pub fn prepare_memory(
    path: &Path,
    id: ClipId,
    max_secs: f64,
    ctl: &mut Control,
) -> Result<(ClipData, Cached), ClipError> {
    let max_frames = (f64::from(ENGINE_RATE) * max_secs) as usize;
    let limit = (HEADER_LEN as usize).saturating_add(max_frames.saturating_mul(8));
    let mut memory = BoundedMemory {
        cursor: Cursor::new(Vec::new()),
        limit,
    };
    let c = decode_into(path, &mut memory, ctl)?;
    if c.duration_secs() > max_secs {
        return Err(ClipError::TooLong {
            path: path.to_owned(),
            seconds: c.duration_secs(),
            limit: max_secs,
        });
    }
    memory.cursor.set_position(HEADER_LEN);
    let clip = read_memory(&c, id, memory.cursor).map_err(|source| ClipError::Io {
        path: path.to_owned(),
        source,
    })?;
    Ok((clip, c))
}

struct BoundedMemory {
    cursor: Cursor<Vec<u8>>,
    limit: usize,
}

impl Write for BoundedMemory {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.cursor.position().saturating_add(bytes.len() as u64) > self.limit as u64 {
            return Err(io::Error::other(
                "clip exceeds the in-memory fallback capacity",
            ));
        }
        self.cursor.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for BoundedMemory {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

fn read_memory(c: &Cached, id: ClipId, mut f: impl Read) -> io::Result<ClipData> {
    let frames = c.frames as usize;
    let ch = c.channels as usize;
    let mut planes = vec![Vec::with_capacity(frames); ch];
    let mut buf = vec![0u8; 1 << 16];
    let mut left = frames * ch * 4;
    let mut idx = 0usize;
    while left > 0 {
        let n = buf.len().min(left);
        f.read_exact(&mut buf[..n])?;
        for b in buf[..n].chunks_exact(4) {
            planes[idx % ch].push(f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            idx += 1;
        }
        left -= n;
    }
    let mut it = planes.into_iter();
    let l = it.next().unwrap_or_default();
    Ok(match it.next() {
        Some(r) => ClipData::stereo(id, l, r),
        None => ClipData::mono(id, l),
    })
}

/// Progress and cancellation of a [`prepare`].
pub struct Control<'a> {
    /// Set from another thread to stop; `prepare` then fails with [`ClipError::Cancelled`].
    pub cancel: Option<&'a AtomicBool>,
    /// Called with `(fraction 0..1, stage)` about every percent.
    pub progress: &'a mut dyn FnMut(f32, &'static str),
}

impl Control<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.is_some_and(|c| c.load(Ordering::Relaxed))
    }
}

/// Share of the progress bar spent hashing (the rest is decoding).
const HASH_SHARE: f32 = 0.05;

/// Decodes `path` into the cache (or reuses an earlier result) with bounded memory.
pub fn prepare(path: &Path, cache_dir: &Path, ctl: &mut Control) -> Result<Cached, ClipError> {
    let hash = hash_with_progress(path, ctl)?;
    let dest = cache_file(cache_dir, &hash);
    if let Some(c) = read_header(&dest) {
        (ctl.progress)(1.0, "decoding");
        return Ok(c);
    }
    let cache_err = |source| ClipError::Cache {
        path: dest.clone(),
        source,
    };
    std::fs::create_dir_all(cache_dir).map_err(cache_err)?;
    let pending = tempfile::Builder::new()
        .prefix(".mico-cache-")
        .suffix(".part")
        .tempfile_in(cache_dir)
        .map_err(cache_err)?;
    let mut c = decode_into(path, pending.as_file(), ctl).map_err(|e| match e {
        ClipError::Cache { path, source } if path.as_os_str().is_empty() => cache_err(source),
        e => e,
    })?;
    if ctl.cancelled() {
        return Err(ClipError::Cancelled);
    }
    // A full disk may only show when the data reaches it.
    pending.as_file().sync_all().map_err(cache_err)?;
    if let Err(err) = pending.persist(&dest) {
        // Windows refuses to replace a file another worker is reading: when that worker
        // published the same content, its file is as good as ours
        for _ in 0..10 {
            if let Some(existing) = read_header(&dest) {
                return Ok(existing);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        return Err(cache_err(err.error));
    }
    c.path = dest;
    Ok(c)
}

fn hash_with_progress(path: &Path, ctl: &mut Control) -> Result<String, ClipError> {
    let io = |source| ClipError::Io {
        path: path.to_owned(),
        source,
    };
    let mut f = File::open(path).map_err(io)?;
    let total = f.metadata().map_err(io)?.len().max(1);
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    let (mut done, mut shown) = (0u64, 0.0f32);
    loop {
        if ctl.cancelled() {
            return Err(ClipError::Cancelled);
        }
        let n = f.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done += n as u64;
        let frac = done as f32 / total as f32 * HASH_SHARE;
        if frac - shown >= 0.01 {
            shown = frac;
            (ctl.progress)(frac, "hashing");
        }
    }
    Ok(h.finalize().to_hex()[..32].to_string())
}

/// A file that counts the bytes symphonia reads (for progress).
struct Counting {
    f: File,
    pos: Arc<AtomicU64>,
    len: u64,
}

impl Read for Counting {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.f.read(buf)?;
        self.pos.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Seek for Counting {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = self.f.seek(to)?;
        self.pos.store(p, Ordering::Relaxed);
        Ok(p)
    }
}

impl MediaSource for Counting {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

/// Decodes and resamples `path` into `out` (cache format). The `path` of the result is empty.
pub fn decode_into<W: Write + Seek>(
    path: &Path,
    out: W,
    ctl: &mut Control,
) -> Result<Cached, ClipError> {
    let derr = |reason: String| ClipError::Decode {
        path: path.to_owned(),
        reason,
    };
    let io = |source| ClipError::Io {
        path: path.to_owned(),
        source,
    };
    let f = File::open(path).map_err(io)?;
    let len = f.metadata().map_err(io)?.len().max(1);
    let pos = Arc::new(AtomicU64::new(0));
    let src = Counting {
        f,
        pos: pos.clone(),
        len,
    };
    let mss = MediaSourceStream::new(Box::new(src), Default::default());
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

    let mut out = Some(out);
    let mut pipe: Option<Pipeline<W>> = None;
    let mut interleaved: Vec<f32> = Vec::new();
    let mut shown = 0.0f32;
    loop {
        if ctl.cancelled() {
            return Err(ClipError::Cancelled);
        }
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => break,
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
        if pipe.is_none() {
            let w = out.take().expect("first packet");
            pipe = Some(Pipeline::new(spec.rate(), ch, w).map_err(pipe_err)?);
        }
        let p = pipe.as_mut().expect("created above");
        if ch != p.in_channels || spec.rate() != p.rate {
            return Err(derr("channel count or rate changes mid-stream".into()));
        }
        interleaved.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut interleaved);
        p.push(&interleaved).map_err(pipe_err)?;
        let frac =
            HASH_SHARE + (1.0 - HASH_SHARE) * pos.load(Ordering::Relaxed) as f32 / len as f32;
        if frac - shown >= 0.01 {
            shown = frac;
            (ctl.progress)(frac.min(0.999), "decoding");
        }
    }
    let Some(p) = pipe else {
        return Err(ClipError::Empty {
            path: path.to_owned(),
        });
    };
    let c = p.finish().map_err(pipe_err)?;
    if c.frames == 0 {
        return Err(ClipError::Empty {
            path: path.to_owned(),
        });
    }
    (ctl.progress)(1.0, "decoding");
    Ok(c)
}

enum PipeError {
    Io(io::Error),
    Other(String),
}

fn pipe_err(e: PipeError) -> ClipError {
    match e {
        // the cache path is filled in by the caller's message
        PipeError::Io(source) => ClipError::Cache {
            path: PathBuf::new(),
            source,
        },
        PipeError::Other(r) => ClipError::Resample(r),
    }
}

impl From<io::Error> for PipeError {
    fn from(e: io::Error) -> Self {
        PipeError::Io(e)
    }
}

/// Input frames per resampler call.
const RESAMPLE_CHUNK: usize = 1024;

/// Downmix → resample → measure → write, chunk by chunk.
struct Pipeline<W: Write + Seek> {
    rate: u32,
    in_channels: usize,
    channels: usize,
    rs: Option<rubato::Fft<f32>>,
    /// Planar input waiting for a full resampler chunk.
    pending: Vec<Vec<f32>>,
    out: Vec<Vec<f32>>,
    to_trim: usize,
    frames_in: u64,
    frames_out: u64,
    writer: BufWriter<W>,
    meter: Option<ebur128::EbuR128>,
    peak: f32,
    scratch: Vec<f32>,
}

impl<W: Write + Seek> Pipeline<W> {
    fn new(rate: u32, in_channels: usize, w: W) -> Result<Self, PipeError> {
        use rubato::Resampler;
        let channels = in_channels.min(2);
        let mut writer = BufWriter::with_capacity(1 << 16, w);
        writer.write_all(&[0u8; HEADER_LEN as usize])?;
        let rs = if rate == ENGINE_RATE {
            None
        } else {
            Some(
                rubato::Fft::<f32>::new(
                    rate as usize,
                    ENGINE_RATE as usize,
                    RESAMPLE_CHUNK,
                    channels,
                    rubato::FixedSync::Input,
                )
                .map_err(|e| PipeError::Other(e.to_string()))?,
            )
        };
        let to_trim = rs.as_ref().map_or(0, |r| r.output_delay());
        let out_max = rs.as_ref().map_or(0, |r| r.output_frames_max());
        Ok(Self {
            rate,
            in_channels,
            channels,
            rs,
            pending: vec![Vec::with_capacity(RESAMPLE_CHUNK * 2); channels],
            out: vec![vec![0.0; out_max]; channels],
            to_trim,
            frames_in: 0,
            frames_out: 0,
            writer,
            meter: ebur128::EbuR128::new(
                channels as u32,
                ENGINE_RATE,
                ebur128::Mode::I | ebur128::Mode::HISTOGRAM,
            )
            .ok(),
            peak: 0.0,
            scratch: Vec::new(),
        })
    }

    /// Takes interleaved frames with `in_channels` channels (extra channels are dropped).
    fn push(&mut self, interleaved: &[f32]) -> Result<(), PipeError> {
        let ich = self.in_channels;
        for frame in interleaved.chunks_exact(ich) {
            for (p, s) in self.pending.iter_mut().zip(frame) {
                p.push(*s);
            }
        }
        self.frames_in += (interleaved.len() / ich) as u64;
        if self.rs.is_none() {
            let n = self.pending[0].len();
            self.emit_pending(n)?;
            return Ok(());
        }
        while self.pending[0].len() >= RESAMPLE_CHUNK {
            self.resample(None)?;
        }
        Ok(())
    }

    /// Writes `n` frames from `pending` as they are (no resampling).
    fn emit_pending(&mut self, n: usize) -> Result<(), PipeError> {
        let planes: Vec<Vec<f32>> = self
            .pending
            .iter_mut()
            .map(|p| p.drain(..n).collect())
            .collect();
        let refs: Vec<&[f32]> = planes.iter().map(|p| p.as_slice()).collect();
        self.write(&refs, n)
    }

    /// One resampler call; `partial` feeds fewer frames than a full chunk (padded with zeros).
    fn resample(&mut self, partial: Option<usize>) -> Result<(), PipeError> {
        use rubato::Resampler;
        use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
        let rs = self.rs.as_mut().expect("resampling");
        let ch = self.channels;
        let avail = self.pending[0].len();
        let in_frames = partial.map_or(RESAMPLE_CHUNK, |_| avail);
        if in_frames < RESAMPLE_CHUNK {
            for p in &mut self.pending {
                p.resize(RESAMPLE_CHUNK, 0.0);
            }
        }
        let other = |e: &dyn std::fmt::Display| PipeError::Other(e.to_string());
        let input =
            SequentialSliceOfVecs::new(&self.pending, ch, RESAMPLE_CHUNK).map_err(|e| other(&e))?;
        let out_len = self.out[0].len();
        let mut output =
            SequentialSliceOfVecs::new_mut(&mut self.out, ch, out_len).map_err(|e| other(&e))?;
        let indexing = rubato::Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: partial,
            active_channels_mask: None,
        };
        let (_, nout) = rs
            .process_into_buffer(&input, &mut output, Some(&indexing))
            .map_err(|e| other(&e))?;
        for p in &mut self.pending {
            p.drain(..in_frames.min(p.len()));
            if partial.is_some() {
                p.clear();
            }
        }
        let skip = self.to_trim.min(nout);
        self.to_trim -= skip;
        // never write more than the input's length in output frames
        let expected =
            (self.frames_in as f64 * ENGINE_RATE as f64 / self.rate as f64).ceil() as u64;
        let room = expected.saturating_sub(self.frames_out) as usize;
        let n = (nout - skip).min(room);
        let out = std::mem::take(&mut self.out);
        let refs: Vec<&[f32]> = out.iter().map(|p| &p[skip..skip + n]).collect();
        let r = self.write(&refs, n);
        self.out = out;
        r
    }

    fn write(&mut self, planes: &[&[f32]], n: usize) -> Result<(), PipeError> {
        if n == 0 {
            return Ok(());
        }
        self.scratch.clear();
        for i in 0..n {
            for p in planes {
                let s = p[i];
                self.peak = self.peak.max(s.abs());
                self.scratch.push(s);
            }
        }
        if let Some(m) = self.meter.as_mut() {
            let _ = m.add_frames_f32(&self.scratch);
        }
        let mut bytes = [0u8; 4096];
        for block in self.scratch.chunks(1024) {
            for (b, s) in bytes.chunks_exact_mut(4).zip(block) {
                b.copy_from_slice(&s.to_le_bytes());
            }
            self.writer.write_all(&bytes[..block.len() * 4])?;
        }
        self.frames_out += n as u64;
        Ok(())
    }

    fn finish(mut self) -> Result<Cached, PipeError> {
        if self.rs.is_some() {
            let expected =
                (self.frames_in as f64 * ENGINE_RATE as f64 / self.rate as f64).ceil() as u64;
            if !self.pending[0].is_empty() {
                let n = self.pending[0].len();
                self.resample(Some(n))?;
            }
            // flush the resampler's delay line with silence
            let mut guard = 0;
            while self.frames_out < expected && guard < 64 {
                self.resample(Some(0))?;
                guard += 1;
            }
        }
        let lufs = self
            .meter
            .as_ref()
            .and_then(|m| m.loudness_global().ok())
            .filter(|l| l.is_finite());
        let mut h = [0u8; HEADER_LEN as usize];
        h[..8].copy_from_slice(MAGIC);
        h[8..12].copy_from_slice(&(self.channels as u32).to_le_bytes());
        h[12..16].copy_from_slice(&ENGINE_RATE.to_le_bytes());
        h[16..24].copy_from_slice(&self.frames_out.to_le_bytes());
        h[24..32].copy_from_slice(&lufs.unwrap_or(f64::NAN).to_le_bytes());
        h[32..36].copy_from_slice(&self.peak.to_le_bytes());
        self.writer.flush()?;
        let mut w = self.writer.into_inner().map_err(|e| e.into_error())?;
        w.seek(SeekFrom::Start(0))?;
        w.write_all(&h)?;
        w.flush()?;
        Ok(Cached {
            path: PathBuf::new(),
            channels: self.channels as u8,
            frames: self.frames_out,
            loudness_lufs: lufs,
            peak: self.peak,
        })
    }
}
