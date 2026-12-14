// The receive probe: does `pylon_media::RecvSession` take what the node's consumers send?
//
// The engine sends a share's Opus (numbered made-up packets, so every one is told apart) into a
// real mediasoup router set up as the node's, on a send transport. A consumer of it on a receive
// transport, made paused and resumed as the node and the client do, goes to a `RecvSession` on
// that transport, which knows only what a client would get over the wire. Once with E2EE (a key
// change halfway, the old epoch's key kept for a while and then removed) and once in the clear.
//
// Checks, for each:
//   1. ICE and DTLS complete on the receive transport, on both sides.
//   2. The packets handed out are the engine's, opened, in order, one timeline: from the first
//      that came, each sequence number one on and each timestamp 960 on for every packet the
//      engine sent in between; the engine's first packet marked.
//   3. The session's statistics count every packet that came, none dropped by decryption.
//   4. The node's consumer has the session's receiver reports: a round trip time and a score.
//
// The consumer is made with the router's capabilities as the client's, as probe 1 does: its Opus
// takes NACKs and transport-cc. The router's capabilities and the consumer's RTP parameters are
// printed as the node would send them.

use std::time::{Duration, Instant};

use mediasoup::consumer::ConsumerRtpStreamStat;
use mediasoup::prelude::*;
use mediasoup::types::data_structures::{DtlsState, IceState};
use mediasoup::types::rtp_parameters::RtpCapabilities;
use pylon_media::{
    AudioParams, AudioSinkParams, E2eeParams, Engine, KEY_LEN, OpenParams, PushError, ReceivedAudio, RecvEvent, RecvParams, RecvSession,
    SinkE2ee, SourceBinding, VideoCodec, VideoParams,
    audio::{AudioControl, AudioFrameSink, AudioSource, EncodedAudioFrame},
};

use crate::node;

const STREAM_KEY: &str = "probe:1:stream";
/// The sharer's client id, whose keys open its frames.
const SENDER: u64 = 4_242;
/// Packets the source makes: 10 s of 20 ms, more than the run takes.
const PACKETS: u32 = 500;
/// How long media flows: past the first receiver report with media in it (str0m sends one for
/// audio every 5 s).
const RUN: Duration = Duration::from_secs(7);

/// Made-up packets that say which they are, 20 ms apart on their capture times.
struct Numbered;

/// Packet `n`: an Opus TOC byte (CELT fullband 20 ms, stereo), then `n`.
fn packet(n: u32) -> Vec<u8> {
    let mut data = vec![0xfc];
    data.extend_from_slice(&n.to_be_bytes());
    data.extend_from_slice(&[0x5a; 40]);
    data
}

fn number_of(data: &[u8]) -> Option<u32> {
    let n = u32::from_be_bytes(data.get(1..5)?.try_into().ok()?);
    (data == packet(n)).then_some(n)
}

impl AudioSource for Numbered {
    fn run(&mut self, mut sink: AudioFrameSink, control: &AudioControl) {
        let start = Instant::now();
        for n in 0..PACKETS {
            let at = start + Duration::from_millis(20) * n;
            while Instant::now() < at {
                if control.stopped() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let frame = EncodedAudioFrame { data: packet(n), capture_time: at, samples: 960, silence: false, discontinuity: false, audio_level: None };
            if control.stopped() || sink.push(frame) == Err(PushError::Closed) {
                return;
            }
        }
    }
}

fn check(results: &mut Vec<bool>, name: &str, pass: bool, detail: String) {
    println!("{} {name}: {detail}", if pass { "PASS" } else { "FAIL" });
    results.push(pass);
}

pub async fn run() -> i32 {
    let node = node::Node::start_with_opus().await;
    let capabilities = node.capabilities();
    println!("router capabilities: {capabilities}");
    let mut results = Vec::new();
    for encrypted in [true, false] {
        println!("\n── {} ──", if encrypted { "with E2EE" } else { "in the clear" });
        if let Err(error) = run_one(&node, &capabilities, encrypted, &mut results).await {
            println!("FAIL {error}");
            results.push(false);
        }
    }
    let passed = results.iter().filter(|pass| **pass).count();
    println!("\n{passed} of {} checks passed", results.len());
    if passed == results.len() { 0 } else { 1 }
}

async fn run_one(node: &node::Node, capabilities: &serde_json::Value, encrypted: bool, results: &mut Vec<bool>) -> Result<(), String> {
    let key = |byte: u8| [byte; KEY_LEN];
    let e2ee = encrypted.then(|| E2eeParams { format: 1, epoch: 1, key: key(7), kid: 3, counter: 1000, source: SourceBinding { tag: 3, stream_key: Some(STREAM_KEY.into()) } });

    // The sharer: the engine on a send transport, its audio produced.
    let send_transport = node.send_transport().await;
    let (mut engine, opened, _engine_events) = Engine::open(OpenParams {
        router_rtp_capabilities: capabilities.clone(),
        transport: node::transport_parameters(&send_transport),
        e2ee,
        video: VideoParams { start_bitrate: 1_000_000, max_bitrate: 2_000_000, codec: VideoCodec::H264 },
        audio: Some(AudioParams::default()),
    })
    .map_err(|e| format!("engine open: {e}"))?;
    let audio_rtp = opened.audio_rtp_parameters.clone().ok_or_else(|| format!("no audio: {:?}", opened.audio_error))?;
    send_transport
        .connect(WebRtcTransportRemoteParameters { dtls_parameters: serde_json::from_value(opened.dtls_parameters.clone()).unwrap() })
        .await
        .map_err(|e| format!("connect send transport: {e}"))?;
    let producer = node::produce_audio(&send_transport, audio_rtp).await;

    // The listener: a receive transport and the session on it.
    let recv_transport = node.recv_transport().await;
    let (mut session, recv_opened, events, packets) = RecvSession::open(RecvParams {
        router_rtp_capabilities: capabilities.clone(),
        transport: node::transport_parameters(&recv_transport),
        e2ee: encrypted,
    })
    .map_err(|e| format!("receive session open: {e}"))?;
    recv_transport
        .connect(WebRtcTransportRemoteParameters { dtls_parameters: serde_json::from_value(recv_opened.dtls_parameters.clone()).unwrap() })
        .await
        .map_err(|e| format!("connect receive transport: {e}"))?;

    // `CreateSink`: paused, as the node makes every sink.
    let caps: RtpCapabilities = serde_json::from_value(capabilities.clone()).unwrap();
    let mut options = ConsumerOptions::new(producer.id(), caps);
    options.paused = true;
    let consumer = recv_transport.consume(options).await.map_err(|e| format!("consume: {e}"))?;
    let consumer_rtp = serde_json::to_value(consumer.rtp_parameters()).unwrap();
    println!("consumer rtp parameters: {consumer_rtp}");
    let sink = session
        .add_audio_sink(AudioSinkParams {
            rtp_parameters: consumer_rtp,
            e2ee: encrypted.then(|| SinkE2ee { sender: SENDER, source: SourceBinding { tag: 4, stream_key: Some(STREAM_KEY.into()) } }),
        })
        .map_err(|e| format!("add sink: {e}"))?;
    if encrypted {
        session.set_key(SENDER, 1, 1, key(7)).map_err(|e| e.to_string())?;
    }
    // `ConfigureSink` with `paused: false`.
    consumer.resume().await.map_err(|e| format!("resume: {e}"))?;
    engine.start_audio(Box::new(Numbered)).map_err(|e| e.to_string())?;

    let began = Instant::now();
    let mut received: Vec<ReceivedAudio> = Vec::new();
    let mut session_events = Vec::new();
    let mut rotated = false;
    let mut retired = false;
    while began.elapsed() < RUN {
        tokio::time::sleep(Duration::from_millis(20)).await;
        received.extend(packets.try_iter());
        session_events.extend(events.try_iter());
        // A key change: the listener has the new epoch first, the sharer sends under it after, and
        // the old epoch's key goes a second later.
        if encrypted && !rotated && began.elapsed() >= RUN / 3 {
            session.set_key(SENDER, 1, 2, key(8)).map_err(|e| e.to_string())?;
            engine.set_key(1, 2, key(8)).map_err(|e| e.to_string())?;
            rotated = true;
            println!("key change at {} packets", received.len());
        }
        if encrypted && rotated && !retired && began.elapsed() >= RUN * 2 / 3 {
            session.remove_key(SENDER, 1).map_err(|e| e.to_string())?;
            retired = true;
            println!("old key removed at {} packets", received.len());
        }
    }
    // The sharer stops, and the statistics come a second after the last packet counted.
    engine.close();
    tokio::time::sleep(Duration::from_millis(1300)).await;
    received.extend(packets.try_iter());
    session_events.extend(events.try_iter());
    let consumer_stat = consumer.get_stats().await.ok().and_then(|stats| {
        stats.into_iter().find_map(|stat| match stat {
            ConsumerRtpStreamStat::Outbound(stat) => Some(stat),
            ConsumerRtpStreamStat::Inbound(_) => None,
        })
    });

    // 1.
    let connected = session_events.iter().any(|e| *e == RecvEvent::Connected);
    check(
        results,
        "1 receive transport connects",
        connected && recv_transport.dtls_state() == DtlsState::Connected && matches!(recv_transport.ice_state(), IceState::Connected | IceState::Completed),
        format!("session connected {connected}, node ice {:?} dtls {:?}", recv_transport.ice_state(), recv_transport.dtls_state()),
    );

    // 2.
    let numbers: Vec<Option<u32>> = received.iter().map(|p| number_of(&p.data)).collect();
    let timeline = one_timeline(&received, &numbers);
    check(
        results,
        "2 the engine's packets, opened, in order, one timeline",
        received.len() >= 150 && received.iter().all(|p| p.sink == sink) && timeline.is_ok(),
        format!(
            "{} packets, numbers {:?} to {:?}, {}",
            received.len(),
            numbers.first().copied().flatten(),
            numbers.last().copied().flatten(),
            match &timeline {
                Ok(missing) => format!("{missing} missing between the first and the last"),
                Err(why) => why.clone(),
            }
        ),
    );

    // 3.
    let stats = session_events.iter().rev().find_map(|e| match e {
        RecvEvent::Stats(stats) => Some(stats.clone()),
        _ => None,
    });
    let sink_stats = stats.as_ref().and_then(|s| s.sinks.iter().find(|s| s.sink == sink).cloned());
    check(
        results,
        "3 the session counts every packet, none dropped",
        sink_stats.as_ref().is_some_and(|s| s.packets == received.len() as u64 && s.decrypt_drops.total() == 0 && s.bytes > 0),
        format!("{sink_stats:?}"),
    );

    // 4.
    check(
        results,
        "4 the node's consumer has the session's receiver reports",
        consumer_stat.as_ref().is_some_and(|s| s.round_trip_time.is_some() && s.score > 0),
        format!(
            "consumer rtt {:?} ms, score {:?}, fraction lost {:?}, packets lost {:?}, nacks {:?}, sent {:?}",
            consumer_stat.as_ref().and_then(|s| s.round_trip_time),
            consumer_stat.as_ref().map(|s| s.score),
            consumer_stat.as_ref().map(|s| s.fraction_lost),
            consumer_stat.as_ref().map(|s| s.packets_lost),
            consumer_stat.as_ref().map(|s| s.nack_count),
            consumer_stat.as_ref().map(|s| s.packet_count),
        ),
    );

    session.close();
    let closed = events.try_iter().last();
    println!("session closed: {closed:?}");
    Ok(())
}

/// Whether the packets are one timeline of the engine's: each opened to a packet the source made,
/// in order, and against the first that came the sequence number and timestamp moved by as many
/// packets as the source made in between. The number missing between the first and the last.
fn one_timeline(received: &[ReceivedAudio], numbers: &[Option<u32>]) -> Result<u32, String> {
    let (Some(first), Some(Some(n0))) = (received.first(), numbers.first()) else {
        return Err("nothing came".into());
    };
    let mut last = None;
    for (packet, number) in received.iter().zip(numbers) {
        let Some(n) = *number else {
            return Err(format!("seq {} is not a packet the source made", packet.seq));
        };
        if last.is_some_and(|last| n <= last) {
            return Err(format!("packet {n} after {last:?}"));
        }
        last = Some(n);
        let k = n - n0;
        let expected = (first.seq.wrapping_add(k as u16), first.timestamp.wrapping_add(960 * k), n == 0);
        if (packet.seq, packet.timestamp, packet.marker) != expected {
            return Err(format!("packet {n}: (seq, timestamp, marker) {:?}, expected {expected:?}", (packet.seq, packet.timestamp, packet.marker)));
        }
    }
    Ok(last.unwrap_or(*n0) - n0 + 1 - received.len() as u32)
}
