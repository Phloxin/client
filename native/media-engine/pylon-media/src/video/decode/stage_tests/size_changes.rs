// A watched share whose picture changes size, through the decode stage: with the fake hardware
// decoders, and on this machine's GPU where it has a decoder. The clips are in `../clips`.

#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::io::Write;

use super::*;

pub(super) const P720: (u32, u32) = (1280, 720);
pub(super) const P1080: (u32, u32) = (1920, 1080);

/// A stream's pictures, each with whether it is a key picture.
pub(super) type Stream = Vec<(bool, Vec<u8>)>;

/// The packets of a clip of six pictures at one size, a key picture first.
fn six_pictures(codec: RecvCodec, size: (u32, u32)) -> Vec<Vec<u8>> {
    match (codec, size) {
        (RecvCodec::Av1, P720) => ivf_frames(include_bytes!("../clips/av1-1280x720.ivf")).1,
        (RecvCodec::Av1, P1080) => ivf_frames(include_bytes!("../clips/av1-1920x1080.ivf")).1,
        (RecvCodec::Vp9, P720) => ivf_frames(include_bytes!("../clips/vp9-1280x720.ivf")).1,
        (RecvCodec::Vp9, P1080) => ivf_frames(include_bytes!("../clips/vp9-1920x1080.ivf")).1,
        (RecvCodec::H264High, P720) => annex_b_packets(&decoder(c"h264"), include_bytes!("../clips/h264-1280x720.h264")),
        (RecvCodec::H264High, P1080) => annex_b_packets(&decoder(c"h264"), include_bytes!("../clips/h264-1920x1080.h264")),
        _ => panic!("no clip of {codec:?} at {size:?}"),
    }
}

/// The first picture of a clip is its key picture.
fn first_is_key(packets: Vec<Vec<u8>>) -> impl Iterator<Item = (bool, Vec<u8>)> {
    packets.into_iter().enumerate().map(|(n, data)| (n == 0, data))
}

/// Six pictures at each of `sizes` in turn, each size begun by a key picture.
pub(super) fn at_key_pictures(codec: RecvCodec, sizes: &[(u32, u32)]) -> Stream {
    sizes.iter().flat_map(|&size| first_is_key(six_pictures(codec, size))).collect()
}

pub(super) fn six_of_each(sizes: &[(u32, u32)]) -> Vec<(u32, u32)> {
    sizes.iter().flat_map(|&size| [size; 6]).collect()
}

/// An AV1 stream whose size changes on pictures that are not key pictures, as a sequence header
/// that gives the largest size allows, and the sizes of its pictures: a 1280x720 key picture and
/// five 1920x1080 pictures, then a 1920x1080 key picture and five 1280x720 pictures.
fn av1_between_key_pictures() -> (Stream, Vec<(u32, u32)>) {
    let clips: [&[u8]; 2] = [
        include_bytes!("../clips/av1-1280x720-then-1920x1080-in-one-sequence.ivf"),
        include_bytes!("../clips/av1-1920x1080-then-1280x720-in-one-sequence.ivf"),
    ];
    let mut sizes = vec![P720];
    sizes.extend([P1080; 6]);
    sizes.extend([P720; 5]);
    (clips.into_iter().flat_map(|clip| first_is_key(ivf_frames(clip).1)).collect(), sizes)
}

/// The NV12 bytes of the part of a picture that is seen, read from its surface, which may be
/// larger; `None` where the surface cannot be read back.
pub(super) fn seen(picture: &DecodedFrame) -> Option<Nv12> {
    let packed = picture.surface.download().ok()?.packed();
    let (stride, lines) = (picture.width as usize, picture.height as usize);
    let Rect { x: 0, y: 0, width, height } = picture.visible else { panic!("{:?}", picture.visible) };
    let (w, h) = (width as usize, height as usize);
    let mut out = Vec::with_capacity(w * h * 3 / 2);
    for row in (0..h).chain(lines..lines + h / 2) {
        out.extend_from_slice(&packed[row * stride..][..w]);
    }
    Some((width, height, out))
}

/// A picture the stage handed on.
struct Handed {
    n: usize,
    /// The size seen.
    size: (u32, u32),
    /// Whether what is seen is what software decodes; `None` where the surface cannot be read back.
    right: Option<bool>,
    surface: (u32, u32),
    generation: u64,
    decode_time: Duration,
}

/// What became of a stream sent through a stage.
pub(super) struct Shown {
    pictures: Vec<Handed>,
    notices: Vec<DecodeNotice>,
    /// The last picture before each change of size, held to the end, was still as it was handed on.
    held_unchanged: bool,
}

/// Sends `stream` through a stage on `device`, hardware allowed, each picture once the one before
/// it was handed on or dropped; ends at a failure. The last picture before each change of size is
/// held to the end, as a screen that has not shown the next one yet holds it.
pub(super) fn show(codec: RecvCodec, stream: &Stream, device: GpuDevice) -> Shown {
    let packets: Vec<Vec<u8>> = stream.iter().map(|(_, data)| data.clone()).collect();
    let software = super::super::decoder::software_decoder(codec).unwrap();
    let want: Vec<Nv12> = reference(software, &packets).into_iter().map(|got| got.expect("a picture for each packet")).collect();
    let mut rig = rig_on(codec, 2, device, true);
    let mut shown = Shown { pictures: Vec::new(), notices: Vec::new(), held_unchanged: true };
    let mut held: Vec<(DecodedFrame, Option<Nv12>)> = Vec::new();
    'stream: for (n, (key, data)) in stream.iter().enumerate() {
        rig.send(*key, n, data);
        let until = Instant::now() + WAIT;
        let picture = loop {
            if let Ok(picture) = rig.pictures.recv_timeout(Duration::from_millis(5)) {
                break picture;
            }
            let stats = rig.stage.stats();
            shown.notices.extend(rig.notices());
            if shown.notices.iter().any(|notice| matches!(notice, DecodeNotice::Failed { .. })) {
                break 'stream;
            }
            let dropped = stats.frames_dropped_decode + stats.frames_dropped_late + stats.frames_dropped_no_surface;
            if dropped as usize + shown.pictures.len() > n {
                continue 'stream;
            }
            assert!(Instant::now() < until, "picture {n} was neither handed on nor dropped: {stats:?}");
        };
        let read = seen(&picture);
        shown.pictures.push(Handed {
            n,
            size: (picture.visible.width, picture.visible.height),
            right: read.as_ref().map(|read| *read == want[n]),
            surface: picture.surface.size(),
            generation: picture.surface.pool_generation(),
            decode_time: picture.decode_time,
        });
        if want.get(n + 1).is_some_and(|next| (next.0, next.1) != (want[n].0, want[n].1)) {
            held.push((picture, read));
        }
    }
    shown.notices.extend(rig.notices());
    shown.held_unchanged = held.iter().all(|(picture, read)| seen(picture) == *read);
    drop(held);
    rig.stage.stop();
    shown
}

impl Shown {
    /// Why it is not the whole stream at `sizes`, each picture as software decodes it, from one
    /// hardware decoder that asked for no key picture, with the pictures held as they were.
    pub(super) fn wrong(&self, sizes: &[(u32, u32)]) -> Option<String> {
        let seen: Vec<(u32, u32)> = self.pictures.iter().map(|picture| picture.size).collect();
        if seen != sizes {
            return Some(format!("{} of {} pictures shown, their sizes {seen:?}; told {:?}", seen.len(), sizes.len(), self.notices));
        }
        let differ: Vec<usize> = self.pictures.iter().filter(|picture| picture.right == Some(false)).map(|picture| picture.n).collect();
        if !differ.is_empty() {
            return Some(format!("pictures {differ:?} are not as software decodes them"));
        }
        if !matches!(&self.notices[..], [DecodeNotice::Opened { decoder: DecoderInfo { hardware: true, .. }, .. }]) {
            return Some(format!("told {:?}", self.notices));
        }
        (!self.held_unchanged).then(|| "a picture held across a change of size was written into".into())
    }
}

#[test]
fn a_share_that_grows_shrinks_and_grows_again_at_key_pictures_keeps_its_picture_in_every_codec() {
    let sizes = [P720, P1080, P720, P1080];
    let wrong: Vec<String> = [RecvCodec::H264High, RecvCodec::Vp9, RecvCodec::Av1]
        .into_iter()
        .filter_map(|codec| {
            let test = Arc::new(TestHardware::default());
            // As FFmpeg's decoders do on a GPU: H264's and VP9's have new surfaces made at each
            // size by themselves, AV1's keeps those it has.
            test.frames_contexts.store(codec != RecvCodec::Av1, Ordering::Release);
            test.lose_references_on_size_change.store(codec == RecvCodec::Vp9, Ordering::Release);
            test.keep_surfaces.store(codec == RecvCodec::Av1, Ordering::Release);
            let shown = show(codec, &at_key_pictures(codec, &sizes), GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test));
            shown.wrong(&six_of_each(&sizes)).map(|why| format!("{}: {why}", codec.name()))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn an_av1_share_that_changes_size_between_key_pictures_keeps_its_picture_and_its_surfaces() {
    let test = Arc::new(TestHardware::default());
    test.keep_surfaces.store(true, Ordering::Release);
    let (stream, sizes) = av1_between_key_pictures();
    let shown = show(RecvCodec::Av1, &stream, GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone()));
    assert_eq!(shown.wrong(&sizes), None);
    // Both sequence headers give 1920x1080, so the surfaces made at the first picture hold all.
    assert_eq!(test.surfaces_made.load(Ordering::Acquire), 1);
}

/// Far longer than one test's decodes on the GPU take together.
#[cfg(any(target_os = "linux", target_os = "windows"))]
const GPU_WAIT: Duration = Duration::from_secs(30);

/// `f` on a thread of its own: a driver that hangs fails the test after `GPU_WAIT`, and the thread
/// is left behind.
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(super) fn within_gpu_wait<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, result) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let _ = done.send(f());
    });
    match result.recv_timeout(GPU_WAIT) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => std::panic::resume_unwind(thread.join().unwrap_err()),
        Err(RecvTimeoutError::Timeout) => panic!("the GPU did not finish within {GPU_WAIT:?}"),
    }
}

/// This machine's GPU, opened once for each kind of surface a hardware picture goes out in: in the
/// driver's layout and linear on Linux; copied into a texture of its own and left in the decoder's
/// texture array on Windows (which cannot be read back: only the sizes are checked there).
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn gpu_devices() -> [(&'static str, Result<GpuDevice, DecodeFailure>); 2] {
    #[cfg(target_os = "linux")]
    return [
        ("driver's layout", GpuDevice::open(SurfaceLayout::DriverDefault)),
        ("linear", GpuDevice::open(SurfaceLayout::Linear)),
    ];
    #[cfg(target_os = "windows")]
    return [
        ("copied", GpuDevice::open(SurfaceLayout::DriverDefault)),
        ("in the array", GpuDevice::open_native(SurfaceLayout::DriverDefault, &super::super::DecodeAdapter::System)),
    ];
}

/// Sends `stream` through this machine's hardware decoder of `codec`, once for each kind of
/// surface, and checks that all of it is shown at `sizes`. Prints each picture's decode time, and
/// why nothing is checked where there is no such decoder.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn on_the_gpu(codec: RecvCodec, stream: Stream, sizes: Vec<(u32, u32)>) {
    #[cfg(target_os = "linux")]
    if crate::video::linux::nvdec::kernel_driver(crate::video::linux::va::RENDER_NODE).as_deref() == Some("nvidia") {
        // What VA-API there is on it is a bridge to NVDEC that nothing here decodes through.
        let _ = writeln!(std::io::stderr(), "skipped: an NVIDIA GPU under its own driver, whose tests are in nvidia.rs");
        return;
    }
    within_gpu_wait(move || {
        let probed = super::super::probe(SurfaceLayout::DriverDefault);
        if !probed.decode.iter().any(|support| support.codec == codec && support.hardware) {
            // Past the test harness, which shows a passing test's `eprintln!` to nobody.
            let _ = writeln!(std::io::stderr(), "skipped: no hardware {} decoder here ({probed:?})", codec.name());
            return;
        }
        for (kind, device) in gpu_devices() {
            let shown = show(codec, &stream, device.unwrap());
            for picture in &shown.pictures {
                let Handed { n, size, right, surface, generation, decode_time } = picture;
                eprintln!("{} ({kind}): picture {n} {size:?} in {surface:?} of generation {generation}, right {right:?}, {decode_time:.2?}", codec.name());
            }
            assert_eq!(shown.wrong(&sizes), None, "{} ({kind})", codec.name());
        }
    });
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
fn on_this_machines_gpu_an_av1_share_that_grows_and_shrinks_at_key_pictures_keeps_its_picture() {
    let sizes = [P720, P1080, P720];
    on_the_gpu(RecvCodec::Av1, at_key_pictures(RecvCodec::Av1, &sizes), six_of_each(&sizes));
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
fn on_this_machines_gpu_an_av1_share_that_changes_size_between_key_pictures_keeps_its_picture() {
    let (stream, sizes) = av1_between_key_pictures();
    on_the_gpu(RecvCodec::Av1, stream, sizes);
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
fn on_this_machines_gpu_a_vp9_share_that_grows_and_shrinks_at_key_pictures_keeps_its_picture() {
    let sizes = [P720, P1080, P720];
    on_the_gpu(RecvCodec::Vp9, at_key_pictures(RecvCodec::Vp9, &sizes), six_of_each(&sizes));
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
#[test]
fn on_this_machines_gpu_an_h264_share_that_grows_and_shrinks_at_key_pictures_keeps_its_picture() {
    let sizes = [P720, P1080, P720];
    on_the_gpu(RecvCodec::H264High, at_key_pictures(RecvCodec::H264High, &sizes), six_of_each(&sizes));
}
