//! Playback stream discovery and additional links that tap selected applications.
//!
//! An application that plays only into Mico (`exclusive`) is also moved, through the session
//! manager's `target.object` metadata (as a volume control moves a stream), to a silent output
//! of Mico's own ([`streams::APP_SINK_NODE`]); the tap keeps reading its ports. Unchecking it,
//! closing the node or stopping Mico clears the metadata and the session manager moves the
//! stream back to the default output. If Mico dies, its output goes with it and the session
//! manager does the same; a target left behind (a session manager that remembers it) is
//! cleared the next time Mico runs.

use std::collections::{BTreeMap, BTreeSet};

use mico_backend::jitter::FeedProducer;
use mico_backend::rt::{MAX_APPLICATION_STREAMS, TickControl};
use mico_backend::{Application, BackendConfig, INSTANCE_PROP};
use pipewire as pw;
use pw::spa::utils::dict::DictRef;

use crate::streams::{self, OwnedStream};

#[derive(Default)]
pub struct ApplicationInputs {
    playback: BTreeMap<u32, Application>,
    playing: BTreeSet<u32>,
    ports: BTreeMap<u32, Port>,
    taps: BTreeMap<String, Tap>,
    reported: Option<Vec<Application>>,
    /// Mico's silent output, while some application plays only into Mico.
    sink: Option<pw::node::Node>,
    /// Playback streams Mico pointed at its output, and those the metadata says point there.
    redirected: BTreeSet<u32>,
    targeted: BTreeSet<u32>,
}

struct Port {
    node: u32,
    output: bool,
    channel: String,
}

struct Tap {
    links: BTreeMap<(u32, u32), pw::link::Link>,
    stream: OwnedStream<FeedProducer>,
    node: u32,
    slot: usize,
}

impl ApplicationInputs {
    pub fn add_playback(&mut self, id: u32, p: &DictRef) -> bool {
        if p.get(INSTANCE_PROP).is_some()
            || p.get("application.id") == Some("site.paoloose.apps.mico")
            || p.get("node.name") == Some(streams::MONITOR_NODE)
        {
            return false;
        }
        let prop = |key| p.get(key).filter(|s| !s.trim().is_empty());
        let Some((key, identity)) = [
            ("id", "application.id"),
            ("binary", "application.process.binary"),
            ("app", "application.name"),
            ("node", "node.name"),
        ]
        .into_iter()
        .find_map(|(prefix, key)| prop(key).map(|id| (prefix, id))) else {
            return false;
        };
        let application = format!("{key}:{identity}");
        if application.len() > 512 {
            return false;
        }
        let name = prop("application.name")
            .or_else(|| prop("node.description"))
            .or_else(|| prop("node.nick"))
            .or_else(|| prop("node.name"))
            .unwrap_or(identity);
        let title = prop("media.name")
            .or_else(|| prop("node.description"))
            .or_else(|| prop("node.nick"))
            .filter(|title| *title != name)
            .map(str::to_owned);
        let app = Application {
            id: application,
            name: name.into(),
            title,
        };
        if self.playback.get(&id) == Some(&app) {
            return false;
        }
        self.playback.insert(id, app);
        true
    }

    pub fn add_port(&mut self, id: u32, p: &DictRef) -> bool {
        let Some(node) = p.get("node.id").and_then(|id| id.parse().ok()) else {
            return false;
        };
        let output = match p.get("port.direction") {
            Some("out") => true,
            Some("in") => false,
            _ => return false,
        };
        let channel = p.get("audio.channel").unwrap_or_default().to_owned();
        self.ports.insert(
            id,
            Port {
                node,
                output,
                channel,
            },
        );
        true
    }

    pub fn remove(&mut self, id: u32) -> bool {
        self.playing.remove(&id);
        self.playback.remove(&id).is_some() || self.ports.remove(&id).is_some()
    }

    pub fn set_playing(&mut self, id: u32, playing: bool) -> bool {
        if playing {
            self.playing.insert(id)
        } else {
            self.playing.remove(&id)
        }
    }

    /// The metadata says playback stream `id` targets `target` (or nothing).
    pub fn note_target(&mut self, id: u32, target: Option<&str>) -> bool {
        let ours = target
            .is_some_and(|t| t == streams::APP_SINK_NODE || t.contains(streams::APP_SINK_NODE));
        if ours {
            self.targeted.insert(id)
        } else {
            self.targeted.remove(&id)
        }
    }

    pub fn refresh(&mut self) {
        self.reported = None;
    }

    pub fn changes(&mut self) -> Option<Vec<Application>> {
        let mut apps = BTreeMap::new();
        for app in self.playback.values() {
            apps.entry((&app.id, &app.title)).or_insert(app);
        }
        let mut apps: Vec<_> = apps.into_values().cloned().collect();
        apps.sort_by(|a, b| (&a.name, &a.title, &a.id).cmp(&(&b.name, &b.title, &b.id)));
        if self.reported.as_ref() == Some(&apps) {
            return None;
        }
        self.reported = Some(apps.clone());
        Some(apps)
    }

    pub fn reconcile(
        &mut self,
        core: &pw::core::CoreRc,
        cfg: &BackendConfig,
        tick: &mut TickControl,
        metadata: Option<&pw::metadata::Metadata>,
    ) -> bool {
        let wanted: BTreeMap<_, _> = cfg
            .application_sources
            .iter()
            .filter_map(|source| {
                let key = source.source_key();
                let current = self.taps.get(&key).map(|tap| tap.node);
                Some((key, self.select_playback(source, current)?))
            })
            .collect();
        let mut retry = false;
        self.taps.retain(|source, tap| {
            if wanted.get(source) == Some(&tap.node) {
                return true;
            }
            let cleared = tick.clear_application_feed(tap.slot);
            retry |= !cleared;
            !cleared
        });
        let mut occupied: BTreeSet<_> = self.taps.values().map(|tap| tap.slot).collect();
        for (source, node) in wanted {
            if self.taps.contains_key(&source) {
                continue;
            }
            let Some(slot) = (0..MAX_APPLICATION_STREAMS).find(|i| !occupied.contains(i)) else {
                break;
            };
            let Some(feed) = tick.new_application_feed(slot, source.clone()) else {
                retry = true;
                break;
            };
            match streams::create_application_capture(core, cfg, feed) {
                Ok(stream) => {
                    tracing::debug!(%node, "tapping application playback");
                    occupied.insert(slot);
                    self.taps.insert(
                        source,
                        Tap {
                            links: BTreeMap::new(),
                            stream,
                            node,
                            slot,
                        },
                    );
                }
                Err(error) => {
                    tracing::warn!(%error, %node, "cannot capture application audio");
                    let _ = tick.clear_application_feed(slot);
                }
            }
        }
        for tap in self.taps.values_mut() {
            let node = tap.node;
            let capture = tap.stream.node_id();
            let pairs = port_pairs(&self.ports, node, capture);
            tap.links.retain(|pair, _| pairs.contains(pair));
            for (output, input) in pairs {
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    tap.links.entry((output, input))
                {
                    match core.create_object(
                        "link-factory",
                        &pw::properties::properties! {
                            "link.output.node" => node.to_string(),
                            "link.output.port" => output.to_string(),
                            "link.input.node" => capture.to_string(),
                            "link.input.port" => input.to_string(),
                            "link.passive" => "true",
                        },
                    ) {
                        Ok(link) => {
                            entry.insert(link);
                        }
                        Err(error) => {
                            tracing::warn!(%error, %node, "cannot link application audio")
                        }
                    }
                }
            }
        }
        self.redirect(core, cfg, metadata);
        retry
    }

    /// Moves the exclusive applications' streams to Mico's silent output and lets the others
    /// go back.
    fn redirect(
        &mut self,
        core: &pw::core::CoreRc,
        cfg: &BackendConfig,
        metadata: Option<&pw::metadata::Metadata>,
    ) {
        let wanted: BTreeSet<u32> = self
            .taps
            .iter()
            .filter(|(key, _)| cfg.exclusive_applications.contains(*key))
            .map(|(_, tap)| tap.node)
            .collect();
        if !wanted.is_empty() && self.sink.is_none() {
            match core.create_object::<pw::node::Node>(
                "adapter",
                &pw::properties::properties! {
                    "factory.name" => "support.null-audio-sink",
                    *pw::keys::NODE_NAME => streams::APP_SINK_NODE,
                    *pw::keys::NODE_DESCRIPTION => "Mico (apps playing only into Mico)",
                    *pw::keys::MEDIA_CLASS => "Audio/Sink",
                    "audio.position" => "FL,FR",
                    "node.virtual" => "true",
                    "node.group" => streams::group(cfg),
                    // never the default output
                    "priority.session" => "0",
                    "priority.driver" => "0",
                    mico_backend::INSTANCE_PROP => cfg.instance.as_str(),
                },
            ) {
                Ok(node) => self.sink = Some(node),
                Err(error) => tracing::warn!(%error, "cannot create the output for exclusive apps"),
            }
        }
        let Some(md) = metadata else {
            return;
        };
        if self.sink.is_some() {
            for &node in wanted.difference(&self.redirected.clone()) {
                tracing::debug!(%node, "application plays only into Mico");
                md.set_property(
                    node,
                    "target.object",
                    Some("Spa:String"),
                    Some(streams::APP_SINK_NODE),
                );
                self.redirected.insert(node);
            }
        }
        // let go: no longer wanted, or left pointing at our output by an earlier run
        let release: Vec<u32> = self
            .redirected
            .union(&self.targeted)
            .filter(|n| !wanted.contains(n))
            .copied()
            .collect();
        for node in release {
            self.redirected.remove(&node);
            self.targeted.remove(&node);
            if self.playback.contains_key(&node) {
                tracing::debug!(%node, "application back to its usual output");
                md.set_property(node, "target.object", None, None);
            }
        }
        if wanted.is_empty() && self.redirected.is_empty() {
            self.sink = None;
        }
    }

    fn select_playback(&self, source: &Application, current: Option<u32>) -> Option<u32> {
        self.playback
            .iter()
            .filter(|(_, app)| app.id == source.id)
            .max_by_key(|&(&node, app)| {
                (
                    self.playing.contains(&node),
                    source.title.is_some() && source.title == app.title,
                    current == Some(node),
                    std::cmp::Reverse(node),
                )
            })
            .map(|(&node, _)| node)
    }

    pub fn clear(&mut self, tick: &mut TickControl, metadata: Option<&pw::metadata::Metadata>) {
        if let Some(md) = metadata {
            for node in std::mem::take(&mut self.redirected) {
                if self.playback.contains_key(&node) {
                    md.set_property(node, "target.object", None, None);
                }
            }
        }
        self.sink = None;
        for (_, tap) in std::mem::take(&mut self.taps) {
            let _ = tick.clear_application_feed(tap.slot);
        }
    }
}

fn port_pairs(ports: &BTreeMap<u32, Port>, source: u32, capture: u32) -> Vec<(u32, u32)> {
    let output: Vec<_> = ports
        .iter()
        .filter(|(_, p)| p.node == source && p.output)
        .collect();
    let input: Vec<_> = ports
        .iter()
        .filter(|(_, p)| p.node == capture && !p.output)
        .collect();
    if output.len() == 1 {
        return input
            .into_iter()
            .map(|(&id, _)| (*output[0].0, id))
            .collect();
    }
    input
        .into_iter()
        .enumerate()
        .filter_map(|(i, (&id, port))| {
            let (&out, _) = output
                .iter()
                .copied()
                .find(|(_, p)| !port.channel.is_empty() && p.channel == port.channel)
                .or_else(|| output.get(i.min(1)).copied())?;
            Some((out, id))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_an_active_instance_and_prefers_the_saved_title_when_active() {
        let mut inputs = ApplicationInputs::default();
        let preference = Application {
            id: "app:Browser".into(),
            name: "Browser".into(),
            title: Some("Music".into()),
        };
        inputs.playback.insert(10, preference.clone());
        inputs.playback.insert(
            11,
            Application {
                title: Some("Video".into()),
                ..preference.clone()
            },
        );
        inputs.playback.insert(12, preference.clone());
        inputs.set_playing(11, true);
        assert_eq!(inputs.select_playback(&preference, None), Some(11));
        inputs.set_playing(12, true);
        assert_eq!(inputs.select_playback(&preference, Some(11)), Some(12));
        inputs.set_playing(10, true);
        assert_eq!(inputs.select_playback(&preference, Some(12)), Some(12));
    }
}
