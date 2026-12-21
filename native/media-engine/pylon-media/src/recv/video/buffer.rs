// A video sink's packet buffer: packets handed on in the order of their sequence numbers, each
// number once, a missing one waited for while NACKs may still bring it on the RTX stream, then
// given up. str0m in RTP mode hands packets out as they arrive, reordered or repaired late.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use str0m::rtp::RepairTiming;

/// A sink's packet, as the session's thread hands it to the sink's worker: still encrypted.
pub(crate) struct VideoPacket {
    /// Extended across the 16-bit wrap, as str0m counts it for the stream.
    pub seq: u64,
    pub rtp_time: u32,
    pub marker: bool,
    pub payload: Arc<[u8]>,
    /// When its datagram was read from the socket (a repaired one's, when the repair was).
    pub arrival: Instant,
}

/// What the buffer hands on next.
pub(super) enum Next {
    Packet(VideoPacket),
    /// These many packets before the next one handed on (`next`) never came within their repair
    /// window.
    Gap { lost: u64, next: u64 },
}

/// The most packets held behind a missing one. Past it the missing ones are given up at once:
/// some two seconds of a 20 Mbps stream, far beyond any repair window, so only a stream that
/// jumped ahead or a sender gone wrong reaches it, and the memory it holds stays bounded.
const MAX_HELD: usize = 4096;

/// A missing packet of a video sink is asked for once its gap has stayed open this long, so a
/// packet that is only late by less is never asked for: the measured reordering held packets
/// 15 ms (plus a timer's slop) behind the ones after them.
pub(crate) const REORDER_HOLD: Duration = Duration::from_millis(20);
/// The shortest wait before a packet whose repair did not come is asked for again (str0m waits
/// the round trip and 5 ms, and each retry after the first twice as long as the one before). The
/// node resends a NACK's packets two every 10 ms, so a shorter wait on a fast path would ask for
/// a burst's packets again before the node resent them; with the hold and a 10 ms round trip a
/// packet whose first repair is lost still comes within 50 ms.
pub(crate) const RETRY_FLOOR: Duration = Duration::from_millis(15);

/// How a video sink's stream asks str0m for its missing packets.
pub(crate) fn repair_timing() -> RepairTiming {
    RepairTiming { reorder_hold: REORDER_HOLD, retry_floor: RETRY_FLOOR }
}

/// How long a missing packet is waited for, from when a later one came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RepairWait {
    /// For the first missing packet of an outage.
    pub base: Duration,
    /// More for each missing packet up to it: the node resends an outage's packets at a pace.
    pub per_packet: Duration,
    /// The longest any missing packet is waited for; past it the gap is given up and a key frame
    /// asked for.
    pub longest: Duration,
}

impl RepairWait {
    /// The same wait for every missing packet.
    #[cfg(test)]
    pub fn fixed(window: Duration) -> Self {
        RepairWait { base: window, per_packet: Duration::ZERO, longest: window }
    }

    /// The wait for the missing packet `position` places into its outage (0 for the first).
    fn of(&self, position: u64) -> Duration {
        let paced = self.per_packet.saturating_mul(u32::try_from(position + 1).unwrap_or(u32::MAX));
        self.base.saturating_add(paced).min(self.longest)
    }
}

/// How long a video sink waits for a missing packet at round trip `rtt`: the reorder hold, the
/// first two retry waits, a round trip, and the node's resend pace (two packets every 10 ms, so
/// 5 ms for each missing packet up to this one), and 20 ms of the repair's own jitter; at least
/// 80 ms, at most 400 ms. A 500 ms blackout's 50-odd packets are repaired within it; an outage
/// whose repair would take longer is given up and a key frame asked for.
pub(crate) fn repair_wait(rtt: Option<Duration>) -> RepairWait {
    /// str0m assumes this round trip until it measures one, so its retries keep that pace.
    const UNKNOWN_RTT: Duration = Duration::from_millis(100);
    /// str0m's margin over the round trip before a retry.
    const RETRY_MARGIN: Duration = Duration::from_millis(5);
    /// The node resends two packets every 10 ms.
    const RESEND_PACE: Duration = Duration::from_millis(5);
    /// The repair's own jitter on its way back.
    const SLACK: Duration = Duration::from_millis(20);
    const SHORTEST: Duration = Duration::from_millis(80);
    const LONGEST: Duration = Duration::from_millis(400);
    let rtt = rtt.unwrap_or(UNKNOWN_RTT);
    let first_retry = (rtt + RETRY_MARGIN).max(RETRY_FLOOR);
    // The first retry, and the second at twice its wait.
    let base = REORDER_HOLD + first_retry * 3 + rtt + SLACK;
    RepairWait { base: base.max(SHORTEST - RESEND_PACE), per_packet: RESEND_PACE, longest: LONGEST }
}

pub(super) struct PacketBuffer {
    /// The sequence number handed on next; `None` before the first packet.
    next: Option<u64>,
    /// Packets after a missing one, by sequence number.
    held: BTreeMap<u64, VideoPacket>,
    wait: RepairWait,
    /// The first sequence number of the outage the missing packet at the head belongs to.
    outage_from: Option<u64>,
}

impl PacketBuffer {
    #[cfg(test)]
    pub fn new(window: Duration) -> Self {
        PacketBuffer::with_wait(RepairWait::fixed(window))
    }

    pub fn with_wait(wait: RepairWait) -> Self {
        PacketBuffer { next: None, held: BTreeMap::new(), wait, outage_from: None }
    }

    #[cfg(test)]
    pub fn set_window(&mut self, window: Duration) {
        self.wait = RepairWait::fixed(window);
    }

    pub fn set_wait(&mut self, wait: RepairWait) {
        self.wait = wait;
    }

    /// The longest a missing packet is waited for.
    pub fn window(&self) -> Duration {
        self.wait.longest
    }

    /// Takes a packet. `false` when it is not taken: older than what was handed on (late after
    /// its gap was given up), or one taken already.
    pub fn push(&mut self, packet: VideoPacket) -> bool {
        // The stream begins at its first packet: str0m drops one older than that before it comes
        // here, as behind its own window.
        let next = *self.next.get_or_insert(packet.seq);
        if packet.seq < next || self.held.contains_key(&packet.seq) {
            return false;
        }
        self.held.insert(packet.seq, packet);
        true
    }

    /// The next packet in order, or the gap before it once its window has passed at `now`.
    pub fn pop(&mut self, now: Instant) -> Option<Next> {
        let next = self.next?;
        let (&first, _) = self.held.first_key_value()?;
        if first == next {
            self.next = Some(next + 1);
            let packet = self.held.pop_first().map(|(_, packet)| Next::Packet(packet));
            // The outage is over once nothing after it is missing.
            if self.held.first_key_value().is_none_or(|(&first, _)| first == next + 1) {
                self.outage_from = None;
            }
            return packet;
        }
        self.outage_from.get_or_insert(next);
        if self.held.len() > MAX_HELD || self.deadline().is_some_and(|deadline| now >= deadline) {
            self.next = Some(first);
            self.outage_from = None;
            return Some(Next::Gap { lost: first - next, next: first });
        }
        None
    }

    /// When the missing packet at the head is given up; `None` when nothing is missing.
    pub fn deadline(&self) -> Option<Instant> {
        let next = self.next?;
        if self.held.first_key_value().is_none_or(|(&first, _)| first == next) {
            return None;
        }
        // The first sign it was missing: the earliest arrival of the packets after it. Its place in
        // its outage: the node resends an outage's packets in order, at a pace.
        let position = next.saturating_sub(self.outage_from.unwrap_or(next));
        self.held.values().map(|packet| packet.arrival).min().map(|since| since + self.wait.of(position))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(seq: u64, arrival: Instant) -> VideoPacket {
        VideoPacket { seq, rtp_time: seq as u32 * 10, marker: false, payload: Arc::from(vec![seq as u8]), arrival }
    }

    /// What `pop` hands on at `now`: sequence numbers, and gaps as `-lost`.
    fn drain(buffer: &mut PacketBuffer, now: Instant) -> Vec<i64> {
        let mut out = Vec::new();
        while let Some(next) = buffer.pop(now) {
            out.push(match next {
                Next::Packet(packet) => packet.seq as i64,
                Next::Gap { lost, .. } => -(lost as i64),
            });
        }
        out
    }

    const WINDOW: Duration = Duration::from_millis(100);

    #[test]
    fn packets_go_on_in_order_each_once() {
        let t = Instant::now();
        let mut buffer = PacketBuffer::new(WINDOW);
        for seq in [10, 12, 11, 11, 14, 13, 12] {
            buffer.push(packet(seq, t));
        }
        assert_eq!(drain(&mut buffer, t), vec![10, 11, 12, 13, 14]);
        // Older than what went on: not taken.
        assert!(!buffer.push(packet(12, t)));
        assert!(buffer.push(packet(15, t)));
        assert!(!buffer.push(packet(15, t)));
        assert_eq!(drain(&mut buffer, t), vec![15]);
        assert_eq!(buffer.deadline(), None);
    }

    #[test]
    fn a_missing_packet_is_waited_for_from_the_arrival_of_the_next_then_given_up() {
        let t = Instant::now();
        let ms = |n: u64| t + Duration::from_millis(n);
        let mut buffer = PacketBuffer::new(WINDOW);
        buffer.push(packet(1, ms(0)));
        buffer.push(packet(3, ms(10)));
        buffer.push(packet(4, ms(20)));
        assert_eq!(drain(&mut buffer, ms(20)), vec![1]);
        assert_eq!(buffer.deadline(), Some(ms(110)));
        assert_eq!(drain(&mut buffer, ms(109)), Vec::<i64>::new());
        // Repaired in time.
        buffer.push(packet(2, ms(60)));
        assert_eq!(drain(&mut buffer, ms(60)), vec![2, 3, 4]);
        // Two missing, then one more further on: the first gap from 6's arrival, the second's
        // from 9's, which came before the first gap was given up.
        buffer.push(packet(7, ms(200)));
        buffer.push(packet(9, ms(250)));
        assert_eq!(buffer.deadline(), Some(ms(300)));
        assert_eq!(drain(&mut buffer, ms(300)), vec![-2, 7]);
        assert_eq!(buffer.deadline(), Some(ms(350)));
        assert_eq!(drain(&mut buffer, ms(349)), Vec::<i64>::new());
        assert_eq!(drain(&mut buffer, ms(350)), vec![-1, 9]);
        // Late, after its gap was given up.
        assert!(!buffer.push(packet(8, ms(400))));
        // A shorter window takes effect for the gap under way.
        buffer.push(packet(11, ms(400)));
        buffer.set_window(Duration::from_millis(10));
        assert_eq!(drain(&mut buffer, ms(410)), vec![-1, 11]);
    }

    #[test]
    fn a_stream_that_jumps_far_ahead_is_given_up_to_at_once() {
        let t = Instant::now();
        let mut buffer = PacketBuffer::new(WINDOW);
        buffer.push(packet(1, t));
        assert_eq!(drain(&mut buffer, t), vec![1]);
        for seq in 0..=MAX_HELD as u64 {
            buffer.push(packet(100 + seq, t));
        }
        let out = drain(&mut buffer, t);
        assert_eq!(out[..2], [-98, 100]);
        assert_eq!(out.len(), MAX_HELD + 2);
    }

    #[test]
    fn a_long_gap_is_waited_for_while_the_node_resends_it_at_its_pace_on_a_short_round_trip() {
        // A share's 500 ms blackout on a 1 ms round trip: 50 packets missing, asked for 20 ms after
        // the first packet behind them came, and resent by the node two at a time every 10 ms.
        let t = Instant::now();
        let at = |ms: f64| t + Duration::from_micros((ms * 1000.0) as u64);
        let wait = repair_wait(Some(Duration::from_millis(1)));
        let mut buffer = PacketBuffer::with_wait(wait);
        buffer.push(packet(1, at(0.0)));
        let mut out = drain(&mut buffer, at(0.0));
        for seq in 52..=60u64 {
            buffer.push(packet(seq, at(500.0 + (seq - 52) as f64)));
        }
        let mut last = 0.0;
        for k in 0..50u64 {
            last = 521.0 + 5.0 * (k / 2 * 2) as f64;
            out.extend(drain(&mut buffer, at(last)));
            buffer.push(packet(2 + k, at(last)));
            out.extend(drain(&mut buffer, at(last)));
        }
        let gaps: Vec<i64> = out.iter().copied().filter(|n| *n < 0).collect();
        println!("wait {wait:?}; the last resend came {:.0} ms after the first packet behind the gap; gaps given up: {gaps:?}", last - 500.0);
        assert_eq!(out, (1..=60).collect::<Vec<i64>>());
    }

    #[test]
    fn an_outage_whose_repair_would_take_longer_than_400_ms_is_given_up_at_400_ms() {
        // 120 packets missing on a 1 ms round trip, resent by the node two every 10 ms from 21 ms
        // after the first packet behind them came: those resent by 400 ms are taken, the rest
        // given up together 400 ms after that packet came.
        let t = Instant::now();
        let at = |ms: f64| t + Duration::from_micros((ms * 1000.0) as u64);
        let mut buffer = PacketBuffer::with_wait(repair_wait(Some(Duration::from_millis(1))));
        buffer.push(packet(1, at(0.0)));
        let mut out = drain(&mut buffer, at(0.0));
        buffer.push(packet(122, at(500.0)));
        let mut deadline_before_the_gap = None;
        for k in 0..120u64 {
            let resent = 521.0 + 10.0 * (k / 2) as f64;
            if !out.iter().any(|n| *n < 0) {
                deadline_before_the_gap = buffer.deadline();
            }
            out.extend(drain(&mut buffer, at(resent)));
            buffer.push(packet(2 + k, at(resent)));
            out.extend(drain(&mut buffer, at(resent)));
        }
        let taken = out.iter().filter(|n| **n > 1 && **n < 122).count();
        let gaps: Vec<i64> = out.iter().copied().filter(|n| *n < 0).collect();
        println!("taken {taken} of the 120; given up: {gaps:?}");
        assert_eq!(gaps, vec![-44]);
        assert_eq!(taken, 76);
        // Given up 400 ms after the packet behind the outage came, before the resends of 901 ms.
        assert_eq!(deadline_before_the_gap, Some(at(900.0)));
        let gap_at = out.iter().position(|n| *n < 0).unwrap();
        assert_eq!(out[gap_at - 1], 77);
    }

    #[test]
    fn the_wait_follows_the_round_trip_and_the_place_in_the_outage_within_80_and_400_ms() {
        let ms = Duration::from_millis;
        let lan = repair_wait(Some(ms(1)));
        assert_eq!((lan.base, lan.per_packet, lan.longest), (ms(86), ms(5), ms(400)));
        assert_eq!((lan.of(0), lan.of(49), lan.of(100)), (ms(91), ms(336), ms(400)));
        // A 10 ms round trip: hold 20, retry waits 15 and 30, the round trip, 20 of jitter.
        assert_eq!(repair_wait(Some(ms(10))).of(0), ms(100));
        assert!(repair_wait(Some(Duration::ZERO)).of(0) >= ms(80));
        // Unknown: str0m's 100 ms, past the ceiling.
        assert_eq!(repair_wait(None).of(0), ms(400));
    }
}
