// libopus's decoder, always 48 kHz stereo: a mono packet decodes to both channels. Normal
// decoding, packet loss concealment, and in-band FEC recovery of a lost frame from the packet
// after it. Nothing here allocates once the decoder exists: libopus decodes on the stack.

use std::{
    ffi::{CStr, c_int},
    fmt,
    ptr::NonNull,
};

use opusic_sys as sys;

use crate::{CHANNELS, SAMPLE_RATE};

/// The longest packet libopus decodes: 120 ms, in samples per channel.
pub const MAX_PACKET_SAMPLES: usize = 5760;
/// The shortest Opus frame, 2.5 ms: concealment and FEC lengths are multiples of it.
pub const MIN_FRAME_SAMPLES: usize = 120;

/// A libopus error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusError(pub i32);

impl fmt::Display for OpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // SAFETY: libopus returns a static string for any code.
        let text = unsafe { CStr::from_ptr(sys::opus_strerror(self.0)) };
        write!(f, "opus: {} ({})", text.to_string_lossy(), self.0)
    }
}

impl std::error::Error for OpusError {}

/// The libopus this build links, as it names itself (`libopus 1.5.2`).
pub fn version() -> String {
    // SAFETY: a static string.
    unsafe { CStr::from_ptr(sys::opus_get_version_string()) }
        .to_string_lossy()
        .into_owned()
}

/// The samples per channel at 48 kHz that `packet` holds, as its TOC byte and frame count say.
pub fn packet_samples(packet: &[u8]) -> Result<usize, OpusError> {
    if packet.is_empty() {
        return Err(OpusError(sys::OPUS_INVALID_PACKET));
    }
    let len = i32::try_from(packet.len()).map_err(|_| OpusError(sys::OPUS_INVALID_PACKET))?;
    // SAFETY: `packet` is read for `len` bytes.
    let samples =
        unsafe { sys::opus_packet_get_nb_samples(packet.as_ptr(), len, SAMPLE_RATE as i32) };
    if samples < 0 {
        Err(OpusError(samples))
    } else {
        Ok(samples as usize)
    }
}

/// Whether `packet` carries in-band FEC (SILK's LBRR) for the frame before it.
pub fn packet_has_fec(packet: &[u8]) -> bool {
    let Ok(len) = i32::try_from(packet.len()) else {
        return false;
    };
    if len == 0 {
        return false;
    }
    // SAFETY: `packet` is read for `len` bytes.
    unsafe { sys::opus_packet_has_lbrr(packet.as_ptr(), len) == 1 }
}

/// Whether `packet` is the sender's DTX marker: a TOC byte and at most one more, which the
/// decoder turns into comfort noise. A sender with DTX on sends one and then nothing until it
/// has sound again (or a refresh frame).
pub fn is_dtx_packet(packet: &[u8]) -> bool {
    packet.len() <= 2
}

/// An Opus decoder for one remote stream.
pub struct OpusDecoder {
    raw: NonNull<sys::OpusDecoder>,
}

// SAFETY: the decoder's state is memory it alone owns, used through `&mut self` only.
unsafe impl Send for OpusDecoder {}

impl OpusDecoder {
    pub fn new() -> Result<Self, OpusError> {
        let mut error: c_int = 0;
        // SAFETY: libopus allocates the state; `error` is written.
        let raw =
            unsafe { sys::opus_decoder_create(SAMPLE_RATE as i32, CHANNELS as c_int, &mut error) };
        NonNull::new(raw)
            .filter(|_| error == sys::OPUS_OK)
            .map(|raw| OpusDecoder { raw })
            .ok_or(OpusError(error))
    }

    /// Decodes `packet` into `out` (interleaved stereo) and returns the samples per channel.
    /// `out` must hold the packet's samples (`packet_samples`).
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, OpusError> {
        let capacity = out.len() / CHANNELS;
        let len = i32::try_from(packet.len()).map_err(|_| OpusError(sys::OPUS_INVALID_PACKET))?;
        self.decode_raw(packet.as_ptr(), len, out, capacity, false)
    }

    /// Conceals `out.len() / 2` lost samples per channel (a multiple of 2.5 ms) from what the
    /// decoder last had. After a DTX packet this is libopus's comfort noise.
    pub fn conceal(&mut self, out: &mut [f32]) -> Result<usize, OpusError> {
        let samples = out.len() / CHANNELS;
        self.decode_raw(std::ptr::null(), 0, out, samples, false)
    }

    /// Recovers the `out.len() / 2` samples per channel (a multiple of 2.5 ms) lost just before
    /// `next`, from the redundant copy `next` carries. Where it carries none libopus conceals.
    pub fn recover(&mut self, next: &[u8], out: &mut [f32]) -> Result<usize, OpusError> {
        let samples = out.len() / CHANNELS;
        let len = i32::try_from(next.len()).map_err(|_| OpusError(sys::OPUS_INVALID_PACKET))?;
        self.decode_raw(next.as_ptr(), len, out, samples, true)
    }

    /// Back to the state of a new decoder, for a sender that started over.
    pub fn reset(&mut self) {
        // SAFETY: a request without an argument on a live decoder.
        unsafe { sys::opus_decoder_ctl(self.raw.as_ptr(), sys::OPUS_RESET_STATE) };
    }

    fn decode_raw(
        &mut self,
        data: *const u8,
        len: i32,
        out: &mut [f32],
        samples: usize,
        fec: bool,
    ) -> Result<usize, OpusError> {
        if out.len() < samples * CHANNELS {
            return Err(OpusError(sys::OPUS_BUFFER_TOO_SMALL));
        }
        // SAFETY: `data` is null or read for `len` bytes, `out` holds `samples` per channel.
        let decoded = unsafe {
            sys::opus_decode_float(
                self.raw.as_ptr(),
                data,
                len,
                out.as_mut_ptr(),
                samples as c_int,
                c_int::from(fec),
            )
        };
        if decoded < 0 {
            Err(OpusError(decoded))
        } else {
            Ok(decoded as usize)
        }
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { sys::opus_decoder_destroy(self.raw.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mono CELT-only packet: TOC config 31 (fullband 20 ms), mono, one frame, then bytes the
    /// range decoder reads as some signal.
    fn mono_packet() -> Vec<u8> {
        let mut packet = vec![31 << 3];
        packet.extend((0..60u8).map(|i| i.wrapping_mul(37).wrapping_add(11)));
        packet
    }

    #[test]
    fn the_toc_gives_the_packets_length_in_samples() {
        assert_eq!(packet_samples(&mono_packet()), Ok(960));
        // Config 16: CELT narrowband 2.5 ms.
        assert_eq!(packet_samples(&[16 << 3, 0, 0]), Ok(120));
        assert!(packet_samples(&[]).is_err());
    }

    #[test]
    fn a_mono_packet_decodes_to_the_same_samples_on_both_channels() {
        let mut decoder = OpusDecoder::new().unwrap();
        let mut out = vec![0f32; MAX_PACKET_SAMPLES * CHANNELS];
        let samples = decoder.decode(&mono_packet(), &mut out).unwrap();
        assert_eq!(samples, 960);
        assert!(out[..samples * 2].chunks(2).all(|pair| pair[0] == pair[1]));
    }

    #[test]
    fn concealment_and_recovery_take_lengths_in_steps_of_2_5_ms() {
        let mut decoder = OpusDecoder::new().unwrap();
        let mut out = vec![0f32; 960 * CHANNELS];
        decoder.decode(&mono_packet(), &mut out).unwrap();
        assert_eq!(decoder.conceal(&mut out).unwrap(), 960);
        assert!(decoder.conceal(&mut out[..100 * CHANNELS]).is_err());
        assert_eq!(decoder.recover(&mono_packet(), &mut out).unwrap(), 960);
    }

    #[test]
    fn the_linked_libopus_is_1_5_2() {
        assert_eq!(version(), "libopus 1.5.2");
    }
}
