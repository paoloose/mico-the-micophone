//! A tiny framework for writing CLAP audio effects in Rust.
//!
//! Implement [`Plugin`] and export the library with [`export_clap!`]. The result is a `cdylib`
//! that any CLAP host loads (Mico, Bitwig, Reaper, Carla…). Supported: one main audio input
//! and output with `CHANNELS` channels, float/stepped parameters, latency reporting, and
//! (with `HAS_STATE`) state beyond the parameters, saved and restored by the host.
//! Parameter changes are applied at the start of each block.
//!
//! ```ignore
//! struct Gain { g: f32 }
//! impl mico_clap::Plugin for Gain { /* … */ }
//! mico_clap::export_clap!(Gain);
//! ```

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub use clap_sys;
use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_MIDI, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON,
    CLAP_EVENT_PARAM_VALUE, clap_event_midi, clap_event_note, clap_event_param_value,
    clap_input_events, clap_output_events,
};
use clap_sys::ext::audio_ports::{
    CLAP_AUDIO_PORT_IS_MAIN, CLAP_EXT_AUDIO_PORTS, CLAP_PORT_MONO, CLAP_PORT_STEREO,
    clap_audio_port_info, clap_plugin_audio_ports,
};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_plugin_latency};
use clap_sys::ext::note_ports::{
    CLAP_EXT_NOTE_PORTS, CLAP_NOTE_DIALECT_CLAP, CLAP_NOTE_DIALECT_MIDI, clap_note_port_info,
    clap_plugin_note_ports,
};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_AUTOMATABLE, CLAP_PARAM_IS_STEPPED, clap_param_info,
    clap_plugin_params,
};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_host_state, clap_plugin_state};
use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_plugin_tail};
use clap_sys::host::clap_host;
use clap_sys::id::{CLAP_INVALID_ID, clap_id};
use clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use clap_sys::process::{
    CLAP_PROCESS_CONTINUE, CLAP_PROCESS_ERROR, clap_process, clap_process_status,
};
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::CLAP_VERSION;

/// One parameter.
#[derive(Debug, Clone, Copy)]
pub struct Param {
    pub id: u32,
    pub name: &'static str,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    /// Integer steps (a 0..1 stepped param is a toggle).
    pub stepped: bool,
    /// Unit shown after the value, e.g. "dB".
    pub unit: &'static str,
}

/// Static description of a plugin.
#[derive(Debug, Clone, Copy)]
pub struct Info {
    pub id: &'static CStr,
    pub name: &'static CStr,
    pub vendor: &'static CStr,
    pub url: &'static CStr,
    pub version: &'static CStr,
    pub description: &'static CStr,
}

/// An audio effect.
pub trait Plugin: Sized + Send + 'static {
    const INFO: Info;
    const PARAMS: &'static [Param];
    /// Channels of the main input and output (1 = mono, 2 = stereo).
    const CHANNELS: u32 = 1;

    /// Called when the host activates the plugin.
    fn new(sample_rate: f32, max_frames: u32) -> Self;
    fn set_param(&mut self, id: u32, value: f64);
    /// Processes `inputs` into `outputs` (same channel count and length).
    fn process(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]);
    fn latency(&self) -> u32 {
        0
    }
    /// Frames of output that may follow silent input (a delay's buffer, a reverb's decay);
    /// `u32::MAX` for endless. Hosts keep processing that long after the input falls silent.
    fn tail(&self) -> u32 {
        0
    }
    fn reset(&mut self) {}

    /// The plugin keeps state beyond its parameters: it gets a [`StateCell`] to keep it in
    /// (see [`Plugin::attach_state`]) and the host saves and restores it.
    const HAS_STATE: bool = false;
    /// Called after [`Plugin::new`] with the state the host restored (empty if none).
    fn attach_state(&mut self, _state: StateCell) {}

    /// An instrument: no audio input, a note input instead (see [`Plugin::note`]).
    const INSTRUMENT: bool = false;
    /// A note starts (`velocity` > 0, 0..1) or ends (0) at the start of the block.
    fn note(&mut self, _key: u8, _velocity: f32) {}
    /// The host's tempo (BPM), before each block that has one.
    fn tempo(&mut self, _bpm: f64) {}
}

/// A plugin's saved state, shared between the plugin and the host. Set it when the state
/// changes (not on every block: it allocates); the host is told to save it.
#[derive(Clone, Default)]
pub struct StateCell {
    bytes: Arc<Mutex<Vec<u8>>>,
    /// Changed since the host was last told (on the main thread).
    dirty: Arc<AtomicBool>,
    host: Option<HostPtr>,
}

#[derive(Clone, Copy)]
struct HostPtr(*const clap_host);
// SAFETY: the host outlives the plugin; only its thread-safe `request_callback` is called
// off the main thread.
unsafe impl Send for HostPtr {}
unsafe impl Sync for HostPtr {}

impl StateCell {
    pub fn get(&self) -> Vec<u8> {
        self.bytes.lock().map(|b| b.clone()).unwrap_or_default()
    }

    pub fn set(&self, bytes: Vec<u8>) {
        if let Ok(mut b) = self.bytes.lock() {
            *b = bytes;
        }
        self.dirty.store(true, Ordering::Release);
        if let Some(HostPtr(host)) = self.host {
            // SAFETY: valid host; `request_callback` is [thread-safe].
            unsafe {
                if let Some(f) = (*host).request_callback {
                    f(host);
                }
            }
        }
    }

    /// On the main thread: tells the host the state changed, if it did.
    fn tell_host(&self) {
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        if let Some(HostPtr(host)) = self.host {
            // SAFETY: valid host, main thread.
            unsafe {
                let ext = (*host)
                    .get_extension
                    .map_or(ptr::null(), |g| g(host, CLAP_EXT_STATE.as_ptr()))
                    .cast::<clap_host_state>();
                if let Some(mark) = ext.as_ref().and_then(|e| e.mark_dirty) {
                    mark(host);
                }
            }
        }
    }
}

#[repr(transparent)]
pub struct SyncPtrs(pub [*const c_char; 3]);
// SAFETY: points to static strings only.
unsafe impl Sync for SyncPtrs {}

pub static FEATURES: SyncPtrs = SyncPtrs([c"audio-effect".as_ptr(), c"mono".as_ptr(), ptr::null()]);
static STEREO_FEATURES: SyncPtrs =
    SyncPtrs([c"audio-effect".as_ptr(), c"stereo".as_ptr(), ptr::null()]);

#[repr(transparent)]
pub struct SyncDesc(pub clap_plugin_descriptor);
// SAFETY: points to static data only.
unsafe impl Sync for SyncDesc {}

pub const fn descriptor(i: &Info, channels: u32) -> SyncDesc {
    SyncDesc(clap_plugin_descriptor {
        clap_version: CLAP_VERSION,
        id: i.id.as_ptr(),
        name: i.name.as_ptr(),
        vendor: i.vendor.as_ptr(),
        url: i.url.as_ptr(),
        manual_url: i.url.as_ptr(),
        support_url: i.url.as_ptr(),
        version: i.version.as_ptr(),
        description: i.description.as_ptr(),
        features: if channels == 2 {
            STEREO_FEATURES.0.as_ptr()
        } else {
            FEATURES.0.as_ptr()
        },
    })
}

/// One plugin exported by a library.
pub struct Export {
    pub desc: &'static SyncDesc,
    pub create: fn(*const clap_host) -> *const clap_plugin,
}

#[repr(C)]
struct Instance<P: Plugin> {
    clap: clap_plugin,
    _host: *const clap_host,
    values: Vec<f64>,
    dsp: Option<P>,
    state: StateCell,
}

fn inst<'a, P: Plugin>(p: *const clap_plugin) -> &'a mut Instance<P> {
    // SAFETY: plugin_data points to our Instance (set in `create`), the host serialises calls
    // as the CLAP threading rules require.
    unsafe { &mut *(*p).plugin_data.cast::<Instance<P>>() }
}

pub fn create<P: Plugin>(desc: &'static SyncDesc, host: *const clap_host) -> *const clap_plugin {
    let b = Box::new(Instance::<P> {
        clap: clap_plugin {
            desc: &desc.0,
            plugin_data: ptr::null_mut(),
            init: Some(init),
            destroy: Some(destroy::<P>),
            activate: Some(activate::<P>),
            deactivate: Some(deactivate::<P>),
            start_processing: Some(start),
            stop_processing: Some(stop::<P>),
            reset: Some(reset::<P>),
            process: Some(process::<P>),
            get_extension: Some(get_extension::<P>),
            on_main_thread: Some(on_main_thread::<P>),
        },
        _host: host,
        values: P::PARAMS.iter().map(|p| p.default).collect(),
        dsp: None,
        state: StateCell {
            host: Some(HostPtr(host)),
            ..StateCell::default()
        },
    });
    let raw = Box::into_raw(b);
    // SAFETY: raw is a valid, leaked Box until `destroy`.
    unsafe {
        (*raw).clap.plugin_data = raw.cast();
        &(*raw).clap
    }
}

unsafe extern "C" fn init(_p: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn destroy<P: Plugin>(p: *const clap_plugin) {
    // SAFETY: created by Box::into_raw in `create`; destroyed once.
    drop(unsafe { Box::from_raw((*p).plugin_data.cast::<Instance<P>>()) });
}
unsafe extern "C" fn activate<P: Plugin>(
    p: *const clap_plugin,
    rate: f64,
    _min: u32,
    max: u32,
) -> bool {
    let i = inst::<P>(p);
    let mut d = P::new(rate as f32, max);
    for (k, v) in P::PARAMS.iter().zip(&i.values) {
        d.set_param(k.id, *v);
    }
    if P::HAS_STATE {
        d.attach_state(i.state.clone());
    }
    i.dsp = Some(d);
    true
}
unsafe extern "C" fn deactivate<P: Plugin>(p: *const clap_plugin) {
    inst::<P>(p).dsp = None;
}
unsafe extern "C" fn start(_p: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn stop<P: Plugin>(_p: *const clap_plugin) {}
unsafe extern "C" fn reset<P: Plugin>(p: *const clap_plugin) {
    if let Some(d) = inst::<P>(p).dsp.as_mut() {
        d.reset();
    }
}
unsafe extern "C" fn on_main_thread<P: Plugin>(p: *const clap_plugin) {
    inst::<P>(p).state.tell_host();
}

fn apply_events<P: Plugin>(i: &mut Instance<P>, ev: *const clap_input_events) {
    // SAFETY: the host's event list is valid during the call.
    let Some(list) = (unsafe { ev.as_ref() }) else {
        return;
    };
    let (Some(size), Some(get)) = (list.size, list.get) else {
        return;
    };
    for k in 0..unsafe { size(ev) } {
        let h = unsafe { get(ev, k) };
        // SAFETY: header pointer valid; type checked before the cast.
        let Some(hdr) = (unsafe { h.as_ref() }) else {
            continue;
        };
        if hdr.space_id != CLAP_CORE_EVENT_SPACE_ID {
            continue;
        }
        match hdr.type_ {
            CLAP_EVENT_NOTE_ON | CLAP_EVENT_NOTE_OFF => {
                let e = unsafe { &*h.cast::<clap_event_note>() };
                let on = hdr.type_ == CLAP_EVENT_NOTE_ON;
                if let (Some(d), Ok(key)) = (i.dsp.as_mut(), u8::try_from(e.key)) {
                    d.note(
                        key.min(127),
                        if on { e.velocity.max(1e-3) as f32 } else { 0.0 },
                    );
                }
                continue;
            }
            CLAP_EVENT_MIDI => {
                let e = unsafe { &*h.cast::<clap_event_midi>() };
                let (status, key, vel) = (e.data[0] & 0xf0, e.data[1] & 0x7f, e.data[2] & 0x7f);
                if let Some(d) = i.dsp.as_mut() {
                    match status {
                        0x90 => d.note(key, f32::from(vel) / 127.0),
                        0x80 => d.note(key, 0.0),
                        _ => {}
                    }
                }
                continue;
            }
            CLAP_EVENT_PARAM_VALUE => {}
            _ => continue,
        }
        let e = unsafe { &*h.cast::<clap_event_param_value>() };
        if let Some(idx) = P::PARAMS.iter().position(|p| p.id == e.param_id) {
            let p = &P::PARAMS[idx];
            let v = e.value.clamp(p.min, p.max);
            i.values[idx] = v;
            if let Some(d) = i.dsp.as_mut() {
                d.set_param(p.id, v);
            }
        }
    }
}

unsafe extern "C" fn process<P: Plugin>(
    p: *const clap_plugin,
    pr: *const clap_process,
) -> clap_process_status {
    let i = inst::<P>(p);
    // SAFETY: valid process struct during the call.
    let pr = unsafe { &*pr };
    apply_events(i, pr.in_events);
    let Some(d) = i.dsp.as_mut() else {
        return CLAP_PROCESS_ERROR;
    };
    // SAFETY: the transport is valid during the call when present.
    if let Some(t) = unsafe { pr.transport.as_ref() }
        && t.flags & clap_sys::events::CLAP_TRANSPORT_HAS_TEMPO != 0
    {
        d.tempo(t.tempo);
    }
    if (!P::INSTRUMENT && pr.audio_inputs_count < 1) || pr.audio_outputs_count < 1 {
        return CLAP_PROCESS_ERROR;
    }
    let n = pr.frames_count as usize;
    // SAFETY: the host provides CHANNELS channels of n frames on port 0 (outputs, and inputs
    // for effects).
    unsafe {
        let ob = &*pr.audio_outputs;
        let ch = (P::CHANNELS.min(ob.channel_count)) as usize;
        let mut outs: [&mut [f32]; 8] = Default::default();
        for (c, o) in outs.iter_mut().enumerate().take(ch.min(8)) {
            *o = std::slice::from_raw_parts_mut(*ob.data32.add(c), n);
        }
        if P::INSTRUMENT {
            d.process(&[], &mut outs[..ch]);
        } else {
            let ib = &*pr.audio_inputs;
            let ch = ch.min(ib.channel_count as usize);
            let mut ins: [&[f32]; 8] = [&[]; 8];
            for (c, i) in ins.iter_mut().enumerate().take(ch.min(8)) {
                *i = std::slice::from_raw_parts(*ib.data32.add(c), n);
            }
            d.process(&ins[..ch], &mut outs[..ch]);
        }
    }
    CLAP_PROCESS_CONTINUE
}

// ---------------------------------------------------------------- extensions

unsafe extern "C" fn params_count<P: Plugin>(_p: *const clap_plugin) -> u32 {
    P::PARAMS.len() as u32
}

fn copy_str(dst: &mut [c_char], s: &str) {
    let n = s.len().min(dst.len() - 1);
    for (d, b) in dst.iter_mut().zip(s.as_bytes()[..n].iter()) {
        *d = *b as c_char;
    }
    dst[n] = 0;
}

unsafe extern "C" fn params_info<P: Plugin>(
    _p: *const clap_plugin,
    idx: u32,
    out: *mut clap_param_info,
) -> bool {
    let Some(pd) = P::PARAMS.get(idx as usize) else {
        return false;
    };
    // SAFETY: out points to a host-provided struct.
    let o = unsafe { &mut *out };
    o.id = pd.id;
    o.flags = CLAP_PARAM_IS_AUTOMATABLE | if pd.stepped { CLAP_PARAM_IS_STEPPED } else { 0 };
    o.cookie = ptr::null_mut();
    copy_str(&mut o.name, pd.name);
    copy_str(&mut o.module, "");
    o.min_value = pd.min;
    o.max_value = pd.max;
    o.default_value = pd.default;
    true
}

unsafe extern "C" fn params_value<P: Plugin>(
    p: *const clap_plugin,
    id: clap_id,
    out: *mut f64,
) -> bool {
    let i = inst::<P>(p);
    match P::PARAMS.iter().position(|q| q.id == id) {
        Some(k) => {
            // SAFETY: valid out pointer.
            unsafe { *out = i.values[k] };
            true
        }
        None => false,
    }
}

unsafe extern "C" fn params_to_text<P: Plugin>(
    _p: *const clap_plugin,
    id: clap_id,
    v: f64,
    out: *mut c_char,
    cap: u32,
) -> bool {
    let Some(pd) = P::PARAMS.iter().find(|q| q.id == id) else {
        return false;
    };
    let s = if pd.stepped && pd.min == 0.0 && pd.max == 1.0 {
        (if v >= 0.5 { "On" } else { "Off" }).to_string()
    } else if pd.stepped {
        format!("{v:.0} {}", pd.unit)
    } else {
        format!("{v:.1} {}", pd.unit)
    };
    // SAFETY: host buffer of `cap` bytes.
    let dst = unsafe { std::slice::from_raw_parts_mut(out, cap as usize) };
    if dst.is_empty() {
        return false;
    }
    copy_str(dst, s.trim_end());
    true
}

unsafe extern "C" fn params_from_text(
    _p: *const clap_plugin,
    _id: clap_id,
    text: *const c_char,
    out: *mut f64,
) -> bool {
    // SAFETY: NUL-terminated host string.
    let s = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    match s
        .split_whitespace()
        .next()
        .and_then(|t| t.parse::<f64>().ok())
    {
        Some(v) => {
            unsafe { *out = v };
            true
        }
        None => false,
    }
}

unsafe extern "C" fn params_flush<P: Plugin>(
    p: *const clap_plugin,
    ev: *const clap_input_events,
    _out: *const clap_output_events,
) {
    apply_events(inst::<P>(p), ev);
}

unsafe extern "C" fn ports_count<P: Plugin>(_p: *const clap_plugin, input: bool) -> u32 {
    u32::from(!(input && P::INSTRUMENT))
}
unsafe extern "C" fn note_ports_count<P: Plugin>(_p: *const clap_plugin, input: bool) -> u32 {
    u32::from(input && P::INSTRUMENT)
}
unsafe extern "C" fn note_ports_get<P: Plugin>(
    _p: *const clap_plugin,
    index: u32,
    input: bool,
    info: *mut clap_note_port_info,
) -> bool {
    if !(input && P::INSTRUMENT && index == 0) {
        return false;
    }
    // SAFETY: the host passes storage for one port.
    let info = unsafe { &mut *info };
    info.id = 0;
    info.supported_dialects = CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI;
    info.preferred_dialect = CLAP_NOTE_DIALECT_CLAP;
    copy_str(&mut info.name, "Notes");
    true
}

unsafe extern "C" fn ports_get<P: Plugin>(
    _p: *const clap_plugin,
    idx: u32,
    input: bool,
    out: *mut clap_audio_port_info,
) -> bool {
    if idx != 0 || (input && P::INSTRUMENT) {
        return false;
    }
    // SAFETY: host struct.
    let o = unsafe { &mut *out };
    o.id = 0;
    copy_str(&mut o.name, "main");
    o.flags = CLAP_AUDIO_PORT_IS_MAIN;
    o.channel_count = P::CHANNELS;
    o.port_type = if P::CHANNELS == 2 {
        CLAP_PORT_STEREO.as_ptr()
    } else {
        CLAP_PORT_MONO.as_ptr()
    };
    o.in_place_pair = CLAP_INVALID_ID;
    true
}

unsafe extern "C" fn latency_get<P: Plugin>(p: *const clap_plugin) -> u32 {
    inst::<P>(p).dsp.as_ref().map_or(0, |d| d.latency())
}

unsafe extern "C" fn tail_get<P: Plugin>(p: *const clap_plugin) -> u32 {
    inst::<P>(p).dsp.as_ref().map_or(0, |d| d.tail())
}

struct Exts {
    params: clap_plugin_params,
    ports: clap_plugin_audio_ports,
    latency: clap_plugin_latency,
    tail: clap_plugin_tail,
    state: clap_plugin_state,
    note_ports: clap_plugin_note_ports,
}

unsafe extern "C" fn state_save<P: Plugin>(
    p: *const clap_plugin,
    out: *const clap_ostream,
) -> bool {
    let bytes = inst::<P>(p).state.get();
    // SAFETY: the host's stream is valid during the call.
    let Some(write) = (unsafe { out.as_ref() }).and_then(|o| o.write) else {
        return false;
    };
    let mut rest = &bytes[..];
    while !rest.is_empty() {
        // SAFETY: `rest` is valid for its length.
        let n = unsafe { write(out, rest.as_ptr().cast(), rest.len() as u64) };
        if n <= 0 {
            return false;
        }
        rest = &rest[n as usize..];
    }
    true
}

unsafe extern "C" fn state_load<P: Plugin>(
    p: *const clap_plugin,
    input: *const clap_istream,
) -> bool {
    // SAFETY: the host's stream is valid during the call.
    let Some(read) = (unsafe { input.as_ref() }).and_then(|i| i.read) else {
        return false;
    };
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        // SAFETY: `buf` is valid for its length.
        let n = unsafe { read(input, buf.as_mut_ptr().cast(), buf.len() as u64) };
        if n < 0 || bytes.len() > 64 << 20 {
            return false;
        }
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n as usize]);
    }
    let i = inst::<P>(p);
    if let Ok(mut b) = i.state.bytes.lock() {
        *b = bytes;
    }
    // an active plugin sees the new state through its cell
    if let Some(d) = i.dsp.as_mut() {
        d.attach_state(i.state.clone());
    }
    true
}

trait HasExts {
    const EXTS: Exts;
}

impl<P: Plugin> HasExts for P {
    const EXTS: Exts = Exts {
        params: clap_plugin_params {
            count: Some(params_count::<P>),
            get_info: Some(params_info::<P>),
            get_value: Some(params_value::<P>),
            value_to_text: Some(params_to_text::<P>),
            text_to_value: Some(params_from_text),
            flush: Some(params_flush::<P>),
        },
        ports: clap_plugin_audio_ports {
            count: Some(ports_count::<P>),
            get: Some(ports_get::<P>),
        },
        latency: clap_plugin_latency {
            get: Some(latency_get::<P>),
        },
        tail: clap_plugin_tail {
            get: Some(tail_get::<P>),
        },
        state: clap_plugin_state {
            save: Some(state_save::<P>),
            load: Some(state_load::<P>),
        },
        note_ports: clap_plugin_note_ports {
            count: Some(note_ports_count::<P>),
            get: Some(note_ports_get::<P>),
        },
    };
}

unsafe extern "C" fn get_extension<P: Plugin>(
    _p: *const clap_plugin,
    id: *const c_char,
) -> *const c_void {
    // Extension tables are promoted constants: one static copy per plugin type.
    let e: &'static Exts = &<P as HasExts>::EXTS;
    // SAFETY: NUL-terminated id.
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_PARAMS {
        (&e.params as *const clap_plugin_params).cast()
    } else if id == CLAP_EXT_AUDIO_PORTS {
        (&e.ports as *const clap_plugin_audio_ports).cast()
    } else if id == CLAP_EXT_LATENCY {
        (&e.latency as *const clap_plugin_latency).cast()
    } else if id == CLAP_EXT_TAIL {
        (&e.tail as *const clap_plugin_tail).cast()
    } else if id == CLAP_EXT_NOTE_PORTS && P::INSTRUMENT {
        (&e.note_ports as *const clap_plugin_note_ports).cast()
    } else if id == CLAP_EXT_STATE && P::HAS_STATE {
        (&e.state as *const clap_plugin_state).cast()
    } else {
        ptr::null()
    }
}

/// Helper for [`export_clap!`]: finds an export by plugin id.
///
/// # Safety
/// `id` is null or a NUL-terminated string.
pub unsafe fn find(exports: &[Export], id: *const c_char) -> Option<&Export> {
    if id.is_null() {
        return None;
    }
    // SAFETY: NUL-terminated id from the host.
    let id = unsafe { CStr::from_ptr(id) };
    // SAFETY: descriptor ids are static C strings.
    exports
        .iter()
        .find(|e| unsafe { CStr::from_ptr(e.desc.0.id) } == id)
}

/// Exports the listed [`Plugin`] types as this library's `clap_entry`.
#[macro_export]
macro_rules! export_clap {
    ($($p:ty),+ $(,)?) => {
        const _: () = {
            use $crate::clap_sys::entry::clap_plugin_entry;
            use $crate::clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
            use $crate::clap_sys::host::clap_host;
            use $crate::clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
            use ::std::ffi::{c_char, c_void, CStr};

            static EXPORTS: &[$crate::Export] = &[$(
                $crate::Export {
                    desc: {
                        static D: $crate::SyncDesc = $crate::descriptor(&<$p as $crate::Plugin>::INFO, <$p as $crate::Plugin>::CHANNELS);
                        &D
                    },
                    create: |h| {
                        static D: $crate::SyncDesc = $crate::descriptor(&<$p as $crate::Plugin>::INFO, <$p as $crate::Plugin>::CHANNELS);
                        $crate::create::<$p>(&D, h)
                    },
                },
            )+];

            unsafe extern "C" fn count(_f: *const clap_plugin_factory) -> u32 {
                EXPORTS.len() as u32
            }
            unsafe extern "C" fn desc(_f: *const clap_plugin_factory, i: u32) -> *const clap_plugin_descriptor {
                EXPORTS.get(i as usize).map_or(::std::ptr::null(), |e| &e.desc.0)
            }
            unsafe extern "C" fn create(
                _f: *const clap_plugin_factory,
                host: *const clap_host,
                id: *const c_char,
            ) -> *const clap_plugin {
                // SAFETY: id comes from the host as a C string.
                match unsafe { $crate::find(EXPORTS, id) } {
                    Some(e) => (e.create)(host),
                    None => ::std::ptr::null(),
                }
            }
            static FACTORY: clap_plugin_factory = clap_plugin_factory {
                get_plugin_count: Some(count),
                get_plugin_descriptor: Some(desc),
                create_plugin: Some(create),
            };
            unsafe extern "C" fn init(_path: *const c_char) -> bool {
                true
            }
            unsafe extern "C" fn deinit() {}
            unsafe extern "C" fn get_factory(id: *const c_char) -> *const c_void {
                // SAFETY: NUL-terminated id from the host.
                if !id.is_null() && unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
                    (&FACTORY as *const clap_plugin_factory).cast()
                } else {
                    ::std::ptr::null()
                }
            }
            #[unsafe(no_mangle)]
            #[allow(non_upper_case_globals)]
            pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
                clap_version: $crate::clap_sys::version::CLAP_VERSION,
                init: Some(init),
                deinit: Some(deinit),
                get_factory: Some(get_factory),
            };
        };
    };
}
