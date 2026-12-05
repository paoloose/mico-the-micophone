//! **Input Sensitivity**: lets your voice through and silences everything quieter than a
//! threshold, like Discord's "Input Sensitivity" setting.
//!
//! - *Threshold* (dB): sound louder than this opens the gate.
//! - *Automatic*: follows the background-noise level and keeps the threshold 10 dB above it.
//!
//! The gate opens within about a millisecond, stays open for 200 ms after you stop talking (so
//! word endings and short pauses are not cut), then fades out over 80 ms. Gain changes are
//! ramped, so it never clicks.
//!
//! Built as a CLAP plugin: it runs in Mico and in any other CLAP host.

use mico_clap::{Info, Param, Plugin, export_clap};

pub const PARAM_THRESHOLD: u32 = 0;
pub const PARAM_AUTO: u32 = 1;

/// The gate, independent of any plugin API (unit-tested directly).
#[derive(Debug, Clone)]
pub struct Gate {
    threshold_db: f32,
    auto: bool,
    /// Short-term mean square of the input.
    env: f32,
    env_coef: f32,
    /// Estimated background-noise level (dB) for automatic mode.
    floor_db: f32,
    floor_fall: f32,
    floor_rise: f32,
    gain: f32,
    attack_step: f32,
    release_step: f32,
    hold: u32,
    hold_left: u32,
    open: bool,
}

const HYSTERESIS_DB: f32 = 3.0;
const AUTO_MARGIN_DB: f32 = 10.0;

fn db(power: f32) -> f32 {
    if power <= 1e-12 {
        -120.0
    } else {
        10.0 * power.log10()
    }
}

impl Gate {
    pub fn new(rate: f32) -> Self {
        let per = |secs: f32| (-1.0 / (secs * rate)).exp();
        Self {
            threshold_db: -50.0,
            auto: false,
            env: 0.0,
            env_coef: per(0.005),
            floor_db: -60.0,
            // the floor drops quickly to quieter levels and creeps up 3 dB/s
            floor_fall: 1.0 - per(0.050),
            floor_rise: 3.0 / rate,
            gain: 0.0,
            attack_step: 1.0 / (0.001 * rate),
            release_step: 1.0 / (0.080 * rate),
            hold: (0.200 * rate) as u32,
            hold_left: 0,
            open: false,
        }
    }

    pub fn set_threshold(&mut self, db: f32) {
        self.threshold_db = db.clamp(-80.0, 0.0);
    }

    pub fn set_auto(&mut self, on: bool) {
        self.auto = on;
    }

    /// The threshold in use (the automatic one when Automatic is on).
    pub fn effective_threshold(&self) -> f32 {
        if self.auto {
            (self.floor_db + AUTO_MARGIN_DB).clamp(-70.0, -20.0)
        } else {
            self.threshold_db
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn reset(&mut self) {
        self.env = 0.0;
        self.gain = 0.0;
        self.hold_left = 0;
        self.open = false;
    }

    pub fn process(&mut self, input: &[f32], output: &mut [f32]) {
        for (o, &x) in output.iter_mut().zip(input) {
            self.env = self.env_coef * self.env + (1.0 - self.env_coef) * x * x;
            let level = db(self.env);
            if self.auto {
                if level < self.floor_db {
                    self.floor_db += (level - self.floor_db) * self.floor_fall;
                } else {
                    self.floor_db += self.floor_rise;
                }
            }
            let thr = self.effective_threshold();
            if level > thr {
                self.open = true;
                self.hold_left = self.hold;
            } else if self.open && level < thr - HYSTERESIS_DB {
                if self.hold_left > 0 {
                    self.hold_left -= 1;
                } else {
                    self.open = false;
                }
            } else if self.open {
                self.hold_left = self.hold;
            }
            self.gain = if self.open {
                (self.gain + self.attack_step).min(1.0)
            } else {
                (self.gain - self.release_step).max(0.0)
            };
            *o = x * self.gain;
        }
    }
}

pub struct InputSensitivity {
    gate: Gate,
}

impl Plugin for InputSensitivity {
    const INFO: Info = Info {
        id: c"site.paoloose.apps.mico.input-sensitivity",
        name: c"Input Sensitivity",
        vendor: c"Mico the Micophone",
        url: c"https://github.com/paoloose/mico-the-micophone",
        version: c"0.1.0",
        description:
            c"Silences everything quieter than a threshold, like Discord's input sensitivity",
    };
    const PARAMS: &'static [Param] = &[
        Param {
            id: PARAM_THRESHOLD,
            name: "Threshold",
            min: -80.0,
            max: 0.0,
            default: -50.0,
            stepped: false,
            unit: "dB",
        },
        Param {
            id: PARAM_AUTO,
            name: "Automatic",
            min: 0.0,
            max: 1.0,
            default: 0.0,
            stepped: true,
            unit: "",
        },
    ];

    fn new(sample_rate: f32, _max_frames: u32) -> Self {
        Self {
            gate: Gate::new(sample_rate),
        }
    }

    fn set_param(&mut self, id: u32, value: f64) {
        match id {
            PARAM_THRESHOLD => self.gate.set_threshold(value as f32),
            PARAM_AUTO => self.gate.set_auto(value >= 0.5),
            _ => {}
        }
    }

    fn process(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        if let (Some(i), Some(o)) = (inputs.first(), outputs.first_mut()) {
            self.gate.process(i, o);
        }
    }

    fn reset(&mut self) {
        self.gate.reset();
    }
}

export_clap!(InputSensitivity);

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn tone(db: f32, secs: f32) -> Vec<f32> {
        let a = 10f32.powf(db / 20.0) * std::f32::consts::SQRT_2;
        (0..(secs * SR) as usize)
            .map(|i| a * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / SR).sin())
            .collect()
    }

    fn rms_db(x: &[f32]) -> f32 {
        let p = x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32;
        db(p)
    }

    fn run(g: &mut Gate, x: &[f32]) -> Vec<f32> {
        let mut out = vec![0.0; x.len()];
        // odd block sizes, like a real host
        for (i, o) in x.chunks(333).zip(out.chunks_mut(333)) {
            g.process(i, o);
        }
        out
    }

    #[test]
    fn below_threshold_is_silent_above_passes() {
        let mut g = Gate::new(SR);
        g.set_threshold(-45.0);
        let quiet = run(&mut g, &tone(-60.0, 0.5));
        assert!(
            quiet.iter().all(|&v| v == 0.0),
            "noise must be fully silenced"
        );
        let loud = tone(-20.0, 0.5);
        let out = run(&mut g, &loud);
        // after the 1 ms attack the voice passes untouched
        let skip = (0.01 * SR) as usize;
        assert_eq!(&out[skip..], &loud[skip..]);
        assert!(g.is_open());
    }

    #[test]
    fn holds_then_releases_smoothly() {
        let mut g = Gate::new(SR);
        g.set_threshold(-40.0);
        run(&mut g, &tone(-20.0, 0.3));
        let tail = tone(-60.0, 0.6);
        let out = run(&mut g, &tail);
        let ms = |t: f32| (t * SR / 1000.0) as usize;
        // still open during the hold (detector needs a few ms to fall first)
        assert!(rms_db(&out[ms(20.0)..ms(150.0)]) > -61.0);
        // closed some time after hold + release
        assert!(out[ms(400.0)..].iter().all(|&v| v == 0.0));
        // and the way down has no jumps bigger than the signal itself allows
        let max_gain_step = out
            .windows(2)
            .zip(tail.windows(2))
            .map(|(o, i)| ((o[1] - o[0]) - (i[1] - i[0])).abs())
            .fold(0.0f32, f32::max);
        assert!(max_gain_step < 0.01, "{max_gain_step}");
    }

    #[test]
    fn opening_does_not_click() {
        let mut g = Gate::new(SR);
        g.set_threshold(-40.0);
        let mut x = vec![0.0f32; 4800];
        x.extend(vec![0.5f32; 4800]); // a hard step: the gain must still ramp
        let out = run(&mut g, &x);
        let max_step = out
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(max_step < 0.5 * (1.0 / 48.0) * 1.01 + 1e-6, "{max_step}");
    }

    #[test]
    fn automatic_mode_sits_above_the_noise_floor() {
        let mut g = Gate::new(SR);
        g.set_auto(true);
        // background noise around -55 dB (a tone stands in for steady noise)
        run(&mut g, &tone(-55.0, 3.0));
        let thr = g.effective_threshold();
        assert!((-50.0..=-40.0).contains(&thr), "auto threshold {thr}");
        assert!(!g.is_open(), "noise alone keeps the gate closed");
        let out = run(&mut g, &tone(-20.0, 0.2));
        assert!(rms_db(&out[(0.02 * SR) as usize..]) > -21.0, "voice passes");
    }
}
