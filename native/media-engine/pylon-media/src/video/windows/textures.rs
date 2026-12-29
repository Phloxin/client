// The NV12 textures decoded pictures are handed out in on Windows: made on the decoder's device as
// they are first needed, each with an NT handle another process opens it by, and kept for reuse. A
// hardware picture is copied into one on the GPU (the decoder's texture array cannot be shared
// slice by slice); a picture in memory is written into a staging texture and copied into one. Every
// copy runs under FFmpeg's lock of the device, which every sink's decoder takes too, and the device's
// fence is waited for after it: a texture is handed on only once the GPU has written it.
//
// A lease (`Leased`) keeps its texture out of its pool: nothing writes into it until the lease is
// dropped, which puts the texture back, or lets it go when its pool is gone. The memory lives as
// long as anything holds it: the lease, or a handle another process opened.

use std::{
    cell::RefCell,
    os::windows::io::{FromRawHandle, OwnedHandle},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ::windows::{
    Win32::Graphics::{
        Direct3D11::{
            D3D11_BIND_DECODER, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ,
            D3D11_MAP_WRITE, D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX,
            D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Texture2D,
        },
        Dxgi::{
            Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
            DXGI_ERROR_WAS_STILL_DRAWING, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIKeyedMutex, IDXGIResource1,
        },
    },
    core::{HRESULT, Interface, PCWSTR},
};
use ffmpeg_sys_next as ff;

use super::device::{DefaultDevice, Event};
use crate::{
    Error,
    video::decode::surface::{Try, Waited, until_free},
};

/// The key the writer and the importer of a texture with a keyed mutex take in turn.
const KEY: u64 = 0;

/// How long a write waits for the keyed mutex of its texture. A texture is written only while no
/// lease of it is out, so the wait is only for an importer that kept the key after its release;
/// the write runs under FFmpeg's lock, which every sink's decoder waits for meanwhile.
const KEYED_MUTEX_WAIT_MS: u32 = 50;

/// How long an upload tries again to map its staging texture while the driver says the GPU still
/// uses it; past this the picture fails alone. On a laptop's NVIDIA Quadro P500 (user-mode driver
/// 31.0.15.3878) the first map after the copy before it was found done by the fence was refused as
/// busy in 758 of 820 uploads (320x180 to 1280x720, most of the others a new pool's first), and the
/// next try, 3 to 46 µs later, mapped it every time; its Intel UHD 620 never refused one. 10 ms is
/// 200 times the longest seen and less than a picture's interval at 60 a second.
const STAGING_BUSY_BOUND: Duration = Duration::from_millis(10);
/// Tries again that only give the thread up first: the measured refusals all cleared by then.
const STAGING_BUSY_YIELDS: u32 = 8;
/// The pause between two later tries, the lock let go meanwhile.
const STAGING_BUSY_PAUSE: Duration = Duration::from_millis(1);

/// Why a texture of a pool was not written.
pub(crate) enum WriteError {
    /// Its keyed mutex was not given within `KEYED_MUTEX_WAIT_MS`: an importer keeps it. Only this
    /// picture fails; the pool goes on (the texture is let go).
    KeyHeld(String),
    /// The upload's staging texture was still in use by the GPU after `STAGING_BUSY_BOUND`, or
    /// FFmpeg's context lock was busy past `CONTEXT_LOCK_TIMEOUT`. Only this picture is dropped;
    /// the pool goes on.
    StillBusy(String),
    /// The device could not make or write the texture.
    Failed(Error),
}

impl From<Error> for WriteError {
    fn from(e: Error) -> WriteError {
        WriteError::Failed(e)
    }
}

impl From<WriteError> for Error {
    fn from(e: WriteError) -> Error {
        match e {
            WriteError::KeyHeld(why) | WriteError::StillBusy(why) => Error::Media(why),
            WriteError::Failed(e) => e,
        }
    }
}

/// How long a pool copy or upload waits for FFmpeg's context lock before dropping the picture.
const CONTEXT_LOCK_TIMEOUT: Duration = Duration::from_millis(100);

/// Classifies a timed-out `try_submit_timeout` on the pool's device: a removed device fails the
/// pool; a busy context lock on a live device drops only this picture.
fn on_lock_timeout(lost: Option<String>, timeout: Duration) -> WriteError {
    match lost {
        Some(lost) => WriteError::Failed(Error::Media(lost)),
        None => WriteError::StillBusy(format!("the D3D11 context lock was busy for {} ms", timeout.as_millis())),
    }
}

/// Finishes the unmap-and-copy submission of an upload: if the staging texture was never unmapped
/// (because the context lock timed out or an error happened before `Unmap`), clears `staging` so
/// the next upload allocates a fresh unmapped staging texture instead of mapping an already-mapped
/// one.
fn finish_upload_submit<T>(
    unmapped: bool,
    staging: &RefCell<Option<T>>,
    submitted: Result<Option<u64>, WriteError>,
    lost: impl FnOnce() -> Option<String>,
    timeout: Duration,
) -> Result<u64, WriteError> {
    if !unmapped {
        *staging.borrow_mut() = None;
    }
    match submitted? {
        Some(value) => Ok(value),
        None => Err(on_lock_timeout(lost(), timeout)),
    }
}

/// One NV12 texture: its id on the device, its size, an optional NT handle (shared sidecar path),
/// and its keyed mutex when the device's textures carry one.
struct Texture {
    id: u32,
    width: u32,
    height: u32,
    texture: ID3D11Texture2D,
    handle: Option<OwnedHandle>,
    mutex: Option<IDXGIKeyedMutex>,
}

/// A texture description for NV12 textures of `width` by `height`.
fn nv12(width: u32, height: u32, usage: D3D11_USAGE, bind: u32, cpu: u32, misc: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: misc,
    }
}

/// A texture of the description `desc` on `device`, `what` in errors.
fn make_texture(device: &DefaultDevice, desc: &D3D11_TEXTURE2D_DESC, what: &str) -> Result<ID3D11Texture2D, Error> {
    let mut made = None;
    // SAFETY: the description lives through the call, which writes the texture.
    unsafe { device.device.CreateTexture2D(desc, None, Some(&mut made)) }.map_err(|e| device.failed(what, e))?;
    made.ok_or_else(|| Error::Media(format!("{what}: none made")))
}

fn same_device_bind_order(decoder: u32, srv: u32) -> [(u32, &'static str); 3] {
    [(decoder | srv, "DECODER|SRV"), (srv, "SRV"), (decoder, "DECODER")]
}

impl Texture {
    /// A new texture: either same-device (`MiscFlags = 0`, trying `DECODER|SRV`, then `SRV`, then
    /// `DECODER`) for the native viewer, or NT-handle shared for the frozen sidecar.
    fn make(device: &DefaultDevice, width: u32, height: u32) -> Result<Texture, Error> {
        if device.same_device_direct {
            let candidates = same_device_bind_order(D3D11_BIND_DECODER.0 as u32, D3D11_BIND_SHADER_RESOURCE.0 as u32);
            let mut last_err = None;
            let mut created = None;
            for (bind, label) in candidates {
                let desc = nv12(width, height, D3D11_USAGE_DEFAULT, bind, 0, 0);
                match make_texture(device, &desc, &format!("a same-device {width}x{height} NV12 texture ({label})")) {
                    Ok(tex) => {
                        created = Some(tex);
                        break;
                    }
                    Err(err) => last_err = Some(err),
                }
            }
            let texture = created.ok_or_else(|| last_err.unwrap_or_else(|| Error::Media("same-device NV12 texture creation failed".into())))?;
            return Ok(Texture { id: device.texture_id(), width, height, texture, handle: None, mutex: None });
        }
        let sharing = if device.keyed_mutex { D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX } else { D3D11_RESOURCE_MISC_SHARED };
        let misc = (sharing.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32;
        let desc = nv12(width, height, D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0, misc);
        let texture = make_texture(device, &desc, &format!("a shareable {width}x{height} NV12 texture ({})", device.sharing()))?;
        // SAFETY: COM calls on the texture just made; the handle is new and owned from here on.
        let (handle, mutex) = unsafe {
            let resource: IDXGIResource1 = texture.cast().map_err(|e| device.failed("IDXGIResource1", e))?;
            let access = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;
            let handle = resource.CreateSharedHandle(None, access, PCWSTR::null()).map_err(|e| device.failed("CreateSharedHandle", e))?;
            let handle = OwnedHandle::from_raw_handle(handle.0);
            let mutex = if device.keyed_mutex {
                Some(texture.cast::<IDXGIKeyedMutex>().map_err(|e| device.failed("IDXGIKeyedMutex", e))?)
            } else {
                None
            };
            (handle, mutex)
        };
        Ok(Texture { id: device.texture_id(), width, height, texture, handle: Some(handle), mutex })
    }

    /// Runs `access`, which queues work on the texture, between taking its keyed mutex and giving
    /// it back when it has one. Called under FFmpeg's lock; no early return between the two.
    fn accessed(&self, device: &DefaultDevice, access: impl FnOnce()) -> Result<(), WriteError> {
        let Some(mutex) = &self.mutex else {
            access();
            return Ok(());
        };
        // Called through the table: the wrapper's result counts WAIT_TIMEOUT (0x102) and
        // WAIT_ABANDONED (0x80) as successes, and only S_OK gives the key.
        // SAFETY: the keyed mutex is the texture's own.
        let taken: HRESULT = unsafe { (Interface::vtable(mutex).AcquireSync)(Interface::as_raw(mutex), KEY, KEYED_MUTEX_WAIT_MS) };
        if taken != HRESULT(0) {
            if let Some(lost) = device.lost() {
                return Err(WriteError::Failed(Error::Media(lost)));
            }
            return Err(WriteError::KeyHeld(format!(
                "texture {}: its keyed mutex was not given within {KEYED_MUTEX_WAIT_MS} ms ({:#x})",
                self.id, taken.0
            )));
        }
        access();
        // SAFETY: the key taken above.
        unsafe { mutex.ReleaseSync(KEY) }.map_err(|e| WriteError::Failed(device.failed("ReleaseSync", e)))
    }
}

/// The textures of a pool that are free for reuse, until the pool is gone.
#[derive(Default)]
struct Free {
    textures: Vec<Texture>,
    closed: bool,
}

/// Shareable NV12 textures of one size on the decoder's device, made as they are first needed and
/// kept for reuse; how many may be out at once is counted by the owner.
pub(crate) struct TexturePool {
    device: Arc<DefaultDevice>,
    width: u32,
    height: u32,
    free: Arc<Mutex<Free>>,
    /// What a picture in memory is written into before its copy, made at the first upload.
    staging: RefCell<Option<ID3D11Texture2D>>,
    /// What the owner's thread waits for the GPU on.
    event: RefCell<Event>,
}

impl TexturePool {
    /// A pool of `width` by `height` textures (both even) on `device`. Makes nothing yet.
    pub(crate) fn new(device: Arc<DefaultDevice>, width: u32, height: u32) -> TexturePool {
        TexturePool { device, width, height, free: Arc::default(), staging: RefCell::default(), event: RefCell::default() }
    }

    /// A free texture of the pool, or a new one.
    fn take(&self) -> Result<Texture, Error> {
        let reused = self.free.lock().unwrap_or_else(|e| e.into_inner()).textures.pop();
        match reused {
            Some(texture) => Ok(texture),
            None => Texture::make(&self.device, self.width, self.height),
        }
    }

    /// `texture`, written and ready, leased out.
    fn lease(&self, texture: Texture) -> Leased {
        Leased { texture: Some(texture), free: self.free.clone(), device: self.device.clone() }
    }

    /// Waits for the GPU's work up to `value`.
    fn wait(&self, value: u64) -> Result<(), Error> {
        self.device.wait(value, &mut self.event.borrow_mut())
    }

    /// Copies the picture of `frame`, a D3D11 frame of FFmpeg's (the decoder's texture array in
    /// `data[0]`, the picture's slice in `data[1]`), from the top left of its slice into a texture
    /// of the pool, on the GPU, and leases the texture out once the GPU has done the copy. A
    /// texture whose copy failed is let go, not reused.
    pub(crate) fn copy(&self, frame: &ff::AVFrame) -> Result<Leased, WriteError> {
        let raw = frame.data[0] as *mut std::ffi::c_void;
        let slice = frame.data[1] as usize as u32;
        // SAFETY: a D3D11 frame holds a reference to its texture for as long as it lives.
        let source = unsafe { ID3D11Texture2D::from_raw_borrowed(&raw) }.ok_or_else(|| Error::Media("the decoded frame has no texture".into()))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the texture is valid and the description is written by the call.
        unsafe { source.GetDesc(&mut desc) };
        if self.width > desc.Width || self.height > desc.Height || slice >= desc.ArraySize {
            return Err(WriteError::Failed(Error::Media(format!(
                "a {}x{} picture from slice {slice} of a {}x{} texture array of {}",
                self.width, self.height, desc.Width, desc.Height, desc.ArraySize
            ))));
        }
        let texture = self.take()?;
        // NV12 copies take even sizes, which the pool's are.
        let area = D3D11_BOX { left: 0, top: 0, front: 0, right: self.width, bottom: self.height, back: 1 };
        #[cfg(test)]
        self.device.hold_copy_lock_as_told();
        let Some(value) = self.device.try_submit_timeout(CONTEXT_LOCK_TIMEOUT, |context| {
            texture.accessed(&self.device, || {
                // SAFETY: both textures are NV12 on this device; the box is inside the source's
                // slice and the size of the destination.
                unsafe { context.CopySubresourceRegion(&texture.texture, 0, 0, 0, 0, source, slice, Some(&area)) }
            })
        })? else {
            return Err(on_lock_timeout(self.device.lost(), CONTEXT_LOCK_TIMEOUT));
        };
        self.wait(value)?;
        Ok(self.lease(texture))
    }

    /// The pool's staging texture, made at the first upload.
    fn staging(&self) -> Result<ID3D11Texture2D, Error> {
        let mut staging = self.staging.borrow_mut();
        if let Some(texture) = staging.as_ref() {
            return Ok(texture.clone());
        }
        let desc = nv12(self.width, self.height, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_WRITE.0 as u32, 0);
        let made = make_texture(&self.device, &desc, &format!("a {}x{} NV12 upload texture", self.width, self.height))?;
        *staging = Some(made.clone());
        Ok(made)
    }

    /// Writes an NV12 picture in memory of the pool's size (its luma, `height` lines of `y_stride`
    /// bytes, then its interleaved chroma, `height / 2` lines of `uv_stride` bytes) into a texture
    /// of the pool, and leases the texture out once the GPU has done the copy. A texture whose copy
    /// failed is let go, not reused.
    pub(crate) fn upload(&self, y: &[u8], y_stride: usize, uv: &[u8], uv_stride: usize) -> Result<Leased, WriteError> {
        let (w, h) = (self.width as usize, self.height as usize);
        if y.len() < y_stride * (h - 1) + w || uv.len() < uv_stride * (h / 2 - 1) + w {
            return Err(WriteError::Failed(Error::Media(format!("an NV12 picture too small for {w}x{h} textures"))));
        }
        let texture = self.take()?;
        let staging = self.staging()?;
        // Every upload waits for its copy before it returns, so the GPU is done with the staging
        // texture by the device's fence; a driver may still refuse to map it at once (NVIDIA's
        // does). The map never waits under the lock: it is tried again, the lock let go, within a
        // bound.
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let began = Instant::now();
        let mut tries = 0u32;
        let pause = |pause: Duration| if pause.is_zero() { std::thread::yield_now() } else { std::thread::sleep(pause) };
        let tried = until_free(STAGING_BUSY_BOUND, STAGING_BUSY_YIELDS, STAGING_BUSY_PAUSE, || began.elapsed(), pause, || {
            tries += 1;
            let Some(result) = self.device.try_with_context(CONTEXT_LOCK_TIMEOUT, |context| {
                // SAFETY: the staging texture is the pool's own, mapped for writing.
                unsafe { context.Map(&staging, 0, D3D11_MAP_WRITE, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32, Some(&mut mapped)) }
            }) else {
                return Try::Busy;
            };
            match result {
                Ok(()) => Try::Done(()),
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Try::Busy,
                Err(e) => Try::Failed(e),
            }
        });
        match tried {
            Ok(((), waited)) => {
                if tries > 1 {
                    tracing::trace!(waited_us = waited.as_micros() as u64, tries, "the upload texture was busy");
                }
            }
            Err(Waited::StillBusy(waited)) => {
                if let Some(lost) = self.device.lost() {
                    return Err(WriteError::Failed(Error::Media(lost)));
                }
                return Err(WriteError::StillBusy(format!(
                    "the {}x{} upload texture was still in use by the GPU after {} ms ({tries} tries)",
                    self.width,
                    self.height,
                    waited.as_millis()
                )));
            }
            Err(Waited::Failed(e)) => return Err(WriteError::Failed(self.device.failed("map the upload texture", e))),
        }
        // Written outside the lock: a mapped texture stays mapped while other work uses the context.
        let pitch = mapped.RowPitch as usize;
        // SAFETY: a mapped NV12 staging texture of the pool's size holds `h` luma lines of `pitch`
        // bytes, then `h / 2` chroma lines of `pitch` bytes; nothing else touches it until Unmap.
        let to = unsafe { std::slice::from_raw_parts_mut(mapped.pData as *mut u8, pitch * (h + h / 2)) };
        let (to_y, to_uv) = to.split_at_mut(pitch * h);
        for (row, line) in to_y.chunks_mut(pitch).enumerate() {
            line[..w].copy_from_slice(&y[row * y_stride..][..w]);
        }
        for (row, line) in to_uv.chunks_mut(pitch).enumerate() {
            line[..w].copy_from_slice(&uv[row * uv_stride..][..w]);
        }
        #[cfg(test)]
        self.device.hold_upload_lock_as_told();
        let mut unmapped = false;
        let submitted = self.device.try_submit_timeout(CONTEXT_LOCK_TIMEOUT, |context| {
            // SAFETY: the staging texture was mapped above; both textures are NV12 of one size on
            // this device.
            unsafe { context.Unmap(&staging, 0) };
            unmapped = true;
            texture.accessed(&self.device, || unsafe { context.CopySubresourceRegion(&texture.texture, 0, 0, 0, 0, &staging, 0, None) })
        });
        let value = finish_upload_submit(unmapped, &self.staging, submitted, || self.device.lost(), CONTEXT_LOCK_TIMEOUT)?;
        self.wait(value)?;
        Ok(self.lease(texture))
    }
}

impl Drop for TexturePool {
    fn drop(&mut self) {
        // Free textures go now, leased ones when their lease is dropped. Released after the list's
        // lock: that lock never encloses a D3D11 call.
        let gone = {
            let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
            free.closed = true;
            std::mem::take(&mut free.textures)
        };
        drop(gone);
    }
}

/// A lease of one texture of a pool: nothing writes into it while it lives.
pub(crate) struct Leased {
    texture: Option<Texture>,
    free: Arc<Mutex<Free>>,
    device: Arc<DefaultDevice>,
}

impl Drop for Leased {
    fn drop(&mut self) {
        // On whichever thread drops the lease (the presenter's, the host's). A texture whose pool is
        // gone is released after the list's lock: that lock never encloses a D3D11 call.
        let Some(texture) = self.texture.take() else {
            return;
        };
        let gone = {
            let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
            if free.closed {
                Some(texture)
            } else {
                free.textures.push(texture);
                None
            }
        };
        drop(gone);
    }
}

impl Leased {
    fn texture(&self) -> &Texture {
        self.texture.as_ref().expect("a lease holds its texture until it is dropped")
    }

    /// The texture's id on its device.
    pub(crate) fn id(&self) -> u32 {
        self.texture().id
    }

    /// Borrowed D3D11 texture for same-device presentation.
    pub(crate) fn texture_ref(&self) -> &ID3D11Texture2D {
        &self.texture().texture
    }

    /// Identifier of the `DefaultDevice` that owns this texture.
    pub(crate) fn device_id(&self) -> u64 {
        self.device.device_id
    }

    /// A new NT handle of the texture, the caller's to close.
    pub(crate) fn export(&self) -> Result<OwnedHandle, Error> {
        let handle = self
            .texture()
            .handle
            .as_ref()
            .ok_or_else(|| Error::Media("same-device pool texture has no NT handle".into()))?;
        handle.try_clone().map_err(|e| Error::io("duplicate a texture's NT handle", e))
    }

    /// Reads the texture back into memory (for checks: it waits for the GPU): `into` is given the
    /// luma, `height` lines, then the interleaved chroma, `height / 2` lines, both of the pitch
    /// given with them.
    pub(crate) fn read(&self, into: impl FnOnce(&[u8], &[u8], usize)) -> Result<(), Error> {
        let texture = self.texture();
        let (w, h) = (texture.width, texture.height);
        let desc = nv12(w, h, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, 0);
        let staging = make_texture(&self.device, &desc, &format!("a {w}x{h} NV12 read-back texture"))?;
        let value = self.device.submit(|context| {
            // SAFETY: both textures are NV12 of one size on this device.
            texture.accessed(&self.device, || unsafe { context.CopyResource(&staging, &texture.texture) }).map_err(Error::from)
        })?;
        self.device.wait(value, &mut Event::default())?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // The copy is done: the map does not wait.
        self.device
            .with_context(|context| {
                // SAFETY: the staging texture is this call's own, mapped for reading.
                unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            })
            .map_err(|e| self.device.failed("map the read-back texture", e))?;
        let pitch = mapped.RowPitch as usize;
        let h = h as usize;
        {
            // SAFETY: as in `upload`, for a texture mapped for reading.
            let data = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (h + h / 2)) };
            let (y, uv) = data.split_at(pitch * h);
            into(y, uv, pitch);
        }
        // SAFETY: mapped above, and nothing reads it any more.
        self.device.with_context(|context| unsafe { context.Unmap(&staging, 0) });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_device_bind_order_prefers_combined_then_srv_then_decoder() {
        let dec = D3D11_BIND_DECODER.0 as u32;
        let srv = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        assert_eq!(same_device_bind_order(dec, srv), [(dec | srv, "DECODER|SRV"), (srv, "SRV"), (dec, "DECODER")]);
    }

    #[test]
    fn a_timed_out_context_lock_is_still_busy_unless_the_device_was_removed() {
        let busy = on_lock_timeout(None, CONTEXT_LOCK_TIMEOUT);
        assert!(matches!(busy, WriteError::StillBusy(ref why) if why.contains("100 ms")));
        let removed = on_lock_timeout(Some("device removed".into()), CONTEXT_LOCK_TIMEOUT);
        assert!(matches!(removed, WriteError::Failed(Error::Media(ref why)) if why == "device removed"));
    }

    #[test]
    fn an_upload_whose_context_lock_times_out_before_unmap_clears_its_staging_texture_and_drops_only_that_picture() {
        let staging = RefCell::new(Some(1u32));
        let got = finish_upload_submit(false, &staging, Ok(None), || None, CONTEXT_LOCK_TIMEOUT);
        assert!(matches!(got, Err(WriteError::StillBusy(ref why)) if why.contains("100 ms")));
        assert!(staging.borrow().is_none(), "mapped staging texture must be dropped");

        let staging = RefCell::new(Some(2u32));
        let got = finish_upload_submit(false, &staging, Ok(None), || Some("device removed".into()), CONTEXT_LOCK_TIMEOUT);
        assert!(matches!(got, Err(WriteError::Failed(Error::Media(ref why))) if why == "device removed"));
        assert!(staging.borrow().is_none(), "mapped staging texture must be dropped");

        let staging = RefCell::new(Some(3u32));
        let got = finish_upload_submit(true, &staging, Err(WriteError::KeyHeld("key held".into())), || None, CONTEXT_LOCK_TIMEOUT);
        assert!(matches!(got, Err(WriteError::KeyHeld(ref why)) if why == "key held"));
        assert_eq!(*staging.borrow(), Some(3), "unmapped staging texture stays reusable");

        let staging = RefCell::new(Some(4u32));
        let got = finish_upload_submit(true, &staging, Ok(Some(99)), || None, CONTEXT_LOCK_TIMEOUT);
        assert!(matches!(got, Ok(99)));
        assert_eq!(*staging.borrow(), Some(4), "unmapped staging texture stays reusable");
    }
}
