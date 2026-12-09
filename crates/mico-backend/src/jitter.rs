//! Ring buffers that carry audio between two stream callbacks of the same sound-server graph.
//!
//! Both callbacks run once per graph cycle with the same number of frames, but their order
//! within a cycle is not guaranteed. The consumer therefore keeps a cushion of one block: it
//! waits ("primes") until two blocks are buffered, then takes one block per call. If the
//! producer stalls, the consumer outputs what it has followed by silence and primes again; if
//! the buffer grows too large (the consumer stalled), the oldest audio is dropped.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Counters shared by the halves of a feed.
#[derive(Debug, Default)]
pub struct FeedStats {
    /// Consumer ran out of data (heard as a short dropout).
    pub underruns: AtomicU64,
    /// Producer found the ring full or the consumer dropped stale audio.
    pub overruns: AtomicU64,
}

/// Creates a feed carrying `channels`-interleaved samples, able to hold `capacity_frames`.
pub fn feed(channels: usize, capacity_frames: usize) -> (FeedProducer, FeedConsumer) {
    let (tx, rx) = rtrb::RingBuffer::new(channels * capacity_frames);
    let stats = Arc::new(FeedStats::default());
    (
        FeedProducer {
            tx,
            stats: stats.clone(),
        },
        FeedConsumer {
            rx,
            channels,
            priming: true,
            stats,
        },
    )
}

pub struct FeedProducer {
    tx: rtrb::Producer<f32>,
    stats: Arc<FeedStats>,
}

impl std::fmt::Debug for FeedProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedProducer")
            .field("free", &self.tx.slots())
            .finish()
    }
}

impl FeedProducer {
    /// Writes as many samples as fit. Real-time safe.
    pub fn push(&mut self, samples: &[f32]) {
        let (_, rest) = self.tx.push_partial_slice(samples);
        if !rest.is_empty() {
            self.stats.overruns.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Writes `frames` frames produced by `f(frame, channel)`. Real-time safe.
    pub fn push_with(
        &mut self,
        frames: usize,
        channels: usize,
        mut f: impl FnMut(usize, usize) -> f32,
    ) {
        let want = frames * channels;
        let n = want.min(self.tx.slots()) / channels * channels;
        if n < want {
            self.stats.overruns.fetch_add(1, Ordering::Relaxed);
        }
        if n == 0 {
            return;
        }
        if let Ok(chunk) = self.tx.write_chunk_uninit(n) {
            chunk.fill_from_iter((0..n).map(|i| f(i / channels, i % channels)));
        }
    }

    pub fn stats(&self) -> &Arc<FeedStats> {
        &self.stats
    }

    /// Samples written and not yet taken (for drift correction).
    pub fn buffered(&self) -> usize {
        self.tx.buffer().capacity() - self.tx.slots()
    }

    /// Whether the consumer half still exists.
    pub fn is_abandoned(&self) -> bool {
        self.tx.is_abandoned()
    }
}

pub struct FeedConsumer {
    rx: rtrb::Consumer<f32>,
    channels: usize,
    priming: bool,
    stats: Arc<FeedStats>,
}

impl std::fmt::Debug for FeedConsumer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedConsumer")
            .field("available", &self.rx.slots())
            .field("priming", &self.priming)
            .finish()
    }
}

/// Outcome of [`FeedConsumer::pull`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull {
    /// The whole block was filled with audio.
    Full,
    /// Waiting for enough audio; the block is silent.
    Priming,
    /// The producer fell behind; the block ends with silence.
    Underrun,
}

impl FeedConsumer {
    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn stats(&self) -> &Arc<FeedStats> {
        &self.stats
    }

    /// Samples currently buffered.
    pub fn available(&self) -> usize {
        self.rx.slots()
    }

    /// Whether the producer half still exists.
    pub fn is_abandoned(&self) -> bool {
        self.rx.is_abandoned()
    }

    /// Fills `out` (interleaved, length = frames × channels). Real-time safe.
    pub fn pull(&mut self, out: &mut [f32]) -> Pull {
        let n = out.len();
        let mut avail = self.rx.slots();
        if self.priming {
            if avail >= 2 * n && n > 0 {
                self.priming = false;
            } else {
                out.fill(0.0);
                return Pull::Priming;
            }
        }
        // consumer fell far behind: drop the oldest audio, keep a one-block cushion
        if avail > 4 * n.max(self.channels * 64) {
            let drop = (avail - 2 * n) / self.channels * self.channels;
            if let Ok(chunk) = self.rx.read_chunk(drop) {
                chunk.commit_all();
            }
            avail -= drop;
            self.stats.overruns.fetch_add(1, Ordering::Relaxed);
        }
        let take = n.min(avail);
        if let Ok(chunk) = self.rx.read_chunk(take) {
            let (a, b) = chunk.as_slices();
            out[..a.len()].copy_from_slice(a);
            out[a.len()..take].copy_from_slice(b);
            chunk.commit_all();
        }
        if take < n {
            out[take..].fill(0.0);
            self.priming = true;
            self.stats.underruns.fetch_add(1, Ordering::Relaxed);
            return Pull::Underrun;
        }
        Pull::Full
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primes_then_keeps_one_block_cushion() {
        let (mut tx, mut rx) = feed(1, 4096);
        let mut out = [0.0f32; 4];
        tx.push(&[1.0, 2.0, 3.0, 4.0]);
        assert_eq!(rx.pull(&mut out), Pull::Priming);
        assert_eq!(out, [0.0; 4]);
        tx.push(&[5.0, 6.0, 7.0, 8.0]);
        assert_eq!(rx.pull(&mut out), Pull::Full);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);
        // order within a cycle may flip: consumer first, producer after
        assert_eq!(rx.pull(&mut out), Pull::Full);
        assert_eq!(out, [5.0, 6.0, 7.0, 8.0]);
        tx.push(&[9.0; 4]);
        tx.push(&[10.0; 4]);
        assert_eq!(rx.pull(&mut out), Pull::Full);
        assert_eq!(out, [9.0; 4]);
    }

    #[test]
    fn underrun_pads_with_silence_and_reprimes() {
        let (mut tx, mut rx) = feed(1, 4096);
        let mut out = [0.0f32; 4];
        tx.push(&[1.0; 8]);
        assert_eq!(rx.pull(&mut out), Pull::Full);
        tx.push(&[2.0; 2]);
        rx.pull(&mut out);
        assert_eq!(rx.pull(&mut out), Pull::Underrun);
        assert_eq!(out, [2.0, 2.0, 0.0, 0.0]);
        assert_eq!(rx.stats().underruns.load(Ordering::Relaxed), 1);
        tx.push(&[3.0; 4]);
        assert_eq!(rx.pull(&mut out), Pull::Priming);
    }

    #[test]
    fn stale_backlog_is_dropped() {
        let (mut tx, mut rx) = feed(2, 8192);
        tx.push(&vec![1.0; 2 * 2000]);
        tx.push(&vec![2.0; 2 * 128]);
        let mut out = vec![0.0f32; 2 * 64];
        assert_eq!(rx.pull(&mut out), Pull::Full);
        // only about two blocks (incl. this one) were kept
        assert!(rx.available() <= 2 * 64);
        assert!(rx.stats().overruns.load(Ordering::Relaxed) >= 1);
    }

    #[test]
    fn full_ring_counts_overrun() {
        let (mut tx, _rx) = feed(1, 8);
        tx.push(&[0.5; 12]);
        assert_eq!(tx.stats().overruns.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn push_with_generates_interleaved() {
        let (mut tx, mut rx) = feed(2, 64);
        tx.push_with(4, 2, |f, c| (f * 10 + c) as f32);
        tx.push_with(4, 2, |f, c| (f * 10 + c) as f32);
        let mut out = [0.0f32; 8];
        rx.pull(&mut out);
        assert_eq!(out, [0.0, 1.0, 10.0, 11.0, 20.0, 21.0, 30.0, 31.0]);
    }
}
