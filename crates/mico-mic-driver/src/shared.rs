//! The call's audio, handed from the daemon to the driver through POSIX shared memory.
//!
//! Mico Mic used to loop back what the daemon played to its output stream. macOS turns down
//! ("ducks") every other app's output while an app records with voice processing, as browsers
//! (Meet), Zoom and FaceTime do: the loopback then carried almost nothing (−30 dB, measured).
//! Shared memory is not app output, so it is never ducked.
//!
//! The driver creates the region when Core Audio loads it (it runs as another user, so the
//! region is world-writable, like the loopback it replaces). The daemon is the only writer:
//! it appends stereo frames and stamps the time. The driver reads at a fixed distance behind
//! the writer, keyed by the device's sample time, so every client asking for the same time
//! gets the same audio. Both sides run on Mico Mic's clock (it is the aggregate's clock), so
//! the distance does not drift; it is set again after a gap.

use std::ffi::CStr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The region's name (`shm_open`). The version is in the name: a region cannot be resized.
pub const NAME: &CStr = c"/mico.mic.v1";
const MAGIC: u32 = u32::from_be_bytes(*b"MICO");
const VERSION: u32 = 1;
/// Stereo frames the ring holds (about a third of a second).
pub const FRAMES: u64 = 16_384;
const CHANNELS: usize = 2;
/// How far behind the writer the driver reads, in frames (about 21 ms): room for the two
/// sides' cycles to land in either order.
pub const LATENCY: u64 = 1024;
/// A writer silent for longer than this has stopped (rebuilding, or quit): read silence.
pub const STALE_NS: u64 = 100_000_000;

#[repr(C)]
struct Header {
    magic: AtomicU32,
    version: u32,
    frames: u64,
    /// Frames written so far: where the next one goes.
    written: AtomicU64,
    /// [`now_ns`] of the last write.
    beat_ns: AtomicU64,
    _pad: [u8; 32],
}

/// The region's size in bytes.
pub const BYTES: usize = size_of::<Header>() + FRAMES as usize * CHANNELS * size_of::<f32>();

/// A system-wide monotonic clock in nanoseconds, the same in every process.
pub fn now_ns() -> u64 {
    #[cfg(unix)]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: a valid out pointer; CLOCK_MONOTONIC is system-wide.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// The mapped region (or any memory laid out the same way, in tests).
pub struct Shared {
    base: *mut u8,
    /// The mapping to undo on drop, when this value made it.
    #[cfg_attr(not(unix), allow(dead_code))]
    mapped: bool,
}

// SAFETY: the region is plain memory; the header's counters are atomics and each side only
// writes its own part.
unsafe impl Send for Shared {}

impl Shared {
    /// # Safety
    /// `base` must point to [`BYTES`] bytes, aligned to 8, valid for as long as the value lives.
    pub unsafe fn from_raw(base: *mut u8) -> Shared {
        Shared {
            base,
            mapped: false,
        }
    }

    fn header(&self) -> &Header {
        // SAFETY: `base` holds a header (constructor contract); its fields are atomics or
        // written only by `init`.
        unsafe { &*self.base.cast::<Header>() }
    }

    fn data(&self) -> *mut f32 {
        // SAFETY: the samples follow the header inside the region.
        unsafe { self.base.add(size_of::<Header>()).cast::<f32>() }
    }

    /// Lays out an empty ring, unless one with this layout is already there.
    pub fn init(&self) {
        if self.valid() {
            return;
        }
        // SAFETY: the region is ours to lay out; no reader trusts it until `magic` is set.
        unsafe {
            std::ptr::write_bytes(self.base, 0, BYTES);
            let h = self.base.cast::<Header>();
            (*h).version = VERSION;
            (*h).frames = FRAMES;
        }
        self.header().magic.store(MAGIC, Ordering::Release);
    }

    pub fn valid(&self) -> bool {
        let h = self.header();
        h.magic.load(Ordering::Acquire) == MAGIC && h.version == VERSION && h.frames == FRAMES
    }

    /// Creates or opens the named region, mapped read-write. `create`: the driver's side.
    #[cfg(unix)]
    pub fn open(create: bool) -> std::io::Result<Shared> {
        use std::io::Error;
        let flags = if create {
            libc::O_CREAT | libc::O_RDWR
        } else {
            libc::O_RDWR
        };
        // SAFETY: a NUL-terminated name; the descriptor is closed below.
        let fd = unsafe { libc::shm_open(NAME.as_ptr(), flags, 0o666 as libc::c_uint) };
        if fd < 0 {
            return Err(Error::last_os_error());
        }
        let result = (|| {
            if create {
                // the daemon runs as another user than the driver's helper
                // SAFETY: a descriptor we own.
                unsafe { libc::fchmod(fd, 0o666) };
            }
            // SAFETY: a descriptor we own and a valid out pointer.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(fd, &mut st) } != 0 {
                return Err(Error::last_os_error());
            }
            if st.st_size == 0 {
                if !create {
                    return Err(Error::other("the region is not set up yet"));
                }
                // SAFETY: as above. macOS sizes a region once only, hence the version name.
                if unsafe { libc::ftruncate(fd, BYTES as libc::off_t) } != 0 {
                    return Err(Error::last_os_error());
                }
            } else if (st.st_size as usize) < BYTES {
                return Err(Error::other(format!(
                    "the region holds {} bytes, {BYTES} needed",
                    st.st_size
                )));
            }
            // SAFETY: mapping BYTES of a region at least that large.
            let p = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    BYTES,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    0,
                )
            };
            if p == libc::MAP_FAILED {
                return Err(Error::last_os_error());
            }
            Ok(Shared {
                base: p.cast(),
                mapped: true,
            })
        })();
        // SAFETY: the mapping, if any, outlives the descriptor.
        unsafe { libc::close(fd) };
        let shared = result?;
        if create {
            shared.init();
        }
        Ok(shared)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.mapped {
            // SAFETY: the mapping `open` made.
            unsafe { libc::munmap(self.base.cast(), BYTES) };
        }
    }
}

/// The daemon's side.
pub struct Writer {
    shared: Shared,
}

impl Writer {
    /// Opens the region the driver made. Fails when no driver with this layout has loaded.
    #[cfg(unix)]
    pub fn open() -> std::io::Result<Writer> {
        let shared = Shared::open(false)?;
        if !shared.valid() {
            return Err(std::io::Error::other("the region has another layout"));
        }
        Ok(Writer { shared })
    }

    pub fn new(shared: Shared) -> Writer {
        Writer { shared }
    }

    /// Appends one block, as left and right. Real-time safe.
    pub fn write(&mut self, left: &[f32], right: &[f32], now_ns: u64) {
        let h = self.shared.header();
        let w = h.written.load(Ordering::Relaxed);
        let data = self.shared.data();
        for (i, (l, r)) in left.iter().zip(right).enumerate() {
            let at = ((w + i as u64) % FRAMES) as usize * CHANNELS;
            // SAFETY: `at` + 1 is inside the ring.
            unsafe {
                data.add(at).write_volatile(*l);
                data.add(at + 1).write_volatile(*r);
            }
        }
        let n = left.len().min(right.len()) as u64;
        h.written.store(w + n, Ordering::Release);
        h.beat_ns.store(now_ns, Ordering::Release);
    }
}

/// The driver's side.
pub struct Reader {
    shared: Shared,
    /// Ring position minus the device's sample time, while in step with the writer.
    offset: Option<i64>,
}

impl Reader {
    pub fn new(shared: Shared) -> Reader {
        Reader {
            shared,
            offset: None,
        }
    }

    /// Whether a writer has written lately.
    pub fn live(&self, now_ns: u64) -> bool {
        let h = self.shared.header();
        self.shared.valid()
            && h.written.load(Ordering::Acquire) > 0
            && now_ns.saturating_sub(h.beat_ns.load(Ordering::Acquire)) <= STALE_NS
    }

    /// Fills `out` (interleaved stereo) with the frames for the device's `sample_time`.
    /// False, with `out` untouched, when no writer is live. Real-time safe.
    pub fn read(&mut self, sample_time: u64, out: &mut [f32], now_ns: u64) -> bool {
        if !self.live(now_ns) {
            self.offset = None;
            return false;
        }
        let n = (out.len() / CHANNELS) as u64;
        let w = self.shared.header().written.load(Ordering::Acquire);
        let in_step = |o: i64| {
            let start = sample_time as i64 + o;
            start >= 0 && start as u64 + n <= w && w - start as u64 <= FRAMES - n
        };
        let offset = match self.offset.filter(|o| in_step(*o)) {
            Some(o) => o,
            None => {
                let start = w as i64 - (LATENCY + n) as i64;
                if start < 0 {
                    out.fill(0.0);
                    return true;
                }
                start - sample_time as i64
            }
        };
        self.offset = Some(offset);
        let start = (sample_time as i64 + offset) as u64;
        let data = self.shared.data();
        for i in 0..n as usize {
            let at = ((start + i as u64) % FRAMES) as usize * CHANNELS;
            // SAFETY: `at` + 1 is inside the ring.
            unsafe {
                out[i * CHANNELS] = data.add(at).read_volatile();
                out[i * CHANNELS + 1] = data.add(at + 1).read_volatile();
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region() -> Vec<u64> {
        vec![0u64; BYTES.div_ceil(8)]
    }

    fn pair(mem: &mut [u64]) -> (Writer, Reader) {
        let p = mem.as_mut_ptr().cast::<u8>();
        // SAFETY: `mem` holds BYTES bytes, aligned to 8, and outlives both values.
        let (a, b) = unsafe { (Shared::from_raw(p), Shared::from_raw(p)) };
        a.init();
        (Writer::new(a), Reader::new(b))
    }

    fn block(from: usize, n: usize) -> (Vec<f32>, Vec<f32>) {
        let l: Vec<f32> = (from..from + n).map(|v| v as f32).collect();
        let r = l.iter().map(|v| -v).collect();
        (l, r)
    }

    #[test]
    fn reads_what_was_written_a_fixed_distance_behind() {
        let mut mem = region();
        let (mut w, mut r) = pair(&mut mem);
        let mut out = vec![9.0; 256 * 2];
        assert!(!r.read(0, &mut out, 1), "nothing written: not live");
        let mut written = 0;
        for _ in 0..8 {
            let (l, rr) = block(written, 256);
            w.write(&l, &rr, 10);
            written += 256;
        }
        // the device's timeline starts anywhere
        assert!(r.read(50_000, &mut out, 10));
        let first = out[0];
        assert_eq!(first, (written as u64 - LATENCY - 256) as f32);
        assert_eq!(out[1], -first);
        // the next cycle continues exactly where this one ended
        let (l, rr) = block(written, 256);
        w.write(&l, &rr, 20);
        assert!(r.read(50_256, &mut out, 20));
        assert_eq!(out[0], first + 256.0);
        // and a second client asking for the same time gets the same audio
        let mut again = vec![0.0; 256 * 2];
        assert!(r.read(50_256, &mut again, 20));
        assert_eq!(again, out);
    }

    #[test]
    fn a_stopped_writer_reads_as_not_live_and_a_new_one_resyncs() {
        let mut mem = region();
        let (mut w, mut r) = pair(&mut mem);
        let (l, rr) = block(0, 4096);
        w.write(&l, &rr, 0);
        let mut out = vec![0.0; 128 * 2];
        assert!(r.read(7, &mut out, STALE_NS));
        assert!(!r.read(135, &mut out, STALE_NS + 1), "silent for too long");
        // writing again picks a fresh distance, whatever the device's time did meanwhile
        let (l, rr) = block(4096, 4096);
        w.write(&l, &rr, 2 * STALE_NS);
        assert!(r.read(1_000_000, &mut out, 2 * STALE_NS));
        assert_eq!(out[0], (8192 - LATENCY - 128) as f32);
    }

    #[test]
    fn falling_behind_or_running_ahead_of_the_writer_resyncs() {
        let mut mem = region();
        let (mut w, mut r) = pair(&mut mem);
        let (l, rr) = block(0, 4096);
        w.write(&l, &rr, 0);
        let mut out = vec![0.0; 128 * 2];
        assert!(r.read(0, &mut out, 0));
        // the device jumps ahead past what was written: start again behind the writer
        assert!(r.read(10_000, &mut out, 0));
        assert_eq!(out[0], (4096 - LATENCY - 128) as f32);
        // a short ring of history: data older than the ring is never read
        let (l, rr) = block(4096, FRAMES as usize);
        w.write(&l, &rr, 0);
        assert!(r.read(10_128, &mut out, 0));
        assert_eq!(out[0], (4096 + FRAMES - LATENCY - 128) as f32);
    }

    #[test]
    fn a_region_with_another_layout_is_laid_out_again() {
        let mut mem = region();
        mem[0] = 0xdead_beef;
        let p = mem.as_mut_ptr().cast::<u8>();
        // SAFETY: as in `pair`.
        let s = unsafe { Shared::from_raw(p) };
        assert!(!s.valid());
        s.init();
        assert!(s.valid());
    }
}
