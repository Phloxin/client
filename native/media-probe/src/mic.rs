// The microphone probe: does a real mediasoup router, set up as the node's, take
// `pylon_media::MicSession`'s microphone as it takes the Electron client's?
//
// The session sends a beeping test tone (440 Hz, 300 ms at the start of every second), encoded as
// the client's default microphone (mono Opus at 96 kbit/s, FEC and DTX on) and sealed with the
// microphone's binding, on a send transport; the producer is made from the RTP parameters the
// session gives, as the node makes it from CreateSource. The router's audio level observer (the
// node's speaking detection, as crates/pylon-sfu/src/router.rs sets it up) watches the producer,
// and a consumer of it on a receive transport goes to a `RecvSession` holding the key.
//
// Checks:
//   1. ICE and DTLS complete on the send transport, on both sides.
//   2. The producer's score is above zero and it counts the packets the session sent; with DTX
//      well under 50 packets a second.
//   3. The audio level observer hears the beeps and the silence between them.
//   4. The consumer's packets open in the receiving session, none dropped, with the levels sent,
//      in one timeline whose timestamps jump over the silences (DTX).
//   5. The session's statistics carry the node's receiver reports: a round trip, no loss.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use mediasoup::prelude::*;
use mediasoup::types::data_structures::{DtlsState, IceState};
use mediasoup::types::rtp_parameters::RtpCapabilities;
use pylon_media::{
    AudioSinkParams, E2eeParams, KEY_LEN, MicEvent, MicOpus, MicParams, MicSession, ReceivedAudio, RecvEvent, RecvParams, RecvSession, SinkE2ee,
    SourceBinding, audio::ToneAudioSource,
};

use crate::node;

/// The speaker's client id, whose keys open its frames.
const SENDER: u64 = 4_243;
/// How long the tone plays.
const RUN: Duration = Duration::from_secs(8);

fn check(results: &mut Vec<bool>, name: &str, pass: bool, detail: String) {
    println!("{} {name}: {detail}", if pass { "PASS" } else { "FAIL" });
    results.push(pass);
}

pub async fn run() -> i32 {
    let node = node::Node::start_with_opus().await;
    let capabilities = node.capabilities();
    let mut results = Vec::new();
    if let Err(error) = run_mic(&node, &capabilities, &mut results).await {
        println!("FAIL {error}");
        results.push(false);
    }
    let passed = results.iter().filter(|pass| **pass).count();
    println!("\n{passed} of {} checks passed", results.len());
    if passed == results.len() { 0 } else { 1 }
}

async fn run_mic(node: &node::Node, capabilities: &serde_json::Value, results: &mut Vec<bool>) -> Result<(), String> {
    let key = [9u8; KEY_LEN];
    let mic_binding = SourceBinding { tag: 1, stream_key: None };
    let e2ee = E2eeParams { format: 1, epoch: 1, key, kid: 40, counter: 7_000, source: mic_binding.clone() };

    // The node's speaking detection.
    let mut options = AudioLevelObserverOptions::default();
    options.interval = 250;
    let observer = node.router.create_audio_level_observer(options).await.map_err(|e| format!("audio level observer: {e}"))?;
    let volumes: Arc<Mutex<Vec<(Instant, i8)>>> = Arc::default();
    let silences: Arc<Mutex<Vec<Instant>>> = Arc::default();
    let _on_volumes = {
        let volumes = volumes.clone();
        observer.on_volumes(move |heard| {
            let mut volumes = volumes.lock().unwrap();
            volumes.extend(heard.iter().map(|v| (Instant::now(), v.volume)));
        })
    };
    let _on_silence = {
        let silences = silences.clone();
        observer.on_silence(move || silences.lock().unwrap().push(Instant::now()))
    };

    // The speaker: the microphone session on a send transport, its source produced.
    let send_transport = node.send_transport().await;
    let (mut mic, opened, mic_events) = MicSession::open(MicParams {
        router_rtp_capabilities: capabilities.clone(),
        transport: node::transport_parameters(&send_transport),
        e2ee: Some(e2ee),
        opus: MicOpus::SPEECH,
    })
    .map_err(|e| format!("microphone open: {e}"))?;
    println!("microphone rtp parameters: {}", opened.rtp_parameters);
    send_transport
        .connect(WebRtcTransportRemoteParameters { dtls_parameters: serde_json::from_value(opened.dtls_parameters.clone()).unwrap() })
        .await
        .map_err(|e| format!("connect send transport: {e}"))?;
    let producer = node::produce_audio(&send_transport, opened.rtp_parameters.clone()).await;
    observer.add_producer(RtpObserverAddProducerOptions::new(producer.id())).await.map_err(|e| format!("observe: {e}"))?;

    // The listener: a consumer on a receive transport, to a receiving session with the key.
    let recv_transport = node.recv_transport().await;
    let (mut session, recv_opened, recv_events, packets) = RecvSession::open(RecvParams {
        router_rtp_capabilities: capabilities.clone(),
        transport: node::transport_parameters(&recv_transport),
        e2ee: true,
    })
    .map_err(|e| format!("receive session open: {e}"))?;
    recv_transport
        .connect(WebRtcTransportRemoteParameters { dtls_parameters: serde_json::from_value(recv_opened.dtls_parameters.clone()).unwrap() })
        .await
        .map_err(|e| format!("connect receive transport: {e}"))?;
    let caps: RtpCapabilities = serde_json::from_value(capabilities.clone()).unwrap();
    let mut consumer_options = ConsumerOptions::new(producer.id(), caps);
    consumer_options.paused = true;
    let consumer = recv_transport.consume(consumer_options).await.map_err(|e| format!("consume: {e}"))?;
    let sink = session
        .add_audio_sink(AudioSinkParams {
            rtp_parameters: serde_json::to_value(consumer.rtp_parameters()).unwrap(),
            e2ee: Some(SinkE2ee { sender: SENDER, source: mic_binding }),
        })
        .map_err(|e| format!("add sink: {e}"))?;
    session.set_key(SENDER, 1, 1, key).map_err(|e| e.to_string())?;
    consumer.resume().await.map_err(|e| format!("resume: {e}"))?;

    let began = Instant::now();
    mic.start(Box::new(ToneAudioSource::new(began).beeps(440.0, Duration::from_millis(300)))).map_err(|e| e.to_string())?;
    let mut received: Vec<ReceivedAudio> = Vec::new();
    let mut events = Vec::new();
    let mut scores = Vec::new();
    while began.elapsed() < RUN {
        tokio::time::sleep(Duration::from_millis(1000)).await;
        received.extend(packets.try_iter());
        events.extend(mic_events.try_iter());
        if let Some(stat) = producer.get_stats().await.ok().and_then(|stats| stats.into_iter().next()) {
            println!(
                "{:>4.1} s producer score {} packets {} bytes {} bitrate {} jitter {} lost {}",
                began.elapsed().as_secs_f64(),
                stat.score,
                stat.packet_count,
                stat.byte_count,
                stat.bitrate,
                stat.jitter,
                stat.packets_lost
            );
            scores.push(stat);
        }
    }
    let (volumes, silences) = (volumes.lock().unwrap().clone(), silences.lock().unwrap().clone());
    mic.close();
    tokio::time::sleep(Duration::from_millis(300)).await;
    received.extend(packets.try_iter());
    events.extend(mic_events.try_iter());
    let recv_stats = recv_events.try_iter().filter_map(|e| if let RecvEvent::Stats(s) = e { Some(s) } else { None }).last();

    // 1.
    let connected = events.iter().any(|e| *e == MicEvent::Connected);
    check(
        results,
        "1 send transport connects",
        connected && send_transport.dtls_state() == DtlsState::Connected && matches!(send_transport.ice_state(), IceState::Connected | IceState::Completed),
        format!("session connected {connected}, node ice {:?} dtls {:?}", send_transport.ice_state(), send_transport.dtls_state()),
    );

    // 2.
    let mic_stats: Vec<_> = events.iter().filter_map(|e| if let MicEvent::Stats(s) = e { Some(s.clone()) } else { None }).collect();
    let last_mic = mic_stats.last().cloned();
    let last = scores.last();
    let per_second = last.map(|s| s.packet_count as f64 / RUN.as_secs_f64());
    check(
        results,
        "2 the producer scores and counts the packets, DTX between the beeps",
        last.is_some_and(|s| s.score > 0 && s.packet_count > 100)
            && per_second.is_some_and(|rate| rate < 40.0)
            && last_mic.as_ref().is_some_and(|m| last.is_some_and(|s| s.packet_count.abs_diff(m.packets_sent) <= 30)),
        format!(
            "score {:?}, producer packets {:?} ({:.1}/s), session sent {:?}, skipped for DTX {:?}",
            last.map(|s| s.score),
            last.map(|s| s.packet_count),
            per_second.unwrap_or_default(),
            last_mic.as_ref().map(|m| m.packets_sent),
            last_mic.as_ref().map(|m| m.frames_skipped_dtx)
        ),
    );

    // 3.
    let loud = volumes.iter().filter(|(_, volume)| *volume > -40).count();
    check(
        results,
        "3 the audio level observer hears the beeps and the silence between",
        loud >= 4 && silences.len() >= 3,
        format!("{} volume reports ({loud} above -40 dBov, {:?}), {} silences", volumes.len(), volumes.iter().map(|(_, v)| *v).collect::<Vec<_>>(), silences.len()),
    );

    // 4.
    let jumps = received
        .windows(2)
        .filter(|w| w[1].extended_seq == w[0].extended_seq + 1 && w[1].timestamp.wrapping_sub(w[0].timestamp) > 960)
        .count();
    let in_order = received.windows(2).all(|w| w[1].extended_seq > w[0].extended_seq);
    let drops = recv_stats.as_ref().and_then(|s| s.sinks.iter().find(|s| s.sink == sink)).map(|s| s.decrypt_drops.total());
    let voiced = received.iter().filter(|p| p.audio_level.is_some_and(|l| l.voice && l.dbov == -9)).count();
    check(
        results,
        "4 the consumer's packets open, with their levels, and jump over the silences",
        received.len() > 100 && in_order && drops == Some(0) && jumps >= 4 && voiced > 50,
        format!("{} packets, in order {in_order}, decrypt drops {drops:?}, timestamp jumps {jumps}, beep packets at -9 dBov {voiced}", received.len()),
    );

    // 5.
    let reported = mic_stats.iter().rev().find(|s| s.rtt_ms.is_some() && s.loss_fraction.is_some());
    check(
        results,
        "5 the session has the node's receiver reports",
        reported.is_some_and(|s| s.loss_fraction == Some(0.0)),
        format!("{:?}", reported.map(|s| (s.rtt_ms, s.loss_fraction, s.jitter_ms, s.packets_lost, s.bitrate_bps))),
    );

    session.close();
    Ok(())
}
