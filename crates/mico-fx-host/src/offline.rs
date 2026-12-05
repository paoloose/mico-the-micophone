//! `mico-fx-host --process`: runs one plugin over a WAV file with the same code the live chain
//! uses, to check that a plugin works and to measure its latency and CPU cost.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use crate::bridge::load;
use crate::effect::{MAX_BLOCK, SAMPLE_RATE};

/// Reads a 48 kHz WAV as mono (channels are averaged).
pub fn read_mono(path: &Path) -> Result<Vec<f32>, String> {
    let mut r = hound::WavReader::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let spec = r.spec();
    if spec.sample_rate != SAMPLE_RATE {
        return Err(format!(
            "{} is {} Hz; Mico runs plugins at {SAMPLE_RATE} Hz",
            path.display(),
            spec.sample_rate
        ));
    }
    let ch = spec.channels.max(1) as usize;
    let s: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().filter_map(Result::ok).collect(),
        hound::SampleFormat::Int => {
            let scale = (1i64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .filter_map(Result::ok)
                .map(|v| v as f32 / scale)
                .collect()
        }
    };
    Ok(s.chunks(ch)
        .map(|f| f.iter().sum::<f32>() / f.len() as f32)
        .collect())
}

pub fn write_mono(path: &Path, x: &[f32]) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| e.to_string())?;
    for v in x {
        w.write_sample(*v).map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

/// What `process` measured.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Report {
    pub plugin: String,
    pub latency: u32,
    pub block: usize,
    pub seconds: f64,
    /// Processing time / audio duration (lower is better; 1.0 would be just real time).
    pub realtime_factor: f64,
    pub non_finite_samples: usize,
}

/// Runs `reference` over `input` in blocks of `block` samples on a separate thread (as the
/// live chain does: loaded on the main thread, processed on an audio thread).
pub fn process(
    reference: &str,
    path: &str,
    params: &BTreeMap<String, f32>,
    input: &[f32],
    block: usize,
) -> Result<(Vec<f32>, Report), String> {
    let block = block.clamp(1, MAX_BLOCK);
    let mut e = load(reference, path, params)?;
    let name = e.info().name.clone();
    let latency = e.latency();
    let nm = e.info().meters.len();
    let input = input.to_vec();
    let (out, secs, e) = std::thread::scope(|s| {
        s.spawn(move || {
            let mut out = vec![0.0f32; input.len()];
            let mut meters = vec![0.0f32; nm];
            let t = Instant::now();
            for (i, o) in input.chunks(block).zip(out.chunks_mut(block)) {
                e.process(i, o, &mut meters);
            }
            let secs = t.elapsed().as_secs_f64();
            e.stop();
            (out, secs, e)
        })
        .join()
        .map_err(|_| "plugin panicked".to_string())
    })?;
    let latency = latency.max(e.latency());
    drop(e);
    let dur = out.len() as f64 / SAMPLE_RATE as f64;
    let non_finite = out.iter().filter(|v| !v.is_finite()).count();
    Ok((
        out,
        Report {
            plugin: name,
            latency,
            block,
            seconds: dur,
            realtime_factor: secs / dur.max(1e-9),
            non_finite_samples: non_finite,
        },
    ))
}
