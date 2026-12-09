//! WASAPI streams on their devices' clocks: the microphone (capture) and the headphones
//! (render), each on its own time-critical thread, event-driven, in shared mode at 48 kHz
//! (Windows converts the device's own format). Their feeds to the engine are drift-corrected.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;

use mico_backend::drift::{Drift, Resampler};
use mico_backend::jitter::FeedProducer;
use mico_backend::rt::{CaptureSide, MonitorSide};
use mico_core::ENGINE_RATE;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDCLNT_STREAMOPTIONS, AUDCLNT_STREAMOPTIONS_NONE, AUDCLNT_STREAMOPTIONS_RAW,
    AudioCategory_Other, AudioClientProperties, IAudioCaptureClient, IAudioClient, IAudioClient2,
    IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    AVRT_PRIORITY_HIGH, AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
    AvSetMmThreadPriority, CreateEventW, WaitForSingleObject,
};
use windows::core::{HSTRING, Interface, w};

/// The stream buffer asked of Windows: 20 ms.
pub const BUFFER_100NS: i64 = 200_000;
/// How full the feeds between a device and the engine are kept: 15 ms (the engine takes
/// 5 ms at a time, devices give or take about 10 ms).
const TARGET_FILL: usize = (ENGINE_RATE / 1000 * 15) as usize;
/// The most frames one device packet may hold (Windows gives at most the buffer: 20 ms).
const MAX_PACKET: usize = ENGINE_RATE as usize / 10;

/// This thread in the "Pro Audio" scheduling class while the value lives.
pub struct ProAudio(Option<HANDLE>);

impl ProAudio {
    pub fn enter() -> ProAudio {
        let mut index = 0u32;
        // SAFETY: a valid task name and out pointer; the handle is reverted on drop.
        let h = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }.ok();
        if let Some(h) = h {
            // SAFETY: the handle just returned.
            let _ = unsafe { AvSetMmThreadPriority(h, AVRT_PRIORITY_HIGH) };
        } else {
            tracing::debug!("no Pro Audio scheduling for this thread");
        }
        ProAudio(h)
    }
}

impl Drop for ProAudio {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SAFETY: the handle `enter` got.
            let _ = unsafe { AvRevertMmThreadCharacteristics(h) };
        }
    }
}

/// 1 ms timer resolution while the value lives (sleeps are otherwise 15.6 ms coarse).
pub struct FineTimer;

impl FineTimer {
    pub fn new() -> FineTimer {
        // SAFETY: plain call, undone on drop.
        unsafe { windows::Win32::Media::timeBeginPeriod(1) };
        FineTimer
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        // SAFETY: matches `new`.
        unsafe { windows::Win32::Media::timeEndPeriod(1) };
    }
}

/// COM for this thread while the value lives.
pub struct Com;

impl Com {
    pub fn init() -> Result<Com, String> {
        // SAFETY: once per thread, undone on drop.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|e| format!("COM: {e}"))?;
        Ok(Com)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: matches `init` on the same thread.
        unsafe { CoUninitialize() };
    }
}

/// A WASAPI event, closed on drop.
pub struct Event(HANDLE);

impl Event {
    pub fn new() -> windows::core::Result<Event> {
        // SAFETY: an unnamed auto-reset event.
        Ok(Event(unsafe { CreateEventW(None, false, false, None)? }))
    }

    pub fn handle(&self) -> HANDLE {
        self.0
    }

    /// Waits up to `ms`; true when signalled.
    fn wait(&self, ms: u32) -> bool {
        // SAFETY: a valid event.
        unsafe { WaitForSingleObject(self.0, ms) == WAIT_OBJECT_0 }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: our own handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub fn format(channels: usize) -> WAVEFORMATEX {
    let block = (channels * 4) as u16;
    WAVEFORMATEX {
        wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
        nChannels: channels as u16,
        nSamplesPerSec: ENGINE_RATE,
        nAvgBytesPerSec: ENGINE_RATE * block as u32,
        nBlockAlign: block,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// Opens endpoint `id` for a shared, event-driven stream of `channels` float channels.
fn open(
    id: &str,
    channels: usize,
    options: AUDCLNT_STREAMOPTIONS,
) -> windows::core::Result<(IAudioClient, Event)> {
    let fmt = format(channels);
    // SAFETY: COM calls on this thread's apartment; the format outlives Initialize.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDevice(&HSTRING::from(id))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        if options != AUDCLNT_STREAMOPTIONS_NONE {
            let client2 = client.cast::<IAudioClient2>()?;
            client2.SetClientProperties(&AudioClientProperties {
                cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
                bIsOffload: false.into(),
                eCategory: AudioCategory_Other,
                Options: options,
            })?;
        }
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER_100NS,
            0,
            &fmt,
            None,
        )?;
        let event = Event::new()?;
        client.SetEventHandle(event.0)?;
        Ok((client, event))
    }
}

/// A stream thread. Dropping it stops the stream.
pub struct Stream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Stream {
    /// Starts `body` on a new thread and waits until it reports whether the stream started.
    fn spawn(
        name: &str,
        body: impl FnOnce(&AtomicBool, mpsc::Sender<Result<(), String>>) + Send + 'static,
    ) -> Result<Stream, String> {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name(name.into())
                .spawn(move || body(&stop, tx))
                .map_err(|e| e.to_string())?
        };
        match rx.recv() {
            Ok(Ok(())) => Ok(Stream {
                stop,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("the stream thread ended".into())
            }
        }
    }

    /// The stream stopped by itself (the device went away).
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Where a capture stream's audio goes: a feed to the engine, whose fill drives the drift
/// correction.
pub trait Sink: Send + 'static {
    /// Frames waiting for the engine.
    fn buffered_frames(&self) -> usize;
    /// Pushes interleaved samples. Real-time safe.
    fn push(&mut self, data: &[f32], channels: usize);
}

impl Sink for CaptureSide {
    fn buffered_frames(&self) -> usize {
        CaptureSide::buffered_frames(self)
    }

    fn push(&mut self, data: &[f32], channels: usize) {
        self.push_interleaved(data, channels);
    }
}

/// An application's stereo feed.
impl Sink for FeedProducer {
    fn buffered_frames(&self) -> usize {
        self.buffered() / 2
    }

    fn push(&mut self, data: &[f32], _channels: usize) {
        FeedProducer::push(self, data);
    }
}

/// Records microphone `id` into the engine's mic feed.
pub fn capture(id: &str, side: CaptureSide) -> Result<Stream, String> {
    let id = id.to_string();
    let channels = side.wanted_channels();
    capture_with(
        "mico-mic",
        "microphone",
        move || open(&id, channels, AUDCLNT_STREAMOPTIONS_NONE),
        channels,
        side,
    )
}

/// Records the virtual endpoint through raw WASAPI. The callback receives stereo f32 at
/// the engine rate, before Windows applies stream-level voice processing.
pub fn record_mico_mic(
    duration: std::time::Duration,
    mut write: impl FnMut(&[f32]) -> std::io::Result<()>,
) -> Result<(), String> {
    const CHANNELS: usize = 2;
    let frames = duration.as_secs_f64() * f64::from(ENGINE_RATE);
    // A standard WAV stores the data length in 32 bits. Leave room for the header.
    if !(1.0..=f64::from(u32::MAX / 8 - 64)).contains(&frames) {
        return Err("recording duration is out of range for a WAV file".into());
    }
    let mut remaining = frames.round() as usize;
    let _com = Com::init()?;
    let enumerator = crate::devices::enumerator().map_err(|e| e.to_string())?;
    let snapshot = crate::devices::snapshot(&enumerator);
    let device = snapshot
        .own(crate::plan::Flow::Capture)
        .ok_or("Mico Mic is unavailable. Start Mico and check Windows Sound settings.")?;
    let (client, event) = open(&device.id, CHANNELS, AUDCLNT_STREAMOPTIONS_RAW)
        .map_err(|e| format!("cannot open raw Mico Mic capture: {e}"))?;
    // SAFETY: the shared-mode client was initialized on this COM thread by `open`.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(|e| e.to_string())?;
    let buffer_size = unsafe { client.GetBufferSize() }.map_err(|e| e.to_string())?;
    unsafe { client.Start() }.map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + duration + std::time::Duration::from_secs(5);
    let mut packet = Vec::with_capacity(buffer_size as usize * CHANNELS);
    let result = (|| {
        while remaining > 0 {
            if std::time::Instant::now() >= deadline {
                return Err("Mico Mic stopped delivering audio".into());
            }
            // SAFETY: one client and one capture thread. Copy the samples before releasing the
            // complete packet so a slow WAV write cannot hold the WASAPI buffer.
            unsafe {
                if capture.GetNextPacketSize().map_err(|e| e.to_string())? == 0 {
                    event.wait(100);
                    continue;
                }
                let mut data = std::ptr::null_mut();
                let (mut frames, mut flags) = (0, 0);
                capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                    .map_err(|e| e.to_string())?;
                let count = remaining.min(frames as usize);
                let samples = count * CHANNELS;
                packet.clear();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    packet.resize(samples, 0.0);
                } else {
                    packet
                        .extend_from_slice(std::slice::from_raw_parts(data.cast::<f32>(), samples));
                }
                capture.ReleaseBuffer(frames).map_err(|e| e.to_string())?;
                remaining -= count;
            }
            write(&packet).map_err(|e| e.to_string())?;
        }
        Ok(())
    })();
    // SAFETY: matches the Start above, on the same thread.
    let stopped = unsafe { client.Stop() }.map_err(|e| e.to_string());
    result.and(stopped)
}

/// Runs a capture stream `open` makes (on the stream's thread, with COM up) into `sink`.
pub fn capture_with<S: Sink>(
    name: &str,
    what: &'static str,
    open: impl FnOnce() -> windows::core::Result<(IAudioClient, Event)> + Send + 'static,
    channels: usize,
    sink: S,
) -> Result<Stream, String> {
    Stream::spawn(name, move |stop, started| {
        let _com = match Com::init() {
            Ok(c) => c,
            Err(e) => return drop(started.send(Err(e))),
        };
        let opened = open().and_then(|(client, event)| {
            // SAFETY: the client was initialised by `open`.
            let cap: IAudioCaptureClient = unsafe { client.GetService()? };
            // SAFETY: as above.
            unsafe { client.Start()? };
            Ok((client, event, cap))
        });
        let (client, event, cap) = match opened {
            Ok(o) => o,
            Err(e) => return drop(started.send(Err(format!("cannot open the {what}: {e}")))),
        };
        let _ = started.send(Ok(()));
        let _priority = ProAudio::enter();
        let mut sink = sink;
        let mut drift = Drift::new(TARGET_FILL);
        let mut resampler = Resampler::new(channels);
        let zeros = vec![0.0f32; MAX_PACKET * channels];
        let mut out = Vec::with_capacity((MAX_PACKET + 16) * channels);
        while !stop.load(Ordering::Relaxed) {
            if !event.wait(100) {
                continue;
            }
            let result: windows::core::Result<()> = (|| loop {
                // SAFETY: capture calls on the started client; the buffer is read between
                // GetBuffer and ReleaseBuffer only.
                unsafe {
                    if cap.GetNextPacketSize()? == 0 {
                        return Ok(());
                    }
                    let mut data = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let n = (frames as usize).min(MAX_PACKET);
                    let input: &[f32] =
                        if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                            &zeros[..n * channels]
                        } else {
                            std::slice::from_raw_parts(data as *const f32, n * channels)
                        };
                    let mut push = || {
                        let ratio = drift.update(sink.buffered_frames(), n, ENGINE_RATE);
                        out.clear();
                        resampler.process(input, ratio, |f| out.extend_from_slice(f));
                        sink.push(&out, channels);
                    };
                    #[cfg(feature = "rt-check")]
                    assert_no_alloc::assert_no_alloc(push);
                    #[cfg(not(feature = "rt-check"))]
                    push();
                    cap.ReleaseBuffer(frames)?;
                }
            })();
            if let Err(e) = result {
                tracing::warn!(error = %e, "the {what} stream stopped");
                break;
            }
        }
        // SAFETY: the client this thread started.
        let _ = unsafe { client.Stop() };
    })
}

/// Plays the engine's monitor feed on headphones `id`.
pub fn render(id: &str, side: MonitorSide) -> Result<Stream, String> {
    let id = id.to_string();
    Stream::spawn("mico-monitor", move |stop, started| {
        let _com = match Com::init() {
            Ok(c) => c,
            Err(e) => return drop(started.send(Err(e))),
        };
        let opened = open(&id, 2, AUDCLNT_STREAMOPTIONS_NONE).and_then(|(client, event)| {
            // SAFETY: the client was initialised above.
            let render: IAudioRenderClient = unsafe { client.GetService()? };
            // SAFETY: as above.
            let size = unsafe { client.GetBufferSize()? };
            // SAFETY: as above.
            unsafe { client.Start()? };
            Ok((client, event, render, size))
        });
        let (client, event, render, size) = match opened {
            Ok(o) => o,
            Err(e) => return drop(started.send(Err(format!("cannot open the headphones: {e}")))),
        };
        let _ = started.send(Ok(()));
        let _priority = ProAudio::enter();
        let mut side = side;
        let mut drift = Drift::new(TARGET_FILL);
        let mut resampler = Resampler::new(2);
        let size = size as usize;
        // output waiting to be played, and the engine audio read for it
        let mut pending: Vec<f32> = Vec::with_capacity(4 * (size + 64));
        let mut input = vec![0.0f32; 2 * (size + 64)];
        while !stop.load(Ordering::Relaxed) {
            if !event.wait(100) {
                continue;
            }
            let result: windows::core::Result<()> = (|| {
                // SAFETY: render calls on the started client; the buffer is written between
                // GetBuffer and ReleaseBuffer only.
                unsafe {
                    let free = size - client.GetCurrentPadding()? as usize;
                    if free == 0 {
                        return Ok(());
                    }
                    let mut fill = || {
                        while pending.len() / 2 < free {
                            let ratio = drift.update(side.buffered_frames(), free, ENGINE_RATE);
                            let want = free - pending.len() / 2;
                            let k =
                                ((want as f64 / ratio).ceil() as usize + 1).min(input.len() / 2);
                            side.pull_interleaved(&mut input[..2 * k]);
                            resampler
                                .process(&input[..2 * k], ratio, |f| pending.extend_from_slice(f));
                        }
                    };
                    #[cfg(feature = "rt-check")]
                    assert_no_alloc::assert_no_alloc(&mut fill);
                    #[cfg(not(feature = "rt-check"))]
                    fill();
                    let p = render.GetBuffer(free as u32)?;
                    let dst = std::slice::from_raw_parts_mut(p as *mut f32, 2 * free);
                    dst.copy_from_slice(&pending[..2 * free]);
                    pending.drain(..2 * free);
                    render.ReleaseBuffer(free as u32, 0)?;
                    Ok(())
                }
            })();
            if let Err(e) = result {
                tracing::warn!(error = %e, "the headphones stream stopped");
                break;
            }
        }
        // SAFETY: the client this thread started.
        let _ = unsafe { client.Stop() };
    })
}
