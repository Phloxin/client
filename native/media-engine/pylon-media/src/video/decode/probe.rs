// What this machine decodes, as the host's `hello` says it: for each codec whether the GPU's
// driver decodes it and whether this build has a software decoder for it, and whether a picture can
// be put into a surface of the kind every picture goes out in and handed out here. The GPU is asked
// on a device of the probe's own (a VA display on Linux, or a CUDA device on an NVIDIA GPU there; a
// D3D11 device on the default adapter on Windows), which it lets go; no decoder is opened.

use super::{
    DecodeAdapter, SurfaceLayout,
    decoder::{has_decoder, software_decoder},
};
use crate::RecvCodec;

/// What `hello.video` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeProbe {
    /// One per codec that is decoded here, in hardware or in software, in the order H264,
    /// H264High, VP9, AV1. A codec neither decodes is not listed.
    pub decode: Vec<CodecSupport>,
    /// A small picture was uploaded into a surface of the kind every picture goes out as, in the
    /// layout asked for, and the surface exported: a software-decoded picture reaches the screen
    /// only that way.
    pub surfaces: bool,
}

/// How one codec is decoded here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodecSupport {
    pub codec: RecvCodec,
    /// The GPU's driver has a decoder for the codec's profile, and this build's FFmpeg decodes
    /// the codec through it.
    pub hardware: bool,
    /// This build has the codec's software decoder.
    pub software: bool,
}

/// The codecs asked about, in the order they are listed.
const CODECS: [RecvCodec; 5] = [RecvCodec::H264, RecvCodec::H264High, RecvCodec::Vp9, RecvCodec::Av1, RecvCodec::H265];

/// What this machine decodes on the device `GpuDevice::open` opens, and whether it makes surfaces
/// in `layout` that another process can import. Touches the GPU once (a VA display on Linux, a D3D11
/// device on Windows) and opens no decoder. A machine without the device, or whose driver lacks a
/// codec, gets an answer that says so, never an error.
pub fn probe(layout: SurfaceLayout) -> DecodeProbe {
    #[cfg(target_os = "linux")]
    {
        probe_on(crate::video::linux::va::RENDER_NODE, layout)
    }
    #[cfg(not(target_os = "linux"))]
    probe_with(layout, &DecodeAdapter::System)
}

/// As `probe`, on the device `GpuDevice::open_on` opens for `adapter`, whose pictures stay in this
/// process: on an NVIDIA GPU under Linux that is NVDEC. A name that names no GPU gets the answer of a
/// machine without one.
pub fn probe_with(layout: SurfaceLayout, adapter: &DecodeAdapter) -> DecodeProbe {
    #[cfg(target_os = "linux")]
    {
        probe_device(|| super::GpuDevice::open_on(layout, adapter).map_err(|e| format!("{e:?}")), layout)
    }
    #[cfg(target_os = "windows")]
    {
        probe_d3d11(layout, adapter)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        // No surface can be made on this system: it has no GPU device here.
        let _ = (layout, adapter);
        answer(|_| false, false)
    }
}

/// Answer describing software-only decoding with CPU NV12 surfaces, shown through `wl_shm`.
pub fn probe_software() -> DecodeProbe {
    answer(|_| false, true)
}

/// The answer from what the GPU said: whether its driver decodes a codec, and whether a surface
/// was made and exported.
fn answer(hardware: impl Fn(RecvCodec) -> bool, surfaces: bool) -> DecodeProbe {
    let decode = CODECS
        .iter()
        .map(|&codec| CodecSupport { codec, hardware: surfaces && hardware(codec), software: software_decoder(codec).is_some_and(has_decoder) })
        .filter(|support| support.hardware || support.software)
        .collect();
    DecodeProbe { decode, surfaces }
}

/// The probe on the VA display of the render node `node`.
#[cfg(target_os = "linux")]
pub(crate) fn probe_on(node: &std::ffi::CStr, layout: SurfaceLayout) -> DecodeProbe {
    probe_device(|| super::GpuDevice::on_node(node, layout).map_err(|e| e.to_string()), layout)
}

/// The probe on the device `open` opens.
#[cfg(target_os = "linux")]
fn probe_device(open: impl FnOnce() -> Result<super::GpuDevice, String>, layout: SurfaceLayout) -> DecodeProbe {
    use std::time::Instant;

    use super::{
        decoder::{decodes_through_vaapi, va_profile},
        device::Kind,
    };
    use crate::video::linux::va;

    let began = Instant::now();
    let device = match open() {
        Ok(device) => device,
        Err(error) => {
            let probe = answer(|_| false, false);
            tracing::info!(error, ?probe, ms = ms(began.elapsed()), "decode probe: no device, so no hardware decoding and no surfaces");
            return probe;
        }
    };
    if let Kind::Nvdec(nvdec) = device.kind() {
        return probe_nvdec(nvdec);
    }
    let opened = Instant::now();
    let profiles = device.va().map(va::decode_profiles).unwrap_or_default();
    let asked = Instant::now();
    let surfaces = match upload_and_export(&device) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, ?layout, "decode probe: no picture can be uploaded into a surface and handed out");
            false
        }
    };
    let made = Instant::now();
    drop(device);
    let closed = Instant::now();
    let probe = answer(|codec| va_profile(codec).is_some_and(|profile| profiles.contains(&profile)) && decodes_through_vaapi(codec), surfaces);
    tracing::info!(
        ?probe,
        ?layout,
        ms = ms(closed - began),
        open_ms = ms(opened - began),
        profiles_ms = ms(asked - opened),
        surface_ms = ms(made - asked),
        close_ms = ms(closed - made),
        "decode probe"
    );
    probe
}

/// The probe of NVDEC: that a CUDA device can be made says that NVIDIA's driver is there and lists
/// the GPU. Whether the GPU decodes a codec only a decoder finds out, and where it does not the
/// sink's first picture goes to software at once. The surfaces are pictures in memory, which can
/// always be made.
#[cfg(target_os = "linux")]
fn probe_nvdec(nvdec: &crate::video::linux::nvdec::NvdecDevice) -> DecodeProbe {
    let began = std::time::Instant::now();
    let cuda = nvdec.cuda();
    if let Err(error) = &cuda {
        tracing::warn!(error, "decode probe: NVDEC cannot be had, so no hardware decoding");
    }
    let probe = answer(|codec| cuda.is_ok() && super::decoder::decodes_through_nvdec(codec), true);
    tracing::info!(?probe, ms = ms(began.elapsed()), "decode probe: NVDEC");
    probe
}

/// The probe on a D3D11 device of its own on the default adapter: a codec is decoded in hardware
/// when the device's video decoder lists one of the profiles FFmpeg takes for it, decoding into
/// NV12, and this build's FFmpeg decodes the codec through D3D11VA.
#[cfg(target_os = "windows")]
fn probe_d3d11(layout: SurfaceLayout, adapter: &DecodeAdapter) -> DecodeProbe {
    use std::time::Instant;

    use super::{
        GpuDevice,
        decoder::{d3d11_profiles, decodes_through_d3d11va},
    };

    let began = Instant::now();
    let device = match GpuDevice::open_on(layout, adapter) {
        Ok(device) => device,
        Err(e) => {
            let probe = answer(|_| false, false);
            tracing::info!(error = ?e, ?probe, %adapter, ms = ms(began.elapsed()), "decode probe: no D3D11 device, so no hardware decoding and no surfaces");
            return probe;
        }
    };
    let opened = Instant::now();
    let profiles = match device.d3d11().map(|d3d11| d3d11.nv12_decoder_profiles()) {
        Some(Ok(profiles)) => profiles,
        Some(Err(e)) => {
            tracing::warn!(error = %e, "decode probe: the video decoder's profiles cannot be listed");
            Vec::new()
        }
        None => Vec::new(),
    };
    let asked = Instant::now();
    let surfaces = match upload_and_export(&device) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(error = %e, "decode probe: no picture can be uploaded into a surface and handed out");
            false
        }
    };
    let made = Instant::now();
    drop(device);
    let closed = Instant::now();
    let probe = answer(
        |codec| d3d11_profiles(codec).iter().any(|profile| profiles.contains(profile)) && decodes_through_d3d11va(codec),
        surfaces,
    );
    tracing::info!(
        ?probe,
        profiles = profiles.len(),
        ms = ms(closed - began),
        open_ms = ms(opened - began),
        profiles_ms = ms(asked - opened),
        surface_ms = ms(made - asked),
        close_ms = ms(closed - made),
        "decode probe"
    );
    probe
}

/// Uploads a small picture into a surface of `device`, as a software-decoded picture goes in, and
/// exports the surface as the frame channel does: the way every picture reaches the screen. On
/// Linux the export must also be in the device's layout.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn upload_and_export(device: &super::GpuDevice) -> Result<(), crate::Error> {
    use super::{Nv12Picture, SurfaceHandle, UploadPool};

    let pool = UploadPool::new(device, 64, 64, 1)?;
    let mut picture = Nv12Picture::new(64, 64)?;
    let planes = picture.planes()?;
    // Black, limited range.
    planes.y.fill(16);
    planes.uv.fill(128);
    let surface = pool.upload(&picture)?.ok_or_else(|| crate::Error::Media("a pool of one surface had none free".into()))?;
    #[cfg(target_os = "linux")]
    {
        let SurfaceHandle::DmaBuf { modifier, .. } = surface.export()?;
        super::surface::check_exported_layout(device.layout(), modifier).map_err(crate::Error::Media)?;
    }
    #[cfg(target_os = "windows")]
    {
        // A texture shared by an NT handle has no layout to check; the handle is closed here.
        let SurfaceHandle::NtHandle(_handle) = surface.export()?;
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn ms(time: std::time::Duration) -> f64 {
    (time.as_secs_f64() * 1e5).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn support(codec: RecvCodec, hardware: bool, software: bool) -> CodecSupport {
        CodecSupport { codec, hardware, software }
    }

    #[test]
    fn every_codec_with_a_decoder_is_listed_in_order_and_one_with_none_is_left_out() {
        let probe = answer(|codec| matches!(codec, RecvCodec::Vp9 | RecvCodec::H265), true);
        // No software decoder of H265 exists here: only the GPU's answer lists it.
        assert_eq!(
            probe.decode,
            vec![
                support(RecvCodec::H264, false, true),
                support(RecvCodec::H264High, false, true),
                support(RecvCodec::Vp9, true, true),
                support(RecvCodec::Av1, false, true),
                support(RecvCodec::H265, true, false),
            ]
        );
        assert!(probe.surfaces);
        assert!(!answer(|_| false, true).decode.iter().any(|s| s.codec == RecvCodec::H265));
    }

    #[test]
    fn hardware_decoding_is_refused_when_surfaces_in_the_layout_cannot_be_exported() {
        let probe = answer(|codec| matches!(codec, RecvCodec::H264 | RecvCodec::Vp9 | RecvCodec::H265), false);
        assert!(!probe.surfaces);
        assert!(probe.decode.iter().all(|support| !support.hardware), "{probe:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn without_its_render_node_the_machine_decodes_in_software_only_and_makes_no_surface() {
        for layout in [SurfaceLayout::Linear, SurfaceLayout::DriverDefault] {
            let probe = probe_on(c"/dev/dri/no-such-render-node", layout);
            assert!(!probe.surfaces);
            assert_eq!(
                probe.decode,
                [RecvCodec::H264, RecvCodec::H264High, RecvCodec::Vp9, RecvCodec::Av1].map(|codec| support(codec, false, true))
            );
        }
    }
}
