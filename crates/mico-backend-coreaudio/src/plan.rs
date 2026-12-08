//! What the Core Audio backend should run, decided from a snapshot of the system.
//!
//! Pure: no Core Audio calls, so every rule is tested on any platform. The macOS side reads
//! the devices into a [`Snapshot`], asks [`decide`] for a [`Plan`], and rebuilds its aggregate
//! device only when the plan's [`Plan::aggregate`] changes.
//!
//! One private aggregate device carries everything, so one callback per cycle does what three
//! PipeWire streams in one `node.group` do on Linux: read the microphone, run the engine, and
//! write Mico Mic and the headphones. The Mico Mic driver's device is the clock; the
//! microphone and headphones follow it with drift correction.

use mico_backend::{
    BackendConfig, DeviceClass, DeviceInfo, DeviceSelector, MicChannelMode, MicOpen, resolve_device,
};

/// The UID of the Mico Mic driver's device (a loopback: what the daemon plays to its output,
/// apps record from its input). The driver publishes the same string.
pub const MICO_DEVICE_UID: &str = "mico.virtual-mic";

/// A property of the driver's device: how many apps record Mico Mic (`u32`, global scope).
pub const CONSUMERS_PROPERTY: u32 = u32::from_be_bytes(*b"mcon");

/// Prefix of the private aggregate devices the backend creates.
pub const AGGREGATE_UID_PREFIX: &str = "mico.aggregate.";

/// How a device is attached, from `kAudioDevicePropertyTransportType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    BuiltIn,
    Usb,
    Bluetooth,
    Virtual,
    Aggregate,
    Other,
}

impl Transport {
    /// The `api` reported in [`DeviceInfo`].
    fn api(self) -> &'static str {
        match self {
            Transport::BuiltIn => "builtin",
            Transport::Usb => "usb",
            Transport::Bluetooth => "bluetooth",
            Transport::Virtual => "virtual",
            Transport::Aggregate => "aggregate",
            Transport::Other => "coreaudio",
        }
    }
}

/// One Core Audio device as the backend sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// Persistent UID (`kAudioDevicePropertyDeviceUID`): what selectors name.
    pub uid: String,
    pub name: String,
    pub transport: Transport,
    /// Channels of each input stream, in order.
    pub input_streams: Vec<u32>,
    /// Channels of each output stream, in order.
    pub output_streams: Vec<u32>,
}

impl Device {
    fn inputs(&self) -> u32 {
        self.input_streams.iter().sum()
    }

    fn outputs(&self) -> u32 {
        self.output_streams.iter().sum()
    }

    /// Mico's own devices: the driver and the aggregates.
    fn is_own(&self) -> bool {
        self.uid == MICO_DEVICE_UID || self.uid.starts_with(AGGREGATE_UID_PREFIX)
    }
}

/// The system as read at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub devices: Vec<Device>,
    pub default_input: Option<String>,
    pub default_output: Option<String>,
    /// Apps recording Mico Mic, as the driver counts them.
    pub consumers: u32,
}

impl Snapshot {
    /// The device list the daemon shows: one entry per direction a device has, Mico's own
    /// devices left out, sorted like the PipeWire backend's.
    pub fn device_infos(&self) -> Vec<DeviceInfo> {
        let mut v = Vec::new();
        for d in self.devices.iter().filter(|d| !d.is_own()) {
            for (class, has, default) in [
                (DeviceClass::Source, d.inputs() > 0, &self.default_input),
                (DeviceClass::Sink, d.outputs() > 0, &self.default_output),
            ] {
                if has {
                    v.push(DeviceInfo {
                        name: d.uid.clone(),
                        description: d.name.clone(),
                        class,
                        api: d.transport.api().into(),
                        is_default: default.as_deref() == Some(d.uid.as_str()),
                    });
                }
            }
        }
        v.sort_by(|a, b| (a.class as u8, &a.description).cmp(&(b.class as u8, &b.description)));
        v
    }

    fn device(&self, uid: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.uid == uid)
    }
}

/// One device inside the aggregate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubDevice {
    pub uid: String,
    /// Resample to follow the clock device (every sub-device but the clock).
    pub drift_correction: bool,
}

/// Where a role's audio sits in the aggregate's buffer list: the buffers (streams) it spans
/// and their channel counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// Index of the first buffer.
    pub first_buffer: usize,
    /// Channels of each buffer from `first_buffer` on.
    pub channels: Vec<u32>,
}

impl Span {
    /// Total channels.
    pub fn width(&self) -> u32 {
        self.channels.iter().sum()
    }

    /// The (buffer, channel within it) holding the span's `n`th channel.
    pub fn locate(&self, mut n: u32) -> Option<(usize, u32)> {
        for (i, &c) in self.channels.iter().enumerate() {
            if n < c {
                return Some((self.first_buffer + i, n));
            }
            n -= c;
        }
        None
    }
}

/// The aggregate device to build: sub-devices in order, the clock first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aggregate {
    pub devices: Vec<SubDevice>,
    /// Microphone input (absent while it stays closed).
    pub mic: Option<Span>,
    /// Mico Mic's output (the driver loops it back to apps).
    pub mico: Span,
    /// Headphones output.
    pub monitor: Option<Span>,
}

/// What [`decide`] wants running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The device list to report.
    pub devices: Vec<DeviceInfo>,
    /// The selected microphone, reported even while closed (nobody records Mico Mic).
    pub mic: Option<DeviceInfo>,
    /// The headphones playing the monitor mix.
    pub monitor: Option<DeviceInfo>,
    /// How a stereo microphone becomes mono.
    pub mic_mode: MicChannelMode,
    pub aggregate: Aggregate,
}

/// Why nothing can run.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    #[error("the Mico Mic driver is not installed (no device {MICO_DEVICE_UID})")]
    NoDriver,
}

/// Decides devices and the aggregate for `cfg` on `snap`.
pub fn decide(cfg: &BackendConfig, snap: &Snapshot) -> Result<Plan, PlanError> {
    let mico = snap.device(MICO_DEVICE_UID).ok_or(PlanError::NoDriver)?;
    let infos = snap.device_infos();
    let own = |_: &DeviceInfo| false; // own devices are already left out of `infos`

    let mic = resolve_device(
        &cfg.mic,
        &infos,
        DeviceClass::Source,
        snap.default_input.as_deref(),
        own,
    )
    .cloned();
    let monitor = match &cfg.monitor {
        DeviceSelector::None => None,
        sel => resolve_device(
            sel,
            &infos,
            DeviceClass::Sink,
            snap.default_output.as_deref(),
            own,
        )
        .cloned(),
    };
    let mic_open = mic.is_some() && (cfg.mic_open == MicOpen::Always || snap.consumers > 0);

    // the clock first, then the others in a stable order; a device used both ways is added
    // once
    let mut subs: Vec<&Device> = vec![mico];
    let mut add = |uid: &str| {
        if let Some(d) = snap.device(uid)
            && !subs.iter().any(|s| s.uid == d.uid)
        {
            subs.push(d);
        }
    };
    if mic_open && let Some(m) = &mic {
        add(&m.name);
    }
    if let Some(m) = &monitor {
        add(&m.name);
    }

    // buffers come in sub-device order, inputs and outputs counted separately
    let (mut in_buf, mut out_buf) = (0, 0);
    let (mut mic_span, mut mico_span, mut monitor_span) = (None, None, None);
    for d in &subs {
        let ins = Span {
            first_buffer: in_buf,
            channels: d.input_streams.clone(),
        };
        let outs = Span {
            first_buffer: out_buf,
            channels: d.output_streams.clone(),
        };
        in_buf += d.input_streams.len();
        out_buf += d.output_streams.len();
        if d.uid == MICO_DEVICE_UID {
            mico_span = Some(outs);
            continue;
        }
        if mic_open && mic.as_ref().is_some_and(|m| m.name == d.uid) {
            mic_span = Some(ins);
        }
        if monitor.as_ref().is_some_and(|m| m.name == d.uid) {
            monitor_span = Some(outs);
        }
    }
    let aggregate = Aggregate {
        devices: subs
            .iter()
            .enumerate()
            .map(|(i, d)| SubDevice {
                uid: d.uid.clone(),
                drift_correction: i > 0,
            })
            .collect(),
        mic: mic_span,
        mico: mico_span.expect("the clock device is the first sub-device"),
        monitor: monitor_span,
    };
    Ok(Plan {
        devices: infos,
        mic,
        monitor,
        mic_mode: cfg.mic_channel_mode,
        aggregate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(uid: &str, transport: Transport, ins: &[u32], outs: &[u32]) -> Device {
        Device {
            uid: uid.into(),
            name: format!("{uid} name"),
            transport,
            input_streams: ins.to_vec(),
            output_streams: outs.to_vec(),
        }
    }

    fn mac() -> Snapshot {
        Snapshot {
            devices: vec![
                dev("BuiltInMic", Transport::BuiltIn, &[1], &[]),
                dev("BuiltInSpeakers", Transport::BuiltIn, &[], &[2]),
                dev("USBHeadset", Transport::Usb, &[1], &[2]),
                dev("AirPods", Transport::Bluetooth, &[1], &[2]),
                dev(MICO_DEVICE_UID, Transport::Virtual, &[2], &[2]),
                dev("mico.aggregate.1", Transport::Aggregate, &[1, 2], &[2, 2]),
            ],
            default_input: Some("BuiltInMic".into()),
            default_output: Some("BuiltInSpeakers".into()),
            consumers: 1,
        }
    }

    #[test]
    fn without_the_driver_nothing_runs() {
        let mut snap = mac();
        snap.devices.retain(|d| d.uid != MICO_DEVICE_UID);
        assert_eq!(
            decide(&BackendConfig::default(), &snap),
            Err(PlanError::NoDriver)
        );
    }

    #[test]
    fn the_device_list_leaves_out_mico_and_splits_directions() {
        let infos = mac().device_infos();
        let names: Vec<_> = infos.iter().map(|d| (d.class, d.name.as_str())).collect();
        assert_eq!(
            names,
            [
                (DeviceClass::Source, "AirPods"),
                (DeviceClass::Source, "BuiltInMic"),
                (DeviceClass::Source, "USBHeadset"),
                (DeviceClass::Sink, "AirPods"),
                (DeviceClass::Sink, "BuiltInSpeakers"),
                (DeviceClass::Sink, "USBHeadset"),
            ]
        );
        let airpods = infos.iter().find(|d| d.name == "AirPods").unwrap();
        assert!(airpods.is_bluetooth());
        assert!(
            infos
                .iter()
                .find(|d| d.name == "BuiltInMic")
                .unwrap()
                .is_default
        );
    }

    #[test]
    fn defaults_make_a_three_device_aggregate_clocked_by_mico() {
        let plan = decide(&BackendConfig::default(), &mac()).unwrap();
        assert_eq!(plan.mic.unwrap().name, "BuiltInMic");
        assert_eq!(plan.monitor.unwrap().name, "BuiltInSpeakers");
        let agg = plan.aggregate;
        let subs: Vec<_> = agg
            .devices
            .iter()
            .map(|s| (s.uid.as_str(), s.drift_correction))
            .collect();
        assert_eq!(
            subs,
            [
                (MICO_DEVICE_UID, false),
                ("BuiltInMic", true),
                ("BuiltInSpeakers", true)
            ]
        );
        // Mico's loopback input is buffer 0; the mic follows it
        assert_eq!(
            agg.mic,
            Some(Span {
                first_buffer: 1,
                channels: vec![1]
            })
        );
        assert_eq!(
            agg.mico,
            Span {
                first_buffer: 0,
                channels: vec![2]
            }
        );
        // the mic has no outputs, so the speakers are the second output buffer
        assert_eq!(
            agg.monitor,
            Some(Span {
                first_buffer: 1,
                channels: vec![2]
            })
        );
    }

    #[test]
    fn a_headset_used_both_ways_is_added_once() {
        let cfg = BackendConfig {
            mic: DeviceSelector::Named("USBHeadset".into()),
            monitor: DeviceSelector::Named("USBHeadset".into()),
            ..BackendConfig::default()
        };
        let agg = decide(&cfg, &mac()).unwrap().aggregate;
        assert_eq!(agg.devices.len(), 2);
        assert_eq!(agg.mic.unwrap().first_buffer, 1);
        assert_eq!(agg.monitor.unwrap().first_buffer, 1);
    }

    #[test]
    fn the_mic_stays_closed_until_someone_records() {
        let mut snap = mac();
        snap.consumers = 0;
        let plan = decide(&BackendConfig::default(), &snap).unwrap();
        // still reported as the selected mic, but not in the aggregate
        assert_eq!(plan.mic.unwrap().name, "BuiltInMic");
        let agg = plan.aggregate;
        assert!(agg.mic.is_none());
        assert!(!agg.devices.iter().any(|d| d.uid == "BuiltInMic"));

        let always = BackendConfig {
            mic_open: MicOpen::Always,
            ..BackendConfig::default()
        };
        assert!(decide(&always, &snap).unwrap().aggregate.mic.is_some());
    }

    #[test]
    fn missing_or_disabled_devices_drop_out() {
        let cfg = BackendConfig {
            mic: DeviceSelector::Named("Unplugged".into()),
            monitor: DeviceSelector::None,
            ..BackendConfig::default()
        };
        let plan = decide(&cfg, &mac()).unwrap();
        assert!(plan.mic.is_none());
        assert!(plan.monitor.is_none());
        let agg = plan.aggregate;
        assert_eq!(agg.devices.len(), 1);
        assert!(agg.mic.is_none() && agg.monitor.is_none());
        // Mico's own devices are never chosen, even by name
        let cfg = BackendConfig {
            mic: DeviceSelector::Named(MICO_DEVICE_UID.into()),
            ..BackendConfig::default()
        };
        assert!(decide(&cfg, &mac()).unwrap().mic.is_none());
    }

    #[test]
    fn spans_locate_channels_across_mono_streams() {
        // some interfaces expose one mono stream per channel
        let s = Span {
            first_buffer: 3,
            channels: vec![1, 1, 2],
        };
        assert_eq!(s.width(), 4);
        assert_eq!(s.locate(0), Some((3, 0)));
        assert_eq!(s.locate(1), Some((4, 0)));
        assert_eq!(s.locate(3), Some((5, 1)));
        assert_eq!(s.locate(4), None);
    }
}
