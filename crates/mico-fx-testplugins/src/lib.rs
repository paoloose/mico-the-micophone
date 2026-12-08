//! Plugins used by Mico's tests:
//!
//! - CLAP `mico.test.gain` (param 0 = gain in dB), `mico.test.stereo-gain` (the same on a
//!   stereo port, each side on its own), `mico.test.delay` (reports 64 samples of
//!   latency and delays by that much), `mico.test.crash` (aborts on its 10th block),
//!   `mico.test.hang` (stops returning from `process` on its 10th block), `mico.test.big`
//!   (2000 controls, so its scan output is far larger than a pipe buffer, like big real
//!   bundles such as LSP's), `mico.test.latch` (passes audio until it hears a sample above
//!   0.5, then stays silent: the latch is plugin state, saved and restored, not a parameter),
//!   `mico.test.synth` (an instrument: a 0.1 sine per held note, polyphonic), `mico.test.tempo`
//!   (outputs the host's tempo / 1000);
//! - LADSPA 4242 `mico_test_gain` (gain factor, plus an output meter with the input peak);
//! - LV2 `urn:mico:test:gain` (same ports as the LADSPA one, plus an atom input port) and
//!   `urn:mico:test:latch` (the CLAP latch, keeping its latch through the LV2 state
//!   interface) and `urn:mico:test:synth` (an instrument: MIDI notes on an atom port, a 0.1 sine
//!   per held note) and `urn:mico:test:tempo` (reads `time:Position`, outputs its tempo / 1000),
//!   `urn:mico:test:worker` (requires LV2 Worker: loud input asks its worker to mute it), whose
//!   bundle is in `lv2/` next to this crate (the test copies the library
//!   into it).

use std::ffi::{c_char, c_int, c_ulong, c_void};

use mico_clap::{Info, Param, Plugin, StateCell, export_clap};

pub struct Gain {
    g: f32,
}

impl Plugin for Gain {
    const INFO: Info = Info {
        id: c"mico.test.gain",
        name: c"Test gain",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test plugin",
    };
    const PARAMS: &'static [Param] = &[Param {
        id: 0,
        name: "Gain",
        min: -60.0,
        max: 12.0,
        default: 0.0,
        stepped: false,
        unit: "dB",
    }];
    fn new(_sr: f32, _max: u32) -> Self {
        Gain { g: 1.0 }
    }
    fn set_param(&mut self, _id: u32, v: f64) {
        self.g = 10f32.powf(v as f32 / 20.0);
    }
    fn process(&mut self, i: &[&[f32]], o: &mut [&mut [f32]]) {
        for (o, i) in o[0].iter_mut().zip(i[0]) {
            *o = i * self.g;
        }
    }
}

pub struct StereoGain {
    g: f32,
}

impl Plugin for StereoGain {
    const INFO: Info = Info {
        id: c"mico.test.stereo-gain",
        name: c"Test stereo gain",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test plugin",
    };
    const PARAMS: &'static [Param] = Gain::PARAMS;
    const CHANNELS: u32 = 2;
    fn new(_sr: f32, _max: u32) -> Self {
        StereoGain { g: 1.0 }
    }
    fn set_param(&mut self, _id: u32, v: f64) {
        self.g = 10f32.powf(v as f32 / 20.0);
    }
    fn process(&mut self, i: &[&[f32]], o: &mut [&mut [f32]]) {
        for (o, i) in o.iter_mut().zip(i) {
            for (o, i) in o.iter_mut().zip(*i) {
                *o = i * self.g;
            }
        }
    }
}

pub struct Delay {
    line: Vec<f32>,
    pos: usize,
}

impl Plugin for Delay {
    const INFO: Info = Info {
        id: c"mico.test.delay",
        name: c"Test delay",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test plugin",
    };
    const PARAMS: &'static [Param] = &[];
    fn new(_sr: f32, _max: u32) -> Self {
        Delay {
            line: vec![0.0; 64],
            pos: 0,
        }
    }
    fn set_param(&mut self, _id: u32, _v: f64) {}
    fn process(&mut self, i: &[&[f32]], o: &mut [&mut [f32]]) {
        for (o, i) in o[0].iter_mut().zip(i[0]) {
            *o = self.line[self.pos];
            self.line[self.pos] = *i;
            self.pos = (self.pos + 1) % 64;
        }
    }
    fn latency(&self) -> u32 {
        64
    }
}

pub struct Crash {
    blocks: u32,
}

impl Plugin for Crash {
    const INFO: Info = Info {
        id: c"mico.test.crash",
        name: c"Test crash",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test plugin",
    };
    const PARAMS: &'static [Param] = &[];
    fn new(_sr: f32, _max: u32) -> Self {
        Crash { blocks: 0 }
    }
    fn set_param(&mut self, _id: u32, _v: f64) {}
    fn process(&mut self, i: &[&[f32]], o: &mut [&mut [f32]]) {
        self.blocks += 1;
        if self.blocks == 10 {
            std::process::abort();
        }
        o[0].copy_from_slice(i[0]);
    }
}

pub struct Hang {
    blocks: u32,
}

impl Plugin for Hang {
    const INFO: Info = Info {
        id: c"mico.test.hang",
        name: c"Test hang",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test plugin",
    };
    const PARAMS: &'static [Param] = &[];
    fn new(_sr: f32, _max: u32) -> Self {
        Hang { blocks: 0 }
    }
    fn set_param(&mut self, _id: u32, _v: f64) {}
    fn process(&mut self, i: &[&[f32]], o: &mut [&mut [f32]]) {
        self.blocks += 1;
        if self.blocks >= 10 {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        o[0].copy_from_slice(i[0]);
    }
}

/// Controls of [`Big`].
static BIG_PARAMS: [Param; 2000] = {
    let mut p = [Param {
        id: 0,
        name: "Band gain with a long descriptive name",
        min: -24.0,
        max: 24.0,
        default: 0.0,
        stepped: false,
        unit: "dB",
    }; 2000];
    let mut i = 0;
    while i < p.len() {
        p[i].id = i as u32;
        i += 1;
    }
    p
};

/// A pass-through with very many controls.
pub struct Big;

impl Plugin for Big {
    const INFO: Info = Info {
        id: c"mico.test.big",
        name: c"Test big",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test plugin",
    };
    const PARAMS: &'static [Param] = &BIG_PARAMS;
    fn new(_sr: f32, _max: u32) -> Self {
        Big
    }
    fn set_param(&mut self, _id: u32, _v: f64) {}
    fn process(&mut self, i: &[&[f32]], o: &mut [&mut [f32]]) {
        o[0].copy_from_slice(i[0]);
    }
}

pub struct Latch {
    latched: bool,
    state: StateCell,
}

impl Plugin for Latch {
    const INFO: Info = Info {
        id: c"mico.test.latch",
        name: c"Test latch",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test plugin",
    };
    const PARAMS: &'static [Param] = &[];
    const HAS_STATE: bool = true;
    fn new(_sr: f32, _max: u32) -> Self {
        Latch {
            latched: false,
            state: StateCell::default(),
        }
    }
    fn set_param(&mut self, _id: u32, _v: f64) {}
    fn attach_state(&mut self, state: StateCell) {
        self.latched = state.get() == [1];
        self.state = state;
    }
    fn process(&mut self, i: &[&[f32]], o: &mut [&mut [f32]]) {
        if !self.latched && i[0].iter().any(|x| x.abs() > 0.5) {
            self.latched = true;
            // once, so the allocation does not matter here
            self.state.set(vec![1]);
        }
        for (o, i) in o[0].iter_mut().zip(i[0]) {
            *o = if self.latched { 0.0 } else { *i };
        }
    }
}

/// Polyphonic: a 0.1 sine per held note (440 Hz × 2^((key − 69) / 12)), so a test can tell
/// which notes play from the spectrum.
pub struct Synth {
    rate: f32,
    voices: Vec<(u8, f32)>,
}

impl Plugin for Synth {
    const INFO: Info = Info {
        id: c"mico.test.synth",
        name: c"Test synth",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test instrument",
    };
    const PARAMS: &'static [Param] = &[];
    const INSTRUMENT: bool = true;
    fn new(sr: f32, _max: u32) -> Self {
        Synth {
            rate: sr,
            voices: Vec::with_capacity(16),
        }
    }
    fn set_param(&mut self, _id: u32, _v: f64) {}
    fn note(&mut self, key: u8, velocity: f32) {
        self.voices.retain(|(k, _)| *k != key);
        if velocity > 0.0 && self.voices.len() < self.voices.capacity() {
            self.voices.push((key, 0.0));
        }
    }
    fn process(&mut self, _i: &[&[f32]], o: &mut [&mut [f32]]) {
        for x in o[0].iter_mut() {
            *x = 0.0;
        }
        for (key, phase) in &mut self.voices {
            let step = 440.0 * 2f32.powf((f32::from(*key) - 69.0) / 12.0) / self.rate;
            for x in o[0].iter_mut() {
                *x += 0.1 * (*phase * std::f32::consts::TAU).sin();
                *phase = (*phase + step).fract();
            }
        }
    }
}

/// Outputs the host's tempo / 1000 as a constant (0 without a tempo).
pub struct Tempo {
    bpm: f64,
}

impl Plugin for Tempo {
    const INFO: Info = Info {
        id: c"mico.test.tempo",
        name: c"Test tempo",
        vendor: c"Mico tests",
        url: c"https://example.invalid",
        version: c"0.0.0",
        description: c"test plugin",
    };
    const PARAMS: &'static [Param] = &[];
    fn new(_sr: f32, _max: u32) -> Self {
        Tempo { bpm: 0.0 }
    }
    fn set_param(&mut self, _id: u32, _v: f64) {}
    fn tempo(&mut self, bpm: f64) {
        self.bpm = bpm;
    }
    fn process(&mut self, _i: &[&[f32]], o: &mut [&mut [f32]]) {
        o[0].fill((self.bpm / 1000.0) as f32);
    }
}

export_clap!(
    Gain, StereoGain, Delay, Crash, Hang, Big, Latch, Synth, Tempo
);

// ------------------------------------------------------------------------- LADSPA

#[repr(C)]
pub struct RangeHint {
    hint: c_int,
    lower: f32,
    upper: f32,
}

#[repr(C)]
pub struct Descriptor {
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
    instantiate: unsafe extern "C" fn(*const Descriptor, c_ulong) -> *mut c_void,
    connect_port: unsafe extern "C" fn(*mut c_void, c_ulong, *mut f32),
    activate: Option<unsafe extern "C" fn(*mut c_void)>,
    run: unsafe extern "C" fn(*mut c_void, c_ulong),
    run_adding: Option<unsafe extern "C" fn(*mut c_void, c_ulong)>,
    set_run_adding_gain: Option<unsafe extern "C" fn(*mut c_void, f32)>,
    deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    cleanup: unsafe extern "C" fn(*mut c_void),
}

struct LGain {
    ports: [*mut f32; 4],
}

unsafe extern "C" fn l_inst(_d: *const Descriptor, _sr: c_ulong) -> *mut c_void {
    Box::into_raw(Box::new(LGain {
        ports: [std::ptr::null_mut(); 4],
    }))
    .cast()
}
unsafe extern "C" fn l_connect(h: *mut c_void, port: c_ulong, data: *mut f32) {
    // SAFETY: h is our LGain.
    let g = unsafe { &mut *h.cast::<LGain>() };
    if (port as usize) < 4 {
        g.ports[port as usize] = data;
    }
}
unsafe extern "C" fn l_run(h: *mut c_void, n: c_ulong) {
    // SAFETY: all ports connected by the host before run.
    unsafe {
        let g = &*h.cast::<LGain>();
        let gain = *g.ports[0];
        let input = std::slice::from_raw_parts(g.ports[1], n as usize);
        let out = std::slice::from_raw_parts_mut(g.ports[2], n as usize);
        let mut peak = 0.0f32;
        for (o, i) in out.iter_mut().zip(input) {
            *o = i * gain;
            peak = peak.max(i.abs());
        }
        *g.ports[3] = peak;
    }
}
unsafe extern "C" fn l_cleanup(h: *mut c_void) {
    // SAFETY: created by l_inst.
    drop(unsafe { Box::from_raw(h.cast::<LGain>()) });
}

#[repr(transparent)]
struct SyncDescriptor(Descriptor);
// SAFETY: static, immutable.
unsafe impl Sync for SyncDescriptor {}
#[repr(transparent)]
struct SyncNames([*const c_char; 4]);
unsafe impl Sync for SyncNames {}

static PORTS: [c_int; 4] = [0x1 | 0x4, 0x1 | 0x8, 0x2 | 0x8, 0x2 | 0x4];
static NAMES: SyncNames = SyncNames([
    c"Gain".as_ptr(),
    c"In".as_ptr(),
    c"Out".as_ptr(),
    c"Peak".as_ptr(),
]);
static HINTS: [RangeHint; 4] = [
    RangeHint {
        hint: 0x1 | 0x2 | 0x240,
        lower: 0.0,
        upper: 4.0,
    },
    RangeHint {
        hint: 0,
        lower: 0.0,
        upper: 0.0,
    },
    RangeHint {
        hint: 0,
        lower: 0.0,
        upper: 0.0,
    },
    RangeHint {
        hint: 0x1 | 0x2,
        lower: 0.0,
        upper: 1.0,
    },
];

static DESC: SyncDescriptor = SyncDescriptor(Descriptor {
    unique_id: 4242,
    label: c"mico_test_gain".as_ptr(),
    properties: 0,
    name: c"Mico test gain (LADSPA)".as_ptr(),
    maker: c"Mico tests".as_ptr(),
    copyright: c"GPL".as_ptr(),
    port_count: 4,
    port_descriptors: PORTS.as_ptr(),
    port_names: NAMES.0.as_ptr(),
    port_range_hints: HINTS.as_ptr(),
    implementation_data: std::ptr::null_mut(),
    instantiate: l_inst,
    connect_port: l_connect,
    activate: None,
    run: l_run,
    run_adding: None,
    set_run_adding_gain: None,
    deactivate: None,
    cleanup: l_cleanup,
});

/// # Safety
/// LADSPA entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ladspa_descriptor(index: c_ulong) -> *const Descriptor {
    if index == 0 {
        &DESC.0
    } else {
        std::ptr::null()
    }
}

// ------------------------------------------------------------------------- LV2

#[repr(C)]
pub struct Lv2Descriptor {
    uri: *const c_char,
    instantiate: unsafe extern "C" fn(
        *const Lv2Descriptor,
        f64,
        *const c_char,
        *const *const c_void,
    ) -> *mut c_void,
    connect_port: unsafe extern "C" fn(*mut c_void, u32, *mut c_void),
    activate: Option<unsafe extern "C" fn(*mut c_void)>,
    run: unsafe extern "C" fn(*mut c_void, u32),
    deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    cleanup: unsafe extern "C" fn(*mut c_void),
    extension_data: Option<unsafe extern "C" fn(*const c_char) -> *const c_void>,
}

struct V2Gain {
    ports: [*mut f32; 5],
}

unsafe extern "C" fn v_inst(
    _d: *const Lv2Descriptor,
    _sr: f64,
    _b: *const c_char,
    _f: *const *const c_void,
) -> *mut c_void {
    Box::into_raw(Box::new(V2Gain {
        ports: [std::ptr::null_mut(); 5],
    }))
    .cast()
}
unsafe extern "C" fn v_connect(h: *mut c_void, port: u32, data: *mut c_void) {
    // SAFETY: h is our V2Gain.
    let g = unsafe { &mut *h.cast::<V2Gain>() };
    if (port as usize) < 5 {
        g.ports[port as usize] = data.cast();
    }
}
unsafe extern "C" fn v_run(h: *mut c_void, n: u32) {
    // SAFETY: control and audio ports connected (port 4 is the atom port, unused).
    unsafe { l_run(h, n as c_ulong) }
}
unsafe extern "C" fn v_cleanup(h: *mut c_void) {
    // SAFETY: created by v_inst.
    drop(unsafe { Box::from_raw(h.cast::<V2Gain>()) });
}

#[repr(transparent)]
struct SyncLv2(Lv2Descriptor);
// SAFETY: static, immutable.
unsafe impl Sync for SyncLv2 {}

static LV2_DESC: SyncLv2 = SyncLv2(Lv2Descriptor {
    uri: c"urn:mico:test:gain".as_ptr(),
    instantiate: v_inst,
    connect_port: v_connect,
    activate: None,
    run: v_run,
    deactivate: None,
    cleanup: v_cleanup,
    extension_data: None,
});

// ---- urn:mico:test:latch: plugin state through LV2 State

#[repr(C)]
struct Lv2Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
}

type StoreFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void, usize, u32, u32) -> u32;
type RetrieveFn =
    unsafe extern "C" fn(*mut c_void, u32, *mut usize, *mut u32, *mut u32) -> *const c_void;

#[repr(C)]
struct StateInterface {
    save: unsafe extern "C" fn(*mut c_void, StoreFn, *mut c_void, u32, *const *const c_void) -> u32,
    restore: unsafe extern "C" fn(
        *mut c_void,
        RetrieveFn,
        *mut c_void,
        u32,
        *const *const c_void,
    ) -> u32,
}

struct V2Latch {
    input: *mut f32,
    output: *mut f32,
    latched: bool,
    key: u32,
    int_type: u32,
}

unsafe extern "C" fn latch_inst(
    _d: *const Lv2Descriptor,
    _sr: f64,
    _b: *const c_char,
    features: *const *const c_void,
) -> *mut c_void {
    // SAFETY: a null-terminated list of LV2 features from the host.
    let map = unsafe {
        let mut i = 0;
        let mut found = None;
        while !features.is_null() && !(*features.add(i)).is_null() {
            let f = &*(*features.add(i)).cast::<Lv2Feature>();
            if std::ffi::CStr::from_ptr(f.uri) == c"http://lv2plug.in/ns/ext/urid#map" {
                found = Some(&*f.data.cast::<UridMap>());
            }
            i += 1;
        }
        found
    };
    let Some(map) = map else {
        return std::ptr::null_mut();
    };
    // SAFETY: the host's map, valid during instantiation.
    let (key, int_type) = unsafe {
        (
            (map.map)(map.handle, c"urn:mico:test:latched".as_ptr()),
            (map.map)(map.handle, c"http://lv2plug.in/ns/ext/atom#Int".as_ptr()),
        )
    };
    Box::into_raw(Box::new(V2Latch {
        input: std::ptr::null_mut(),
        output: std::ptr::null_mut(),
        latched: false,
        key,
        int_type,
    }))
    .cast()
}
unsafe extern "C" fn latch_connect(h: *mut c_void, port: u32, data: *mut c_void) {
    // SAFETY: h is our V2Latch.
    let l = unsafe { &mut *h.cast::<V2Latch>() };
    match port {
        0 => l.input = data.cast(),
        1 => l.output = data.cast(),
        _ => {}
    }
}
unsafe extern "C" fn latch_run(h: *mut c_void, n: u32) {
    // SAFETY: h is our V2Latch with both audio ports connected to `n` samples.
    unsafe {
        let l = &mut *h.cast::<V2Latch>();
        let input = std::slice::from_raw_parts(l.input, n as usize);
        let output = std::slice::from_raw_parts_mut(l.output, n as usize);
        if input.iter().any(|x| x.abs() > 0.5) {
            l.latched = true;
        }
        for (o, i) in output.iter_mut().zip(input) {
            *o = if l.latched { 0.0 } else { *i };
        }
    }
}
unsafe extern "C" fn latch_cleanup(h: *mut c_void) {
    // SAFETY: created by latch_inst.
    drop(unsafe { Box::from_raw(h.cast::<V2Latch>()) });
}
unsafe extern "C" fn latch_save(
    h: *mut c_void,
    store: StoreFn,
    handle: *mut c_void,
    _flags: u32,
    _features: *const *const c_void,
) -> u32 {
    // SAFETY: h is our V2Latch; `store` copies the value.
    unsafe {
        let l = &*h.cast::<V2Latch>();
        let v = i32::from(l.latched);
        // LV2_STATE_IS_POD | LV2_STATE_IS_PORTABLE
        store(
            handle,
            l.key,
            (&v as *const i32).cast(),
            4,
            l.int_type,
            1 | 2,
        )
    }
}
unsafe extern "C" fn latch_restore(
    h: *mut c_void,
    retrieve: RetrieveFn,
    handle: *mut c_void,
    _flags: u32,
    _features: *const *const c_void,
) -> u32 {
    // SAFETY: h is our V2Latch; a returned value is valid during the call.
    unsafe {
        let l = &mut *h.cast::<V2Latch>();
        let (mut size, mut ty, mut flags) = (0usize, 0u32, 0u32);
        let v = retrieve(handle, l.key, &mut size, &mut ty, &mut flags);
        if !v.is_null() && size == 4 && ty == l.int_type {
            l.latched = *v.cast::<i32>() != 0;
        }
    }
    0
}
static LATCH_STATE: SyncState = SyncState(StateInterface {
    save: latch_save,
    restore: latch_restore,
});
#[repr(transparent)]
struct SyncState(StateInterface);
// SAFETY: static, immutable.
unsafe impl Sync for SyncState {}

unsafe extern "C" fn latch_extension(uri: *const c_char) -> *const c_void {
    // SAFETY: a C string from the host.
    if unsafe { std::ffi::CStr::from_ptr(uri) } == c"http://lv2plug.in/ns/ext/state#interface" {
        (&LATCH_STATE.0 as *const StateInterface).cast()
    } else {
        std::ptr::null()
    }
}

static LV2_LATCH: SyncLv2 = SyncLv2(Lv2Descriptor {
    uri: c"urn:mico:test:latch".as_ptr(),
    instantiate: latch_inst,
    connect_port: latch_connect,
    activate: None,
    run: latch_run,
    deactivate: None,
    cleanup: latch_cleanup,
    extension_data: Some(latch_extension),
});

// ---- urn:mico:test:synth: an LV2 instrument (MIDI on an atom port)

struct V2Synth {
    midi_in: *const u8,
    out: *mut f32,
    midi: u32,
    voices: Vec<(u8, f32)>,
}

/// The host's URID map among `features`.
unsafe fn find_map<'a>(features: *const *const c_void) -> Option<&'a UridMap> {
    // SAFETY: a null-terminated list of LV2 features from the host.
    unsafe {
        let mut i = 0;
        while !features.is_null() && !(*features.add(i)).is_null() {
            let f = &*(*features.add(i)).cast::<Lv2Feature>();
            if std::ffi::CStr::from_ptr(f.uri) == c"http://lv2plug.in/ns/ext/urid#map" {
                return Some(&*f.data.cast::<UridMap>());
            }
            i += 1;
        }
        None
    }
}

unsafe extern "C" fn synth_inst(
    _d: *const Lv2Descriptor,
    _sr: f64,
    _b: *const c_char,
    features: *const *const c_void,
) -> *mut c_void {
    // SAFETY: the host's features, valid during instantiation.
    let Some(map) = (unsafe { find_map(features) }) else {
        return std::ptr::null_mut();
    };
    let midi = unsafe {
        (map.map)(
            map.handle,
            c"http://lv2plug.in/ns/ext/midi#MidiEvent".as_ptr(),
        )
    };
    Box::into_raw(Box::new(V2Synth {
        midi_in: std::ptr::null(),
        out: std::ptr::null_mut(),
        midi,
        voices: Vec::with_capacity(16),
    }))
    .cast()
}
unsafe extern "C" fn synth_connect(h: *mut c_void, port: u32, data: *mut c_void) {
    // SAFETY: h is our V2Synth.
    let v = unsafe { &mut *h.cast::<V2Synth>() };
    match port {
        0 => v.midi_in = data.cast(),
        1 => v.out = data.cast(),
        _ => {}
    }
}
unsafe extern "C" fn synth_run(h: *mut c_void, n: u32) {
    // SAFETY: h is our V2Synth; the atom port holds a sequence, the output `n` samples.
    unsafe {
        let v = &mut *h.cast::<V2Synth>();
        if !v.midi_in.is_null() {
            let size = (v.midi_in as *const u32).read() as usize;
            // events from offset 16 (atom header + sequence body) to 8 + size
            let mut off = 16;
            while off + 16 <= 8 + size {
                let ev = v.midi_in.add(off);
                let len = (ev.add(8) as *const u32).read() as usize;
                let ty = (ev.add(12) as *const u32).read();
                if ty == v.midi && len >= 3 {
                    let d = std::slice::from_raw_parts(ev.add(16), 3);
                    let key = d[1] & 0x7f;
                    v.voices.retain(|(k, _)| *k != key);
                    if d[0] & 0xf0 == 0x90 && d[2] > 0 && v.voices.len() < v.voices.capacity() {
                        v.voices.push((key, 0.0));
                    }
                }
                off += (16 + len).next_multiple_of(8);
            }
        }
        let out = std::slice::from_raw_parts_mut(v.out, n as usize);
        out.fill(0.0);
        for (key, phase) in &mut v.voices {
            let step = 440.0 * 2f32.powf((f32::from(*key) - 69.0) / 12.0) / 48_000.0;
            for x in out.iter_mut() {
                *x += 0.1 * (*phase * std::f32::consts::TAU).sin();
                *phase = (*phase + step).fract();
            }
        }
    }
}
unsafe extern "C" fn synth_cleanup(h: *mut c_void) {
    // SAFETY: created by synth_inst.
    drop(unsafe { Box::from_raw(h.cast::<V2Synth>()) });
}

static LV2_SYNTH: SyncLv2 = SyncLv2(Lv2Descriptor {
    uri: c"urn:mico:test:synth".as_ptr(),
    instantiate: synth_inst,
    connect_port: synth_connect,
    activate: None,
    run: synth_run,
    deactivate: None,
    cleanup: synth_cleanup,
    extension_data: None,
});

// ---- urn:mico:test:tempo: reads time:Position, outputs its tempo / 1000

struct V2Tempo {
    time_in: *const u8,
    input: *const f32,
    out: *mut f32,
    object: u32,
    bpm_key: u32,
    bpm: f32,
}

unsafe extern "C" fn tempo_inst(
    _d: *const Lv2Descriptor,
    _sr: f64,
    _b: *const c_char,
    features: *const *const c_void,
) -> *mut c_void {
    // SAFETY: the host's features, valid during instantiation.
    let Some(map) = (unsafe { find_map(features) }) else {
        return std::ptr::null_mut();
    };
    // SAFETY: the host's map.
    let (object, bpm_key) = unsafe {
        (
            (map.map)(map.handle, c"http://lv2plug.in/ns/ext/atom#Object".as_ptr()),
            (map.map)(
                map.handle,
                c"http://lv2plug.in/ns/ext/time#beatsPerMinute".as_ptr(),
            ),
        )
    };
    Box::into_raw(Box::new(V2Tempo {
        time_in: std::ptr::null(),
        input: std::ptr::null(),
        out: std::ptr::null_mut(),
        object,
        bpm_key,
        bpm: 0.0,
    }))
    .cast()
}
unsafe extern "C" fn tempo_connect(h: *mut c_void, port: u32, data: *mut c_void) {
    // SAFETY: h is our V2Tempo.
    let v = unsafe { &mut *h.cast::<V2Tempo>() };
    match port {
        0 => v.time_in = data.cast(),
        1 => v.input = data.cast(),
        2 => v.out = data.cast(),
        _ => {}
    }
}
unsafe extern "C" fn tempo_run(h: *mut c_void, n: u32) {
    // SAFETY: h is our V2Tempo; the atom port holds a sequence, the output `n` samples.
    unsafe {
        let v = &mut *h.cast::<V2Tempo>();
        if !v.time_in.is_null() {
            let size = (v.time_in as *const u32).read() as usize;
            let mut off = 16;
            while off + 16 <= 8 + size {
                let ev = v.time_in.add(off);
                let len = (ev.add(8) as *const u32).read() as usize;
                let ty = (ev.add(12) as *const u32).read();
                if ty == v.object {
                    // object body: id, otype, then properties of key, context, atom
                    let mut p = 24;
                    while p + 16 <= 16 + len {
                        let key = (ev.add(p) as *const u32).read();
                        let vlen = (ev.add(p + 8) as *const u32).read() as usize;
                        if key == v.bpm_key {
                            v.bpm = (ev.add(p + 16) as *const f32).read();
                        }
                        p += (16 + vlen).next_multiple_of(8);
                    }
                }
                off += (16 + len).next_multiple_of(8);
            }
        }
        std::slice::from_raw_parts_mut(v.out, n as usize).fill(v.bpm / 1000.0);
    }
}
unsafe extern "C" fn tempo_cleanup(h: *mut c_void) {
    // SAFETY: created by tempo_inst.
    drop(unsafe { Box::from_raw(h.cast::<V2Tempo>()) });
}

static LV2_TEMPO: SyncLv2 = SyncLv2(Lv2Descriptor {
    uri: c"urn:mico:test:tempo".as_ptr(),
    instantiate: tempo_inst,
    connect_port: tempo_connect,
    activate: None,
    run: tempo_run,
    deactivate: None,
    cleanup: tempo_cleanup,
    extension_data: None,
});

// ---- urn:mico:test:worker: needs LV2 Worker; loud input asks the worker to mute it

#[repr(C)]
struct WorkerSchedule {
    handle: *mut c_void,
    schedule_work: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
}
type WorkerRespond = unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32;
#[repr(C)]
struct WorkerInterface {
    work: unsafe extern "C" fn(*mut c_void, WorkerRespond, *mut c_void, u32, *const c_void) -> u32,
    work_response: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
    end_run: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
}

struct V2Worker {
    input: *const f32,
    out: *mut f32,
    schedule: *const WorkerSchedule,
    asked: bool,
    muted: bool,
}

unsafe extern "C" fn worker_inst(
    _d: *const Lv2Descriptor,
    _sr: f64,
    _b: *const c_char,
    features: *const *const c_void,
) -> *mut c_void {
    // SAFETY: a null-terminated list of LV2 features from the host.
    let schedule = unsafe {
        let mut i = 0;
        let mut found = std::ptr::null();
        while !features.is_null() && !(*features.add(i)).is_null() {
            let f = &*(*features.add(i)).cast::<Lv2Feature>();
            if std::ffi::CStr::from_ptr(f.uri) == c"http://lv2plug.in/ns/ext/worker#schedule" {
                found = f.data.cast::<WorkerSchedule>().cast_const();
            }
            i += 1;
        }
        found
    };
    if schedule.is_null() {
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(V2Worker {
        input: std::ptr::null(),
        out: std::ptr::null_mut(),
        schedule,
        asked: false,
        muted: false,
    }))
    .cast()
}
unsafe extern "C" fn worker_connect(h: *mut c_void, port: u32, data: *mut c_void) {
    // SAFETY: h is our V2Worker.
    let v = unsafe { &mut *h.cast::<V2Worker>() };
    match port {
        0 => v.input = data.cast(),
        1 => v.out = data.cast(),
        _ => {}
    }
}
unsafe extern "C" fn worker_run(h: *mut c_void, n: u32) {
    // SAFETY: h is our V2Worker with both ports connected to `n` samples.
    unsafe {
        let v = &mut *h.cast::<V2Worker>();
        let input = std::slice::from_raw_parts(v.input, n as usize);
        if !v.asked && input.iter().any(|x| x.abs() > 0.5) {
            let s = &*v.schedule;
            let msg = 7u8;
            v.asked = (s.schedule_work)(s.handle, 1, (&msg as *const u8).cast()) == 0;
        }
        let out = std::slice::from_raw_parts_mut(v.out, n as usize);
        for (o, i) in out.iter_mut().zip(input) {
            *o = if v.muted { 0.0 } else { *i };
        }
    }
}
unsafe extern "C" fn worker_work(
    _h: *mut c_void,
    respond: WorkerRespond,
    handle: *mut c_void,
    size: u32,
    data: *const c_void,
) -> u32 {
    // SAFETY: the request the plugin scheduled; echo it back as the reply.
    unsafe {
        if size == 1 && *data.cast::<u8>() == 7 {
            respond(handle, size, data)
        } else {
            1
        }
    }
}
unsafe extern "C" fn worker_response(h: *mut c_void, size: u32, body: *const c_void) -> u32 {
    // SAFETY: h is our V2Worker; the reply is valid during the call.
    unsafe {
        if size == 1 && *body.cast::<u8>() == 7 {
            (*h.cast::<V2Worker>()).muted = true;
        }
    }
    0
}
unsafe extern "C" fn worker_cleanup(h: *mut c_void) {
    // SAFETY: created by worker_inst.
    drop(unsafe { Box::from_raw(h.cast::<V2Worker>()) });
}
static WORKER_IFACE: SyncWorker = SyncWorker(WorkerInterface {
    work: worker_work,
    work_response: worker_response,
    end_run: None,
});
#[repr(transparent)]
struct SyncWorker(WorkerInterface);
// SAFETY: static, immutable.
unsafe impl Sync for SyncWorker {}

unsafe extern "C" fn worker_extension(uri: *const c_char) -> *const c_void {
    // SAFETY: a C string from the host.
    if unsafe { std::ffi::CStr::from_ptr(uri) } == c"http://lv2plug.in/ns/ext/worker#interface" {
        (&WORKER_IFACE.0 as *const WorkerInterface).cast()
    } else {
        std::ptr::null()
    }
}

static LV2_WORKER: SyncLv2 = SyncLv2(Lv2Descriptor {
    uri: c"urn:mico:test:worker".as_ptr(),
    instantiate: worker_inst,
    connect_port: worker_connect,
    activate: None,
    run: worker_run,
    deactivate: None,
    cleanup: worker_cleanup,
    extension_data: Some(worker_extension),
});

/// # Safety
/// LV2 entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lv2_descriptor(index: u32) -> *const Lv2Descriptor {
    match index {
        0 => &LV2_DESC.0,
        1 => &LV2_LATCH.0,
        2 => &LV2_SYNTH.0,
        3 => &LV2_TEMPO.0,
        4 => &LV2_WORKER.0,
        _ => std::ptr::null(),
    }
}
