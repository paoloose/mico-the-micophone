//! CLAP hosting through `clap-sys`.
//!
//! Threading follows the CLAP spec: `init`, `activate`, `deactivate`, `destroy`, `params`
//! queries and `on_main_thread` run on the host's main thread; `start_processing`, `process`
//! and `stop_processing` run on the audio thread.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_NOTE_OFF, CLAP_EVENT_NOTE_ON, CLAP_EVENT_PARAM_VALUE,
    CLAP_EVENT_TRANSPORT, CLAP_TRANSPORT_HAS_BEATS_TIMELINE, CLAP_TRANSPORT_HAS_SECONDS_TIMELINE,
    CLAP_TRANSPORT_HAS_TEMPO, CLAP_TRANSPORT_HAS_TIME_SIGNATURE, CLAP_TRANSPORT_IS_PLAYING,
    clap_event_header, clap_event_note, clap_event_param_value, clap_event_transport,
    clap_input_events, clap_output_events,
};
use clap_sys::ext::audio_ports::{
    CLAP_EXT_AUDIO_PORTS, clap_audio_port_info, clap_host_audio_ports, clap_plugin_audio_ports,
};
use clap_sys::ext::gui::{
    CLAP_EXT_GUI, clap_host_gui, clap_plugin_gui, clap_window, clap_window_handle,
};
use clap_sys::ext::latency::{CLAP_EXT_LATENCY, clap_host_latency, clap_plugin_latency};
use clap_sys::ext::log::{CLAP_EXT_LOG, clap_host_log, clap_log_severity};
use clap_sys::ext::note_ports::{CLAP_EXT_NOTE_PORTS, clap_plugin_note_ports};
use clap_sys::ext::params::{
    CLAP_EXT_PARAMS, CLAP_PARAM_IS_ENUM, CLAP_PARAM_IS_HIDDEN, CLAP_PARAM_IS_READONLY,
    CLAP_PARAM_IS_STEPPED, clap_host_params, clap_param_clear_flags, clap_param_info,
    clap_param_rescan_flags, clap_plugin_params,
};
use clap_sys::ext::posix_fd_support::{CLAP_EXT_POSIX_FD_SUPPORT, clap_host_posix_fd_support};
#[cfg(unix)]
use clap_sys::ext::posix_fd_support::{
    CLAP_POSIX_FD_READ, CLAP_POSIX_FD_WRITE, clap_plugin_posix_fd_support,
};
use clap_sys::ext::state::{CLAP_EXT_STATE, clap_host_state, clap_plugin_state};
use clap_sys::ext::tail::{CLAP_EXT_TAIL, clap_plugin_tail};
use clap_sys::ext::thread_check::{CLAP_EXT_THREAD_CHECK, clap_host_thread_check};
use clap_sys::ext::timer_support::{
    CLAP_EXT_TIMER_SUPPORT, clap_host_timer_support, clap_plugin_timer_support,
};
use clap_sys::factory::plugin_factory::{CLAP_PLUGIN_FACTORY_ID, clap_plugin_factory};
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::clap_plugin;
use clap_sys::process::clap_process;
use clap_sys::stream::{clap_istream, clap_ostream};
use clap_sys::version::{CLAP_VERSION, clap_version_is_compatible};
use libloading::Library;
use mico_ipc::{ParamInfo, ParamKind, PluginFormat, PluginInfo};

/// The window system plugin editors embed into.
#[cfg(unix)]
const WINDOW_API: &std::ffi::CStr = clap_sys::ext::gui::CLAP_WINDOW_API_X11;
#[cfg(windows)]
const WINDOW_API: &std::ffi::CStr = clap_sys::ext::gui::CLAP_WINDOW_API_WIN32;

#[cfg(unix)]
fn window_handle(id: u64) -> clap_window_handle {
    clap_window_handle { x11: id }
}

#[cfg(windows)]
fn window_handle(id: u64) -> clap_window_handle {
    clap_window_handle {
        win32: id as usize as *mut std::ffi::c_void,
    }
}

use crate::effect::{ChannelBuffers, Effect, MAX_BLOCK, MainThreadHandle, SAMPLE_RATE, sanitize};

static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();
thread_local! {
    static IS_AUDIO: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Call once from the main thread before loading CLAP plugins.
pub fn mark_main_thread() {
    let _ = MAIN_THREAD.set(std::thread::current().id());
}

/// Call once from the audio thread.
pub fn mark_audio_thread() {
    IS_AUDIO.with(|c| c.set(true));
}

fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: CLAP strings are NUL-terminated.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

fn cbuf(b: &[c_char]) -> String {
    let bytes: Vec<u8> = b
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A loaded `.clap` file: `init` on load, `deinit` when the last user is gone.
struct ClapLib {
    lib: Library,
    entry: *const clap_plugin_entry,
}

// SAFETY: the entry is a static table inside the library.
unsafe impl Send for ClapLib {}
unsafe impl Sync for ClapLib {}

impl Drop for ClapLib {
    fn drop(&mut self) {
        // SAFETY: deinit once, after every plugin of this library was destroyed.
        unsafe {
            if let Some(d) = (*self.entry).deinit {
                d();
            }
        }
        let _ = &self.lib;
    }
}

fn libs() -> &'static Mutex<HashMap<PathBuf, std::sync::Weak<ClapLib>>> {
    static L: OnceLock<Mutex<HashMap<PathBuf, std::sync::Weak<ClapLib>>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

fn open(path: &Path) -> Result<Arc<ClapLib>, String> {
    let mut map = libs().lock().unwrap();
    if let Some(l) = map.get(path).and_then(|w| w.upgrade()) {
        return Ok(l);
    }
    // a macOS bundle holds its binary inside; `init` still gets the bundle's path
    let binary =
        crate::bundle::binary_path(crate::bundle::Os::current(), PluginFormat::Clap, path)?;
    // SAFETY: loading plugin code is the host's job; this runs in the isolated process.
    let lib = unsafe { Library::new(&binary) }.map_err(|e| e.to_string())?;
    // SAFETY: `clap_entry` is a data symbol of type clap_plugin_entry.
    let entry: *const clap_plugin_entry = unsafe {
        *lib.get::<*const clap_plugin_entry>(b"clap_entry\0")
            .map_err(|_| "not a CLAP plugin (no clap_entry)".to_string())?
    };
    // SAFETY: entry points into the library.
    let e = unsafe { &*entry };
    if !clap_version_is_compatible(e.clap_version) {
        return Err("incompatible CLAP version".into());
    }
    let p = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: init with the plugin path, per spec.
    if !unsafe { (e.init.ok_or("bad entry")?)(p.as_ptr()) } {
        return Err("plugin library refused to initialise".into());
    }
    let l = Arc::new(ClapLib { lib, entry });
    map.insert(path.to_path_buf(), Arc::downgrade(&l));
    Ok(l)
}

fn factory(lib: &ClapLib) -> Result<&clap_plugin_factory, String> {
    // SAFETY: entry valid while lib lives.
    let f =
        unsafe { ((*lib.entry).get_factory.ok_or("bad entry")?)(CLAP_PLUGIN_FACTORY_ID.as_ptr()) };
    if f.is_null() {
        return Err("no plugin factory".into());
    }
    // SAFETY: the factory id guarantees the type.
    Ok(unsafe { &*f.cast::<clap_plugin_factory>() })
}

// ---------------------------------------------------------------------------- host callbacks

/// Per-instance host state, pointed to by `clap_host.host_data`.
struct HostState {
    callback_requested: AtomicBool,
    latency_changed: AtomicBool,
    restart_requested: AtomicBool,
    /// The plugin said its state changed (`clap_host_state.mark_dirty`).
    state_dirty: AtomicBool,
    /// The plugin closed its editor, or asked for another editor size.
    gui_closed: AtomicBool,
    gui_resize: Mutex<Option<(u32, u32)>>,
    /// Timers (id, period, next) and file descriptors (fd, flags) the plugin registered.
    timers: Mutex<Vec<(clap_id, Duration, Instant)>>,
    fds: Mutex<Vec<(i32, u32)>>,
    name: String,
}

unsafe extern "C" fn get_extension(_h: *const clap_host, id: *const c_char) -> *const c_void {
    // SAFETY: id is a C string.
    let id = unsafe { CStr::from_ptr(id) };
    if id == CLAP_EXT_THREAD_CHECK {
        (&THREAD_CHECK as *const clap_host_thread_check).cast()
    } else if id == CLAP_EXT_LOG {
        (&LOG as *const clap_host_log).cast()
    } else if id == CLAP_EXT_PARAMS {
        (&HOST_PARAMS as *const clap_host_params).cast()
    } else if id == CLAP_EXT_LATENCY {
        (&HOST_LATENCY as *const clap_host_latency).cast()
    } else if id == CLAP_EXT_AUDIO_PORTS {
        (&HOST_AUDIO_PORTS as *const clap_host_audio_ports).cast()
    } else if id == CLAP_EXT_STATE {
        (&HOST_STATE as *const clap_host_state).cast()
    } else if id == CLAP_EXT_GUI {
        (&HOST_GUI as *const clap_host_gui).cast()
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        (&HOST_TIMERS as *const clap_host_timer_support).cast()
    } else if id == CLAP_EXT_POSIX_FD_SUPPORT {
        (&HOST_FDS as *const clap_host_posix_fd_support).cast()
    } else {
        ptr::null()
    }
}

fn state(h: *const clap_host) -> Option<&'static HostState> {
    // SAFETY: host_data is a HostState kept alive as long as the plugin instance.
    unsafe {
        h.as_ref()
            .and_then(|h| h.host_data.cast::<HostState>().as_ref())
    }
}

unsafe extern "C" fn request_restart(h: *const clap_host) {
    if let Some(s) = state(h) {
        s.restart_requested.store(true, Ordering::Relaxed);
    }
}
unsafe extern "C" fn request_process(_h: *const clap_host) {}
unsafe extern "C" fn request_callback(h: *const clap_host) {
    if let Some(s) = state(h) {
        s.callback_requested.store(true, Ordering::Release);
    }
}
unsafe extern "C" fn is_main_thread(_h: *const clap_host) -> bool {
    MAIN_THREAD.get() == Some(&std::thread::current().id())
}
unsafe extern "C" fn is_audio_thread(_h: *const clap_host) -> bool {
    IS_AUDIO.with(|c| c.get())
}
unsafe extern "C" fn log(h: *const clap_host, sev: clap_log_severity, msg: *const c_char) {
    let name = state(h).map_or("?", |s| s.name.as_str());
    eprintln!("mico-fx-host: [{name}] ({sev}) {}", cstr(msg));
}
unsafe extern "C" fn params_rescan(_h: *const clap_host, _f: clap_param_rescan_flags) {}
unsafe extern "C" fn params_clear(_h: *const clap_host, _id: clap_id, _f: clap_param_clear_flags) {}
unsafe extern "C" fn params_request_flush(_h: *const clap_host) {}
unsafe extern "C" fn latency_changed(h: *const clap_host) {
    if let Some(s) = state(h) {
        s.latency_changed.store(true, Ordering::Relaxed);
    }
}
unsafe extern "C" fn mark_dirty(h: *const clap_host) {
    if let Some(s) = state(h) {
        s.state_dirty.store(true, Ordering::Release);
    }
}
unsafe extern "C" fn ports_flag_supported(_h: *const clap_host, _f: u32) -> bool {
    false
}
unsafe extern "C" fn ports_rescan(_h: *const clap_host, _f: u32) {}

static THREAD_CHECK: clap_host_thread_check = clap_host_thread_check {
    is_main_thread: Some(is_main_thread),
    is_audio_thread: Some(is_audio_thread),
};
static LOG: clap_host_log = clap_host_log { log: Some(log) };
static HOST_PARAMS: clap_host_params = clap_host_params {
    rescan: Some(params_rescan),
    clear: Some(params_clear),
    request_flush: Some(params_request_flush),
};
static HOST_LATENCY: clap_host_latency = clap_host_latency {
    changed: Some(latency_changed),
};
static HOST_STATE: clap_host_state = clap_host_state {
    mark_dirty: Some(mark_dirty),
};

unsafe extern "C" fn gui_hints_changed(_h: *const clap_host) {}
unsafe extern "C" fn gui_request_resize(h: *const clap_host, width: u32, height: u32) -> bool {
    state(h).is_some_and(|s| {
        if let Ok(mut r) = s.gui_resize.lock() {
            *r = Some((width, height));
        }
        true
    })
}
unsafe extern "C" fn gui_request_show(_h: *const clap_host) -> bool {
    true
}
unsafe extern "C" fn gui_request_hide(_h: *const clap_host) -> bool {
    false
}
unsafe extern "C" fn gui_closed(h: *const clap_host, _was_destroyed: bool) {
    if let Some(s) = state(h) {
        s.gui_closed.store(true, Ordering::Release);
    }
}
static HOST_GUI: clap_host_gui = clap_host_gui {
    resize_hints_changed: Some(gui_hints_changed),
    request_resize: Some(gui_request_resize),
    request_show: Some(gui_request_show),
    request_hide: Some(gui_request_hide),
    closed: Some(gui_closed),
};

unsafe extern "C" fn register_timer(h: *const clap_host, period_ms: u32, id: *mut clap_id) -> bool {
    let Some(s) = state(h) else { return false };
    let Ok(mut timers) = s.timers.lock() else {
        return false;
    };
    let next = timers.iter().map(|t| t.0 + 1).max().unwrap_or(1);
    let period = Duration::from_millis(u64::from(period_ms.max(10)));
    timers.push((next, period, Instant::now() + period));
    // SAFETY: the plugin passes storage for the id.
    unsafe { *id = next };
    true
}
unsafe extern "C" fn unregister_timer(h: *const clap_host, id: clap_id) -> bool {
    state(h).is_some_and(|s| s.timers.lock().map(|mut t| t.retain(|x| x.0 != id)).is_ok())
}
static HOST_TIMERS: clap_host_timer_support = clap_host_timer_support {
    register_timer: Some(register_timer),
    unregister_timer: Some(unregister_timer),
};

unsafe extern "C" fn register_fd(h: *const clap_host, fd: i32, flags: u32) -> bool {
    state(h).is_some_and(|s| {
        s.fds
            .lock()
            .map(|mut f| {
                f.retain(|x| x.0 != fd);
                f.push((fd, flags));
            })
            .is_ok()
    })
}
unsafe extern "C" fn unregister_fd(h: *const clap_host, fd: i32) -> bool {
    state(h).is_some_and(|s| s.fds.lock().map(|mut f| f.retain(|x| x.0 != fd)).is_ok())
}
static HOST_FDS: clap_host_posix_fd_support = clap_host_posix_fd_support {
    register_fd: Some(register_fd),
    modify_fd: Some(register_fd),
    unregister_fd: Some(unregister_fd),
};
static HOST_AUDIO_PORTS: clap_host_audio_ports = clap_host_audio_ports {
    is_rescan_flag_supported: Some(ports_flag_supported),
    rescan: Some(ports_rescan),
};

fn make_host(state: *mut HostState) -> Box<clap_host> {
    Box::new(clap_host {
        clap_version: CLAP_VERSION,
        host_data: state.cast(),
        name: c"Mico the Micophone".as_ptr(),
        vendor: c"Mico".as_ptr(),
        url: c"https://github.com/paoloose/mico-the-micophone".as_ptr(),
        version: c"0.1.0".as_ptr(),
        get_extension: Some(get_extension),
        request_restart: Some(request_restart),
        request_process: Some(request_process),
        request_callback: Some(request_callback),
    })
}

// ---------------------------------------------------------------------------- event lists

/// Parameter events for one `process` call; preallocated, never grows on the audio thread.
/// One event of a block: a parameter change or a note.
#[repr(C)]
#[derive(Clone, Copy)]
union Event {
    param: clap_event_param_value,
    note: clap_event_note,
}

struct EventList {
    events: Vec<Event>,
}

unsafe extern "C" fn ev_size(list: *const clap_input_events) -> u32 {
    // SAFETY: ctx is our EventList for the duration of the call.
    unsafe { (*(*list).ctx.cast::<EventList>()).events.len() as u32 }
}
unsafe extern "C" fn ev_get(list: *const clap_input_events, i: u32) -> *const clap_event_header {
    // SAFETY: as above; index checked.
    unsafe {
        let l = &*(*list).ctx.cast::<EventList>();
        l.events
            .get(i as usize)
            // SAFETY: both members start with the header.
            .map_or(ptr::null(), |e| {
                (&e.param.header) as *const clap_event_header
            })
    }
}
unsafe extern "C" fn out_try_push(
    _l: *const clap_output_events,
    _e: *const clap_event_header,
) -> bool {
    // Mico ignores events from plugins (no automation recording).
    true
}

fn note_event(key: u8, velocity: u8) -> Event {
    Event {
        note: clap_event_note {
            header: clap_event_header {
                size: std::mem::size_of::<clap_event_note>() as u32,
                time: 0,
                space_id: CLAP_CORE_EVENT_SPACE_ID,
                type_: if velocity > 0 {
                    CLAP_EVENT_NOTE_ON
                } else {
                    CLAP_EVENT_NOTE_OFF
                },
                flags: 0,
            },
            note_id: -1,
            port_index: 0,
            channel: 0,
            key: i16::from(key),
            velocity: f64::from(velocity) / 127.0,
        },
    }
}

/// Mico's clock at `frame`, as CLAP's transport.
fn transport_event(frame: i64) -> clap_event_transport {
    let p = crate::transport::at(frame);
    let beat = |b: f64| (b * CLAP_BEATTIME_FACTOR as f64).round() as i64;
    clap_event_transport {
        header: clap_event_header {
            size: std::mem::size_of::<clap_event_transport>() as u32,
            time: 0,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_TRANSPORT,
            flags: 0,
        },
        flags: CLAP_TRANSPORT_HAS_TEMPO
            | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
            | CLAP_TRANSPORT_HAS_SECONDS_TIMELINE
            | CLAP_TRANSPORT_HAS_TIME_SIGNATURE
            | CLAP_TRANSPORT_IS_PLAYING,
        song_pos_beats: beat(p.beats),
        song_pos_seconds: (p.seconds * CLAP_SECTIME_FACTOR as f64).round() as i64,
        tempo: p.bpm,
        tempo_inc: 0.0,
        loop_start_beats: 0,
        loop_end_beats: 0,
        loop_start_seconds: 0,
        loop_end_seconds: 0,
        bar_start: beat(p.bar_start),
        bar_number: p.bar as i32,
        tsig_num: u16::from(p.beats_per_bar),
        tsig_denom: u16::from(p.beat_unit),
    }
}

fn param_event(id: clap_id, value: f64) -> Event {
    Event {
        param: clap_event_param_value {
            header: clap_event_header {
                size: std::mem::size_of::<clap_event_param_value>() as u32,
                time: 0,
                space_id: CLAP_CORE_EVENT_SPACE_ID,
                type_: CLAP_EVENT_PARAM_VALUE,
                flags: 0,
            },
            param_id: id,
            cookie: ptr::null_mut(),
            note_id: -1,
            port_index: -1,
            channel: -1,
            key: -1,
            value,
        },
    }
}

// ---------------------------------------------------------------------------- scanning

struct Described {
    info: PluginInfo,
    ids: Vec<clap_id>,
    values: Vec<f32>,
    latency: u32,
}

/// # Safety
/// `plugin` is an initialised instance; main thread.
unsafe fn describe(plugin: *const clap_plugin, path: &Path) -> Described {
    // SAFETY: per caller.
    let p = unsafe { &*plugin };
    let d = unsafe { &*p.desc };
    let ext = |id: &CStr| -> *const c_void {
        p.get_extension
            // SAFETY: valid plugin and id.
            .map_or(ptr::null(), |g| unsafe { g(plugin, id.as_ptr()) })
    };
    let mut params = Vec::new();
    let mut ids = Vec::new();
    let mut values = Vec::new();
    let pe = ext(CLAP_EXT_PARAMS).cast::<clap_plugin_params>();
    // SAFETY: extension tables returned by the plugin.
    if let Some(pe) = unsafe { pe.as_ref() }
        && let (Some(count), Some(get_info)) = (pe.count, pe.get_info)
    {
        for i in 0..unsafe { count(plugin) } {
            let mut pi: clap_param_info = unsafe { std::mem::zeroed() };
            if !unsafe { get_info(plugin, i, &mut pi) } {
                continue;
            }
            if pi.flags & (CLAP_PARAM_IS_HIDDEN | CLAP_PARAM_IS_READONLY) != 0 {
                continue;
            }
            let (min, max) = (pi.min_value as f32, pi.max_value as f32);
            let stepped = pi.flags & CLAP_PARAM_IS_STEPPED != 0;
            let kind = if pi.flags & CLAP_PARAM_IS_ENUM != 0 {
                ParamKind::Enum
            } else if stepped && min == 0.0 && max == 1.0 {
                ParamKind::Toggle
            } else if stepped {
                ParamKind::Int
            } else {
                ParamKind::Float
            };
            let mut choices = Vec::new();
            if kind == ParamKind::Enum
                && let Some(to_text) = pe.value_to_text
            {
                for v in (min as i64)..=(max as i64).min(min as i64 + 64) {
                    let mut buf = [0 as c_char; 128];
                    let ok = unsafe { to_text(plugin, pi.id, v as f64, buf.as_mut_ptr(), 128) };
                    choices.push(if ok { cbuf(&buf) } else { v.to_string() });
                }
            }
            let mut cur = pi.default_value;
            if let Some(gv) = pe.get_value {
                unsafe { gv(plugin, pi.id, &mut cur) };
            }
            ids.push(pi.id);
            values.push(cur as f32);
            params.push(ParamInfo {
                slider_max: None,
                key: pi.id.to_string(),
                name: cbuf(&pi.name),
                min,
                max,
                default: sanitize(pi.default_value as f32, min, max),
                unit: String::new(),
                kind,
                choices,
                widget: None,
                log: false,
            });
        }
    }
    let (mut ins, mut outs) = (0u32, 0u32);
    let ap = ext(CLAP_EXT_AUDIO_PORTS).cast::<clap_plugin_audio_ports>();
    if let Some(ap) = unsafe { ap.as_ref() }
        && let (Some(count), Some(get)) = (ap.count, ap.get)
    {
        for (is_input, n) in [(true, &mut ins), (false, &mut outs)] {
            if unsafe { count(plugin, is_input) } > 0 {
                let mut info: clap_audio_port_info = unsafe { std::mem::zeroed() };
                if unsafe { get(plugin, 0, is_input, &mut info) } {
                    *n = info.channel_count;
                }
            }
        }
    }
    let lat = ext(CLAP_EXT_LATENCY).cast::<clap_plugin_latency>();
    let latency = unsafe { lat.as_ref() }
        .and_then(|l| l.get)
        .map_or(0, |g| unsafe { g(plugin) });
    let gui = ext(CLAP_EXT_GUI).cast::<clap_plugin_gui>();
    let native_editor = unsafe { gui.as_ref() }
        .and_then(|g| g.is_api_supported)
        .is_some_and(|f| unsafe { f(plugin, WINDOW_API.as_ptr(), false) });
    let np = ext(CLAP_EXT_NOTE_PORTS).cast::<clap_plugin_note_ports>();
    let note_input = unsafe { np.as_ref() }
        .and_then(|n| n.count)
        .is_some_and(|count| unsafe { count(plugin, true) } > 0);
    let unsupported = if outs == 0 || (ins == 0 && !note_input) {
        Some(
            "not an audio effect or instrument (needs an audio output, and an audio or note input)"
                .to_string(),
        )
    } else if ins > 8 || outs > 8 {
        Some("too many audio channels".to_string())
    } else {
        None
    };
    Described {
        info: PluginInfo {
            reference: format!("clap:{}", cstr(d.id)),
            format: PluginFormat::Clap,
            name: cstr(d.name),
            vendor: cstr(d.vendor),
            path: path.display().to_string(),
            note_input,
            native_editor,
            sidechain_inputs: 0,
            audio_inputs: ins,
            audio_outputs: outs,
            params,
            meters: vec![],
            unsupported,
        },
        ids,
        values,
        latency,
    }
}

/// Lists the plugins in one `.clap` file (instantiating each briefly to read its params).
pub fn scan_file(path: &Path) -> Result<Vec<PluginInfo>, String> {
    mark_main_thread();
    let lib = open(path)?;
    let f = factory(&lib)?;
    let mut out = Vec::new();
    let n = unsafe { (f.get_plugin_count.ok_or("bad factory")?)(f) };
    for i in 0..n {
        let d = unsafe { (f.get_plugin_descriptor.ok_or("bad factory")?)(f, i) };
        if d.is_null() {
            continue;
        }
        let id = cstr(unsafe { (*d).id });
        match Instance::create(&lib, &id, path) {
            Ok(inst) => {
                let desc = unsafe { describe(inst.plugin, path) };
                out.push(desc.info);
            }
            Err(e) => out.push(PluginInfo {
                reference: format!("clap:{id}"),
                format: PluginFormat::Clap,
                name: cstr(unsafe { (*d).name }),
                vendor: cstr(unsafe { (*d).vendor }),
                path: path.display().to_string(),
                note_input: false,
                native_editor: false,
                sidechain_inputs: 0,
                audio_inputs: 0,
                audio_outputs: 0,
                params: vec![],
                meters: vec![],
                unsupported: Some(e),
            }),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------- instances

/// An initialised (not yet activated) plugin and the host structures it points to.
struct Instance {
    plugin: *const clap_plugin,
    _host: Box<clap_host>,
    state: Box<HostState>,
    _lib: Arc<ClapLib>,
}

impl Instance {
    fn create(lib: &Arc<ClapLib>, id: &str, path: &Path) -> Result<Instance, String> {
        let f = factory(lib)?;
        let mut state = Box::new(HostState {
            callback_requested: AtomicBool::new(false),
            latency_changed: AtomicBool::new(false),
            restart_requested: AtomicBool::new(false),
            state_dirty: AtomicBool::new(false),
            gui_closed: AtomicBool::new(false),
            gui_resize: Mutex::new(None),
            timers: Mutex::new(Vec::new()),
            fds: Mutex::new(Vec::new()),
            name: id.to_string(),
        });
        let host = make_host(&mut *state);
        let cid = CString::new(id).map_err(|e| e.to_string())?;
        // SAFETY: factory valid; host outlives the plugin (both owned by Instance).
        let plugin = unsafe { (f.create_plugin.ok_or("bad factory")?)(f, &*host, cid.as_ptr()) };
        if plugin.is_null() {
            return Err(format!("could not create {id} from {}", path.display()));
        }
        let inst = Instance {
            plugin,
            _host: host,
            state,
            _lib: lib.clone(),
        };
        // SAFETY: init right after creation, main thread.
        if !unsafe { ((*plugin).init.ok_or("bad plugin")?)(plugin) } {
            return Err("plugin failed to initialise".into());
        }
        Ok(inst)
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: destroy once; the plugin is deactivated by then.
        unsafe {
            if let Some(d) = (*self.plugin).destroy {
                d(self.plugin);
            }
        }
    }
}

// ---------------------------------------------------------------------------- plugin state

struct ReadStream<'a> {
    data: &'a [u8],
}

unsafe extern "C" fn stream_read(s: *const clap_istream, buf: *mut c_void, size: u64) -> i64 {
    // SAFETY: ctx is the ReadStream of `load_plugin_state`, alive during the call; `buf`
    // holds `size` bytes.
    unsafe {
        let r = &mut *(*s).ctx.cast::<ReadStream>();
        let n = r.data.len().min(size as usize);
        ptr::copy_nonoverlapping(r.data.as_ptr(), buf.cast::<u8>(), n);
        r.data = &r.data[n..];
        n as i64
    }
}

unsafe extern "C" fn stream_write(s: *const clap_ostream, buf: *const c_void, size: u64) -> i64 {
    // SAFETY: ctx is the Vec of `save_plugin_state`, alive during the call; `buf` holds
    // `size` bytes.
    unsafe {
        let out = &mut *(*s).ctx.cast::<Vec<u8>>();
        if out.len() + size as usize > crate::state_file::MAX_STATE {
            return -1;
        }
        out.extend_from_slice(std::slice::from_raw_parts(buf.cast::<u8>(), size as usize));
        size as i64
    }
}

fn state_ext(plugin: *const clap_plugin) -> Option<&'static clap_plugin_state> {
    // SAFETY: valid plugin; extension tables live as long as the plugin's library.
    unsafe {
        (*plugin)
            .get_extension
            .map_or(ptr::null(), |g| g(plugin, CLAP_EXT_STATE.as_ptr()))
            .cast::<clap_plugin_state>()
            .as_ref()
    }
}

/// The plugin's state, on the main thread.
fn save_plugin_state(plugin: *const clap_plugin) -> Option<Vec<u8>> {
    let save = state_ext(plugin)?.save?;
    let mut out: Vec<u8> = Vec::new();
    let stream = clap_ostream {
        ctx: (&mut out as *mut Vec<u8>).cast(),
        write: Some(stream_write),
    };
    // SAFETY: main thread, valid plugin and stream.
    unsafe { save(plugin, &stream) }.then_some(out)
}

/// Gives the plugin its saved state, on the main thread.
fn load_plugin_state(plugin: *const clap_plugin, bytes: &[u8]) -> bool {
    let Some(load) = state_ext(plugin).and_then(|e| e.load) else {
        return false;
    };
    let mut r = ReadStream { data: bytes };
    let stream = clap_istream {
        ctx: (&mut r as *mut ReadStream).cast(),
        read: Some(stream_read),
    };
    // SAFETY: main thread, valid plugin and stream.
    unsafe { load(plugin, &stream) }
}

pub struct ClapEffect {
    inst: Instance,
    info: PluginInfo,
    ids: Vec<clap_id>,
    values: Vec<f32>,
    latency: u32,
    events: Box<EventList>,
    in_events: clap_input_events,
    out_events: clap_output_events,
    bufs: ChannelBuffers,
    in_ptrs: Vec<*mut f32>,
    out_ptrs: Vec<*mut f32>,
    steady: i64,
    processing: bool,
    active: bool,
    /// Keys held down (to release them when the instrument is turned off).
    held: [bool; 128],
    /// `clap:<id>`, recorded with the saved state.
    reference: String,
    /// Where this instance's state is saved, when it has any to save.
    state_path: Option<PathBuf>,
    /// The state restored at load (it replaced the stored parameter values).
    restored: Option<Vec<u8>>,
}

// SAFETY: the instance moves between the main and the audio thread following CLAP's threading
// rules; raw pointers point into memory owned by this struct.
unsafe impl Send for ClapEffect {}

impl ClapEffect {
    pub fn load(
        path: &Path,
        id: &str,
        initial: &HashMap<String, f32>,
        state: Option<PathBuf>,
    ) -> Result<Self, String> {
        mark_main_thread();
        let lib = open(path)?;
        let inst = Instance::create(&lib, id, path)?;
        let reference = format!("clap:{id}");
        let state_path = state.filter(|_| state_ext(inst.plugin).is_some());
        // a saved state replaces the stored values; read before describing, so the values
        // listed are the restored ones
        let restored = state_path
            .as_deref()
            .and_then(|p| crate::state_file::read(p, &reference))
            .filter(|bytes| load_plugin_state(inst.plugin, bytes));
        let d = unsafe { describe(inst.plugin, path) };
        if let Some(r) = &d.info.unsupported {
            return Err(r.clone());
        }
        let initial = if restored.is_some() {
            &HashMap::new()
        } else {
            initial
        };
        let mut events = Box::new(EventList {
            events: Vec::with_capacity(256),
        });
        let ctx: *mut EventList = &mut *events;
        let mut e = ClapEffect {
            in_events: clap_input_events {
                ctx: ctx.cast(),
                size: Some(ev_size),
                get: Some(ev_get),
            },
            out_events: clap_output_events {
                ctx: ptr::null_mut(),
                try_push: Some(out_try_push),
            },
            bufs: ChannelBuffers::new(d.info.audio_inputs as usize, d.info.audio_outputs as usize),
            in_ptrs: Vec::new(),
            out_ptrs: Vec::new(),
            ids: d.ids,
            values: d.values,
            latency: d.latency,
            info: d.info,
            events,
            inst,
            steady: 0,
            processing: false,
            active: false,
            held: [false; 128],
            reference,
            state_path,
            restored,
        };
        e.in_ptrs = e.bufs.inputs.iter_mut().map(|b| b.as_mut_ptr()).collect();
        e.out_ptrs = e.bufs.outputs.iter_mut().map(|b| b.as_mut_ptr()).collect();
        // initial values through params.flush while inactive
        for (k, v) in initial {
            if let Some(i) = e.info.params.iter().position(|p| &p.key == k) {
                let pi = &e.info.params[i];
                let v = sanitize(*v, pi.min, pi.max);
                e.values[i] = v;
                e.events.events.push(param_event(e.ids[i], v as f64));
            }
        }
        if !e.events.events.is_empty() {
            let pe = e.ext(CLAP_EXT_PARAMS).cast::<clap_plugin_params>();
            if let Some(flush) = unsafe { pe.as_ref() }.and_then(|p| p.flush) {
                unsafe { flush(e.inst.plugin, &e.in_events, &e.out_events) };
            }
            e.events.events.clear();
        }
        // SAFETY: activate on the main thread.
        let ok = unsafe {
            ((*e.inst.plugin).activate.ok_or("bad plugin")?)(
                e.inst.plugin,
                SAMPLE_RATE as f64,
                1,
                MAX_BLOCK as u32,
            )
        };
        if !ok {
            return Err("plugin refused to activate at 48 kHz".into());
        }
        e.active = true;
        let lat = e.ext(CLAP_EXT_LATENCY).cast::<clap_plugin_latency>();
        if let Some(g) = unsafe { lat.as_ref() }.and_then(|l| l.get) {
            e.latency = unsafe { g(e.inst.plugin) };
        }
        Ok(e)
    }

    /// A saved state was restored (and the stored parameter values were not applied).
    pub fn restored_state(&self) -> bool {
        self.restored.is_some()
    }

    fn ext(&self, id: &CStr) -> *const c_void {
        // SAFETY: valid plugin.
        unsafe {
            (*self.inst.plugin)
                .get_extension
                .map_or(ptr::null(), |g| g(self.inst.plugin, id.as_ptr()))
        }
    }
}

impl Effect for ClapEffect {
    fn info(&self) -> &PluginInfo {
        &self.info
    }

    fn values(&self) -> Vec<f32> {
        self.values.clone()
    }

    fn latency(&self) -> u32 {
        self.latency
    }

    fn tail(&self) -> u32 {
        let t = self.ext(CLAP_EXT_TAIL).cast::<clap_plugin_tail>();
        // SAFETY: `get` may be called on the audio thread of an active plugin.
        unsafe { t.as_ref() }
            .and_then(|t| t.get)
            .filter(|_| self.active)
            .map_or(0, |get| unsafe { get(self.inst.plugin) })
    }

    fn set_param(&mut self, index: usize, value: f32) {
        let Some(pi) = self.info.params.get(index) else {
            return;
        };
        let v = sanitize(value, pi.min, pi.max);
        self.values[index] = v;
        if self.events.events.len() < self.events.events.capacity() {
            self.events
                .events
                .push(param_event(self.ids[index], v as f64));
        }
    }

    fn play_note(&mut self, pitch: u8, velocity: u8) {
        let key = pitch.min(127);
        if self.events.events.len() < self.events.events.capacity() {
            self.events.events.push(note_event(key, velocity));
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

    fn process_stereo(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], _meters: &mut [f32]) {
        let plugin = self.inst.plugin;
        if !self.processing {
            mark_audio_thread();
            // SAFETY: audio thread, plugin active.
            self.processing = unsafe { (*plugin).start_processing.is_none_or(|s| s(plugin)) };
            if !self.processing {
                let [ol, or] = output;
                ol.copy_from_slice(input[0]);
                or.copy_from_slice(input[1]);
                return;
            }
        }
        let n = input[0].len().min(input[1].len()).min(MAX_BLOCK);
        self.bufs.load([&input[0][..n], &input[1][..n]]);
        let ins = clap_audio_buffer {
            data32: self.in_ptrs.as_mut_ptr(),
            data64: ptr::null_mut(),
            channel_count: self.in_ptrs.len() as u32,
            latency: 0,
            constant_mask: 0,
        };
        let mut outs = clap_audio_buffer {
            data32: self.out_ptrs.as_mut_ptr(),
            data64: ptr::null_mut(),
            channel_count: self.out_ptrs.len() as u32,
            latency: 0,
            constant_mask: 0,
        };
        let transport = transport_event(self.steady);
        let proc = clap_process {
            steady_time: self.steady,
            frames_count: n as u32,
            transport: &transport,
            // instruments have no audio input port
            audio_inputs: if self.in_ptrs.is_empty() {
                ptr::null()
            } else {
                &ins
            },
            audio_outputs: &mut outs,
            audio_inputs_count: u32::from(!self.in_ptrs.is_empty()),
            audio_outputs_count: 1,
            in_events: &self.in_events,
            out_events: &self.out_events,
        };
        // SAFETY: audio thread, processing started; buffers hold MAX_BLOCK samples.
        unsafe { ((*plugin).process.unwrap())(plugin, &proc) };
        self.events.events.clear();
        self.steady += n as i64;
        let [ol, or] = output;
        self.bufs.store([&mut ol[..n], &mut or[..n]]);
    }

    fn stop(&mut self) {
        if self.processing {
            // SAFETY: audio thread.
            unsafe {
                if let Some(s) = (*self.inst.plugin).stop_processing {
                    s(self.inst.plugin);
                }
            }
            self.processing = false;
        }
    }

    fn take_main_thread_handle(&mut self) -> Option<Box<dyn MainThreadHandle>> {
        let now = Instant::now();
        Some(Box::new(ClapMain {
            plugin: self.inst.plugin,
            state: &*self.inst.state,
            title: self.info.name.clone(),
            editor: None,
            store: self.state_path.take().map(|path| StateStore {
                path,
                reference: self.reference.clone(),
                last: self.restored.take(),
                dirty: false,
                next_save: now,
                next_poll: now + STATE_POLL,
            }),
        }))
    }
}

impl Drop for ClapEffect {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: main thread (effects are dropped there), processing already stopped.
            unsafe {
                if let Some(d) = (*self.inst.plugin).deactivate {
                    d(self.inst.plugin);
                }
            }
        }
    }
}

struct ClapMain {
    plugin: *const clap_plugin,
    state: *const HostState,
    title: String,
    /// The plugin's own editor, embedded in a window of ours.
    editor: Option<crate::host_window::HostWindow>,
    store: Option<StateStore>,
}

fn gui_ext(plugin: *const clap_plugin) -> Option<&'static clap_plugin_gui> {
    // SAFETY: valid plugin; extension tables live as long as its library.
    unsafe {
        (*plugin)
            .get_extension
            .map_or(ptr::null(), |g| g(plugin, CLAP_EXT_GUI.as_ptr()))
            .cast::<clap_plugin_gui>()
            .as_ref()
    }
}

impl ClapMain {
    fn host(&self) -> &HostState {
        // SAFETY: the host state lives as long as the plugin (see the Send impl).
        unsafe { &*self.state }
    }

    fn close_editor(&mut self) {
        // the plugin tears its editor down first, while our window still exists
        let Some(window) = self.editor.take() else {
            return;
        };
        if let Some(destroy) = gui_ext(self.plugin).and_then(|g| g.destroy) {
            // SAFETY: main thread; the GUI was created by `open_editor`.
            unsafe { destroy(self.plugin) };
        }
        drop(window);
    }

    /// The plugin's timers and file descriptors, on the main thread.
    fn run_callbacks(&mut self) {
        let now = Instant::now();
        let due: Vec<clap_id> = self
            .host()
            .timers
            .lock()
            .map(|mut timers| {
                timers
                    .iter_mut()
                    .filter(|t| t.2 <= now)
                    .map(|t| {
                        t.2 = now + t.1;
                        t.0
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !due.is_empty() {
            // SAFETY: valid plugin; timer callbacks run on the main thread.
            let ext = unsafe {
                (*self.plugin)
                    .get_extension
                    .map_or(ptr::null(), |g| {
                        g(self.plugin, CLAP_EXT_TIMER_SUPPORT.as_ptr())
                    })
                    .cast::<clap_plugin_timer_support>()
                    .as_ref()
            };
            if let Some(on_timer) = ext.and_then(|e| e.on_timer) {
                for id in due {
                    // SAFETY: as above.
                    unsafe { on_timer(self.plugin, id) };
                }
            }
        }
        // Windows has no file descriptors to watch (CLAP's fd support is POSIX only)
        #[cfg(unix)]
        self.run_fd_callbacks();
    }

    /// The plugin's file descriptors that are ready, on the main thread.
    #[cfg(unix)]
    fn run_fd_callbacks(&mut self) {
        let fds = self
            .host()
            .fds
            .lock()
            .map(|f| f.clone())
            .unwrap_or_default();
        if fds.is_empty() {
            return;
        }
        // SAFETY: valid plugin; fd callbacks run on the main thread.
        let ext = unsafe {
            (*self.plugin)
                .get_extension
                .map_or(ptr::null(), |g| {
                    g(self.plugin, CLAP_EXT_POSIX_FD_SUPPORT.as_ptr())
                })
                .cast::<clap_plugin_posix_fd_support>()
                .as_ref()
        };
        let Some(on_fd) = ext.and_then(|e| e.on_fd) else {
            return;
        };
        for (fd, flags) in fds {
            let mut events = 0;
            if flags & CLAP_POSIX_FD_READ != 0 {
                events |= libc::POLLIN;
            }
            if flags & CLAP_POSIX_FD_WRITE != 0 {
                events |= libc::POLLOUT;
            }
            let mut p = libc::pollfd {
                fd,
                events,
                revents: 0,
            };
            // SAFETY: a nonblocking poll of the plugin's descriptor.
            if unsafe { libc::poll(&mut p, 1, 0) } > 0 {
                let mut ready = 0;
                if p.revents & libc::POLLIN != 0 {
                    ready |= CLAP_POSIX_FD_READ;
                }
                if p.revents & libc::POLLOUT != 0 {
                    ready |= CLAP_POSIX_FD_WRITE;
                }
                if ready != 0 {
                    // SAFETY: main thread, registered descriptor.
                    unsafe { on_fd(self.plugin, fd, ready) };
                }
            }
        }
    }
}

/// Saving an instance's state: after a parameter change, when the plugin marks it dirty, every
/// few seconds in case it changed on its own (plugins rarely mark it), and when it goes away.
/// Written only when it changed.
struct StateStore {
    path: PathBuf,
    reference: String,
    last: Option<Vec<u8>>,
    dirty: bool,
    next_save: Instant,
    next_poll: Instant,
}

const STATE_POLL: Duration = Duration::from_secs(5);

impl ClapMain {
    fn checkpoint(&mut self, force: bool) {
        let Some(store) = &mut self.store else {
            return;
        };
        let now = Instant::now();
        // SAFETY: the host state lives as long as the plugin (see the Send impl).
        if unsafe { (*self.state).state_dirty.swap(false, Ordering::AcqRel) } {
            store.dirty = true;
            store.next_save = store.next_save.min(now + Duration::from_millis(200));
        }
        let due = force || (store.dirty && now >= store.next_save) || now >= store.next_poll;
        if !due {
            return;
        }
        store.next_poll = now + STATE_POLL;
        store.dirty = false;
        let Some(bytes) = save_plugin_state(self.plugin) else {
            return;
        };
        if store.last.as_ref() == Some(&bytes) {
            return;
        }
        match crate::state_file::write(&store.path, &store.reference, &bytes) {
            Ok(()) => store.last = Some(bytes),
            Err(e) => eprintln!(
                "mico-fx-host: could not save {} state: {e}",
                store.reference
            ),
        }
    }
}

impl Drop for ClapMain {
    fn drop(&mut self) {
        // the effect is still alive (the handle goes first)
        self.close_editor();
        self.checkpoint(true);
    }
}

// SAFETY: only used on the main thread while the effect is alive (the chain owner drops the
// handle before destroying the effect).
unsafe impl Send for ClapMain {}

impl MainThreadHandle for ClapMain {
    fn editor_open(&self) -> bool {
        self.editor.is_some()
    }

    fn open_editor(&mut self) -> Result<(), String> {
        if let Some(w) = &self.editor {
            w.raise();
            return Ok(());
        }
        let gui = gui_ext(self.plugin).ok_or("the plugin has no editor")?;
        let x11 = WINDOW_API.as_ptr();
        // SAFETY: main thread; the GUI calls follow the CLAP gui extension's order.
        unsafe {
            if !gui
                .is_api_supported
                .is_some_and(|f| f(self.plugin, x11, false))
            {
                return Err(format!(
                    "the plugin editor does not support {}",
                    WINDOW_API.to_string_lossy()
                ));
            }
            if !gui.create.is_some_and(|f| f(self.plugin, x11, false)) {
                return Err("the plugin could not create its editor".into());
            }
            let (mut w, mut h) = (640u32, 480u32);
            if let Some(size) = gui.get_size {
                size(self.plugin, &mut w, &mut h);
            }
            let window = match crate::host_window::HostWindow::open(&self.title, w, h) {
                Ok(window) => window,
                Err(e) => {
                    if let Some(d) = gui.destroy {
                        d(self.plugin);
                    }
                    return Err(e);
                }
            };
            let parent = clap_window {
                api: x11,
                specific: window_handle(window.id()),
            };
            if !gui.set_parent.is_some_and(|f| f(self.plugin, &parent)) {
                if let Some(d) = gui.destroy {
                    d(self.plugin);
                }
                return Err("the plugin editor could not be placed in its window".into());
            }
            if let Some(show) = gui.show {
                show(self.plugin);
            }
            self.host().gui_closed.store(false, Ordering::Release);
            self.editor = Some(window);
        }
        Ok(())
    }

    fn parameter_changed(&mut self, _key: &str, _value: f32) {
        if let Some(store) = &mut self.store {
            store.dirty = true;
            store.next_save = Instant::now() + Duration::from_millis(500);
        }
    }

    fn idle(&mut self) {
        // SAFETY: plugin alive (see Send impl).
        unsafe {
            if (*self.state)
                .callback_requested
                .swap(false, Ordering::AcqRel)
                && let Some(f) = (*self.plugin).on_main_thread
            {
                f(self.plugin);
            }
        }
        self.run_callbacks();
        // SAFETY: the host state lives as long as the plugin (see the Send impl).
        let host = unsafe { &*self.state };
        if let Some(w) = &mut self.editor {
            let closed = w.idle() || host.gui_closed.swap(false, Ordering::AcqRel);
            let resize = host.gui_resize.lock().ok().and_then(|mut r| r.take());
            if let Some((width, height)) = resize {
                w.resize(width, height);
            }
            if closed {
                self.close_editor();
            }
        }
        self.checkpoint(false);
    }
}
