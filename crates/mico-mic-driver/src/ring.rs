//! The loopback: output written at the device's sample times, read back at the same times.

/// Frames the ring holds (about a third of a second at 48 kHz); also the clock's period.
pub const RING_FRAMES: usize = 16_384;

/// Interleaved stereo frames addressed by absolute sample time.
pub struct Ring {
    data: Vec<f32>,
    /// One past the newest frame written, as a sample time.
    written_to: Option<u64>,
}

impl Default for Ring {
    fn default() -> Self {
        Self::new()
    }
}

impl Ring {
    pub fn new() -> Ring {
        Ring {
            data: vec![0.0; RING_FRAMES * 2],
            written_to: None,
        }
    }

    /// Stores `frames` (interleaved stereo) starting at `sample_time`.
    pub fn write(&mut self, sample_time: u64, frames: &[f32]) {
        let n = frames.len() / 2;
        for i in 0..n {
            let at = ((sample_time as usize + i) % RING_FRAMES) * 2;
            self.data[at] = frames[i * 2];
            self.data[at + 1] = frames[i * 2 + 1];
        }
        let end = sample_time + n as u64;
        self.written_to = Some(self.written_to.map_or(end, |w| w.max(end)));
    }

    /// Fills `out` (interleaved stereo) with what was written for `sample_time` onwards:
    /// silence for frames never written or already overwritten (nobody plays to Mico Mic).
    pub fn read(&self, sample_time: u64, out: &mut [f32]) {
        let n = out.len() / 2;
        for i in 0..n {
            let t = sample_time + i as u64;
            let fresh = self
                .written_to
                .is_some_and(|w| t < w && w - t <= RING_FRAMES as u64);
            let at = ((t as usize) % RING_FRAMES) * 2;
            let (l, r) = if fresh {
                (self.data[at], self.data[at + 1])
            } else {
                (0.0, 0.0)
            };
            out[i * 2] = l;
            out[i * 2 + 1] = r;
        }
    }

    /// Forgets everything (I/O stopped).
    pub fn clear(&mut self) {
        self.data.fill(0.0);
        self.written_to = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(values: &[f32]) -> Vec<f32> {
        values.iter().flat_map(|v| [*v, -*v]).collect()
    }

    #[test]
    fn reads_back_what_was_written_at_the_same_time() {
        let mut r = Ring::new();
        r.write(1000, &stereo(&[1.0, 2.0, 3.0]));
        let mut out = vec![9.0; 6];
        r.read(1000, &mut out);
        assert_eq!(out, stereo(&[1.0, 2.0, 3.0]));
        // across the wrap point too
        let t = RING_FRAMES as u64 * 3 - 1;
        r.write(t, &stereo(&[4.0, 5.0]));
        r.read(t, &mut out[..4]);
        assert_eq!(&out[..4], &stereo(&[4.0, 5.0])[..]);
    }

    #[test]
    fn unwritten_or_stale_frames_are_silent() {
        let mut r = Ring::new();
        let mut out = vec![9.0; 4];
        r.read(0, &mut out);
        assert_eq!(out, [0.0; 4], "nothing written yet");
        r.write(100, &stereo(&[1.0]));
        r.read(100, &mut out);
        assert_eq!(out, [1.0, -1.0, 0.0, 0.0], "frame 101 was never written");
        // the writer stopped long ago: old audio must not loop
        r.read(100 + RING_FRAMES as u64, &mut out[..2]);
        assert_eq!(&out[..2], &[0.0, 0.0]);
        r.clear();
        r.read(100, &mut out[..2]);
        assert_eq!(&out[..2], &[0.0, 0.0]);
    }
}
