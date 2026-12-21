// Test support: reads the packet captures under `testdata/video/captures/`, written by the voice
// CLI's `--capture-video` from what the dev node forwarded of a real sender (each capture's `.md`
// says what it holds). The payloads are as on the wire, still encrypted. The format is the CLI's
// (`pylon-voice-cli/src/capture.rs`), little-endian:
//
//   header  "PYLNRTP\0", version u16 (1), codec (u8 length + name), payload type u8, clock rate
//           u32, SSRC u32, RTX SSRC u32, scalabilityMode (u8 length + text, 0 without one)
//   record  stage u8 (0 arrived, 1 ordered, 2 gap), marker u8, seq u64, rtp_time u32,
//           arrival_us u64 (from the first record), lost u32 (a gap's), length u32, payload

use std::time::{Duration, Instant};

use super::depacketize::RtpIn;

const MAGIC: &[u8; 8] = b"PYLNRTP\0";
const VERSION: u16 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CaptureHeader {
    pub codec: String,
    pub payload_type: u8,
    pub clock_rate: u32,
    pub ssrc: u32,
    pub rtx_ssrc: u32,
    pub scalability_mode: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    /// As the packet reached the sink's worker: arrival order, retransmissions and duplicates in.
    Arrived,
    /// As the packet buffer handed it on: what a depacketizer is given.
    Ordered,
    /// These many packets were given up before the next ordered one.
    Gap { lost: u32 },
}

#[derive(Clone, Debug)]
pub(crate) struct CapturedPacket {
    pub stage: Stage,
    pub marker: bool,
    /// For a gap, its first missing number.
    pub seq: u64,
    pub rtp_time: u32,
    pub arrival_us: u64,
    pub payload: Vec<u8>,
}

impl CapturedPacket {
    /// The packet as a depacketizer takes it, its arrival counted from `start`.
    pub fn rtp_in(&self, start: Instant) -> RtpIn<'_> {
        RtpIn { seq: self.seq, rtp_time: self.rtp_time, marker: self.marker, payload: &self.payload, arrival: start + Duration::from_micros(self.arrival_us) }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Capture {
    pub header: CaptureHeader,
    pub packets: Vec<CapturedPacket>,
}

impl Capture {
    /// The ordered packets and the gaps between them, in the order the depacketizer met them.
    pub fn ordered(&self) -> impl Iterator<Item = &CapturedPacket> {
        self.packets.iter().filter(|p| p.stage != Stage::Arrived)
    }

    pub fn arrived(&self) -> impl Iterator<Item = &CapturedPacket> {
        self.packets.iter().filter(|p| p.stage == Stage::Arrived)
    }
}

/// A capture checked in under `testdata/video/captures/`.
pub(crate) fn load(name: &str) -> Capture {
    let path = format!("{}/testdata/video/captures/{name}", env!("CARGO_MANIFEST_DIR"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    read(&bytes).unwrap_or_else(|e| panic!("{path}: {e}"))
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err(format!("cut short: {n} bytes wanted, {} left", self.0.len()));
        }
        let (taken, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn le<const N: usize>(&mut self) -> Result<[u8; N], String> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }

    fn text(&mut self) -> Result<String, String> {
        let len = usize::from(self.u8()?);
        String::from_utf8(self.take(len)?.to_vec()).map_err(|e| e.to_string())
    }
}

pub(crate) fn read(bytes: &[u8]) -> Result<Capture, String> {
    let mut b = Bytes(bytes);
    if b.take(MAGIC.len())? != MAGIC {
        return Err("not a packet capture".into());
    }
    let version = u16::from_le_bytes(b.le()?);
    if version != VERSION {
        return Err(format!("version {version}, not {VERSION}"));
    }
    let codec = b.text()?;
    let payload_type = b.u8()?;
    let clock_rate = u32::from_le_bytes(b.le()?);
    let ssrc = u32::from_le_bytes(b.le()?);
    let rtx_ssrc = u32::from_le_bytes(b.le()?);
    let mode = b.text()?;
    let header = CaptureHeader { codec, payload_type, clock_rate, ssrc, rtx_ssrc, scalability_mode: (!mode.is_empty()).then_some(mode) };
    let mut packets = Vec::new();
    while !b.0.is_empty() {
        let (stage, marker) = (b.u8()?, b.u8()?);
        let seq = u64::from_le_bytes(b.le()?);
        let rtp_time = u32::from_le_bytes(b.le()?);
        let arrival_us = u64::from_le_bytes(b.le()?);
        let lost = u32::from_le_bytes(b.le()?);
        let len = u32::from_le_bytes(b.le()?) as usize;
        let payload = b.take(len)?.to_vec();
        let stage = match stage {
            0 => Stage::Arrived,
            1 => Stage::Ordered,
            2 => Stage::Gap { lost },
            other => return Err(format!("stage {other}")),
        };
        packets.push(CapturedPacket { stage, marker: marker != 0, seq, rtp_time, arrival_us, payload });
    }
    Ok(Capture { header, packets })
}

/// What the clear E2EE trailer at the end of a sealed frame says, read without a key:
/// `[tag (8)] [counter, LEB128] [kid] [epoch] [size] [0xFA 0xFA]`. `None` when `frame` does not
/// end in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SealedTrailer {
    pub counter: u32,
    pub kid: u8,
    pub epoch: u8,
    /// The trailer's bytes, from the end of the frame.
    pub len: usize,
}

pub(crate) fn sealed_trailer(frame: &[u8]) -> Option<SealedTrailer> {
    const TAG: usize = 8;
    let magic_at = frame.len().checked_sub(2)?;
    if frame[magic_at..] != [0xfa, 0xfa] {
        return None;
    }
    let size = usize::from(*frame.get(magic_at.checked_sub(1)?)?);
    if size < TAG + 4 {
        return None;
    }
    let start = magic_at.checked_sub(size)?;
    let fields = &frame[start..magic_at - 1];
    let (mut counter, mut used) = (0u64, 0);
    for (i, byte) in fields[TAG..].iter().enumerate().take(5) {
        counter |= u64::from(byte & 0x7f) << (7 * i);
        used = i + 1;
        if byte & 0x80 == 0 {
            break;
        }
    }
    let [kid, epoch] = fields[TAG + used..] else {
        return None;
    };
    Some(SealedTrailer { counter: u32::try_from(counter).ok()?, kid, epoch, len: frame.len() - start })
}

#[cfg(test)]
mod tests {
    use pylon_e2ee::{Codec, Encryptor, Format, Source};

    use super::*;
    use super::super::depacketize::LayerFrame;

    #[test]
    fn a_capture_reads_back_as_written() {
        let mut bytes = b"PYLNRTP\0\x01\x00\x03VP9\x67".to_vec();
        bytes.extend(90_000u32.to_le_bytes());
        bytes.extend(7u32.to_le_bytes());
        bytes.extend(8u32.to_le_bytes());
        bytes.extend(b"\x08L3T3_KEY");
        for (stage, seq, lost, payload) in [(0u8, 5u64, 0u32, &[1u8, 2][..]), (1, 5, 0, &[1, 2]), (2, 6, 3, &[])] {
            bytes.extend([stage, 1]);
            bytes.extend(seq.to_le_bytes());
            bytes.extend(90u32.to_le_bytes());
            bytes.extend(1000u64.to_le_bytes());
            bytes.extend(lost.to_le_bytes());
            bytes.extend((payload.len() as u32).to_le_bytes());
            bytes.extend(payload);
        }
        let capture = read(&bytes).unwrap();
        assert_eq!(
            capture.header,
            CaptureHeader { codec: "VP9".into(), payload_type: 0x67, clock_rate: 90_000, ssrc: 7, rtx_ssrc: 8, scalability_mode: Some("L3T3_KEY".into()) }
        );
        assert_eq!(capture.packets.iter().map(|p| p.stage).collect::<Vec<_>>(), [Stage::Arrived, Stage::Ordered, Stage::Gap { lost: 3 }]);
        assert_eq!(capture.ordered().count(), 2);
        assert_eq!(capture.packets[1].payload, [1, 2]);
        assert!(read(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn the_trailer_of_a_sealed_frame_is_read_without_its_key() {
        let mut sealer = Encryptor::new(3, 300);
        sealer.set_key(Format::from_id(1).unwrap(), 2, &[9; crate::KEY_LEN]);
        for n in 0..2u32 {
            let sealed = sealer.encrypt(Codec::Vp9, &Source::webcam(), &[0x55; 40]).unwrap();
            let trailer = sealed_trailer(&sealed).unwrap();
            assert_eq!((trailer.counter, trailer.kid, trailer.epoch), (300 + n, 3, 2));
            assert_eq!(sealed.len() - trailer.len, 40);
        }
        assert_eq!(sealed_trailer(&[0x55; 40]), None);
    }

    /// Every arrived packet came once, in order, and the ordered stage is the same packets: what
    /// the dev node forwarded had no loss, no repeat and no reordering on this run.
    fn whole_and_in_order(capture: &Capture) {
        let arrived: Vec<u64> = capture.arrived().map(|p| p.seq).collect();
        let ordered: Vec<u64> = capture.ordered().map(|p| p.seq).collect();
        assert!(capture.ordered().all(|p| p.stage == Stage::Ordered), "a gap");
        assert_eq!(arrived, ordered);
        assert!(ordered.windows(2).all(|w| w[1] == w[0] + 1));
    }

    /// The VP9 payload descriptor's B, E and P bits and the spatial layer, and where the frame's
    /// bytes start.
    fn vp9_descriptor(payload: &[u8]) -> (bool, bool, bool, u8, usize) {
        let d = payload[0];
        let (i, l, f) = (d & 0x80 != 0, d & 0x20 != 0, d & 0x10 != 0);
        let mut at = 1;
        if i {
            at += if payload[at] & 0x80 != 0 { 2 } else { 1 };
        }
        let mut sid = 0;
        if l {
            sid = (payload[at] >> 1) & 7;
            at += if f { 1 } else { 2 };
        }
        (d & 0x08 != 0, d & 0x04 != 0, d & 0x40 != 0, sid, at)
    }

    #[test]
    fn the_vp9_webcam_capture_is_whole_and_its_layer_frames_end_in_sealed_trailers() {
        let capture = load("vp9-webcam-l3t3-key.pylonrtp");
        assert_eq!(
            capture.header,
            CaptureHeader { codec: "VP9".into(), payload_type: 103, clock_rate: 90_000, ssrc: capture.header.ssrc, rtx_ssrc: capture.header.rtx_ssrc, scalability_mode: Some("L3T3_KEY".into()) }
        );
        whole_and_in_order(&capture);
        // Layer frames from B to E: (timestamp, spatial layer, inter-picture predicted, marker on
        // its last packet, the trailer's counter).
        let mut frames = Vec::new();
        let mut body = Vec::new();
        for packet in capture.ordered() {
            let (b, e, p, sid, at) = vp9_descriptor(&packet.payload);
            if b {
                body.clear();
            }
            body.extend_from_slice(&packet.payload[at..]);
            assert!(!packet.marker || e, "a marker inside a layer frame at {}", packet.seq);
            if e {
                let trailer = sealed_trailer(&body).unwrap_or_else(|| panic!("no trailer at {}", packet.seq));
                frames.push((packet.rtp_time, sid, p, packet.marker, trailer.counter));
            }
        }
        // The key picture: three layer frames, none predicted from an earlier picture, the marker
        // on the last; their counters one after another, as one sender sealed them.
        let key: Vec<_> = frames.iter().take_while(|f| f.0 == frames[0].0).collect();
        assert_eq!(key.iter().map(|f| (f.1, f.2, f.3)).collect::<Vec<_>>(), [(0, false, false), (1, false, false), (2, false, true)]);
        assert_eq!([key[1].4 - key[0].4, key[2].4 - key[1].4], [1, 1]);
        // After it, the node forwards the top layer alone, one frame a picture, each with the
        // marker, and the counters go on rising.
        let rest = &frames[key.len()..];
        assert!(rest.len() >= 20);
        assert!(rest.iter().all(|f| f.1 == 2 && f.2 && f.3));
        assert!(rest.windows(2).all(|w| w[0].0 != w[1].0 && w[1].4 > w[0].4));
    }

    /// A VP9 capture's layer frames from B to E: (timestamp, spatial layer, inter-picture
    /// predicted, marker on its last packet, the trailer's counter).
    fn vp9_layer_frames(capture: &Capture) -> Vec<(u32, u8, bool, bool, u32)> {
        let (mut frames, mut body) = (Vec::new(), Vec::new());
        for packet in capture.ordered() {
            let (b, e, p, sid, at) = vp9_descriptor(&packet.payload);
            if b {
                body.clear();
            }
            body.extend_from_slice(&packet.payload[at..]);
            if e {
                let trailer = sealed_trailer(&body).unwrap_or_else(|| panic!("no trailer at {}", packet.seq));
                frames.push((packet.rtp_time, sid, p, packet.marker, trailer.counter));
            }
        }
        frames
    }

    #[test]
    fn across_a_switch_up_from_the_lowest_vp9_layer_the_marker_follows_the_top_layer_and_the_switch_is_a_key_picture() {
        let capture = load("vp9-webcam-layer-switch-up.pylonrtp");
        assert_eq!(capture.header.scalability_mode.as_deref(), Some("L3T3_KEY"));
        whole_and_in_order(&capture);
        let frames = vp9_layer_frames(&capture);
        assert!(frames.windows(2).all(|w| w[1].4 > w[0].4));
        let switch = frames.iter().position(|f| f.1 > 0).expect("a switch up");
        // Before it the node forwards the lowest layer alone, a key picture of it first: the
        // marker is on that layer, the highest forwarded.
        let low = &frames[..switch - 1];
        assert!(low.len() >= 15);
        assert_eq!((low[0].1, low[0].2, low[0].3), (0, false, true));
        assert!(low.iter().all(|f| f.1 == 0 && f.3));
        // The switch comes at a key picture of all three layers, the marker on the top one only.
        let key: Vec<_> = frames[switch - 1..].iter().take_while(|f| f.0 == frames[switch - 1].0).map(|f| (f.1, f.2, f.3)).collect();
        assert_eq!(key, [(0, false, false), (1, false, false), (2, false, true)]);
        assert!(frames[switch + 2..].iter().all(|f| f.1 == 2 && f.2 && f.3));
    }

    /// What the real VP9 depacketizer makes of a capture's ordered packets, every layer frame
    /// checked against the capture itself: each covers the packets from its first sequence
    /// number to its last, one after another with none left over, all at its own timestamp, and
    /// ends in a well-formed trailer with the counters rising.
    fn vp9_frames_of(capture: &Capture) -> Vec<LayerFrame> {
        use super::super::{depacketize::Depacketizer, vp9::Vp9Depacketizer};
        let start = Instant::now();
        let mut depacketizer = Vp9Depacketizer::default();
        let mut frames = Vec::new();
        for packet in capture.ordered() {
            depacketizer.push(&packet.rtp_in(start), &mut frames).unwrap();
        }
        let first = capture.ordered().next().unwrap().seq;
        let last = capture.ordered().last().unwrap().seq;
        assert_eq!(frames[0].first_seq, first);
        assert_eq!(frames.last().unwrap().last_seq, last);
        assert!(frames.windows(2).all(|w| w[1].first_seq == w[0].last_seq + 1));
        for frame in &frames {
            let times: Vec<u32> = capture.ordered().filter(|p| (frame.first_seq..=frame.last_seq).contains(&p.seq)).map(|p| p.rtp_time).collect();
            assert_eq!(times.len() as u64, frame.last_seq - frame.first_seq + 1);
            assert!(times.iter().all(|t| *t == frame.rtp_time));
            assert!(sealed_trailer(&frame.data).is_some(), "no trailer at {}", frame.last_seq);
        }
        let counters: Vec<u32> = frames.iter().map(|f| sealed_trailer(&f.data).unwrap().counter).collect();
        assert!(counters.windows(2).all(|w| w[1] > w[0]));
        frames
    }

    #[test]
    fn the_real_vp9_depacketizer_makes_a_key_picture_of_three_sealed_layer_frames_then_one_layer_frame_a_picture() {
        let capture = load("vp9-webcam-l3t3-key.pylonrtp");
        let frames = vp9_frames_of(&capture);
        // 30 pictures: the key picture's three layer frames, then the top layer alone.
        assert_eq!(frames.len(), 3 + 29);
        assert_eq!(frames.iter().map(|f| f.spatial).take(4).collect::<Vec<_>>(), [0, 1, 2, 2]);
        assert!(frames[3..].iter().all(|f| f.spatial == 2));
        // Only the base layer of the key picture is a key frame: the other two are predicted from
        // the layer below.
        assert_eq!(frames.iter().map(|f| f.key).take(5).collect::<Vec<_>>(), [true, false, false, false, false]);
        assert!(frames[3..].iter().all(|f| !f.key));
        // The marker on the last layer frame the node forwards of a picture.
        assert_eq!(frames.iter().map(|f| f.end_of_picture).take(4).collect::<Vec<_>>(), [false, false, true, true]);
        assert!(frames[3..].iter().all(|f| f.end_of_picture));
        // The key picture shares a timestamp, the others have their own; the temporal layers
        // go 0, 2, 1, 2 in turn, one picture each.
        assert!(frames[..3].iter().all(|f| f.rtp_time == frames[0].rtp_time));
        assert!(frames[2..].windows(2).all(|w| w[0].rtp_time != w[1].rtp_time));
        let temporal: Vec<Option<u8>> = frames[2..].iter().map(|f| f.temporal).collect();
        assert!(temporal.iter().enumerate().all(|(n, t)| *t == Some([0, 2, 1, 2][n % 4])), "{temporal:?}");
        assert_eq!(frames[0].temporal, Some(0));
        // The key picture's counters one after another, as one sender sealed its layers.
        let counter = |f: &LayerFrame| sealed_trailer(&f.data).unwrap().counter;
        assert_eq!([counter(&frames[1]) - counter(&frames[0]), counter(&frames[2]) - counter(&frames[1])], [1, 1]);
    }

    #[test]
    fn the_scalability_structure_of_the_key_picture_is_read_to_its_end_in_the_real_packets() {
        use super::super::vp9;
        let capture = load("vp9-webcam-l3t3-key.pylonrtp");
        let payload = &capture.ordered().next().unwrap().payload;
        let descriptor = vp9::parse(payload).unwrap();
        assert!(descriptor.begin && !descriptor.end && !descriptor.inter_picture && !descriptor.inter_layer);
        // Flexible mode with a 15-bit picture id and layer indices, then the structure: three
        // layers with their resolutions, which are the sizes of the layers Chromium encoded
        // (320x180, 640x360, 1280x720), so the structure is read from where it starts, and the
        // frame's bytes begin where it ends.
        assert_eq!((payload[0] & 0x32, payload[1] & 0x80), (0x32, 0x80));
        assert_eq!(payload[4], 0x50);
        let sizes: Vec<(u16, u16)> = (0..3).map(|n| (u16::from_be_bytes([payload[5 + 4 * n], payload[6 + 4 * n]]), u16::from_be_bytes([payload[7 + 4 * n], payload[8 + 4 * n]]))).collect();
        assert_eq!(sizes, [(320, 180), (640, 360), (1280, 720)]);
        assert_eq!(descriptor.data_at, 17);
        // The packets after it in the capture carry no structure, and a delta picture's
        // reference difference is read.
        let delta = capture.ordered().find(|p| p.rtp_time != capture.ordered().next().unwrap().rtp_time).unwrap();
        let descriptor = vp9::parse(&delta.payload).unwrap();
        assert_eq!((descriptor.inter_picture, descriptor.data_at), (true, 1 + 2 + 1 + 1));
    }

    #[test]
    fn the_real_vp9_depacketizer_follows_the_marker_to_the_top_layer_across_a_switch_up() {
        let capture = load("vp9-webcam-layer-switch-up.pylonrtp");
        let frames = vp9_frames_of(&capture);
        let switch = frames.iter().position(|f| f.spatial > 0).expect("a switch up") - 1;
        // Before the switch the node forwards the lowest layer alone: a key frame first, then
        // frames predicted from the one before, each the end of its picture.
        assert!(switch >= 15);
        assert!(frames[0].key && frames[1..switch].iter().all(|f| !f.key));
        assert!(frames[..switch].iter().all(|f| f.spatial == 0 && f.end_of_picture));
        assert!(frames[..switch].windows(2).all(|w| w[0].rtp_time != w[1].rtp_time));
        // The switch: a key picture of all three layers, the marker on the top one only.
        let shape: Vec<_> = frames[switch..switch + 3].iter().map(|f| (f.spatial, f.key, f.end_of_picture)).collect();
        assert_eq!(shape, [(0, true, false), (1, false, false), (2, false, true)]);
        assert!(frames[switch..switch + 3].iter().all(|f| f.rtp_time == frames[switch].rtp_time));
        // After it, the top layer alone.
        assert!(frames[switch + 3..].iter().all(|f| f.spatial == 2 && !f.key && f.end_of_picture));
        assert_eq!(frames.iter().map(|f| f.rtp_time).collect::<std::collections::BTreeSet<_>>().len(), 29);
    }

    #[test]
    fn across_h264_simulcast_switches_the_sink_keeps_its_numbers_and_each_encoding_starts_at_a_key_picture() {
        use super::super::{depacketize::Depacketizer, h26x::{H264, H26xDepacketizer}};
        let capture = load("h264-webcam-simulcast-switches.pylonrtp");
        whole_and_in_order(&capture);
        let start = Instant::now();
        let mut depacketizer = H26xDepacketizer::<H264>::default();
        let mut frames = Vec::new();
        for packet in capture.ordered() {
            depacketizer.push(&packet.rtp_in(start), &mut frames).unwrap();
        }
        let sps = |data: &[u8]| crate::h264::nal_units(data).into_iter().find(|nal| crate::h264::nal_type(nal) == 7).map(<[u8]>::to_vec);
        let keys: Vec<(u32, Vec<u8>)> = frames.iter().filter(|f| f.key).map(|f| (f.rtp_time, sps(&f.data).expect("an SPS in a key picture"))).collect();
        assert_eq!(keys.len(), 5);
        assert!(frames.windows(2).all(|w| w[1].rtp_time.wrapping_sub(w[0].rtp_time) < 90_000));
        // A switch down: a key picture of the encoding left, then one of the encoding taken, a few
        // ticks later on the same timestamp line, with another SPS (another size).
        assert!(keys[2].0.wrapping_sub(keys[1].0) < 90);
        assert_ne!(keys[1].1, keys[2].1);
        assert_eq!(keys[0].1, keys[1].1);
        // A key frame request on the lower encoding, then a switch back up to the first one's.
        assert_eq!(keys[3].1, keys[2].1);
        assert_eq!(keys[4].1, keys[0].1);
    }

    /// The last NAL unit of an Annex-B access unit with its emulation prevention bytes taken out:
    /// where a sealed H264 frame's trailer is.
    fn last_nal_unescaped(unit: &[u8]) -> Vec<u8> {
        let start = unit.windows(4).rposition(|w| w == [0, 0, 0, 1]).expect("a start code") + 4;
        let mut out = Vec::new();
        for &byte in &unit[start..] {
            if byte == 3 && out.ends_with(&[0, 0]) {
                continue;
            }
            out.push(byte);
        }
        out
    }

    #[test]
    fn the_h264_webcam_capture_depacketizes_into_access_units_each_ending_in_a_sealed_trailer() {
        use super::super::{depacketize::Depacketizer, h26x::{H264, H26xDepacketizer}};
        let capture = load("h264-webcam-simulcast.pylonrtp");
        assert_eq!((capture.header.codec.as_str(), capture.header.payload_type, capture.header.scalability_mode.as_deref()), ("H264", 105, Some("L2T3")));
        whole_and_in_order(&capture);
        let start = Instant::now();
        let mut depacketizer = H26xDepacketizer::<H264>::default();
        let mut frames = Vec::new();
        for packet in capture.ordered() {
            depacketizer.push(&packet.rtp_in(start), &mut frames).unwrap();
        }
        let pictures = capture.ordered().map(|p| p.rtp_time).collect::<std::collections::BTreeSet<_>>().len();
        // The last picture ends at its marker too.
        assert_eq!(frames.len(), pictures);
        let counters: Vec<u32> = frames.iter().map(|f| sealed_trailer(&last_nal_unescaped(&f.data)).expect("a trailer").counter).collect();
        assert!(counters.windows(2).all(|w| w[1] > w[0]));
        // The first picture and the one a key frame request brought are key pictures, with their
        // parameter sets in their access units.
        let keys: Vec<usize> = frames.iter().enumerate().filter(|(_, f)| f.key).map(|(n, _)| n).collect();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], 0);
        assert!(frames.iter().all(|f| f.end_of_picture && f.spatial == 0));
    }
}
