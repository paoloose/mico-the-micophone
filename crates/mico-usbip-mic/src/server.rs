//! The USB/IP server: exports the Mico device on a local TCP port, and once a host imports
//! it, answers its URBs.
//!
//! Isochronous URBs are paced: a URB of N packets completes when N milliseconds of the
//! device's clock have passed since the end of the previous one on that endpoint (or since it
//! arrived, after a gap). That makes the device keep real time the way hardware does, so the
//! host's audio engine reads Mico Mic at 48 kHz, and the audio for each URB is taken from the
//! [`Source`] when the URB completes.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::descriptors::{self, FRAMES_PER_PACKET, MIC_ENDPOINT, PACKET_BYTES, SINK_ENDPOINT};
use crate::device::{Device, Status};
use crate::protocol::{
    self, Command, DeviceRecord, ECONNRESET, EPIPE, IsoPacket, OP_REP_DEVLIST, OP_REP_IMPORT,
    OP_REQ_DEVLIST, OP_REQ_IMPORT, OpHeader, Submit,
};

/// The bus id the device is exported as (`usbip attach -b 1-1`).
pub const BUSID: &str = "1-1";
/// USB/IP's usual port.
pub const DEFAULT_PORT: u16 = 3240;

/// Where Mico Mic's audio comes from.
pub trait Source: Send + 'static {
    /// Fills `out`, interleaved stereo at 48 kHz, with the next audio.
    fn fill(&mut self, out: &mut [f32]);
}

/// A sine tone on both channels (for tests and the first check of a new install).
#[derive(Debug, Clone)]
pub struct Tone {
    pub frequency: f32,
    pub amplitude: f32,
    phase: f32,
}

impl Tone {
    pub fn new(frequency: f32, amplitude: f32) -> Self {
        Self {
            frequency,
            amplitude,
            phase: 0.0,
        }
    }
}

impl Source for Tone {
    fn fill(&mut self, out: &mut [f32]) {
        let step = self.frequency / descriptors::SAMPLE_RATE as f32;
        for frame in out.chunks_mut(2) {
            let v = self.amplitude * (self.phase * std::f32::consts::TAU).sin();
            frame.fill(v);
            self.phase = (self.phase + step).fract();
        }
    }
}

/// The record the host sees for the device.
pub fn record() -> DeviceRecord {
    let d = descriptors::device();
    DeviceRecord {
        path: "/sys/devices/mico/usb1/1-1".into(),
        busid: BUSID.into(),
        busnum: 1,
        devnum: 2,
        speed: protocol::SPEED_FULL,
        vendor: descriptors::VENDOR_ID,
        product: descriptors::PRODUCT_ID,
        release: descriptors::DEVICE_RELEASE,
        class: (d[4], d[5], d[6]),
        configuration: 1,
        configurations: 1,
        interfaces: descriptors::interfaces().to_vec(),
    }
}

/// A running server; dropping it stops it and drops the host's connection.
pub struct Server {
    addr: SocketAddr,
    status: Arc<Status>,
    stop: Arc<AtomicBool>,
    current: Arc<Mutex<Option<TcpStream>>>,
    thread: Option<JoinHandle<()>>,
    _timer: timer::Resolution,
}

impl Server {
    /// Listens on `addr` (use port 0 for any free port) and serves `source` as Mico Mic.
    pub fn start(addr: impl ToSocketAddrs, source: Box<dyn Source>) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        let addr = listener.local_addr()?;
        let status = Arc::new(Status::default());
        let stop = Arc::new(AtomicBool::new(false));
        let current = Arc::new(Mutex::new(None));
        let source = Arc::new(Mutex::new(source));
        let thread = {
            let (status, stop, current) = (status.clone(), stop.clone(), current.clone());
            std::thread::Builder::new()
                .name("mico-usbip".into())
                .spawn(move || accept(listener, source, status, stop, current))?
        };
        Ok(Self {
            addr,
            status,
            stop,
            current,
            thread: Some(thread),
            _timer: timer::Resolution::fine(),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn status(&self) -> &Arc<Status> {
        &self.status
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(s) = self.current.lock().expect("connection lock").take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        // wake the accept call
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

type SharedSource = Arc<Mutex<Box<dyn Source>>>;

fn accept(
    listener: TcpListener,
    source: SharedSource,
    status: Arc<Status>,
    stop: Arc<AtomicBool>,
    current: Arc<Mutex<Option<TcpStream>>>,
) {
    for conn in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(conn) = conn else { continue };
        // a host on another machine never gets Mico's microphone
        if !conn.peer_addr().is_ok_and(|a| a.ip().is_loopback()) {
            continue;
        }
        let _ = conn.set_nodelay(true);
        if let Ok(c) = conn.try_clone() {
            *current.lock().expect("connection lock") = Some(c);
        }
        if let Err(e) = serve(conn, &source, &status)
            && e.kind() != io::ErrorKind::UnexpectedEof
        {
            tracing::warn!("USB/IP connection ended: {e}");
        }
        status.reset();
        current.lock().expect("connection lock").take();
    }
}

/// One connection: a device list or an import, then (after an import) URBs until the host
/// detaches.
fn serve(mut conn: TcpStream, source: &SharedSource, status: &Arc<Status>) -> io::Result<()> {
    let header = OpHeader::read(&mut conn)?;
    let record = record();
    match header.code {
        OP_REQ_DEVLIST => {
            let mut v = OpHeader::reply(OP_REP_DEVLIST, 0);
            v.extend(1u32.to_be_bytes());
            v.extend(record.encode(true));
            conn.write_all(&v)
        }
        OP_REQ_IMPORT => {
            let mut busid = [0; 32];
            io::Read::read_exact(&mut conn, &mut busid)?;
            if protocol::read_fixed(&busid) != BUSID {
                return conn.write_all(&OpHeader::reply(OP_REP_IMPORT, 1));
            }
            let mut v = OpHeader::reply(OP_REP_IMPORT, 0);
            v.extend(record.encode(false));
            // The host can act on the successful import as soon as it receives this reply.
            // Publish the attachment first. The accept loop resets it if the write fails.
            status.connected.store(true, Ordering::Release);
            conn.write_all(&v)?;
            urbs(conn, source.clone(), status.clone())
        }
        _ => Ok(()),
    }
}

/// An isochronous URB waiting for its frames to pass.
struct Pending {
    submit: Submit,
    start_frame: u64,
    due: Instant,
}

#[derive(Default)]
struct Queue {
    urbs: VecDeque<Pending>,
    /// The next free frame of each endpoint.
    next_frame: [u64; 3],
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    writer: Mutex<TcpStream>,
    epoch: Instant,
}

impl Shared {
    fn send(&self, bytes: &[u8]) -> io::Result<()> {
        self.writer.lock().expect("writer lock").write_all(bytes)
    }

    fn frame_now(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn close(&self) {
        self.queue.lock().expect("queue lock").closed = true;
        self.wake.notify_all();
        let _ = self
            .writer
            .lock()
            .expect("writer lock")
            .shutdown(Shutdown::Both);
    }
}

fn urbs(mut conn: TcpStream, source: SharedSource, status: Arc<Status>) -> io::Result<()> {
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue::default()),
        wake: Condvar::new(),
        writer: Mutex::new(conn.try_clone()?),
        epoch: Instant::now(),
    });
    let pacer = {
        let (shared, status) = (shared.clone(), status.clone());
        std::thread::Builder::new()
            .name("mico-usbip-pacer".into())
            .spawn(move || pace(&shared, &source, &status))?
    };
    let mut device = Device::default();
    let result = (|| loop {
        match Command::read(&mut conn)? {
            Command::Submit(s) => submit(&shared, &mut device, &status, s)?,
            Command::Unlink { seqnum, unlink } => {
                let mut q = shared.queue.lock().expect("queue lock");
                let found = q.urbs.iter().position(|p| p.submit.seqnum == unlink);
                let status_code = match found {
                    Some(i) => {
                        q.urbs.remove(i);
                        -ECONNRESET
                    }
                    None => 0,
                };
                drop(q);
                shared.send(&protocol::ret_unlink(seqnum, status_code))?;
            }
        }
    })();
    shared.close();
    let _ = pacer.join();
    result
}

fn submit(shared: &Shared, device: &mut Device, status: &Status, s: Submit) -> io::Result<()> {
    if s.ep == 0 {
        let reply = match device.control(s.setup, &s.data, status) {
            Ok(data) => protocol::ret_submit(&s, 0, &data, 0, &[]),
            Err(_) => protocol::ret_submit(&s, -EPIPE, &[], 0, &[]),
        };
        return shared.send(&reply);
    }
    let known = (s.ep == MIC_ENDPOINT && s.direction == protocol::DIR_IN)
        || (s.ep == SINK_ENDPOINT && s.direction == protocol::DIR_OUT);
    if !known || !s.is_iso() {
        return shared.send(&protocol::ret_submit(&s, -EPIPE, &[], 0, &[]));
    }
    let n = s.packets.len() as u64;
    if s.ep == MIC_ENDPOINT {
        status.mic_urb_packets.store(n as u32, Ordering::Relaxed);
    }
    let now = shared.frame_now();
    let mut q = shared.queue.lock().expect("queue lock");
    let ep = s.ep as usize;
    let start = q.next_frame[ep].max(now);
    q.next_frame[ep] = start + n;
    let due = shared.epoch + Duration::from_millis(start + n);
    q.urbs.push_back(Pending {
        submit: s,
        start_frame: start,
        due,
    });
    publish_queue(&q, status);
    drop(q);
    shared.wake.notify_all();
    Ok(())
}

fn publish_queue(q: &Queue, status: &Status) {
    let mic = q
        .urbs
        .iter()
        .filter(|p| p.submit.ep == MIC_ENDPOINT)
        .count();
    status.mic_urbs_queued.store(mic as u32, Ordering::Relaxed);
}

/// Completes URBs as their frames pass.
fn pace(shared: &Shared, source: &SharedSource, status: &Status) {
    let mut audio = Vec::new();
    let mut bytes = Vec::new();
    loop {
        let mut q = shared.queue.lock().expect("queue lock");
        let done = loop {
            if q.closed {
                return;
            }
            let now = Instant::now();
            let due: Vec<usize> = (0..q.urbs.len())
                .filter(|&i| q.urbs[i].due <= now)
                .collect();
            if !due.is_empty() {
                let mut taken = Vec::with_capacity(due.len());
                for i in due.into_iter().rev() {
                    taken.push(q.urbs.remove(i).expect("index in range"));
                }
                taken.sort_by_key(|p| p.due);
                break taken;
            }
            match q.urbs.iter().map(|p| p.due).min() {
                Some(next) => {
                    q = shared
                        .wake
                        .wait_timeout(q, next.saturating_duration_since(now))
                        .expect("queue lock")
                        .0;
                }
                None => q = shared.wake.wait(q).expect("queue lock"),
            }
        };
        publish_queue(&q, status);
        drop(q);
        for p in done {
            let reply = complete(&p, source, status, &mut audio, &mut bytes);
            if shared.send(&reply).is_err() {
                shared.close();
                return;
            }
        }
    }
}

/// The reply for a URB whose frames passed: Mico Mic's audio, or the sink's packets taken.
fn complete(
    p: &Pending,
    source: &SharedSource,
    status: &Status,
    audio: &mut Vec<f32>,
    bytes: &mut Vec<u8>,
) -> Vec<u8> {
    let s = &p.submit;
    let start = p.start_frame as i32;
    if s.ep == SINK_ENDPOINT {
        let packets: Vec<IsoPacket> = s
            .packets
            .iter()
            .map(|k| IsoPacket {
                actual_length: k.length,
                status: 0,
                ..*k
            })
            .collect();
        let got: u64 = packets.iter().map(|k| k.actual_length as u64).sum();
        status.sink_bytes.fetch_add(got, Ordering::Relaxed);
        return protocol::ret_submit(s, 0, &[], start, &packets);
    }
    let packets: Vec<IsoPacket> = s
        .packets
        .iter()
        .map(|k| IsoPacket {
            actual_length: (k.length as usize).min(PACKET_BYTES) as u32,
            status: 0,
            ..*k
        })
        .collect();
    let total: usize = packets.iter().map(|k| k.actual_length as usize).sum();
    let frames = total / descriptors::BYTES_PER_FRAME;
    audio.clear();
    audio.resize(frames * descriptors::CHANNELS, 0.0);
    source.lock().expect("source lock").fill(audio);
    bytes.clear();
    for &v in audio.iter() {
        let i = (v.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        bytes.extend(i.to_le_bytes());
    }
    status
        .mic_packets
        .fetch_add(packets.len() as u64, Ordering::Relaxed);
    debug_assert_eq!(bytes.len(), total);
    debug_assert!(frames <= packets.len() * FRAMES_PER_PACKET);
    protocol::ret_submit(s, 0, bytes, start, &packets)
}

/// Asks Windows for 1 ms timer resolution while the server runs, so URBs complete on time
/// (the default resolution is 15.6 ms).
mod timer {
    pub struct Resolution(());

    impl Resolution {
        pub fn fine() -> Self {
            #[cfg(windows)]
            // SAFETY: plain call; undone in Drop.
            unsafe {
                windows_sys::Win32::Media::timeBeginPeriod(1);
            }
            Self(())
        }
    }

    impl Drop for Resolution {
        fn drop(&mut self) {
            #[cfg(windows)]
            // SAFETY: matches the call in `fine`.
            unsafe {
                windows_sys::Win32::Media::timeEndPeriod(1);
            }
        }
    }
}
