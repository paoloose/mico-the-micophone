//! Core Audio backend (macOS).
//!
//! Mico Mic is a device published by Mico's AudioServerPlugIn driver: a loopback, so what the
//! daemon plays to its output, apps record from its input. The backend builds one private
//! aggregate device from that device (the clock), the chosen microphone and the headphones,
//! and runs the engine in its single I/O callback ([`plan`] decides what goes in it).
//!
//! [`plan`] is pure and tested everywhere; the rest builds and runs on macOS only (checked by
//! hand on a Mac: `scripts/macos/e2e.sh`).

pub mod plan;

#[cfg(target_os = "macos")]
mod backend;
#[cfg(target_os = "macos")]
mod hal;
#[cfg(target_os = "macos")]
mod taps;

#[cfg(target_os = "macos")]
pub use backend::CoreAudioBackend;
