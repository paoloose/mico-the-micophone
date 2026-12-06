//! Reader threads for streamed clips: each playing instance of a long clip gets its own
//! thread that keeps the instance's ring (about two seconds) filled from the cache file.
//!
//! The thread answers the voice's requests (see [`mico_core::stream`]): when the voice
//! seeks, the request's generation changes, and the reader continues from the new frame
//! under the new generation. All file I/O happens here, never in the audio callback.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::time::Duration;

use mico_core::clip::ClipId;
use mico_core::stream::{CHUNK_FRAMES, Chunk, StreamFiller, StreamSource, stream_channel};

use crate::cache::{Cached, HEADER_LEN};

/// Chunks read before the instance starts, so it starts without waiting (about 0.2 s).
const PREFILL_CHUNKS: usize = 20;
/// How long the reader sleeps when the ring is full or the source has ended.
const IDLE: Duration = Duration::from_millis(5);

struct Reader {
    file: File,
    channels: usize,
    frames: u64,
    generation: Option<u32>,
    pos: u64,
    ended: bool,
    bytes: Vec<u8>,
}

impl Reader {
    fn seek(&mut self, frame: u64) -> io::Result<()> {
        self.pos = frame.min(self.frames);
        self.ended = false;
        let off = HEADER_LEN + self.pos * self.channels as u64 * 4;
        self.file.seek(SeekFrom::Start(off)).map(|_| ())
    }

    /// Pushes up to `max` chunks; returns how many.
    fn pump(&mut self, fill: &mut StreamFiller, max: usize) -> io::Result<usize> {
        let mut pushed = 0;
        while pushed < max && fill.free() > 0 {
            let (generation, frame) = fill.request();
            if self.generation != Some(generation) {
                self.generation = Some(generation);
                self.seek(frame)?;
            }
            if self.pos >= self.frames {
                if fill.looping() {
                    self.seek(0)?;
                    continue;
                }
                if !self.ended {
                    let mut c = Chunk::new(generation, self.pos);
                    c.end = true;
                    fill.push(c);
                    self.ended = true;
                    pushed += 1;
                }
                break;
            }
            let n = ((self.frames - self.pos) as usize).min(CHUNK_FRAMES);
            let ch = self.channels;
            let bytes = &mut self.bytes[..n * ch * 4];
            self.file.read_exact(bytes)?;
            let mut c = Chunk::new(generation, self.pos);
            c.len = n as u32;
            for (i, f) in bytes.chunks_exact(ch * 4).enumerate() {
                let l = f32::from_le_bytes([f[0], f[1], f[2], f[3]]);
                c.left[i] = l;
                c.right[i] = if ch == 2 {
                    f32::from_le_bytes([f[4], f[5], f[6], f[7]])
                } else {
                    l
                };
            }
            fill.push(c);
            self.pos += n as u64;
            pushed += 1;
        }
        Ok(pushed)
    }
}

/// Opens a streamed instance of `cached`: prefills its ring, then starts its reader thread.
/// The returned source goes to the engine in `Command::Play`; the thread ends by itself once
/// the voice is gone.
pub fn open(
    cached: &Cached,
    id: ClipId,
    norm_gain: f32,
    ring_frames: usize,
) -> io::Result<StreamSource> {
    let file = File::open(&cached.path)?;
    let (src, mut fill) = stream_channel(id, cached.frames, norm_gain, ring_frames);
    let mut r = Reader {
        file,
        channels: cached.channels as usize,
        frames: cached.frames,
        generation: None,
        pos: 0,
        ended: false,
        bytes: vec![0u8; CHUNK_FRAMES * 2 * 4],
    };
    r.pump(&mut fill, PREFILL_CHUNKS)?;
    let name = cached.path.display().to_string();
    std::thread::Builder::new()
        .name("mico-stream".into())
        .spawn(move || {
            while !fill.is_closed() {
                match r.pump(&mut fill, 8) {
                    Ok(0) => std::thread::sleep(IDLE),
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(file = %name, error = %e, "cannot read streamed clip");
                        // end the instance instead of leaving it buffering forever
                        let (generation, frame) = fill.request();
                        let mut c = Chunk::new(generation, frame);
                        c.end = true;
                        while !fill.is_closed() && !fill.push(c) {
                            std::thread::sleep(IDLE);
                        }
                        break;
                    }
                }
            }
        })?;
    Ok(src)
}
