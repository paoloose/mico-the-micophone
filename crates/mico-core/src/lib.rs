//! Real-time mixing engine for Mico the Micophone.
//!
//! This crate contains no I/O and no `unsafe`: it turns a mono microphone signal plus clips
//! (preloaded, or streamed from disk by another thread through bounded rings, see [`stream`])
//! into two stereo outputs (the virtual microphone and the local monitor). Every playing clip
//! is a playback instance with its own transport ([`engine::PlaybackOp`]) and playhead
//! ([`engine::EngineController::playheads`]).
//! Audio backends (PipeWire, PulseAudio) drive [`engine::EngineRt::process`] from their
//! real-time callback; everything else talks to the engine through
//! [`engine::EngineController`], which only exchanges messages over lock-free ring buffers.
//!
//! # Real-time rules
//! Code reachable from [`engine::EngineRt::process`] must never allocate, free, lock, block or
//! perform syscalls. Values that need freeing (clips, processors) are sent back to the control
//! thread as [`engine::Garbage`]. The `rt-check` feature enforces the allocation rule in tests.
#![forbid(unsafe_code)]

pub mod clip;
pub mod dsp;
pub mod engine;
pub mod fx;
pub mod stream;

/// Internal sample rate of the engine. Backends negotiate this rate and let the sound server
/// resample when the graph runs at a different rate.
pub const ENGINE_RATE: u32 = 48_000;

/// Largest number of frames processed in one internal step. Larger host blocks are split.
pub const MAX_BLOCK: usize = 8192;

/// Converts milliseconds to frames at [`ENGINE_RATE`].
#[inline]
pub fn ms_to_frames(ms: f32) -> u32 {
    (ms.max(0.0) * ENGINE_RATE as f32 / 1000.0).round() as u32
}
