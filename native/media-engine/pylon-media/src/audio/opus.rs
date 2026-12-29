// libopus's encoder (standalone, no FFmpeg) for the share's 48 kHz stereo audio.

use std::{
    ffi::{CStr, c_int},
    ptr::NonNull,
};

use opusic_sys as sys;

use super::{CHANNELS, SAMPLE_RATE};

/// Encoder effort: well under 1 % of a core for 48 kHz stereo.
const COMPLEXITY: c_int = 6;
/// Room for one packet: libopus makes at most 1275 bytes for one frame.
const MAX_PACKET: usize = 1500;

/// The text of a libopus error code.
fn error_text(code: c_int) -> String {
    // SAFETY: libopus returns a static string for any code.
    let text = unsafe { CStr::from_ptr(sys::opus_strerror(code)) };
    format!("{} ({code})", text.to_string_lossy())
}

/// The libopus this build links, as it names itself (`libopus 1.5.2`).
pub(crate) fn version() -> String {
    // SAFETY: a static string.
    unsafe { CStr::from_ptr(sys::opus_get_version_string()) }.to_string_lossy().into_owned()
}

/// An Opus encoder for music and game audio: the AUDIO application, in-band FEC on, DTX off (a
/// packet every frame, for lip sync and the SFU's score), the signal type left to libopus.
pub(crate) struct OpusEncoder {
    raw: NonNull<sys::OpusEncoder>,
    frame_samples: usize,
    loss_perc: u8,
    /// Where libopus writes each packet before it is copied out at its size.
    scratch: Box<[u8; MAX_PACKET]>,
}

// SAFETY: the encoder's state is memory it alone owns, used through `&mut self` only.
unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    /// Frames of `frame_samples` per channel (480 or 960) at `bitrate`, protected against
    /// `loss_perc` percent packet loss.
    pub(crate) fn new(bitrate: u32, frame_samples: u32, loss_perc: u8) -> Result<Self, String> {
        let mut error: c_int = 0;
        // SAFETY: libopus allocates the state; `error` is written.
        let raw = unsafe { sys::opus_encoder_create(SAMPLE_RATE as i32, CHANNELS as c_int, sys::OPUS_APPLICATION_AUDIO, &mut error) };
        let raw = NonNull::new(raw).filter(|_| error == sys::OPUS_OK).ok_or_else(|| format!("opus encoder: {}", error_text(error)))?;
        let mut encoder = OpusEncoder { raw, frame_samples: frame_samples as usize, loss_perc, scratch: Box::new([0; MAX_PACKET]) };
        let bitrate = c_int::try_from(bitrate).map_err(|_| format!("opus bitrate {bitrate}"))?;
        encoder.ctl(sys::OPUS_SET_BITRATE_REQUEST, bitrate)?;
        encoder.ctl(sys::OPUS_SET_COMPLEXITY_REQUEST, COMPLEXITY)?;
        encoder.ctl(sys::OPUS_SET_INBAND_FEC_REQUEST, 1)?;
        encoder.ctl(sys::OPUS_SET_PACKET_LOSS_PERC_REQUEST, c_int::from(loss_perc))?;
        encoder.ctl(sys::OPUS_SET_DTX_REQUEST, 0)?;
        Ok(encoder)
    }

    fn ctl(&mut self, request: c_int, value: c_int) -> Result<(), String> {
        // SAFETY: a setter request with its one integer argument on a live encoder.
        let code = unsafe { sys::opus_encoder_ctl(self.raw.as_ptr(), request, value) };
        if code == sys::OPUS_OK { Ok(()) } else { Err(format!("opus request {request}: {}", error_text(code))) }
    }

    /// The loss to protect against from the next frame on, when it changed.
    pub(crate) fn set_loss_perc(&mut self, loss_perc: u8) -> Result<(), String> {
        if loss_perc == self.loss_perc {
            return Ok(());
        }
        self.ctl(sys::OPUS_SET_PACKET_LOSS_PERC_REQUEST, c_int::from(loss_perc))?;
        self.loss_perc = loss_perc;
        Ok(())
    }

    /// One packet from one frame of interleaved stereo samples.
    pub(crate) fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>, String> {
        if pcm.len() != self.frame_samples * CHANNELS {
            return Err(format!("opus frame of {} samples, not {}", pcm.len(), self.frame_samples * CHANNELS));
        }
        // SAFETY: `pcm` holds one frame of interleaved samples and `scratch` MAX_PACKET bytes.
        let len = unsafe {
            sys::opus_encode_float(self.raw.as_ptr(), pcm.as_ptr(), self.frame_samples as c_int, self.scratch.as_mut_ptr(), MAX_PACKET as i32)
        };
        if len < 0 {
            return Err(format!("opus encode: {}", error_text(len)));
        }
        Ok(self.scratch[..len as usize].to_vec())
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create, destroyed once.
        unsafe { sys::opus_encoder_destroy(self.raw.as_ptr()) };
    }
}

/// libopus's decoder, for checking what the encoder made.
#[cfg(test)]
pub(crate) struct OpusDecoder {
    raw: NonNull<sys::OpusDecoder>,
}

#[cfg(test)]
impl OpusDecoder {
    pub(crate) fn new() -> Self {
        let mut error: c_int = 0;
        // SAFETY: libopus allocates the state; `error` is written.
        let raw = unsafe { sys::opus_decoder_create(SAMPLE_RATE as i32, CHANNELS as c_int, &mut error) };
        assert_eq!(error, sys::OPUS_OK);
        OpusDecoder { raw: NonNull::new(raw).unwrap() }
    }

    /// The interleaved samples of one packet.
    pub(crate) fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>, String> {
        // 120 ms, the longest packet.
        let mut pcm = vec![0f32; 5760 * CHANNELS];
        // SAFETY: `packet` is read, `pcm` holds 5760 samples per channel.
        let samples = unsafe { sys::opus_decode_float(self.raw.as_ptr(), packet.as_ptr(), packet.len() as i32, pcm.as_mut_ptr(), 5760, 0) };
        if samples < 0 {
            return Err(error_text(samples));
        }
        pcm.truncate(samples as usize * CHANNELS);
        Ok(pcm)
    }
}

#[cfg(test)]
impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { sys::opus_decoder_destroy(self.raw.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame of a 1 kHz sine at `amplitude`, both channels, from sample `first` on.
    fn sine(first: usize, samples: usize, amplitude: f32) -> Vec<f32> {
        (first..first + samples)
            .flat_map(|n| {
                let s = (std::f32::consts::TAU * 1000.0 * n as f32 / SAMPLE_RATE as f32).sin() * amplitude;
                [s, s]
            })
            .collect()
    }

    fn rms(pcm: &[f32]) -> f32 {
        (pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len() as f32).sqrt()
    }

    #[test]
    fn the_linked_libopus_is_the_one_carried() {
        let version = version();
        assert!(version.starts_with("libopus 1.5"), "{version}");
    }

    #[test]
    fn frames_encode_to_packets_that_decode_to_the_same_length_and_level() {
        for samples in [960, 480] {
            let mut encoder = OpusEncoder::new(128_000, samples, 5).unwrap();
            let mut decoder = OpusDecoder::new();
            let mut levels = Vec::new();
            for n in 0..50 {
                let packet = encoder.encode(&sine(n * samples as usize, samples as usize, 0.5)).unwrap();
                assert!(!packet.is_empty() && packet.len() <= 1275, "{}", packet.len());
                // Held at its size, not at the room libopus was given.
                assert_eq!(packet.capacity(), packet.len());
                let pcm = decoder.decode(&packet).unwrap();
                assert_eq!(pcm.len(), samples as usize * CHANNELS);
                levels.push(rms(&pcm));
            }
            // A sine of 0.5 has an RMS of 0.354; past the encoder's start-up it comes back so.
            assert!(levels[10..].iter().all(|l| (0.3..0.4).contains(l)), "{levels:?}");
        }
    }

    #[test]
    fn silence_still_makes_a_packet_every_frame() {
        let mut encoder = OpusEncoder::new(128_000, 960, 5).unwrap();
        for _ in 0..20 {
            // DTX off: no frame is skipped.
            let packet = encoder.encode(&[0.0; 960 * CHANNELS]).unwrap();
            assert!(packet.len() > 2, "{}", packet.len());
        }
    }

    #[test]
    fn a_frame_of_the_wrong_length_is_refused_and_settings_apply() {
        let mut encoder = OpusEncoder::new(64_000, 960, 5).unwrap();
        assert!(encoder.encode(&[0.0; 480 * CHANNELS]).is_err());
        assert!(encoder.set_loss_perc(5).is_ok());
        assert!(encoder.set_loss_perc(12).is_ok());
        assert_eq!(encoder.loss_perc, 12);
        // libopus refuses a bitrate it cannot take.
        assert!(OpusEncoder::new(0, 960, 5).is_err());
        assert!(OpusEncoder::new(128_000, 960, 101).is_err());
    }
}
