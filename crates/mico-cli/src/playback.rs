//! Control and inspect individual soundboard playback instances.
use mico_ipc::{Client, PlaybackId, PlaybackState, Request, Response, RouteName, Transport};

use crate::args::{LoopArg, TransportCmd};
use crate::{Failure, Res, fmt_db, print_json};

pub(crate) fn playing(client: &mut Client, json: bool) -> Res<()> {
    let Response::Playbacks { playbacks } = client.request(Request::ListPlaybacks)? else {
        return Err(Failure::Daemon("unexpected playback listing reply".into()));
    };
    if json {
        print_json(&playbacks);
    } else if playbacks.is_empty() {
        println!("Nothing playing.");
    } else {
        let Response::Clips { clips } = client.request(Request::ListClips)? else {
            return Err(Failure::Daemon("unexpected clip listing reply".into()));
        };
        for p in playbacks {
            let name = clips
                .iter()
                .find(|c| c.id == p.clip)
                .map_or(p.clip.as_str(), |c| c.name.as_str());
            let state = match p.state {
                PlaybackState::Playing => "playing",
                PlaybackState::Paused => "paused",
                PlaybackState::Buffering => "buffering",
                PlaybackState::Stopping => "stopping",
            };
            let route = match p.route {
                RouteName::Mic => "call",
                RouteName::Monitor => "headphones",
                RouteName::Both => "call + headphones",
            };
            println!(
                "{:>4}  {}  {:.1}/{:.1} s  {}  {}  {}{}",
                p.id,
                name,
                p.position_secs,
                p.duration_secs,
                state,
                fmt_db(p.gain_db),
                route,
                if p.looping { "  loop" } else { "" }
            );
        }
    }
    Ok(())
}

pub(crate) fn transport(
    client: &mut Client,
    playback: PlaybackId,
    command: TransportCmd,
    json: bool,
) -> Res<()> {
    let action = match command {
        TransportCmd::Pause => Transport::Pause,
        TransportCmd::Resume => Transport::Resume,
        TransportCmd::Seek { secs } if secs.is_finite() => Transport::Seek { secs },
        TransportCmd::Seek { .. } => {
            return Err(Failure::Usage("seek position must be finite".into()));
        }
        TransportCmd::Loop { state } => Transport::Loop {
            on: matches!(state, LoopArg::On),
        },
        TransportCmd::Gain { db } if db.is_finite() => Transport::Gain { db },
        TransportCmd::Gain { .. } => return Err(Failure::Usage("gain must be finite".into())),
        TransportCmd::Route { route } => Transport::Route {
            route: route.into(),
        },
        TransportCmd::Stop => Transport::Stop,
    };
    let Response::Playbacks { playbacks } =
        client.request(Request::Transport { playback, action })?
    else {
        return Err(Failure::Daemon("unexpected transport reply".into()));
    };
    if json {
        print_json(&playbacks);
    }
    Ok(())
}
