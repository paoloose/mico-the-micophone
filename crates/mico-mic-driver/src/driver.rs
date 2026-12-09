//! The AudioServerPlugIn interface Core Audio (`coreaudiod`) calls.
//!
//! The function table follows `AudioServerPlugIn.h`; the decisions live in the portable
//! modules ([`crate::model`], [`crate::ring`], [`crate::clock`], [`crate::clients`]).

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use objc2_core_audio::{
    AudioObjectPropertyAddress, AudioServerPlugInClientInfo, AudioServerPlugInCustomPropertyInfo,
    AudioServerPlugInIOOperation, AudioStreamRangedDescription, kAudioDeviceClassID,
    kAudioDevicePropertyAvailableNominalSampleRates, kAudioDevicePropertyClockDomain,
    kAudioDevicePropertyDeviceCanBeDefaultDevice,
    kAudioDevicePropertyDeviceCanBeDefaultSystemDevice, kAudioDevicePropertyDeviceIsAlive,
    kAudioDevicePropertyDeviceIsRunning, kAudioDevicePropertyDeviceUID,
    kAudioDevicePropertyIsHidden, kAudioDevicePropertyLatency, kAudioDevicePropertyModelUID,
    kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyPreferredChannelsForStereo,
    kAudioDevicePropertyRelatedDevices, kAudioDevicePropertySafetyOffset,
    kAudioDevicePropertyStreams, kAudioDevicePropertyTransportType,
    kAudioDevicePropertyZeroTimeStampPeriod, kAudioDeviceTransportTypeVirtual,
    kAudioHardwareBadObjectError, kAudioHardwareBadPropertySizeError,
    kAudioHardwareIllegalOperationError, kAudioHardwareUnknownPropertyError,
    kAudioHardwareUnsupportedOperationError, kAudioObjectClassID, kAudioObjectPlugInObject,
    kAudioObjectPropertyBaseClass, kAudioObjectPropertyClass, kAudioObjectPropertyControlList,
    kAudioObjectPropertyCustomPropertyInfoList, kAudioObjectPropertyElementMain,
    kAudioObjectPropertyManufacturer, kAudioObjectPropertyName, kAudioObjectPropertyOwnedObjects,
    kAudioObjectPropertyOwner, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioPlugInClassID, kAudioPlugInPropertyDeviceList,
    kAudioPlugInPropertyResourceBundle, kAudioPlugInPropertyTranslateUIDToDevice,
    kAudioServerPlugInCustomPropertyDataTypeCFPropertyList, kAudioStreamClassID,
    kAudioStreamPropertyAvailablePhysicalFormats, kAudioStreamPropertyAvailableVirtualFormats,
    kAudioStreamPropertyDirection, kAudioStreamPropertyIsActive,
    kAudioStreamPropertyPhysicalFormat, kAudioStreamPropertyStartingChannel,
    kAudioStreamPropertyTerminalType, kAudioStreamPropertyVirtualFormat,
    kAudioStreamTerminalTypeLine, kAudioStreamTerminalTypeMicrophone,
};
use objc2_core_audio_types::{
    AudioStreamBasicDescription, AudioTimeStamp, AudioValueRange,
    kAudioFormatFlagsNativeFloatPacked, kAudioFormatLinearPCM,
};
use objc2_core_foundation::{CFNumber, CFRetained, CFString};

use crate::clients::Clients;
use crate::clock::Clock;
use crate::model::{self, Refused, State, Value, class, scope, sel};
use crate::protocol::{CHANNELS, CONSUMERS_PROPERTY, OWNER_PROPERTY, SAMPLE_RATE};
use crate::ring::Ring;
use crate::shared::{self, Reader};

// The portable model's codes are Apple's: checked here, at compile time.
const _: () = {
    assert!(sel::BASE_CLASS == kAudioObjectPropertyBaseClass);
    assert!(sel::CLASS == kAudioObjectPropertyClass);
    assert!(sel::OWNER == kAudioObjectPropertyOwner);
    assert!(sel::NAME == kAudioObjectPropertyName);
    assert!(sel::MANUFACTURER == kAudioObjectPropertyManufacturer);
    assert!(sel::OWNED_OBJECTS == kAudioObjectPropertyOwnedObjects);
    assert!(sel::CUSTOM_PROPERTY_INFO == kAudioObjectPropertyCustomPropertyInfoList);
    assert!(sel::CONTROL_LIST == kAudioObjectPropertyControlList);
    assert!(sel::DEVICE_LIST == kAudioPlugInPropertyDeviceList);
    assert!(sel::TRANSLATE_UID == kAudioPlugInPropertyTranslateUIDToDevice);
    assert!(sel::RESOURCE_BUNDLE == kAudioPlugInPropertyResourceBundle);
    assert!(sel::DEVICE_UID == kAudioDevicePropertyDeviceUID);
    assert!(sel::MODEL_UID == kAudioDevicePropertyModelUID);
    assert!(sel::TRANSPORT_TYPE == kAudioDevicePropertyTransportType);
    assert!(sel::RELATED_DEVICES == kAudioDevicePropertyRelatedDevices);
    assert!(sel::CLOCK_DOMAIN == kAudioDevicePropertyClockDomain);
    assert!(sel::IS_ALIVE == kAudioDevicePropertyDeviceIsAlive);
    assert!(sel::IS_RUNNING == kAudioDevicePropertyDeviceIsRunning);
    assert!(sel::CAN_BE_DEFAULT == kAudioDevicePropertyDeviceCanBeDefaultDevice);
    assert!(sel::CAN_BE_DEFAULT_SYSTEM == kAudioDevicePropertyDeviceCanBeDefaultSystemDevice);
    assert!(sel::LATENCY == kAudioDevicePropertyLatency);
    assert!(sel::STREAMS == kAudioDevicePropertyStreams);
    assert!(sel::SAFETY_OFFSET == kAudioDevicePropertySafetyOffset);
    assert!(sel::NOMINAL_SAMPLE_RATE == kAudioDevicePropertyNominalSampleRate);
    assert!(sel::AVAILABLE_SAMPLE_RATES == kAudioDevicePropertyAvailableNominalSampleRates);
    assert!(sel::IS_HIDDEN == kAudioDevicePropertyIsHidden);
    assert!(sel::ZERO_TIME_STAMP_PERIOD == kAudioDevicePropertyZeroTimeStampPeriod);
    assert!(sel::PREFERRED_CHANNELS_FOR_STEREO == kAudioDevicePropertyPreferredChannelsForStereo);
    assert!(sel::STREAM_IS_ACTIVE == kAudioStreamPropertyIsActive);
    assert!(sel::STREAM_DIRECTION == kAudioStreamPropertyDirection);
    assert!(sel::STREAM_TERMINAL_TYPE == kAudioStreamPropertyTerminalType);
    assert!(sel::STREAM_STARTING_CHANNEL == kAudioStreamPropertyStartingChannel);
    assert!(sel::STREAM_VIRTUAL_FORMAT == kAudioStreamPropertyVirtualFormat);
    assert!(sel::STREAM_PHYSICAL_FORMAT == kAudioStreamPropertyPhysicalFormat);
    assert!(sel::STREAM_AVAILABLE_VIRTUAL_FORMATS == kAudioStreamPropertyAvailableVirtualFormats);
    assert!(sel::STREAM_AVAILABLE_PHYSICAL_FORMATS == kAudioStreamPropertyAvailablePhysicalFormats);
    assert!(scope::GLOBAL == kAudioObjectPropertyScopeGlobal);
    assert!(scope::INPUT == kAudioObjectPropertyScopeInput);
    assert!(scope::OUTPUT == kAudioObjectPropertyScopeOutput);
    assert!(class::OBJECT == kAudioObjectClassID);
    assert!(class::PLUGIN == kAudioPlugInClassID);
    assert!(class::DEVICE == kAudioDeviceClassID);
    assert!(class::STREAM == kAudioStreamClassID);
    assert!(model::PLUGIN == kAudioObjectPlugInObject);
    assert!(model::TRANSPORT_VIRTUAL == kAudioDeviceTransportTypeVirtual);
    assert!(model::TERMINAL_MICROPHONE == kAudioStreamTerminalTypeMicrophone);
    assert!(model::TERMINAL_LINE == kAudioStreamTerminalTypeLine);
    assert!(model::CUSTOM_TYPE_PLIST == kAudioServerPlugInCustomPropertyDataTypeCFPropertyList);
};

type OSStatus = i32;
type HResult = i32;
type DriverRef = *mut *const DriverInterface;
/// `AudioServerPlugInHostRef`: one pointer, straight to the function table.
type HostRef = *const HostInterface;

/// `CFUUIDBytes`, passed by value.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct UuidBytes([u8; 16]);

/// `kAudioServerPlugInTypeUUID`: 443ABAB8-E7B3-491A-B985-BEB9187030DB
const PLUGIN_TYPE: UuidBytes = UuidBytes([
    0x44, 0x3A, 0xBA, 0xB8, 0xE7, 0xB3, 0x49, 0x1A, 0xB9, 0x85, 0xBE, 0xB9, 0x18, 0x70, 0x30, 0xDB,
]);
/// `kAudioServerPlugInDriverInterfaceUUID`: EEA5773D-CC43-49F1-8E00-8F96E7D23B17
const DRIVER_INTERFACE: UuidBytes = UuidBytes([
    0xEE, 0xA5, 0x77, 0x3D, 0xCC, 0x43, 0x49, 0xF1, 0x8E, 0x00, 0x8F, 0x96, 0xE7, 0xD2, 0x3B, 0x17,
]);
/// `IUnknownUUID`: 00000000-0000-0000-C000-000000000046
const IUNKNOWN: UuidBytes = UuidBytes([0, 0, 0, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const E_NOINTERFACE: HResult = 0x8000_0004_u32 as i32;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFUUIDGetUUIDBytes(uuid: *const c_void) -> UuidBytes;
    fn CFNumberGetValue(number: *const c_void, kind: isize, out: *mut c_void) -> u8;
}
unsafe extern "C" {
    fn syslog(priority: i32, format: *const std::ffi::c_char, ...);
}

/// A line in the system log (`log show --predicate 'eventMessage BEGINSWITH "Mico Mic:"'`);
/// for rare events only, never from the I/O path.
fn log(message: &str) {
    let Ok(text) = std::ffi::CString::new(format!("Mico Mic: {message}")) else {
        return;
    };
    // SAFETY: a "%s" format with one NUL-terminated string. 5 is LOG_NOTICE.
    unsafe { syslog(5, c"%s".as_ptr(), text.as_ptr()) };
}

/// `kCFNumberSInt32Type`.
const CF_NUMBER_SINT32: isize = 3;

/// The host's interface; only the first function is used.
#[repr(C)]
struct HostInterface {
    properties_changed: unsafe extern "C" fn(
        host: HostRef,
        object: u32,
        count: u32,
        addresses: *const AudioObjectPropertyAddress,
    ) -> OSStatus,
}

/// `AudioServerPlugInIOCycleInfo`, up to the fields read here.
#[repr(C)]
struct IoCycleInfo {
    cycle: u64,
    nominal_frames: u32,
    current_time: AudioTimeStamp,
    input_time: AudioTimeStamp,
    output_time: AudioTimeStamp,
}

// the header's layout (AudioServerPlugIn.h): a field missing here shifts every time read
const _: () = {
    use std::mem::offset_of;
    assert!(std::mem::size_of::<AudioTimeStamp>() == 64);
    assert!(offset_of!(IoCycleInfo, current_time) == 16);
    assert!(offset_of!(IoCycleInfo, input_time) == 80);
    assert!(offset_of!(IoCycleInfo, output_time) == 144);
};

#[repr(C)]
struct DriverInterface {
    _reserved: *mut c_void,
    query_interface: unsafe extern "C" fn(*mut c_void, UuidBytes, *mut *mut c_void) -> HResult,
    add_ref: unsafe extern "C" fn(*mut c_void) -> u32,
    release: unsafe extern "C" fn(*mut c_void) -> u32,
    initialize: unsafe extern "C" fn(DriverRef, HostRef) -> OSStatus,
    create_device: unsafe extern "C" fn(
        DriverRef,
        *const c_void,
        *const AudioServerPlugInClientInfo,
        *mut u32,
    ) -> OSStatus,
    destroy_device: unsafe extern "C" fn(DriverRef, u32) -> OSStatus,
    add_device_client:
        unsafe extern "C" fn(DriverRef, u32, *const AudioServerPlugInClientInfo) -> OSStatus,
    remove_device_client:
        unsafe extern "C" fn(DriverRef, u32, *const AudioServerPlugInClientInfo) -> OSStatus,
    perform_configuration_change:
        unsafe extern "C" fn(DriverRef, u32, u64, *mut c_void) -> OSStatus,
    abort_configuration_change: unsafe extern "C" fn(DriverRef, u32, u64, *mut c_void) -> OSStatus,
    has_property:
        unsafe extern "C" fn(DriverRef, u32, i32, *const AudioObjectPropertyAddress) -> u8,
    is_property_settable: unsafe extern "C" fn(
        DriverRef,
        u32,
        i32,
        *const AudioObjectPropertyAddress,
        *mut u8,
    ) -> OSStatus,
    get_property_data_size: unsafe extern "C" fn(
        DriverRef,
        u32,
        i32,
        *const AudioObjectPropertyAddress,
        u32,
        *const c_void,
        *mut u32,
    ) -> OSStatus,
    get_property_data: unsafe extern "C" fn(
        DriverRef,
        u32,
        i32,
        *const AudioObjectPropertyAddress,
        u32,
        *const c_void,
        u32,
        *mut u32,
        *mut c_void,
    ) -> OSStatus,
    set_property_data: unsafe extern "C" fn(
        DriverRef,
        u32,
        i32,
        *const AudioObjectPropertyAddress,
        u32,
        *const c_void,
        u32,
        *const c_void,
    ) -> OSStatus,
    start_io: unsafe extern "C" fn(DriverRef, u32, u32) -> OSStatus,
    stop_io: unsafe extern "C" fn(DriverRef, u32, u32) -> OSStatus,
    get_zero_time_stamp:
        unsafe extern "C" fn(DriverRef, u32, u32, *mut f64, *mut u64, *mut u64) -> OSStatus,
    will_do_io_operation:
        unsafe extern "C" fn(DriverRef, u32, u32, u32, *mut u8, *mut u8) -> OSStatus,
    begin_io_operation:
        unsafe extern "C" fn(DriverRef, u32, u32, u32, u32, *const IoCycleInfo) -> OSStatus,
    do_io_operation: unsafe extern "C" fn(
        DriverRef,
        u32,
        u32,
        u32,
        u32,
        u32,
        *const IoCycleInfo,
        *mut c_void,
        *mut c_void,
    ) -> OSStatus,
    end_io_operation:
        unsafe extern "C" fn(DriverRef, u32, u32, u32, u32, *const IoCycleInfo) -> OSStatus,
}

/// Statics holding raw pointers, which are only read.
struct Shared<T>(T);
// SAFETY: the table and the pointer to it never change after start-up.
unsafe impl<T> Sync for Shared<T> {}

static INTERFACE: Shared<DriverInterface> = Shared(DriverInterface {
    _reserved: std::ptr::null_mut(),
    query_interface,
    add_ref,
    release,
    initialize,
    create_device,
    destroy_device,
    add_device_client,
    remove_device_client,
    perform_configuration_change,
    abort_configuration_change,
    has_property,
    is_property_settable,
    get_property_data_size,
    get_property_data,
    set_property_data,
    start_io,
    stop_io,
    get_zero_time_stamp,
    will_do_io_operation,
    begin_io_operation,
    do_io_operation,
    end_io_operation,
});
static INTERFACE_PTR: Shared<*const DriverInterface> = Shared(&INTERFACE.0);

fn driver_ref() -> DriverRef {
    (&INTERFACE_PTR.0 as *const *const DriverInterface).cast_mut()
}

static REFS: AtomicU32 = AtomicU32::new(0);
/// The host, as an address (set once by `initialize`).
static HOST: AtomicUsize = AtomicUsize::new(0);

struct Device {
    clients: Clients,
    clock: Option<Clock>,
    ring: Ring,
    /// The daemon's audio; `None` when the region could not be made (then only the loopback).
    shared: Option<Reader>,
}

static DEVICE: Mutex<Option<Device>> = Mutex::new(None);

fn with_device<R>(f: impl FnOnce(&mut Device) -> R) -> R {
    let mut guard = DEVICE.lock().unwrap_or_else(|e| e.into_inner());
    let d = guard.get_or_insert_with(|| Device {
        clients: Clients::default(),
        clock: None,
        ring: Ring::new(),
        shared: None,
    });
    f(d)
}

fn state() -> State {
    with_device(|d| State {
        running: d.clients.any_running(),
        consumers: d.clients.consumers(),
        owner: d.clients.owner(),
    })
}

/// Tells the host which device properties changed.
fn notify(selectors: &[u32]) {
    let host = HOST.load(Ordering::Acquire) as HostRef;
    if host.is_null() {
        return;
    }
    let addrs: Vec<AudioObjectPropertyAddress> = selectors
        .iter()
        .map(|&s| AudioObjectPropertyAddress {
            mSelector: s,
            mScope: scope::GLOBAL,
            mElement: kAudioObjectPropertyElementMain,
        })
        .collect();
    // SAFETY: the host interface Core Audio gave `initialize`.
    unsafe {
        ((*host).properties_changed)(host, model::DEVICE, addrs.len() as u32, addrs.as_ptr())
    };
}

fn host_ticks_per_second() -> f64 {
    let mut tb = mach2::mach_time::mach_timebase_info_data_t { numer: 0, denom: 0 };
    // SAFETY: fills a valid struct.
    unsafe { mach2::mach_time::mach_timebase_info(&mut tb) };
    if tb.numer == 0 {
        return 1e9;
    }
    1e9 * f64::from(tb.denom) / f64::from(tb.numer)
}

fn now() -> u64 {
    // SAFETY: no preconditions.
    unsafe { mach2::mach_time::mach_absolute_time() }
}

/// The CFPlugIn factory named in Info.plist.
///
/// # Safety
/// Called by Core Audio with a valid CFUUID.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn MicoMicFactory(
    _allocator: *const c_void,
    requested_type: *const c_void,
) -> *mut c_void {
    // SAFETY: a CFUUIDRef from the caller.
    if requested_type.is_null() || unsafe { CFUUIDGetUUIDBytes(requested_type) } != PLUGIN_TYPE {
        return std::ptr::null_mut();
    }
    REFS.fetch_add(1, Ordering::AcqRel);
    driver_ref().cast()
}

fn is_ours(driver: *mut c_void) -> bool {
    driver == driver_ref().cast()
}

unsafe extern "C" fn query_interface(
    driver: *mut c_void,
    uuid: UuidBytes,
    out: *mut *mut c_void,
) -> HResult {
    if !is_ours(driver) || out.is_null() {
        return kAudioHardwareBadObjectError;
    }
    if uuid == IUNKNOWN || uuid == DRIVER_INTERFACE {
        REFS.fetch_add(1, Ordering::AcqRel);
        // SAFETY: checked non-null.
        unsafe { *out = driver_ref().cast() };
        0
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "C" fn add_ref(_driver: *mut c_void) -> u32 {
    REFS.fetch_add(1, Ordering::AcqRel) + 1
}

unsafe extern "C" fn release(_driver: *mut c_void) -> u32 {
    REFS.fetch_sub(1, Ordering::AcqRel).saturating_sub(1)
}

unsafe extern "C" fn initialize(_driver: DriverRef, host: HostRef) -> OSStatus {
    HOST.store(host as usize, Ordering::Release);
    match shared::Shared::open(true) {
        Ok(region) => with_device(|d| d.shared = Some(Reader::new(region))),
        Err(e) => log(&format!(
            "no shared memory for the daemon's audio ({e}); loopback only"
        )),
    }
    0
}

unsafe extern "C" fn create_device(
    _: DriverRef,
    _: *const c_void,
    _: *const AudioServerPlugInClientInfo,
    _: *mut u32,
) -> OSStatus {
    kAudioHardwareUnsupportedOperationError
}

unsafe extern "C" fn destroy_device(_: DriverRef, _: u32) -> OSStatus {
    kAudioHardwareUnsupportedOperationError
}

unsafe extern "C" fn add_device_client(
    _: DriverRef,
    device: u32,
    info: *const AudioServerPlugInClientInfo,
) -> OSStatus {
    if device != model::DEVICE || info.is_null() {
        return kAudioHardwareBadObjectError;
    }
    // SAFETY: checked non-null; valid for this call.
    let info = unsafe { &*info };
    log(&format!(
        "client {} added (pid {})",
        info.mClientID, info.mProcessID
    ));
    with_device(|d| d.clients.add(info.mClientID, info.mProcessID));
    0
}

unsafe extern "C" fn remove_device_client(
    _: DriverRef,
    device: u32,
    info: *const AudioServerPlugInClientInfo,
) -> OSStatus {
    if device != model::DEVICE || info.is_null() {
        return kAudioHardwareBadObjectError;
    }
    // SAFETY: as above.
    let id = unsafe { (*info).mClientID };
    log(&format!("client {id} removed"));
    with_device(|d| d.clients.remove(id));
    notify(&[CONSUMERS_PROPERTY, sel::IS_RUNNING]);
    0
}

unsafe extern "C" fn perform_configuration_change(
    _: DriverRef,
    _: u32,
    _: u64,
    _: *mut c_void,
) -> OSStatus {
    0
}

unsafe extern "C" fn abort_configuration_change(
    _: DriverRef,
    _: u32,
    _: u64,
    _: *mut c_void,
) -> OSStatus {
    0
}

fn refused(r: Refused) -> OSStatus {
    match r {
        Refused::UnknownObject => kAudioHardwareBadObjectError,
        Refused::UnknownProperty => kAudioHardwareUnknownPropertyError,
        Refused::ReadOnly => kAudioHardwareIllegalOperationError,
    }
}

unsafe extern "C" fn has_property(
    _: DriverRef,
    object: u32,
    _pid: i32,
    addr: *const AudioObjectPropertyAddress,
) -> u8 {
    if addr.is_null() {
        return 0;
    }
    // SAFETY: checked non-null.
    let a = unsafe { &*addr };
    u8::from(model::has(object, a.mSelector, a.mScope))
}

unsafe extern "C" fn is_property_settable(
    _: DriverRef,
    object: u32,
    _pid: i32,
    addr: *const AudioObjectPropertyAddress,
    out: *mut u8,
) -> OSStatus {
    if addr.is_null() || out.is_null() {
        return kAudioHardwareIllegalOperationError;
    }
    // SAFETY: checked non-null.
    let a = unsafe { &*addr };
    match model::settable(object, a.mSelector, a.mScope) {
        Ok(s) => {
            // SAFETY: checked non-null.
            unsafe { *out = u8::from(s) };
            0
        }
        Err(r) => refused(r),
    }
}

fn format() -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: SAMPLE_RATE,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagsNativeFloatPacked,
        mBytesPerPacket: 4 * CHANNELS,
        mFramesPerPacket: 1,
        mBytesPerFrame: 4 * CHANNELS,
        mChannelsPerFrame: CHANNELS,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

/// The byte size of a value as Core Audio expects it.
fn size_of_value(v: &Value) -> usize {
    use std::mem::size_of;
    match v {
        Value::U32(_) => 4,
        Value::F64(_) => 8,
        Value::Ids(v) | Value::U32s(v) => 4 * v.len(),
        Value::Str(_) | Value::Number(_) => size_of::<*const c_void>(),
        Value::Format => size_of::<AudioStreamBasicDescription>(),
        Value::Formats => size_of::<AudioStreamRangedDescription>(),
        Value::Ranges(r) => r.len() * size_of::<AudioValueRange>(),
        Value::CustomInfo(c) => c.len() * size_of::<AudioServerPlugInCustomPropertyInfo>(),
    }
}

/// Writes `v` into `out` (room for `room` bytes); returns the bytes written.
///
/// # Safety
/// `out` must be valid for `room` bytes and suitably aligned.
unsafe fn write_value(v: &Value, out: *mut c_void, room: usize) -> Result<usize, OSStatus> {
    use std::mem::size_of;
    // arrays may be cut short; single values must fit
    fn array<T: Copy>(items: &[T], out: *mut c_void, room: usize) -> usize {
        let n = items.len().min(room / size_of::<T>());
        // SAFETY: the caller guarantees `room` bytes at `out`.
        unsafe { std::ptr::copy_nonoverlapping(items.as_ptr(), out.cast::<T>(), n) };
        n * size_of::<T>()
    }
    let single = |size: usize| {
        if room < size {
            Err(kAudioHardwareBadPropertySizeError)
        } else {
            Ok(size)
        }
    };
    // SAFETY (all writes below): `out` holds `room` bytes, checked against each size.
    unsafe {
        Ok(match v {
            Value::U32(x) => {
                let n = single(4)?;
                out.cast::<u32>().write_unaligned(*x);
                n
            }
            Value::F64(x) => {
                let n = single(8)?;
                out.cast::<f64>().write_unaligned(*x);
                n
            }
            Value::Ids(v) | Value::U32s(v) => array(v, out, room),
            Value::Str(s) => {
                let n = single(size_of::<*const c_void>())?;
                let s: CFRetained<CFString> = CFString::from_str(s);
                // the caller releases it
                out.cast::<*const CFString>()
                    .write_unaligned(CFRetained::into_raw(s).as_ptr());
                n
            }
            Value::Number(x) => {
                let n = single(size_of::<*const c_void>())?;
                let num: CFRetained<CFNumber> = CFNumber::new_i32(*x);
                out.cast::<*const CFNumber>()
                    .write_unaligned(CFRetained::into_raw(num).as_ptr());
                n
            }
            Value::Format => {
                let n = single(size_of::<AudioStreamBasicDescription>())?;
                out.cast::<AudioStreamBasicDescription>()
                    .write_unaligned(format());
                n
            }
            Value::Formats => array(
                &[AudioStreamRangedDescription {
                    mFormat: format(),
                    mSampleRateRange: AudioValueRange {
                        mMinimum: SAMPLE_RATE,
                        mMaximum: SAMPLE_RATE,
                    },
                }],
                out,
                room,
            ),
            Value::Ranges(r) => {
                let ranges: Vec<AudioValueRange> = r
                    .iter()
                    .map(|&(a, b)| AudioValueRange {
                        mMinimum: a,
                        mMaximum: b,
                    })
                    .collect();
                array(&ranges, out, room)
            }
            Value::CustomInfo(c) => {
                let infos: Vec<AudioServerPlugInCustomPropertyInfo> = c
                    .iter()
                    .map(|&(s, t, q)| AudioServerPlugInCustomPropertyInfo {
                        mSelector: s,
                        mPropertyDataType: t,
                        mQualifierDataType: q,
                    })
                    .collect();
                array(&infos, out, room)
            }
        })
    }
}

fn lookup(object: u32, a: &AudioObjectPropertyAddress) -> Result<Value, OSStatus> {
    model::get(object, a.mSelector, a.mScope, &state()).map_err(refused)
}

unsafe extern "C" fn get_property_data_size(
    _: DriverRef,
    object: u32,
    _pid: i32,
    addr: *const AudioObjectPropertyAddress,
    _qualifier_size: u32,
    _qualifier: *const c_void,
    out: *mut u32,
) -> OSStatus {
    if addr.is_null() || out.is_null() {
        return kAudioHardwareIllegalOperationError;
    }
    // SAFETY: checked non-null.
    let a = unsafe { &*addr };
    let size = if object == model::PLUGIN && a.mSelector == sel::TRANSLATE_UID {
        Ok(4)
    } else {
        lookup(object, a).map(|v| size_of_value(&v))
    };
    match size {
        Ok(n) => {
            // SAFETY: checked non-null.
            unsafe { *out = n as u32 };
            0
        }
        Err(e) => e,
    }
}

unsafe extern "C" fn get_property_data(
    _: DriverRef,
    object: u32,
    _pid: i32,
    addr: *const AudioObjectPropertyAddress,
    qualifier_size: u32,
    qualifier: *const c_void,
    room: u32,
    out_size: *mut u32,
    out: *mut c_void,
) -> OSStatus {
    if addr.is_null() || out_size.is_null() || out.is_null() {
        return kAudioHardwareIllegalOperationError;
    }
    // SAFETY: checked non-null.
    let a = unsafe { &*addr };
    let value = if object == model::PLUGIN && a.mSelector == sel::TRANSLATE_UID {
        if qualifier.is_null() || (qualifier_size as usize) < std::mem::size_of::<*const c_void>() {
            return kAudioHardwareBadPropertySizeError;
        }
        // SAFETY: the qualifier is a CFStringRef.
        let uid = unsafe { &**qualifier.cast::<*const CFString>() }.to_string();
        Value::U32(model::translate_uid(&uid))
    } else {
        match lookup(object, a) {
            Ok(v) => v,
            Err(e) => return e,
        }
    };
    // SAFETY: Core Audio gives `room` bytes at `out`.
    match unsafe { write_value(&value, out, room as usize) } {
        Ok(n) => {
            // SAFETY: checked non-null.
            unsafe { *out_size = n as u32 };
            0
        }
        Err(e) => e,
    }
}

unsafe extern "C" fn set_property_data(
    _: DriverRef,
    object: u32,
    _pid: i32,
    addr: *const AudioObjectPropertyAddress,
    _qualifier_size: u32,
    _qualifier: *const c_void,
    size: u32,
    data: *const c_void,
) -> OSStatus {
    if addr.is_null() {
        return kAudioHardwareIllegalOperationError;
    }
    // SAFETY: checked non-null.
    let a = unsafe { &*addr };
    match model::settable(object, a.mSelector, a.mScope) {
        Err(r) => return refused(r),
        Ok(false) => return kAudioHardwareIllegalOperationError,
        Ok(true) => {}
    }
    if data.is_null() || (size as usize) < std::mem::size_of::<*const c_void>() {
        return kAudioHardwareBadPropertySizeError;
    }
    let mut pid: i32 = 0;
    // SAFETY: the data is a CFPropertyListRef (a CFNumber for this property).
    let ok = unsafe {
        let number = *data.cast::<*const c_void>();
        !number.is_null()
            && CFNumberGetValue(number, CF_NUMBER_SINT32, (&mut pid as *mut i32).cast()) != 0
    };
    if !ok || a.mSelector != OWNER_PROPERTY {
        return kAudioHardwareIllegalOperationError;
    }
    log(&format!("owner is pid {pid}"));
    with_device(|d| d.clients.set_owner((pid > 0).then_some(pid)));
    notify(&[CONSUMERS_PROPERTY]);
    0
}

unsafe extern "C" fn start_io(_: DriverRef, device: u32, client: u32) -> OSStatus {
    if device != model::DEVICE {
        return kAudioHardwareBadObjectError;
    }
    with_device(|d| {
        if !d.clients.any_running() {
            d.clock = Some(Clock::new(host_ticks_per_second(), SAMPLE_RATE, now()));
            d.ring.clear();
        }
        d.clients.start(client);
    });
    log(&format!("client {client} started I/O"));
    notify(&[CONSUMERS_PROPERTY, sel::IS_RUNNING]);
    0
}

unsafe extern "C" fn stop_io(_: DriverRef, device: u32, client: u32) -> OSStatus {
    if device != model::DEVICE {
        return kAudioHardwareBadObjectError;
    }
    log(&format!("client {client} stopped I/O"));
    with_device(|d| {
        d.clients.stop(client);
        if !d.clients.any_running() {
            d.clock = None;
        }
    });
    notify(&[CONSUMERS_PROPERTY, sel::IS_RUNNING]);
    0
}

unsafe extern "C" fn get_zero_time_stamp(
    _: DriverRef,
    device: u32,
    _client: u32,
    sample_time: *mut f64,
    host_time: *mut u64,
    seed: *mut u64,
) -> OSStatus {
    if device != model::DEVICE || sample_time.is_null() || host_time.is_null() || seed.is_null() {
        return kAudioHardwareBadObjectError;
    }
    let t = now();
    let (s, h) = with_device(|d| {
        d.clock
            .get_or_insert_with(|| Clock::new(host_ticks_per_second(), SAMPLE_RATE, t))
            .zero_time_stamp(t)
    });
    // SAFETY: checked non-null.
    unsafe {
        *sample_time = s;
        *host_time = h;
        *seed = 1;
    }
    0
}

unsafe extern "C" fn will_do_io_operation(
    _: DriverRef,
    _device: u32,
    _client: u32,
    operation: u32,
    will_do: *mut u8,
    in_place: *mut u8,
) -> OSStatus {
    let op = AudioServerPlugInIOOperation(operation);
    let yes = op == AudioServerPlugInIOOperation::ReadInput
        || op == AudioServerPlugInIOOperation::WriteMix;
    // SAFETY: Core Audio passes valid out pointers.
    unsafe {
        if !will_do.is_null() {
            *will_do = u8::from(yes);
        }
        if !in_place.is_null() {
            *in_place = 1;
        }
    }
    0
}

unsafe extern "C" fn begin_io_operation(
    _: DriverRef,
    _: u32,
    _: u32,
    _: u32,
    _: u32,
    _: *const IoCycleInfo,
) -> OSStatus {
    0
}

unsafe extern "C" fn end_io_operation(
    _: DriverRef,
    _: u32,
    _: u32,
    _: u32,
    _: u32,
    _: *const IoCycleInfo,
) -> OSStatus {
    0
}

unsafe extern "C" fn do_io_operation(
    _: DriverRef,
    device: u32,
    stream: u32,
    _client: u32,
    operation: u32,
    frames: u32,
    cycle: *const IoCycleInfo,
    main: *mut c_void,
    _secondary: *mut c_void,
) -> OSStatus {
    if device != model::DEVICE || cycle.is_null() || main.is_null() {
        return kAudioHardwareBadObjectError;
    }
    // SAFETY: the cycle info and the main buffer (frames × stereo f32) are valid for the call.
    let (cycle, buf) = unsafe {
        (
            &*cycle,
            std::slice::from_raw_parts_mut(main.cast::<f32>(), frames as usize * CHANNELS as usize),
        )
    };
    let op = AudioServerPlugInIOOperation(operation);
    if op == AudioServerPlugInIOOperation::ReadInput && stream == model::INPUT_STREAM {
        let at = cycle.input_time.mSampleTime.max(0.0) as u64;
        let now = shared::now_ns();
        with_device(|d| {
            // the daemon's audio when it runs, else whatever apps play to Mico Mic's output
            if !d.shared.as_mut().is_some_and(|r| r.read(at, buf, now)) {
                d.ring.read(at, buf);
            }
        });
    } else if op == AudioServerPlugInIOOperation::WriteMix && stream == model::OUTPUT_STREAM {
        let at = cycle.output_time.mSampleTime.max(0.0) as u64;
        with_device(|d| d.ring.write(at, buf));
    }
    0
}
