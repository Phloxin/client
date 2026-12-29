// Custom AVIOContext and AVFormatContext wrapper ensuring all reads go exclusively through the
// caller's `Bytes` implementation with an abort flag and per-operation deadline.

use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_int, c_void},
    io::ErrorKind,
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ffmpeg_sys_next as ff;

use super::Bytes;

/// FFmpeg's text for an error code.
pub(crate) fn av_error(code: i32) -> String {
    let mut buffer = [0 as std::ffi::c_char; 256];
    // SAFETY: the buffer is writable and its length is passed.
    unsafe { ff::av_strerror(code, buffer.as_mut_ptr(), buffer.len()) };
    // SAFETY: av_strerror always writes a terminated string into the buffer.
    unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy().into_owned()
}

/// Checks an FFmpeg return code, formatting `what` with FFmpeg's message on failure.
pub(crate) fn check(code: i32, what: &str) -> Result<i32, String> {
    if code < 0 {
        return Err(format!("{what}: {} ({code})", av_error(code)));
    }
    Ok(code)
}

/// Restricts FFmpeg's own logging to warnings and worse once per process.
pub(crate) fn quiet_logs() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: setting the log level has no preconditions.
    ONCE.call_once(|| unsafe { ff::av_log_set_level(ff::AV_LOG_WARNING as _) });
}

/// Owned `AVFrame`.
pub(crate) struct Frame(pub(crate) *mut ff::AVFrame);

impl Frame {
    pub(crate) fn alloc() -> Result<Frame, String> {
        // SAFETY: plain allocation.
        let frame = unsafe { ff::av_frame_alloc() };
        if frame.is_null() {
            return Err("av_frame_alloc failed".into());
        }
        Ok(Frame(frame))
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned frame freed once.
            unsafe { ff::av_frame_free(&mut self.0) };
        }
    }
}

/// Owned `AVPacket`.
pub(crate) struct Packet(pub(crate) *mut ff::AVPacket);

impl Drop for Packet {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned packet freed once.
            unsafe { ff::av_packet_free(&mut self.0) };
        }
    }
}

/// Owned `AVCodecContext`.
pub(crate) struct Codec(pub(crate) *mut ff::AVCodecContext);

impl Drop for Codec {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned codec context freed once.
            unsafe { ff::avcodec_free_context(&mut self.0) };
        }
    }
}

/// Size of the buffer passed to `avio_alloc_context`.
const AVIO_BUFFER_SIZE: usize = 64 * 1024;
/// Maximum wall-clock duration allowed for a single open, read, or seek operation.
pub(crate) const IO_DEADLINE: Duration = Duration::from_secs(15);
/// Maximum bytes FFmpeg may read while probing the container header.
const PROBE_SIZE_BYTES: i64 = 4 * 1024 * 1024;
/// Maximum media duration FFmpeg may analyze while finding stream info.
const MAX_ANALYZE_DURATION_US: i64 = 5 * ff::AV_TIME_BASE as i64;
/// Container formats permitted by `format_whitelist` and verified after open.
const FORMAT_WHITELIST: &CStr = c"mov,mp4,m4a,matroska,webm,ogg,mp3,flac,wav,aac";
/// Codec names permitted during stream probing.
const CODEC_WHITELIST: &CStr = c"h264,vp9,av1,libdav1d,vp8,aac,mp3,mp3float,flac,vorbis,opus,pcm_s16le,pcm_s24le,pcm_f32le";
/// Demuxer token names allowed after `avformat_open_input` finishes.
const ALLOWED_DEMUXER_TOKENS: &[&str] = &["mov", "mp4", "m4a", "matroska", "webm", "ogg", "mp3", "flac", "wav", "aac"];

/// State shared with FFmpeg's C callbacks. Heap-allocated via `Box::into_raw` and accessed only
/// through shared references inside callbacks so no `&mut` aliases FFmpeg's raw pointer.
struct IoState {
    bytes: RefCell<Box<dyn Bytes>>,
    pos: Cell<u64>,
    abort: Arc<AtomicBool>,
    deadline: Cell<Instant>,
}

impl IoState {
    fn aborted_or_expired(&self) -> bool {
        self.abort.load(Ordering::Acquire) || Instant::now() >= self.deadline.get()
    }
}

unsafe extern "C" fn interrupt_callback(opaque: *mut c_void) -> c_int {
    if opaque.is_null() {
        return 0;
    }
    // SAFETY: `opaque` points to `IoState` owned by `Demuxer`, which frees both `fmt` and `avio`
    // before dropping `IoState`.
    let state = unsafe { &*(opaque as *const IoState) };
    i32::from(state.aborted_or_expired())
}

unsafe extern "C" fn read_packet(opaque: *mut c_void, buf: *mut u8, buf_size: c_int) -> c_int {
    if opaque.is_null() || buf.is_null() || buf_size <= 0 {
        return ff::AVERROR(ff::EINVAL);
    }
    // SAFETY: `opaque` is valid for the lifetime of the `AVIOContext`.
    let state = unsafe { &*(opaque as *const IoState) };
    if state.aborted_or_expired() {
        return ff::AVERROR_EXIT;
    }
    // SAFETY: FFmpeg passes a writable buffer of `buf_size` bytes.
    let slice = unsafe { std::slice::from_raw_parts_mut(buf, buf_size as usize) };
    let pos = state.pos.get();
    let result = state.bytes.borrow_mut().read_at(pos, slice);
    if state.aborted_or_expired() {
        return ff::AVERROR_EXIT;
    }
    match result {
        Ok(0) => ff::AVERROR_EOF,
        Ok(n) => {
            let n = n.min(buf_size as usize);
            state.pos.set(pos.saturating_add(n as u64));
            n as c_int
        }
        Err(err) if err.kind() == ErrorKind::UnexpectedEof => ff::AVERROR_EOF,
        Err(_) => ff::AVERROR(ff::EIO),
    }
}

unsafe extern "C" fn seek_io(opaque: *mut c_void, offset: i64, whence: c_int) -> i64 {
    if opaque.is_null() {
        return ff::AVERROR(ff::EINVAL) as i64;
    }
    // SAFETY: `opaque` is valid for the lifetime of the `AVIOContext`.
    let state = unsafe { &*(opaque as *const IoState) };
    if state.aborted_or_expired() {
        return ff::AVERROR_EXIT as i64;
    }
    let clean = whence & !(ff::AVSEEK_FORCE as c_int);
    if clean == ff::AVSEEK_SIZE as c_int {
        let len = state.bytes.borrow().len();
        if state.aborted_or_expired() {
            return ff::AVERROR_EXIT as i64;
        }
        return match len {
            Ok(n) => i64::try_from(n).unwrap_or(ff::AVERROR(ff::EIO) as i64),
            Err(_) => -1,
        };
    }
    let target = match clean {
        0 => Some(offset),                                                                // SEEK_SET
        1 => i64::try_from(state.pos.get()).ok().and_then(|pos| pos.checked_add(offset)), // SEEK_CUR
        2 => {                                                                            // SEEK_END
            let len = state.bytes.borrow().len();
            if state.aborted_or_expired() {
                return ff::AVERROR_EXIT as i64;
            }
            match len {
                Ok(n) => i64::try_from(n).ok().and_then(|len| len.checked_add(offset)),
                Err(_) => return ff::AVERROR(ff::EIO) as i64,
            }
        }
        _ => return ff::AVERROR(ff::EINVAL) as i64,
    };
    let Some(target) = target.filter(|&v| v >= 0) else {
        return ff::AVERROR(ff::EINVAL) as i64;
    };
    state.pos.set(target as u64);
    target
}

/// Owned `AVFormatContext` paired with its custom `AVIOContext` and callback state.
/// Drop order frees `fmt` first, then `avio` (and its buffer), and finally `io`.
pub(crate) struct Demuxer {
    fmt: *mut ff::AVFormatContext,
    avio: *mut ff::AVIOContext,
    io: *mut IoState,
}

impl Demuxer {
    /// Opens `bytes` through a custom `AVIOContext` with no filename, URL, or protocol access.
    pub(crate) fn open(bytes: Box<dyn Bytes>, abort: Arc<AtomicBool>) -> Result<Demuxer, String> {
        quiet_logs();
        let io = Box::into_raw(Box::new(IoState {
            bytes: RefCell::new(bytes),
            pos: Cell::new(0),
            abort,
            deadline: Cell::new(Instant::now() + IO_DEADLINE),
        }));
        let mut demuxer = Demuxer { fmt: ptr::null_mut(), avio: ptr::null_mut(), io };

        // SAFETY: FFmpeg allocates the IO buffer, AVIOContext, and AVFormatContext. On any error,
        // `Demuxer::drop` frees whichever handles were successfully allocated in safe order.
        unsafe {
            let buffer = ff::av_malloc(AVIO_BUFFER_SIZE) as *mut u8;
            if buffer.is_null() {
                return Err("could not allocate IO buffer".into());
            }
            let avio = ff::avio_alloc_context(
                buffer,
                AVIO_BUFFER_SIZE as c_int,
                0,
                io as *mut c_void,
                Some(read_packet),
                None,
                Some(seek_io),
            );
            if avio.is_null() {
                ff::av_free(buffer as *mut c_void);
                return Err("could not allocate AVIOContext".into());
            }
            demuxer.avio = avio;
            (*avio).seekable = ff::AVIO_SEEKABLE_NORMAL as c_int;

            let fmt = ff::avformat_alloc_context();
            if fmt.is_null() {
                return Err("could not allocate AVFormatContext".into());
            }
            demuxer.fmt = fmt;
            (*fmt).pb = avio;
            (*fmt).flags |= ff::AVFMT_FLAG_CUSTOM_IO as c_int;
            (*fmt).probesize = PROBE_SIZE_BYTES;
            (*fmt).max_analyze_duration = MAX_ANALYZE_DURATION_US;
            (*fmt).interrupt_callback = ff::AVIOInterruptCB {
                callback: Some(interrupt_callback),
                opaque: io as *mut c_void,
            };
            (*fmt).format_whitelist = ff::av_strdup(FORMAT_WHITELIST.as_ptr());
            (*fmt).codec_whitelist = ff::av_strdup(CODEC_WHITELIST.as_ptr());

            let mut options: *mut ff::AVDictionary = ptr::null_mut();
            ff::av_dict_set(&mut options, c"enable_drefs".as_ptr(), c"0".as_ptr(), 0);

            demuxer.reset_deadline();
            let mut fmt_slot = demuxer.fmt;
            // On failure `avformat_open_input` frees `fmt_slot` and sets it to null while leaving
            // `avio` untouched because `AVFMT_FLAG_CUSTOM_IO` is set.
            let open_code = ff::avformat_open_input(&mut fmt_slot, ptr::null(), ptr::null(), &mut options);
            ff::av_dict_free(&mut options);
            demuxer.fmt = fmt_slot;
            if open_code < 0 {
                return Err(format!("could not open media container: {}", av_error(open_code)));
            }
            if !demuxer.is_allowed_container() {
                return Err("unsupported media container".into());
            }

            demuxer.reset_deadline();
            let info_code = ff::avformat_find_stream_info(demuxer.fmt, ptr::null_mut());
            if info_code < 0 {
                return Err(format!("could not read stream headers: {}", av_error(info_code)));
            }
            Ok(demuxer)
        }
    }

    pub(crate) fn reset_deadline(&self) {
        // SAFETY: `self.io` lives until `Demuxer::drop`.
        unsafe { (*self.io).deadline.set(Instant::now() + IO_DEADLINE) };
    }

    pub(crate) fn aborted(&self) -> bool {
        // SAFETY: `self.io` lives until `Demuxer::drop`.
        unsafe { (*self.io).abort.load(Ordering::Acquire) }
    }

    /// Returns the container duration only when positive and plausible (at most 365 days), so a
    /// bogus header duration cannot overflow arithmetic or mislead callers.
    pub(crate) fn duration(&self) -> Option<Duration> {
        // SAFETY: `self.fmt` is open.
        let raw = unsafe { (*self.fmt).duration };
        if raw <= 0 || raw == ff::AV_NOPTS_VALUE {
            return None;
        }
        let max_us = 365i64 * 24 * 3600 * ff::AV_TIME_BASE as i64;
        if raw > max_us {
            return None;
        }
        Some(Duration::from_micros(raw as u64))
    }

    pub(crate) fn read_frame(&self, packet: &Packet) -> Result<(), ReadEnd> {
        self.reset_deadline();
        // SAFETY: `self.fmt` and `packet.0` are valid owned pointers.
        let code = unsafe { ff::av_read_frame(self.fmt, packet.0) };
        if code == 0 {
            Ok(())
        } else if code == ff::AVERROR_EOF {
            Err(ReadEnd::Eof)
        } else if code == ff::AVERROR_EXIT && self.aborted() {
            Err(ReadEnd::Aborted)
        } else {
            Err(ReadEnd::Error(format!("read failed: {}", av_error(code))))
        }
    }

    pub(crate) fn seek_to(&self, target: Duration) -> Result<(), String> {
        self.reset_deadline();
        let target_us = target
            .as_micros()
            .min(i64::MAX as u128) as i64;
        // SAFETY: `self.fmt` is open; `-1` seeks in `AV_TIME_BASE` units.
        let code = unsafe { ff::av_seek_frame(self.fmt, -1, target_us, ff::AVSEEK_FLAG_BACKWARD as c_int) };
        if code < 0 {
            return Err(format!("seek failed: {}", av_error(code)));
        }
        Ok(())
    }

    pub(crate) fn find_best_stream(&self, media_type: ff::AVMediaType) -> Option<i32> {
        // SAFETY: `self.fmt` is open.
        let index = unsafe { ff::av_find_best_stream(self.fmt, media_type, -1, -1, ptr::null_mut(), 0) };
        (index >= 0).then_some(index)
    }

    pub(crate) fn stream(&self, index: i32) -> Option<*const ff::AVStream> {
        // SAFETY: `self.fmt` is open and bounds are checked against `nb_streams`.
        unsafe {
            if index < 0 || index as u32 >= (*self.fmt).nb_streams {
                return None;
            }
            Some(*(*self.fmt).streams.add(index as usize))
        }
    }

    fn is_allowed_container(&self) -> bool {
        // SAFETY: `self.fmt` is open; `iformat->name` is a static C string.
        unsafe {
            if (*self.fmt).iformat.is_null() || (*(*self.fmt).iformat).name.is_null() {
                return false;
            }
            let name = CStr::from_ptr((*(*self.fmt).iformat).name).to_string_lossy();
            name.split(',').any(|token| ALLOWED_DEMUXER_TOKENS.contains(&token))
        }
    }
}

impl Drop for Demuxer {
    fn drop(&mut self) {
        // SAFETY: free `fmt` first (leaving `avio` untouched because of `AVFMT_FLAG_CUSTOM_IO`),
        // then `avio`'s current buffer and `avio`, and finally `io` once no C handle refers to it.
        unsafe {
            if !self.fmt.is_null() {
                let is_open = !(*self.fmt).iformat.is_null();
                if is_open {
                    ff::avformat_close_input(&mut self.fmt);
                } else {
                    ff::avformat_free_context(self.fmt);
                    self.fmt = ptr::null_mut();
                }
            }
            if !self.avio.is_null() {
                ff::av_freep(&mut (*self.avio).buffer as *mut *mut u8 as *mut c_void);
                ff::avio_context_free(&mut self.avio);
            }
            if !self.io.is_null() {
                drop(Box::from_raw(self.io));
                self.io = ptr::null_mut();
            }
        }
    }
}

pub(crate) enum ReadEnd {
    Eof,
    Aborted,
    Error(String),
}

pub(crate) fn alloc_packet() -> Result<Packet, String> {
    // SAFETY: plain allocation.
    let raw = unsafe { ff::av_packet_alloc() };
    if raw.is_null() {
        return Err("av_packet_alloc failed".into());
    }
    Ok(Packet(raw))
}

pub(crate) fn clone_packet(src: *const ff::AVPacket) -> Result<Packet, String> {
    // SAFETY: `src` is a valid packet just returned by `av_read_frame`.
    let raw = unsafe { ff::av_packet_clone(src) };
    if raw.is_null() {
        return Err("av_packet_clone failed".into());
    }
    Ok(Packet(raw))
}

pub(crate) fn packet_pts_duration(packet: &Packet, time_base: ff::AVRational) -> Option<Duration> {
    // SAFETY: `packet.0` is valid.
    let ts = unsafe {
        let p = &*packet.0;
        if p.pts != ff::AV_NOPTS_VALUE { p.pts } else { p.dts }
    };
    ts_to_duration(ts, time_base)
}

pub(crate) fn ts_to_duration(ts: i64, time_base: ff::AVRational) -> Option<Duration> {
    if ts == ff::AV_NOPTS_VALUE || time_base.num <= 0 || time_base.den <= 0 {
        return None;
    }
    if ts <= 0 {
        return Some(Duration::ZERO);
    }
    let nanos = (ts as u128)
        .checked_mul(time_base.num as u128)?
        .checked_mul(1_000_000_000)?
        / time_base.den as u128;
    let secs = u64::try_from(nanos / 1_000_000_000).ok()?;
    let sub = (nanos % 1_000_000_000) as u32;
    Some(Duration::new(secs, sub))
}
