//! The USB/IP wire protocol (version 1.1.1), as the Linux kernel documents it
//! (`Documentation/usb/usbip_protocol.rst`): the operations before a device is imported, then
//! URB commands and replies. Every field is big-endian; the 8 setup bytes are USB's own
//! little-endian packet.

use std::io::{self, Read};

pub const VERSION: u16 = 0x0111;
pub const OP_REQ_DEVLIST: u16 = 0x8005;
pub const OP_REP_DEVLIST: u16 = 0x0005;
pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;

pub const CMD_SUBMIT: u32 = 1;
pub const CMD_UNLINK: u32 = 2;
pub const RET_SUBMIT: u32 = 3;
pub const RET_UNLINK: u32 = 4;

pub const DIR_OUT: u32 = 0;
pub const DIR_IN: u32 = 1;

/// Linux error numbers the protocol carries (negated in `status`).
pub const EPIPE: i32 = 32;
pub const ECONNRESET: i32 = 104;

/// `speed` in the device record: full speed (12 Mbit/s, 1 ms frames).
pub const SPEED_FULL: u32 = 2;

/// The header every operation starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpHeader {
    pub version: u16,
    pub code: u16,
    pub status: u32,
}

impl OpHeader {
    pub fn read(r: &mut impl Read) -> io::Result<Self> {
        let mut b = [0; 8];
        r.read_exact(&mut b)?;
        Ok(Self {
            version: u16::from_be_bytes([b[0], b[1]]),
            code: u16::from_be_bytes([b[2], b[3]]),
            status: u32::from_be_bytes([b[4], b[5], b[6], b[7]]),
        })
    }

    pub fn reply(code: u16, status: u32) -> Vec<u8> {
        let mut v = Vec::with_capacity(8);
        v.extend(VERSION.to_be_bytes());
        v.extend(code.to_be_bytes());
        v.extend(status.to_be_bytes());
        v
    }
}

/// What the device list and an import report about the exported device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRecord {
    pub path: String,
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    pub speed: u32,
    pub vendor: u16,
    pub product: u16,
    pub release: u16,
    pub class: (u8, u8, u8),
    pub configuration: u8,
    pub configurations: u8,
    pub interfaces: Vec<(u8, u8, u8)>,
}

impl DeviceRecord {
    /// The 312-byte record (`with_interfaces` adds 4 bytes per interface, for the list).
    pub fn encode(&self, with_interfaces: bool) -> Vec<u8> {
        let mut v = Vec::with_capacity(312 + 4 * self.interfaces.len());
        v.extend(fixed::<256>(&self.path));
        v.extend(fixed::<32>(&self.busid));
        v.extend(self.busnum.to_be_bytes());
        v.extend(self.devnum.to_be_bytes());
        v.extend(self.speed.to_be_bytes());
        v.extend(self.vendor.to_be_bytes());
        v.extend(self.product.to_be_bytes());
        v.extend(self.release.to_be_bytes());
        v.extend([self.class.0, self.class.1, self.class.2]);
        v.extend([
            self.configuration,
            self.configurations,
            self.interfaces.len() as u8,
        ]);
        if with_interfaces {
            for &(c, s, p) in &self.interfaces {
                v.extend([c, s, p, 0]);
            }
        }
        v
    }

    /// The id URBs carry for this device.
    pub fn devid(&self) -> u32 {
        (self.busnum << 16) | self.devnum
    }
}

/// `s` in a zero-padded field of `N` bytes (always NUL-terminated).
fn fixed<const N: usize>(s: &str) -> [u8; N] {
    let mut b = [0; N];
    let n = s.len().min(N - 1);
    b[..n].copy_from_slice(&s.as_bytes()[..n]);
    b
}

/// Reads a NUL-padded string field.
pub fn read_fixed(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

/// One isochronous packet of a URB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IsoPacket {
    pub offset: u32,
    pub length: u32,
    pub actual_length: u32,
    pub status: i32,
}

impl IsoPacket {
    fn read(b: &[u8]) -> Self {
        let w = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Self {
            offset: w(0),
            length: w(4),
            actual_length: w(8),
            status: w(12) as i32,
        }
    }

    fn write(&self, v: &mut Vec<u8>) {
        v.extend(self.offset.to_be_bytes());
        v.extend(self.length.to_be_bytes());
        v.extend(self.actual_length.to_be_bytes());
        v.extend(self.status.to_be_bytes());
    }
}

/// A command from the host, after a device is imported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Submit(Submit),
    Unlink { seqnum: u32, unlink: u32 },
}

/// `USBIP_CMD_SUBMIT`: a URB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submit {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: u32,
    pub ep: u32,
    pub transfer_flags: u32,
    pub length: u32,
    pub start_frame: i32,
    /// As the host sent it: 0 or `0xffffffff` for transfers that are not isochronous.
    pub number_of_packets: u32,
    pub interval: i32,
    pub setup: [u8; 8],
    /// The data of an OUT transfer.
    pub data: Vec<u8>,
    pub packets: Vec<IsoPacket>,
}

impl Submit {
    pub fn is_iso(&self) -> bool {
        iso_count(self.number_of_packets) > 0
    }
}

fn iso_count(n: u32) -> usize {
    if n == u32::MAX { 0 } else { n as usize }
}

/// The most isochronous packets one URB may carry (more is a broken stream).
const MAX_PACKETS: usize = 1024;
/// The largest transfer accepted.
const MAX_LENGTH: u32 = 1 << 20;

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

impl Command {
    /// Reads one command (header, then any OUT data and isochronous packets).
    pub fn read(r: &mut impl Read) -> io::Result<Self> {
        let mut h = [0; 48];
        r.read_exact(&mut h)?;
        let w = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        match w(0) {
            CMD_SUBMIT => {
                let mut s = Submit {
                    seqnum: w(4),
                    devid: w(8),
                    direction: w(12),
                    ep: w(16),
                    transfer_flags: w(20),
                    length: w(24),
                    start_frame: w(28) as i32,
                    number_of_packets: w(32),
                    interval: w(36) as i32,
                    setup: h[40..48].try_into().expect("8 bytes"),
                    data: Vec::new(),
                    packets: Vec::new(),
                };
                if s.length > MAX_LENGTH {
                    return Err(bad("transfer too long"));
                }
                if s.direction == DIR_OUT && s.length > 0 {
                    s.data = vec![0; s.length as usize];
                    r.read_exact(&mut s.data)?;
                }
                let n = iso_count(s.number_of_packets);
                if n > MAX_PACKETS {
                    return Err(bad("too many isochronous packets"));
                }
                if n > 0 {
                    let mut b = vec![0; n * 16];
                    r.read_exact(&mut b)?;
                    s.packets = b.chunks(16).map(IsoPacket::read).collect();
                }
                Ok(Command::Submit(s))
            }
            CMD_UNLINK => Ok(Command::Unlink {
                seqnum: w(4),
                unlink: w(20),
            }),
            other => Err(bad(&format!("unknown command {other}"))),
        }
    }
}

/// `USBIP_RET_SUBMIT` for `submit`: its status, the data of an IN transfer (packed: each
/// isochronous packet's actual bytes in turn) and its packets.
pub fn ret_submit(
    submit: &Submit,
    status: i32,
    data: &[u8],
    start_frame: i32,
    packets: &[IsoPacket],
) -> Vec<u8> {
    let actual = if packets.is_empty() {
        if submit.direction == DIR_IN {
            data.len() as u32
        } else {
            submit.length
        }
    } else {
        packets.iter().map(|p| p.actual_length).sum()
    };
    let mut v = Vec::with_capacity(48 + data.len() + packets.len() * 16);
    for x in [RET_SUBMIT, submit.seqnum, 0, 0, 0] {
        v.extend(x.to_be_bytes());
    }
    v.extend(status.to_be_bytes());
    v.extend(actual.to_be_bytes());
    v.extend(start_frame.to_be_bytes());
    v.extend(submit.number_of_packets.to_be_bytes());
    v.extend(0u32.to_be_bytes()); // error count
    v.extend([0; 8]);
    if submit.direction == DIR_IN {
        v.extend(data);
    }
    for p in packets {
        p.write(&mut v);
    }
    v
}

/// `USBIP_RET_UNLINK`: `status` is `-ECONNRESET` when the URB was cancelled, 0 when it had
/// already completed.
pub fn ret_unlink(seqnum: u32, status: i32) -> Vec<u8> {
    let mut v = Vec::with_capacity(48);
    for x in [RET_UNLINK, seqnum, 0, 0, 0] {
        v.extend(x.to_be_bytes());
    }
    v.extend(status.to_be_bytes());
    v.extend([0; 24]);
    v
}

/// Host side of the protocol, for tests and tools: encodes what a USB/IP client sends and
/// decodes what the device returns.
pub mod host {
    use super::*;

    pub fn op_request(code: u16) -> Vec<u8> {
        OpHeader::reply(code, 0)
    }

    pub fn import(busid: &str) -> Vec<u8> {
        let mut v = op_request(OP_REQ_IMPORT);
        v.extend(fixed::<32>(busid));
        v
    }

    /// A `USBIP_CMD_SUBMIT` with OUT `data` (empty for IN) and isochronous `packets`.
    pub fn submit(
        seqnum: u32,
        direction: u32,
        ep: u32,
        length: u32,
        setup: [u8; 8],
        data: &[u8],
        packets: &[IsoPacket],
    ) -> Vec<u8> {
        let mut v = Vec::new();
        for x in [CMD_SUBMIT, seqnum, 0x0001_0002, direction, ep, 0, length] {
            v.extend(x.to_be_bytes());
        }
        v.extend(0i32.to_be_bytes()); // start frame
        v.extend((packets.len() as u32).to_be_bytes());
        v.extend(1i32.to_be_bytes()); // interval
        v.extend(setup);
        v.extend(data);
        for p in packets {
            p.write(&mut v);
        }
        v
    }

    pub fn unlink(seqnum: u32, target: u32) -> Vec<u8> {
        let mut v = Vec::new();
        for x in [CMD_UNLINK, seqnum, 0x0001_0002, 0, 0, target] {
            v.extend(x.to_be_bytes());
        }
        v.extend([0; 24]);
        v
    }

    /// A device's reply.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Reply {
        Submit {
            seqnum: u32,
            status: i32,
            actual_length: u32,
            start_frame: i32,
            data: Vec<u8>,
            packets: Vec<IsoPacket>,
        },
        Unlink {
            seqnum: u32,
            status: i32,
        },
    }

    /// Reads one reply; `direction` and `number_of_packets` of the URB it answers tell how
    /// much follows the header (as a real client knows from its own URB).
    pub fn read_reply(
        r: &mut impl Read,
        direction_of: impl Fn(u32) -> (u32, u32),
    ) -> io::Result<Reply> {
        let mut h = [0; 48];
        r.read_exact(&mut h)?;
        let w = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let seqnum = w(4);
        match w(0) {
            RET_SUBMIT => {
                let (direction, _) = direction_of(seqnum);
                let actual_length = w(24);
                let n = iso_count(w(32));
                let mut data = Vec::new();
                if direction == DIR_IN {
                    data = vec![0; actual_length as usize];
                    r.read_exact(&mut data)?;
                }
                let mut b = vec![0; n * 16];
                r.read_exact(&mut b)?;
                Ok(Reply::Submit {
                    seqnum,
                    status: w(20) as i32,
                    actual_length,
                    start_frame: w(28) as i32,
                    data,
                    packets: b.chunks(16).map(IsoPacket::read).collect(),
                })
            }
            RET_UNLINK => Ok(Reply::Unlink {
                seqnum,
                status: w(20) as i32,
            }),
            other => Err(bad(&format!("unknown reply {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_submit_reads_back_with_its_data_and_packets() {
        let packets = [IsoPacket {
            offset: 0,
            length: 196,
            ..Default::default()
        }; 3];
        let bytes = host::submit(7, DIR_OUT, 2, 588, [0; 8], &[5; 588], &packets);
        let Command::Submit(s) = Command::read(&mut &bytes[..]).unwrap() else {
            panic!("not a submit")
        };
        assert_eq!(
            (s.seqnum, s.direction, s.ep, s.length),
            (7, DIR_OUT, 2, 588)
        );
        assert_eq!(s.data.len(), 588);
        assert_eq!(s.packets.len(), 3);
        assert!(s.is_iso());
    }

    #[test]
    fn a_non_iso_submit_may_say_no_packets_either_way() {
        for n in [0u32, u32::MAX] {
            let mut bytes = host::submit(1, DIR_IN, 0, 18, [0x80, 6, 0, 1, 0, 0, 18, 0], &[], &[]);
            bytes[32..36].copy_from_slice(&n.to_be_bytes());
            let Command::Submit(s) = Command::read(&mut &bytes[..]).unwrap() else {
                panic!()
            };
            assert!(!s.is_iso());
            assert_eq!(s.setup[1], 6);
        }
    }

    #[test]
    fn an_iso_reply_packs_the_data_and_sums_the_lengths() {
        let packets = vec![
            IsoPacket {
                offset: 0,
                length: 196,
                ..Default::default()
            },
            IsoPacket {
                offset: 196,
                length: 196,
                ..Default::default()
            },
        ];
        let bytes = host::submit(9, DIR_IN, 1, 392, [0; 8], &[], &packets);
        let Command::Submit(s) = Command::read(&mut &bytes[..]).unwrap() else {
            panic!()
        };
        let done: Vec<_> = s
            .packets
            .iter()
            .map(|p| IsoPacket {
                actual_length: 192,
                ..*p
            })
            .collect();
        let reply = ret_submit(&s, 0, &[1; 384], 40, &done);
        let r = host::read_reply(&mut &reply[..], |_| (DIR_IN, 2)).unwrap();
        let host::Reply::Submit {
            seqnum,
            actual_length,
            data,
            packets,
            start_frame,
            ..
        } = r
        else {
            panic!()
        };
        assert_eq!((seqnum, actual_length, start_frame), (9, 384, 40));
        assert_eq!(data.len(), 384);
        assert_eq!(packets[1].offset, 196);
    }

    #[test]
    fn the_device_record_is_312_bytes_plus_interfaces() {
        let d = DeviceRecord {
            path: "/sys/devices/mico".into(),
            busid: "1-1".into(),
            busnum: 1,
            devnum: 2,
            speed: SPEED_FULL,
            vendor: 0x1209,
            product: 1,
            release: 0x100,
            class: (0, 0, 0),
            configuration: 1,
            configurations: 1,
            interfaces: vec![(1, 1, 0), (1, 2, 0)],
        };
        assert_eq!(d.encode(false).len(), 312);
        assert_eq!(d.encode(true).len(), 320);
        assert_eq!(read_fixed(&d.encode(false)[256..288]), "1-1");
        assert_eq!(d.devid(), 0x0001_0002);
    }

    #[test]
    fn oversized_commands_are_refused() {
        let mut bytes = host::submit(1, DIR_IN, 1, 0, [0; 8], &[], &[]);
        bytes[32..36].copy_from_slice(&5000u32.to_be_bytes());
        assert!(Command::read(&mut &bytes[..]).is_err());
    }
}
