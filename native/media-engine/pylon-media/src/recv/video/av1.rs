// AV1's RTP payload format (the AOM "RTP Payload Format For AV1"): the aggregation header (Z, Y,
// W, N), OBU elements with and without their length, an OBU continued over packets, and each
// OBU put back with its size field.
//
// A sealed AV1 frame is the temporal unit's OBUs, each written with `obu_has_size_field` set and
// its size, the last one carrying the E2EE trailer after its payload (`pylon-e2ee`, `frame/codec/
// av1.rs`). The packetizer takes the size fields off and the temporal delimiters and tile lists
// out; this puts the sizes back in the one width that sealing writes (the shortest), which
// is what makes the bytes the sender's own. Opening rebuilds sizes and strips the dropped kinds
// itself, so another width, or a delimiter that came, would still open.
//
// Spatial layers are not received: an OBU extension header with a spatial id above 0 ends the
// sink. The Dependency Descriptor, which has a start-of-frame bit AV1's own payload lacks, is not
// parsed: after a loss the start of a temporal unit is judged from the first OBU of a packet.

use std::time::Instant;

use super::depacketize::{DepacketizeError, Depacketizer, LayerFrame, RtpIn};

/// The aggregation header's bits.
const Z: u8 = 0x80;
const Y: u8 = 0x40;
const N: u8 = 0x08;

const OBU_FORBIDDEN: u8 = 0x80;
const OBU_HAS_EXTENSION: u8 = 0x04;
const OBU_HAS_SIZE: u8 = 0x02;

/// OBU types that can begin a temporal unit, and the two that are never sent.
const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_TEMPORAL_DELIMITER: u8 = 2;
const OBU_FRAME_HEADER: u8 = 3;
const OBU_METADATA: u8 = 5;
const OBU_FRAME: u8 = 6;
const OBU_TILE_LIST: u8 = 8;

/// A temporal unit larger than this is not one: a unit never ended must not grow without end.
const LONGEST_UNIT: usize = 16 << 20;

/// A leb128 value at the start of `data` and the bytes it took (at most 8, as the AV1 standard
/// allows).
fn leb128(data: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (i, &byte) in data.iter().take(8).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

fn leb128_write(mut value: usize, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Whether `payload` can be the first packet of a temporal unit, as far as it shows: it continues
/// no OBU, and its first OBU is one that can open a unit (not a tile group, whose frame header is
/// in an earlier packet).
fn begins_unit(payload: &[u8]) -> bool {
    let Some(&header) = payload.first() else {
        return false;
    };
    if header & Z != 0 {
        return false;
    }
    let mut rest = &payload[1..];
    // The first element has a length field unless it is the only one (W = 1).
    if header >> 4 & 3 != 1 {
        let Some((_, used)) = leb128(rest) else {
            return false;
        };
        rest = &rest[used..];
    }
    rest.first().is_some_and(|obu| matches!(obu >> 3 & 0x0f, OBU_SEQUENCE_HEADER | OBU_TEMPORAL_DELIMITER | OBU_FRAME_HEADER | OBU_METADATA | OBU_FRAME))
}

/// What to do with packets after a gap or a malformed packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skip {
    No,
    /// Dropped until one that can begin a temporal unit, of another timestamp than the one given
    /// (the unit the loss or the error was in).
    UntilStart(Option<u32>),
}

/// The temporal unit being put together.
struct Building {
    rtp_time: u32,
    first_seq: u64,
    last_seq: u64,
    /// N on its first packet: a new coded video sequence.
    key: bool,
    /// Whether an `OBU_SEQUENCE_HEADER` was added to this unit.
    has_seq_header: bool,
    /// The highest temporal id of an OBU extension header in it.
    temporal: Option<u8>,
    first_arrival: Instant,
    last_arrival: Instant,
    /// The OBUs put together, each with its size field.
    data: Vec<u8>,
    /// The OBU that continues in the next packet, as far as it came (its header first).
    open: Vec<u8>,
    /// The last packet's last element continues in the next one (Y).
    fragment_open: bool,
}

impl Building {
    /// Puts a whole OBU, its header first, with or without its own size field, into `data` with
    /// its size field; a temporal delimiter or a tile list is left out.
    fn add_obu(&mut self, obu: &[u8]) -> Result<(), DepacketizeError> {
        let header = obu[0];
        if header & OBU_FORBIDDEN != 0 {
            return Err(DepacketizeError::Malformed("an OBU with the forbidden bit set"));
        }
        let mut at = 1;
        let mut temporal = None;
        if header & OBU_HAS_EXTENSION != 0 {
            let extension = *obu.get(1).ok_or(DepacketizeError::Malformed("an OBU extension header cut short"))?;
            at = 2;
            // temporal_id (3 bits), spatial_id (2 bits), three reserved bits.
            if extension >> 3 & 3 != 0 {
                return Err(DepacketizeError::NotReceived("AV1 with spatial layers is not received here"));
            }
            temporal = Some(extension >> 5);
        }
        let body = if header & OBU_HAS_SIZE != 0 {
            // A sender that kept the size field in its elements: it must say what the element holds.
            let (size, used) = leb128(&obu[at..]).ok_or(DepacketizeError::Malformed("an OBU size cut short"))?;
            let body = &obu[at + used..];
            if size != body.len() as u64 {
                return Err(DepacketizeError::Malformed("an OBU whose size field disagrees with its element"));
            }
            body
        } else {
            &obu[at..]
        };
        if matches!(header >> 3 & 0x0f, OBU_TEMPORAL_DELIMITER | OBU_TILE_LIST) {
            return Ok(());
        }
        if header >> 3 & 0x0f == OBU_SEQUENCE_HEADER {
            self.has_seq_header = true;
        }
        self.temporal = self.temporal.max(temporal);
        self.data.push(header | OBU_HAS_SIZE);
        if at == 2 {
            self.data.push(obu[1]);
        }
        leb128_write(body.len(), &mut self.data);
        self.data.extend_from_slice(body);
        Ok(())
    }

    /// The elements of one packet, after its aggregation header, into the unit.
    fn absorb(&mut self, payload: &[u8]) -> Result<(), DepacketizeError> {
        let malformed = DepacketizeError::Malformed;
        let header = payload[0];
        let (z, y, w) = (header & Z != 0, header & Y != 0, usize::from(header >> 4 & 3));
        if z != self.fragment_open {
            return Err(malformed(if z { "a packet continuing an OBU that was not open" } else { "a packet that starts an OBU inside one" }));
        }
        let mut rest = &payload[1..];
        let mut index = 0;
        while !rest.is_empty() {
            // With W = 0 every element has a length field. Otherwise the W-th, the last, has none.
            let element = if w != 0 && index + 1 == w {
                std::mem::take(&mut rest)
            } else {
                let (length, used) = leb128(rest).ok_or(malformed("an OBU element's length cut short"))?;
                let end = usize::try_from(length).ok().and_then(|length| used.checked_add(length)).filter(|end| *end <= rest.len());
                let end = end.ok_or(malformed("an OBU element longer than its packet"))?;
                let element = &rest[used..end];
                rest = &rest[end..];
                element
            };
            if element.is_empty() {
                return Err(malformed("an empty OBU element"));
            }
            let continues = index == 0 && z;
            let ends_here = !(rest.is_empty() && y);
            if continues {
                self.open.extend_from_slice(element);
                if ends_here {
                    let obu = std::mem::take(&mut self.open);
                    self.add_obu(&obu)?;
                }
            } else if ends_here {
                self.add_obu(element)?;
            } else {
                self.open = element.to_vec();
            }
            if self.data.len() + self.open.len() > LONGEST_UNIT {
                return Err(malformed("a temporal unit longer than any picture's"));
            }
            index += 1;
        }
        if index == 0 || (w != 0 && index != w) {
            return Err(malformed("fewer OBU elements than the aggregation header says"));
        }
        self.fragment_open = y;
        Ok(())
    }
}

/// Temporal units from AV1 packets.
pub(super) struct Av1Depacketizer {
    frame: Option<Building>,
    /// From the start, as after a gap: a stream may be joined in the middle of a unit.
    skip: Skip,
    /// Set after a packet gap until a unit carrying `OBU_SEQUENCE_HEADER` completes, so a packet
    /// claiming `N=1` without a sequence header is never marked as a key frame.
    after_gap: bool,
}

impl Default for Av1Depacketizer {
    fn default() -> Self {
        Av1Depacketizer { frame: None, skip: Skip::UntilStart(None), after_gap: false }
    }
}

impl Av1Depacketizer {
    /// Gives up the unit being built and the rest of `rtp_time`.
    fn give_up(&mut self, rtp_time: u32, why: &'static str) -> Result<(), DepacketizeError> {
        self.frame = None;
        self.skip = Skip::UntilStart(Some(rtp_time));
        Err(DepacketizeError::Malformed(why))
    }

    fn finish(&mut self, frame: Building, out: &mut Vec<LayerFrame>) {
        // Only delimiters and tile lists: nothing to send on.
        if frame.data.is_empty() {
            return;
        }
        let key = frame.key && (!self.after_gap || frame.has_seq_header);
        if frame.has_seq_header {
            self.after_gap = false;
        }
        out.push(LayerFrame {
            rtp_time: frame.rtp_time,
            first_seq: frame.first_seq,
            last_seq: frame.last_seq,
            spatial: 0,
            temporal: frame.temporal,
            key,
            end_of_picture: true,
            first_arrival: frame.first_arrival,
            last_arrival: frame.last_arrival,
            data: frame.data,
        });
    }
}

impl Depacketizer for Av1Depacketizer {
    fn push(&mut self, packet: &RtpIn<'_>, out: &mut Vec<LayerFrame>) -> Result<(), DepacketizeError> {
        // Padding: a sequence number taken, nothing of a unit.
        let Some(&header) = packet.payload.first() else {
            return Ok(());
        };
        if let Skip::UntilStart(avoid) = self.skip {
            if avoid == Some(packet.rtp_time) || !begins_unit(packet.payload) {
                return Ok(());
            }
            self.skip = Skip::No;
        }
        // The first packet of a later timestamp ends the unit before it.
        if self.frame.as_ref().is_some_and(|frame| frame.rtp_time != packet.rtp_time) {
            let frame = self.frame.take().expect("a unit being built");
            if frame.fragment_open {
                // Its last OBU never ended: what came of it cannot be opened. This packet's unit
                // goes with it, so that a unit that depends on the lost one is never handed out
                // before the error.
                return self.give_up(packet.rtp_time, "a temporal unit whose last OBU never ended");
            }
            self.finish(frame, out);
        }
        if self.frame.is_none() {
            if header & Z != 0 {
                return self.give_up(packet.rtp_time, "a packet continuing an OBU whose start did not come");
            }
            self.frame = Some(Building {
                rtp_time: packet.rtp_time,
                first_seq: packet.seq,
                last_seq: packet.seq,
                key: header & N != 0,
                has_seq_header: false,
                temporal: None,
                first_arrival: packet.arrival,
                last_arrival: packet.arrival,
                data: Vec::with_capacity(packet.payload.len() * 8),
                open: Vec::new(),
                fragment_open: false,
            });
        }
        let frame = self.frame.as_mut().expect("a unit being built");
        match frame.absorb(packet.payload) {
            Ok(()) => {}
            Err(DepacketizeError::Malformed(why)) => return self.give_up(packet.rtp_time, why),
            Err(refused) => {
                self.frame = None;
                return Err(refused);
            }
        }
        frame.last_seq = packet.seq;
        frame.last_arrival = frame.last_arrival.max(packet.arrival);
        if packet.marker {
            let frame = self.frame.take().expect("a unit being built");
            if frame.fragment_open {
                self.skip = Skip::No;
                return Err(DepacketizeError::Malformed("the marker inside an OBU's fragments"));
            }
            self.finish(frame, out);
        }
        Ok(())
    }

    fn gap(&mut self) {
        let avoid = self.frame.take().map(|frame| frame.rtp_time);
        self.skip = Skip::UntilStart(avoid);
        self.after_gap = true;
    }

    fn unfinished(&self) -> bool {
        self.frame.is_some()
    }
}

/// Test support: a temporal unit's OBUs as sealing writes them, each with its size field (the
/// shortest), without delimiters and tile lists: what a sealed frame opens to, and what this
/// puts together.
#[cfg(test)]
pub(crate) fn sealed_form(unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for o in crate::av1::obus(unit).unwrap() {
        if matches!(o.kind(), OBU_TEMPORAL_DELIMITER | OBU_TILE_LIST) {
            continue;
        }
        out.push(o.header | OBU_HAS_SIZE);
        out.extend(o.extension);
        leb128_write(o.payload.len(), &mut out);
        out.extend_from_slice(o.payload);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use pylon_e2ee::{Codec, Decryptor, Encryptor, Format, Source};

    use super::*;
    use crate::{
        KEY_LEN,
        av1::{has_sequence_header, ivf_frames, packetize},
        h264::PAYLOAD_LIMIT,
    };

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

    fn depacketizer() -> Av1Depacketizer {
        Av1Depacketizer::default()
    }

    fn clip() -> Vec<Vec<u8>> {
        let data = std::fs::read(format!("{}/testdata/video/av1-profile0-320x180.ivf", env!("CARGO_MANIFEST_DIR"))).unwrap();
        ivf_frames(&data).unwrap().into_iter().map(<[u8]>::to_vec).collect()
    }

    /// An OBU: its header byte (type, extension flag, size flag), the extension byte, the size
    /// field when asked for, then `body`.
    fn obu(kind: u8, extension: Option<u8>, sized: bool, body: &[u8]) -> Vec<u8> {
        let mut out = vec![kind << 3 | u8::from(extension.is_some()) << 2 | u8::from(sized) << 1];
        out.extend(extension);
        if sized {
            leb128_write(body.len(), &mut out);
        }
        out.extend_from_slice(body);
        out
    }

    /// The packets of unit `n` of `units` (timestamp 3000 `n`), the first sequence number `seq`.
    fn packets_of(units: &[Vec<u8>], limit: usize, seq: u64) -> Vec<Packet> {
        let mut packets = Vec::new();
        for (n, unit) in units.iter().enumerate() {
            let payloads = packetize(unit, has_sequence_header(unit), limit).unwrap();
            let count = payloads.len();
            for (i, payload) in payloads.into_iter().enumerate() {
                packets.push((seq + packets.len() as u64, 3000 * n as u32, i + 1 == count, payload));
            }
        }
        packets
    }

    #[test]
    fn every_unit_of_the_clip_comes_back_with_its_obus_sized_at_any_packet_size() {
        let units = clip();
        assert_eq!(units.len(), 60);
        // Large packets (whole OBUs, W up to 3, then the length of every element), and small ones
        // (OBUs over many packets).
        for limit in [PAYLOAD_LIMIT, 400, 120, 40, 9] {
            let packets = packets_of(&units, limit, 65_000);
            let (frames, errors) = run(&mut depacketizer(), &packets);
            assert!(errors.is_empty(), "{limit}: {errors:?}");
            assert_eq!(frames.len(), 60, "{limit}");
            let mut seq = 65_000;
            for (n, (frame, unit)) in frames.iter().zip(&units).enumerate() {
                assert_eq!(frame.data, sealed_form(unit), "{limit} {n}");
                assert_eq!((frame.rtp_time, frame.spatial, frame.temporal, frame.end_of_picture), (3000 * n as u32, 0, None, true));
                assert_eq!(frame.key, n % 30 == 0, "{limit} {n}");
                assert_eq!(frame.first_seq, seq);
                seq = frame.last_seq + 1;
            }
            assert_eq!(seq, 65_000 + packets.len() as u64);
        }
    }

    #[test]
    fn what_the_engine_seals_comes_back_byte_for_byte_and_opens() {
        let key = [4u8; KEY_LEN];
        let format = Format::from_id(1).unwrap();
        let mut sealer = Encryptor::new(1, 100);
        sealer.set_key(format, 0, &key);
        let mut opener = Decryptor::new(1024);
        opener.set_key(format, 0, &key);
        let source = Source::webcam();
        let units = clip();
        let mut depacketizer = depacketizer();
        for (n, unit) in units.iter().enumerate() {
            // As the engine does it: the unit is sealed, then the sealed bytes are packetized.
            let sealed = sealer.encrypt(Codec::Av1, &source, unit).unwrap();
            let payloads = packetize(&sealed, has_sequence_header(unit), PAYLOAD_LIMIT).unwrap();
            let count = payloads.len();
            let packets: Vec<Packet> = payloads.into_iter().enumerate().map(|(i, p)| ((n * 100 + i) as u64, 3000 * n as u32, i + 1 == count, p)).collect();
            let (frames, errors) = run(&mut depacketizer, &packets);
            assert!(errors.is_empty(), "{n}: {errors:?}");
            assert_eq!(frames.len(), 1, "{n}");
            // The bytes sealing wrote, not only bytes that open.
            assert_eq!(frames[0].data, sealed, "{n}");
            // And opened, they are the unit's OBUs as sealed, sizes included.
            assert_eq!(opener.decrypt(Codec::Av1, &source, &frames[0].data).unwrap(), sealed_form(unit), "{n}");
        }
    }

    #[test]
    fn the_aggregation_header_is_read_with_each_shape_of_packet() {
        let a = obu(OBU_SEQUENCE_HEADER, None, false, &[1, 2, 3]);
        let b = obu(OBU_METADATA, None, false, &[4; 200]);
        let c = obu(OBU_FRAME, Some(2 << 5), false, &[5; 5]);
        let sized = |o: &[u8]| {
            let mut out = Vec::new();
            leb128_write(o.len(), &mut out);
            [out.as_slice(), o].concat()
        };
        let expected = |obus: &[&[u8]]| -> Vec<u8> {
            let mut out = Vec::new();
            for o in obus {
                out.push(o[0] | OBU_HAS_SIZE);
                let at = if o[0] & OBU_HAS_EXTENSION != 0 { 2 } else { 1 };
                out.extend(&o[1..at]);
                leb128_write(o.len() - at, &mut out);
                out.extend(&o[at..]);
            }
            out
        };
        // W = 1 to 3 (the last element without a length), and W = 0 (every element with one).
        type Shape<'a> = (&'static str, Vec<u8>, Vec<&'a [u8]>);
        let shapes: Vec<Shape> = vec![
            ("W=1", [&[0x10 | N][..], &a].concat(), vec![&a]),
            ("W=2", [&[0x20][..], &sized(&a), &b].concat(), vec![&a, &b]),
            ("W=3", [&[0x30][..], &sized(&a), &sized(&b), &c].concat(), vec![&a, &b, &c]),
            ("W=0", [&[0x00][..], &sized(&a), &sized(&b), &sized(&c)].concat(), vec![&a, &b, &c]),
        ];
        for (what, payload, obus) in shapes {
            let (frames, errors) = run(&mut depacketizer(), &[(1, 0, true, payload)]);
            assert!(errors.is_empty(), "{what}: {errors:?}");
            assert_eq!(frames.len(), 1, "{what}");
            assert_eq!(frames[0].data, expected(&obus), "{what}");
            // The highest temporal id of an extension header, when there is one.
            assert_eq!(frames[0].temporal, obus.contains(&c.as_slice()).then_some(2), "{what}");
        }
        // N on the first packet makes a key unit, and only there.
        let (frames, _) = run(&mut depacketizer(), &[(1, 0, true, [&[0x10 | N][..], &a].concat()), (2, 3000, true, [&[0x10][..], &b].concat())]);
        assert_eq!(frames.iter().map(|f| f.key).collect::<Vec<_>>(), vec![true, false]);
    }

    #[test]
    fn an_obu_over_several_packets_is_put_together_and_temporal_delimiters_and_tile_lists_are_left_out() {
        let td = obu(OBU_TEMPORAL_DELIMITER, None, false, &[]);
        let tiles = obu(OBU_TILE_LIST, None, false, &[8; 10]);
        let big = obu(OBU_FRAME, None, false, &[9; 30]);
        let (first, rest) = big.split_at(10);
        let (second, third) = rest.split_at(12);
        let sized = |o: &[u8]| [&[o.len() as u8][..], o].concat();
        let packets: Vec<Packet> = vec![
            // The delimiter and the start of the big OBU, which goes on (Y); then all of it (Z, Y);
            // then its end and a tile list (Z).
            (1, 0, false, [&[0x40 | N][..], &sized(&td), &sized(first)].concat()),
            (2, 0, false, [&[0x80 | 0x40 | 0x10][..], second].concat()),
            (3, 0, true, [&[0x80 | 0x20][..], &sized(third), &tiles].concat()),
        ];
        let (frames, errors) = run(&mut depacketizer(), &packets);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, sealed_form(&big));
        assert_eq!((frames[0].first_seq, frames[0].last_seq, frames[0].key), (1, 3, true));
    }

    #[test]
    fn a_size_field_kept_in_an_element_is_taken_as_it_says_and_put_back_the_shortest() {
        // A size written in two bytes where one would do.
        let wide = [OBU_FRAME << 3 | OBU_HAS_SIZE, 0x83, 0x00, 1, 2, 3];
        let (frames, errors) = run(&mut depacketizer(), &[(1, 0, true, [&[0x10][..], &wide].concat())]);
        assert!(errors.is_empty());
        assert_eq!(frames[0].data, vec![OBU_FRAME << 3 | OBU_HAS_SIZE, 3, 1, 2, 3]);
    }

    #[test]
    fn an_obu_that_says_it_has_a_spatial_layer_ends_the_sink() {
        let layered = obu(OBU_FRAME, Some(1 << 3), false, &[1; 8]);
        let base = obu(OBU_FRAME, Some(1 << 5), false, &[1; 8]);
        let mut d = depacketizer();
        let (frames, errors) = run(&mut d, &[(1, 0, true, [&[0x10][..], &base].concat()), (2, 3000, true, [&[0x10][..], &layered].concat())]);
        assert_eq!(frames.len(), 1);
        assert_eq!(errors, vec![DepacketizeError::NotReceived("AV1 with spatial layers is not received here")]);
    }

    #[test]
    fn a_payload_that_does_not_follow_the_format_is_malformed_and_nothing_panics() {
        let a = obu(OBU_FRAME, None, false, &[1; 20]);
        let good = |seq: u64, rtp_time: u32| (seq, rtp_time, true, [&[0x10 | N][..], &a].concat());
        // Each between two good units, at timestamp 1500: its packets' markers and payloads.
        type Case = (&'static str, Vec<(bool, Vec<u8>)>);
        let cases: Vec<Case> = vec![
            ("only the header", vec![(true, vec![0x10])]),
            ("a length cut short", vec![(true, vec![0x20, 0x80])]),
            ("an element longer than its packet", vec![(true, vec![0x00, 9, 1, 2])]),
            ("an empty element", vec![(true, vec![0x00, 0])]),
            ("the last element missing", vec![(true, vec![0x20, 1, OBU_FRAME << 3])]),
            ("fewer elements than W", vec![(true, vec![0x30, 1, OBU_FRAME << 3])]),
            ("forbidden bit", vec![(true, vec![0x10, 0x80, 1])]),
            ("extension cut short", vec![(true, vec![0x10, OBU_FRAME << 3 | OBU_HAS_EXTENSION])]),
            ("size field cut short", vec![(true, vec![0x10, OBU_FRAME << 3 | OBU_HAS_SIZE, 0x80])]),
            ("size field that disagrees", vec![(true, vec![0x10, OBU_FRAME << 3 | OBU_HAS_SIZE, 9, 1])]),
            ("continuation of nothing", vec![(true, vec![0x80 | 0x10, 1, 2])]),
            ("a start inside a fragment", vec![(false, vec![0x40 | 0x10, OBU_FRAME << 3, 1]), (true, vec![0x10, OBU_FRAME << 3, 1])]),
            ("marker inside a fragment", vec![(true, vec![0x40 | 0x10, OBU_FRAME << 3, 1])]),
        ];
        for (what, case) in cases {
            let mut packets = vec![good(1, 0)];
            for (marker, payload) in case {
                packets.push((packets.len() as u64 + 1, 1500, marker, payload));
            }
            packets.push(good(packets.len() as u64 + 1, 3000));
            let (frames, errors) = run(&mut depacketizer(), &packets);
            assert!(matches!(errors.as_slice(), [DepacketizeError::Malformed(_)]), "{what}: {errors:?}");
            // The units on either side of it are whole.
            assert_eq!(frames.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 3000], "{what}");
        }
        // A unit whose last OBU never ended, cut short by the next timestamp: given up with the
        // unit that cut it short; the one after goes on.
        let packets = vec![(1, 0, false, vec![0x40 | 0x10, OBU_FRAME << 3, 1]), good(2, 3000), good(3, 6000)];
        let (frames, errors) = run(&mut depacketizer(), &packets);
        assert!(matches!(errors.as_slice(), [DepacketizeError::Malformed(_)]), "{errors:?}");
        assert_eq!(frames.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![6000]);
        // Padding takes a sequence number and nothing else.
        let (frames, errors) = run(&mut depacketizer(), &[(1, 0, false, [&[0x10 | N][..], &a].concat()), (2, 0, false, vec![]), (3, 0, true, [&[0x10][..], &a].concat())]);
        assert!(errors.is_empty());
        assert_eq!((frames.len(), frames[0].first_seq, frames[0].last_seq), (1, 1, 3));
        // Bytes of any kind are a unit, an error or nothing, never a panic.
        let mut seed = 99u64;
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
    fn a_unit_that_never_ends_is_given_up_at_a_length_no_picture_has() {
        let begin = [vec![0x40 | 0x10, OBU_FRAME << 3], vec![1u8; 1 << 20]].concat();
        let middle = [vec![0x80 | 0x40 | 0x10], vec![1u8; 1 << 20]].concat();
        let mut d = depacketizer();
        let mut out = Vec::new();
        let at = Instant::now();
        let mut errors = 0;
        for seq in 0..40u64 {
            let payload = if seq == 0 { &begin } else { &middle };
            let packet = RtpIn { seq, rtp_time: 0, marker: false, payload, arrival: at };
            errors += usize::from(d.push(&packet, &mut out).is_err());
        }
        // Given up once; the packets after it, none of which can begin a unit, were dropped.
        assert_eq!((out.len(), errors), (0, 1));
        assert!(d.frame.is_none());
    }

    #[test]
    fn after_a_gap_units_come_again_from_the_next_that_begins() {
        let units: Vec<Vec<u8>> = clip().into_iter().take(4).collect();
        let packets = packets_of(&units, 30, 1000);
        // Each packet of the second unit lost in turn: it is not delivered, the units before and
        // after are, whole.
        let of = |n: u32| packets.iter().enumerate().filter(|(_, p)| p.1 == 3000 * n).map(|(i, _)| i).collect::<Vec<_>>();
        let second = of(1);
        assert!(second.len() >= 4);
        for &lost in &second {
            let mut d = depacketizer();
            let (mut got, errors) = run(&mut d, &packets[..lost]);
            assert!(errors.is_empty());
            d.gap();
            let (rest, errors) = run(&mut d, &packets[lost + 1..]);
            assert!(errors.is_empty(), "{lost}: {errors:?}");
            got.extend(rest);
            assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![0, 6000, 9000], "lost {lost}");
            assert_eq!(got[1].data, sealed_form(&units[2]));
        }
        // A gap between two units drops nothing; one before anything was built drops the packets
        // that cannot begin a unit.
        let mut d = depacketizer();
        let (mut got, _) = run(&mut d, &packets[..second[0]]);
        d.gap();
        got.extend(run(&mut d, &packets[second[0]..]).0);
        assert_eq!(got.len(), 4);
        let mut d = depacketizer();
        d.gap();
        let (got, errors) = run(&mut d, &packets[1..]);
        assert!(errors.is_empty());
        assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![3000, 6000, 9000]);
    }

    #[test]
    fn a_stream_joined_in_the_middle_of_a_unit_starts_with_the_next() {
        let units: Vec<Vec<u8>> = clip().into_iter().take(3).collect();
        let packets = packets_of(&units, 200, 1);
        let (got, errors) = run(&mut depacketizer(), &packets[2..]);
        assert!(errors.is_empty());
        assert_eq!(got.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![3000, 6000]);
    }

    #[test]
    fn after_a_gap_a_unit_claiming_n_without_sequence_header_is_not_a_key_frame() {
        let mut d = depacketizer();
        let seq = obu(OBU_SEQUENCE_HEADER, None, false, &[1, 2, 3]);
        let frame = obu(OBU_FRAME, None, false, &[4; 20]);
        let (initial, errors) = run(&mut d, &[(1, 0, true, [&[0x10 | N][..], &seq].concat())]);
        assert!(errors.is_empty());
        assert!(initial[0].key);
        d.gap();
        let (got, errors) = run(&mut d, &[(3, 3000, true, [&[0x10 | N][..], &frame].concat())]);
        assert!(errors.is_empty());
        assert_eq!(got.len(), 1);
        assert!(!got[0].key, "a unit with N=1 after a gap lacking OBU_SEQUENCE_HEADER must not be marked as a key frame");
    }
}
