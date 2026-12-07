//! Playback instances: one per triggered sound, controlled independently (Now Playing).
//!
//! The daemon owns transport state. It sends a full [`Event::Playbacks`](crate::Event)
//! snapshot whenever an instance starts, ends or changes (pause, seek, loop, gain), and
//! rate-limited [`Event::Positions`](crate::Event) (about 4 per second) while any instance is
//! playing. Clients interpolate the playhead between updates: a playing instance advances in
//! real time from `position_secs` as of the moment the event arrived. After a seek or a
//! reconnect the next snapshot is authoritative.
//!
//! Live changes ([`Transport`]) affect one instance only; editing the clip (`update_clip`)
//! changes the defaults for future plays.

use serde::{Deserialize, Serialize};

/// Identifies one playback instance for the life of the daemon (never reused). Distinct from
/// the engine's per-clip voice group used for restart / toggle / stop-by-clip.
pub type PlaybackId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackState {
    Playing,
    Paused,
    /// Waiting for audio from disk (long files); counts as playing for the playhead.
    Buffering,
    /// Fading out after a stop; gone with the next snapshot.
    Stopping,
}

/// One playing (or paused) sound.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackInfo {
    pub id: PlaybackId,
    /// Clip id.
    pub clip: String,
    pub state: PlaybackState,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub looping: bool,
    /// This instance's gain (dB, on top of loudness normalisation); starts at the clip's.
    pub gain_db: f32,
    /// The Soundboard node it plays out of.
    pub board: String,
    /// Times this instance ran out of audio from disk and played silence.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub underruns: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// A position update: `(id, position_secs)` for every playing instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub id: PlaybackId,
    pub secs: f64,
}

/// A live change to one playback instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Transport {
    Pause,
    Resume,
    /// Jumps to `secs` (clamped to the clip).
    Seek {
        secs: f64,
    },
    Loop {
        on: bool,
    },
    Gain {
        db: f32,
    },
    Stop,
    /// Fades out over `secs` (up to a minute) and stops. Since 2.1.
    FadeOut {
        secs: f64,
    },
}

/// Progress of preparing a long file (decoding into the seekable cache).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Preparing {
    /// 0..1.
    pub fraction: f32,
    /// e.g. `decoding`, `analysing`.
    pub stage: String,
}
