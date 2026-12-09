//! The device's answers on its control endpoint: descriptors, configuration and the
//! alternate settings that tell when the host opens or closes a stream.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::descriptors::{self, MIC_INTERFACE, SAMPLE_RATE, SINK_INTERFACE};

/// What the host is doing with the device; shared with whoever runs the server.
#[derive(Debug, Default)]
pub struct Status {
    /// A host imported the device and sends it URBs.
    pub connected: AtomicBool,
    /// Some app records Mico Mic (the host selected its streaming alternate).
    pub mic_open: AtomicBool,
    /// Some app plays to Mico App Sink.
    pub sink_open: AtomicBool,
    /// Isochronous packets sent from Mico Mic.
    pub mic_packets: AtomicU64,
    /// Bytes received for Mico App Sink (discarded).
    pub sink_bytes: AtomicU64,
    /// Packets in the host's latest Mico Mic URB: its buffering, in milliseconds.
    pub mic_urb_packets: AtomicU32,
    /// Mico Mic URBs queued at the device right now.
    pub mic_urbs_queued: AtomicU32,
}

impl Status {
    pub(crate) fn reset(&self) {
        self.mic_open.store(false, Ordering::Relaxed);
        self.sink_open.store(false, Ordering::Relaxed);
        self.mic_urbs_queued.store(0, Ordering::Relaxed);
        self.connected.store(false, Ordering::Release);
    }
}

/// A control request the device does not support: the endpoint stalls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stall;

/// The device's state as the host configures it.
#[derive(Debug, Default)]
pub struct Device {
    configuration: u8,
    alternates: [u8; 3],
}

const GET_STATUS: u8 = 0;
const CLEAR_FEATURE: u8 = 1;
const SET_FEATURE: u8 = 3;
const SET_ADDRESS: u8 = 5;
const GET_DESCRIPTOR: u8 = 6;
const GET_CONFIGURATION: u8 = 8;
const SET_CONFIGURATION: u8 = 9;
const GET_INTERFACE: u8 = 10;
const SET_INTERFACE: u8 = 11;
/// Audio class requests.
const SET_CUR: u8 = 0x01;
const GET_CUR: u8 = 0x81;
const SAMPLING_FREQ_CONTROL: u8 = 0x01;

impl Device {
    /// Answers a control request (`setup` as sent, `data` of an OUT request): the bytes to
    /// return (already cut to the requested length), or a stall.
    pub fn control(
        &mut self,
        setup: [u8; 8],
        data: &[u8],
        status: &Status,
    ) -> Result<Vec<u8>, Stall> {
        let _ = data;
        let request_type = setup[0];
        let request = setup[1];
        let value = u16::from_le_bytes([setup[2], setup[3]]);
        let index = u16::from_le_bytes([setup[4], setup[5]]);
        let length = u16::from_le_bytes([setup[6], setup[7]]) as usize;
        let kind = (request_type >> 5) & 3;
        let recipient = request_type & 0x1f;
        let mut reply = match (kind, request) {
            (0, GET_STATUS) => vec![0, 0],
            (0, CLEAR_FEATURE | SET_FEATURE | SET_ADDRESS) => Vec::new(),
            (0, GET_DESCRIPTOR) => {
                let [i, kind] = value.to_le_bytes();
                match kind {
                    1 => descriptors::device().to_vec(),
                    2 => descriptors::configuration(),
                    3 => descriptors::string(i).ok_or(Stall)?,
                    // no device qualifier or BOS: a full-speed USB 1.1 device
                    _ => return Err(Stall),
                }
            }
            (0, GET_CONFIGURATION) => vec![self.configuration],
            (0, SET_CONFIGURATION) => {
                self.configuration = value as u8;
                self.alternates = [0; 3];
                self.publish(status);
                Vec::new()
            }
            (0, GET_INTERFACE) => vec![*self.alternates.get(index as usize).ok_or(Stall)?],
            (0, SET_INTERFACE) => {
                let interface = index as u8;
                let alt = value as u8;
                let valid = match interface {
                    MIC_INTERFACE | SINK_INTERFACE => alt <= 1,
                    _ => alt == 0,
                };
                if !valid || interface as usize >= self.alternates.len() {
                    return Err(Stall);
                }
                self.alternates[interface as usize] = alt;
                self.publish(status);
                Vec::new()
            }
            // the endpoints' sampling rate: one fixed rate, accepted and reported
            (1, SET_CUR) if recipient == 2 && (value >> 8) as u8 == SAMPLING_FREQ_CONTROL => {
                Vec::new()
            }
            (1, GET_CUR) if recipient == 2 && (value >> 8) as u8 == SAMPLING_FREQ_CONTROL => {
                SAMPLE_RATE.to_le_bytes()[..3].to_vec()
            }
            _ => return Err(Stall),
        };
        reply.truncate(length);
        Ok(reply)
    }

    fn publish(&self, status: &Status) {
        let on = |i: u8| self.alternates[i as usize] == 1;
        status.mic_open.store(on(MIC_INTERFACE), Ordering::Relaxed);
        status
            .sink_open
            .store(on(SINK_INTERFACE), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(rt: u8, req: u8, value: u16, index: u16, length: u16) -> [u8; 8] {
        let [vl, vh] = value.to_le_bytes();
        let [il, ih] = index.to_le_bytes();
        let [ll, lh] = length.to_le_bytes();
        [rt, req, vl, vh, il, ih, ll, lh]
    }

    #[test]
    fn descriptors_are_cut_to_the_requested_length() {
        let mut d = Device::default();
        let s = Status::default();
        let head = d
            .control(setup(0x80, GET_DESCRIPTOR, 0x0200, 0, 9), &[], &s)
            .unwrap();
        assert_eq!(head.len(), 9);
        let total = u16::from_le_bytes([head[2], head[3]]);
        let all = d
            .control(setup(0x80, GET_DESCRIPTOR, 0x0200, 0, total), &[], &s)
            .unwrap();
        assert_eq!(all, descriptors::configuration());
        let name = d
            .control(setup(0x80, GET_DESCRIPTOR, 0x0304, 0x409, 255), &[], &s)
            .unwrap();
        assert_eq!(name, descriptors::string(4).unwrap());
    }

    #[test]
    fn selecting_a_streaming_alternate_opens_that_stream() {
        let mut d = Device::default();
        let s = Status::default();
        d.control(setup(0, SET_CONFIGURATION, 1, 0, 0), &[], &s)
            .unwrap();
        d.control(setup(1, SET_INTERFACE, 1, MIC_INTERFACE as u16, 0), &[], &s)
            .unwrap();
        assert!(s.mic_open.load(Ordering::Relaxed));
        assert!(!s.sink_open.load(Ordering::Relaxed));
        assert_eq!(
            d.control(setup(0x81, GET_INTERFACE, 0, 1, 1), &[], &s)
                .unwrap(),
            [1]
        );
        d.control(setup(1, SET_INTERFACE, 0, MIC_INTERFACE as u16, 0), &[], &s)
            .unwrap();
        assert!(!s.mic_open.load(Ordering::Relaxed));
        assert_eq!(
            d.control(setup(1, SET_INTERFACE, 2, 1, 0), &[], &s),
            Err(Stall)
        );
        assert_eq!(
            d.control(setup(1, SET_INTERFACE, 1, 0, 0), &[], &s),
            Err(Stall)
        );
    }

    #[test]
    fn the_rate_is_48_khz_and_unknown_requests_stall() {
        let mut d = Device::default();
        let s = Status::default();
        let rate = d
            .control(setup(0xa2, GET_CUR, 0x0100, 0x81, 3), &[], &s)
            .unwrap();
        assert_eq!(rate, [0x80, 0xbb, 0x00]);
        assert!(
            d.control(setup(0x22, SET_CUR, 0x0100, 0x81, 3), &[0x80, 0xbb, 0], &s)
                .is_ok()
        );
        assert_eq!(
            d.control(setup(0x80, GET_DESCRIPTOR, 0x0600, 0, 10), &[], &s),
            Err(Stall)
        );
        assert_eq!(
            d.control(setup(0xa1, GET_CUR, 0x0100, 0x0200, 1), &[], &s),
            Err(Stall)
        );
    }
}
