//! Waveform overviews: the peak level of each of [`POINTS`] equal slices of a clip, for
//! drawing. Long clips keep theirs next to the cache file so a restart does not read the
//! whole file again.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use mico_core::clip::ClipData;

use crate::cache::{Cached, HEADER_LEN};

/// Slices in an overview.
pub const POINTS: usize = 256;
const MAGIC: &[u8; 8] = b"MICOPK1\0";

/// A peak (0..1, linear) as a byte.
fn byte(peak: f32) -> u8 {
    (peak.abs().min(1.0) * 255.0).round() as u8
}

/// The slice frame `i` of `frames` falls in.
fn slice(i: u64, frames: u64) -> usize {
    ((i as u128 * POINTS as u128) / frames.max(1) as u128) as usize
}

/// The overview of a clip in memory.
pub fn of_memory(d: &ClipData) -> Vec<u8> {
    let frames = d.frames() as u64;
    let mut peaks = [0f32; POINTS];
    for (i, l) in d.left.iter().enumerate() {
        let r = d.right.get(i).copied().unwrap_or(0.0);
        let p = &mut peaks[slice(i as u64, frames).min(POINTS - 1)];
        *p = p.max(l.abs()).max(r.abs());
    }
    peaks.iter().map(|&p| byte(p)).collect()
}

/// Where a cache file's overview is kept.
pub fn sidecar(cache: &Path) -> PathBuf {
    let mut name = cache.as_os_str().to_owned();
    name.push(".peaks");
    PathBuf::from(name)
}

/// The overview of a cached clip: from its sidecar, or read from the cache file (and the
/// sidecar written for next time; a failure to write it is not an error).
pub fn of_cache(c: &Cached) -> io::Result<Vec<u8>> {
    let side = sidecar(&c.path);
    if let Ok(bytes) = std::fs::read(&side)
        && bytes.len() == MAGIC.len() + POINTS
        && bytes.starts_with(MAGIC)
    {
        return Ok(bytes[MAGIC.len()..].to_vec());
    }
    let mut f = BufReader::with_capacity(1 << 16, File::open(&c.path)?);
    f.seek(SeekFrom::Start(HEADER_LEN))?;
    let channels = c.channels.max(1) as usize;
    let mut peaks = [0f32; POINTS];
    let mut buf = vec![0u8; 4096 * 4 * channels];
    let mut frame = 0u64;
    while frame < c.frames {
        let want = ((c.frames - frame) as usize).min(4096) * 4 * channels;
        f.read_exact(&mut buf[..want])?;
        for frame_bytes in buf[..want].chunks_exact(4 * channels) {
            let p = &mut peaks[slice(frame, c.frames).min(POINTS - 1)];
            for s in frame_bytes.chunks_exact(4) {
                *p = p.max(f32::from_le_bytes([s[0], s[1], s[2], s[3]]).abs());
            }
            frame += 1;
        }
    }
    let out: Vec<u8> = peaks.iter().map(|&p| byte(p)).collect();
    let tmp = side.with_extension("peaks.tmp");
    if std::fs::write(&tmp, [MAGIC.as_slice(), &out].concat()).is_ok() {
        let _ = std::fs::rename(&tmp, &side);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mico_core::clip::ClipId;

    #[test]
    fn a_clip_in_memory_gets_one_peak_per_slice() {
        let frames = POINTS * 10;
        let left: Vec<f32> = (0..frames)
            .map(|i| if i / 10 == 3 { -0.5 } else { 0.1 })
            .collect();
        let d = ClipData::stereo(ClipId(1), left, vec![0.0; frames]);
        let p = of_memory(&d);
        assert_eq!(p.len(), POINTS);
        assert_eq!(p[3], 128);
        assert_eq!(p[0], 26);
    }

    #[test]
    fn short_clips_still_fill_every_slice_they_reach() {
        let d = ClipData::mono(ClipId(1), vec![1.0; 10]);
        let p = of_memory(&d);
        assert_eq!(p.len(), POINTS);
        assert_eq!(p[0], 255);
        assert_eq!(p[POINTS - 1], 0);
    }
}
