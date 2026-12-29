// The test pattern producer on Windows: frames drawn on the CPU as BGRx and uploaded into a BGRA
// D3D11 texture on the shared device, the way a capture hands one over.

use std::{
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use ::windows::Win32::Graphics::{
    Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        ID3D11Texture2D,
    },
    Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
};

use super::{D3d11Frame, Hold, device::Device};
use crate::{
    Error,
    source::{SourceControl, wait_until},
    video::{
        FrameProducer, Produced,
        pattern::{PatternDrawing, PatternKind, Redraw, check_pattern},
    },
};

/// One reusable texture in the producer's ring, paired with a weak handle to the token held by
/// the last `D3d11Frame` handed out from this slot so `UpdateSubresource` never overwrites a
/// texture still referenced by the pipeline.
struct TextureSlot {
    texture: ID3D11Texture2D,
    in_use: Weak<()>,
}

/// The test pattern as D3D11 textures: a screen-like picture (or the stress one), a frame counter
/// and a clock, and a full change of the picture every 10 seconds. `still`: the first frame,
/// unchanged but for the flash, when it is on.
pub struct PatternProducer {
    width: u32,
    height: u32,
    fps: u32,
    still: bool,
    drawing: PatternDrawing,
    /// The picture, `height` lines of `width * 4` bytes.
    picture: Vec<u8>,
    device: Arc<Device>,
    /// Two-slot texture ring reused via `UpdateSubresource` so `VideoPipeline` can keep `last`
    /// while the next frame is uploaded without per-frame GPU allocations.
    textures: [Option<TextureSlot>; 2],
    /// Whether each ring slot needs `self.picture` uploaded before it is handed out.
    dirty: [bool; 2],
    next_slot: usize,
    /// The frame clock: frame `n` is captured at `frame_time(start, first + n, fps)`.
    start: Option<(Instant, u64)>,
    frame: u64,
    /// The flash as the picture shows it.
    shown: Option<bool>,
}

impl PatternProducer {
    pub(crate) fn new(device: Arc<Device>, width: u32, height: u32, fps: u32, still: bool, kind: PatternKind) -> Result<Self, Error> {
        check_pattern(width, height, fps)?;
        let began = Instant::now();
        let drawing = PatternDrawing::new(width as usize, height as usize, fps, kind);
        tracing::info!(width, height, fps, still, ?kind, ms = began.elapsed().as_millis() as u64, "pattern producer");
        Ok(PatternProducer {
            width,
            height,
            fps,
            still,
            drawing,
            picture: vec![0; width as usize * height as usize * 4],
            device,
            textures: [None, None],
            dirty: [true, true],
            next_slot: 0,
            start: None,
            frame: 0,
            shown: None,
        })
    }

    /// Flashes a square at the bottom right for the frames captured in the first 50 ms of each
    /// whole second after `epoch`, black otherwise (pattern.rs, `flash_square`).
    pub fn flash_from(&mut self, epoch: Instant) {
        self.drawing.flash_from(epoch);
    }

    /// Allocates a new default-usage texture populated with `self.picture`.
    fn create_texture(&self) -> Result<ID3D11Texture2D, Error> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: self.width,
            Height: self.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: self.picture.as_ptr().cast(), SysMemPitch: self.width * 4, SysMemSlicePitch: 0 };
        let mut texture = None;
        // SAFETY: the description and the picture live through the call, which copies the picture.
        unsafe { self.device.device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }
            .map_err(|e| Error::Media(format!("pattern texture: {e}")))?;
        texture.ok_or_else(|| Error::Media("pattern texture: none made".into()))
    }

    /// Uploads the picture into the next available ring texture, or a fresh one if both ring slots
    /// are still held by callers.
    fn upload(&mut self, capture_time: Instant) -> Result<D3d11Frame, Error> {
        let idx = self.next_slot;
        self.next_slot = (self.next_slot + 1) % self.textures.len();
        let token = Arc::new(());
        let reusable = matches!(&self.textures[idx], Some(slot) if slot.in_use.strong_count() == 0);
        let texture = if reusable {
            let slot = self.textures[idx].as_mut().expect("checked reusable");
            if self.dirty[idx] {
                let device = &self.device;
                let picture = &self.picture;
                let row_pitch = self.width * 4;
                device.with_context(|context| {
                    // SAFETY: `slot.texture` is a `width`x`height` default-usage BGRA texture
                    // on this device with no live `D3d11Frame` referencing it, and
                    // `picture` holds `height` tightly packed rows of `width * 4` bytes.
                    unsafe {
                        context.UpdateSubresource(&slot.texture, 0, None, picture.as_ptr().cast(), row_pitch, 0);
                    }
                });
                self.dirty[idx] = false;
            }
            slot.in_use = Arc::downgrade(&token);
            slot.texture.clone()
        } else {
            let texture = self.create_texture()?;
            if self.textures[idx].is_none() {
                self.textures[idx] = Some(TextureSlot { texture: texture.clone(), in_use: Arc::downgrade(&token) });
                self.dirty[idx] = false;
            }
            texture
        };
        Ok(D3d11Frame { texture, width: self.width, height: self.height, capture_time, hold: Some(Hold(Box::new(token))) })
    }
}

impl FrameProducer for PatternProducer {
    type Frame = D3d11Frame;
    // On its own clock: it waits for its next frame whatever `until` says.
    fn next_frame(&mut self, control: &SourceControl, _until: Instant) -> Result<Produced<D3d11Frame>, Error> {
        let now = Instant::now();
        let (start, first) = *self.start.get_or_insert_with(|| self.drawing.frame_clock(now));
        let (frame, at) = self.drawing.advance_slot(start, first, self.frame, now);
        self.frame = frame;
        if !wait_until(at, control) {
            return Ok(Produced::End);
        }
        let stride = self.width as usize * 4;
        let what = self.drawing.redraw(self.still, self.frame, at, self.shown);
        match what {
            Redraw::All => self.drawing.draw(self.frame, at, &mut self.picture, stride),
            Redraw::Flash => self.drawing.draw_flash(at, &mut self.picture, stride),
            Redraw::Nothing => {}
        }
        if what != Redraw::Nothing {
            self.dirty = [true, true];
        }
        self.shown = self.drawing.flash_lit(at);
        self.frame += 1;
        self.upload(at).map(Produced::Frame)
    }

    fn interval(&self) -> Duration {
        Duration::from_nanos(1_000_000_000 / self.fps as u64)
    }

    // A still pattern hands over its first picture again and again, unless it flashes.
    fn repeats_last(&self) -> bool {
        self.still && self.frame > 1 && !self.drawing.flashing()
    }
}
