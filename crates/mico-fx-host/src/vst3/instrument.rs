use std::ffi::c_void;
use std::path::Path;
use std::ptr;

use vst3::Steinberg::Vst::{
    AudioBusBuffers, AudioBusBuffers__type0, BusDirections_, BusInfo, Event, Event_::EventTypes_,
    Event__type0, IAudioProcessor, IAudioProcessorTrait, IComponent, IComponentTrait, IEventList,
    IEventListTrait, IHostApplication, IHostApplicationTrait, IParamValueQueue,
    IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait, MediaTypes_, NoteOffEvent,
    NoteOnEvent, ParamID, ParamValue, ProcessData, ProcessModes_, ProcessSetup, String128,
    SymbolicSampleSizes_,
};
use vst3::Steinberg::{
    FUnknown, IPluginBaseTrait, IPluginFactoryTrait, TUID, kInvalidArgument, kNotImplemented,
    kResultOk, tresult,
};
use vst3::{Class, ComPtr, ComWrapper, Interface};

use super::Module;
use crate::effect::SAMPLE_RATE;

const BLOCK: usize = 256;

struct Host;

impl Class for Host {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for Host {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        let mut value = [0; 128];
        for (dst, src) in value.iter_mut().zip("Mico".encode_utf16()) {
            *dst = src;
        }
        // SAFETY: The SDK supplies writable storage for a String128.
        unsafe { name.write(value) };
        kResultOk
    }

    unsafe fn createInstance(
        &self,
        _cid: *mut TUID,
        _iid: *mut TUID,
        object: *mut *mut c_void,
    ) -> tresult {
        if !object.is_null() {
            // SAFETY: Non-null output slots supplied by the SDK are writable.
            unsafe { object.write(ptr::null_mut()) };
        }
        kNotImplemented
    }
}

struct Events(Option<Event>);

impl Class for Events {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> i32 {
        i32::from(self.0.is_some())
    }

    unsafe fn getEvent(&self, index: i32, event: *mut Event) -> tresult {
        match (index, self.0) {
            (0, Some(value)) if !event.is_null() => {
                // SAFETY: The SDK provides writable storage for the requested event.
                unsafe { event.write(value) };
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn addEvent(&self, _event: *mut Event) -> tresult {
        kNotImplemented
    }
}

// The diagnostic has no automation and does not consume processor meter changes.
struct ParameterChanges {
    discard: Option<ComPtr<IParamValueQueue>>,
}

impl Class for ParameterChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for ParameterChanges {
    unsafe fn getParameterCount(&self) -> i32 {
        0
    }

    unsafe fn getParameterData(&self, _index: i32) -> *mut IParamValueQueue {
        ptr::null_mut()
    }

    unsafe fn addParameterData(
        &self,
        _id: *const ParamID,
        index: *mut i32,
    ) -> *mut IParamValueQueue {
        if let Some(queue) = &self.discard {
            if !index.is_null() {
                // SAFETY: A non-null index pointer supplied by the SDK is writable.
                unsafe { index.write(0) };
            }
            queue.as_ptr()
        } else {
            ptr::null_mut()
        }
    }
}

struct DiscardPoints;

impl Class for DiscardPoints {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for DiscardPoints {
    unsafe fn getParameterId(&self) -> ParamID {
        0
    }

    unsafe fn getPointCount(&self) -> i32 {
        0
    }

    unsafe fn getPoint(&self, _index: i32, _offset: *mut i32, _value: *mut ParamValue) -> tresult {
        kInvalidArgument
    }

    unsafe fn addPoint(&self, _offset: i32, _value: ParamValue, index: *mut i32) -> tresult {
        if !index.is_null() {
            // SAFETY: A non-null index pointer supplied by the SDK is writable.
            unsafe { index.write(0) };
        }
        kResultOk
    }
}

struct Component {
    pointer: ComPtr<IComponent>,
    active: bool,
}

impl Drop for Component {
    fn drop(&mut self) {
        // SAFETY: Drop runs on the thread that initialized the component, after processing.
        unsafe {
            if self.active {
                self.pointer.setActive(0);
            }
            self.pointer.terminate();
        }
    }
}

fn check(result: tresult, action: &str) -> Result<(), String> {
    if result == kResultOk {
        Ok(())
    } else {
        Err(format!("VST3 {action} failed (result {result})"))
    }
}

fn note(pitch: u8, on: bool) -> Event {
    let (kind, payload) = if on {
        (
            EventTypes_::kNoteOnEvent,
            Event__type0 {
                noteOn: NoteOnEvent {
                    channel: 0,
                    pitch: i16::from(pitch),
                    velocity: 0.8,
                    tuning: 0.0,
                    length: 0,
                    noteId: 1,
                },
            },
        )
    } else {
        (
            EventTypes_::kNoteOffEvent,
            Event__type0 {
                noteOff: NoteOffEvent {
                    channel: 0,
                    pitch: i16::from(pitch),
                    velocity: 0.0,
                    tuning: 0.0,
                    noteId: 1,
                },
            },
        )
    };
    Event {
        busIndex: 0,
        sampleOffset: 0,
        ppqPosition: 0.0,
        flags: 0,
        r#type: kind as u16,
        __field0: payload,
    }
}

/// Exercises a VST3 instrument's processor independently of the running audio session.
pub fn render_note(path: &Path, reference: &str, pitch: u8) -> Result<Vec<[f32; 2]>, String> {
    let id = reference
        .strip_prefix("vst3:")
        .filter(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("expected a VST3 reference from --scan")?;
    let mut class_id = [0; 16];
    for (index, byte) in class_id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&id[index * 2..index * 2 + 2], 16)
            .expect("validated hexadecimal ID") as i8;
    }
    let module = Module::open(path)?;
    let host = ComWrapper::new(Host)
        .to_com_ptr::<IHostApplication>()
        .unwrap();
    // SAFETY: All VST3 interface pointers and audio buffers stay valid for their
    // documented lifetimes. The module outlives its factory and component.
    unsafe {
        let factory = module.factory()?;
        let mut raw = ptr::null_mut();
        check(
            factory.createInstance(class_id.as_ptr(), IComponent::IID.as_ptr().cast(), &mut raw),
            "create component",
        )?;
        let pointer = ComPtr::<IComponent>::from_raw(raw.cast())
            .ok_or("VST3 factory returned no component")?;
        check(
            pointer.initialize(host.as_ptr().cast::<FUnknown>()),
            "initialize",
        )?;
        let mut component = Component {
            pointer,
            active: false,
        };
        let processor = component
            .pointer
            .cast::<IAudioProcessor>()
            .ok_or("VST3 component has no audio processor")?;
        let audio = MediaTypes_::kAudio as i32;
        let events = MediaTypes_::kEvent as i32;
        let input = BusDirections_::kInput as i32;
        let output = BusDirections_::kOutput as i32;
        if component.pointer.getBusCount(audio, input) != 0
            || component.pointer.getBusCount(audio, output) != 1
            || component.pointer.getBusCount(events, input) < 1
        {
            return Err(
                "expected a VST3 instrument with a note input and one audio output bus".into(),
            );
        }
        let mut bus: BusInfo = std::mem::zeroed();
        check(
            component.pointer.getBusInfo(audio, output, 0, &mut bus),
            "read output bus",
        )?;
        if !(1..=2).contains(&bus.channelCount) {
            return Err("expected a mono or stereo instrument output".into());
        }
        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: BLOCK as i32,
            sampleRate: f64::from(SAMPLE_RATE),
        };
        check(processor.setupProcessing(&mut setup), "configure processor")?;
        check(
            component.pointer.activateBus(audio, output, 0, 1),
            "activate audio output",
        )?;
        check(
            component.pointer.activateBus(events, input, 0, 1),
            "activate note input",
        )?;
        check(component.pointer.setActive(1), "activate component")?;
        component.active = true;
        // Some processors treat setProcessing as an optional notification.
        processor.setProcessing(1);
        let parameter_input = ComWrapper::new(ParameterChanges { discard: None })
            .to_com_ptr::<IParameterChanges>()
            .unwrap();
        let parameter_output = ComWrapper::new(ParameterChanges {
            discard: ComWrapper::new(DiscardPoints).to_com_ptr::<IParamValueQueue>(),
        })
        .to_com_ptr::<IParameterChanges>()
        .unwrap();
        let mut samples = Vec::with_capacity(SAMPLE_RATE as usize);
        let result = (|| {
            let mut left = [0.0; BLOCK];
            let mut right = [0.0; BLOCK];
            let mono = bus.channelCount == 1;
            for offset in (0..SAMPLE_RATE as usize).step_by(BLOCK) {
                left.fill(0.0);
                right.fill(0.0);
                let mut channels = [left.as_mut_ptr(), right.as_mut_ptr()];
                let mut outputs = AudioBusBuffers {
                    numChannels: bus.channelCount,
                    silenceFlags: 0,
                    __field0: AudioBusBuffers__type0 {
                        channelBuffers32: channels.as_mut_ptr(),
                    },
                };
                let event = match offset {
                    0 => Some(note(pitch, true)),
                    24_064 => Some(note(pitch, false)),
                    _ => None,
                };
                let events = ComWrapper::new(Events(event))
                    .to_com_ptr::<IEventList>()
                    .unwrap();
                let n = (SAMPLE_RATE as usize - offset).min(BLOCK);
                let mut data = ProcessData {
                    processMode: setup.processMode,
                    symbolicSampleSize: setup.symbolicSampleSize,
                    numSamples: n as i32,
                    numInputs: 0,
                    numOutputs: 1,
                    inputs: ptr::null_mut(),
                    outputs: &mut outputs,
                    inputParameterChanges: parameter_input.as_ptr(),
                    outputParameterChanges: parameter_output.as_ptr(),
                    inputEvents: events.as_ptr(),
                    outputEvents: ptr::null_mut(),
                    processContext: ptr::null_mut(),
                };
                check(processor.process(&mut data), "process audio")?;
                samples.extend((0..n).map(|i| [left[i], if mono { left[i] } else { right[i] }]));
            }
            Ok(samples)
        })();
        processor.setProcessing(0);
        result
    }
}
