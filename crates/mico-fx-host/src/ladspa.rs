//! LADSPA: the oldest and simplest Linux plugin format (`ladspa.h`, hand-written FFI).

use std::ffi::{CStr, c_char, c_int, c_ulong, c_void};
use std::path::Path;
use std::sync::Arc;

use libloading::Library;
use mico_ipc::{MeterInfo, ParamInfo, ParamKind, PluginFormat, PluginInfo};

use crate::effect::{ChannelBuffers, Effect, MAX_BLOCK, SAMPLE_RATE, sanitize};

const PORT_INPUT: c_int = 0x1;
const PORT_OUTPUT: c_int = 0x2;
const PORT_CONTROL: c_int = 0x4;
const PORT_AUDIO: c_int = 0x8;

const HINT_BOUNDED_BELOW: c_int = 0x1;
const HINT_BOUNDED_ABOVE: c_int = 0x2;
const HINT_TOGGLED: c_int = 0x4;
const HINT_SAMPLE_RATE: c_int = 0x8;
const HINT_LOGARITHMIC: c_int = 0x10;
const HINT_INTEGER: c_int = 0x20;
const HINT_DEFAULT_MASK: c_int = 0x3C0;

#[repr(C)]
struct RangeHint {
    hint: c_int,
    lower: f32,
    upper: f32,
}

#[repr(C)]
struct Descriptor {
    unique_id: c_ulong,
    label: *const c_char,
    properties: c_int,
    name: *const c_char,
    maker: *const c_char,
    copyright: *const c_char,
    port_count: c_ulong,
    port_descriptors: *const c_int,
    port_names: *const *const c_char,
    port_range_hints: *const RangeHint,
    implementation_data: *mut c_void,
    instantiate: Option<unsafe extern "C" fn(*const Descriptor, c_ulong) -> *mut c_void>,
    connect_port: Option<unsafe extern "C" fn(*mut c_void, c_ulong, *mut f32)>,
    activate: Option<unsafe extern "C" fn(*mut c_void)>,
    run: Option<unsafe extern "C" fn(*mut c_void, c_ulong)>,
    run_adding: Option<unsafe extern "C" fn(*mut c_void, c_ulong)>,
    set_run_adding_gain: Option<unsafe extern "C" fn(*mut c_void, f32)>,
    deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
}

type DescriptorFn = unsafe extern "C" fn(c_ulong) -> *const Descriptor;

fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: LADSPA strings are NUL-terminated and live as long as the library.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PortRole {
    AudioIn,
    AudioOut,
    Param(usize),
    Meter(usize),
    Latency,
    Other,
}

struct Ports {
    roles: Vec<PortRole>,
    params: Vec<ParamInfo>,
    meters: Vec<MeterInfo>,
    audio_in: usize,
    audio_out: usize,
}

fn default_of(h: &RangeHint, lo: f32, hi: f32, log: bool) -> f32 {
    let mix = |f: f32| {
        if log && lo > 0.0 && hi > 0.0 {
            (lo.ln() * (1.0 - f) + hi.ln() * f).exp()
        } else {
            lo * (1.0 - f) + hi * f
        }
    };
    match h.hint & HINT_DEFAULT_MASK {
        0x40 => lo,
        0x80 => mix(0.25),
        0xC0 => mix(0.5),
        0x100 => mix(0.75),
        0x140 => hi,
        0x200 => 0.0,
        0x240 => 1.0,
        0x280 => 100.0,
        0x2C0 => 440.0,
        _ => {
            if lo <= 0.0 && hi >= 0.0 {
                0.0
            } else {
                lo
            }
        }
    }
}

/// # Safety
/// `d` must be a valid descriptor from a loaded library.
unsafe fn ports(d: &Descriptor) -> Ports {
    let mut p = Ports {
        roles: Vec::new(),
        params: Vec::new(),
        meters: Vec::new(),
        audio_in: 0,
        audio_out: 0,
    };
    for i in 0..d.port_count as usize {
        // SAFETY: arrays have port_count entries (LADSPA contract).
        let (pd, name, h) = unsafe {
            (
                *d.port_descriptors.add(i),
                cstr(*d.port_names.add(i)),
                &*d.port_range_hints.add(i),
            )
        };
        let role = if pd & PORT_AUDIO != 0 {
            if pd & PORT_INPUT != 0 {
                p.audio_in += 1;
                PortRole::AudioIn
            } else if pd & PORT_OUTPUT != 0 {
                p.audio_out += 1;
                PortRole::AudioOut
            } else {
                PortRole::Other
            }
        } else if pd & PORT_CONTROL != 0 {
            let sr = if h.hint & HINT_SAMPLE_RATE != 0 {
                SAMPLE_RATE as f32
            } else {
                1.0
            };
            let toggled = h.hint & HINT_TOGGLED != 0;
            let lo = if toggled {
                0.0
            } else if h.hint & HINT_BOUNDED_BELOW != 0 {
                h.lower * sr
            } else {
                0.0
            };
            let hi = if toggled {
                1.0
            } else if h.hint & HINT_BOUNDED_ABOVE != 0 {
                h.upper * sr
            } else {
                lo.max(0.0) + 1.0
            };
            let log = h.hint & HINT_LOGARITHMIC != 0;
            if pd & PORT_INPUT != 0 {
                let kind = if toggled {
                    ParamKind::Toggle
                } else if h.hint & HINT_INTEGER != 0 {
                    ParamKind::Int
                } else {
                    ParamKind::Float
                };
                p.params.push(ParamInfo {
                    slider_max: None,
                    key: i.to_string(),
                    name,
                    min: lo,
                    max: hi,
                    default: sanitize(default_of(h, lo, hi, log), lo, hi),
                    unit: String::new(),
                    kind,
                    choices: vec![],
                    widget: None,
                    log,
                });
                PortRole::Param(p.params.len() - 1)
            } else if name.eq_ignore_ascii_case("latency") || name == "_latency" {
                PortRole::Latency
            } else {
                p.meters.push(MeterInfo {
                    key: i.to_string(),
                    name,
                    min: lo,
                    max: hi,
                });
                PortRole::Meter(p.meters.len() - 1)
            }
        } else {
            PortRole::Other
        };
        p.roles.push(role);
    }
    p
}

fn unsupported_reason(p: &Ports, d: &Descriptor) -> Option<String> {
    if p.audio_in == 0 || p.audio_out == 0 {
        return Some("not an audio effect (needs audio input and output)".into());
    }
    if p.audio_in > 8 || p.audio_out > 8 {
        return Some("too many audio channels".into());
    }
    if p.roles.contains(&PortRole::Other) {
        return Some("has ports Mico does not understand".into());
    }
    if d.instantiate.is_none() || d.connect_port.is_none() || d.run.is_none() {
        return Some("incomplete plugin".into());
    }
    None
}

fn info_of(d: &Descriptor, path: &Path, p: &Ports) -> PluginInfo {
    PluginInfo {
        reference: format!("ladspa:{}", d.unique_id),
        format: PluginFormat::Ladspa,
        name: cstr(d.name),
        vendor: cstr(d.maker),
        path: path.display().to_string(),
        note_input: false,
        native_editor: false,
        sidechain_inputs: 0,
        audio_inputs: p.audio_in as u32,
        audio_outputs: p.audio_out as u32,
        params: p.params.clone(),
        meters: p.meters.clone(),
        unsupported: unsupported_reason(p, d),
    }
}

fn open(path: &Path) -> Result<(Arc<Library>, DescriptorFn), String> {
    // SAFETY: loading a plugin library runs its initialisers; that is what a host does. This
    // runs inside the isolated host or scan process.
    let lib = unsafe { Library::new(path) }.map_err(|e| e.to_string())?;
    // SAFETY: symbol type per ladspa.h.
    let f: DescriptorFn = unsafe {
        *lib.get::<DescriptorFn>(b"ladspa_descriptor\0")
            .map_err(|_| "not a LADSPA library".to_string())?
    };
    Ok((Arc::new(lib), f))
}

/// Lists the plugins in one LADSPA library.
pub fn scan_file(path: &Path) -> Result<Vec<PluginInfo>, String> {
    let (_lib, f) = open(path)?;
    let mut out = Vec::new();
    for i in 0.. {
        // SAFETY: calling the library's descriptor function; null ends the list.
        let d = unsafe { f(i) };
        if d.is_null() {
            break;
        }
        // SAFETY: valid descriptor.
        let d = unsafe { &*d };
        let p = unsafe { ports(d) };
        out.push(info_of(d, path, &p));
    }
    Ok(out)
}

pub struct LadspaEffect {
    _lib: Arc<Library>,
    desc: *const Descriptor,
    handle: *mut c_void,
    info: PluginInfo,
    roles: Vec<PortRole>,
    /// Control values; stable addresses connected to the ports.
    controls: Box<[f32]>,
    param_ports: Vec<usize>,
    meter_ports: Vec<usize>,
    latency_port: Option<usize>,
    bufs: ChannelBuffers,
    connected_len: usize,
}

// SAFETY: the instance is used by one thread at a time (moved from main to audio thread and
// back); LADSPA instances are not tied to a thread.
unsafe impl Send for LadspaEffect {}

impl LadspaEffect {
    pub fn load(path: &Path, unique_id: &str) -> Result<Self, String> {
        let want: c_ulong = unique_id.parse().map_err(|_| "bad LADSPA id".to_string())?;
        let (lib, f) = open(path)?;
        let mut found = None;
        for i in 0.. {
            // SAFETY: as in scan_file.
            let d = unsafe { f(i) };
            if d.is_null() {
                break;
            }
            if unsafe { (*d).unique_id } == want {
                found = Some(d);
                break;
            }
        }
        let desc = found.ok_or_else(|| format!("no LADSPA plugin {want} in {}", path.display()))?;
        // SAFETY: valid descriptor.
        let d = unsafe { &*desc };
        let p = unsafe { ports(d) };
        let info = info_of(d, path, &p);
        if let Some(r) = &info.unsupported {
            return Err(r.clone());
        }
        // SAFETY: instantiate per contract.
        let handle = unsafe { (d.instantiate.unwrap())(desc, SAMPLE_RATE as c_ulong) };
        if handle.is_null() {
            return Err("plugin failed to instantiate".into());
        }
        let mut controls = vec![0.0f32; p.roles.len()].into_boxed_slice();
        let mut param_ports = vec![0; p.params.len()];
        let mut meter_ports = vec![0; p.meters.len()];
        let mut latency_port = None;
        for (i, r) in p.roles.iter().enumerate() {
            match *r {
                PortRole::Param(k) => {
                    param_ports[k] = i;
                    controls[i] = p.params[k].default;
                }
                PortRole::Meter(k) => meter_ports[k] = i,
                PortRole::Latency => latency_port = Some(i),
                _ => {}
            }
        }
        let mut e = LadspaEffect {
            _lib: lib,
            desc,
            handle,
            roles: p.roles,
            controls,
            param_ports,
            meter_ports,
            latency_port,
            bufs: ChannelBuffers::new(p.audio_in, p.audio_out),
            info,
            connected_len: 0,
        };
        // SAFETY: connecting every control port to its stable slot.
        unsafe {
            let connect = d.connect_port.unwrap();
            for i in 0..e.roles.len() {
                if !matches!(e.roles[i], PortRole::AudioIn | PortRole::AudioOut) {
                    connect(e.handle, i as c_ulong, e.controls.as_mut_ptr().add(i));
                }
            }
            e.connect_audio();
            if let Some(a) = d.activate {
                a(e.handle);
            }
        }
        Ok(e)
    }

    /// # Safety
    /// Instance valid; buffers are never reallocated afterwards.
    unsafe fn connect_audio(&mut self) {
        // SAFETY: valid descriptor/instance.
        let connect = unsafe { (*self.desc).connect_port.unwrap() };
        let (mut ai, mut ao) = (0, 0);
        for i in 0..self.roles.len() {
            match self.roles[i] {
                PortRole::AudioIn => {
                    unsafe {
                        connect(self.handle, i as c_ulong, self.bufs.inputs[ai].as_mut_ptr())
                    };
                    ai += 1;
                }
                PortRole::AudioOut => {
                    unsafe {
                        connect(
                            self.handle,
                            i as c_ulong,
                            self.bufs.outputs[ao].as_mut_ptr(),
                        )
                    };
                    ao += 1;
                }
                _ => {}
            }
        }
        self.connected_len = MAX_BLOCK;
    }
}

impl Effect for LadspaEffect {
    fn info(&self) -> &PluginInfo {
        &self.info
    }

    fn values(&self) -> Vec<f32> {
        self.param_ports.iter().map(|&p| self.controls[p]).collect()
    }

    fn latency(&self) -> u32 {
        self.latency_port
            .map_or(0, |p| self.controls[p].max(0.0) as u32)
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if let (Some(&port), Some(pi)) = (self.param_ports.get(index), self.info.params.get(index))
        {
            self.controls[port] = sanitize(value, pi.min, pi.max);
        }
    }

    fn process_stereo(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], meters: &mut [f32]) {
        let n = input[0].len().min(input[1].len()).min(MAX_BLOCK);
        self.bufs.load([&input[0][..n], &input[1][..n]]);
        // SAFETY: ports connected to buffers of MAX_BLOCK samples; n <= MAX_BLOCK.
        unsafe { ((*self.desc).run.unwrap())(self.handle, n as c_ulong) };
        let [ol, or] = output;
        self.bufs.store([&mut ol[..n], &mut or[..n]]);
        for (m, &p) in meters.iter_mut().zip(&self.meter_ports) {
            *m = self.controls[p];
        }
    }
}

impl Drop for LadspaEffect {
    fn drop(&mut self) {
        // SAFETY: tearing down our own instance, once.
        unsafe {
            let d = &*self.desc;
            if let Some(f) = d.deactivate {
                f(self.handle);
            }
            if let Some(f) = d.cleanup {
                f(self.handle);
            }
        }
    }
}
