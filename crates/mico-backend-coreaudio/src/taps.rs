//! Application capture through Core Audio process taps (macOS 14.2 and later).
//!
//! Core Audio has a process object for every process that uses audio. A process tap mixes
//! chosen process objects down to stereo; with "muted" the tapped processes are not heard on
//! the Mac's outputs any more (what "Only to Mico" asks for). A tap is read through a private
//! aggregate device that has it in its tap list, clocked by Mico Mic like the main aggregate,
//! and its callback pushes the audio into the application feed the engine reads (the same
//! feeds the PipeWire backend fills).
//!
//! Taps are private to the daemon: if it dies, Core Audio removes them and the apps play
//! normally again. Recording other apps needs the "System Audio Recording" permission
//! (Privacy & Security), which macOS asks for the first time a tap is read.
//!
//! The tap functions are looked up at run time, so the daemon still starts on macOS releases
//! without them ([`available`]).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::NonNull;

use mico_backend::apps::{AudioProcess, app_name_from_path};
use mico_backend::jitter::FeedProducer;
use mico_core::MAX_BLOCK;
use objc2::AnyThread;
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareCreateAggregateDevice, AudioObjectID, CATapDescription,
    CATapMuteBehavior, kAudioAggregateDeviceIsPrivateKey, kAudioAggregateDeviceMainSubDeviceKey,
    kAudioAggregateDeviceNameKey, kAudioAggregateDeviceSubDeviceListKey,
    kAudioAggregateDeviceTapAutoStartKey, kAudioAggregateDeviceTapListKey,
    kAudioAggregateDeviceUIDKey, kAudioHardwarePropertyProcessObjectList,
    kAudioProcessPropertyIsRunningOutput, kAudioProcessPropertyPID,
    kAudioSubDeviceDriftCompensationKey, kAudioSubDeviceUIDKey, kAudioSubTapDriftCompensationKey,
    kAudioSubTapUIDKey, kAudioTapPropertyDescription,
};
use objc2_core_audio_types::{AudioBufferList, AudioTimeStamp};
use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFNumber, CFString, CFType};
use objc2_foundation::{NSArray, NSNumber, NSString};

use crate::hal::{
    AggregateDevice, GLOBAL, SYSTEM, Status, buffers, cf_key, check, get, get_ids, samples, set,
};
use crate::plan::{AGGREGATE_UID_PREFIX, MICO_DEVICE_UID};

type CreateTap = unsafe extern "C" fn(*const CATapDescription, *mut AudioObjectID) -> i32;
type DestroyTap = unsafe extern "C" fn(AudioObjectID) -> i32;

unsafe extern "C" {
    /// The process macOS holds responsible for `pid` (an app for its helpers). In libSystem
    /// since 10.14; not in the public headers.
    fn responsibility_get_pid_responsible_for_pid(pid: libc::pid_t) -> libc::pid_t;
}

fn symbol(name: &std::ffi::CStr) -> Option<NonNull<c_void>> {
    // SAFETY: looking up a symbol by name in the loaded images.
    NonNull::new(unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) })
}

/// Whether this macOS has process taps (14.2 and later).
pub fn available() -> bool {
    symbol(c"AudioHardwareCreateProcessTap").is_some()
        && objc2::runtime::AnyClass::get(c"CATapDescription").is_some()
}

/// The executable path of `pid`.
fn path_of(pid: i32) -> Option<String> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` has the size we pass.
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    buf.truncate(n as usize);
    String::from_utf8(buf).ok()
}

/// Every process using audio but the daemon, named after the app responsible for it.
pub fn processes() -> Vec<AudioProcess> {
    let me = std::process::id() as i32;
    let Ok(objects) = get_ids(SYSTEM, kAudioHardwarePropertyProcessObjectList, GLOBAL) else {
        return Vec::new();
    };
    objects
        .into_iter()
        .filter_map(|object| {
            let pid = get::<i32>(object, kAudioProcessPropertyPID, GLOBAL).ok()?;
            if pid == me || pid <= 0 {
                return None;
            }
            // SAFETY: a plain query on a pid.
            let owner = unsafe { responsibility_get_pid_responsible_for_pid(pid) };
            let owner = if owner > 0 { owner } else { pid };
            if owner == me {
                return None;
            }
            // an app claims its helpers; a tool started from a shell or a service is itself
            let own = path_of(pid);
            let path = path_of(owner)
                .filter(|p| owner != pid && p.contains(".app/"))
                .or(own)?;
            let app = app_name_from_path(&path)?;
            // the window (Mico.app) is not something to capture
            if app == "Mico" {
                return None;
            }
            let playing = get::<u32>(object, kAudioProcessPropertyIsRunningOutput, GLOBAL)
                .is_ok_and(|r| r != 0);
            Some(AudioProcess {
                object,
                app,
                playing,
            })
        })
        .collect()
}

/// A process tap: removed on drop.
struct Tap {
    id: AudioObjectID,
    uuid: String,
    destroy: DestroyTap,
    desc: objc2::rc::Retained<CATapDescription>,
}

fn mute_behavior(muted: bool) -> CATapMuteBehavior {
    if muted {
        CATapMuteBehavior::Muted
    } else {
        CATapMuteBehavior::Unmuted
    }
}

fn process_list(objects: &[AudioObjectID]) -> objc2::rc::Retained<NSArray<NSNumber>> {
    let numbers: Vec<_> = objects.iter().map(|&o| NSNumber::new_u32(o)).collect();
    NSArray::from_retained_slice(&numbers)
}

impl Tap {
    fn create(objects: &[AudioObjectID], muted: bool, name: &str) -> Result<Tap, String> {
        let create =
            symbol(c"AudioHardwareCreateProcessTap").ok_or("no process taps on this macOS")?;
        let destroy =
            symbol(c"AudioHardwareDestroyProcessTap").ok_or("no process taps on this macOS")?;
        // SAFETY: the symbols have these C signatures (AudioHardware.h).
        let (create, destroy): (CreateTap, DestroyTap) = unsafe {
            (
                std::mem::transmute::<NonNull<c_void>, CreateTap>(create),
                std::mem::transmute::<NonNull<c_void>, DestroyTap>(destroy),
            )
        };
        let list = process_list(objects);
        // SAFETY: Foundation calls on objects we own.
        let (desc, uuid) = unsafe {
            let desc =
                CATapDescription::initStereoMixdownOfProcesses(CATapDescription::alloc(), &list);
            desc.setPrivate(true);
            desc.setMuteBehavior(mute_behavior(muted));
            desc.setName(&NSString::from_str(name));
            let uuid = desc.UUID().UUIDString().to_string();
            (desc, uuid)
        };
        let mut id: AudioObjectID = 0;
        // SAFETY: a valid description and out pointer.
        check(unsafe { create(&*desc, &mut id) })
            .map_err(|e: Status| format!("Core Audio refused the tap ({e})"))?;
        Ok(Tap {
            id,
            uuid,
            destroy,
            desc,
        })
    }

    /// Changes the processes of the running tap without rebuilding anything (an app's new
    /// helper process). Muting cannot change this way: Core Audio then delivers silence
    /// (seen on macOS 26), so a change of muting rebuilds the capture.
    fn update(&self, objects: &[AudioObjectID]) -> Result<(), Status> {
        // SAFETY: Foundation calls on the description we own; the tap takes a pointer to it.
        unsafe {
            self.desc.setProcesses(&process_list(objects));
        }
        let ptr: *const CATapDescription = &*self.desc;
        set(self.id, kAudioTapPropertyDescription, GLOBAL, ptr)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        // SAFETY: destroying the tap this value created.
        if let Err(e) = check(unsafe { (self.destroy)(self.id) }) {
            tracing::warn!(error = %e, "cannot remove a process tap");
        }
    }
}

/// A private aggregate that reads `tap`, clocked by Mico Mic.
fn tap_aggregate(tap: &Tap, n: u32) -> Result<AggregateDevice, String> {
    let clock = CFString::from_str(MICO_DEVICE_UID);
    let sub = CFDictionary::<CFString, CFType>::from_slices(
        &[
            &*cf_key(kAudioSubDeviceUIDKey),
            &*cf_key(kAudioSubDeviceDriftCompensationKey),
        ],
        &[clock.as_ref(), CFNumber::new_i32(0).as_ref()],
    );
    let tap_entry = CFDictionary::<CFString, CFType>::from_slices(
        &[
            &*cf_key(kAudioSubTapUIDKey),
            &*cf_key(kAudioSubTapDriftCompensationKey),
        ],
        &[
            CFString::from_str(&tap.uuid).as_ref(),
            CFNumber::new_i32(1).as_ref(),
        ],
    );
    let subs = CFArray::from_retained_objects(&[sub]);
    let taps = CFArray::from_retained_objects(&[tap_entry]);
    let uid = CFString::from_str(&format!(
        "{AGGREGATE_UID_PREFIX}tap.{}.{n}",
        std::process::id()
    ));
    let name = CFString::from_str("Mico (app capture)");
    let keys = [
        cf_key(kAudioAggregateDeviceUIDKey),
        cf_key(kAudioAggregateDeviceNameKey),
        cf_key(kAudioAggregateDeviceIsPrivateKey),
        cf_key(kAudioAggregateDeviceMainSubDeviceKey),
        cf_key(kAudioAggregateDeviceSubDeviceListKey),
        cf_key(kAudioAggregateDeviceTapListKey),
        cf_key(kAudioAggregateDeviceTapAutoStartKey),
    ];
    let keys: Vec<&CFString> = keys.iter().map(|k| &**k).collect();
    let values: [&CFType; 7] = [
        uid.as_ref(),
        name.as_ref(),
        CFBoolean::new(true).as_ref(),
        clock.as_ref(),
        subs.as_ref(),
        taps.as_ref(),
        CFBoolean::new(true).as_ref(),
    ];
    let desc = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    let mut id: AudioObjectID = 0;
    // SAFETY: a valid description dictionary and out pointer.
    check(unsafe { AudioHardwareCreateAggregateDevice(desc.as_opaque(), NonNull::from(&mut id)) })
        .map_err(|e| format!("Core Audio refused the capture device ({e})"))?;
    Ok(AggregateDevice { id })
}

/// What the tap callback touches.
struct TapState {
    feed: FeedProducer,
    stereo: Vec<f32>,
}

impl TapState {
    /// One cycle: the tap's stream is the aggregate's last input buffer (taps follow the
    /// sub-devices). Real-time safe.
    fn process(&mut self, input: &AudioBufferList) {
        // SAFETY: Core Audio passes `mNumberBuffers` buffers inline after the header.
        let ins = unsafe { buffers(input) };
        let Some(b) = ins.last() else { return };
        // SAFETY: an input buffer holds `mDataByteSize` bytes.
        let data = unsafe { samples(b) };
        match b.mNumberChannels {
            2 => self.feed.push(data),
            1 => {
                let frames = data.len().min(MAX_BLOCK);
                let st = &mut self.stereo[..frames * 2];
                for (f, v) in data[..frames].iter().enumerate() {
                    st[f * 2] = *v;
                    st[f * 2 + 1] = *v;
                }
                self.feed.push(st);
            }
            _ => {}
        }
    }
}

unsafe extern "C-unwind" fn tap_proc(
    _device: AudioObjectID,
    _now: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    _output: NonNull<AudioBufferList>,
    _output_time: NonNull<AudioTimeStamp>,
    state: *mut c_void,
) -> i32 {
    // SAFETY: `state` is the TapState box `Capture` owns until after the proc is destroyed.
    unsafe {
        let state = &mut *state.cast::<TapState>();
        #[cfg(feature = "rt-check")]
        assert_no_alloc::assert_no_alloc(|| state.process(input.as_ref()));
        #[cfg(not(feature = "rt-check"))]
        state.process(input.as_ref());
    }
    0
}

/// One application being captured: its tap, the aggregate reading it and the callback.
/// Dropping it stops the callback, then removes the aggregate and the tap.
pub struct Capture {
    proc_id: AudioDeviceIOProcID,
    device: AggregateDevice,
    tap: Tap,
    /// Freed last: the callback used it until `drop` stopped it.
    _state: Box<TapState>,
}

impl Capture {
    /// Taps `objects` (muted on the Mac's outputs when `muted`) into `feed`. `n` tells
    /// aggregates of the same daemon apart.
    pub fn start(
        objects: &[AudioObjectID],
        muted: bool,
        name: &str,
        feed: FeedProducer,
        n: u32,
    ) -> Result<Capture, String> {
        let tap = Tap::create(objects, muted, &format!("Mico: {name}"))?;
        let device = tap_aggregate(&tap, n)?;
        let mut state = Box::new(TapState {
            feed,
            stereo: vec![0.0; MAX_BLOCK * 2],
        });
        let ptr: *mut TapState = &mut *state;
        let mut proc_id: AudioDeviceIOProcID = None;
        // SAFETY: the box outlives the proc (destroyed in `drop` before the box is freed).
        check(unsafe {
            AudioDeviceCreateIOProcID(
                device.id,
                Some(tap_proc),
                ptr.cast(),
                NonNull::from(&mut proc_id),
            )
        })
        .map_err(|e| format!("cannot read the capture device ({e})"))?;
        let capture = Capture {
            proc_id,
            device,
            tap,
            _state: state,
        };
        // SAFETY: a proc created on this device.
        check(unsafe { AudioDeviceStart(capture.device.id, capture.proc_id) })
            .map_err(|e| format!("cannot start the capture device ({e})"))?;
        Ok(capture)
    }
}

impl Capture {
    /// Points the running capture at other processes of the same app; on failure, rebuild
    /// it.
    pub fn update(&self, objects: &[AudioObjectID]) -> Result<(), String> {
        self.tap
            .update(objects)
            .map_err(|e| format!("Core Audio refused the change ({e})"))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: after these return the callback no longer runs; `state` is freed after.
        unsafe {
            AudioDeviceStop(self.device.id, self.proc_id);
            AudioDeviceDestroyIOProcID(self.device.id, self.proc_id);
        }
        // then the fields: the aggregate, the tap, the state
    }
}
