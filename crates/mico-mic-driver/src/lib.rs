//! Mico Mic, the virtual microphone on macOS: an AudioServerPlugIn driver that publishes one
//! loopback device. What the daemon plays to its output, apps record from its input.
//!
//! The parts that decide things ([`ring`], [`clock`], [`clients`], [`model`]) are plain Rust
//! and tested everywhere; `driver` is the plug-in interface Core Audio calls, built only on
//! macOS and not yet run on a Mac.
//!
//! Installed as `/Library/Audio/Plug-Ins/HAL/Mico Mic.driver` (see `scripts/package-macos.sh`).

pub mod clients;
pub mod clock;
pub mod model;
pub mod protocol;
pub mod ring;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod driver;
