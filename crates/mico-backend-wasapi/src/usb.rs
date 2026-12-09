//! Mico Mic's USB device: served over USB/IP on this machine, attached by usbip-win2.
//!
//! The device takes its audio from the Mico Mic feed the engine fills. The backend attaches
//! it at start and retries if the driver drops its connection. When the daemon ends, the
//! connection closes and Windows removes the device.

use std::path::PathBuf;
use std::process::Command;

use mico_backend::jitter::FeedConsumer;
use mico_usbip_mic::{BUSID, DEFAULT_PORT, Server, Source};

use crate::plan::ports_of;

/// What Mico Mic plays: the engine's output, read from its feed (silence while it primes).
struct MicoSource(FeedConsumer);

impl Source for MicoSource {
    fn fill(&mut self, out: &mut [f32]) {
        self.0.pull(out);
    }
}

/// `usbip.exe` of usbip-win2 (`MICO_USBIP` overrides where it is).
pub fn usbip_exe() -> PathBuf {
    std::env::var_os("MICO_USBIP")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files\USBip\usbip.exe"))
}

/// Runs `usbip.exe` without a console window; returns its output, or why it failed.
fn usbip(args: &[&str]) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let exe = usbip_exe();
    let out = Command::new(&exe)
        .args(args)
        .creation_flags(0x0800_0000) // no console window
        .output()
        .map_err(|e| {
            format!(
                "cannot run {} ({e}): is usbip-win2 installed?",
                exe.display()
            )
        })?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        Ok(text)
    } else {
        Err(format!("usbip {} failed: {}", args.join(" "), text.trim()))
    }
}

/// The running device: the server, and whether usbip-win2 attached it.
pub struct MicoDevice {
    server: Server,
    port: u16,
}

impl MicoDevice {
    /// Serves Mico Mic from `feed` and attaches it.
    pub fn start(feed: FeedConsumer) -> Result<Self, String> {
        let port = std::env::var("MICO_USBIP_PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(DEFAULT_PORT);
        let server =
            Server::start(("127.0.0.1", port), Box::new(MicoSource(feed))).map_err(|e| {
                format!("cannot serve Mico Mic on port {port} (is another Mico running?): {e}")
            })?;
        let device = Self { server, port };
        device.attach()?;
        Ok(device)
    }

    pub fn attach(&self) -> Result<(), String> {
        self.detach_stale();
        let port = self.port;
        let result = usbip(&[
            "attach",
            "-r",
            "127.0.0.1",
            "-t",
            &port.to_string(),
            "-b",
            BUSID,
        ]);
        if port == DEFAULT_PORT {
            result.or_else(|_| usbip(&["attach", "-r", "127.0.0.1", "-b", BUSID]))?;
        } else {
            result?;
        }
        tracing::info!(port, "Mico Mic attached through usbip-win2");
        Ok(())
    }

    /// Detaches Mico's device where a daemon that did not end cleanly left it.
    fn detach_stale(&self) {
        let Ok(listing) = usbip(&["port"]) else {
            return;
        };
        for p in ports_of(&listing, self.port) {
            match usbip(&["detach", "-p", &p]) {
                Ok(_) => tracing::info!(port = %p, "detached a stale Mico Mic"),
                Err(e) => tracing::warn!(error = %e, "cannot detach a stale Mico Mic"),
            }
        }
    }

    pub fn status(&self) -> &mico_usbip_mic::Status {
        self.server.status()
    }
}

impl Drop for MicoDevice {
    fn drop(&mut self) {
        // closing the connection removes the device; detaching says so at once
        self.detach_stale();
    }
}
