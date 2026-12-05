//! The effect chain as the audio thread sees it. Edits arrive through a lock-free queue and are
//! applied at block boundaries; every insertion, removal and on/off switch is crossfaded.

use mico_bridge::Region;
use mico_bridge::shm::{MAX_EFFECTS, MAX_METERS};

use crate::effect::{Effect, MAX_BLOCK, SAMPLE_RATE};

/// Crossfade length for chain edits.
const FADE_SAMPLES: f32 = SAMPLE_RATE as f32 * 0.010;

pub struct Slot {
    /// Telemetry slot (stable for the life of this effect).
    pub tel: usize,
    pub effect: Box<dyn Effect>,
    enabled: bool,
    removing: bool,
    /// Current wet amount 0..1.
    mix: f32,
    rms: f32,
    peak: f32,
    meters: [f32; MAX_METERS],
}

impl Slot {
    pub fn new(tel: usize, effect: Box<dyn Effect>, enabled: bool) -> Box<Slot> {
        Box::new(Slot {
            tel,
            effect,
            enabled,
            removing: false,
            mix: 0.0,
            rms: 0.0,
            peak: 0.0,
            meters: [0.0; MAX_METERS],
        })
    }

    fn target(&self) -> f32 {
        if self.enabled && !self.removing {
            1.0
        } else {
            0.0
        }
    }
}

/// Edits sent from the main thread.
pub enum Edit {
    Insert {
        index: usize,
        slot: Box<Slot>,
    },
    Remove {
        tel: usize,
    },
    Move {
        tel: usize,
        to: usize,
    },
    Enable {
        tel: usize,
        on: bool,
    },
    Set {
        tel: usize,
        param: usize,
        value: f32,
    },
}

pub struct Chain {
    /// Boxed so slots move between threads without the audio thread ever freeing memory.
    #[allow(clippy::vec_box)]
    slots: Vec<Box<Slot>>,
    a: Vec<f32>,
    b: Vec<f32>,
    rms_coef: f32,
    peak_fall: f32,
}

fn db(x: f32) -> f32 {
    if x <= 1e-9 {
        f32::NEG_INFINITY
    } else {
        20.0 * x.log10()
    }
}

impl Default for Chain {
    fn default() -> Self {
        Self::new()
    }
}

impl Chain {
    pub fn new() -> Self {
        Self {
            slots: Vec::with_capacity(MAX_EFFECTS),
            a: vec![0.0; MAX_BLOCK],
            b: vec![0.0; MAX_BLOCK],
            // ~50 ms RMS window, peak falls 20 dB/s
            rms_coef: (-1.0 / (0.050 * SAMPLE_RATE as f32)).exp(),
            peak_fall: 10f32.powf(-20.0 / 20.0 / SAMPLE_RATE as f32),
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Applies an edit. Removed slots are returned once they faded out, through
    /// [`Chain::process`]'s `retire`.
    pub fn apply(&mut self, e: Edit, retire: &mut dyn FnMut(Box<Slot>)) {
        match e {
            Edit::Insert { index, slot } => {
                if self.slots.len() < self.slots.capacity() {
                    let i = index.min(self.slots.len());
                    self.slots.insert(i, slot);
                } else {
                    retire(slot);
                }
            }
            Edit::Remove { tel } => {
                if let Some(s) = self.slots.iter_mut().find(|s| s.tel == tel) {
                    s.removing = true;
                }
            }
            Edit::Move { tel, to } => {
                if let Some(i) = self.slots.iter().position(|s| s.tel == tel) {
                    let s = self.slots.remove(i);
                    let to = to.min(self.slots.len());
                    self.slots.insert(to, s);
                }
            }
            Edit::Enable { tel, on } => {
                if let Some(s) = self.slots.iter_mut().find(|s| s.tel == tel) {
                    s.enabled = on;
                }
            }
            Edit::Set { tel, param, value } => {
                if let Some(s) = self.slots.iter_mut().find(|s| s.tel == tel) {
                    s.effect.set_param(param, value);
                }
            }
        }
    }

    /// Runs the chain over `io` in place, writing telemetry to `region`. Slots that finished
    /// fading out are stopped and handed to `retire`.
    pub fn process(&mut self, io: &mut [f32], region: &Region, retire: &mut dyn FnMut(Box<Slot>)) {
        let n = io.len().min(MAX_BLOCK);
        let step = 1.0 / FADE_SAMPLES;
        for s in self.slots.iter_mut() {
            // input level of this effect
            let mut pk = 0.0f32;
            let mut rms = s.rms;
            for &x in &io[..n] {
                pk = pk.max(x.abs());
                rms = self.rms_coef * rms + (1.0 - self.rms_coef) * x * x;
            }
            s.rms = rms;
            s.peak = (s.peak * self.peak_fall.powi(n as i32)).max(pk);
            region.set_telemetry(s.tel, 0, db(rms.sqrt()));
            region.set_telemetry(s.tel, 1, db(s.peak));

            let target = s.target();
            if s.mix == 0.0 && target == 0.0 {
                continue;
            }
            region.set_current(Some(s.tel));
            let nm = s.effect.info().meters.len().min(MAX_METERS);
            self.a[..n].copy_from_slice(&io[..n]);
            s.effect
                .process(&self.a[..n], &mut self.b[..n], &mut s.meters[..nm]);
            for (k, m) in s.meters[..nm].iter().enumerate() {
                region.set_telemetry(s.tel, 2 + k, *m);
            }
            if s.mix == 1.0 && target == 1.0 {
                io[..n].copy_from_slice(&self.b[..n]);
            } else {
                let mut g = s.mix;
                for (o, w) in io[..n].iter_mut().zip(&self.b[..n]) {
                    g = if target > g {
                        (g + step).min(1.0)
                    } else {
                        (g - step).max(0.0)
                    };
                    *o = *o * (1.0 - g) + *w * g;
                }
                s.mix = g;
            }
        }
        region.set_current(None);
        while let Some(i) = self.slots.iter().position(|s| s.removing && s.mix == 0.0) {
            let mut s = self.slots.remove(i);
            s.effect.stop();
            retire(s);
        }
    }

    /// Stops every effect and hands them back (shutdown).
    pub fn drain(&mut self, retire: &mut dyn FnMut(Box<Slot>)) {
        for mut s in self.slots.drain(..) {
            s.effect.stop();
            retire(s);
        }
    }

    /// Sum of the latencies of the effects that are on.
    pub fn latency(&self) -> u32 {
        self.slots
            .iter()
            .filter(|s| s.enabled && !s.removing)
            .map(|s| s.effect.latency())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mico_ipc::{PluginFormat, PluginInfo};

    struct Gain {
        info: PluginInfo,
        g: f32,
    }

    impl Effect for Gain {
        fn info(&self) -> &PluginInfo {
            &self.info
        }
        fn values(&self) -> Vec<f32> {
            vec![self.g]
        }
        fn latency(&self) -> u32 {
            0
        }
        fn set_param(&mut self, _i: usize, v: f32) {
            self.g = v;
        }
        fn process(&mut self, i: &[f32], o: &mut [f32], _m: &mut [f32]) {
            for (o, i) in o.iter_mut().zip(i) {
                *o = i * self.g;
            }
        }
    }

    fn gain(g: f32) -> Box<dyn Effect> {
        Box::new(Gain {
            info: PluginInfo {
                reference: "test:gain".into(),
                format: PluginFormat::Clap,
                name: "gain".into(),
                vendor: String::new(),
                path: String::new(),
                audio_inputs: 1,
                audio_outputs: 1,
                params: vec![],
                meters: vec![],
                unsupported: None,
            },
            g,
        })
    }

    fn run(c: &mut Chain, r: &Region, blocks: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for _ in 0..blocks {
            let mut io = vec![1.0f32; 256];
            c.process(&mut io, r, &mut |_| {});
            out.extend(io);
        }
        out
    }

    #[test]
    fn inserted_effect_fades_in_without_steps() {
        let r = Region::create(48_000).unwrap();
        let mut c = Chain::new();
        c.apply(
            Edit::Insert {
                index: 0,
                slot: Slot::new(0, gain(0.0), true),
            },
            &mut |_| {},
        );
        let out = run(&mut c, &r, 8);
        assert!((out[0] - 1.0).abs() < 0.01);
        assert_eq!(*out.last().unwrap(), 0.0);
        let max_step = out
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(max_step < 0.01, "step {max_step}");
    }

    #[test]
    fn removal_fades_out_and_retires() {
        let r = Region::create(48_000).unwrap();
        let mut c = Chain::new();
        let mut s = Slot::new(3, gain(0.5), true);
        s.mix = 1.0;
        c.apply(Edit::Insert { index: 0, slot: s }, &mut |_| {});
        c.apply(Edit::Remove { tel: 3 }, &mut |_| {});
        let mut retired = vec![];
        for _ in 0..4 {
            let mut io = vec![1.0f32; 256];
            c.process(&mut io, &r, &mut |s| retired.push(s.tel));
        }
        assert_eq!(retired, vec![3]);
        assert!(c.is_empty());
    }

    #[test]
    fn effects_run_in_order_and_report_input_level() {
        let r = Region::create(48_000).unwrap();
        let mut c = Chain::new();
        for (tel, g) in [(0, 0.5), (1, 0.5)] {
            let mut s = Slot::new(tel, gain(g), true);
            s.mix = 1.0;
            c.apply(Edit::Insert { index: 9, slot: s }, &mut |_| {});
        }
        let out = run(&mut c, &r, 40);
        assert!((out.last().unwrap() - 0.25).abs() < 1e-6);
        // second effect sees half the level of the first: about -6 dB
        let d = r.telemetry(0, 0) - r.telemetry(1, 0);
        assert!((d - 6.02).abs() < 0.1, "{d}");
    }
}
