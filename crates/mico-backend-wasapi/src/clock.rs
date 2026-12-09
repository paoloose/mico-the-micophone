//! The engine's clock: a time-critical thread that runs the engine every few milliseconds, paced
//! by the system clock (the same clock the USB device keeps), so the engine runs whether or not
//! an app records Mico Mic. Mico Mic's audio goes into a feed the USB device reads.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mico_backend::jitter::FeedProducer;
use mico_backend::rt::TickSide;
use mico_core::ENGINE_RATE;

/// Frames per engine run: 5 ms.
pub const PERIOD_FRAMES: usize = (ENGINE_RATE / 200) as usize;
/// After a stall this long (the system slept, a debugger stopped it), the clock skips ahead
/// instead of catching up.
const MAX_BEHIND_FRAMES: u64 = ENGINE_RATE as u64 / 10;

/// The running clock. Dropping it stops the thread.
pub struct Clock {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<TickSide>>,
}

impl Clock {
    pub fn start(tick: TickSide, mico: FeedProducer) -> std::io::Result<Clock> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("mico-engine".into())
                .spawn(move || run(tick, mico, &stop))?
        };
        Ok(Clock {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(mut tick: TickSide, mut mico: FeedProducer, stop: &AtomicBool) -> TickSide {
    let _priority = crate::streams::ProAudio::enter();
    let _timer = crate::streams::FineTimer::new();
    let mut out = vec![0.0f32; 2 * PERIOD_FRAMES];
    let start = Instant::now();
    let mut done: u64 = 0;
    let frame_time = |frames: u64| Duration::from_secs_f64(frames as f64 / ENGINE_RATE as f64);
    while !stop.load(Ordering::Relaxed) {
        let due = (start.elapsed().as_secs_f64() * ENGINE_RATE as f64) as u64;
        if due > done + MAX_BEHIND_FRAMES {
            tracing::warn!(
                behind_ms = (due - done) * 1000 / ENGINE_RATE as u64,
                "the engine clock fell behind; skipping ahead"
            );
            done = due - PERIOD_FRAMES as u64;
        }
        while done + PERIOD_FRAMES as u64 <= due {
            let mut run = || {
                tick.process_interleaved(&mut out, PERIOD_FRAMES);
                mico.push(&out);
            };
            #[cfg(feature = "rt-check")]
            assert_no_alloc::assert_no_alloc(run);
            #[cfg(not(feature = "rt-check"))]
            run();
            done += PERIOD_FRAMES as u64;
        }
        let next = start + frame_time(done + PERIOD_FRAMES as u64);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    tick
}
