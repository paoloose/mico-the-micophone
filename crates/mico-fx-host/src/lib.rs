//! `mico-fx-host`: runs effect plugins (CLAP, LV2, LADSPA) for the Mico daemon in a separate
//! process, so a plugin that crashes or hangs can never take Mico Mic down. See `mico-bridge`
//! for the protocol.

pub mod bridge;
pub mod bundle;
pub mod chain;
pub mod clap;
pub mod effect;
pub mod ladspa;
pub mod lv2;
mod lv2_worker;
pub mod offline;
mod realtime;
pub mod scan;
mod state_file;
pub mod transport;
mod vst3;
#[cfg(windows)]
mod win32_window;
#[cfg(unix)]
mod x11_window;

/// The window a plugin editor embeds into: X11 on Unix, Win32 on Windows.
#[cfg(windows)]
use win32_window as host_window;
#[cfg(unix)]
use x11_window as host_window;

/// Writes a one-second stereo diagnostic recording of a VST3 instrument responding to a note.
pub fn render_vst3_note(
    bundle: &std::path::Path,
    reference: &str,
    pitch: u8,
    output: &std::path::Path,
) -> Result<(), String> {
    let samples = vst3::render_note(bundle, reference, pitch)?;
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: effect::SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(output, spec).map_err(|err| err.to_string())?;
    for sample in samples.into_iter().flatten() {
        writer.write_sample(sample).map_err(|err| err.to_string())?;
    }
    writer.finalize().map_err(|err| err.to_string())
}
