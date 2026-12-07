//! Channel vocoder. Speech sets a gain envelope in each band of the stereo carrier.

use crate::ENGINE_RATE;

const BANDS: usize = 18;

#[derive(Default)]
struct State {
    z1: f32,
    z2: f32,
}

impl State {
    fn bandpass(&mut self, input: f32, b: f32, a1: f32, a2: f32) -> f32 {
        let driven = b * input;
        let output = driven + self.z1;
        self.z1 = flush(self.z2 - a1 * output);
        self.z2 = flush(-driven - a2 * output);
        output
    }
}

fn flush(value: f32) -> f32 {
    if value.abs() < 1.0e-20 { 0.0 } else { value }
}

struct Band {
    b: f32,
    a1: f32,
    a2: f32,
    voice: State,
    carrier: [State; 2],
    envelope: f32,
}

impl Band {
    fn new(frequency: f32) -> Self {
        let omega = std::f32::consts::TAU * frequency / ENGINE_RATE as f32;
        let alpha = omega.sin() / (2.0 * 3.7);
        Self {
            b: alpha / (1.0 + alpha),
            a1: -2.0 * omega.cos() / (1.0 + alpha),
            a2: (1.0 - alpha) / (1.0 + alpha),
            voice: State::default(),
            carrier: std::array::from_fn(|_| State::default()),
            envelope: 0.0,
        }
    }
}

pub(crate) struct Vocoder {
    bands: [Band; BANDS],
    attack: f32,
    release: f32,
}

impl Vocoder {
    pub(crate) fn new() -> Self {
        let coefficient = |seconds: f32| 1.0 - (-1.0 / (ENGINE_RATE as f32 * seconds)).exp();
        Self {
            bands: std::array::from_fn(|index| {
                Band::new(140.0 * (7200.0_f32 / 140.0).powf(index as f32 / (BANDS - 1) as f32))
            }),
            attack: coefficient(0.004),
            release: coefficient(0.038),
        }
    }

    pub(crate) fn sample(&mut self, voice: f32, carrier: [f32; 2]) -> [f32; 2] {
        let mut output = [0.0; 2];
        for band in &mut self.bands {
            let level = band.voice.bandpass(voice, band.b, band.a1, band.a2).abs();
            let coefficient = if level > band.envelope {
                self.attack
            } else {
                self.release
            };
            band.envelope = flush(band.envelope + coefficient * (level - band.envelope));
            for ((result, filter), sample) in output.iter_mut().zip(&mut band.carrier).zip(carrier)
            {
                *result += filter.bandpass(sample, band.b, band.a1, band.a2) * band.envelope;
            }
        }
        output.map(|sample| sample * 6.0)
    }
}
