//! Test infrastructure shared by integration tests, container runs and installed-package
//! smoke tests.
//!
//! - [`stack`]: boots a private PipeWire (+ WirePlumber, + pipewire-pulse) or PulseAudio in a
//!   temporary runtime directory with hardware monitors disabled, so tests never touch the
//!   user's real audio session or devices;
//! - [`signal`]: test signals and analysis (tone level, glitch detection);
//! - [`wav`]: tolerant WAV reading (recordings stopped by a signal may have stale headers);
//! - [`bins`]: the real Mico binaries and fetched third-party plugins, for end-to-end tests.

pub mod bins;
pub mod fixtures;
pub mod signal;
#[cfg(unix)]
pub mod stack;
pub mod wav;

#[cfg(unix)]
pub use stack::{AudioStack, FakeMic, Micod, StackKind, StackOptions};
