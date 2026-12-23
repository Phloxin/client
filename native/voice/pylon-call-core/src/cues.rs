// The call client's sounds: which clip each `Cue` plays. The clips are WAV files built into the
// program (`assets/cues`, made as `convert.sh` there says) and read once, at the start, into what
// the output's audio thread plays. Of a file nothing is known here but its name: any WAV of the
// output's own form (48 kHz, 16 bit, mono) under it plays.

use pylon_call_api::Cue;
use pylon_voice_audio::cue::CueClip;

const SAMPLE_RATE: u32 = 48_000;

/// Every cue, in the order the enum has them.
const CUES: [Cue; 18] = [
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
    ($name:literal) => {
        include_bytes!(concat!("../assets/cues/", $name, ".wav"))
    };
}

fn file(cue: Cue) -> &'static [u8] {
    match cue {
        Cue::ChannelSwitched => clip!("channel_switched"),
        Cue::TakenOut => clip!("taken_out"),
        Cue::SomeoneJoined => clip!("someone_joined"),
        Cue::SomeoneLeft => clip!("someone_left"),
        Cue::MicMuted => clip!("mic_muted"),
        Cue::MicUnmuted => clip!("mic_unmuted"),
        Cue::SoundMuted => clip!("sound_muted"),
        Cue::SoundUnmuted => clip!("sound_unmuted"),
        Cue::StreamStarted => clip!("stream_started"),
        Cue::StreamStopped => clip!("stream_stopped"),
        Cue::IncomingCall => clip!("incoming_call"),
        Cue::MissedCall => clip!("missed_call"),
        Cue::TalkingWhileMuted => clip!("talking_while_muted"),
        Cue::Gagged => clip!("gagged"),
        Cue::Ungagged => clip!("ungagged"),
        Cue::Connected => clip!("connected"),
        Cue::Disconnected => clip!("disconnected"),
        Cue::ConnectionLost => clip!("connection_lost"),
    }
}

/// Every cue's clip, read. A clone shares the samples: the audio thread knows a clip playing
/// already by its being the same one, so the whole program plays from one `load`.
#[derive(Clone)]
pub struct CueClips([CueClip; CUES.len()]);

impl CueClips {
    /// Reads the clips built in. An error names the clip that is no WAV as wanted.
    pub fn load() -> Result<CueClips, String> {
        let mut clips = Vec::with_capacity(CUES.len());
        for cue in CUES {
            clips.push(
                read_wav(file(cue)).map_err(|error| format!("the clip of {cue:?}: {error}"))?,
            );
        }
        clips
            .try_into()
            .map(CueClips)
            .map_err(|_| "not a clip for each cue".to_string())
    }

    /// What to give `VoiceAudio::play_cue`.
    pub fn get(&self, cue: Cue) -> CueClip {
        self.0[cue as usize].clone()
    }
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// The samples of a WAV file of 48 kHz, 16 bit, mono PCM, or why it is none. Chunks other than its
/// format and its samples are passed over.
fn read_wav(bytes: &[u8]) -> Result<CueClip, String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut rest = &bytes[12..];
    let mut format_seen = false;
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
                if rate != SAMPLE_RATE {
                    return Err(format!("{rate} Hz, not {SAMPLE_RATE}"));
                }
                if bits != 16 {
                    return Err(format!("{bits} bit, not 16"));
                }
                format_seen = true;
            }
            b"data" => {
                if !format_seen {
                    return Err("its samples come before their format".into());
                }
                if size == 0 || !size.is_multiple_of(2) {
                    return Err(format!("{size} bytes of samples"));
                }
                return Ok(chunk
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|sample| f32::from(i16::from_le_bytes(*sample)) / 32_768.0)
                    .collect());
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
            let file = file(cue);
            bytes += file.len();
            // `convert.sh` writes the format and the samples and nothing else: 44 bytes and two
            // for each sample. Another tool's file may hold more.
            assert!(clip.len() * 2 + 44 <= file.len(), "{cue:?}");
            let seconds = clip.len() as f64 / f64::from(SAMPLE_RATE);
            let peak = clip.iter().fold(0f32, |peak, s| peak.max(s.abs()));
            println!(
                "{cue:?}: {} bytes, {} samples, {seconds:.3} s, peak {peak:.3}",
                file.len(),
                clip.len()
            );
            assert!((0.05..5.0).contains(&seconds), "{cue:?}: {seconds} s");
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
