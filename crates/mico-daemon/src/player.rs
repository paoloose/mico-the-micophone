//! Player nodes: boards that play their clips one after another (their playlist, in library
//! order), with repeat, shuffle and crossfade.
//!
//! A Player's tracks are ordinary playback instances (Now Playing): pause, seek, loop and
//! levels work as for any instance. The daemon only decides what comes next. Each tick it
//! looks at every Player's current instance: when it has ended, the next track starts (or,
//! with repeat off, the Player stops after the last); with a crossfade, the next track starts
//! that long before the end and the current one fades out over what is left.
//!
//! Clients get `players` (Topic::Voices) whenever what a Player plays changes, and on
//! subscribe.
//!
//! A child of `controller`, like `playback`.

use std::collections::BTreeMap;

use mico_graph::{NodeKind, PlayerSettings, Repeat};
use mico_ipc::{
    ErrorCode, Event, PlaybackId, PlaybackState, PlayerAction, PlayerStatus, Response,
    ServerEnvelope, Topic, Transport,
};

use super::Controller;

/// Previous goes to the track before only this early in a track; later it starts it over.
const RESTART_AFTER_SECS: f64 = 3.0;

#[derive(Debug, Default)]
struct State {
    clip: Option<String>,
    playback: Option<PlaybackId>,
    /// Tracks played before, for Previous with shuffle.
    history: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Players {
    state: BTreeMap<String, State>,
    reported: Option<BTreeMap<String, PlayerStatus>>,
    seed: u64,
}

impl Players {
    fn statuses(&self) -> BTreeMap<String, PlayerStatus> {
        self.state
            .iter()
            .map(|(id, s)| {
                (
                    id.clone(),
                    PlayerStatus {
                        clip: s.clip.clone(),
                        playback: s.playback,
                    },
                )
            })
            .collect()
    }

    /// A number below `n` (n > 0), different each call.
    fn random(&mut self, n: usize) -> usize {
        if self.seed == 0 {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64);
            self.seed = (now ^ u64::from(std::process::id()).rotate_left(32)) | 1;
        }
        // xorshift64
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed % n as u64) as usize
    }
}

impl Controller {
    /// The tracks of Player `id`, in order.
    fn playlist(&self, id: &str) -> Vec<String> {
        self.soundboard
            .list()
            .into_iter()
            .filter(|c| c.board == id && c.loaded)
            .map(|c| c.id)
            .collect()
    }

    fn player_settings(&self, id: &str) -> Option<PlayerSettings> {
        match self.routing.graph().node(id).map(|n| &n.kind) {
            Some(NodeKind::Player { settings, .. }) => Some(*settings),
            _ => None,
        }
    }

    /// The track after `current` in Player `id` (`natural`: the current one ended by itself,
    /// so repeat applies), or `None` to stop.
    fn next_track(&mut self, id: &str, current: Option<&str>, natural: bool) -> Option<String> {
        let settings = self.player_settings(id)?;
        let list = self.playlist(id);
        if list.is_empty() {
            return None;
        }
        if natural
            && settings.repeat == Repeat::One
            && let Some(c) = current.filter(|c| list.iter().any(|x| x == c))
        {
            return Some(c.to_owned());
        }
        if settings.shuffle {
            let others: Vec<&String> = list
                .iter()
                .filter(|c| Some(c.as_str()) != current)
                .collect();
            if others.is_empty() {
                return (settings.repeat != Repeat::Off || !natural).then(|| list[0].clone());
            }
            let k = self.players.random(others.len());
            return Some(others[k].clone());
        }
        let at = current.and_then(|c| list.iter().position(|x| x == c));
        match at {
            None => Some(list[0].clone()),
            Some(i) if i + 1 < list.len() => Some(list[i + 1].clone()),
            Some(_) if settings.repeat == Repeat::Off && natural => None,
            Some(_) => Some(list[0].clone()),
        }
    }

    /// Starts `clip` on Player `id` (after stopping, or fading out over `fade`, what it played).
    fn start_track(&mut self, id: &str, clip: Option<String>, fade: Option<f64>) {
        let old = self.players.state.get(id).and_then(|s| s.playback);
        if let Some(old) = old {
            let action = match fade {
                Some(secs) => Transport::FadeOut { secs },
                None => Transport::Stop,
            };
            let _ = self.request_transport(0, old, action);
        }
        let playback = clip
            .as_deref()
            .and_then(|c| self.start_playback(c, None, Some(id)).ok().flatten());
        let state = self.players.state.entry(id.to_owned()).or_default();
        if let Some(prev) = state.clip.take()
            && clip.is_some()
        {
            state.history.push(prev);
            if state.history.len() > 200 {
                state.history.remove(0);
            }
        }
        state.clip = clip.filter(|_| playback.is_some());
        state.playback = playback;
    }

    /// `player`: what a Player is told to do.
    pub(super) fn request_player(
        &mut self,
        rid: u64,
        id: &str,
        action: PlayerAction,
    ) -> ServerEnvelope {
        if self.player_settings(id).is_none() {
            return ServerEnvelope::err(
                rid,
                ErrorCode::BadRequest,
                format!("no Player '{id}' on the patch"),
            );
        }
        let current = self.players.state.get(id).and_then(|s| s.playback);
        let info = current.and_then(|p| self.playback_info(p));
        let clip = self.players.state.get(id).and_then(|s| s.clip.clone());
        match action {
            PlayerAction::Play { clip: Some(c) } => {
                let Ok(c) = self.soundboard.resolve(&c) else {
                    return ServerEnvelope::err(rid, ErrorCode::ClipNotFound, c);
                };
                self.start_track(id, Some(c), None);
            }
            PlayerAction::Play { clip: None } => match info {
                Some(i) if i.state == PlaybackState::Paused => {
                    let _ = self.request_transport(0, i.id, Transport::Resume);
                }
                Some(_) => {}
                None => {
                    let next = self.next_track(id, None, false);
                    self.start_track(id, next, None);
                }
            },
            PlayerAction::Pause => {
                if let Some(i) = info {
                    let _ = self.request_transport(0, i.id, Transport::Pause);
                }
            }
            PlayerAction::Stop => self.start_track(id, None, None),
            PlayerAction::Next => {
                let next = self.next_track(id, clip.as_deref(), false);
                self.start_track(id, next, None);
            }
            PlayerAction::Previous => match info {
                Some(i) if i.position_secs > RESTART_AFTER_SECS => {
                    let _ = self.request_transport(0, i.id, Transport::Seek { secs: 0.0 });
                }
                _ => {
                    let list = self.playlist(id);
                    let shuffle = self.player_settings(id).is_some_and(|s| s.shuffle);
                    let back = if shuffle {
                        self.players.state.get_mut(id).and_then(|s| s.history.pop())
                    } else {
                        let at = clip
                            .as_deref()
                            .and_then(|c| list.iter().position(|x| x == c));
                        match at {
                            Some(0) | None => list.last().cloned(),
                            Some(i) => Some(list[i - 1].clone()),
                        }
                    };
                    let back = back.or_else(|| clip.clone());
                    self.start_track(id, back, None);
                    // going back is not a step to remember
                    if let Some(s) = self.players.state.get_mut(id) {
                        s.history.pop();
                    }
                }
            },
        }
        self.broadcast_players();
        ServerEnvelope::ok(rid, Response::Ok)
    }

    /// Every tick: start what comes next on each Player whose track ended or is about to.
    pub(super) fn player_tick(&mut self) {
        let players: Vec<String> = self
            .routing
            .graph()
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Player { .. }))
            .map(|n| n.id.clone())
            .collect();
        // a Player taken off the patch stops
        let gone: Vec<String> = self
            .players
            .state
            .keys()
            .filter(|id| !players.contains(id))
            .cloned()
            .collect();
        for id in gone {
            self.start_track(&id, None, None);
            self.players.state.remove(&id);
        }
        for id in players {
            let Some(playback) = self.players.state.get(&id).and_then(|s| s.playback) else {
                continue;
            };
            let clip = self.players.state.get(&id).and_then(|s| s.clip.clone());
            let crossfade = self
                .player_settings(&id)
                .map_or(0.0, |s| f64::from(s.crossfade_secs));
            match self.playback_info(playback) {
                None => {
                    // it ended: what comes next
                    let next = self.next_track(&id, clip.as_deref(), true);
                    if let Some(s) = self.players.state.get_mut(&id) {
                        s.playback = None;
                    }
                    self.start_track(&id, next, None);
                }
                Some(i)
                    if crossfade > 0.0
                        && !i.looping
                        && i.state == PlaybackState::Playing
                        && i.duration_secs > 2.0 * crossfade
                        && i.duration_secs - i.position_secs <= crossfade =>
                {
                    let next = self.next_track(&id, clip.as_deref(), true);
                    if next.is_some() {
                        let left = (i.duration_secs - i.position_secs).max(0.05);
                        self.start_track(&id, next, Some(left));
                    }
                }
                Some(_) => {}
            }
        }
        self.broadcast_players();
    }

    /// Tells clients what the Players play, when it changed.
    fn broadcast_players(&mut self) {
        let now = self.players.statuses();
        if self.players.reported.as_ref() == Some(&now) {
            return;
        }
        self.players.reported = Some(now.clone());
        self.broadcast(Topic::Voices, Event::Players { players: now });
    }

    /// The snapshot a client gets when it subscribes to Topic::Voices.
    pub(super) fn players_event(&self) -> Event {
        Event::Players {
            players: self.players.statuses(),
        }
    }
}
