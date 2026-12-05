//! The shared-memory region between the daemon's audio callback and the effects host.
//!
//! Layout v1 (all fields native-endian, the region is created by the daemon with
//! `memfd_create` and inherited by the host as fd 4):
//!
//! ```text
//! offset 0     Header (magic, version, rate, channels, ring size, telemetry length,
//!              then one cache line each for: input write pos, input read pos,
//!              output write pos, output read pos, heartbeat, host status)
//! next         telemetry: TELEMETRY_LEN × u32 (f32 bit patterns), written by the host
//! next (64-aligned)  input ring:  RING_FRAMES × channels × f32  (daemon → host)
//! next (64-aligned)  output ring: RING_FRAMES × channels × f32  (host → daemon)
//! ```
//!
//! Positions are monotonically increasing sample counters (they never wrap in practice:
//! 2^64 samples at 48 kHz is millions of years); the ring index is `pos & (RING_FRAMES - 1)`.
//! Each ring has exactly one producer and one consumer. A side publishes the samples it
//! wrote (or freed) by storing its own position with `Release` after copying; the other side
//! loads it with `Acquire` before touching the data.

use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const MAGIC: u32 = u32::from_le_bytes(*b"MICB");
pub const LAYOUT_VERSION: u32 = 1;
/// Samples per ring (per channel). Power of two; ~0.68 s at 48 kHz.
pub const RING_FRAMES: usize = 1 << 15;
/// Effects one host can run.
pub const MAX_EFFECTS: usize = 16;
/// Output meters reported per effect.
pub const MAX_METERS: usize = 8;
/// Telemetry values per effect: input RMS, input peak, then the meters.
pub const TELEMETRY_STRIDE: usize = 2 + MAX_METERS;
pub const TELEMETRY_LEN: usize = MAX_EFFECTS * TELEMETRY_STRIDE;

/// Host status flags.
pub const FLAG_RUNNING: u32 = 1;
pub const FLAG_REALTIME: u32 = 2;

#[repr(C, align(64))]
#[derive(Debug, Default)]
struct Line<T>(T);

#[repr(C)]
#[derive(Debug)]
struct Header {
    magic: u32,
    version: u32,
    sample_rate: u32,
    channels: u32,
    ring_frames: u32,
    telemetry_len: u32,
    in_write: Line<AtomicU64>,
    in_read: Line<AtomicU64>,
    out_write: Line<AtomicU64>,
    out_read: Line<AtomicU64>,
    /// Blocks processed by the host; the daemon uses it to tell a hung host from an idle one.
    heartbeat: Line<AtomicU64>,
    status: Line<HostStatus>,
}

#[repr(C)]
#[derive(Debug, Default)]
struct HostStatus {
    /// `FLAG_*` bits.
    flags: AtomicU32,
    /// Telemetry slot + 1 of the effect being processed right now (0: none). Survives a crash,
    /// so the daemon can tell which plugin brought the host down.
    current: AtomicU32,
    /// Latency of the whole chain in samples.
    chain_latency: AtomicU32,
    /// Output-ring position where the current host process started producing. Output below it
    /// was never written by this host (it skipped stale input on start).
    out_base: AtomicU64,
}

const fn align64(n: usize) -> usize {
    (n + 63) & !63
}

const TELEMETRY_OFF: usize = align64(std::mem::size_of::<Header>());
const IN_OFF: usize = align64(TELEMETRY_OFF + TELEMETRY_LEN * 4);
const RING_BYTES: usize = RING_FRAMES * 4;
const OUT_OFF: usize = align64(IN_OFF + RING_BYTES);
/// Size of the whole region (mono rings, layout v1).
pub const REGION_LEN: usize = align64(OUT_OFF + RING_BYTES);

/// A mapped bridge region. Both processes map the same memory.
#[derive(Debug)]
pub struct Region {
    ptr: *mut u8,
    fd: OwnedFd,
}

// SAFETY: all shared state is accessed through atomics or through the SPSC ring protocol;
// the mapping lives as long as the Region.
unsafe impl Send for Region {}
unsafe impl Sync for Region {}

fn map(fd: &OwnedFd) -> io::Result<*mut u8> {
    // SAFETY: mapping a file descriptor we own; checked for MAP_FAILED.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            REGION_LEN,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    Ok(p.cast())
}

impl Region {
    /// Creates a fresh region (daemon side). The fd is close-on-exec; the spawner duplicates it
    /// into the child explicitly.
    pub fn create(sample_rate: u32) -> io::Result<Region> {
        // SAFETY: plain syscalls with checked results.
        let fd = unsafe {
            let raw = libc::memfd_create(c"mico-bridge".as_ptr(), libc::MFD_CLOEXEC);
            if raw < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(raw)
        };
        // SAFETY: fd is valid.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), REGION_LEN as libc::off_t) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let ptr = map(&fd)?;
        let r = Region { ptr, fd };
        // SAFETY: the memory is fresh (zeroed by ftruncate) and nobody else maps it yet.
        unsafe {
            let h = r.ptr.cast::<Header>();
            (*h).magic = MAGIC;
            (*h).version = LAYOUT_VERSION;
            (*h).sample_rate = sample_rate;
            (*h).channels = 1;
            (*h).ring_frames = RING_FRAMES as u32;
            (*h).telemetry_len = TELEMETRY_LEN as u32;
        }
        Ok(r)
    }

    /// Maps a region created by the daemon (host side) and checks its layout.
    pub fn open(fd: OwnedFd) -> io::Result<Region> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fd is valid, st is a valid out pointer.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_size as usize) < REGION_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bridge region too small",
            ));
        }
        let ptr = map(&fd)?;
        let r = Region { ptr, fd };
        let h = r.header();
        if h.magic != MAGIC || h.version != LAYOUT_VERSION || h.ring_frames as usize != RING_FRAMES
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported bridge layout (magic {:#x}, version {})",
                    h.magic, h.version
                ),
            ));
        }
        Ok(r)
    }

    fn header(&self) -> &Header {
        // SAFETY: the region is at least REGION_LEN bytes and starts with a Header.
        unsafe { &*self.ptr.cast::<Header>() }
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    pub fn sample_rate(&self) -> u32 {
        self.header().sample_rate
    }

    /// Daemon → host audio.
    pub fn input(&self) -> Ring<'_> {
        let h = self.header();
        Ring {
            write: &h.in_write.0,
            read: &h.in_read.0,
            // SAFETY: IN_OFF + RING_BYTES <= REGION_LEN.
            data: unsafe { self.ptr.add(IN_OFF).cast() },
        }
    }

    /// Host → daemon audio.
    pub fn output(&self) -> Ring<'_> {
        let h = self.header();
        Ring {
            write: &h.out_write.0,
            read: &h.out_read.0,
            // SAFETY: OUT_OFF + RING_BYTES <= REGION_LEN.
            data: unsafe { self.ptr.add(OUT_OFF).cast() },
        }
    }

    fn telemetry_slot(&self, i: usize) -> &AtomicU32 {
        assert!(i < TELEMETRY_LEN);
        // SAFETY: in bounds; AtomicU32 has the layout of u32 and the memory is 4-aligned.
        unsafe { &*self.ptr.add(TELEMETRY_OFF + i * 4).cast::<AtomicU32>() }
    }

    /// Writes telemetry value `i` of effect `slot` (host side).
    pub fn set_telemetry(&self, slot: usize, i: usize, v: f32) {
        if slot < MAX_EFFECTS && i < TELEMETRY_STRIDE {
            self.telemetry_slot(slot * TELEMETRY_STRIDE + i)
                .store(v.to_bits(), Ordering::Relaxed);
        }
    }

    pub fn telemetry(&self, slot: usize, i: usize) -> f32 {
        if slot < MAX_EFFECTS && i < TELEMETRY_STRIDE {
            f32::from_bits(
                self.telemetry_slot(slot * TELEMETRY_STRIDE + i)
                    .load(Ordering::Relaxed),
            )
        } else {
            0.0
        }
    }

    pub fn heartbeat(&self) -> u64 {
        self.header().heartbeat.0.load(Ordering::Acquire)
    }

    pub fn beat(&self) {
        self.header().heartbeat.0.fetch_add(1, Ordering::Release);
    }

    pub fn flags(&self) -> u32 {
        self.header().status.0.flags.load(Ordering::Acquire)
    }

    pub fn set_flags(&self, f: u32) {
        self.header().status.0.flags.store(f, Ordering::Release);
    }

    /// Telemetry slot of the effect being processed (host side), None when between effects.
    pub fn set_current(&self, slot: Option<usize>) {
        self.header()
            .status
            .0
            .current
            .store(slot.map_or(0, |s| s as u32 + 1), Ordering::Release);
    }

    pub fn current(&self) -> Option<usize> {
        match self.header().status.0.current.load(Ordering::Acquire) {
            0 => None,
            n => Some(n as usize - 1),
        }
    }

    pub fn set_chain_latency(&self, samples: u32) {
        self.header()
            .status
            .0
            .chain_latency
            .store(samples, Ordering::Release);
    }

    /// Host side, at start: skips stale input and lines the output ring up with the input ring
    /// (output sample `p` is always the processed input sample `p`).
    pub fn host_start(&self) {
        let h = self.header();
        let w = h.in_write.0.load(Ordering::Acquire);
        h.in_read.0.store(w, Ordering::Release);
        let ow = h.out_write.0.load(Ordering::Relaxed);
        let base = w.max(ow);
        h.out_write.0.store(base, Ordering::Release);
        h.status.0.out_base.store(base, Ordering::Release);
    }

    pub fn out_base(&self) -> u64 {
        self.header().status.0.out_base.load(Ordering::Acquire)
    }

    pub fn chain_latency(&self) -> u32 {
        self.header().status.0.chain_latency.load(Ordering::Acquire)
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: unmapping exactly what `map` mapped.
        unsafe {
            libc::munmap(self.ptr.cast(), REGION_LEN);
        }
    }
}

const MASK: u64 = RING_FRAMES as u64 - 1;

/// A single-producer single-consumer view of one ring. Each process uses only the producer
/// methods or only the consumer methods of a given ring.
#[derive(Debug, Clone, Copy)]
pub struct Ring<'a> {
    write: &'a AtomicU64,
    read: &'a AtomicU64,
    data: *mut f32,
}

impl Ring<'_> {
    pub const CAPACITY: usize = RING_FRAMES;

    /// Producer position (samples ever written).
    pub fn write_pos(&self) -> u64 {
        self.write.load(Ordering::Acquire)
    }

    /// Consumer position (samples ever consumed).
    pub fn read_pos(&self) -> u64 {
        self.read.load(Ordering::Acquire)
    }

    /// Samples readable now (consumer side).
    pub fn available(&self) -> usize {
        self.write_pos().saturating_sub(self.read_pos()) as usize
    }

    /// Space writable now (producer side).
    pub fn free(&self) -> usize {
        RING_FRAMES - self.available().min(RING_FRAMES)
    }

    /// Copies `src` into the ring starting at absolute position `pos`.
    ///
    /// # Safety
    /// The caller must own `[pos, pos + src.len())`: be the producer, and that span must be
    /// free (not yet published, and not still unread).
    unsafe fn copy_in(&self, pos: u64, src: &[f32]) {
        let start = (pos & MASK) as usize;
        let first = src.len().min(RING_FRAMES - start);
        // SAFETY: both spans are inside the ring buffer (start + first <= RING_FRAMES and the
        // remainder starts at 0), and the caller owns them.
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), self.data.add(start), first);
            std::ptr::copy_nonoverlapping(src.as_ptr().add(first), self.data, src.len() - first);
        }
    }

    /// # Safety
    /// `[pos, pos + dst.len())` must be published and not yet released by the consumer.
    unsafe fn copy_out(&self, pos: u64, dst: &mut [f32]) {
        let start = (pos & MASK) as usize;
        let first = dst.len().min(RING_FRAMES - start);
        // SAFETY: as in copy_in.
        unsafe {
            std::ptr::copy_nonoverlapping(self.data.add(start), dst.as_mut_ptr(), first);
            std::ptr::copy_nonoverlapping(
                self.data,
                dst.as_mut_ptr().add(first),
                dst.len() - first,
            );
        }
    }

    /// Producer: writes as many samples of `src` as fit and publishes them. Returns how many.
    pub fn push(&self, src: &[f32]) -> usize {
        let w = self.write.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        let free = RING_FRAMES - (w.saturating_sub(r) as usize).min(RING_FRAMES);
        let n = src.len().min(free);
        // SAFETY: [w, w+n) is free: the consumer released everything below r, and
        // w + n <= r + RING_FRAMES.
        unsafe { self.copy_in(w, &src[..n]) };
        self.write.store(w + n as u64, Ordering::Release);
        n
    }

    /// Consumer: reads up to `dst.len()` samples and releases them. Returns how many.
    pub fn pop(&self, dst: &mut [f32]) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        let n = dst.len().min(w.saturating_sub(r) as usize);
        // SAFETY: [r, r+n) is published and unreleased.
        unsafe { self.copy_out(r, &mut dst[..n]) };
        self.read.store(r + n as u64, Ordering::Release);
        n
    }

    /// Consumer: copies `dst.len()` samples starting at absolute position `pos` without
    /// releasing them. Returns false (and copies nothing) unless that span is fully readable.
    pub fn peek_at(&self, pos: u64, dst: &mut [f32]) -> bool {
        let r = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        if pos < r || pos + dst.len() as u64 > w {
            return false;
        }
        // SAFETY: inside [r, w): published and unreleased.
        unsafe { self.copy_out(pos, dst) };
        true
    }

    /// Consumer: releases everything below `pos` (clamped to what was written).
    pub fn release_to(&self, pos: u64) {
        let r = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        let p = pos.clamp(r, w);
        self.read.store(p, Ordering::Release);
    }

    /// Consumer: drops everything unread.
    pub fn clear(&self) {
        let w = self.write.load(Ordering::Acquire);
        self.read.store(w, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_is_cache_line_aligned() {
        assert_eq!(std::mem::align_of::<Header>(), 64);
        assert_eq!(IN_OFF % 64, 0);
        assert_eq!(OUT_OFF % 64, 0);
        const { assert!(REGION_LEN >= OUT_OFF + RING_BYTES) };
    }

    #[test]
    fn second_mapping_sees_the_same_memory() {
        let a = Region::create(48_000).unwrap();
        // SAFETY: duplicating a valid fd.
        let dup = unsafe { OwnedFd::from_raw_fd(libc::dup(a.fd().as_raw_fd())) };
        let b = Region::open(dup).unwrap();
        assert_eq!(b.sample_rate(), 48_000);
        assert_eq!(a.input().push(&[1.0, 2.0, 3.0]), 3);
        let mut out = [0.0; 3];
        assert_eq!(b.input().pop(&mut out), 3);
        assert_eq!(out, [1.0, 2.0, 3.0]);
        b.set_telemetry(2, 1, -12.5);
        assert_eq!(a.telemetry(2, 1), -12.5);
        b.set_current(Some(3));
        assert_eq!(a.current(), Some(3));
    }

    #[test]
    fn rejects_foreign_memory() {
        // SAFETY: plain memfd for the test.
        let fd =
            unsafe { OwnedFd::from_raw_fd(libc::memfd_create(c"x".as_ptr(), libc::MFD_CLOEXEC)) };
        unsafe { libc::ftruncate(fd.as_raw_fd(), REGION_LEN as libc::off_t) };
        assert!(Region::open(fd).is_err());
    }

    #[test]
    fn full_ring_refuses_more() {
        let a = Region::create(48_000).unwrap();
        let big = vec![0.5; RING_FRAMES + 10];
        assert_eq!(a.input().push(&big), RING_FRAMES);
        assert_eq!(a.input().push(&[1.0]), 0);
        let mut out = vec![0.0; 10];
        assert_eq!(a.input().pop(&mut out), 10);
        assert_eq!(a.input().push(&big), 10);
    }

    #[test]
    fn peek_and_release() {
        let a = Region::create(48_000).unwrap();
        let r = a.output();
        r.push(&[0.0, 1.0, 2.0, 3.0, 4.0]);
        let mut two = [0.0; 2];
        assert!(r.peek_at(2, &mut two));
        assert_eq!(two, [2.0, 3.0]);
        assert!(!r.peek_at(4, &mut two), "beyond written data");
        r.release_to(3);
        assert!(!r.peek_at(2, &mut two), "released data");
        assert_eq!(r.available(), 2);
        r.clear();
        assert_eq!(r.available(), 0);
    }

    proptest::proptest! {
        /// Any sequence of push/pop sizes delivers every sample once, in order, across wraps.
        #[test]
        fn ring_preserves_order(ops in proptest::collection::vec((0usize..9000, 0usize..9000), 1..60)) {
            let a = Region::create(48_000).unwrap();
            let ring = a.input();
            let (mut next_in, mut next_out) = (0u32, 0u32);
            let mut buf = vec![0.0f32; 9000];
            for (push, pop) in ops {
                let src: Vec<f32> = (0..push).map(|i| (next_in + i as u32) as f32).collect();
                let n = ring.push(&src);
                next_in += n as u32;
                let m = ring.pop(&mut buf[..pop]);
                for v in &buf[..m] {
                    proptest::prop_assert_eq!(*v, next_out as f32);
                    next_out += 1;
                }
            }
        }
    }

    #[test]
    fn two_threads_stream_in_order() {
        let a = std::sync::Arc::new(Region::create(48_000).unwrap());
        let total = 2_000_000u32;
        let p = a.clone();
        let producer = std::thread::spawn(move || {
            let mut next = 0u32;
            let mut chunk = [0.0f32; 333];
            while next < total {
                let n = chunk.len().min((total - next) as usize);
                for (i, c) in chunk[..n].iter_mut().enumerate() {
                    *c = ((next + i as u32) % 1_000_000) as f32;
                }
                let w = p.input().push(&chunk[..n]);
                next += w as u32;
                if w == 0 {
                    std::thread::yield_now();
                }
            }
        });
        let mut got = 0u32;
        let mut buf = [0.0f32; 517];
        while got < total {
            let n = a.input().pop(&mut buf);
            for v in &buf[..n] {
                assert_eq!(*v, (got % 1_000_000) as f32);
                got += 1;
            }
            if n == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
    }
}
