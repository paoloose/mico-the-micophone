//! Backend-independent pieces of the audio I/O layer.
//!
//! A backend (PipeWire or PulseAudio on Linux, Core Audio on macOS, WASAPI on Windows) owns three audio streams:
//!
//! - **capture** from the real microphone → [`rt::CaptureSide`] pushes mono samples into a ring;
//! - **source** published as the virtual microphone → its callback drives [`rt::TickSide`],
//!   which pulls the mic, runs the engine and writes the virtual-mic output;
//! - **monitor** playback to your headphones → [`rt::MonitorSide`] pulls from a ring that the
//!   tick fills.
//!
//! Streams can be recreated at any time (device changes, unplug, server restart): the backend
//! creates new rings through [`rt::TickControl`], and the old ring halves come back to the
//! control thread to be freed there.

pub mod apps;
pub mod detect;
pub mod drift;
pub mod jitter;
pub mod rt;

use serde::{Deserialize, Serialize};

pub use mico_graph::Application;

/// Which audio server implementation is in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackendKind {
    PipeWire,
    Pulse,
    /// macOS.
    #[serde(rename = "coreaudio")]
    CoreAudio,
    /// Windows.
    Wasapi,
}

impl BackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BackendKind::PipeWire => "pipewire",
            BackendKind::Pulse => "pulse",
            BackendKind::CoreAudio => "coreaudio",
            BackendKind::Wasapi => "wasapi",
        }
    }
}

impl std::fmt::Display for BackendKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Direction of a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceClass {
    /// Microphone-like input.
    Source,
    /// Speaker-like output.
    Sink,
}

/// An audio device as reported by the sound server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Stable server-side name (`node.name` / Pulse device name).
    pub name: String,
    /// Human readable name.
    pub description: String,
    pub class: DeviceClass,
    /// Driver API (`alsa`, `bluez5`, ...), empty if unknown.
    pub api: String,
    pub is_default: bool,
}

impl DeviceInfo {
    /// Whether this is a Bluetooth device (adds noticeable latency when used as a monitor).
    pub fn is_bluetooth(&self) -> bool {
        self.api.starts_with("bluez") || self.api == "bluetooth" || self.name.starts_with("bluez_")
    }
}

/// Which real microphone to capture.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceSelector {
    /// The system default device (never Mico's own devices).
    #[default]
    Default,
    /// A device by its server-side name.
    Named(String),
    /// No device.
    None,
}

/// How a multi-channel microphone is reduced to mono.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MicChannelMode {
    /// Average of all channels (done by the sound server).
    #[default]
    MonoMix,
    Left,
    Right,
}

/// When the real microphone is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MicOpen {
    /// Only while some application records the virtual mic (no mic-in-use indicator otherwise).
    #[default]
    OnDemand,
    Always,
}

/// Settings a backend is started with.
#[derive(Debug, Clone, PartialEq)]
pub struct BackendConfig {
    /// Server-side name of the virtual microphone.
    pub node_name: String,
    /// Name shown to users in other apps.
    pub description: String,
    /// Requested processing block size in frames at 48 kHz.
    pub latency_frames: u32,
    pub mic: DeviceSelector,
    pub monitor: DeviceSelector,
    pub mic_channel_mode: MicChannelMode,
    pub mic_open: MicOpen,
    pub application_sources: Vec<Application>,
    /// Source keys ([`Application::source_key`]) of the applications that play only into
    /// Mico: their usual output stops getting them while they are captured.
    pub exclusive_applications: std::collections::BTreeSet<String>,
    /// Allow the virtual mic to become the system default input.
    pub make_default: bool,
    /// Unique id of this daemon instance, stored on every object Mico creates.
    pub instance: String,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            node_name: "mico_mic".into(),
            description: "Mico Mic".into(),
            latency_frames: 256,
            mic: DeviceSelector::Default,
            monitor: DeviceSelector::Default,
            mic_channel_mode: MicChannelMode::MonoMix,
            mic_open: MicOpen::OnDemand,
            application_sources: Vec::new(),
            exclusive_applications: Default::default(),
            make_default: false,
            instance: format!("pid-{}", std::process::id()),
        }
    }
}

/// Property key marking objects created by Mico (feedback guard, stale cleanup).
pub const INSTANCE_PROP: &str = "mico.instance";
/// Property key holding the owning daemon's pid.
pub const PID_PROP: &str = "mico.pid";

/// Notifications from a backend to the daemon.
#[derive(Debug, Clone, PartialEq)]
pub enum BackendEvent {
    /// Connected to the audio server.
    Ready {
        server: String,
    },
    /// The virtual endpoint appeared or disappeared independently of the audio server.
    VirtualMicAvailable(bool),
    /// The device list changed.
    Devices(Vec<DeviceInfo>),
    Applications(Vec<Application>),
    /// The real microphone is connected and capturing (or ready to).
    MicConnected(DeviceInfo),
    /// The selected microphone disappeared or none is available.
    MicLost {
        name: Option<String>,
    },
    /// Monitor output is playing to this device (None = no monitor).
    MonitorConnected(Option<DeviceInfo>),
    /// Number of applications currently recording the virtual mic.
    Consumers(u32),
    /// The connection to the sound server was lost.
    Disconnected {
        reason: String,
    },
}

/// Callback receiving backend events; must be cheap and thread-safe.
pub type EventSink = Box<dyn Fn(BackendEvent) + Send + 'static>;

/// Requests the daemon can make to a running backend.
#[derive(Debug, Clone, PartialEq)]
pub enum BackendRequest {
    SetMic(DeviceSelector),
    SetMonitor(DeviceSelector),
    SetMicChannelMode(MicChannelMode),
    SetMicOpen(MicOpen),
    /// The applications to capture, and the source keys of those to take over entirely.
    SetApplications(Vec<Application>, std::collections::BTreeSet<String>),
    /// Re-emit the device list and current state.
    Refresh,
    Shutdown,
}

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("cannot connect to the sound server: {0}")]
    Connect(String),
    #[error("sound server error: {0}")]
    Server(String),
    #[error("backend is not running")]
    NotRunning,
}

/// Picks the microphone to capture: the named one if present, otherwise the default source,
/// never one of Mico's own devices. Falls back to the first hardware source.
pub fn resolve_device<'a>(
    selector: &DeviceSelector,
    devices: &'a [DeviceInfo],
    class: DeviceClass,
    default_name: Option<&str>,
    is_own: impl Fn(&DeviceInfo) -> bool,
) -> Option<&'a DeviceInfo> {
    let candidates = || devices.iter().filter(|d| d.class == class && !is_own(d));
    match selector {
        DeviceSelector::None => None,
        DeviceSelector::Named(name) => candidates().find(|d| &d.name == name),
        DeviceSelector::Default => default_name
            .and_then(|n| candidates().find(|d| d.name == n))
            .or_else(|| candidates().find(|d| d.api == "alsa"))
            .or_else(|| candidates().next()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, class: DeviceClass, api: &str) -> DeviceInfo {
        DeviceInfo {
            name: name.into(),
            description: name.into(),
            class,
            api: api.into(),
            is_default: false,
        }
    }

    #[test]
    fn default_mic_never_resolves_to_own_device() {
        let devs = vec![
            dev("mico_mic", DeviceClass::Source, ""),
            dev("bt_headset", DeviceClass::Source, "bluez5"),
            dev("alsa_input.usb", DeviceClass::Source, "alsa"),
            dev("alsa_output", DeviceClass::Sink, "alsa"),
        ];
        let own = |d: &DeviceInfo| d.name == "mico_mic";
        // default points at our own virtual mic -> falls back to the first ALSA source
        let got = resolve_device(
            &DeviceSelector::Default,
            &devs,
            DeviceClass::Source,
            Some("mico_mic"),
            own,
        );
        assert_eq!(got.unwrap().name, "alsa_input.usb");
        // a real default is honoured
        let got = resolve_device(
            &DeviceSelector::Default,
            &devs,
            DeviceClass::Source,
            Some("bt_headset"),
            own,
        );
        assert_eq!(got.unwrap().name, "bt_headset");
        // explicit own device is refused
        let got = resolve_device(
            &DeviceSelector::Named("mico_mic".into()),
            &devs,
            DeviceClass::Source,
            None,
            own,
        );
        assert!(got.is_none());
        // missing named device -> none (caller reports MicLost)
        let got = resolve_device(
            &DeviceSelector::Named("gone".into()),
            &devs,
            DeviceClass::Source,
            None,
            own,
        );
        assert!(got.is_none());
        assert!(
            resolve_device(&DeviceSelector::None, &devs, DeviceClass::Source, None, own).is_none()
        );
        // class is respected
        let got = resolve_device(
            &DeviceSelector::Default,
            &devs,
            DeviceClass::Sink,
            None,
            own,
        );
        assert_eq!(got.unwrap().name, "alsa_output");
    }

    #[test]
    fn bluetooth_detection() {
        assert!(dev("bluez_output.84", DeviceClass::Sink, "").is_bluetooth());
        assert!(dev("x", DeviceClass::Sink, "bluez5").is_bluetooth());
        assert!(!dev("alsa_output", DeviceClass::Sink, "alsa").is_bluetooth());
    }
}
