//! WAV helpers.

use std::path::Path;

/// Writes mono f32 at 48 kHz.
pub fn write_mono(path: &Path, samples: &[f32]) -> std::io::Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(std::io::Error::other)?;
    for s in samples {
        w.write_sample(*s).map_err(std::io::Error::other)?;
    }
    w.finalize().map_err(std::io::Error::other)
}

/// Writes mono 16-bit PCM at 48 kHz (what every player reads, Windows' SoundPlayer included).
pub fn write_mono_i16(path: &Path, samples: &[f32]) -> std::io::Result<()> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(std::io::Error::other)?;
    for s in samples {
        let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        w.write_sample(v).map_err(std::io::Error::other)?;
    }
    w.finalize().map_err(std::io::Error::other)
}

/// Reads an f32 (or s16/s32) WAV leniently: data runs to the end of the file even when the
/// header's sizes were never updated. Returns one vector per channel.
pub fn read_planar(path: &Path) -> std::io::Result<Vec<Vec<f32>>> {
    let d = std::fs::read(path)?;
    let bad = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("not a WAV file: {}", path.display()),
        )
    };
    if d.len() < 12 || &d[..4] != b"RIFF" || &d[8..12] != b"WAVE" {
        return Err(bad());
    }
    let mut i = 12;
    let mut fmt: Option<(u16, u16, u16)> = None; // format, channels, bits
    while i + 8 <= d.len() {
        let id = &d[i..i + 4];
        let size = u32::from_le_bytes([d[i + 4], d[i + 5], d[i + 6], d[i + 7]]) as usize;
        if id == b"fmt " && i + 24 <= d.len() {
            let f = u16::from_le_bytes([d[i + 8], d[i + 9]]);
            let ch = u16::from_le_bytes([d[i + 10], d[i + 11]]);
            let bits = u16::from_le_bytes([d[i + 22], d[i + 23]]);
            // WAVE_FORMAT_EXTENSIBLE: real format in the sub-format GUID
            let f = if f == 0xFFFE && i + 34 <= d.len() {
                u16::from_le_bytes([d[i + 32], d[i + 33]])
            } else {
                f
            };
            fmt = Some((f, ch, bits));
        }
        if id == b"data" {
            let (f, ch, bits) = fmt.ok_or_else(bad)?;
            let body = &d[i + 8..];
            let ch = ch.max(1) as usize;
            let mut out = vec![Vec::new(); ch];
            let width = (bits / 8) as usize;
            for (k, s) in body.chunks_exact(width).enumerate() {
                let v = match (f, bits) {
                    (3, 32) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                    (1, 16) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
                    (1, 32) => {
                        i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2_147_483_648.0
                    }
                    _ => return Err(bad()),
                };
                out[k % ch].push(v);
            }
            let n = out.iter().map(Vec::len).min().unwrap_or(0);
            for c in &mut out {
                c.truncate(n);
            }
            return Ok(out);
        }
        i += 8 + size + (size & 1);
        if size == 0 && id != b"fmt " {
            break;
        }
    }
    Err(bad())
}
