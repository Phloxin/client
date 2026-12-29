// The decode stage end to end on a device in memory: pictures of the test clips in as the receive
// session hands them out, decoded pictures out with the bytes of their surfaces, the notices and
// the counters. No GPU is opened.

use std::{
    ffi::CStr,
    sync::{
        Arc,
        atomic::Ordering,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    time::{Duration, Instant},
};

use ffmpeg_sys_next as ff;

use super::{
    DecodeFailure, DecodeNotice, DecodePolicy, DecodeStage, DecodedFrame, DecoderInfo, GpuDevice, Rect, SINK_SURFACES,
    SurfaceLayout,
    TestFailure,
    decoder::{Software, TestHardware, frames_generation, number_frames_context},
    stage::hw_frame_coded_size,
    tests::{annex_b_packets, clip, decoder, ivf_frames},
};
use crate::{
    LayerSpan, PlayedClocks, ReceivedFrame, RecvCodec, SenderReports, SinkId,
    video::{
        ffi::{Buffer, Frame, Packet, check},
        present::{Follow, FrameOutput, PictureSender, PresentedFrame, Presenter, SyncInputs},
    },
};

#[cfg(target_os = "linux")]
mod nvidia;
mod size_changes;
#[cfg(target_os = "linux")]
mod slow_frees;

const SINK: SinkId = SinkId(7);
/// Longer than anything here takes: a wait that runs out is a failure.
const WAIT: Duration = Duration::from_secs(5);

/// A picture of one layer frame, as the receive session hands it out.
fn received(codec: RecvCodec, key: bool, n: usize, data: Vec<u8>) -> ReceivedFrame {
    let now = Instant::now();
    let layers = vec![LayerSpan { spatial: 0, range: 0..data.len() }];
    ReceivedFrame { sink: SINK, codec, key, rtp_time: n as u32 * 3000, capture_time: None, arrival: now, complete: now, layers, data }
}

/// A stage on a device in memory, with its ends.
struct Rig {
    stage: DecodeStage,
    codec: RecvCodec,
    frames: SyncSender<ReceivedFrame>,
    pictures: Receiver<DecodedFrame>,
    notices: Receiver<DecodeNotice>,
}

/// A stage whose presenter queue holds `queue` pictures, decoding in software.
fn rig(codec: RecvCodec, queue: usize) -> Rig {
    rig_on(codec, queue, GpuDevice::memory(SurfaceLayout::Linear), false)
}

/// A stage on `device`, its policy allowing hardware or not.
fn rig_on(codec: RecvCodec, queue: usize, device: GpuDevice, hardware: bool) -> Rig {
    let (frames, frames_rx) = mpsc::sync_channel(256);
    let (pictures_tx, pictures) = PictureSender::detached(queue);
    let (notices_tx, notices) = mpsc::channel();
    let stage = DecodeStage::start(SINK, codec, DecodePolicy { hardware }, device, frames_rx, pictures_tx, notices_tx).unwrap();
    Rig { stage, codec, frames, pictures, notices }
}

/// A stage on a device in memory with a fake hardware decoder that fails as `test` says, hardware
/// allowed.
fn rig_with_hardware(codec: RecvCodec) -> (Rig, Arc<TestHardware>) {
    let test = Arc::new(TestHardware::default());
    (rig_on(codec, 2, GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone()), true), test)
}

impl Rig {
    fn send(&self, key: bool, n: usize, data: &[u8]) {
        self.frames.send(received(self.codec, key, n, data.to_vec())).unwrap();
    }

    fn picture(&self) -> DecodedFrame {
        self.pictures.recv_timeout(WAIT).expect("a picture")
    }

    /// The notices told so far.
    fn notices(&self) -> Vec<DecodeNotice> {
        self.notices.try_iter().collect()
    }

    /// The failure the stage tells, the notices before it passed over.
    fn failure(&self) -> DecodeFailure {
        let until = Instant::now() + WAIT;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.notices.recv_timeout(left) {
                Ok(DecodeNotice::Failed { sink, failure }) => {
                    assert_eq!(sink, SINK);
                    return failure;
                }
                Ok(_) => continue,
                Err(e) => panic!("no failure told: {e:?}"),
            }
        }
    }

    /// Waits until the counters satisfy `done`.
    fn until(&mut self, done: impl Fn(&super::DecodeStats) -> bool) -> super::DecodeStats {
        let until = Instant::now() + WAIT;
        loop {
            let stats = self.stage.stats();
            if done(&stats) {
                return stats;
            }
            assert!(Instant::now() < until, "the counters never got there: {stats:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A picture's width and height and its NV12 bytes.
type Nv12 = (u32, u32, Vec<u8>);

/// The NV12 bytes a planar 4:2:0 picture goes into a surface as, written out plainly here rather
/// than taken from the stage's own conversion: the size rounded up to even, the last column and
/// line repeated, the chroma interleaved.
fn nv12_of(frame: &ff::AVFrame) -> Nv12 {
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (ew, eh) = (w + w % 2, h + h % 2);
    let at = |plane: usize, x: usize, y: usize| {
        // SAFETY: (x, y) is within the plane, whose lines are its stride apart.
        unsafe { *frame.data[plane].add(y * frame.linesize[plane] as usize + x) }
    };
    let mut out = Vec::with_capacity(ew * eh * 3 / 2);
    for y in 0..eh {
        for x in 0..ew {
            out.push(at(0, x.min(w - 1), y.min(h - 1)));
        }
    }
    for y in 0..eh / 2 {
        for x in 0..ew / 2 {
            out.push(at(1, x, y));
            out.push(at(2, x, y));
        }
    }
    (ew as u32, eh as u32, out)
}

/// What FFmpeg's own decoder `name`, opened as the stage opens it, gives for each packet: the NV12
/// bytes and size of its picture, `None` for a packet that gives none.
fn reference(name: &CStr, packets: &[Vec<u8>]) -> Vec<Option<Nv12>> {
    let pictures: Vec<Vec<Vec<u8>>> = packets.iter().map(|packet| vec![packet.clone()]).collect();
    reference_layered(name, &pictures).into_iter().map(|(last, _)| last).collect()
}

/// The same for pictures of several packets each (a layered picture's layer frames, fed in
/// order): the last picture each gives, and how many pictures it gave.
fn reference_layered(name: &CStr, pictures: &[Vec<Vec<u8>>]) -> Vec<(Option<Nv12>, usize)> {
    let codec = decoder(name);
    let packet = Packet::alloc().unwrap();
    let frame = Frame::alloc().unwrap();
    pictures
        .iter()
        .map(|packets| {
            let (mut got, mut count) = (None, 0);
            for data in packets {
                // SAFETY: the packet is allocated with room for `data`, copied into, sent and
                // released; the frame holds each picture until the next receive empties it.
                unsafe {
                    check(ff::av_new_packet(packet.0, data.len() as i32), "packet").unwrap();
                    std::slice::from_raw_parts_mut((*packet.0).data, data.len()).copy_from_slice(data);
                    check(ff::avcodec_send_packet(codec.0, packet.0), "send").unwrap();
                    ff::av_packet_unref(packet.0);
                    while ff::avcodec_receive_frame(codec.0, frame.0) >= 0 {
                        got = Some(nv12_of(&*frame.0));
                        count += 1;
                    }
                }
            }
            (got, count)
        })
        .collect()
}

/// The bytes of a picture the stage handed on, read from its surface.
fn bytes(picture: &DecodedFrame) -> Vec<u8> {
    picture.surface.download().unwrap().packed()
}

fn h264(name: &str) -> Vec<Vec<u8>> {
    annex_b_packets(&decoder(c"h264"), &clip(name))
}

fn ivf(name: &str) -> Vec<Vec<u8>> {
    ivf_frames(&clip(name)).1
}

/// The test clips have a key frame at frame 0 and at frame 30.
fn clip_key(n: usize) -> bool {
    n.is_multiple_of(30)
}

/// Sends each packet and takes its picture, which must be the reference's, bytes and size.
fn through(codec: RecvCodec, decoder_name: &CStr, packets: &[Vec<u8>], visible: (u32, u32)) {
    let mut rig = rig(codec, 2);
    let want = reference(decoder_name, packets);
    for (n, data) in packets.iter().enumerate() {
        rig.send(clip_key(n), n, data);
        let picture = rig.picture();
        let (w, h, nv12) = want[n].clone().expect("the reference decodes every packet");
        assert_eq!((picture.width, picture.height), (w, h), "picture {n}");
        assert_eq!(picture.surface.size(), (w, h), "picture {n}");
        assert_eq!(picture.visible, Rect { x: 0, y: 0, width: visible.0, height: visible.1 }, "picture {n}");
        assert_eq!(picture.key, clip_key(n), "picture {n}");
        assert_eq!(picture.rtp_time, n as u32 * 3000, "picture {n}");
        assert_eq!(picture.sink, SINK);
        assert!(bytes(&picture) == nv12, "picture {n}: the bytes differ from FFmpeg's own decode");
    }
    let notices = rig.notices();
    let name = decoder_name.to_string_lossy().into_owned();
    assert!(
        matches!(&notices[..], [DecodeNotice::Opened { sink: SINK, decoder: DecoderInfo { name: n, hardware: false } }] if *n == name),
        "{notices:?}"
    );
    let stats = rig.until(|s| s.frames_decoded == packets.len() as u64);
    assert_eq!(stats.frames_dropped_decode + stats.frames_dropped_late + stats.frames_dropped_no_surface, 0, "{stats:?}");
    assert_eq!(stats.decoder, Some(DecoderInfo { name, hardware: false }));
    assert!(stats.decode_ms_median.is_some() && stats.decode_ms_max >= stats.decode_ms_median);
    assert_eq!(rig.stage.stats().decode_ms_median, None, "the times are those since the last call");
    rig.stage.stop();
}

/// An output that hands every picture presented to the test.
struct Forward(mpsc::Sender<PresentedFrame>);

impl FrameOutput<DecodedFrame> for Forward {
    fn present(&mut self, frame: PresentedFrame) {
        let _ = self.0.send(frame);
    }

    fn sink_removed(&mut self, _sink: SinkId) {}
}

#[test]
fn a_clip_decoded_into_a_presenter_is_presented_once_each_in_order_and_every_lease_comes_back() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (out, presented) = mpsc::channel();
    let sync = SyncInputs { played: PlayedClocks::new(2), reports: SenderReports::default() };
    let presenter = Presenter::start(Box::new(Forward(out)), sync, Instant::now()).unwrap();
    let pictures = presenter.add_sink(SINK, Follow::Own);
    let (frames, frames_rx) = mpsc::sync_channel(256);
    let (notices_tx, _notices) = mpsc::channel();
    let device = GpuDevice::memory(SurfaceLayout::Linear);
    let mut stage = DecodeStage::start(SINK, RecvCodec::Vp9, DecodePolicy { hardware: false }, device, frames_rx, pictures, notices_tx).unwrap();
    // One picture at a time, each fed once the one before it was presented: none is ever waiting
    // behind a newer one, so none may be dropped.
    let mut last: Option<(u64, u64)> = None;
    for (n, data) in packets.iter().enumerate() {
        frames.send(received(RecvCodec::Vp9, clip_key(n), n, data.clone())).unwrap();
        let shown = presented.recv_timeout(WAIT).expect("the picture presented");
        assert_eq!(shown.picture.rtp_time, n as u32 * 3000, "picture {n} presented in its turn");
        if let Some((frame, timestamp_us)) = last {
            assert!(shown.frame > frame && shown.timestamp_us > timestamp_us, "picture {n}");
        }
        last = Some((shown.frame, shown.timestamp_us));
        assert!(bytes(&shown.picture) == want[n].clone().unwrap().2, "picture {n}: the bytes differ from FFmpeg's own decode");
    }
    assert!(presented.recv_timeout(Duration::from_millis(100)).is_err(), "no picture presented twice");
    let stats = stage.stats();
    assert_eq!(stats.frames_decoded, packets.len() as u64, "{stats:?}");
    assert_eq!(stats.frames_dropped_decode + stats.frames_dropped_late + stats.frames_dropped_no_surface, 0, "{stats:?}");
    assert_eq!(stats.surfaces_held, 0, "every presented picture was dropped: its lease is back");
    let shown = presenter.stats();
    assert_eq!(shown.len(), 1);
    assert_eq!((shown[0].sink, shown[0].frames_presented, shown[0].frames_dropped_late), (SINK, packets.len() as u64, 0));
    stage.stop();
    presenter.remove_sink(SINK);
    presenter.stop();
}

#[test]
fn an_h264_constrained_baseline_clip_comes_out_as_ffmpegs_own_decode_of_it() {
    through(RecvCodec::H264, c"h264", &h264("h264-constrained-baseline-320x180.h264"), (320, 180));
}

#[test]
fn an_h264_high_clip_comes_out_as_ffmpegs_own_decode_of_it() {
    through(RecvCodec::H264High, c"h264", &h264("h264-high-320x180.h264"), (320, 180));
}

#[test]
fn a_vp9_clip_comes_out_as_ffmpegs_own_decode_of_it() {
    through(RecvCodec::Vp9, c"vp9", &ivf("vp9-profile0-320x180.ivf"), (320, 180));
}

#[test]
fn an_av1_clip_comes_out_as_dav1ds_own_decode_of_it() {
    through(RecvCodec::Av1, c"libdav1d", &ivf("av1-profile0-320x180.ivf"), (320, 180));
}

#[test]
fn an_odd_sized_picture_goes_into_a_surface_one_pixel_larger_and_keeps_its_exact_visible_size() {
    let packets = ivf("vp9-profile0-97x55.ivf");
    through(RecvCodec::Vp9, c"vp9", &packets, (97, 55));
}

/// One layer frame of a layered clip: its spatial layer, whether it is a key frame, its bytes.
struct LayerFrame {
    spatial: u8,
    key: bool,
    data: Vec<u8>,
}

/// The pictures of a `.vp9layers` clip (testdata/video/README.md): each its RTP timestamp and its
/// layer frames, lowest first.
fn vp9_layers(name: &str) -> Vec<(u32, Vec<LayerFrame>)> {
    let file = clip(name);
    assert_eq!(&file[..8], b"PYLNVP9L");
    let u32_at = |at: usize| u32::from_le_bytes(file[at..at + 4].try_into().unwrap());
    assert_eq!(u32_at(8), 1, "version");
    let count = u32_at(12) as usize;
    let mut at = 16;
    let mut pictures = Vec::new();
    for _ in 0..count {
        let rtp_time = u32_at(at);
        let layers = file[at + 4] as usize;
        at += 5;
        let mut frames = Vec::new();
        for _ in 0..layers {
            let (spatial, key, len) = (file[at], file[at + 2] == 1, u32_at(at + 3) as usize);
            frames.push(LayerFrame { spatial, key, data: file[at + 7..at + 7 + len].to_vec() });
            at += 7 + len;
        }
        pictures.push((rtp_time, frames));
    }
    assert_eq!(at, file.len());
    pictures
}

#[test]
fn a_layered_vp9_picture_is_fed_layer_by_layer_and_only_its_top_layers_picture_is_handed_on() {
    let pictures = vp9_layers("vp9-l3t3-key-layers-1280x720.vp9layers");
    let want = reference_layered(c"vp9", &pictures.iter().map(|(_, frames)| frames.iter().map(|f| f.data.clone()).collect()).collect::<Vec<_>>());
    // A key picture of three layers (each layer frame a picture of its own size), the top layer
    // alone, a key picture cut to its lowest layer and that layer alone, then a key picture of
    // three layers again and the top layer alone.
    assert_eq!(want[0].1, 3, "FFmpeg gave a picture for each layer frame of the key picture");
    let sizes: Vec<(u32, u32)> = want.iter().map(|(got, _)| got.as_ref().map(|(w, h, _)| (*w, *h)).unwrap()).collect();
    let mut expected = vec![(1280, 720); 6];
    expected.extend(vec![(320, 180); 6]);
    expected.extend(vec![(1280, 720); 6]);
    assert_eq!(sizes, expected);
    let rig = rig(RecvCodec::Vp9, 2);
    for (n, (rtp_time, frames)) in pictures.iter().enumerate() {
        let mut data = Vec::new();
        let mut layers = Vec::new();
        for frame in frames {
            layers.push(LayerSpan { spatial: frame.spatial, range: data.len()..data.len() + frame.data.len() });
            data.extend_from_slice(&frame.data);
        }
        let now = Instant::now();
        // A picture is a key picture when its first layer frame is one.
        let key = frames[0].key;
        rig.frames.send(ReceivedFrame { sink: SINK, codec: RecvCodec::Vp9, key, rtp_time: *rtp_time, capture_time: None, arrival: now, complete: now, layers, data }).unwrap();
        let picture = rig.picture();
        let (w, h, nv12) = want[n].0.clone().unwrap();
        assert_eq!((picture.width, picture.height, picture.key, picture.rtp_time), (w, h, key, *rtp_time), "picture {n}");
        assert!(bytes(&picture) == nv12, "picture {n}: the bytes differ from FFmpeg's own decode");
    }
    assert!(rig.pictures.try_recv().is_err(), "one picture each, no more");
    rig.stage.stop();
}

/// The layer frames of the layered clip fed one to a picture, each with whether it is a key frame:
/// a stream of one spatial layer whose size changes on pictures that are not key pictures. A
/// 320x180 key picture, a 640x360 picture predicted from it and a 1280x720 one predicted from that,
/// five 1280x720 pictures; a 320x180 key picture and five of its size; the first eight again.
fn vp9_size_changes_off_key_pictures() -> Vec<(bool, Vec<u8>)> {
    vp9_layers("vp9-l3t3-key-layers-1280x720.vp9layers")
        .into_iter()
        .flat_map(|(_, frames)| frames.into_iter().map(|frame| (frame.key, frame.data)))
        .collect()
}

/// The sizes of the pictures of `vp9_size_changes_off_key_pictures`, in order.
fn sizes_off_key_pictures() -> Vec<(u32, u32)> {
    let part = |sizes: &mut Vec<(u32, u32)>| {
        sizes.extend([(320, 180), (640, 360)]);
        sizes.extend([(1280, 720); 6]);
    };
    let mut sizes = Vec::new();
    part(&mut sizes);
    sizes.extend([(320, 180); 6]);
    part(&mut sizes);
    sizes
}

// Only where the build links libvpx: the Windows FFmpeg build has no libvpx decoder, and on Linux
// this returns early where FFmpeg was built without one. That FFmpeg's own VP9 decoder gives
// libvpx's pictures is a property of FFmpeg's decoder and holds on every system; the stage's
// software pictures against FFmpeg's own decoder are checked everywhere by the test after this one.
#[cfg(target_os = "linux")]
#[test]
fn in_software_a_vp9_size_change_on_a_picture_that_is_not_a_key_picture_comes_out_as_libvpx_decodes_it() {
    let stream = vp9_size_changes_off_key_pictures();
    let keys: Vec<usize> = stream.iter().enumerate().filter(|(_, (key, _))| *key).map(|(n, _)| n).collect();
    assert_eq!(keys, vec![0, 8, 14]);
    let packets: Vec<Vec<u8>> = stream.iter().map(|(_, data)| data.clone()).collect();
    // libvpx is VP9's reference decoder: FFmpeg's own predicts from references of another size by
    // scaling them, and must give the same pictures.
    if !super::decoder::has_decoder(c"libvpx-vp9") {
        eprintln!("skipped the comparison with libvpx: this FFmpeg has no libvpx VP9 decoder");
        return;
    }
    let libvpx = reference(c"libvpx-vp9", &packets);
    let sizes: Vec<(u32, u32)> = libvpx.iter().map(|got| got.as_ref().map(|(w, h, _)| (*w, *h)).expect("a picture for each frame")).collect();
    assert_eq!(sizes, sizes_off_key_pictures());
    let ffmpeg = reference(c"vp9", &packets);
    let differ: Vec<usize> = (0..packets.len()).filter(|&n| ffmpeg[n] != libvpx[n]).collect();
    assert!(differ.is_empty(), "FFmpeg's VP9 decoder differs from libvpx's at pictures {differ:?}");
    let rig = rig(RecvCodec::Vp9, 2);
    for (n, (key, data)) in stream.iter().enumerate() {
        rig.send(*key, n, data);
        let picture = rig.picture();
        let (w, h, nv12) = libvpx[n].clone().unwrap();
        assert_eq!((picture.width, picture.height, picture.key), (w, h, *key), "picture {n}");
        assert!(bytes(&picture) == nv12, "picture {n}: the bytes differ from libvpx's decode");
    }
    assert_eq!(told(rig.notices()), vec![opened("vp9", false)]);
    rig.stage.stop();
}

#[test]
fn in_software_every_picture_of_a_vp9_size_change_on_a_picture_that_is_not_a_key_picture_is_handed_on_as_ffmpegs_vp9_decoder_gives_it() {
    let stream = vp9_size_changes_off_key_pictures();
    let packets: Vec<Vec<u8>> = stream.iter().map(|(_, data)| data.clone()).collect();
    let want = reference(c"vp9", &packets);
    let sizes: Vec<(u32, u32)> = want.iter().map(|got| got.as_ref().map(|(w, h, _)| (*w, *h)).expect("a picture for each frame")).collect();
    assert_eq!(sizes, sizes_off_key_pictures());
    let rig = rig(RecvCodec::Vp9, 2);
    for (n, (key, data)) in stream.iter().enumerate() {
        rig.send(*key, n, data);
        let picture = rig.picture();
        let (w, h, nv12) = want[n].clone().unwrap();
        assert_eq!((picture.width, picture.height, picture.key), (w, h, *key), "picture {n}");
        assert!(bytes(&picture) == nv12, "picture {n}: the bytes differ from FFmpeg's vp9 decode");
    }
    assert_eq!(told(rig.notices()), vec![opened("vp9", false)]);
    rig.stage.stop();
}

/// The stream of `vp9_size_changes_off_key_pictures` through a stage whose fake hardware decoder
/// loses its references at a size change or not: whether the fake hardware decoded the first
/// picture, whether the sink failed, the pictures handed on that differ from software's decode of
/// the same stream (by number and size), and the numbers of all handed on.
fn size_changes_through_fake_hardware(lose_references: bool) -> (bool, bool, Vec<String>, Vec<usize>) {
    let stream = vp9_size_changes_off_key_pictures();
    let packets: Vec<Vec<u8>> = stream.iter().map(|(_, data)| data.clone()).collect();
    let want = reference(c"vp9", &packets);
    let test = Arc::new(TestHardware::default());
    test.lose_references_on_size_change.store(lose_references, Ordering::Release);
    let mut rig = rig_on(RecvCodec::Vp9, 2, GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone()), true);
    // Each picture's turn is over once the stage counted it decoded or dropped; what it handed on
    // is taken at once, so that none waits in the queue behind a newer one.
    let mut handed: Vec<(usize, u32, u32, Vec<u8>)> = Vec::new();
    let take = |handed: &mut Vec<(usize, u32, u32, Vec<u8>)>, picture: DecodedFrame| {
        handed.push(((picture.rtp_time / 3000) as usize, picture.width, picture.height, bytes(&picture)));
    };
    for (n, (key, data)) in stream.iter().enumerate() {
        rig.send(*key, n, data);
        rig.until(|s| s.frames_decoded + s.frames_dropped_decode == n as u64 + 1);
        while let Ok(picture) = rig.pictures.try_recv() {
            take(&mut handed, picture);
        }
    }
    while let Ok(picture) = rig.pictures.recv_timeout(Duration::from_millis(200)) {
        take(&mut handed, picture);
    }
    let notices = rig.notices();
    rig.stage.stop();
    let hardware = matches!(notices.first(), Some(DecodeNotice::Opened { decoder: DecoderInfo { hardware: true, .. }, .. }));
    let failed = notices.iter().any(|n| matches!(n, DecodeNotice::Failed { .. }));
    let wrong = handed
        .iter()
        .filter(|(n, w, h, nv12)| want[*n].as_ref() != Some(&(*w, *h, nv12.clone())))
        .map(|(n, w, h, _)| format!("{n} ({w}x{h})"))
        .collect();
    (hardware, failed, wrong, handed.iter().map(|(n, ..)| *n).collect())
}

#[test]
fn hardware_that_keeps_its_references_hands_on_every_picture_of_vp9_size_changes_off_key_pictures_as_software_decodes_it() {
    let (hardware, failed, wrong, handed) = size_changes_through_fake_hardware(false);
    assert!(hardware && !failed);
    assert!(wrong.is_empty(), "pictures handed on that differ from software's decode of them: {}", wrong.join(", "));
    assert_eq!(handed, (0..22).collect::<Vec<_>>());
}

#[test]
fn hardware_that_loses_its_references_at_a_vp9_size_change_hands_on_only_pictures_as_software_decodes_them() {
    let (hardware, failed, wrong, handed) = size_changes_through_fake_hardware(true);
    assert!(hardware, "the first picture was not decoded by the fake hardware");
    // Not a word on the sink's end: the stream can be decoded.
    assert!(!failed);
    // Every picture handed on is the one software decodes from the same stream.
    assert!(wrong.is_empty(), "pictures handed on that differ from software's decode of them: {}", wrong.join(", "));
    // And the key pictures, and those of the key picture's size after the second, are handed on.
    for n in [0, 8, 9, 10, 11, 12, 13, 14] {
        assert!(handed.contains(&n), "picture {n} was not handed on: {handed:?}");
    }
}

#[test]
fn hardware_that_loses_its_references_refuses_a_vp9_picture_naming_one_asks_for_a_key_picture_and_stays_in_hardware() {
    let stream = vp9_size_changes_off_key_pictures();
    let test = Arc::new(TestHardware::default());
    test.lose_references_on_size_change.store(true, Ordering::Release);
    let mut rig = rig_on(RecvCodec::Vp9, 2, GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone()), true);
    // Per picture fed: whether a key picture was asked for at it, and whether it was handed on.
    let mut asked = Vec::new();
    let mut handed = Vec::new();
    for (n, (key, data)) in stream.iter().enumerate() {
        rig.send(*key, n, data);
        rig.until(|s| s.frames_decoded + s.frames_dropped_decode == n as u64 + 1);
        let notices = rig.notices();
        assert!(!notices.iter().any(|notice| matches!(notice, DecodeNotice::Failed { .. })), "picture {n}: {notices:?}");
        assert!(
            !notices.iter().any(|notice| matches!(notice, DecodeNotice::Opened { decoder: DecoderInfo { hardware: false, .. }, .. })),
            "picture {n}: software took over: {notices:?}"
        );
        if notices.iter().any(|notice| matches!(notice, DecodeNotice::KeyFrameWanted(_))) {
            asked.push(n);
        }
        while let Ok(picture) = rig.pictures.try_recv() {
            handed.push((picture.rtp_time / 3000) as usize);
        }
    }
    let stats = rig.stage.stats();
    rig.stage.stop();
    // Pictures 1 and 15 name the small key picture after a change of size: each is refused and a
    // key picture asked for at once; the pictures after them are skipped until one comes.
    assert_eq!(asked.first(), Some(&1));
    assert!(asked.contains(&15), "{asked:?}");
    assert_eq!(handed, vec![0, 8, 9, 10, 11, 12, 13, 14]);
    assert_eq!((stats.frames_decoded, stats.frames_dropped_decode), (8, 14));
    assert_eq!(stats.decoder.map(|decoder| decoder.hardware), Some(true));
}

#[test]
fn the_reference_model_refuses_exactly_the_pictures_of_the_resized_stream_that_name_a_picture_of_an_older_size() {
    // Fed as the stage feeds a decoder: after a refusal the decoder is flushed and only a key
    // picture is fed next.
    let sizes = sizes_off_key_pictures();
    let mut model = super::decoder::Vp9References::default();
    let (mut refused, mut accepted, mut waiting) = (Vec::new(), Vec::new(), false);
    for (n, (key, data)) in vp9_size_changes_off_key_pictures().iter().enumerate() {
        if waiting && !key {
            continue;
        }
        match model.after(data) {
            Ok(after) => {
                model = after;
                waiting = false;
                // The size it read is the one the picture is decoded at.
                assert_eq!(model.size(), Some(sizes[n]), "picture {n}");
                accepted.push(n);
            }
            Err(_) => {
                refused.push(n);
                model.forget();
                waiting = true;
            }
        }
    }
    assert_eq!(refused, vec![1, 15]);
    assert_eq!(accepted, vec![0, 8, 9, 10, 11, 12, 13, 14]);
}

#[test]
fn a_size_change_at_a_key_picture_is_followed_and_a_lease_of_the_old_size_keeps_its_bytes() {
    let packets = h264("h264-size-change-320x180-to-256x144.h264");
    let want = reference(c"h264", &packets);
    let mut rig = rig(RecvCodec::H264High, 2);
    let mut kept = None;
    for (n, data) in packets.iter().enumerate() {
        rig.send(clip_key(n), n, data);
        let picture = rig.picture();
        let (w, h, nv12) = want[n].clone().unwrap();
        assert_eq!((picture.width, picture.height, picture.visible.width, picture.visible.height), (w, h, w, h), "picture {n}");
        assert!(bytes(&picture) == nv12, "picture {n}");
        if n == 29 {
            // The last picture of the old size, held across the change.
            kept = Some((picture, nv12));
        }
    }
    let (picture, nv12) = kept.unwrap();
    assert_eq!((picture.width, picture.height), (320, 180));
    assert!(bytes(&picture) == nv12, "a lease of the old size was written into");
    let stats = rig.until(|s| s.frames_decoded == 60);
    assert_eq!(stats.surfaces_held, 1, "the held lease still counts after its pool is gone");
    drop(picture);
    assert_eq!(rig.stage.stats().surfaces_held, 0);
    rig.stage.stop();
}

/// The NAL units of an Annex B access unit, without their start codes.
fn nal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i..i + 3] == [0, 0, 1] {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(k, &start)| {
            let mut end = starts.get(k + 1).map_or(data.len(), |&next| next - 3);
            // A four-byte start code leaves a zero at the end of the unit before it.
            while end > start && data[end - 1] == 0 && starts.get(k + 1).is_some() {
                end -= 1;
            }
            &data[start..end]
        })
        .collect()
}

/// An access unit of `units`, each behind a four-byte start code.
fn access_unit(units: &[&[u8]]) -> Vec<u8> {
    units.iter().flat_map(|unit| [&[0u8, 0, 0, 1][..], unit].concat()).collect()
}

/// The first key picture of the clip split into its parameter sets and its picture's own units
/// (the IDR slices, nothing else).
fn first_key_picture() -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<Vec<u8>>) {
    let packets = h264("h264-constrained-baseline-320x180.h264");
    let units = nal_units(&packets[0]);
    let kind = |unit: &[u8]| unit[0] & 0x1f;
    let sps = units.iter().find(|u| kind(u) == 7).unwrap().to_vec();
    let pps = units.iter().find(|u| kind(u) == 8).unwrap().to_vec();
    let idr = access_unit(&units.iter().copied().filter(|u| kind(u) == 5).collect::<Vec<_>>());
    (sps, pps, idr, packets)
}

#[test]
fn a_fresh_h264_decoder_decodes_an_idr_only_with_its_parameter_sets_put_in_front() {
    let (sps, pps, idr, _) = first_key_picture();
    // Without them the decoder has nothing to decode the slices with.
    let mut alone = Software::open(RecvCodec::H264).unwrap();
    assert!(!matches!(alone.decode([&idr[..]]), Ok(true)), "an IDR alone gave a picture");
    // With them in front, behind a delimiter, as the receive session puts remembered ones.
    let delimiter: &[u8] = &[0x09, 0xf0];
    let chain = access_unit(&[delimiter, &sps, &pps]);
    let mut fresh = Software::open(RecvCodec::H264).unwrap();
    assert!(matches!(fresh.decode([&[chain, idr].concat()[..]]), Ok(true)));
}

#[test]
fn a_picture_with_remembered_parameter_sets_in_front_comes_out_of_a_fresh_stage_as_the_original() {
    let (sps, pps, idr, packets) = first_key_picture();
    let want = reference(c"h264", &packets);
    let delimiter: &[u8] = &[0x09, 0xf0];
    let chained = [access_unit(&[delimiter, &sps, &pps]), idr].concat();
    let rig = rig(RecvCodec::H264, 2);
    rig.send(true, 0, &chained);
    let picture = rig.picture();
    assert!(bytes(&picture) == want[0].clone().unwrap().2);
    // The pictures after it decode on from it.
    for (n, data) in packets.iter().enumerate().skip(1).take(5) {
        rig.send(false, n, data);
        assert!(bytes(&rig.picture()) == want[n].clone().unwrap().2, "picture {n}");
    }
    rig.stage.stop();
}

/// Bytes no VP9 decoder takes: the frame marker of a VP9 frame header is 0b10, these start 0b11.
fn garbage() -> Vec<u8> {
    vec![0xff; 64]
}

#[test]
fn three_fed_pictures_in_a_row_that_fail_end_the_sink_and_skipped_ones_do_not_count() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let mut rig = rig(RecvCodec::Vp9, 2);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    // A failure: the sink asks for a key picture and skips what is not one.
    rig.send(true, 1, &garbage());
    rig.until(|s| s.frames_dropped_decode == 1);
    for (n, data) in packets.iter().enumerate().take(6).skip(2) {
        rig.send(false, n, data);
    }
    rig.until(|s| s.frames_dropped_decode == 5);
    // Two more fed failures make three in a row.
    rig.send(true, 6, &garbage());
    rig.until(|s| s.frames_dropped_decode == 6);
    assert!(!rig.notices().iter().any(|n| matches!(n, DecodeNotice::Failed { .. })), "two fed failures, four skipped: not ended");
    rig.send(true, 7, &garbage());
    let failure = rig.failure();
    assert!(matches!(failure, DecodeFailure::Decoder(_)), "{failure:?}");
    // The stage's thread has ended: its pictures' channel is closed.
    let until = Instant::now() + WAIT;
    while rig.frames.send(received(RecvCodec::Vp9, true, 8, packets[0].clone())).is_ok() {
        assert!(Instant::now() < until, "the stage still takes pictures");
        std::thread::sleep(Duration::from_millis(5));
    }
    rig.stage.stop();
}

#[test]
fn after_a_failure_the_next_key_picture_is_decoded_and_the_count_starts_again() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let mut rig = rig(RecvCodec::Vp9, 2);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    // Two fed failures before recovery, so a third without a reset would end the sink.
    rig.send(false, 1, &garbage());
    rig.send(true, 2, &garbage());
    for (n, data) in packets.iter().enumerate().take(30).skip(3) {
        rig.send(false, n, data);
    }
    rig.send(true, 30, &packets[30]);
    let picture = rig.picture();
    assert_eq!(picture.rtp_time, 30 * 3000);
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    drop(picture);
    for n in 31..34 {
        rig.send(false, n, &packets[n]);
        assert!(bytes(&rig.picture()) == want[n].clone().unwrap().2, "picture {n}");
    }
    // Two more fed failures after recovery must not end the sink: the count started again.
    rig.send(false, 34, &garbage());
    rig.send(true, 35, &garbage());
    rig.send(true, 36, &packets[0]);
    let recovered = rig.picture();
    assert_eq!(recovered.rtp_time, 36 * 3000);
    assert!(bytes(&recovered) == want[0].clone().unwrap().2);
    drop(recovered);
    let stats = rig.until(|s| s.frames_decoded == 6);
    assert_eq!(stats.frames_dropped_decode, 31, "the four failed ones and the 27 skipped");
    let notices = rig.notices();
    assert!(!notices.iter().any(|n| matches!(n, DecodeNotice::Failed { .. })), "{notices:?}");
    let wishes = notices.iter().filter(|n| matches!(n, DecodeNotice::KeyFrameWanted(SINK))).count();
    assert!(wishes >= 2, "no key picture asked for");
    rig.stage.stop();
}

#[test]
fn a_full_presenter_queue_drops_the_picture_as_late_and_gives_its_surface_back() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let mut rig = rig(RecvCodec::Vp9, 2);
    for (n, data) in packets.iter().enumerate().take(10) {
        rig.send(clip_key(n), n, data);
    }
    let stats = rig.until(|s| s.frames_decoded == 10);
    assert_eq!(stats.frames_dropped_late, 8, "{stats:?}");
    assert_eq!(stats.surfaces_held, 2, "only the two in the queue hold a surface");
    for (n, want) in want.iter().enumerate().take(2) {
        assert!(bytes(&rig.picture()) == want.clone().unwrap().2, "picture {n}");
    }
    assert_eq!(rig.stage.stats().surfaces_held, 0);
    rig.stage.stop();
}

#[test]
fn while_every_lease_is_out_a_decoded_picture_is_dropped_and_decoding_goes_on() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let mut rig = rig(RecvCodec::Vp9, 2);
    let mut held = Vec::new();
    for (n, data) in packets.iter().enumerate().take(SINK_SURFACES) {
        rig.send(clip_key(n), n, data);
        held.push(rig.picture());
    }
    assert_eq!(rig.stage.stats().surfaces_held, SINK_SURFACES as u32);
    for (n, data) in packets.iter().enumerate().skip(SINK_SURFACES).take(3) {
        rig.send(clip_key(n), n, data);
    }
    let stats = rig.until(|s| s.frames_decoded == SINK_SURFACES as u64 + 3);
    assert_eq!(stats.frames_dropped_no_surface, 3, "{stats:?}");
    // The held ones were never written into.
    for (n, picture) in held.iter().enumerate() {
        assert!(bytes(picture) == want[n].clone().unwrap().2, "picture {n}");
    }
    drop(held);
    // Decoding went on through the drops: the next picture is right.
    let n = SINK_SURFACES + 3;
    rig.send(false, n, &packets[n]);
    assert!(bytes(&rig.picture()) == want[n].clone().unwrap().2);
    rig.stage.stop();
}

#[test]
fn the_wish_for_a_key_picture_is_told_again_while_pictures_come_and_while_none_does() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let rig = rig(RecvCodec::Vp9, 2);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    let wishes = |rig: &Rig| rig.notices().into_iter().filter(|n| matches!(n, DecodeNotice::KeyFrameWanted(SINK))).count();
    let began = Instant::now();
    rig.send(false, 1, &garbage());
    // Skipped pictures every 50 ms for 600 ms: told at the failure, then at most every 250 ms.
    for (n, data) in packets.iter().enumerate().take(14).skip(2) {
        std::thread::sleep(Duration::from_millis(50));
        rig.send(false, n, data);
    }
    std::thread::sleep(Duration::from_millis(20));
    let with_pictures = wishes(&rig);
    let spent = began.elapsed();
    assert!(with_pictures >= 2 && with_pictures as u128 <= 1 + spent.as_millis() / 250, "{with_pictures} in {spent:?}");
    // Then nothing comes: told again within a second and a tick, and not before most of a second.
    let quiet = Instant::now();
    let mut told = None;
    while quiet.elapsed() < Duration::from_millis(1400) {
        if let Ok(DecodeNotice::KeyFrameWanted(SINK)) = rig.notices.recv_timeout(Duration::from_millis(20)) {
            told = Some(quiet.elapsed());
            break;
        }
    }
    let told = told.expect("not told again while nothing came");
    assert!(told >= Duration::from_millis(600), "told again after {told:?}");
    rig.stage.stop();
}

#[test]
fn a_ten_bit_stream_ends_the_sink_naming_its_format() {
    let packets = ivf("av1-10bit-64x36.ivf");
    let rig = rig(RecvCodec::Av1, 2);
    rig.send(true, 0, &packets[0]);
    let failure = rig.failure();
    assert!(matches!(&failure, DecodeFailure::Stream(why) if why.contains("yuv420p10")), "{failure:?}");
    assert!(rig.pictures.try_recv().is_err());
    rig.stage.stop();
}

#[test]
fn a_codec_no_decoder_here_takes_is_refused_at_the_start() {
    let (_frames, frames_rx) = mpsc::sync_channel(1);
    let (pictures, _pictures_rx) = PictureSender::detached(1);
    let (notices, _notices_rx) = mpsc::channel();
    let device = GpuDevice::memory(SurfaceLayout::Linear);
    let started = DecodeStage::start(SINK, RecvCodec::H265, DecodePolicy { hardware: false }, device, frames_rx, pictures, notices);
    assert!(matches!(started, Err(DecodeFailure::Decoder(_))));
}

#[test]
fn stop_ends_the_stage_promptly_while_pictures_are_being_decoded() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let rig = rig(RecvCodec::Vp9, 2);
    let Rig { stage, codec, frames, pictures, .. } = rig;
    // A feeder that keeps the stage busy, and a presenter that takes everything.
    let feeder = std::thread::spawn(move || {
        let until = Instant::now() + WAIT;
        let mut n = 0;
        while Instant::now() < until {
            match frames.try_send(received(codec, clip_key(n % 60), n, packets[n % 60].clone())) {
                Ok(()) => n += 1,
                Err(mpsc::TrySendError::Full(_)) => std::thread::sleep(Duration::from_millis(1)),
                Err(mpsc::TrySendError::Disconnected(_)) => return n,
            }
        }
        panic!("the stage still takes pictures");
    });
    let taker = std::thread::spawn(move || {
        let mut taken = 0;
        loop {
            match pictures.recv_timeout(WAIT) {
                Ok(_) => taken += 1,
                Err(RecvTimeoutError::Disconnected) => return taken,
                Err(RecvTimeoutError::Timeout) => panic!("no picture for a while"),
            }
        }
    });
    std::thread::sleep(Duration::from_millis(200));
    let began = Instant::now();
    stage.stop();
    let took = began.elapsed();
    assert!(took < Duration::from_millis(500), "stop took {took:?}");
    // The stage's thread is gone: the feeder's sends and the presenter's queue are closed.
    let sent = feeder.join().unwrap();
    let taken = taker.join().unwrap();
    assert!(taken > 0 && sent >= taken, "{sent} sent, {taken} taken");
}

/// The decoders the stage told `Opened` with, in order, and the key frame wishes between them.
#[derive(Debug, PartialEq, Eq)]
enum Told {
    Opened(String, bool),
    Wish,
}

fn told(notices: Vec<DecodeNotice>) -> Vec<Told> {
    let mut out: Vec<Told> = Vec::new();
    for notice in notices {
        match notice {
            DecodeNotice::Opened { decoder, .. } => out.push(Told::Opened(decoder.name, decoder.hardware)),
            // Wishes in a row count as one.
            DecodeNotice::KeyFrameWanted(_) if out.last() == Some(&Told::Wish) => {}
            DecodeNotice::KeyFrameWanted(_) => out.push(Told::Wish),
            DecodeNotice::Failed { failure, .. } => panic!("failed: {failure:?}"),
        }
    }
    out
}

fn opened(name: &str, hardware: bool) -> Told {
    Told::Opened(name.into(), hardware)
}

#[test]
fn hardware_is_tried_first_when_the_policy_allows_it() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (rig, _test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    assert!(bytes(&rig.picture()) == want[0].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![opened("vp9 (fake)", true)]);
    rig.stage.stop();
}

// Exercises the stage's open-failure handover with the fake hardware decoder on the in-memory device.
#[test]
fn a_hardware_decoder_that_cannot_open_gives_way_and_software_takes_the_same_key_picture() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (rig, test) = rig_with_hardware(RecvCodec::Vp9);
    test.refuse_open.store(true, Ordering::Release);
    rig.send(true, 0, &packets[0]);
    let picture = rig.picture();
    assert_eq!(picture.rtp_time, 0);
    assert!(bytes(&picture) == want[0].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![opened("vp9", false)], "no key frame asked for");
    rig.stage.stop();
}

// Exercises the stage's stream-refusal handover with the fake hardware decoder; no GPU get_format callback runs.
#[test]
fn a_hardware_decoder_that_refuses_the_stream_gives_way_on_the_same_key_picture() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (rig, test) = rig_with_hardware(RecvCodec::Vp9);
    test.refuse_stream.store(true, Ordering::Release);
    rig.send(true, 0, &packets[0]);
    let picture = rig.picture();
    assert_eq!(picture.rtp_time, 0);
    assert!(bytes(&picture) == want[0].clone().unwrap().2);
    for (n, data) in packets.iter().enumerate().take(4).skip(1) {
        rig.send(false, n, data);
        assert!(bytes(&rig.picture()) == want[n].clone().unwrap().2, "picture {n}");
    }
    assert_eq!(told(rig.notices()), vec![opened("vp9", false)], "no key frame asked for");
    rig.stage.stop();
}

#[test]
fn a_key_picture_that_hardware_refuses_comes_out_of_a_software_decode_longer_than_a_hardware_decode_may_take() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    for at_opening in [false, true] {
        let test = Arc::new(TestHardware::default());
        let device = GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone());
        let mut rig = rig_on(RecvCodec::Vp9, 2, device.clone(), true);
        let refuse = if at_opening { &test.refuse_open } else { &test.refuse_stream };
        refuse.store(true, Ordering::Release);
        // Taken in the decoder that decodes the picture: the software one.
        test.stall_ms.store(400, Ordering::Release);
        rig.send(true, 0, &packets[0]);
        let picture = match rig.pictures.recv_timeout(WAIT) {
            Ok(picture) => picture,
            Err(e) => panic!("refused at opening {at_opening}: no picture ({e:?}), told {:?}", rig.notices()),
        };
        assert_eq!(picture.rtp_time, 0);
        assert!(picture.decode_time >= Duration::from_millis(400), "{:?}", picture.decode_time);
        assert!(bytes(&picture) == want[0].clone().unwrap().2);
        drop(picture);
        rig.send(false, 1, &packets[1]);
        assert!(bytes(&rig.picture()) == want[1].clone().unwrap().2);
        assert_eq!(told(rig.notices()), vec![opened("vp9", false)], "no key frame asked for");
        assert_eq!(rig.stage.stats().frames_dropped_decode, 0);
        assert!(!device.stuck());
        rig.stage.stop();
    }
}

/// The decoder and the video layer share one D3D11 device and the lock of its context: a layer that
/// draws for longer than a picture waits for the lock costs that picture, nothing more.
#[cfg(target_os = "windows")]
#[test]
fn a_direct_hardware_picture_that_finds_the_context_lock_held_for_150_ms_is_dropped_alone_and_no_key_frame_is_asked_for() {
    let packets = h264("h264-constrained-baseline-320x180.h264");
    let device = match GpuDevice::open_native(SurfaceLayout::DriverDefault, &super::DecodeAdapter::System) {
        Ok(device) => device,
        Err(e) => {
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("skipped: a_direct_hardware_picture_that_finds_the_context_lock_held_for_150_ms_is_dropped_alone_and_no_key_frame_is_asked_for: no D3D11 device here ({e:?})\n"));
            return;
        }
    };
    let mut rig = rig_on(RecvCodec::H264, 2, device.clone(), true);
    for (n, data) in packets.iter().enumerate().take(5) {
        rig.send(clip_key(n), n, data);
        assert_eq!(rig.picture().rtp_time, n as u32 * 3000);
    }
    let first = told(rig.notices());
    if !matches!(&first[..], [Told::Opened(_, true)]) {
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("skipped: a_direct_hardware_picture_that_finds_the_context_lock_held_for_150_ms_is_dropped_alone_and_no_key_frame_is_asked_for: no hardware H264 decoder here ({first:?})\n"));
        rig.stage.stop();
        return;
    }
    super::stage::HOLD_THE_CONTEXT_LOCK_MS.store(150, Ordering::Release);
    rig.send(false, 5, &packets[5]);
    rig.until(|s| s.frames_decoded == 6);
    assert_eq!(super::stage::HOLD_THE_CONTEXT_LOCK_MS.load(Ordering::Acquire), 0, "the lock was held");
    for (n, data) in packets.iter().enumerate().take(12).skip(6) {
        rig.send(false, n, data);
        assert_eq!(rig.picture().rtp_time, n as u32 * 3000, "the pictures after it go on");
    }
    let stats = rig.stage.stats();
    assert_eq!((stats.frames_decoded, stats.frames_dropped_late, stats.frames_dropped_decode), (12, 1, 0), "{stats:?}");
    let after = rig.notices();
    assert!(after.is_empty(), "{after:?}");
    assert!(!device.unusable());
    rig.stage.stop();
}

/// When a hardware picture is copied into a pool texture, finding the D3D11 context lock held past
/// its 100 ms wait drops that picture alone without counting a decode failure or asking for a key
/// frame.
#[cfg(target_os = "windows")]
#[test]
fn a_copied_hardware_picture_that_finds_the_context_lock_held_for_150_ms_is_dropped_alone_and_no_key_frame_is_asked_for() {
    let packets = h264("h264-constrained-baseline-320x180.h264");
    let device = match GpuDevice::open(SurfaceLayout::DriverDefault) {
        Ok(device) => device,
        Err(e) => {
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("skipped: a_copied_hardware_picture_that_finds_the_context_lock_held_for_150_ms_is_dropped_alone_and_no_key_frame_is_asked_for: no D3D11 device here ({e:?})\n"));
            return;
        }
    };
    let mut rig = rig_on(RecvCodec::H264, 2, device.clone(), true);
    for (n, data) in packets.iter().enumerate().take(5) {
        rig.send(clip_key(n), n, data);
        assert_eq!(rig.picture().rtp_time, n as u32 * 3000);
    }
    let first = told(rig.notices());
    if !matches!(&first[..], [Told::Opened(_, true)]) {
        let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("skipped: a_copied_hardware_picture_that_finds_the_context_lock_held_for_150_ms_is_dropped_alone_and_no_key_frame_is_asked_for: no hardware H264 decoder here ({first:?})\n"));
        rig.stage.stop();
        return;
    }
    let d3d11 = device.d3d11().expect("D3D11 device");
    d3d11.hold_next_copy_lock(150);
    rig.send(false, 5, &packets[5]);
    rig.until(|s| s.frames_decoded == 6);
    assert_eq!(d3d11.copy_lock_hold_pending(), 0, "the lock was held");
    assert!(d3d11.try_with_context(Duration::from_secs(2), |_| ()).is_some(), "the context lock was released");
    for (n, data) in packets.iter().enumerate().take(12).skip(6) {
        rig.send(false, n, data);
        assert_eq!(rig.picture().rtp_time, n as u32 * 3000, "the pictures after it go on");
    }
    let stats = rig.stage.stats();
    assert_eq!((stats.frames_decoded, stats.frames_dropped_late, stats.frames_dropped_decode), (12, 1, 0), "{stats:?}");
    let after = rig.notices();
    assert!(after.is_empty(), "{after:?}");
    assert!(!device.unusable());
    rig.stage.stop();
}

/// When a software picture's upload finds the D3D11 context lock held past its 100 ms wait after
/// mapping its staging texture, that picture alone is dropped, the mapped staging texture is
/// discarded, and later pictures upload cleanly on a fresh staging texture.
#[cfg(target_os = "windows")]
#[test]
fn a_software_picture_whose_upload_finds_the_context_lock_held_for_150_ms_is_dropped_alone_and_later_uploads_go_on() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let device = match GpuDevice::open(SurfaceLayout::DriverDefault) {
        Ok(device) => device,
        Err(e) => {
            let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("skipped: a_software_picture_whose_upload_finds_the_context_lock_held_for_150_ms_is_dropped_alone_and_later_uploads_go_on: no D3D11 device here ({e:?})\n"));
            return;
        }
    };
    let mut rig = rig_on(RecvCodec::Vp9, 2, device.clone(), false);
    for (n, data) in packets.iter().enumerate().take(5) {
        rig.send(clip_key(n), n, data);
        let picture = rig.picture();
        assert_eq!(picture.rtp_time, n as u32 * 3000);
        assert!(bytes(&picture) == want[n].clone().unwrap().2, "picture {n}");
    }
    assert_eq!(told(rig.notices()), vec![opened("vp9", false)]);
    let d3d11 = device.d3d11().expect("D3D11 device");
    d3d11.hold_next_upload_lock(150);
    rig.send(false, 5, &packets[5]);
    rig.until(|s| s.frames_decoded == 6);
    assert_eq!(d3d11.upload_lock_hold_pending(), 0, "the lock was held");
    assert!(d3d11.try_with_context(Duration::from_secs(2), |_| ()).is_some(), "the context lock was released");
    for (n, data) in packets.iter().enumerate().take(12).skip(6) {
        rig.send(false, n, data);
        let picture = rig.picture();
        assert_eq!(picture.rtp_time, n as u32 * 3000, "the pictures after it go on");
        assert!(bytes(&picture) == want[n].clone().unwrap().2, "picture {n}");
    }
    let stats = rig.stage.stats();
    assert_eq!((stats.frames_decoded, stats.frames_dropped_late, stats.frames_dropped_decode), (12, 1, 0), "{stats:?}");
    let after = rig.notices();
    assert!(after.is_empty(), "{after:?}");
    assert!(!device.unusable());
    rig.stage.stop();
}

#[test]
fn three_hardware_failures_in_a_row_give_way_to_software_from_the_next_key_picture() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (mut rig, test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    // Three pictures fed in a row fail: marked key so that each is fed.
    test.fail.store(true, Ordering::Release);
    for (n, data) in packets.iter().enumerate().take(4).skip(1) {
        rig.send(true, n, data);
    }
    rig.until(|s| s.frames_dropped_decode == 3);
    test.fail.store(false, Ordering::Release);
    // Software from the next key picture: what comes before it is skipped.
    for (n, data) in packets.iter().enumerate().take(30).skip(4) {
        rig.send(false, n, data);
    }
    rig.send(true, 30, &packets[30]);
    let picture = rig.picture();
    assert_eq!(picture.rtp_time, 30 * 3000);
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![opened("vp9 (fake)", true), Told::Wish, opened("vp9", false)]);
    assert_eq!(rig.stage.stats().decoder, Some(DecoderInfo { name: "vp9".into(), hardware: false }));
    rig.stage.stop();
}

// On the in-memory device `reopen()` returns the same device, so only handing off to a new worker is tested here.
#[test]
fn a_hardware_decode_that_does_not_return_in_time_gives_way_to_software_on_a_new_worker() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (mut rig, test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    // The next decode is stuck for longer than the hardware deadline.
    test.stall_ms.store(1500, Ordering::Release);
    let stalled = Instant::now();
    rig.send(false, 1, &packets[1]);
    let wish = loop {
        match rig.notices.recv_timeout(WAIT).expect("a key frame wished for") {
            DecodeNotice::KeyFrameWanted(SINK) => break stalled.elapsed(),
            DecodeNotice::Failed { failure, .. } => panic!("failed: {failure:?}"),
            _ => continue,
        }
    };
    assert!(wish >= Duration::from_millis(250) && wish < Duration::from_millis(600), "given up after {wish:?}");
    for (n, data) in packets.iter().enumerate().take(30).skip(2) {
        rig.send(false, n, data);
    }
    rig.send(true, 30, &packets[30]);
    let picture = rig.picture();
    // Software decoded frame 30 before the old worker's 1500 ms stall could finish.
    assert!(stalled.elapsed() < Duration::from_millis(1200), "decoded on the old stalled worker after {:?}", stalled.elapsed());
    assert_eq!(picture.rtp_time, 30 * 3000);
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![opened("vp9", false)]);
    // The stuck picture never came out: it is neither decoded nor dropped as late.
    let stats = rig.until(|s| s.frames_decoded == 2);
    assert_eq!((stats.frames_dropped_late, stats.surfaces_held), (0, 1), "{stats:?}");
    rig.stage.stop();
}

#[test]
fn a_picture_a_hardware_decoder_does_not_give_back_in_time_is_counted_as_dropped() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (mut rig, test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    test.stall_ms.store(600, Ordering::Release);
    rig.send(false, 1, &packets[1]);
    // Skipped: only a key picture goes to software.
    rig.send(false, 2, &packets[2]);
    rig.send(true, 30, &packets[30]);
    drop(rig.picture());
    let stats = rig.until(|s| s.frames_decoded == 2);
    assert_eq!(stats.frames_dropped_decode, 2, "{stats:?}");
    rig.stage.stop();
}

#[test]
fn a_hardware_picture_whose_surface_fails_is_a_failed_picture_and_three_make_hardware_give_way() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (mut rig, test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    test.fail_surface.store(true, Ordering::Release);
    // Marked key so that each is fed: one failure each, the sink waiting for a key picture between.
    rig.send(true, 1, &packets[1]);
    rig.until(|s| s.frames_dropped_decode == 1);
    assert_eq!(told(rig.notices()), vec![opened("vp9 (fake)", true), Told::Wish]);
    rig.send(true, 2, &packets[2]);
    rig.send(true, 3, &packets[3]);
    rig.until(|s| s.frames_dropped_decode == 3);
    test.fail_surface.store(false, Ordering::Release);
    rig.send(true, 30, &packets[30]);
    let picture = rig.picture();
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![Told::Wish, opened("vp9", false)]);
    rig.stage.stop();
}

#[test]
fn a_software_picture_whose_surface_fails_ends_the_sink() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let test = Arc::new(TestHardware::default());
    let rig = rig_on(RecvCodec::Vp9, 2, GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone()), false);
    test.fail_surface.store(true, Ordering::Release);
    rig.send(true, 0, &packets[0]);
    assert!(matches!(rig.failure(), DecodeFailure::Surfaces(_)));
    rig.stage.stop();
}

#[test]
fn a_software_decode_that_does_not_return_within_a_second_ends_the_sink() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let test = Arc::new(TestHardware::default());
    let rig = rig_on(RecvCodec::Vp9, 2, GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone()), false);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    test.stall_ms.store(1400, Ordering::Release);
    let stalled = Instant::now();
    rig.send(false, 1, &packets[1]);
    let failure = rig.failure();
    let after = stalled.elapsed();
    assert!(matches!(failure, DecodeFailure::Internal(_)), "{failure:?}");
    assert!(after >= Duration::from_millis(1000) && after < Duration::from_millis(1350), "failed after {after:?}");
    rig.stage.stop();
}

#[test]
fn the_test_hook_makes_hardware_give_way_from_the_next_key_picture() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (rig, _test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    rig.stage.test_fail(TestFailure::Hardware);
    // Within a tick the sink waits for a key picture.
    std::thread::sleep(Duration::from_millis(250));
    for (n, data) in packets.iter().enumerate().take(30).skip(1) {
        rig.send(false, n, data);
    }
    rig.send(true, 30, &packets[30]);
    let picture = rig.picture();
    assert_eq!(picture.rtp_time, 30 * 3000);
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![opened("vp9 (fake)", true), Told::Wish, opened("vp9", false)]);
    rig.stage.stop();
}

#[test]
fn the_test_hook_fails_the_sink_without_a_picture() {
    let rig = rig(RecvCodec::Vp9, 2);
    rig.stage.test_fail(TestFailure::Sink);
    assert!(matches!(rig.failure(), DecodeFailure::Internal(_)));
    rig.stage.stop();
}

#[test]
fn a_key_picture_that_gives_nothing_is_a_failed_picture() {
    let (_, _, _, packets) = first_key_picture();
    let units = nal_units(&packets[0]);
    // The key picture's parameter sets alone: a decoder takes them and gives nothing.
    let sets = access_unit(&units.iter().copied().filter(|u| matches!(u[0] & 0x1f, 7 | 8)).collect::<Vec<_>>());
    let mut rig = rig(RecvCodec::H264, 2);
    rig.send(true, 0, &sets);
    let stats = rig.until(|s| s.frames_dropped_decode == 1);
    assert_eq!(stats.frames_decoded, 0);
    assert_eq!(told(rig.notices()), vec![Told::Wish]);
    rig.stage.stop();
}

#[test]
fn thirty_pictures_in_a_row_that_give_nothing_are_one_failed_picture_and_key_ones_each_one() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (mut rig, test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    test.swallow.store(true, Ordering::Release);
    for (n, data) in packets.iter().enumerate().take(30).skip(1) {
        rig.send(false, n, data);
    }
    rig.until(|s| s.frames_dropped_decode == 29);
    assert_eq!(told(rig.notices()), vec![opened("vp9 (fake)", true)], "29 that gave nothing are no failure");
    // The thirtieth is one failure, and the sink waits for a key picture.
    rig.send(false, 30, &packets[30]);
    rig.until(|s| s.frames_dropped_decode == 30);
    assert_eq!(told(rig.notices()), vec![Told::Wish]);
    // Two key pictures that give nothing make three failures in a row: hardware gives way.
    rig.send(true, 31, &packets[0]);
    rig.send(true, 32, &packets[0]);
    rig.until(|s| s.frames_dropped_decode == 32);
    // The fake swallows, software does not: the next key picture comes out in software.
    rig.send(true, 33, &packets[0]);
    let picture = rig.picture();
    assert_eq!(picture.rtp_time, 33 * 3000);
    assert!(bytes(&picture) == want[0].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![Told::Wish, opened("vp9", false)]);
    rig.stage.stop();
}

// Constant-black 8-bit 4:2:0 key frames declaring sizes above 8192 width/height or 8192x4320 pixels.
const AV1_8208X64: &[u8] = &[
    0x12, 0x00, 0x0a, 0x0b, 0x00, 0x00, 0x00, 0x83, 0x56, 0x00, 0xff, 0xdd, 0xaf, 0x90, 0x04, 0x32,
    0x88, 0x01, 0x10, 0x00, 0x56, 0x9f, 0x82, 0xd0, 0x02, 0x08, 0x20, 0x84, 0x00, 0x08, 0x00, 0x00,
    0x25, 0xf5, 0xce, 0x06, 0x95, 0xe3, 0x62, 0xb9, 0x35, 0x2b, 0x5a, 0x8c, 0x86, 0x45, 0xbb, 0x51,
    0x54, 0xf3, 0x09, 0x68, 0xe9, 0x17, 0x23, 0x75, 0xcc, 0x71, 0x14, 0x35, 0x26, 0x6a, 0x16, 0x4d,
    0x3a, 0xe1, 0x27, 0x23, 0xd9, 0x40, 0x80, 0x26, 0xf7, 0x9c, 0x87, 0x16, 0xda, 0x13, 0xa9, 0x9d,
    0x7e, 0xd3, 0x16, 0xdb, 0xa3, 0xa1, 0x94, 0xfd, 0x11, 0xdd, 0x6c, 0x35, 0x63, 0x5d, 0x42, 0x2a,
    0xf6, 0x11, 0xc5, 0xf2, 0x33, 0x32, 0x33, 0x3b, 0xd7, 0x84, 0x79, 0x71, 0xe4, 0x9d, 0xc0, 0xf7,
    0x9c, 0x87, 0x16, 0xda, 0x13, 0xa9, 0x9d, 0x7e, 0xd3, 0x16, 0xdb, 0xa3, 0xa1, 0x94, 0xfd, 0x11,
    0xdd, 0x6c, 0x35, 0x63, 0x5d, 0x42, 0x2a, 0xf6, 0x11, 0xc5, 0xf2, 0x33, 0x32, 0x33, 0x3b, 0xd7,
    0x84, 0x79, 0x71, 0xe4, 0x9e, 0x1e, 0xdf, 0x5c, 0x48, 0x80,
];

const AV1_64X8208: &[u8] = &[
    0x12, 0x00, 0x0a, 0x0b, 0x00, 0x00, 0x00, 0x81, 0x77, 0xf8, 0x03, 0xcd, 0xaf, 0x90, 0x04, 0x32,
    0x3c, 0x10, 0x00, 0x8b, 0x40, 0x08, 0x20, 0x82, 0x10, 0x00, 0x20, 0xb4, 0x55, 0x54, 0xdc, 0x11,
    0x43, 0x2d, 0xf7, 0x53, 0x01, 0xc1, 0x96, 0x87, 0xf4, 0x39, 0x59, 0x88, 0x38, 0xe7, 0x34, 0x40,
    0x0c, 0x37, 0x11, 0xf4, 0x46, 0xcb, 0x70, 0x9c, 0xda, 0x87, 0x2a, 0x43, 0x9a, 0x6b, 0x76, 0xa5,
    0x2e, 0x23, 0xee, 0xe8, 0x7d, 0x69, 0x70, 0x7d, 0x8c, 0xf0, 0x38, 0x72, 0x68,
];

const AV1_8192X4336: &[u8] = &[
    0x12, 0x00, 0x0a, 0x0c, 0x00, 0x00, 0x00, 0x83, 0x33, 0xff, 0xf0, 0xef, 0x76, 0xbe, 0x40, 0x10,
    0x32, 0x9d, 0x05, 0x10, 0x00, 0xd4, 0x0b, 0x40, 0x08, 0x20, 0x82, 0x10, 0x00, 0x00, 0x00, 0x42,
    0xf4, 0xb9, 0x94, 0xa1, 0x34, 0x5f, 0x9c, 0x98, 0x4d, 0xaf, 0xd9, 0x54, 0x61, 0x59, 0x9d, 0x3b,
    0xb5, 0x42, 0x67, 0x8b, 0xe7, 0xa8, 0x13, 0xa4, 0xf9, 0x0b, 0x30, 0xd6, 0xbc, 0x5a, 0xa1, 0x11,
    0x35, 0xfa, 0x32, 0xc7, 0x8f, 0x1c, 0x6d, 0x10, 0x08, 0xf8, 0x39, 0x05, 0x50, 0xc7, 0x78, 0xb9,
    0xf6, 0xba, 0x81, 0xaf, 0x7b, 0x4e, 0xa0, 0x8e, 0xa2, 0x39, 0x2e, 0xfd, 0x5f, 0xa3, 0x8f, 0x90,
    0x29, 0xc2, 0x56, 0x44, 0xf6, 0x58, 0x36, 0x39, 0x51, 0x3a, 0x3b, 0xf4, 0x7e, 0xd3, 0x16, 0x29,
    0xe9, 0x72, 0x47, 0xca, 0xc0, 0xe4, 0xa0, 0xa3, 0x92, 0x8e, 0x7e, 0xeb, 0x57, 0xbd, 0xad, 0x49,
    0x32, 0xb2, 0xd0, 0xb4, 0xc7, 0x10, 0x79, 0x95, 0xa8, 0x77, 0x6d, 0x06, 0x39, 0x7f, 0xc9, 0xd8,
    0xee, 0x85, 0x3c, 0x0b, 0x53, 0x5d, 0x66, 0x7f, 0x66, 0x5e, 0xf6, 0x9d, 0x41, 0x1d, 0x44, 0x72,
    0x5d, 0xfa, 0xbf, 0x47, 0x1f, 0x20, 0x53, 0x84, 0xac, 0x44, 0xf6, 0x58, 0x36, 0x39, 0x51, 0x3a,
    0x3b, 0xf4, 0x7e, 0xd3, 0x16, 0x29, 0xe9, 0x72, 0x47, 0xca, 0xc0, 0xe4, 0xa0, 0xa3, 0x92, 0x8e,
    0x7e, 0xeb, 0x57, 0xbd, 0xad, 0x49, 0x32, 0xb2, 0xd0, 0xb4, 0xc7, 0x10, 0x79, 0x95, 0xa8, 0x77,
    0x6d, 0x06, 0x39, 0x7f, 0xc9, 0xd8, 0xee, 0x85, 0x3c, 0x0b, 0x53, 0x5d, 0x66, 0x7f, 0x66, 0x5e,
    0xf6, 0x9d, 0x41, 0x1d, 0x44, 0x72, 0x5d, 0xfa, 0xbf, 0x47, 0x1f, 0x20, 0x53, 0x84, 0xac, 0x44,
    0xf6, 0x58, 0x36, 0x39, 0x51, 0x3a, 0x3b, 0xf4, 0x7e, 0xd3, 0x16, 0x29, 0xe9, 0x72, 0x47, 0xca,
    0xc0, 0xe4, 0xa0, 0xa3, 0x92, 0x8e, 0x7e, 0xeb, 0x57, 0xbd, 0xad, 0x49, 0x32, 0xb2, 0xd0, 0xb4,
    0xc7, 0x10, 0x79, 0x95, 0xa8, 0x77, 0x6d, 0x06, 0x39, 0x7f, 0xc9, 0xd8, 0xee, 0x85, 0x3c, 0x0b,
    0x53, 0x5d, 0x66, 0x7f, 0x66, 0x5e, 0xf6, 0x9d, 0x41, 0x1d, 0x44, 0x72, 0x5d, 0xfa, 0xbf, 0x47,
    0x1f, 0x20, 0x53, 0x84, 0xac, 0x5d, 0xf6, 0x58, 0x36, 0x39, 0x51, 0x3a, 0x3b, 0xf4, 0x7e, 0xd3,
    0x16, 0x29, 0xe9, 0x72, 0x47, 0xca, 0xc0, 0xe4, 0xa0, 0xa3, 0x92, 0x8e, 0x7e, 0xeb, 0x57, 0xbd,
    0xad, 0x49, 0x32, 0xb2, 0xd0, 0xb4, 0xc7, 0x10, 0x79, 0x95, 0xa8, 0x77, 0x6d, 0x06, 0x39, 0x7f,
    0xc9, 0xd8, 0xee, 0x85, 0x3c, 0x0b, 0x53, 0x5d, 0x66, 0x7f, 0x66, 0x5e, 0xf6, 0x9d, 0x41, 0x1d,
    0x44, 0x72, 0x5d, 0xfa, 0xbf, 0x47, 0x1f, 0x20, 0x53, 0x8f, 0x87, 0x2a, 0xd7, 0x5a, 0x2b, 0x7a,
    0xb6, 0x38, 0x1e, 0xf9, 0x7c, 0x6d, 0x79, 0xcc, 0x35, 0xa9, 0xec, 0x10, 0x3b, 0x8c, 0xbb, 0x7e,
    0x41, 0x40, 0xf7, 0x40, 0x5d, 0xf6, 0x58, 0x36, 0x39, 0x51, 0x3a, 0x3b, 0xf4, 0x7e, 0xd3, 0x16,
    0x29, 0xe9, 0x72, 0x47, 0xca, 0xc0, 0xe4, 0xa0, 0xa3, 0x92, 0x8e, 0x7e, 0xeb, 0x57, 0xbd, 0xad,
    0x49, 0x32, 0xb2, 0xd0, 0xb4, 0xc7, 0x10, 0x79, 0x95, 0xa8, 0x77, 0x6d, 0x06, 0x39, 0x7f, 0xc9,
    0xd8, 0xee, 0x85, 0x3c, 0x0b, 0x53, 0x5d, 0x66, 0x7f, 0x66, 0x5e, 0xf6, 0x9d, 0x41, 0x1d, 0x44,
    0x72, 0x5d, 0xfa, 0xbf, 0x47, 0x1f, 0x20, 0x53, 0x8f, 0x87, 0x2a, 0xd7, 0x5a, 0x2b, 0x7a, 0xb6,
    0x38, 0x1e, 0xf9, 0x7c, 0x6d, 0x79, 0xcc, 0x35, 0xa9, 0xec, 0x10, 0x3b, 0x8c, 0xbb, 0x7e, 0x41,
    0x40, 0xf7, 0x40, 0x5d, 0xf6, 0x58, 0x36, 0x39, 0x51, 0x3a, 0x3b, 0xf4, 0x7e, 0xd3, 0x16, 0x29,
    0xe9, 0x72, 0x47, 0xca, 0xc0, 0xe4, 0xa0, 0xa3, 0x92, 0x8e, 0x7e, 0xeb, 0x57, 0xbd, 0xad, 0x49,
    0x32, 0xb2, 0xd0, 0xb4, 0xc7, 0x10, 0x79, 0x95, 0xa8, 0x77, 0x6d, 0x06, 0x39, 0x7f, 0xc9, 0xd8,
    0xee, 0x85, 0x3c, 0x0b, 0x53, 0x5d, 0x66, 0x7f, 0x66, 0x5e, 0xf6, 0x9d, 0x41, 0x1d, 0x44, 0x72,
    0x5d, 0xfa, 0xbf, 0x47, 0x1f, 0x20, 0x53, 0x8f, 0x87, 0x2a, 0xd7, 0x5a, 0x2b, 0x7a, 0xb6, 0x38,
    0x1e, 0xf9, 0x7c, 0x6d, 0x79, 0xcc, 0x35, 0xa9, 0xec, 0x10, 0x3b, 0x8c, 0xbb, 0x7e, 0x41, 0x40,
    0xf7, 0x40, 0xf6, 0x58, 0x36, 0x39, 0x51, 0x3a, 0x3b, 0xf4, 0x7e, 0xd3, 0x16, 0x29, 0xe9, 0x72,
    0x47, 0xca, 0xc0, 0xe4, 0xa0, 0xa3, 0x92, 0x8e, 0x7e, 0xeb, 0x57, 0xbd, 0xad, 0x49, 0x32, 0xb2,
    0xd0, 0xb4, 0xc7, 0x10, 0x79, 0x95, 0xa8, 0x77, 0x6d, 0x06, 0x39, 0x7f, 0xc9, 0xd8, 0xee, 0x85,
    0x3c, 0x0b, 0x53, 0x5d, 0x66, 0x7f, 0x66, 0x5e, 0xf6, 0x9d, 0x41, 0x1d, 0x44, 0x72, 0x5d, 0xfa,
    0xbf, 0x47, 0x1f, 0x20, 0x53, 0x8f, 0x87, 0x2a, 0xd7, 0x5a, 0x2b, 0x7a, 0xb6, 0x38, 0x1e, 0xf9,
    0x7c, 0x6d, 0x79, 0xcc, 0x35, 0xa9, 0xec, 0x10, 0x3b, 0x8c, 0xbb, 0x7e, 0x41, 0x40, 0xf7, 0x40,
];

const H264_8208X64: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x33, 0xac, 0x72, 0x04, 0x40, 0x08, 0x04, 0x9b, 0x01,
    0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0x20, 0xf1, 0x83, 0x18, 0x46, 0x00,
    0x00, 0x00, 0x01, 0x68, 0xe8, 0x43, 0x81, 0x94, 0xb2, 0x2c, 0x00, 0x00, 0x00, 0x01, 0x65, 0x88,
    0x81, 0x00, 0x1f, 0xff, 0xf0, 0x7b, 0xe1, 0xa0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00,
    0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
    0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00,
    0x0c, 0xae, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00,
    0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x01, 0x39,
    0xc0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
    0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x3d, 0xc0, 0x00,
    0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00,
    0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03,
    0x00, 0x00, 0x03, 0x00, 0x1d, 0xb1,
];

/// Minimal VP9 profile 0 key frame uncompressed header declaring `width` by `height`.
fn vp9_keyframe_header(width: u16, height: u16) -> Vec<u8> {
    let (w, h) = (width - 1, height - 1);
    // Byte 0: frame_marker=0b10, profile=0b00, show_existing=0, key=0, show=1, error_resilient=1.
    // Bytes 1..4: VP9 keyframe sync code 0x49 0x83 0x42.
    // Next 4 bits: color_space=0 (3 bits), color_range=0 (1 bit); then 16-bit w-1, 16-bit h-1.
    vec![
        0x83,
        0x49,
        0x83,
        0x42,
        (w >> 12) as u8,
        ((w >> 4) & 0xff) as u8,
        (((w & 0x0f) << 4) | (h >> 12)) as u8,
        ((h >> 4) & 0xff) as u8,
        ((h & 0x0f) << 4) as u8,
        0x00,
    ]
}

// Run under a memory limit (e.g. `systemd-run --user --scope -p MemoryMax=2G` or `ulimit -v`) so
// that a regression in the size check cannot exhaust system memory.
#[test]
fn a_picture_over_the_size_limit_is_refused_as_an_unsupported_stream() {
    let vp9_big = vp9_keyframe_header(8192, 4336);
    let vp9_wide = vp9_keyframe_header(8208, 64);
    let h264_cropped_wide = clip("h264-coded-8208x64-cropped-8192x64.h264");
    let h264_cropped_big = clip("h264-coded-8192x4336-cropped-1920x1080.h264");
    let cases: [(&str, RecvCodec, &[u8], &str); 8] = [
        ("av1 8192x4336 (> 8192*4320 pixels)", RecvCodec::Av1, AV1_8192X4336, "(in bitstream header)"),
        ("av1 8208x64 (width > 8192)", RecvCodec::Av1, AV1_8208X64, "(in bitstream header)"),
        ("av1 64x8208 (height > 8192)", RecvCodec::Av1, AV1_64X8208, "(in bitstream header)"),
        ("h264 8208x64 (width > 8192)", RecvCodec::H264High, H264_8208X64, "(at format setup)"),
        (
            "h264 coded 8208x64 cropped to 8192x64 (coded width > 8192)",
            RecvCodec::H264High,
            &h264_cropped_wide,
            "(at format setup)",
        ),
        (
            "h264 coded 8192x4336 cropped to 1920x1080 (coded area > 8192*4320)",
            RecvCodec::H264High,
            &h264_cropped_big,
            "(at format setup)",
        ),
        ("vp9 8192x4336 (> 8192*4320 pixels)", RecvCodec::Vp9, &vp9_big, "(in bitstream header)"),
        ("vp9 8208x64 (width > 8192)", RecvCodec::Vp9, &vp9_wide, "(in bitstream header)"),
    ];
    let mut failures = Vec::new();
    for (label, codec, data, expected_stage) in cases {
        let rig = rig(codec, 2);
        rig.send(true, 0, data);
        match rig.notices.recv_timeout(WAIT).expect("a notice from the stage") {
            DecodeNotice::Failed { sink, failure } => {
                assert_eq!(sink, SINK, "{label}");
                match &failure {
                    DecodeFailure::Stream(why) => {
                        if !why.contains(expected_stage) {
                            failures.push(format!("{label}: expected refusal {expected_stage}, got {why:?}"));
                        }
                    }
                    other => {
                        failures.push(format!("{label}: expected a stream failure, got {other:?}"));
                    }
                }
            }
            other => {
                let accepted = rig.pictures.recv_timeout(Duration::from_millis(500)).ok().map(|p| (p.width, p.height));
                failures.push(format!("{label}: expected stream failure, got {other:?} (accepted picture: {accepted:?})"));
            }
        }
        if rig.pictures.try_recv().is_ok() {
            failures.push(format!("{label}: oversized picture must not be handed out"));
        }
        rig.stage.stop();
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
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

#[test]
fn a_corrupt_superframe_does_not_wedge_the_decoder_on_later_key_frames() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let mut decoder = Software::open(RecvCodec::Vp9).unwrap();
    // First frame corrupt, second frame a valid inter frame from the clip (no prior reference).
    let superframe = vp9_superframe(&[&garbage(), &packets[1]]);
    assert!(decoder.decode([&superframe[..]]).is_err());
    // Subsequent valid key frames must decode rather than hitting EAGAIN from buffered leftovers.
    let results = [
        decoder.decode([&packets[0][..]]),
        decoder.decode([&packets[0][..]]),
        decoder.decode([&packets[0][..]]),
    ];
    assert!(
        results.iter().all(|r| matches!(r, Ok(true))),
        "valid key frames after a corrupt superframe failed: {results:?}"
    );
}

#[test]
fn immediate_handover_to_software_resets_the_failure_count() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (mut rig, test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    // Two hardware failures in a row, just under the handover threshold.
    test.fail.store(true, Ordering::Release);
    rig.send(true, 1, &packets[1]);
    rig.send(true, 2, &packets[2]);
    rig.until(|s| s.frames_dropped_decode == 2);
    // Hardware refuses key frame 3 and hands over to software, which fails key frame 3 once,
    // then fails key frame 4 once (two software failures total, under software's limit of three).
    test.fail.store(false, Ordering::Release);
    test.refuse_stream.store(true, Ordering::Release);
    rig.send(true, 3, &garbage());
    rig.send(true, 4, &garbage());
    rig.send(true, 30, &packets[30]);
    let picture = match rig.pictures.recv_timeout(WAIT) {
        Ok(picture) => picture,
        Err(e) => panic!("sink failed early after handover ({e:?}): notices={:?}", rig.notices()),
    };
    assert_eq!(picture.rtp_time, 30 * 3000);
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![opened("vp9 (fake)", true), Told::Wish, opened("vp9", false)]);
    rig.stage.stop();
}

#[test]
fn a_non_key_hardware_refusal_does_not_charge_software_a_failure() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (rig, test) = rig_with_hardware(RecvCodec::Vp9);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    // Hardware refuses a non-key picture and hands over to software, which waits for a key picture.
    test.refuse_stream.store(true, Ordering::Release);
    rig.send(false, 1, &packets[1]);
    // Two failed key pictures in software must still leave the sink alive for a valid key picture.
    rig.send(true, 2, &garbage());
    rig.send(true, 3, &garbage());
    rig.send(true, 30, &packets[30]);
    let picture = match rig.pictures.recv_timeout(WAIT) {
        Ok(picture) => picture,
        Err(e) => panic!("sink failed after only two software failures ({e:?}): notices={:?}", rig.notices()),
    };
    assert_eq!(picture.rtp_time, 30 * 3000);
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![opened("vp9 (fake)", true), Told::Wish, opened("vp9", false)]);
    rig.stage.stop();
}

#[test]
fn a_hardware_surface_with_the_wrong_layout_goes_to_software_at_once_and_later_sinks_start_in_software() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let tiled_modifier = 0x0200_0000_0000_0001;

    // On a LINEAR device, a hardware picture exported with a non-LINEAR modifier falls back to
    // software immediately on the same key picture (no strikes, no key-frame request) and marks
    // the call's shared device so later sinks start in software directly.
    let test = Arc::new(TestHardware::default());
    test.export_modifier.store(tiled_modifier, Ordering::Release);
    let device = GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone());

    let mut first = rig_on(RecvCodec::Vp9, 2, device.clone(), true);
    first.send(true, 0, &packets[0]);
    let picture = match first.pictures.recv_timeout(Duration::from_secs(2)) {
        Ok(picture) => picture,
        Err(e) => panic!("first sink did not decode key picture in software at once ({e:?}): notices={:?}", first.notices()),
    };
    assert_eq!(picture.rtp_time, 0);
    assert!(bytes(&picture) == want[0].clone().unwrap().2);
    assert_eq!(told(first.notices()), vec![opened("vp9", false)], "no key frame asked for and no hardware Opened");
    assert_eq!(first.stage.stats().frames_dropped_decode, 0);
    assert_eq!(test.open_attempts.load(Ordering::Acquire), 1);
    first.stage.stop();

    // A later sink on the same call device starts directly in software without trying hardware.
    let second = rig_on(RecvCodec::Vp9, 2, device.clone(), true);
    second.send(true, 0, &packets[0]);
    let picture = second.picture();
    assert_eq!(picture.rtp_time, 0);
    assert!(bytes(&picture) == want[0].clone().unwrap().2);
    assert_eq!(told(second.notices()), vec![opened("vp9", false)]);
    assert_eq!(test.open_attempts.load(Ordering::Acquire), 1, "later sink must not try hardware again");
    second.stage.stop();

    // When a wrong layout appears on a non-key picture, hardware gives way immediately (not after
    // three strikes) and remembers it for later sinks.
    let test_mid = Arc::new(TestHardware::default());
    let device_mid = GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test_mid.clone());
    let mid = rig_on(RecvCodec::Vp9, 2, device_mid.clone(), true);
    mid.send(true, 0, &packets[0]);
    drop(mid.picture());
    test_mid.export_modifier.store(tiled_modifier, Ordering::Release);
    mid.send(false, 1, &packets[1]);
    mid.send(true, 30, &packets[30]);
    let picture = mid.picture();
    assert_eq!(picture.rtp_time, 30 * 3000);
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    assert_eq!(told(mid.notices()), vec![opened("vp9 (fake)", true), Told::Wish, opened("vp9", false)]);
    mid.stage.stop();

    let after_mid = rig_on(RecvCodec::Vp9, 2, device_mid, true);
    after_mid.send(true, 0, &packets[0]);
    drop(after_mid.picture());
    assert_eq!(told(after_mid.notices()), vec![opened("vp9", false)]);
    assert_eq!(test_mid.open_attempts.load(Ordering::Acquire), 1);
    after_mid.stage.stop();

    // On a DriverDefault device, any exported modifier is accepted and hardware stays in use.
    let test_default = Arc::new(TestHardware::default());
    test_default.export_modifier.store(tiled_modifier, Ordering::Release);
    let device_default = GpuDevice::memory_with_hardware(SurfaceLayout::DriverDefault, test_default.clone());
    let default_rig = rig_on(RecvCodec::Vp9, 2, device_default, true);
    default_rig.send(true, 0, &packets[0]);
    drop(default_rig.picture());
    assert_eq!(told(default_rig.notices()), vec![opened("vp9 (fake)", true)]);
    assert_eq!(test_default.open_attempts.load(Ordering::Acquire), 1);
    default_rig.stage.stop();
}

#[test]
fn software_only_device_decodes_into_cpu_nv12_planes() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let device = GpuDevice::software_only();
    let rig = rig_on(RecvCodec::Vp9, 2, device, true);
    rig.send(true, 0, &packets[0]);
    let pic = rig.picture();
    let planes = pic.surface.cpu_nv12().expect("software_only must produce CPU NV12 surface");
    assert_eq!(planes.y.len(), planes.y_stride * pic.surface.size().1 as usize);
    assert_eq!(planes.uv.len(), planes.uv_stride * (pic.surface.size().1 as usize / 2));
    assert!(pic.surface.pool_generation() > 0);
    assert_eq!(told(rig.notices()), vec![opened("vp9", false)]);
    rig.stage.stop();
}

#[test]
fn decoder_worker_panic_is_caught_and_fails_only_that_sink() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let test = Arc::new(TestHardware::default());
    test.panic_once.store(true, Ordering::Release);
    let device = GpuDevice::memory_with_hardware(SurfaceLayout::DriverDefault, test);
    let rig = rig_on(RecvCodec::Vp9, 2, device, true);
    rig.send(true, 0, &packets[0]);
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut got = Vec::new();
    while Instant::now() < deadline {
        got.extend(rig.notices());
        if !got.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        matches!(got.as_slice(), [DecodeNotice::Failed { failure: DecodeFailure::Internal(msg), .. }] if msg.contains("panicked")),
        "expected caught worker panic failure, got {got:?}"
    );
    rig.stage.stop();
}

/// The generation the stage gives `frame`.
fn generation_of(frame: &Frame) -> Option<u64> {
    // SAFETY: the frame is valid.
    frames_generation(unsafe { &*frame.0 })
}

/// A frame with a reference of its own to the frames context `frames`, as `av_hwframe_get_buffer`
/// gives each picture.
fn frame_of(frames: &Buffer) -> Frame {
    let frame = Frame::alloc().unwrap();
    // SAFETY: the frame is empty and owns the new reference.
    unsafe { (*frame.0).hw_frames_ctx = frames.new_ref() };
    frame
}

/// A frames context with nothing behind it, made in `memory` as a decoder's format setup makes one.
///
/// # Safety
/// `memory` outlives the context and holds no other one that is still referred to.
unsafe fn frames_context_in(memory: *mut ff::AVHWFramesContext) -> Buffer {
    unsafe extern "C" fn keep(_: *mut std::ffi::c_void, _: *mut u8) {}
    // SAFETY: the memory is a whole context, valid when all zero, and is not freed by FFmpeg.
    unsafe {
        memory.write(std::mem::zeroed());
        let frames = Buffer(ff::av_buffer_create(memory.cast(), std::mem::size_of::<ff::AVHWFramesContext>(), Some(keep), std::ptr::null_mut(), 0));
        assert!(!frames.0.is_null());
        number_frames_context(&frames);
        frames
    }
}

#[test]
fn pictures_with_references_of_their_own_to_one_frames_context_are_of_one_generation() {
    let mut memory = Box::new(std::mem::MaybeUninit::uninit());
    // SAFETY: the memory outlives the context, the only one made in it.
    let frames = unsafe { frames_context_in(memory.as_mut_ptr()) };
    let (one, two) = (frame_of(&frames), frame_of(&frames));
    // SAFETY: both frames are valid.
    assert_ne!(unsafe { (*one.0).hw_frames_ctx }, unsafe { (*two.0).hw_frames_ctx }, "each picture has a reference of its own");
    let got = [&one, &two].map(generation_of);
    assert!(got[0].is_some());
    assert_eq!(got[0], got[1]);
}

#[test]
fn a_frames_context_made_at_the_address_of_a_freed_one_is_of_a_new_generation() {
    let mut memory = Box::new(std::mem::MaybeUninit::uninit());
    let mut got = Vec::new();
    let mut at = Vec::new();
    for _ in 0..2 {
        // SAFETY: the memory outlives both contexts, and the first is gone when the second is made.
        let frames = unsafe { frames_context_in(memory.as_mut_ptr()) };
        // SAFETY: the reference is valid.
        at.push(unsafe { (*frames.0).data });
        got.push(generation_of(&frame_of(&frames)));
    }
    assert_eq!(at[0], at[1]);
    assert!(got[0].is_some() && got[1].is_some());
    assert_ne!(got[0], got[1]);
}

/// Freed as FFmpeg frees one, at a change of picture size and with its decoder.
#[cfg(target_os = "linux")]
#[test]
fn a_numbered_frames_context_asked_in_one_layout_keeps_its_number_and_can_be_freed() {
    let mut memory = Box::new(std::mem::MaybeUninit::<ff::AVHWFramesContext>::uninit());
    // SAFETY: both contexts are valid when all zero and outlive every use; the modifiers are asked
    // for before the context is numbered, as a decoder's format setup does, and `free` runs once,
    // as FFmpeg runs it, with the device's own part still there.
    unsafe {
        let frames = frames_context_in(memory.as_mut_ptr());
        let mut hardware: ff::AVVAAPIFramesContext = std::mem::zeroed();
        let context = (*frames.0).data as *mut ff::AVHWFramesContext;
        (*context).user_opaque = std::ptr::null_mut();
        (*context).hwctx = (&raw mut hardware).cast();
        crate::video::linux::va::ask_modifiers(context, SurfaceLayout::Linear.modifiers());
        assert_eq!(hardware.nb_attributes, 1);
        number_frames_context(&frames);
        assert!(generation_of(&frame_of(&frames)).is_some());
        (*context).free.expect("the modifiers are freed with the context")(context);
    }
}

/// The generations of the surfaces of `packets`' pictures, `rounds` times over through one stage
/// whose fake hardware decoder's pictures refer to frames contexts, with the three newest pictures
/// held as a screen holds them: how many pictures came out, and each change of generation.
fn generations_through_the_stage(codec: RecvCodec, packets: &[Vec<u8>], rounds: usize) -> (usize, Vec<u64>) {
    let test = Arc::new(TestHardware::default());
    test.frames_contexts.store(true, Ordering::Release);
    let rig = rig_on(codec, 2, GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test), true);
    let mut held = std::collections::VecDeque::new();
    let mut generations = Vec::new();
    let mut pictures = 0;
    for n in 0..rounds * packets.len() {
        rig.send(clip_key(n % packets.len()), n, &packets[n % packets.len()]);
        let picture = rig.picture();
        pictures += 1;
        generations.push(picture.surface.pool_generation());
        held.push_back(picture);
        if held.len() > 3 {
            held.pop_front();
        }
    }
    assert!(rig.notices().iter().all(|n| matches!(n, DecodeNotice::Opened { decoder: DecoderInfo { hardware: true, .. }, .. })));
    rig.stage.stop();
    generations.dedup();
    (pictures, generations)
}

#[test]
fn three_hundred_pictures_of_one_frames_context_are_of_one_generation() {
    let clips = [(RecvCodec::Vp9, ivf("vp9-profile0-320x180.ivf")), (RecvCodec::H264, h264("h264-constrained-baseline-320x180.h264"))];
    let got = clips.map(|(codec, packets)| {
        let (pictures, generations) = generations_through_the_stage(codec, &packets, 5);
        (codec, pictures, generations.len())
    });
    assert_eq!(got, [(RecvCodec::Vp9, 300, 1), (RecvCodec::H264, 300, 1)], "(codec, pictures, generations)");
}

#[test]
fn a_change_of_picture_size_is_one_change_of_generation() {
    let packets = h264("h264-size-change-320x180-to-256x144.h264");
    let (pictures, generations) = generations_through_the_stage(RecvCodec::H264High, &packets, 1);
    assert_eq!((pictures, generations.len()), (60, 2), "(pictures, generations)");
}

#[test]
fn hw_frame_coded_size_prefers_frames_context_dimensions_and_falls_back_to_surface_size() {
    let mut memory = Box::new(std::mem::MaybeUninit::uninit());
    // SAFETY: `memory` outlives `frames` and holds the single context made in it.
    let frames = unsafe { frames_context_in(memory.as_mut_ptr()) };

    // AV1 1080p padded to 1920x1152 and H.264 1080p padded to 1920x1088.
    for (coded_w, coded_h) in [(1920, 1152), (1920, 1088)] {
        // SAFETY: exclusive test access before any frame reads it.
        unsafe {
            let ctx = (*frames.0).data as *mut ff::AVHWFramesContext;
            (*ctx).width = coded_w;
            (*ctx).height = coded_h;
        }
        let frame = frame_of(&frames);
        // SAFETY: `frame` is freshly allocated and valid.
        unsafe {
            (*frame.0).width = 1920;
            (*frame.0).height = 1080;
            assert_eq!(hw_frame_coded_size(&*frame.0), (coded_w as u32, coded_h as u32));
        }
    }

    // Non-positive dimensions in hw_frames_ctx fall back to even-rounded visible dimensions.
    // SAFETY: exclusive test access.
    unsafe {
        let ctx = (*frames.0).data as *mut ff::AVHWFramesContext;
        (*ctx).width = 0;
        (*ctx).height = -1;
    }
    let frame = frame_of(&frames);
    // SAFETY: `frame` is freshly allocated and valid.
    unsafe {
        (*frame.0).width = 1920;
        (*frame.0).height = 1080;
        assert_eq!(hw_frame_coded_size(&*frame.0), (1920, 1080));
    }

    // Null hw_frames_ctx falls back to even-rounded visible dimensions.
    let plain = Frame::alloc().unwrap();
    // SAFETY: `plain` is freshly allocated and valid.
    unsafe {
        (*plain.0).width = 321;
        (*plain.0).height = 181;
        assert_eq!(hw_frame_coded_size(&*plain.0), (322, 182));
    }
}
