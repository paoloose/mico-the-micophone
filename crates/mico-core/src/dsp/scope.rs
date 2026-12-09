//! What a Meter module shows besides levels: the latest samples of its input, kept by the audio
//! thread in a lock-free window ([`Scope`]), and the views computed from them on the control
//! thread ([`wave`], [`spectrum`], [`stereo`]).
//!
//! The audio thread only stores samples (relaxed atomics, no allocation, no waiting). A reader
//! copies the newest frames; a block written while it copies can tear the copy, which a
//! display does not notice.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use super::gain::lin_to_db;

/// Frames a [`Scope`] keeps (a power of two).
pub const SCOPE_FRAMES: usize = 4096;

/// The latest [`SCOPE_FRAMES`] stereo frames of a signal.
#[derive(Debug)]
pub struct Scope {
    left: Box<[AtomicU32]>,
    right: Box<[AtomicU32]>,
    written: AtomicUsize,
}

impl Default for Scope {
    fn default() -> Self {
        let buf = || (0..SCOPE_FRAMES).map(|_| AtomicU32::new(0)).collect();
        Self {
            left: buf(),
            right: buf(),
            written: AtomicUsize::new(0),
        }
    }
}

impl Scope {
    /// Appends a block (audio thread).
    pub fn write(&self, left: &[f32], right: &[f32]) {
        let at = self.written.load(Ordering::Relaxed);
        for (k, (l, r)) in left.iter().zip(right).enumerate() {
            let i = (at + k) & (SCOPE_FRAMES - 1);
            self.left[i].store(l.to_bits(), Ordering::Relaxed);
            self.right[i].store(r.to_bits(), Ordering::Relaxed);
        }
        self.written.store(
            at.wrapping_add(left.len().min(right.len())),
            Ordering::Release,
        );
    }

    /// Copies the newest frames into `left` and `right` (as many as they hold, up to
    /// [`SCOPE_FRAMES`]), oldest first. Returns how many were written so far, capped at that.
    pub fn latest(&self, left: &mut [f32], right: &mut [f32]) -> usize {
        let n = left.len().min(right.len()).min(SCOPE_FRAMES);
        let end = self.written.load(Ordering::Acquire);
        for k in 0..n {
            let i = end.wrapping_sub(n - k) & (SCOPE_FRAMES - 1);
            left[k] = f32::from_bits(self.left[i].load(Ordering::Relaxed));
            right[k] = f32::from_bits(self.right[i].load(Ordering::Relaxed));
        }
        end.min(n)
    }
}

/// `points` samples of the mono mix of `left` and `right` for a scope, starting at the first
/// rising zero crossing in the older half so a steady tone stands still.
pub fn wave(left: &[f32], right: &[f32], points: usize) -> Vec<f32> {
    let mono: Vec<f32> = left.iter().zip(right).map(|(l, r)| 0.5 * (l + r)).collect();
    let span = mono.len() / 2;
    let start = (1..span)
        .find(|&i| mono[i - 1] < 0.0 && mono[i] >= 0.0)
        .unwrap_or(0);
    let window = &mono[start..start + span];
    (0..points)
        .map(|p| window[p * window.len() / points.max(1)])
        .collect()
}

/// In-place iterative radix-2 FFT of `re` + i·`im` (lengths: the same power of two).
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let a = -std::f32::consts::TAU / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (s, c) = (a * k as f32).sin_cos();
                let (i, j) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[j] * c - im[j] * s, re[j] * s + im[j] * c);
                re[j] = re[i] - tr;
                im[j] = im[i] - ti;
                re[i] += tr;
                im[i] += ti;
            }
        }
        len <<= 1;
    }
}

/// Lowest and highest band edges of [`spectrum`] (Hz).
pub const SPECTRUM_HZ: (f32, f32) = (20.0, 20_000.0);

/// Level (dBFS of a sine, Hann window) in `bands` log-spaced bands from 20 Hz to 20 kHz of the
/// mono mix; the length of `left` must be a power of two. A band with no FFT bin of its own
/// reads its nearest bin.
pub fn spectrum(left: &[f32], right: &[f32], rate: f32, bands: usize) -> Vec<f32> {
    let n = left.len();
    debug_assert!(n.is_power_of_two());
    let mut re: Vec<f32> = left
        .iter()
        .zip(right)
        .enumerate()
        .map(|(i, (l, r))| {
            let w = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos();
            0.5 * (l + r) * w
        })
        .collect();
    let mut im = vec![0.0; n];
    fft(&mut re, &mut im);
    // a full-scale sine reads 0 dB: the Hann window halves the amplitude
    let scale = 4.0 / n as f32;
    let mag = |k: usize| (re[k] * re[k] + im[k] * im[k]).sqrt() * scale;
    let bin_hz = rate / n as f32;
    let (lo, hi) = SPECTRUM_HZ;
    let ratio = (hi / lo).powf(1.0 / bands as f32);
    (0..bands)
        .map(|b| {
            let f0 = lo * ratio.powi(b as i32);
            let f1 = f0 * ratio;
            let k0 = ((f0 / bin_hz).ceil() as usize).clamp(1, n / 2 - 1);
            let k1 = ((f1 / bin_hz).floor() as usize).clamp(k0, n / 2 - 1);
            let peak = (k0..=k1).map(mag).fold(0.0, f32::max);
            lin_to_db(peak)
        })
        .collect()
}

/// The stereo image of a window: `points` (side, mid) pairs for a vectorscope (a mono signal
/// is a vertical line), the correlation of left and right (1 mono, 0 unrelated, -1 out of
/// phase; 0 when silent) and each side's RMS level in dBFS.
pub struct Stereo {
    pub points: Vec<[f32; 2]>,
    pub correlation: f32,
    pub rms_db: [f32; 2],
}

pub fn stereo(left: &[f32], right: &[f32], points: usize) -> Stereo {
    let n = left.len().min(right.len());
    let (mut ll, mut rr, mut lr) = (0.0f64, 0.0f64, 0.0f64);
    for (l, r) in left.iter().zip(right) {
        ll += f64::from(l * l);
        rr += f64::from(r * r);
        lr += f64::from(l * r);
    }
    let correlation = if ll > 1e-12 && rr > 1e-12 {
        (lr / (ll * rr).sqrt()) as f32
    } else {
        0.0
    };
    let rms = |e: f64| lin_to_db((e / n.max(1) as f64).sqrt() as f32);
    let h = std::f32::consts::FRAC_1_SQRT_2;
    let points = (0..points)
        .map(|p| {
            let i = p * n / points.max(1);
            let (l, r) = (left[i], right[i]);
            [(l - r) * h, (l + r) * h]
        })
        .collect();
    Stereo {
        points,
        correlation,
        rms_db: [rms(ll), rms(rr)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin())
            .collect()
    }

    #[test]
    fn the_window_keeps_the_newest_frames_in_order() {
        let s = Scope::default();
        let block: Vec<f32> = (0..3000).map(|i| i as f32).collect();
        s.write(&block, &block);
        s.write(&block, &block);
        let (mut l, mut r) = (vec![0.0; 5], vec![0.0; 5]);
        assert_eq!(s.latest(&mut l, &mut r), 5);
        assert_eq!(l, [2995.0, 2996.0, 2997.0, 2998.0, 2999.0]);
    }

    #[test]
    fn a_sine_peaks_in_its_band_at_full_scale() {
        let x = sine(1000.0, 4096);
        let bands = spectrum(&x, &x, 48_000.0, 30);
        let (top, db) =
            bands.iter().enumerate().fold(
                (0, f32::NEG_INFINITY),
                |a, (i, &d)| if d > a.1 { (i, d) } else { a },
            );
        let (lo, hi) = SPECTRUM_HZ;
        let ratio = (hi / lo).powf(1.0 / 30.0);
        let f0 = lo * ratio.powi(top as i32);
        assert!(
            (f0..f0 * ratio).contains(&1000.0),
            "band {top} from {f0} Hz"
        );
        assert!(db.abs() < 1.5, "{db} dB");
        assert!(bands[2] < -40.0, "low bands stay low: {}", bands[2]);
    }

    #[test]
    fn stereo_reads_mono_wide_and_inverted() {
        let x = sine(440.0, 2048);
        let neg: Vec<f32> = x.iter().map(|v| -v).collect();
        assert!((stereo(&x, &x, 8).correlation - 1.0).abs() < 1e-4);
        assert!((stereo(&x, &neg, 8).correlation + 1.0).abs() < 1e-4);
        let other = sine(1234.5, 2048);
        assert!(stereo(&x, &other, 8).correlation.abs() < 0.1);
        // mono is a vertical line: no side
        assert!(stereo(&x, &x, 16).points.iter().all(|p| p[0].abs() < 1e-6));
        let s = stereo(&x, &x, 4);
        assert!((s.rms_db[0] - lin_to_db(std::f32::consts::FRAC_1_SQRT_2)).abs() < 0.1);
    }

    #[test]
    fn the_scope_starts_on_a_rising_zero_crossing() {
        let x: Vec<f32> = sine(500.0, 2048).iter().map(|v| -v).collect();
        let w = wave(&x, &x, 64);
        assert_eq!(w.len(), 64);
        assert!(w[0] >= 0.0 && w[0] < 0.1 && w[1] > w[0], "{:?}", &w[..3]);
    }
}
