//! [`BridgeLane`]: the processor that runs one stereo lane of plugins in the effects host. The
//! engine's graph runtime calls it for every plugin lane of the routing graph.
//!
//! The daemon never waits for the host. Each block it pushes the lane's input, wakes the host
//! and takes the processed audio that is `latency` frames old. Output frame `p` of the host
//! is always the processed input frame `p` (see `Lane::host_start`), so the delay is exact.
//!
//! - **Latency** is the bridge cushion plus the lane's plugin latency. The cushion starts at
//!   two blocks while a host is running, leaving time to process all active lanes. It grows
//!   by a block after each underrun, up to [`MAX_LATENCY`]. A lane that never ran a host
//!   uses one block for dry audio.
//! - **Fallback** (host late, hung, dead or restarting): the lane plays its input unprocessed
//!   but delayed by the same latency, so every path through the graph stays time-aligned (a
//!   split-and-merge never comb-filters). Switching is de-clicked, and processed audio fades
//!   back in once the host delivers again.
//! - **Idle**: once the input has been digitally silent for a second plus the plugins' tail
//!   (a delay's buffer, a reverb's decay: [`Lane::chain_tail`]) and the processed output has
//!   been quiet for a second, the host is no longer woken; the first non-silent block
//!   re-primes. Waiting for the tail and the output lets a delay play out what it holds
//!   instead of keeping it until the next sound pushes it out.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use mico_bridge::shm::FLAG_RUNNING;
use mico_bridge::{EventFd, Region};
use mico_core::MAX_BLOCK;
use mico_core::fx::{
    AudioBlock, ParamId, ProcessConfig, ProcessContext, Processor, ProcessorDescriptor,
    ProcessorKind,
};

/// Largest cushion the bridge adds, in frames (~85 ms at 48 kHz).
pub const MAX_LATENCY: u64 = 4096;
/// Frames of input history kept for the delayed dry fallback (latency + one block).
const DRY_FRAMES: usize = 1 << 15;
/// Maximum delay a lane reports, including its resync cushion, in frames.
pub const MAX_LANE_LATENCY: u32 = (DRY_FRAMES - MAX_BLOCK) as u32;
const FADE: f32 = 480.0;
const DECLICK: usize = 64;
const IDLE_AFTER: u64 = 48_000;
/// Output below this (-100 dBFS) counts as quiet for going idle.
const QUIET: f32 = 1e-5;

static DESCRIPTOR: ProcessorDescriptor = ProcessorDescriptor {
    type_id: "mico.bridge",
    name: "Effects",
    kind: ProcessorKind::Async { extra_blocks: 2 },
    params: &[],
};

/// Readings the control thread can show (one per lane).
#[derive(Debug, Default)]
pub struct BridgeStats {
    pub underruns: AtomicU64,
    /// Current cushion through the bridge, in frames (excluding the plugins' own latency).
    pub latency: AtomicU32,
    /// Processed audio is being played (false while dry: priming, idle or host down).
    pub wet: AtomicBool,
    /// The engine ran this lane recently (it is part of the active graph).
    pub active: AtomicBool,
    /// A source plugin can produce audio without any samples at the input.
    pub source: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Priming,
    Running,
    Idle,
}

pub struct BridgeLane {
    region: Arc<Region>,
    lane: usize,
    wake: Arc<EventFd>,
    stats: Arc<BridgeStats>,
    state: State,
    /// Cushion, frames.
    cushion: u64,
    last_block: usize,
    /// Keep the cushion when the host stops so dry routing stays time-aligned.
    host_seen: bool,
    wet: [Vec<f32>; 2],
    /// Input history (ring of DRY_FRAMES) for the delayed dry signal.
    hist: [Vec<f32>; 2],
    hist_pos: usize,
    /// Current wet amount (0..1).
    mix: f32,
    last_out: [f32; 2],
    /// Frames of exactly silent input in a row.
    silent: u64,
    /// Frames of quiet output in a row.
    quiet: u64,
    /// The output ring may hold leftovers of an earlier use of this lane.
    fresh: bool,
}

impl BridgeLane {
    pub fn new(
        region: Arc<Region>,
        lane: usize,
        wake: Arc<EventFd>,
        stats: Arc<BridgeStats>,
    ) -> Self {
        Self {
            region,
            lane,
            wake,
            stats,
            state: State::Priming,
            cushion: 0,
            last_block: 0,
            host_seen: false,
            wet: [Vec::new(), Vec::new()],
            hist: [Vec::new(), Vec::new()],
            hist_pos: 0,
            mix: 0.0,
            last_out: [0.0; 2],
            silent: 0,
            quiet: 0,
            fresh: true,
        }
    }

    /// Total delay of the lane: cushion plus the plugins' latency, at most what the history
    /// holds.
    fn total_latency(&self) -> usize {
        let plugins = self.region.lane(self.lane).chain_latency() as u64;
        ((self.cushion + plugins) as usize).min(MAX_LANE_LATENCY as usize)
    }

    fn underrun(&mut self, n: usize) {
        self.stats.underruns.fetch_add(1, Ordering::Relaxed);
        self.cushion = (self.cushion + n as u64).min(MAX_LATENCY.max(n as u64));
        self.state = State::Priming;
    }

    /// Fills `self.wet[..][..n]` with processed audio if available. Returns whether it did.
    fn take_wet(&mut self, n: usize, w: u64) -> bool {
        let lane = self.region.lane(self.lane);
        let out = lane.output();
        let n64 = n as u64;
        let [wl, wr] = &mut self.wet;
        match self.state {
            State::Idle => false,
            State::Priming => {
                if w < n64 + self.cushion {
                    return false;
                }
                let r = w - n64 - self.cushion;
                if r < lane.out_base() || !out.peek_at(r, &mut wl[..n], &mut wr[..n]) {
                    return false;
                }
                out.release_to(r + n64);
                self.state = State::Running;
                true
            }
            State::Running => {
                let r = w - n64 - self.cushion;
                if out.peek_at(r, &mut wl[..n], &mut wr[..n]) {
                    out.release_to(r + n64);
                    true
                } else {
                    self.underrun(n);
                    false
                }
            }
        }
    }

    /// Writes the input into the history and returns where it starts.
    fn record(&mut self, io: [&[f32]; 2], n: usize) -> usize {
        let start = self.hist_pos;
        for (c, ch) in io.iter().enumerate() {
            for (i, &x) in ch[..n].iter().enumerate() {
                self.hist[c][(start + i) & (DRY_FRAMES - 1)] = x;
            }
        }
        self.hist_pos = (start + n) & (DRY_FRAMES - 1);
        start
    }

    /// The input of `delay` frames ago, for the block that starts at history position `start`.
    #[inline]
    fn delayed(&self, c: usize, start: usize, i: usize, delay: usize) -> f32 {
        self.hist[c][(start + DRY_FRAMES + i - delay) & (DRY_FRAMES - 1)]
    }
}

impl Processor for BridgeLane {
    fn descriptor(&self) -> &'static ProcessorDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, cfg: &ProcessConfig) {
        let n = cfg.max_block.max(MAX_BLOCK);
        self.wet = [vec![0.0; n], vec![0.0; n]];
        self.hist = [vec![0.0; DRY_FRAMES], vec![0.0; DRY_FRAMES]];
    }

    fn reset(&mut self) {
        self.state = State::Priming;
        self.mix = 0.0;
        self.silent = 0;
        self.quiet = 0;
        self.last_out = [0.0; 2];
        for h in &mut self.hist {
            h.fill(0.0);
        }
        self.fresh = true;
    }

    fn latency(&self) -> u32 {
        self.total_latency() as u32
    }

    fn set_param(&mut self, _id: ParamId, _value: f32) {}

    fn param(&self, _id: ParamId) -> Option<f32> {
        None
    }

    fn process(&mut self, block: &mut AudioBlock<'_, '_>, ctx: &ProcessContext<'_>) {
        let n = block.frames().min(self.wet[0].len());
        if n == 0 || block.channels() < 2 {
            return;
        }
        let [l, r] = block.raw_mut() else {
            return;
        };
        let (l, r) = (&mut l[..n], &mut r[..n]);
        if self.fresh {
            self.fresh = false;
            self.region.lane(self.lane).output().clear();
        }
        self.stats.active.store(true, Ordering::Relaxed);
        let start = self.record([&*l, &*r], n);

        // idle: a second of exact silence (the mic is closed or muted), once what the plugins
        // still hold has played out
        if !self.stats.source.load(Ordering::Relaxed)
            && l.iter().chain(r.iter()).all(|&x| x == 0.0)
            && ctx
                .routed_sidechain
                .is_none_or(|[l, r]| l.iter().chain(r).all(|&x| x == 0.0))
        {
            self.silent += n as u64;
        } else {
            self.silent = 0;
            if self.state == State::Idle {
                self.state = State::Priming;
            }
        }
        let tail = self.region.lane(self.lane).chain_tail();
        let played_out = tail != u32::MAX
            && self.silent >= IDLE_AFTER + u64::from(tail) + self.total_latency() as u64
            && self.quiet >= IDLE_AFTER;
        if played_out && self.state != State::Idle {
            self.state = State::Idle;
            self.mix = 0.0;
        }

        let have_wet = if self.state == State::Idle {
            false
        } else {
            let has_host = self.region.flags() & FLAG_RUNNING != 0;
            if n != self.last_block || (has_host && !self.host_seen) {
                self.last_block = n;
                self.host_seen |= has_host;
                let minimum = if self.host_seen { 2 * n } else { n } as u64;
                if minimum > self.cushion {
                    self.cushion = minimum;
                    self.state = State::Priming;
                }
            }
            let input = self.region.lane(self.lane).input();
            if input.push_with_sidechain(l, r, ctx.routed_sidechain) < n {
                // host not consuming (dead or hung): the supervisor deals with it
                self.state = State::Priming;
            }
            self.wake.notify();
            let w = input.write_pos();
            self.take_wet(n, w)
        };

        let delay = self.total_latency();
        let step = 1.0 / FADE;
        if have_wet {
            let mut g = self.mix;
            for i in 0..n {
                g = (g + step).min(1.0);
                let dl = self.delayed(0, start, i, delay);
                let dr = self.delayed(1, start, i, delay);
                l[i] = dl * (1.0 - g) + self.wet[0][i] * g;
                r[i] = dr * (1.0 - g) + self.wet[1][i] * g;
            }
            self.mix = g;
        } else {
            // the delayed dry input; remove the jump from the last processed sample
            let k = DECLICK.min(n);
            let first = [
                self.delayed(0, start, 0, delay),
                self.delayed(1, start, 0, delay),
            ];
            let offset = if self.mix > 0.0 {
                [self.last_out[0] - first[0], self.last_out[1] - first[1]]
            } else {
                [0.0; 2]
            };
            for i in 0..n {
                let fade = if i < k {
                    1.0 - i as f32 / k as f32
                } else {
                    0.0
                };
                l[i] = self.delayed(0, start, i, delay) + offset[0] * fade;
                r[i] = self.delayed(1, start, i, delay) + offset[1] * fade;
            }
            self.mix = 0.0;
        }
        self.last_out = [l[n - 1], r[n - 1]];
        if l.iter().chain(r.iter()).all(|x| x.abs() < QUIET) {
            self.quiet += n as u64;
        } else {
            self.quiet = 0;
        }
        self.stats
            .latency
            .store(self.cushion as u32, Ordering::Relaxed);
        self.stats.wet.store(have_wet, Ordering::Relaxed);
    }
}
