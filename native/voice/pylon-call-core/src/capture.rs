// Diagnostics (`--capture-video`): a watched video sink's packets as its receiving session's tap
// hands them over, written to a file of their own on a thread of their own. The payloads are as
// on the wire, still encrypted: no key and nothing decrypted is ever written.
//
// The format, little-endian. A header:
//   magic       8 bytes "PYLNRTP\0"
//   version     u16, 1
//   codec       u8 length, then the name as the protocol says it ("VP9", "H264", ...)
//   payload     u8, the sink's payload type
//   clock_rate  u32
//   ssrc        u32
//   rtx_ssrc    u32
//   scalability u8 length, then the consumer's scalabilityMode (length 0 without one)
// then one record per tapped packet until the end of the file:
//   stage       u8: 0 arrived (in arrival order, retransmissions and duplicates included), 1 ordered
//               (in sequence order, each number once: what a depacketizer is given), 2 a gap the
//               packet buffer gave up
//   marker      u8, 0 or 1
//   seq         u64, unwrapped; for a gap, its first missing number
//   rtp_time    u32; 0 for a gap
//   arrival_us  u64, microseconds since the first record's arrival
//   lost        u32: for a gap, the packets missing; 0 otherwise
//   length      u32, then the payload's bytes (none for a gap)

use std::{
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread::JoinHandle,
    time::Instant,
};

use pylon_media::{TapStage, TappedPacket};
use serde_json::Value;

pub const MAGIC: &[u8; 8] = b"PYLNRTP\0";
pub const VERSION: u16 = 1;

/// Copies a tap holds before it drops: a few seconds of a share's packets.
const TAP_QUEUE: usize = 16_384;

/// What a reader needs of the sink without the file's description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub codec: String,
    pub payload_type: u8,
    pub clock_rate: u32,
    pub ssrc: u32,
    pub rtx_ssrc: u32,
    pub scalability_mode: Option<String>,
}

impl Header {
    /// From the consumer's RTP parameters, as the node sent them, and the codec's name.
    pub fn of(codec: &str, rtp_parameters: &Value) -> Header {
        let first = &rtp_parameters["codecs"][0];
        let encoding = &rtp_parameters["encodings"][0];
        let number = |value: &Value| value.as_u64().unwrap_or(0);
        Header {
            codec: codec.to_string(),
            payload_type: number(&first["payloadType"]) as u8,
            clock_rate: number(&first["clockRate"]) as u32,
            ssrc: number(&encoding["ssrc"]) as u32,
            rtx_ssrc: number(&encoding["rtx"]["ssrc"]) as u32,
            scalability_mode: encoding["scalabilityMode"].as_str().map(str::to_string),
        }
    }

    fn write(&self, out: &mut impl Write) -> std::io::Result<()> {
        out.write_all(MAGIC)?;
        out.write_all(&VERSION.to_le_bytes())?;
        write_text(out, &self.codec)?;
        out.write_all(&[self.payload_type])?;
        out.write_all(&self.clock_rate.to_le_bytes())?;
        out.write_all(&self.ssrc.to_le_bytes())?;
        out.write_all(&self.rtx_ssrc.to_le_bytes())?;
        write_text(out, self.scalability_mode.as_deref().unwrap_or_default())
    }
}

fn write_text(out: &mut impl Write, text: &str) -> std::io::Result<()> {
    let bytes = &text.as_bytes()[..text.len().min(255)];
    out.write_all(&[bytes.len() as u8])?;
    out.write_all(bytes)
}

/// One record, `since` the first record's arrival.
fn write_record(
    out: &mut impl Write,
    packet: &TappedPacket,
    since: Instant,
) -> std::io::Result<()> {
    let (stage, lost) = match packet.stage {
        TapStage::Arrived => (0u8, 0u32),
        TapStage::Ordered => (1, 0),
        TapStage::Gap { lost } => (2, lost.min(u64::from(u32::MAX)) as u32),
    };
    let arrival = packet.arrival.saturating_duration_since(since).as_micros() as u64;
    out.write_all(&[stage, u8::from(packet.marker)])?;
    out.write_all(&packet.seq.to_le_bytes())?;
    out.write_all(&packet.rtp_time.to_le_bytes())?;
    out.write_all(&arrival.to_le_bytes())?;
    out.write_all(&lost.to_le_bytes())?;
    out.write_all(&(packet.payload.len() as u32).to_le_bytes())?;
    out.write_all(&packet.payload)
}

/// A tap for the receiving session, and its other end for `start`.
pub fn tap() -> (SyncSender<TappedPacket>, Receiver<TappedPacket>) {
    sync_channel(TAP_QUEUE)
}

/// Writes what the tap hands over into `path` until the sink ends (its tap's sender dropped), on
/// a thread that ends with it.
pub fn start(
    path: &Path,
    header: Header,
    copies: Receiver<TappedPacket>,
) -> Result<JoinHandle<()>, String> {
    let file = File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let shown = path.display().to_string();
    let writer = std::thread::Builder::new()
        .name("capture video".into())
        .spawn(move || {
            if let Err(error) = write_all(BufWriter::new(file), &header, copies) {
                tracing::warn!(path = shown, "the video capture stopped: {error}");
            }
        })
        .map_err(|error| format!("capture thread: {error}"))?;
    Ok(writer)
}

fn write_all(
    mut out: BufWriter<File>,
    header: &Header,
    copies: Receiver<TappedPacket>,
) -> std::io::Result<()> {
    header.write(&mut out)?;
    let mut since = None;
    for packet in copies {
        if since.is_none() {
            // The wall clock of the records' time 0, to set them beside the stdout lines.
            let ms_ago = packet.arrival.elapsed().as_secs_f64() * 1000.0;
            tracing::info!(sink = packet.sink.0, ms_ago, "first packet captured");
        }
        let first = *since.get_or_insert(packet.arrival);
        write_record(&mut out, &packet, first)?;
    }
    out.flush()
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use pylon_media::SinkId;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_header_and_its_records_are_written_as_the_format_says() {
        let rtp = json!({
            "codecs": [{ "mimeType": "video/VP9", "payloadType": 103, "clockRate": 90000 }],
            "encodings": [{ "ssrc": 214573429, "rtx": { "ssrc": 214573430 }, "scalabilityMode": "L3T3_KEY" }],
        });
        let header = Header::of("VP9", &rtp);
        let mut out = Vec::new();
        header.write(&mut out).unwrap();
        let mut expected = b"PYLNRTP\0\x01\x00\x03VP9\x67".to_vec();
        expected.extend(90_000u32.to_le_bytes());
        expected.extend(214_573_429u32.to_le_bytes());
        expected.extend(214_573_430u32.to_le_bytes());
        expected.extend(b"\x08L3T3_KEY");
        assert_eq!(out, expected);

        let t = Instant::now();
        let packet = |stage, seq, payload: &[u8], after: u64| TappedPacket {
            sink: SinkId(1),
            stage,
            seq,
            rtp_time: 9,
            marker: true,
            arrival: t + Duration::from_micros(after),
            payload: Arc::from(payload),
        };
        let mut out = Vec::new();
        write_record(
            &mut out,
            &packet(TapStage::Ordered, 70_000, &[1, 2, 3], 1500),
            t,
        )
        .unwrap();
        write_record(
            &mut out,
            &packet(TapStage::Gap { lost: 2 }, 70_001, &[], 1600),
            t,
        )
        .unwrap();
        let mut expected = vec![1, 1];
        expected.extend(70_000u64.to_le_bytes());
        expected.extend(9u32.to_le_bytes());
        expected.extend(1500u64.to_le_bytes());
        expected.extend(0u32.to_le_bytes());
        expected.extend(3u32.to_le_bytes());
        expected.extend([1, 2, 3]);
        expected.extend([2, 1]);
        expected.extend(70_001u64.to_le_bytes());
        expected.extend(9u32.to_le_bytes());
        expected.extend(1600u64.to_le_bytes());
        expected.extend(2u32.to_le_bytes());
        expected.extend(0u32.to_le_bytes());
        assert_eq!(out, expected);
    }
}
