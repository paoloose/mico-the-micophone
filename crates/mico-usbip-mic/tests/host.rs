//! The server against a USB/IP host written from the protocol: what usbip-win2 does when it
//! attaches Mico, opens Mico Mic and reads it.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use mico_usbip_mic::descriptors::{self, MIC_ENDPOINT, PACKET_BYTES, SINK_ENDPOINT};
use mico_usbip_mic::protocol::host::{self, Reply};
use mico_usbip_mic::protocol::{
    self, DIR_IN, DIR_OUT, IsoPacket, OP_REP_DEVLIST, OP_REP_IMPORT, OP_REQ_DEVLIST, OpHeader,
};
use mico_usbip_mic::{BUSID, Server, Source};

/// Counts up, one step per frame, so the order of the audio can be checked.
struct Ramp(f32);

impl Source for Ramp {
    fn fill(&mut self, out: &mut [f32]) {
        for frame in out.chunks_mut(2) {
            frame.fill(self.0);
            self.0 = (self.0 + 1.0 / 32767.0) % 0.5;
        }
    }
}

fn start() -> Server {
    Server::start("127.0.0.1:0", Box::new(Ramp(0.0))).unwrap()
}

/// A host that imported the device and keeps track of its URBs.
struct Host {
    conn: TcpStream,
    seq: u32,
    urbs: HashMap<u32, (u32, u32)>,
}

impl Host {
    fn attach(server: &Server) -> Self {
        let mut conn = TcpStream::connect(server.local_addr()).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        conn.write_all(&host::import(BUSID)).unwrap();
        let h = OpHeader::read(&mut conn).unwrap();
        assert_eq!((h.code, h.status), (OP_REP_IMPORT, 0));
        let mut record = [0; 312];
        conn.read_exact(&mut record).unwrap();
        assert_eq!(protocol::read_fixed(&record[256..288]), BUSID);
        Self {
            conn,
            seq: 0,
            urbs: HashMap::new(),
        }
    }

    fn send(
        &mut self,
        dir: u32,
        ep: u32,
        len: u32,
        setup: [u8; 8],
        data: &[u8],
        packets: &[IsoPacket],
    ) -> u32 {
        self.seq += 1;
        let seq = self.seq;
        self.urbs.insert(seq, (dir, packets.len() as u32));
        self.conn
            .write_all(&host::submit(seq, dir, ep, len, setup, data, packets))
            .unwrap();
        seq
    }

    fn reply(&mut self) -> Reply {
        let urbs = self.urbs.clone();
        host::read_reply(&mut self.conn, |s| urbs[&s]).unwrap()
    }

    /// A control request, answered at once.
    fn control(&mut self, setup: [u8; 8]) -> (i32, Vec<u8>) {
        let len = u16::from_le_bytes([setup[6], setup[7]]) as u32;
        let dir = if setup[0] & 0x80 != 0 {
            DIR_IN
        } else {
            DIR_OUT
        };
        let seq = self.send(dir, 0, if dir == DIR_IN { len } else { 0 }, setup, &[], &[]);
        match self.reply() {
            Reply::Submit {
                seqnum,
                status,
                data,
                ..
            } => {
                assert_eq!(seqnum, seq);
                (status, data)
            }
            r => panic!("unexpected {r:?}"),
        }
    }

    fn iso(&mut self, dir: u32, ep: u32, n: usize) -> u32 {
        let packets: Vec<IsoPacket> = (0..n)
            .map(|i| IsoPacket {
                offset: (i * 196) as u32,
                length: 196,
                ..Default::default()
            })
            .collect();
        let len = (n * 196) as u32;
        let data = if dir == DIR_OUT {
            vec![0u8; len as usize]
        } else {
            Vec::new()
        };
        self.send(dir, ep, len, [0; 8], &data, &packets)
    }
}

#[test]
fn the_device_list_shows_mico() {
    let server = start();
    let mut conn = TcpStream::connect(server.local_addr()).unwrap();
    conn.write_all(&host::op_request(OP_REQ_DEVLIST)).unwrap();
    let h = OpHeader::read(&mut conn).unwrap();
    assert_eq!((h.code, h.status), (OP_REP_DEVLIST, 0));
    let mut rest = Vec::new();
    conn.read_to_end(&mut rest).unwrap();
    assert_eq!(u32::from_be_bytes(rest[..4].try_into().unwrap()), 1);
    assert_eq!(rest.len(), 4 + 312 + 3 * 4);
    let vendor = u16::from_be_bytes([rest[4 + 300], rest[4 + 301]]);
    assert_eq!(vendor, descriptors::VENDOR_ID);
}

#[test]
fn a_wrong_bus_id_is_refused() {
    let server = start();
    let mut conn = TcpStream::connect(server.local_addr()).unwrap();
    conn.write_all(&host::import("2-1")).unwrap();
    assert_eq!(OpHeader::read(&mut conn).unwrap().status, 1);
}

#[test]
fn the_host_reads_the_descriptors_and_opens_the_mic() {
    let server = start();
    let mut h = Host::attach(&server);
    assert!(server.status().connected.load(Ordering::Acquire));
    let (status, dev) = h.control([0x80, 6, 0, 1, 0, 0, 18, 0]);
    assert_eq!((status, dev.len()), (0, 18));
    let (_, head) = h.control([0x80, 6, 0, 2, 0, 0, 9, 0]);
    let total = u16::from_le_bytes([head[2], head[3]]);
    let (_, config) = h.control([0x80, 6, 0, 2, 0, 0, total as u8, (total >> 8) as u8]);
    assert_eq!(config, descriptors::configuration());
    // a device qualifier: a full-speed device stalls
    assert_eq!(h.control([0x80, 6, 0, 6, 0, 0, 10, 0]).0, -protocol::EPIPE);
    h.control([0, 9, 1, 0, 0, 0, 0, 0]);
    assert!(!server.status().mic_open.load(Ordering::Relaxed));
    h.control([1, 11, 1, 0, 1, 0, 0, 0]);
    assert!(server.status().mic_open.load(Ordering::Relaxed));
}

#[test]
fn mic_urbs_complete_in_real_time_with_the_audio_in_order() {
    let server = start();
    let mut h = Host::attach(&server);
    h.control([1, 11, 1, 0, 1, 0, 0, 0]);
    let t0 = Instant::now();
    // the host keeps three 10 ms URBs queued, like an audio driver
    let mut queued: Vec<u32> = (0..3).map(|_| h.iso(DIR_IN, MIC_ENDPOINT, 10)).collect();
    let mut samples = Vec::new();
    let mut frames = Vec::new();
    for _ in 0..20 {
        let Reply::Submit {
            seqnum,
            status,
            actual_length,
            start_frame,
            data,
            packets,
        } = h.reply()
        else {
            panic!("expected a submit reply")
        };
        assert_eq!(seqnum, queued.remove(0), "URBs complete in order");
        assert_eq!(status, 0);
        assert_eq!(packets.len(), 10);
        assert!(
            packets
                .iter()
                .all(|p| p.actual_length as usize == PACKET_BYTES)
        );
        assert_eq!(actual_length as usize, 10 * PACKET_BYTES);
        frames.push(start_frame);
        samples.extend(data.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])));
        queued.push(h.iso(DIR_IN, MIC_ENDPOINT, 10));
    }
    let elapsed = t0.elapsed();
    // 200 ms of audio took about 200 ms: paced, not as fast as the host asks
    assert!(
        elapsed >= Duration::from_millis(195) && elapsed < Duration::from_millis(400),
        "took {elapsed:?}"
    );
    // back to back on the device's frame counter
    for w in frames.windows(2) {
        assert_eq!(w[1] - w[0], 10);
    }
    // 200 ms of 48 kHz stereo, the ramp unbroken (each frame's two channels are equal)
    assert_eq!(samples.len(), 200 * 48 * 2);
    for f in samples.chunks(2) {
        assert_eq!(f[0], f[1]);
    }
    let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
    let steps_ok = left
        .windows(2)
        .filter(|w| w[1] == w[0] + 1 || w[1] < w[0])
        .count();
    assert_eq!(steps_ok, left.len() - 1, "audio in order");
    assert!(server.status().mic_packets.load(Ordering::Relaxed) >= 200);
    assert_eq!(server.status().mic_urb_packets.load(Ordering::Relaxed), 10);
}

#[test]
fn an_unlinked_urb_is_cancelled_and_never_completes() {
    let server = start();
    let mut h = Host::attach(&server);
    let first = h.iso(DIR_IN, MIC_ENDPOINT, 50);
    let second = h.iso(DIR_IN, MIC_ENDPOINT, 50);
    h.seq += 1;
    let unlink_seq = h.seq;
    h.conn.write_all(&host::unlink(unlink_seq, second)).unwrap();
    assert_eq!(
        h.reply(),
        Reply::Unlink {
            seqnum: unlink_seq,
            status: -protocol::ECONNRESET
        }
    );
    let Reply::Submit { seqnum, .. } = h.reply() else {
        panic!()
    };
    assert_eq!(seqnum, first);
    // nothing else arrives
    h.conn
        .set_read_timeout(Some(Duration::from_millis(150)))
        .unwrap();
    let mut b = [0; 1];
    assert!(h.conn.read(&mut b).is_err());
}

#[test]
fn the_sink_takes_what_apps_play_and_drops_it() {
    let server = start();
    let mut h = Host::attach(&server);
    h.control([1, 11, 1, 0, 2, 0, 0, 0]);
    assert!(server.status().sink_open.load(Ordering::Relaxed));
    let seq = h.iso(DIR_OUT, SINK_ENDPOINT, 4);
    let Reply::Submit {
        seqnum,
        status,
        actual_length,
        data,
        packets,
        ..
    } = h.reply()
    else {
        panic!()
    };
    assert_eq!((seqnum, status, actual_length), (seq, 0, 4 * 196));
    assert!(data.is_empty());
    assert!(packets.iter().all(|p| p.actual_length == 196));
    assert_eq!(server.status().sink_bytes.load(Ordering::Relaxed), 4 * 196);
}

#[test]
fn a_detached_host_can_attach_again() {
    let server = start();
    {
        let mut h = Host::attach(&server);
        h.control([1, 11, 1, 0, 1, 0, 0, 0]);
        assert!(server.status().mic_open.load(Ordering::Relaxed));
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while server.status().connected.load(Ordering::Acquire) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!server.status().connected.load(Ordering::Acquire));
    assert!(!server.status().mic_open.load(Ordering::Relaxed));
    let mut h = Host::attach(&server);
    assert_eq!(h.control([0x80, 6, 0, 1, 0, 0, 18, 0]).0, 0);
}
