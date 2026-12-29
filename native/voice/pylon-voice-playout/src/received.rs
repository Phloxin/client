// The receiving session's packets, as plain fields: pylon-media's `ReceivedAudio` maps onto
// `Received` field for field, so the playout needs nothing of pylon-media.

use std::time::Instant;

use crate::{
    mixer::Mixer,
    stream::{Insert, Packet, PlayoutStream},
};

/// The sender's RFC 6464 audio level, as the packet carried it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioLevel {
    /// From 0 (the loudest) down to -127.
    pub dbov: i8,
    pub voice: bool,
}

/// One decrypted Opus packet of a sink, borrowed from what the receiving session handed out.
#[derive(Clone, Copy, Debug)]
pub struct Received<'a> {
    /// The receiving session's sink id: the mixer's stream id.
    pub sink: u64,
    pub seq: u16,
    /// `seq` unwrapped across its wraps, when the session counts it. Without it the stream
    /// unwraps `seq` itself.
    pub extended_seq: Option<u64>,
    pub timestamp: u32,
    pub marker: bool,
    /// Not used by the playout, which measures the decoded audio itself.
    pub audio_level: Option<AudioLevel>,
    /// When its datagram was read from the socket.
    pub arrival: Instant,
    pub data: &'a [u8],
}

impl Received<'_> {
    fn packet(&self, stream: &PlayoutStream) -> Packet<'_> {
        Packet {
            seq: self
                .extended_seq
                .unwrap_or_else(|| stream.unwrap_seq(self.seq)),
            timestamp: self.timestamp,
            marker: self.marker,
            payload: self.data,
        }
    }
}

impl PlayoutStream {
    pub fn insert_received(&mut self, received: &Received<'_>) -> Insert {
        let packet = received.packet(self);
        self.insert(packet, received.arrival)
    }
}

impl Mixer {
    /// Inserts into the stream added under the packet's sink id. `None` without one.
    pub fn insert_received(&mut self, received: &Received<'_>) -> Option<Insert> {
        self.stream_mut(received.sink)
            .map(|stream| stream.insert_received(received))
    }
}
