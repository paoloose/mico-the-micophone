//! LV2 hosting through lilv, loaded at run time (`liblilv-0.so.0`, `liblilv-0.0.dylib`) so Mico does not depend on
//! it: without lilv, LV2 is simply reported as unavailable.
//!
//! Features provided: `urid:map`, `urid:unmap`, `options:options` (block lengths, sample
//! rate), `buf-size:boundedBlockLength`. Atom ports get empty sequences (input) or scratch
//! space (output) and CV ports get silent buffers, so plugins with UI-communication ports work.
//! Plugins that *require* any other feature are listed as unsupported.
//!
//! Controls come from input control ports and from **LV2 Parameters** (`patch:writable`
//! properties, used by JUCE, DPF and other modern plugins): those are set by sending a
//! `patch:Set` message on the plugin's control atom port at the start of the next block.
//! Ports marked `notOnGUI` or designated `lv2:enabled` / `lv2:freeWheeling` are driven by the
//! host and not shown.
//!
//! Plugins with the **State** interface keep their state per module: restored when the module
//! loads (before activation, then the stored control values apply) and saved through lilv
//! from the main thread every few seconds when it changed and when the module goes away.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use libloading::Library;
use mico_ipc::{MeterInfo, ParamInfo, ParamKind, PluginFormat, PluginInfo};

use crate::effect::{ChannelBuffers, Effect, MAX_BLOCK, MainThreadHandle, SAMPLE_RATE, sanitize};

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
                let os = crate::bundle::Os::current();
                let own = std::env::current_exe()
                    .ok()
                    .and_then(|exe| crate::bundle::bundled_lilv(os, &exe))
                    .filter(|p| p.is_file())
                    .map(std::ffi::OsString::from);
                let lib = own
                    .into_iter()
                    .chain(crate::bundle::lilv_names(os).iter().map(Into::into))
                    // SAFETY: loading lilv: Mico's own copy or a well-known system library.
                    .find_map(|name| unsafe { Library::new(name) }.ok())
                    .ok_or_else(|| "liblilv is not installed".to_string())?;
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
    lilv_world_find_nodes: fn(P, P, P, P) -> P;
    lilv_world_get: fn(P, P, P, P) -> P;
    lilv_world_load_bundle: fn(P, P) -> ();
    lilv_new_file_uri: fn(P, *const c_char, *const c_char) -> P;
    lilv_file_uri_parse: fn(*const c_char, *mut *mut c_char) -> *mut c_char;
    lilv_free: fn(*mut c_void) -> ();
    lilv_state_new_from_instance: fn(
        P,
        *mut LilvInstance,
        *mut c_void,
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_char,
        *const c_void,
        *mut c_void,
        u32,
        *const *const Lv2Feature
    ) -> P;
    lilv_state_to_string: fn(P, *mut c_void, *mut c_void, P, *const c_char, *const c_char) -> *mut c_char;
    lilv_state_new_from_string: fn(P, *mut c_void, *const c_char) -> P;
    lilv_state_restore: fn(P, *mut LilvInstance, *const c_void, *mut c_void, u32, *const *const Lv2Feature) -> ();
    lilv_state_free: fn(P) -> ();
    lilv_port_supports_event: fn(P, P, P) -> bool;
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
const PATCH: &str = "http://lv2plug.in/ns/ext/patch#";

const SUPPORTED_FEATURES: &[&str] = &[
    "http://lv2plug.in/ns/ext/urid#map",
    "http://lv2plug.in/ns/ext/urid#unmap",
    "http://lv2plug.in/ns/ext/options#options",
    "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength",
    "http://lv2plug.in/ns/lv2core#isLive",
    "http://lv2plug.in/ns/lv2core#hardRTCapable",
    "http://lv2plug.in/ns/lv2core#inPlaceBroken",
    "http://lv2plug.in/ns/ext/worker#schedule",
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
            // Mico's extra folders hold bundles next to other things (LADSPA, VST…), so their
            // bundles are loaded one by one instead of through LV2_PATH
            for bundle in extra_bundles() {
                let mut s = bundle.display().to_string();
                s.push('/');
                if let Ok(c) = CString::new(s) {
                    let node = (api.lilv_new_file_uri)(world, ptr::null(), c.as_ptr());
                    if !node.is_null() {
                        (api.lilv_world_load_bundle)(world, node);
                        (api.lilv_node_free)(node);
                    }
                }
            }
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
                ("designation", format!("{LV2}designation")),
                ("enabled", format!("{LV2}enabled")),
                ("freewheeling", format!("{LV2}freeWheeling")),
                ("control_designation", format!("{LV2}control")),
                (
                    "not_on_gui",
                    "http://lv2plug.in/ns/ext/port-props#notOnGUI".to_string(),
                ),
                ("writable", format!("{PATCH}writable")),
                ("patch_message", format!("{PATCH}Message")),
                ("supports", format!("{ATOM}supports")),
                (
                    "midi_event",
                    "http://lv2plug.in/ns/ext/midi#MidiEvent".to_string(),
                ),
                (
                    "time_position",
                    "http://lv2plug.in/ns/ext/time#Position".to_string(),
                ),
                (
                    "label",
                    "http://www.w3.org/2000/01/rdf-schema#label".to_string(),
                ),
                (
                    "range",
                    "http://www.w3.org/2000/01/rdf-schema#range".to_string(),
                ),
                ("minimum", format!("{LV2}minimum")),
                ("maximum", format!("{LV2}maximum")),
                ("default", format!("{LV2}default")),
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

/// `*.lv2` bundle directories in `MICO_PLUGIN_PATH` folders (or the folders themselves).
fn extra_bundles() -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for d in crate::scan::extra_dirs() {
        let is_bundle = |p: &Path| {
            p.extension().is_some_and(|e| e == "lv2") && p.join("manifest.ttl").is_file()
        };
        if is_bundle(&d) {
            out.push(d);
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        let mut found: Vec<_> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| is_bundle(p))
            .collect();
        found.sort();
        out.extend(found);
    }
    out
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
    /// A control the host drives itself (value given), not shown to users.
    Hidden(f32),
    Meter(usize),
    Latency,
    AtomIn,
    AtomOut,
    Cv,
    Unconnected,
}

/// Value type of an LV2 Parameter.
#[derive(Debug, Clone, Copy, PartialEq)]
enum AtomKind {
    Float,
    Double,
    Int,
    Long,
    Bool,
}

/// An LV2 Parameter, set with `patch:Set`.
#[derive(Debug, Clone)]
struct PatchParam {
    /// Index in `info.params`.
    index: usize,
    uri: String,
    kind: AtomKind,
}

struct Described {
    info: PluginInfo,
    roles: Vec<Role>,
    patch: Vec<PatchParam>,
    /// Index (in port order) of the atom input that takes patch messages.
    control_port: Option<usize>,
    /// Index (in port order) of the atom input that takes MIDI (an instrument's notes).
    midi_port: Option<usize>,
    /// Index (in port order) of the atom input that takes the musical clock.
    time_port: Option<usize>,
}

/// Short key for a parameter URI: the part after the last '#', ':' or '/'.
fn short_key(uri: &str) -> String {
    uri.rsplit(['#', ':', '/'])
        .next()
        .unwrap_or(uri)
        .to_string()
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
        let mut control_port: Option<usize> = None;
        let mut control_preferred = false;
        let mut midi_port: Option<usize> = None;
        let mut time_port: Option<usize> = None;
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
                let designation =
                    take_str(api, (api.lilv_port_get)(plugin, port, u("designation")));
                let designated = |k: &str| designation == node_str(api, u(k));
                if Some(i) == latency_port && !input {
                    Role::Latency
                } else if input && designated("enabled") {
                    Role::Hidden(1.0)
                } else if input && designated("freewheeling") {
                    Role::Hidden(0.0)
                } else if input && has("not_on_gui") {
                    let d = if defs[i].is_finite() {
                        defs[i] * sr
                    } else {
                        lo
                    };
                    Role::Hidden(sanitize(d, lo, hi))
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
                        slider_max: None,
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
                if input {
                    let designation = (api.lilv_port_get)(plugin, port, u("designation"));
                    let control =
                        node_str(api, designation) == node_str(api, u("control_designation"));
                    if !designation.is_null() {
                        (api.lilv_node_free)(designation);
                    }
                    let supports_patch = {
                        let n = (api.lilv_port_get)(plugin, port, u("supports"));
                        let s = node_str(api, n);
                        if !n.is_null() {
                            (api.lilv_node_free)(n);
                        }
                        s == node_str(api, u("patch_message"))
                    };
                    if midi_port.is_none()
                        && (api.lilv_port_supports_event)(plugin, port, u("midi_event"))
                    {
                        midi_port = Some(i);
                    }
                    if time_port.is_none()
                        && (api.lilv_port_supports_event)(plugin, port, u("time_position"))
                    {
                        time_port = Some(i);
                    }
                    // prefer the port meant for control messages; else the first atom input
                    if (control || supports_patch) && !control_preferred {
                        control_port = Some(i);
                        control_preferred = true;
                    } else if control_port.is_none() {
                        control_port = Some(i);
                    }
                    Role::AtomIn
                } else {
                    Role::AtomOut
                }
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
        // LV2 Parameters (patch:writable)
        let mut patch = Vec::new();
        let world = w.world;
        let writable = (api.lilv_world_find_nodes)(
            world,
            (api.lilv_plugin_get_uri)(plugin),
            u("writable"),
            ptr::null_mut(),
        );
        if !writable.is_null() {
            let mut it = (api.lilv_nodes_begin)(writable);
            while !(api.lilv_nodes_is_end)(writable, it) {
                let pnode = (api.lilv_nodes_get)(writable, it);
                it = (api.lilv_nodes_next)(writable, it);
                let get = |k: &str| {
                    take_str(
                        api,
                        (api.lilv_world_get)(world, pnode, u(k), ptr::null_mut()),
                    )
                };
                let range = get("range");
                let kind = match range.rsplit('#').next().unwrap_or("") {
                    "Float" => AtomKind::Float,
                    "Double" => AtomKind::Double,
                    "Int" => AtomKind::Int,
                    "Long" => AtomKind::Long,
                    "Bool" => AtomKind::Bool,
                    // strings, paths, … cannot be shown as a control
                    _ => continue,
                };
                let num = |s: String, fallback: f32| match s.as_str() {
                    "true" => 1.0,
                    "false" => 0.0,
                    t => t.parse::<f32>().unwrap_or(fallback),
                };
                let uri = node_str(api, pnode);
                let (mut lo, mut hi) = if kind == AtomKind::Bool {
                    (0.0, 1.0)
                } else {
                    (num(get("minimum"), 0.0), num(get("maximum"), 1.0))
                };
                if hi <= lo {
                    (lo, hi) = (lo, lo + 1.0);
                }
                let label = get("label");
                let mut key = short_key(&uri);
                if params.iter().any(|p: &ParamInfo| p.key == key) {
                    key = uri.clone();
                }
                params.push(ParamInfo {
                    slider_max: None,
                    key,
                    name: if label.is_empty() {
                        short_key(&uri)
                    } else {
                        label
                    },
                    min: lo,
                    max: hi,
                    default: sanitize(num(get("default"), lo), lo, hi),
                    unit: String::new(),
                    kind: match kind {
                        AtomKind::Bool => ParamKind::Toggle,
                        AtomKind::Int | AtomKind::Long => ParamKind::Int,
                        _ => ParamKind::Float,
                    },
                    choices: vec![],
                    widget: None,
                    log: false,
                });
                patch.push(PatchParam {
                    index: params.len() - 1,
                    uri,
                    kind,
                });
            }
            (api.lilv_nodes_free)(writable);
            // lilv returns them in no particular order: sort by key so the control list is the
            // same at every scan and load
            let first = params.len() - patch.len();
            let mut order: Vec<usize> = (first..params.len()).collect();
            order.sort_by(|&a, &b| params[a].key.cmp(&params[b].key));
            let sorted: Vec<ParamInfo> = order.iter().map(|&i| params[i].clone()).collect();
            let mut new_patch = Vec::with_capacity(patch.len());
            for (k, &old) in order.iter().enumerate() {
                let pp = patch
                    .iter()
                    .find(|p| p.index == old)
                    .expect("index exists")
                    .clone();
                new_patch.push(PatchParam {
                    index: first + k,
                    ..pp
                });
            }
            params.truncate(first);
            params.extend(sorted);
            patch = new_patch;
        }
        if !patch.is_empty() && control_port.is_none() && problem.is_none() {
            problem = Some("has parameters but no control port to set them".into());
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
        if problem.is_none() && (outs == 0 || (ins == 0 && midi_port.is_none())) {
            problem = Some(
                "not an audio effect or instrument (needs an audio output, and an audio or MIDI input)"
                    .into(),
            );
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
                note_input: midi_port.is_some(),
                native_editor: false,
                sidechain_inputs: 0,
                audio_inputs: ins,
                audio_outputs: outs,
                params,
                meters,
                unsupported: problem,
            },
            roles,
            patch,
            control_port,
            midi_port,
            time_port,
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

/// Bytes per atom port buffer (plugins ask for up to ~8.5 KB via `rsz:minimumSize`).
const ATOM_CAPACITY: usize = 32 * 1024;

/// URIDs used to write `patch:Set` messages.
#[derive(Debug, Clone, Copy)]
struct PatchUrids {
    sequence: u32,
    object: u32,
    urid: u32,
    set: u32,
    property: u32,
    value: u32,
    float: u32,
    double: u32,
    int: u32,
    long: u32,
    bool_: u32,
}

impl PatchUrids {
    fn new() -> Self {
        let a = |s: &str| map_uri(&format!("{ATOM}{s}"));
        let p = |s: &str| map_uri(&format!("{PATCH}{s}"));
        Self {
            sequence: a("Sequence"),
            object: a("Object"),
            urid: a("URID"),
            set: p("Set"),
            property: p("property"),
            value: p("value"),
            float: a("Float"),
            double: a("Double"),
            int: a("Int"),
            long: a("Long"),
            bool_: a("Bool"),
        }
    }
}

/// Writes an atom sequence of `patch:Set` events (one per `(property URID, kind, value)`)
/// into `buf`. Allocation-free; stops early if the buffer is full.
/// URIDs of LV2 Time.
struct TimeUrids {
    object: u32,
    position: u32,
    frame: u32,
    speed: u32,
    bar: u32,
    bar_beat: u32,
    beat_unit: u32,
    beats_per_bar: u32,
    beats_per_minute: u32,
    float: u32,
    int: u32,
    long: u32,
}

impl TimeUrids {
    fn new() -> Self {
        let t = |s: &str| map_uri(&format!("http://lv2plug.in/ns/ext/time#{s}"));
        let a = |s: &str| map_uri(&format!("{ATOM}{s}"));
        TimeUrids {
            object: a("Object"),
            position: t("Position"),
            frame: t("frame"),
            speed: t("speed"),
            bar: t("bar"),
            bar_beat: t("barBeat"),
            beat_unit: t("beatUnit"),
            beats_per_bar: t("beatsPerBar"),
            beats_per_minute: t("beatsPerMinute"),
            float: a("Float"),
            int: a("Int"),
            long: a("Long"),
        }
    }
}

/// Appends a `time:Position` (at frame 0 of the block) to an input sequence.
fn append_position(buf: &mut [u64], u: &TimeUrids, p: &crate::transport::Position, frame: i64) {
    // SAFETY: viewing our own u64 buffer as bytes.
    let b: &mut [u8] =
        unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), buf.len() * 8) };
    let size = u32::from_ne_bytes(b[0..4].try_into().expect("4 bytes")) as usize;
    let start = (8 + size).next_multiple_of(8);
    // each property: key, context, atom header (16) and an 8-byte body
    let beat_in_bar = (p.beats - p.bar_start) * f64::from(p.beat_unit) / 4.0;
    let props: [(u32, u32, [u8; 8]); 7] = [
        (u.frame, u.long, frame.to_ne_bytes()),
        (u.speed, u.float, pad8(&1.0f32.to_ne_bytes())),
        (u.bar, u.long, p.bar.to_ne_bytes()),
        (
            u.bar_beat,
            u.float,
            pad8(&(beat_in_bar as f32).to_ne_bytes()),
        ),
        (
            u.beat_unit,
            u.int,
            pad8(&i32::from(p.beat_unit).to_ne_bytes()),
        ),
        (
            u.beats_per_bar,
            u.float,
            pad8(&f32::from(p.beats_per_bar).to_ne_bytes()),
        ),
        (
            u.beats_per_minute,
            u.float,
            pad8(&(p.bpm as f32).to_ne_bytes()),
        ),
    ];
    let body = 8 + props.len() * 24;
    let total = 8 + 8 + body;
    if start + total > b.len() {
        return;
    }
    let w32 = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_ne_bytes());
    let mut off = start;
    b[off..off + 8].copy_from_slice(&0i64.to_ne_bytes());
    w32(b, off + 8, body as u32);
    w32(b, off + 12, u.object);
    w32(b, off + 16, 0);
    w32(b, off + 20, u.position);
    off += 24;
    for (key, ty, value) in props {
        let len = if ty == u.long { 8 } else { 4 };
        w32(b, off, key);
        w32(b, off + 4, 0);
        w32(b, off + 8, len);
        w32(b, off + 12, ty);
        b[off + 16..off + 24].copy_from_slice(&value);
        off += 24;
    }
    w32(b, 0, (off - 8) as u32);
}

/// Appends MIDI note on/off events (at frame 0) to an input sequence already holding events.
fn append_midi(buf: &mut [u64], midi: u32, notes: &[(u8, u8)]) {
    // SAFETY: viewing our own u64 buffer as bytes.
    let b: &mut [u8] =
        unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), buf.len() * 8) };
    let size = u32::from_ne_bytes(b[0..4].try_into().expect("4 bytes")) as usize;
    // events start after the atom header (8) and the sequence body header (8), 8-aligned
    let mut off = (8 + size).next_multiple_of(8);
    for &(key, velocity) in notes {
        if off + 24 > b.len() {
            break;
        }
        b[off..off + 8].copy_from_slice(&0i64.to_ne_bytes());
        b[off + 8..off + 12].copy_from_slice(&3u32.to_ne_bytes());
        b[off + 12..off + 16].copy_from_slice(&midi.to_ne_bytes());
        let status = if velocity > 0 { 0x90 } else { 0x80 };
        b[off + 16..off + 24].copy_from_slice(&[status, key, velocity, 0, 0, 0, 0, 0]);
        off += 24;
    }
    b[0..4].copy_from_slice(&((off - 8) as u32).to_ne_bytes());
}

fn forge_patch_sets(buf: &mut [u64], u: &PatchUrids, events: &[(u32, AtomKind, f32)]) {
    // SAFETY: viewing our own u64 buffer as bytes.
    let b: &mut [u8] =
        unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), buf.len() * 8) };
    let w32 = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_ne_bytes());
    let mut off = 16;
    for &(prop, kind, v) in events {
        let (ty, body): (u32, [u8; 8]) = match kind {
            AtomKind::Float => (u.float, pad8(&v.to_ne_bytes())),
            AtomKind::Double => (u.double, (v as f64).to_ne_bytes()),
            AtomKind::Int => (u.int, pad8(&(v.round() as i32).to_ne_bytes())),
            AtomKind::Long => (u.long, (v.round() as i64).to_ne_bytes()),
            AtomKind::Bool => (u.bool_, pad8(&((v >= 0.5) as i32).to_ne_bytes())),
        };
        let body_len: u32 = match kind {
            AtomKind::Double | AtomKind::Long => 8,
            _ => 4,
        };
        // object body: id+otype (8) + property prop (24) + value prop (16 + 8)
        let obj_size = 8 + 24 + 24;
        let total = 8 + 8 + obj_size;
        if off + total > b.len() {
            break;
        }
        b[off..off + 8].copy_from_slice(&0i64.to_ne_bytes()); // time: frame 0
        w32(b, off + 8, obj_size as u32);
        w32(b, off + 12, u.object);
        w32(b, off + 16, 0); // object id
        w32(b, off + 20, u.set); // otype
        // patch:property = <param URID>
        w32(b, off + 24, u.property);
        w32(b, off + 28, 0);
        w32(b, off + 32, 4);
        w32(b, off + 36, u.urid);
        w32(b, off + 40, prop);
        w32(b, off + 44, 0);
        // patch:value = <value>
        w32(b, off + 48, u.value);
        w32(b, off + 52, 0);
        w32(b, off + 56, body_len);
        w32(b, off + 60, ty);
        b[off + 64..off + 72].copy_from_slice(&body);
        off += total;
    }
    w32(b, 0, (off - 8) as u32);
    w32(b, 4, u.sequence);
    w32(b, 8, 0);
    w32(b, 12, 0);
}

fn pad8(x: &[u8; 4]) -> [u8; 8] {
    [x[0], x[1], x[2], x[3], 0, 0, 0, 0]
}

/// Where a parameter's value goes.
#[derive(Debug, Clone, Copy)]
enum Target {
    Port(usize),
    Patch { urid: u32, kind: AtomKind },
}

const STATE_INTERFACE: &CStr = c"http://lv2plug.in/ns/ext/state#interface";
/// LV2_STATE_IS_POD | LV2_STATE_IS_PORTABLE
const STATE_FLAGS: u32 = 1 | 2;
const STATE_POLL: Duration = Duration::from_secs(5);

/// The instance implements LV2 State.
unsafe fn has_state(instance: *mut LilvInstance) -> bool {
    // SAFETY: valid instance; `extension_data` is the plugin's `const void* (*)(const char*)`.
    unsafe {
        let desc = &*(*instance).descriptor;
        if desc.extension_data.is_null() {
            return false;
        }
        let f: unsafe extern "C" fn(*const c_char) -> *const c_void =
            std::mem::transmute(desc.extension_data);
        !f(STATE_INTERFACE.as_ptr()).is_null()
    }
}

/// The instance's state as text (lilv's Turtle), on the main thread.
fn save_state(plugin: P, instance: *mut LilvInstance) -> Option<Vec<u8>> {
    let w = world().ok()?.lock().ok()?;
    let api = &w.api;
    let f = features();
    let (map, unmap) = (f.list[0].data, f.list[1].data);
    // SAFETY: valid plugin and instance; LV2 State's save may run while the plugin runs.
    unsafe {
        let state = (api.lilv_state_new_from_instance)(
            plugin,
            instance,
            map,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
            STATE_FLAGS,
            f.ptrs.as_ptr(),
        );
        if state.is_null() {
            return None;
        }
        let text = (api.lilv_state_to_string)(
            w.world,
            map,
            unmap,
            state,
            c"urn:mico:state".as_ptr(),
            ptr::null(),
        );
        (api.lilv_state_free)(state);
        if text.is_null() {
            return None;
        }
        let bytes = CStr::from_ptr(text).to_bytes().to_vec();
        (api.lilv_free)(text.cast());
        Some(bytes)
    }
}

/// Gives the instance a saved state, before it is activated.
unsafe fn restore_state(w: &World, instance: *mut LilvInstance, bytes: &[u8]) -> bool {
    let Ok(text) = CString::new(bytes) else {
        return false;
    };
    let f = features();
    // SAFETY: valid world and instance; not running yet (restore is an instantiation call).
    unsafe {
        let state = (w.api.lilv_state_new_from_string)(w.world, f.list[0].data, text.as_ptr());
        if state.is_null() {
            return false;
        }
        (w.api.lilv_state_restore)(
            state,
            instance,
            ptr::null(),
            ptr::null_mut(),
            STATE_FLAGS,
            f.ptrs.as_ptr(),
        );
        (w.api.lilv_state_free)(state);
    }
    true
}

pub struct Lv2Effect {
    instance: *mut LilvInstance,
    /// LV2 Worker for plugins that use it (idle otherwise).
    worker: Box<crate::lv2_worker::Worker>,
    /// lilv's plugin (lives as long as the world: the whole process).
    plugin: P,
    reference: String,
    state_path: Option<PathBuf>,
    restored: Option<Vec<u8>>,
    free: unsafe extern "C" fn(*mut LilvInstance),
    info: PluginInfo,
    controls: Box<[f32]>,
    targets: Vec<Target>,
    values: Vec<f32>,
    /// LV2 Parameters to send with the next block; preallocated.
    pending: Vec<(u32, AtomKind, f32)>,
    meter_ports: Vec<usize>,
    latency_port: Option<usize>,
    bufs: ChannelBuffers,
    /// One aligned buffer per atom port (u64 for 8-byte alignment).
    atoms: Vec<(usize, bool, Box<[u64]>)>,
    /// Index into `atoms` of the port that takes patch messages.
    control_atom: Option<usize>,
    /// Index into `atoms` of the port that takes MIDI, and the notes for the next block.
    midi_atom: Option<usize>,
    notes: Vec<(u8, u8)>,
    held: [bool; 128],
    midi_urid: u32,
    /// Index into `atoms` of the port that takes the clock, and frames run so far.
    time_atom: Option<usize>,
    frame: i64,
    time_urids: TimeUrids,
    _cv: Vec<Box<[f32]>>,
    seq_urid: u32,
    chunk_urid: u32,
    patch_urids: PatchUrids,
}

// SAFETY: one thread at a time uses the instance (LV2 instances are not thread-bound).
unsafe impl Send for Lv2Effect {}

impl Lv2Effect {
    pub fn load(uri: &str, state: Option<PathBuf>) -> Result<Self, String> {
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
            // the shared features, plus this instance's worker
            let mut worker = Box::new(crate::lv2_worker::Worker::new());
            let schedule = Lv2Feature {
                uri: crate::lv2_worker::SCHEDULE.as_ptr(),
                data: (&mut *worker.schedule as *mut crate::lv2_worker::Schedule).cast(),
            };
            let mut ptrs: Vec<*const Lv2Feature> =
                f.ptrs.iter().copied().filter(|p| !p.is_null()).collect();
            ptrs.push(&schedule);
            ptrs.push(ptr::null());
            let instance = (api.lilv_plugin_instantiate)(plugin, SAMPLE_RATE as f64, ptrs.as_ptr());
            if instance.is_null() {
                return Err("plugin failed to instantiate".into());
            }
            {
                let desc = &*(*instance).descriptor;
                let iface = if desc.extension_data.is_null() {
                    ptr::null()
                } else {
                    let ext: unsafe extern "C" fn(*const c_char) -> *const c_void =
                        std::mem::transmute(desc.extension_data);
                    ext(crate::lv2_worker::INTERFACE.as_ptr())
                };
                worker.start((*instance).handle, iface);
            }
            let reference = format!("lv2:{uri}");
            let state_path = state.filter(|_| has_state(instance));
            let restored = state_path
                .as_deref()
                .and_then(|p| crate::state_file::read(p, &reference))
                .filter(|bytes| restore_state(&w, instance, bytes));
            let mut e = Lv2Effect {
                instance,
                worker,
                plugin,
                reference,
                state_path,
                restored,
                free: api.lilv_instance_free,
                controls: vec![0.0; d.roles.len()].into_boxed_slice(),
                targets: vec![Target::Port(0); d.info.params.len()],
                values: d.info.params.iter().map(|p| p.default).collect(),
                pending: Vec::with_capacity(d.info.params.len().max(1) * 4),
                meter_ports: vec![0; d.info.meters.len()],
                latency_port: None,
                bufs: ChannelBuffers::new(
                    d.info.audio_inputs as usize,
                    d.info.audio_outputs as usize,
                ),
                atoms: Vec::new(),
                control_atom: None,
                midi_atom: None,
                notes: Vec::with_capacity(64),
                held: [false; 128],
                midi_urid: map_uri("http://lv2plug.in/ns/ext/midi#MidiEvent"),
                time_atom: None,
                frame: 0,
                time_urids: TimeUrids::new(),
                _cv: Vec::new(),
                seq_urid: map_uri(&format!("{ATOM}Sequence")),
                chunk_urid: map_uri(&format!("{ATOM}Chunk")),
                patch_urids: PatchUrids::new(),
                info: d.info,
            };
            for pp in &d.patch {
                e.targets[pp.index] = Target::Patch {
                    urid: map_uri(&pp.uri),
                    kind: pp.kind,
                };
            }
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
                        e.targets[k] = Target::Port(i);
                        e.controls[i] = e.info.params[k].default;
                        e.controls.as_mut_ptr().add(i).cast()
                    }
                    Role::Hidden(v) => {
                        e.controls[i] = v;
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
                        if d.control_port == Some(i) {
                            e.control_atom = Some(e.atoms.len());
                        }
                        if d.midi_port == Some(i) {
                            e.midi_atom = Some(e.atoms.len());
                        }
                        if d.time_port == Some(i) {
                            e.time_atom = Some(e.atoms.len());
                        }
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

    fn take_main_thread_handle(&mut self) -> Option<Box<dyn MainThreadHandle>> {
        let path = self.state_path.take()?;
        Some(Box::new(Lv2Main {
            plugin: self.plugin,
            instance: self.instance,
            path,
            reference: self.reference.clone(),
            last: self.restored.take(),
            next_poll: Instant::now() + STATE_POLL,
        }))
    }

    fn values(&self) -> Vec<f32> {
        self.values.clone()
    }

    fn latency(&self) -> u32 {
        self.latency_port
            .map_or(0, |p| self.controls[p].max(0.0) as u32)
    }

    fn set_param(&mut self, index: usize, value: f32) {
        let (Some(&t), Some(pi)) = (self.targets.get(index), self.info.params.get(index)) else {
            return;
        };
        let v = sanitize(value, pi.min, pi.max);
        self.values[index] = v;
        match t {
            Target::Port(port) => self.controls[port] = v,
            Target::Patch { urid, kind } => {
                if let Some(p) = self.pending.iter_mut().find(|p| p.0 == urid) {
                    p.2 = v;
                } else if self.pending.len() < self.pending.capacity() {
                    self.pending.push((urid, kind, v));
                }
            }
        }
    }

    fn play_note(&mut self, pitch: u8, velocity: u8) {
        let key = pitch.min(127);
        if self.midi_atom.is_some() && self.notes.len() < self.notes.capacity() {
            self.notes.push((key, velocity.min(127)));
            self.held[key as usize] = velocity > 0;
        }
    }

    fn release_notes(&mut self) {
        for key in 0..128u8 {
            if self.held[key as usize] {
                self.play_note(key, 0);
            }
        }
    }

    fn process_stereo(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], meters: &mut [f32]) {
        let n = input[0].len().min(input[1].len()).min(MAX_BLOCK);
        self.bufs.load([&input[0][..n], &input[1][..n]]);
        self.reset_atoms();
        if !self.pending.is_empty()
            && let Some(k) = self.control_atom
        {
            forge_patch_sets(&mut self.atoms[k].2, &self.patch_urids, &self.pending);
            self.pending.clear();
        }
        if !self.notes.is_empty()
            && let Some(k) = self.midi_atom
        {
            append_midi(&mut self.atoms[k].2, self.midi_urid, &self.notes);
            self.notes.clear();
        }
        if let Some(k) = self.time_atom {
            append_position(
                &mut self.atoms[k].2,
                &self.time_urids,
                &crate::transport::at(self.frame),
                self.frame,
            );
        }
        self.frame += n as i64;
        self.worker.deliver();
        // SAFETY: instance valid, ports connected to buffers of MAX_BLOCK samples.
        unsafe {
            let desc = &*(*self.instance).descriptor;
            if let Some(run) = desc.run {
                run((*self.instance).handle, n as u32);
            }
        }
        self.worker.end_run();
        let [ol, or] = output;
        self.bufs.store([&mut ol[..n], &mut or[..n]]);
        for (m, &p) in meters.iter_mut().zip(&self.meter_ports) {
            *m = self.controls[p];
        }
    }
}

impl Drop for Lv2Effect {
    fn drop(&mut self) {
        // the worker thread uses the instance: stop it first
        self.worker.stop();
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

/// Saves an LV2 instance's state from the host's main thread.
struct Lv2Main {
    plugin: P,
    instance: *mut LilvInstance,
    path: PathBuf,
    reference: String,
    last: Option<Vec<u8>>,
    next_poll: Instant,
}

// SAFETY: only used on the main thread while the effect is alive (the chain owner drops the
// handle before the effect).
unsafe impl Send for Lv2Main {}

impl Lv2Main {
    fn checkpoint(&mut self, force: bool) {
        let now = Instant::now();
        if !force && now < self.next_poll {
            return;
        }
        self.next_poll = now + STATE_POLL;
        let Some(bytes) = save_state(self.plugin, self.instance) else {
            return;
        };
        if self.last.as_ref() == Some(&bytes) {
            return;
        }
        match crate::state_file::write(&self.path, &self.reference, &bytes) {
            Ok(()) => self.last = Some(bytes),
            Err(e) => eprintln!("mico-fx-host: could not save {} state: {e}", self.reference),
        }
    }
}

impl MainThreadHandle for Lv2Main {
    fn idle(&mut self) {
        self.checkpoint(false);
    }

    fn parameter_changed(&mut self, _key: &str, _value: f32) {
        // LV2 Parameters are often part of the state: save soon
        self.next_poll = self
            .next_poll
            .min(Instant::now() + Duration::from_millis(500));
    }
}

impl Drop for Lv2Main {
    fn drop(&mut self) {
        self.checkpoint(true);
    }
}

/// Loads an LV2 plugin by reference rest (the URI), for the chain, with its saved state.
pub fn load(uri: &str, path_hint: &Path, state: Option<PathBuf>) -> Result<Lv2Effect, String> {
    let _ = path_hint;
    Lv2Effect::load(uri, state)
}
