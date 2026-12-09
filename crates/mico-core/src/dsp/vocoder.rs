//! Channel vocoder. Speech sets a gain envelope in each band of the stereo carrier.

use mico_graph::VocoderSettings;

use crate::ENGINE_RATE;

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
    carrier_gain: f32,
}

impl Band {
    fn new(frequency: f32, q: f32) -> Self {
        let omega = std::f32::consts::TAU * frequency / ENGINE_RATE as f32;
        let alpha = omega.sin() / (2.0 * q);
        Self {
            b: alpha / (1.0 + alpha),
            a1: -2.0 * omega.cos() / (1.0 + alpha),
            a2: (1.0 - alpha) / (1.0 + alpha),
            voice: State::default(),
            carrier: std::array::from_fn(|_| State::default()),
            envelope: 0.0,
            // Compensate some of the downward spectral tilt of a saw-like carrier.
            // This gives the voice's consonants more carrier energy to work with.
            carrier_gain: (frequency / 180.0).sqrt().clamp(1.0, 5.6),
        }
    }
}

pub(crate) struct Vocoder {
    bands: Vec<Band>,
    attack: f32,
    release: f32,
}

impl Vocoder {
    pub(crate) fn new(settings: VocoderSettings) -> Self {
        let coefficient = |seconds: f32| 1.0 - (-1.0 / (ENGINE_RATE as f32 * seconds)).exp();
        let low = f32::from(settings.low_hz);
        let high = f32::from(settings.high_hz);
        let spacing = (high / low).powf(1.0 / f32::from(settings.bands - 1));
        // Match the filters to the band spacing so changing the count doesn't leave gaps.
        let q = (1.0 / (spacing.sqrt() - spacing.sqrt().recip())).clamp(0.5, 16.0);
        Self {
            bands: (0..settings.bands)
                .map(|index| Band::new(low * spacing.powi(i32::from(index)), q))
                .collect(),
            attack: coefficient(0.004),
            release: coefficient(0.028),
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
            let gain = band.envelope * band.carrier_gain;
            for ((result, filter), sample) in output.iter_mut().zip(&mut band.carrier).zip(carrier)
            {
                *result += filter.bandpass(sample, band.b, band.a1, band.a2) * gain;
            }
        }
        output.map(|sample| sample * 6.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_the_frequency_bounds_changes_which_carrier_components_get_through() {
        let power = |settings| {
            let mut vocoder = Vocoder::new(settings);
            assert_eq!(vocoder.bands.len(), usize::from(settings.bands));
            (0..ENGINE_RATE / 4)
                .map(|frame| {
                    let time = frame as f32 / ENGINE_RATE as f32;
                    let tone = (std::f32::consts::TAU * 4000.0 * time).sin();
                    vocoder.sample(tone * 0.1, [tone * 0.1; 2])[0].powi(2)
                })
                .sum::<f32>()
        };
        let low = VocoderSettings {
            bands: 8,
            low_hz: 100,
            high_hz: 1000,
        };
        let high = VocoderSettings {
            bands: 24,
            low_hz: 1000,
            high_hz: 8000,
        };
        assert!(power(high) > 100.0 * power(low));
    }
}
