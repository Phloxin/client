// The jitter buffer's rules against simulated calls: reordering, duplicates, late packets, FEC,
// DTX, restarts, pull sizes, the concealment fade, and the delay's adaptation.

mod common;

use common::*;
use pylon_voice_playout::{
    FrameKind, Insert, Mixer, OpusDecoder, Packet, PlayoutConfig, PlayoutStream, Received,
};

fn config() -> PlayoutConfig {
    PlayoutConfig::default()
}

fn decoded_timestamps(played: &Played) -> Vec<i64> {
    played
        .events
        .iter()
        .filter(|e| e.kind == FrameKind::Decoded)
        .filter_map(|e| e.timestamp)
        .collect()
}

/// The frame index of an unwrapped timestamp of the simulated sender.
fn frame_of_ts(ts: i64) -> u64 {
    ((ts - FIRST_TS as i64) / FRAME as i64) as u64
}

#[test]
fn packets_that_arrive_out_of_order_play_in_order_with_nothing_lost() {
    let (sent, _) = encode_talk(10.0, false, 1);
    // Every other packet comes 25 ms late, after the one sent after it.
    let arrivals: Vec<_> = sent
        .iter()
        .map(|p| {
            let late = if p.frame % 2 == 1 { 25.0 } else { 0.0 };
            (sent_ms(p.frame) + 20.0 + late, p.clone())
        })
        .collect();
    let played = play(&arrivals, 10.0, 480, config());
    let stats = played.stream.stats();
    assert_eq!(stats.lost, 0);
    assert_eq!(stats.late_dropped, 0);
    let timestamps = decoded_timestamps(&played);
    assert!(timestamps.len() > 400);
    assert!(timestamps.windows(2).all(|w| w[1] > w[0]));
    assert!(
        played
            .events
            .iter()
            .all(|e| !matches!(e.kind, FrameKind::Concealed | FrameKind::Recovered))
    );
}

#[test]
fn a_duplicated_packet_is_dropped_and_counted_and_changes_nothing() {
    // 9 s of packets in a 10 s call, so every copy arrives before the end.
    let (sent, _) = encode_talk(9.0, true, 2);
    let once = on_time(&sent, 20.0);
    let mut twice = once.clone();
    twice.extend(once.iter().map(|(at, p)| (at + 5.0, p.clone())));
    let a = play(&once, 10.0, 480, config());
    let b = play(&twice, 10.0, 480, config());
    assert_eq!(b.stream.stats().duplicates, sent.len() as u64);
    assert_eq!(a.output, b.output);
}

#[test]
fn a_packet_that_comes_after_its_play_time_is_dropped_as_late_and_its_frame_rebuilt() {
    let (sent, reference) = encode_talk(10.0, false, 3);
    // A speech frame past the warm-up second.
    let victim = sent
        .iter()
        .find(|p| {
            p.frame > 150 && rms_dbfs(&reference[p.frame as usize * FRAME..][..FRAME]) > -30.0
        })
        .unwrap()
        .frame;
    let arrivals: Vec<_> = sent
        .iter()
        .map(|p| {
            let late = if p.frame == victim { 300.0 } else { 0.0 };
            (sent_ms(p.frame) + 20.0 + late, p.clone())
        })
        .collect();
    let played = play(&arrivals, 10.0, 480, config());
    let stats = played.stream.stats();
    assert_eq!(stats.late_dropped, 1);
    assert_eq!(stats.lost, 1);
    assert_eq!(stats.fec_recovered, 1);
    assert!(
        !decoded_timestamps(&played)
            .iter()
            .any(|ts| frame_of_ts(*ts) == victim)
    );
}

#[test]
fn fec_rebuilds_a_lost_frame_closer_to_the_original_than_concealment_alone() {
    let (sent, reference) = encode_talk(40.0, false, 4);
    // Lost: a loud speech frame every 400 ms or more whose next packet carries FEC.
    let mut lost = Vec::new();
    let mut last = 0;
    for pair in sent.windows(2) {
        let frame = pair[0].frame;
        let loud = rms_dbfs(&reference[frame as usize * FRAME..][..FRAME]) > -30.0;
        if frame > 100
            && frame > last + 20
            && loud
            && pylon_voice_playout::opus::packet_has_fec(&pair[1].payload)
        {
            lost.push(frame);
            last = frame;
        }
    }
    assert!(lost.len() >= 30, "{}", lost.len());
    let arrivals: Vec<_> = on_time(&sent, 20.0)
        .into_iter()
        .filter(|(_, p)| !lost.contains(&p.frame))
        .collect();
    let played = play(&arrivals, 40.0, 480, config());
    assert_eq!(played.stream.stats().fec_recovered, lost.len() as u64);

    // The same losses concealed by libopus alone.
    let mut decoder = OpusDecoder::new().unwrap();
    let mut pcm = vec![0f32; FRAME * 2];
    let mut concealed = std::collections::HashMap::new();
    for packet in &sent {
        if lost.contains(&packet.frame) {
            decoder.conceal(&mut pcm).unwrap();
            let left: Vec<f32> = pcm.chunks(2).map(|p| p[0]).collect();
            concealed.insert(packet.frame, left);
        } else {
            decoder.decode(&packet.payload, &mut pcm).unwrap();
        }
    }

    let mut with_fec = Quality::new();
    let mut plc_only = Quality::new();
    for event in played
        .events
        .iter()
        .filter(|e| e.kind == FrameKind::Recovered)
    {
        let frame = frame_of_ts(event.timestamp.unwrap());
        let original = &reference[frame as usize * FRAME..][..FRAME];
        with_fec.add(original, &played.frame_of(event));
        plc_only.add(original, &concealed[&frame]);
    }
    assert_eq!(with_fec.frames, lost.len() as u64);
    println!(
        "FEC: LSD {:.2} dB, SNR {:.1} dB; PLC: LSD {:.2} dB, SNR {:.1} dB",
        with_fec.lsd(),
        with_fec.seg_snr(),
        plc_only.lsd(),
        plc_only.seg_snr()
    );
    assert!(with_fec.lsd() < plc_only.lsd());
    assert!(with_fec.seg_snr() > plc_only.seg_snr());
}

#[test]
fn dtx_silence_is_neither_loss_nor_concealment_and_its_comfort_noise_is_quiet() {
    let (sent, _) = encode_talk(30.0, true, 5);
    let played = play(&on_time(&sent, 20.0), 30.0, 480, config());
    let stats = played.stream.stats();
    assert_eq!(stats.lost, 0);
    assert_eq!(stats.concealed_ms, 0.0);
    assert_eq!(stats.frames_inserted, 0);
    assert!(stats.comfort_ms > 5_000.0, "{}", stats.comfort_ms);
    let comfort: Vec<f32> = played
        .events
        .iter()
        .filter(|e| e.kind == FrameKind::Comfort)
        .flat_map(|e| played.frame_of(e))
        .collect();
    assert!(rms_dbfs(&comfort) < -55.0, "{}", rms_dbfs(&comfort));
}

#[test]
fn a_sender_that_starts_over_is_followed_after_one_confirming_packet() {
    let (first, _) = encode_talk(6.0, false, 6);
    let (second, _) = encode_talk(6.0, false, 7);
    let mut arrivals = on_time(&first[..250], 20.0);
    // The same SSRC, new sequence numbers and timestamps, from 5 s on.
    for packet in &second {
        let mut packet = packet.clone();
        packet.seq += 20_000;
        packet.timestamp = packet.timestamp.wrapping_add(1_234_567);
        arrivals.push((5_000.0 + sent_ms(packet.frame) + 20.0, packet));
    }
    let played = play(&arrivals, 11.0, 480, config());
    let stats = played.stream.stats();
    assert_eq!(stats.restarts, 1);
    assert_eq!(stats.lost, 0);
    assert_eq!(stats.late_dropped, 0);
    // After the restart only the new run plays, from its first packet on, without a gap (a
    // silent frame dropped to move the delay counts as played).
    // The stream unwraps the new run's timestamps from its first one.
    let restart_ts = i64::from(FIRST_TS.wrapping_add(1_234_567));
    let new: Vec<i64> = played
        .events
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                FrameKind::Decoded
                    | FrameKind::Dropped
                    | FrameKind::Accelerated
                    | FrameKind::Expanded
            )
        })
        .filter_map(|e| e.timestamp)
        .filter(|ts| (*ts - restart_ts).abs() < 48_000 * 10)
        .collect();
    assert_eq!(new[0], restart_ts);
    assert!(new.windows(2).all(|w| w[1] == w[0] + FRAME as i64));
    assert!(played.output.iter().all(|s| s.abs() <= 1.0));
}

#[test]
fn a_lone_packet_far_ahead_is_discarded_without_starting_over() {
    let (sent, _) = encode_talk(6.0, false, 8);
    let mut arrivals = on_time(&sent, 20.0);
    let mut stray = sent[150].clone();
    stray.seq += 5_000;
    stray.timestamp = stray.timestamp.wrapping_add(48_000 * 100);
    arrivals.push((sent_ms(150) + 25.0, stray));
    let played = play(&arrivals, 6.0, 480, config());
    let stats = played.stream.stats();
    assert_eq!(stats.restarts, 0);
    assert_eq!(stats.discarded, 1);
    assert_eq!(stats.lost, 0);
}

#[test]
fn pull_sizes_that_do_not_divide_the_frame_give_the_same_audio() {
    // Packets are inserted at pull boundaries, so with an adapting target the pull size moves
    // when the target changes. A fixed target over a path without jitter leaves the pull size
    // nothing to change.
    let config = || PlayoutConfig {
        initial_target_ms: 40,
        min_target_ms: 40,
        max_target_ms: 40,
        ..PlayoutConfig::default()
    };
    for dtx in [false, true] {
        let (sent, _) = encode_talk(8.0, dtx, 9);
        let arrivals = on_time(&sent, 20.0);
        // The audio from the first sound on: the start may move by a sample, the play time being
        // kept in microseconds.
        let sound = |output: Vec<f32>| {
            let first = output.iter().position(|s| *s != 0.0).unwrap();
            output[first..].to_vec()
        };
        let reference = sound(play(&arrivals, 8.0, 480, config()).output);
        for pull in [441, 128, 1] {
            let output = sound(play(&arrivals, 8.0, pull, config()).output);
            let n = reference.len().min(output.len()) - 2 * 960;
            let same = reference[..n] == output[..n];
            let differs = reference.iter().zip(&output).position(|(a, b)| a != b);
            assert!(
                same,
                "pulls of {pull}, DTX {dtx}: first difference at {differs:?}"
            );
        }
    }
}

#[test]
fn a_gap_longer_than_100_ms_fades_to_silence_and_audio_fades_back_in() {
    let voice = continuous_voice(6.0);
    let (sent, _) = encode_pcm(&voice, false);
    // 300 ms of packets never arrive.
    let arrivals: Vec<_> = on_time(&sent, 20.0)
        .into_iter()
        .filter(|(_, p)| !(150..165).contains(&p.frame))
        .collect();
    let played = play(&arrivals, 6.0, 480, config());
    let left = played.left();
    // The output's longest run of exact zeros after the start.
    let first_sound = left.iter().position(|s| *s != 0.0).unwrap();
    let mut longest = 0;
    let mut run = 0;
    for s in &left[first_sound..] {
        run = if *s == 0.0 { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    // 300 ms lost: 100 ms concealed, a fade, then silence until FEC and audio come back.
    assert!(longest >= RATE * 140 / 1000, "{longest}");
    assert!(longest <= RATE * 200 / 1000, "{longest}");
    // The first frame back starts from silence.
    let back = played
        .events
        .iter()
        .find(|e| e.timestamp.is_some_and(|ts| frame_of_ts(ts) == 164))
        .unwrap();
    let frame = played.frame_of(back);
    let head = frame[..24].iter().fold(0f32, |m, s| m.max(s.abs()));
    let body = frame[480..].iter().fold(0f32, |m, s| m.max(s.abs()));
    assert!(head < body * 0.1, "{head} {body}");
}

#[test]
fn packets_that_turn_late_in_speech_insert_concealment_and_raise_the_target() {
    let voice = continuous_voice(30.0);
    let (sent, _) = encode_pcm(&voice, false);
    // From 5 s to 8 s every packet takes 150 ms longer.
    let arrivals: Vec<_> = sent
        .iter()
        .map(|p| {
            let t = sent_ms(p.frame);
            let extra = if (5_000.0..8_000.0).contains(&t) {
                150.0
            } else {
                0.0
            };
            (t + 20.0 + extra, p.clone())
        })
        .collect();
    let played = play(&arrivals, 30.0, 480, config());
    let at = |ms: f64| {
        played
            .timeline
            .iter()
            .find(|(t, _)| *t >= ms)
            .map(|(_, s)| *s)
            .unwrap()
    };
    let during = at(6_000.0);
    assert!(during.underruns >= 1);
    assert!(during.frames_inserted >= 10, "{during:?}");
    assert!(during.target_delay_ms >= 150.0, "{during:?}");
    assert_eq!(during.late_dropped, 0);
    // Ten seconds after the path is quick again the raise has left the window.
    let after = at(19_000.0);
    assert!(after.target_delay_ms <= 25.0, "{after:?}");
}

#[test]
fn a_delay_far_above_the_target_in_continuous_speech_drops_frames_once_a_second() {
    let voice = continuous_voice(40.0);
    let (sent, _) = encode_pcm(&voice, false);
    // The path stalls for 300 ms at 3 s: the stream waits it out, and the delay is 300 ms
    // longer than it needs to be afterwards.
    let arrivals: Vec<_> = sent
        .iter()
        .map(|p| {
            let t = sent_ms(p.frame);
            let arrival = if (3_000.0..3_300.0).contains(&t) {
                3_300.0
            } else {
                t
            };
            (arrival + 20.0, p.clone())
        })
        .collect();
    let config = PlayoutConfig {
        raise_target_on_underrun: false,
        // The last resort alone: without time-scaling, which would take the delay down first.
        time_stretch: false,
        ..config()
    };
    let played = play(&arrivals, 40.0, 480, config);
    let stats = played.stream.stats();
    let drops: Vec<u64> = played
        .events
        .iter()
        .filter(|e| e.kind == FrameKind::Dropped)
        .map(|e| e.position)
        .collect();
    println!("{stats:?} drops at {drops:?}");
    assert!(stats.frames_dropped >= 10, "{stats:?}");
    assert!(
        drops
            .windows(2)
            .all(|w| w[1] - w[0] >= RATE as u64 - 2 * FRAME as u64)
    );
    // Not before 2 s over the target.
    assert!(drops[0] as f64 / RATE as f64 >= 3.3 + 2.0);
    assert!(
        stats.current_delay_ms <= stats.target_delay_ms + 60.0 + 20.0,
        "{stats:?}"
    );
    assert_eq!(stats.silence_removed_ms, 0.0);
}

#[test]
fn the_quietest_buffered_frame_is_the_one_dropped() {
    // Every fifth frame 12 dB quieter (still well above silence): any five frames in a row hold
    // exactly one, and the lookahead offers five to choose from.
    let mut voice = continuous_voice(20.0);
    for (frame, chunk) in voice.chunks_mut(FRAME).enumerate() {
        if frame % 5 == 2 {
            chunk.iter_mut().for_each(|s| *s *= 0.25);
        }
    }
    let (sent, _) = encode_pcm(&voice, false);
    let arrivals: Vec<_> = sent
        .iter()
        .map(|p| {
            let t = sent_ms(p.frame);
            let arrival = if (3_000.0..3_300.0).contains(&t) {
                3_300.0
            } else {
                t
            };
            (arrival + 20.0, p.clone())
        })
        .collect();
    let config = PlayoutConfig {
        raise_target_on_underrun: false,
        // The last resort alone: without time-scaling, which would take the delay down first.
        time_stretch: false,
        ..config()
    };
    let played = play(&arrivals, 20.0, 480, config);
    let dropped: Vec<u64> = played
        .events
        .iter()
        .filter(|e| e.kind == FrameKind::Dropped)
        .map(|e| frame_of_ts(e.timestamp.unwrap()))
        .collect();
    assert!(dropped.len() >= 5, "{dropped:?}");
    // The first four drops come while 240 ms or more of packets wait, so the lookahead holds
    // six frames and one of the five that may go is quiet. Later drops choose among fewer.
    assert!(
        dropped[..4].iter().all(|frame| frame % 5 == 2),
        "{dropped:?}"
    );
    assert_eq!(played.stream.stats().silence_removed_ms, 0.0);
}

#[test]
fn a_sender_clock_300_ppm_off_keeps_the_delay_bounded_through_continuous_speech() {
    for ppm in [300.0, -300.0] {
        let voice = continuous_voice(600.0);
        let (sent, _) = encode_pcm(&voice, false);
        let arrivals: Vec<_> = sent
            .iter()
            .map(|p| (sent_ms(p.frame) / (1.0 + ppm * 1e-6) + 20.0, p.clone()))
            .collect();
        let played = play(&arrivals, 599.0, 480, config());
        let stats = played.stream.stats();
        let delays: Vec<f32> = played.events.iter().filter_map(|e| e.delay_ms).collect();
        let max = delays.iter().cloned().fold(0f32, f32::max);
        let late: f32 = delays[delays.len() - 3000..].iter().sum::<f32>() / 3000.0;
        println!("{ppm} ppm: {stats:?} max delay {max} last minute {late}");
        // 600 s at 300 ppm is 180 ms of drift either way. Time-scaling holds the delay within
        // the accelerate threshold (10 ms), the pull a frame starts in (10 ms) and a period
        // (15 ms) of the 20 ms target.
        assert!(late < 20.0 + 10.0 + 10.0 + 15.0, "{late}");
        assert!(max < 20.0 + 10.0 + 10.0 + 15.0, "{max}");
        assert_eq!(stats.frames_dropped, 0, "{stats:?}");
        assert_eq!(stats.underruns, 0, "{stats:?}");
        if ppm > 0.0 {
            assert!(stats.periods_removed >= 5, "{stats:?}");
        } else {
            assert!(stats.periods_repeated >= 5, "{stats:?}");
        }
    }
}

#[test]
fn sequence_numbers_from_the_wire_unwrap_and_packets_reach_their_sinks_stream() {
    let (sent, _) = encode_talk(6.0, false, 10);
    let mut mixer = Mixer::new();
    mixer
        .add(7, PlayoutStream::new(config()).unwrap())
        .ok()
        .unwrap();
    let start = std::time::Instant::now();
    let mut out = vec![0f32; 960];
    let mut next = 0;
    for pull in 0..600u64 {
        let now_ms = pull as f64 * 10.0;
        while next < sent.len() && sent_ms(sent[next].frame) + 20.0 <= now_ms {
            let packet = &sent[next];
            let arrival = start + std::time::Duration::from_secs_f64(now_ms / 1000.0);
            let received = Received {
                sink: 7,
                // The wire's 16 bits only: they wrap 200 packets in.
                seq: packet.seq as u16,
                extended_seq: None,
                timestamp: packet.timestamp,
                marker: packet.marker,
                audio_level: None,
                arrival,
                data: &packet.payload,
            };
            assert!(mixer.insert_received(&received).is_some());
            let other = Received {
                sink: 8,
                ..received
            };
            assert_eq!(mixer.insert_received(&other), None);
            next += 1;
        }
        let now = start + std::time::Duration::from_millis(pull * 10);
        mixer.pull(&mut out, now, now);
    }
    let stats = mixer.stream(7).unwrap().stats();
    assert!(stats.packets_received >= 250);
    assert_eq!(stats.lost, 0);
    assert_eq!(stats.restarts, 0);
}

#[test]
fn a_packet_that_is_not_opus_is_refused() {
    let mut stream = PlayoutStream::new(config()).unwrap();
    let now = std::time::Instant::now();
    let packet = |payload| Packet {
        seq: 1,
        timestamp: 0,
        marker: false,
        payload,
    };
    assert_eq!(stream.insert(packet(&[]), now), Insert::Invalid);
    // TOC code 3 with a frame count of 0.
    assert_eq!(stream.insert(packet(&[0b11, 0]), now), Insert::Invalid);
    assert_eq!(stream.insert(packet(&[0; 1600]), now), Insert::Invalid);
    assert_eq!(stream.stats().discarded, 3);
}

#[test]
fn a_stream_that_never_got_a_packet_plays_silence() {
    let mut stream = PlayoutStream::new(config()).unwrap();
    let mut out = vec![1f32; 1000];
    let now = std::time::Instant::now();
    stream.pull(&mut out, now, now);
    assert!(out.iter().all(|s| *s == 0.0));
}

#[test]
fn a_stereo_sender_is_played_in_stereo() {
    let voice = continuous_voice(3.0);
    let stereo: Vec<f32> = voice.iter().flat_map(|s| [*s, -*s * 0.5]).collect();
    let mut encoder = Encoder::with_channels(false, 2);
    let sent: Vec<Sent> = stereo
        .as_chunks::<{ FRAME * 2 }>()
        .0
        .iter()
        .enumerate()
        .map(|(frame, chunk)| Sent {
            frame: frame as u64,
            seq: FIRST_SEQ + frame as u64,
            timestamp: FIRST_TS.wrapping_add((frame * FRAME) as u32),
            marker: false,
            payload: encoder.encode(chunk, FRAME),
        })
        .collect();
    let played = play(&on_time(&sent, 20.0), 3.0, 480, config());
    let (left, right): (Vec<f32>, Vec<f32>) = played.output.chunks(2).map(|p| (p[0], p[1])).unzip();
    assert!(rms_dbfs(&left) > -30.0);
    let correlation: f32 = left.iter().zip(&right).map(|(l, r)| l * r).sum();
    assert!(correlation < 0.0);
}

#[test]
fn frames_lost_with_the_end_of_a_talk_spurt_do_not_delay_the_next_one() {
    let (sent, _) = encode_talk(30.0, true, 12);
    // The last three speech packets of a spurt and its DTX packet never arrive: the stream waits,
    // then learns from the next packet that the sender fell silent.
    let dtx = sent
        .iter()
        .position(|p| {
            p.frame > 150
                && p.payload.len() <= 2
                && sent[sent.iter().position(|q| q.seq == p.seq).unwrap() - 3]
                    .payload
                    .len()
                    > 2
        })
        .unwrap();
    let lost: Vec<u64> = sent[dtx - 3..=dtx].iter().map(|p| p.seq).collect();
    let arrivals: Vec<_> = on_time(&sent, 20.0)
        .into_iter()
        .filter(|(_, p)| !lost.contains(&p.seq))
        .collect();
    let played = play(&arrivals, 30.0, 480, config());
    let stats = played.stream.stats();
    assert_eq!(stats.lost, 4, "{stats:?}");
    let worst = played
        .events
        .iter()
        .filter(|e| e.position > RATE as u64 * 2)
        .filter_map(|e| e.delay_ms)
        .fold(0f32, f32::max);
    assert!(worst < 45.0, "{worst}");
}

/// Continuous voice over a clean path and over one with 3 ms of jitter.
fn clean_and_jittery(seconds: f64) -> Vec<(&'static str, Vec<(f64, Sent)>)> {
    let (sent, _) = encode_pcm(&continuous_voice(seconds), false);
    let mut path = Path::new(
        Network {
            jitter: Jitter::HalfNormal { sigma_ms: 3.0 },
            ..Network::clean()
        },
        9,
    );
    let mut times = Vec::new();
    let mut jittery = Vec::new();
    for p in &sent {
        path.carry(sent_ms(p.frame), &mut times);
        jittery.extend(times.iter().map(|t| (*t, p.clone())));
    }
    vec![("clean", on_time(&sent, 20.0)), ("jitter 3 ms", jittery)]
}

#[test]
fn the_output_latency_is_no_part_of_the_delay_and_never_runs_the_stream_dry() {
    // Whether a packet is there depends on when the pull happens, not on when its audio plays.
    // Measured with the play time in the delay: 103 underruns and 1 s inserted in 25 s at 40 ms.
    for (name, arrivals) in clean_and_jittery(30.0) {
        let mut delays = Vec::new();
        for lead in [0.0, 10.0, 20.0, 40.0] {
            let pulls = Pulls {
                lead_ms: lead,
                ..Pulls::default()
            };
            let stats = play_pulled(&arrivals, 25.0, 480, config(), pulls)
                .stream
                .stats();
            println!("{name}, latency {lead} ms: {stats:?}");
            assert_eq!(stats.underruns, 0, "{name}, latency {lead} ms: {stats:?}");
            assert_eq!(stats.inserted_ms, 0.0, "{name}, latency {lead} ms");
            delays.push(stats.current_delay_ms);
        }
        assert!(delays.iter().all(|d| *d == delays[0]), "{name}: {delays:?}");
    }
}

/// How long after the output came back from `down_ms` away at 4 s (its packets dropped
/// meanwhile) the stream plays live audio again: the first frame decoded (or rebuilt from FEC)
/// at a delay under 100 ms, in ms of output. And the stream's figures.
fn back_after_the_output_was_away(
    down_ms: f64,
) -> (Option<f64>, pylon_voice_playout::PlayoutStats) {
    let (sent, _) = encode_pcm(&continuous_voice(12.0), false);
    let pulls = Pulls {
        gap: Some((4_000.0, down_ms)),
        drop_in_gap: true,
        lead_ms: 10.0,
    };
    let played = play_pulled(&on_time(&sent, 20.0), 8.0, 480, config(), pulls);
    // The output position where the first pull after the gap begins.
    let back = played
        .timeline
        .iter()
        .position(|(t, _)| *t >= 4_000.0 + down_ms)
        .unwrap() as u64
        * 480;
    let live = played
        .events
        .iter()
        .find(|e| {
            e.position >= back
                && e.delay_ms.is_some_and(|d| d < 100.0)
                && matches!(
                    e.kind,
                    FrameKind::Decoded
                        | FrameKind::Recovered
                        | FrameKind::Accelerated
                        | FrameKind::Expanded
                )
        })
        .map(|e| (e.position - back) as f64 / 48.0);
    (live, played.stream.stats())
}

#[test]
fn after_the_output_was_away_live_audio_is_back_within_the_target() {
    // The frames whose play time passed while it was away are skipped at once. Concealed one
    // by one, they held live audio back by as long as the output was away (1.04 s after 1 s).
    for down in [300.0, 1_000.0, 2_000.0, 2_900.0, 3_500.0] {
        let (first, stats) = back_after_the_output_was_away(down);
        println!("away {down} ms: live audio {first:?} ms after; {stats:?}");
        assert!(
            first.is_some_and(|ms| ms <= 100.0),
            "away {down} ms: live audio {first:?} ms after it came back"
        );
        assert!(stats.concealed_ms <= 100.0, "away {down} ms: {stats:?}");
    }
}

#[test]
fn a_loss_while_the_device_pulls_on_is_still_concealed_frame_by_frame() {
    // 300 ms of packets lost while nothing stops pulling: no gap, so nothing is skipped.
    let (sent, _) = encode_pcm(&continuous_voice(10.0), false);
    let arrivals: Vec<_> = on_time(&sent, 20.0)
        .into_iter()
        .filter(|(t, _)| !(4_000.0..4_300.0).contains(t))
        .collect();
    let played = play(&arrivals, 8.0, 480, config());
    let stats = played.stream.stats();
    assert!(
        played.events.iter().all(|e| e.kind != FrameKind::Skipped),
        "{stats:?}"
    );
    assert_eq!(stats.lost, 15, "{stats:?}");
    // Each concealed, or rebuilt from the FEC of the packet after it.
    assert!(
        stats.concealed_ms + 20.0 * stats.fec_recovered as f64 >= 299.0,
        "{stats:?}"
    );
}

/// What a lasting step of the path's latency did to a voice that never pauses: underruns and
/// concealment inserted from the step on, rebases, how long after the first underrun (the first
/// late packet coming: the step itself is waited out whatever the rules) the delay came within
/// 15 ms of the target to stay there for a second, and the worst it strayed from the target after
/// that.
struct StepOutcome {
    underruns: u64,
    inserted_ms: f64,
    rebases: u64,
    settled_after_ms: Option<f64>,
    worst_after_ms: f32,
}

/// Every packet 20 ms on its way until 5 s, then `to_ms` from then on: each packet arrives just
/// in time, and nothing is buffered beyond the next frame.
fn lasting_step(to_ms: f64, rebase: bool) -> StepOutcome {
    const STEP_AT_MS: f64 = 5_000.0;
    let voice = continuous_voice(25.0);
    let (sent, _) = encode_pcm(&voice, false);
    let arrivals: Vec<_> = sent
        .iter()
        .map(|p| {
            let t = sent_ms(p.frame);
            (t + if t >= STEP_AT_MS { to_ms } else { 20.0 }, p.clone())
        })
        .collect();
    let played = play(
        &arrivals,
        25.0,
        480,
        PlayoutConfig {
            rebase_on_underruns: rebase,
            ..config()
        },
    );
    // The stream first runs dry when the first late packet was due on the old path.
    let starved_at = STEP_AT_MS + 20.0;
    let before = played
        .timeline
        .iter()
        .rfind(|(t, _)| *t < starved_at)
        .map(|(_, s)| *s)
        .unwrap();
    let end = played.timeline.last().unwrap().1;
    let off = |s: &pylon_voice_playout::PlayoutStats| s.current_delay_ms - s.target_delay_ms;
    let first_underrun = played
        .timeline
        .iter()
        .find(|(t, s)| *t >= starved_at && s.underruns > before.underruns)
        .map_or(starved_at, |(t, _)| *t);
    let after: Vec<(f64, f32)> = played
        .timeline
        .iter()
        .filter(|(t, _)| *t >= first_underrun)
        .map(|(t, s)| (*t, off(s)))
        .collect();
    let settled = (0..after.len()).find(|&i| {
        let from = after[i].0;
        after[i..]
            .iter()
            .take_while(|(t, _)| *t < from + 1_000.0)
            .all(|(_, o)| o.abs() <= 15.0)
            && after.last().is_some_and(|(t, _)| *t >= from + 1_000.0)
    });
    StepOutcome {
        underruns: end.underruns - before.underruns,
        inserted_ms: end.inserted_ms - before.inserted_ms,
        rebases: end.rebases,
        settled_after_ms: settled.map(|i| after[i].0 - first_underrun),
        worst_after_ms: settled.map_or(f32::NAN, |i| {
            after[i..].iter().map(|(_, o)| o.abs()).fold(0.0, f32::max)
        }),
    }
}

#[test]
fn a_lasting_step_of_the_paths_latency_starts_the_window_afresh_within_a_few_underruns() {
    println!(
        "| step to | rule | underruns | inserted ms | rebases | within 15 ms, ms after the first underrun | worst after that ms |"
    );
    println!("|---|---|---|---|---|---|---|");
    for to_ms in [300.0, 600.0, 1_100.0, 1_400.0, 2_000.0] {
        for rebase in [false, true] {
            let o = lasting_step(to_ms, rebase);
            println!(
                "| {to_ms} ms | {} | {} | {:.0} | {} | {} | {:.1} |",
                if rebase { "on" } else { "off" },
                o.underruns,
                o.inserted_ms,
                o.rebases,
                o.settled_after_ms
                    .map_or("never".into(), |ms| format!("{ms:.0}")),
                o.worst_after_ms
            );
            if rebase {
                // The window's base follows the path at the third underrun that finds the delay
                // reading far over the target.
                assert!(
                    o.underruns <= 4,
                    "step to {to_ms} ms: {} underruns",
                    o.underruns
                );
                assert!(o.rebases <= 2, "step to {to_ms} ms: {} rebases", o.rebases);
                assert!(
                    o.settled_after_ms.is_some_and(|ms| ms <= 600.0),
                    "step to {to_ms} ms: within 15 ms of the target after {:?} ms",
                    o.settled_after_ms
                );
            }
        }
    }
}
