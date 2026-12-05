//! [`BridgeProcessor`]: the insert-slot processor that sends the mic to the effects host and
//! plays back what comes out.
//!
//! The daemon never waits for the host. Each block it pushes the input, wakes the host and
//! takes the processed audio that is `latency` samples old. Output sample `p` of the host is
//! always the processed input sample `p` (see `Region::host_start`), so the delay is exact.
//!
//! - **Latency** starts at one block (the host gets a whole block period to process) and
//!   grows by one block after each underrun, up to [`MAX_LATENCY`].
//! - **Underrun** (host late, hung, dead or restarting): the block is played dry, the switch
//!   is de-clicked, and the bridge re-primes; processed audio fades back in once the host
//!   delivers again.
//! - **Idle**: after a second of digital silence (the mic is closed or muted) the host is no
//!   longer woken; the first non-silent block re-primes.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use mico_bridge::{EventFd, Region};
use mico_core::MAX_BLOCK;
use mico_core::fx::{
    AudioBlock, ParamId, ProcessConfig, ProcessContext, Processor, ProcessorDescriptor,
    ProcessorKind,
};

/// Largest delay the bridge will add, in samples (~85 ms at 48 kHz).
pub const MAX_LATENCY: u64 = 4096;
const FADE: f32 = 480.0;
const DECLICK: usize = 64;
const IDLE_AFTER: u64 = 48_000;

static DESCRIPTOR: ProcessorDescriptor = ProcessorDescriptor {
    type_id: "mico.bridge",
    name: "Effects",
    kind: ProcessorKind::Async { extra_blocks: 1 },
    params: &[],
};

/// Readings the control thread can show.
#[derive(Debug, Default)]
pub struct BridgeStats {
    pub underruns: AtomicU64,
    /// Current delay through the bridge, in samples (excluding the plugins' own latency).
    pub latency: AtomicU32,
    /// Processed audio is being played (false while dry: priming, idle or host down).
    pub wet: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Priming,
    Running,
    Idle,
}

pub struct BridgeProcessor {
    region: Arc<Region>,
    wake: Arc<EventFd>,
    stats: Arc<BridgeStats>,
    state: State,
    latency: u64,
    last_block: usize,
    wet: Vec<f32>,
    dry: Vec<f32>,
    /// Current wet amount (0..1).
    mix: f32,
    last_out: f32,
    silent: u64,
}

impl BridgeProcessor {
    pub fn new(region: Arc<Region>, wake: Arc<EventFd>, stats: Arc<BridgeStats>) -> Self {
        Self {
            region,
            wake,
            stats,
            state: State::Priming,
            latency: 0,
            last_block: 0,
            wet: Vec::new(),
            dry: Vec::new(),
            mix: 0.0,
            last_out: 0.0,
            silent: 0,
        }
    }

    fn underrun(&mut self, n: usize) {
        self.stats.underruns.fetch_add(1, Ordering::Relaxed);
        self.latency = (self.latency + n as u64).min(MAX_LATENCY.max(n as u64));
        self.state = State::Priming;
    }

    /// Fills `self.wet[..n]` with processed audio if available. Returns whether it did.
    fn take_wet(&mut self, n: usize, w: u64) -> bool {
        let out = self.region.output();
        let n64 = n as u64;
        match self.state {
            State::Idle => false,
            State::Priming => {
                if w < n64 + self.latency {
                    return false;
                }
                let r = w - n64 - self.latency;
                if r < self.region.out_base() || !out.peek_at(r, &mut self.wet[..n]) {
                    return false;
                }
                out.release_to(r + n64);
                self.state = State::Running;
                true
            }
            State::Running => {
                let r = w - n64 - self.latency;
                if out.peek_at(r, &mut self.wet[..n]) {
                    out.release_to(r + n64);
                    true
                } else {
                    self.underrun(n);
                    false
                }
            }
        }
    }
}

impl Processor for BridgeProcessor {
    fn descriptor(&self) -> &'static ProcessorDescriptor {
        &DESCRIPTOR
    }

    fn prepare(&mut self, cfg: &ProcessConfig) {
        let n = cfg.max_block.max(MAX_BLOCK);
        self.wet = vec![0.0; n];
        self.dry = vec![0.0; n];
    }

    fn reset(&mut self) {
        self.state = State::Priming;
        self.mix = 0.0;
    }

    fn latency(&self) -> u32 {
        self.latency as u32
    }

    fn set_param(&mut self, _id: ParamId, _value: f32) {}

    fn param(&self, _id: ParamId) -> Option<f32> {
        None
    }

    fn process(&mut self, block: &mut AudioBlock<'_, '_>, _ctx: &ProcessContext<'_>) {
        let n = block.frames().min(self.dry.len());
        if n == 0 {
            return;
        }
        let io = &mut block.channel_mut(0)[..n];
        self.dry[..n].copy_from_slice(io);

        // idle: a second of exact silence means the mic is closed or muted
        if io.iter().all(|&x| x == 0.0) {
            self.silent += n as u64;
        } else {
            self.silent = 0;
            if self.state == State::Idle {
                self.state = State::Priming;
            }
        }
        if self.silent >= IDLE_AFTER && self.state != State::Idle {
            self.state = State::Idle;
            self.mix = 0.0;
        }
        if self.state == State::Idle {
            self.last_out = 0.0;
            self.stats.wet.store(false, Ordering::Relaxed);
            return;
        }

        if n != self.last_block {
            // a bigger graph quantum needs at least one block of cushion
            self.last_block = n;
            if (n as u64) > self.latency {
                self.latency = n as u64;
                self.state = State::Priming;
            }
        }
        let input = self.region.input();
        if input.push(&self.dry[..n]) < n {
            // host not consuming (dead or hung): the supervisor deals with it
            self.state = State::Priming;
        }
        self.wake.notify();
        let w = input.write_pos();

        let have_wet = self.take_wet(n, w);
        let step = 1.0 / FADE;
        if have_wet {
            let mut g = self.mix;
            for ((o, d), w) in io.iter_mut().zip(&self.dry[..n]).zip(&self.wet[..n]) {
                g = (g + step).min(1.0);
                *o = d * (1.0 - g) + w * g;
            }
            self.mix = g;
        } else {
            // dry; remove the jump from the last processed sample
            let offset = if self.mix > 0.0 {
                self.last_out - self.dry[0]
            } else {
                0.0
            };
            let k = DECLICK.min(n);
            for (i, (o, d)) in io[..k].iter_mut().zip(&self.dry[..k]).enumerate() {
                *o = d + offset * (1.0 - i as f32 / k as f32);
            }
            self.mix = 0.0;
        }
        self.last_out = io[n - 1];
        self.stats
            .latency
            .store(self.latency as u32, Ordering::Relaxed);
        self.stats.wet.store(have_wet, Ordering::Relaxed);
    }
}
