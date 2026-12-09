//! The Windows audio backend.
//!
//! - **Mico Mic** is a USB audio device Mico serves over USB/IP and the usbip-win2 driver
//!   attaches ([`mico_usbip_mic`], ADR 0003); Windows' own USB audio driver makes its
//!   endpoints. The device reads Mico Mic's audio from a short feed.
//! - **The engine** runs on its own steady clock (a time-critical thread paced by the system
//!   clock, the same clock the USB device keeps), so clips reach the headphones whether or not
//!   an app records Mico Mic.
//! - **The microphone, headphones and applications** are WASAPI streams on their devices'
//!   clocks; their feeds are drift-corrected ([`mico_backend::drift`]).
//!
//! [`plan`] is pure and tested everywhere; the rest is built only on Windows.

pub mod plan;

#[cfg(windows)]
mod apps;
#[cfg(windows)]
mod backend;
#[cfg(windows)]
mod clock;
#[cfg(windows)]
mod devices;
#[cfg(any(windows, test))]
mod ledger;
#[cfg(windows)]
mod policy;
#[cfg(windows)]
mod streams;
#[cfg(windows)]
mod usb;

#[cfg(windows)]
pub use backend::WasapiBackend;
#[cfg(windows)]
#[doc(hidden)]
pub use ledger::OutputOverrides;
#[cfg(windows)]
#[doc(hidden)]
pub use policy::Policy as AppOutputPolicy;
#[cfg(windows)]
pub use streams::record_mico_mic;
