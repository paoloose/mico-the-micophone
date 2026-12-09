//! Mico Mic on Windows, without a driver of Mico's own.
//!
//! Windows makes a microphone only through a kernel driver, and loads only drivers Microsoft
//! signed. Instead of one, Mico presents itself as a **USB audio device** over USB/IP: the
//! daemon serves the device on a local TCP port ([`server`]), and the Microsoft-signed
//! usbip-win2 driver attaches it. Windows' own USB audio driver then shows its endpoints:
//! **Mico Mic** (a microphone apps record) and **Mico App Sink** (a speaker that plays
//! nothing, where Only to Mico sends apps). See `docs/adr/0003-windows-virtual-mic.md`.
//!
//! Everything here is plain Rust over TCP and runs on every platform: the descriptors
//! ([`descriptors`]), the wire protocol ([`protocol`]) and the device ([`device`]) are tested
//! on Linux, and the server is tested against a host written from the protocol.

pub mod descriptors;
pub mod device;
pub mod protocol;
pub mod server;

pub use device::Status;
pub use server::{BUSID, DEFAULT_PORT, Server, Source, Tone};
