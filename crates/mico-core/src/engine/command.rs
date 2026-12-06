//! Messages exchanged between the control thread and the real-time engine.

use std::sync::Arc;

use crate::clip::ClipData;
use crate::fx::{ChainId, ParamId, Processor};
use crate::stream::StreamSource;

/// Identifies one playback instance (assigned by the daemon, never reused while it runs).
/// `0` means "not tracked": such voices publish no playhead.
pub type PlaybackId = u64;

/// What a voice plays.
pub enum Source {
    /// Preloaded audio, shared by every instance of the clip.
    Clip(Arc<ClipData>),
    /// Audio streamed from disk for this instance only (long files).
    Stream(Box<StreamSource>),
}

impl From<Arc<ClipData>> for Source {
    fn from(c: Arc<ClipData>) -> Self {
        Source::Clip(c)
    }
}

impl From<StreamSource> for Source {
    fn from(s: StreamSource) -> Self {
        Source::Stream(Box::new(s))
    }
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::Clip(c) => f.debug_tuple("Clip").field(&c.id).finish(),
            Source::Stream(s) => f.debug_tuple("Stream").field(&s.id).finish(),
        }
    }
}

/// A live change to one playback instance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaybackOp {
    /// Fades out and holds the position.
    Pause,
    /// Fades back in from where it paused.
    Resume,
    /// Fades out, jumps to `frame` (clamped to the source), fades in.
    Seek { frame: u64 },
    /// Wrap around at the end without a gap.
    Loop(bool),
    /// Linear gain of this instance (on top of normalisation), smoothed.
    Gain { linear: f32 },
    /// Where this instance is heard, crossfaded.
    Route(Route),
    /// Fades out and ends.
    Stop,
}

/// Groups voices for stop / retrigger purposes (typically one per pad or clip).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceKey(pub u64);

/// What happens when a key is triggered while it is already playing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Retrigger {
    /// Stop the playing instance (short fade) and start again from the beginning.
    #[default]
    Restart,
    /// Start another instance on top of the playing one.
    Overlap,
    /// Stop the playing instance and do not start a new one.
    Toggle,
}

/// Where a voice is heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    /// Sent to the virtual microphone (people on the call hear it).
    pub mic: bool,
    /// Sent to the local monitor (you hear it).
    pub monitor: bool,
}

impl Route {
    pub const BOTH: Route = Route {
        mic: true,
        monitor: true,
    };
    pub const MIC_ONLY: Route = Route {
        mic: true,
        monitor: false,
    };
    pub const MONITOR_ONLY: Route = Route {
        mic: false,
        monitor: true,
    };
}

impl Default for Route {
    fn default() -> Self {
        Self::BOTH
    }
}

/// The user-facing level controls of the mixer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum GainTarget {
    /// Real microphone input level.
    MicIn = 0,
    /// Level of the clips sent to the virtual mic.
    ClipsToMic = 1,
    /// Level of the clips in your monitor.
    ClipsToMonitor = 2,
    /// Hearing your own (dry) voice in the monitor. Off by default.
    MicToMonitor = 3,
    /// Final level of the virtual mic.
    Master = 4,
    /// Final level of the monitor.
    MonitorMaster = 5,
}

impl GainTarget {
    pub const ALL: [GainTarget; 6] = [
        GainTarget::MicIn,
        GainTarget::ClipsToMic,
        GainTarget::ClipsToMonitor,
        GainTarget::MicToMonitor,
        GainTarget::Master,
        GainTarget::MonitorMaster,
    ];
    pub const COUNT: usize = 6;
}

/// Control → real-time messages. Payloads are moved, never dropped, on the real-time side.
pub enum Command {
    Play {
        key: VoiceKey,
        /// The instance this starts (reported in events and playheads).
        playback: PlaybackId,
        source: Source,
        /// Linear gain of this voice (on top of the clip's normalisation gain).
        gain: f32,
        retrigger: Retrigger,
        route: Route,
    },
    Stop {
        key: VoiceKey,
    },
    StopAll,
    /// Changes one playback instance.
    Playback {
        playback: PlaybackId,
        op: PlaybackOp,
    },
    SetGain {
        target: GainTarget,
        linear: f32,
        ramp_frames: u32,
    },
    SetMute {
        target: GainTarget,
        muted: bool,
    },
    /// Whether the real microphone is currently delivering audio. When it goes away the mic
    /// signal fades out instead of cutting off.
    SetMicPresent(bool),
    InsertSwap {
        chain: ChainId,
        slot: u8,
        processor: Option<Box<dyn Processor>>,
    },
    SetParam {
        chain: ChainId,
        slot: u8,
        param: ParamId,
        value: f32,
    },
    SetBypass {
        chain: ChainId,
        slot: u8,
        bypass: bool,
    },
    /// What "hear myself" (MicToMonitor) plays: the mic after the MicPre effects (`true`) or
    /// before them (`false`, the default: no effect latency in your ears).
    SetMonitorTapWet(bool),
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::Play {
                key,
                playback,
                source,
                gain,
                retrigger,
                route,
            } => f
                .debug_struct("Play")
                .field("key", key)
                .field("playback", playback)
                .field("source", source)
                .field("gain", gain)
                .field("retrigger", retrigger)
                .field("route", route)
                .finish(),
            Command::Stop { key } => f.debug_struct("Stop").field("key", key).finish(),
            Command::StopAll => f.write_str("StopAll"),
            Command::Playback { playback, op } => f
                .debug_struct("Playback")
                .field("playback", playback)
                .field("op", op)
                .finish(),
            Command::SetGain {
                target,
                linear,
                ramp_frames,
            } => f
                .debug_struct("SetGain")
                .field("target", target)
                .field("linear", linear)
                .field("ramp_frames", ramp_frames)
                .finish(),
            Command::SetMute { target, muted } => f
                .debug_struct("SetMute")
                .field("target", target)
                .field("muted", muted)
                .finish(),
            Command::SetMicPresent(p) => f.debug_tuple("SetMicPresent").field(p).finish(),
            Command::InsertSwap {
                chain,
                slot,
                processor,
            } => f
                .debug_struct("InsertSwap")
                .field("chain", chain)
                .field("slot", slot)
                .field(
                    "processor",
                    &processor.as_ref().map(|p| p.descriptor().type_id),
                )
                .finish(),
            Command::SetParam {
                chain,
                slot,
                param,
                value,
            } => f
                .debug_struct("SetParam")
                .field("chain", chain)
                .field("slot", slot)
                .field("param", param)
                .field("value", value)
                .finish(),
            Command::SetBypass {
                chain,
                slot,
                bypass,
            } => f
                .debug_struct("SetBypass")
                .field("chain", chain)
                .field("slot", slot)
                .field("bypass", bypass)
                .finish(),
            Command::SetMonitorTapWet(w) => f.debug_tuple("SetMonitorTapWet").field(w).finish(),
        }
    }
}

/// Real-time → control notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    VoiceStarted {
        key: VoiceKey,
        voice: u64,
        playback: PlaybackId,
    },
    VoiceEnded {
        key: VoiceKey,
        voice: u64,
        playback: PlaybackId,
    },
    /// A voice was faded out early to make room for a new one.
    VoiceStolen {
        key: VoiceKey,
        voice: u64,
        playback: PlaybackId,
    },
    /// A play request was dropped because no voice slot was free.
    VoiceDropped { key: VoiceKey, playback: PlaybackId },
}

/// Values the real-time thread hands back so the control thread can free them.
pub enum Garbage {
    Clip(Arc<ClipData>),
    Stream(Box<StreamSource>),
    Processor(Box<dyn Processor>),
}

impl From<Source> for Garbage {
    fn from(s: Source) -> Self {
        match s {
            Source::Clip(c) => Garbage::Clip(c),
            Source::Stream(s) => Garbage::Stream(s),
        }
    }
}

impl std::fmt::Debug for Garbage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Garbage::Clip(c) => f.debug_tuple("Clip").field(&c.id).finish(),
            Garbage::Stream(s) => f.debug_tuple("Stream").field(&s.id).finish(),
            Garbage::Processor(p) => f
                .debug_tuple("Processor")
                .field(&p.descriptor().type_id)
                .finish(),
        }
    }
}
