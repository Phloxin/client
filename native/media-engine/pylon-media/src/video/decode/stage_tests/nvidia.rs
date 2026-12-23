// The decode stage on an NVIDIA GPU under NVIDIA's own driver: its pictures against FFmpeg's software
// decode of the same packets, bit for bit. On a machine without one each test prints that it is
// skipped, and touches no GPU.

use std::io::Write;

use super::{
    size_changes::{P720, P1080, at_key_pictures, show, six_of_each, within_gpu_wait},
    *,
};
use crate::video::{
    decode::{DecodeAdapter, probe_with},
    linux::{nvdec, va::RENDER_NODE},
};

/// The GPU, on a thread that is given up on when the driver hangs; `f` is not run without one.
fn on_the_nvidia_gpu(f: impl FnOnce(GpuDevice) + Send + 'static) {
    if nvdec::kernel_driver(RENDER_NODE).as_deref() != Some("nvidia") {
        // Past the test harness, which shows a passing test's `eprintln!` to nobody.
        let _ = writeln!(std::io::stderr(), "skipped: the first GPU here is not NVIDIA's, or not under its own driver");
        return;
    }
    within_gpu_wait(move || f(GpuDevice::open_native(SurfaceLayout::DriverDefault, &DecodeAdapter::System).unwrap()));
}

#[test]
fn on_an_nvidia_gpu_the_probe_says_h264_and_vp9_are_decoded_in_hardware_and_av1_in_software() {
    on_the_nvidia_gpu(|device| {
        assert!(!device.is_cpu_only());
        let probe = probe_with(SurfaceLayout::DriverDefault, &DecodeAdapter::System);
        assert!(probe.surfaces);
        let hardware: Vec<(RecvCodec, bool)> = probe.decode.iter().map(|support| (support.codec, support.hardware)).collect();
        assert_eq!(hardware, [(RecvCodec::H264, true), (RecvCodec::H264High, true), (RecvCodec::Vp9, true), (RecvCodec::Av1, false)]);
        assert!(probe.decode.iter().all(|support| support.software));
    });
}

#[test]
fn on_an_nvidia_gpu_a_share_that_grows_and_shrinks_at_key_pictures_keeps_its_picture() {
    on_the_nvidia_gpu(|device| {
        let sizes = [P720, P1080, P720];
        for codec in [RecvCodec::H264High, RecvCodec::Vp9] {
            let shown = show(codec, &at_key_pictures(codec, &sizes), device.clone());
            assert_eq!(shown.wrong(&six_of_each(&sizes)), None, "{}", codec.name());
        }
    });
}

/// Every picture of `packets` through a stage on `device` is as software decodes it. The decoders
/// that were opened.
fn as_software(codec: RecvCodec, packets: &[(bool, Vec<u8>)], device: &GpuDevice) -> Vec<Told> {
    let data: Vec<Vec<u8>> = packets.iter().map(|(_, data)| data.clone()).collect();
    let want = reference(super::super::decoder::software_decoder(codec).unwrap(), &data);
    let mut rig = rig_on(codec, 2, device.clone(), true);
    for (n, (key, data)) in packets.iter().enumerate() {
        rig.send(*key, n, data);
        let picture = rig.picture();
        let (width, height, want) = want[n].clone().unwrap();
        let visible = (picture.visible.width, picture.visible.height);
        assert_eq!((visible.0.next_multiple_of(2), visible.1.next_multiple_of(2)), (width, height));
        assert!(size_changes::seen(&picture) == Some((visible.0, visible.1, cut(&want, visible))), "picture {n} differs from software's");
        assert!(picture.decode_time < Duration::from_millis(250), "picture {n}: {:?}", picture.decode_time);
    }
    assert_eq!(rig.stage.stats().frames_dropped_decode, 0);
    let told = told(rig.notices());
    rig.stage.stop();
    told
}

/// The part of `size` of an NV12 picture whose lines were rounded up to even.
fn cut(nv12: &[u8], (width, height): (u32, u32)) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let (stride, lines) = (w.next_multiple_of(2), h.next_multiple_of(2));
    (0..h).chain(lines..lines + h / 2).flat_map(|row| nv12[row * stride..][..w].iter().copied()).collect()
}

#[test]
fn on_an_nvidia_gpu_a_vp9_share_of_an_odd_size_is_decoded_in_software() {
    on_the_nvidia_gpu(|device| {
        let odd: Vec<(bool, Vec<u8>)> = ivf_frames(include_bytes!("../clips/vp9-321x181.ivf")).1.into_iter().enumerate().map(|(n, data)| (n == 0, data)).collect();
        assert_eq!(as_software(RecvCodec::Vp9, &odd, &device), [opened("vp9", false)]);
    });
}

#[test]
fn on_an_nvidia_gpu_a_vp9_picture_too_small_for_it_is_decoded_in_software_at_once() {
    on_the_nvidia_gpu(|device| {
        // The GPU decodes no VP9 below 128 pixels. First from the start, then after pictures the GPU
        // decoded: its decoder's free must not be waited for.
        let small: Vec<(bool, Vec<u8>)> = ivf("vp9-profile0-97x55.ivf").into_iter().enumerate().map(|(n, data)| (n == 0, data)).collect();
        assert_eq!(as_software(RecvCodec::Vp9, &small, &device), [opened("vp9", false)]);
        let mut shrinks = at_key_pictures(RecvCodec::Vp9, &[P1080]);
        shrinks.extend(small);
        assert_eq!(as_software(RecvCodec::Vp9, &shrinks, &device), [opened("vp9 (nvdec)", true), opened("vp9", false)]);
    });
}
