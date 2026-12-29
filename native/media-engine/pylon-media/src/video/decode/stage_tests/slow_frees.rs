// A hardware decoder whose free blocks for long, through the decode stage: NVIDIA's driver takes up
// to about 270 ms for the last decoder of a process, and lets no other be made meanwhile. With the
// fake hardware decoder; no GPU is opened.

use super::*;

/// The times below are checked against a free of this long.
const FREE: Duration = Duration::from_millis(300);
/// What an answer that waits for no free takes at most: a small picture decoded in software.
const AT_ONCE: Duration = Duration::from_millis(50);

/// A device in memory whose fake hardware decoders take `ms` to free.
fn slow_to_free(free: Duration) -> (GpuDevice, Arc<TestHardware>) {
    let test = Arc::new(TestHardware::default());
    test.free_ms.store(free.as_millis() as u64, Ordering::Release);
    (GpuDevice::memory_with_hardware(SurfaceLayout::Linear, test.clone()), test)
}

fn freed_on(test: &TestHardware) -> Vec<String> {
    test.freed_on.lock().unwrap().clone()
}

/// Waits for the decoder freed since `began` and checks that its free took its time, on the thread
/// that frees.
fn freed_later(test: &TestHardware, began: Instant) {
    while freed_on(test).is_empty() {
        assert!(began.elapsed() < WAIT, "the decoder was never freed");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(began.elapsed() >= FREE, "freed after {:?}", began.elapsed());
    assert_eq!(freed_on(test), ["pylon-media decoder free"]);
}

#[test]
fn a_key_picture_hardware_refuses_comes_out_of_software_at_once_while_the_hardware_decoder_is_still_being_freed() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let want = reference(c"vp9", &packets);
    let (device, test) = slow_to_free(FREE);
    let mut rig = rig_on(RecvCodec::Vp9, 2, device, true);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    test.refuse_stream.store(true, Ordering::Release);
    let began = Instant::now();
    rig.send(true, 30, &packets[30]);
    let picture = rig.picture();
    let took = began.elapsed();
    assert_eq!(freed_on(&test), [""; 0], "the picture waited for the free, {took:?}");
    assert!(took < AT_ONCE && picture.decode_time < AT_ONCE, "answered after {took:?}, of which decoding {:?}", picture.decode_time);
    assert!(bytes(&picture) == want[30].clone().unwrap().2);
    assert_eq!(told(rig.notices()), vec![opened("vp9 (fake)", true), opened("vp9", false)]);
    assert_eq!(rig.stage.stats().frames_dropped_decode, 0);
    freed_later(&test, began);
    rig.stage.stop();
}

#[test]
fn the_first_software_picture_after_hardware_gave_way_waits_for_no_free() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (device, test) = slow_to_free(FREE);
    let rig = rig_on(RecvCodec::Vp9, 2, device, true);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    rig.stage.test_fail(TestFailure::Hardware);
    // The stage takes it within a tick.
    std::thread::sleep(Duration::from_millis(200));
    let began = Instant::now();
    rig.send(true, 30, &packets[30]);
    let picture = rig.picture();
    let took = began.elapsed();
    assert_eq!(freed_on(&test), [""; 0], "the picture waited for the free, {took:?}");
    assert!(took < AT_ONCE, "answered after {took:?}, of which decoding {:?}", picture.decode_time);
    freed_later(&test, began);
    rig.stage.stop();
}

#[test]
fn a_stage_is_stopped_without_waiting_for_its_decoders_free() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (device, test) = slow_to_free(FREE);
    let rig = rig_on(RecvCodec::Vp9, 2, device, true);
    rig.send(true, 0, &packets[0]);
    drop(rig.picture());
    let began = Instant::now();
    rig.stage.stop();
    let took = began.elapsed();
    // The stage's thread looks whether it is to stop every 100 ms.
    assert!(took < Duration::from_millis(200), "stopped after {took:?}");
    freed_later(&test, began);
}

#[test]
fn a_sink_that_begins_while_another_ones_decoder_is_freed_for_longer_than_a_decode_may_take_decodes_in_hardware() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    // Past the 250 ms a hardware decode has, which the open would spend waiting for the free.
    let (device, test) = slow_to_free(Duration::from_millis(500));
    let first = rig_on(RecvCodec::Vp9, 2, device.clone(), true);
    first.send(true, 0, &packets[0]);
    drop(first.picture());
    first.stage.stop();
    let mut second = rig_on(RecvCodec::Vp9, 2, device.clone(), true);
    second.send(true, 0, &packets[0]);
    let picture = second.picture();
    assert_eq!(told(second.notices()), vec![opened("vp9 (fake)", true)]);
    assert!(picture.decode_time < Duration::from_millis(250), "{:?}", picture.decode_time);
    assert_eq!(second.stage.stats().frames_dropped_decode, 0);
    assert_eq!(freed_on(&test).len(), 1, "it waited for the free");
    test.free_ms.store(0, Ordering::Release);
    drop(picture);
    second.stage.stop();
}

#[test]
fn a_sink_that_begins_while_a_decoders_free_hangs_decodes_in_software() {
    let packets = ivf("vp9-profile0-320x180.ivf");
    let (device, test) = slow_to_free(Duration::from_secs(3));
    let first = rig_on(RecvCodec::Vp9, 2, device.clone(), true);
    first.send(true, 0, &packets[0]);
    drop(first.picture());
    first.stage.stop();
    let mut second = rig_on(RecvCodec::Vp9, 2, device.clone(), true);
    second.send(true, 0, &packets[0]);
    drop(second.picture());
    second.send(false, 1, &packets[1]);
    drop(second.picture());
    assert_eq!(told(second.notices()), vec![opened("vp9", false)]);
    assert_eq!(second.stage.stats().frames_dropped_decode, 0);
    assert_eq!(freed_on(&test), [""; 0], "the free still goes on");
    second.stage.stop();
}

#[test]
fn where_no_cuda_device_can_be_made_the_first_picture_is_decoded_in_software_and_counted_and_none_is_asked_for() {
    fn none() -> Result<Buffer, String> {
        Err("no NVIDIA driver library".into())
    }
    for (codec, name, packets) in [
        (RecvCodec::H264, "h264", h264("h264-constrained-baseline-320x180.h264")),
        (RecvCodec::H264High, "h264", h264("h264-high-320x180.h264")),
        (RecvCodec::Vp9, "vp9", ivf("vp9-profile0-320x180.ivf")),
        // Never asked of NVDEC.
        (RecvCodec::Av1, "libdav1d", ivf("av1-profile0-320x180.ivf")),
    ] {
        let want = reference(super::super::decoder::software_decoder(codec).unwrap(), &packets);
        let device = GpuDevice::nvdec_made_by(none);
        assert!(!device.is_cpu_only(), "NVDEC may be tried on it");
        let mut rig = rig_on(codec, 2, device, true);
        for (n, data) in packets.iter().enumerate().take(5) {
            rig.send(clip_key(n), n, data);
            let picture = rig.picture();
            assert!(picture.surface.cpu_nv12().is_some());
            assert!(bytes(&picture) == want[n].clone().unwrap().2, "{name}: picture {n}");
        }
        assert_eq!(told(rig.notices()), vec![opened(name, false)]);
        let stats = rig.stage.stats();
        assert_eq!((stats.frames_decoded, stats.frames_dropped_decode), (5, 0), "{name}: {stats:?}");
        rig.stage.stop();
    }
}
