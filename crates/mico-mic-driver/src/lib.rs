//! Mico Mic, the virtual microphone on macOS: an AudioServerPlugIn driver that publishes one
//! device. Apps record from its input what the daemon writes into shared memory ([`shared`]);
//! what other apps play to its output loops back when the daemon is not running.
//!
//! The parts that decide things ([`shared`], [`ring`], [`clock`], [`clients`], [`model`]) are
//! plain Rust and tested everywhere; `driver` is the plug-in interface Core Audio calls, built
//! only on macOS.
//!
//! Installed as `/Library/Audio/Plug-Ins/HAL/Mico Mic.driver` (see `scripts/package-macos.sh`).

pub mod clients;
pub mod clock;
pub mod model;
pub mod protocol;
pub mod ring;
pub mod shared;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod driver;
