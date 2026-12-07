//! The effects contract: [`Processor`], what the engine runs in a lane of the routing graph
//! (see [`crate::engine::graph`]). In the daemon, every lane is the effects bridge; the
//! built-in utility processors ([`builtin`]) serve tests and tools.
//!
//! # Lifecycle
//! 1. The control thread creates a processor and calls [`Processor::prepare`], which may
//!    allocate ([`crate::engine::EngineController::set_lane`] does it).
//! 2. It sends the boxed processor to the engine, into a lane slot. Graphs that use the slot
//!    run it; switching graphs is crossfaded.
//! 3. A replaced processor is returned to the control thread to be dropped there.
//!
//! Everything except `prepare` runs on the real-time thread and must not allocate or block.
//! Machine-learning effects that cannot meet a block deadline declare
//! [`ProcessorKind::Async`]: they hand audio to a worker thread through ring buffers, add a
//! fixed latency and fall back to the dry signal on a missed deadline.

pub mod builtin;
pub mod registry;

/// Identifies a parameter within one processor type.
pub type ParamId = u32;

/// Physical unit of a parameter, for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    None,
    Decibels,
    Milliseconds,
    Hertz,
    Percent,
    Semitones,
}

/// Describes one automatable parameter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamDescriptor {
    pub id: ParamId,
    pub key: &'static str,
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub unit: Unit,
}

/// Whether a processor computes its output within the block or through a worker thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessorKind {
    Sync,
    /// Output lags by `extra_blocks` blocks; computed off the real-time thread.
    Async {
        extra_blocks: u32,
    },
}

/// Static description of a processor type.
#[derive(Debug)]
pub struct ProcessorDescriptor {
    /// Stable identifier used in configuration files.
    pub type_id: &'static str,
    pub name: &'static str,
    pub kind: ProcessorKind,
    pub params: &'static [ParamDescriptor],
}

impl ProcessorDescriptor {
    pub fn param(&self, key: &str) -> Option<&ParamDescriptor> {
        self.params.iter().find(|p| p.key == key)
    }
}

/// Settings a processor is prepared for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessConfig {
    pub sample_rate: u32,
    pub max_block: usize,
    pub channels: usize,
}

/// Per-block information passed to processors.
#[derive(Debug, Clone, Copy)]
pub struct ProcessContext<'a> {
    pub frames: usize,
    /// Running frame counter of the engine at the start of this block.
    pub frame_clock: u64,
    /// The dry microphone signal for this block (e.g. for ducking). Always mono.
    pub sidechain: Option<&'a [f32]>,
    /// An explicitly routed stereo sidechain, aligned to the plugin input.
    pub routed_sidechain: Option<[&'a [f32]; 2]>,
}

/// Planar audio processed in place.
pub struct AudioBlock<'a, 'b> {
    chans: &'a mut [&'b mut [f32]],
    frames: usize,
}

impl<'a, 'b> AudioBlock<'a, 'b> {
    pub fn new(chans: &'a mut [&'b mut [f32]], frames: usize) -> Self {
        debug_assert!(chans.iter().all(|c| c.len() >= frames));
        Self { chans, frames }
    }

    #[inline]
    pub fn frames(&self) -> usize {
        self.frames
    }

    #[inline]
    pub fn channels(&self) -> usize {
        self.chans.len()
    }

    #[inline]
    pub fn channel(&self, i: usize) -> &[f32] {
        &self.chans[i][..self.frames]
    }

    #[inline]
    pub fn channel_mut(&mut self, i: usize) -> &mut [f32] {
        let n = self.frames;
        &mut self.chans[i][..n]
    }

    /// All channels, each truncated to the block length by the caller as needed.
    #[inline]
    pub fn raw_mut(&mut self) -> &mut [&'b mut [f32]] {
        self.chans
    }
}

impl std::fmt::Debug for AudioBlock<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioBlock")
            .field("channels", &self.chans.len())
            .field("frames", &self.frames)
            .finish()
    }
}

/// An audio effect hosted in an insert slot.
pub trait Processor: Send + 'static {
    fn descriptor(&self) -> &'static ProcessorDescriptor;

    /// Prepares for processing. Called on the control thread; may allocate.
    fn prepare(&mut self, cfg: &ProcessConfig);

    /// Clears internal state (filters, delay lines). Real-time safe.
    fn reset(&mut self);

    /// Latency in frames; must stay constant after `prepare`.
    fn latency(&self) -> u32 {
        0
    }

    /// Frames of output that may follow silent input (reverb tails).
    fn tail(&self) -> u32 {
        0
    }

    /// Sets a parameter (unknown ids are ignored). Real-time safe; smoothing is the
    /// processor's responsibility.
    fn set_param(&mut self, id: ParamId, value: f32);

    /// Current value of a parameter.
    fn param(&self, id: ParamId) -> Option<f32>;

    /// Processes audio in place. Real-time safe.
    fn process(&mut self, block: &mut AudioBlock<'_, '_>, ctx: &ProcessContext<'_>);
}

impl std::fmt::Debug for dyn Processor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Processor({})", self.descriptor().type_id)
    }
}
