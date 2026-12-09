// The VST3 bindings' enums are signed on Windows and unsigned elsewhere: casts that convert
// here do nothing there.
#![cfg_attr(windows, allow(clippy::unnecessary_cast))]
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::path::Path;
use std::ptr;

use vst3::Steinberg::Vst::{
    AudioBusBuffers, AudioBusBuffers__type0, BusDirections_, BusInfo, BusTypes_, Event,
    Event_::EventTypes_, Event__type0, IAudioProcessor, IAudioProcessorTrait, IComponent,
    IComponentTrait, IEventList, IEventListTrait, IHostApplication, IHostApplicationTrait,
    IParamValueQueue, IParamValueQueueTrait, IParameterChanges, IParameterChangesTrait,
    MediaTypes_, NoteOffEvent, NoteOnEvent, ParamID, ParamValue, ProcessContext, ProcessData,
    ProcessModes_, ProcessSetup, String128, SymbolicSampleSizes_,
};
use vst3::Steinberg::{
    FUnknown, IPluginBaseTrait, IPluginFactory, IPluginFactoryTrait, TUID, kInvalidArgument,
    kNotImplemented, kResultOk, tresult,
};
use vst3::{Class, ComPtr, ComWrapper, Interface};

use super::Module;
use super::controller::{Change, Controller};
use super::state::{Snapshot, Stream};
use crate::effect::{Effect, MAX_BLOCK, MainThreadHandle, SAMPLE_RATE};
use mico_ipc::PluginInfo;

const BLOCK: usize = 256;
/// The transport state every block reports: playing, with every time field valid.
#[allow(clippy::unnecessary_cast)] // see the top of the file
fn playing_state() -> u32 {
    use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::*;
    (kPlaying
        | kContTimeValid
        | kProjectTimeMusicValid
        | kBarPositionValid
        | kTempoValid
        | kTimeSigValid) as u32
}

/// Mico has no transport controls. Give tempo-synced plugins a continuous clock
/// in the audio they process, with the tempo and meter set in Mico (the same for every
/// instance).
fn process_context(frame: i64) -> ProcessContext {
    let pos = crate::transport::at(frame);
    // SAFETY: The binding is a C struct of numeric fields. Zero represents an
    // unset value for the optional fields whose validity flags are omitted.
    let mut context: ProcessContext = unsafe { std::mem::zeroed() };
    context.state = playing_state();
    context.sampleRate = f64::from(SAMPLE_RATE);
    context.projectTimeSamples = frame;
    context.continousTimeSamples = frame;
    context.projectTimeMusic = pos.beats;
    context.barPositionMusic = pos.bar_start;
    context.tempo = pos.bpm;
    context.timeSigNumerator = i32::from(pos.beats_per_bar);
    context.timeSigDenominator = i32::from(pos.beat_unit);
    context
}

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

struct Events(RefCell<Vec<Event>>);

impl Class for Events {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for Events {
    unsafe fn getEventCount(&self) -> i32 {
        self.0.borrow().len() as i32
    }

    unsafe fn getEvent(&self, index: i32, event: *mut Event) -> tresult {
        match self.0.borrow().get(index as usize) {
            Some(&value) if !event.is_null() => {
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

const MAX_CHANGES: usize = 128;

struct InputChanges {
    queues: Vec<(ComWrapper<Point>, ComPtr<IParamValueQueue>)>,
    used: Cell<usize>,
}

impl InputChanges {
    fn new() -> Self {
        let queues = (0..MAX_CHANGES)
            .map(|_| {
                let queue = ComWrapper::new(Point(Cell::new((0, 0.0))));
                let pointer = queue.to_com_ptr::<IParamValueQueue>().unwrap();
                (queue, pointer)
            })
            .collect();
        Self {
            queues,
            used: Cell::new(0),
        }
    }
    fn fill(&self, rx: &mut rtrb::Consumer<Change>, pending: &mut [Option<f64>], ids: &[ParamID]) {
        let mut used = 0;
        let from_editor = std::iter::from_fn(|| rx.pop().ok()).take(MAX_CHANGES / 2);
        let from_host = pending
            .iter_mut()
            .zip(ids)
            .filter_map(|(value, id)| value.take().map(|value| (*id, value)));
        for (id, value) in from_editor.chain(from_host).take(MAX_CHANGES) {
            let next = self.queues[..used]
                .iter()
                .position(|(p, _)| p.0.get().0 == id);
            let index = next.unwrap_or(used);
            self.queues[index].0.0.set((id, value));
            if next.is_none() {
                used += 1;
            }
        }
        self.used.set(used);
    }
}

impl Class for InputChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for InputChanges {
    unsafe fn getParameterCount(&self) -> i32 {
        self.used.get() as i32
    }
    unsafe fn getParameterData(&self, index: i32) -> *mut IParamValueQueue {
        self.queues[..self.used.get()]
            .get(index as usize)
            .map_or(ptr::null_mut(), |(_, pointer)| pointer.as_ptr())
    }
    unsafe fn addParameterData(
        &self,
        _id: *const ParamID,
        _index: *mut i32,
    ) -> *mut IParamValueQueue {
        ptr::null_mut()
    }
}

struct Point(Cell<Change>);

impl Class for Point {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Point {
    unsafe fn getParameterId(&self) -> ParamID {
        self.0.get().0
    }
    unsafe fn getPointCount(&self) -> i32 {
        1
    }
    unsafe fn getPoint(&self, index: i32, offset: *mut i32, value: *mut ParamValue) -> tresult {
        if index != 0 || offset.is_null() || value.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: Valid writable outputs supplied by the VST3 processor.
        unsafe {
            offset.write(0);
            value.write(self.0.get().1);
        }
        kResultOk
    }
    unsafe fn addPoint(&self, _offset: i32, _value: ParamValue, _index: *mut i32) -> tresult {
        kNotImplemented
    }
}

// This host does not currently expose processor meter changes.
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

pub(super) fn check(result: tresult, action: &str) -> Result<(), String> {
    if result == kResultOk {
        Ok(())
    } else {
        Err(format!("VST3 {action} failed (result {result})"))
    }
}

fn note(pitch: u8, velocity: u8) -> Event {
    let (kind, payload) = if velocity != 0 {
        (
            EventTypes_::kNoteOnEvent,
            Event__type0 {
                noteOn: NoteOnEvent {
                    channel: 0,
                    pitch: i16::from(pitch),
                    velocity: f32::from(velocity) / 127.0,
                    tuning: 0.0,
                    length: 0,
                    noteId: i32::from(pitch),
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
                    noteId: i32::from(pitch),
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

impl Component {
    fn open(
        factory: &ComPtr<IPluginFactory>,
        class_id: &TUID,
        host: &ComPtr<IHostApplication>,
    ) -> Result<Self, String> {
        // SAFETY: The caller owns a live factory and retains the host through component teardown.
        unsafe {
            let mut raw = ptr::null_mut();
            check(
                factory.createInstance(
                    class_id.as_ptr(),
                    IComponent::IID.as_ptr().cast(),
                    &mut raw,
                ),
                "create component",
            )?;
            let pointer = ComPtr::<IComponent>::from_raw(raw.cast())
                .ok_or("VST3 factory returned no component")?;
            check(
                pointer.initialize(host.as_ptr().cast::<FUnknown>()),
                "initialize",
            )?;
            Ok(Self {
                pointer,
                active: false,
            })
        }
    }

    fn layout(&self) -> Result<Layout, String> {
        // SAFETY: This component has been initialized and the bus descriptor is writable.
        unsafe {
            let audio = MediaTypes_::kAudio as i32;
            let events = MediaTypes_::kEvent as i32;
            let input = BusDirections_::kInput as i32;
            let output = BusDirections_::kOutput as i32;
            let inputs = self.pointer.getBusCount(audio, input);
            let outputs = self.pointer.getBusCount(audio, output);
            if !(0..=2).contains(&inputs) || outputs != 1 {
                return Err(
                    "requires one audio output and supports one main input plus a sidechain".into(),
                );
            }
            let channels = |direction, index, kind| -> Result<u32, String> {
                let mut bus: BusInfo = std::mem::zeroed();
                check(
                    self.pointer.getBusInfo(audio, direction, index, &mut bus),
                    "read audio bus",
                )?;
                if bus.busType != kind {
                    return Err("unsupported order of main and auxiliary audio buses".into());
                }
                if !(1..=2).contains(&bus.channelCount) {
                    return Err("requires mono or stereo audio buses".into());
                }
                Ok(bus.channelCount as u32)
            };
            let notes = self.pointer.getBusCount(events, input) > 0;
            if inputs == 0 && !notes {
                return Err("requires audio or note input".into());
            }
            Ok(Layout {
                inputs: if inputs == 0 {
                    0
                } else {
                    channels(input, 0, BusTypes_::kMain as i32)?
                },
                sidechain: if inputs < 2 {
                    0
                } else {
                    channels(input, 1, BusTypes_::kAux as i32)?
                },
                outputs: channels(output, 0, BusTypes_::kMain as i32)?,
                notes,
            })
        }
    }
}

pub(super) struct Layout {
    pub inputs: u32,
    pub sidechain: u32,
    pub outputs: u32,
    pub notes: bool,
}

pub(super) fn probe(factory: &ComPtr<IPluginFactory>, id: &TUID) -> Result<Layout, String> {
    let host = ComWrapper::new(Host)
        .to_com_ptr::<IHostApplication>()
        .unwrap();
    let component = Component::open(factory, id, &host)?;
    component.layout()
}

pub(crate) struct Vst3Plugin {
    // Dropped before its component if the instance never enters the live bridge.
    controller: Option<Controller>,
    changes: ComWrapper<InputChanges>,
    edits: rtrb::Consumer<Change>,
    info: PluginInfo,
    processor: ComPtr<IAudioProcessor>,
    _component: Component,
    _host: ComPtr<IHostApplication>,
    parameter_input: ComPtr<IParameterChanges>,
    parameter_output: ComPtr<IParameterChanges>,
    event_list: ComPtr<IEventList>,
    events: ComWrapper<Events>,
    pending: [Option<u8>; 128],
    param_ids: Vec<ParamID>,
    param_values: Vec<f32>,
    pending_params: Vec<Option<f64>>,
    restored: bool,
    input: [crate::effect::ChannelBuffers; 2],
    processing: bool,
    frames_processed: i64,
    latency: u32,
    _module: Module,
}

// SAFETY: The event list's interior storage is touched exclusively by the audio
// thread and synchronous process callbacks on that thread. Creation and teardown
// happen on the host's main thread, outside the lifetime of audio processing.
unsafe impl Send for Vst3Plugin {}

impl Vst3Plugin {
    pub(crate) fn restored_state(&self) -> bool {
        self.restored
    }

    pub(crate) fn load(
        path: &Path,
        reference: &str,
        state_path: Option<std::path::PathBuf>,
    ) -> Result<Self, String> {
        let module = Module::open(path)?;
        // SAFETY: The factory pointer is acquired from the live module and does not outlive it.
        let factory = unsafe { module.factory()? };
        let (mut info, class_id) = super::classes(&factory, path)
            .into_iter()
            .find(|(info, _)| info.reference == reference)
            .ok_or_else(|| format!("VST3 class '{reference}' not found in {}", path.display()))?;
        let host = ComWrapper::new(Host)
            .to_com_ptr::<IHostApplication>()
            .unwrap();
        let mut component = Component::open(&factory, &class_id, &host)?;
        let saved = state_path
            .as_deref()
            .and_then(|path| match Snapshot::read(path) {
                Ok(saved) => Some(saved),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    eprintln!("mico-fx-host: {}: {error}", path.display());
                    None
                }
            });
        let restored = saved.as_ref().is_some_and(|saved| {
            let stream = Stream::new(saved.component.clone());
            let stream = Stream::interface(&stream);
            // SAFETY: Component is initialized, still inactive, and the stream lives for the call.
            let result = unsafe { component.pointer.setState(stream.as_ptr()) };
            if result != kResultOk {
                eprintln!(
                    "mico-fx-host: {} rejected saved VST3 processor state ({result})",
                    info.name
                );
            }
            result == kResultOk
        });
        let layout = component.layout()?;
        info.audio_inputs = layout.inputs;
        info.sidechain_inputs = layout.sidechain;
        info.audio_outputs = layout.outputs;
        info.note_input = layout.notes;
        let processor = component
            .pointer
            .cast::<IAudioProcessor>()
            .ok_or("VST3 component has no audio processor")?;
        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: MAX_BLOCK as i32,
            sampleRate: f64::from(SAMPLE_RATE),
        };
        // SAFETY: The processor and component are valid and this is their main thread.
        let latency = unsafe {
            check(processor.setupProcessing(&mut setup), "configure processor")?;
            check(
                component.pointer.activateBus(
                    MediaTypes_::kAudio as i32,
                    BusDirections_::kOutput as i32,
                    0,
                    1,
                ),
                "activate audio output",
            )?;
            for (media, index, active) in [
                (MediaTypes_::kAudio, 0, layout.inputs != 0),
                (MediaTypes_::kAudio, 1, layout.sidechain != 0),
                (MediaTypes_::kEvent, 0, layout.notes),
            ] {
                if active {
                    check(
                        component.pointer.activateBus(
                            media as i32,
                            BusDirections_::kInput as i32,
                            index,
                            1,
                        ),
                        "activate input bus",
                    )?;
                }
            }
            check(component.pointer.setActive(1), "activate component")?;
            component.active = true;
            processor.getLatencySamples()
        };
        let changes = ComWrapper::new(InputChanges::new());
        let parameter_input = changes.to_com_ptr::<IParameterChanges>().unwrap();
        let (edit_tx, edits) = rtrb::RingBuffer::new(512);
        let mut controller =
            Controller::load(&factory, &component.pointer, &host, edit_tx, &info.name).ok();
        if let Some(controller) = &mut controller {
            controller.configure_state(state_path, saved.filter(|_| restored));
        }
        info.native_editor = controller.is_some();
        let (parameters, param_values): (Vec<_>, Vec<_>) = controller
            .as_ref()
            .map(Controller::parameters)
            .unwrap_or_default()
            .into_iter()
            .unzip();
        let param_ids = parameters
            .iter()
            .map(|p| p.key.parse().expect("VST3 parameter ID"))
            .collect();
        let pending_params = vec![None; parameters.len()];
        info.params = parameters;
        let parameter_output = ComWrapper::new(ParameterChanges {
            discard: ComWrapper::new(DiscardPoints).to_com_ptr::<IParamValueQueue>(),
        })
        .to_com_ptr::<IParameterChanges>()
        .unwrap();
        let events = ComWrapper::new(Events(RefCell::new(Vec::with_capacity(128))));
        let event_list = events.to_com_ptr::<IEventList>().unwrap();
        drop(factory);
        Ok(Self {
            controller,
            changes,
            edits,
            info,
            processor,
            _component: component,
            _host: host,
            parameter_input,
            parameter_output,
            event_list,
            events,
            pending: [None; 128],
            param_ids,
            param_values,
            pending_params,
            restored,
            input: [layout.inputs, layout.sidechain]
                .map(|n| crate::effect::ChannelBuffers::new(n as usize, 0)),
            processing: false,
            frames_processed: 0,
            latency,
            _module: module,
        })
    }

    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2]) -> tresult {
        self.process_buses(input, None, output)
    }

    fn process_buses(
        &mut self,
        input: [&[f32]; 2],
        sidechain: Option<[&[f32]; 2]>,
        [left, right]: [&mut [f32]; 2],
    ) -> tresult {
        left.fill(0.0);
        right.fill(0.0);
        if left.is_empty() {
            return kResultOk;
        }
        let mut context = process_context(self.frames_processed);
        {
            let mut events = self.events.0.borrow_mut();
            events.clear();
            for (pitch, pending) in self.pending.iter_mut().enumerate() {
                if let Some(velocity) = pending.take() {
                    let mut event = note(pitch as u8, velocity);
                    event.ppqPosition = context.projectTimeMusic;
                    events.push(event);
                }
            }
        }
        let mut channels = [left.as_mut_ptr(), right.as_mut_ptr()];
        let mut outputs = AudioBusBuffers {
            numChannels: self.info.audio_outputs as i32,
            silenceFlags: 0,
            __field0: AudioBusBuffers__type0 {
                channelBuffers32: channels.as_mut_ptr(),
            },
        };
        self.changes
            .fill(&mut self.edits, &mut self.pending_params, &self.param_ids);
        self.input[0].load(input);
        if let Some(sidechain) = sidechain {
            self.input[1].load(sidechain);
        } else {
            for samples in &mut self.input[1].inputs {
                samples[..left.len()].fill(0.0);
            }
        }
        let mut pointers = [[ptr::null_mut(); 2]; 2];
        let mut inputs = std::array::from_fn::<_, 2, _>(|i| {
            let channels = &mut self.input[i].inputs;
            for (pointer, samples) in pointers[i].iter_mut().zip(channels.iter_mut()) {
                *pointer = samples.as_mut_ptr();
            }
            AudioBusBuffers {
                numChannels: channels.len() as i32,
                silenceFlags: 0,
                __field0: AudioBusBuffers__type0 {
                    channelBuffers32: pointers[i].as_mut_ptr(),
                },
            }
        });
        let mut data = ProcessData {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            numSamples: left.len() as i32,
            numInputs: i32::from(self.info.audio_inputs > 0)
                + i32::from(self.info.sidechain_inputs > 0),
            numOutputs: 1,
            inputs: if self.info.audio_inputs > 0 {
                inputs.as_mut_ptr()
            } else {
                ptr::null_mut()
            },
            outputs: &mut outputs,
            inputParameterChanges: self.parameter_input.as_ptr(),
            outputParameterChanges: self.parameter_output.as_ptr(),
            inputEvents: if self.info.note_input {
                self.event_list.as_ptr()
            } else {
                ptr::null_mut()
            },
            outputEvents: ptr::null_mut(),
            processContext: &mut context,
        };
        // SAFETY: The active processor is called by one audio thread. All buffers
        // and interface pointers stay live during the synchronous call.
        let result = unsafe {
            if !self.processing {
                self.processor.setProcessing(1);
                self.processing = true;
            }
            self.processor.process(&mut data)
        };
        self.frames_processed = self.frames_processed.saturating_add(left.len() as i64);
        if result != kResultOk {
            left.fill(0.0);
            right.fill(0.0);
        } else if self.info.audio_outputs == 1 {
            right.copy_from_slice(left);
        }
        result
    }
}

impl Effect for Vst3Plugin {
    fn take_main_thread_handle(&mut self) -> Option<Box<dyn MainThreadHandle>> {
        self.controller
            .take()
            .map(|controller| Box::new(controller) as Box<dyn MainThreadHandle>)
    }

    fn info(&self) -> &PluginInfo {
        &self.info
    }
    fn values(&self) -> Vec<f32> {
        self.param_values.clone()
    }
    fn latency(&self) -> u32 {
        self.latency
    }
    fn set_param(&mut self, index: usize, value: f32) {
        if let Some(pending) = self.pending_params.get_mut(index) {
            let value = value.clamp(0.0, 1.0);
            *pending = Some(f64::from(value));
            self.param_values[index] = value;
        }
    }
    fn play_note(&mut self, pitch: u8, velocity: u8) {
        if let Some(pending) = self.pending.get_mut(usize::from(pitch)) {
            *pending = Some(velocity.min(127));
        }
    }
    fn release_notes(&mut self) {
        self.pending.fill(Some(0));
    }
    fn process_stereo(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], _meters: &mut [f32]) {
        self.process_block(input, output);
    }
    fn process_with_sidechain(
        &mut self,
        input: [&[f32]; 2],
        sidechain: Option<[&[f32]; 2]>,
        output: [&mut [f32]; 2],
        _meters: &mut [f32],
    ) {
        self.process_buses(input, sidechain, output);
    }

    fn stop(&mut self) {
        if self.processing {
            // SAFETY: Called on the processing thread before the component is deactivated.
            unsafe { self.processor.setProcessing(0) };
            self.processing = false;
        }
    }
}

/// Exercises the same processor used in live routing without opening any audio devices.
pub fn render_note(path: &Path, reference: &str, pitch: u8) -> Result<Vec<[f32; 2]>, String> {
    let mut instrument = Vst3Plugin::load(path, reference, None)?;
    if !instrument.info.note_input {
        return Err("plugin has no note input".into());
    }
    let silence = [0.0; BLOCK];
    let mut samples = Vec::with_capacity(SAMPLE_RATE as usize);
    let mut left = [0.0; BLOCK];
    let mut right = [0.0; BLOCK];
    let result = (|| {
        for offset in (0..SAMPLE_RATE as usize).step_by(BLOCK) {
            match offset {
                0 => instrument.play_note(pitch, 102),
                24_064 => instrument.play_note(pitch, 0),
                _ => {}
            }
            let n = (SAMPLE_RATE as usize - offset).min(BLOCK);
            check(
                instrument.process_block([&silence[..n]; 2], [&mut left[..n], &mut right[..n]]),
                "process audio",
            )?;
            samples.extend((0..n).map(|i| [left[i], right[i]]));
        }
        Ok(samples)
    })();
    instrument.stop();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_clock_advances_in_quarter_notes_and_bars() {
        let context = process_context(i64::from(SAMPLE_RATE) * 5 / 2);
        assert_eq!(context.tempo, 120.0);
        assert_eq!(context.projectTimeMusic, 5.0);
        assert_eq!(context.barPositionMusic, 4.0);
        assert_eq!(context.projectTimeSamples, 120_000);
        assert_eq!(context.timeSigNumerator, 4);
        assert_eq!(context.timeSigDenominator, 4);
    }

    #[test]
    #[ignore = "requires the native Linux Vital bundle"]
    fn vital_recalls_saved_processor_state() {
        let bundle = std::path::PathBuf::from(
            std::env::var_os("MICO_TEST_VITAL_VST3").expect("set the path to Vital.vst3"),
        );
        let reference = "vst3:56535456697461766974616c00000000";
        let storage = tempfile::tempdir().unwrap();
        let state_path = storage.path().join("vital.state");

        let mut instrument =
            Vst3Plugin::load(&bundle, reference, Some(state_path.clone())).unwrap();
        let volume = instrument
            .info
            .params
            .iter()
            .position(|p| {
                p.name.eq_ignore_ascii_case("volume")
                    || p.name.eq_ignore_ascii_case("master volume")
            })
            .expect("Vital exposes master volume");
        let key = instrument.info.params[volume].key.clone();
        let silence = [0.0; BLOCK];
        let mut left = [0.0; BLOCK];
        let mut right = [0.0; BLOCK];
        let peak = |samples: &[f32]| samples.iter().copied().map(f32::abs).fold(0.0, f32::max);
        let render =
            |plugin: &mut Vst3Plugin, left: &mut [f32; BLOCK], right: &mut [f32; BLOCK]| {
                plugin.play_note(60, 100);
                for _ in 0..24 {
                    check(
                        plugin.process_block([&silence; 2], [left, right]),
                        "render note",
                    )
                    .unwrap();
                }
                peak(left)
            };
        assert!(render(&mut instrument, &mut left, &mut right) > 0.05);
        instrument.set_param(volume, 0.0);
        instrument
            .controller
            .as_mut()
            .unwrap()
            .parameter_changed(&key, 0.0);
        for _ in 0..24 {
            check(
                instrument.process_block([&silence; 2], [&mut left, &mut right]),
                "render muted",
            )
            .unwrap();
        }
        assert!(peak(&left) < 0.001);
        instrument.stop();
        drop(instrument);
        assert!(state_path.is_file(), "controller drop saves the edit");

        let mut reloaded = Vst3Plugin::load(&bundle, reference, Some(state_path)).unwrap();
        assert!(reloaded.restored_state());
        let level = render(&mut reloaded, &mut left, &mut right);
        reloaded.stop();
        assert!(
            level < 0.001,
            "reopened Vital should remain muted, peak {level}"
        );
    }
}
