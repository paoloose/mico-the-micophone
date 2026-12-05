//! What the chain needs from a loaded plugin, whatever its format.

use mico_ipc::PluginInfo;

/// Largest block the host ever hands to a plugin.
pub const MAX_BLOCK: usize = 8192;
pub const SAMPLE_RATE: u32 = 48_000;

/// A plugin instance, created and destroyed on the main thread, processed on the audio thread.
pub trait Effect: Send {
    fn info(&self) -> &PluginInfo;

    /// Current parameter values, in `info().params` order (main thread, before processing).
    fn values(&self) -> Vec<f32>;

    /// Latency in samples.
    fn latency(&self) -> u32;

    /// Sets parameter `index` (of `info().params`). Audio thread; takes effect from the next
    /// `process` call.
    fn set_param(&mut self, index: usize, value: f32);

    /// Processes mono audio. `meters` has one value per `info().meters` entry. Audio thread;
    /// `input.len() == output.len() <= MAX_BLOCK`.
    fn process(&mut self, input: &[f32], output: &mut [f32], meters: &mut [f32]);

    /// Called on the audio thread before the effect leaves it (CLAP `stop_processing`).
    fn stop(&mut self) {}

    /// Main-thread housekeeping requested by the plugin (CLAP `on_main_thread`). Must be safe
    /// to call while the audio thread processes the same instance, as the format allows.
    fn main_thread_handle(&self) -> Option<Box<dyn MainThreadHandle>> {
        None
    }
}

/// A main-thread view of a plugin that lives on the audio thread.
pub trait MainThreadHandle: Send {
    fn idle(&mut self);
}

/// Mono ↔ plugin channel adaptation: the mic is copied into every input channel and the first
/// output channel is used.
#[derive(Debug)]
pub struct ChannelBuffers {
    pub inputs: Vec<Vec<f32>>,
    pub outputs: Vec<Vec<f32>>,
}

impl ChannelBuffers {
    pub fn new(ins: usize, outs: usize) -> Self {
        Self {
            inputs: (0..ins).map(|_| vec![0.0; MAX_BLOCK]).collect(),
            outputs: (0..outs).map(|_| vec![0.0; MAX_BLOCK]).collect(),
        }
    }

    pub fn load(&mut self, input: &[f32]) {
        for c in &mut self.inputs {
            c[..input.len()].copy_from_slice(input);
        }
    }

    pub fn store(&self, output: &mut [f32]) {
        let n = output.len();
        output.copy_from_slice(&self.outputs[0][..n]);
    }
}

/// Default value LADSPA/LV2 style: clamps into range, falls back to the minimum.
pub fn sanitize(v: f32, min: f32, max: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min.min(max), max.max(min))
    } else {
        min
    }
}
