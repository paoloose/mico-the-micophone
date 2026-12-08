//! The device's clock: a timeline of host time anchored when I/O starts, reported to Core
//! Audio as a zero time stamp once per ring period.

use crate::ring::RING_FRAMES;

/// Zero time stamps for a device running at a fixed rate on the host clock.
#[derive(Debug, Clone)]
pub struct Clock {
    /// Host ticks per frame.
    ticks_per_frame: f64,
    anchor: u64,
    periods: u64,
}

impl Clock {
    /// `ticks_per_second`: the host clock's rate (from `mach_timebase_info`).
    pub fn new(ticks_per_second: f64, sample_rate: f64, now: u64) -> Clock {
        Clock {
            ticks_per_frame: ticks_per_second / sample_rate,
            anchor: now,
            periods: 0,
        }
    }

    pub fn ticks_per_frame(&self) -> f64 {
        self.ticks_per_frame
    }

    /// The latest zero time stamp at host time `now`: (sample time, host time).
    pub fn zero_time_stamp(&mut self, now: u64) -> (f64, u64) {
        let period = self.ticks_per_frame * RING_FRAMES as f64;
        let host = |p: u64| self.anchor + (p as f64 * period) as u64;
        while host(self.periods + 1) <= now {
            self.periods += 1;
        }
        (
            (self.periods * RING_FRAMES as u64) as f64,
            host(self.periods),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_advance_one_period_at_a_time() {
        // nanosecond host clock (Apple silicon reports 24 MHz, Intel 1 GHz)
        let mut c = Clock::new(1e9, 48_000.0, 5_000);
        let period_ns = (RING_FRAMES as f64 / 48_000.0 * 1e9) as u64;
        assert_eq!(c.zero_time_stamp(5_000), (0.0, 5_000));
        assert_eq!(c.zero_time_stamp(5_000 + period_ns - 1), (0.0, 5_000));
        let (s, h) = c.zero_time_stamp(5_000 + period_ns + 10);
        assert_eq!(s, RING_FRAMES as f64);
        assert!(h.abs_diff(5_000 + period_ns) <= 1);
        // a long gap catches up and never goes back
        let (s, _) = c.zero_time_stamp(5_000 + 10 * period_ns + 100);
        assert_eq!(s, (10 * RING_FRAMES) as f64);
    }
}
