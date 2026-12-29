// Per-channel packet loss concealment collapse fallback and post-concealment merge:
// libopus CELT's LPC explosion guard can zero one or both stereo channels on a lost frame (and
// poison the next frame's 2.5 ms MDCT overlap), and Hybrid/SILK PLC can collapse steeply across
// multi-packet bursts. PlayoutStream detects audible per-channel collapses independently,
// synthesizes a smooth decaying pitch-synchronous OLA continuation from recent history, and
// crossfades into the next real packet without disturbing healthy channels or genuine silence.

mod common;

use std::{
    ffi::c_int,
    time::{Duration, Instant},
};

use common::{FRAME, RATE};
use opusic_sys as sys;
use pylon_voice_playout::{
    CHANNELS, FrameEvent, FrameKind, OpusDecoder, Packet, PlayoutConfig, PlayoutStream,
};

const WIN: usize = 480; // 10 ms measurement window
const PULL: usize = 480; // 10 ms pull

fn encode_opus_audio(
    pcm: &[f32],
    channels: usize,
    frame_samples: usize,
    bitrate: i32,
    loss_perc: i32,
) -> Vec<Vec<u8>> {
    let mut err: c_int = 0;
    // SAFETY: libopus allocates encoder state and writes `err`.
    let enc = unsafe {
        sys::opus_encoder_create(
            RATE as i32,
            channels as c_int,
            sys::OPUS_APPLICATION_AUDIO,
            &mut err,
        )
    };
    assert_eq!(err, sys::OPUS_OK);
    for (req, val) in [
        (sys::OPUS_SET_BITRATE_REQUEST, bitrate),
        (sys::OPUS_SET_COMPLEXITY_REQUEST, 6),
        (sys::OPUS_SET_INBAND_FEC_REQUEST, 1),
        (sys::OPUS_SET_PACKET_LOSS_PERC_REQUEST, loss_perc),
        (sys::OPUS_SET_DTX_REQUEST, 0),
    ] {
        // SAFETY: valid ctl request and integer value on live encoder.
        assert_eq!(
            unsafe { sys::opus_encoder_ctl(enc, req, val) },
            sys::OPUS_OK
        );
    }
    let mut out = vec![0u8; 1500];
    let mut packets = Vec::with_capacity(pcm.len() / (frame_samples * channels));
    for chunk in pcm.chunks_exact(frame_samples * channels) {
        // SAFETY: `chunk` has `frame_samples * channels` samples, `out` holds 1500 bytes.
        let len = unsafe {
            sys::opus_encode_float(
                enc,
                chunk.as_ptr(),
                frame_samples as c_int,
                out.as_mut_ptr(),
                1500,
            )
        };
        assert!(len > 0, "opus_encode_float failed: {len}");
        packets.push(out[..len as usize].to_vec());
    }
    // SAFETY: created above, destroyed once.
    unsafe { sys::opus_encoder_destroy(enc) };
    packets
}

/// Stereo music-like multi-tone signal with closely spaced narrowband tones and steep spectral
/// contrast (no broadband whitening noise) that reliably exercises libopus CELT's LPC explosion
/// guard on both single and dual channels.
fn rich_stereo_music(seconds: f64) -> Vec<f32> {
    let total = (seconds * RATE as f64) as usize;
    let mut pcm = Vec::with_capacity(total * CHANNELS);
    let chords_l: &[[f64; 4]] = &[
        [55.0, 220.0, 223.5, 3520.0],
        [65.41, 261.63, 264.8, 4186.0],
        [49.0, 196.0, 199.2, 3136.0],
        [73.42, 293.66, 297.1, 4698.6],
    ];
    let chords_r: &[[f64; 4]] = &[
        [61.74, 246.94, 250.3, 3951.1],
        [55.0, 220.0, 222.9, 3520.0],
        [82.41, 329.63, 333.4, 5274.0],
        [58.27, 233.08, 236.2, 3729.3],
    ];
    let mut ph_l = [0.0f64; 4];
    let mut ph_r = [0.0f64; 4];
    let weights = [0.35, 0.25, 0.22, 0.08];
    for i in 0..total {
        let step_l = (i / (RATE / 5)) % chords_l.len();
        let step_r = ((i + RATE / 10) / (RATE / 5)) % chords_r.len();
        let env_l = 0.6 + 0.4 * (std::f64::consts::TAU * 3.1 * i as f64 / RATE as f64).sin();
        let env_r = 0.6 + 0.4 * (std::f64::consts::TAU * 4.3 * i as f64 / RATE as f64).cos();
        let mut l = 0.0f64;
        let mut r = 0.0f64;
        for k in 0..4 {
            ph_l[k] = (ph_l[k] + std::f64::consts::TAU * chords_l[step_l][k] / RATE as f64)
                % std::f64::consts::TAU;
            ph_r[k] = (ph_r[k] + std::f64::consts::TAU * chords_r[step_r][k] / RATE as f64)
                % std::f64::consts::TAU;
            l += weights[k] * ph_l[k].sin();
            r += weights[k] * ph_r[k].sin();
        }
        pcm.push((l * env_l).clamp(-0.95, 0.95) as f32);
        pcm.push((r * env_r).clamp(-0.95, 0.95) as f32);
    }
    pcm
}

fn channel_rms_dbfs(interleaved: &[f32], start: usize, end: usize, ch: usize) -> f64 {
    let n = end.saturating_sub(start).max(1);
    let mut sum = 0.0f64;
    for i in start..end {
        let s = f64::from(interleaved[i * CHANNELS + ch]);
        sum += s * s;
    }
    10.0 * (sum / n as f64).max(1e-12).log10()
}

/// Plays `packets` through `PlayoutStream` with deterministic on-time arrivals and `lost` mask.
fn play_packets_with_events(
    packets: &[Vec<u8>],
    lost: &[bool],
    frame_samples: usize,
    config: PlayoutConfig,
) -> (Vec<f32>, Vec<FrameEvent>) {
    let mut stream = PlayoutStream::new(config).unwrap();
    let start = Instant::now();
    let total_samples = packets.len() * frame_samples;
    let frame_us = frame_samples as u64 * 1_000_000 / RATE as u64;
    let mut out = Vec::with_capacity(total_samples * CHANNELS);
    let mut events = Vec::new();
    let mut buf = vec![0.0f32; PULL * CHANNELS];
    let mut next_pkt = 0usize;
    let mut pulled = 0usize;
    let lead = Duration::from_millis(20);

    while pulled < total_samples {
        let now_us = pulled as u64 * 1_000_000 / RATE as u64;
        let now = start + Duration::from_micros(now_us);
        while next_pkt < packets.len() {
            let arrival_us = next_pkt as u64 * frame_us + 20_000;
            if arrival_us > now_us {
                break;
            }
            if !lost[next_pkt] {
                let pkt = Packet {
                    seq: 1_000 + next_pkt as u64,
                    timestamp: (next_pkt as u32).wrapping_mul(frame_samples as u32),
                    marker: false,
                    payload: &packets[next_pkt],
                };
                stream.insert(pkt, start + Duration::from_micros(arrival_us));
            }
            next_pkt += 1;
        }
        stream.pull(&mut buf, now + lead, now);
        while let Some(ev) = stream.next_event() {
            events.push(ev);
        }
        out.extend_from_slice(&buf);
        pulled += PULL;
    }
    (out, events)
}

fn play_packets(
    packets: &[Vec<u8>],
    lost: &[bool],
    frame_samples: usize,
    config: PlayoutConfig,
) -> Vec<f32> {
    play_packets_with_events(packets, lost, frame_samples, config).0
}

/// Decodes `packets` directly through raw `OpusDecoder`, calling `conceal` on lost frames.
/// Returns (interleaved_output, per_lost_frame_tail_dbfs: Vec<(frame_idx, [f64; 2])>).
fn raw_decode_with_loss(
    packets: &[Vec<u8>],
    lost: &[bool],
    frame_samples: usize,
) -> (Vec<f32>, Vec<(usize, [f64; 2])>) {
    let mut dec = OpusDecoder::new().unwrap();
    let mut out = Vec::with_capacity(packets.len() * frame_samples * CHANNELS);
    let mut frame_buf = vec![0.0f32; frame_samples * CHANNELS];
    let mut concealed_tails = Vec::new();
    for (idx, pkt) in packets.iter().enumerate() {
        if lost[idx] {
            dec.conceal(&mut frame_buf).unwrap();
            let l_db = channel_rms_dbfs(&frame_buf, frame_samples / 2, frame_samples, 0);
            let r_db = channel_rms_dbfs(&frame_buf, frame_samples / 2, frame_samples, 1);
            concealed_tails.push((idx, [l_db, r_db]));
        } else {
            dec.decode(pkt, &mut frame_buf).unwrap();
        }
        out.extend_from_slice(&frame_buf);
    }
    (out, concealed_tails)
}

#[test]
fn celt_explosion_guard_hard_zero_is_eliminated_by_pcm_fallback() {
    // 20 s of stereo music-like multi-tone audio encoded in CELT mode (128 kbps, 3% reported loss).
    let pcm = rich_stereo_music(20.0);
    let packets = encode_opus_audio(&pcm, 2, FRAME, 128_000, 3);
    let mut lost = vec![false; packets.len()];
    // Drop every 11th packet after the first second to exercise many independent CELT concealments.
    for i in (60..packets.len() - 5).step_by(11) {
        lost[i] = true;
    }

    // Confirm raw libopus CELT concealment actually hits hard-zero explosion-guard collapses here.
    let (_, raw_tails) = raw_decode_with_loss(&packets, &lost, FRAME);
    let raw_hard_zeros = raw_tails
        .iter()
        .flat_map(|(_, dbs)| *dbs)
        .filter(|db| *db < -80.0)
        .count();
    assert!(
        raw_hard_zeros >= 5,
        "expected raw libopus CELT PLC to reproduce explosion-guard zeros, got {raw_hard_zeros}"
    );

    // Now run the exact same packets and loss pattern through PlayoutStream.
    let no_loss = vec![false; packets.len()];
    let clean = play_packets(&packets, &no_loss, FRAME, PlayoutConfig::stream_audio());
    let lossy = play_packets(&packets, &lost, FRAME, PlayoutConfig::stream_audio());

    let n_win = clean.len().min(lossy.len()) / (WIN * CHANNELS);
    let mut worst_diff = 0.0f64;
    let mut dropouts_gt30 = 0usize;
    for w in 100..n_win - 5 {
        for ch in 0..CHANNELS {
            let c_db = channel_rms_dbfs(&clean, w * WIN, (w + 1) * WIN, ch);
            let l_db = channel_rms_dbfs(&lossy, w * WIN, (w + 1) * WIN, ch);
            if c_db > -45.0 {
                let diff = l_db - c_db;
                worst_diff = worst_diff.min(diff);
                if diff < -30.0 {
                    dropouts_gt30 += 1;
                }
            }
        }
    }
    assert_eq!(
        dropouts_gt30, 0,
        "expected 0 per-channel >30 dB dropouts after fallback, got {dropouts_gt30} (worst {worst_diff:.1} dB)"
    );
    assert!(
        worst_diff > -20.0,
        "expected worst per-channel dip > -20 dB, got {worst_diff:.1} dB"
    );
}

#[test]
fn one_ear_stereo_collapse_repairs_only_the_collapsed_channel() {
    let pcm = rich_stereo_music(20.0);
    let packets = encode_opus_audio(&pcm, 2, FRAME, 128_000, 3);

    // Locate a single lost frame where raw libopus CELT hits the explosion guard on ONLY ONE ear
    // while the other ear conceals healthily.
    let mut probe_lost = vec![false; packets.len()];
    for i in (60..packets.len() - 5).step_by(11) {
        probe_lost[i] = true;
    }
    let (_, raw_tails) = raw_decode_with_loss(&packets, &probe_lost, FRAME);
    let &(victim_frame, raw_db) = raw_tails
        .iter()
        .find(|(_, [l, r])| (*l < -80.0 && *r > -25.0) || (*r < -80.0 && *l > -25.0))
        .expect("expected at least one single-ear CELT explosion zero in stereo test signal");
    let collapsed_ch = usize::from(raw_db[1] < -80.0);
    let healthy_ch = 1 - collapsed_ch;

    // Lose ONLY that one frame so the decoder state before it is clean.
    let mut single_loss = vec![false; packets.len()];
    single_loss[victim_frame] = true;

    let (raw_out, single_tails) = raw_decode_with_loss(&packets, &single_loss, FRAME);
    let single_raw = single_tails[0].1;
    assert!(
        single_raw[collapsed_ch] < -80.0 && single_raw[healthy_ch] > -25.0,
        "single-loss check failed: {single_raw:?}"
    );

    let no_loss = vec![false; packets.len()];
    let clean = play_packets(&packets, &no_loss, FRAME, PlayoutConfig::stream_audio());
    let lossy = play_packets(&packets, &single_loss, FRAME, PlayoutConfig::stream_audio());

    // PlayoutStream starts with 40 ms buffering + 20 ms arrival offset = 60 ms (3 frames) before
    // frame 0 plays, so victim_frame plays around (victim_frame + 3) * FRAME.
    let start_sample = (victim_frame + 3) * FRAME;
    let collapsed_tail_db = channel_rms_dbfs(
        &lossy,
        start_sample + FRAME / 2,
        start_sample + FRAME,
        collapsed_ch,
    );
    let clean_tail_db = channel_rms_dbfs(
        &clean,
        start_sample + FRAME / 2,
        start_sample + FRAME,
        collapsed_ch,
    );
    assert!(
        collapsed_tail_db - clean_tail_db > -15.0,
        "collapsed channel was not repaired: clean={clean_tail_db:.1} dBFS, lossy={collapsed_tail_db:.1} dBFS"
    );

    // The healthy channel must remain untouched (bit-identical to raw libopus concealment for that frame).
    let raw_start = victim_frame * FRAME;
    let max_healthy_diff = (0..FRAME)
        .map(|i| {
            (lossy[(start_sample + i) * CHANNELS + healthy_ch]
                - raw_out[(raw_start + i) * CHANNELS + healthy_ch])
                .abs()
        })
        .fold(0.0f32, f32::max);
    assert!(
        max_healthy_diff < 1e-5,
        "healthy channel was modified by fallback on the other ear: max diff {max_healthy_diff}"
    );
}

#[test]
fn consecutive_lost_frames_decay_smoothly_across_bursts_and_fade_after_limit() {
    let pcm = rich_stereo_music(12.0);
    for &(label, loss_perc) in &[("CELT", 3), ("Hybrid", 10)] {
        let packets = encode_opus_audio(&pcm, 2, FRAME, 128_000, loss_perc);
        let no_loss = vec![false; packets.len()];
        let clean = play_packets(&packets, &no_loss, FRAME, PlayoutConfig::stream_audio());

        // Inject burst-2 (40 ms) at frame 100, burst-3 (60 ms) at frame 200, and a 200 ms outage
        // (10 frames, past conceal_fade_after_ms = 100 ms) at frame 350.
        let mut lost = vec![false; packets.len()];
        lost[100..102].fill(true);
        lost[200..203].fill(true);
        lost[350..360].fill(true);
        let lossy = play_packets(&packets, &lost, FRAME, PlayoutConfig::stream_audio());

        // Verify neither burst-2 nor burst-3 suffers a >30 dB dropout on either channel.
        for &(burst_label, first_frame, burst_frames) in
            &[("burst-2", 100usize, 2usize), ("burst-3", 200, 3)]
        {
            let w0 = (first_frame + 3) * 2;
            let w1 = w0 + burst_frames * 2 + 2;
            for w in w0..w1 {
                for ch in 0..CHANNELS {
                    let c_db = channel_rms_dbfs(&clean, w * WIN, (w + 1) * WIN, ch);
                    let l_db = channel_rms_dbfs(&lossy, w * WIN, (w + 1) * WIN, ch);
                    if c_db > -45.0 {
                        assert!(
                            l_db - c_db > -30.0,
                            "{label} {burst_label} ch{ch} w={w}: clean={c_db:.1}, lossy={l_db:.1}"
                        );
                    }
                }
            }
        }

        // Verify the 200 ms outage fades out to silence past conceal_fade_after_ms (100 ms).
        let outage_start = (350 + 3) * FRAME;
        let late_outage_db_l = channel_rms_dbfs(
            &lossy,
            outage_start + 7 * FRAME,
            outage_start + 8 * FRAME,
            0,
        );
        let late_outage_db_r = channel_rms_dbfs(
            &lossy,
            outage_start + 7 * FRAME,
            outage_start + 8 * FRAME,
            1,
        );
        assert!(
            late_outage_db_l < -80.0 && late_outage_db_r < -80.0,
            "{label} 200 ms outage did not fade to silence: L={late_outage_db_l:.1}, R={late_outage_db_r:.1}"
        );
    }
}

#[test]
fn genuine_silence_and_quiet_pauses_stay_silent_under_packet_loss() {
    // 6 s: 0..2 s music, 2..4 s genuine silence, 4..6 s music.
    let mut pcm = rich_stereo_music(6.0);
    for s in &mut pcm[2 * RATE * CHANNELS..4 * RATE * CHANNELS] {
        *s = 0.0;
    }
    let packets = encode_opus_audio(&pcm, 2, FRAME, 128_000, 3);

    // Lose packets throughout the silent pause (frames 105..195, well inside 2..4 s).
    let mut lost = vec![false; packets.len()];
    for f in (108..190).step_by(5) {
        lost[f] = true;
        lost[f + 1] = true;
    }
    let lossy = play_packets(&packets, &lost, FRAME, PlayoutConfig::stream_audio());

    // Measure the middle of the silent pause (2.3 s .. 3.8 s in output timeline).
    let s0 = (2.3 * RATE as f64) as usize;
    let s1 = (3.8 * RATE as f64) as usize;
    let l_db = channel_rms_dbfs(&lossy, s0, s1, 0);
    let r_db = channel_rms_dbfs(&lossy, s0, s1, 1);
    assert!(
        l_db < -60.0 && r_db < -60.0,
        "genuine silence must stay silent under packet loss: L={l_db:.1} dBFS, R={r_db:.1} dBFS"
    );
}

#[test]
fn merge_crossfade_avoids_mdct_zero_overlap_notch_and_boundary_clicks() {
    let pcm = rich_stereo_music(20.0);
    let packets = encode_opus_audio(&pcm, 2, FRAME, 128_000, 3);

    // Find a lost frame where raw libopus CELT hits the explosion guard so the next decoded frame
    // suffers a zeroed 2.5 ms MDCT overlap notch.
    let mut probe_lost = vec![false; packets.len()];
    for i in (60..packets.len() - 5).step_by(11) {
        probe_lost[i] = true;
    }
    let (_, raw_tails) = raw_decode_with_loss(&packets, &probe_lost, FRAME);
    let &(victim_frame, raw_db) = raw_tails
        .iter()
        .find(|(_, [l, r])| *l < -80.0 || *r < -80.0)
        .expect("expected a CELT explosion zero");
    let ch = usize::from(raw_db[1] < -80.0);

    let mut single_loss = vec![false; packets.len()];
    single_loss[victim_frame] = true;

    let (raw_out, _) = raw_decode_with_loss(&packets, &single_loss, FRAME);
    let no_loss = vec![false; packets.len()];
    let (clean, _) =
        play_packets_with_events(&packets, &no_loss, FRAME, PlayoutConfig::stream_audio());
    let (lossy, events) =
        play_packets_with_events(&packets, &single_loss, FRAME, PlayoutConfig::stream_audio());

    // Exact start position of the real decoded packet immediately following the concealed frame.
    let rec_ts = ((victim_frame + 1) * FRAME) as i64;
    let rec_ev = events
        .iter()
        .find(|e| e.kind == FrameKind::Decoded && e.timestamp == Some(rec_ts))
        .expect("expected Decoded event for recovery frame");
    let raw_rec = (victim_frame + 1) * FRAME;
    let stream_rec = rec_ev.position as usize;

    // In raw libopus CELT recovery after an explosion-guard zero, the first 1 ms (48 samples)
    // sits at the bottom of the zeroed 2.5 ms MDCT overlap window; Merge crossfades from the
    // extrapolated fallback tail so that notch is filled smoothly.
    let raw_notch_db = channel_rms_dbfs(&raw_out, raw_rec, raw_rec + 48, ch);
    let merged_db = channel_rms_dbfs(&lossy, stream_rec, stream_rec + 48, ch);
    let clean_db = channel_rms_dbfs(&clean, stream_rec, stream_rec + 48, ch);

    assert!(
        merged_db > raw_notch_db + 6.0,
        "expected Merge to fill the zeroed MDCT overlap notch: raw={raw_notch_db:.1} dBFS, merged={merged_db:.1} dBFS, clean={clean_db:.1} dBFS"
    );
    assert!(
        merged_db - clean_db > -12.0,
        "expected merged recovery start to stay near clean level: merged={merged_db:.1}, clean={clean_db:.1}"
    );

    // Check seam continuity: the sample step right across the lost -> recovered boundary must not
    // exceed the clean signal's local peak step by a large click margin.
    let seam_step =
        (lossy[stream_rec * CHANNELS + ch] - lossy[(stream_rec - 1) * CHANNELS + ch]).abs();
    let local_peak = (stream_rec - 240..stream_rec + 240)
        .map(|i| clean[i * CHANNELS + ch].abs())
        .fold(0.0f32, f32::max);
    assert!(
        seam_step < local_peak.max(0.05) * 0.75,
        "boundary click at lost->recovered seam: step={seam_step:.4}, local_peak={local_peak:.4}"
    );
}

#[test]
fn ten_ms_frames_and_mono_streams_work_without_panics_or_dropouts() {
    // 10 ms stereo frames (480 samples).
    let pcm_stereo = rich_stereo_music(10.0);
    let packets_10ms = encode_opus_audio(&pcm_stereo, 2, 480, 128_000, 3);
    let mut lost_10ms = vec![false; packets_10ms.len()];
    for i in (120..packets_10ms.len() - 5).step_by(17) {
        lost_10ms[i] = true;
    }
    let clean_10ms = play_packets(
        &packets_10ms,
        &vec![false; packets_10ms.len()],
        480,
        PlayoutConfig::stream_audio(),
    );
    let lossy_10ms = play_packets(
        &packets_10ms,
        &lost_10ms,
        480,
        PlayoutConfig::stream_audio(),
    );
    let n_win = clean_10ms.len().min(lossy_10ms.len()) / (WIN * CHANNELS);
    for w in 100..n_win - 5 {
        for ch in 0..CHANNELS {
            let c_db = channel_rms_dbfs(&clean_10ms, w * WIN, (w + 1) * WIN, ch);
            let l_db = channel_rms_dbfs(&lossy_10ms, w * WIN, (w + 1) * WIN, ch);
            if c_db > -45.0 {
                assert!(
                    l_db - c_db > -30.0,
                    "10 ms stereo ch{ch} w={w}: clean={c_db:.1}, lossy={l_db:.1}"
                );
            }
        }
    }

    // 20 ms mono stream (1 channel encoded, decoded to identical stereo L/R).
    let pcm_mono: Vec<f32> = pcm_stereo.as_chunks::<2>().0.iter().map(|p| p[0]).collect();
    let packets_mono = encode_opus_audio(&pcm_mono, 1, FRAME, 64_000, 3);
    let mut lost_mono = vec![false; packets_mono.len()];
    for i in (60..packets_mono.len() - 5).step_by(11) {
        lost_mono[i] = true;
    }
    let lossy_mono = play_packets(
        &packets_mono,
        &lost_mono,
        FRAME,
        PlayoutConfig::stream_audio(),
    );
    assert!(
        lossy_mono
            .as_chunks::<2>()
            .0
            .iter()
            .all(|pair| (pair[0] - pair[1]).abs() < 1e-6),
        "mono stream must preserve identical L and R samples across fallback and merge"
    );
}
