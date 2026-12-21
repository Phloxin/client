// A sink's decoding on the GPU, end to end: a clip's pictures through a `DecodeStage` on the real
// device, hardware first, and a `Presenter` on the pictures' own timing, every picture presented
// read back and compared, over its visible part, with FFmpeg's own software decode of the same
// packets (H264, VP9 and AV1 decoding are bit exact). Each picture is fed once the one before it
// was presented or dropped, its RTP time the time it was fed.
// Prints the decoders the stage told, the pictures' sizes, the surfaces used, the decode times and
// the process's GPU memory (as the kernel counts it on Linux, as DXGI does on Windows). Touches the
// GPU: every wait for the stage and every call into the driver from here is watched, and one that
// has not returned within 3 s ends the process. Several sinks can run at once on the one device,
// each on its own thread, through one presenter.
//
//   cargo run --release --example decode_hardware --features decode -- <clip .h264 or .ivf> [options]
//     --pace <fps>       hand the pictures over at this rate (default: each once the one before it
//                        was presented or dropped)
//     --hold <n>         keep the first n pictures to the end, then check them again
//     --fail-at <n>      make hardware give way by the test hook before picture n
//     --corrupt-at <n>   feed one corrupt packet in place of delta picture n (for VP9 a superframe
//                        with a corrupt first frame and delta picture n second), then resume at the
//                        next key picture and report recovery
//     --layout <linear|driver>  the surfaces' layout (default linear)
//     --software         the policy allows no hardware
//     --repeat <n>       feed the clip n times over
//     --no-compare       read no picture back (for decode times without the reads in between)
//     --also <clip>@<fps>  one more sink on the same device, fed that clip at that rate (repeatable)
//     --seconds <s>      feed each paced clip over and over for about s seconds (in place of --repeat)
//     --second-device    Windows: also open every picture compared by its NT handle on a second
//                        D3D11 device, as another process would, and compare what it reads
//     --adapter <name>   decode on this GPU: on Linux a render node's path, on Windows an adapter's
//                        index in DXGI's order or its vendor (intel, nvidia, amd); default the
//                        system's
//
//   cargo run --release --example decode_hardware --features decode -- --probe [--layout <linear|driver>] [--repeat <n>] [--adapter <name>]
//     asks `probe` n times over (default 5) and prints its answer and how long each call took, the
//     first one in the process included
//
//   cargo run --release --example decode_hardware --features decode -- --video-decoders [--adapter <name>]
//     Windows: lists DXGI's adapters, and the decoder profiles the named adapter's D3D11 video
//     device lists with the formats each decodes into

use std::{
    ffi::CStr,
    sync::{
        Arc, Barrier,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use ffmpeg_sys_next as ff;
use pylon_media::{
    LayerSpan, PlayedClocks, ReceivedFrame, RecvCodec, SenderReports, SinkId,
    video::{
        decode::{DecodeAdapter, DecodeNotice, DecodePolicy, DecodeStage, DecodedFrame, GpuDevice, SurfaceLayout, TestFailure, probe_with},
        present::{Follow, FrameOutput, PictureSender, PresentedFrame, Presenter, SyncInputs},
    },
};

const DEADLINE: Duration = Duration::from_secs(3);

/// The presenter's output: every picture presented, handed to its sink's thread.
struct Forward(std::collections::HashMap<SinkId, mpsc::Sender<PresentedFrame>>);

impl FrameOutput<DecodedFrame> for Forward {
    fn present(&mut self, frame: PresentedFrame) {
        if let Some(route) = self.0.get(&frame.picture.sink) {
            let _ = route.send(frame);
        }
    }

    fn sink_removed(&mut self, _sink: SinkId) {}
}

/// Ends the process when a watched step has not finished within `DEADLINE`.
struct Watch(Arc<AtomicU64>, Instant);

impl Watch {
    fn new() -> Watch {
        let since = Arc::new(AtomicU64::new(0));
        let (s, epoch) = (since.clone(), Instant::now());
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(50));
            let t = s.load(Ordering::Acquire);
            if t != 0 && epoch.elapsed().as_nanos() as u64 - t > DEADLINE.as_nanos() as u64 {
                eprintln!("GPU DEADLINE: a watched step did not finish within {DEADLINE:?}");
                std::process::abort();
            }
        });
        Watch(since, epoch)
    }

    fn run<T>(&self, f: impl FnOnce() -> T) -> T {
        self.0.store(self.1.elapsed().as_nanos().max(1) as u64, Ordering::Release);
        let out = f();
        self.0.store(0, Ordering::Release);
        out
    }
}

/// A picture as FFmpeg's software decoder gives it: its size, whether it is a key frame, and its
/// visible part as NV12 bytes (the luma lines, then the interleaved chroma lines), tightly packed.
struct Reference {
    width: usize,
    height: usize,
    key: bool,
    nv12: Vec<u8>,
}

fn check(code: i32, what: &str) {
    assert!(code >= 0, "{what}: {code}");
}

/// The clip's packets, its codec and the software decoder's name.
fn packets(path: &str) -> (RecvCodec, &'static CStr, Vec<Vec<u8>>) {
    let file = std::fs::read(path).expect("read the clip");
    if &file[..4] == b"DKIF" {
        let header = u16::from_le_bytes([file[6], file[7]]) as usize;
        let (codec, name) = match &file[8..12] {
            b"VP90" => (RecvCodec::Vp9, c"vp9"),
            b"AV01" => (RecvCodec::Av1, c"libdav1d"),
            other => panic!("an IVF of {:?}", String::from_utf8_lossy(other)),
        };
        let mut frames = Vec::new();
        let mut at = header;
        while at + 12 <= file.len() {
            let size = u32::from_le_bytes(file[at..at + 4].try_into().unwrap()) as usize;
            frames.push(file[at + 12..at + 12 + size].to_vec());
            at += 12 + size;
        }
        return (codec, name, frames);
    }
    // Annex B H264, cut into access units by FFmpeg's parser.
    // SAFETY: plain FFmpeg calls on objects made here, each checked, freed at the end.
    unsafe {
        let decoder = ff::avcodec_find_decoder_by_name(c"h264".as_ptr());
        let mut context = ff::avcodec_alloc_context3(decoder);
        check(ff::avcodec_open2(context, decoder, std::ptr::null_mut()), "open h264");
        let parser = ff::av_parser_init(ff::AVCodecID::AV_CODEC_ID_H264);
        let mut out = Vec::new();
        let mut data: &[u8] = &file;
        loop {
            let (mut packet, mut size) = (std::ptr::null_mut(), 0);
            let consumed = ff::av_parser_parse2(
                parser, context, &mut packet, &mut size, data.as_ptr(), data.len() as i32, ff::AV_NOPTS_VALUE, ff::AV_NOPTS_VALUE, 0,
            );
            if size > 0 {
                out.push(std::slice::from_raw_parts(packet, size as usize).to_vec());
            }
            if data.is_empty() {
                break;
            }
            data = &data[consumed.max(0) as usize..];
        }
        ff::av_parser_close(parser);
        ff::avcodec_free_context(&mut context);
        (RecvCodec::H264High, c"h264", out)
    }
}

/// FFmpeg's own software decode of the packets: the last picture of each, if any.
fn reference(name: &CStr, packets: &[Vec<u8>]) -> Vec<Option<Reference>> {
    // SAFETY: plain FFmpeg calls on objects made here, each checked, freed at the end.
    unsafe {
        let decoder = ff::avcodec_find_decoder_by_name(name.as_ptr());
        let mut context = ff::avcodec_alloc_context3(decoder);
        (*context).thread_count = 1;
        (*context).flags |= ff::AV_CODEC_FLAG_LOW_DELAY as i32;
        check(ff::avcodec_open2(context, decoder, std::ptr::null_mut()), "open the software decoder");
        let mut packet = ff::av_packet_alloc();
        let mut frame = ff::av_frame_alloc();
        let mut out = Vec::new();
        for data in packets {
            check(ff::av_new_packet(packet, data.len() as i32), "packet");
            std::slice::from_raw_parts_mut((*packet).data, data.len()).copy_from_slice(data);
            check(ff::avcodec_send_packet(context, packet), "send");
            ff::av_packet_unref(packet);
            let mut got = None;
            while ff::avcodec_receive_frame(context, frame) >= 0 {
                let f = &*frame;
                let (w, h) = (f.width as usize, f.height as usize);
                let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                let at = |plane: usize, x: usize, y: usize| *f.data[plane].add(y * f.linesize[plane] as usize + x);
                let mut nv12 = Vec::with_capacity(w * h + 2 * cw * ch);
                for y in 0..h {
                    nv12.extend((0..w).map(|x| at(0, x, y)));
                }
                for y in 0..ch {
                    for x in 0..cw {
                        nv12.push(at(1, x, y));
                        nv12.push(at(2, x, y));
                    }
                }
                let key = f.flags & ff::AV_FRAME_FLAG_KEY != 0;
                got = Some(Reference { width: w, height: h, key, nv12 });
            }
            out.push(got);
        }
        ff::av_frame_free(&mut frame);
        ff::av_packet_free(&mut packet);
        ff::avcodec_free_context(&mut context);
        out
    }
}

/// The visible part of a picture the stage handed on, read back from its surface, packed as the
/// reference is.
fn read_back(picture: &DecodedFrame, watch: &Watch) -> Vec<u8> {
    let mut nv12 = watch.run(|| picture.surface.download()).expect("download the surface");
    let planes = nv12.planes().expect("planes");
    let v = picture.visible;
    let (x, y, w, h) = (v.x as usize, v.y as usize, v.width as usize, v.height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let mut out = Vec::with_capacity(w * h + 2 * cw * ch);
    for row in y..y + h {
        out.extend_from_slice(&planes.y[row * planes.y_stride + x..][..w]);
    }
    for row in y / 2..y / 2 + ch {
        out.extend_from_slice(&planes.uv[row * planes.uv_stride + x..][..2 * cw]);
    }
    out
}

/// The process's GPU memory as the kernel counts it: the `drm-` lines of its DRM descriptors.
#[cfg(not(windows))]
fn gpu_memory() -> String {
    let mut lines = Vec::new();
    for entry in std::fs::read_dir("/proc/self/fdinfo").into_iter().flatten().flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        if !text.contains("drm-driver") {
            continue;
        }
        let fd = entry.file_name().to_string_lossy().into_owned();
        let memory: Vec<&str> = text.lines().filter(|l| l.starts_with("drm-memory-") || l.starts_with("drm-total-") || l.starts_with("drm-resident-")).collect();
        lines.push(format!("fd {fd}: {}", memory.join(", ")));
    }
    lines.join("\n    ")
}

#[cfg(windows)]
use second::gpu_memory;

/// What only Windows has: a second D3D11 device that opens the pictures' NT handles as another
/// process would, and the process's video memory as DXGI counts it.
#[cfg(windows)]
mod second {
    use std::os::windows::io::{AsRawHandle, OwnedHandle};

    use windows::{
        Win32::{
            Foundation::{HANDLE, HMODULE},
            Graphics::{
                Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
                Direct3D11::{
                    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_FLAG, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
                    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device1, ID3D11DeviceContext, ID3D11Texture2D,
                },
                Dxgi::{
                    CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
                    IDXGIAdapter1, IDXGIAdapter3, IDXGIFactory1, IDXGIKeyedMutex,
                },
            },
        },
        core::{HRESULT, Interface},
    };

    fn default_adapter() -> Result<IDXGIAdapter1, String> {
        // SAFETY: plain COM calls, the results are owned.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            factory.EnumAdapters1(0).map_err(|e| format!("adapter 0: {e}"))
        }
    }

    /// The process's video memory on the default adapter, as DXGI counts it.
    pub fn gpu_memory() -> String {
        let query = || -> Result<String, String> {
            let adapter: IDXGIAdapter3 = default_adapter()?.cast().map_err(|e| format!("IDXGIAdapter3: {e}"))?;
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            let mut non_local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            // SAFETY: plain COM calls writing the structs given.
            unsafe {
                adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local).map_err(|e| format!("local: {e}"))?;
                adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut non_local).map_err(|e| format!("non-local: {e}"))?;
            }
            let mb = |bytes: u64| bytes as f64 / 1_048_576.0;
            Ok(format!("adapter 0, this process: local {:.1} MB, non-local {:.1} MB", mb(local.CurrentUsage), mb(non_local.CurrentUsage)))
        };
        query().unwrap_or_else(|e| format!("no answer: {e}"))
    }

    /// What each DXGI adapter is, and on the one `which` names (an index, intel, nvidia or amd;
    /// the first by default) every decoder profile its video device lists, with the output formats
    /// it decodes that profile into and its configurations for a 1280x720 NV12 picture: the raw
    /// answer the decode probe reduces to a count.
    pub fn video_decoders(which: Option<&str>) -> Vec<String> {
        use windows::Win32::Graphics::{
            Direct3D11::{
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, D3D11_DECODER_PROFILE_H264_VLD_FGT,
                D3D11_DECODER_PROFILE_H264_VLD_NOFGT, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10,
                D3D11_DECODER_PROFILE_MPEG2_VLD, D3D11_DECODER_PROFILE_MPEG2and1_VLD, D3D11_DECODER_PROFILE_VC1_D2010,
                D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2, D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0, D3D11_VIDEO_DECODER_DESC, ID3D11Device,
                ID3D11VideoDevice,
            },
            Dxgi::{
                Common::{DXGI_FORMAT, DXGI_FORMAT_420_OPAQUE, DXGI_FORMAT_NV12, DXGI_FORMAT_P010, DXGI_FORMAT_P016, DXGI_FORMAT_YUY2},
                IDXGIDevice,
            },
        };
        let named = [
            (D3D11_DECODER_PROFILE_H264_VLD_NOFGT, "H264 VLD no FGT"),
            (D3D11_DECODER_PROFILE_H264_VLD_FGT, "H264 VLD FGT"),
            (windows::core::GUID::from_u128(0x604f8e68_4951_4c54_88fe_abd25c15b3d6), "Intel H264 VLD"),
            (D3D11_DECODER_PROFILE_HEVC_VLD_MAIN, "HEVC Main"),
            (D3D11_DECODER_PROFILE_HEVC_VLD_MAIN10, "HEVC Main10"),
            (D3D11_DECODER_PROFILE_VP9_VLD_PROFILE0, "VP9 Profile 0"),
            (D3D11_DECODER_PROFILE_VP9_VLD_10BIT_PROFILE2, "VP9 Profile 2"),
            (D3D11_DECODER_PROFILE_AV1_VLD_PROFILE0, "AV1 Profile 0"),
            (D3D11_DECODER_PROFILE_MPEG2_VLD, "MPEG2 VLD"),
            (D3D11_DECODER_PROFILE_MPEG2and1_VLD, "MPEG1/2 VLD"),
            (D3D11_DECODER_PROFILE_VC1_D2010, "VC1 D2010"),
        ];
        let formats: [(DXGI_FORMAT, &str); 5] =
            [(DXGI_FORMAT_NV12, "NV12"), (DXGI_FORMAT_P010, "P010"), (DXGI_FORMAT_P016, "P016"), (DXGI_FORMAT_YUY2, "YUY2"), (DXGI_FORMAT_420_OPAQUE, "420_OPAQUE")];
        let mut out = Vec::new();
        // SAFETY: plain COM calls, the results are owned; the descriptions are read as written.
        unsafe {
            let factory: IDXGIFactory1 = match CreateDXGIFactory1() {
                Ok(factory) => factory,
                Err(e) => return vec![format!("CreateDXGIFactory1: {e}")],
            };
            let mut adapters = Vec::new();
            let mut index = 0;
            while let Ok(adapter) = factory.EnumAdapters1(index) {
                let Ok(desc) = adapter.GetDesc1() else { break };
                let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]);
                let mut outputs = 0;
                while adapter.EnumOutputs(outputs).is_ok() {
                    outputs += 1;
                }
                let umd = match adapter.CheckInterfaceSupport(&IDXGIDevice::IID) {
                    Ok(version) => {
                        let v = version as u64;
                        format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff)
                    }
                    Err(e) => format!("not answered ({e})"),
                };
                out.push(format!(
                    "adapter {index} \"{name}\": vendor {:#06x}, device {:#06x}, subsystem {:#010x}, revision {}, dedicated video memory {} MB, flags {:#x}, outputs {outputs}, user-mode driver {umd}",
                    desc.VendorId,
                    desc.DeviceId,
                    desc.SubSysId,
                    desc.Revision,
                    desc.DedicatedVideoMemory / 1_048_576,
                    desc.Flags
                ));
                adapters.push((index, desc.VendorId, adapter));
                index += 1;
            }
            let wanted = match which.map(|w| w.to_ascii_lowercase()) {
                None => adapters.first(),
                Some(w) if w == "intel" => adapters.iter().find(|a| a.1 == 0x8086),
                Some(w) if w == "nvidia" => adapters.iter().find(|a| a.1 == 0x10de),
                Some(w) if w == "amd" => adapters.iter().find(|a| a.1 == 0x1002),
                Some(w) => w.parse::<u32>().ok().and_then(|i| adapters.iter().find(|a| a.0 == i)),
            };
            let Some((index, _, adapter)) = wanted else {
                out.push(format!("no adapter {which:?}"));
                return out;
            };
            let mut device: Option<ID3D11Device> = None;
            if let Err(e) = D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            ) {
                out.push(format!("adapter {index}: D3D11 device with video support: {e}"));
                return out;
            }
            let Some(device) = device else {
                out.push(format!("adapter {index}: no device made"));
                return out;
            };
            let video: ID3D11VideoDevice = match device.cast() {
                Ok(video) => video,
                Err(e) => {
                    out.push(format!("adapter {index}: ID3D11VideoDevice: {e}"));
                    return out;
                }
            };
            let count = video.GetVideoDecoderProfileCount();
            out.push(format!("adapter {index}: the video device lists {count} decoder profiles"));
            for at in 0..count {
                let profile = match video.GetVideoDecoderProfile(at) {
                    Ok(profile) => profile,
                    Err(e) => {
                        out.push(format!("  profile {at}: {e}"));
                        continue;
                    }
                };
                let name = named.iter().find(|(guid, _)| *guid == profile).map_or("", |(_, name)| *name);
                let decodes: Vec<&str> = formats
                    .iter()
                    .filter(|(format, _)| video.CheckVideoDecoderFormat(&profile, *format).is_ok_and(|yes| yes.as_bool()))
                    .map(|(_, name)| *name)
                    .collect();
                let desc = D3D11_VIDEO_DECODER_DESC { Guid: profile, SampleWidth: 1280, SampleHeight: 720, OutputFormat: DXGI_FORMAT_NV12 };
                let configs = match video.GetVideoDecoderConfigCount(&desc) {
                    Ok(n) => n.to_string(),
                    Err(e) => format!("not answered ({e})"),
                };
                out.push(format!("  profile {at} {profile:?} {name}: decodes into {decodes:?}; configurations for 1280x720 NV12: {configs}"));
            }
        }
        out
    }

    /// A D3D11 device of its own on the default adapter.
    pub struct SecondDevice {
        device: ID3D11Device1,
        context: ID3D11DeviceContext,
        /// The staging texture reads go through, made for the first picture of a size.
        staging: std::cell::RefCell<Option<(ID3D11Texture2D, (u32, u32))>>,
    }

    impl SecondDevice {
        pub fn new() -> Result<SecondDevice, String> {
            let adapter = default_adapter()?;
            let (mut device, mut context) = (None, None);
            // SAFETY: plain COM calls, the results are owned.
            unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            }
            let device: ID3D11Device1 = device.ok_or("no device made")?.cast().map_err(|e| format!("ID3D11Device1: {e}"))?;
            Ok(SecondDevice { device, context: context.ok_or("no context made")?, staging: Default::default() })
        }

        /// Opens the texture `handle` names, as another process would, and reads its part `x`,
        /// `y`, `w` by `h` back, packed as the reference is: the luma lines, then the interleaved
        /// chroma lines. Says whether the texture has a keyed mutex (taken around the read).
        pub fn read(&self, handle: &OwnedHandle, (x, y, w, h): (usize, usize, usize, usize)) -> Result<(Vec<u8>, bool), String> {
            // SAFETY: COM calls on this device's own objects; the handle is valid while borrowed;
            // the mapped texture is read within its size and unmapped after.
            unsafe {
                let texture: ID3D11Texture2D = self.device.OpenSharedResource1(HANDLE(handle.as_raw_handle())).map_err(|e| format!("OpenSharedResource1: {e}"))?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                texture.GetDesc(&mut desc);
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    ..desc
                };
                let kept = self.staging.borrow().as_ref().filter(|(_, size)| *size == (desc.Width, desc.Height)).map(|(texture, _)| texture.clone());
                let staging = match kept {
                    Some(staging) => staging,
                    None => {
                        let mut staging = None;
                        self.device.CreateTexture2D(&staging_desc, None, Some(&mut staging)).map_err(|e| format!("staging texture: {e}"))?;
                        let staging: ID3D11Texture2D = staging.ok_or("no staging texture made")?;
                        *self.staging.borrow_mut() = Some((staging.clone(), (desc.Width, desc.Height)));
                        staging
                    }
                };
                let mutex = texture.cast::<IDXGIKeyedMutex>().ok();
                if let Some(mutex) = &mutex {
                    // Through the table: the wrapper counts a timeout as a success.
                    let taken: HRESULT = (Interface::vtable(mutex).AcquireSync)(Interface::as_raw(mutex), 0, 1000);
                    if taken != HRESULT(0) {
                        return Err(format!("the keyed mutex was not given within 1 s ({:#x})", taken.0));
                    }
                }
                self.context.CopyResource(&staging, &texture);
                if let Some(mutex) = &mutex {
                    mutex.ReleaseSync(0).map_err(|e| format!("ReleaseSync: {e}"))?;
                }
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|e| format!("map: {e}"))?;
                let (pitch, rows) = (mapped.RowPitch as usize, desc.Height as usize);
                let data = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * (rows + rows / 2));
                let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
                let mut out = Vec::with_capacity(w * h + 2 * cw * ch);
                for row in y..y + h {
                    out.extend_from_slice(&data[row * pitch + x..][..w]);
                }
                for row in y / 2..y / 2 + ch {
                    out.extend_from_slice(&data[pitch * rows + row * pitch + x..][..2 * cw]);
                }
                self.context.Unmap(&staging, 0);
                Ok((out, mutex.is_some()))
            }
        }
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

/// Asks `probe` `repeat` times over, each call watched, and prints its answer and its times.
fn probe_only(layout: SurfaceLayout, repeat: usize, adapter: &DecodeAdapter) {
    let watch = Watch::new();
    let mut answers = Vec::new();
    let mut times = Vec::new();
    for _ in 0..repeat {
        let began = Instant::now();
        let answer = watch.run(|| probe_with(layout, adapter));
        times.push(began.elapsed().as_secs_f64() * 1000.0);
        answers.push(answer);
    }
    println!("probe, layout {layout:?}:");
    if let Some(answer) = answers.first() {
        for support in &answer.decode {
            println!("    {}: hardware {}, software {}", support.codec.name(), support.hardware, support.software);
        }
        println!("    surfaces {}", answer.surfaces);
    }
    println!("every answer the same: {}", answers.windows(2).all(|w| w[0] == w[1]));
    println!("ms per call, the first in this process first: {}", times.iter().map(|t| format!("{t:.2}")).collect::<Vec<_>>().join(", "));
    let mut after_first = times[1.min(times.len())..].to_vec();
    after_first.sort_by(f64::total_cmp);
    if !after_first.is_empty() {
        println!("after the first: median {:.2}, max {:.2} ms", percentile(&after_first, 0.5), after_first[after_first.len() - 1]);
    }
}

/// One sink of a run: its clip and the rate it is fed at.
struct SinkSpec {
    sink: SinkId,
    clip: String,
    pace: Option<f64>,
}

/// Packs `frames` into a VP9 superframe (Annex B index with 2-byte little-endian frame sizes).
fn vp9_superframe(frames: &[&[u8]]) -> Vec<u8> {
    assert!((1..=8).contains(&frames.len()));
    let marker = 0xc0 | (1 << 3) | ((frames.len() - 1) as u8);
    let mut out = Vec::new();
    for frame in frames {
        out.extend_from_slice(frame);
    }
    out.push(marker);
    for frame in frames {
        out.extend_from_slice(&(frame.len() as u16).to_le_bytes());
    }
    out.push(marker);
    out
}

/// One corrupt packet to feed in place of delta picture `delta` for `codec`: for VP9 a superframe
/// whose first frame is corrupt and whose second is `delta`; for H264 a non-IDR slice NAL with
/// invalid payload; for AV1 bytes with the forbidden OBU bit set.
fn corrupt_packet(codec: RecvCodec, delta: &[u8]) -> Vec<u8> {
    match codec {
        RecvCodec::Vp9 => vp9_superframe(&[&[0xff; 64], delta]),
        RecvCodec::H264 | RecvCodec::H264High => {
            let mut out = vec![0x00, 0x00, 0x00, 0x01, 0x41];
            out.extend_from_slice(&[0xff; 64]);
            out
        }
        RecvCodec::Av1 | RecvCodec::H265 => vec![0xff; 64],
    }
}

/// What every sink of a run does.
struct Options {
    hold: usize,
    fail_at: Option<usize>,
    corrupt_at: Option<usize>,
    repeat: usize,
    /// Feed each clip over and over for about this long at its pace, in place of `repeat`.
    seconds: Option<f64>,
    hardware: bool,
    compare: bool,
    /// Read every picture compared through a second D3D11 device too (Windows).
    second_device: bool,
}

/// What a sink's run found: its report, and whether it passed.
struct Outcome {
    lines: Vec<String>,
    ok: bool,
}

/// Feeds one sink's clip through its stage, checks the pictures the presenter presents, and waits
/// at `ended` twice once its pictures are fed: first while it still holds the pictures it keeps
/// (the main thread measures the memory then), then until it may let them go.
fn run_sink(
    spec: &SinkSpec,
    options: &Options,
    device: GpuDevice,
    pictures: PictureSender,
    presented: mpsc::Receiver<PresentedFrame>,
    ended: &Barrier,
) -> Outcome {
    let mut lines = Vec::new();
    let mut say = |line: String| lines.push(line);
    let sink = spec.sink;
    let (codec, software, one) = packets(&spec.clip);
    let wanted_one = reference(software, &one);
    let repeat = match (options.seconds, spec.pace) {
        (Some(seconds), Some(fps)) => ((seconds * fps) / one.len() as f64).ceil().max(1.0) as usize,
        _ => options.repeat,
    };
    let packets: Vec<Vec<u8>> = (0..repeat).flat_map(|_| one.iter().cloned()).collect();
    let wanted: Vec<&Option<Reference>> = (0..repeat).flat_map(|_| wanted_one.iter()).collect();
    let resume_at = options.corrupt_at.map(|at| {
        assert!(at > 0 && at < packets.len(), "--corrupt-at {at} must be a delta picture inside the clip (len {})", packets.len());
        assert!(!wanted[at].as_ref().is_some_and(|r| r.key), "--corrupt-at {at}: picture {at} is a key picture, pick a delta picture");
        ((at + 1)..packets.len())
            .find(|&k| wanted[k].as_ref().is_some_and(|r| r.key))
            .unwrap_or_else(|| panic!("--corrupt-at {at}: no key picture follows in the clip (pass --repeat 2)"))
    });
    say(format!("clip {}: {:?}, {} packets, pace {:?}, layout {:?}, hardware allowed {}", spec.clip, codec, packets.len(), spec.pace, device.layout(), options.hardware));

    let watch = Watch::new();
    #[cfg(windows)]
    let second_device = options.second_device.then(|| watch.run(second::SecondDevice::new).expect("the second device"));
    #[cfg(not(windows))]
    assert!(!options.second_device, "--second-device opens NT handles: Windows only");
    let (frames, frames_rx) = mpsc::sync_channel(8);
    let (notices_tx, notices) = mpsc::channel();
    let mut stage = DecodeStage::start(sink, codec, DecodePolicy { hardware: options.hardware }, device, frames_rx, pictures, notices_tx).expect("start");

    let began = Instant::now();
    let (mut compared, mut differing, mut no_picture) = (0usize, Vec::new(), 0usize);
    // The pictures fed that gave none here.
    let mut none_at = Vec::new();
    // What the second device read (Windows).
    #[cfg_attr(not(windows), allow(unused_mut))]
    let (mut second_read, mut second_differing, mut second_keyed): (usize, Vec<usize>, Option<bool>) = (0, Vec::new(), None);
    let mut times = Vec::new();
    let mut first_time = None;
    let mut surfaces = std::collections::BTreeSet::new();
    let mut sizes = std::collections::BTreeSet::new();
    let mut held: Vec<(usize, DecodedFrame, Vec<u8>)> = Vec::new();
    let mut exported = false;
    let mut told = Vec::new();
    let mut failed = None;
    // Pictures the stage handed to the presenter so far, and pictures fed so far.
    let (mut handed, mut fed) = (0u64, 0u64);
    // Recovery accounting for `--corrupt-at`.
    let (mut after_corrupt_fed, mut after_corrupt_decoded, mut after_corrupt_refused) = (0usize, 0usize, 0usize);
    let (mut corrupt_dropped, mut corrupt_asked_key) = (0usize, false);
    for (n, data) in packets.iter().enumerate() {
        if let (Some(corrupt_at), Some(resume)) = (options.corrupt_at, resume_at)
            && n > corrupt_at
            && n < resume
        {
            continue;
        }
        if options.fail_at == Some(n) {
            stage.test_fail(TestFailure::Hardware);
            // The stage takes it within a tick.
            std::thread::sleep(Duration::from_millis(200));
        }
        if let Some(fps) = spec.pace {
            let due = began + Duration::from_secs_f64(fed as f64 / fps);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
        }
        let is_corrupt = options.corrupt_at == Some(n);
        let is_after_corrupt = resume_at.is_some_and(|resume| n >= resume);
        let (key, payload) = if is_corrupt {
            (false, corrupt_packet(codec, data))
        } else {
            (wanted[n].as_ref().is_some_and(|r| r.key), data.clone())
        };
        let now = Instant::now();
        let layers = vec![LayerSpan { spatial: 0, range: 0..payload.len() }];
        // The time it is fed, on a 90 kHz clock: the presenter's own timing then adds only the
        // delay of its jitter.
        let rtp_time = ((now - began).as_secs_f64() * 90_000.0) as u32;
        let frame = ReceivedFrame { sink, codec, key, rtp_time, capture_time: None, arrival: now, complete: now, layers, data: payload };
        frames.send(frame).expect("the stage takes pictures");
        fed += 1;
        if is_after_corrupt {
            after_corrupt_fed += 1;
        }
        // Until the stage has counted this picture, one way or another (each picture fed is
        // counted once, as decoded or as dropped), and then, if it was handed on, until the
        // presenter has presented it.
        let picture = watch.run(|| loop {
            let stats = stage.stats();
            if stats.frames_decoded + stats.frames_dropped_decode >= fed {
                let now_handed = stats.frames_decoded - stats.frames_dropped_no_surface - stats.frames_dropped_late;
                if now_handed == handed {
                    break None;
                }
                handed = now_handed;
                break presented.recv_timeout(Duration::from_secs(1)).ok().map(|shown| shown.picture);
            }
            for notice in notices.try_iter() {
                if let DecodeNotice::Failed { failure, .. } = &notice {
                    failed = Some(format!("{failure:?}"));
                }
                if matches!(notice, DecodeNotice::KeyFrameWanted(_)) && options.corrupt_at.is_some_and(|at| n >= at) {
                    corrupt_asked_key = true;
                }
                told.push(notice);
            }
            if failed.is_some() {
                break None;
            }
            std::thread::sleep(Duration::from_millis(1));
        });
        for notice in notices.try_iter() {
            if let DecodeNotice::Failed { failure, .. } = &notice {
                failed = Some(format!("{failure:?}"));
            }
            if matches!(notice, DecodeNotice::KeyFrameWanted(_)) && options.corrupt_at.is_some_and(|at| n >= at) {
                corrupt_asked_key = true;
            }
            told.push(notice);
        }
        if is_corrupt && !corrupt_asked_key {
            // `KeyFrameWanted` is sent right after `dropped_decode` is incremented.
            let until = Instant::now() + Duration::from_millis(200);
            while Instant::now() < until {
                match notices.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(notice) => {
                        if let DecodeNotice::Failed { failure, .. } = &notice {
                            failed = Some(format!("{failure:?}"));
                        }
                        let wanted_key = matches!(notice, DecodeNotice::KeyFrameWanted(_));
                        told.push(notice);
                        if wanted_key {
                            corrupt_asked_key = true;
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        if failed.is_some() {
            break;
        }
        let Some(picture) = picture else {
            no_picture += 1;
            none_at.push(n);
            if is_corrupt {
                corrupt_dropped += 1;
            } else if is_after_corrupt {
                after_corrupt_refused += 1;
            }
            continue;
        };
        if is_after_corrupt {
            after_corrupt_decoded += 1;
        }
        if picture.rtp_time != rtp_time {
            differing.push(n);
            continue;
        }
        if !exported {
            exported = true;
            let handle = watch.run(|| picture.surface.export()).expect("export");
            #[cfg(target_os = "linux")]
            {
                let pylon_media::video::decode::SurfaceHandle::DmaBuf { modifier, planes, .. } = handle;
                say(format!("picture {n}: surface {} exported, modifier {modifier:#x}, planes (offset, stride, size) {:?}", picture.surface.id(), planes.iter().map(|p| (p.offset, p.stride, p.size)).collect::<Vec<_>>()));
            }
            #[cfg(windows)]
            {
                let pylon_media::video::decode::SurfaceHandle::NtHandle(handle) = handle;
                say(format!("picture {n}: surface {} exported, NT handle {:?}", picture.surface.id(), std::os::windows::io::AsRawHandle::as_raw_handle(&handle)));
            }
            #[cfg(not(any(target_os = "linux", windows)))]
            drop(handle);
        }
        let time = picture.decode_time.as_secs_f64() * 1000.0;
        first_time.get_or_insert(time);
        times.push(time);
        surfaces.insert(picture.surface.id());
        sizes.insert((picture.width, picture.height, picture.visible.width, picture.visible.height));
        if !options.compare && held.len() >= options.hold {
            continue;
        }
        let back = read_back(&picture, &watch);
        let (vw, vh) = (picture.visible.width as usize, picture.visible.height as usize);
        match &wanted[n] {
            Some(r) if r.nv12 == back && (r.width, r.height) == (vw, vh) => compared += 1,
            Some(r) => {
                differing.push(n);
                if (r.width, r.height) == (vw, vh) && r.nv12.len() == back.len() {
                    let differ = r.nv12.iter().zip(&back).filter(|(a, b)| a != b).count();
                    let sum: u64 = r.nv12.iter().zip(&back).map(|(a, b)| a.abs_diff(*b) as u64).sum();
                    say(format!(
                        "picture {n} ({vw}x{vh}, key {}): {differ} of {} bytes differ from software's, mean difference {:.2}",
                        picture.key,
                        back.len(),
                        sum as f64 / back.len() as f64
                    ));
                } else {
                    say(format!("picture {n}: {vw}x{vh} handed on, software's is {}x{}", r.width, r.height));
                }
            }
            None => {
                differing.push(n);
                say(format!("picture {n} ({vw}x{vh}): handed on where software gives none"));
            }
        }
        #[cfg(windows)]
        if let Some(second_device) = &second_device {
            let v = picture.visible;
            let handle = watch.run(|| picture.surface.export()).expect("export");
            let pylon_media::video::decode::SurfaceHandle::NtHandle(handle) = handle;
            let read = watch.run(|| second_device.read(&handle, (v.x as usize, v.y as usize, v.width as usize, v.height as usize)));
            second_read += 1;
            match read {
                Ok((bytes, keyed)) => {
                    second_keyed = Some(keyed);
                    if bytes != back {
                        second_differing.push(n);
                    }
                }
                Err(e) => {
                    say(format!("picture {n}: the second device: {e}"));
                    second_differing.push(n);
                }
            }
        }
        if held.len() < options.hold {
            held.push((n, picture, back));
        }
    }
    let mut stale = Vec::new();
    for (n, picture, then) in &held {
        if read_back(picture, &watch) != *then {
            stale.push(*n);
        }
    }
    let stats = stage.stats();
    // The main thread measures the memory while every sink holds what it keeps.
    ended.wait();
    ended.wait();
    drop(held);
    stage.stop();

    for notice in told.into_iter().chain(notices.try_iter()) {
        match notice {
            DecodeNotice::Opened { decoder, .. } => say(format!("opened: {} (hardware {})", decoder.name, decoder.hardware)),
            DecodeNotice::KeyFrameWanted(_) => {
                if options.corrupt_at.is_some() {
                    corrupt_asked_key = true;
                }
                say("key frame wanted".into());
            }
            DecodeNotice::Failed { failure, .. } => say(format!("FAILED: {failure:?}")),
        }
    }
    if let (Some(corrupt_at), Some(resume)) = (options.corrupt_at, resume_at) {
        let decoder = match &stats.decoder {
            Some(info) => format!("{} (hardware {})", info.name, info.hardware),
            None => "none".into(),
        };
        let refused_between = corrupt_dropped + after_corrupt_refused;
        say(format!(
            "corrupt recovery (at picture {corrupt_at}, resumed at key picture {resume}): decoded {after_corrupt_decoded}/{after_corrupt_fed} after it, refused in between {refused_between} ({corrupt_dropped} corrupt, {after_corrupt_refused} after key), decoder {decoder}, key frame wanted {corrupt_asked_key}"
        ));
    }
    times.sort_by(f64::total_cmp);
    say(format!("pictures: {fed} fed, {} compared bit for bit and equal, {} differing {:?}, {} gave none here", compared, differing.len(), &differing[..differing.len().min(32)], no_picture));
    if !none_at.is_empty() {
        say(format!("pictures that gave none here: {:?}", &none_at[..none_at.len().min(32)]));
    }
    say(format!("held {} to the end: {} written into {:?}", options.hold, stale.len(), stale));
    if options.second_device {
        say(format!(
            "second device: {second_read} read, {} differing {:?}, keyed mutex {:?}",
            second_differing.len(),
            &second_differing[..second_differing.len().min(10)],
            second_keyed
        ));
    }
    say(format!("sizes (surface w, h, visible w, h): {sizes:?}"));
    say(format!("distinct surfaces handed out: {}", surfaces.len()));
    if !times.is_empty() {
        say(format!(
            "decode_time ms: first {:.2}, median {:.2}, p95 {:.2}, max {:.2} (n {})",
            first_time.unwrap_or(0.0),
            percentile(&times, 0.5),
            percentile(&times, 0.95),
            times[times.len() - 1],
            times.len()
        ));
    }
    say(format!("stats: {stats:?}"));
    let wall = began.elapsed().as_secs_f64();
    say(format!("wall {wall:.2} s, {:.1} pictures fed a second", fed as f64 / wall));
    if let Some(failure) = &failed {
        say(format!("the sink failed: {failure}"));
    }
    let corrupt_ok = options.corrupt_at.is_none()
        || (corrupt_dropped == 1 && after_corrupt_fed > 0 && after_corrupt_decoded == after_corrupt_fed && after_corrupt_refused == 0 && corrupt_asked_key);
    let ok = failed.is_none() && differing.is_empty() && stale.is_empty() && second_differing.is_empty() && corrupt_ok && (compared > 0 || !options.compare);
    say(format!("RESULT: {}", if ok { "PASS" } else { "FAIL" }));
    Outcome { lines, ok }
}

fn main() {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    let args: Vec<String> = std::env::args().collect();
    let clip = args.get(1).expect("usage: decode_hardware <clip> [options]").clone();
    let option = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let layout = match option("--layout").as_deref() {
        None | Some("linear") => SurfaceLayout::Linear,
        Some("driver") => SurfaceLayout::DriverDefault,
        Some(other) => panic!("--layout {other}"),
    };
    let adapter = option("--adapter").map_or(DecodeAdapter::System, DecodeAdapter::Named);
    if clip == "--video-decoders" {
        #[cfg(windows)]
        {
            let watch = Watch::new();
            for line in watch.run(|| second::video_decoders(option("--adapter").as_deref())) {
                println!("{line}");
            }
        }
        #[cfg(not(windows))]
        panic!("--video-decoders asks D3D11's video device: Windows only");
        #[cfg(windows)]
        return;
    }
    if clip == "--probe" {
        probe_only(layout, option("--repeat").map_or(5, |v| v.parse().expect("--repeat")), &adapter);
        return;
    }
    let options = Options {
        hold: option("--hold").map_or(0, |v| v.parse().expect("--hold")),
        fail_at: option("--fail-at").map(|v| v.parse().expect("--fail-at")),
        corrupt_at: option("--corrupt-at").map(|v| v.parse().expect("--corrupt-at")),
        repeat: option("--repeat").map_or(1, |v| v.parse().expect("--repeat")),
        seconds: option("--seconds").map(|v| v.parse().expect("--seconds")),
        hardware: !args.iter().any(|a| a == "--software"),
        compare: !args.iter().any(|a| a == "--no-compare"),
        second_device: args.iter().any(|a| a == "--second-device"),
    };
    let mut sinks = vec![SinkSpec { sink: SinkId(1), clip, pace: option("--pace").map(|v| v.parse().expect("--pace")) }];
    for at in args.iter().enumerate().filter(|(_, a)| *a == "--also").map(|(at, _)| at) {
        let also = args.get(at + 1).expect("--also <clip>@<fps>");
        let (clip, fps) = also.rsplit_once('@').expect("--also <clip>@<fps>");
        sinks.push(SinkSpec { sink: SinkId(sinks.len() as u64 + 1), clip: clip.into(), pace: Some(fps.parse().expect("--also <clip>@<fps>")) });
    }

    let watch = Watch::new();
    let device = watch.run(|| GpuDevice::open_on(layout, &adapter)).expect("open the device");
    println!("GPU memory after opening the device:\n    {}", gpu_memory());
    // One presenter for every sink, as in a call; what it presents goes back to the sink's thread.
    let mut routes = std::collections::HashMap::new();
    let mut presented = Vec::new();
    for spec in &sinks {
        let (tx, rx) = mpsc::channel();
        routes.insert(spec.sink, tx);
        presented.push(rx);
    }
    let sync = SyncInputs { played: PlayedClocks::new(2), reports: SenderReports::default() };
    let presenter = Presenter::start(Box::new(Forward(routes)), sync, Instant::now()).expect("the presenter");
    let ended = Barrier::new(sinks.len() + 1);
    let outcomes: Vec<Outcome> = std::thread::scope(|scope| {
        let runs: Vec<_> = sinks
            .iter()
            .zip(presented)
            .map(|(spec, presented)| {
                let (device, pictures, options, ended) = (device.clone(), presenter.add_sink(spec.sink, Follow::Own), &options, &ended);
                scope.spawn(move || run_sink(spec, options, device, pictures, presented, ended))
            })
            .collect();
        ended.wait();
        println!("GPU memory at the end, each sink holding {}:\n    {}", options.hold, gpu_memory());
        ended.wait();
        runs.into_iter().map(|run| run.join().expect("a sink's thread")).collect()
    });
    let shown = presenter.stats();
    for spec in &sinks {
        presenter.remove_sink(spec.sink);
    }
    presenter.stop();
    let many = sinks.len() > 1;
    for (spec, outcome) in sinks.iter().zip(&outcomes) {
        for line in &outcome.lines {
            if many {
                println!("[sink {}] {line}", spec.sink.0);
            } else {
                println!("{line}");
            }
        }
    }
    println!("presenter: {shown:?}");
    let ok = outcomes.iter().all(|outcome| outcome.ok);
    if many {
        println!("RESULT (every sink): {}", if ok { "PASS" } else { "FAIL" });
    }
    std::process::exit(if ok { 0 } else { 1 });
}
