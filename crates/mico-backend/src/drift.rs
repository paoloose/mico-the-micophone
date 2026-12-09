//! Drift correction between two audio clocks.
//!
//! When the engine runs on one clock (Mico Mic's) and a device on another (a microphone,
//! headphones), the two never agree exactly: a few hundred parts per million apart, the feed
//! between them slowly fills or drains until it drops audio or runs dry. Linux avoids this
//! (PipeWire runs every stream on one graph clock) and macOS has the aggregate device do it;
//! the Windows backend corrects it here.
//!
//! [`Resampler`] changes the rate by a ratio close to 1 (cubic Hermite interpolation: at
//! these ratios it is transparent), and [`Drift`] sets that ratio from how full the feed is, so
//! the fill stays near its target. Both are real-time safe: no allocation after `new`.

/// The most the rate is ever bent: 0.5 % (devices drift by far less; this bounds a bad
/// reading).
pub const MAX_DEVIATION: f64 = 0.005;
/// Channels a resampler can carry.
pub const MAX_CHANNELS: usize = 8;

/// A streaming resampler for ratios near 1, interleaved samples, any number of channels up to
/// [`MAX_CHANNELS`]. Its delay is two input frames.
#[derive(Debug, Clone)]
pub struct Resampler {
    channels: usize,
    /// The last four input frames, oldest first: x[-1], x[0], x[1], x[2].
    window: [[f32; MAX_CHANNELS]; 4],
    /// Where the next output frame lies between x[0] and x[1], in input frames.
    phase: f64,
}

#[inline]
fn hermite(xm1: f32, x0: f32, x1: f32, x2: f32, t: f32) -> f32 {
    let c1 = 0.5 * (x1 - xm1);
    let c2 = xm1 - 2.5 * x0 + 2.0 * x1 - 0.5 * x2;
    let c3 = 0.5 * (x2 - xm1) + 1.5 * (x0 - x1);
    ((c3 * t + c2) * t + c1) * t + x0
}

impl Resampler {
    pub fn new(channels: usize) -> Self {
        assert!(
            (1..=MAX_CHANNELS).contains(&channels),
            "{channels} channels"
        );
        Self {
            channels,
            window: [[0.0; MAX_CHANNELS]; 4],
            phase: 0.0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Resamples `input` (interleaved) by `ratio` (output frames per input frame), handing
    /// each output frame to `emit`.
    pub fn process(&mut self, input: &[f32], ratio: f64, mut emit: impl FnMut(&[f32])) {
        let step = 1.0 / ratio.clamp(1.0 - MAX_DEVIATION, 1.0 + MAX_DEVIATION);
        let c = self.channels;
        let mut frame = [0.0f32; MAX_CHANNELS];
        for input_frame in input.chunks_exact(c) {
            self.window.rotate_left(1);
            self.window[3][..c].copy_from_slice(input_frame);
            // outputs between x[0] and x[1]
            while self.phase < 1.0 {
                let t = self.phase as f32;
                for (ch, out) in frame[..c].iter_mut().enumerate() {
                    let w = &self.window;
                    *out = hermite(w[0][ch], w[1][ch], w[2][ch], w[3][ch], t);
                }
                emit(&frame[..c]);
                self.phase += step;
            }
            self.phase -= 1.0;
        }
    }
}

/// Sets the ratio that keeps a feed near its target fill.
///
/// The fill read at each callback jumps by whole blocks (the other side takes or adds a block
/// at a time), so it is smoothed first; a proportional-integral loop then bends the rate. A
/// fill above target means this side runs ahead (it produces too much, or consumes too
/// little): the ratio goes below 1.
#[derive(Debug, Clone)]
pub struct Drift {
    target: f64,
    smoothed: Option<f64>,
    integral: f64,
    ratio: f64,
}

/// How quickly the smoothed fill follows the readings (per second of audio).
const SMOOTHING_HZ: f64 = 0.5;
/// Ratio change per frame of fill error, and per frame-second of accumulated error.
const KP: f64 = 2e-6;
const KI: f64 = 2e-7;

impl Drift {
    /// A controller holding the fill near `target_frames`.
    pub fn new(target_frames: usize) -> Self {
        Self {
            target: target_frames as f64,
            smoothed: None,
            integral: 0.0,
            ratio: 1.0,
        }
    }

    /// The ratio to use now, given the feed's fill (frames) and the frames this side handled
    /// since the last call (its own clock: how much time passed).
    pub fn update(&mut self, fill_frames: usize, elapsed_frames: usize, rate: u32) -> f64 {
        let dt = elapsed_frames as f64 / rate as f64;
        let fill = fill_frames as f64;
        let smoothed = match self.smoothed {
            None => fill,
            Some(s) => {
                let a = 1.0 - (-dt * std::f64::consts::TAU * SMOOTHING_HZ).exp();
                s + a * (fill - s)
            }
        };
        self.smoothed = Some(smoothed);
        let error = smoothed - self.target;
        // the integral alone may hold at most the whole deviation
        self.integral = (self.integral + error * dt).clamp(-MAX_DEVIATION / KI, MAX_DEVIATION / KI);
        self.ratio =
            (1.0 - KP * error - KI * self.integral).clamp(1.0 - MAX_DEVIATION, 1.0 + MAX_DEVIATION);
        self.ratio
    }

    pub fn ratio(&self) -> f64 {
        self.ratio
    }

    /// Starts over (after the feed was rebuilt or primed again).
    pub fn reset(&mut self) {
        self.smoothed = None;
        self.integral = 0.0;
        self.ratio = 1.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize, start: usize, hz: f64, rate: f64) -> Vec<f32> {
        (start..start + frames)
            .map(|i| (std::f64::consts::TAU * hz * i as f64 / rate).sin() as f32)
            .collect()
    }

    #[test]
    fn a_ratio_of_one_delays_by_two_frames_and_changes_nothing_else() {
        let mut r = Resampler::new(1);
        let input = sine(1000, 0, 440.0, 48_000.0);
        let mut out = Vec::new();
        r.process(&input, 1.0, |f| out.push(f[0]));
        assert_eq!(out.len(), 1000);
        for i in 2..1000 {
            assert!((out[i] - input[i - 2]).abs() < 1e-6, "frame {i}");
        }
    }

    #[test]
    fn the_ratio_sets_how_many_frames_come_out_and_the_tone_stays_clean() {
        let mut r = Resampler::new(2);
        let rate = 48_000.0;
        let ratio = 1.0 + 300e-6;
        let mono = sine(96_000, 0, 1000.0, rate);
        let input: Vec<f32> = mono.iter().flat_map(|&v| [v, -v]).collect();
        let mut out = Vec::new();
        // in uneven blocks, as devices deliver them
        for chunk in input.chunks(2 * 441) {
            r.process(chunk, ratio, |f| out.extend_from_slice(f));
        }
        let frames = out.len() / 2;
        assert!(
            (frames as f64 - 96_000.0 * ratio).abs() <= 2.0,
            "{frames} frames"
        );
        // compare with the ideal tone at the new rate (left), and right is its negative
        let ideal = sine(frames, 0, 1000.0 / ratio, rate);
        let mut worst = 0.0f32;
        for i in 100..frames - 100 {
            worst = worst.max((out[2 * i] - ideal[i - 2]).abs());
            assert_eq!(out[2 * i], -out[2 * i + 1]);
        }
        // a 1 kHz tone interpolated at 48 kHz: errors far below audibility (-60 dB)
        assert!(worst < 1e-3, "worst error {worst}");
    }

    /// A producer on one clock, a consumer on another, a feed between them: with the
    /// controller bending the producer's rate, the fill stays near its target for minutes.
    #[test]
    fn the_fill_stays_near_its_target_when_clocks_drift() {
        for ppm in [-400.0, -50.0, 0.0, 120.0, 400.0] {
            let rate = 48_000u32;
            let block = 480usize; // the consumer takes 10 ms at a time
            let producer_block = 441usize; // the producer gives what its device does
            let target = 2 * block;
            let mut drift = Drift::new(target);
            let mut r = Resampler::new(1);
            let mut fill = target as f64;
            let mut produced_frames = 0.0f64;
            let producer_rate = rate as f64 * (1.0 + ppm * 1e-6);
            let mut consumer_clock = 0.0f64;
            let mut worst = 0.0f64;
            let seconds = 180.0;
            let mut t = 0.0;
            let input = vec![0.0f32; producer_block];
            while t < seconds {
                // the producer delivers a block every producer_block / producer_rate seconds
                t += producer_block as f64 / producer_rate;
                let ratio = drift.update(fill.max(0.0) as usize, producer_block, rate);
                let mut n = 0usize;
                r.process(&input, ratio, |_| n += 1);
                fill += n as f64;
                produced_frames += n as f64;
                // the consumer takes its blocks on its own clock
                while consumer_clock + block as f64 / rate as f64 <= t {
                    consumer_clock += block as f64 / rate as f64;
                    fill -= block as f64;
                }
                if t > 30.0 {
                    worst = worst.max((fill - target as f64).abs());
                }
            }
            assert!(produced_frames > 0.0);
            // within a block and a half of the target once settled: never dry, never full
            assert!(
                worst < 1.5 * block as f64,
                "{ppm} ppm: off by {worst} frames"
            );
        }
    }

    #[test]
    fn the_ratio_never_bends_more_than_the_limit() {
        let mut d = Drift::new(960);
        for _ in 0..10_000 {
            let r = d.update(100_000, 480, 48_000);
            assert!(r >= 1.0 - MAX_DEVIATION - 1e-12);
        }
        d.reset();
        assert_eq!(d.ratio(), 1.0);
        for _ in 0..10_000 {
            let r = d.update(0, 480, 48_000);
            assert!(r <= 1.0 + MAX_DEVIATION + 1e-12);
        }
    }
}
