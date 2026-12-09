//! Creation of the three PipeWire streams.

use std::cell::RefCell;
use std::rc::Weak;

use mico_backend::jitter::FeedProducer;
use mico_backend::rt::{CaptureSide, MonitorSide, TickSide};
use mico_backend::{BackendConfig, INSTANCE_PROP, PID_PROP};
use mico_core::ENGINE_RATE;
use pipewire as pw;
use pw::properties::PropertiesBox;
use pw::spa;
use pw::spa::pod::Pod;
use pw::stream::{StreamFlags, StreamListener, StreamRc, StreamState};

use crate::format::f32_format;
use crate::graph::Graph;

pub const APP_NAME: &str = "Mico the Micophone";
pub const CAPTURE_NODE: &str = "mico_capture";
pub const MONITOR_NODE: &str = "mico_monitor";
const APPLICATION_NODE: &str = "mico_application_capture";
/// The silent output that applications playing only into Mico are moved to.
pub const APP_SINK_NODE: &str = "mico_app_sink";

/// Runs a real-time callback body; with the `rt-check` feature any allocation aborts.
#[inline(always)]
fn rt<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(feature = "rt-check")]
    {
        assert_no_alloc::assert_no_alloc(f)
    }
    #[cfg(not(feature = "rt-check"))]
    {
        f()
    }
}

/// Frames handled per stack chunk when a buffer is not f32-aligned.
const FALLBACK_CHUNK: usize = 256;

/// A stream together with its listener (which owns the callback's state).
/// Field order matters: the stream is destroyed before its listener is removed.
pub struct OwnedStream<D: 'static> {
    pub stream: StreamRc,
    _listener: StreamListener<D>,
}

impl<D> OwnedStream<D> {
    pub fn node_id(&self) -> u32 {
        self.stream.node_id()
    }
}

pub(crate) fn group(cfg: &BackendConfig) -> String {
    format!("mico.engine.{}", cfg.instance)
}

fn common_props(cfg: &BackendConfig) -> PropertiesBox {
    let mut p = PropertiesBox::new();
    p.insert(*pw::keys::MEDIA_TYPE, "Audio");
    p.insert(*pw::keys::APP_NAME, APP_NAME);
    p.insert("application.id", "site.paoloose.apps.mico");
    p.insert(
        *pw::keys::NODE_LATENCY,
        format!("{}/{}", cfg.latency_frames, ENGINE_RATE),
    );
    p.insert("node.group", group(cfg));
    p.insert("node.link-group", group(cfg));
    p.insert(INSTANCE_PROP, cfg.instance.as_str());
    p.insert(PID_PROP, std::process::id().to_string());
    p
}

fn connect(stream: &StreamRc, dir: spa::utils::Direction, channels: u32) -> Result<(), pw::Error> {
    let fmt = f32_format(ENGINE_RATE, channels);
    let pod = Pod::from_bytes(&fmt).expect("valid pod");
    stream.connect(
        dir,
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut [pod],
    )
}

fn capture_samples(s: &pw::stream::Stream, channels: usize, mut push: impl FnMut(&[f32])) {
    rt(|| {
        let Some(mut buf) = s.dequeue_buffer() else {
            return;
        };
        let Some(d) = buf.datas_mut().first_mut() else {
            return;
        };
        let off = d.chunk().offset() as usize;
        let size = d.chunk().size() as usize;
        let Some(bytes) = d.data() else { return };
        let end = off.saturating_add(size).min(bytes.len());
        let bytes = &bytes[off.min(end)..end];
        match bytemuck::try_cast_slice::<u8, f32>(bytes) {
            Ok(samples) => push(samples),
            Err(_) => {
                let mut tmp = [0.0f32; FALLBACK_CHUNK * 2];
                for chunk in bytes.chunks(FALLBACK_CHUNK * 2 * 4) {
                    let n = chunk.len() / 4 / channels * channels;
                    for (v, b) in tmp.iter_mut().zip(chunk.chunks_exact(4)).take(n) {
                        *v = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                    }
                    push(&tmp[..n]);
                }
            }
        }
    });
}

/// Publishes the virtual microphone. Its process callback is the engine tick.
pub fn create_source(
    core: &pw::core::CoreRc,
    cfg: &BackendConfig,
    tick: TickSide,
    graph: Weak<RefCell<Graph>>,
) -> Result<OwnedStream<TickSide>, pw::Error> {
    let mut p = common_props(cfg);
    p.insert(*pw::keys::MEDIA_CLASS, "Audio/Source");
    p.insert(*pw::keys::NODE_NAME, cfg.node_name.as_str());
    p.insert(*pw::keys::NODE_DESCRIPTION, cfg.description.as_str());
    p.insert("node.nick", cfg.description.as_str());
    p.insert(*pw::keys::MEDIA_NAME, cfg.description.as_str());
    p.insert("device.icon-name", "audio-input-microphone");
    // Keep running without consumers so the monitor (clip preview) always works.
    p.insert("node.always-process", "true");
    // Low priority: never become the default input unless the user asks for it.
    p.insert(
        "priority.session",
        if cfg.make_default { "3000" } else { "1" },
    );
    p.insert("priority.driver", "1");

    let stream = StreamRc::new(core.clone(), &cfg.description, p)?;
    let fallback_frames = cfg.latency_frames as usize;
    let listener = stream
        .add_local_listener_with_user_data(tick)
        .process(move |s, tick| {
            rt(|| {
                let Some(mut buf) = s.dequeue_buffer() else {
                    return;
                };
                let requested = buf.requested() as usize;
                let Some(d) = buf.datas_mut().first_mut() else {
                    return;
                };
                const STRIDE: usize = 2 * 4;
                let n = match d.data() {
                    Some(bytes) => {
                        let max = bytes.len() / STRIDE;
                        let n = if requested > 0 {
                            requested.min(max)
                        } else {
                            fallback_frames.min(max)
                        };
                        let bytes = &mut bytes[..n * STRIDE];
                        match bytemuck::try_cast_slice_mut::<u8, f32>(bytes) {
                            Ok(out) => tick.process_interleaved(out, n),
                            Err(_) => {
                                let mut tmp = [0.0f32; FALLBACK_CHUNK * 2];
                                for chunk in bytes.chunks_mut(FALLBACK_CHUNK * STRIDE) {
                                    let frames = chunk.len() / STRIDE;
                                    tick.process_interleaved(&mut tmp[..frames * 2], frames);
                                    for (b, v) in chunk.chunks_exact_mut(4).zip(&tmp) {
                                        b.copy_from_slice(&v.to_le_bytes());
                                    }
                                }
                            }
                        }
                        n
                    }
                    None => 0,
                };
                let chunk = d.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = STRIDE as i32;
                *chunk.size_mut() = (n * STRIDE) as u32;
            })
        })
        .state_changed(move |s, _tick, _old, new| {
            if let Some(g) = graph.upgrade() {
                // The node id is known once the stream reaches Paused.
                if matches!(new, StreamState::Paused | StreamState::Streaming) {
                    g.borrow_mut().set_source_node(s.node_id());
                }
                if let StreamState::Error(e) = new {
                    tracing::error!(error = %e, "virtual microphone stream failed");
                }
            }
        })
        .register()?;
    connect(&stream, spa::utils::Direction::Output, 2)?;
    Ok(OwnedStream {
        stream,
        _listener: listener,
    })
}

/// Captures the real microphone `target` (a `node.name`).
pub fn create_capture(
    core: &pw::core::CoreRc,
    cfg: &BackendConfig,
    target: &str,
    side: CaptureSide,
) -> Result<OwnedStream<CaptureSide>, pw::Error> {
    let channels = side.wanted_channels();
    let mut p = common_props(cfg);
    p.insert(*pw::keys::MEDIA_CATEGORY, "Capture");
    p.insert(*pw::keys::NODE_NAME, CAPTURE_NODE);
    p.insert(*pw::keys::NODE_DESCRIPTION, "Mico microphone input");
    p.insert(*pw::keys::MEDIA_NAME, "Microphone input");
    p.insert("target.object", target);
    p.insert("node.target", target);
    // Never move to another device (it could be the default = our own virtual mic).
    p.insert("node.dont-reconnect", "true");
    p.insert("node.dont-fallback", "true");
    p.insert("node.dont-move", "true");
    p.insert("stream.dont-remix", "false");

    let stream = StreamRc::new(core.clone(), "Mico microphone input", p)?;
    let listener = stream
        .add_local_listener_with_user_data(side)
        .process(move |s, side| {
            capture_samples(s, channels, |samples| {
                side.push_interleaved(samples, channels)
            })
        })
        .register()?;
    connect(&stream, spa::utils::Direction::Input, channels as u32)?;
    Ok(OwnedStream {
        stream,
        _listener: listener,
    })
}

/// Creates an unlinked stereo capture stream. Its ports are linked directly to the selected
/// playback stream, leaving the application's existing output connections in place.
pub fn create_application_capture(
    core: &pw::core::CoreRc,
    cfg: &BackendConfig,
    side: FeedProducer,
) -> Result<OwnedStream<FeedProducer>, pw::Error> {
    let mut p = common_props(cfg);
    p.insert(*pw::keys::MEDIA_CATEGORY, "Capture");
    p.insert(*pw::keys::NODE_NAME, APPLICATION_NODE);
    p.insert(*pw::keys::MEDIA_NAME, "Application audio");
    p.insert("node.autoconnect", "false");
    p.insert("node.dont-reconnect", "true");
    let stream = StreamRc::new(core.clone(), "Mico application capture", p)?;
    let listener = stream
        .add_local_listener_with_user_data(side)
        .process(|s, side| {
            capture_samples(s, 2, |samples| {
                side.push(samples);
            })
        })
        .register()?;
    let format = f32_format(ENGINE_RATE, 2);
    stream.connect(
        spa::utils::Direction::Input,
        None,
        StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS | StreamFlags::DONT_RECONNECT,
        &mut [Pod::from_bytes(&format).expect("valid pod")],
    )?;
    Ok(OwnedStream {
        stream,
        _listener: listener,
    })
}

/// Plays the monitor mix to `target` (a sink `node.name`), or follows the default output.
pub fn create_monitor(
    core: &pw::core::CoreRc,
    cfg: &BackendConfig,
    target: Option<&str>,
    side: MonitorSide,
) -> Result<OwnedStream<MonitorSide>, pw::Error> {
    let mut p = common_props(cfg);
    p.insert(*pw::keys::MEDIA_CATEGORY, "Playback");
    p.insert(*pw::keys::MEDIA_ROLE, "Game");
    p.insert(*pw::keys::NODE_NAME, MONITOR_NODE);
    p.insert(*pw::keys::NODE_DESCRIPTION, "Mico monitor");
    p.insert(*pw::keys::MEDIA_NAME, "Soundboard monitor");
    if let Some(t) = target {
        p.insert("target.object", t);
        p.insert("node.target", t);
        p.insert("node.dont-fallback", "true");
        p.insert("node.dont-reconnect", "true");
    }

    let stream = StreamRc::new(core.clone(), "Mico monitor", p)?;
    let fallback_frames = cfg.latency_frames as usize;
    let listener = stream
        .add_local_listener_with_user_data(side)
        .process(move |s, side| {
            rt(|| {
                let Some(mut buf) = s.dequeue_buffer() else {
                    return;
                };
                let requested = buf.requested() as usize;
                let Some(d) = buf.datas_mut().first_mut() else {
                    return;
                };
                const STRIDE: usize = 2 * 4;
                let n = match d.data() {
                    Some(bytes) => {
                        let max = bytes.len() / STRIDE;
                        let n = if requested > 0 {
                            requested.min(max)
                        } else {
                            fallback_frames.min(max)
                        };
                        let bytes = &mut bytes[..n * STRIDE];
                        match bytemuck::try_cast_slice_mut::<u8, f32>(bytes) {
                            Ok(out) => {
                                side.pull_interleaved(out);
                            }
                            Err(_) => {
                                let mut tmp = [0.0f32; FALLBACK_CHUNK * 2];
                                for chunk in bytes.chunks_mut(FALLBACK_CHUNK * STRIDE) {
                                    let samples = chunk.len() / 4;
                                    side.pull_interleaved(&mut tmp[..samples]);
                                    for (b, v) in chunk.chunks_exact_mut(4).zip(&tmp) {
                                        b.copy_from_slice(&v.to_le_bytes());
                                    }
                                }
                            }
                        }
                        n
                    }
                    None => 0,
                };
                let chunk = d.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = STRIDE as i32;
                *chunk.size_mut() = (n * STRIDE) as u32;
            })
        })
        .register()?;
    connect(&stream, spa::utils::Direction::Output, 2)?;
    Ok(OwnedStream {
        stream,
        _listener: listener,
    })
}
