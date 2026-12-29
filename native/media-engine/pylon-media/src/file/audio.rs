// Software audio decoder and libswresample converter producing interleaved stereo f32 at 48 kHz.

use std::{
    ffi::{CStr, c_int},
    ptr,
};

use ffmpeg_sys_next as ff;

use super::io::{Codec, Frame, Packet, av_error, check, ts_to_duration};

pub(crate) const OUT_SAMPLE_RATE: i32 = 48_000;
pub(crate) const OUT_CHANNELS: usize = 2;
/// Reject absurd channel counts from malformed headers before allocating resampler buffers.
const MAX_INPUT_CHANNELS: i32 = 8;

/// Explicit allowlist of software audio decoders permitted for untrusted files.
fn audio_decoder_name(id: ff::AVCodecID) -> Option<&'static CStr> {
    match id {
        ff::AVCodecID::AV_CODEC_ID_AAC => Some(c"aac"),
        ff::AVCodecID::AV_CODEC_ID_MP3 => Some(c"mp3"),
        ff::AVCodecID::AV_CODEC_ID_FLAC => Some(c"flac"),
        ff::AVCodecID::AV_CODEC_ID_VORBIS => Some(c"vorbis"),
        ff::AVCodecID::AV_CODEC_ID_OPUS => Some(c"opus"),
        ff::AVCodecID::AV_CODEC_ID_PCM_S16LE => Some(c"pcm_s16le"),
        ff::AVCodecID::AV_CODEC_ID_PCM_S24LE => Some(c"pcm_s24le"),
        ff::AVCodecID::AV_CODEC_ID_PCM_F32LE => Some(c"pcm_f32le"),
        _ => None,
    }
}

struct Resampler {
    ctx: *mut ff::SwrContext,
    in_rate: i32,
    in_format: i32,
    in_channels: i32,
    in_order: ff::AVChannelOrder,
    in_mask: u64,
}

impl Resampler {
    fn open(frame: &ff::AVFrame) -> Result<Resampler, String> {
        let in_rate = frame.sample_rate;
        let in_format = frame.format;
        let in_channels = frame.ch_layout.nb_channels;
        if in_rate <= 0 || in_channels <= 0 || in_channels > MAX_INPUT_CHANNELS {
            return Err(format!("unsupported audio format: {in_rate} Hz, {in_channels} channels"));
        }
        // SAFETY: FFmpeg initializes and frees `AVChannelLayout` and `SwrContext` safely.
        unsafe {
            let mut out_layout: ff::AVChannelLayout = std::mem::zeroed();
            ff::av_channel_layout_default(&mut out_layout, OUT_CHANNELS as c_int);
            let mut in_layout: ff::AVChannelLayout = std::mem::zeroed();
            let copied = ff::av_channel_layout_copy(&mut in_layout, &frame.ch_layout);
            if copied < 0 || in_layout.nb_channels <= 0 {
                ff::av_channel_layout_uninit(&mut in_layout);
                ff::av_channel_layout_default(&mut in_layout, in_channels);
            }
            let in_order = in_layout.order;
            let in_mask = in_layout.u.mask;

            let mut ctx: *mut ff::SwrContext = ptr::null_mut();
            let set_code = ff::swr_alloc_set_opts2(
                &mut ctx,
                &out_layout,
                ff::AVSampleFormat::AV_SAMPLE_FMT_FLT,
                OUT_SAMPLE_RATE,
                &in_layout,
                std::mem::transmute::<i32, ff::AVSampleFormat>(in_format),
                in_rate,
                0,
                ptr::null_mut(),
            );
            ff::av_channel_layout_uninit(&mut out_layout);
            ff::av_channel_layout_uninit(&mut in_layout);
            if set_code < 0 || ctx.is_null() {
                if !ctx.is_null() {
                    ff::swr_free(&mut ctx);
                }
                return Err(format!("could not configure audio resampler: {}", av_error(set_code)));
            }
            let init_code = ff::swr_init(ctx);
            if init_code < 0 {
                ff::swr_free(&mut ctx);
                return Err(format!("could not initialize audio resampler: {}", av_error(init_code)));
            }
            Ok(Resampler { ctx, in_rate, in_format, in_channels, in_order, in_mask })
        }
    }

    fn matches(&self, frame: &ff::AVFrame) -> bool {
        // SAFETY: reading the tag-matched mask field when order is native.
        let mask = unsafe { frame.ch_layout.u.mask };
        self.in_rate == frame.sample_rate
            && self.in_format == frame.format
            && self.in_channels == frame.ch_layout.nb_channels
            && self.in_order == frame.ch_layout.order
            && (self.in_order != ff::AVChannelOrder::AV_CHANNEL_ORDER_NATIVE || self.in_mask == mask)
    }

    fn convert(&mut self, in_data: *const *const u8, in_samples: i32, out: &mut Vec<f32>) -> Result<usize, String> {
        // SAFETY: `self.ctx` is initialized and `out` is sized for the worst-case output count.
        unsafe {
            let max_out = ff::swr_get_out_samples(self.ctx, in_samples);
            if max_out < 0 {
                return Err(format!("swr_get_out_samples failed: {}", av_error(max_out)));
            }
            if max_out == 0 {
                return Ok(0);
            }
            let needed = (max_out as usize).saturating_mul(OUT_CHANNELS);
            if out.len() < needed {
                out.resize(needed, 0.0);
            }
            let out_ptr = out.as_mut_ptr() as *mut u8;
            let got = ff::swr_convert(self.ctx, &out_ptr, max_out, in_data, in_samples);
            if got < 0 {
                return Err(format!("swr_convert failed: {}", av_error(got)));
            }
            Ok(got as usize)
        }
    }
}

impl Drop for Resampler {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            // SAFETY: owned `SwrContext` freed once.
            unsafe { ff::swr_free(&mut self.ctx) };
        }
    }
}

pub(crate) struct AudioDecoder {
    pub(crate) stream_index: i32,
    pub(crate) time_base: ff::AVRational,
    codec: Codec,
    frame: Frame,
    resampler: Option<Resampler>,
    scratch: Vec<f32>,
}

impl AudioDecoder {
    pub(crate) fn open(stream_index: i32, stream: *const ff::AVStream) -> Result<AudioDecoder, String> {
        // SAFETY: `stream` and `codecpar` come from an open `Demuxer`.
        unsafe {
            let params = (*stream).codecpar;
            if params.is_null() {
                return Err("audio stream has no parameters".into());
            }
            let name = audio_decoder_name((*params).codec_id)
                .ok_or_else(|| "unsupported audio codec".to_owned())?;
            let decoder = ff::avcodec_find_decoder_by_name(name.as_ptr());
            if decoder.is_null() {
                return Err(format!("missing audio decoder {}", name.to_string_lossy()));
            }
            let context = ff::avcodec_alloc_context3(decoder);
            if context.is_null() {
                return Err("avcodec_alloc_context3 failed".into());
            }
            let codec = Codec(context);
            check(ff::avcodec_parameters_to_context(context, params), "audio parameters")?;
            (*context).thread_count = 1;
            check(ff::avcodec_open2(context, decoder, ptr::null_mut()), "open audio decoder")?;
            let frame = Frame::alloc()?;
            Ok(AudioDecoder {
                stream_index,
                time_base: (*stream).time_base,
                codec,
                frame,
                resampler: None,
                scratch: Vec::new(),
            })
        }
    }

    pub(crate) fn send_packet(&mut self, packet: Option<&Packet>) -> Result<(), String> {
        let ptr = packet.map_or(ptr::null(), |p| p.0 as *const ff::AVPacket);
        // SAFETY: `self.codec.0` is open.
        let code = unsafe { ff::avcodec_send_packet(self.codec.0, ptr) };
        if code == 0 || code == ff::AVERROR(ff::EAGAIN) || code == ff::AVERROR_EOF {
            Ok(())
        } else {
            Err(format!("audio decode send failed: {}", av_error(code)))
        }
    }

    /// Receives and resamples the next decoded audio chunk into interleaved stereo `f32` at 48 kHz,
    /// returning `(pts, samples)`.
    pub(crate) fn receive_samples(&mut self, out: &mut Vec<f32>) -> Result<Option<(Option<std::time::Duration>, usize)>, String> {
        // SAFETY: `self.codec.0` is open and `self.frame.0` is allocated.
        let code = unsafe { ff::avcodec_receive_frame(self.codec.0, self.frame.0) };
        if code == ff::AVERROR(ff::EAGAIN) || code == ff::AVERROR_EOF {
            return Ok(None);
        }
        if code < 0 {
            return Err(format!("audio decode failed: {}", av_error(code)));
        }
        // SAFETY: `receive_frame` just populated `self.frame.0`.
        let frame = unsafe { &*self.frame.0 };
        let pts = ts_to_duration(
            if frame.best_effort_timestamp != ff::AV_NOPTS_VALUE {
                frame.best_effort_timestamp
            } else {
                frame.pts
            },
            self.time_base,
        );
        let need_new = self.resampler.as_ref().is_none_or(|r| !r.matches(frame));
        if need_new {
            self.resampler = Some(Resampler::open(frame)?);
        }
        let resampler = self.resampler.as_mut().unwrap();
        let frames = resampler.convert(
            frame.extended_data as *const *const u8,
            frame.nb_samples,
            &mut self.scratch,
        )?;
        let count = frames * OUT_CHANNELS;
        out.clear();
        out.extend_from_slice(&self.scratch[..count]);
        // SAFETY: release frame buffers promptly.
        unsafe { ff::av_frame_unref(self.frame.0) };
        Ok(Some((pts, frames)))
    }

    /// Drains any samples still buffered inside `SwrContext` at end of stream.
    pub(crate) fn drain_resampler(&mut self, out: &mut Vec<f32>) -> Result<usize, String> {
        let Some(resampler) = self.resampler.as_mut() else {
            return Ok(0);
        };
        let frames = resampler.convert(ptr::null(), 0, &mut self.scratch)?;
        let count = frames * OUT_CHANNELS;
        out.clear();
        out.extend_from_slice(&self.scratch[..count]);
        Ok(frames)
    }

    pub(crate) fn flush(&mut self) {
        // SAFETY: `self.codec.0` is open.
        unsafe { ff::avcodec_flush_buffers(self.codec.0) };
        self.resampler = None;
    }
}
