//! Core Audio backend (macOS).
//!
//! Mico Mic is a device published by Mico's AudioServerPlugIn driver: a loopback, so what the
//! daemon plays to its output, apps record from its input. The backend builds one private
//! aggregate device from that device (the clock), the chosen microphone and the headphones,
//! and runs the engine in its single I/O callback ([`plan`] decides what goes in it).
//!
//! [`plan`] is pure and tested everywhere; the rest only builds on macOS and has not run on a
//! Mac yet.

pub mod plan;

#[cfg(target_os = "macos")]
mod backend;
#[cfg(target_os = "macos")]
mod hal;

#[cfg(target_os = "macos")]
pub use backend::CoreAudioBackend;
