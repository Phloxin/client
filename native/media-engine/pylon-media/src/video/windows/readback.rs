// A GPU's picture read back into memory, for the encoder that runs on the CPU.
//
// Discrete GPUs (and heavy downscales on integrated GPUs) convert the picture to NV12 at the
// encoded size with the D3D11 video processor before copying over: 12 bits a pixel encoded in place
// of 32 a pixel captured. On unified-memory adapters without heavy downscaling, the captured BGRA
// texture is copied directly and converted on the CPU with AVX2 to avoid VEBOX waits and package
// power contention. `PYLON_MEDIA_READBACK` (`auto`, `bgra`, `nv12`) overrides the choice.
//
// Copies alternate across two staging textures, wait on a D3D11 fence (falling back to an event
// query with a high-resolution timer), and stream bytes off write-combined staging memory with
// non-temporal AVX2 loads (`vmovntdqa`) when aligned.

use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, IntoRawHandle, OwnedHandle},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use ::windows::{
    Win32::{
        Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Graphics::{
            Direct3D11::{
                D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_FENCE_FLAG_NONE, D3D11_MAP_FLAG_DO_NOT_WAIT,
                D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
                ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence, ID3D11Query, ID3D11Texture2D,
            },
            Dxgi::{
                Common::{DXGI_FORMAT, DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC},
                DXGI_ERROR_WAS_STILL_DRAWING,
            },
        },
        System::Threading::{CreateEventW, WaitForSingleObject},
    },
    core::{BOOL, Interface, PCWSTR},
};

use super::{D3d11Frame, convert::ReadBackConverter, device::Device};
use crate::{
    Error,
    video::software::picture::{I420, Packed, PackedFormat},
};

/// Polling interval used only when `ID3D11Device5` fences are unavailable or a driver briefly
/// reports `DXGI_ERROR_WAS_STILL_DRAWING` after completion.
const QUERY_POLL: Duration = Duration::from_micros(250);

/// Pixel cap for direct BGRA readback on unified-memory adapters (~1080p and below).
const UMA_BGRA_MAX_PIXELS: u64 = 2_500_000;

/// Override for readback pixel path (`PYLON_MEDIA_READBACK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadBackMode {
    Auto,
    Bgra,
    Nv12,
}

impl ReadBackMode {
    fn from_text(text: Option<&str>) -> Option<ReadBackMode> {
        match text {
            None | Some("auto") => Some(ReadBackMode::Auto),
            Some("bgra") => Some(ReadBackMode::Bgra),
            Some("nv12") => Some(ReadBackMode::Nv12),
            Some(_) => None,
        }
    }

    fn get() -> ReadBackMode {
        static MODE: OnceLock<ReadBackMode> = OnceLock::new();
        *MODE.get_or_init(|| {
            let text = std::env::var("PYLON_MEDIA_READBACK").ok();
            let mode = ReadBackMode::from_text(text.as_deref()).unwrap_or_else(|| {
                tracing::warn!(value = ?text, "PYLON_MEDIA_READBACK is auto, bgra or nv12");
                ReadBackMode::Auto
            });
            if text.is_some() {
                tracing::info!(?mode, "readback mode");
            }
            mode
        })
    }
}

/// Whether `ReadBack` should copy the captured BGRA/RGBA texture directly and convert on the CPU
/// instead of running the D3D11 video processor to NV12 first.
fn prefer_direct_bgra(mode: ReadBackMode, unified_memory: bool, input: (u32, u32), output: (u32, u32)) -> bool {
    match mode {
        ReadBackMode::Bgra => true,
        ReadBackMode::Nv12 => false,
        ReadBackMode::Auto => {
            if !unified_memory {
                return false;
            }
            let in_pixels = u64::from(input.0) * u64::from(input.1);
            let out_pixels = u64::from(output.0) * u64::from(output.1);
            in_pixels <= out_pixels.saturating_mul(2) && in_pixels <= UMA_BGRA_MAX_PIXELS
        }
    }
}

/// The video processor for one size of picture and one encoded size.
struct Processor {
    input: (u32, u32),
    output: (u32, u32),
    converter: ReadBackConverter,
}

/// A texture the CPU can read.
#[derive(Clone)]
struct Staging {
    texture: ID3D11Texture2D,
    size: (u32, u32),
    format: DXGI_FORMAT,
}

/// Lazily creates an auto-reset Win32 event handle stored in `slot`.
fn ensure_event(slot: &mut Option<OwnedHandle>) -> Result<HANDLE, Error> {
    if slot.is_none() {
        // SAFETY: unnamed auto-reset event with default security, owned from here on.
        let made = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|e| Error::Media(format!("CreateEventW: {e}")))?;
        // SAFETY: the handle was just made and nothing else owns it.
        *slot = Some(unsafe { OwnedHandle::from_raw_handle(made.0) });
    }
    Ok(HANDLE(slot.as_ref().map_or(std::ptr::null_mut(), |h| h.as_raw_handle())))
}

/// Synchronizes CPU readback with the GPU's staging copy without 1 ms sleep polling.
enum Completion {
    /// Direct3D 11.4 fence signalled after `CopySubresourceRegion`, waited on via OS event.
    Fence {
        fence: ID3D11Fence,
        context: ID3D11DeviceContext4,
        event: Option<OwnedHandle>,
        pending: u64,
    },
    /// Fallback for drivers without `ID3D11Device5`: an event query polled with a 250 us
    /// high-resolution waitable timer.
    Query {
        query: ID3D11Query,
        pending: bool,
    },
    /// Fallback if neither fence nor event query could be created.
    MapOnly,
}

impl Drop for Completion {
    fn drop(&mut self) {
        if let Completion::Fence { fence, event, pending, .. } = self
            && *pending > 0
            // SAFETY: `fence` is valid while `self` lives.
            && unsafe { fence.GetCompletedValue() } < *pending
            && let Some(handle) = event.take()
        {
            // Keep the kernel handle unclosed while the GPU still holds a pending completion
            // notification on it, so a later signal cannot touch a recycled handle value.
            let _ = handle.into_raw_handle();
        }
    }
}

impl Completion {
    fn new(device: &Device) -> Completion {
        // SAFETY: COM casts and creation on the owned D3D11 device and immediate context.
        unsafe {
            if let (Ok(device5), Ok(context4)) = (device.device.cast::<ID3D11Device5>(), device.context.cast::<ID3D11DeviceContext4>()) {
                let mut fence: Option<ID3D11Fence> = None;
                if device5.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence).is_ok()
                    && let Some(fence) = fence
                {
                    return Completion::Fence { fence, context: context4, event: None, pending: 0 };
                }
            }
            let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
            let mut query: Option<ID3D11Query> = None;
            if device.device.CreateQuery(&desc, Some(&mut query)).is_ok()
                && let Some(query) = query
            {
                return Completion::Query { query, pending: false };
            }
        }
        Completion::MapOnly
    }

    /// Queues completion tracking on `context` right after `CopySubresourceRegion` (under lock).
    fn signal(&mut self, device: &Device, context: &ID3D11DeviceContext) -> Result<(), Error> {
        match self {
            Completion::Fence { fence, context: ctx4, pending, .. } => {
                *pending += 1;
                // SAFETY: `fence` and `ctx4` belong to `device`, and the context lock is held.
                unsafe { ctx4.Signal(&*fence, *pending) }.map_err(|e| device.lost_or(format!("readback fence signal: {e}")))?;
            }
            Completion::Query { query, pending } => {
                // SAFETY: `query` is a `D3D11_QUERY_EVENT` on `device`, and the context lock is held.
                unsafe { context.End(&*query) };
                *pending = true;
            }
            Completion::MapOnly => {}
        }
        Ok(())
    }

    /// Waits up to `limit` for the last signalled copy to complete on the GPU.
    fn wait(&mut self, device: &Device, limit: Duration) -> Result<bool, Error> {
        match self {
            Completion::Fence { fence, event, pending, .. } => {
                if *pending == 0 {
                    return Ok(true);
                }
                // SAFETY: `fence` belongs to `device`.
                let completed = unsafe { fence.GetCompletedValue() };
                if completed == u64::MAX && unsafe { device.device.GetDeviceRemovedReason() }.is_err() {
                    return Err(device.lost_or("readback fence".into()));
                }
                if completed >= *pending {
                    return Ok(true);
                }
                let handle = ensure_event(event)?;
                let deadline = Instant::now() + limit;
                // SAFETY: `fence` is valid and `handle` is owned by `event` for the lifetime of
                // `self` (or abandoned on drop if still pending).
                unsafe { fence.SetEventOnCompletion(*pending, handle) }.map_err(|e| device.lost_or(format!("readback fence event: {e}")))?;
                loop {
                    // SAFETY: `fence` belongs to `device`.
                    let completed = unsafe { fence.GetCompletedValue() };
                    if completed == u64::MAX && unsafe { device.device.GetDeviceRemovedReason() }.is_err() {
                        return Err(device.lost_or("readback fence".into()));
                    }
                    if completed >= *pending {
                        return Ok(true);
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Ok(false);
                    }
                    let timeout_ms = remaining.as_nanos().div_ceil(1_000_000).min(u128::from(u32::MAX - 1)) as u32;
                    // SAFETY: `handle` is a valid event handle owned by `self`.
                    let waited = unsafe { WaitForSingleObject(handle, timeout_ms) };
                    if waited == WAIT_TIMEOUT {
                        let completed = unsafe { fence.GetCompletedValue() };
                        if completed == u64::MAX && unsafe { device.device.GetDeviceRemovedReason() }.is_err() {
                            return Err(device.lost_or("readback fence".into()));
                        }
                        return Ok(completed >= *pending);
                    }
                    if waited != WAIT_OBJECT_0 {
                        return Err(device.lost_or(format!("readback fence wait: {:#x}", waited.0)));
                    }
                }
            }
            Completion::Query { query, pending } => {
                if !*pending {
                    return Ok(true);
                }
                let deadline = Instant::now() + limit;
                loop {
                    let mut done = BOOL(0);
                    let tried = device.with_context(|context| {
                        // SAFETY: `query` is a `D3D11_QUERY_EVENT` on `device`; `done` is a stack `BOOL`.
                        unsafe {
                            context.GetData(
                                &*query,
                                Some((&mut done as *mut BOOL).cast()),
                                std::mem::size_of::<BOOL>() as u32,
                                D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                            )
                        }
                    });
                    tried.map_err(|e| device.lost_or(format!("readback query: {e}")))?;
                    if done.as_bool() {
                        *pending = false;
                        return Ok(true);
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Ok(false);
                    }
                    crate::wait::sleep_for(remaining.min(QUERY_POLL));
                }
            }
            Completion::MapOnly => Ok(true),
        }
    }
}

/// Reads pictures back from one device, alternating across two staging textures so a copy does not
/// contend with a just-unmapped staging texture from the previous frame.
pub(super) struct ReadBack {
    device: Arc<Device>,
    fps: u32,
    processor: Option<Processor>,
    /// The adapter's video processor did not do: pictures are copied as they were captured.
    as_captured: bool,
    staging: [Option<Staging>; 2],
    active: usize,
    completion: Completion,
    /// Counts down the calls of `wait` that act as if the GPU had not finished in time.
    #[cfg(test)]
    pub(super) late: u32,
}

impl ReadBack {
    pub(super) fn new(device: Arc<Device>, fps: u32) -> ReadBack {
        let completion = Completion::new(&device);
        ReadBack {
            device,
            fps,
            processor: None,
            as_captured: false,
            staging: [None, None],
            active: 0,
            completion,
            #[cfg(test)]
            late: 0,
        }
    }

    /// As on an adapter without a video processor.
    #[cfg(all(test, feature = "capture"))]
    pub(super) fn without_processor(&mut self) {
        self.as_captured = true;
    }

    /// Asks the GPU for `frame` in memory, at the size `size` where the video processor is used.
    /// It does not wait for it; one asked for before and not read is given up.
    pub(super) fn start(&mut self, frame: &D3d11Frame, size: (u32, u32)) -> Result<(), Error> {
        let direct = self.as_captured || prefer_direct_bgra(ReadBackMode::get(), self.device.unified_memory, (frame.width, frame.height), size);
        if !direct {
            match self.converted(frame, size) {
                Ok(texture) => {
                    return self.copy(&texture, 0, size, DXGI_FORMAT_NV12);
                }
                Err(error) => {
                    tracing::info!(%error, adapter = %self.device.adapter, "no video processor for the pictures, they are read back as they were captured");
                    self.processor = None;
                    self.as_captured = true;
                }
            }
        }
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: a valid texture and description.
        unsafe { frame.texture.GetDesc(&mut desc) };
        self.copy(&frame.texture, 0, (frame.width, frame.height), desc.Format)
    }

    /// `frame` as NV12 of `size`, on the GPU, reusing a persistent NV12 texture and output view.
    fn converted(&mut self, frame: &D3d11Frame, size: (u32, u32)) -> Result<ID3D11Texture2D, Error> {
        let input = (frame.width, frame.height);
        let processor = match self.processor.take_if(|processor| (processor.input, processor.output) == (input, size)) {
            Some(processor) => processor,
            None => {
                self.processor = None;
                let converter = ReadBackConverter::new(self.device.clone(), input, size, self.fps)?;
                tracing::info!(width = input.0, height = input.1, out_width = size.0, out_height = size.1, "D3D11 conversion to be read back");
                Processor { input, output: size, converter }
            }
        };
        self.processor.insert(processor).converter.convert(frame)
    }

    /// Queues the copy of the top left `size` of `source`, the texture `index` of its array.
    fn copy(&mut self, source: &ID3D11Texture2D, index: u32, size: (u32, u32), format: DXGI_FORMAT) -> Result<(), Error> {
        let staging = self.staging_for(size, format)?;
        let area = D3D11_BOX { left: 0, top: 0, front: 0, right: size.0, bottom: size.1, back: 1 };
        let device = &self.device;
        let completion = &mut self.completion;
        device.with_context(|context| {
            // SAFETY: both textures are on this device and of one format, the box is inside the source
            // and of the size of the destination.
            unsafe {
                context.CopySubresourceRegion(&staging.texture, 0, 0, 0, 0, source, index, Some(&area));
            }
            completion.signal(device, context)?;
            // Sent to the GPU now, or it may wait for more to do first.
            unsafe { context.Flush() };
            Ok(())
        })
    }

    fn staging_for(&mut self, size: (u32, u32), format: DXGI_FORMAT) -> Result<Staging, Error> {
        for slot in &mut self.staging {
            if slot.as_ref().is_some_and(|staging| (staging.size, staging.format) != (size, format)) {
                *slot = None;
            }
        }
        self.active = (self.active + 1) % self.staging.len();
        if let Some(staging) = &self.staging[self.active] {
            return Ok(staging.clone());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: the description lives through the call.
        unsafe { self.device.device.CreateTexture2D(&desc, None, Some(&mut texture)) }
            .map_err(|e| self.device.lost_or(format!("texture to read back: {e}")))?;
        let texture = texture.ok_or_else(|| Error::Media("texture to read back: none made".into()))?;
        tracing::info!(width = size.0, height = size.1, nv12 = format == DXGI_FORMAT_NV12, slot = self.active, "texture to read back");
        Ok(self.staging[self.active].insert(Staging { texture, size, format }).clone())
    }

    /// The picture asked for last, once the GPU has made it, or `None` when it has not within
    /// `limit`. It can be waited for again.
    pub(super) fn wait(&mut self, limit: Duration) -> Result<Option<Mapped>, Error> {
        #[cfg(test)]
        if self.late > 0 {
            self.late -= 1;
            return Ok(None);
        }
        let Some(staging) = self.staging[self.active].clone() else {
            return Err(Error::Media("no picture asked for to read back".into()));
        };
        let began = Instant::now();
        if !self.completion.wait(&self.device, limit)? {
            return Ok(None);
        }
        loop {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: a staging texture of our own, mapped for reading.
            let tried = self
                .device
                .with_context(|context| unsafe { context.Map(&staging.texture, 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped)) });
            match tried {
                Ok(()) => return Ok(Some(Mapped { device: self.device.clone(), staging, mapped })),
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                    let remaining = limit.saturating_sub(began.elapsed());
                    if remaining.is_zero() {
                        return Ok(None);
                    }
                    crate::wait::sleep_for(remaining.min(QUERY_POLL));
                }
                Err(e) => return Err(self.device.lost_or(format!("read back: {e}"))),
            }
        }
    }
}

/// A picture read back, in the texture it came in. Unmapped when dropped.
pub(super) struct Mapped {
    device: Arc<Device>,
    staging: Staging,
    mapped: D3D11_MAPPED_SUBRESOURCE,
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: the texture was mapped when this was made.
        self.device.with_context(|context| unsafe { context.Unmap(&self.staging.texture, 0) });
    }
}

/// What was read back.
pub(super) enum Picture<'a> {
    /// Converted by the GPU, at the size asked for.
    Nv12(Nv12<'a>),
    /// As it was captured.
    Packed(Packed<'a>),
}

impl Mapped {
    pub(super) fn picture(&self) -> Picture<'_> {
        let (width, height) = (self.staging.size.0 as usize, self.staging.size.1 as usize);
        let stride = self.mapped.RowPitch as usize;
        let nv12 = self.staging.format == DXGI_FORMAT_NV12;
        // Up to the end of the last line of picture: of the UV plane's, or of the only one's.
        let length = if nv12 { stride * height + stride * (height / 2 - 1) + width } else { stride * (height - 1) + width * 4 };
        // SAFETY: a mapped staging texture of this size: of NV12 the `height` lines of Y and then the
        // `height / 2` lines of UV, of a packed format its `height` lines, all `RowPitch` apart. It stays
        // mapped for as long as `self` lives.
        let bytes = unsafe { std::slice::from_raw_parts(self.mapped.pData as *const u8, length) };
        if nv12 {
            let (y, uv) = bytes.split_at(stride * height);
            return Picture::Nv12(Nv12 { stride, y, uv });
        }
        let format = if self.staging.format == DXGI_FORMAT_R8G8B8A8_UNORM { PackedFormat::Rgbx } else { PackedFormat::Bgrx };
        Picture::Packed(Packed { width, height, format, stride, bytes })
    }
}

/// Reusable 32-byte aligned byte buffer for staging readback copies into cached system RAM.
pub(super) struct AlignedBuffer {
    storage: Vec<u8>,
    offset: usize,
    len: usize,
}

impl AlignedBuffer {
    pub(super) fn new() -> Self {
        Self { storage: Vec::new(), offset: 0, len: 0 }
    }

    pub(super) fn resize(&mut self, len: usize) -> &mut [u8] {
        let needed = len.saturating_add(31);
        if self.storage.len() < needed {
            self.storage.resize(needed, 0);
        }
        let addr = self.storage.as_ptr() as usize;
        self.offset = (32 - (addr & 31)) & 31;
        self.len = len;
        &mut self.storage[self.offset..self.offset + self.len]
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        &self.storage[self.offset..self.offset + self.len]
    }
}

#[inline]
fn is_32_aligned(ptr: *const u8, stride: usize) -> bool {
    (ptr as usize).is_multiple_of(32) && stride.is_multiple_of(32)
}

/// Copies `height` rows of `row_bytes` bytes from write-combined staging memory into `dst`,
/// using non-temporal AVX2 streaming loads (`vmovntdqa`) when `src` and `src_stride` are 32-byte
/// aligned.
pub(super) fn stream_copy_rows(src: &[u8], src_stride: usize, row_bytes: usize, height: usize, dst: &mut [u8], dst_stride: usize) {
    let stream = is_32_aligned(src.as_ptr(), src_stride);
    for line in 0..height {
        copy_line(&src[line * src_stride..][..row_bytes], &mut dst[line * dst_stride..][..row_bytes], stream);
    }
}

/// Copies a packed BGRA/RGBA staging picture into `buf` with a 32-byte aligned destination stride
/// and returns that stride.
pub(super) fn stream_copy_packed(packed: &Packed<'_>, buf: &mut AlignedBuffer) -> usize {
    let row_bytes = packed.width * 4;
    let dst_stride = row_bytes.next_multiple_of(32);
    let dst = buf.resize(dst_stride * packed.height);
    stream_copy_rows(packed.bytes, packed.stride, row_bytes, packed.height, dst, dst_stride);
    dst_stride
}

/// Copies one line from `src` to `dst`, using non-temporal AVX2 streaming loads when `stream` is
/// set, AVX2 is available, and `src` is 32-byte aligned.
fn copy_line(src: &[u8], dst: &mut [u8], stream: bool) {
    #[cfg(target_arch = "x86_64")]
    if stream && (src.as_ptr() as usize).is_multiple_of(32) && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 was detected and `src.as_ptr()` is 32-byte aligned; `src` and `dst` have equal length.
        unsafe { stream_copy_line_avx2(src, dst) };
        return;
    }
    let _ = stream;
    dst.copy_from_slice(src);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn stream_copy_line_avx2(src: &[u8], dst: &mut [u8]) {
    use std::arch::x86_64::*;
    debug_assert_eq!(src.len(), dst.len());
    debug_assert!((src.as_ptr() as usize).is_multiple_of(32));
    let (src_64, src_rem) = src.as_chunks::<64>();
    let (dst_64, dst_rem) = dst.as_chunks_mut::<64>();
    for (s, d) in src_64.iter().zip(dst_64) {
        // SAFETY: `src` is 32-byte aligned, so each 64-byte chunk start and +32 offset are 32-byte
        // aligned for `vmovntdqa`; unaligned stores write within the 64-byte `d` chunk.
        unsafe {
            let a = _mm256_stream_load_si256(s.as_ptr().cast());
            let b = _mm256_stream_load_si256(s.as_ptr().add(32).cast());
            _mm256_storeu_si256(d.as_mut_ptr().cast(), a);
            _mm256_storeu_si256(d.as_mut_ptr().add(32).cast(), b);
        }
    }
    let (src_32, src_tail) = src_rem.as_chunks::<32>();
    let (dst_32, dst_tail) = dst_rem.as_chunks_mut::<32>();
    for (s, d) in src_32.iter().zip(dst_32) {
        // SAFETY: `src_rem` is at a 64-byte offset from `src`, so it is 32-byte aligned.
        unsafe {
            let v = _mm256_stream_load_si256(s.as_ptr().cast());
            _mm256_storeu_si256(d.as_mut_ptr().cast(), v);
        }
    }
    dst_tail.copy_from_slice(src_tail);
}

/// An NV12 picture in memory: the Y plane, and one of U and V in turn.
pub(super) struct Nv12<'a> {
    stride: usize,
    y: &'a [u8],
    uv: &'a [u8],
}

impl Nv12<'_> {
    /// Copies the picture into `to`, which is of its size, U and V each into a plane of its own.
    pub(super) fn split(&self, to: &mut I420) {
        let y_stream = is_32_aligned(self.y.as_ptr(), self.stride);
        let uv_stream = is_32_aligned(self.uv.as_ptr(), self.stride);
        self.split_with(
            to,
            |src, dst| copy_line(src, dst, y_stream),
            |uv, u, v| split_line(uv, u, v, uv_stream),
        );
    }

    fn split_with(
        &self,
        to: &mut I420,
        copy_y: impl Fn(&[u8], &mut [u8]),
        split_uv: impl Fn(&[u8], &mut [u8], &mut [u8]),
    ) {
        let [mut y, mut u, mut v] = to.planes_mut();
        for line in 0..y.height {
            let width = y.width;
            copy_y(&self.y[line * self.stride..][..width], y.line(line));
        }
        for line in 0..u.height {
            let width = u.width;
            split_uv(&self.uv[line * self.stride..][..2 * width], u.line(line), v.line(line));
        }
    }
}

/// Every other byte of `uv` into `u`, those between into `v`, using non-temporal streaming loads
/// when `stream` is set and `uv` is 32-byte aligned.
fn split_line(uv: &[u8], u: &mut [u8], v: &mut [u8], stream: bool) {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        if stream && (uv.as_ptr() as usize).is_multiple_of(32) {
            // SAFETY: AVX2 was detected and `uv.as_ptr()` is 32-byte aligned.
            unsafe { split_line_avx2::<true>(uv, u, v) };
        } else {
            // SAFETY: AVX2 was detected; `STREAM = false` uses unaligned loads.
            unsafe { split_line_avx2::<false>(uv, u, v) };
        }
        return;
    }
    let _ = stream;
    split_line_scalar(uv, u, v);
}

fn split_line_scalar(uv: &[u8], u: &mut [u8], v: &mut [u8]) {
    for ((pair, u), v) in uv.as_chunks::<2>().0.iter().zip(u).zip(v) {
        [*u, *v] = *pair;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn split_line_avx2<const STREAM: bool>(uv: &[u8], u: &mut [u8], v: &mut [u8]) {
    use std::arch::x86_64::*;
    if STREAM {
        debug_assert!((uv.as_ptr() as usize).is_multiple_of(32));
    }
    let low = _mm256_set1_epi16(0x00ff);
    let (pairs, pairs_left) = uv.as_chunks::<64>();
    let (us, us_left) = u.as_chunks_mut::<32>();
    let (vs, vs_left) = v.as_chunks_mut::<32>();
    for ((pairs, u), v) in pairs.iter().zip(us).zip(vs) {
        // SAFETY: each load and store is of 32 bytes inside the 64 or 32 of its chunk; when
        // `STREAM` is true, `uv` is 32-byte aligned so both offsets (0 and +32) are 32-byte aligned.
        unsafe {
            let (first, second) = if STREAM {
                (_mm256_stream_load_si256(pairs.as_ptr().cast()), _mm256_stream_load_si256(pairs.as_ptr().add(32).cast()))
            } else {
                (_mm256_loadu_si256(pairs.as_ptr().cast()), _mm256_loadu_si256(pairs.as_ptr().add(32).cast()))
            };
            // Packing works on each half of a register by itself: the order of the quarters is put
            // right after it.
            let ordered = |packed| _mm256_permute4x64_epi64::<0b11_01_10_00>(packed);
            let us = _mm256_packus_epi16(_mm256_and_si256(first, low), _mm256_and_si256(second, low));
            let vs = _mm256_packus_epi16(_mm256_srli_epi16::<8>(first), _mm256_srli_epi16::<8>(second));
            _mm256_storeu_si256(u.as_mut_ptr().cast(), ordered(us));
            _mm256_storeu_si256(v.as_mut_ptr().cast(), ordered(vs));
        }
    }
    split_line_scalar(pairs_left, us_left, vs_left);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::software::picture::PicturePool;

    /// Bytes without a pattern that a swapped lane could hide in.
    fn noise(length: usize) -> Vec<u8> {
        let mut state = 0x9e37_79b9u32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 16) as u8
        };
        (0..length).map(|_| next()).collect()
    }

    #[test]
    fn a_picture_is_split_into_its_planes_and_nothing_else_is_written() {
        for (width, height) in [(2, 2), (30, 4), (62, 6), (64, 2), (66, 4), (126, 2), (130, 8), (320, 180), (1366, 768)] {
            // Exercise both 32-byte aligned staging memory (streaming loads) and unaligned
            // offsets/strides (unaligned fallback).
            let aligned_stride = (width as usize).next_multiple_of(256) + 256;
            let unaligned_stride = width as usize + 18;
            for (stride, misalign) in [(aligned_stride, 0usize), (aligned_stride, 1), (aligned_stride, 16), (unaligned_stride, 0)] {
                let mut aligned = AlignedBuffer::new();
                let total = stride * height as usize * 3 / 2;
                let backing = aligned.resize(total + misalign);
                backing[misalign..].copy_from_slice(&noise(total));
                let bytes = &backing[misalign..];
                let (y, uv) = bytes.split_at(stride * height as usize);
                let nv12 = Nv12 { stride, y, uv };
                let picture = |fill: u8| {
                    let mut picture = I420::new(&PicturePool::new(), width, height).unwrap();
                    for plane in picture.planes_mut() {
                        plane.bytes.fill(fill);
                    }
                    picture
                };
                for fill in [0, 255] {
                    let (mut used, mut scalar) = (picture(fill), picture(fill));
                    nv12.split(&mut used);
                    nv12.split_with(&mut scalar, |src, dst| dst.copy_from_slice(src), split_line_scalar);
                    for ((used, scalar), n) in used.planes().iter().zip(scalar.planes()).zip(0..) {
                        // With what lies between the lines.
                        assert!(used.bytes == scalar.bytes, "{width}x{height} stride={stride} misalign={misalign}, plane {n}");
                    }
                    let [y_plane, u_plane, v_plane] = used.planes();
                    for line in 0..height as usize / 2 {
                        assert!(y_plane.line(2 * line) == &y[2 * line * stride..][..width as usize]);
                        for x in 0..width as usize / 2 {
                            assert_eq!([u_plane.line(line)[x], v_plane.line(line)[x]], uv[line * stride + 2 * x..][..2]);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn stream_copy_packed_copies_aligned_and_unaligned_rows_into_aligned_buffer() {
        let mut dst_buf = AlignedBuffer::new();
        for (width, height) in [(2usize, 2usize), (7, 3), (8, 4), (16, 4), (33, 5), (66, 4), (1366, 8)] {
            let row_bytes = width * 4;
            for (stride, misalign) in [(row_bytes.next_multiple_of(256), 0usize), (row_bytes.next_multiple_of(256), 4), (row_bytes + 12, 0)] {
                let mut src_buf = AlignedBuffer::new();
                let total = stride * height;
                let backing = src_buf.resize(total + misalign);
                backing[misalign..].copy_from_slice(&noise(total));
                let packed = Packed { width, height, format: PackedFormat::Bgrx, stride, bytes: &backing[misalign..] };
                let dst_stride = stream_copy_packed(&packed, &mut dst_buf);
                assert!(dst_stride.is_multiple_of(32) && dst_stride >= row_bytes);
                assert!((dst_buf.as_slice().as_ptr() as usize).is_multiple_of(32));
                for line in 0..height {
                    assert_eq!(
                        &dst_buf.as_slice()[line * dst_stride..][..row_bytes],
                        &packed.bytes[line * stride..][..row_bytes],
                        "{width}x{height} stride={stride} misalign={misalign} line={line}"
                    );
                }
            }
        }
    }

    #[test]
    fn uma_prefers_direct_bgra_only_within_pixel_and_downscale_limits() {
        // Discrete GPUs always prefer NV12 video processor in Auto mode.
        assert!(!prefer_direct_bgra(ReadBackMode::Auto, false, (1920, 1080), (1920, 1080)));
        assert!(!prefer_direct_bgra(ReadBackMode::Auto, false, (1280, 720), (1280, 720)));
        // UMA prefers direct BGRA at 1:1 and <=2x downscale up to 2.5M input pixels.
        assert!(prefer_direct_bgra(ReadBackMode::Auto, true, (1920, 1080), (1920, 1080)));
        assert!(prefer_direct_bgra(ReadBackMode::Auto, true, (1280, 720), (1280, 720)));
        assert!(prefer_direct_bgra(ReadBackMode::Auto, true, (1920, 1080), (1600, 900)));
        // UMA keeps NV12 VP for >2x downscales (e.g. 1080p->720p is 2.25x, 4K->1080p is 4x) and >2.5M pixels (1440p/4K).
        assert!(!prefer_direct_bgra(ReadBackMode::Auto, true, (1920, 1080), (1280, 720)));
        assert!(!prefer_direct_bgra(ReadBackMode::Auto, true, (3840, 2160), (1920, 1080)));
        assert!(!prefer_direct_bgra(ReadBackMode::Auto, true, (2560, 1440), (2560, 1440)));
        // Explicit overrides take precedence over UMA detection.
        assert!(prefer_direct_bgra(ReadBackMode::Bgra, false, (3840, 2160), (1920, 1080)));
        assert!(!prefer_direct_bgra(ReadBackMode::Nv12, true, (1920, 1080), (1920, 1080)));
        assert_eq!(ReadBackMode::from_text(None), Some(ReadBackMode::Auto));
        assert_eq!(ReadBackMode::from_text(Some("auto")), Some(ReadBackMode::Auto));
        assert_eq!(ReadBackMode::from_text(Some("bgra")), Some(ReadBackMode::Bgra));
        assert_eq!(ReadBackMode::from_text(Some("nv12")), Some(ReadBackMode::Nv12));
        assert_eq!(ReadBackMode::from_text(Some("other")), None);
    }
}
