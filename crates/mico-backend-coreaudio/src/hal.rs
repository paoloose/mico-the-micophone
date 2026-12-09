//! The Core Audio (HAL) calls the backend makes: reading devices, building the private
//! aggregate device, and its I/O callback.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::ptr::NonNull;

use mico_backend::rt::{CaptureSide, MonitorSide, TickSide};
use mico_core::MAX_BLOCK;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareCreateAggregateDevice, AudioHardwareDestroyAggregateDevice,
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector,
    AudioObjectSetPropertyData, kAudioAggregateDeviceIsPrivateKey,
    kAudioAggregateDeviceMainSubDeviceKey, kAudioAggregateDeviceNameKey,
    kAudioAggregateDeviceSubDeviceListKey, kAudioAggregateDeviceUIDKey,
    kAudioDevicePropertyBufferFrameSize, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyStreamConfiguration,
    kAudioDevicePropertyTransportType, kAudioDeviceTransportTypeAggregate,
    kAudioDeviceTransportTypeBluetooth, kAudioDeviceTransportTypeBluetoothLE,
    kAudioDeviceTransportTypeBuiltIn, kAudioDeviceTransportTypeUSB,
    kAudioDeviceTransportTypeVirtual, kAudioHardwarePropertyDefaultInputDevice,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioHardwarePropertyProcessObjectList, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyName, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject, kAudioProcessPropertyDevices,
    kAudioProcessPropertyIsRunningInput, kAudioProcessPropertyPID,
    kAudioSubDeviceDriftCompensationKey, kAudioSubDeviceUIDKey,
};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, AudioTimeStamp};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};

use crate::plan::{
    AGGREGATE_UID_PREFIX, Aggregate, CONSUMERS_PROPERTY, Device, MICO_DEVICE_UID, OWNER_PROPERTY,
    Snapshot, Span, Transport,
};

/// A Core Audio error status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status(pub i32);

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // most statuses are four printable characters
        let b = self.0.to_be_bytes();
        if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
            write!(f, "'{}'", String::from_utf8_lossy(&b))
        } else {
            write!(f, "{}", self.0)
        }
    }
}

pub(crate) fn check(status: i32) -> Result<(), Status> {
    if status == 0 {
        Ok(())
    } else {
        Err(Status(status))
    }
}

fn address(
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

pub(crate) const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;
pub(crate) const GLOBAL: AudioObjectPropertyScope = kAudioObjectPropertyScopeGlobal;

/// Reads a plain-data property.
pub(crate) fn get<T: Copy + Default>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Result<T, Status> {
    let addr = address(selector, scope);
    let mut value = T::default();
    let mut size = std::mem::size_of::<T>() as u32;
    // SAFETY: `value` has room for `size` bytes; Core Audio writes at most that.
    check(unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    })?;
    Ok(value)
}

pub(crate) fn set<T: Copy>(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
    value: T,
) -> Result<(), Status> {
    let addr = address(selector, scope);
    let mut value = value;
    // SAFETY: passing `size_of::<T>()` bytes of a valid value.
    check(unsafe {
        AudioObjectSetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            std::mem::size_of::<T>() as u32,
            NonNull::from(&mut value).cast(),
        )
    })
}

/// Reads a variable-size property into 8-byte aligned storage.
fn get_bytes(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Result<Vec<u64>, Status> {
    let addr = address(selector, scope);
    let mut size = 0u32;
    // SAFETY: asks for the size only.
    check(unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
        )
    })?;
    let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
    // SAFETY: `buf` holds at least `size` bytes.
    check(unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            std::ptr::null(),
            NonNull::from(&mut size),
            NonNull::new(buf.as_mut_ptr().cast()).expect("vec pointer"),
        )
    })?;
    buf.truncate((size as usize).div_ceil(8));
    Ok(buf)
}

/// Reads a CFString property.
fn get_string(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Option<String> {
    let raw: *const CFString = get::<usize>(object, selector, scope).ok()? as *const CFString;
    // SAFETY: string properties return a +1 reference the caller releases.
    let s = unsafe { CFRetained::from_raw(NonNull::new(raw.cast_mut())?) };
    Some(s.to_string())
}

/// Channels per stream in one direction, from the stream configuration (an AudioBufferList).
fn stream_channels(device: AudioObjectID, scope: AudioObjectPropertyScope) -> Vec<u32> {
    let Ok(buf) = get_bytes(device, kAudioDevicePropertyStreamConfiguration, scope) else {
        return Vec::new();
    };
    let bytes = buf.len() * 8;
    if bytes < std::mem::size_of::<u32>() {
        return Vec::new();
    }
    let list = buf.as_ptr().cast::<AudioBufferList>();
    // SAFETY: Core Audio filled an AudioBufferList; the count is bounded by the bytes read.
    unsafe {
        let n = (*list).mNumberBuffers as usize;
        let first = std::ptr::addr_of!((*list).mBuffers).cast::<AudioBuffer>();
        let fits = (bytes - (first as usize - list as usize)) / std::mem::size_of::<AudioBuffer>();
        (0..n.min(fits))
            .map(|i| (*first.add(i)).mNumberChannels)
            .collect()
    }
}

fn transport(device: AudioObjectID) -> Transport {
    let Ok(t) = get::<u32>(device, kAudioDevicePropertyTransportType, GLOBAL) else {
        return Transport::Other;
    };
    [
        (kAudioDeviceTransportTypeBuiltIn, Transport::BuiltIn),
        (kAudioDeviceTransportTypeUSB, Transport::Usb),
        (kAudioDeviceTransportTypeBluetooth, Transport::Bluetooth),
        (kAudioDeviceTransportTypeBluetoothLE, Transport::Bluetooth),
        (kAudioDeviceTransportTypeVirtual, Transport::Virtual),
        (kAudioDeviceTransportTypeAggregate, Transport::Aggregate),
    ]
    .into_iter()
    .find(|(code, _)| *code == t)
    .map_or(Transport::Other, |(_, kind)| kind)
}

/// Reads a property holding an array of AudioObjectIDs.
pub(crate) fn get_ids(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Result<Vec<AudioObjectID>, Status> {
    let buf = get_bytes(object, selector, scope)?;
    let n = buf.len() * 8 / std::mem::size_of::<AudioObjectID>();
    // SAFETY: the property is an array of AudioObjectIDs (u32) inside `buf`.
    Ok(unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<AudioObjectID>(), n) }.to_vec())
}

fn device_ids() -> Vec<AudioObjectID> {
    get_ids(SYSTEM, kAudioHardwarePropertyDevices, GLOBAL).unwrap_or_default()
}

/// Other processes recording from `device`, from Core Audio's process objects (macOS 14 and
/// later); `None` where those do not exist. The driver cannot count them itself: it hears of
/// a client's I/O only when that client starts the device, and the daemon usually has.
fn recording_processes(device: AudioObjectID) -> Option<u32> {
    let processes = get_ids(SYSTEM, kAudioHardwarePropertyProcessObjectList, GLOBAL).ok()?;
    let me = std::process::id() as i32;
    let n = processes
        .into_iter()
        .filter(|&p| get::<i32>(p, kAudioProcessPropertyPID, GLOBAL).is_ok_and(|pid| pid != me))
        .filter(|&p| {
            get::<u32>(p, kAudioProcessPropertyIsRunningInput, GLOBAL).is_ok_and(|r| r != 0)
        })
        .filter(|&p| {
            get_ids(
                p,
                kAudioProcessPropertyDevices,
                kAudioObjectPropertyScopeInput,
            )
            .is_ok_and(|ds| ds.contains(&device))
        })
        .count();
    Some(n as u32)
}

fn uid(device: AudioObjectID) -> Option<String> {
    get_string(device, kAudioDevicePropertyDeviceUID, GLOBAL)
}

/// The system's devices as the plan sees them, with their object ids.
pub fn snapshot() -> (Snapshot, Vec<(String, AudioObjectID)>) {
    let mut devices = Vec::new();
    let mut ids = Vec::new();
    let mut mico = None;
    for id in device_ids() {
        let Some(uid) = uid(id) else { continue };
        if uid == MICO_DEVICE_UID {
            mico = Some(id);
        }
        devices.push(Device {
            name: get_string(id, kAudioObjectPropertyName, GLOBAL).unwrap_or_else(|| uid.clone()),
            transport: transport(id),
            input_streams: stream_channels(id, kAudioObjectPropertyScopeInput),
            output_streams: stream_channels(id, kAudioObjectPropertyScopeOutput),
            uid: uid.clone(),
        });
        ids.push((uid, id));
    }
    let default = |sel| get::<AudioObjectID>(SYSTEM, sel, GLOBAL).ok().and_then(uid);
    // unreadable: assume someone records, so the mic is not held shut
    let consumers = mico.map_or(0, |id| {
        recording_processes(id)
            .unwrap_or_else(|| get_number(id, CONSUMERS_PROPERTY).unwrap_or(1).max(0) as u32)
    });
    let snap = Snapshot {
        devices,
        default_input: default(kAudioHardwarePropertyDefaultInputDevice),
        default_output: default(kAudioHardwarePropertyDefaultOutputDevice),
        consumers,
    };
    (snap, ids)
}

/// Reads a custom property holding a CFNumber.
fn get_number(object: AudioObjectID, selector: AudioObjectPropertySelector) -> Option<i32> {
    let raw = get::<usize>(object, selector, GLOBAL).ok()? as *mut CFNumber;
    // SAFETY: custom property-list properties return a +1 reference the caller releases.
    let n = unsafe { CFRetained::from_raw(NonNull::new(raw)?) };
    n.as_i32()
}

/// Tells the driver which process is the daemon, so its own I/O is not counted as an app
/// recording Mico Mic.
pub fn claim_driver() {
    let Some(id) = device_ids()
        .into_iter()
        .find(|&id| uid(id).as_deref() == Some(MICO_DEVICE_UID))
    else {
        return;
    };
    let pid = CFNumber::new_i32(std::process::id() as i32);
    let ptr: *const CFNumber = &*pid;
    if let Err(e) = set(id, OWNER_PROPERTY, GLOBAL, ptr) {
        tracing::warn!(error = %e, "the Mico Mic driver does not take the daemon's pid");
    }
}

pub(crate) fn cf_key(key: &CStr) -> CFRetained<CFString> {
    CFString::from_str(key.to_str().expect("ASCII key"))
}

/// A private aggregate device: removed again on drop.
pub struct AggregateDevice {
    pub id: AudioObjectID,
}

impl AggregateDevice {
    /// Creates the aggregate `plan` describes, at 48 kHz with `block` frames per cycle.
    /// The error names the step that failed.
    pub fn create(plan: &Aggregate, block: u32) -> Result<AggregateDevice, String> {
        let subs: Vec<CFRetained<CFDictionary<CFString, CFType>>> = plan
            .devices
            .iter()
            .map(|d| {
                let uid = CFString::from_str(&d.uid);
                let drift = CFNumber::new_i32(i32::from(d.drift_correction));
                CFDictionary::from_slices(
                    &[
                        &*cf_key(kAudioSubDeviceUIDKey),
                        &*cf_key(kAudioSubDeviceDriftCompensationKey),
                    ],
                    &[uid.as_ref(), drift.as_ref()],
                )
            })
            .collect();
        let sub_list = CFArray::from_retained_objects(&subs);
        let uid = CFString::from_str(&format!("{AGGREGATE_UID_PREFIX}{}", std::process::id()));
        let name = CFString::from_str("Mico (private)");
        let clock = CFString::from_str(MICO_DEVICE_UID);
        let keys = [
            cf_key(kAudioAggregateDeviceUIDKey),
            cf_key(kAudioAggregateDeviceNameKey),
            cf_key(kAudioAggregateDeviceIsPrivateKey),
            cf_key(kAudioAggregateDeviceMainSubDeviceKey),
            cf_key(kAudioAggregateDeviceSubDeviceListKey),
        ];
        let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
        let values: [&CFType; 5] = [
            uid.as_ref(),
            name.as_ref(),
            CFBoolean::new(true).as_ref(),
            clock.as_ref(),
            sub_list.as_ref(),
        ];
        let desc = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
        let mut id: AudioObjectID = 0;
        // SAFETY: a valid description dictionary and out pointer.
        check(unsafe {
            AudioHardwareCreateAggregateDevice(desc.as_opaque(), NonNull::from(&mut id))
        })
        .map_err(|e| format!("Core Audio refused it ({e})"))?;
        let device = AggregateDevice { id };
        // the clock (Mico Mic) runs at the engine rate, and the aggregate follows its clock;
        // asking for the rate it already has is refused ('nope'), so only change a wrong one
        let rate = f64::from(mico_core::ENGINE_RATE);
        let current = get::<f64>(id, kAudioDevicePropertyNominalSampleRate, GLOBAL).unwrap_or(0.0);
        if (current - rate).abs() > 0.5 {
            set(id, kAudioDevicePropertyNominalSampleRate, GLOBAL, rate)
                .map_err(|e| format!("cannot set its sample rate from {current} Hz ({e})"))?;
        }
        // a refused block size keeps the device's own
        if let Err(e) = set(id, kAudioDevicePropertyBufferFrameSize, GLOBAL, block) {
            tracing::warn!(error = %e, block, "the aggregate keeps its own block size");
        }
        Ok(device)
    }
}

impl Drop for AggregateDevice {
    fn drop(&mut self) {
        // SAFETY: destroying the aggregate this value created.
        if let Err(e) = check(unsafe { AudioHardwareDestroyAggregateDevice(self.id) }) {
            tracing::warn!(error = %e, "cannot remove the private aggregate device");
        }
    }
}

/// Everything the I/O callback touches. Lives in a box whose pointer the callback gets.
pub struct IoState {
    pub tick: TickSide,
    pub capture: Option<CaptureSide>,
    pub monitor: Option<MonitorSide>,
    /// Where Mico Mic's apps read the call's audio from.
    shared: Option<mico_mic_driver::shared::Writer>,
    pub mic: Option<Span>,
    pub mico: Span,
    pub monitor_span: Option<Span>,
    mic_buf: Vec<f32>,
    left: Vec<f32>,
    right: Vec<f32>,
    stereo: Vec<f32>,
}

impl IoState {
    pub fn new(
        tick: TickSide,
        capture: Option<CaptureSide>,
        monitor: Option<MonitorSide>,
        shared: Option<mico_mic_driver::shared::Writer>,
        plan: &Aggregate,
    ) -> IoState {
        let mic_width = plan.mic.as_ref().map_or(1, Span::width).max(1) as usize;
        IoState {
            tick,
            capture,
            monitor,
            shared,
            mic: plan.mic.clone(),
            mico: plan.mico.clone(),
            monitor_span: plan.monitor.clone(),
            mic_buf: vec![0.0; MAX_BLOCK * mic_width],
            left: vec![0.0; MAX_BLOCK],
            right: vec![0.0; MAX_BLOCK],
            stereo: vec![0.0; MAX_BLOCK * 2],
        }
    }

    /// One cycle. Real-time safe: no allocation, no locks.
    fn process(&mut self, input: &AudioBufferList, output: &mut AudioBufferList) {
        // SAFETY: Core Audio passes `mNumberBuffers` buffers inline after the header.
        let ins = unsafe { buffers(input) };
        // SAFETY: as above, for the output list we may write.
        let outs = unsafe { buffers_mut(output) };
        for b in outs.iter_mut() {
            // SAFETY: each output buffer holds `mDataByteSize` bytes.
            unsafe { samples_mut(b) }.fill(0.0);
        }
        let Some(frames) = frames_of(outs, &self.mico).map(|f| f.min(MAX_BLOCK)) else {
            return;
        };

        if let (Some(span), Some(capture)) = (&self.mic, self.capture.as_mut()) {
            let width = span.width() as usize;
            let buf = &mut self.mic_buf[..frames * width];
            for c in 0..width {
                let Some((bi, ch)) = span.locate(c as u32) else {
                    break;
                };
                let Some(b) = ins.get(bi) else { break };
                // SAFETY: an input buffer holds `mDataByteSize` bytes.
                let data = unsafe { samples(b) };
                let stride = b.mNumberChannels.max(1) as usize;
                for f in 0..frames {
                    buf[f * width + c] = data.get(f * stride + ch as usize).copied().unwrap_or(0.0);
                }
            }
            capture.push_interleaved(buf, width);
        }

        let (l, r) = (&mut self.left[..frames], &mut self.right[..frames]);
        self.tick.process_planar(l, r);
        match self.shared.as_mut() {
            // Mico Mic's output stays silent: voice processing treats everything the Mac
            // plays as echo, and would cancel the call's audio against this copy of it
            Some(w) => w.write(l, r, mico_mic_driver::shared::now_ns()),
            None => write_stereo(outs, &self.mico, l, r),
        }

        if let (Some(span), Some(monitor)) = (&self.monitor_span, self.monitor.as_mut()) {
            let st = &mut self.stereo[..frames * 2];
            monitor.pull_interleaved(st);
            for f in 0..frames {
                self.left[f] = st[f * 2];
                self.right[f] = st[f * 2 + 1];
            }
            write_stereo(outs, span, &self.left[..frames], &self.right[..frames]);
        }
    }
}

/// # Safety
/// `list` must be a valid AudioBufferList with `mNumberBuffers` inline buffers.
pub(crate) unsafe fn buffers(list: &AudioBufferList) -> &[AudioBuffer] {
    // SAFETY: per the contract.
    unsafe {
        std::slice::from_raw_parts(
            std::ptr::addr_of!(list.mBuffers).cast::<AudioBuffer>(),
            list.mNumberBuffers as usize,
        )
    }
}

/// # Safety
/// As [`buffers`].
unsafe fn buffers_mut(list: &mut AudioBufferList) -> &mut [AudioBuffer] {
    // SAFETY: per the contract.
    unsafe {
        std::slice::from_raw_parts_mut(
            std::ptr::addr_of_mut!(list.mBuffers).cast::<AudioBuffer>(),
            list.mNumberBuffers as usize,
        )
    }
}

/// # Safety
/// `b.mData` must hold `b.mDataByteSize` bytes of f32 samples (or be null).
pub(crate) unsafe fn samples(b: &AudioBuffer) -> &[f32] {
    if b.mData.is_null() {
        return &[];
    }
    // SAFETY: per the contract.
    unsafe { std::slice::from_raw_parts(b.mData.cast::<f32>(), b.mDataByteSize as usize / 4) }
}

/// # Safety
/// As [`samples`], writable.
unsafe fn samples_mut(b: &mut AudioBuffer) -> &mut [f32] {
    if b.mData.is_null() {
        return &mut [];
    }
    // SAFETY: per the contract.
    unsafe { std::slice::from_raw_parts_mut(b.mData.cast::<f32>(), b.mDataByteSize as usize / 4) }
}

/// Frames in this cycle, from the first buffer of `span`.
fn frames_of(outs: &[AudioBuffer], span: &Span) -> Option<usize> {
    let b = outs.get(span.first_buffer)?;
    Some(b.mDataByteSize as usize / 4 / b.mNumberChannels.max(1) as usize)
}

/// Writes left and right to the first two channels of `span` (left to both of a mono one).
fn write_stereo(outs: &mut [AudioBuffer], span: &Span, l: &[f32], r: &[f32]) {
    let targets = if span.width() >= 2 {
        [(span.locate(0), l), (span.locate(1), r)]
    } else {
        [(span.locate(0), l), (None, r)]
    };
    for (at, src) in targets {
        let Some((bi, ch)) = at else { continue };
        let Some(b) = outs.get_mut(bi) else { continue };
        let stride = b.mNumberChannels.max(1) as usize;
        // SAFETY: an output buffer holds `mDataByteSize` bytes.
        let data = unsafe { samples_mut(b) };
        for (f, v) in src.iter().enumerate() {
            if let Some(d) = data.get_mut(f * stride + ch as usize) {
                *d = *v;
            }
        }
    }
}

unsafe extern "C-unwind" fn io_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    state: *mut c_void,
) -> i32 {
    // SAFETY: `state` is the IoState box `Running` owns until after the proc is destroyed;
    // the buffer lists are valid for this call.
    unsafe {
        let state = &mut *state.cast::<IoState>();
        #[cfg(feature = "rt-check")]
        assert_no_alloc::assert_no_alloc(|| state.process(input.as_ref(), &mut *output.as_ptr()));
        #[cfg(not(feature = "rt-check"))]
        state.process(input.as_ref(), &mut *output.as_ptr());
    }
    0
}

/// The aggregate running the callback. Dropping it stops the callback first.
pub struct Running {
    device: AggregateDevice,
    proc_id: AudioDeviceIOProcID,
    state: Option<Box<IoState>>,
}

impl Running {
    /// Starts the callback; on failure the state comes back with the error.
    #[allow(clippy::result_large_err)] // the state is handed back, not copied around
    pub fn start(device: AggregateDevice, state: IoState) -> Result<Running, (Status, IoState)> {
        let mut state = Box::new(state);
        let mut proc_id: AudioDeviceIOProcID = None;
        let ptr: *mut IoState = &mut *state;
        // SAFETY: the box outlives the proc (destroyed in `stop` before the box is freed).
        let created = check(unsafe {
            AudioDeviceCreateIOProcID(
                device.id,
                Some(io_proc),
                ptr.cast(),
                NonNull::from(&mut proc_id),
            )
        });
        if let Err(e) = created {
            return Err((e, *state));
        }
        let running = Running {
            device,
            proc_id,
            state: Some(state),
        };
        // SAFETY: a proc created on this device.
        if let Err(e) = check(unsafe { AudioDeviceStart(running.device.id, running.proc_id) }) {
            let state = running.stop();
            return Err((e, state));
        }
        Ok(running)
    }

    /// Stops the callback and gives its state back.
    pub fn stop(mut self) -> IoState {
        self.halt();
        *self.state.take().expect("state until stopped")
    }

    fn halt(&mut self) {
        // SAFETY: after these return the callback no longer runs, so the state is ours.
        unsafe {
            AudioDeviceStop(self.device.id, self.proc_id);
            AudioDeviceDestroyIOProcID(self.device.id, self.proc_id);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.state.is_some() {
            self.halt();
        }
    }
}
