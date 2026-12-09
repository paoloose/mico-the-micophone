//! The USB descriptors of the Mico device: a full-speed USB Audio Class 1 device with two
//! audio functions in one configuration.
//!
//! - **Mico Mic**, a microphone: input terminal 1 (microphone) → output terminal 2 (USB
//!   streaming), sent to the host on isochronous IN endpoint 1 (interface 1).
//! - **Mico App Sink**, a speaker that plays nothing: input terminal 3 (USB streaming) →
//!   output terminal 4 (speaker), received on isochronous OUT endpoint 2 (interface 2). Apps
//!   sent here are heard only through Mico (Only to Mico).
//!
//! Both streams are 48 kHz, 16-bit stereo; every 1 ms frame carries 48 frames (192 bytes).
//! Windows' own USB audio driver (`usbaudio.sys`) drives the device: no Mico driver.

/// pid.codes, the vendor id shared by open-source hardware projects.
pub const VENDOR_ID: u16 = 0x1209;
/// A pid.codes test product id (for testing only); a project id replaces it before release.
pub const PRODUCT_ID: u16 = 0x0001;
pub const DEVICE_RELEASE: u16 = 0x0100;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
pub const BYTES_PER_SAMPLE: usize = 2;
pub const BYTES_PER_FRAME: usize = CHANNELS * BYTES_PER_SAMPLE;
/// Audio frames in one 1 ms USB frame.
pub const FRAMES_PER_PACKET: usize = (SAMPLE_RATE / 1000) as usize;
/// Bytes in one isochronous packet.
pub const PACKET_BYTES: usize = FRAMES_PER_PACKET * BYTES_PER_FRAME;
/// Largest packet the endpoints accept (room for one more frame).
pub const MAX_PACKET_BYTES: u16 = ((FRAMES_PER_PACKET + 1) * BYTES_PER_FRAME) as u16;

/// Endpoint numbers (without the direction bit).
pub const MIC_ENDPOINT: u32 = 1;
pub const SINK_ENDPOINT: u32 = 2;
/// Interface numbers.
pub const CONTROL_INTERFACE: u8 = 0;
pub const MIC_INTERFACE: u8 = 1;
pub const SINK_INTERFACE: u8 = 2;

/// String descriptor indices.
pub const STR_MANUFACTURER: u8 = 1;
pub const STR_PRODUCT: u8 = 2;
pub const STR_SERIAL: u8 = 3;
pub const STR_MIC: u8 = 4;
pub const STR_SINK: u8 = 5;

pub const MANUFACTURER: &str = "Mico the Micophone";
pub const PRODUCT: &str = "Mico";
pub const SERIAL: &str = "MICO0001";
/// What apps see: the microphone and the silent speaker.
pub const MIC_NAME: &str = "Mico Mic";
pub const SINK_NAME: &str = "Mico App Sink";

const DT_DEVICE: u8 = 1;
const DT_CONFIGURATION: u8 = 2;
const DT_STRING: u8 = 3;
const DT_INTERFACE: u8 = 4;
const DT_ENDPOINT: u8 = 5;
const CS_INTERFACE: u8 = 0x24;
const CS_ENDPOINT: u8 = 0x25;
const CLASS_AUDIO: u8 = 1;
const SUBCLASS_CONTROL: u8 = 1;
const SUBCLASS_STREAMING: u8 = 2;

/// The 18-byte device descriptor.
pub fn device() -> [u8; 18] {
    let [vl, vh] = VENDOR_ID.to_le_bytes();
    let [pl, ph] = PRODUCT_ID.to_le_bytes();
    let [rl, rh] = DEVICE_RELEASE.to_le_bytes();
    [
        18,
        DT_DEVICE,
        0x10,
        0x01, // USB 1.1: full speed only
        0,
        0,
        0,  // class per interface
        64, // control endpoint packet size
        vl,
        vh,
        pl,
        ph,
        rl,
        rh,
        STR_MANUFACTURER,
        STR_PRODUCT,
        STR_SERIAL,
        1,
    ]
}

fn le16(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}

/// The class-specific Audio Control descriptors (header, terminals).
fn audio_control() -> Vec<u8> {
    let mut body = Vec::new();
    // Mico Mic: microphone (0x0201) → USB streaming (0x0101)
    body.extend([
        12,
        CS_INTERFACE,
        0x02,
        1,
        0x01,
        0x02,
        0,
        2,
        0x03,
        0x00,
        0,
        STR_MIC,
    ]);
    body.extend([9, CS_INTERFACE, 0x03, 2, 0x01, 0x01, 0, 1, STR_MIC]);
    // Mico App Sink: USB streaming (0x0101) → speaker (0x0301)
    body.extend([
        12,
        CS_INTERFACE,
        0x02,
        3,
        0x01,
        0x01,
        0,
        2,
        0x03,
        0x00,
        0,
        STR_SINK,
    ]);
    body.extend([9, CS_INTERFACE, 0x03, 4, 0x01, 0x03, 0, 3, STR_SINK]);
    let total = (10 + body.len()) as u16;
    let [tl, th] = le16(total);
    let mut v = vec![
        10,
        CS_INTERFACE,
        0x01,
        0x00,
        0x01, // ADC 1.0
        tl,
        th,
        2,
        MIC_INTERFACE,
        SINK_INTERFACE,
    ];
    v.extend(body);
    v
}

fn interface(number: u8, alt: u8, endpoints: u8, subclass: u8) -> [u8; 9] {
    [
        9,
        DT_INTERFACE,
        number,
        alt,
        endpoints,
        CLASS_AUDIO,
        subclass,
        0,
        0,
    ]
}

/// A streaming interface: alternate 0 (no bandwidth) and alternate 1 (48 kHz, 16-bit stereo
/// on `endpoint_address`).
fn streaming(number: u8, terminal: u8, endpoint_address: u8, sync: u8) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(interface(number, 0, 0, SUBCLASS_STREAMING));
    v.extend(interface(number, 1, 1, SUBCLASS_STREAMING));
    // AS_GENERAL: terminal link, delay 1 frame, PCM
    v.extend([7, CS_INTERFACE, 0x01, terminal, 1, 0x01, 0x00]);
    // FORMAT_TYPE_I: channels, subframe size, bits, one discrete rate
    let rate = SAMPLE_RATE.to_le_bytes();
    v.extend([
        11,
        CS_INTERFACE,
        0x02,
        0x01,
        CHANNELS as u8,
        BYTES_PER_SAMPLE as u8,
        (BYTES_PER_SAMPLE * 8) as u8,
        1,
        rate[0],
        rate[1],
        rate[2],
    ]);
    let [ml, mh] = le16(MAX_PACKET_BYTES);
    // audio endpoint (9 bytes in UAC1): isochronous with `sync`, every frame
    v.extend([
        9,
        DT_ENDPOINT,
        endpoint_address,
        0x01 | sync,
        ml,
        mh,
        1,
        0,
        0,
    ]);
    // class-specific endpoint: no controls
    v.extend([7, CS_ENDPOINT, 0x01, 0, 0, 0, 0]);
    v
}

/// The whole configuration descriptor, with every interface and endpoint.
pub fn configuration() -> Vec<u8> {
    let mut body = Vec::new();
    body.extend(interface(CONTROL_INTERFACE, 0, 0, SUBCLASS_CONTROL));
    body.extend(audio_control());
    // the mic sends asynchronously (it keeps its own clock), the sink adapts to the host
    body.extend(streaming(MIC_INTERFACE, 2, 0x80 | MIC_ENDPOINT as u8, 0x04));
    body.extend(streaming(SINK_INTERFACE, 3, SINK_ENDPOINT as u8, 0x08));
    let [tl, th] = le16((9 + body.len()) as u16);
    let mut v = vec![9, DT_CONFIGURATION, tl, th, 3, 1, 0, 0x80, 50];
    v.extend(body);
    v
}

/// String descriptor `index` (0 is the language list), or None if there is none.
pub fn string(index: u8) -> Option<Vec<u8>> {
    let text = match index {
        0 => return Some(vec![4, DT_STRING, 0x09, 0x04]), // US English
        STR_MANUFACTURER => MANUFACTURER,
        STR_PRODUCT => PRODUCT,
        STR_SERIAL => SERIAL,
        STR_MIC => MIC_NAME,
        STR_SINK => SINK_NAME,
        _ => return None,
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut v = vec![(2 + units.len() * 2) as u8, DT_STRING];
    for u in units {
        v.extend(u.to_le_bytes());
    }
    Some(v)
}

/// (class, subclass, protocol) of each interface, as USB/IP's device list reports them.
pub fn interfaces() -> [(u8, u8, u8); 3] {
    [
        (CLASS_AUDIO, SUBCLASS_CONTROL, 0),
        (CLASS_AUDIO, SUBCLASS_STREAMING, 0),
        (CLASS_AUDIO, SUBCLASS_STREAMING, 0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Splits a descriptor list into its descriptors, checking every length fits.
    fn split(mut bytes: &[u8]) -> Vec<&[u8]> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            let len = bytes[0] as usize;
            assert!(
                len >= 2 && len <= bytes.len(),
                "bad descriptor length {len}"
            );
            out.push(&bytes[..len]);
            bytes = &bytes[len..];
        }
        out
    }

    #[test]
    fn the_configuration_adds_up() {
        let c = configuration();
        assert_eq!(u16::from_le_bytes([c[2], c[3]]) as usize, c.len());
        let parts = split(&c);
        let interfaces: Vec<_> = parts.iter().filter(|d| d[1] == DT_INTERFACE).collect();
        // control, and two alternates for each stream
        assert_eq!(interfaces.len(), 5);
        assert_eq!(c[4], 3, "three interfaces");
        let endpoints: Vec<_> = parts.iter().filter(|d| d[1] == DT_ENDPOINT).collect();
        assert_eq!(endpoints.len(), 2);
        assert_eq!(endpoints[0][2], 0x81);
        assert_eq!(endpoints[0][3], 0x05, "isochronous, asynchronous");
        assert_eq!(endpoints[1][2], 0x02);
        assert_eq!(endpoints[1][3], 0x09, "isochronous, adaptive");
        for e in endpoints {
            assert_eq!(u16::from_le_bytes([e[4], e[5]]), MAX_PACKET_BYTES);
        }
    }

    #[test]
    fn the_audio_control_header_counts_its_terminals() {
        let ac = audio_control();
        assert_eq!(u16::from_le_bytes([ac[5], ac[6]]) as usize, ac.len());
        let terminals: Vec<_> = split(&ac).into_iter().skip(1).collect();
        assert_eq!(terminals.len(), 4);
        // the mic's streaming terminal takes the microphone; the speaker takes the stream
        assert_eq!(terminals[1][7], 1);
        assert_eq!(terminals[3][7], 3);
    }

    #[test]
    fn strings_are_utf16_with_their_length() {
        let s = string(STR_MIC).unwrap();
        assert_eq!(s[0] as usize, s.len());
        assert_eq!(s.len(), 2 + 2 * MIC_NAME.len());
        let text: Vec<u16> = s[2..]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&text).unwrap(), MIC_NAME);
        assert!(string(9).is_none());
    }

    #[test]
    fn a_packet_is_one_millisecond() {
        assert_eq!(PACKET_BYTES, 192);
        assert!(PACKET_BYTES <= MAX_PACKET_BYTES as usize);
        assert_eq!(device()[0], 18);
    }
}
