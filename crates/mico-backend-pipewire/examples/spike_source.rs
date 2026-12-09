//! Spike S1: publish an app-owned `Audio/Source` stream ("Mico Spike") that plays a sine.
//!
//! Run, then check `pactl list sources short` and record it with
//! `pw-record --target mico_spike /tmp/spike.wav`.
//!
//! Linux only.

#[cfg(target_os = "linux")]
mod linux {
    use pipewire as pw;
    use pw::{properties::properties, spa};
    use spa::pod::Pod;

    const RATE: u32 = 48_000;
    const CHANNELS: usize = 2;
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    pub fn main() -> Result<(), pw::Error> {
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;

        let stream = pw::stream::StreamBox::new(
            &core,
            "Mico Spike",
            properties! {
                *pw::keys::MEDIA_TYPE => "Audio",
                *pw::keys::MEDIA_CLASS => "Audio/Source",
                *pw::keys::NODE_NAME => "mico_spike",
                *pw::keys::NODE_DESCRIPTION => "Mico Spike",
                *pw::keys::NODE_LATENCY => "256/48000",
                "priority.session" => "1",
                "node.always-process" => "true",
            },
        )?;

        let _listener = stream
            .add_local_listener_with_user_data(0.0f64)
            .process(|stream, phase| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let requested = buffer.requested() as usize;
                let datas = buffer.datas_mut();
                let data = &mut datas[0];
                let stride = 4 * CHANNELS;
                let n = if let Some(slice) = data.data() {
                    let max = slice.len() / stride;
                    let n = if requested > 0 {
                        requested.min(max)
                    } else {
                        max
                    };
                    for i in 0..n {
                        *phase += std::f64::consts::TAU * 440.0 / RATE as f64;
                        if *phase >= std::f64::consts::TAU {
                            *phase -= std::f64::consts::TAU;
                        }
                        let v = (phase.sin() * 0.25) as f32;
                        for c in 0..CHANNELS {
                            let o = i * stride + c * 4;
                            slice[o..o + 4].copy_from_slice(&v.to_le_bytes());
                        }
                    }
                    n
                } else {
                    0
                };
                let chunk = data.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = stride as _;
                *chunk.size_mut() = (stride * n) as _;
            })
            .register()?;

        let mut info = spa::param::audio::AudioInfoRaw::new();
        info.set_format(spa::param::audio::AudioFormat::F32LE);
        info.set_rate(RATE);
        info.set_channels(CHANNELS as u32);
        let mut pos = [0; spa::param::audio::MAX_CHANNELS];
        pos[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
        pos[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
        info.set_position(pos);
        let bytes: Vec<u8> = spa::pod::serialize::PodSerializer::serialize(
            std::io::Cursor::new(Vec::new()),
            &spa::pod::Value::Object(spa::pod::Object {
                type_: spa::sys::SPA_TYPE_OBJECT_Format,
                id: spa::sys::SPA_PARAM_EnumFormat,
                properties: info.into(),
            }),
        )
        .expect("serialize format")
        .0
        .into_inner();
        let mut params = [Pod::from_bytes(&bytes).expect("pod")];

        stream.connect(
            spa::utils::Direction::Output,
            None,
            pw::stream::StreamFlags::AUTOCONNECT
                | pw::stream::StreamFlags::MAP_BUFFERS
                | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )?;
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                eprintln!(
                    "process calls: {}",
                    CALLS.load(std::sync::atomic::Ordering::Relaxed)
                );
            }
        });
        mainloop.run();
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), pipewire::Error> {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {}
