//! The mixer engine: a real-time half ([`EngineRt`]) and a control half ([`EngineController`]).
//!
//! ```text
//!  mic ─ presence ─────────▶ ┌──────────────────────────┐ ─ Mico Mic ─ limiter ─▶ virtual mic
//!  voices ─ board slots ───▶ │  the patch (graph.rs:    │
//!  applications ───────────▶ │  lanes, sums, gain slots)│ ─ Output ─ limiter ─▶ monitor
//!                            └──────────────────────────┘
//! ```
//!
//! Every level, pan and on/off state is a node's gain slot ([`Command::SetSlot`]), ramped by
//! the engine. A new graph arrives with [`Command::SetGraph`]: for [`GRAPH_XFADE_FRAMES`] the
//! old and the new graph run side by side and their outputs are crossfaded, then the old one
//! goes back as garbage. The limiters sit outside the graph and never restart.

mod command;
pub mod graph;
mod voice;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub use command::{Command, Event, Garbage, PlaybackId, PlaybackOp, Retrigger, Source, VoiceKey};
pub use voice::{
    FADE_IN_FRAMES, GAIN_RAMP_FRAMES, PAUSE_FADE_FRAMES, SEEK_FADE_FRAMES, STEAL_FADE_FRAMES,
    STOP_FADE_FRAMES,
};

use crate::dsp::meter::MeterWriter;
use crate::dsp::{
    LimiterConfig, LookaheadLimiter, MeterBank, MeterId, MeterSnapshot, SmoothedGain,
};
use crate::fx::{ProcessConfig, ProcessContext, Processor};
use crate::{ENGINE_RATE, MAX_BLOCK, ms_to_frames};
use graph::{CompiledGraph, GraphMeters, LaneTable, MAX_BOARDS, MAX_GAIN_SLOTS, Slots, Sources};
use voice::{PlayheadCell, Voice, VoiceStatus};

/// Crossfade between two routing graphs (10 ms).
pub const GRAPH_XFADE_FRAMES: u32 = 480;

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
    /// The patch that plays until the first [`Command::SetGraph`] (all its gain slots at
    /// unity, plugins as wires).
    pub patch: mico_graph::Graph,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_voices: 32,
            reserve_voices: 16,
            command_capacity: 256,
            event_capacity: 256,
            garbage_capacity: 256,
            limiter: LimiterConfig::default(),
            patch: mico_graph::default_graph(),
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
    let default = graph::compile(&cfg.patch, &[], &Slots::for_graph(&cfg.patch))
        .expect("the initial patch compiles");
    let graph_meters = default.meters.clone();
    let rt = EngineRt {
        cmd_rx,
        ev_tx,
        garbage_tx,
        pending_garbage: Vec::with_capacity(cfg.garbage_capacity),
        voices: cells.into_iter().map(Voice::new).collect(),
        max_voices: cfg.max_voices,
        next_voice_id: 1,
        gains: (0..MAX_GAIN_SLOTS)
            .map(|_| [SmoothedGain::new(1.0), SmoothedGain::new(1.0)])
            .collect(),
        mic_present: SmoothedGain::new(1.0),
        graph: Box::new(default),
        fading: None,
        fade_pos: 0,
        next_graph: None,
        lanes: LaneTable::new(),
        out_limiter: LookaheadLimiter::new(2, cfg.limiter),
        mon_limiter: LookaheadLimiter::new(2, cfg.limiter),
        mic: buf(),
        boards: (0..MAX_BOARDS).map(|_| [buf(), buf()]).collect(),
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
        graph_meters,
    };
    (ctl, rt)
}

/// Control-thread half of the engine.
pub struct EngineController {
    cmd_tx: rtrb::Producer<Command>,
    ev_rx: rtrb::Consumer<Event>,
    garbage_rx: rtrb::Consumer<Garbage>,
    shared: Arc<Shared>,
    graph_meters: Arc<GraphMeters>,
}

impl std::fmt::Debug for EngineController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineController").finish_non_exhaustive()
    }
}

impl EngineController {
    /// Queues a command. Returns it back if the queue is full.
    pub fn send(&mut self, cmd: Command) -> Result<(), Command> {
        let graph_meters = match &cmd {
            Command::SetGraph(graph) => Some(graph.meters.clone()),
            _ => None,
        };
        self.cmd_tx
            .push(cmd)
            .map_err(|rtrb::PushError::Full(c)| c)?;
        if let Some(meters) = graph_meters {
            self.graph_meters = meters;
        }
        Ok(())
    }

    /// Free space in the command queue.
    pub fn command_slots(&self) -> usize {
        self.cmd_tx.slots()
    }

    /// Queues a switch to `graph` (crossfaded).
    pub fn set_graph(&mut self, graph: CompiledGraph) -> Result<(), Command> {
        self.send(Command::SetGraph(Box::new(graph)))
    }

    /// Prepares `processor` for a stereo lane and queues it into lane slot `slot` (None
    /// empties the slot).
    pub fn set_lane(
        &mut self,
        slot: u8,
        mut processor: Option<Box<dyn Processor>>,
    ) -> Result<(), Command> {
        if let Some(p) = processor.as_mut() {
            p.prepare(&ProcessConfig {
                sample_rate: ENGINE_RATE,
                max_block: MAX_BLOCK,
                channels: 2,
            });
        }
        self.send(Command::SetLane { slot, processor })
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

    /// Reads the summed signal at each Mix node by its routing ID.
    pub fn mix_meters(&self) -> impl Iterator<Item = (&str, crate::dsp::MeterReading)> {
        self.graph_meters
            .outputs
            .iter()
            .map(|(id, bank)| (id.as_str(), bank.read().output))
    }

    /// Reads each input's contribution to its mix, after cable gain and delay compensation.
    pub fn mix_input_meters(&self) -> impl Iterator<Item = (&str, crate::dsp::MeterReading)> {
        self.graph_meters
            .inputs
            .iter()
            .map(|(id, bank)| (id.as_str(), bank.read().output))
    }

    /// The latest samples into each Meter node, by node id.
    pub fn scopes(&self) -> impl Iterator<Item = (&str, &crate::dsp::scope::Scope)> {
        self.graph_meters
            .scopes
            .iter()
            .map(|(id, scope)| (id.as_str(), scope))
    }

    pub fn port_meters(
        &self,
    ) -> impl Iterator<Item = (&mico_graph::Endpoint, crate::dsp::MeterReading)> {
        self.graph_meters
            .ports
            .iter()
            .map(|(port, bank)| (port, bank.read().output))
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
    /// Gain slots: every node's level, pan and on/off state (left, right).
    gains: Vec<[SmoothedGain; 2]>,
    mic_present: SmoothedGain,
    /// The routing graph that is playing (fading in while `fading` is set).
    graph: Box<CompiledGraph>,
    /// The graph being faded out.
    fading: Option<Box<CompiledGraph>>,
    /// Frames of the crossfade done.
    fade_pos: u32,
    /// A graph that arrived during a crossfade; it starts when that one ends.
    next_graph: Option<Box<CompiledGraph>>,
    lanes: LaneTable,
    out_limiter: LookaheadLimiter,
    mon_limiter: LookaheadLimiter,
    mic: Vec<f32>,
    /// Each board slot's clips this block.
    boards: Vec<[Vec<f32>; 2]>,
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

/// Audio captured from one playback stream for an application source.
pub struct ApplicationAudio<'a> {
    pub application: &'a str,
    pub interleaved: &'a [f32],
}

impl EngineRt {
    /// Number of voices currently producing sound (including fading ones).
    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| !v.is_free()).count()
    }

    /// Mic-to-virtual-mic latency in frames (graph, as of the last block, plus limiter).
    pub fn latency_frames(&self) -> u32 {
        self.graph.latency() + self.out_limiter.latency()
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
        self.process_with_applications(io, &[]);
    }

    pub fn process_with_applications(
        &mut self,
        io: EngineIo<'_>,
        applications: &[Option<ApplicationAudio<'_>>],
    ) {
        #[cfg(feature = "rt-check")]
        {
            assert_no_alloc::assert_no_alloc(|| self.process_inner(io, applications))
        }
        #[cfg(not(feature = "rt-check"))]
        {
            self.process_inner(io, applications)
        }
    }

    fn process_inner(&mut self, io: EngineIo<'_>, applications: &[Option<ApplicationAudio<'_>>]) {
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
            // a crossfade ends on a chunk boundary, so what follows does not depend on the
            // host's block size
            let fade_left = match self.fading {
                Some(_) => (GRAPH_XFADE_FRAMES - self.fade_pos) as usize,
                None => usize::MAX,
            };
            let n = (frames - off).min(MAX_BLOCK).min(fade_left.max(1));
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
                applications,
                off,
            );
            off += n;
        }
    }

    fn drain_commands(&mut self) {
        for _ in 0..MAX_COMMANDS_PER_BLOCK {
            let Ok(cmd) = self.cmd_rx.pop() else { break };
            match cmd {
                Command::Play {
                    key,
                    playback,
                    source,
                    gain,
                    retrigger,
                    board,
                } => self.play(key, playback, source, gain, retrigger, board),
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
                Command::SetSlot {
                    slot,
                    gains,
                    ramp_frames,
                } => {
                    if let Some(s) = self.gains.get_mut(usize::from(slot)) {
                        for (g, v) in s.iter_mut().zip(gains) {
                            let lin = if v.is_finite() { v.max(0.0) } else { 0.0 };
                            g.set(lin, ramp_frames);
                        }
                    }
                }
                Command::SetMicPresent(present) => {
                    self.mic_present
                        .set(if present { 1.0 } else { 0.0 }, MUTE_RAMP_FRAMES);
                }
                Command::SetGraph(g) => {
                    if self.fading.is_some() {
                        // starts when the running crossfade ends
                        if let Some(old) = self.next_graph.replace(g) {
                            self.garbage(Garbage::Graph(old));
                        }
                    } else {
                        self.start_graph(g);
                    }
                }
                Command::SetLane { slot, processor } => {
                    if let Some(old) = self.lanes.set(slot as usize, processor) {
                        self.garbage(Garbage::Processor(old));
                    }
                }
            }
        }
    }

    fn play(
        &mut self,
        key: VoiceKey,
        playback: PlaybackId,
        source: Source,
        gain: f32,
        retrigger: Retrigger,
        board: u8,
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
        slot.start(key, id, playback, source, gain, board);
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

    /// Starts the crossfade from the current graph to `g`.
    fn start_graph(&mut self, g: Box<CompiledGraph>) {
        // Lanes that did not run in the previous graph must start clean.
        let fresh = g.lane_mask() & !self.graph.lane_mask();
        for k in 0..graph::MAX_LANES {
            if fresh & (1 << k) != 0 {
                self.lanes.reset(k);
            }
        }
        let old = std::mem::replace(&mut self.graph, g);
        self.fading = Some(old);
        self.fade_pos = 0;
    }

    fn process_chunk(
        &mut self,
        mic_in: Option<&[f32]>,
        n: usize,
        out_mic: [&mut [f32]; 2],
        out_mon: [&mut [f32]; 2],
        applications: &[Option<ApplicationAudio<'_>>],
        application_offset: usize,
    ) {
        // 1. microphone (its level is the Microphone node's gain slot)
        let mic = &mut self.mic[..n];
        match mic_in {
            Some(m) => mic.copy_from_slice(m),
            None => mic.fill(0.0),
        }
        self.mic_present.apply(mic);
        self.meter.record(
            &self.shared.meters,
            MeterId::Mic,
            &self.mic[..n],
            &self.mic[..n],
        );

        // 2. voices into their boards
        for [l, r] in self.boards.iter_mut() {
            l[..n].fill(0.0);
            r[..n].fill(0.0);
        }
        for i in 0..self.voices.len() {
            if self.voices[i].is_free() {
                continue;
            }
            let board = usize::from(self.voices[i].board).min(MAX_BOARDS - 1);
            let [bl, br] = &mut self.boards[board];
            let status = self.voices[i].render(n, [&mut bl[..n], &mut br[..n]]);
            if status == VoiceStatus::Finished {
                self.voice_finished(i);
            }
        }
        {
            // every clip, before board levels
            let [sl, sr] = &mut self.bus;
            sl[..n].fill(0.0);
            sr[..n].fill(0.0);
            for [l, r] in &self.boards {
                for i in 0..n {
                    sl[i] += l[i];
                    sr[i] += r[i];
                }
            }
            self.meter
                .record(&self.shared.meters, MeterId::Clips, &sl[..n], &sr[..n]);
        }

        // 3. the patch (and the one fading out), with the gain slots as of this block
        let ctx = ProcessContext {
            frames: n,
            frame_clock: self.frame_clock,
            sidechain: None,
            routed_sidechain: None,
        };
        let src = Sources {
            mic: &self.mic[..n],
            boards: &self.boards,
            applications,
            application_offset,
            gains: &self.gains,
        };
        self.lanes.new_block();
        self.graph.run(&src, &mut self.lanes, n, &ctx);
        {
            let g = &self.graph;
            let [bl, br] = &mut self.bus;
            let [ml, mr] = &mut self.mon;
            match self.fading.as_mut() {
                None => {
                    bl[..n].copy_from_slice(&g.call_out[0][..n]);
                    br[..n].copy_from_slice(&g.call_out[1][..n]);
                    ml[..n].copy_from_slice(&g.headphones_out[0][..n]);
                    mr[..n].copy_from_slice(&g.headphones_out[1][..n]);
                }
                Some(old) => {
                    old.run(&src, &mut self.lanes, n, &ctx);
                    let step = 1.0 / GRAPH_XFADE_FRAMES as f32;
                    for i in 0..n {
                        let t = ((self.fade_pos as usize + i + 1) as f32 * step).min(1.0);
                        let mix = |new: f32, old: f32| old + (new - old) * t;
                        bl[i] = mix(g.call_out[0][i], old.call_out[0][i]);
                        br[i] = mix(g.call_out[1][i], old.call_out[1][i]);
                        ml[i] = mix(g.headphones_out[0][i], old.headphones_out[0][i]);
                        mr[i] = mix(g.headphones_out[1][i], old.headphones_out[1][i]);
                    }
                    self.fade_pos = (self.fade_pos + n as u32).min(GRAPH_XFADE_FRAMES);
                }
            }
        }
        for slot in &mut self.gains {
            for g in slot {
                g.skip(n);
            }
        }
        if self.fade_pos >= GRAPH_XFADE_FRAMES
            && let Some(old) = self.fading.take()
        {
            self.garbage(Garbage::Graph(old));
            if let Some(next) = self.next_graph.take() {
                self.start_graph(next);
            }
        }

        // 4. Mico Mic: limiter
        {
            let [l, r] = &mut self.bus;
            let mut chans: [&mut [f32]; 2] = [&mut l[..n], &mut r[..n]];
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

        // 5. headphones: limiter
        {
            let [l, r] = &mut self.mon;
            let mut chans: [&mut [f32]; 2] = [&mut l[..n], &mut r[..n]];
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

        self.publish_latency();
        self.frame_clock += n as u64;
    }
}

/// Converts milliseconds into a ramp length for [`Command::SetGain`].
pub fn ramp_frames(ms: f32) -> u32 {
    ms_to_frames(ms)
}
