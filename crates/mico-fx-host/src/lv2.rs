//! LV2 hosting through lilv, loaded at run time (`liblilv-0.so.0`) so Mico does not depend on
//! it: without lilv, LV2 is simply reported as unavailable.
//!
//! Features provided: `urid:map`, `urid:unmap`, `options:options` (block lengths, sample
//! rate), `buf-size:boundedBlockLength`. Atom ports get empty sequences (input) or scratch
//! space (output) and CV ports get silent buffers, so plugins with UI-communication ports work.
//! Plugins that *require* any other feature are listed as unsupported.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::ptr;
use std::sync::{Mutex, OnceLock};

use libloading::Library;
use mico_ipc::{MeterInfo, ParamInfo, ParamKind, PluginFormat, PluginInfo};

use crate::effect::{ChannelBuffers, Effect, MAX_BLOCK, SAMPLE_RATE, sanitize};

type P = *mut c_void;

macro_rules! lilv_api {
    ($($name:ident : fn($($arg:ty),*) -> $ret:ty;)*) => {
        #[allow(non_snake_case)]
        struct Lilv {
            _lib: Library,
            $($name: unsafe extern "C" fn($($arg),*) -> $ret,)*
        }
        impl Lilv {
            fn load() -> Result<Lilv, String> {
                // SAFETY: loading a well-known system library.
                let lib = unsafe { Library::new("liblilv-0.so.0") }
                    .map_err(|_| "liblilv is not installed".to_string())?;
                // SAFETY: symbol types follow lilv.h.
                unsafe {
                    Ok(Lilv {
                        $($name: *lib
                            .get::<unsafe extern "C" fn($($arg),*) -> $ret>(
                                concat!(stringify!($name), "\0").as_bytes(),
                            )
                            .map_err(|e| e.to_string())?,)*
                        _lib: lib,
                    })
                }
            }
        }
    };
}

lilv_api! {
    lilv_world_new: fn() -> P;
    lilv_world_load_all: fn(P) -> ();
    lilv_world_get_all_plugins: fn(P) -> P;
    lilv_plugins_begin: fn(P) -> P;
    lilv_plugins_next: fn(P, P) -> P;
    lilv_plugins_is_end: fn(P, P) -> bool;
    lilv_plugins_get: fn(P, P) -> P;
    lilv_plugins_get_by_uri: fn(P, P) -> P;
    lilv_new_uri: fn(P, *const c_char) -> P;
    lilv_node_free: fn(P) -> ();
    lilv_node_as_string: fn(P) -> *const c_char;
    lilv_plugin_get_uri: fn(P) -> P;
    lilv_plugin_get_name: fn(P) -> P;
    lilv_plugin_get_author_name: fn(P) -> P;
    lilv_plugin_get_bundle_uri: fn(P) -> P;
    lilv_plugin_get_num_ports: fn(P) -> u32;
    lilv_plugin_get_port_by_index: fn(P, u32) -> P;
    lilv_plugin_get_port_ranges_float: fn(P, *mut f32, *mut f32, *mut f32) -> ();
    lilv_plugin_get_required_features: fn(P) -> P;
    lilv_plugin_has_latency: fn(P) -> bool;
    lilv_plugin_get_latency_port_index: fn(P) -> u32;
    lilv_plugin_instantiate: fn(P, f64, *const *const Lv2Feature) -> *mut LilvInstance;
    lilv_instance_free: fn(*mut LilvInstance) -> ();
    lilv_nodes_begin: fn(P) -> P;
    lilv_nodes_next: fn(P, P) -> P;
    lilv_nodes_is_end: fn(P, P) -> bool;
    lilv_nodes_get: fn(P, P) -> P;
    lilv_nodes_free: fn(P) -> ();
    lilv_port_is_a: fn(P, P, P) -> bool;
    lilv_port_has_property: fn(P, P, P) -> bool;
    lilv_port_get_symbol: fn(P, P) -> P;
    lilv_port_get_name: fn(P, P) -> P;
    lilv_port_get: fn(P, P, P) -> P;
    lilv_file_uri_parse: fn(*const c_char, *mut *mut c_char) -> *mut c_char;
    lilv_free: fn(*mut c_void) -> ();
}

#[repr(C)]
pub struct Lv2Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct Lv2Descriptor {
    uri: *const c_char,
    instantiate: *const c_void,
    connect_port: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void)>,
    activate: Option<unsafe extern "C" fn(*mut c_void)>,
    run: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
    extension_data: *const c_void,
}

#[repr(C)]
pub struct LilvInstance {
    descriptor: *const Lv2Descriptor,
    handle: *mut c_void,
    pimpl: *mut c_void,
}

const LV2: &str = "http://lv2plug.in/ns/lv2core#";
const ATOM: &str = "http://lv2plug.in/ns/ext/atom#";

const SUPPORTED_FEATURES: &[&str] = &[
    "http://lv2plug.in/ns/ext/urid#map",
    "http://lv2plug.in/ns/ext/urid#unmap",
    "http://lv2plug.in/ns/ext/options#options",
    "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength",
    "http://lv2plug.in/ns/lv2core#isLive",
    "http://lv2plug.in/ns/lv2core#hardRTCapable",
    "http://lv2plug.in/ns/lv2core#inPlaceBroken",
];

// ---------------------------------------------------------------------------- URID map

struct Urids {
    by_uri: HashMap<String, u32>,
    by_id: Vec<CString>,
}

fn urids() -> &'static Mutex<Urids> {
    static U: OnceLock<Mutex<Urids>> = OnceLock::new();
    U.get_or_init(|| {
        Mutex::new(Urids {
            by_uri: HashMap::new(),
            by_id: Vec::new(),
        })
    })
}

fn map_uri(uri: &str) -> u32 {
    let mut u = urids().lock().unwrap();
    if let Some(&id) = u.by_uri.get(uri) {
        return id;
    }
    u.by_id.push(CString::new(uri).unwrap_or_default());
    let id = u.by_id.len() as u32;
    u.by_uri.insert(uri.to_string(), id);
    id
}

unsafe extern "C" fn urid_map(_h: *mut c_void, uri: *const c_char) -> u32 {
    if uri.is_null() {
        return 0;
    }
    // SAFETY: NUL-terminated per LV2.
    map_uri(&unsafe { CStr::from_ptr(uri) }.to_string_lossy())
}

unsafe extern "C" fn urid_unmap(_h: *mut c_void, id: u32) -> *const c_char {
    let u = urids().lock().unwrap();
    // CStrings are never removed, so the pointer stays valid for the process lifetime.
    u.by_id
        .get((id as usize).wrapping_sub(1))
        .map_or(ptr::null(), |c| c.as_ptr())
}

#[repr(C)]
struct UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

#[repr(C)]
struct UridUnmap {
    handle: *mut c_void,
    unmap: unsafe extern "C" fn(*mut c_void, u32) -> *const c_char,
}

#[repr(C)]
struct OptionsOption {
    context: u32,
    subject: u32,
    key: u32,
    size: u32,
    type_: u32,
    value: *const c_void,
}

/// Feature data shared by every instance (lives for the whole process).
struct Features {
    _map: Box<UridMap>,
    _unmap: Box<UridUnmap>,
    _options: Box<[OptionsOption]>,
    _values: Box<[i32; 3]>,
    _rate: Box<f32>,
    _uris: Vec<CString>,
    list: Vec<Lv2Feature>,
    ptrs: Vec<*const Lv2Feature>,
}

// SAFETY: immutable after construction.
unsafe impl Send for Features {}
unsafe impl Sync for Features {}

fn features() -> &'static Features {
    static F: OnceLock<Features> = OnceLock::new();
    F.get_or_init(|| {
        let mut map = Box::new(UridMap {
            handle: ptr::null_mut(),
            map: urid_map,
        });
        let mut unmap = Box::new(UridUnmap {
            handle: ptr::null_mut(),
            unmap: urid_unmap,
        });
        let values = Box::new([1i32, MAX_BLOCK as i32, 256]);
        let rate = Box::new(SAMPLE_RATE as f32);
        let int = map_uri(&format!("{ATOM}Int"));
        let float = map_uri(&format!("{ATOM}Float"));
        let bs = "http://lv2plug.in/ns/ext/buf-size#";
        let opt = |key: String, ty: u32, v: *const c_void| OptionsOption {
            context: 0,
            subject: 0,
            key: map_uri(&key),
            size: 4,
            type_: ty,
            value: v,
        };
        let mut options: Box<[OptionsOption]> = vec![
            opt(
                format!("{bs}minBlockLength"),
                int,
                (&values[0] as *const i32).cast(),
            ),
            opt(
                format!("{bs}maxBlockLength"),
                int,
                (&values[1] as *const i32).cast(),
            ),
            opt(
                format!("{bs}nominalBlockLength"),
                int,
                (&values[2] as *const i32).cast(),
            ),
            opt(
                "http://lv2plug.in/ns/ext/parameters#sampleRate".into(),
                float,
                (&*rate as *const f32).cast(),
            ),
            OptionsOption {
                context: 0,
                subject: 0,
                key: 0,
                size: 0,
                type_: 0,
                value: ptr::null(),
            },
        ]
        .into_boxed_slice();
        let uris: Vec<CString> = [
            "http://lv2plug.in/ns/ext/urid#map",
            "http://lv2plug.in/ns/ext/urid#unmap",
            "http://lv2plug.in/ns/ext/options#options",
            "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength",
        ]
        .iter()
        .map(|s| CString::new(*s).unwrap())
        .collect();
        let list = vec![
            Lv2Feature {
                uri: uris[0].as_ptr(),
                data: (&mut *map as *mut UridMap).cast(),
            },
            Lv2Feature {
                uri: uris[1].as_ptr(),
                data: (&mut *unmap as *mut UridUnmap).cast(),
            },
            Lv2Feature {
                uri: uris[2].as_ptr(),
                data: options.as_mut_ptr().cast(),
            },
            Lv2Feature {
                uri: uris[3].as_ptr(),
                data: ptr::null_mut(),
            },
        ];
        let mut f = Features {
            _map: map,
            _unmap: unmap,
            _options: options,
            _values: values,
            _rate: rate,
            _uris: uris,
            list,
            ptrs: Vec::new(),
        };
        f.ptrs = f.list.iter().map(|x| x as *const Lv2Feature).collect();
        f.ptrs.push(ptr::null());
        f
    })
}

// ---------------------------------------------------------------------------- world

struct World {
    api: Lilv,
    world: P,
    plugins: P,
    uris: HashMap<&'static str, P>,
}

// SAFETY: lilv's world is only used from the main thread of the host (behind a Mutex).
unsafe impl Send for World {}

fn world() -> Result<&'static Mutex<World>, String> {
    static W: OnceLock<Result<Mutex<World>, String>> = OnceLock::new();
    W.get_or_init(|| {
        let api = Lilv::load()?;
        // SAFETY: lilv API per lilv.h.
        unsafe {
            let world = (api.lilv_world_new)();
            (api.lilv_world_load_all)(world);
            let plugins = (api.lilv_world_get_all_plugins)(world);
            let mut uris = HashMap::new();
            for (k, v) in [
                ("input", format!("{LV2}InputPort")),
                ("output", format!("{LV2}OutputPort")),
                ("audio", format!("{LV2}AudioPort")),
                ("control", format!("{LV2}ControlPort")),
                ("cv", format!("{LV2}CVPort")),
                ("atom", format!("{ATOM}AtomPort")),
                ("optional", format!("{LV2}connectionOptional")),
                ("toggled", format!("{LV2}toggled")),
                ("integer", format!("{LV2}integer")),
                ("enumeration", format!("{LV2}enumeration")),
                ("sample_rate", format!("{LV2}sampleRate")),
                (
                    "log",
                    "http://lv2plug.in/ns/ext/port-props#logarithmic".to_string(),
                ),
                (
                    "unit",
                    "http://lv2plug.in/ns/extensions/units#unit".to_string(),
                ),
            ] {
                let c = CString::new(v).unwrap();
                uris.insert(k, (api.lilv_new_uri)(world, c.as_ptr()));
            }
            Ok(Mutex::new(World {
                api,
                world,
                plugins,
                uris,
            }))
        }
    })
    .as_ref()
    .map_err(|e| e.clone())
}

/// Whether LV2 can be hosted on this system (lilv installed).
pub fn available() -> Result<(), String> {
    world().map(|_| ())
}

fn node_str(api: &Lilv, n: P) -> String {
    if n.is_null() {
        return String::new();
    }
    // SAFETY: valid node.
    let s = unsafe { (api.lilv_node_as_string)(n) };
    if s.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
    }
}

fn take_str(api: &Lilv, n: P) -> String {
    let s = node_str(api, n);
    if !n.is_null() {
        // SAFETY: owned node returned by a lilv getter.
        unsafe { (api.lilv_node_free)(n) };
    }
    s
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Role {
    AudioIn,
    AudioOut,
    Param(usize),
    Meter(usize),
    Latency,
    AtomIn,
    AtomOut,
    Cv,
    Unconnected,
}

struct Described {
    info: PluginInfo,
    roles: Vec<Role>,
}

fn unit_label(uri: &str) -> &'static str {
    match uri.rsplit('#').next().unwrap_or("") {
        "db" => "dB",
        "ms" => "ms",
        "s" => "s",
        "hz" => "Hz",
        "khz" => "kHz",
        "pc" => "%",
        "semitone12TET" => "st",
        "cent" => "ct",
        _ => "",
    }
}

/// # Safety
/// `plugin` is a valid LilvPlugin of `w`.
unsafe fn describe(w: &World, plugin: P) -> Described {
    let api = &w.api;
    let u = |k: &str| w.uris[k];
    // SAFETY: lilv calls on a valid plugin.
    unsafe {
        let uri = node_str(api, (api.lilv_plugin_get_uri)(plugin));
        let name = take_str(api, (api.lilv_plugin_get_name)(plugin));
        let vendor = take_str(api, (api.lilv_plugin_get_author_name)(plugin));
        let bundle = node_str(api, (api.lilv_plugin_get_bundle_uri)(plugin));
        let path = {
            let c = CString::new(bundle.clone()).unwrap_or_default();
            let p = (api.lilv_file_uri_parse)(c.as_ptr(), ptr::null_mut());
            if p.is_null() {
                bundle.clone()
            } else {
                let s = CStr::from_ptr(p).to_string_lossy().into_owned();
                (api.lilv_free)(p.cast());
                s
            }
        };
        let n = (api.lilv_plugin_get_num_ports)(plugin) as usize;
        let (mut mins, mut maxs, mut defs) = (vec![0f32; n], vec![0f32; n], vec![0f32; n]);
        (api.lilv_plugin_get_port_ranges_float)(
            plugin,
            mins.as_mut_ptr(),
            maxs.as_mut_ptr(),
            defs.as_mut_ptr(),
        );
        let latency_port = (api.lilv_plugin_has_latency)(plugin)
            .then(|| (api.lilv_plugin_get_latency_port_index)(plugin) as usize);
        let mut roles = Vec::with_capacity(n);
        let (mut params, mut meters) = (Vec::new(), Vec::new());
        let (mut ins, mut outs) = (0u32, 0u32);
        let mut problem = None;
        for i in 0..n {
            let port = (api.lilv_plugin_get_port_by_index)(plugin, i as u32);
            let is = |k: &str| (api.lilv_port_is_a)(plugin, port, u(k));
            let has = |k: &str| (api.lilv_port_has_property)(plugin, port, u(k));
            let input = is("input");
            let role = if is("audio") {
                if input {
                    ins += 1;
                    Role::AudioIn
                } else {
                    outs += 1;
                    Role::AudioOut
                }
            } else if is("control") {
                let symbol = node_str(api, (api.lilv_port_get_symbol)(plugin, port));
                let pname = take_str(api, (api.lilv_port_get_name)(plugin, port));
                let sr = if has("sample_rate") {
                    SAMPLE_RATE as f32
                } else {
                    1.0
                };
                let toggled = has("toggled");
                let (mut lo, mut hi) = (mins[i] * sr, maxs[i] * sr);
                if toggled {
                    (lo, hi) = (0.0, 1.0);
                }
                if !lo.is_finite() {
                    lo = 0.0;
                }
                if !hi.is_finite() || hi <= lo {
                    hi = lo + 1.0;
                }
                if Some(i) == latency_port && !input {
                    Role::Latency
                } else if input {
                    let unit_node = (api.lilv_port_get)(plugin, port, u("unit"));
                    let unit = unit_label(&take_str(api, unit_node)).to_string();
                    let kind = if toggled {
                        ParamKind::Toggle
                    } else if has("integer") || has("enumeration") {
                        ParamKind::Int
                    } else {
                        ParamKind::Float
                    };
                    let d = if defs[i].is_finite() {
                        defs[i] * sr
                    } else {
                        lo
                    };
                    params.push(ParamInfo {
                        key: symbol,
                        name: pname,
                        min: lo,
                        max: hi,
                        default: sanitize(d, lo, hi),
                        unit,
                        kind,
                        choices: vec![],
                        widget: None,
                        log: has("log"),
                    });
                    Role::Param(params.len() - 1)
                } else {
                    meters.push(MeterInfo {
                        key: symbol,
                        name: pname,
                        min: lo,
                        max: hi,
                    });
                    Role::Meter(meters.len() - 1)
                }
            } else if is("atom") {
                if input { Role::AtomIn } else { Role::AtomOut }
            } else if is("cv") {
                Role::Cv
            } else if has("optional") {
                Role::Unconnected
            } else {
                problem = Some("has a port type Mico does not support".to_string());
                Role::Unconnected
            };
            roles.push(role);
        }
        let req = (api.lilv_plugin_get_required_features)(plugin);
        if !req.is_null() {
            let mut it = (api.lilv_nodes_begin)(req);
            while !(api.lilv_nodes_is_end)(req, it) {
                let f = node_str(api, (api.lilv_nodes_get)(req, it));
                if !SUPPORTED_FEATURES.contains(&f.as_str()) && problem.is_none() {
                    problem = Some(format!("needs LV2 feature {f}"));
                }
                it = (api.lilv_nodes_next)(req, it);
            }
            (api.lilv_nodes_free)(req);
        }
        if problem.is_none() && (ins == 0 || outs == 0) {
            problem = Some("not an audio effect (needs audio input and output)".into());
        }
        if problem.is_none() && (ins > 8 || outs > 8) {
            problem = Some("too many audio channels".into());
        }
        Described {
            info: PluginInfo {
                reference: format!("lv2:{uri}"),
                format: PluginFormat::Lv2,
                name,
                vendor,
                path,
                audio_inputs: ins,
                audio_outputs: outs,
                params,
                meters,
                unsupported: problem,
            },
            roles,
        }
    }
}

/// Lists every installed LV2 plugin (reads metadata only; runs no plugin code).
pub fn scan() -> Result<Vec<PluginInfo>, String> {
    let w = world()?.lock().unwrap();
    let mut out = Vec::new();
    // SAFETY: iterating lilv's plugin collection.
    unsafe {
        let mut it = (w.api.lilv_plugins_begin)(w.plugins);
        while !(w.api.lilv_plugins_is_end)(w.plugins, it) {
            let p = (w.api.lilv_plugins_get)(w.plugins, it);
            out.push(describe(&w, p).info);
            it = (w.api.lilv_plugins_next)(w.plugins, it);
        }
    }
    Ok(out)
}

const ATOM_CAPACITY: usize = 8192;

pub struct Lv2Effect {
    instance: *mut LilvInstance,
    free: unsafe extern "C" fn(*mut LilvInstance),
    info: PluginInfo,
    controls: Box<[f32]>,
    param_ports: Vec<usize>,
    meter_ports: Vec<usize>,
    latency_port: Option<usize>,
    bufs: ChannelBuffers,
    /// One aligned buffer per atom port (u64 for 8-byte alignment).
    atoms: Vec<(usize, bool, Box<[u64]>)>,
    _cv: Vec<Box<[f32]>>,
    seq_urid: u32,
    chunk_urid: u32,
}

// SAFETY: one thread at a time uses the instance (LV2 instances are not thread-bound).
unsafe impl Send for Lv2Effect {}

impl Lv2Effect {
    pub fn load(uri: &str) -> Result<Self, String> {
        let w = world()?.lock().unwrap();
        let api = &w.api;
        let c = CString::new(uri).map_err(|e| e.to_string())?;
        // SAFETY: lilv calls with valid arguments.
        unsafe {
            let node = (api.lilv_new_uri)(w.world, c.as_ptr());
            let plugin = (api.lilv_plugins_get_by_uri)(w.plugins, node);
            (api.lilv_node_free)(node);
            if plugin.is_null() {
                return Err(format!("LV2 plugin {uri} is not installed"));
            }
            let d = describe(&w, plugin);
            if let Some(r) = &d.info.unsupported {
                return Err(r.clone());
            }
            let f = features();
            let instance =
                (api.lilv_plugin_instantiate)(plugin, SAMPLE_RATE as f64, f.ptrs.as_ptr());
            if instance.is_null() {
                return Err("plugin failed to instantiate".into());
            }
            let mut e = Lv2Effect {
                instance,
                free: api.lilv_instance_free,
                controls: vec![0.0; d.roles.len()].into_boxed_slice(),
                param_ports: vec![0; d.info.params.len()],
                meter_ports: vec![0; d.info.meters.len()],
                latency_port: None,
                bufs: ChannelBuffers::new(
                    d.info.audio_inputs as usize,
                    d.info.audio_outputs as usize,
                ),
                atoms: Vec::new(),
                _cv: Vec::new(),
                seq_urid: map_uri(&format!("{ATOM}Sequence")),
                chunk_urid: map_uri(&format!("{ATOM}Chunk")),
                info: d.info,
            };
            let desc = &*(*instance).descriptor;
            let handle = (*instance).handle;
            let connect = desc.connect_port.ok_or("bad plugin")?;
            let (mut ai, mut ao) = (0, 0);
            for (i, r) in d.roles.iter().enumerate() {
                let p: *mut c_void = match *r {
                    Role::AudioIn => {
                        ai += 1;
                        e.bufs.inputs[ai - 1].as_mut_ptr().cast()
                    }
                    Role::AudioOut => {
                        ao += 1;
                        e.bufs.outputs[ao - 1].as_mut_ptr().cast()
                    }
                    Role::Param(k) => {
                        e.param_ports[k] = i;
                        e.controls[i] = e.info.params[k].default;
                        e.controls.as_mut_ptr().add(i).cast()
                    }
                    Role::Meter(k) => {
                        e.meter_ports[k] = i;
                        e.controls.as_mut_ptr().add(i).cast()
                    }
                    Role::Latency => {
                        e.latency_port = Some(i);
                        e.controls.as_mut_ptr().add(i).cast()
                    }
                    Role::AtomIn | Role::AtomOut => {
                        let mut b = vec![0u64; ATOM_CAPACITY / 8].into_boxed_slice();
                        let p = b.as_mut_ptr().cast();
                        e.atoms.push((i, *r == Role::AtomIn, b));
                        p
                    }
                    Role::Cv => {
                        let mut b = vec![0f32; MAX_BLOCK].into_boxed_slice();
                        let p = b.as_mut_ptr().cast();
                        e._cv.push(b);
                        p
                    }
                    Role::Unconnected => ptr::null_mut(),
                };
                connect(handle, i as u32, p);
            }
            e.reset_atoms();
            if let Some(a) = desc.activate {
                a(handle);
            }
            Ok(e)
        }
    }

    fn reset_atoms(&mut self) {
        for (_, input, b) in &mut self.atoms {
            // LV2_Atom header {size, type} followed by the sequence body {unit, pad}.
            let words: &mut [u32] =
                // SAFETY: reinterpreting our own u64 buffer as u32s (alignment is stricter).
                unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr().cast(), b.len() * 2) };
            if *input {
                words[0] = 8;
                words[1] = self.seq_urid;
                words[2] = 0;
                words[3] = 0;
            } else {
                words[0] = (ATOM_CAPACITY - 8) as u32;
                words[1] = self.chunk_urid;
            }
        }
    }
}

impl Effect for Lv2Effect {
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

    fn process(&mut self, input: &[f32], output: &mut [f32], meters: &mut [f32]) {
        let n = input.len().min(MAX_BLOCK);
        self.bufs.load(&input[..n]);
        self.reset_atoms();
        // SAFETY: instance valid, ports connected to buffers of MAX_BLOCK samples.
        unsafe {
            let desc = &*(*self.instance).descriptor;
            if let Some(run) = desc.run {
                run((*self.instance).handle, n as u32);
            }
        }
        self.bufs.store(&mut output[..n]);
        for (m, &p) in meters.iter_mut().zip(&self.meter_ports) {
            *m = self.controls[p];
        }
    }
}

impl Drop for Lv2Effect {
    fn drop(&mut self) {
        // SAFETY: deactivate and free our instance once, on the main thread.
        unsafe {
            let desc = &*(*self.instance).descriptor;
            if let Some(d) = desc.deactivate {
                d((*self.instance).handle);
            }
            (self.free)(self.instance);
        }
    }
}

/// Loads an LV2 plugin by reference rest (the URI), for the chain.
pub fn load(uri: &str, path_hint: &Path) -> Result<Lv2Effect, String> {
    let _ = path_hint;
    Lv2Effect::load(uri)
}
