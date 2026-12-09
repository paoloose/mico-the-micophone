//! Tracks the PipeWire graph (devices, links, defaults) and keeps the capture and monitor
//! streams pointed at the right devices.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Weak;
use std::time::{Duration, Instant};

use mico_backend::rt::{MonitorSide, TickControl};
use mico_backend::{
    BackendConfig, BackendEvent, BackendRequest, DeviceClass, DeviceInfo, DeviceSelector,
    EventSink, INSTANCE_PROP, MicOpen, resolve_device,
};
use pipewire as pw;
use pw::registry::GlobalObject;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;

use crate::applications::ApplicationInputs;
use crate::streams::{self, CAPTURE_NODE, MONITOR_NODE, OwnedStream};

/// Wait this long after the last graph change before rewiring (USB plug events come in bursts).
const SETTLE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
struct Node {
    info: DeviceInfo,
    own: bool,
}

struct Capture {
    stream: OwnedStream<mico_backend::rt::CaptureSide>,
    target: String,
    mode: mico_backend::MicChannelMode,
}

struct Monitor {
    _stream: OwnedStream<MonitorSide>,
    /// None = following the default output.
    target: Option<String>,
}

pub struct Graph {
    cfg: BackendConfig,
    core: pw::core::CoreRc,
    registry: pw::registry::RegistryWeak,
    tick: TickControl,
    events: EventSink,
    self_ref: Weak<RefCell<Graph>>,

    nodes: BTreeMap<u32, Node>,
    links: HashMap<u32, (u32, u32)>,
    default_source: Option<String>,
    default_sink: Option<String>,
    metadata: Option<(pw::metadata::Metadata, pw::metadata::MetadataListener)>,
    source_node: Option<u32>,

    capture: Option<Capture>,
    monitor: Option<Monitor>,
    applications: ApplicationInputs,
    playback_listeners: HashMap<u32, (pw::node::NodeListener, pw::node::Node)>,

    dirty: bool,
    last_change: Instant,
    reported_devices: Vec<DeviceInfo>,
    reported_consumers: Option<u32>,
    reported_mic: Option<Option<String>>,
    reported_monitor: Option<Option<String>>,
}

fn props_get<'a>(g: &'a GlobalObject<&DictRef>, key: &str) -> Option<&'a str> {
    g.props.and_then(|p| p.get(key))
}

/// Node globals rarely carry `device.api`; the node name prefix is reliable.
fn api_from_name(name: &str) -> &'static str {
    if name.starts_with("alsa_") {
        "alsa"
    } else if name.starts_with("bluez_") {
        "bluez5"
    } else if name.starts_with("v4l2_") || name.starts_with("libcamera_") {
        "video"
    } else {
        ""
    }
}

/// Extracts `"name"` from metadata values like `{ "name": "alsa_input..." }`.
fn metadata_name(value: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(value)
        .ok()?
        .get("name")?
        .as_str()
        .map(String::from)
}

impl Graph {
    pub fn new(
        cfg: BackendConfig,
        core: pw::core::CoreRc,
        registry: pw::registry::RegistryWeak,
        tick: TickControl,
        events: EventSink,
    ) -> Self {
        Self {
            cfg,
            core,
            registry,
            tick,
            events,
            self_ref: Weak::new(),
            nodes: BTreeMap::new(),
            links: HashMap::new(),
            default_source: None,
            default_sink: None,
            metadata: None,
            source_node: None,
            capture: None,
            monitor: None,
            applications: ApplicationInputs::default(),
            playback_listeners: HashMap::new(),
            dirty: true,
            last_change: Instant::now(),
            reported_devices: Vec::new(),
            reported_consumers: None,
            reported_mic: None,
            reported_monitor: None,
        }
    }

    pub fn set_self(&mut self, w: Weak<RefCell<Graph>>) {
        self.self_ref = w;
    }

    pub fn emit(&self, e: BackendEvent) {
        (self.events)(e);
    }

    fn touch(&mut self) {
        self.dirty = true;
        self.last_change = Instant::now();
    }

    pub fn set_source_node(&mut self, id: u32) {
        if self.source_node != Some(id) {
            self.source_node = Some(id);
            self.touch();
        }
    }

    fn is_own_name(&self, name: &str) -> bool {
        name == self.cfg.node_name
            || name == CAPTURE_NODE
            || name == MONITOR_NODE
            || name == streams::APP_SINK_NODE
    }

    pub fn on_global(&mut self, g: &GlobalObject<&DictRef>) {
        match g.type_ {
            ObjectType::Node => {
                let class = match props_get(g, "media.class") {
                    Some("Audio/Source") | Some("Audio/Source/Virtual") => DeviceClass::Source,
                    Some("Audio/Sink") => DeviceClass::Sink,
                    Some("Stream/Output/Audio") => {
                        if g.props
                            .is_some_and(|p| self.applications.add_playback(g.id, p))
                        {
                            self.listen_to_playback(g);
                            self.touch();
                        }
                        return;
                    }
                    _ => return,
                };
                let Some(name) = props_get(g, "node.name") else {
                    return;
                };
                let description = props_get(g, "node.description")
                    .or_else(|| props_get(g, "node.nick"))
                    .unwrap_or(name)
                    .to_string();
                let own = props_get(g, INSTANCE_PROP).is_some() || self.is_own_name(name);
                let info = DeviceInfo {
                    name: name.to_string(),
                    description,
                    class,
                    api: props_get(g, "device.api")
                        .map(String::from)
                        .unwrap_or_else(|| api_from_name(name).to_string()),
                    is_default: false,
                };
                self.nodes.insert(g.id, Node { info, own });
                self.touch();
            }
            ObjectType::Port => {
                if g.props.is_some_and(|p| self.applications.add_port(g.id, p)) {
                    self.touch();
                }
            }
            ObjectType::Link => {
                let parse = |k| props_get(g, k).and_then(|v| v.parse::<u32>().ok());
                if let (Some(o), Some(i)) = (parse("link.output.node"), parse("link.input.node")) {
                    self.links.insert(g.id, (o, i));
                    self.touch();
                }
            }
            ObjectType::Metadata
                if props_get(g, "metadata.name") == Some("default") && self.metadata.is_none() =>
            {
                self.bind_default_metadata(g);
            }
            _ => {}
        }
    }

    fn listen_to_playback(&mut self, global: &GlobalObject<&DictRef>) {
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let Ok(node) = registry.bind::<pw::node::Node, _>(global) else {
            return;
        };
        let id = global.id;
        let weak = self.self_ref.clone();
        let listener = node
            .add_listener_local()
            .info(move |info| {
                let Some(graph) = weak.upgrade() else { return };
                if let Ok(mut graph) = graph.try_borrow_mut() {
                    let playing = matches!(info.state(), pw::node::NodeState::Running);
                    let state_changed = graph.applications.set_playing(id, playing);
                    let props_changed = info
                        .props()
                        .is_some_and(|props| graph.applications.add_playback(id, props));
                    if state_changed || props_changed {
                        graph.touch();
                    }
                }
            })
            .register();
        self.playback_listeners.insert(id, (listener, node));
    }

    fn bind_default_metadata(&mut self, g: &GlobalObject<&DictRef>) {
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let md: pw::metadata::Metadata = match registry.bind(g) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "cannot bind default metadata");
                return;
            }
        };
        let weak = self.self_ref.clone();
        let listener = md
            .add_listener_local()
            .property(move |subject, key, _type, value| {
                let Some(g) = weak.upgrade() else { return 0 };
                let Ok(mut g) = g.try_borrow_mut() else {
                    return 0;
                };
                if subject != 0 {
                    // where a playback stream is sent: ours, for an app playing only into Mico
                    if matches!(key, Some("target.object") | None)
                        && g.applications.note_target(subject, value)
                    {
                        g.touch();
                    }
                    return 0;
                }
                let name = value.and_then(metadata_name);
                match key {
                    Some("default.audio.source") => g.default_source = name,
                    Some("default.audio.sink") => g.default_sink = name,
                    None => {
                        g.default_source = None;
                        g.default_sink = None;
                    }
                    _ => return 0,
                }
                g.touch();
                0
            })
            .register();
        self.metadata = Some((md, listener));
    }

    pub fn on_global_remove(&mut self, id: u32) {
        self.playback_listeners.remove(&id);
        if self.nodes.remove(&id).is_some()
            || self.links.remove(&id).is_some()
            || self.applications.remove(id)
        {
            self.touch();
        }
    }

    pub fn on_request(&mut self, r: BackendRequest) {
        match r {
            BackendRequest::SetMic(sel) => self.cfg.mic = sel,
            BackendRequest::SetMonitor(sel) => self.cfg.monitor = sel,
            BackendRequest::SetMicChannelMode(m) => self.cfg.mic_channel_mode = m,
            BackendRequest::SetMicOpen(m) => self.cfg.mic_open = m,
            BackendRequest::SetApplications(applications, exclusive) => {
                self.cfg.application_sources = applications;
                self.cfg.exclusive_applications = exclusive;
            }
            BackendRequest::Refresh => {
                self.applications.refresh();
                self.reported_devices.clear();
                self.reported_consumers = None;
                self.reported_mic = None;
                self.reported_monitor = None;
            }
            BackendRequest::Shutdown => {}
        }
        self.dirty = true;
        // explicit requests apply immediately
        self.last_change = Instant::now() - SETTLE;
        self.reconcile();
    }

    pub fn on_timer(&mut self) {
        self.tick.collect();
        if self.dirty && self.last_change.elapsed() >= SETTLE {
            self.reconcile();
        }
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        let mut v: Vec<DeviceInfo> = self
            .nodes
            .values()
            .filter(|n| !n.own)
            .map(|n| {
                let mut d = n.info.clone();
                d.is_default = match d.class {
                    DeviceClass::Source => self.default_source.as_deref() == Some(&d.name),
                    DeviceClass::Sink => self.default_sink.as_deref() == Some(&d.name),
                };
                d
            })
            .collect();
        v.sort_by(|a, b| (a.class as u8, &a.description).cmp(&(b.class as u8, &b.description)));
        v
    }

    fn consumers(&self) -> u32 {
        let Some(src) = self.source_node else {
            return 0;
        };
        let own_ids: BTreeSet<u32> = self
            .nodes
            .iter()
            .filter(|(_, n)| n.own)
            .map(|(id, _)| *id)
            .collect();
        let readers: BTreeSet<u32> = self
            .links
            .values()
            .filter(|(o, i)| *o == src && !own_ids.contains(i))
            .map(|(_, i)| *i)
            .collect();
        readers.len() as u32
    }

    fn reconcile(&mut self) {
        self.dirty = false;
        let devices = self.devices();
        if devices != self.reported_devices {
            self.reported_devices = devices.clone();
            self.emit(BackendEvent::Devices(devices.clone()));
        }
        let consumers = self.consumers();
        if self.reported_consumers != Some(consumers) {
            self.reported_consumers = Some(consumers);
            self.emit(BackendEvent::Consumers(consumers));
        }

        // --- microphone
        let wanted_mic = resolve_device(
            &self.cfg.mic,
            &devices,
            DeviceClass::Source,
            self.default_source.as_deref(),
            |d| self.is_own_name(&d.name),
        )
        .cloned();
        let should_run =
            wanted_mic.is_some() && (self.cfg.mic_open == MicOpen::Always || consumers > 0);
        let target = wanted_mic
            .as_ref()
            .filter(|_| should_run)
            .map(|d| d.name.clone());
        let current = self.capture.as_ref().map(|c| (c.target.clone(), c.mode));
        let desired = target.clone().map(|t| (t, self.cfg.mic_channel_mode));
        if current != desired {
            if let Some(old) = self.capture.take() {
                drop(old.stream);
            }
            match desired {
                Some((name, mode)) => {
                    let side = self.tick.new_mic_feed(mode);
                    match streams::create_capture(&self.core, &self.cfg, &name, side) {
                        Ok(stream) => {
                            self.capture = Some(Capture {
                                stream,
                                target: name,
                                mode,
                            })
                        }
                        Err(e) => {
                            tracing::error!(error = %e, mic = %name, "cannot open microphone");
                            self.tick.clear_mic_feed();
                        }
                    }
                }
                None => self.tick.clear_mic_feed(),
            }
        }
        // Report the selected mic even when it is closed because nobody listens.
        let mic_name = wanted_mic.as_ref().map(|d| d.name.clone());
        if self.reported_mic.as_ref() != Some(&mic_name) {
            self.reported_mic = Some(mic_name.clone());
            match wanted_mic {
                Some(d) => self.emit(BackendEvent::MicConnected(d)),
                None => self.emit(BackendEvent::MicLost {
                    name: match &self.cfg.mic {
                        DeviceSelector::Named(n) => Some(n.clone()),
                        _ => None,
                    },
                }),
            }
        }

        // --- monitor
        let (monitor_target, monitor_dev): (Option<Option<String>>, Option<DeviceInfo>) =
            match &self.cfg.monitor {
                DeviceSelector::None => (None, None),
                DeviceSelector::Default => {
                    let dev = resolve_device(
                        &DeviceSelector::Default,
                        &devices,
                        DeviceClass::Sink,
                        self.default_sink.as_deref(),
                        |d| self.is_own_name(&d.name),
                    )
                    .cloned();
                    (Some(None), dev)
                }
                DeviceSelector::Named(n) => {
                    match devices
                        .iter()
                        .find(|d| d.class == DeviceClass::Sink && &d.name == n)
                    {
                        Some(d) => (Some(Some(n.clone())), Some(d.clone())),
                        None => (None, None),
                    }
                }
            };
        let current = self.monitor.as_ref().map(|m| m.target.clone());
        if current != monitor_target {
            self.monitor = None;
            match &monitor_target {
                Some(t) => {
                    let side = self.tick.new_monitor_feed();
                    match streams::create_monitor(&self.core, &self.cfg, t.as_deref(), side) {
                        Ok(s) => {
                            self.monitor = Some(Monitor {
                                _stream: s,
                                target: t.clone(),
                            })
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "cannot open monitor output");
                            self.tick.clear_monitor_feed();
                        }
                    }
                }
                None => self.tick.clear_monitor_feed(),
            }
        }
        let mon_name = monitor_dev.as_ref().map(|d| d.name.clone());
        if self.reported_monitor.as_ref() != Some(&mon_name) {
            self.reported_monitor = Some(mon_name);
            self.emit(BackendEvent::MonitorConnected(monitor_dev));
        }
        if let Some(apps) = self.applications.changes() {
            self.emit(BackendEvent::Applications(apps));
        }
        let metadata = self.metadata.as_ref().map(|(md, _)| md);
        if self
            .applications
            .reconcile(&self.core, &self.cfg, &mut self.tick, metadata)
        {
            self.touch();
        }
    }

    /// Destroys capture and monitor streams (the source is owned by the caller).
    pub fn teardown(&mut self) {
        self.capture = None;
        self.monitor = None;
        let metadata = self.metadata.as_ref().map(|(md, _)| md);
        self.applications.clear(&mut self.tick, metadata);
        self.metadata = None;
        self.tick.clear_mic_feed();
        self.tick.clear_monitor_feed();
    }

    #[allow(dead_code)]
    pub fn capture_node(&self) -> Option<u32> {
        self.capture.as_ref().map(|c| c.stream.node_id())
    }
}

#[cfg(test)]
mod tests {
    use super::metadata_name;

    #[test]
    fn parses_metadata_names() {
        assert_eq!(
            metadata_name(r#"{ "name": "alsa_input.usb" }"#).as_deref(),
            Some("alsa_input.usb")
        );
        assert_eq!(metadata_name("garbage"), None);
        assert_eq!(metadata_name(r#"{"other":1}"#), None);
    }
}
