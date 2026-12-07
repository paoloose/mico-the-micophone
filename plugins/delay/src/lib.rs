//! Stereo delay with independent channel buffers and shared controls.

use mico_clap::{Info, Param, Plugin, export_clap};

const MIN_MS: f64 = 10.0;
const MAX_MS: f64 = 5000.0;
const DEFAULT_MS: f64 = 250.0;
const DEFAULT_FEEDBACK: f64 = 0.0;
const DEFAULT_MIX: f64 = 100.0;

pub struct Delay {
    buffer: Vec<[f32; 2]>,
    cursor: usize,
    started: bool,
    samples_per_ms: f32,
    time: f32,
    target_time: f32,
    slew: f32,
    feedback: f32,
    mix: f32,
}

impl Plugin for Delay {
    const INFO: Info = Info {
        id: c"site.paoloose.apps.mico.delay",
        name: c"Mico Delay",
        vendor: c"Mico the Micophone",
        url: c"https://github.com/paoloose/mico-the-micophone",
        version: c"0.1.0",
        description: c"Delays stereo audio, with optional feedback and dry signal",
    };
    const CHANNELS: u32 = 2;
    const PARAMS: &'static [Param] = &[
        Param {
            id: 0,
            name: "Time",
            min: MIN_MS,
            max: MAX_MS,
            default: DEFAULT_MS,
            stepped: false,
            unit: "ms",
        },
        Param {
            id: 1,
            name: "Feedback",
            min: 0.0,
            max: 90.0,
            default: DEFAULT_FEEDBACK,
            stepped: false,
            unit: "%",
        },
        Param {
            id: 2,
            name: "Mix",
            min: 0.0,
            max: 100.0,
            default: DEFAULT_MIX,
            stepped: false,
            unit: "%",
        },
    ];

    fn new(sample_rate: f32, _max_frames: u32) -> Self {
        let samples_per_ms = sample_rate / 1000.0;
        let time = DEFAULT_MS as f32 * samples_per_ms;
        Self {
            buffer: vec![[0.0; 2]; (MAX_MS as f32 * samples_per_ms).ceil() as usize + 2],
            cursor: 0,
            started: false,
            samples_per_ms,
            time,
            target_time: time,
            slew: 1.0 - (-1.0 / (0.020 * sample_rate)).exp(),
            feedback: DEFAULT_FEEDBACK as f32 / 100.0,
            mix: DEFAULT_MIX as f32 / 100.0,
        }
    }

    fn set_param(&mut self, id: u32, value: f64) {
        let Some(param) = Self::PARAMS.get(id as usize) else {
            return;
        };
        if !value.is_finite() {
            return;
        }
        let value = value.clamp(param.min, param.max) as f32;
        match id {
            0 => self.target_time = (value * self.samples_per_ms).max(1.0),
            1 => self.feedback = value / 100.0,
            2 => self.mix = value / 100.0,
            _ => {}
        }
    }

    fn process(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        let ([left, right], [left_out, right_out]) = (inputs, outputs) else {
            return;
        };
        if !self.started {
            self.time = self.target_time;
            self.started = true;
        }
        let capacity = self.buffer.len();
        for ((&left, &right), (left_out, right_out)) in left
            .iter()
            .zip(right.iter())
            .zip(left_out.iter_mut().zip(right_out.iter_mut()))
        {
            self.time += self.slew * (self.target_time - self.time);
            let delay = self.time as usize;
            let fraction = self.time.fract();
            let recent = (self.cursor + capacity - delay) % capacity;
            let older = (recent + capacity - 1) % capacity;
            for (channel, (input, output)) in [(left, left_out), (right, right_out)]
                .into_iter()
                .enumerate()
            {
                let a = self.buffer[recent][channel];
                let b = self.buffer[older][channel];
                let wet = a + (b - a) * fraction;
                let next = input + wet * self.feedback;
                self.buffer[self.cursor][channel] = if next.abs() < 1e-20 { 0.0 } else { next };
                *output = input * (1.0 - self.mix) + wet * self.mix;
            }
            self.cursor = (self.cursor + 1) % capacity;
        }
    }

    fn reset(&mut self) {
        self.buffer.fill([0.0; 2]);
        self.cursor = 0;
        self.started = false;
    }
}

export_clap!(Delay);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_output_only_the_delayed_signal() {
        let mut plugin = Delay::new(1000.0, 512);
        let mut impulse = [0.0; 501];
        impulse[0] = 1.0;
        let mut left = [0.0; 501];
        let mut right = [0.0; 501];
        plugin.process(&[&impulse, &impulse], &mut [&mut left, &mut right]);
        assert!(left[..250].iter().all(|&sample| sample == 0.0));
        assert_eq!(left[250], 1.0);
        assert!(left[251..].iter().all(|&sample| sample == 0.0));
        assert_eq!(left, right);
    }

    #[test]
    fn echoes_at_the_selected_time_with_feedback_and_keeps_channels_separate() {
        for (time_ms, delay_frames) in [(50.0, 2400), (2345.125, 112_566), (5000.0, 240_000)] {
            let mut plugin = Delay::new(48_000.0, 4096);
            plugin.set_param(0, time_ms);
            plugin.set_param(1, 50.0);
            plugin.set_param(2, 100.0);
            plugin.reset();

            let mut impulse = vec![0.0; 2 * delay_frames + 1];
            impulse[0] = 1.0;
            let zeros = vec![0.0; impulse.len()];
            let mut left = zeros.clone();
            let mut right = zeros.clone();
            for (offset, input) in impulse.chunks(4096).enumerate() {
                let start = offset * 4096;
                let block = start..start + input.len();
                plugin.process(
                    &[input, &zeros[block.clone()]],
                    &mut [&mut left[block.clone()], &mut right[block]],
                );
            }

            assert!(right.iter().all(|&x| x == 0.0));
            assert!(left[..delay_frames].iter().all(|&x| x == 0.0));
            assert_eq!(left[delay_frames], 1.0);
            assert_eq!(left[2 * delay_frames], 0.5);
        }
    }
}
