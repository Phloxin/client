// The H26x RTP payload formats, non-interleaved: single NAL unit packets, aggregation packets and
// fragmentation units, put back into the Annex-B access unit the sender sealed. H264's (RFC 6184,
// packetization mode 1: STAP-A and FU-A) is the one received today. H265's (RFC 7798: AP and FU,
// without DONL) has the same three shapes with a two-byte NAL unit header: it is another
// `NalSyntax`, nothing else here changes.
//
// A key picture needs the parameter sets its slices refer to. They travel clear (frame
// encryption leaves them as they are), so each sink remembers the last of each id it saw: an IDR
// picture whose sets are neither in its access unit nor remembered is not a key picture, and one
// whose sets are remembered gets them put in front, so that a decoder opened afresh can start
// there. A sender that sends its sets only with its first IDR picture still recovers from a loss.

use std::{collections::HashMap, marker::PhantomData};

use super::depacketize::{DepacketizeError, Depacketizer, LONGEST_FRAME, LayerFrame, RtpIn};

const START_CODE: [u8; 4] = [0, 0, 0, 1];
/// A fragmentation unit's start and end bits, in the byte after the payload header.
const FU_START: u8 = 0x80;
const FU_END: u8 = 0x40;
/// The length field before each unit of an aggregation packet.
const UNIT_LENGTH: usize = 2;
/// A parameter set longer than this is not remembered: real ones are tens to a few hundred bytes,
/// and what a sink remembers stays bounded by the ids' ranges times this.
const LONGEST_SET: usize = 4096;

/// One parameter set, as far as a key picture's references go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ParameterSet {
    /// Its place in the chain a slice refers through: 0 the set a slice names (the PPS), 1 the set
    /// that one names (the SPS), 2 for H265 the SPS's VPS.
    pub place: usize,
    pub id: u32,
    /// The id of the set at the next place it refers to; `None` at the last place.
    pub refers: Option<u32>,
}

/// What differs between the H26x codecs' NAL unit headers and payload formats.
pub(super) trait NalSyntax: Send + 'static {
    /// Bytes of a NAL unit header, and of a packet's payload header.
    const HEADER: usize;
    /// The payload header's type of an aggregation packet.
    const AGGREGATION: u8;
    /// The payload header's type of a fragmentation unit.
    const FRAGMENTATION: u8;
    /// The type a NAL unit header (or payload header) names; `header` has `HEADER` bytes.
    fn nal_type(header: &[u8]) -> u8;
    /// A type a single NAL unit packet carries: a NAL unit of the codec itself.
    fn single(nal_type: u8) -> bool;
    /// The type of the fragmented unit, from the FU header.
    fn fragment_type(fu_header: u8) -> u8;
    /// The fragmented unit's own NAL unit header, from the payload header and its type.
    fn fragment_header(payload_header: &[u8], nal_type: u8, out: &mut Vec<u8>);
    /// A slice of a picture decodable with nothing before it but its parameter sets.
    fn key(nal_type: u8) -> bool;
    /// An access unit delimiter: the one unit that stays first, before any parameter set.
    fn delimiter(nal_type: u8) -> bool;
    /// The parameter set `nal` is (a whole unit, header first), read from its clear bytes; `None`
    /// for any other unit and for a set whose ids cannot be read.
    fn parameter_set(nal: &[u8]) -> Option<ParameterSet>;
    /// The id of the set at place 0 that the slice `nal` names, from the start of its slice header
    /// (which frame encryption leaves clear up to that id); `nal` may be the first bytes of the
    /// slice only.
    fn slice_parameter_set(nal: &[u8]) -> Option<u32>;
    /// `nal` (its header and at least what follows of it) can only be the first of an access
    /// unit or come before its first slice: a parameter set, a delimiter, SEI, or the first slice
    /// of a picture. Read from what stays clear under frame encryption (the NAL unit header and a
    /// slice's first bits).
    fn begins_access_unit(nal: &[u8]) -> bool;
}

/// H264, RFC 6184 in packetization mode 1.
pub(super) struct H264;

impl NalSyntax for H264 {
    const HEADER: usize = 1;
    const AGGREGATION: u8 = 24;
    const FRAGMENTATION: u8 = 28;

    fn nal_type(header: &[u8]) -> u8 {
        header[0] & 0x1f
    }

    fn single(nal_type: u8) -> bool {
        (1..=23).contains(&nal_type)
    }

    fn fragment_type(fu_header: u8) -> u8 {
        fu_header & 0x1f
    }

    fn fragment_header(payload_header: &[u8], nal_type: u8, out: &mut Vec<u8>) {
        // F and NRI from the FU indicator.
        out.push((payload_header[0] & 0xe0) | nal_type);
    }

    fn key(nal_type: u8) -> bool {
        // A coded slice of an IDR picture.
        nal_type == 5
    }

    fn delimiter(nal_type: u8) -> bool {
        nal_type == 9
    }

    fn parameter_set(nal: &[u8]) -> Option<ParameterSet> {
        let mut bits = Rbsp::new(nal.get(H264::HEADER..)?);
        match H264::nal_type(nal) {
            // SPS: profile_idc, the constraint flags and level_idc, then seq_parameter_set_id.
            7 => {
                bits.skip(24)?;
                let id = bits.ue().filter(|id| *id <= 31)?;
                Some(ParameterSet { place: 1, id, refers: None })
            }
            // PPS: pic_parameter_set_id, seq_parameter_set_id.
            8 => {
                let id = bits.ue().filter(|id| *id <= 255)?;
                let sps = bits.ue().filter(|id| *id <= 31)?;
                Some(ParameterSet { place: 0, id, refers: Some(sps) })
            }
            _ => None,
        }
    }

    fn slice_parameter_set(nal: &[u8]) -> Option<u32> {
        // first_mb_in_slice, slice_type, pic_parameter_set_id.
        let mut bits = Rbsp::new(nal.get(H264::HEADER..)?);
        bits.ue()?;
        bits.ue().filter(|kind| *kind <= 9)?;
        bits.ue().filter(|id| *id <= 255)
    }

    fn begins_access_unit(nal: &[u8]) -> bool {
        match H264::nal_type(nal) {
            // SEI, SPS, PPS, the access unit delimiter, and SPS extension to the reserved types the
            // standard puts before a picture's first slice.
            6..=9 | 13..=18 => true,
            // A slice whose first_mb_in_slice, ue(v) first in its header, is 0: a single 1 bit.
            1 | 5 => nal.get(1).is_some_and(|b| b & 0x80 != 0),
            _ => false,
        }
    }
}

/// The bits of a NAL unit's payload, its emulation prevention bytes left out.
struct Rbsp<'a> {
    bytes: &'a [u8],
    at: usize,
    /// The current byte, and how many of its bits are still to read.
    byte: u8,
    left: u8,
    /// Zero bytes just read in a row: a 3 after two of them is an emulation prevention byte.
    zeros: u8,
}

impl<'a> Rbsp<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Rbsp { bytes, at: 0, byte: 0, left: 0, zeros: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        if self.left == 0 {
            let mut byte = *self.bytes.get(self.at)?;
            self.at += 1;
            if self.zeros >= 2 && byte == 3 {
                byte = *self.bytes.get(self.at)?;
                self.at += 1;
                self.zeros = 0;
            }
            self.zeros = if byte == 0 { self.zeros + 1 } else { 0 };
            (self.byte, self.left) = (byte, 8);
        }
        self.left -= 1;
        Some(u32::from(self.byte >> self.left & 1))
    }

    fn skip(&mut self, bits: u32) -> Option<()> {
        for _ in 0..bits {
            self.bit()?;
        }
        Some(())
    }

    /// An unsigned Exp-Golomb value, ue(v), of at most 32 bits.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut value = 0u64;
        for _ in 0..zeros {
            value = value << 1 | u64::from(self.bit()?);
        }
        u32::try_from((1u64 << zeros) - 1 + value).ok()
    }
}

/// The parameter sets a sink has seen, the last of each id at each place: the whole unit, header
/// first, and the id it refers to.
#[derive(Default)]
struct ParameterSets {
    sets: HashMap<(usize, u32), (Vec<u8>, Option<u32>)>,
}

impl ParameterSets {
    /// The sets a slice naming `id` at place 0 needs, the last place first (the order a decoder
    /// must read them in); `None` when one of them was never seen.
    fn chain(&self, id: u32) -> Option<Vec<&[u8]>> {
        let mut chain = Vec::new();
        let (mut place, mut id) = (0, Some(id));
        while let Some(wanted) = id {
            let (nal, refers) = self.sets.get(&(place, wanted))?;
            chain.push(nal.as_slice());
            (place, id) = (place + 1, *refers);
        }
        chain.reverse();
        Some(chain)
    }
}

/// What to do with packets after a gap or a malformed packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skip {
    /// Nothing to skip.
    No,
    /// The next packet decides: taken if it begins an access unit, else its timestamp is skipped.
    UntilStart,
    /// Packets of this timestamp belong to a frame given up.
    Timestamp(u32),
}

/// The frame being put together.
struct Building {
    rtp_time: u32,
    first_seq: u64,
    last_seq: u64,
    /// Where each unit's start code is in `data`, and the unit's type.
    units: Vec<(usize, u8)>,
    /// The first slice of a key picture that came: the set it names, when its header could be
    /// read.
    key_slice: Option<Option<u32>>,
    first_arrival: std::time::Instant,
    last_arrival: std::time::Instant,
    data: Vec<u8>,
    /// A fragmented unit is open: its start came and its end did not yet.
    fragment_open: bool,
}

impl Building {
    /// Starts a unit of `nal_type`, whose first bytes (header first) are `head`, at the end of
    /// `data`.
    fn begin_unit<S: NalSyntax>(&mut self, nal_type: u8, head: &[u8]) {
        if S::key(nal_type) && self.key_slice.is_none() {
            self.key_slice = Some(S::slice_parameter_set(head));
        }
        self.units.push((self.data.len(), nal_type));
        self.data.extend_from_slice(&START_CODE);
    }

    /// The bytes it takes: its units, and their places, which take more than units of a few bytes.
    fn held(&self) -> usize {
        self.data.len() + std::mem::size_of_val(self.units.as_slice())
    }

    /// The unit at `index`, header first.
    fn unit(&self, index: usize) -> &[u8] {
        let start = self.units[index].0 + START_CODE.len();
        let end = self.units.get(index + 1).map_or(self.data.len(), |(next, _)| *next);
        &self.data[start..end]
    }

    /// The finished frame: the parameter sets it carries remembered in `sets`, and taken for a key
    /// picture when its key slice's sets are in it or remembered. When any of them comes from
    /// memory, the whole chain is put in front (after a leading delimiter), so a decoder reads
    /// each set after the one it refers to.
    fn finish<S: NalSyntax>(mut self, sets: &mut ParameterSets) -> LayerFrame {
        let mut here = Vec::new();
        for index in 0..self.units.len() {
            let nal = self.unit(index);
            if let Some(set) = S::parameter_set(nal)
                && nal.len() <= LONGEST_SET
            {
                sets.sets.insert((set.place, set.id), (nal.to_vec(), set.refers));
                here.push(nal.to_vec());
            }
        }
        let chain = self.key_slice.flatten().and_then(|id| sets.chain(id));
        let key = chain.is_some();
        if let Some(chain) = chain
            && !chain.iter().all(|nal| here.iter().any(|kept| kept == nal))
        {
            let at = self.units.iter().find(|(_, nal_type)| !S::delimiter(*nal_type)).map_or(self.data.len(), |(at, _)| *at);
            let front: Vec<u8> = chain.iter().flat_map(|nal| START_CODE.iter().chain(nal.iter()).copied()).collect();
            self.data.splice(at..at, front);
        }
        LayerFrame {
            rtp_time: self.rtp_time,
            first_seq: self.first_seq,
            last_seq: self.last_seq,
            spatial: 0,
            temporal: None,
            key,
            end_of_picture: true,
            first_arrival: self.first_arrival,
            last_arrival: self.last_arrival,
            data: self.data,
        }
    }
}

/// Access units from H26x packets.
pub(super) struct H26xDepacketizer<S: NalSyntax> {
    frame: Option<Building>,
    /// From the start, as after a gap: a stream may be joined in the middle of a frame.
    skip: Skip,
    /// Kept across gaps: a set stays valid until the sender sends another of its id.
    sets: ParameterSets,
    syntax: PhantomData<S>,
}

impl<S: NalSyntax> Default for H26xDepacketizer<S> {
    fn default() -> Self {
        H26xDepacketizer { frame: None, skip: Skip::UntilStart, sets: ParameterSets::default(), syntax: PhantomData }
    }
}

impl<S: NalSyntax> H26xDepacketizer<S> {
    /// Whether `payload` is the first packet of an access unit, as far as it shows.
    fn begins_access_unit(payload: &[u8]) -> bool {
        if payload.len() < S::HEADER {
            return false;
        }
        let kind = S::nal_type(payload);
        if S::single(kind) {
            S::begins_access_unit(payload)
        } else if kind == S::AGGREGATION {
            let rest = &payload[S::HEADER..];
            let len = rest.get(..UNIT_LENGTH).map_or(0, |l| usize::from(u16::from_be_bytes([l[0], l[1]])));
            rest.get(UNIT_LENGTH..UNIT_LENGTH + len).is_some_and(|unit| unit.len() >= S::HEADER && S::begins_access_unit(unit))
        } else if kind == S::FRAGMENTATION {
            let Some(&fu) = payload.get(S::HEADER) else {
                return false;
            };
            if fu & FU_START == 0 {
                return false;
            }
            let mut nal = Vec::with_capacity(S::HEADER + 2);
            S::fragment_header(payload, S::fragment_type(fu), &mut nal);
            nal.extend(payload[S::HEADER + 1..].iter().take(2));
            S::begins_access_unit(&nal)
        } else {
            false
        }
    }

    /// Adds the packet's units to `frame`.
    fn add(frame: &mut Building, payload: &[u8]) -> Result<(), &'static str> {
        if payload.len() < S::HEADER {
            return Err("a payload shorter than its header");
        }
        let kind = S::nal_type(payload);
        if S::single(kind) {
            if frame.fragment_open {
                return Err("a NAL unit inside a fragmented unit");
            }
            frame.begin_unit::<S>(kind, payload);
            frame.data.extend_from_slice(payload);
        } else if kind == S::AGGREGATION {
            if frame.fragment_open {
                return Err("an aggregation packet inside a fragmented unit");
            }
            let mut rest = &payload[S::HEADER..];
            if rest.is_empty() {
                return Err("an aggregation packet without units");
            }
            while !rest.is_empty() {
                let Some(length) = rest.get(..UNIT_LENGTH) else {
                    return Err("an aggregation unit's length cut short");
                };
                let len = usize::from(u16::from_be_bytes([length[0], length[1]]));
                let Some(unit) = rest.get(UNIT_LENGTH..UNIT_LENGTH + len) else {
                    return Err("an aggregation unit longer than its packet");
                };
                if unit.len() < S::HEADER {
                    return Err("an aggregation unit shorter than its header");
                }
                frame.begin_unit::<S>(S::nal_type(unit), unit);
                frame.data.extend_from_slice(unit);
                rest = &rest[UNIT_LENGTH + len..];
            }
        } else if kind == S::FRAGMENTATION {
            let Some(&fu) = payload.get(S::HEADER) else {
                return Err("a fragmentation unit without its FU header");
            };
            let body = &payload[S::HEADER + 1..];
            let (start, end) = (fu & FU_START != 0, fu & FU_END != 0);
            if start && end {
                return Err("a fragmentation unit that starts and ends its unit");
            }
            if start {
                if frame.fragment_open {
                    return Err("a fragmented unit started inside another");
                }
                let nal_type = S::fragment_type(fu);
                let mut head = Vec::with_capacity(S::HEADER + 16);
                S::fragment_header(payload, nal_type, &mut head);
                head.extend(body.iter().take(16));
                frame.begin_unit::<S>(nal_type, &head);
                frame.data.extend_from_slice(&head[..S::HEADER]);
                frame.fragment_open = true;
            } else if !frame.fragment_open {
                return Err("a fragment without its unit's start");
            }
            frame.data.extend_from_slice(body);
            if end {
                frame.fragment_open = false;
            }
        } else {
            return Err("a payload type not sent in packetization mode 1");
        }
        Ok(())
    }

    /// Gives up the frame being built and the rest of `rtp_time`.
    fn give_up(&mut self, rtp_time: u32, why: &'static str) -> Result<(), DepacketizeError> {
        self.frame = None;
        self.skip = Skip::Timestamp(rtp_time);
        Err(DepacketizeError::Malformed(why))
    }
}

impl<S: NalSyntax> Depacketizer for H26xDepacketizer<S> {
    fn push(&mut self, packet: &RtpIn<'_>, out: &mut Vec<LayerFrame>) -> Result<(), DepacketizeError> {
        // Padding: a sequence number taken, nothing of a frame.
        if packet.payload.is_empty() {
            return Ok(());
        }
        match self.skip {
            Skip::Timestamp(rtp_time) if rtp_time == packet.rtp_time => return Ok(()),
            Skip::UntilStart if !Self::begins_access_unit(packet.payload) => {
                self.skip = Skip::Timestamp(packet.rtp_time);
                return Ok(());
            }
            _ => self.skip = Skip::No,
        }

        // The first packet of a later timestamp ends the frame before it.
        if self.frame.as_ref().is_some_and(|frame| frame.rtp_time != packet.rtp_time) {
            let frame = self.frame.take().expect("a frame being built");
            if frame.fragment_open {
                // Its last unit never ended: what came of it cannot be opened or decoded. This
                // packet's frame goes with it, so that every frame handed out is older than the
                // error and a frame that depends on the lost one is never handed out before it.
                return self.give_up(packet.rtp_time, "a fragmented unit without its end");
            }
            out.push(frame.finish::<S>(&mut self.sets));
        }
        let frame = self.frame.get_or_insert_with(|| Building {
            rtp_time: packet.rtp_time,
            first_seq: packet.seq,
            last_seq: packet.seq,
            units: Vec::new(),
            key_slice: None,
            first_arrival: packet.arrival,
            last_arrival: packet.arrival,
            data: Vec::with_capacity(packet.payload.len() * 8),
            fragment_open: false,
        });
        if let Err(why) = Self::add(frame, packet.payload) {
            return self.give_up(packet.rtp_time, why);
        }
        if frame.held() > LONGEST_FRAME {
            return self.give_up(packet.rtp_time, "an access unit longer than any picture's");
        }
        frame.last_seq = packet.seq;
        frame.last_arrival = frame.last_arrival.max(packet.arrival);
        if packet.marker {
            let frame = self.frame.take().expect("a frame being built");
            if frame.fragment_open {
                self.skip = Skip::No;
                return Err(DepacketizeError::Malformed("the marker inside a fragmented unit"));
            }
            out.push(frame.finish::<S>(&mut self.sets));
        }
        Ok(())
    }

    fn gap(&mut self) {
        self.frame = None;
        self.skip = Skip::UntilStart;
    }

    fn unfinished(&self) -> bool {
        self.frame.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::h264::{self, PAYLOAD_LIMIT};

    /// The clip's access units with every start code four bytes long, as `pylon_e2ee` opens them.
    pub(crate) fn four_byte_start_codes(access_unit: &[u8]) -> Vec<u8> {
        h264::nal_units(access_unit).iter().flat_map(|nal| START_CODE.iter().chain(nal.iter()).copied()).collect()
    }

    fn clip(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/testdata/video/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// One packet: sequence number, timestamp, marker, payload.
    type Packet = (u64, u32, bool, Vec<u8>);

    /// `frames` packetized as the engine sends them, from sequence number `seq`, 3000 ticks apart.
    fn packets_of(frames: &[Vec<u8>], seq: u64) -> Vec<Packet> {
        let mut packets = Vec::new();
        for (n, frame) in frames.iter().enumerate() {
            let payloads = h264::packetize(frame, PAYLOAD_LIMIT);
            let count = payloads.len();
            for (i, payload) in payloads.into_iter().enumerate() {
                packets.push((seq + packets.len() as u64, 3000 * n as u32, i + 1 == count, payload));
            }
        }
        packets
    }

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

    fn h264() -> H26xDepacketizer<H264> {
        H26xDepacketizer::default()
    }

    #[test]
    fn every_access_unit_of_the_clips_comes_back_as_it_was_packetized() {
        for name in ["h264-constrained-baseline-320x180.h264", "h264-high-320x180.h264", "h264-size-change-320x180-to-256x144.h264"] {
            let data = clip(name);
            let units: Vec<Vec<u8>> = h264::access_units(&data).into_iter().map(<[u8]>::to_vec).collect();
            assert_eq!(units.len(), 60, "{name}");
            let packets = packets_of(&units, 65_000);
            let (frames, errors) = run(&mut h264(), &packets);
            assert!(errors.is_empty(), "{name}: {errors:?}");
            assert_eq!(frames.len(), 60, "{name}");
            let mut seq = 65_000;
            for (n, (frame, unit)) in frames.iter().zip(&units).enumerate() {
                assert_eq!(frame.data, four_byte_start_codes(unit), "{name} {n}");
                assert_eq!(frame.key, n % 30 == 0, "{name} {n}");
                assert_eq!((frame.rtp_time, frame.spatial, frame.temporal, frame.end_of_picture), (3000 * n as u32, 0, None, true));
                assert_eq!(frame.first_seq, seq);
                seq = frame.last_seq + 1;
                assert!(frame.last_arrival >= frame.first_arrival);
            }
            // Single NAL units, STAP-A and FU-A all came through.
            let kinds: std::collections::HashSet<&str> = packets.iter().map(|p| h264::packet_kind(&p.3)).collect();
            assert_eq!(kinds.len(), 3, "{name}: {kinds:?}");
        }
    }

    fn nal(header: u8, len: usize) -> Vec<u8> {
        let mut nal = vec![header, 0x80];
        nal.extend((2..len).map(|i| (i % 251) as u8 + 1));
        nal
    }

    fn annex_b(nals: &[Vec<u8>]) -> Vec<u8> {
        nals.iter().flat_map(|nal| START_CODE.iter().chain(nal.iter()).copied()).collect()
    }

    /// A unit of `header` whose payload is `fixed`, then `values` as ue(v), a stop bit, and `len`
    /// bytes after.
    fn coded(header: u8, fixed: &[u8], values: &[u32], len: usize) -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::new();
        for value in values {
            let code = u64::from(*value) + 1;
            let width = 64 - code.leading_zeros();
            bits.extend(std::iter::repeat_n(false, width as usize - 1));
            bits.extend((0..width).rev().map(|n| code >> n & 1 == 1));
        }
        bits.push(true);
        let mut nal = [&[header][..], fixed].concat();
        nal.extend(bits.chunks(8).map(|byte| byte.iter().enumerate().fold(0u8, |acc, (n, bit)| acc | u8::from(*bit) << (7 - n))));
        nal.extend((0..len).map(|i| (i % 251) as u8 + 1));
        nal
    }

    /// An SPS of `id` (Constrained Baseline, level 3.0), its other fields `tail`.
    fn sps(id: u32, tail: usize) -> Vec<u8> {
        coded(0x67, &[0x42, 0xc0, 0x1e], &[id], tail)
    }

    fn pps(id: u32, sps: u32) -> Vec<u8> {
        coded(0x68, &[], &[id, sps], 2)
    }

    /// An IDR slice, first of its picture (an I slice), naming PPS `pps`.
    fn idr(pps: u32, len: usize) -> Vec<u8> {
        coded(0x65, &[], &[0, 7, pps], len)
    }

    /// An access unit delimiter.
    fn aud() -> Vec<u8> {
        vec![0x09, 0xf0]
    }

    /// The frames `units` make, in turn, through one depacketizer.
    fn frames_of(depacketizer: &mut dyn Depacketizer, units: &[Vec<Vec<u8>>]) -> Vec<LayerFrame> {
        let frames: Vec<Vec<u8>> = units.iter().map(|nals| annex_b(nals)).collect();
        let (out, errors) = run(depacketizer, &packets_of(&frames, 1));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(out.len(), units.len());
        out
    }

    #[test]
    fn the_ids_of_parameter_sets_and_slices_are_read_past_emulation_prevention_bytes() {
        assert_eq!(H264::parameter_set(&sps(31, 4)), Some(ParameterSet { place: 1, id: 31, refers: None }));
        assert_eq!(H264::parameter_set(&pps(255, 3)), Some(ParameterSet { place: 0, id: 255, refers: Some(3) }));
        assert_eq!(H264::slice_parameter_set(&idr(17, 4)), Some(17));
        // Out of their ranges, cut short, or not a set.
        assert_eq!(H264::parameter_set(&sps(32, 4)), None);
        assert_eq!(H264::parameter_set(&pps(256, 0)), None);
        assert_eq!(H264::parameter_set(&pps(1, 32)), None);
        assert_eq!(H264::parameter_set(&[0x67, 0x42, 0xc0]), None);
        assert_eq!(H264::parameter_set(&idr(0, 4)), None);
        assert_eq!(H264::slice_parameter_set(&[0x65, 0x80]), None);
        // The 3 after two zero bytes is not a bit of the payload: the 1 after it is.
        let mut bits = Rbsp::new(&[0x00, 0x00, 0x03, 0x80]);
        bits.skip(16).unwrap();
        assert_eq!(bits.ue(), Some(0));
        // A 3 after a single zero byte is one.
        let mut bits = Rbsp::new(&[0x00, 0x03]);
        bits.skip(14).unwrap();
        assert_eq!((bits.bit(), bits.bit(), bits.bit()), (Some(1), Some(1), None));
    }

    #[test]
    fn a_frame_ends_at_its_marker_or_at_the_next_timestamp() {
        let frames = [annex_b(&[sps(0, 8), pps(0, 0), idr(0, 3000)]), annex_b(&[nal(0x41, 500)]), annex_b(&[nal(0x41, 400)])];
        let mut packets = packets_of(&frames, 1);
        // The second frame's marker never set: the third's first packet ends it.
        let last_of_second = packets.iter().rposition(|p| p.1 == 3000).unwrap();
        packets[last_of_second].2 = false;
        let mut depacketizer = h264();
        let (frames_out, errors) = run(&mut depacketizer, &packets[..last_of_second + 1]);
        assert!(errors.is_empty());
        assert_eq!(frames_out.len(), 1, "the second waits for its end");
        let (rest, errors) = run(&mut depacketizer, &packets[last_of_second + 1..]);
        assert!(errors.is_empty());
        assert_eq!(rest.iter().map(|f| (f.rtp_time, f.data.clone())).collect::<Vec<_>>(), vec![(3000, frames[1].clone()), (6000, frames[2].clone())]);
        assert!(frames_out[0].key && !rest[0].key && !rest[1].key);
    }

    #[test]
    fn an_idr_picture_with_its_parameter_sets_in_its_access_unit_is_a_key_picture_as_it_came() {
        for unit in [vec![sps(0, 8), pps(0, 0), idr(0, 3000)], vec![aud(), sps(3, 8), pps(9, 3), nal(0x06, 20), idr(9, 300)]] {
            let frame = &frames_of(&mut h264(), std::slice::from_ref(&unit))[0];
            assert!(frame.key);
            assert_eq!(frame.data, annex_b(&unit));
        }
    }

    #[test]
    fn an_idr_picture_whose_parameter_sets_were_never_seen_is_not_a_key_picture() {
        let key = |units: &[Vec<Vec<u8>>]| frames_of(&mut h264(), units).iter().map(|f| f.key).collect::<Vec<_>>();
        assert_eq!(key(&[vec![idr(0, 3000)]]), [false]);
        assert_eq!(key(&[vec![sps(0, 8), idr(0, 3000)]]), [false]);
        assert_eq!(key(&[vec![pps(0, 0), idr(0, 300)]]), [false]);
        assert_eq!(key(&[vec![sps(0, 8), pps(0, 0), nal(0x41, 300)]]), [false]);
        // Sets seen, but not the ones named: PPS 1, then a PPS whose SPS 5 never came.
        assert_eq!(key(&[vec![sps(0, 8), pps(0, 0), idr(0, 300)], vec![idr(1, 300)], vec![pps(2, 5), idr(2, 300)]]), [true, false, false]);
        // A slice header that cannot be read names no set.
        assert_eq!(key(&[vec![sps(0, 8), pps(0, 0), nal(0x65, 300)]]), [false]);
    }

    #[test]
    fn an_idr_picture_whose_parameter_sets_came_before_is_a_key_picture_with_them_put_in_front() {
        let first = vec![sps(0, 8), pps(0, 0), idr(0, 3000)];
        let frames = frames_of(&mut h264(), &[first, vec![nal(0x41, 500)], vec![idr(0, 3000)], vec![aud(), idr(0, 300)]]);
        assert_eq!(frames.iter().map(|f| f.key).collect::<Vec<_>>(), [true, false, true, true]);
        assert_eq!(frames[2].data, annex_b(&[sps(0, 8), pps(0, 0), idr(0, 3000)]));
        // After a leading delimiter, which stays first.
        assert_eq!(frames[3].data, annex_b(&[aud(), sps(0, 8), pps(0, 0), idr(0, 300)]));
    }

    #[test]
    fn when_one_set_comes_from_memory_the_whole_chain_goes_in_front_in_the_order_a_decoder_reads_it() {
        // The access unit brings a new PPS that names an SPS sent before: the SPS must come before
        // the PPS that names it.
        let frames = frames_of(&mut h264(), &[vec![sps(0, 8), pps(0, 0), idr(0, 300)], vec![pps(1, 0), idr(1, 300)]]);
        assert!(frames[1].key);
        assert_eq!(frames[1].data, annex_b(&[sps(0, 8), pps(1, 0), pps(1, 0), idr(1, 300)]));
    }

    #[test]
    fn parameter_sets_are_remembered_across_gaps_and_a_set_sent_again_replaces_the_one_of_its_id() {
        let mut depacketizer = h264();
        frames_of(&mut depacketizer, &[vec![sps(0, 8), pps(0, 0), idr(0, 300)]]);
        depacketizer.gap();
        let frames = frames_of(&mut depacketizer, &[vec![idr(0, 300)], vec![sps(0, 12), pps(0, 0), nal(0x41, 300)], vec![idr(0, 300)]]);
        assert!(frames[0].key && frames[2].key);
        assert_eq!(frames[0].data, annex_b(&[sps(0, 8), pps(0, 0), idr(0, 300)]));
        // The SPS of id 0 that came last, in a picture that was not a key picture.
        assert_eq!(frames[2].data, annex_b(&[sps(0, 12), pps(0, 0), idr(0, 300)]));
    }

    #[test]
    fn a_parameter_set_too_long_to_be_real_is_not_remembered() {
        let frames = frames_of(&mut h264(), &[vec![sps(0, LONGEST_SET), pps(0, 0), idr(0, 300)], vec![idr(0, 300)]]);
        assert_eq!(frames.iter().map(|f| f.key).collect::<Vec<_>>(), [false, false]);
    }

    #[test]
    fn after_a_gap_frames_come_again_from_the_next_start() {
        let frames: Vec<Vec<u8>> = vec![
            annex_b(&[nal(0x67, 12), nal(0x68, 4), nal(0x65, 2500)]),
            annex_b(&[nal(0x41, 2500)]),
            annex_b(&[nal(0x41, 300)]),
            annex_b(&[nal(0x41, 2500)]),
        ];
        let packets = packets_of(&frames, 10);
        let of = |rtp_time: u32| packets.iter().filter(|p| p.1 == rtp_time).cloned().collect::<Vec<_>>();
        // The second frame's first fragment lost: the rest of it is skipped, the third is whole.
        let mut depacketizer = h264();
        let (first, _) = run(&mut depacketizer, &of(0));
        assert_eq!(first.len(), 1);
        depacketizer.gap();
        let (after, errors) = run(&mut depacketizer, &[of(3000)[1..].to_vec(), of(6000)].concat());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(after.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![6000]);
        // A gap in the middle of a frame drops what was built of it.
        let mut depacketizer = h264();
        let fourth = of(9000);
        run(&mut depacketizer, &fourth[..1]);
        depacketizer.gap();
        let (after, errors) = run(&mut depacketizer, &fourth[2..]);
        assert!(after.is_empty() && errors.is_empty(), "{after:?} {errors:?}");
        // A gap exactly between two frames: the next starts an access unit and is taken.
        let mut depacketizer = h264();
        run(&mut depacketizer, &of(0));
        depacketizer.gap();
        let (after, _) = run(&mut depacketizer, &of(6000));
        assert_eq!(after.len(), 1);
        // A stream joined in the middle of a frame starts with the next.
        let (joined, errors) = run(&mut h264(), &[of(3000)[1..].to_vec(), of(6000)].concat());
        assert!(errors.is_empty());
        assert_eq!(joined.iter().map(|f| f.rtp_time).collect::<Vec<_>>(), vec![6000]);
    }

    #[test]
    fn a_slice_that_is_not_its_pictures_first_does_not_begin_an_access_unit() {
        type D = H26xDepacketizer<H264>;
        // first_mb_in_slice 0 (a 1 bit) and 5 (00110).
        assert!(D::begins_access_unit(&[0x41, 0x80, 1]));
        assert!(!D::begins_access_unit(&[0x41, 0x30, 1]));
        assert!(D::begins_access_unit(&[0x67, 0x42]));
        assert!(D::begins_access_unit(&[0x09, 0xf0]));
        // A STAP-A by its first unit, an FU-A by its start fragment only.
        assert!(D::begins_access_unit(&[0x78, 0, 2, 0x67, 0x42]));
        assert!(D::begins_access_unit(&[0x7c, 0x85, 0x80, 1]));
        assert!(!D::begins_access_unit(&[0x7c, 0x85, 0x30, 1]));
        assert!(!D::begins_access_unit(&[0x7c, 0x05, 0x80, 1]));
        assert!(!D::begins_access_unit(&[]));
    }

    #[test]
    fn malformed_packets_give_up_their_frame_and_the_next_frame_is_whole() {
        let good = annex_b(&[nal(0x41, 300)]);
        // Each between two good frames, at timestamp 1500: its packets' markers and payloads.
        type Case = (&'static str, Vec<(bool, Vec<u8>)>);
        let cases: Vec<Case> = vec![
            ("reserved type", vec![(true, vec![0x1e, 1, 2])]),
            ("STAP-B", vec![(true, vec![0x19, 0, 1, 2])]),
            ("FU-B", vec![(true, vec![0x1d, 0x85, 1])]),
            ("unit longer than packet", vec![(true, vec![0x78, 0, 9, 0x41, 0x80])]),
            ("unit length cut short", vec![(true, vec![0x78, 0, 2, 0x41, 0x80, 0])]),
            ("empty unit", vec![(true, vec![0x78, 0, 0])]),
            ("empty STAP-A", vec![(true, vec![0x78])]),
            ("FU-A without header", vec![(true, vec![0x7c])]),
            ("FU-A start and end", vec![(true, vec![0x7c, 0xc5, 1])]),
            ("FU-A without start", vec![(false, vec![0x41, 0x80]), (true, vec![0x7c, 0x45, 1])]),
            ("two starts", vec![(false, vec![0x7c, 0x85, 0x80]), (true, vec![0x7c, 0x85, 1])]),
            ("unit inside fragment", vec![(false, vec![0x7c, 0x85, 0x80]), (true, vec![0x41, 0x80])]),
            ("marker inside fragment", vec![(true, vec![0x7c, 0x85, 0x80])]),
        ];
        for (what, case) in cases {
            let mut packets: Vec<Packet> = packets_of(std::slice::from_ref(&good), 1);
            for (marker, payload) in case {
                packets.push((packets.len() as u64 + 1, 1500, marker, payload));
            }
            let next = packets.len() as u64 + 1;
            packets.extend(packets_of(std::slice::from_ref(&good), next).into_iter().map(|(seq, _, marker, payload)| (seq, 3000, marker, payload)));
            let (frames, errors) = run(&mut h264(), &packets);
            assert!(matches!(errors.as_slice(), [DepacketizeError::Malformed(_)]), "{what}: {errors:?}");
            assert_eq!(frames.iter().map(|f| (f.rtp_time, f.data.clone())).collect::<Vec<_>>(), vec![(0, good.clone()), (3000, good.clone())], "{what}");
        }
        // A frame whose last fragment never came, cut short by the next timestamp: given up with
        // the frame that cut it short, the one after goes on.
        let packets = vec![
            (1, 0, false, vec![0x7c, 0x85, 0x80]),
            (2, 0, false, vec![0x7c, 0x05, 1]),
            (3, 3000, true, vec![0x41, 0x80, 2]),
            (4, 6000, true, vec![0x41, 0x80, 3]),
        ];
        let (frames, errors) = run(&mut h264(), &packets);
        assert!(matches!(errors.as_slice(), [DepacketizeError::Malformed(_)]), "{errors:?}");
        assert_eq!(frames.iter().map(|f| (f.rtp_time, f.data.clone())).collect::<Vec<_>>(), vec![(6000, vec![0, 0, 0, 1, 0x41, 0x80, 3])]);
        // Padding takes a sequence number and nothing else.
        let (frames, errors) = run(&mut h264(), &[(1, 0, false, vec![0x41, 0x80, 7]), (2, 0, false, vec![]), (3, 0, true, vec![0x41, 0x30, 8])]);
        assert!(errors.is_empty());
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].data, vec![0, 0, 0, 1, 0x41, 0x80, 7, 0, 0, 0, 1, 0x41, 0x30, 8]);
        assert_eq!((frames[0].first_seq, frames[0].last_seq), (1, 3));
    }

    #[test]
    fn an_access_unit_that_never_ends_is_given_up_at_a_length_no_picture_has_and_the_next_is_whole() {
        // One timestamp and never the marker: a fragmented unit without its end, and unit after unit
        // of two bytes, whose places take more room than their bytes.
        let fragments = [vec![0x7c, 0x05 | FU_START, 0x88], vec![0x55; 1100]].concat();
        let middle = [vec![0x7c, 0x05], vec![0x55; 1100]].concat();
        let units: Vec<u8> = std::iter::once(0x78).chain([0, 2, 0x41, 0x80].repeat(275)).collect();
        for (what, first, rest) in [("fragments", &fragments, &middle), ("two-byte units", &units, &units)] {
            let mut d = h264();
            let (mut out, mut errors, mut most) = (Vec::new(), Vec::new(), 0);
            let at = Instant::now();
            for seq in 0..60_000u64 {
                let packet = RtpIn { seq, rtp_time: 0, marker: false, payload: if seq == 0 { first } else { rest }, arrival: at };
                errors.extend(d.push(&packet, &mut out).err());
                most = most.max(d.frame.as_ref().map_or(0, |frame| frame.data.len() + std::mem::size_of_val(frame.units.as_slice())));
            }
            assert!(most <= LONGEST_FRAME, "{what}: {most} bytes held, {errors:?}");
            // Given up once; the rest of its timestamp is dropped.
            assert_eq!((out.len(), errors), (0, vec![DepacketizeError::Malformed("an access unit longer than any picture's")]), "{what}");
            assert!(d.frame.is_none(), "{what}");
            let next = [sps(0, 8), pps(0, 0), idr(0, 3000)];
            let packets: Vec<Packet> = packets_of(&[annex_b(&next)], 60_000).into_iter().map(|(seq, _, marker, payload)| (seq, 3000, marker, payload)).collect();
            let (frames, errors) = run(&mut d, &packets);
            assert!(errors.is_empty(), "{what}: {errors:?}");
            assert_eq!(frames.iter().map(|f| (f.rtp_time, f.key, f.data.clone())).collect::<Vec<_>>(), vec![(3000, true, annex_b(&next))], "{what}");
        }
    }
}
