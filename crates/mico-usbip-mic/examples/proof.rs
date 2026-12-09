//! Checks on Windows that Mico Mic works through usbip-win2: serves the device with a 750 Hz
//! tone, attaches it with `usbip.exe`, finds the endpoints Windows made, records Mico Mic and
//! plays into Mico App Sink, and reports what it measured. Exits non-zero when a check fails.
//!
//! Needs usbip-win2 installed (`USBIP_EXE` overrides `C:\Program Files\USBip\usbip.exe`) and
//! the Windows Audio service running. Run: `cargo run -p mico-usbip-mic --example proof`.

#[cfg(not(windows))]
fn main() {
    println!("the proof runs on Windows: it attaches the device with usbip-win2");
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match win::run() {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(e) => {
            println!("FAIL: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
mod win {
    use std::process::Command;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use mico_usbip_mic::{BUSID, DEFAULT_PORT, Server, Tone};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
        AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, EDataFlow,
        IAudioCaptureClient, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
        MMDeviceEnumerator, WAVEFORMATEX, eCapture, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STGM_READ,
    };

    const TONE_HZ: f32 = 750.0;
    const TONE_AMPLITUDE: f32 = 0.5;

    type Error = Box<dyn std::error::Error>;

    fn usbip(args: &[&str]) -> Result<String, Error> {
        let exe = std::env::var("USBIP_EXE")
            .unwrap_or_else(|_| r"C:\Program Files\USBip\usbip.exe".into());
        let out = Command::new(&exe).args(args).output()?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        println!("usbip {}: {} {}", args.join(" "), out.status, text.trim());
        if !out.status.success() {
            return Err(format!("usbip {} failed", args[0]).into());
        }
        Ok(text)
    }

    fn endpoints(
        e: &IMMDeviceEnumerator,
        flow: EDataFlow,
    ) -> Result<Vec<(String, IMMDevice)>, Error> {
        let mut v = Vec::new();
        // SAFETY: COM calls on live interfaces, results checked.
        unsafe {
            let all = e.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
            for i in 0..all.GetCount()? {
                let d = all.Item(i)?;
                let name = d
                    .OpenPropertyStore(STGM_READ)?
                    .GetValue(&PKEY_Device_FriendlyName)?
                    .to_string();
                v.push((name, d));
            }
        }
        Ok(v)
    }

    fn float_format() -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        }
    }

    fn client(d: &IMMDevice) -> Result<IAudioClient, Error> {
        let format = float_format();
        // SAFETY: COM calls; the format outlives the call.
        unsafe {
            let c: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
            c.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_000_000, // 100 ms
                0,
                &format,
                None,
            )?;
            Ok(c)
        }
    }

    /// Records `seconds` of stereo float audio.
    fn record(d: &IMMDevice, seconds: f32) -> Result<(Vec<f32>, Duration), Error> {
        let c = client(d)?;
        let mut samples = Vec::new();
        // SAFETY: COM calls; the buffer is read only between GetBuffer and ReleaseBuffer.
        let latency = unsafe {
            let cap: IAudioCaptureClient = c.GetService()?;
            let latency = Duration::from_nanos(c.GetStreamLatency()? as u64 * 100);
            c.Start()?;
            let end = Instant::now() + Duration::from_secs_f32(seconds);
            while Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
                while cap.GetNextPacketSize()? > 0 {
                    let mut data = std::ptr::null_mut();
                    let mut frames = 0;
                    let mut flags = 0;
                    cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let n = frames as usize * 2;
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                        samples.extend(std::iter::repeat_n(0.0, n));
                    } else {
                        samples
                            .extend_from_slice(std::slice::from_raw_parts(data as *const f32, n));
                    }
                    cap.ReleaseBuffer(frames)?;
                }
            }
            c.Stop()?;
            latency
        };
        Ok((samples, latency))
    }

    /// Plays a tone for `seconds`.
    fn play(d: &IMMDevice, seconds: f32) -> Result<(), Error> {
        let c = client(d)?;
        let mut tone = Tone::new(440.0, 0.3);
        // SAFETY: COM calls; the buffer is written only between GetBuffer and ReleaseBuffer.
        unsafe {
            let render: IAudioRenderClient = c.GetService()?;
            let size = c.GetBufferSize()?;
            c.Start()?;
            let end = Instant::now() + Duration::from_secs_f32(seconds);
            while Instant::now() < end {
                let free = size - c.GetCurrentPadding()?;
                if free > 0 {
                    let p = render.GetBuffer(free)?;
                    let out = std::slice::from_raw_parts_mut(p as *mut f32, free as usize * 2);
                    mico_usbip_mic::Source::fill(&mut tone, out);
                    render.ReleaseBuffer(free, 0)?;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            c.Stop()?;
        }
        Ok(())
    }

    /// RMS and frequency (from rising zero crossings) of the left channel.
    fn measure(samples: &[f32]) -> (f32, f32) {
        let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
        if left.is_empty() {
            return (0.0, 0.0);
        }
        let rms = (left.iter().map(|v| v * v).sum::<f32>() / left.len() as f32).sqrt();
        let rising = left
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        (rms, rising as f32 * 48_000.0 / left.len() as f32)
    }

    pub fn run() -> Result<bool, Error> {
        let server = Server::start(
            ("127.0.0.1", DEFAULT_PORT),
            Box::new(Tone::new(TONE_HZ, TONE_AMPLITUDE)),
        )?;
        let status = server.status().clone();
        println!("serving Mico on {}", server.local_addr());
        let attached = Instant::now();
        usbip(&["attach", "-r", "127.0.0.1", "-b", BUSID])?;

        // SAFETY: COM set up once for this thread.
        let enumerator: IMMDeviceEnumerator = unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?
        };
        let find = |flow| -> Result<Option<IMMDevice>, Error> {
            Ok(endpoints(&enumerator, flow)?
                .into_iter()
                .find(|(n, _)| n.contains("Mico"))
                .map(|(_, d)| d))
        };
        let deadline = Instant::now() + Duration::from_secs(90);
        let (mic, sink) = loop {
            if let (Some(m), Some(s)) = (find(eCapture)?, find(eRender)?) {
                break (m, s);
            }
            if Instant::now() > deadline {
                for (flow, label) in [(eCapture, "capture"), (eRender, "render")] {
                    for (n, _) in endpoints(&enumerator, flow)? {
                        println!("{label} endpoint: {n}");
                    }
                }
                println!(
                    "FAIL: no Mico endpoints after 90 s (connected {})",
                    status.connected.load(Ordering::Relaxed)
                );
                let _ = usbip(&["detach", "--all"]);
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(500));
        };
        println!(
            "endpoints appeared {:.1} s after attaching",
            attached.elapsed().as_secs_f32()
        );
        for (flow, label) in [(eCapture, "capture"), (eRender, "render")] {
            for (n, _) in endpoints(&enumerator, flow)? {
                println!("{label} endpoint: {n}");
            }
        }

        let mic_ok = match record(&mic, 3.0) {
            Ok((samples, latency)) => {
                let settled = &samples[samples.len().min(48_000)..]; // skip the first half second
                let (rms, hz) = measure(settled);
                let expected = TONE_AMPLITUDE / 2f32.sqrt();
                println!(
                    "Mico Mic: {} frames, rms {rms:.4} (sent {expected:.4}), {hz:.1} Hz (sent \
                     {TONE_HZ}), stream latency {latency:?}, {} packets per URB, {} URBs queued, \
                     {} packets sent",
                    samples.len() / 2,
                    status.mic_urb_packets.load(Ordering::Relaxed),
                    status.mic_urbs_queued.load(Ordering::Relaxed),
                    status.mic_packets.load(Ordering::Relaxed),
                );
                rms > expected * 0.5 && (hz - TONE_HZ).abs() < TONE_HZ * 0.02
            }
            Err(e) => {
                println!("Mico Mic: recording failed: {e}");
                false
            }
        };

        let before = status.sink_bytes.load(Ordering::Relaxed);
        let sink_ok = match play(&sink, 2.0) {
            Ok(()) => {
                let sink_bytes = status.sink_bytes.load(Ordering::Relaxed) - before;
                println!("Mico App Sink: took {sink_bytes} bytes in 2 s (about 384000 expected)");
                sink_bytes > 200_000
            }
            Err(e) => {
                println!("Mico App Sink: playing failed: {e}");
                false
            }
        };

        let _ = usbip(&["detach", "--all"]);
        println!("Mico Mic: {}", if mic_ok { "PASS" } else { "FAIL" });
        println!("Mico App Sink: {}", if sink_ok { "PASS" } else { "FAIL" });
        Ok(mic_ok && sink_ok)
    }
}
