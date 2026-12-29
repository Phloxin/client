// The client's sounds: which clip each `Cue` plays. The clips of both sound packs are WAV files
// built into the program (`assets/cues`, made as `convert.sh` there says). They are at half the
// output's rate, for their size, and each is brought to the output's rate when it is first asked
// for. Of a file nothing is known here but its name: any WAV of 24 or 48 kHz, 16 bit, mono under it
// plays.

use std::{
    f64::consts::PI,
    sync::{Arc, Mutex, MutexGuard},
};

use pylon_call_api::{Cue, SoundPack};
use pylon_voice_audio::cue::CueClip;

/// What the output plays at.
const SAMPLE_RATE: u32 = 48_000;
/// What the clips built in are at, for their size.
const FILE_RATE: u32 = SAMPLE_RATE / 2;

/// Every cue, in the order the enum has them.
const CUES: [Cue; 43] = [
    Cue::ChannelSwitched,
    Cue::TakenOut,
    Cue::SomeoneJoined,
    Cue::SomeoneLeft,
    Cue::MicMuted,
    Cue::MicUnmuted,
    Cue::SoundMuted,
    Cue::SoundUnmuted,
    Cue::StreamStarted,
    Cue::StreamStopped,
    Cue::IncomingCall,
    Cue::MissedCall,
    Cue::TalkingWhileMuted,
    Cue::Gagged,
    Cue::Ungagged,
    Cue::Connected,
    Cue::Disconnected,
    Cue::ConnectionLost,
    Cue::MessageReceived,
    Cue::MessageSent,
    Cue::Poked,
    Cue::AwayOn,
    Cue::AwayOff,
    Cue::ChannelCreated,
    Cue::ChannelEdited,
    Cue::ChannelDeleted,
    Cue::YourChannelEdited,
    Cue::YouKickedServer,
    Cue::YouWereBanned,
    Cue::SomeoneKickedChannel,
    Cue::SomeoneKickedServer,
    Cue::SomeoneBanned,
    Cue::Error,
    Cue::InsufficientPermissions,
    Cue::ChannelMoved,
    Cue::ActivityCardDeal,
    Cue::ActivityCardSlide,
    Cue::ActivityCardShuffle,
    Cue::ActivityCardPlace,
    Cue::YouWereMoved,
    Cue::SomeoneMovedIn,
    Cue::SomeoneMovedOut,
    Cue::SomeoneConnectionLost,
];

/// The clips are found by the cue's place in the enum.
const _: () = {
    let mut at = 0;
    while at < CUES.len() {
        assert!(CUES[at] as usize == at);
        at += 1;
    }
};

macro_rules! clip {
    ($pack:ident, $name:literal) => {
        match $pack {
            SoundPack::Default => {
                include_bytes!(concat!("../assets/cues/default/", $name, ".wav")).as_slice()
            }
            SoundPack::TeamSpeakTts => {
                include_bytes!(concat!("../assets/cues/tts/", $name, ".wav")).as_slice()
            }
        }
    };
}

/// The WAV built in. An incoming call plays the sound of a message, a missed one that of a poke.
fn built_in(pack: SoundPack, cue: Cue) -> &'static [u8] {
    match cue {
        Cue::ChannelSwitched => clip!(pack, "channel_switched"),
        Cue::TakenOut => clip!(pack, "taken_out"),
        Cue::SomeoneJoined => clip!(pack, "someone_joined"),
        Cue::SomeoneLeft => clip!(pack, "someone_left"),
        Cue::MicMuted => clip!(pack, "mic_muted"),
        Cue::MicUnmuted => clip!(pack, "mic_unmuted"),
        Cue::SoundMuted => clip!(pack, "sound_muted"),
        Cue::SoundUnmuted => clip!(pack, "sound_unmuted"),
        Cue::StreamStarted => clip!(pack, "stream_started"),
        Cue::StreamStopped => clip!(pack, "stream_stopped"),
        Cue::IncomingCall | Cue::MessageReceived => clip!(pack, "message_received"),
        Cue::MissedCall | Cue::Poked => clip!(pack, "poked"),
        Cue::TalkingWhileMuted => clip!(pack, "talking_while_muted"),
        Cue::Gagged => clip!(pack, "gagged"),
        Cue::Ungagged => clip!(pack, "ungagged"),
        Cue::Connected => clip!(pack, "connected"),
        Cue::Disconnected => clip!(pack, "disconnected"),
        Cue::ConnectionLost => clip!(pack, "connection_lost"),
        Cue::MessageSent => clip!(pack, "message_sent"),
        Cue::AwayOn => clip!(pack, "away_on"),
        Cue::AwayOff => clip!(pack, "away_off"),
        Cue::ChannelCreated => clip!(pack, "channel_created"),
        Cue::ChannelEdited => clip!(pack, "channel_edited"),
        Cue::ChannelDeleted => clip!(pack, "channel_deleted"),
        Cue::YourChannelEdited => clip!(pack, "your_channel_edited"),
        Cue::YouKickedServer => clip!(pack, "you_kicked_server"),
        Cue::YouWereBanned => clip!(pack, "you_were_banned"),
        Cue::SomeoneKickedChannel => clip!(pack, "someone_kicked_channel"),
        Cue::SomeoneKickedServer => clip!(pack, "someone_kicked_server"),
        Cue::SomeoneBanned => clip!(pack, "someone_banned"),
        Cue::Error => clip!(pack, "error"),
        Cue::InsufficientPermissions => clip!(pack, "insufficient_permissions"),
        Cue::ChannelMoved => clip!(pack, "channel_moved"),
        Cue::ActivityCardDeal => clip!(pack, "activity_card_deal"),
        Cue::ActivityCardSlide => clip!(pack, "activity_card_slide"),
        Cue::ActivityCardShuffle => clip!(pack, "activity_card_shuffle"),
        Cue::ActivityCardPlace => clip!(pack, "activity_card_place"),
        Cue::YouWereMoved => clip!(pack, "you_were_moved"),
        Cue::SomeoneMovedIn => clip!(pack, "someone_moved_in"),
        Cue::SomeoneMovedOut => clip!(pack, "someone_moved_out"),
        Cue::SomeoneConnectionLost => clip!(pack, "someone_connection_lost"),
    }
}

/// The clips of the pack in use. A clone is the same set: the audio thread knows a clip playing
/// already by its being the same one, so the whole program plays from one `load`, and a pack
/// switched on one clone is switched on all, a call's too.
#[derive(Clone)]
pub struct CueClips(Arc<Mutex<Clips>>);

struct Clips {
    pack: SoundPack,
    /// By the cue's place in the enum; `None` until it is first asked for.
    made: [Option<CueClip>; CUES.len()],
    /// What was asked for, and of which pack.
    #[cfg(test)]
    asked: Vec<(SoundPack, Cue)>,
}

impl CueClips {
    /// `load_pack` of the pack a new settings file names.
    pub fn load() -> Result<CueClips, String> {
        Self::load_pack(SoundPack::default())
    }

    /// The pack's clips. An error names the clip that is no WAV as wanted.
    pub fn load_pack(pack: SoundPack) -> Result<CueClips, String> {
        check(pack)?;
        Ok(CueClips(Arc::new(Mutex::new(Clips {
            pack,
            made: [const { None }; CUES.len()],
            #[cfg(test)]
            asked: Vec::new(),
        }))))
    }

    /// Plays from `pack` from the next `get` on, in every clone. A clip playing is not cut. An error
    /// leaves the pack as it was.
    pub fn switch_pack(&self, pack: SoundPack) -> Result<(), String> {
        if self.clips().pack == pack {
            return Ok(());
        }
        check(pack)?;
        let mut clips = self.clips();
        clips.pack = pack;
        clips.made = [const { None }; CUES.len()];
        Ok(())
    }

    /// What to give `VoiceAudio::play_cue`.
    pub fn get(&self, cue: Cue) -> CueClip {
        let mut clips = self.clips();
        let pack = clips.pack;
        #[cfg(test)]
        clips.asked.push((pack, cue));
        clips.made[cue as usize]
            .get_or_insert_with(|| {
                read_wav(built_in(pack, cue)).expect("the pack was checked when it was chosen")
            })
            .clone()
    }

    fn clips(&self) -> MutexGuard<'_, Clips> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn asked(&self) -> Vec<(SoundPack, Cue)> {
        self.clips().asked.clone()
    }
}

fn check(pack: SoundPack) -> Result<(), String> {
    for cue in CUES {
        read_samples(built_in(pack, cue))
            .map_err(|error| format!("the clip of {cue:?} in {pack:?}: {error}"))?;
    }
    Ok(())
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// How many samples on each side a sample put between two is made of.
const REACH: usize = 24;
/// The shape of the Kaiser window: images are held some 80 dB down.
const KAISER_BETA: f64 = 8.0;

/// The same sound at twice the rate. This is a half-band low-pass, a sinc under a Kaiser window, of
/// 95 taps at the higher rate. Every second tap but the middle one is 0, so each sample stays as
/// it is, and after it comes the one half way to the next, made of the `REACH` samples on each side.
/// Before the first sample and after the last it is silent.
fn twice_the_rate(samples: &[f32]) -> Vec<f32> {
    let mut weights: [f64; REACH] = std::array::from_fn(|at| {
        let away = at as f64 + 0.5;
        let sinc = (PI * away).sin() / (PI * away);
        let edge = away / REACH as f64;
        sinc * bessel_i0(KAISER_BETA * (1.0 - edge * edge).sqrt()) / bessel_i0(KAISER_BETA)
    });
    // Both sides together let a constant through as it is.
    let sum = 2.0 * weights.iter().sum::<f64>();
    weights.iter_mut().for_each(|weight| *weight /= sum);

    let sample = |at: Option<usize>| {
        at.and_then(|at| samples.get(at))
            .map_or(0.0, |s| f64::from(*s))
    };
    let mut doubled = Vec::with_capacity(2 * samples.len());
    for (at, own) in samples.iter().enumerate() {
        let between: f64 = weights
            .iter()
            .enumerate()
            .map(|(away, weight)| {
                weight * (sample(at.checked_sub(away)) + sample(Some(at + 1 + away)))
            })
            .sum();
        doubled.push(*own);
        doubled.push(between.clamp(-1.0, 1.0) as f32);
    }
    doubled
}

/// The modified Bessel function of the first kind and order 0, which the window is made of.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for n in 1..40 {
        term *= (x / (2.0 * f64::from(n))).powi(2);
        sum += term;
    }
    sum
}

/// A WAV file's clip at the output's rate, or why it is none.
fn read_wav(bytes: &[u8]) -> Result<CueClip, String> {
    let (rate, samples) = read_samples(bytes)?;
    Ok(if rate == FILE_RATE {
        twice_the_rate(&samples).into()
    } else {
        samples.into()
    })
}

/// The rate and the samples of a WAV file of 16 bit, mono PCM at the output's rate or at half of it,
/// or why it is none. Chunks other than its format and its samples are passed over.
fn read_samples(bytes: &[u8]) -> Result<(u32, Vec<f32>), String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut rest = &bytes[12..];
    let mut rate_seen = None;
    while rest.len() >= 8 {
        let (header, body) = rest.split_at(8);
        let size = u32_at(header, 4) as usize;
        let Some(chunk) = body.get(..size) else {
            return Err(format!(
                "ends within its {:?} chunk",
                String::from_utf8_lossy(&header[..4])
            ));
        };
        match &header[..4] {
            b"fmt " => {
                if size < 16 {
                    return Err(format!("a format of {size} bytes"));
                }
                let (format, channels) = (u16_at(chunk, 0), u16_at(chunk, 2));
                let (rate, bits) = (u32_at(chunk, 4), u16_at(chunk, 14));
                if format != 1 {
                    return Err(format!("format {format}, not PCM (1)"));
                }
                if channels != 1 {
                    return Err(format!("{channels} channels, not one"));
                }
                if rate != SAMPLE_RATE && rate != FILE_RATE {
                    return Err(format!("{rate} Hz, not {SAMPLE_RATE}"));
                }
                if bits != 16 {
                    return Err(format!("{bits} bit, not 16"));
                }
                rate_seen = Some(rate);
            }
            b"data" => {
                let Some(rate) = rate_seen else {
                    return Err("its samples come before their format".into());
                };
                if size == 0 || !size.is_multiple_of(2) {
                    return Err(format!("{size} bytes of samples"));
                }
                let samples = chunk
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32_768.0)
                    .collect();
                return Ok((rate, samples));
            }
            _ => {}
        }
        // A chunk of an odd size is followed by one byte of padding.
        rest = body.get(size + size % 2..).unwrap_or(&[]);
    }
    Err("no samples".into())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut chunk = id.to_vec();
        chunk.extend((body.len() as u32).to_le_bytes());
        chunk.extend(body);
        if body.len() % 2 == 1 {
            chunk.push(0);
        }
        chunk
    }

    fn format(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend(tag.to_le_bytes());
        body.extend(channels.to_le_bytes());
        body.extend(rate.to_le_bytes());
        body.extend((rate * u32::from(channels) * u32::from(bits) / 8).to_le_bytes());
        body.extend((channels * bits / 8).to_le_bytes());
        body.extend(bits.to_le_bytes());
        chunk(b"fmt ", &body)
    }

    fn wav(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut body = b"WAVE".to_vec();
        chunks.iter().for_each(|chunk| body.extend(chunk));
        chunk(b"RIFF", &body)
    }

    fn refused(bytes: &[u8]) -> String {
        read_wav(bytes).unwrap_err()
    }

    #[test]
    fn every_cue_has_a_clip_of_its_own_as_long_as_its_file_says() {
        let clips = CueClips::load().unwrap();
        let mut bytes = 0;
        for cue in CUES {
            let clip = clips.get(cue);
            let file = built_in(SoundPack::default(), cue);
            bytes += file.len();
            // `convert.sh` writes the format and the samples and nothing else: 44 bytes and two
            // for each sample. The clip has two samples for each of the file's.
            assert_eq!(clip.len(), file.len() - 44, "{cue:?}");
            let seconds = clip.len() as f64 / f64::from(SAMPLE_RATE);
            let peak = clip.iter().fold(0f32, |peak, s| peak.max(s.abs()));
            println!(
                "{cue:?}: {} bytes, {} samples, {seconds:.3} s, peak {peak:.3}",
                file.len(),
                clip.len()
            );
            assert!((0.04..5.0).contains(&seconds), "{cue:?}: {seconds} s");
            assert!(peak > 0.01 && peak <= 1.0, "{cue:?}: peak {peak}");
            for other in CUES {
                assert_eq!(
                    Arc::ptr_eq(&clip, &clips.get(other)),
                    cue == other,
                    "{cue:?} and {other:?}"
                );
            }
        }
        println!("{bytes} bytes in all");
    }

    #[test]
    fn a_wav_reads_as_its_samples_whatever_other_chunks_stand_around_them() {
        let samples: Vec<u8> = [0i16, 16_384, -32_768, 32_767]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect();
        let file = wav(&[
            chunk(b"LIST", b"odd"),
            format(1, 1, 48_000, 16),
            chunk(b"fact", &[0; 4]),
            chunk(b"data", &samples),
            chunk(b"LIST", b"after"),
        ]);
        let clip = read_wav(&file).unwrap();
        assert_eq!(clip[..], [0.0, 0.5, -1.0, 32_767.0 / 32_768.0]);
    }

    #[test]
    fn a_wav_of_another_rate_width_channel_count_or_format_is_refused_saying_which() {
        let data = chunk(b"data", &[0; 12]);
        let of = |tag, channels, rate, bits| {
            refused(&wav(&[format(tag, channels, rate, bits), data.clone()]))
        };
        assert_eq!(of(1, 1, 44_100, 16), "44100 Hz, not 48000");
        assert_eq!(of(1, 2, 48_000, 16), "2 channels, not one");
        assert_eq!(of(1, 1, 48_000, 24), "24 bit, not 16");
        assert_eq!(of(3, 1, 48_000, 32), "format 3, not PCM (1)");
    }

    #[test]
    fn a_file_that_is_no_wav_or_ends_early_is_refused_saying_so() {
        let fmt = format(1, 1, 48_000, 16);
        assert_eq!(refused(b""), "not a WAV file");
        assert_eq!(refused(b"ID3\x04 an MP3 in truth"), "not a WAV file");
        assert_eq!(refused(&wav(std::slice::from_ref(&fmt))), "no samples");
        let whole = wav(&[fmt.clone(), chunk(b"data", &[0; 12])]);
        assert_eq!(
            refused(&whole[..whole.len() - 1]),
            "ends within its \"data\" chunk"
        );
        assert_eq!(
            refused(&wav(&[chunk(b"data", &[0; 12]), fmt.clone()])),
            "its samples come before their format"
        );
        assert_eq!(
            refused(&wav(&[fmt.clone(), chunk(b"data", &[0; 3])])),
            "3 bytes of samples"
        );
        assert_eq!(
            refused(&wav(&[fmt, chunk(b"data", &[])])),
            "0 bytes of samples"
        );
        assert_eq!(
            refused(&wav(&[chunk(b"fmt ", &[1, 0, 1, 0])])),
            "a format of 4 bytes"
        );
    }
}

#[cfg(test)]
mod pack_tests {
    use std::collections::BTreeMap;

    use super::*;

    const PACKS: [SoundPack; 2] = [SoundPack::Default, SoundPack::TeamSpeakTts];

    #[test]
    fn every_clip_built_in_is_24_khz_16_bit_mono_and_both_packs_together_are_under_4_mb() {
        // Two cues may play one file, which is in the program once.
        let mut files = BTreeMap::new();
        for pack in PACKS {
            for cue in CUES {
                let file = built_in(pack, cue);
                // It reads nothing but 16 bit and mono.
                let (rate, samples) = read_samples(file)
                    .unwrap_or_else(|error| panic!("{cue:?} in {pack:?}: {error}"));
                assert_eq!(rate, 24_000, "{cue:?} in {pack:?}");
                assert_eq!(44 + 2 * samples.len(), file.len(), "{cue:?} in {pack:?}");
                files.insert(file.as_ptr(), file.len());
            }
        }
        let bytes: usize = files.values().sum();
        println!("{} files, {bytes} bytes", files.len());
        assert!(bytes < 4_000_000, "{bytes} bytes");
    }

    #[test]
    fn a_pack_switched_on_one_clone_is_what_every_clone_plays_next() {
        let clips = CueClips::load().unwrap();
        let elsewhere = clips.clone();
        let default = elsewhere.get(Cue::Connected);
        clips.switch_pack(SoundPack::TeamSpeakTts).unwrap();
        for cue in CUES {
            let clip = elsewhere.get(cue);
            assert_eq!(
                clip.len(),
                built_in(SoundPack::TeamSpeakTts, cue).len() - 44,
                "{cue:?}"
            );
            assert!(Arc::ptr_eq(&clip, &clips.get(cue)), "{cue:?}");
            let peak = clip.iter().fold(0f32, |peak, s| peak.max(s.abs()));
            assert!(peak > 0.01 && peak <= 1.0, "{cue:?}: {peak}");
        }
        assert_ne!(elsewhere.get(Cue::Connected), default);
        clips.switch_pack(SoundPack::Default).unwrap();
        assert_eq!(elsewhere.get(Cue::Connected), default);
    }

    /// The amplitude of what `samples` holds at `hz`, of which they hold whole periods.
    fn amplitude(samples: &[f32], hz: f64) -> f64 {
        let turn = 2.0 * PI * hz / f64::from(SAMPLE_RATE);
        let (sin, cos) = samples
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(sin, cos), (at, s)| {
                let (now_sin, now_cos) = (turn * at as f64).sin_cos();
                (sin + f64::from(*s) * now_sin, cos + f64::from(*s) * now_cos)
            });
        2.0 * f64::hypot(sin, cos) / samples.len() as f64
    }

    #[test]
    fn a_tone_keeps_its_level_at_twice_the_rate_and_leaves_no_image_above_12_khz() {
        for hz in [1_000.0, 10_000.0] {
            let given: Vec<f32> = (0..3_000)
                .map(|at| (2.0 * PI * hz * f64::from(at) / 24_000.0).sin() as f32 * 0.5)
                .collect();
            let doubled = twice_the_rate(&given);
            assert_eq!(doubled.len(), 6_000);
            // A tenth of a second from the middle: away from the ends, where it is made partly of
            // the silence around it, and whole periods of every multiple of 10 Hz.
            let steady = &doubled[600..5_400];
            let level = 20.0 * (amplitude(steady, hz) / 0.5).log10();
            let (image, at) = (1_201..2_400)
                .map(|tens| 10.0 * f64::from(tens))
                .map(|hz| (amplitude(steady, hz), hz))
                .fold(
                    (0.0, 0.0),
                    |most, one| if one.0 > most.0 { one } else { most },
                );
            let image = 20.0 * (image / amplitude(steady, hz)).log10();
            println!("{hz} Hz: {level:+.4} dB, highest image {image:.1} dB at {at} Hz");
            assert!(level.abs() < 0.1, "{hz} Hz: {level} dB");
            assert!(image < -60.0, "{hz} Hz: {image} dB at {at} Hz");
        }
        assert!(twice_the_rate(&[]).is_empty());
    }
}
