// The surfaces every picture is handed out in: NV12 on the GPU, leased one at a time, exported as
// handles another process imports. On Linux VA surfaces exported as DMA-BUF planes; on Windows
// shareable D3D11 textures exported as NT handles (video/windows/textures.rs), which a hardware
// picture is copied into on the GPU. In tests also surfaces that are pictures in memory.
//
// A lease (`Surface`) keeps its surface out of its pool: nothing writes into it until the lease
// is dropped. The memory itself lives as long as anything holds it: FFmpeg's references keep the
// surface (and its pool) alive while a lease exists, and the kernel keeps a DMA-BUF alive while
// another process holds a descriptor of it or an import made from one; on Windows the lease holds
// its texture, and a handle another process opened holds it there.
//
// Pools make their surfaces as they are first needed and keep them for reuse: memory follows how
// many are out at once, not the limit.

use std::{
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

#[cfg(target_os = "linux")]
use std::os::fd::OwnedFd;

use ffmpeg_sys_next as ff;
use pylon_video_output::BufferKey;

use super::device::{GpuDevice, Kind};
#[cfg(any(target_os = "linux", test))]
use super::device::SurfaceLayout;
use crate::{
    Error,
    video::ffi::{Frame, check},
};
#[cfg(target_os = "linux")]
use crate::video::{
    ffi::{self, Buffer},
    linux::va,
};
#[cfg(target_os = "windows")]
use crate::video::windows::textures::{Leased, TexturePool, WriteError};

/// The host's share in sizing `SINK_SURFACES` (not a separate limit: the host may hold any of the
/// sink's 30 surfaces, and `no_surface` drops only when all 30 are out). Electron holds a picture
/// until the next one replaced it on screen and its release came back from the window's renderer
/// process: 1 to 3 in ordinary running at 60 pictures a second, so one surface to spare.
pub const HOST_SURFACES: usize = 4;

/// How many of a sink's surfaces the presenter may hold at once: its 2-picture input queue and up
/// to 24 pictures kept waiting for their moment (400 ms at 60 pictures a second), so a 60 fps
/// share held to its sound stays in sync even on a high-latency output or after a sender stall
/// (Ruling 76). The pools make surfaces as they are needed, so a sink that does not wait that long
/// uses no more than before.
pub const PRESENT_SURFACES: usize = 26;

/// How many of a sink's surfaces may be out at once, beyond what its decoder keeps for reference:
/// the presenter's and the host's (30). A picture decoded while all are out is dropped. Because
/// the pools make surfaces as they are needed, a sink that does not wait that long uses no more
/// than before.
pub const SINK_SURFACES: usize = HOST_SURFACES + PRESENT_SURFACES;

/// The leases out of a sink's pools and their limit, shared by every pool of the sink: a lease
/// made before a size change still counts after it.
#[derive(Clone, Debug)]
pub(crate) struct Leases {
    out: Arc<AtomicUsize>,
    limit: usize,
    /// Whether the sink has warned that an importer kept a surface's keyed mutex: once per sink.
    #[cfg(target_os = "windows")]
    key_held_told: Arc<std::sync::atomic::AtomicBool>,
}

impl Leases {
    pub(crate) fn new(limit: usize) -> Leases {
        Leases {
            out: Arc::new(AtomicUsize::new(0)),
            limit,
            #[cfg(target_os = "windows")]
            key_held_told: Arc::default(),
        }
    }

    /// How many are out now.
    pub(crate) fn held(&self) -> usize {
        self.out.load(Ordering::Acquire)
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    /// One more counted out, when fewer than the limit are.
    pub(crate) fn take(&self) -> Option<Counted> {
        if self.out.fetch_add(1, Ordering::AcqRel) >= self.limit {
            self.out.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Counted(self.out.clone()))
    }
}

/// One lease counted out; dropping it counts it back.
pub(crate) struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Why a picture was not put into a surface of a pool.
pub(crate) enum PlaceError {
    /// An importer kept the surface's keyed mutex past the wait (Windows, with keyed mutexes on):
    /// only this picture fails, in hardware as in software; the pool goes on.
    #[cfg(target_os = "windows")]
    KeyHeld(String),
    /// The GPU still used the upload's staging texture past the bound of the tries to map it
    /// (Windows): only this picture fails; the pool goes on.
    #[cfg(target_os = "windows")]
    StillBusy(String),
    /// The pool or its device cannot make or write surfaces.
    Surfaces(Error),
}

impl From<Error> for PlaceError {
    fn from(e: Error) -> PlaceError {
        PlaceError::Surfaces(e)
    }
}

impl From<PlaceError> for Error {
    fn from(e: PlaceError) -> Error {
        match e {
            #[cfg(target_os = "windows")]
            PlaceError::KeyHeld(why) | PlaceError::StillBusy(why) => Error::Media(why),
            PlaceError::Surfaces(e) => e,
        }
    }
}

/// Process-wide monotonic pool generation identifier so `BufferKey` never collides after a pool
/// or FFmpeg frames context is recreated (0 is reserved for `Surface::empty`).
pub(crate) fn next_pool_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Read-only view of CPU-backed NV12 planes (the `wl_shm` path: pictures decoded in software, or on
/// an NVIDIA GPU under Linux).
#[derive(Clone, Copy)]
pub struct Nv12PlanesRef<'a> {
    pub y: &'a [u8],
    pub y_stride: usize,
    pub uv: &'a [u8],
    pub uv_stride: usize,
}

/// A lease of one NV12 surface of a sink's pool. While it lives nothing writes into the surface;
/// dropping it gives the surface back. Send, not Clone. Its Debug names the surface only.
pub struct Surface {
    // Dropped before the count, so a surface counted back is free in its pool.
    backing: Backing,
    pool_generation: u64,
    id: u32,
    width: u32,
    height: u32,
    _counted: Option<Counted>,
}

/// What is behind a surface.
enum Backing {
    /// A VA surface: FFmpeg's frame of it, whose reference keeps it from its pool, and its
    /// DMA-BUF planes, exported once per `(pool_generation, surface_id)`.
    #[cfg(target_os = "linux")]
    Va { frame: Frame, exported: Arc<Exported> },
    /// A D3D11 texture of a pool, with the picture copied or uploaded into it.
    #[cfg(target_os = "windows")]
    D3d11(Leased),
    /// Direct slice of FFmpeg's D3D11VA decode texture array (same-device native path only).
    #[cfg(target_os = "windows")]
    D3d11Slice {
        _frame: Frame,
        texture: ::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        slice: u32,
        device_id: u64,
        _slice_lease: Counted,
    },
    /// A CPU-backed NV12 picture of a `CpuPool`.
    Cpu(CpuSlot),
    /// Nothing: a surface for tests that move pictures without a GPU.
    #[cfg(test)]
    Empty,
}

// SAFETY: `D3d11Slice` holds an owned ref-counted FFmpeg `AVFrame`, a free-threaded COM
// `ID3D11Texture2D` reference, plain scalars, and `Send` lease counters.
#[cfg(target_os = "windows")]
unsafe impl Send for Surface {}

/// A VA surface's DMA-BUF planes and their modifier.
#[cfg(target_os = "linux")]
pub(crate) struct Exported {
    modifier: u64,
    planes: Vec<va::ExportedPlane>,
}

// SAFETY: the frame is a reference-counted FFmpeg frame owned by the lease alone; its buffers'
// references are thread safe and the VA display serialises the driver calls made through it.
#[cfg(target_os = "linux")]
unsafe impl Send for Surface {}

/// Why a VA surface could not be leased for hand-out.
#[cfg(target_os = "linux")]
pub(crate) enum VaSurfaceError {
    /// Syncing or exporting the surface failed (a broken picture).
    Export(Error),
    /// The surface was exported with a modifier that does not match the device's layout.
    WrongLayout(String),
}

#[cfg(target_os = "linux")]
impl From<VaSurfaceError> for Error {
    fn from(e: VaSurfaceError) -> Error {
        match e {
            VaSurfaceError::Export(e) => e,
            VaSurfaceError::WrongLayout(why) => Error::Media(why),
        }
    }
}

/// Refuses an exported DMA-BUF `modifier` that `layout` does not allow.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn check_exported_layout(layout: SurfaceLayout, modifier: u64) -> Result<(), String> {
    if !layout.holds(modifier) {
        return Err(format!(
            "the surface was exported with modifier {modifier:#x}, not in the {layout:?} layout"
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
impl Surface {
    /// `(surface_id, coded_width, coded_height)` of a VA frame.
    pub(crate) fn va_frame_info(frame: &Frame) -> (u32, u32, u32) {
        // SAFETY: a VA frame's data[3] is its surface id, and its hw_frames_ctx is the frames
        // context it was made from.
        unsafe {
            let frames = (*(*frame.0).hw_frames_ctx).data as *const ff::AVHWFramesContext;
            ((*frame.0).data[3] as usize as u32, (*frames).width as u32, (*frames).height as u32)
        }
    }

    /// Exports the DMA-BUF planes of `frame` and checks its modifier against `layout`.
    pub(crate) fn export_va(frame: &Frame, layout: SurfaceLayout) -> Result<Arc<Exported>, VaSurfaceError> {
        let (modifier, planes) = va::export_nv12_planes(frame).map_err(VaSurfaceError::Export)?;
        check_exported_layout(layout, modifier).map_err(VaSurfaceError::WrongLayout)?;
        Ok(Arc::new(Exported { modifier, planes }))
    }

    /// Wraps `frame` with previously exported DMA-BUF metadata (caller must sync the surface first).
    pub(crate) fn from_va_cached(frame: Frame, pool_generation: u64, counted: Counted, exported: Arc<Exported>) -> Surface {
        let (id, width, height) = Self::va_frame_info(&frame);
        Surface {
            backing: Backing::Va { frame, exported },
            pool_generation,
            id,
            width,
            height,
            _counted: Some(counted),
        }
    }

    /// A lease of the VA surface of `frame`, counted by `counted`. Its planes are exported here,
    /// on the thread that leases it, and the export waits for the GPU's work on the surface (the
    /// decode or the upload): so the lease is handed on finished, and `export` later only
    /// duplicates descriptors, with no driver call that a stuck decode on the same display could
    /// hold up. Refuses a surface whose exported modifier is not in `layout`.
    pub(crate) fn from_va(frame: Frame, pool_generation: u64, counted: Counted, layout: SurfaceLayout) -> Result<Surface, VaSurfaceError> {
        let exported = Self::export_va(&frame, layout)?;
        Ok(Self::from_va_cached(frame, pool_generation, counted, exported))
    }
}

#[cfg(target_os = "windows")]
impl Surface {
    /// Leases a single slice directly from FFmpeg's D3D11VA decode texture array (same-device
    /// native viewer path only; never used by `pylon-media-host`).
    pub(crate) fn from_d3d11_slice(
        frame: Frame,
        slice_counted: Counted,
        counted: Counted,
        device_id: u64,
        pool_generation: u64,
        width: u32,
        height: u32,
    ) -> Result<Surface, Error> {
        use ::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
        use ::windows::core::Interface;

        // SAFETY: a D3D11VA frame holds a COM reference to its texture array in `data[0]` and the
        // array slice index in `data[1]`.
        let (texture, slice) = unsafe {
            let raw = (*frame.0).data[0] as *mut std::ffi::c_void;
            let borrowed = ID3D11Texture2D::from_raw_borrowed(&raw)
                .ok_or_else(|| Error::Media("direct D3D11 frame has no texture".into()))?;
            let owned = borrowed.clone();
            let slice = (*frame.0).data[1] as usize as u32;
            (owned, slice)
        };
        Ok(Surface {
            backing: Backing::D3d11Slice { _frame: frame, texture, slice, device_id, _slice_lease: slice_counted },
            pool_generation,
            id: slice,
            width,
            height,
            _counted: Some(counted),
        })
    }
}

impl Surface {
    /// The surface's id within its pool (on Linux its VA surface id, on Windows the id its device
    /// gave the texture or direct array slice), stable for the pool's life.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Monotonic generation of the backing pool or FFmpeg frames context.
    pub fn pool_generation(&self) -> u64 {
        self.pool_generation
    }

    /// Pool-safe surface identity across reallocations and size changes.
    pub fn buffer_key(&self) -> BufferKey {
        BufferKey { pool_generation: self.pool_generation, surface_id: self.id, coded_width: self.width, coded_height: self.height }
    }

    /// The surface's coded size.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Read-only view of CPU NV12 planes when backed by a `CpuPool`.
    pub fn cpu_nv12(&self) -> Option<Nv12PlanesRef<'_>> {
        match self.backing {
            Backing::Cpu(ref slot) => {
                let (y, y_stride, uv, uv_stride) = slot.picture.as_ref()?.rows();
                Some(Nv12PlanesRef { y, y_stride, uv, uv_stride })
            }
            _ => None,
        }
    }

    /// Borrowed D3D11 texture, array slice index, and owning `DefaultDevice` id (same-device
    /// native Windows path). Valid strictly while this `Surface` lease lives.
    #[cfg(target_os = "windows")]
    pub fn d3d11_texture(&self) -> Option<(&::windows::Win32::Graphics::Direct3D11::ID3D11Texture2D, u32, u64)> {
        match self.backing {
            Backing::D3d11Slice { ref texture, slice, device_id, .. } => Some((texture, slice, device_id)),
            Backing::D3d11(ref leased) => Some((leased.texture_ref(), 0, leased.device_id())),
            _ => None,
        }
    }

    /// Underlying libva `VADisplay` pointer for a VA-backed surface (valid while this lease lives).
    #[cfg(target_os = "linux")]
    pub(crate) fn va_display_ptr(&self) -> Option<*mut std::ffi::c_void> {
        match self.backing {
            // SAFETY: `frame` keeps `hw_frames_ctx` and its owning `AVHWDeviceContext` alive.
            Backing::Va { ref frame, .. } => unsafe {
                let frames_ref = (*frame.0).hw_frames_ctx;
                if frames_ref.is_null() {
                    return None;
                }
                let frames = (*frames_ref).data as *const ff::AVHWFramesContext;
                if frames.is_null() || (*frames).device_ctx.is_null() {
                    return None;
                }
                let hwctx = (*(*frames).device_ctx).hwctx as *const ff::AVVAAPIDeviceContext;
                if hwctx.is_null() || (*hwctx).display.is_null() {
                    return None;
                }
                Some((*hwctx).display)
            },
            _ => None,
        }
    }

    /// Underlying libva `VASurfaceID` for a VA-backed surface (valid while this lease lives).
    #[cfg(target_os = "linux")]
    pub(crate) fn va_surface_id(&self) -> Option<u32> {
        match self.backing {
            Backing::Va { .. } => Some(self.id),
            _ => None,
        }
    }

    /// The surface's picture read back into memory (for checks: it waits for the GPU).
    pub fn download(&self) -> Result<Nv12Picture, Error> {
        match self.backing {
            #[cfg(target_os = "linux")]
            Backing::Va { ref frame, .. } => {
                let picture = Nv12Picture::new(self.width, self.height)?;
                // SAFETY: both frames are valid; the picture's buffer is its own and of the same
                // size.
                check(unsafe { ff::av_hwframe_transfer_data(picture.frame.0, frame.0, 0) }, "download")?;
                Ok(picture)
            }
            #[cfg(target_os = "windows")]
            Backing::D3d11(ref leased) => {
                let mut picture = Nv12Picture::new(self.width, self.height)?;
                let (w, h) = (self.width as usize, self.height as usize);
                let to = picture.planes()?;
                leased.read(|y, uv, pitch| {
                    for (row, line) in to.y.chunks_mut(to.y_stride).take(h).enumerate() {
                        line[..w].copy_from_slice(&y[row * pitch..][..w]);
                    }
                    for (row, line) in to.uv.chunks_mut(to.uv_stride).take(h / 2).enumerate() {
                        line[..w].copy_from_slice(&uv[row * pitch..][..w]);
                    }
                })?;
                Ok(picture)
            }
            #[cfg(target_os = "windows")]
            Backing::D3d11Slice { .. } => {
                Err(Error::Media("direct D3D11 slice download is not supported; use same-device presentation".into()))
            }
            Backing::Cpu(ref slot) => {
                let mut copy = Nv12Picture::new(self.width, self.height)?;
                copy.copy_from(slot.picture.as_ref().expect("a leased slot holds its picture"))?;
                Ok(copy)
            }
            #[cfg(test)]
            Backing::Empty => Err(Error::Media(format!("{self:?} is empty: nothing to download"))),
        }
    }

    /// Handles another process can import, made afresh on each call (duplicated descriptors on
    /// Linux; a new NT handle on Windows): the caller owns and closes them.
    pub fn export(&self) -> Result<SurfaceHandle, Error> {
        match self.backing {
            #[cfg(target_os = "linux")]
            Backing::Va { ref exported, .. } => {
                let mut planes = Vec::with_capacity(exported.planes.len());
                for p in &exported.planes {
                    let fd = p.fd.try_clone().map_err(|e| Error::io("duplicate DMA-BUF", e))?;
                    planes.push(DmaBufPlaneHandle { fd, offset: p.offset, stride: p.pitch, size: p.size });
                }
                Ok(SurfaceHandle::DmaBuf { fourcc: va::DRM_FORMAT_NV12, modifier: exported.modifier, planes })
            }
            #[cfg(target_os = "windows")]
            Backing::D3d11(ref leased) => Ok(SurfaceHandle::NtHandle(leased.export()?)),
            #[cfg(target_os = "windows")]
            Backing::D3d11Slice { .. } => Err(Error::Media("direct slice surfaces are same-device only; no NT handle".into())),
            Backing::Cpu(_) => Err(Error::Media(format!("{self:?} is in memory: nothing to export"))),
            #[cfg(test)]
            Backing::Empty => Err(Error::Media(format!("{self:?} is empty: nothing to export"))),
        }
    }
}

#[cfg(test)]
impl Surface {
    /// The same lease, as one of a pool numbered `generation`.
    pub(crate) fn of_generation(self, generation: u64) -> Surface {
        Surface { pool_generation: generation, ..self }
    }

    /// A surface with nothing behind it, for tests that move pictures without a GPU: `id` names
    /// it, `width` by `height` is its size, and `out`, when given, counts it as a lease out of a
    /// pool until it is dropped (one more now, one fewer then).
    pub(crate) fn empty(id: u32, width: u32, height: u32, out: Option<Arc<AtomicUsize>>) -> Surface {
        let counted = out.map(|out| {
            out.fetch_add(1, Ordering::AcqRel);
            Counted(out)
        });
        Surface { backing: Backing::Empty, pool_generation: 0, id, width, height, _counted: counted }
    }
}

impl fmt::Debug for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Surface({})", self.id)
    }
}

/// The handles of one surface, as another process imports them.
#[derive(Debug)]
pub enum SurfaceHandle {
    #[cfg(target_os = "linux")]
    DmaBuf {
        /// DRM fourcc, `NV12`.
        fourcc: u32,
        modifier: u64,
        /// Plane 0 the luma, plane 1 the interleaved chroma; each with its own descriptor, which
        /// may name the same buffer.
        planes: Vec<DmaBufPlaneHandle>,
    },
    #[cfg(windows)]
    NtHandle(std::os::windows::io::OwnedHandle),
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DmaBufPlaneHandle {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
    pub size: u32,
}

/// A picture in memory, 8-bit NV12, to be uploaded into a surface (what a software decoder or a
/// drawn test picture gives).
pub struct Nv12Picture {
    frame: Frame,
    width: u32,
    height: u32,
}

// SAFETY: the frame and its buffer are owned by the picture alone.
unsafe impl Send for Nv12Picture {}

/// The two planes of an `Nv12Picture`, writable: the luma, `height` lines of `y_stride` bytes,
/// then the interleaved chroma, `height / 2` lines of `uv_stride` bytes.
pub struct Nv12Planes<'a> {
    pub y: &'a mut [u8],
    pub y_stride: usize,
    pub uv: &'a mut [u8],
    pub uv_stride: usize,
}

impl Nv12Picture {
    /// A picture of `width` by `height` (both even).
    pub fn new(width: u32, height: u32) -> Result<Nv12Picture, Error> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(Error::Media(format!("an NV12 picture of {width}x{height}")));
        }
        let frame = Frame::alloc()?;
        // SAFETY: a fresh frame gets its own buffer.
        unsafe {
            (*frame.0).format = ff::AVPixelFormat::AV_PIX_FMT_NV12 as i32;
            (*frame.0).width = width as i32;
            (*frame.0).height = height as i32;
            check(ff::av_frame_get_buffer(frame.0, 0), "NV12 picture")?;
        }
        Ok(Nv12Picture { frame, width, height })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn planes(&mut self) -> Result<Nv12Planes<'_>, Error> {
        // SAFETY: the buffer is the picture's; made writable first, then its two planes are
        // borrowed for as long as the picture is.
        unsafe {
            check(ff::av_frame_make_writable(self.frame.0), "NV12 picture")?;
            let f = &*self.frame.0;
            let (y_stride, uv_stride) = (f.linesize[0] as usize, f.linesize[1] as usize);
            let y = std::slice::from_raw_parts_mut(f.data[0], y_stride * self.height as usize);
            let uv = std::slice::from_raw_parts_mut(f.data[1], uv_stride * (self.height as usize / 2));
            Ok(Nv12Planes { y, y_stride, uv, uv_stride })
        }
    }
}

impl Nv12Picture {
    /// The two planes to read: the luma and its stride, the chroma and its stride.
    fn rows(&self) -> (&[u8], usize, &[u8], usize) {
        // SAFETY: the buffer is the picture's and is only read while it is borrowed.
        unsafe {
            let f = &*self.frame.0;
            let (y_stride, uv_stride) = (f.linesize[0] as usize, f.linesize[1] as usize);
            let y = std::slice::from_raw_parts(f.data[0], y_stride * self.height as usize);
            let uv = std::slice::from_raw_parts(f.data[1], uv_stride * (self.height as usize / 2));
            (y, y_stride, uv, uv_stride)
        }
    }

    /// Copies `other`, a picture of the same size, into this one.
    fn copy_from(&mut self, other: &Nv12Picture) -> Result<(), Error> {
        if other.size() != self.size() {
            return Err(Error::Media(format!("a {}x{} picture into a {}x{} one", other.width, other.height, self.width, self.height)));
        }
        let w = self.width as usize;
        let (y, y_stride, uv, uv_stride) = other.rows();
        let to = self.planes()?;
        for (dst, src) in to.y.chunks_mut(to.y_stride).zip(y.chunks(y_stride)) {
            dst[..w].copy_from_slice(&src[..w]);
        }
        for (dst, src) in to.uv.chunks_mut(to.uv_stride).zip(uv.chunks(uv_stride)) {
            dst[..w].copy_from_slice(&src[..w]);
        }
        Ok(())
    }
}

#[cfg(test)]
impl Nv12Picture {
    /// The picture's bytes without the strides' padding: `height` luma lines of `width` bytes,
    /// then `height / 2` chroma lines of `width` bytes.
    pub(crate) fn packed(&self) -> Vec<u8> {
        let (y, y_stride, uv, uv_stride) = self.rows();
        let w = self.width as usize;
        let mut out = Vec::with_capacity(w * self.height as usize * 3 / 2);
        for row in y.chunks(y_stride).take(self.height as usize) {
            out.extend_from_slice(&row[..w]);
        }
        for row in uv.chunks(uv_stride).take(self.height as usize / 2) {
            out.extend_from_slice(&row[..w]);
        }
        out
    }
}

/// A slot of a CPU NV12 pool, leased: its picture goes back to the pool's free list when dropped.
struct CpuSlot {
    picture: Option<Nv12Picture>,
    id: u32,
    pool: Arc<Mutex<CpuPool>>,
}

impl Drop for CpuSlot {
    fn drop(&mut self) {
        if let Some(picture) = self.picture.take() {
            self.pool.lock().unwrap_or_else(|e| e.into_inner()).free.push((self.id, picture));
        }
    }
}

/// The surfaces of a CPU NV12 pool: those free for reuse, and the id of the next one made.
#[derive(Default)]
struct CpuPool {
    free: Vec<(u32, Nv12Picture)>,
    next: u32,
}

/// NV12 surfaces of one size on a device, which pictures in memory are uploaded into. Made as they
/// are first needed and kept for reuse; at most the leases' limit are out at once, and an upload
/// while all are out gets none.
pub struct UploadPool {
    backend: PoolBackend,
    pool_generation: u64,
    width: u32,
    height: u32,
    #[cfg(target_os = "linux")]
    layout: SurfaceLayout,
    leases: Leases,
}

enum PoolBackend {
    /// FFmpeg's VA-API frames context, which owns the layout it was asked for.
    #[cfg(target_os = "linux")]
    Va(Buffer),
    /// D3D11 textures on the decoder's device.
    #[cfg(target_os = "windows")]
    D3d11(TexturePool),
    /// CPU-backed NV12 pictures (`wl_shm` path and tests).
    Cpu(Arc<Mutex<CpuPool>>),
}

// SAFETY: the FFmpeg contexts are reference counted and only the owner's thread makes surfaces
// from them; leases go back from any thread through FFmpeg's thread-safe buffer pool.
#[cfg(target_os = "linux")]
unsafe impl Send for UploadPool {}

impl UploadPool {
    /// Up to `size` surfaces of `width` by `height` on `device`, in its layout.
    pub fn new(device: &GpuDevice, width: u32, height: u32, size: usize) -> Result<UploadPool, Error> {
        Self::sharing(device, width, height, Leases::new(size))
    }

    /// The same, with the surfaces' layout one of `modifiers` (DRM format modifiers; 0 is
    /// linear), whatever the device's layout; none given, the driver's choice.
    #[cfg(target_os = "linux")]
    pub fn with_modifiers(device: &GpuDevice, width: u32, height: u32, size: usize, modifiers: &[u64]) -> Result<UploadPool, Error> {
        let layout = if modifiers == SurfaceLayout::Linear.modifiers() { SurfaceLayout::Linear } else { SurfaceLayout::DriverDefault };
        Self::make(device, width, height, Leases::new(size), modifiers, layout)
    }

    /// Surfaces of `width` by `height` on `device`, in its layout, counted by `leases` together with
    /// the other pools that share them.
    pub(crate) fn sharing(device: &GpuDevice, width: u32, height: u32, leases: Leases) -> Result<UploadPool, Error> {
        #[cfg(target_os = "linux")]
        {
            Self::make(device, width, height, leases, device.modifiers(), device.layout())
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::make(device, width, height, leases, &[])
        }
    }

    fn make(
        device: &GpuDevice,
        width: u32,
        height: u32,
        leases: Leases,
        modifiers: &[u64],
        #[cfg(target_os = "linux")] layout: SurfaceLayout,
    ) -> Result<UploadPool, Error> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(Error::Media(format!("NV12 surfaces of {width}x{height}")));
        }
        let backend = Self::backend(device, width, height, modifiers)?;
        Ok(UploadPool {
            backend,
            pool_generation: next_pool_generation(),
            width,
            height,
            #[cfg(target_os = "linux")]
            layout,
            leases,
        })
    }

    // A function of its own, and `?` in its caller: where a backend has no variant (a Windows
    // build outside tests) the caller's code after it stays reachable to the compiler.
    fn backend(device: &GpuDevice, width: u32, height: u32, modifiers: &[u64]) -> Result<PoolBackend, Error> {
        #[cfg(not(target_os = "linux"))]
        let _ = (width, height, modifiers);
        match device.kind() {
            #[cfg(target_os = "linux")]
            Kind::Va(va) => {
                ffi::quiet_logs();
                Ok(PoolBackend::Va(va::nv12_frames(&va.0, width, height, modifiers)?))
            }
            #[cfg(target_os = "windows")]
            Kind::D3d11(device) => Ok(PoolBackend::D3d11(TexturePool::new(device.clone(), width, height))),
            #[cfg(target_os = "linux")]
            Kind::Nvdec(_) => Ok(PoolBackend::Cpu(Arc::default())),
            Kind::Cpu => Ok(PoolBackend::Cpu(Arc::default())),
            #[cfg(test)]
            Kind::Memory(_) => Ok(PoolBackend::Cpu(Arc::default())),
        }
    }

    /// How many leases are out now (of every pool sharing them).
    pub fn held(&self) -> usize {
        self.leases.held()
    }

    /// How many leases may be out at once.
    pub fn size(&self) -> usize {
        self.leases.limit()
    }

    /// The size of its surfaces.
    pub(crate) fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Whether this pool hands out CPU-backed NV12 pictures in memory.
    pub(crate) fn is_cpu(&self) -> bool {
        matches!(self.backend, PoolBackend::Cpu(_))
    }

    /// Leases a free CPU-backed surface and writes directly into it via `fill`, avoiding an
    /// intermediate scratch buffer and extra copy. Returns `Ok(None)` while every lease is out.
    pub(crate) fn place_in_memory(&self, fill: impl FnOnce(&mut Nv12Picture) -> Result<(), Error>) -> Result<Option<Surface>, PlaceError> {
        let PoolBackend::Cpu(ref pool) = self.backend else {
            return Err(PlaceError::Surfaces(Error::Media("direct in-memory placement requires a CPU pool".into())));
        };
        let Some(counted) = self.leases.take() else {
            return Ok(None);
        };
        Ok(Some(self.fill_in_memory(pool, counted, fill)?))
    }

    /// Uploads `picture` into a free surface and leases it out; `None` while every lease is out.
    pub fn upload(&self, picture: &Nv12Picture) -> Result<Option<Surface>, Error> {
        self.place(picture).map_err(Error::from)
    }

    /// `upload`, telling a picture that fails alone from a pool that cannot go on.
    pub(crate) fn place(&self, picture: &Nv12Picture) -> Result<Option<Surface>, PlaceError> {
        if picture.size() != (self.width, self.height) {
            return Err(PlaceError::Surfaces(Error::Media(format!(
                "a {}x{} picture for {}x{} surfaces",
                picture.width, picture.height, self.width, self.height
            ))));
        }
        let Some(counted) = self.leases.take() else {
            return Ok(None);
        };
        // A failure counts the lease back by dropping `counted`.
        self.fill(picture, counted).map(Some)
    }

    /// A texture's write failure as the pool tells it, warning once per sink of a keyed mutex an
    /// importer kept.
    #[cfg(target_os = "windows")]
    fn written(&self, e: WriteError) -> PlaceError {
        match e {
            WriteError::KeyHeld(why) => {
                if !self.leases.key_held_told.swap(true, Ordering::AcqRel) {
                    tracing::warn!(why, "an importer keeps a surface's keyed mutex: its picture fails (told once per sink)");
                }
                PlaceError::KeyHeld(why)
            }
            WriteError::StillBusy(why) => {
                tracing::warn!(why, "the upload texture stayed busy: its picture fails");
                PlaceError::StillBusy(why)
            }
            WriteError::Failed(e) => PlaceError::Surfaces(e),
        }
    }

    /// Copies the hardware picture `frame` (a D3D11 frame of FFmpeg's decoder: its texture array
    /// and the picture's slice) on the GPU into a free surface, from the slice's top left corner and
    /// of the pool's size, and leases it out; `None` while every lease is out.
    #[cfg(target_os = "windows")]
    pub(crate) fn copy_in(&self, frame: &ff::AVFrame) -> Result<Option<Surface>, PlaceError> {
        let Some(counted) = self.leases.take() else {
            return Ok(None);
        };
        // A failure counts the lease back by dropping `counted`.
        match self.backend {
            PoolBackend::D3d11(ref pool) => {
                let leased = pool.copy(frame).map_err(|e| self.written(e))?;
                let surface = Surface {
                    id: leased.id(),
                    pool_generation: self.pool_generation,
                    backing: Backing::D3d11(leased),
                    width: self.width,
                    height: self.height,
                    _counted: Some(counted),
                };
                Ok(Some(surface))
            }
            PoolBackend::Cpu(_) => Err(PlaceError::Surfaces(Error::Media("a CPU pool takes no hardware picture".into()))),
        }
    }

    /// Copies the hardware picture `frame` (one of FFmpeg's NVDEC decoder, in the GPU's memory, its
    /// size rounded up to even the pool's) into a free surface in memory and leases it out; `None`
    /// while every lease is out.
    #[cfg(target_os = "linux")]
    pub(crate) fn copy_out(&self, frame: &ff::AVFrame) -> Result<Option<Surface>, PlaceError> {
        let Some(counted) = self.leases.take() else {
            return Ok(None);
        };
        // A failure counts the lease back by dropping `counted`.
        match self.backend {
            PoolBackend::Cpu(ref pool) => {
                let surface = self.fill_in_memory(pool, counted, |picture| {
                    let source = Frame::alloc()?;
                    // SAFETY: both frames are valid; the new one takes a reference to the picture,
                    // whose memory has the even size, and the picture it is copied into is the
                    // surface's own and of that size.
                    unsafe {
                        check(ff::av_frame_ref(source.0, frame), "the picture in the GPU's memory")?;
                        (*source.0).height = self.height as i32;
                        check(ff::av_frame_make_writable(picture.frame.0), "NV12 picture")?;
                        check(ff::av_hwframe_transfer_data(picture.frame.0, source.0, 0), "copy the picture out of the GPU")?;
                    }
                    Ok(())
                })?;
                Ok(Some(surface))
            }
            PoolBackend::Va(_) => Err(PlaceError::Surfaces(Error::Media("a pool of VA surfaces takes no picture of NVDEC's".into()))),
        }
    }

    /// A free surface of the pool in memory `pool`, or a new one, written by `fill`, leased.
    fn fill_in_memory(
        &self,
        pool: &Arc<Mutex<CpuPool>>,
        counted: Counted,
        fill: impl FnOnce(&mut Nv12Picture) -> Result<(), Error>,
    ) -> Result<Surface, Error> {
        let reused = pool.lock().unwrap_or_else(|e| e.into_inner()).free.pop();
        let (id, picture) = match reused {
            Some(free) => free,
            None => {
                let id = {
                    let mut pool = pool.lock().unwrap_or_else(|e| e.into_inner());
                    pool.next += 1;
                    pool.next
                };
                (id, Nv12Picture::new(self.width, self.height)?)
            }
        };
        // Goes back to the pool when `fill` fails.
        let mut slot = CpuSlot { picture: Some(picture), id, pool: pool.clone() };
        if let Some(picture) = &mut slot.picture {
            fill(picture)?;
        }
        Ok(Surface { backing: Backing::Cpu(slot), pool_generation: self.pool_generation, id, width: self.width, height: self.height, _counted: Some(counted) })
    }

    /// A free surface of the pool, or a new one, with `picture` in it, leased. A function of its
    /// own for the reason `backend` is.
    fn fill(&self, picture: &Nv12Picture, counted: Counted) -> Result<Surface, PlaceError> {
        match self.backend {
            #[cfg(target_os = "linux")]
            PoolBackend::Va(ref frames) => {
                let frame = Frame::alloc()?;
                // SAFETY: the frame receives a surface of the pool, then the picture, a valid NV12
                // frame of the same size.
                unsafe {
                    let got = ff::av_hwframe_get_buffer(frames.0, frame.0, 0);
                    if got < 0 {
                        return Err(Error::Media(format!("upload surface: {} ({got})", ffi::av_error(got))).into());
                    }
                    check(ff::av_hwframe_transfer_data(frame.0, picture.frame.0, 0), "upload")?;
                }
                Ok(Surface::from_va(frame, self.pool_generation, counted, self.layout).map_err(Error::from)?)
            }
            #[cfg(target_os = "windows")]
            PoolBackend::D3d11(ref pool) => {
                let (y, y_stride, uv, uv_stride) = picture.rows();
                let leased = pool.upload(y, y_stride, uv, uv_stride).map_err(|e| self.written(e))?;
                Ok(Surface {
                    id: leased.id(),
                    pool_generation: self.pool_generation,
                    backing: Backing::D3d11(leased),
                    width: self.width,
                    height: self.height,
                    _counted: Some(counted),
                })
            }
            PoolBackend::Cpu(ref pool) => Ok(self.fill_in_memory(pool, counted, |slot| slot.copy_from(picture))?),
        }
    }
}

/// What one try of a step on a GPU resource that may still be in use by the GPU gave.
#[cfg(any(target_os = "windows", test))]
pub(crate) enum Try<T, E> {
    Done(T),
    /// The GPU still uses the resource: nothing was done, and the step may be tried again.
    Busy,
    Failed(E),
}

/// Why a step tried by `until_free` gave nothing.
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Waited<E> {
    /// The resource was still in use when the bound was reached, this long after the first try.
    StillBusy(std::time::Duration),
    Failed(E),
}

/// Tries `attempt` until it is done or fails, again each time it finds its resource still in use by
/// the GPU, for at most `bound` after the first try: what it gave with how long that took, or why it
/// gave nothing. Before each of the first `yields` tries again `sleep` is given no time (the thread
/// only gives way), before each later one `pause`, cut to what is left of the bound. Nothing is held
/// between tries (each try takes and gives back whatever lock it needs), and the wait is never left
/// to the driver. `elapsed` is the time since the first try: the thread's clock and sleep, or a
/// test's.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn until_free<T, E>(
    bound: std::time::Duration,
    yields: u32,
    pause: std::time::Duration,
    mut elapsed: impl FnMut() -> std::time::Duration,
    mut sleep: impl FnMut(std::time::Duration),
    mut attempt: impl FnMut() -> Try<T, E>,
) -> Result<(T, std::time::Duration), Waited<E>> {
    let mut again = 0u32;
    loop {
        match attempt() {
            Try::Done(value) => return Ok((value, elapsed())),
            Try::Failed(e) => return Err(Waited::Failed(e)),
            Try::Busy => {}
        }
        let waited = elapsed();
        if waited >= bound {
            return Err(Waited::StillBusy(waited));
        }
        again += 1;
        sleep(if again <= yields { std::time::Duration::ZERO } else { pause.min(bound - waited) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::decode::SurfaceLayout;

    /// What `tried_until_free` saw: what `until_free` gave, the tries, the pauses slept.
    type TriedUntilFree = (Result<(u8, std::time::Duration), Waited<&'static str>>, u32, Vec<std::time::Duration>);

    /// `until_free` on a clock that moves only by its sleeps: what it gave, the tries made, and
    /// every pause it slept (zero for a pause that only gives way), for an attempt that finds the
    /// resource busy at its first `busy` tries (`None`: at every try) and otherwise gives `then`.
    fn tried_until_free(
        bound_ms: u64,
        yields: u32,
        pause_ms: u64,
        busy: Option<u32>,
        then: Result<u8, &'static str>,
    ) -> TriedUntilFree {
        use std::{cell::Cell, time::Duration};
        let now = Cell::new(Duration::ZERO);
        let mut slept = Vec::new();
        let mut tries = 0;
        let got = until_free(
            Duration::from_millis(bound_ms),
            yields,
            Duration::from_millis(pause_ms),
            || now.get(),
            |pause| {
                slept.push(pause);
                now.set(now.get() + pause);
            },
            || {
                tries += 1;
                if busy.is_none_or(|busy| tries <= busy) {
                    return Try::Busy;
                }
                match then {
                    Ok(value) => Try::Done(value),
                    Err(e) => Try::Failed(e),
                }
            },
        );
        (got, tries, slept)
    }

    #[test]
    fn a_resource_the_gpu_still_uses_is_tried_again_first_giving_way_then_after_each_pause_until_it_is_free() {
        let ms = std::time::Duration::from_millis;
        assert_eq!(tried_until_free(50, 0, 1, Some(3), Ok(7)), (Ok((7, ms(3))), 4, vec![ms(1); 3]));
        // Two tries again that only give way, then pauses.
        assert_eq!(tried_until_free(50, 2, 1, Some(4), Ok(7)), (Ok((7, ms(2))), 5, vec![ms(0), ms(0), ms(1), ms(1)]));
        // Free at once: one try, no pause.
        assert_eq!(tried_until_free(50, 2, 1, Some(0), Ok(7)), (Ok((7, ms(0))), 1, vec![]));
    }

    #[test]
    fn a_resource_still_in_use_at_the_bound_is_given_up_there_after_a_last_try() {
        let ms = std::time::Duration::from_millis;
        // After a try that gave way, pauses of 3 ms within a bound of 10 ms: tries at 0, 0, 3, 6,
        // 9 and 10 ms, the last pause cut to what is left of the bound.
        let (got, tries, slept) = tried_until_free(10, 1, 3, None, Ok(7));
        assert_eq!(got, Err(Waited::StillBusy(ms(10))));
        assert_eq!((tries, slept), (6, vec![ms(0), ms(3), ms(3), ms(3), ms(1)]));
        // Free at the last try within the bound: done.
        assert_eq!(tried_until_free(10, 1, 3, Some(5), Ok(7)).0, Ok((7, ms(10))));
    }

    #[test]
    fn a_try_that_fails_for_another_reason_is_not_tried_again() {
        assert_eq!(tried_until_free(50, 0, 1, Some(0), Err("device removed")), (Err(Waited::Failed("device removed")), 1, vec![]));
        let ms = std::time::Duration::from_millis;
        assert_eq!(tried_until_free(50, 0, 1, Some(2), Err("device removed")), (Err(Waited::Failed("device removed")), 3, vec![ms(1); 2]));
    }

    #[test]
    fn an_empty_surface_is_a_lease_out_until_it_is_dropped() {
        let out = Arc::new(AtomicUsize::new(0));
        let surface = Surface::empty(7, 64, 36, Some(out.clone()));
        assert_eq!(out.load(Ordering::Acquire), 1);
        assert_eq!((surface.id(), surface.size()), (7, (64, 36)));
        assert_eq!(format!("{surface:?}"), "Surface(7)");
        drop(surface);
        assert_eq!(out.load(Ordering::Acquire), 0);
    }

    #[test]
    fn an_empty_surface_has_nothing_to_export() {
        assert!(Surface::empty(1, 2, 2, None).export().is_err());
    }

    /// A picture of `width` by `height` whose every byte is `value`.
    fn filled(width: u32, height: u32, value: u8) -> Nv12Picture {
        let mut picture = Nv12Picture::new(width, height).unwrap();
        let planes = picture.planes().unwrap();
        planes.y.fill(value);
        planes.uv.fill(value);
        picture
    }

    #[test]
    fn a_pool_in_memory_leases_up_to_its_limit_and_reuses_what_comes_back() {
        let device = GpuDevice::memory(SurfaceLayout::Linear);
        let pool = UploadPool::new(&device, 8, 4, 2).unwrap();
        let a = pool.upload(&filled(8, 4, 1)).unwrap().unwrap();
        let b = pool.upload(&filled(8, 4, 2)).unwrap().unwrap();
        assert_eq!(pool.held(), 2);
        assert!(pool.upload(&filled(8, 4, 3)).unwrap().is_none(), "every lease is out");
        assert_eq!(pool.held(), 2);
        let (a_id, b_id) = (a.id(), b.id());
        assert_ne!(a_id, b_id);
        drop(a);
        assert_eq!(pool.held(), 1);
        let c = pool.upload(&filled(8, 4, 4)).unwrap().unwrap();
        assert_eq!(c.id(), a_id, "the surface given back is the one reused");
        assert_eq!(c.download().unwrap().packed(), vec![4; 8 * 4 * 3 / 2]);
        assert_eq!(b.download().unwrap().packed(), vec![2; 8 * 4 * 3 / 2], "a held lease is never written into");
        assert!(c.export().is_err());
    }

    #[test]
    fn pools_sharing_leases_count_them_together_and_a_lease_outlives_its_pool() {
        let device = GpuDevice::memory(SurfaceLayout::Linear);
        let leases = Leases::new(2);
        let small = UploadPool::sharing(&device, 4, 2, leases.clone()).unwrap();
        let kept = small.upload(&filled(4, 2, 9)).unwrap().unwrap();
        let kept_key = kept.buffer_key();
        drop(small);
        let big = UploadPool::sharing(&device, 8, 4, leases.clone()).unwrap();
        let one = big.upload(&filled(8, 4, 1)).unwrap().unwrap();
        assert_ne!(kept_key.pool_generation, one.buffer_key().pool_generation, "recreated pools must have distinct pool_generation");
        assert!(big.upload(&filled(8, 4, 1)).unwrap().is_none(), "the old size's lease still counts");
        assert_eq!(kept.download().unwrap().packed(), vec![9; 4 * 2 * 3 / 2]);
        assert!(kept.cpu_nv12().is_some());
        drop(kept);
        assert_eq!(leases.held(), 1);
    }

    #[test]
    fn a_picture_of_another_size_is_refused() {
        let device = GpuDevice::memory(SurfaceLayout::Linear);
        let pool = UploadPool::new(&device, 8, 4, 2).unwrap();
        assert!(pool.upload(&filled(4, 4, 0)).is_err());
        assert_eq!(pool.held(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn exported_layout_check_refuses_non_zero_modifiers_for_linear_and_accepts_any_for_driver_default() {
        assert!(check_exported_layout(SurfaceLayout::Linear, 0).is_ok());
        assert!(check_exported_layout(SurfaceLayout::Linear, 1).is_err());
        assert!(check_exported_layout(SurfaceLayout::Linear, 0x00ff_ffff_ffff_ffff).is_err());
        assert!(check_exported_layout(SurfaceLayout::DriverDefault, 0).is_ok());
        assert!(check_exported_layout(SurfaceLayout::DriverDefault, 1).is_ok());
        assert!(check_exported_layout(SurfaceLayout::DriverDefault, 0x00ff_ffff_ffff_ffff).is_ok());
    }
}
