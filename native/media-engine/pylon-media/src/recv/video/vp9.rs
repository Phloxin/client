// VP9's RTP payload format (RFC 9628): the payload descriptor in front of each packet's part of a
// frame, in both modes, and each spatial layer's frame kept apart.
//
// Chromium seals every spatial layer's frame on its own and the SFU forwards them as they are,
// so a layer frame (B on its first packet, E on its last) is what is put together and handed
// on: its bytes are exactly the sender's sealed frame, the descriptors taken off.
//
// What stays clear, and so can be read before a frame is opened: the descriptor. From it come
// the spatial and temporal layer and whether the frame is a key frame.

use std::time::Instant;

use super::depacketize::{DepacketizeError, Depacketizer, LONGEST_FRAME, LayerFrame, RtpIn};

/// The payload descriptor's first byte.
const I: u8 = 0x80;
const P: u8 = 0x40;
const L: u8 = 0x20;
const F: u8 = 0x10;
const B: u8 = 0x08;
const E: u8 = 0x04;
const V: u8 = 0x02;

/// The most reference differences a flexible-mode descriptor lists (RFC 9628, section 4.2).
const MOST_P_DIFFS: usize = 3;

/// What a payload descriptor says, and where the frame's bytes start after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Descriptor {
    /// B: the first packet of a layer frame.
    pub begin: bool,
    /// E: the last packet of a layer frame.
    pub end: bool,
    /// P: predicted from an earlier picture.
    pub inter_picture: bool,
    /// D: predicted from the layer below, in the same picture.
    pub inter_layer: bool,
    /// 0 without layer indices.
    pub spatial: u8,
    pub temporal: Option<u8>,
    /// Where the frame's bytes start in the payload.
    pub data_at: usize,
}

impl Descriptor {
    /// A frame decodable with nothing before it: not predicted from an earlier picture, nor from a
    /// lower layer of its own picture (the upper layers of a key picture are the second kind).
    pub fn key(&self) -> bool {
        !self.inter_picture && !self.inter_layer
    }
}

/// The descriptor at the start of `payload`; the reason when it does not follow the format.
pub(super) fn parse(payload: &[u8]) -> Result<Descriptor, &'static str> {
    let first = *payload.first().ok_or("a payload without a descriptor")?;
    let byte = |at: &mut usize| -> Result<u8, &'static str> {
        let b = *payload.get(*at).ok_or("a payload descriptor cut short")?;
        *at += 1;
        Ok(b)
    };
    let mut at = 1;
    if first & I != 0 {
        // The picture id: 7 bits, or 15 when M, the top bit of the first byte, is set.
        if byte(&mut at)? & 0x80 != 0 {
            byte(&mut at)?;
        }
    }
    let (mut spatial, mut temporal, mut inter_layer) = (0, None, false);
    if first & L != 0 {
        // TID (3 bits), U, SID (3 bits), D.
        let layers = byte(&mut at)?;
        (temporal, spatial, inter_layer) = (Some(layers >> 5), layers >> 1 & 7, layers & 1 != 0);
        if first & F == 0 {
            // TL0PICIDX, in non-flexible mode only.
            byte(&mut at)?;
        }
    }
    if first & F != 0 && first & P != 0 {
        // One to three reference differences, each saying with its low bit whether another follows.
        for listed in 1.. {
            if byte(&mut at)? & 1 == 0 {
                break;
            }
            if listed == MOST_P_DIFFS {
                return Err("a reference difference list longer than three");
            }
        }
    }
    if first & V != 0 {
        // The scalability structure: N_S (3 bits), Y, G; the resolutions of each layer when Y; the
        // picture group when G.
        let structure = byte(&mut at)?;
        if structure & 0x10 != 0 {
            at += 4 * (usize::from(structure >> 5) + 1);
        }
        if structure & 0x08 != 0 {
            let pictures = byte(&mut at)?;
            for _ in 0..pictures {
                // TID, U, R (2 bits), then R reference differences.
                let picture = byte(&mut at)?;
                at += usize::from(picture >> 2 & 3);
            }
        }
        if at > payload.len() {
            return Err("a payload descriptor cut short");
        }
    }
    if at >= payload.len() {
        return Err("a payload without frame bytes");
    }
    Ok(Descriptor { begin: first & B != 0, end: first & E != 0, inter_picture: first & P != 0, inter_layer, spatial, temporal, data_at: at })
}

/// The layer frame being put together.
struct Building {
    rtp_time: u32,
    first_seq: u64,
    last_seq: u64,
    spatial: u8,
    temporal: Option<u8>,
    key: bool,
    first_arrival: Instant,
    last_arrival: Instant,
    data: Vec<u8>,
}

/// Returned when a new layer frame begins before the prior one saw its end bit.
pub(super) const UNFINISHED_LAYER_FRAME: &str = "a layer frame without its end";

/// Layer frames from VP9 packets.
pub(super) struct Vp9Depacketizer {
    frame: Option<Building>,
    /// Packets are dropped until one that begins a layer frame: from the start (a stream may be
    /// joined in the middle of a frame), and after a gap or a malformed packet.
    skip: bool,
}

impl Default for Vp9Depacketizer {
    fn default() -> Self {
        Vp9Depacketizer { frame: None, skip: true }
    }
}

impl Vp9Depacketizer {
    /// Gives up the frame being built and everything up to the next layer frame's start.
    fn give_up(&mut self, why: &'static str) -> Result<(), DepacketizeError> {
        self.frame = None;
        self.skip = true;
        Err(DepacketizeError::Malformed(why))
    }
}

impl Depacketizer for Vp9Depacketizer {
    fn push(&mut self, packet: &RtpIn<'_>, out: &mut Vec<LayerFrame>) -> Result<(), DepacketizeError> {
        // Padding: a sequence number taken, nothing of a frame.
        if packet.payload.is_empty() {
            return Ok(());
        }
        let descriptor = match parse(packet.payload) {
            Ok(descriptor) => descriptor,
            Err(why) => return self.give_up(why),
        };
        // A layer frame whose end never came is given up when the next one begins, which is taken
        // all the same: its start is here.
        let mut unfinished = false;
        if descriptor.begin {
            unfinished = self.frame.take().is_some();
            self.skip = false;
            self.frame = Some(Building {
                rtp_time: packet.rtp_time,
                first_seq: packet.seq,
                last_seq: packet.seq,
                spatial: descriptor.spatial,
                temporal: descriptor.temporal,
                key: descriptor.key(),
                first_arrival: packet.arrival,
                last_arrival: packet.arrival,
                data: Vec::with_capacity(packet.payload.len() * 4),
            });
        } else if self.skip {
            return Ok(());
        }
        let Some(frame) = self.frame.as_mut() else {
            return self.give_up("a packet inside a layer frame whose start did not come");
        };
        if frame.rtp_time != packet.rtp_time || frame.spatial != descriptor.spatial {
            return self.give_up("a packet of another picture or layer inside a layer frame");
        }
        if frame.data.len() + packet.payload.len() - descriptor.data_at > LONGEST_FRAME {
            return self.give_up("a layer frame longer than any picture's");
        }
        frame.data.extend_from_slice(&packet.payload[descriptor.data_at..]);
        frame.last_seq = packet.seq;
        frame.last_arrival = frame.last_arrival.max(packet.arrival);
        if descriptor.end {
            let frame = self.frame.take().expect("a frame being built");
            out.push(LayerFrame {
                rtp_time: frame.rtp_time,
                first_seq: frame.first_seq,
                last_seq: frame.last_seq,
                spatial: frame.spatial,
                temporal: frame.temporal,
                key: frame.key,
                end_of_picture: packet.marker,
                first_arrival: frame.first_arrival,
                last_arrival: frame.last_arrival,
                data: frame.data,
            });
        } else if packet.marker {
            return self.give_up("the marker inside a layer frame");
        }
        if unfinished {
            return Err(DepacketizeError::Malformed(UNFINISHED_LAYER_FRAME));
        }
        Ok(())
    }

    fn gap(&mut self) {
        self.frame = None;
        self.skip = true;
    }

    fn unfinished(&self) -> bool {
        self.frame.is_some()
    }
}

/// Test support: VP9 packets as a sender's packetizer makes them, for the tests of the depacketizer
/// and of the receiving session.
#[cfg(test)]
pub(crate) mod testing {
    /// How a layer frame's packets are described.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct Layout {
        pub flexible: bool,
        /// A 15-bit picture id.
        pub picture_id: Option<u16>,
        /// Layer indices: temporal layer, spatial layer, inter-layer dependency (D).
        pub layer: Option<(u8, u8, bool)>,
        /// P: predicted from an earlier picture.
        pub inter_picture: bool,
        /// How many reference differences a flexible-mode P lists (at least one).
        pub diffs: usize,
        /// The scalability structure's bytes, on the first packet (V).
        pub structure: Vec<u8>,
    }

    impl Layout {
        /// What Chromium's VP9 webcam sends of a layer frame: flexible mode, 15-bit picture ids,
        /// the upper layers of a key picture predicted from the layer below.
        pub fn chromium(picture: u16, spatial: u8, temporal: u8, key_picture: bool, with_structure: bool) -> Layout {
            Layout {
                flexible: true,
                picture_id: Some(picture & 0x7fff),
                layer: Some((temporal, spatial, key_picture && spatial > 0)),
                inter_picture: !key_picture,
                diffs: usize::from(!key_picture),
                structure: if with_structure { structure(&[(320, 180), (640, 360), (1280, 720)]) } else { Vec::new() },
            }
        }
    }

    /// A scalability structure with the resolution of each spatial layer.
    pub(crate) fn structure(sizes: &[(u16, u16)]) -> Vec<u8> {
        let mut out = vec![((sizes.len() - 1) as u8) << 5 | 0x10];
        for (width, height) in sizes {
            out.extend(width.to_be_bytes());
            out.extend(height.to_be_bytes());
        }
        out
    }

    /// The descriptor of one packet.
    fn descriptor(layout: &Layout, begin: bool, end: bool) -> Vec<u8> {
        let mut first = 0;
        let mut out = vec![0];
        if let Some(id) = layout.picture_id {
            first |= super::I;
            out.extend((id | 0x8000).to_be_bytes());
        }
        if let Some((temporal, spatial, inter_layer)) = layout.layer {
            first |= super::L;
            out.push(temporal << 5 | 0x10 | spatial << 1 | u8::from(inter_layer));
            if !layout.flexible {
                // TL0PICIDX.
                out.push(7);
            }
        }
        if layout.inter_picture {
            first |= super::P;
        }
        if layout.flexible {
            first |= super::F;
            if layout.inter_picture {
                let count = layout.diffs.max(1);
                for n in 1..=count {
                    out.push((n as u8) << 1 | u8::from(n < count));
                }
            }
        }
        if begin && !layout.structure.is_empty() {
            first |= super::V;
            out.extend(&layout.structure);
        }
        if begin {
            first |= super::B;
        }
        if end {
            first |= super::E;
        }
        out[0] = first;
        out
    }

    /// The payloads of one layer frame, none larger than `limit`.
    pub(crate) fn packetize(frame: &[u8], layout: &Layout, limit: usize) -> Vec<Vec<u8>> {
        let room = limit - descriptor(layout, true, false).len();
        let chunks: Vec<&[u8]> = frame.chunks(room).collect();
        let count = chunks.len();
        chunks.into_iter().enumerate().map(|(n, chunk)| [descriptor(layout, n == 0, n + 1 == count).as_slice(), chunk].concat()).collect()
    }

    /// The frames of an IVF file of VP9 (a 32-byte file header, then each frame behind its 12-byte
    /// header), and whether each is a key frame by its uncompressed header (profile 0).
    pub(crate) fn ivf_frames(file: &[u8]) -> Vec<(Vec<u8>, bool)> {
        assert_eq!(&file[..4], b"DKIF");
        assert_eq!(&file[8..12], b"VP90");
        let mut rest = &file[usize::from(u16::from_le_bytes([file[6], file[7]]))..];
        let mut frames = Vec::new();
        while !rest.is_empty() {
            let size = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
            let frame = rest[12..12 + size].to_vec();
            // frame_marker (2 bits), profile (2), show_existing_frame, frame_type (0 is a key frame).
            let key = frame[0] & 0xfc == 0x80;
            frames.push((frame, key));
            rest = &rest[12 + size..];
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::testing::{Layout, packetize, structure};
    use super::*;

    /// One packet: sequence number, timestamp, marker, payload.
    type Packet = (u64, u32, bool, Vec<u8>);

    fn run(depacketizer: &mut dyn Depacketizer, packets: &[Packet]) -> (Vec<LayerFrame>, Vec<DepacketizeError>) {
        let start = Instant::now();
        let (mut out, mut errors) = (Vec::new(), Vec::new());
        for (seq, rtp_time, marker, payload) in packets {
            let packet = RtpIn { seq: *seq, rtp_time: *rtp_time, marker: *marker, payload, arrival: start + Duration::from_millis(*seq) };
            if let Err(error) = depacketizer.push(&packet, &mut out) {
                errors.push(error);
            }
        }
        (out, errors)
    }

    fn depacketizer() -> Vp9Depacketizer {
        Vp9Depacketizer::default()
    }

    fn bytes(n: u8, len: usize) -> Vec<u8> {
        (0..len).map(|i| (i as u8).wrapping_mul(7).wrapping_add(n)).collect()
    }

    /// The packets of a picture of layer frames of these `(spatial layer, length)`, from sequence
    /// number `seq`, as the node forwards one: the marker on the last packet of the last layer.
    /// Each layer frame's bytes are `bytes(spatial + 1, length)`.
    fn picture(seq: u64, rtp_time: u32, key: bool, layers: &[(u8, usize)], limit: usize) -> Vec<Packet> {
        let mut packets = Vec::new();
        for (n, &(spatial, len)) in layers.iter().enumerate() {
            let layout = Layout::chromium(1, spatial, 0, key, key && spatial == 0);
            let payloads = packetize(&bytes(spatial + 1, len), &layout, limit);
            let count = payloads.len();
            for (i, payload) in payloads.into_iter().enumerate() {
                let last = n + 1 == layers.len() && i + 1 == count;
                packets.push((seq + packets.len() as u64, rtp_time, last, payload));
            }
        }
        packets
    }

    #[test]
    fn a_descriptor_is_read_in_both_modes_with_each_optional_field() {
        let frame = [0xaa, 0xbb];
        let read = |descriptor: &[u8]| parse(&[descriptor, &frame].concat()).unwrap();
        // The first byte alone: no picture id, no layers, a whole frame in one packet.
        let d = read(&[B | E]);
        assert_eq!(d, Descriptor { begin: true, end: true, inter_picture: false, inter_layer: false, spatial: 0, temporal: None, data_at: 1 });
        assert!(d.key());
        // A picture id of 7 bits, and of 15.
        assert_eq!(read(&[I | P, 0x55]).data_at, 2);
        assert_eq!(read(&[I | P, 0xd5, 0xaa]).data_at, 3);
        // Non-flexible mode: layer indices, then TL0PICIDX.
        let d = read(&[L | B, 2 << 5 | 1 << 4 | 1 << 1 | 1, 9]);
        assert_eq!((d.temporal, d.spatial, d.inter_layer, d.data_at), (Some(2), 1, true, 3));
        // Flexible mode: no TL0PICIDX, and with P one to three reference differences.
        assert_eq!(read(&[L | F, 0x10]).data_at, 2);
        assert_eq!(read(&[L | F | P, 0x10, 0x04]).data_at, 3);
        assert_eq!(read(&[L | F | P, 0x10, 0x05, 0x07, 0x08]).data_at, 5);
        // In non-flexible mode P brings none.
        assert_eq!(read(&[L | P, 0x10, 5]).data_at, 3);
        // The scalability structure: with resolutions of two layers; with a picture group of two
        // pictures whose reference counts are 1 and 2; with resolutions and one picture group.
        let sizes = structure(&[(320, 180), (640, 360)]);
        assert_eq!(read(&[&[V][..], &sizes].concat()).data_at, 1 + sizes.len());
        assert_eq!(read(&[V, 0x08, 2, 1 << 2, 7, 2 << 2, 7, 7]).data_at, 8);
        assert_eq!(read(&[&[V, 0x38][..], &[0; 8], &[1, 1 << 2, 7]].concat()).data_at, 13);
        // Everything at once.
        assert_eq!(read(&[I | L | F | P | V, 0x80, 1, 0x10, 0x02, 0x00, 0x00, 9]).data_at, 6);
    }

    #[test]
    fn what_stays_clear_gives_the_layers_and_whether_a_frame_is_a_key_frame() {
        let key = |descriptor: &[u8]| parse(&[descriptor, &[1]].concat()).unwrap().key();
        // Not predicted from an earlier picture, nor from a layer below.
        assert!(key(&[0]));
        assert!(key(&[L | F, 0x10]));
        // Predicted from an earlier picture.
        assert!(!key(&[P]));
        assert!(!key(&[L | F | P, 0x10, 0x02]));
        // The upper layers of a key picture: P is clear, D is set.
        assert!(!key(&[L | F, 1 << 1 | 1]));
        assert!(!key(&[L, 2 << 1 | 1, 0]));
        // Layer indices carry the temporal layer.
        assert_eq!(parse(&[L | F, 5 << 5 | 4 << 1, 1]).unwrap().temporal, Some(5));
        assert_eq!(parse(&[F, 1]).unwrap().temporal, None);
    }

    #[test]
    fn a_payload_that_does_not_follow_the_format_is_malformed_and_nothing_panics() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", vec![]),
            ("descriptor only", vec![B | E]),
            ("picture id cut short", vec![I, 0x80]),
            ("picture id missing", vec![I]),
            ("layer indices missing", vec![L | F]),
            ("TL0PICIDX missing", vec![L, 0x10]),
            ("reference difference missing", vec![F | P]),
            ("reference differences cut short", vec![F | P, 0x03, 0x03]),
            ("four reference differences", vec![F | P, 1, 1, 1, 0, 9]),
            ("structure missing", vec![V]),
            ("structure resolutions cut short", vec![V, 0x50, 1, 64, 0, 180]),
            ("picture group missing", vec![V, 0x08]),
            ("picture group cut short", vec![V, 0x08, 2, 0]),
            ("picture group differences cut short", vec![V, 0x08, 1, 3 << 2, 1, 1]),
        ];
        for (what, payload) in &cases {
            assert!(parse(payload).is_err(), "{what}");
            let (frames, errors) = run(&mut depacketizer(), &[(1, 0, false, payload.clone())]);
            // An empty payload is padding; anything else is malformed.
            assert_eq!((frames.len(), errors.len()), (0, usize::from(!payload.is_empty())), "{what}");
        }
        // Every cut of a rich descriptor, and bytes of any kind, are an error or a descriptor and
        // never a panic.
        let rich = [I | L | F | P | V | B, 0x80, 1, 0x10, 0x05, 0x02, 0x50, 1, 64, 0, 180, 2, 128, 1, 104, 5, 0, 2, 208, 9];
        for len in 0..=rich.len() {
            let _ = parse(&rich[..len]);
        }
        let mut seed = 12345u64;
        let mut d = depacketizer();
        let mut out = Vec::new();
        for n in 0..20_000u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let len = (seed >> 33) as usize % 40;
            let payload: Vec<u8> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (seed >> 56) as u8
                })
                .collect();
            let packet = RtpIn { seq: n, rtp_time: (n / 5) as u32, marker: n % 3 == 0, payload: &payload, arrival: Instant::now() };
            let _ = d.push(&packet, &mut out);
            if n % 97 == 0 {
                d.gap();
            }
        }
    }

    #[test]
    fn a_layer_frame_ends_at_its_end_bit_and_its_picture_at_the_marker() {
        // A key picture of three layers, each over several packets, and a delta picture of one.
        let mut packets = picture(500, 3000, true, &[(0, 2500), (1, 3000), (2, 400)], 1100);
        let key_packets = packets.len() as u64;
        packets.extend(picture(500 + key_packets, 6000, false, &[(2, 2000)], 1100));
        let (frames, errors) = run(&mut depacketizer(), &packets);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(frames.len(), 4);
        let shape = |f: &LayerFrame| (f.rtp_time, f.spatial, f.temporal, f.key, f.end_of_picture, f.data.len());
        // The upper layers of the key picture are not key frames: they are predicted from the
        // layer below.
        assert_eq!(shape(&frames[0]), (3000, 0, Some(0), true, false, 2500));
        assert_eq!(shape(&frames[1]), (3000, 1, Some(0), false, false, 3000));
        assert_eq!(shape(&frames[2]), (3000, 2, Some(0), false, true, 400));
        assert_eq!(shape(&frames[3]), (6000, 2, Some(0), false, true, 2000));
        // The descriptors are taken off: each frame is the sender's bytes.
        assert_eq!(frames[0].data, bytes(1, 2500));
        assert_eq!(frames[1].data, bytes(2, 3000));
        assert_eq!(frames[2].data, bytes(3, 400));
        assert_eq!(frames[3].data, bytes(3, 2000));
        // From the first packet to the last, each layer frame on its own.
        let spans: Vec<(u64, u64)> = frames.iter().map(|f| (f.first_seq, f.last_seq)).collect();
        assert_eq!(spans, vec![(500, 502), (503, 505), (506, 506), (507, 508)]);
        assert!(frames[0].last_arrival > frames[0].first_arrival);
    }

    #[test]
    fn without_layer_indices_a_frame_is_layer_zero_and_key_by_p_alone() {
        let plain = |p: u8| [vec![p | B | E], bytes(1, 20)].concat();
        let (frames, errors) = run(&mut depacketizer(), &[(1, 0, true, plain(0)), (2, 3000, true, plain(P))]);
        assert!(errors.is_empty());
        assert_eq!(frames.iter().map(|f| (f.spatial, f.temporal, f.key, f.end_of_picture)).collect::<Vec<_>>(), vec![(0, None, true, true), (0, None, false, true)]);
    }

    #[test]
    fn non_flexible_descriptors_with_a_picture_id_and_layer_indices_work_the_same() {
        let layout = Layout { flexible: false, picture_id: Some(300), layer: Some((1, 0, false)), inter_picture: true, diffs: 0, structure: Vec::new() };
        let payloads = packetize(&bytes(5, 3000), &layout, 1100);
        assert_eq!(payloads.len(), 3);
        let n = payloads.len();
        let packets: Vec<Packet> = payloads.into_iter().enumerate().map(|(i, p)| (i as u64, 9, i + 1 == n, p)).collect();
        let (frames, errors) = run(&mut depacketizer(), &packets);
        assert!(errors.is_empty());
        assert_eq!((frames[0].data.clone(), frames[0].temporal, frames[0].key), (bytes(5, 3000), Some(1), false));
    }

    #[test]
    fn after_a_gap_frames_come_again_from_the_next_layer_frames_start() {
        // Layer frames of 3, 2 and 3 packets, then a picture of one layer.
        let first = picture(10, 3000, true, &[(0, 2500), (1, 1900), (2, 2500)], 1100);
        assert_eq!(first.len(), 8);
        let next = picture(18, 6000, false, &[(2, 2500)], 1100);
        let spans = [(0, 2), (3, 4), (5, 7)];
        // Each packet of the first picture lost in turn: the frames wholly before it come, the
        // frame it is in does not, the frames that begin after it do, and the next picture is whole.
        for lost in 0..first.len() {
            let mut d = depacketizer();
            let (before, errors) = run(&mut d, &first[..lost]);
            assert!(errors.is_empty());
            d.gap();
            let (after, errors) = run(&mut d, &[&first[lost + 1..], &next[..]].concat());
            assert!(errors.is_empty(), "{lost}: {errors:?}");
            let got: Vec<(u8, u32)> = before.iter().chain(&after).map(|f| (f.spatial, f.rtp_time)).collect();
            let mut expected: Vec<(u8, u32)> = spans.iter().enumerate().filter(|(_, (a, b))| *b < lost || *a > lost).map(|(s, _)| (s as u8, 3000)).collect();
            expected.push((2, 6000));
            assert_eq!(got, expected, "lost packet {lost}");
        }
        // A gap before anything was built drops only the packets that continue a frame.
        let mut d = depacketizer();
        d.gap();
        let (after, errors) = run(&mut d, &first[1..]);
        assert!(errors.is_empty());
        assert_eq!(after.iter().map(|f| f.spatial).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[test]
    fn every_frame_of_the_clip_comes_back_as_it_was_packetized_in_either_mode() {
        let file = std::fs::read(format!("{}/testdata/video/vp9-profile0-320x180.ivf", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let clip = testing::ivf_frames(&file);
        assert_eq!(clip.len(), 60);
        assert_eq!(clip.iter().filter(|(_, key)| *key).count(), 2);
        for (flexible, with_layers, limit) in [(true, true, 1100), (true, false, 300), (false, true, 1100), (false, false, 100)] {
            let mut packets: Vec<Packet> = Vec::new();
            for (n, (frame, key)) in clip.iter().enumerate() {
                let layout = Layout {
                    flexible,
                    picture_id: Some(n as u16),
                    layer: with_layers.then_some((n as u8 % 3, 0, false)),
                    inter_picture: !key,
                    diffs: 2,
                    structure: if *key { structure(&[(320, 180)]) } else { Vec::new() },
                };
                let payloads = packetize(frame, &layout, limit);
                let count = payloads.len();
                for (i, payload) in payloads.into_iter().enumerate() {
                    packets.push((65_000 + packets.len() as u64, 3000 * n as u32, i + 1 == count, payload));
                }
            }
            let (frames, errors) = run(&mut depacketizer(), &packets);
            assert!(errors.is_empty(), "{flexible} {with_layers}: {errors:?}");
            assert_eq!(frames.len(), 60);
            let mut seq = 65_000;
            for (n, (frame, (bytes, key))) in frames.iter().zip(&clip).enumerate() {
                assert_eq!(&frame.data, bytes, "{flexible} {with_layers} {n}");
                assert_eq!((frame.key, frame.spatial, frame.end_of_picture, frame.rtp_time), (*key, 0, true, 3000 * n as u32));
                assert_eq!(frame.temporal, with_layers.then_some(n as u8 % 3));
                assert_eq!(frame.first_seq, seq);
                seq = frame.last_seq + 1;
            }
            assert_eq!(seq, 65_000 + packets.len() as u64);
        }
    }

    #[test]
    fn a_stream_joined_in_the_middle_of_a_frame_starts_with_the_next() {
        let packets = [picture(1, 0, true, &[(0, 3000)], 1100), picture(4, 3000, false, &[(2, 300)], 1100)].concat();
        let (frames, errors) = run(&mut depacketizer(), &packets[1..]);
        assert!(errors.is_empty());
        assert_eq!(frames.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![3000]);
    }

    #[test]
    fn malformed_packets_give_up_their_frame_and_the_next_frame_is_whole() {
        let good = |seq: u64, rtp_time: u32| picture(seq, rtp_time, false, &[(2, 1500)], 1100);
        let begin = |spatial: u8| -> Vec<u8> { packetize(&bytes(9, 3000), &Layout::chromium(1, spatial, 0, false, false), 1100).remove(0) };
        // Each between two good pictures: its packets (timestamp, marker, payload).
        type Case = (&'static str, Vec<(u32, bool, Vec<u8>)>);
        let cases: Vec<Case> = vec![
            ("descriptor cut short", vec![(1500, false, vec![I | B, 0x80])]),
            ("a continuation without a start", vec![(1500, false, vec![E, 1, 2])]),
            ("marker inside a frame", vec![(1500, true, begin(2))]),
            ("another picture inside a frame", vec![(1500, false, begin(2)), (1501, false, vec![F | P | L, 0x14, 0x02, 1])]),
            ("another layer inside a frame", vec![(1500, false, begin(2)), (1500, false, vec![F | P | L, 0x12, 0x02, 1])]),
        ];
        for (what, case) in cases {
            let mut packets = good(1, 0);
            let mut seq = packets.len() as u64 + 1;
            for (rtp_time, marker, payload) in case {
                packets.push((seq, rtp_time, marker, payload));
                seq += 1;
            }
            packets.extend(good(seq, 3000));
            let (frames, errors) = run(&mut depacketizer(), &packets);
            assert!(matches!(errors.as_slice(), [DepacketizeError::Malformed(_)]), "{what}: {errors:?}");
            assert_eq!(frames.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 3000], "{what}");
            assert!(frames.iter().all(|f| f.data == bytes(3, 1500)), "{what}");
        }
        // A frame whose end never came, then the next layer frame's start: the first is given up
        // and the second is taken.
        let mut packets = vec![(1, 0, false, begin(1))];
        packets.extend(good(2, 0));
        let (frames, errors) = run(&mut depacketizer(), &packets);
        assert_eq!(errors, vec![DepacketizeError::Malformed("a layer frame without its end")]);
        assert_eq!((frames.len(), frames[0].spatial), (1, 2));
        // Padding takes a sequence number and nothing else, inside a frame too.
        let mut payloads = packetize(&bytes(9, 2000), &Layout::chromium(1, 2, 0, false, false), 1100);
        let (last, first) = (payloads.pop().unwrap(), payloads.pop().unwrap());
        let (frames, errors) = run(&mut depacketizer(), &[(1, 0, false, first), (2, 0, false, vec![]), (3, 0, true, last)]);
        assert!(errors.is_empty());
        assert_eq!((frames.len(), frames[0].first_seq, frames[0].last_seq, frames[0].data.clone()), (1, 1, 3, bytes(9, 2000)));
    }

    #[test]
    fn a_layer_frame_that_never_ends_is_given_up_at_a_length_no_picture_has() {
        let begin = [vec![B | L | F, 0x10], vec![1u8; 1 << 20]].concat();
        let middle = [vec![L | F, 0x10], vec![1u8; 1 << 20]].concat();
        let mut d = depacketizer();
        let mut out = Vec::new();
        let at = Instant::now();
        let mut errors = 0;
        for seq in 0..40u64 {
            let payload = if seq == 0 { &begin } else { &middle };
            let packet = RtpIn { seq, rtp_time: 0, marker: false, payload, arrival: at };
            errors += usize::from(d.push(&packet, &mut out).is_err());
        }
        // Given up once; the rest, with no start, were dropped.
        assert_eq!((out.len(), errors), (0, 1));
        assert!(d.frame.is_none());
    }
}
