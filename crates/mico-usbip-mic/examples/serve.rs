//! Serves the Mico device with a tone until stopped, printing what the host does with it.
//! For trying a USB/IP client by hand: `usbip attach -r 127.0.0.1 -b 1-1`.
//!
//! `cargo run -p mico-usbip-mic --example serve [port] [frequency] [seconds]`

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use mico_usbip_mic::{DEFAULT_PORT, Server, Tone};

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let port = args
        .next()
        .and_then(|a| a.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let hz = args.next().and_then(|a| a.parse().ok()).unwrap_or(750.0);
    let seconds: Option<u64> = args.next().and_then(|a| a.parse().ok());
    let server = Server::start(("127.0.0.1", port), Box::new(Tone::new(hz, 0.5)))?;
    println!("serving Mico on {} with {hz} Hz", server.local_addr());
    let s = server.status();
    let start = Instant::now();
    while seconds.is_none_or(|n| start.elapsed() < Duration::from_secs(n)) {
        std::thread::sleep(Duration::from_secs(1));
        println!(
            "connected {} mic_open {} sink_open {} mic_packets {} urb_packets {} queued {} sink_bytes {}",
            s.connected.load(Ordering::Relaxed),
            s.mic_open.load(Ordering::Relaxed),
            s.sink_open.load(Ordering::Relaxed),
            s.mic_packets.load(Ordering::Relaxed),
            s.mic_urb_packets.load(Ordering::Relaxed),
            s.mic_urbs_queued.load(Ordering::Relaxed),
            s.sink_bytes.load(Ordering::Relaxed),
        );
    }
    Ok(())
}
