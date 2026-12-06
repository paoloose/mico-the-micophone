//! The mixer engine: a real-time half ([`EngineRt`]) and a control half ([`EngineController`]).
//!
//! ```text
//!  mic ─ presence ─ MicIn ─┬─ MicPre chain ─┐
//!                          │                 ├─ (+) ─ MicBus chain ─ Master ─ limiter ─▶ virtual mic
//!  voices ─ ClipsToMic ────┼────────────────┘
//!         ─ ClipsToMonitor ┼───────────────── (+) ─ MonitorBus chain ─ MonitorMaster ─ limiter ─▶ monitor
//!                          └─ MicToMonitor ─┘   (dry mic, off by default)
//! ```

mod command;
mod voice;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub use command::{
    Command, Event, GainTarget, Garbage, PlaybackId, PlaybackOp, Retrigger, Route, Source, VoiceKey,
};
pub use voice::{
    FADE_IN_FRAMES, GAIN_RAMP_FRAMES, PAUSE_FADE_FRAMES, SEEK_FADE_FRAMES, STEAL_FADE_FRAMES,
    STOP_FADE_FRAMES,
};

use crate::dsp::meter::MeterWriter;
use crate::dsp::{
    GainStage, LimiterConfig, LookaheadLimiter, MeterBank, MeterId, MeterSnapshot, SmoothedGain,
};
use crate::fx::{ChainId, InsertChain, ProcessConfig, ProcessContext, Processor};
use crate::{ENGINE_RATE, MAX_BLOCK, ms_to_frames};
use voice::{PlayheadCell, Voice, VoiceStatus};

/// Ramp used for mute toggles and mic presence changes.
pub const MUTE_RAMP_FRAMES: u32 = 480; // 10 ms

/// Most commands processed per host block, so a flood cannot stall the audio thread.
pub const MAX_COMMANDS_PER_BLOCK: usize = 64;

/// Engine construction parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineConfig {
    /// Clips that may play at once.
    pub max_voices: usize,
    /// Extra slots so stolen / stopped voices can fade out while new ones start.
    pub reserve_voices: usize,
    pub command_capacity: usize,
    pub event_capacity: usize,
    pub garbage_capacity: usize,
    pub limiter: LimiterConfig,
    /// Initial linear level of each [`GainTarget`], indexed by its discriminant.
    pub levels: [f32; GainTarget::COUNT],
}

impl Default for EngineConfig {
    fn default() -> Self {
        let mut levels = [1.0; GainTarget::COUNT];
        levels[GainTarget::MicToMonitor as usize] = 0.0;
        Self {
            max_voices: 32,
            reserve_voices: 16,
            command_capacity: 256,
            event_capacity: 256,
            garbage_capacity: 256,
            limiter: LimiterConfig::default(),
            levels,
        }
    }
}

/// Buffers for one call of [`EngineRt::process`]. All slices must have the same length.
#[derive(Debug)]
pub struct EngineIo<'a> {
    /// Mono microphone input, or `None` if no microphone is connected.
    pub mic: Option<&'a [f32]>,
    /// Virtual microphone output (left, right).
    pub out_mic: [&'a mut [f32]; 2],
    /// Local monitor output (left, right).
    pub out_monitor: [&'a mut [f32]; 2],
}

/// Shared counters between both halves.
#[derive(Debug, Default)]
struct Shared {
    meters: MeterBank,
    latency: AtomicU32,
    /// Values that could not be returned for freeing and were leaked instead.
    leaked: AtomicU64,
    dropped_events: AtomicU64,
    /// One per voice slot: the playhead of the instance playing there.
    playheads: Box<[Arc<PlayheadCell>]>,
}

/// Where one playback instance is, as last published by the audio thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Playhead {
    pub playback: PlaybackId,
    /// Source frame being played (a requested seek target counts as reached).
    pub frames: u64,
    pub paused: bool,
    /// A stream is waiting for audio from disk.
    pub buffering: bool,
    pub stopping: bool,
    pub looping: bool,
    /// Times a stream ran dry while playing.
    pub underruns: u32,
}

/// Creates a connected pair of engine halves.
pub fn new_engine(cfg: EngineConfig) -> (EngineController, EngineRt) {
    let (cmd_tx, cmd_rx) = rtrb::RingBuffer::new(cfg.command_capacity);
    let (ev_tx, ev_rx) = rtrb::RingBuffer::new(cfg.event_capacity);
    let (garbage_tx, garbage_rx) = rtrb::RingBuffer::new(cfg.garbage_capacity);
    let slots = cfg.max_voices + cfg.reserve_voices;
    let cells: Vec<Arc<PlayheadCell>> = (0..slots).map(|_| Arc::default()).collect();
    let shared = Arc::new(Shared {
        playheads: cells.clone().into_boxed_slice(),
        ..Shared::default()
    });
    let buf = || vec![0.0f32; MAX_BLOCK];
    let mut stages: [GainStage; GainTarget::COUNT] = std::array::from_fn(|_| GainStage::new(1.0));
    for t in GainTarget::ALL {
        stages[t as usize] = GainStage::new(cfg.levels[t as usize]);
    }
    let rt = EngineRt {
        cmd_rx,
        ev_tx,
        garbage_tx,
        pending_garbage: Vec::with_capacity(cfg.garbage_capacity),
        voices: cells.into_iter().map(Voice::new).collect(),
        max_voices: cfg.max_voices,
        next_voice_id: 1,
        stages,
        mic_present: SmoothedGain::new(1.0),
        chains: ChainId::ALL.map(|c| InsertChain::new(c.channels())),
        out_limiter: LookaheadLimiter::new(2, cfg.limiter),
        mon_limiter: LookaheadLimiter::new(2, cfg.limiter),
        mic: buf(),
        mic_dry: buf(),
        monitor_wet: false,
        clips_mic: [buf(), buf()],
        clips_mon: [buf(), buf()],
        bus: [buf(), buf()],
        mon: [buf(), buf()],
        meter: MeterWriter::default(),
        shared: shared.clone(),
        frame_clock: 0,
    };
    rt.publish_latency();
    let ctl = EngineController {
        cmd_tx,
        ev_rx,
        garbage_rx,
        shared,
    };
    (ctl, rt)
}

/// Control-thread half of the engine.
pub struct EngineController {
    cmd_tx: rtrb::Producer<Command>,
    ev_rx: rtrb::Consumer<Event>,
    garbage_rx: rtrb::Consumer<Garbage>,
    shared: Arc<Shared>,
}

impl std::fmt::Debug for EngineController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineController").finish_non_exhaustive()
    }
}

impl EngineController {
    /// Queues a command. Returns it back if the queue is full.
    pub fn send(&mut self, cmd: Command) -> Result<(), Command> {
        self.cmd_tx.push(cmd).map_err(|rtrb::PushError::Full(c)| c)
    }

    /// Free space in the command queue.
    pub fn command_slots(&self) -> usize {
        self.cmd_tx.slots()
    }

    /// Prepares `processor` for `chain` and queues it into `slot` (None removes the slot).
    pub fn insert(
        &mut self,
        chain: ChainId,
        slot: u8,
        mut processor: Option<Box<dyn Processor>>,
    ) -> Result<(), Command> {
        if let Some(p) = processor.as_mut() {
            p.prepare(&ProcessConfig {
                sample_rate: ENGINE_RATE,
                max_block: MAX_BLOCK,
                channels: chain.channels(),
            });
        }
        self.send(Command::InsertSwap {
            chain,
            slot,
            processor,
        })
    }

    /// Drops everything the engine handed back. Returns how many values were freed.
    pub fn collect_garbage(&mut self) -> usize {
        let mut n = 0;
        while let Ok(g) = self.garbage_rx.pop() {
            drop(g);
            n += 1;
        }
        n
    }

    /// Calls `f` for every pending event.
    pub fn poll_events(&mut self, mut f: impl FnMut(Event)) {
        while let Ok(e) = self.ev_rx.pop() {
            f(e);
        }
    }

    /// Takes a meter reading (covers the audio since the previous reading).
    pub fn meters(&self) -> MeterSnapshot {
        self.shared.meters.read()
    }

    /// Latency from mic input to virtual-mic output added by the engine, in frames.
    pub fn latency_frames(&self) -> u32 {
        self.shared.latency.load(Ordering::Relaxed)
    }

    /// Values the engine had to leak because the garbage queue overflowed (should stay 0).
    pub fn leaked(&self) -> u64 {
        self.shared.leaked.load(Ordering::Relaxed)
    }

    pub fn dropped_events(&self) -> u64 {
        self.shared.dropped_events.load(Ordering::Relaxed)
    }

    /// Appends the playhead of every tracked instance (playback id other than 0) to `out`.
    /// Lock-free: reads what the audio thread published after its last block.
    pub fn playheads(&self, out: &mut Vec<Playhead>) {
        for c in self.shared.playheads.iter() {
            let id = c.playback.load(Ordering::Acquire);
            if id == 0 {
                continue;
            }
            let frames = c.frames.load(Ordering::Relaxed);
            let flags = c.flags.load(Ordering::Relaxed);
            let underruns = c.underruns.load(Ordering::Relaxed);
            // the slot changed hands while reading: skip it this time
            if c.playback.load(Ordering::Acquire) != id {
                continue;
            }
            out.push(Playhead {
                playback: id,
                frames,
                paused: flags & voice::FLAG_PAUSED != 0,
                buffering: flags & voice::FLAG_BUFFERING != 0,
                stopping: flags & voice::FLAG_STOPPING != 0,
                looping: flags & voice::FLAG_LOOPING != 0,
                underruns,
            });
        }
    }
}

/// Real-time half of the engine. Owned by the audio callback.
pub struct EngineRt {
    cmd_rx: rtrb::Consumer<Command>,
    ev_tx: rtrb::Producer<Event>,
    garbage_tx: rtrb::Producer<Garbage>,
    pending_garbage: Vec<Garbage>,
    voices: Vec<Voice>,
    max_voices: usize,
    next_voice_id: u64,
    stages: [GainStage; GainTarget::COUNT],
    mic_present: SmoothedGain,
    chains: [InsertChain; 3],
    out_limiter: LookaheadLimiter,
    mon_limiter: LookaheadLimiter,
    mic: Vec<f32>,
    mic_dry: Vec<f32>,
    /// MicToMonitor taps the processed mic instead of the dry one.
    monitor_wet: bool,
    clips_mic: [Vec<f32>; 2],
    clips_mon: [Vec<f32>; 2],
    bus: [Vec<f32>; 2],
    mon: [Vec<f32>; 2],
    meter: MeterWriter,
    shared: Arc<Shared>,
    frame_clock: u64,
}

impl std::fmt::Debug for EngineRt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineRt")
            .field("frame_clock", &self.frame_clock)
            .field("active_voices", &self.active_voices())
            .finish_non_exhaustive()
    }
}

/// Pushes a value onto the garbage queue, parking or (as a last resort) leaking it when full.
/// Never frees memory.
fn push_garbage(
    tx: &mut rtrb::Producer<Garbage>,
    pending: &mut Vec<Garbage>,
    shared: &Shared,
    g: Garbage,
) {
    match tx.push(g) {
        Ok(()) => {}
        Err(rtrb::PushError::Full(g)) => {
            if pending.len() < pending.capacity() {
                pending.push(g);
            } else {
                shared.leaked.fetch_add(1, Ordering::Relaxed);
                std::mem::forget(g);
            }
        }
    }
}

impl EngineRt {
    /// Number of voices currently producing sound (including fading ones).
    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| !v.is_free()).count()
    }

    /// Mic-to-virtual-mic latency in frames.
    pub fn latency_frames(&self) -> u32 {
        self.chains[ChainId::MicPre as usize].latency()
            + self.chains[ChainId::MicBus as usize].latency()
            + self.out_limiter.latency()
    }

    fn publish_latency(&self) {
        self.shared
            .latency
            .store(self.latency_frames(), Ordering::Relaxed);
    }

    fn emit(&mut self, e: Event) {
        if self.ev_tx.push(e).is_err() {
            self.shared.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn garbage(&mut self, g: Garbage) {
        push_garbage(
            &mut self.garbage_tx,
            &mut self.pending_garbage,
            &self.shared,
            g,
        );
    }

    fn flush_pending_garbage(&mut self) {
        while let Some(g) = self.pending_garbage.pop() {
            match self.garbage_tx.push(g) {
                Ok(()) => {}
                Err(rtrb::PushError::Full(g)) => {
                    self.pending_garbage.push(g);
                    break;
                }
            }
        }
    }

    /// Processes one host block. Real-time safe: no allocation, locking or blocking.
    pub fn process(&mut self, io: EngineIo<'_>) {
        #[cfg(feature = "rt-check")]
        {
            assert_no_alloc::assert_no_alloc(|| self.process_inner(io))
        }
        #[cfg(not(feature = "rt-check"))]
        {
            self.process_inner(io)
        }
    }

    fn process_inner(&mut self, io: EngineIo<'_>) {
        let EngineIo {
            mic,
            out_mic: [oml, omr],
            out_monitor: [onl, onr],
        } = io;
        let frames = oml.len().min(omr.len()).min(onl.len()).min(onr.len());
        let mic = mic.map(|m| &m[..m.len().min(frames)]);

        if !self.pending_garbage.is_empty() {
            self.flush_pending_garbage();
        }
        self.drain_commands();

        let mut off = 0;
        while off < frames {
            let n = (frames - off).min(MAX_BLOCK);
            let mic_chunk = mic.and_then(|m| {
                if m.len() >= off + n {
                    Some(&m[off..off + n])
                } else {
                    None
                }
            });
            self.process_chunk(
                mic_chunk,
                n,
                [&mut oml[off..off + n], &mut omr[off..off + n]],
                [&mut onl[off..off + n], &mut onr[off..off + n]],
            );
            off += n;
        }
    }

    fn drain_commands(&mut self) {
        let mut latency_dirty = false;
        for _ in 0..MAX_COMMANDS_PER_BLOCK {
            let Ok(cmd) = self.cmd_rx.pop() else { break };
            match cmd {
                Command::Play {
                    key,
                    playback,
                    source,
                    gain,
                    retrigger,
                    route,
                } => self.play(key, playback, source, gain, retrigger, route),
                Command::Playback { playback, op } => {
                    if playback != 0
                        && let Some(v) = self
                            .voices
                            .iter_mut()
                            .find(|v| !v.is_free() && v.playback == playback)
                    {
                        v.apply(op);
                    }
                }
                Command::Stop { key } => {
                    for v in self
                        .voices
                        .iter_mut()
                        .filter(|v| v.is_live() && v.key == key)
                    {
                        v.stop(STOP_FADE_FRAMES);
                    }
                }
                Command::StopAll => {
                    for v in self.voices.iter_mut() {
                        v.stop(STOP_FADE_FRAMES);
                    }
                }
                Command::SetGain {
                    target,
                    linear,
                    ramp_frames,
                } => {
                    let lin = if linear.is_finite() {
                        linear.max(0.0)
                    } else {
                        0.0
                    };
                    self.stages[target as usize].level.set(lin, ramp_frames);
                }
                Command::SetMute { target, muted } => {
                    self.stages[target as usize]
                        .mute
                        .set(if muted { 0.0 } else { 1.0 }, MUTE_RAMP_FRAMES);
                }
                Command::SetMicPresent(present) => {
                    self.mic_present
                        .set(if present { 1.0 } else { 0.0 }, MUTE_RAMP_FRAMES);
                }
                Command::InsertSwap {
                    chain,
                    slot,
                    processor,
                } => {
                    let (gtx, pend, shared) = (
                        &mut self.garbage_tx,
                        &mut self.pending_garbage,
                        &*self.shared,
                    );
                    self.chains[chain as usize].swap(slot as usize, processor, &mut |p| {
                        push_garbage(gtx, pend, shared, Garbage::Processor(p))
                    });
                    latency_dirty = true;
                }
                Command::SetParam {
                    chain,
                    slot,
                    param,
                    value,
                } => {
                    self.chains[chain as usize].set_param(slot as usize, param, value);
                }
                Command::SetBypass {
                    chain,
                    slot,
                    bypass,
                } => {
                    self.chains[chain as usize].set_bypass(slot as usize, bypass);
                    latency_dirty = true;
                }
                Command::SetMonitorTapWet(w) => self.monitor_wet = w,
            }
        }
        if latency_dirty {
            self.publish_latency();
        }
    }

    fn play(
        &mut self,
        key: VoiceKey,
        playback: PlaybackId,
        source: Source,
        gain: f32,
        retrigger: Retrigger,
        route: Route,
    ) {
        let already = self.voices.iter().any(|v| v.is_live() && v.key == key);
        match retrigger {
            Retrigger::Restart => {
                for v in self
                    .voices
                    .iter_mut()
                    .filter(|v| v.is_live() && v.key == key)
                {
                    v.stop(STOP_FADE_FRAMES);
                }
            }
            Retrigger::Overlap => {}
            Retrigger::Toggle => {
                if already {
                    for v in self
                        .voices
                        .iter_mut()
                        .filter(|v| v.is_live() && v.key == key)
                    {
                        v.stop(STOP_FADE_FRAMES);
                    }
                    self.garbage(source.into());
                    return;
                }
            }
        }

        // Without a free slot the request is dropped (stealing would not make room in time).
        if !self.voices.iter().any(|v| v.is_free()) {
            self.emit(Event::VoiceDropped { key, playback });
            self.garbage(source.into());
            return;
        }

        // Steal the oldest live voice if the polyphony limit is reached.
        let live = self.voices.iter().filter(|v| v.is_live()).count();
        if live >= self.max_voices
            && let Some(oldest) = self
                .voices
                .iter_mut()
                .filter(|v| v.is_live())
                .min_by_key(|v| v.id)
        {
            oldest.stop(STEAL_FADE_FRAMES);
            let (k, id, p) = (oldest.key, oldest.id, oldest.playback);
            self.emit(Event::VoiceStolen {
                key: k,
                voice: id,
                playback: p,
            });
        }

        let Some(slot) = self.voices.iter_mut().find(|v| v.is_free()) else {
            self.emit(Event::VoiceDropped { key, playback });
            self.garbage(source.into());
            return;
        };
        let id = self.next_voice_id;
        self.next_voice_id += 1;
        let gain = if gain.is_finite() { gain.max(0.0) } else { 0.0 };
        slot.start(key, id, playback, source, gain, route);
        self.emit(Event::VoiceStarted {
            key,
            voice: id,
            playback,
        });
    }

    /// Frees a voice that finished and reports it.
    fn voice_finished(&mut self, i: usize) {
        let v = &mut self.voices[i];
        let (key, id, playback) = (v.key, v.id, v.playback);
        if let Some(g) = v.take_garbage() {
            self.garbage(g);
        }
        self.emit(Event::VoiceEnded {
            key,
            voice: id,
            playback,
        });
    }

    fn process_chunk(
        &mut self,
        mic_in: Option<&[f32]>,
        n: usize,
        out_mic: [&mut [f32]; 2],
        out_mon: [&mut [f32]; 2],
    ) {
        // 1. microphone strip
        let mic = &mut self.mic[..n];
        match mic_in {
            Some(m) => mic.copy_from_slice(m),
            None => mic.fill(0.0),
        }
        self.mic_present.apply(mic);
        self.stages[GainTarget::MicIn as usize].apply(mic);
        self.mic_dry[..n].copy_from_slice(mic);

        let ctx = ProcessContext {
            frames: n,
            frame_clock: self.frame_clock,
            sidechain: None,
        };
        {
            let (gtx, pend, shared) = (
                &mut self.garbage_tx,
                &mut self.pending_garbage,
                &*self.shared,
            );
            let mut sink = |p| push_garbage(gtx, pend, shared, Garbage::Processor(p));
            let mut chans: [&mut [f32]; 1] = [&mut self.mic[..n]];
            self.chains[ChainId::MicPre as usize].process(&mut chans, n, &ctx, &mut sink);
        }
        self.meter.record(
            &self.shared.meters,
            MeterId::Mic,
            &self.mic[..n],
            &self.mic[..n],
        );

        // 2. voices
        for b in self.clips_mic.iter_mut().chain(self.clips_mon.iter_mut()) {
            b[..n].fill(0.0);
        }
        for i in 0..self.voices.len() {
            if self.voices[i].is_free() {
                continue;
            }
            let [cml, cmr] = &mut self.clips_mic;
            let [cnl, cnr] = &mut self.clips_mon;
            let status = self.voices[i].render(
                n,
                [&mut cml[..n], &mut cmr[..n]],
                [&mut cnl[..n], &mut cnr[..n]],
            );
            if status == VoiceStatus::Finished {
                self.voice_finished(i);
            }
        }

        // 3. virtual mic bus
        {
            let [cml, cmr] = &mut self.clips_mic;
            self.stages[GainTarget::ClipsToMic as usize].apply_stereo(&mut cml[..n], &mut cmr[..n]);
            self.meter
                .record(&self.shared.meters, MeterId::Clips, &cml[..n], &cmr[..n]);
            let [bl, br] = &mut self.bus;
            for i in 0..n {
                let m = self.mic[i];
                bl[i] = m + cml[i];
                br[i] = m + cmr[i];
            }
        }
        {
            let (gtx, pend, shared) = (
                &mut self.garbage_tx,
                &mut self.pending_garbage,
                &*self.shared,
            );
            let mut sink = |p| push_garbage(gtx, pend, shared, Garbage::Processor(p));
            let ctx = ProcessContext {
                sidechain: Some(&self.mic_dry[..n]),
                ..ctx
            };
            let [bl, br] = &mut self.bus;
            let mut chans: [&mut [f32]; 2] = [&mut bl[..n], &mut br[..n]];
            self.chains[ChainId::MicBus as usize].process(&mut chans, n, &ctx, &mut sink);
            let [l, r] = chans;
            self.stages[GainTarget::Master as usize].apply_stereo(l, r);
            let mut chans: [&mut [f32]; 2] = [l, r];
            self.out_limiter.process(&mut chans, n);
        }
        let min_gain = self.out_limiter.take_min_gain();
        self.meter.record_limiter(&self.shared.meters, min_gain);
        self.meter.record(
            &self.shared.meters,
            MeterId::Output,
            &self.bus[0][..n],
            &self.bus[1][..n],
        );
        let [oml, omr] = out_mic;
        oml.copy_from_slice(&self.bus[0][..n]);
        omr.copy_from_slice(&self.bus[1][..n]);

        // 4. monitor bus
        {
            let [cnl, cnr] = &mut self.clips_mon;
            let [ml, mr] = &mut self.mon;
            ml[..n].fill(0.0);
            mr[..n].fill(0.0);
            self.stages[GainTarget::ClipsToMonitor as usize].mix_into_stereo(
                [&cnl[..n], &cnr[..n]],
                [&mut ml[..n], &mut mr[..n]],
                n,
            );
            let tap = if self.monitor_wet {
                &self.mic[..n]
            } else {
                &self.mic_dry[..n]
            };
            self.stages[GainTarget::MicToMonitor as usize].mix_into_stereo(
                [tap, tap],
                [&mut ml[..n], &mut mr[..n]],
                n,
            );
        }
        {
            let (gtx, pend, shared) = (
                &mut self.garbage_tx,
                &mut self.pending_garbage,
                &*self.shared,
            );
            let mut sink = |p| push_garbage(gtx, pend, shared, Garbage::Processor(p));
            let ctx = ProcessContext {
                sidechain: Some(&self.mic_dry[..n]),
                ..ctx
            };
            let [ml, mr] = &mut self.mon;
            let mut chans: [&mut [f32]; 2] = [&mut ml[..n], &mut mr[..n]];
            self.chains[ChainId::MonitorBus as usize].process(&mut chans, n, &ctx, &mut sink);
            let [l, r] = chans;
            self.stages[GainTarget::MonitorMaster as usize].apply_stereo(l, r);
            let mut chans: [&mut [f32]; 2] = [l, r];
            self.mon_limiter.process(&mut chans, n);
        }
        self.meter.record(
            &self.shared.meters,
            MeterId::Monitor,
            &self.mon[0][..n],
            &self.mon[1][..n],
        );
        let [onl, onr] = out_mon;
        onl.copy_from_slice(&self.mon[0][..n]);
        onr.copy_from_slice(&self.mon[1][..n]);

        self.frame_clock += n as u64;
    }
}

/// Converts milliseconds into a ramp length for [`Command::SetGain`].
pub fn ramp_frames(ms: f32) -> u32 {
    ms_to_frames(ms)
}
