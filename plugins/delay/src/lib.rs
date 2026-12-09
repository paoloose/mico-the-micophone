//! A stereo buffer that plays each input frame once, after the configured delay.
//!
//! The buffer is sized for the longest delay but allocated zeroed, so the system only
//! commits memory for the part a shorter delay actually uses.

use mico_clap::{Info, Param, Plugin, export_clap};

const MIN_MS: f64 = 10.0;
/// Ten minutes. Mico's window slides up to five seconds; longer delays are typed.
const MAX_MS: f64 = 600_000.0;
const DEFAULT_MS: f64 = 250.0;

pub struct Delay {
    buffer: Vec<[f32; 2]>,
    samples_per_ms: f64,
    frames: usize,
    cursor: usize,
    buffered: usize,
}

impl Plugin for Delay {
    const INFO: Info = Info {
        id: c"site.paoloose.apps.mico.delay",
        name: c"Mico Delay",
        vendor: c"Mico the Micophone",
        url: c"https://github.com/paoloose/mico-the-micophone",
        version: c"0.1.0",
        description: c"Buffers stereo audio for the configured time",
    };
    const CHANNELS: u32 = 2;
    const PARAMS: &'static [Param] = &[Param {
        id: 0,
        name: "Time",
        min: MIN_MS,
        max: MAX_MS,
        default: DEFAULT_MS,
        stepped: false,
        unit: "ms",
    }];

    fn new(sample_rate: f32, _max_frames: u32) -> Self {
        let samples_per_ms = f64::from(sample_rate) / 1000.0;
        Self {
            // zeroed: untouched pages stay uncommitted
            buffer: vec![[0.0; 2]; (MAX_MS * samples_per_ms).ceil().max(1.0) as usize],
            samples_per_ms,
            frames: (DEFAULT_MS * samples_per_ms).round().max(1.0) as usize,
            cursor: 0,
            buffered: 0,
        }
    }

    fn set_param(&mut self, id: u32, value: f64) {
        if id == 0 && value.is_finite() {
            let frames = (value.clamp(MIN_MS, MAX_MS) * self.samples_per_ms)
                .round()
                .max(1.0) as usize;
            if self.frames != frames {
                self.frames = frames;
                self.reset();
            }
        }
    }

    fn process(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        let ([left, right], [left_out, right_out]) = (inputs, outputs) else {
            return;
        };
        for ((&left, &right), (left_out, right_out)) in left
            .iter()
            .zip(right.iter())
            .zip(left_out.iter_mut().zip(right_out.iter_mut()))
        {
            let slot = &mut self.buffer[self.cursor];
            if self.buffered == self.frames {
                [*left_out, *right_out] = *slot;
            } else {
                [*left_out, *right_out] = [0.0; 2];
                self.buffered += 1;
            }
            *slot = [left, right];
            self.cursor += 1;
            if self.cursor == self.frames {
                self.cursor = 0;
            }
        }
    }

    /// What is still in the buffer plays out after the input falls silent.
    fn tail(&self) -> u32 {
        u32::try_from(self.frames).unwrap_or(u32::MAX)
    }

    fn reset(&mut self) {
        self.cursor = 0;
        self.buffered = 0;
    }
}

export_clap!(Delay);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_one_copy_at_the_selected_delay_without_leaking_old_audio() {
        let mut plugin = Delay::new(48_000.0, 4096);
        for (time_ms, delay_frames) in [
            (250.0, 12_000),
            (2345.125, 112_566),
            (5000.0, 240_000),
            (100_000.0, 4_800_000),
        ] {
            plugin.set_param(0, time_ms);
            // Old projects may still have the old feedback and mix parameter keys.
            plugin.set_param(1, 50.0);
            plugin.set_param(2, 25.0);
            let mut impulse = vec![0.0; 2 * delay_frames + 1];
            impulse[0] = 1.0;
            impulse[2 * delay_frames] = 0.25;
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
            assert!(right.iter().all(|&sample| sample == 0.0));
            assert!(left[..delay_frames].iter().all(|&sample| sample == 0.0));
            assert_eq!(left[delay_frames], 1.0);
            assert!(left[delay_frames + 1..].iter().all(|&sample| sample == 0.0));
            assert_eq!(plugin.tail() as usize, delay_frames);
        }
    }
}
