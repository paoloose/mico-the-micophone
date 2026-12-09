//! What the WASAPI backend should run, decided from a snapshot of the endpoints.
//!
//! Pure: no Windows calls, so every rule is tested on any platform. The Windows side reads the
//! endpoints into a [`Snapshot`], asks [`decide`] for a [`Plan`], and restarts a stream only
//! when the plan's choice for it changes.

use mico_backend::{
    BackendConfig, DeviceClass, DeviceInfo, DeviceSelector, MicOpen, resolve_device,
};

/// Which way an endpoint carries audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// A microphone or line in.
    Capture,
    /// Speakers or headphones.
    Render,
}

/// One active audio endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The endpoint id (`{0.0.1.00000000}.{guid}`): stable, what selectors name.
    pub id: String,
    /// What Windows shows: "Microphone (USB Audio Device)".
    pub name: String,
    pub flow: Flow,
    /// The bus the device sits on (`PKEY_Device_EnumeratorName`): USB, BTHENUM, HDAUDIO…
    pub enumerator: String,
    /// The audio adapter's name (`PKEY_DeviceInterface_FriendlyName`): for a USB device its
    /// product string.
    pub adapter: String,
}

impl Endpoint {
    /// Mico's own endpoints: the USB device Mico serves (Mico Mic and Mico App Sink).
    pub fn is_own(&self) -> bool {
        self.enumerator.eq_ignore_ascii_case("USB")
            && self.adapter == mico_usbip_mic::descriptors::PRODUCT
    }

    /// The `api` shown for the device.
    fn api(&self) -> &'static str {
        let e = self.enumerator.to_ascii_uppercase();
        if e.starts_with("BTH") {
            "bluetooth"
        } else if e == "USB" {
            "usb"
        } else if e == "HDAUDIO" {
            "builtin"
        } else {
            "wasapi"
        }
    }
}

/// The endpoints as read at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub endpoints: Vec<Endpoint>,
    pub default_capture: Option<String>,
    pub default_render: Option<String>,
    /// Apps recording Mico Mic.
    pub consumers: u32,
}

impl Snapshot {
    /// The device list the daemon shows: Mico's own endpoints left out, sorted like the other
    /// backends' lists.
    pub fn device_infos(&self) -> Vec<DeviceInfo> {
        let mut v: Vec<DeviceInfo> = self
            .endpoints
            .iter()
            .filter(|e| !e.is_own())
            .map(|e| DeviceInfo {
                name: e.id.clone(),
                description: e.name.clone(),
                class: match e.flow {
                    Flow::Capture => DeviceClass::Source,
                    Flow::Render => DeviceClass::Sink,
                },
                api: e.api().into(),
                is_default: match e.flow {
                    Flow::Capture => self.default_capture.as_deref() == Some(e.id.as_str()),
                    Flow::Render => self.default_render.as_deref() == Some(e.id.as_str()),
                },
            })
            .collect();
        v.sort_by(|a, b| (a.class as u8, &a.description).cmp(&(b.class as u8, &b.description)));
        v
    }

    /// Mico's own endpoint for `flow`: Mico Mic (capture) or Mico App Sink (render).
    pub fn own(&self, flow: Flow) -> Option<&Endpoint> {
        self.endpoints.iter().find(|e| e.flow == flow && e.is_own())
    }
}

/// What [`decide`] wants running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The device list to report.
    pub devices: Vec<DeviceInfo>,
    /// The selected microphone, reported even while closed (nobody records Mico Mic).
    pub mic: Option<DeviceInfo>,
    /// Whether the microphone is open now.
    pub mic_open: bool,
    /// The headphones playing the monitor mix.
    pub monitor: Option<DeviceInfo>,
    /// The endpoint ids of Mico Mic and Mico App Sink, once Windows made them.
    pub mico_mic: Option<String>,
    pub app_sink: Option<String>,
}

/// Decides devices for `cfg` on `snap`. Mico's own endpoints are never chosen: the default
/// device may be Mico Mic itself when an app made it so.
pub fn decide(cfg: &BackendConfig, snap: &Snapshot) -> Plan {
    let infos = snap.device_infos();
    let own = |_: &DeviceInfo| false; // own endpoints are already left out of `infos`
    let mic = resolve_device(
        &cfg.mic,
        &infos,
        DeviceClass::Source,
        snap.default_capture.as_deref(),
        own,
    )
    .cloned();
    let monitor = match &cfg.monitor {
        DeviceSelector::None => None,
        sel => resolve_device(
            sel,
            &infos,
            DeviceClass::Sink,
            snap.default_render.as_deref(),
            own,
        )
        .cloned(),
    };
    let mic_open = mic.is_some() && (cfg.mic_open == MicOpen::Always || snap.consumers > 0);
    Plan {
        devices: infos,
        mic,
        mic_open,
        monitor,
        mico_mic: snap.own(Flow::Capture).map(|e| e.id.clone()),
        app_sink: snap.own(Flow::Render).map(|e| e.id.clone()),
    }
}

/// The ports where Mico's device (this host and port, bus id 1-1) is attached, from
/// `usbip port`: a "Port NN" line, then the device's lines, one with its `usbip://` URL.
pub fn ports_of(listing: &str, port: u16) -> Vec<String> {
    let url = format!("127.0.0.1:{port}/{}", mico_usbip_mic::BUSID);
    let mut current = None;
    let mut found = Vec::new();
    for line in listing.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("Port ").or_else(|| t.strip_prefix("port ")) {
            current = rest
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .filter(|n| !n.is_empty())
                .map(str::to_string);
        } else if t.contains(&url)
            && let Some(p) = current.take()
        {
            found.push(p);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(id: &str, name: &str, flow: Flow, enumerator: &str, adapter: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: name.into(),
            flow,
            enumerator: enumerator.into(),
            adapter: adapter.into(),
        }
    }

    /// A laptop with its own speakers and microphone, a USB headset, Bluetooth headphones and
    /// Mico's device.
    fn laptop() -> Snapshot {
        Snapshot {
            endpoints: vec![
                ep(
                    "mic",
                    "Microphone Array (Realtek)",
                    Flow::Capture,
                    "HDAUDIO",
                    "Realtek",
                ),
                ep(
                    "spk",
                    "Speakers (Realtek)",
                    Flow::Render,
                    "HDAUDIO",
                    "Realtek",
                ),
                ep(
                    "hs-in",
                    "Headset Microphone (Jabra)",
                    Flow::Capture,
                    "USB",
                    "Jabra",
                ),
                ep("hs-out", "Headset (Jabra)", Flow::Render, "USB", "Jabra"),
                ep(
                    "bt",
                    "Headphones (WH-1000XM4)",
                    Flow::Render,
                    "BTHENUM",
                    "WH-1000XM4",
                ),
                ep("mico-mic", "Mico Mic (Mico)", Flow::Capture, "USB", "Mico"),
                ep("mico-sink", "Speakers (Mico)", Flow::Render, "USB", "Mico"),
            ],
            default_capture: Some("mic".into()),
            default_render: Some("spk".into()),
            consumers: 0,
        }
    }

    #[test]
    fn mico_s_own_endpoints_are_found_and_never_listed() {
        let s = laptop();
        let p = decide(&BackendConfig::default(), &s);
        assert_eq!(p.mico_mic.as_deref(), Some("mico-mic"));
        assert_eq!(p.app_sink.as_deref(), Some("mico-sink"));
        assert!(p.devices.iter().all(|d| !d.name.starts_with("mico")));
        assert_eq!(p.devices.len(), 5);
        let bt = p.devices.iter().find(|d| d.name == "bt").unwrap();
        assert!(bt.is_bluetooth());
        assert_eq!(
            p.devices.iter().find(|d| d.name == "hs-in").unwrap().api,
            "usb"
        );
        assert!(
            p.devices
                .iter()
                .find(|d| d.name == "mic")
                .unwrap()
                .is_default
        );
    }

    #[test]
    fn defaults_are_used_but_never_mico_itself() {
        let mut s = laptop();
        let p = decide(&BackendConfig::default(), &s);
        assert_eq!(p.mic.unwrap().name, "mic");
        assert_eq!(p.monitor.unwrap().name, "spk");
        // a call app made Mico Mic the default microphone: Mico still records the real one
        s.default_capture = Some("mico-mic".into());
        s.default_render = Some("mico-sink".into());
        let p = decide(&BackendConfig::default(), &s);
        let mic = p.mic.unwrap();
        assert_ne!(mic.name, "mico-mic");
        assert_ne!(p.monitor.unwrap().name, "mico-sink");
        assert!(["mic", "hs-in"].contains(&mic.name.as_str()));
    }

    #[test]
    fn named_devices_and_no_monitor() {
        let s = laptop();
        let cfg = BackendConfig {
            mic: DeviceSelector::Named("hs-in".into()),
            monitor: DeviceSelector::None,
            ..Default::default()
        };
        let p = decide(&cfg, &s);
        assert_eq!(p.mic.unwrap().name, "hs-in");
        assert_eq!(p.monitor, None);
        // a named device that went away leaves the mic unset
        let cfg = BackendConfig {
            mic: DeviceSelector::Named("gone".into()),
            ..Default::default()
        };
        assert_eq!(decide(&cfg, &s).mic, None);
    }

    #[test]
    fn the_mic_opens_only_while_someone_records_unless_always() {
        let mut s = laptop();
        let cfg = BackendConfig::default();
        assert!(!decide(&cfg, &s).mic_open);
        s.consumers = 1;
        assert!(decide(&cfg, &s).mic_open);
        s.consumers = 0;
        let always = BackendConfig {
            mic_open: MicOpen::Always,
            ..Default::default()
        };
        assert!(decide(&always, &s).mic_open);
        // without a microphone there is nothing to open
        let none = BackendConfig {
            mic: DeviceSelector::None,
            mic_open: MicOpen::Always,
            ..Default::default()
        };
        assert!(!decide(&none, &s).mic_open);
    }

    #[test]
    fn mico_s_ports_are_found_in_the_usbip_port_listing() {
        let listing = "Imported USB devices
====================
Port 01: <Port in Use> at Full Speed(12Mbps)
       unknown vendor : unknown product (1209:0001)
         ?-? -> usbip://127.0.0.1:3240/1-1
           -> remote bus/dev 001/002
Port 02: <Port in Use> at High Speed(480Mbps)
       SanDisk : Cruzer (0781:5567)
         ?-? -> usbip://192.168.1.9:3240/3-2
           -> remote bus/dev 003/002
";
        assert_eq!(ports_of(listing, 3240), ["01"]);
        assert!(ports_of(listing, 3241).is_empty());
        assert!(ports_of("", 3240).is_empty());
    }

    #[test]
    fn before_the_device_is_attached_there_is_no_mico_mic() {
        let mut s = laptop();
        s.endpoints.retain(|e| !e.is_own());
        let p = decide(&BackendConfig::default(), &s);
        assert_eq!(p.mico_mic, None);
        assert_eq!(p.app_sink, None);
        assert!(p.mic.is_some());
    }
}
