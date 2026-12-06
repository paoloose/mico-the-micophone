//! Streamed clips: long audio read from disk by another thread and handed to one voice
//! through a bounded single-producer/single-consumer ring.
//!
//! ```text
//!  reader thread ── StreamFiller ══ ring of Chunks ══▶ StreamSource ── voice (audio callback)
//!        ▲                                                  │
//!        └──────────── request: generation + frame ◀────────┘  (seek)
//! ```
//!
//! The audio callback only pops. Every chunk carries the *generation* of the request it
//! answers; a seek bumps the generation, so chunks read for an older position are discarded
//! instead of played. An empty ring never blocks: the voice plays silence and reports
//! buffering. The reader thread (see `mico-clip`) owns all file I/O.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::clip::ClipId;

/// Frames per chunk.
pub const CHUNK_FRAMES: usize = 512;

/// Default ring length: about two seconds at the engine rate.
pub const DEFAULT_RING_FRAMES: usize = 2 * crate::ENGINE_RATE as usize;

const FRAME_BITS: u32 = 40;
const FRAME_MASK: u64 = (1 << FRAME_BITS) - 1;
/// Generations wrap within 24 bits (they only need to differ from the last few).
const GEN_MASK: u32 = (1 << (64 - FRAME_BITS)) - 1;

/// A block of audio read from the source.
#[derive(Clone, Copy)]
pub struct Chunk {
    /// The request this chunk answers (see [`StreamFiller::request`]).
    pub generation: u32,
    /// Source frame of `left[0]`.
    pub start: u64,
    /// Valid frames in `left` / `right`.
    pub len: u32,
    /// The source ends after this chunk (it is not looping).
    pub end: bool,
    pub left: [f32; CHUNK_FRAMES],
    /// Same as `left` for mono sources.
    pub right: [f32; CHUNK_FRAMES],
}

impl Chunk {
    pub fn new(generation: u32, start: u64) -> Self {
        Self {
            generation,
            start,
            len: 0,
            end: false,
            left: [0.0; CHUNK_FRAMES],
            right: [0.0; CHUNK_FRAMES],
        }
    }
}

impl std::fmt::Debug for Chunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chunk")
            .field("generation", &self.generation)
            .field("start", &self.start)
            .field("len", &self.len)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct StreamCtl {
    /// `generation << 40 | frame`: where the reader should read from.
    request: AtomicU64,
    looping: AtomicBool,
    /// The voice is gone; the reader can stop.
    closed: AtomicBool,
}

fn pack(generation: u32, frame: u64) -> u64 {
    ((generation & GEN_MASK) as u64) << FRAME_BITS | (frame & FRAME_MASK)
}

/// Creates a stream for a source of `frames` frames with a ring of about `ring_frames`.
/// Allocates: call it off the audio thread.
pub fn stream_channel(
    id: ClipId,
    frames: u64,
    norm_gain: f32,
    ring_frames: usize,
) -> (StreamSource, StreamFiller) {
    let chunks = ring_frames.div_ceil(CHUNK_FRAMES).max(2);
    let (tx, rx) = rtrb::RingBuffer::new(chunks);
    let ctl = Arc::new(StreamCtl::default());
    (
        StreamSource {
            id,
            frames,
            norm_gain,
            rx,
            ctl: ctl.clone(),
            generation: 0,
            read: 0,
        },
        StreamFiller { tx, ctl, frames },
    )
}

/// What the head of the ring holds for the voice.
pub(crate) enum Head<'a> {
    /// Frames starting at source frame `start`.
    Data {
        start: u64,
        left: &'a [f32],
        right: &'a [f32],
    },
    /// The source ended (not looping).
    End,
    /// Nothing to play yet.
    Empty,
}

/// The audio-callback end of a stream (owned by one voice).
pub struct StreamSource {
    pub id: ClipId,
    /// Length of the source in frames.
    pub frames: u64,
    /// Loudness-normalisation gain (linear).
    pub norm_gain: f32,
    rx: rtrb::Consumer<Chunk>,
    ctl: Arc<StreamCtl>,
    generation: u32,
    /// Frames already played from the head chunk.
    read: usize,
}

impl std::fmt::Debug for StreamSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamSource")
            .field("id", &self.id)
            .field("frames", &self.frames)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl StreamSource {
    /// Asks the reader to continue from `frame`; older chunks are dropped. Real-time safe.
    pub(crate) fn seek(&mut self, frame: u64) {
        self.generation = (self.generation + 1) & GEN_MASK;
        self.read = 0;
        self.ctl
            .request
            .store(pack(self.generation, frame), Ordering::Release);
    }

    pub(crate) fn set_looping(&self, on: bool) {
        self.ctl.looping.store(on, Ordering::Relaxed);
    }

    /// Tells the reader to stop (the voice ended). Real-time safe.
    pub(crate) fn close(&self) {
        self.ctl.closed.store(true, Ordering::Relaxed);
    }

    /// The playable frames at the head of the ring, skipping stale chunks.
    pub(crate) fn head(&mut self) -> Head<'_> {
        loop {
            let Ok(c) = self.rx.peek() else {
                return Head::Empty;
            };
            let len = c.len as usize;
            if c.generation != self.generation || self.read >= len && !c.end {
                // stale, or used up
                let _ = self.rx.pop();
                self.read = 0;
                continue;
            }
            if self.read >= len {
                return Head::End;
            }
            // re-borrow for the returned slices
            let c = self.rx.peek().expect("peeked above");
            return Head::Data {
                start: c.start + self.read as u64,
                left: &c.left[self.read..len],
                right: &c.right[self.read..len],
            };
        }
    }

    /// Marks `n` frames of the head chunk as played.
    pub(crate) fn advance(&mut self, n: usize) {
        self.read += n;
    }
}

/// The reader end of a stream.
pub struct StreamFiller {
    tx: rtrb::Producer<Chunk>,
    ctl: Arc<StreamCtl>,
    /// Length of the source in frames.
    pub frames: u64,
}

impl std::fmt::Debug for StreamFiller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamFiller")
            .field("frames", &self.frames)
            .finish_non_exhaustive()
    }
}

impl StreamFiller {
    /// The current request: `(generation, frame)`. Chunks pushed for it must carry that
    /// generation and continue from that frame.
    pub fn request(&self) -> (u32, u64) {
        let v = self.ctl.request.load(Ordering::Acquire);
        ((v >> FRAME_BITS) as u32, v & FRAME_MASK)
    }

    /// Whether the voice wants to wrap around at the end.
    pub fn looping(&self) -> bool {
        self.ctl.looping.load(Ordering::Relaxed)
    }

    /// The voice ended or was dropped: stop reading.
    pub fn is_closed(&self) -> bool {
        self.ctl.closed.load(Ordering::Relaxed) || self.tx.is_abandoned()
    }

    /// Chunks that can be pushed without blocking.
    pub fn free(&self) -> usize {
        self.tx.slots()
    }

    /// Queues a chunk; returns false if the ring is full.
    pub fn push(&mut self, chunk: Chunk) -> bool {
        self.tx.push(chunk).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(generation: u32, start: u64, len: u32, end: bool) -> Chunk {
        let mut c = Chunk::new(generation, start);
        c.len = len;
        c.end = end;
        for i in 0..len as usize {
            c.left[i] = (start + i as u64) as f32;
            c.right[i] = -c.left[i];
        }
        c
    }

    #[test]
    fn stale_generations_are_skipped_and_end_is_reported() {
        let (mut src, mut fill) = stream_channel(ClipId(1), 2000, 1.0, 4096);
        assert_eq!(fill.request(), (0, 0));
        assert!(matches!(src.head(), Head::Empty));
        assert!(fill.push(chunk(0, 0, 512, false)));
        src.seek(1500);
        assert_eq!(fill.request(), (1, 1500));
        assert!(fill.push(chunk(0, 512, 512, false))); // stale
        assert!(fill.push(chunk(1, 1500, 500, true)));
        match src.head() {
            Head::Data { start, left, right } => {
                assert_eq!(start, 1500);
                assert_eq!(left.len(), 500);
                assert_eq!(right[1], -1501.0);
            }
            _ => panic!("expected data"),
        }
        src.advance(499);
        assert!(matches!(src.head(), Head::Data { start: 1999, .. }));
        src.advance(1);
        assert!(matches!(src.head(), Head::End));
        drop(src);
        assert!(fill.is_closed());
    }

    #[test]
    fn requests_pack_generation_and_large_frames() {
        let (mut src, fill) = stream_channel(ClipId(1), 1 << 36, 1.0, 1024);
        for _ in 0..GEN_MASK + 3 {
            src.seek(1 << 36);
        }
        assert_eq!(fill.request(), (2, 1 << 36));
    }
}
