// Small owners and checks around the raw FFmpeg calls of the encoder and the pattern producer.

use std::{
    ffi::{CStr, CString},
    ptr,
};

use ffmpeg_sys_next as ff;

use crate::Error;

/// FFmpeg's text for an error code.
pub(crate) fn av_error(code: i32) -> String {
    let mut buffer = [0 as std::ffi::c_char; 256];
    // SAFETY: the buffer is writable and its length is passed.
    unsafe { ff::av_strerror(code, buffer.as_mut_ptr(), buffer.len()) };
    // SAFETY: av_strerror always writes a terminated string into the buffer.
    unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy().into_owned()
}

/// `code` as a result, with `what` in the error.
pub(crate) fn check(code: i32, what: &str) -> Result<i32, Error> {
    if code < 0 {
        return Err(Error::Media(format!("{what}: {} ({code})", av_error(code))));
    }
    Ok(code)
}

/// Keeps FFmpeg's own log to warnings and worse, once per process.
pub(crate) fn quiet_logs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: setting the log level has no preconditions.
    ONCE.call_once(|| unsafe { ff::av_log_set_level(ff::AV_LOG_WARNING as _) });
}

/// An owned `AVBufferRef`.
pub(crate) struct Buffer(pub(crate) *mut ff::AVBufferRef);

impl Buffer {
    /// A new reference to the same buffer.
    pub(crate) fn new_ref(&self) -> *mut ff::AVBufferRef {
        // SAFETY: self.0 is a valid reference while self lives.
        unsafe { ff::av_buffer_ref(self.0) }
    }

    /// The reference, for an owner that unrefs it.
    pub(crate) fn into_raw(self) -> *mut ff::AVBufferRef {
        let raw = self.0;
        std::mem::forget(self);
        raw
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the reference is owned and unref'd once.
            unsafe { ff::av_buffer_unref(&mut self.0) };
        }
    }
}

/// An owned `AVFrame`.
pub(crate) struct Frame(pub(crate) *mut ff::AVFrame);

impl Frame {
    pub(crate) fn alloc() -> Result<Frame, Error> {
        // SAFETY: plain allocation.
        let frame = unsafe { ff::av_frame_alloc() };
        if frame.is_null() {
            return Err(Error::Media("av_frame_alloc failed".into()));
        }
        Ok(Frame(frame))
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the frame is owned and freed once.
            unsafe { ff::av_frame_free(&mut self.0) };
        }
    }
}

/// An owned `AVPacket`.
pub(crate) struct Packet(pub(crate) *mut ff::AVPacket);

impl Drop for Packet {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the packet is owned and freed once.
            unsafe { ff::av_packet_free(&mut self.0) };
        }
    }
}

/// An owned filter graph.
pub(crate) struct Graph(pub(crate) *mut ff::AVFilterGraph);

impl Drop for Graph {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the graph is owned and freed once, its filters with it.
            unsafe { ff::avfilter_graph_free(&mut self.0) };
        }
    }
}

/// An owned codec context.
pub(crate) struct Codec(pub(crate) *mut ff::AVCodecContext);

impl Drop for Codec {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the context is owned and freed once.
            unsafe { ff::avcodec_free_context(&mut self.0) };
        }
    }
}

// The decoder's owners.
#[cfg(feature = "decode")]
impl Packet {
    pub(crate) fn alloc() -> Result<Packet, Error> {
        // SAFETY: plain allocation.
        let packet = unsafe { ff::av_packet_alloc() };
        if packet.is_null() {
            return Err(Error::Media("av_packet_alloc failed".into()));
        }
        Ok(Packet(packet))
    }
}

#[cfg(feature = "decode")]
impl Codec {
    /// The software decoder FFmpeg calls `name` ("h264", "vp9", "libdav1d"), opened with one
    /// thread and the low delay flag: a frame leaves as soon as its packet has gone in.
    pub(crate) fn open_decoder(name: &CStr) -> Result<Codec, Error> {
        // SAFETY: name is a terminated string; the context is checked before use and freed by
        // Codec's drop on every path.
        unsafe {
            let decoder = ff::avcodec_find_decoder_by_name(name.as_ptr());
            if decoder.is_null() {
                return Err(Error::Media(format!("no decoder {}", name.to_string_lossy())));
            }
            let context = ff::avcodec_alloc_context3(decoder);
            if context.is_null() {
                return Err(Error::Media("avcodec_alloc_context3 failed".into()));
            }
            let codec = Codec(context);
            (*context).thread_count = 1;
            (*context).max_pixels = crate::video::decode::MAX_PICTURE_SIZE.pixels as i64;
            let low_delay: i32 = ff::AV_CODEC_FLAG_LOW_DELAY as _;
            (*context).flags |= low_delay;
            check(ff::avcodec_open2(context, decoder, ptr::null_mut()), &format!("open decoder {}", name.to_string_lossy()))?;
            Ok(codec)
        }
    }
}

/// A parser that cuts a byte stream (Annex B H264) into the packets a decoder takes: for the tests,
/// which read their clips as such streams.
#[cfg(all(test, feature = "decode"))]
pub(crate) struct Parser(*mut ff::AVCodecParserContext);

#[cfg(all(test, feature = "decode"))]
impl Parser {
    pub(crate) fn new(codec: ff::AVCodecID) -> Result<Parser, Error> {
        // SAFETY: plain allocation.
        let parser = unsafe { ff::av_parser_init(codec) };
        if parser.is_null() {
            return Err(Error::Media("av_parser_init failed".into()));
        }
        Ok(Parser(parser))
    }

    /// Feeds `data` and returns the bytes consumed and a copy of the packet that completed, if
    /// one did. Empty `data` flushes the last packet.
    pub(crate) fn parse(&mut self, codec: &Codec, data: &[u8]) -> (usize, Option<Vec<u8>>) {
        let mut out: *mut u8 = ptr::null_mut();
        let mut out_size = 0;
        // SAFETY: the parser and the context are valid, the data pointer and length describe a
        // live slice.
        let consumed = unsafe {
            ff::av_parser_parse2(
                self.0,
                codec.0,
                &mut out,
                &mut out_size,
                data.as_ptr(),
                data.len() as i32,
                ff::AV_NOPTS_VALUE,
                ff::AV_NOPTS_VALUE,
                0,
            )
        };
        // SAFETY: out and out_size describe the packet the parser just produced, in `data` or in
        // its own buffer, valid until the next call.
        let packet = (out_size > 0).then(|| unsafe { std::slice::from_raw_parts(out, out_size as usize) }.to_vec());
        (consumed.max(0) as usize, packet)
    }
}

#[cfg(all(test, feature = "decode"))]
impl Drop for Parser {
    fn drop(&mut self) {
        // SAFETY: the parser is owned and closed once.
        unsafe { ff::av_parser_close(self.0) };
    }
}

/// A device of `kind` opened on `on` (on Linux a VA-API or DRM device on the render node).
pub(crate) fn device(kind: ff::AVHWDeviceType, on: &CStr) -> Result<Buffer, Error> {
    let mut device = ptr::null_mut();
    // SAFETY: device receives a new reference on success.
    let code = unsafe { ff::av_hwdevice_ctx_create(&mut device, kind, on.as_ptr(), ptr::null_mut(), 0) };
    check(code, &format!("open {} on {}", device_name(kind), on.to_string_lossy()))?;
    Ok(Buffer(device))
}

fn device_name(kind: ff::AVHWDeviceType) -> &'static str {
    match kind {
        ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI => "VA-API",
        ff::AVHWDeviceType::AV_HWDEVICE_TYPE_DRM => "DRM",
        _ => "device",
    }
}

/// A frames context of `format` holding `sw_format` pictures of `width` by `height`.
pub(crate) fn frames_context(
    device: &Buffer,
    format: ff::AVPixelFormat,
    sw_format: ff::AVPixelFormat,
    width: i32,
    height: i32,
    pool: i32,
) -> Result<Buffer, Error> {
    // SAFETY: the device is valid, the new context is filled in before init.
    unsafe {
        let frames = ff::av_hwframe_ctx_alloc(device.0);
        if frames.is_null() {
            return Err(Error::Media("av_hwframe_ctx_alloc failed".into()));
        }
        let frames = Buffer(frames);
        let context = (*frames.0).data as *mut ff::AVHWFramesContext;
        (*context).format = format;
        (*context).sw_format = sw_format;
        (*context).width = width;
        (*context).height = height;
        (*context).initial_pool_size = pool;
        check(ff::av_hwframe_ctx_init(frames.0), "frames context")?;
        Ok(frames)
    }
}

/// Sets string options in a dictionary for `avcodec_open2`.
pub(crate) struct Options(pub(crate) *mut ff::AVDictionary);

impl Options {
    pub(crate) fn new(pairs: &[(&str, String)]) -> Options {
        let mut options = Options(ptr::null_mut());
        for (key, value) in pairs {
            options.set(key, value);
        }
        options
    }

    /// Sets `key` to `value`, in place of what it was.
    pub(crate) fn set(&mut self, key: &str, value: &str) {
        let (key, value) = (CString::new(key).unwrap_or_default(), CString::new(value).unwrap_or_default());
        // SAFETY: both strings are copied by av_dict_set.
        unsafe { ff::av_dict_set(&mut self.0, key.as_ptr(), value.as_ptr(), 0) };
    }

    /// Sets what PYLON_MEDIA_ENCODER_OPTIONS names, after the encoder's own options.
    pub(crate) fn set_extra(&mut self) {
        for (key, value) in extra_options() {
            self.set(key, value);
        }
    }

    /// The keys nobody took.
    pub(crate) fn left_over(&self) -> Vec<String> {
        let mut keys = Vec::new();
        let mut entry: *const ff::AVDictionaryEntry = ptr::null();
        loop {
            // SAFETY: iterating a valid (or null) dictionary.
            entry = unsafe { ff::av_dict_iterate(self.0, entry) };
            if entry.is_null() {
                break;
            }
            // SAFETY: entries carry terminated keys.
            keys.push(unsafe { CStr::from_ptr((*entry).key) }.to_string_lossy().into_owned());
        }
        keys
    }
}

impl Drop for Options {
    fn drop(&mut self) {
        // SAFETY: the dictionary is owned.
        unsafe { ff::av_dict_free(&mut self.0) };
    }
}

/// `key=value` pairs separated by commas, as PYLON_MEDIA_ENCODER_OPTIONS gives them. A part
/// without `=` or with an empty key is left out.
fn extra_options_from(text: &str) -> Vec<(String, String)> {
    text.split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .filter(|(key, _)| !key.is_empty())
        .collect()
}

/// Options for the encoder from PYLON_MEDIA_ENCODER_OPTIONS (`key=value` pairs separated by
/// commas), a switch for measurement and support: they are set after the encoder's own and so
/// replace them, and one the encoder does not know fails its opening. Read once; unset, none.
fn extra_options() -> &'static [(String, String)] {
    static EXTRA: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    EXTRA.get_or_init(|| {
        let extra = std::env::var("PYLON_MEDIA_ENCODER_OPTIONS").map(|text| extra_options_from(&text)).unwrap_or_default();
        if !extra.is_empty() {
            tracing::info!(options = ?extra, "encoder options from PYLON_MEDIA_ENCODER_OPTIONS");
        }
        extra
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_options_are_pairs_separated_by_commas() {
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(extra_options_from("low_power=1"), vec![pair("low_power", "1")]);
        assert_eq!(extra_options_from(" preset = p1 , async_depth=2,"), vec![pair("preset", "p1"), pair("async_depth", "2")]);
        assert_eq!(extra_options_from(""), vec![]);
        assert_eq!(extra_options_from("no-value,=1"), vec![]);
    }
}
