//! The three real-time endpoints a backend wires into its stream callbacks.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use mico_core::MAX_BLOCK;
use mico_core::engine::{ApplicationAudio, EngineIo, EngineRt};

use crate::MicChannelMode;
use crate::jitter::{FeedConsumer, FeedProducer, FeedStats, Pull, feed};

/// Ring capacity of the mic and monitor feeds, in frames.
pub const FEED_CAPACITY_FRAMES: usize = 4 * MAX_BLOCK;
/// Bound the number of simultaneous playback streams read by the engine.
pub const MAX_APPLICATION_STREAMS: usize = mico_graph::MAX_APPLICATIONS;

/// Messages from the control side to the tick.
enum TickMsg {
    Mic(Option<FeedConsumer>),
    Monitor(Option<FeedProducer>),
    Application(usize, Option<ApplicationFeed>),
}

/// Ring halves the tick no longer needs, sent back so they are freed off the RT thread.
enum TickReturn {
    Mic(FeedConsumer),
    Monitor(FeedProducer),
    Application(ApplicationFeed),
}

struct ApplicationFeed {
    application: String,
    consumer: FeedConsumer,
    buffer: Vec<f32>,
}

fn pull_applications(
    feeds: &mut [Option<ApplicationFeed>; MAX_APPLICATION_STREAMS],
    frames: usize,
) -> [Option<ApplicationAudio<'_>>; MAX_APPLICATION_STREAMS] {
    let mut feeds = feeds.iter_mut();
    std::array::from_fn(|_| {
        let feed = feeds.next()?.as_mut()?;
        let samples = &mut feed.buffer[..frames * 2];
        feed.consumer.pull(samples);
        Some(ApplicationAudio {
            application: &feed.application,
            interleaved: samples,
        })
    })
}

/// Counters describing the health of the real-time path.
#[derive(Debug, Default)]
pub struct RtStats {
    pub ticks: AtomicU64,
    pub frames: AtomicU64,
    /// Blocks where no mic audio was available although a mic feed exists.
    pub mic_dropouts: AtomicU64,
}

/// Creates the tick (engine host) and the handle used to (re)wire feeds into it.
pub fn tick(engine: EngineRt) -> (TickSide, TickControl) {
    let capacity = 2 * MAX_APPLICATION_STREAMS + 16;
    let (msg_tx, msg_rx) = rtrb::RingBuffer::new(capacity);
    let (ret_tx, ret_rx) = rtrb::RingBuffer::new(capacity);
    let stats = Arc::new(RtStats::default());
    let side = TickSide {
        engine,
        mic: None,
        monitor: None,
        applications: std::array::from_fn(|_| None),
        msgs: msg_rx,
        returns: ret_tx,
        mic_buf: vec![0.0; MAX_BLOCK],
        out: [vec![0.0; MAX_BLOCK], vec![0.0; MAX_BLOCK]],
        mon: [vec![0.0; MAX_BLOCK], vec![0.0; MAX_BLOCK]],
        stats: stats.clone(),
    };
    let ctl = TickControl {
        msgs: msg_tx,
        returns: ret_rx,
        stats,
        mic_stats: None,
        monitor_stats: None,
    };
    (side, ctl)
}

/// Runs the engine once per cycle of the virtual-mic stream.
pub struct TickSide {
    engine: EngineRt,
    mic: Option<FeedConsumer>,
    monitor: Option<FeedProducer>,
    applications: [Option<ApplicationFeed>; MAX_APPLICATION_STREAMS],
    msgs: rtrb::Consumer<TickMsg>,
    returns: rtrb::Producer<TickReturn>,
    mic_buf: Vec<f32>,
    out: [Vec<f32>; 2],
    mon: [Vec<f32>; 2],
    stats: Arc<RtStats>,
}

impl std::fmt::Debug for TickSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TickSide")
            .field("mic", &self.mic.is_some())
            .field("monitor", &self.monitor.is_some())
            .finish_non_exhaustive()
    }
}

impl TickSide {
    fn give_back(&mut self, r: TickReturn) {
        if let Err(rtrb::PushError::Full(r)) = self.returns.push(r) {
            // never free on the real-time thread
            std::mem::forget(r);
        }
    }

    fn handle_messages(&mut self) {
        while let Ok(msg) = self.msgs.pop() {
            match msg {
                TickMsg::Mic(new) => {
                    if let Some(old) = std::mem::replace(&mut self.mic, new) {
                        self.give_back(TickReturn::Mic(old));
                    }
                }
                TickMsg::Monitor(new) => {
                    if let Some(old) = std::mem::replace(&mut self.monitor, new) {
                        self.give_back(TickReturn::Monitor(old));
                    }
                }
                TickMsg::Application(slot, new) => {
                    if let Some(old) = std::mem::replace(&mut self.applications[slot], new) {
                        self.give_back(TickReturn::Application(old));
                    }
                }
            }
        }
    }

    /// Produces `frames` frames of interleaved stereo for the virtual mic. Real-time safe.
    pub fn process_interleaved(&mut self, out: &mut [f32], frames: usize) {
        self.handle_messages();
        let frames = frames.min(out.len() / 2);
        self.stats.ticks.fetch_add(1, Ordering::Relaxed);
        self.stats
            .frames
            .fetch_add(frames as u64, Ordering::Relaxed);
        let mut off = 0;
        while off < frames {
            let n = (frames - off).min(MAX_BLOCK);
            let has_mic = match self.mic.as_mut() {
                Some(m) => {
                    let r = m.pull(&mut self.mic_buf[..n]);
                    if r == Pull::Underrun {
                        self.stats.mic_dropouts.fetch_add(1, Ordering::Relaxed);
                    }
                    true
                }
                None => false,
            };
            let [ol, or] = &mut self.out;
            let [ml, mr] = &mut self.mon;
            self.engine.process_with_applications(
                EngineIo {
                    mic: has_mic.then(|| &self.mic_buf[..n]),
                    out_mic: [&mut ol[..n], &mut or[..n]],
                    out_monitor: [&mut ml[..n], &mut mr[..n]],
                },
                &pull_applications(&mut self.applications, n),
            );
            let dst = &mut out[off * 2..(off + n) * 2];
            for (i, fr) in dst.chunks_exact_mut(2).enumerate() {
                fr[0] = ol[i];
                fr[1] = or[i];
            }
            if let Some(mon) = self.monitor.as_mut() {
                mon.push_with(n, 2, |f, c| if c == 0 { ml[f] } else { mr[f] });
            }
            off += n;
        }
    }

    /// Like [`Self::process_interleaved`] but writes planar left/right buffers.
    pub fn process_planar(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.handle_messages();
        let frames = left.len().min(right.len());
        self.stats.ticks.fetch_add(1, Ordering::Relaxed);
        self.stats
            .frames
            .fetch_add(frames as u64, Ordering::Relaxed);
        let mut off = 0;
        while off < frames {
            let n = (frames - off).min(MAX_BLOCK);
            let has_mic = match self.mic.as_mut() {
                Some(m) => {
                    if m.pull(&mut self.mic_buf[..n]) == Pull::Underrun {
                        self.stats.mic_dropouts.fetch_add(1, Ordering::Relaxed);
                    }
                    true
                }
                None => false,
            };
            let [ml, mr] = &mut self.mon;
            self.engine.process_with_applications(
                EngineIo {
                    mic: has_mic.then(|| &self.mic_buf[..n]),
                    out_mic: [&mut left[off..off + n], &mut right[off..off + n]],
                    out_monitor: [&mut ml[..n], &mut mr[..n]],
                },
                &pull_applications(&mut self.applications, n),
            );
            if let Some(mon) = self.monitor.as_mut() {
                mon.push_with(n, 2, |f, c| if c == 0 { ml[f] } else { mr[f] });
            }
            off += n;
        }
    }
}

/// Control-side handle of a [`TickSide`]: creates feeds and frees returned ring halves.
pub struct TickControl {
    msgs: rtrb::Producer<TickMsg>,
    returns: rtrb::Consumer<TickReturn>,
    stats: Arc<RtStats>,
    mic_stats: Option<Arc<FeedStats>>,
    monitor_stats: Option<Arc<FeedStats>>,
}

impl std::fmt::Debug for TickControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TickControl").finish_non_exhaustive()
    }
}

/// Snapshot of [`RtStats`] and feed counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RtReport {
    pub ticks: u64,
    pub frames: u64,
    pub mic_dropouts: u64,
    pub mic_underruns: u64,
    pub mic_overruns: u64,
    pub monitor_underruns: u64,
    pub monitor_overruns: u64,
}

impl TickControl {
    fn send(&mut self, msg: TickMsg) {
        // The queue only overflows if the tick has not run for many rewires; in that case
        // the message (and the ring half it carries) is simply dropped here.
        let _ = self.msgs.push(msg);
    }

    /// Creates a new mic feed, hands its consumer to the tick and returns the capture end.
    pub fn new_mic_feed(&mut self, mode: MicChannelMode) -> CaptureSide {
        self.collect();
        let (tx, rx) = feed(1, FEED_CAPACITY_FRAMES);
        self.mic_stats = Some(tx.stats().clone());
        self.send(TickMsg::Mic(Some(rx)));
        CaptureSide {
            tx,
            mode,
            scratch: vec![0.0; MAX_BLOCK],
        }
    }

    /// Detaches the mic feed (the engine then sees "no microphone").
    pub fn clear_mic_feed(&mut self) {
        self.collect();
        self.mic_stats = None;
        self.send(TickMsg::Mic(None));
    }

    /// Creates a new monitor feed and returns its playback end.
    pub fn new_monitor_feed(&mut self) -> MonitorSide {
        self.collect();
        let (tx, rx) = feed(2, FEED_CAPACITY_FRAMES);
        self.monitor_stats = Some(tx.stats().clone());
        self.send(TickMsg::Monitor(Some(tx)));
        MonitorSide { rx }
    }

    pub fn clear_monitor_feed(&mut self) {
        self.collect();
        self.monitor_stats = None;
        self.send(TickMsg::Monitor(None));
    }

    pub fn new_application_feed(
        &mut self,
        slot: usize,
        application: String,
    ) -> Option<FeedProducer> {
        self.collect();
        let (producer, consumer) = feed(2, FEED_CAPACITY_FRAMES);
        let feed = ApplicationFeed {
            application,
            consumer,
            buffer: vec![0.0; MAX_BLOCK * 2],
        };
        self.msgs
            .push(TickMsg::Application(slot, Some(feed)))
            .ok()?;
        Some(producer)
    }

    pub fn clear_application_feed(&mut self, slot: usize) -> bool {
        self.collect();
        self.msgs.push(TickMsg::Application(slot, None)).is_ok()
    }

    /// Frees ring halves returned by the tick. Call periodically.
    pub fn collect(&mut self) -> usize {
        let mut n = 0;
        while let Ok(r) = self.returns.pop() {
            match r {
                TickReturn::Mic(c) => drop(c),
                TickReturn::Monitor(p) => drop(p),
                TickReturn::Application(c) => drop(c),
            }
            n += 1;
        }
        n
    }

    pub fn report(&self) -> RtReport {
        let ld = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let feed = |s: &Option<Arc<FeedStats>>| {
            s.as_ref()
                .map_or((0, 0), |s| (ld(&s.underruns), ld(&s.overruns)))
        };
        let (mu, mo) = feed(&self.mic_stats);
        let (nu, no) = feed(&self.monitor_stats);
        RtReport {
            ticks: ld(&self.stats.ticks),
            frames: ld(&self.stats.frames),
            mic_dropouts: ld(&self.stats.mic_dropouts),
            mic_underruns: mu,
            mic_overruns: mo,
            monitor_underruns: nu,
            monitor_overruns: no,
        }
    }
}

/// Capture end of the mic feed: lives in the capture stream callback.
pub struct CaptureSide {
    tx: FeedProducer,
    mode: MicChannelMode,
    scratch: Vec<f32>,
}

impl std::fmt::Debug for CaptureSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureSide")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl CaptureSide {
    /// Channels the capture stream should be opened with for this mode.
    pub fn wanted_channels(&self) -> usize {
        match self.mode {
            MicChannelMode::MonoMix => 1,
            MicChannelMode::Left | MicChannelMode::Right => 2,
        }
    }

    /// Frames waiting for the engine (for drift correction).
    pub fn buffered_frames(&self) -> usize {
        self.tx.buffered()
    }

    /// Pushes interleaved f32 samples with `channels` channels. Real-time safe.
    pub fn push_interleaved(&mut self, data: &[f32], channels: usize) {
        if channels <= 1 {
            self.tx.push(data);
            return;
        }
        let pick = match self.mode {
            MicChannelMode::Left => Some(0),
            MicChannelMode::Right => Some(1.min(channels - 1)),
            MicChannelMode::MonoMix => None,
        };
        for chunk in data.chunks(MAX_BLOCK * channels) {
            let frames = chunk.len() / channels;
            for (i, fr) in chunk.chunks_exact(channels).enumerate() {
                self.scratch[i] = match pick {
                    Some(c) => fr[c],
                    None => fr.iter().sum::<f32>() / channels as f32,
                };
            }
            self.tx.push(&self.scratch[..frames]);
        }
    }
}

/// Playback end of the monitor feed: lives in the monitor stream callback.
pub struct MonitorSide {
    rx: FeedConsumer,
}

impl std::fmt::Debug for MonitorSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitorSide").finish_non_exhaustive()
    }
}

impl MonitorSide {
    /// Frames the engine produced that are not yet played (for drift correction).
    pub fn buffered_frames(&self) -> usize {
        self.rx.available() / 2
    }

    /// Fills interleaved stereo output. Real-time safe.
    pub fn pull_interleaved(&mut self, out: &mut [f32]) -> Pull {
        let n = out.len() / 2 * 2;
        self.rx.pull(&mut out[..n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mico_core::engine::{EngineConfig, new_engine};

    #[test]
    fn mic_feed_reaches_virtual_mic_output() {
        let (_ctl, rt) = new_engine(EngineConfig::default());
        let (mut tick, mut tctl) = tick(rt);
        let mut cap = tctl.new_mic_feed(MicChannelMode::MonoMix);
        let mut out = vec![0.0f32; 2 * 256];
        let block = vec![0.5f32; 256];
        let mut last = 0.0;
        for _ in 0..8 {
            cap.push_interleaved(&block, 1);
            tick.process_interleaved(&mut out, 256);
            last = out[out.len() - 1];
        }
        assert!((last - 0.5).abs() < 1e-6, "got {last}");
        assert_eq!(tctl.report().mic_dropouts, 0);
    }

    #[test]
    fn monitor_feed_carries_clips() {
        use mico_core::clip::{ClipData, ClipId};
        use mico_core::engine::{Command, Retrigger, VoiceKey};
        let (mut ectl, rt) = new_engine(EngineConfig::default());
        let (mut tick, mut tctl) = tick(rt);
        let mut mon = tctl.new_monitor_feed();
        ectl.send(Command::Play {
            key: VoiceKey(1),
            playback: 0,
            source: std::sync::Arc::new(ClipData::mono(ClipId(1), vec![0.25; 48_000])).into(),
            gain: 1.0,
            retrigger: Retrigger::Restart,
            board: 0,
        })
        .unwrap();
        let mut out = vec![0.0f32; 512];
        let mut heard = vec![0.0f32; 512];
        let mut got = 0.0;
        for _ in 0..8 {
            tick.process_interleaved(&mut out, 256);
            mon.pull_interleaved(&mut heard);
            got = heard[511];
        }
        // the default patch sends clips to the headphones at -6 dB
        let want = 0.25 * mico_core::dsp::db_to_lin(-6.0);
        assert!((got - want).abs() < 1e-6, "got {got}, want {want}");
    }

    #[test]
    fn replacing_feeds_returns_old_halves() {
        let (_ctl, rt) = new_engine(EngineConfig::default());
        let (mut tick, mut tctl) = tick(rt);
        let mut out = vec![0.0f32; 128];
        let a = tctl.new_mic_feed(MicChannelMode::MonoMix);
        tick.process_interleaved(&mut out, 64);
        drop(a);
        let _b = tctl.new_mic_feed(MicChannelMode::MonoMix);
        tick.process_interleaved(&mut out, 64);
        assert_eq!(tctl.collect(), 1);
        tctl.clear_mic_feed();
        tick.process_interleaved(&mut out, 64);
        assert_eq!(tctl.collect(), 1);
    }

    #[test]
    fn channel_modes_pick_or_mix() {
        let (_ctl, rt) = new_engine(EngineConfig::default());
        let (_tick, mut tctl) = tick(rt);
        for (mode, expect) in [
            (MicChannelMode::Left, 0.2f32),
            (MicChannelMode::Right, 0.6),
            (MicChannelMode::MonoMix, 0.4),
        ] {
            let mut cap = tctl.new_mic_feed(mode);
            cap.push_interleaved(&[0.2, 0.6, 0.2, 0.6], 2);
            // peek through a fresh consumer is not possible; check via scratch result
            assert!((cap.scratch[1] - expect).abs() < 1e-6, "{mode:?}");
        }
    }
}
