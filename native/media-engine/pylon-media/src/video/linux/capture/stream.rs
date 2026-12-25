// The PipeWire side: a video stream on the portal's remote, DMA-BUFs first in the
// formats the video processor takes with the modifiers the GPU imports, memory buffers when
// that cannot be agreed or the compositor's DMA-BUFs do not import. Memory buffers alone when the
// pictures are for an encoder on the CPU.

use std::{
    cell::RefCell,
    collections::HashMap,
    io::Cursor,
    os::fd::{BorrowedFd, OwnedFd},
    rc::Rc,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use pipewire as pw;
use pw::spa::{
    self,
    param::{ParamType, format::{MediaSubtype, MediaType}, video::{VideoFormat, VideoInfoRaw}},
    pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value, serialize::PodSerializer},
    sys as spa_sys,
    utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes},
};

use super::{BufferId, CaptureEvent, CaptureInfo, Events, Held, Raw, Shared, ToLoop, egl, fourcc_text};
use crate::VideoCodec;
use crate::video::{DmaBufFrame, DmaBufObject, DmaBufPlane, EncoderConfig, VaapiEncoder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenegotiateAction {
    AlreadyRejected,
    PruneAndRenegotiate,
    FallbackToMemory,
}

fn prune_modifier(offered: &mut Vec<(u32, Vec<u64>)>, fourcc: u32, rejected: u64) -> bool {
    if let Some((_, list)) = offered.iter_mut().find(|(f, _)| *f == fourcc) {
        let before = list.len();
        list.retain(|&m| m != rejected);
        if list.len() == before {
            // Compositor chose a modifier we did not offer: drop this fourcc so we do not loop.
            list.clear();
        }
    }
    offered.retain(|(_, list)| !list.is_empty());
    !offered.is_empty()
}

fn reject_dmabuf_modifier(
    offered: &mut Vec<(u32, Vec<u64>)>,
    rejected: &mut std::collections::HashSet<(u32, Option<u64>)>,
    format: Negotiated,
) -> RenegotiateAction {
    if !rejected.insert((format.fourcc, format.modifier)) {
        return RenegotiateAction::AlreadyRejected;
    }
    if let Some(modifier) = format.modifier
        && prune_modifier(offered, format.fourcc, modifier)
    {
        RenegotiateAction::PruneAndRenegotiate
    } else {
        RenegotiateAction::FallbackToMemory
    }
}

fn compute_dmabuf_crop(
    raw_x: i32,
    raw_y: i32,
    raw_w: u32,
    raw_h: u32,
    buf_w: u32,
    buf_h: u32,
) -> Option<crate::video::linux::DmaBufCrop> {
    if raw_w == 0 || raw_h == 0 || raw_x < 0 || raw_y < 0 {
        return None;
    }
    let x = raw_x as u32;
    let y = raw_y as u32;
    if x >= buf_w || y >= buf_h {
        return None;
    }
    let width = raw_w.min(buf_w - x);
    let height = raw_h.min(buf_h - y);
    if width == 0 || height == 0 || (x, y, width, height) == (0, 0, buf_w, buf_h) {
        return None;
    }
    Some(crate::video::linux::DmaBufCrop { x, y, width, height })
}

/// What the portal said, for `capture_ready`.
pub(super) struct Context {
    pub restore_token: Option<String>,
    pub source: &'static str,
    pub cursor: &'static str,
    pub portal_size: Option<(i32, i32)>,
    /// The most frames a second to ask of the compositor.
    pub max_fps: Option<u32>,
}

/// The formats offered, in order, with their DRM fourccs: those the video processor converts.
const FORMATS: [(VideoFormat, &[u8; 4]); 4] = [
    (VideoFormat::BGRx, b"XR24"),
    (VideoFormat::BGRA, b"AR24"),
    (VideoFormat::RGBx, b"XB24"),
    (VideoFormat::RGBA, b"AB24"),
];

/// Without a first frame this long after a format was agreed, `capture_ready` goes out anyway.
const READY_WITHOUT_FRAME: Duration = Duration::from_secs(3);
/// Without an agreed format this long after the stream was connected, the capture failed.
const NO_FORMAT: Duration = Duration::from_secs(15);
const TIMER: Duration = Duration::from_millis(250);

fn fourcc_of(format: VideoFormat) -> Option<u32> {
    FORMATS.iter().find(|(f, _)| *f == format).map(|(_, c)| u32::from_le_bytes(**c))
}

fn serialize(object: Object) -> Result<Vec<u8>, String> {
    PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object))
        .map(|(cursor, _)| cursor.into_inner())
        .map_err(|e| format!("pod: {e:?}"))
}

fn property(key: u32, value: Value) -> Property {
    Property { key, flags: PropertyFlags::empty(), value }
}

/// One EnumFormat: `format` with `modifiers` (DMA-BUF) or without (memory).
fn format_pod(format: VideoFormat, modifiers: Option<&[u64]>, max_fps: Option<u32>) -> Result<Vec<u8>, String> {
    let mut properties = vec![
        property(spa_sys::SPA_FORMAT_mediaType, Value::Id(Id(MediaType::Video.as_raw()))),
        property(spa_sys::SPA_FORMAT_mediaSubtype, Value::Id(Id(MediaSubtype::Raw.as_raw()))),
        property(spa_sys::SPA_FORMAT_VIDEO_format, Value::Id(Id(format.as_raw()))),
    ];
    if let Some(modifiers) = modifiers {
        let alternatives: Vec<i64> = modifiers.iter().map(|&m| m as i64).collect();
        properties.push(Property {
            key: spa_sys::SPA_FORMAT_VIDEO_modifier,
            flags: PropertyFlags::MANDATORY | PropertyFlags::DONT_FIXATE,
            value: Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum { default: alternatives[0], alternatives },
            ))),
        });
    }
    properties.push(property(
        spa_sys::SPA_FORMAT_VIDEO_size,
        Value::Choice(ChoiceValue::Rectangle(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: Rectangle { width: 1920, height: 1080 },
                min: Rectangle { width: 1, height: 1 },
                max: Rectangle { width: 8192, height: 8192 },
            },
        ))),
    ));
    properties.push(property(
        spa_sys::SPA_FORMAT_VIDEO_framerate,
        Value::Choice(ChoiceValue::Fraction(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: Fraction { num: 60, denom: 1 },
                min: Fraction { num: 0, denom: 1 },
                max: Fraction { num: 1000, denom: 1 },
            },
        ))),
    ));
    if let Some(fps) = max_fps {
        // At most the share's rate from the compositor.
        properties.push(property(
            spa_sys::SPA_FORMAT_VIDEO_maxFramerate,
            Value::Choice(ChoiceValue::Fraction(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range {
                    default: Fraction { num: fps, denom: 1 },
                    min: Fraction { num: 1, denom: 1 },
                    max: Fraction { num: fps, denom: 1 },
                },
            ))),
        ));
    }
    serialize(Object { type_: SpaTypes::ObjectParamFormat.as_raw(), id: ParamType::EnumFormat.as_raw(), properties })
}

/// The DMA-BUF modifiers to offer for each format, as `ask` (EGL) has them: none, which leaves
/// memory buffers alone, when the pictures are wanted in memory or the GPU does not say.
fn offered_modifiers(in_memory: bool, ask: impl FnOnce(&[u32]) -> Result<Vec<(u32, Vec<u64>)>, String>) -> Vec<(u32, Vec<u64>)> {
    if in_memory {
        tracing::info!("pictures are wanted in memory, offering memory buffers only");
        return Vec::new();
    }
    match ask(&FORMATS.map(|(_, c)| u32::from_le_bytes(*c))) {
        Ok(modifiers) => {
            for (fourcc, list) in &modifiers {
                tracing::info!(format = %fourcc_text(*fourcc), count = list.len(), "DMA-BUF modifiers offered");
            }
            modifiers
        }
        Err(message) => {
            tracing::warn!(%message, "no DMA-BUF modifiers, offering memory buffers only");
            Vec::new()
        }
    }
}

/// Every EnumFormat to offer: DMA-BUF ones first, then memory ones (as OBS orders them).
fn format_pods(modifiers: &[(u32, Vec<u64>)], memory_only: bool, max_fps: Option<u32>) -> Result<Vec<Vec<u8>>, String> {
    let mut pods = Vec::new();
    if !memory_only {
        for (format, fourcc) in FORMATS {
            let fourcc = u32::from_le_bytes(*fourcc);
            if let Some((_, list)) = modifiers.iter().find(|(f, list)| *f == fourcc && !list.is_empty()) {
                pods.push(format_pod(format, Some(list), max_fps)?);
            }
        }
    }
    for (format, _) in FORMATS {
        pods.push(format_pod(format, None, max_fps)?);
    }
    Ok(pods)
}

/// Buffers of the kinds `dmabuf` allows, a header for the corrupted flag, and video crop metadata.
fn buffer_pods(dmabuf: bool) -> Result<Vec<Vec<u8>>, String> {
    let types = if dmabuf {
        1 << spa_sys::SPA_DATA_DmaBuf
    } else {
        (1 << spa_sys::SPA_DATA_MemFd) | (1 << spa_sys::SPA_DATA_MemPtr)
    };
    // Stated as flags, any of which will do: a plain number would have to match the producer's mask exactly.
    let types = Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), ChoiceEnum::Flags { default: types, flags: Vec::new() })));
    let count = Value::Choice(ChoiceValue::Int(Choice(
        ChoiceFlags::empty(),
        ChoiceEnum::Range { default: 6, min: 2, max: 16 },
    )));
    let buffers = serialize(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            property(spa_sys::SPA_PARAM_BUFFERS_buffers, count),
            property(spa_sys::SPA_PARAM_BUFFERS_dataType, types),
        ],
    })?;
    let meta = |kind: u32, size: usize| {
        serialize(Object {
            type_: SpaTypes::ObjectParamMeta.as_raw(),
            id: ParamType::Meta.as_raw(),
            properties: vec![
                property(spa_sys::SPA_PARAM_META_type, Value::Id(Id(kind))),
                property(spa_sys::SPA_PARAM_META_size, Value::Int(size as i32)),
            ],
        })
    };
    let header = meta(spa_sys::SPA_META_Header, size_of::<spa_sys::spa_meta_header>())?;
    let crop = meta(spa_sys::SPA_META_VideoCrop, size_of::<spa_sys::spa_meta_region>())?;
    Ok(vec![buffers, header, crop])
}

fn pods(bytes: &[Vec<u8>]) -> Result<Vec<&Pod>, String> {
    bytes.iter().map(|b| Pod::from_bytes(b).ok_or_else(|| "pod parse".to_string())).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Negotiated {
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: Option<u64>,
}

/// Whether a newly agreed format needs its DMA-BUFs checked again: only for another format or
/// modifier, not for another size.
fn needs_check(before: Option<Negotiated>, now: Negotiated, verified: bool) -> bool {
    if now.modifier.is_none() {
        return false;
    }
    !verified || before.is_none_or(|b| (b.fourcc, b.modifier) != (now.fourcc, now.modifier))
}

/// Whether `buffer` is still the stream's, in the generation it was handed out in.
fn is_live(live: &HashMap<usize, u64>, buffer: BufferId) -> bool {
    live.get(&buffer.address) == Some(&buffer.generation)
}

/// What the loop's callbacks share on its thread.
struct Local {
    negotiated: Option<Negotiated>,
    /// The buffers PipeWire has given the stream, by address, with the generation each was
    /// added in.
    live: HashMap<usize, u64>,
    generation: u64,
    /// The current DMA-BUF format was imported once successfully, or there is nothing to check.
    verified: bool,
    /// The encoder the import check uses, kept for the next check.
    checker: Option<VaapiEncoder>,
    /// Remaining offered DMA-BUF `(fourcc, modifiers)` pairs after pruning rejected modifiers.
    offered: Vec<(u32, Vec<u64>)>,
    /// `(fourcc, modifier)` pairs already rejected so duplicate frames do not trigger repeated renegotiation.
    rejected: std::collections::HashSet<(u32, Option<u64>)>,
    ready: bool,
    streaming: bool,
    connected_at: Instant,
    format_at: Option<Instant>,
    /// What the capture ended with, once it has.
    over: Option<CaptureEvent>,
    /// Whether the first frame logged which clock it is timed by.
    clock_logged: bool,
}

/// How long before `now` (both CLOCK_MONOTONIC, in nanoseconds) the compositor composed a frame
/// whose header says `pts`, negative for a `pts` after `now`: the capture clock's window decides
/// whether it is trusted. `None` for a `pts` of 0 or less.
fn frame_age(pts: i64, now: u64) -> Option<i64> {
    let now = i64::try_from(now).ok()?;
    if pts <= 0 {
        return None;
    }
    Some(now - pts)
}

/// The compositor's time for a frame that arrived at `arrived` and is `age_ns` old (ahead of
/// the arrival when negative), as Windows does.
fn composed_at(arrived: Instant, age_ns: i64) -> Option<Instant> {
    let span = Duration::from_nanos(age_ns.unsigned_abs());
    if age_ns >= 0 { arrived.checked_sub(span) } else { arrived.checked_add(span) }
}

/// The `pts` of `buffer`'s header, `None` without one.
///
/// # Safety
/// `buffer` is a buffer just dequeued from the stream.
unsafe fn header_pts(buffer: *mut pw::sys::pw_buffer) -> Option<i64> {
    // SAFETY: a dequeued pw_buffer points to its spa_buffer and its metas.
    unsafe {
        let spa = (*buffer).buffer;
        if spa.is_null() || (*spa).metas.is_null() {
            return None;
        }
        let metas = std::slice::from_raw_parts((*spa).metas, (*spa).n_metas as usize);
        metas
            .iter()
            .find(|meta| {
                meta.type_ == spa_sys::SPA_META_Header && !meta.data.is_null() && meta.size as usize >= size_of::<spa_sys::spa_meta_header>()
            })
            .map(|meta| (*(meta.data as *const spa_sys::spa_meta_header)).pts)
    }
}

/// Frames the compositor flagged or left empty are given straight back.
///
/// # Safety
/// `buffer` is a buffer just dequeued from the stream.
unsafe fn usable(buffer: *mut pw::sys::pw_buffer) -> Option<&'static spa_sys::spa_data> {
    // SAFETY: a dequeued pw_buffer points to its spa_buffer, whose metas (when not null) and
    // datas hold n_metas and n_datas entries.
    unsafe {
        let spa = (*buffer).buffer;
        if spa.is_null() || (*spa).n_datas == 0 {
            return None;
        }
        // A null metas is no metas: a slice may not start at null, even an empty one.
        let metas = if (*spa).metas.is_null() { &[][..] } else { std::slice::from_raw_parts((*spa).metas, (*spa).n_metas as usize) };
        for meta in metas {
            if meta.type_ == spa_sys::SPA_META_Header && meta.size as usize >= size_of::<spa_sys::spa_meta_header>() {
                let header = &*(meta.data as *const spa_sys::spa_meta_header);
                if header.flags & spa_sys::SPA_META_HEADER_FLAG_CORRUPTED != 0 {
                    return None;
                }
            }
        }
        let data = &*(*spa).datas;
        if data.chunk.is_null() || (*data.chunk).flags & spa_sys::SPA_CHUNK_FLAG_CORRUPTED as i32 != 0 {
            return None;
        }
        // An empty chunk has no picture (a compositor may send one for the cursor alone).
        if (*data.chunk).size == 0 {
            return None;
        }
        Some(data)
    }
}

/// `format` narrowed to the `SPA_META_VideoCrop` region when a compositor places a smaller window
/// at the top left of a larger stream.
///
/// # Safety
/// `buffer` is a usable buffer.
unsafe fn cropped(buffer: *mut pw::sys::pw_buffer, format: Negotiated) -> Negotiated {
    // SAFETY: as for `usable`.
    unsafe {
        let spa = (*buffer).buffer;
        let metas = if (*spa).metas.is_null() { &[][..] } else { std::slice::from_raw_parts((*spa).metas, (*spa).n_metas as usize) };
        let crop = metas
            .iter()
            .find(|meta| meta.type_ == spa_sys::SPA_META_VideoCrop && !meta.data.is_null() && meta.size as usize >= size_of::<spa_sys::spa_meta_region>())
            .map(|meta| (*(meta.data as *const spa_sys::spa_meta_region)).region);
        match crop {
            Some(crop) if (crop.position.x, crop.position.y) == (0, 0) && crop.size.width > 0 && crop.size.height > 0 => {
                Negotiated { width: format.width.min(crop.size.width), height: format.height.min(crop.size.height), ..format }
            }
            _ => format,
        }
    }
}

unsafe fn dmabuf_crop(buffer: *mut pw::sys::pw_buffer, format: Negotiated) -> Option<crate::video::linux::DmaBufCrop> {
    // SAFETY: as for `usable`.
    unsafe {
        let spa = (*buffer).buffer;
        let metas = if (*spa).metas.is_null() { &[][..] } else { std::slice::from_raw_parts((*spa).metas, (*spa).n_metas as usize) };
        let crop = metas
            .iter()
            .find(|meta| meta.type_ == spa_sys::SPA_META_VideoCrop && !meta.data.is_null() && meta.size as usize >= size_of::<spa_sys::spa_meta_region>())
            .map(|meta| (*(meta.data as *const spa_sys::spa_meta_region)).region)?;
        compute_dmabuf_crop(crop.position.x, crop.position.y, crop.size.width, crop.size.height, format.width, format.height)
    }
}

fn dmabuf_object_size(stat_len: u64, maxsize: u32) -> usize {
    (stat_len as usize).max(maxsize as usize)
}

/// The DMA-BUF frame in `buffer`, its file descriptors duplicated.
///
/// # Safety
/// `buffer` is a usable buffer of DMA-BUF data.
unsafe fn dmabuf_frame(buffer: *mut pw::sys::pw_buffer, format: Negotiated, arrived: Instant) -> Result<DmaBufFrame, String> {
    // SAFETY: as for `usable`.
    unsafe {
        let spa = (*buffer).buffer;
        let datas = std::slice::from_raw_parts((*spa).datas, (*spa).n_datas as usize);
        let mut objects: Vec<DmaBufObject> = Vec::new();
        // The buffer behind each object, so planes of one buffer share it: a DCC modifier
        // gives several planes of one DMA-BUF, and the VA import takes a single object only.
        let mut buffers: Vec<(u64, u64)> = Vec::new();
        let mut planes = Vec::new();
        for (index, data) in datas.iter().enumerate() {
            if data.type_ != spa_sys::SPA_DATA_DmaBuf || data.chunk.is_null() {
                return Err(format!("plane {index} is not a DMA-BUF"));
            }
            if data.fd < 0 || data.fd > i32::MAX as i64 {
                return Err(format!("plane {index} has no file descriptor"));
            }
            let fd = BorrowedFd::borrow_raw(data.fd as i32).try_clone_to_owned().map_err(|e| format!("duplicate DMA-BUF: {e}"))?;
            let file = std::fs::File::from(fd);
            let meta = file.metadata().map_err(|e| format!("DMA-BUF stat: {e}"))?;
            let buffer = (std::os::unix::fs::MetadataExt::dev(&meta), std::os::unix::fs::MetadataExt::ino(&meta));
            let size = dmabuf_object_size(meta.len(), data.maxsize);
            let object = match buffers.iter().position(|b| *b == buffer) {
                Some(object) => {
                    objects[object].size = objects[object].size.max(size);
                    object
                }
                None => {
                    buffers.push(buffer);
                    objects.push(DmaBufObject {
                        fd: OwnedFd::from(file),
                        size,
                        modifier: format.modifier.unwrap_or(egl::DRM_FORMAT_MOD_INVALID),
                    });
                    objects.len() - 1
                }
            };
            let chunk = &*data.chunk;
            planes.push(DmaBufPlane { object, offset: chunk.offset as usize, pitch: chunk.stride.max(0) as usize });
        }
        let crop = dmabuf_crop(buffer, format);
        Ok(DmaBufFrame { width: format.width, height: format.height, fourcc: format.fourcc, objects, planes, crop, capture_time: arrived })
    }
}

/// Where the memory frame in `data` is, not copied yet, or `None` when it holds nothing.
///
/// # Safety
/// `data` is a mapped memory plane of a usable buffer.
unsafe fn memory_frame(data: &spa_sys::spa_data, format: Negotiated) -> Option<Raw> {
    // SAFETY: the stream maps memory buffers (MAP_BUFFERS), the chunk says what is valid.
    unsafe {
        let chunk = &*data.chunk;
        if data.data.is_null() || chunk.size == 0 || data.maxsize == 0 {
            return None;
        }
        let stride = chunk.stride.max(0) as usize;
        let offset = (chunk.offset % data.maxsize) as usize;
        let length = stride * format.height as usize;
        if stride < format.width as usize * 4 || offset + length > data.maxsize as usize {
            return None;
        }
        let start = (data.data as *const u8).add(offset) as usize;
        Some(Raw::Memory { width: format.width, height: format.height, fourcc: format.fourcc, stride, data: start })
    }
}

/// Opens an encoder for DMA-BUF import probing, falling back to AV1 when the driver has no H264
/// encode config.
fn open_import_checker<T, E>(mut open: impl FnMut(VideoCodec) -> Result<T, E>) -> Result<T, E> {
    open(VideoCodec::H264).or_else(|_| open(VideoCodec::Av1))
}

/// Imports one frame without encoding it, to find out whether the compositor's buffers work.
/// The encoder is made once and kept in `checker` for later checks.
fn check_import(checker: &mut Option<VaapiEncoder>, frame: &DmaBufFrame) -> Result<(), String> {
    let encoder = match checker {
        Some(encoder) => encoder,
        None => {
            // The codec does not matter to an import, but a driver may encode only one of the two.
            let config = EncoderConfig { width: 4096, height: 4096, fps: 60, start_bitrate: 1_000_000, filler: false };
            let made = open_import_checker(|codec| VaapiEncoder::with_codec(config, codec));
            checker.insert(made.map_err(|e| e.to_string())?)
        }
    };
    encoder.try_import(frame).map_err(|e| e.to_string())
}

/// Verifies DMA-BUF import for a negotiated format; on failure requests memory buffers once and
/// drops further unchecked DMA-BUF frames while PipeWire renegotiates.
#[cfg(test)]
fn verify_dmabuf_import(
    verified: &mut bool,
    shared: &Shared,
    frame: &DmaBufFrame,
    format: Negotiated,
    check: impl FnOnce() -> Result<(), String>,
) -> bool {
    if *verified {
        return true;
    }
    // Memory was already requested: drop unchecked DMA-BUF frames while renegotiation completes.
    if shared.memory.load(Ordering::SeqCst) {
        return false;
    }
    let began = Instant::now();
    match check() {
        Ok(()) => {
            tracing::info!(
                ms = began.elapsed().as_millis() as u64,
                planes = frame.planes.len(),
                objects = frame.objects.len(),
                "the compositor's DMA-BUFs import"
            );
            *verified = true;
            true
        }
        Err(message) => {
            tracing::error!(
                %message,
                planes = frame.planes.len(),
                objects = frame.objects.len(),
                format = %fourcc_text(format.fourcc),
                modifier = ?format.modifier.map(|m| format!("{m:#018x}")),
                "THE COMPOSITOR'S DMA-BUFS DO NOT IMPORT, falling back to memory buffers"
            );
            shared.ask_for_memory();
            false
        }
    }
}

/// Runs the stream until it ends or the capture is stopped. An error before frames flowed is
/// the capture failing.
pub(super) fn run(remote: OwnedFd, node_id: u32, context: Context, shared: Arc<Shared>, events: Events) -> Result<(), String> {
    let in_memory = shared.memory.load(Ordering::SeqCst);
    let modifiers = offered_modifiers(in_memory, egl::modifiers);
    let formats = format_pods(&modifiers, modifiers.is_empty(), context.max_fps)?;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("PipeWire loop: {e}"))?;
    let pw_context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| format!("PipeWire context: {e}"))?;
    let core = pw_context.connect_fd_rc(remote, None).map_err(|e| format!("PipeWire remote: {e}"))?;
    let stream = pw::stream::StreamRc::new(
        core.clone(),
        "pylon-screen",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(|e| format!("PipeWire stream: {e}"))?;

    let local = Rc::new(RefCell::new(Local {
        negotiated: None,
        live: HashMap::new(),
        generation: 0,
        verified: false,
        checker: None,
        offered: modifiers.clone(),
        rejected: std::collections::HashSet::new(),
        ready: false,
        streaming: false,
        connected_at: Instant::now(),
        format_at: None,
        over: None,
        clock_logged: false,
    }));
    let context = Rc::new(context);

    // Ends the loop with `event`, once.
    let end = {
        let local = local.clone();
        let mainloop = mainloop.clone();
        move |event: CaptureEvent| {
            let mut local = local.borrow_mut();
            if local.over.is_none() {
                local.over = Some(event);
            }
            mainloop.quit();
        }
    };
    let end = Rc::new(end);

    let ready = {
        let local = local.clone();
        let context = context.clone();
        let events = events.clone();
        move || {
            let mut l = local.borrow_mut();
            let Some(format) = l.negotiated else { return };
            if l.ready {
                return;
            }
            l.ready = true;
            let info = CaptureInfo {
                width: format.width,
                height: format.height,
                fourcc: format.fourcc,
                modifier: format.modifier,
                dmabuf: format.modifier.is_some(),
                restore_token: context.restore_token.clone(),
                source: context.source,
                cursor: context.cursor,
            };
            tracing::info!(
                width = info.width,
                height = info.height,
                format = %fourcc_text(info.fourcc),
                modifier = ?info.modifier.map(|m| format!("{m:#018x}")),
                buffers = if info.dmabuf { "dmabuf" } else { "memory" },
                verified = l.verified,
                source = info.source,
                cursor = info.cursor,
                portal_size = ?context.portal_size,
                "capture ready"
            );
            drop(l);
            events(CaptureEvent::Ready(info));
        }
    };
    let ready = Rc::new(ready);

    let _core_listener = {
        let end = end.clone();
        let local = local.clone();
        core.add_listener_local()
            .error(move |id, _seq, res, message| {
                tracing::warn!(id, res, message, "PipeWire core error");
                if id == pw::core::PW_ID_CORE {
                    let ready = local.borrow().ready;
                    end(if ready { CaptureEvent::Ended } else { CaptureEvent::Failed(format!("PipeWire: {message}")) });
                }
            })
            .register()
    };

    let _listener = {
        let (l1, l2, l3, l4, l5) = (local.clone(), local.clone(), local.clone(), local.clone(), local.clone());
        let (s1, s2, s3) = (shared.clone(), shared.clone(), shared.clone());
        let (end1, ready1) = (end.clone(), ready.clone());
        let events = events.clone();
        let max_fps_for_renegotiate = context.max_fps;
        stream
            .add_local_listener_with_user_data(())
            .state_changed(move |_stream, _, old, new| {
                tracing::info!(?old, ?new, "capture stream");
                let mut l = l1.borrow_mut();
                match new {
                    pw::stream::StreamState::Streaming => l.streaming = true,
                    pw::stream::StreamState::Error(message) => {
                        let ready = l.ready;
                        drop(l);
                        end1(if ready { CaptureEvent::Ended } else { CaptureEvent::Failed(format!("PipeWire stream: {message}")) });
                    }
                    pw::stream::StreamState::Unconnected if l.streaming || l.ready => {
                        drop(l);
                        end1(CaptureEvent::Ended);
                    }
                    _ => {}
                }
            })
            .param_changed(move |stream, _, id, param| {
                let Some(param) = param else { return };
                if id != ParamType::Format.as_raw() {
                    return;
                }
                let mut info = VideoInfoRaw::new();
                if let Err(error) = info.parse(param) {
                    tracing::warn!(?error, "capture format did not parse");
                    return;
                }
                let has_modifier = param
                    .as_object()
                    .ok()
                    .and_then(|object| object.find_prop(Id(spa_sys::SPA_FORMAT_VIDEO_modifier)))
                    .is_some();
                let Some(fourcc) = fourcc_of(info.format()) else {
                    tracing::warn!(format = ?info.format(), "capture format is not one offered");
                    return;
                };
                let size = info.size();
                let format = Negotiated {
                    width: size.width,
                    height: size.height,
                    fourcc,
                    modifier: has_modifier.then(|| info.modifier()),
                };
                let mut l = l2.borrow_mut();
                let before = l.negotiated.replace(format);
                l.verified = !needs_check(before, format, l.verified);
                l.format_at = Some(Instant::now());
                let was_ready = l.ready;
                drop(l);
                tracing::info!(
                    width = format.width,
                    height = format.height,
                    format = %fourcc_text(fourcc),
                    modifier = ?format.modifier.map(|m| format!("{m:#018x}")),
                    framerate = ?info.framerate(),
                    max_framerate = ?info.max_framerate(),
                    buffers = if has_modifier { "dmabuf" } else { "memory" },
                    "capture format"
                );
                if let Ok(mut state) = s1.state.lock() {
                    state.path = if has_modifier { "dmabuf" } else { "memory" };
                }
                if was_ready && before.is_some_and(|b| (b.width, b.height) != (format.width, format.height)) {
                    events(CaptureEvent::Changed { width: format.width, height: format.height });
                }
                match buffer_pods(has_modifier).and_then(|bytes| {
                    let mut params = pods(&bytes)?;
                    stream.update_params(&mut params).map_err(|e| format!("buffer params: {e}"))
                }) {
                    Ok(()) => {}
                    Err(message) => tracing::error!(%message, "capture buffers"),
                }
            })
            .add_buffer(move |_stream, _, buffer| {
                let mut l = l3.borrow_mut();
                l.generation += 1;
                let generation = l.generation;
                l.live.insert(buffer as usize, generation);
            })
            .remove_buffer(move |_stream, _, buffer| {
                let removed = l4.borrow_mut().live.remove(&(buffer as usize));
                // Under the lock: a memory frame being copied is copied before its buffer goes.
                if let Ok(mut state) = s2.state.lock()
                    && let Some(generation) = removed
                    && state.pending.as_ref().is_some_and(|held| held.buffer == Some(BufferId { address: buffer as usize, generation }))
                {
                    state.pending = None;
                    state.pending_composed = None;
                }
            })
            .process(move |stream, _| {
                loop {
                    // SAFETY: buffers are dequeued and queued on this thread only.
                    let buffer = unsafe { stream.dequeue_raw_buffer() };
                    if buffer.is_null() {
                        break;
                    }
                    let arrived = Instant::now();
                    // The compositor's time for the frame against the same clock now.
                    // SAFETY: just dequeued; the stream is this callback's own.
                    let age = unsafe { header_pts(buffer).and_then(|pts| frame_age(pts, pw::sys::pw_stream_get_nsec(stream.as_raw_ptr()))) };
                    // SAFETY: just dequeued.
                    let queue = || unsafe { stream.queue_raw_buffer(buffer) };
                    let (Some(format), Some(generation)) = ({
                        let l = l5.borrow();
                        (l.negotiated, l.live.get(&(buffer as usize)).copied())
                    }) else {
                        queue();
                        continue;
                    };
                    let id = BufferId { address: buffer as usize, generation };
                    // SAFETY: just dequeued.
                    let Some(data) = (unsafe { usable(buffer) }) else {
                        queue();
                        continue;
                    };
                    let held = if data.type_ == spa_sys::SPA_DATA_DmaBuf {
                        let handle_reject = |l: &mut Local, reason: &str| {
                            match reject_dmabuf_modifier(&mut l.offered, &mut l.rejected, format) {
                                RenegotiateAction::AlreadyRejected => {}
                                RenegotiateAction::PruneAndRenegotiate => {
                                    tracing::warn!(
                                        reason,
                                        format = %fourcc_text(format.fourcc),
                                        modifier = ?format.modifier.map(|m| format!("{m:#018x}")),
                                        remaining_formats = l.offered.len(),
                                        "DMA-BUF rejected; pruning modifier and renegotiating"
                                    );
                                    let updated = format_pods(&l.offered, false, max_fps_for_renegotiate).and_then(|bytes| {
                                        let mut params = pods(&bytes)?;
                                        stream.update_params(&mut params).map_err(|e| format!("renegotiate formats: {e}"))
                                    });
                                    if let Err(err) = updated {
                                        tracing::error!(%err, "DMA-BUF renegotiation failed; falling back to memory buffers");
                                        s3.ask_for_memory();
                                    }
                                }
                                RenegotiateAction::FallbackToMemory => {
                                    tracing::error!(
                                        reason,
                                        format = %fourcc_text(format.fourcc),
                                        modifier = ?format.modifier.map(|m| format!("{m:#018x}")),
                                        "no DMA-BUF modifiers remain; falling back to memory buffers"
                                    );
                                    s3.ask_for_memory();
                                }
                            }
                        };
                        // SAFETY: a usable buffer of DMA-BUF data.
                        let frame = match unsafe { dmabuf_frame(buffer, format, arrived) } {
                            Ok(frame) => frame,
                            Err(message) => {
                                tracing::warn!(%message, "capture buffer failed to extract; renegotiating");
                                let mut l = l5.borrow_mut();
                                handle_reject(&mut l, &message);
                                queue();
                                continue;
                            }
                        };
                        let ok = {
                            let mut l = l5.borrow_mut();
                            if l.verified {
                                true
                            } else if s3.memory.load(Ordering::SeqCst) {
                                false
                            } else {
                                let began = Instant::now();
                                let res = check_import(&mut l.checker, &frame);
                                match res {
                                    Ok(()) => {
                                        tracing::info!(
                                            ms = began.elapsed().as_millis() as u64,
                                            planes = frame.planes.len(),
                                            objects = frame.objects.len(),
                                            "the compositor's DMA-BUFs import"
                                        );
                                        l.verified = true;
                                        true
                                    }
                                    Err(message) => {
                                        handle_reject(&mut l, &message);
                                        false
                                    }
                                }
                            }
                        };
                        if !ok {
                            queue();
                            continue;
                        }
                        Held { buffer: Some(id), raw: Raw::DmaBuf(frame), arrived }
                    } else if data.type_ == spa_sys::SPA_DATA_MemFd || data.type_ == spa_sys::SPA_DATA_MemPtr {
                        // Held, not copied: only the frame the pipeline takes is copied.
                        // SAFETY: a mapped memory plane of a usable buffer.
                        let Some(raw) = (unsafe { memory_frame(data, cropped(buffer, format)) }) else {
                            queue();
                            continue;
                        };
                        Held { buffer: Some(id), raw, arrived }
                    } else {
                        queue();
                        continue;
                    };
                    // Pass raw arrival and compositor timestamps; `CaptureClock::stamp` runs only
                    // when a producer actually takes the frame so dropped frames never advance it.
                    let composed = age.and_then(|age| composed_at(arrived, age));
                    {
                        let mut l = l5.borrow_mut();
                        if !std::mem::replace(&mut l.clock_logged, true) {
                            tracing::info!(
                                clock = if composed.is_some() { "compositor" } else { "arrival" },
                                age_us = ?age.map(|age| age / 1000),
                                "capture clock"
                            );
                        }
                    }

                    let replaced = match s3.state.lock() {
                        Ok(mut state) => state.offer_composed(held, composed),
                        Err(_) => None,
                    };
                    s3.changed.notify_all();
                    if let Some(old) = replaced
                        && is_live(&l5.borrow().live, old)
                    {
                        // SAFETY: a live buffer this stream dequeued and still held.
                        unsafe { stream.queue_raw_buffer(old.address as *mut pw::sys::pw_buffer) };
                    }
                    ready1();
                }
            })
            .register()
            .map_err(|e| format!("PipeWire listener: {e}"))?
    };

    let (to_loop, from_others) = pw::channel::channel::<ToLoop>();
    if let Ok(mut slot) = shared.to_loop.lock() {
        *slot = Some(to_loop);
    }
    let _receiver = {
        let stream = stream.clone();
        let local = local.clone();
        let quit = mainloop.clone();
        let modifiers = modifiers.clone();
        let max_fps = context.max_fps;
        from_others.attach(mainloop.loop_(), move |message| match message {
            ToLoop::Release(buffer) => {
                // A buffer of an earlier generation is gone, even if a new one has its address.
                if is_live(&local.borrow().live, buffer) {
                    // SAFETY: a live buffer of this stream that the pipeline was given.
                    unsafe { stream.queue_raw_buffer(buffer.address as *mut pw::sys::pw_buffer) };
                }
            }
            ToLoop::Stop => quit.quit(),
            ToLoop::Memory => {
                let result = format_pods(&modifiers, true, max_fps).and_then(|bytes| {
                    let mut params = pods(&bytes)?;
                    stream.update_params(&mut params).map_err(|e| format!("memory formats: {e}"))
                });
                if let Err(message) = result {
                    tracing::error!(%message, "capture could not ask for memory buffers");
                }
            }
        })
    };

    // Asked for after the formats were chosen and before there was a channel to say so.
    if !in_memory && shared.memory.load(Ordering::SeqCst) {
        shared.send(ToLoop::Memory);
    }

    // Stop and the time limits, looked at a few times a second.
    let timer = {
        let local = local.clone();
        let shared = shared.clone();
        let end = end.clone();
        let ready = ready.clone();
        mainloop.loop_().add_timer(move |_| {
            if shared.stop.load(Ordering::Relaxed) {
                end(CaptureEvent::Ended);
                return;
            }
            let (has_format, is_ready, format_at, connected_at) = {
                let l = local.borrow();
                (l.negotiated.is_some(), l.ready, l.format_at, l.connected_at)
            };
            if is_ready {
                return;
            }
            if let Some(at) = format_at
                && at.elapsed() >= READY_WITHOUT_FRAME
            {
                tracing::warn!("no frame since the format was agreed, ready without one");
                ready();
            } else if !has_format && connected_at.elapsed() >= NO_FORMAT {
                end(CaptureEvent::Failed(format!("no format agreed with the compositor within {} s", NO_FORMAT.as_secs())));
            }
        })
    };
    timer.update_timer(Some(TIMER), Some(TIMER)).into_result().map_err(|e| format!("timer: {e}"))?;

    let mut params = pods(&formats)?;
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node_id),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("PipeWire connect: {e}"))?;
    local.borrow_mut().connected_at = Instant::now();
    tracing::info!(node_id, offered = formats.len(), "capture stream connecting");

    mainloop.run();

    let over = local.borrow_mut().over.take();
    if let Ok(mut slot) = shared.to_loop.lock() {
        *slot = None;
    }
    // A memory frame points into a buffer that the disconnect unmaps.
    if let Ok(mut state) = shared.state.lock() {
        state.pending = None;
    }
    let _ = stream.disconnect();
    let stopped = shared.stop.load(Ordering::Relaxed);
    match over {
        Some(CaptureEvent::Failed(message)) => Err(message),
        Some(CaptureEvent::Ended) if !stopped => {
            tracing::info!("screen capture ended");
            events(CaptureEvent::Ended);
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_new_format_or_modifier_is_checked_again() {
        let xr24 = u32::from_le_bytes(*b"XR24");
        let ar24 = u32::from_le_bytes(*b"AR24");
        let dmabuf = |width, fourcc, modifier| Negotiated { width, height: 900, fourcc, modifier: Some(modifier) };
        let first = dmabuf(1000, xr24, 7);
        assert!(needs_check(None, first, false));
        // A resize of a checked format: no new check.
        assert!(!needs_check(Some(first), dmabuf(1100, xr24, 7), true));
        // Not checked yet, or failed: checked.
        assert!(needs_check(Some(first), dmabuf(1100, xr24, 7), false));
        assert!(needs_check(Some(first), dmabuf(1000, ar24, 7), true));
        assert!(needs_check(Some(first), dmabuf(1000, xr24, 8), true));
        // Memory buffers have nothing to check.
        assert!(!needs_check(Some(first), Negotiated { modifier: None, ..first }, false));
        let memory = Negotiated { modifier: None, ..first };
        assert!(needs_check(Some(memory), first, true));
    }

    /// On the GPU: run with `--ignored`. Pattern DMA-BUFs of several sizes through one checker.
    #[test]
    #[ignore]
    fn gpu_one_checker_for_several_sizes() {
        use crate::{
            SourceControl,
            video::{FrameProducer, PatternKind, PatternProducer, Produced},
        };
        let control = SourceControl::default();
        let mut checker = None;
        for (w, h) in [(1000, 900), (1100, 950), (1200, 1000), (1000, 900)] {
            let Produced::Frame(frame) = PatternProducer::new(w, h, 60, false, PatternKind::Screen).unwrap().next_frame(&control, Instant::now()).unwrap()
            else {
                panic!("no pattern frame");
            };
            let began = Instant::now();
            check_import(&mut checker, &frame).unwrap();
            eprintln!("{w}x{h} checked in {:.1} ms", began.elapsed().as_secs_f64() * 1000.0);
        }
        assert!(checker.is_some());
    }

    #[test]
    fn a_frame_age_comes_from_a_positive_pts_before_or_after_now() {
        let now = 5_000_000_000u64;
        assert_eq!(frame_age(4_996_000_000, now), Some(4_000_000));
        assert_eq!(frame_age(now as i64, now), Some(0));
        // A pts of 0 or less is no time.
        assert_eq!(frame_age(0, now), None);
        assert_eq!(frame_age(-1, now), None);
        assert_eq!(frame_age(1, u64::MAX), None);
        // Old, but an age: the capture clock decides it is too old.
        assert_eq!(frame_age(1, now), Some(now as i64 - 1));
        // After now: an age ahead, for the capture clock to judge.
        assert_eq!(frame_age(now as i64 + 1, now), Some(-1));
        assert_eq!(frame_age(5_010_000_000, now), Some(-10_000_000));
    }

    #[test]
    fn a_pts_ahead_of_now_is_trusted_within_the_capture_clocks_window() {
        use crate::video::timing::CaptureClock;
        // A compositor that stamps the time a frame is shown, as Windows does.
        let arrived = Instant::now() + Duration::from_secs(10);
        let ms = |v: u64| Duration::from_millis(v);
        assert_eq!(composed_at(arrived, 4_000_000), Some(arrived - ms(4)));
        assert_eq!(composed_at(arrived, -10_000_000), Some(arrived + ms(10)));
        let mut clock = CaptureClock::default();
        // 10 ms ahead: the capture time as such.
        assert_eq!(clock.stamp(arrived, composed_at(arrived, -10_000_000)), arrived + ms(10));
        assert_eq!(clock.untimed, 0);
        // 60 ms ahead: past the 50 ms window, timed by the arrival.
        let later = arrived + ms(100);
        assert_eq!(clock.stamp(later, composed_at(later, -60_000_000)), later);
        assert_eq!(clock.untimed, 1);
    }

    #[test]
    fn a_buffer_of_an_earlier_generation_is_not_live() {
        let mut live = HashMap::new();
        live.insert(0x1000, 3);
        assert!(is_live(&live, BufferId { address: 0x1000, generation: 3 }));
        // Removed and added again at the same address: a late release of the old one is refused.
        live.insert(0x1000, 9);
        assert!(!is_live(&live, BufferId { address: 0x1000, generation: 3 }));
        assert!(!is_live(&live, BufferId { address: 0x2000, generation: 9 }));
    }

    /// Whether each EnumFormat in `pods` names modifiers, which makes it an offer of DMA-BUFs.
    fn with_modifiers(bytes: &[Vec<u8>]) -> Vec<bool> {
        pods(bytes).unwrap().iter().map(|pod| pod.as_object().unwrap().find_prop(Id(spa_sys::SPA_FORMAT_VIDEO_modifier)).is_some()).collect()
    }

    #[test]
    fn without_egl_or_with_memory_asked_for_only_memory_buffers_are_offered() {
        let offers = |modifiers: Vec<(u32, Vec<u64>)>| with_modifiers(&format_pods(&modifiers, modifiers.is_empty(), Some(60)).unwrap());
        let gpu = |fourccs: &[u32]| Ok(fourccs.iter().map(|&fourcc| (fourcc, vec![7, egl::DRM_FORMAT_MOD_INVALID])).collect());
        // The four formats as DMA-BUFs, then as memory.
        assert_eq!(offers(offered_modifiers(false, gpu)), [[true; 4], [false; 4]].concat());
        // No libEGL on the machine.
        assert_eq!(offers(offered_modifiers(false, egl::tests::modifiers_without_the_library)), [false; 4]);
        // Asked for memory, the GPU is not even asked.
        assert_eq!(offers(offered_modifiers(true, |_| panic!("asked"))), [false; 4]);
    }

    #[test]
    fn a_buffer_without_a_metas_array_is_judged_by_its_data_alone() {
        // SAFETY: all zeros is a valid spa_data and pw_buffer, plain C data.
        let (mut data, mut buffer): (spa_sys::spa_data, pw::sys::pw_buffer) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        let mut chunk = spa_sys::spa_chunk { offset: 0, size: 16, stride: 16, flags: 0 };
        data.type_ = spa_sys::SPA_DATA_MemPtr;
        data.chunk = &mut chunk;
        let datas: *mut spa_sys::spa_data = &mut data;
        let mut spa = spa_sys::spa_buffer { n_metas: 0, n_datas: 1, metas: std::ptr::null_mut(), datas };
        buffer.buffer = &mut spa;
        // SAFETY: every pointer in the buffer is to a local that outlives the call.
        let usable = unsafe { usable(&mut buffer) };
        assert!(usable.is_some_and(|data| std::ptr::eq(data, datas)));
    }

    /// Metadata types requested in `buffer_pods`.
    fn metas_asked_for(dmabuf: bool) -> Vec<u32> {
        use pw::spa::pod::deserialize::PodDeserializer;
        buffer_pods(dmabuf)
            .unwrap()
            .iter()
            .filter_map(|bytes| match PodDeserializer::deserialize_any_from(bytes).unwrap().1 {
                Value::Object(object) if object.id == ParamType::Meta.as_raw() => {
                    object.properties.iter().find(|p| p.key == spa_sys::SPA_PARAM_META_type).map(|p| match p.value {
                        Value::Id(Id(kind)) => kind,
                        ref other => panic!("{other:?}"),
                    })
                }
                _ => None,
            })
            .collect()
    }

    /// Compositors whose stream is larger than the shared window report the window bounds via
    /// `SPA_META_VideoCrop`, which is only attached when requested in `buffer_pods`.
    #[test]
    fn buffer_pods_request_video_crop_metadata() {
        assert!(metas_asked_for(true).contains(&spa_sys::SPA_META_VideoCrop), "asked for {:?}", metas_asked_for(true));
        assert!(metas_asked_for(false).contains(&spa_sys::SPA_META_VideoCrop), "asked for {:?}", metas_asked_for(false));
    }

    /// An 8x6 window at (0, 0) inside a 16x12 stream must be cropped to the window bounds on the
    /// memory capture path.
    #[test]
    fn memory_capture_applies_video_crop_region() {
        const WINDOW: u8 = 200;
        let (stream, window) = ((16u32, 12u32), (8u32, 6u32));
        let stride = stream.0 as usize * 4;
        let mut bytes = vec![0u8; stride * stream.1 as usize];
        for y in 0..window.1 as usize {
            bytes[y * stride..][..window.0 as usize * 4].fill(WINDOW);
        }
        // SAFETY: all zeros is valid for these plain C structures.
        let (mut data, mut buffer): (spa_sys::spa_data, pw::sys::pw_buffer) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        let mut chunk = spa_sys::spa_chunk { offset: 0, size: bytes.len() as u32, stride: stride as i32, flags: 0 };
        data.type_ = spa_sys::SPA_DATA_MemPtr;
        data.chunk = &mut chunk;
        data.data = bytes.as_mut_ptr().cast();
        data.maxsize = bytes.len() as u32;
        let mut crop = spa_sys::spa_meta_region {
            region: spa_sys::spa_region {
                position: spa_sys::spa_point { x: 0, y: 0 },
                size: spa_sys::spa_rectangle { width: window.0, height: window.1 },
            },
        };
        let mut meta = spa_sys::spa_meta {
            type_: spa_sys::SPA_META_VideoCrop,
            size: size_of::<spa_sys::spa_meta_region>() as u32,
            data: (&raw mut crop).cast(),
        };
        let mut spa = spa_sys::spa_buffer { n_metas: 1, n_datas: 1, metas: &mut meta, datas: &mut data };
        buffer.buffer = &mut spa;
        let format = Negotiated { width: stream.0, height: stream.1, fourcc: u32::from_le_bytes(*b"XR24"), modifier: None };
        // SAFETY: every pointer in the buffer is to a local that outlives the calls.
        let raw = unsafe {
            let data = usable(&mut buffer).unwrap();
            memory_frame(data, cropped(&mut buffer, format)).unwrap()
        };
        let Raw::Memory { width, height, stride, data, .. } = raw else { panic!("expected memory frame") };
        // SAFETY: inside `bytes`, as `memory_frame` checked.
        let shown = (0..height as usize)
            .flat_map(|y| unsafe { std::slice::from_raw_parts((data + y * stride) as *const u8, width as usize * 4) })
            .filter(|&&b| b == WINDOW)
            .count();
        let share = 100 * shown / (width as usize * height as usize * 4);
        assert_eq!((width, height, share), (window.0, window.1, 100), "size and percent of picture occupied by the cropped window");
    }

    /// After a failed DMA-BUF import requests memory buffers, further unchecked DMA-BUF frames
    /// arriving before renegotiation completes must be dropped without sending duplicate requests.
    #[test]
    fn failed_dmabuf_import_requests_memory_buffers_only_once() {
        let shared = Shared::default();
        let format = Negotiated { width: 1280, height: 720, fourcc: u32::from_le_bytes(*b"XR24"), modifier: Some(0) };
        let frame = DmaBufFrame {
            width: format.width,
            height: format.height,
            fourcc: format.fourcc,
            objects: Vec::new(),
            planes: Vec::new(),
            crop: None,
            capture_time: Instant::now(),
        };
        let mut verified = false;
        let mut checks = 0usize;
        for _ in 0..3 {
            let ok = verify_dmabuf_import(&mut verified, &shared, &frame, format, || {
                checks += 1;
                Err("import unsupported".into())
            });
            assert!(!ok);
        }
        assert_eq!(checks, 1, "import check should not re-run after memory fallback was requested");
        assert_eq!(*shared.sent.lock().unwrap(), vec![ToLoop::Memory], "memory fallback should be requested once");
    }

    /// Drivers without H264 encode support (such as free-codec-only Mesa builds with AV1) must fall
    /// back to AV1 when opening the DMA-BUF import checker instead of forcing memory capture.
    #[test]
    fn import_checker_falls_back_to_av1_when_h264_unavailable() {
        let mut tried = Vec::new();
        let chosen = open_import_checker(|codec| {
            tried.push(codec);
            match codec {
                VideoCodec::H264 => Err("no H264 encode config"),
                VideoCodec::Av1 => Ok(codec),
                _ => Err("unexpected codec"),
            }
        });
        assert_eq!(chosen, Ok(VideoCodec::Av1));
        assert_eq!(tried, vec![VideoCodec::H264, VideoCodec::Av1]);
    }

    #[test]
    fn prune_modifier_renegotiates_before_falling_back_to_memory() {
        let xr24 = u32::from_le_bytes(*b"XR24");
        let ar24 = u32::from_le_bytes(*b"AR24");
        let mut offered = vec![(xr24, vec![7, egl::DRM_FORMAT_MOD_INVALID]), (ar24, vec![9])];
        let mut rejected = std::collections::HashSet::new();
        let fmt = |fourcc, modifier| Negotiated { width: 1280, height: 720, fourcc, modifier: Some(modifier) };

        // First rejection prunes modifier 7 from XR24 and requests renegotiation.
        assert_eq!(reject_dmabuf_modifier(&mut offered, &mut rejected, fmt(xr24, 7)), RenegotiateAction::PruneAndRenegotiate);
        assert_eq!(offered[0], (xr24, vec![egl::DRM_FORMAT_MOD_INVALID]));

        // Repeated frame with the already-rejected modifier is ignored while renegotiating.
        assert_eq!(reject_dmabuf_modifier(&mut offered, &mut rejected, fmt(xr24, 7)), RenegotiateAction::AlreadyRejected);

        // Unlisted modifier clears that fourcc's list so negotiation cannot loop forever.
        assert_eq!(reject_dmabuf_modifier(&mut offered, &mut rejected, fmt(xr24, 99)), RenegotiateAction::PruneAndRenegotiate);
        assert_eq!(offered, vec![(ar24, vec![9])]);

        // Pruning the very last modifier across all formats falls back to memory.
        assert_eq!(reject_dmabuf_modifier(&mut offered, &mut rejected, fmt(ar24, 9)), RenegotiateAction::FallbackToMemory);
        assert!(offered.is_empty());
    }

    #[test]
    fn compute_dmabuf_crop_clamps_nonzero_origin_and_skips_full_frame() {
        assert_eq!(compute_dmabuf_crop(0, 0, 1920, 1080, 1920, 1080), None);
        assert_eq!(
            compute_dmabuf_crop(16, 8, 1280, 720, 1920, 1080),
            Some(crate::video::linux::DmaBufCrop { x: 16, y: 8, width: 1280, height: 720 })
        );
        assert_eq!(
            compute_dmabuf_crop(100, 50, 2000, 2000, 1920, 1080),
            Some(crate::video::linux::DmaBufCrop { x: 100, y: 50, width: 1820, height: 1030 })
        );
        assert_eq!(compute_dmabuf_crop(-1, 0, 100, 100, 1920, 1080), None);
        assert_eq!(compute_dmabuf_crop(1920, 0, 100, 100, 1920, 1080), None);
        assert_eq!(compute_dmabuf_crop(0, 0, 0, 100, 1920, 1080), None);
    }

    /// As a plain number PipeWire requires the producer to match the exact combined mask rather
    /// than accepting any listed memory kind.
    #[test]
    fn buffer_data_types_are_stated_as_flags_for_memory_and_dmabuf() {
        use pw::spa::pod::deserialize::PodDeserializer;

        let cases = [
            (false, (1 << spa_sys::SPA_DATA_MemFd) | (1 << spa_sys::SPA_DATA_MemPtr)),
            (true, 1 << spa_sys::SPA_DATA_DmaBuf),
        ];
        for (dmabuf, expected) in cases {
            let bytes = buffer_pods(dmabuf).unwrap();
            let (_, Value::Object(object)) = PodDeserializer::deserialize_any_from(&bytes[0]).unwrap() else {
                panic!("buffer pod is not an object");
            };
            let kinds = object
                .properties
                .iter()
                .find(|p| p.key == spa_sys::SPA_PARAM_BUFFERS_dataType)
                .map(|p| &p.value);
            let Some(Value::Choice(ChoiceValue::Int(Choice(_, ChoiceEnum::Flags { default, .. })))) = kinds else {
                panic!("dmabuf={dmabuf}: expected ChoiceEnum::Flags, got {kinds:?}");
            };
            assert_eq!(*default, expected, "dmabuf={dmabuf}");
        }
    }

    #[test]
    fn buffer_pods_request_six_buffers_in_range() {
        use pw::spa::pod::deserialize::PodDeserializer;

        for dmabuf in [false, true] {
            let bytes = buffer_pods(dmabuf).unwrap();
            let (_, Value::Object(object)) = PodDeserializer::deserialize_any_from(&bytes[0]).unwrap() else {
                panic!("buffer pod is not an object");
            };
            let count = object
                .properties
                .iter()
                .find(|p| p.key == spa_sys::SPA_PARAM_BUFFERS_buffers)
                .map(|p| &p.value);
            let Some(Value::Choice(ChoiceValue::Int(Choice(_, ChoiceEnum::Range { default, min, max })))) = count else {
                panic!("dmabuf={dmabuf}: expected ChoiceEnum::Range for buffer count, got {count:?}");
            };
            assert_eq!((*default, *min, *max), (6, 2, 16), "dmabuf={dmabuf}");
        }
    }

    #[test]
    fn dmabuf_object_size_uses_max_of_stat_len_and_maxsize() {
        assert_eq!(dmabuf_object_size(8_388_608, 0), 8_388_608);
        assert_eq!(dmabuf_object_size(8_388_608, 4_096), 8_388_608);
        assert_eq!(dmabuf_object_size(4_096, 8_388_608), 8_388_608);
        assert_eq!(dmabuf_object_size(0, 0), 0);
    }
}
