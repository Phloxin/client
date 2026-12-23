// The decoder: packets in, pictures out. Software through libavcodec's own H264 and VP9 and
// libdav1d for AV1, hardware through VA-API on Linux and D3D11VA on Windows.

// A software decoder's planar picture into NV12.
mod convert;
// The decoders.
mod decoder;
// The GPU device pictures are decoded on and handed out from.
mod device;
// One decoded picture and what describes it.
mod frame;
// What this machine decodes, for the host's `hello`.
mod probe;
// One sink's decoding, on threads of its own.
mod stage;
// The surfaces pictures are handed out in.
pub mod surface;

pub use device::{DecodeAdapter, GpuDevice, SurfaceLayout};
#[cfg(target_os = "windows")]
pub(crate) use device::AdapterPick;
#[cfg(target_os = "windows")]
pub use crate::video::windows::device::D3d11DeviceAccess;
pub use frame::{BufferKey, ColorDescription, DecodedFrame, Rect};
pub use probe::{CodecSupport, DecodeProbe, probe, probe_software, probe_with};
pub use stage::{DecodeNotice, DecodePolicy, DecodeStage, DecodeStats, DecoderInfo, TestFailure};
pub use surface::{HOST_SURFACES, Nv12Picture, Nv12Planes, Nv12PlanesRef, PRESENT_SURFACES, SINK_SURFACES, Surface, SurfaceHandle, UploadPool};
#[cfg(target_os = "linux")]
pub use surface::DmaBufPlaneHandle;
#[cfg(all(target_os = "linux", feature = "decode"))]
pub use crate::video::linux::va_vpp::{VaRgbFormat, VaRgbSurface, VaVppRgb};

/// Bounds on a decoded picture's size: at most `side` pixels wide or tall, and at most `pixels` in
/// area.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PictureLimit {
    pub(crate) side: u32,
    pub(crate) pixels: u64,
}

impl PictureLimit {
    /// Refuses a picture wider or taller than `side`, or with more than `pixels` pixels.
    pub(crate) fn check(self, width: u32, height: u32) -> Result<(), String> {
        let area = width as u64 * height as u64;
        if width > self.side || height > self.side || area > self.pixels {
            return Err(format!(
                "a {width}x{height} picture exceeds the {}x4320 ({} on a side) limit",
                self.side, self.side
            ));
        }
        Ok(())
    }
}

/// The largest picture a decoder here takes: at most 8192 on a side and 8192 x 4320 pixels.
pub(crate) const MAX_PICTURE_SIZE: PictureLimit = PictureLimit { side: 8192, pixels: 8192 * 4320 };

/// Why a sink cannot be decoded here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeFailure {
    /// No decoder can decode the stream (software failed, or none exists for it here).
    Decoder(String),
    /// What comes is not what this client decodes (another profile or bit depth, or a picture over
    /// the size limit).
    Stream(String),
    /// No surface can be made or exported (device lost, out of memory).
    Surfaces(String),
    /// The decode thread ended, or a decode did not return within 1 s.
    Internal(String),
}

#[cfg(test)]
mod stage_tests;
#[cfg(test)]
mod tests;
