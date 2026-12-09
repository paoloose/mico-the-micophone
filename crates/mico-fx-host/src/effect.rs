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

    /// Samples of output that may follow silent input (a delay's buffer, a reverb's decay);
    /// `u32::MAX` for endless. Audio thread; may change with parameters. Unknown is 0.
    fn tail(&self) -> u32 {
        0
    }

    /// Sets parameter `index` (of `info().params`). Audio thread; takes effect from the next
    /// `process` call.
    fn set_param(&mut self, index: usize, value: f32);

    /// Processes stereo audio (left, right). `meters` has one value per `info().meters`
    /// entry. Audio thread; every slice has the same length, at most `MAX_BLOCK`.
    fn process_stereo(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], meters: &mut [f32]);

    /// Routes the lane's second audio bus into a plugin that declares one.
    fn process_with_sidechain(
        &mut self,
        input: [&[f32]; 2],
        _sidechain: Option<[&[f32]; 2]>,
        output: [&mut [f32]; 2],
        meters: &mut [f32],
    ) {
        self.process_stereo(input, output, meters);
    }

    /// Processes mono audio (offline tools and tests; allocates, not for the audio thread).
    fn process(&mut self, input: &[f32], output: &mut [f32], meters: &mut [f32]) {
        let mut right = vec![0.0f32; output.len()];
        self.process_stereo([input, input], [output, &mut right], meters);
    }

    /// Note on/off at the next block boundary. Velocity zero releases the note.
    fn play_note(&mut self, _pitch: u8, _velocity: u8) {}

    fn release_notes(&mut self) {}

    /// Called on the audio thread before the effect leaves it (CLAP `stop_processing`).
    fn stop(&mut self) {}

    /// Main-thread housekeeping requested by the plugin (CLAP `on_main_thread`). Must be safe
    /// to call while the audio thread processes the same instance, as the format allows.
    fn take_main_thread_handle(&mut self) -> Option<Box<dyn MainThreadHandle>> {
        None
    }
}

/// A main-thread view of a plugin that lives on the audio thread.
pub trait MainThreadHandle {
    fn idle(&mut self);
    /// An open editor needs faster input dispatch than background housekeeping.
    fn editor_open(&self) -> bool {
        false
    }
    fn parameter_changed(&mut self, _key: &str, _value: f32) {}
    fn open_editor(&mut self) -> Result<(), String> {
        Err("the plugin has no native editor".into())
    }
}

/// Stereo ↔ plugin channel adaptation. A mono plugin gets the average of left and right and
/// its output goes to both sides; a plugin with two or more inputs gets left on even and
/// right on odd channels, and its first two outputs are used.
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

    pub fn load(&mut self, [l, r]: [&[f32]; 2]) {
        let n = l.len().min(r.len());
        if let [only] = self.inputs.as_mut_slice() {
            for ((o, a), b) in only[..n].iter_mut().zip(l).zip(r) {
                *o = 0.5 * (a + b);
            }
            return;
        }
        for (i, c) in self.inputs.iter_mut().enumerate() {
            c[..n].copy_from_slice(if i % 2 == 0 { &l[..n] } else { &r[..n] });
        }
    }

    pub fn store(&self, [l, r]: [&mut [f32]; 2]) {
        let n = l.len().min(r.len());
        let second = self.outputs.get(1).unwrap_or(&self.outputs[0]);
        l[..n].copy_from_slice(&self.outputs[0][..n]);
        r[..n].copy_from_slice(&second[..n]);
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
