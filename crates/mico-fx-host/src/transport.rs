//! Mico's musical clock: a tempo and time signature (set by the daemon, the same for every
//! instance) and the position they give at a frame. Mico has no play / stop: the clock always
//! runs, counted from when the effects host started.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::effect::SAMPLE_RATE;

/// Tempo in BPM (as f64 bits), beats per bar and beat unit (packed).
static TEMPO: AtomicU64 = AtomicU64::new(0x405E_0000_0000_0000); // 120.0
static METER: AtomicU64 = AtomicU64::new((4 << 8) | 4);

pub fn set(bpm: f64, beats_per_bar: u8, beat_unit: u8) {
    if bpm.is_finite() && bpm > 0.0 {
        TEMPO.store(bpm.to_bits(), Ordering::Relaxed);
    }
    if beats_per_bar > 0 && beat_unit > 0 {
        METER.store(
            (u64::from(beats_per_bar) << 8) | u64::from(beat_unit),
            Ordering::Relaxed,
        );
    }
}

/// Where the clock is at a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub bpm: f64,
    pub beats_per_bar: u8,
    pub beat_unit: u8,
    /// Quarter notes since the start.
    pub beats: f64,
    pub seconds: f64,
    /// The bar the position is in (from 0) and where it started, in quarter notes.
    pub bar: i64,
    pub bar_start: f64,
}

pub fn at(frame: i64) -> Position {
    let bpm = f64::from_bits(TEMPO.load(Ordering::Relaxed));
    let meter = METER.load(Ordering::Relaxed);
    position(frame, bpm, (meter >> 8) as u8, meter as u8)
}

fn position(frame: i64, bpm: f64, beats_per_bar: u8, beat_unit: u8) -> Position {
    let seconds = frame as f64 / f64::from(SAMPLE_RATE);
    let beats = seconds * bpm / 60.0;
    // a bar is `beats_per_bar` notes of 1/beat_unit, in quarter notes
    let bar_len = f64::from(beats_per_bar) * 4.0 / f64::from(beat_unit);
    let bar = (beats / bar_len).floor();
    Position {
        bpm,
        beats_per_bar,
        beat_unit,
        beats,
        seconds,
        bar: bar as i64,
        bar_start: bar * bar_len,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_counts_quarter_notes_and_bars_at_the_tempo_set() {
        let p = position(i64::from(SAMPLE_RATE) * 5 / 2, 120.0, 4, 4);
        assert_eq!((p.bpm, p.beats, p.bar, p.bar_start), (120.0, 5.0, 1, 4.0));
        // 4 s at 90 BPM = 6 quarter notes; a 6/8 bar is 3 quarter notes
        let p = position(i64::from(SAMPLE_RATE) * 4, 90.0, 6, 8);
        assert_eq!((p.beats, p.bar, p.bar_start), (6.0, 2, 6.0));
        assert_eq!((p.beats_per_bar, p.beat_unit), (6, 8));
    }
}
