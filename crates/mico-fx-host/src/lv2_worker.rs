//! LV2 Worker: plugins that do slow things (load an impulse response, a sample) off the audio
//! thread. `schedule_work` (from `run`) queues a request without blocking; a thread of the
//! instance runs the plugin's `work`, whose replies reach the plugin through `work_response`
//! before its next `run` (then `end_run`).

use std::cell::UnsafeCell;
use std::ffi::{CStr, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

pub(crate) const SCHEDULE: &CStr = c"http://lv2plug.in/ns/ext/worker#schedule";
pub(crate) const INTERFACE: &CStr = c"http://lv2plug.in/ns/ext/worker#interface";

const SUCCESS: u32 = 0;
const NO_SPACE: u32 = 2;
/// Bytes of requests (and of replies) that can wait.
const RING: usize = 1 << 16;

type RespondFn = unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32;

#[repr(C)]
pub(crate) struct Schedule {
    handle: *mut c_void,
    schedule_work: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
}

#[repr(C)]
pub(crate) struct Interface {
    work: unsafe extern "C" fn(*mut c_void, RespondFn, *mut c_void, u32, *const c_void) -> u32,
    work_response: unsafe extern "C" fn(*mut c_void, u32, *const c_void) -> u32,
    end_run: Option<unsafe extern "C" fn(*mut c_void) -> u32>,
}

/// Writes `[size][bytes]` into a ring in one commit (the reader never sees half a message),
/// or nothing when it does not fit.
fn push(ring: &mut rtrb::Producer<u8>, data: &[u8]) -> bool {
    let Ok(mut chunk) = ring.write_chunk(4 + data.len()) else {
        return false;
    };
    let (a, b) = chunk.as_mut_slices();
    let bytes = (data.len() as u32).to_ne_bytes();
    for (slot, v) in a
        .iter_mut()
        .chain(b.iter_mut())
        .zip(bytes.iter().chain(data))
    {
        *slot = *v;
    }
    chunk.commit_all();
    true
}

/// Reads one `[size][bytes]` message into `out` (which keeps its capacity).
fn pop(ring: &mut rtrb::Consumer<u8>, out: &mut Vec<u8>) -> bool {
    if ring.slots() < 4 {
        return false;
    }
    let mut size = [0u8; 4];
    for b in &mut size {
        *b = ring.pop().unwrap_or(0);
    }
    let size = u32::from_ne_bytes(size) as usize;
    out.clear();
    for _ in 0..size {
        match ring.pop() {
            Ok(b) if out.len() < out.capacity() => out.push(b),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    true
}

/// The audio thread's end: requests out, replies in.
struct AudioSide {
    requests: rtrb::Producer<u8>,
}

unsafe extern "C" fn schedule_work(handle: *mut c_void, size: u32, data: *const c_void) -> u32 {
    // SAFETY: `handle` is the AudioSide of `Worker`, used only from the plugin's `run` (the
    // audio thread); `data` holds `size` bytes.
    unsafe {
        let side = &mut *handle.cast::<UnsafeCell<AudioSide>>();
        let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size as usize);
        if push(&mut side.get_mut().requests, bytes) {
            SUCCESS
        } else {
            NO_SPACE
        }
    }
}

unsafe extern "C" fn respond(handle: *mut c_void, size: u32, data: *const c_void) -> u32 {
    // SAFETY: `handle` is the worker thread's reply ring; `data` holds `size` bytes.
    unsafe {
        let ring = &mut *handle.cast::<rtrb::Producer<u8>>();
        let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size as usize);
        if push(ring, bytes) { SUCCESS } else { NO_SPACE }
    }
}

pub(crate) struct Worker {
    /// The `worker#schedule` feature's data; its address is given to the plugin.
    pub(crate) schedule: Box<Schedule>,
    audio: Box<UnsafeCell<AudioSide>>,
    pending: Option<(rtrb::Consumer<u8>, rtrb::Producer<u8>)>,
    replies: rtrb::Consumer<u8>,
    scratch: Vec<u8>,
    interface: *const Interface,
    instance: *mut c_void,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(crate) fn new() -> Self {
        let (requests, request_rx) = rtrb::RingBuffer::new(RING);
        let (reply_tx, replies) = rtrb::RingBuffer::new(RING);
        let mut audio = Box::new(UnsafeCell::new(AudioSide { requests }));
        let schedule = Box::new(Schedule {
            handle: audio.get_mut() as *mut AudioSide as *mut c_void,
            schedule_work,
        });
        Self {
            schedule,
            audio,
            pending: Some((request_rx, reply_tx)),
            replies,
            scratch: Vec::with_capacity(RING),
            interface: std::ptr::null(),
            instance: std::ptr::null_mut(),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
        }
    }

    /// Starts the worker thread for an instance whose `extension_data` gave `interface`.
    pub(crate) fn start(&mut self, instance: *mut c_void, interface: *const c_void) {
        let Some((mut requests, mut replies)) = self.pending.take() else {
            return;
        };
        if interface.is_null() {
            return;
        }
        self.interface = interface.cast();
        self.instance = instance;
        let stop = self.stop.clone();
        let (inst, iface) = (instance as usize, interface as usize);
        self.thread = std::thread::Builder::new()
            .name("mico-lv2-worker".into())
            .spawn(move || {
                let iface = iface as *const Interface;
                let mut buf = Vec::with_capacity(RING);
                while !stop.load(Ordering::Acquire) {
                    if !pop(&mut requests, &mut buf) {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    // SAFETY: the instance outlives this thread (joined before it is freed);
                    // LV2 Worker runs `work` concurrently with `run` by design.
                    unsafe {
                        ((*iface).work)(
                            inst as *mut c_void,
                            respond,
                            (&mut replies as *mut rtrb::Producer<u8>).cast(),
                            buf.len() as u32,
                            buf.as_ptr().cast(),
                        );
                    }
                }
            })
            .ok();
    }

    /// Before `run`, on the audio thread: hands the plugin its replies.
    pub(crate) fn deliver(&mut self) {
        if self.interface.is_null() {
            return;
        }
        while pop(&mut self.replies, &mut self.scratch) {
            // SAFETY: audio thread, between runs, as LV2 Worker requires.
            unsafe {
                ((*self.interface).work_response)(
                    self.instance,
                    self.scratch.len() as u32,
                    self.scratch.as_ptr().cast(),
                );
            }
        }
    }

    /// After `run`, on the audio thread.
    pub(crate) fn end_run(&mut self) {
        if self.interface.is_null() {
            return;
        }
        // SAFETY: audio thread, right after `run`.
        unsafe {
            if let Some(end) = (*self.interface).end_run {
                end(self.instance);
            }
        }
    }

    /// Stops the thread; call before the instance is freed.
    pub(crate) fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
        let _ = &self.audio;
    }
}

// SAFETY: the audio side is used only by the thread running the plugin; the worker thread
// owns its own ends of the rings.
unsafe impl Send for Worker {}
