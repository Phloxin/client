// The packets of one stream waiting to be played, in fixed slots by sequence number: inserting
// and taking never allocate. A slot remembers the last packet it held and whether it was played
// or passed over, so a packet that comes again is told apart from one that came too late.

/// Slots per stream: 5.1 s of 20 ms packets, 640 ms of the shortest (2.5 ms) ones, both beyond
/// the longest delay a stream keeps.
pub(crate) const SLOTS: usize = 256;
/// The largest payload kept. An RTP packet in a 1500 byte datagram never carries more.
pub(crate) const MAX_PAYLOAD: usize = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SlotState {
    Empty,
    Buffered,
    Played,
    /// Its play time passed without it (lost or late).
    Skipped,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Slot {
    pub seq: u64,
    /// The RTP timestamp, unwrapped.
    pub ts: i64,
    /// Samples per channel at 48 kHz.
    pub samples: u32,
    pub len: u16,
    pub state: SlotState,
}

const EMPTY: Slot = Slot {
    seq: 0,
    ts: 0,
    samples: 0,
    len: 0,
    state: SlotState::Empty,
};

/// Why a packet was not stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The same sequence number is buffered or was played.
    Duplicate,
    /// Its slot still holds a packet a whole ring ahead or behind.
    Occupied,
}

pub(crate) struct PacketBuffer {
    slots: Box<[Slot]>,
    data: Box<[u8]>,
    buffered: usize,
    /// The highest sequence number buffered since the last clear, an upper bound for searches.
    highest: Option<u64>,
}

impl PacketBuffer {
    pub(crate) fn new() -> Self {
        PacketBuffer {
            slots: vec![EMPTY; SLOTS].into_boxed_slice(),
            data: vec![0; SLOTS * MAX_PAYLOAD].into_boxed_slice(),
            buffered: 0,
            highest: None,
        }
    }

    fn index(seq: u64) -> usize {
        (seq % SLOTS as u64) as usize
    }

    pub(crate) fn store(
        &mut self,
        seq: u64,
        ts: i64,
        samples: u32,
        payload: &[u8],
    ) -> Result<(), Refused> {
        debug_assert!(payload.len() <= MAX_PAYLOAD);
        let index = Self::index(seq);
        let slot = &mut self.slots[index];
        match slot.state {
            SlotState::Buffered | SlotState::Played if slot.seq == seq => {
                return Err(Refused::Duplicate);
            }
            SlotState::Buffered => return Err(Refused::Occupied),
            _ => {}
        }
        *slot = Slot {
            seq,
            ts,
            samples,
            len: payload.len() as u16,
            state: SlotState::Buffered,
        };
        let start = index * MAX_PAYLOAD;
        self.data[start..start + payload.len()].copy_from_slice(payload);
        self.buffered += 1;
        self.highest = Some(self.highest.map_or(seq, |highest| highest.max(seq)));
        Ok(())
    }

    /// The buffered packet with this sequence number.
    pub(crate) fn get(&self, seq: u64) -> Option<Slot> {
        let slot = self.slots[Self::index(seq)];
        (slot.state == SlotState::Buffered && slot.seq == seq).then_some(slot)
    }

    /// What became of a sequence number already passed: `Played`, or anything else.
    pub(crate) fn passed_state(&self, seq: u64) -> SlotState {
        let slot = self.slots[Self::index(seq)];
        if slot.seq == seq {
            slot.state
        } else {
            SlotState::Empty
        }
    }

    pub(crate) fn payload(&self, seq: u64) -> &[u8] {
        let index = Self::index(seq);
        let slot = self.slots[index];
        debug_assert_eq!(slot.seq, seq);
        let start = index * MAX_PAYLOAD;
        &self.data[start..start + slot.len as usize]
    }

    /// Marks a sequence number as played or passed over. A buffered packet leaves the buffer.
    pub(crate) fn finish(&mut self, seq: u64, state: SlotState) {
        let slot = &mut self.slots[Self::index(seq)];
        if slot.seq == seq {
            if slot.state == SlotState::Buffered {
                self.buffered -= 1;
            }
            slot.state = state;
        } else if slot.state != SlotState::Buffered {
            // Remember the passing so a late arrival reads as late, not as new.
            *slot = Slot {
                seq,
                state,
                ..EMPTY
            };
        }
    }

    /// The buffered packet with the lowest sequence number from `from` on.
    pub(crate) fn first_from(&self, from: u64) -> Option<Slot> {
        if self.buffered == 0 {
            return None;
        }
        let highest = self.highest?;
        let last = highest.min(from + SLOTS as u64 - 1);
        (from..=last).find_map(|seq| self.get(seq))
    }

    pub(crate) fn clear(&mut self) {
        self.slots.fill(EMPTY);
        self.buffered = 0;
        self.highest = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_stored_twice_is_refused_while_buffered_and_after_it_played() {
        let mut buffer = PacketBuffer::new();
        buffer.store(7, 0, 960, &[1, 2, 3]).unwrap();
        assert_eq!(buffer.store(7, 0, 960, &[1, 2, 3]), Err(Refused::Duplicate));
        buffer.finish(7, SlotState::Played);
        assert_eq!(buffer.store(7, 0, 960, &[1, 2, 3]), Err(Refused::Duplicate));
        assert_eq!(buffer.buffered, 0);
    }

    #[test]
    fn a_packet_a_whole_ring_ahead_does_not_overwrite_one_still_waiting() {
        let mut buffer = PacketBuffer::new();
        buffer.store(3, 0, 960, &[1]).unwrap();
        assert_eq!(
            buffer.store(3 + SLOTS as u64, 0, 960, &[2]),
            Err(Refused::Occupied)
        );
        assert_eq!(buffer.payload(3), &[1]);
    }

    #[test]
    fn the_search_finds_the_lowest_buffered_packet_from_a_sequence_number() {
        let mut buffer = PacketBuffer::new();
        for seq in [12, 10, 15] {
            buffer.store(seq, 0, 960, &[seq as u8]).unwrap();
        }
        assert_eq!(buffer.first_from(9).unwrap().seq, 10);
        assert_eq!(buffer.first_from(11).unwrap().seq, 12);
        assert!(buffer.first_from(16).is_none());
    }

    #[test]
    fn a_passed_over_sequence_number_reads_as_skipped_not_played() {
        let mut buffer = PacketBuffer::new();
        buffer.finish(20, SlotState::Skipped);
        assert_eq!(buffer.passed_state(20), SlotState::Skipped);
        assert_eq!(buffer.passed_state(21), SlotState::Empty);
    }
}
