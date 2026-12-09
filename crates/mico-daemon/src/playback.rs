//! Playback instances (Now Playing): the daemon's transport state.
//!
//! Every play request starts an instance with a fresh [`PlaybackId`] (never reused while the
//! daemon runs). The daemon owns the instance's state: pause, loop and gain change
//! when a `transport` request is accepted. The engine supplies what only it knows: where
//! each instance is (frames played, read lock-free from
//! [`EngineController::playheads`]), whether a streamed instance is waiting for the disk,
//! and when an instance ends.
//!
//! Clients get a full `playbacks` snapshot (Topic::Voices) after any start, end or change,
//! on subscribe, and in reply to `list_playbacks` and `transport`; and `positions` about 4
//! times per second while something plays.
//!
//! This module is a child of `controller` so its request handlers can use the controller's
//! state; `controller.rs` only routes to them.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use mico_core::ENGINE_RATE;
use mico_core::dsp::db_to_lin;
use mico_core::engine::{
    Command, EngineController, Event as EngineEvent, PlaybackOp, Playhead, VoiceKey,
};
use mico_ipc::{
    ErrorCode, Event, PlaybackId, PlaybackInfo, PlaybackState, Position, Preparing, Response,
    ServerEnvelope, Topic, Transport,
};
use mico_soundboard::{PlayOutcome, Started};

use super::{Controller, clip_error};

/// Interval of `positions` events while something plays.
pub const POSITIONS_EVERY: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
struct Instance {
    clip: String,
    key: VoiceKey,
    state: PlaybackState,
    frames: u64,
    duration_secs: f64,
    looping: bool,
    gain_db: f32,
    board: String,
    underruns: u32,
}

impl Instance {
    fn info(&self, id: PlaybackId) -> PlaybackInfo {
        PlaybackInfo {
            id,
            clip: self.clip.clone(),
            state: self.state,
            position_secs: self.position_secs(),
            duration_secs: self.duration_secs,
            looping: self.looping,
            gain_db: self.gain_db,
            board: self.board.clone(),
            underruns: self.underruns,
        }
    }

    fn position_secs(&self) -> f64 {
        (self.frames as f64 / f64::from(ENGINE_RATE)).min(self.duration_secs)
    }

    fn advancing(&self) -> bool {
        matches!(
            self.state,
            PlaybackState::Playing | PlaybackState::Buffering
        )
    }
}

/// Transport state of every instance.
#[derive(Debug)]
pub struct Playbacks {
    next_id: PlaybackId,
    items: BTreeMap<PlaybackId, Instance>,
    next_positions: Instant,
    heads: Vec<Playhead>,
}

impl Default for Playbacks {
    fn default() -> Self {
        Self {
            next_id: 1,
            items: BTreeMap::new(),
            next_positions: Instant::now(),
            heads: Vec::new(),
        }
    }
}

impl Playbacks {
    /// A fresh id for the next instance.
    pub fn allocate(&mut self) -> PlaybackId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Whether a clip has instances that are not on their way out.
    pub fn live(&self, clip: &str) -> bool {
        self.items
            .values()
            .any(|i| i.clip == clip && i.state != PlaybackState::Stopping)
    }

    pub fn started(&mut self, id: PlaybackId, s: Started) {
        self.items.insert(
            id,
            Instance {
                clip: s.clip,
                key: s.key,
                state: if s.streamed {
                    PlaybackState::Buffering
                } else {
                    PlaybackState::Playing
                },
                frames: 0,
                duration_secs: s.duration_secs,
                looping: false,
                gain_db: s.gain_db,
                board: s.board.clone(),
                underruns: 0,
            },
        );
    }

    pub fn snapshot(&self) -> Vec<PlaybackInfo> {
        self.items.iter().map(|(id, i)| i.info(*id)).collect()
    }

    fn positions(&self) -> Vec<Position> {
        self.items
            .iter()
            .filter(|(_, i)| i.advancing())
            .map(|(id, i)| Position {
                id: *id,
                secs: i.position_secs(),
            })
            .collect()
    }

    /// Marks every instance of a voice group (or all) as stopping. Returns whether any did.
    fn stopping(&mut self, key: Option<VoiceKey>) -> bool {
        let mut changed = false;
        for i in self.items.values_mut() {
            if key.is_none_or(|k| k == i.key) && i.state != PlaybackState::Stopping {
                i.state = PlaybackState::Stopping;
                changed = true;
            }
        }
        changed
    }

    /// Applies a transport request to the daemon's state and returns the engine operation.
    fn transport(
        &mut self,
        id: PlaybackId,
        action: &Transport,
    ) -> Result<PlaybackOp, (ErrorCode, String)> {
        let Some(i) = self.items.get_mut(&id) else {
            return Err((
                ErrorCode::PlaybackNotFound,
                format!("no playback {id} (it may have ended)"),
            ));
        };
        let bad = |m: &str| Err((ErrorCode::BadRequest, m.to_string()));
        if i.state == PlaybackState::Stopping {
            return Err((
                ErrorCode::PlaybackNotFound,
                format!("playback {id} is stopping"),
            ));
        }
        Ok(match action {
            Transport::Pause => {
                i.state = PlaybackState::Paused;
                PlaybackOp::Pause
            }
            Transport::Resume => {
                i.state = PlaybackState::Playing;
                PlaybackOp::Resume
            }
            Transport::Seek { secs } => {
                if !secs.is_finite() {
                    return bad("seek position must be a number of seconds");
                }
                let secs = secs.clamp(0.0, i.duration_secs);
                let frame = (secs * ENGINE_RATE as f64).round() as u64;
                i.frames = frame;
                PlaybackOp::Seek { frame }
            }
            Transport::Loop { on } => {
                i.looping = *on;
                PlaybackOp::Loop(*on)
            }
            Transport::Gain { db } => {
                if db.is_nan() {
                    return bad("gain must be a number of dB");
                }
                i.gain_db = db.clamp(-60.0, 24.0);
                PlaybackOp::Gain {
                    linear: db_to_lin(i.gain_db),
                }
            }
            Transport::Stop => {
                i.state = PlaybackState::Stopping;
                PlaybackOp::Stop
            }
            Transport::FadeOut { secs } => {
                if !secs.is_finite() {
                    return bad("fade time must be a number of seconds");
                }
                i.state = PlaybackState::Stopping;
                PlaybackOp::FadeOut {
                    frames: (secs.clamp(0.0, 60.0) * ENGINE_RATE as f64).round() as u32,
                }
            }
        })
    }

    /// Follows the engine's events. Returns whether the snapshot changed.
    fn engine_event(&mut self, e: &EngineEvent) -> bool {
        match *e {
            EngineEvent::VoiceEnded { playback, .. }
            | EngineEvent::VoiceDropped { playback, .. } => self.items.remove(&playback).is_some(),
            EngineEvent::VoiceStolen { playback, .. } => match self.items.get_mut(&playback) {
                Some(i) if i.state != PlaybackState::Stopping => {
                    i.state = PlaybackState::Stopping;
                    true
                }
                _ => false,
            },
            EngineEvent::VoiceStarted { .. } => false,
        }
    }

    /// Takes in the engine's playheads. Returns whether the snapshot changed (beyond
    /// positions): buffering started or ended, or an underrun happened.
    fn sync(&mut self, engine: &EngineController) -> bool {
        self.heads.clear();
        engine.playheads(&mut self.heads);
        let mut changed = false;
        for h in &self.heads {
            let Some(i) = self.items.get_mut(&h.playback) else {
                continue;
            };
            i.frames = h.frames;
            if h.underruns != i.underruns {
                i.underruns = h.underruns;
                changed = true;
            }
            // the daemon owns playing / paused / stopping; the engine adds buffering
            let state = match i.state {
                PlaybackState::Playing if h.buffering => PlaybackState::Buffering,
                PlaybackState::Buffering if !h.buffering => PlaybackState::Playing,
                s => s,
            };
            if state != i.state {
                i.state = state;
                changed = true;
            }
        }
        changed
    }

    /// The engine was replaced: every instance is gone.
    fn clear(&mut self) -> bool {
        let had = !self.items.is_empty();
        self.items.clear();
        had
    }
}

impl Controller {
    fn broadcast_playbacks(&self) {
        self.broadcast(
            Topic::Voices,
            Event::Playbacks {
                playbacks: self.playbacks.snapshot(),
            },
        );
    }

    /// `play`: starts an instance (or stops a toggle clip) and replies `played`.
    pub(super) fn request_play(
        &mut self,
        rid: u64,
        clip: &str,
        gain_db: Option<f32>,
        board: Option<&str>,
    ) -> ServerEnvelope {
        match self.start_playback(clip, gain_db, board) {
            Ok(playback) => ServerEnvelope::ok(rid, Response::Played { playback }),
            Err(e) => clip_error(rid, e),
        }
    }

    /// The state of instance `id`, while it exists.
    pub(super) fn playback_info(&self, id: PlaybackId) -> Option<PlaybackInfo> {
        self.playbacks.items.get(&id).map(|i| i.info(id))
    }

    /// Starts an instance of `clip`: its id, or `None` when a toggle clip was stopped instead.
    pub(super) fn start_playback(
        &mut self,
        clip: &str,
        gain_db: Option<f32>,
        board: Option<&str>,
    ) -> Result<Option<PlaybackId>, mico_soundboard::Error> {
        let id = self.playbacks.allocate();
        let playbacks = &self.playbacks;
        let r = self
            .soundboard
            .play(&mut self.engine, clip, gain_db, board, id, &|c| {
                playbacks.live(c)
            });
        match r {
            Ok(PlayOutcome::Started(s)) => {
                self.playbacks.started(id, s);
                self.broadcast_playbacks();
                Ok(Some(id))
            }
            Ok(PlayOutcome::Toggled(clip)) => {
                let key = self.playbacks.items.values().find(|i| i.clip == clip);
                if let Some(k) = key.map(|i| i.key)
                    && self.playbacks.stopping(Some(k))
                {
                    self.broadcast_playbacks();
                }
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// `stop` / `stop_all` were sent to the engine: their instances are stopping.
    pub(super) fn playbacks_stopped(&mut self, clip: Option<&str>) {
        let key = match clip {
            Some(c) => {
                let Ok(id) = self.soundboard.resolve(c) else {
                    return;
                };
                let Some(k) = self
                    .playbacks
                    .items
                    .values()
                    .find(|i| i.clip == id)
                    .map(|i| i.key)
                else {
                    return;
                };
                Some(k)
            }
            None => None,
        };
        if self.playbacks.stopping(key) {
            self.broadcast_playbacks();
        }
    }

    pub(super) fn request_list_playbacks(&self, rid: u64) -> ServerEnvelope {
        ServerEnvelope::ok(
            rid,
            Response::Playbacks {
                playbacks: self.playbacks.snapshot(),
            },
        )
    }

    /// `transport`: changes one instance and replies with the new snapshot.
    pub(super) fn request_transport(
        &mut self,
        rid: u64,
        playback: PlaybackId,
        action: Transport,
    ) -> ServerEnvelope {
        let before = self.playbacks.items.get(&playback).cloned();
        let op = match self.playbacks.transport(playback, &action) {
            Ok(op) => op,
            Err((code, msg)) => return ServerEnvelope::err(rid, code, msg),
        };
        if self
            .engine
            .send(Command::Playback { playback, op })
            .is_err()
        {
            // not applied: put the state back
            if let Some(b) = before {
                self.playbacks.items.insert(playback, b);
            }
            return ServerEnvelope::err(rid, ErrorCode::Busy, "the audio engine is busy");
        }
        self.broadcast_playbacks();
        self.request_list_playbacks(rid)
    }

    /// `cancel_import`.
    pub(super) fn request_cancel_import(&mut self, rid: u64, clip: &str) -> ServerEnvelope {
        match self.soundboard.cancel_import(clip) {
            Ok(()) => ServerEnvelope::ok(rid, Response::Ok),
            Err(e) => clip_error(rid, e),
        }
    }

    /// Progress of a slow clip load.
    pub(super) fn clip_progress(&mut self, clip: String, progress: Preparing) {
        self.soundboard.clip_progress(&clip, progress.clone());
        self.broadcast(Topic::State, Event::ImportProgress { clip, progress });
    }

    /// Engine events that concern instances.
    pub(super) fn playback_engine_event(&mut self, e: &EngineEvent) {
        if self.playbacks.engine_event(e) {
            self.broadcast_playbacks();
        }
    }

    /// Every tick: playheads from the engine, and rate-limited positions.
    pub(super) fn playback_tick(&mut self) {
        if self.playbacks.items.is_empty() {
            return;
        }
        if self.playbacks.sync(&self.engine) {
            self.broadcast_playbacks();
        }
        let now = Instant::now();
        if now >= self.playbacks.next_positions {
            self.playbacks.next_positions = now + POSITIONS_EVERY;
            let positions = self.playbacks.positions();
            if !positions.is_empty() {
                self.broadcast(Topic::Voices, Event::Positions { positions });
            }
        }
    }

    /// The engine was replaced (backend restart): every instance ended.
    pub(super) fn playbacks_restarted(&mut self) {
        if self.playbacks.clear() {
            self.broadcast_playbacks();
        }
    }

    /// The snapshot a client gets when it subscribes to Topic::Voices.
    pub(super) fn playbacks_event(&self) -> Event {
        Event::Playbacks {
            playbacks: self.playbacks.snapshot(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(clip: &str, key: u64) -> Started {
        Started {
            clip: clip.into(),
            key: VoiceKey(key),
            duration_secs: 10.0,
            gain_db: -3.0,
            board: "board".into(),
            streamed: false,
        }
    }

    #[test]
    fn ids_are_never_reused_and_transport_updates_the_snapshot() {
        let mut p = Playbacks::default();
        let a = p.allocate();
        p.started(a, started("x", 1));
        let b = p.allocate();
        p.started(b, started("x", 1));
        assert_ne!(a, b);
        assert!(p.live("x") && !p.live("y"));

        assert_eq!(p.transport(a, &Transport::Pause), Ok(PlaybackOp::Pause));
        assert_eq!(
            p.transport(a, &Transport::Seek { secs: 99.0 }),
            Ok(PlaybackOp::Seek { frame: 480_000 })
        );
        assert!(matches!(
            p.transport(a, &Transport::Seek { secs: f64::NAN }),
            Err((ErrorCode::BadRequest, _))
        ));
        assert!(matches!(
            p.transport(b, &Transport::Gain { db: 100.0 }),
            Ok(PlaybackOp::Gain { .. })
        ));
        let s = p.snapshot();
        assert_eq!(s[0].state, PlaybackState::Paused);
        assert_eq!(s[0].position_secs, 10.0);
        assert_eq!(s[1].gain_db, 24.0);
        assert_eq!(s[1].state, PlaybackState::Playing);
        // positions only for instances that move
        assert_eq!(p.positions().len(), 1);

        assert!(p.engine_event(&EngineEvent::VoiceEnded {
            key: VoiceKey(1),
            voice: 1,
            playback: a,
        }));
        assert!(matches!(
            p.transport(a, &Transport::Resume),
            Err((ErrorCode::PlaybackNotFound, _))
        ));
        assert!(p.stopping(Some(VoiceKey(1))));
        assert!(!p.live("x"));
        let c = p.allocate();
        assert!(c > b);
    }
}
