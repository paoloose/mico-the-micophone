//! Messages exchanged between the control thread and the real-time engine.

use std::sync::Arc;

use super::graph::CompiledGraph;
use crate::clip::ClipData;
use crate::fx::Processor;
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
    /// Fades out and ends.
    Stop,
    /// Fades out over `frames` (at least the stop fade) and ends.
    FadeOut { frames: u32 },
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
        /// The board slot it plays into (see [`super::graph::Slots::board`]).
        board: u8,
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
    /// Ramps gain slot `slot` (a node's level, pan and on/off state; see
    /// [`super::graph::node_gain`]) to `gains` (left, right; linear).
    SetSlot {
        slot: u16,
        gains: [f32; 2],
        ramp_frames: u32,
    },
    /// Whether the real microphone is currently delivering audio. When it goes away the mic
    /// signal fades out instead of cutting off.
    SetMicPresent(bool),
    /// Switches to another routing graph: the engine crossfades from the current one
    /// ([`super::graph`]) and hands the old one back as garbage.
    SetGraph(Box<CompiledGraph>),
    /// Puts `processor` (prepared for 2 channels) into lane slot `slot`, replacing (and
    /// returning as garbage) whatever was there. Not crossfaded: change a slot that no graph
    /// uses.
    SetLane {
        slot: u8,
        processor: Option<Box<dyn Processor>>,
    },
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
                board,
            } => f
                .debug_struct("Play")
                .field("key", key)
                .field("playback", playback)
                .field("source", source)
                .field("gain", gain)
                .field("retrigger", retrigger)
                .field("board", board)
                .finish(),
            Command::Stop { key } => f.debug_struct("Stop").field("key", key).finish(),
            Command::StopAll => f.write_str("StopAll"),
            Command::Playback { playback, op } => f
                .debug_struct("Playback")
                .field("playback", playback)
                .field("op", op)
                .finish(),
            Command::SetSlot {
                slot,
                gains,
                ramp_frames,
            } => f
                .debug_struct("SetSlot")
                .field("slot", slot)
                .field("gains", gains)
                .field("ramp_frames", ramp_frames)
                .finish(),
            Command::SetMicPresent(p) => f.debug_tuple("SetMicPresent").field(p).finish(),
            Command::SetGraph(g) => f.debug_tuple("SetGraph").field(&g.revision()).finish(),
            Command::SetLane { slot, processor } => f
                .debug_struct("SetLane")
                .field("slot", slot)
                .field(
                    "processor",
                    &processor.as_ref().map(|p| p.descriptor().type_id),
                )
                .finish(),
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
    Graph(Box<CompiledGraph>),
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
            Garbage::Graph(g) => f.debug_tuple("Graph").field(&g.revision()).finish(),
        }
    }
}
