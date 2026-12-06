//! Clip playback voices: one per playback instance.
//!
//! A voice plays a preloaded clip ([`Source::Clip`]) or a stream fed from disk
//! ([`Source::Stream`]). Its transport (pause, seek, loop, gain, route) is changed by
//! [`PlaybackOp`]s; every change that would jump the waveform fades out first and in again,
//! so nothing clicks. After each block the voice publishes its playhead to a lock-free cell
//! the control thread reads ([`super::Playhead`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::command::{Garbage, PlaybackId, PlaybackOp, Route, Source, VoiceKey};
use crate::dsp::SmoothedGain;
use crate::stream::Head;

/// Fade applied when a clip starts on a non-zero sample.
pub const FADE_IN_FRAMES: u32 = 240; // 5 ms
/// Fade applied when a clip is stopped.
pub const STOP_FADE_FRAMES: u32 = 480; // 10 ms
/// Fade applied when a voice is stolen for a new one.
pub const STEAL_FADE_FRAMES: u32 = 96; // 2 ms
/// Fade out and in again around a pause or resume.
pub const PAUSE_FADE_FRAMES: u32 = 240; // 5 ms
/// Fade out before a seek jumps, and in after it.
pub const SEEK_FADE_FRAMES: u32 = 240; // 5 ms
/// Ramp of per-instance gain and route changes.
pub const GAIN_RAMP_FRAMES: u32 = 960; // 20 ms

/// Samples below this magnitude count as silence when deciding whether to fade in.
const CLICK_THRESHOLD: f32 = 1e-4;

pub(crate) const FLAG_PAUSED: u32 = 1;
pub(crate) const FLAG_BUFFERING: u32 = 2;
pub(crate) const FLAG_STOPPING: u32 = 4;
pub(crate) const FLAG_LOOPING: u32 = 8;

/// Where a voice slot publishes its playhead for the control thread.
#[derive(Debug, Default)]
pub(crate) struct PlayheadCell {
    /// 0 while the slot is free.
    pub playback: AtomicU64,
    pub frames: AtomicU64,
    pub flags: AtomicU32,
    pub underruns: AtomicU32,
}

#[derive(Debug)]
pub(crate) struct Voice {
    pub source: Option<Source>,
    pub key: VoiceKey,
    /// Engine-assigned, increasing: the oldest voice is stolen first.
    pub id: u64,
    pub playback: PlaybackId,
    /// Next source frame to play.
    pos: u64,
    /// Base gain: normalisation (fixed for the instance).
    norm: f32,
    /// User gain of this instance (linear, smoothed).
    gain: SmoothedGain,
    to_mic: SmoothedGain,
    to_mon: SmoothedGain,
    /// Envelope for de-click fades (start, stop, pause, seek, underrun recovery).
    env: SmoothedGain,
    pub stopping: bool,
    paused: bool,
    looping: bool,
    /// Jump here once the envelope reached silence.
    pending_seek: Option<u64>,
    /// A stream ran dry while playing.
    buffering: bool,
    /// Waiting for the first chunk of a new stream request (start or seek): an empty ring is
    /// expected, not an underrun.
    awaiting: bool,
    underruns: u32,
    cell: Arc<PlayheadCell>,
}

impl Voice {
    pub fn new(cell: Arc<PlayheadCell>) -> Self {
        Self {
            source: None,
            key: VoiceKey(0),
            id: 0,
            playback: 0,
            pos: 0,
            norm: 1.0,
            gain: SmoothedGain::new(1.0),
            to_mic: SmoothedGain::new(1.0),
            to_mon: SmoothedGain::new(1.0),
            env: SmoothedGain::new(1.0),
            stopping: false,
            paused: false,
            looping: false,
            pending_seek: None,
            buffering: false,
            awaiting: false,
            underruns: 0,
            cell,
        }
    }
}

/// Result of rendering a voice for one block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VoiceStatus {
    Playing,
    Finished,
}

fn route_gains(r: Route) -> (f32, f32) {
    (
        if r.mic { 1.0 } else { 0.0 },
        if r.monitor { 1.0 } else { 0.0 },
    )
}

impl Voice {
    #[inline]
    pub fn is_free(&self) -> bool {
        self.source.is_none()
    }

    /// Whether the voice is playing and not on its way out.
    #[inline]
    pub fn is_live(&self) -> bool {
        self.source.is_some() && !self.stopping
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        key: VoiceKey,
        id: u64,
        playback: PlaybackId,
        source: Source,
        gain: f32,
        route: Route,
    ) {
        self.env = SmoothedGain::new(1.0);
        match &source {
            Source::Clip(clip) => {
                let first = clip.left.first().copied().unwrap_or(0.0).abs()
                    + clip.right.first().copied().unwrap_or(0.0).abs();
                if first > CLICK_THRESHOLD {
                    self.env.set_now(0.0);
                    self.env.set(1.0, FADE_IN_FRAMES);
                }
                self.norm = clip.norm_gain;
                self.awaiting = false;
            }
            Source::Stream(s) => {
                // the first samples are unknown yet: always fade in
                self.env.set_now(0.0);
                self.env.set(1.0, FADE_IN_FRAMES);
                self.norm = s.norm_gain;
                s.set_looping(false);
                self.awaiting = true;
            }
        }
        self.gain = SmoothedGain::new(gain);
        let (m, n) = route_gains(route);
        self.to_mic = SmoothedGain::new(m);
        self.to_mon = SmoothedGain::new(n);
        self.source = Some(source);
        self.key = key;
        self.id = id;
        self.playback = playback;
        self.pos = 0;
        self.stopping = false;
        self.paused = false;
        self.looping = false;
        self.pending_seek = None;
        self.buffering = false;
        self.underruns = 0;
        self.publish();
    }

    pub fn stop(&mut self, fade: u32) {
        if self.source.is_some() && !self.stopping {
            self.stopping = true;
            self.env.set(0.0, fade);
        }
    }

    /// Frames in the source.
    fn frames(&self) -> u64 {
        match &self.source {
            Some(Source::Clip(c)) => c.frames() as u64,
            Some(Source::Stream(s)) => s.frames,
            None => 0,
        }
    }

    /// Applies a transport change. Real-time safe.
    pub fn apply(&mut self, op: PlaybackOp) {
        if self.source.is_none() {
            return;
        }
        match op {
            PlaybackOp::Pause => {
                if !self.paused && !self.stopping {
                    self.paused = true;
                    self.env.set(0.0, PAUSE_FADE_FRAMES);
                }
            }
            PlaybackOp::Resume => {
                if self.paused && !self.stopping {
                    self.paused = false;
                    if self.pending_seek.is_none() {
                        self.env.set(1.0, PAUSE_FADE_FRAMES);
                    }
                }
            }
            PlaybackOp::Seek { frame } => {
                if self.stopping {
                    return;
                }
                let frame = frame.min(self.frames());
                if self.silent() {
                    self.jump(frame);
                    if !self.paused {
                        self.env.set(1.0, SEEK_FADE_FRAMES);
                    }
                } else {
                    self.pending_seek = Some(frame);
                    if self.env.target() > 0.0 {
                        self.env.set(0.0, SEEK_FADE_FRAMES);
                    }
                }
            }
            PlaybackOp::Loop(on) => {
                self.looping = on;
                if let Some(Source::Stream(s)) = &self.source {
                    s.set_looping(on);
                }
            }
            PlaybackOp::Gain { linear } => {
                let g = if linear.is_finite() {
                    linear.max(0.0)
                } else {
                    0.0
                };
                self.gain.set(g, GAIN_RAMP_FRAMES);
            }
            PlaybackOp::Route(r) => {
                let (m, n) = route_gains(r);
                self.to_mic.set(m, GAIN_RAMP_FRAMES);
                self.to_mon.set(n, GAIN_RAMP_FRAMES);
            }
            PlaybackOp::Stop => self.stop(STOP_FADE_FRAMES),
        }
        self.publish();
    }

    /// The envelope rests at zero.
    #[inline]
    fn silent(&self) -> bool {
        self.env.current() == 0.0 && !self.env.is_ramping()
    }

    fn jump(&mut self, frame: u64) {
        self.pos = frame;
        self.buffering = false;
        if let Some(Source::Stream(s)) = &mut self.source {
            s.seek(frame);
            self.awaiting = true;
        }
    }

    /// The playhead shown to users: a pending seek counts as done.
    fn playhead(&self) -> u64 {
        self.pending_seek.unwrap_or(self.pos)
    }

    fn publish(&self) {
        let c = &self.cell;
        let mut flags = 0;
        if self.paused {
            flags |= FLAG_PAUSED;
        }
        if self.buffering || self.awaiting && !self.paused {
            flags |= FLAG_BUFFERING;
        }
        if self.stopping {
            flags |= FLAG_STOPPING;
        }
        if self.looping {
            flags |= FLAG_LOOPING;
        }
        c.frames.store(self.playhead(), Ordering::Relaxed);
        c.flags.store(flags, Ordering::Relaxed);
        c.underruns.store(self.underruns, Ordering::Relaxed);
        c.playback.store(self.playback, Ordering::Release);
    }

    /// Frees the slot: returns what the control thread must drop.
    pub fn take_garbage(&mut self) -> Option<Garbage> {
        self.cell.playback.store(0, Ordering::Release);
        match self.source.take()? {
            Source::Clip(c) => Some(Garbage::Clip(c)),
            Source::Stream(s) => {
                s.close();
                Some(Garbage::Stream(s))
            }
        }
    }

    /// Adds up to `frames` frames into the call (`mic`) and headphones (`mon`) buses.
    pub fn render(
        &mut self,
        frames: usize,
        mic: [&mut [f32]; 2],
        mon: [&mut [f32]; 2],
    ) -> VoiceStatus {
        if self.source.is_none() {
            return VoiceStatus::Finished;
        }
        let [ml, mr] = mic;
        let [nl, nr] = mon;
        let mut i = 0;
        let mut status = VoiceStatus::Playing;
        while i < frames {
            if self.silent() {
                if self.stopping {
                    status = VoiceStatus::Finished;
                    break;
                }
                if let Some(t) = self.pending_seek.take() {
                    self.jump(t);
                    if !self.paused {
                        self.env.set(1.0, SEEK_FADE_FRAMES);
                    }
                    continue;
                }
                if self.paused {
                    break;
                }
            }
            // what to play next
            let (start, left, right) = match self.source.as_mut().expect("checked above") {
                Source::Clip(c) => {
                    let p = self.pos as usize;
                    if p >= c.frames() {
                        if self.looping && c.frames() > 0 {
                            self.pos = 0;
                            continue;
                        }
                        status = VoiceStatus::Finished;
                        break;
                    }
                    (self.pos, &c.left[p..], &c.right_or_left()[p..])
                }
                Source::Stream(s) => match s.head() {
                    Head::Data { start, left, right } => {
                        if start < self.pos && !self.looping && !self.awaiting {
                            // the reader wrapped before looping was turned off
                            status = VoiceStatus::Finished;
                            break;
                        }
                        (start, left, right)
                    }
                    Head::End => {
                        if self.looping {
                            // the reader reached the end before looping was turned on
                            s.seek(0);
                            self.pos = 0;
                            self.awaiting = true;
                            continue;
                        }
                        status = VoiceStatus::Finished;
                        break;
                    }
                    Head::Empty => {
                        if self.env.target() == 0.0 {
                            // fading out anyway (stop, pause, seek): there is nothing left
                            // to fade, so finish the fade now
                            self.env.set_now(0.0);
                            if self.stopping || self.pending_seek.is_some() {
                                continue;
                            }
                            break;
                        }
                        if !self.awaiting && !self.buffering {
                            self.buffering = true;
                            self.underruns = self.underruns.saturating_add(1);
                        }
                        // silence for the rest of the block; fade in when audio returns
                        self.env.set_now(0.0);
                        self.env.set(1.0, FADE_IN_FRAMES);
                        break;
                    }
                },
            };
            if self.awaiting || self.buffering {
                self.awaiting = false;
                self.buffering = false;
            }
            let n = (frames - i).min(left.len());
            let fading_out = self.env.target() == 0.0 && self.env.is_ramping();
            let norm = self.norm;
            let mut k = 0;
            while k < n {
                let g = norm * self.gain.next_value() * self.env.next_value();
                let l = left[k] * g;
                let r = right[k] * g;
                let gm = self.to_mic.next_value();
                let gn = self.to_mon.next_value();
                ml[i + k] += l * gm;
                mr[i + k] += r * gm;
                nl[i + k] += l * gn;
                nr[i + k] += r * gn;
                k += 1;
                if fading_out && !self.env.is_ramping() {
                    break;
                }
            }
            if let Some(Source::Stream(s)) = self.source.as_mut() {
                s.advance(k);
            }
            self.pos = start + k as u64;
            i += k;
        }
        if status == VoiceStatus::Playing {
            self.publish();
        }
        status
    }
}
