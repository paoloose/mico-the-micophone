//! The shared-memory region between the daemon's audio callback and the effects host.
//!
//! Layout v2 (all fields native-endian, the region is created by the daemon with
//! `memfd_create`, an unlinked POSIX shared memory object on other Unix systems, or an
//! unnamed file mapping on Windows, and inherited by the host as fd 4 or a handle):
//!
//! ```text
//! offset 0     Header: magic, version, rate, lanes, ring size, telemetry length, then one
//!              cache line each for the heartbeat and the host status
//! next         MAX_LANES lane headers: one cache line each for input write pos, input read
//!              pos, output write pos, output read pos, and the lane status (output base,
//!              plugin latency)
//! next         telemetry: TELEMETRY_LEN × u32 (f32 bit patterns), written by the host
//! next (64-aligned)  per lane k: input ring then output ring, each with RING_FRAMES
//!              frames. Input frames are main L/R then sidechain L/R, output frames are L/R.
//! ```
//!
//! Every lane is a stereo stream through one ordered list of plugins (see `ToHost::Lane`).
//! Positions are monotonically increasing frame counters (they never wrap in practice: 2^64
//! frames at 48 kHz is millions of years); the ring index is `pos & (RING_FRAMES - 1)`. Each
//! ring has exactly one producer and one consumer. A side publishes the frames it wrote (or
//! freed) by storing its own position with `Release` after copying; the other side loads it
//! with `Acquire` before touching the data.

use std::io;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
#[cfg(windows)]
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

pub const MAGIC: u32 = u32::from_le_bytes(*b"MICB");
pub const LAYOUT_VERSION: u32 = 4;
/// Stereo lanes one region carries.
pub const MAX_LANES: usize = 16;
/// Channels per lane.
pub const CHANNELS: usize = 2;
/// Frames per ring. Power of two; ~0.34 s at 48 kHz.
pub const RING_FRAMES: usize = 1 << 14;
/// Effects one host can run (over all lanes).
pub const MAX_EFFECTS: usize = 16;
/// Output meters reported per effect.
pub const MAX_METERS: usize = 8;
/// Output levels follow the input pair and the plugin's own meter slots.
pub const OUTPUT_RMS: usize = 2 + MAX_METERS;
pub const OUTPUT_PEAK: usize = OUTPUT_RMS + 1;
pub const TELEMETRY_STRIDE: usize = OUTPUT_PEAK + 1;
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
    lanes: u32,
    ring_frames: u32,
    telemetry_len: u32,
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
}

#[repr(C)]
#[derive(Debug, Default)]
struct LaneHeader {
    in_write: Line<AtomicU64>,
    in_read: Line<AtomicU64>,
    out_write: Line<AtomicU64>,
    out_read: Line<AtomicU64>,
    status: Line<LaneStatus>,
}

#[repr(C)]
#[derive(Debug, Default)]
struct LaneStatus {
    /// Output-ring position where the current host process started producing. Output below it
    /// was never written by this host (it skipped stale input on start).
    out_base: AtomicU64,
    /// Latency of the lane's plugins in frames (the ones that are on).
    chain_latency: AtomicU32,
    /// Frames the lane's plugins may still play after their input falls silent
    /// (`u32::MAX`: endless).
    chain_tail: AtomicU32,
}

const fn align64(n: usize) -> usize {
    (n + 63) & !63
}

const LANES_OFF: usize = align64(std::mem::size_of::<Header>());
const TELEMETRY_OFF: usize = align64(LANES_OFF + MAX_LANES * std::mem::size_of::<LaneHeader>());
const RINGS_OFF: usize = align64(TELEMETRY_OFF + TELEMETRY_LEN * 4);
const RING_BYTES: usize = RING_FRAMES * CHANNELS * 4;
/// Size of the whole region.
pub const REGION_LEN: usize = RINGS_OFF + MAX_LANES * 3 * RING_BYTES;

/// A mapped bridge region. Both processes map the same memory.
#[derive(Debug)]
pub struct Region {
    ptr: *mut u8,
    #[cfg(unix)]
    fd: OwnedFd,
    #[cfg(windows)]
    mapping: OwnedHandle,
}

// SAFETY: all shared state is accessed through atomics or through the SPSC ring protocol;
// the mapping lives as long as the Region.
unsafe impl Send for Region {}
unsafe impl Sync for Region {}

/// A close-on-exec file descriptor for fresh shared memory that has no name.
#[cfg(target_os = "linux")]
fn anonymous_memory() -> io::Result<OwnedFd> {
    // SAFETY: plain syscall with checked result.
    unsafe {
        let raw = libc::memfd_create(c"mico-bridge".as_ptr(), libc::MFD_CLOEXEC);
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(raw))
    }
}

/// A close-on-exec file descriptor for fresh shared memory: a POSIX shared memory object that
/// is unlinked at once, so only inherited descriptors reach it.
#[cfg(all(unix, not(target_os = "linux")))]
fn anonymous_memory() -> io::Result<OwnedFd> {
    use std::sync::atomic::AtomicUsize;
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    // macOS limits these names to 31 bytes.
    let name = format!(
        "/mico.{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let name = std::ffi::CString::new(name).map_err(io::Error::other)?;
    // SAFETY: a valid C string; results are checked.
    unsafe {
        let raw = libc::shm_open(
            name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
            0o600 as libc::c_uint,
        );
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        libc::shm_unlink(name.as_ptr());
        let fd = OwnedFd::from_raw_fd(raw);
        if libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }
}

/// Magic and layout version at the start of a region. Mapped rather than read, because
/// shared memory objects cannot be read with `pread` everywhere (macOS).
#[cfg(unix)]
fn read_head(fd: &OwnedFd) -> io::Result<[u32; 2]> {
    let len = std::mem::size_of::<[u32; 2]>();
    // SAFETY: a read-only mapping of the first bytes of a file at least that long, unmapped
    // before returning; checked for MAP_FAILED.
    unsafe {
        let p = libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        );
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let head = std::ptr::read(p.cast::<[u32; 2]>());
        libc::munmap(p, len);
        Ok(head)
    }
}

#[cfg(unix)]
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

/// The checks a region passes before the host uses it: its header, then its size.
fn check_head(head: [u32; 2], len: usize) -> io::Result<()> {
    if head[0] != MAGIC || head[1] != LAYOUT_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "unsupported bridge layout (magic {:#x}, version {}; I speak {LAYOUT_VERSION})",
                head[0], head[1]
            ),
        ));
    }
    if len < REGION_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bridge region too small",
        ));
    }
    Ok(())
}

/// Windows: an unnamed file mapping backed by the page file. The handle is not inherited
/// unless the spawner marks it.
#[cfg(windows)]
impl Region {
    /// Creates a fresh region (daemon side).
    pub fn create(sample_rate: u32) -> io::Result<Region> {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READWRITE};
        let len = REGION_LEN as u64;
        // SAFETY: a page-file mapping without name or security attributes; checked.
        let h = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                (len >> 32) as u32,
                len as u32,
                std::ptr::null(),
            )
        };
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh handle we own.
        let mapping = unsafe { OwnedHandle::from_raw_handle(h) };
        let (ptr, _) = Self::map_view(&mapping)?;
        let r = Region { ptr, mapping };
        // SAFETY: the memory is fresh (zeroed by the system) and nobody else maps it yet.
        unsafe {
            let h = r.ptr.cast::<Header>();
            (*h).magic = MAGIC;
            (*h).version = LAYOUT_VERSION;
            (*h).sample_rate = sample_rate;
            (*h).lanes = MAX_LANES as u32;
            (*h).ring_frames = RING_FRAMES as u32;
            (*h).telemetry_len = TELEMETRY_LEN as u32;
        }
        Ok(r)
    }

    /// Maps the whole mapping; returns the view and its size.
    fn map_view(mapping: &OwnedHandle) -> io::Result<(*mut u8, usize)> {
        use windows_sys::Win32::System::Memory::{
            FILE_MAP_ALL_ACCESS, MEMORY_BASIC_INFORMATION, MapViewOfFile, VirtualQuery,
        };
        // SAFETY: maps a mapping handle we hold (size 0: all of it); checked.
        let view = unsafe { MapViewOfFile(mapping.as_raw_handle(), FILE_MAP_ALL_ACCESS, 0, 0, 0) };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: an all-zero MEMORY_BASIC_INFORMATION is valid; VirtualQuery fills it.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: querying our own view.
        unsafe {
            VirtualQuery(
                view.Value,
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        Ok((view.Value.cast(), info.RegionSize))
    }

    /// Maps a region created by the daemon (host side) and checks its layout.
    pub fn open(mapping: OwnedHandle) -> io::Result<Region> {
        let (ptr, len) = Self::map_view(&mapping)?;
        let r = Region { ptr, mapping };
        if len < std::mem::size_of::<Header>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bridge region too small",
            ));
        }
        // SAFETY: the view is at least a Header long.
        let head = unsafe { std::ptr::read(r.ptr.cast::<[u32; 2]>()) };
        check_head(head, len)?;
        let h = r.header();
        if h.ring_frames as usize != RING_FRAMES || h.lanes as usize != MAX_LANES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported bridge geometry",
            ));
        }
        Ok(r)
    }

    /// The mapping handle, for the spawner to pass to the host.
    pub fn handle(&self) -> BorrowedHandle<'_> {
        self.mapping.as_handle()
    }
}

#[cfg(windows)]
impl Drop for Region {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        // SAFETY: unmapping exactly the view `map_view` mapped.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr.cast(),
            });
        }
    }
}

#[cfg(unix)]
impl Region {
    /// Creates a fresh region (daemon side). The fd is close-on-exec; the spawner duplicates it
    /// into the child explicitly.
    pub fn create(sample_rate: u32) -> io::Result<Region> {
        let fd = anonymous_memory()?;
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
            (*h).lanes = MAX_LANES as u32;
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
        // a v1 region is much smaller; read its header before refusing it by version
        let len = st.st_size as usize;
        if len < std::mem::size_of::<Header>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bridge region too small",
            ));
        }
        let head = read_head(&fd)?;
        check_head(head, len)?;
        let ptr = map(&fd)?;
        let r = Region { ptr, fd };
        let h = r.header();
        if h.ring_frames as usize != RING_FRAMES || h.lanes as usize != MAX_LANES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported bridge geometry",
            ));
        }
        Ok(r)
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl Region {
    fn header(&self) -> &Header {
        // SAFETY: the region is at least REGION_LEN bytes and starts with a Header.
        unsafe { &*self.ptr.cast::<Header>() }
    }

    pub fn sample_rate(&self) -> u32 {
        self.header().sample_rate
    }

    /// Lane `k` (panics unless `k < MAX_LANES`).
    pub fn lane(&self, k: usize) -> Lane<'_> {
        assert!(k < MAX_LANES, "lane {k}");
        // SAFETY: inside the lane header array.
        let h = unsafe {
            &*self
                .ptr
                .add(LANES_OFF + k * std::mem::size_of::<LaneHeader>())
                .cast::<LaneHeader>()
        };
        // SAFETY: lane k's rings lie inside the region.
        let base = unsafe { self.ptr.add(RINGS_OFF + k * 3 * RING_BYTES) };
        Lane {
            h,
            input: base.cast(),
            // SAFETY: as above.
            output: unsafe { base.add(2 * RING_BYTES) }.cast(),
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

    /// Host side, at start: in every lane, skips stale input and lines the output ring up
    /// with the input ring (output frame `p` is always the processed input frame `p`).
    pub fn host_start(&self) {
        for k in 0..MAX_LANES {
            self.lane(k).host_start();
        }
    }

    /// Whether audio waits in any lane's input ring (the host has work).
    pub fn input_waiting(&self) -> bool {
        (0..MAX_LANES).any(|k| self.lane(k).input().available() > 0)
    }
}

#[cfg(unix)]
impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: unmapping exactly what `map` mapped.
        unsafe {
            libc::munmap(self.ptr.cast(), REGION_LEN);
        }
    }
}

/// One stereo lane: an input ring (daemon → host) and an output ring (host → daemon).
#[derive(Debug, Clone, Copy)]
pub struct Lane<'a> {
    h: &'a LaneHeader,
    input: *mut f32,
    output: *mut f32,
}

impl<'a> Lane<'a> {
    /// Daemon → host audio.
    pub fn input(&self) -> Ring<'a> {
        Ring {
            write: &self.h.in_write.0,
            read: &self.h.in_read.0,
            data: self.input,
            stride: 4,
        }
    }

    /// Host → daemon audio.
    pub fn output(&self) -> Ring<'a> {
        Ring {
            write: &self.h.out_write.0,
            read: &self.h.out_read.0,
            data: self.output,
            stride: 2,
        }
    }

    /// Host side: skips stale input and lines the output up with it.
    pub fn host_start(&self) {
        let h = self.h;
        let w = h.in_write.0.load(Ordering::Acquire);
        h.in_read.0.store(w, Ordering::Release);
        let ow = h.out_write.0.load(Ordering::Relaxed);
        let base = w.max(ow);
        h.out_write.0.store(base, Ordering::Release);
        h.status.0.out_base.store(base, Ordering::Release);
    }

    pub fn out_base(&self) -> u64 {
        self.h.status.0.out_base.load(Ordering::Acquire)
    }

    pub fn set_chain_latency(&self, frames: u32) {
        self.h
            .status
            .0
            .chain_latency
            .store(frames, Ordering::Release);
    }

    /// Latency of the lane's plugins, in frames (the bridge's own delay excluded).
    pub fn chain_latency(&self) -> u32 {
        self.h.status.0.chain_latency.load(Ordering::Acquire)
    }

    pub fn set_chain_tail(&self, frames: u32) {
        self.h.status.0.chain_tail.store(frames, Ordering::Relaxed);
    }

    /// How long the lane's plugins may still sound after silent input, in frames.
    pub fn chain_tail(&self) -> u32 {
        self.h.status.0.chain_tail.load(Ordering::Relaxed)
    }
}

const MASK: u64 = RING_FRAMES as u64 - 1;

/// A single-producer single-consumer view of one stereo ring. Each process uses only the
/// producer methods or only the consumer methods of a given ring.
#[derive(Debug, Clone, Copy)]
pub struct Ring<'a> {
    write: &'a AtomicU64,
    read: &'a AtomicU64,
    data: *mut f32,
    stride: usize,
}

impl Ring<'_> {
    pub const CAPACITY: usize = RING_FRAMES;

    /// Producer position (frames ever written).
    pub fn write_pos(&self) -> u64 {
        self.write.load(Ordering::Acquire)
    }

    /// Consumer position (frames ever consumed).
    pub fn read_pos(&self) -> u64 {
        self.read.load(Ordering::Acquire)
    }

    /// Frames readable now (consumer side).
    pub fn available(&self) -> usize {
        self.write_pos().saturating_sub(self.read_pos()) as usize
    }

    /// Space writable now (producer side).
    pub fn free(&self) -> usize {
        RING_FRAMES - self.available().min(RING_FRAMES)
    }

    /// Copies `l`/`r` into the ring starting at absolute position `pos`.
    ///
    /// # Safety
    /// The caller must own `[pos, pos + l.len())`: be the producer, and that span must be
    /// free (not yet published, and not still unread).
    unsafe fn copy_in(&self, pos: u64, l: &[f32], r: &[f32], aux: Option<[&[f32]; 2]>) {
        for (i, (a, b)) in l.iter().zip(r).enumerate() {
            let k = ((pos + i as u64) & MASK) as usize * self.stride;
            // SAFETY: k + self.stride <= RING_FRAMES * self.stride, and the caller owns the frame.
            unsafe {
                *self.data.add(k) = *a;
                *self.data.add(k + 1) = *b;
                if self.stride == 4 {
                    let [left, right] = aux.map_or([0.0; 2], |[left, right]| [left[i], right[i]]);
                    *self.data.add(k + 2) = left;
                    *self.data.add(k + 3) = right;
                }
            }
        }
    }

    /// # Safety
    /// `[pos, pos + l.len())` must be published and not yet released by the consumer.
    unsafe fn copy_out(
        &self,
        pos: u64,
        l: &mut [f32],
        r: &mut [f32],
        mut aux: Option<[&mut [f32]; 2]>,
    ) {
        for (i, (a, b)) in l.iter_mut().zip(r.iter_mut()).enumerate() {
            let k = ((pos + i as u64) & MASK) as usize * self.stride;
            // SAFETY: as in copy_in.
            unsafe {
                *a = *self.data.add(k);
                *b = *self.data.add(k + 1);
                if let Some([left, right]) = &mut aux {
                    left[i] = *self.data.add(k + 2);
                    right[i] = *self.data.add(k + 3);
                }
            }
        }
    }

    /// Producer: writes as many frames of `l`/`r` as fit and publishes them. Returns how many.
    pub fn push(&self, l: &[f32], r: &[f32]) -> usize {
        self.push_with_sidechain(l, r, None)
    }

    pub fn push_with_sidechain(&self, l: &[f32], r: &[f32], aux: Option<[&[f32]; 2]>) -> usize {
        assert!(aux.is_none() || self.stride == 4);
        let w = self.write.load(Ordering::Relaxed);
        let rd = self.read.load(Ordering::Acquire);
        let free = RING_FRAMES - (w.saturating_sub(rd) as usize).min(RING_FRAMES);
        let aux_len = aux.map_or(usize::MAX, |[l, r]| l.len().min(r.len()));
        let n = l.len().min(r.len()).min(free).min(aux_len);
        // SAFETY: [w, w+n) is free: the consumer released everything below rd, and
        // w + n <= rd + RING_FRAMES.
        unsafe { self.copy_in(w, &l[..n], &r[..n], aux) };
        self.write.store(w + n as u64, Ordering::Release);
        n
    }

    /// Consumer: reads up to `l.len()` frames and releases them. Returns how many.
    pub fn pop(&self, l: &mut [f32], r: &mut [f32]) -> usize {
        self.pop_with_sidechain(l, r, None)
    }

    pub fn pop_with_sidechain(
        &self,
        l: &mut [f32],
        r: &mut [f32],
        aux: Option<[&mut [f32]; 2]>,
    ) -> usize {
        assert!(aux.is_none() || self.stride == 4);
        let rd = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        let aux_len = aux
            .as_ref()
            .map_or(usize::MAX, |[l, r]| l.len().min(r.len()));
        let n = l
            .len()
            .min(r.len())
            .min(w.saturating_sub(rd) as usize)
            .min(aux_len);
        // SAFETY: [rd, rd+n) is published and unreleased.
        unsafe { self.copy_out(rd, &mut l[..n], &mut r[..n], aux) };
        self.read.store(rd + n as u64, Ordering::Release);
        n
    }

    /// Consumer: copies `l.len()` frames starting at absolute position `pos` without
    /// releasing them. Returns false (and copies nothing) unless that span is fully readable.
    pub fn peek_at(&self, pos: u64, l: &mut [f32], r: &mut [f32]) -> bool {
        let n = l.len().min(r.len());
        let rd = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        if pos < rd || pos + n as u64 > w {
            return false;
        }
        // SAFETY: inside [rd, w): published and unreleased.
        unsafe { self.copy_out(pos, &mut l[..n], &mut r[..n], None) };
        true
    }

    /// Consumer: releases everything below `pos` (clamped to what was written).
    pub fn release_to(&self, pos: u64) {
        let rd = self.read.load(Ordering::Relaxed);
        let w = self.write.load(Ordering::Acquire);
        let p = pos.clamp(rd, w);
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

    #[cfg(unix)]
    fn dup(r: &Region) -> OwnedFd {
        // SAFETY: duplicating a valid fd.
        unsafe { OwnedFd::from_raw_fd(libc::dup(r.fd().as_raw_fd())) }
    }

    #[cfg(windows)]
    fn dup(r: &Region) -> OwnedHandle {
        r.handle().try_clone_to_owned().unwrap()
    }

    #[test]
    fn layout_is_cache_line_aligned() {
        assert_eq!(std::mem::align_of::<Header>(), 64);
        assert_eq!(std::mem::size_of::<LaneHeader>() % 64, 0);
        assert_eq!(LANES_OFF % 64, 0);
        assert_eq!(TELEMETRY_OFF % 64, 0);
        assert_eq!(RINGS_OFF % 64, 0);
        const { assert!(REGION_LEN == RINGS_OFF + MAX_LANES * 3 * RING_BYTES) };
    }

    #[test]
    fn second_mapping_sees_the_same_memory() {
        let a = Region::create(48_000).unwrap();
        let b = Region::open(dup(&a)).unwrap();
        assert_eq!(b.sample_rate(), 48_000);
        assert_eq!(
            a.lane(3).input().push(&[1.0, 2.0, 3.0], &[4.0, 5.0, 6.0]),
            3
        );
        let (mut l, mut r) = ([0.0; 3], [0.0; 3]);
        assert_eq!(b.lane(3).input().pop(&mut l, &mut r), 3);
        assert_eq!((l, r), ([1.0, 2.0, 3.0], [4.0, 5.0, 6.0]));
        assert_eq!(b.lane(2).input().available(), 0, "lanes are separate");
        b.set_telemetry(2, 1, -12.5);
        assert_eq!(a.telemetry(2, 1), -12.5);
        b.set_current(Some(3));
        assert_eq!(a.current(), Some(3));
        b.lane(5).set_chain_latency(64);
        assert_eq!(a.lane(5).chain_latency(), 64);
    }

    #[test]
    fn rejects_foreign_memory_and_v1_regions() {
        #[cfg(unix)]
        {
            let fd = anonymous_memory().unwrap();
            // SAFETY: sizing our own fresh memory.
            unsafe { libc::ftruncate(fd.as_raw_fd(), REGION_LEN as libc::off_t) };
            assert!(Region::open(fd).is_err());
        }

        // a v1 header (magic, version 1) is refused by version
        let a = Region::create(48_000).unwrap();
        // SAFETY: writing the first 8 bytes of our own region through its mapping.
        unsafe { a.ptr.cast::<[u32; 2]>().write([MAGIC, 1]) };
        let e = Region::open(dup(&a)).unwrap_err();
        assert!(e.to_string().contains("version 1"), "{e}");
    }

    #[test]
    fn full_ring_refuses_more() {
        let a = Region::create(48_000).unwrap();
        let ring = a.lane(0).input();
        let big = vec![0.5; RING_FRAMES + 10];
        assert_eq!(ring.push(&big, &big), RING_FRAMES);
        assert_eq!(ring.push(&[1.0], &[1.0]), 0);
        let (mut l, mut r) = (vec![0.0; 10], vec![0.0; 10]);
        assert_eq!(ring.pop(&mut l, &mut r), 10);
        assert_eq!(ring.push(&big, &big), 10);
    }

    #[test]
    fn peek_and_release() {
        let a = Region::create(48_000).unwrap();
        let r = a.lane(15).output();
        r.push(&[0.0, 1.0, 2.0, 3.0, 4.0], &[0.0, -1.0, -2.0, -3.0, -4.0]);
        let (mut l2, mut r2) = ([0.0; 2], [0.0; 2]);
        assert!(r.peek_at(2, &mut l2, &mut r2));
        assert_eq!((l2, r2), ([2.0, 3.0], [-2.0, -3.0]));
        assert!(!r.peek_at(4, &mut l2, &mut r2), "beyond written data");
        r.release_to(3);
        assert!(!r.peek_at(2, &mut l2, &mut r2), "released data");
        assert_eq!(r.available(), 2);
        r.clear();
        assert_eq!(r.available(), 0);
    }

    #[test]
    fn host_start_lines_up_every_lane() {
        let a = Region::create(48_000).unwrap();
        a.lane(1).input().push(&[1.0; 100], &[1.0; 100]);
        a.host_start();
        let lane = a.lane(1);
        assert_eq!(lane.input().available(), 0, "stale input skipped");
        assert_eq!(lane.output().write_pos(), 100);
        assert_eq!(lane.out_base(), 100);
        assert!(!a.input_waiting());
    }

    proptest::proptest! {
        /// Any sequence of push/pop sizes delivers every frame once, in order, across wraps,
        /// with left and right kept apart.
        #[test]
        fn ring_preserves_order(ops in proptest::collection::vec((0usize..9000, 0usize..9000), 1..60)) {
            let a = Region::create(48_000).unwrap();
            let ring = a.lane(7).input();
            let (mut next_in, mut next_out) = (0u32, 0u32);
            let (mut l, mut r) = (vec![0.0f32; 9000], vec![0.0f32; 9000]);
            for (push, pop) in ops {
                let sl: Vec<f32> = (0..push).map(|i| (next_in + i as u32) as f32).collect();
                let sr: Vec<f32> = sl.iter().map(|x| -x).collect();
                let n = ring.push(&sl, &sr);
                next_in += n as u32;
                let m = ring.pop(&mut l[..pop], &mut r[..pop]);
                for (a, b) in l[..m].iter().zip(&r[..m]) {
                    proptest::prop_assert_eq!(*a, next_out as f32);
                    proptest::prop_assert_eq!(*b, -(next_out as f32));
                    next_out += 1;
                }
            }
        }
    }

    #[test]
    fn two_threads_stream_in_order() {
        let a = std::sync::Arc::new(Region::create(48_000).unwrap());
        let total = 1_000_000u32;
        let p = a.clone();
        let producer = std::thread::spawn(move || {
            let mut next = 0u32;
            let mut chunk = [0.0f32; 333];
            while next < total {
                let n = chunk.len().min((total - next) as usize);
                for (i, c) in chunk[..n].iter_mut().enumerate() {
                    *c = ((next + i as u32) % 1_000_000) as f32;
                }
                let w = p.lane(4).input().push(&chunk[..n], &chunk[..n]);
                next += w as u32;
                if w == 0 {
                    std::thread::yield_now();
                }
            }
        });
        let mut got = 0u32;
        let (mut l, mut r) = ([0.0f32; 517], [0.0f32; 517]);
        while got < total {
            let n = a.lane(4).input().pop(&mut l, &mut r);
            for (v, w) in l[..n].iter().zip(&r[..n]) {
                assert_eq!(*v, (got % 1_000_000) as f32);
                assert_eq!(v, w);
                got += 1;
            }
            if n == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
    }
}
