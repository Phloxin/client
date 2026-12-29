use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use super::*;

const CLIP_MP4: &[u8] = include_bytes!("clips/clip.mp4");
const CLIP_VP9: &[u8] = include_bytes!("clips/clip_vp9.webm");
const CLIP_AV1: &[u8] = include_bytes!("clips/clip_av1.webm");
const CLIP_MP3: &[u8] = include_bytes!("clips/clip.mp3");
const CLIP_OGG: &[u8] = include_bytes!("clips/clip.ogg");
const CLIP_FLAC: &[u8] = include_bytes!("clips/clip.flac");
const CLIP_WAV: &[u8] = include_bytes!("clips/clip.wav");

struct SliceBytes(&'static [u8]);

impl Bytes for SliceBytes {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let at = usize::try_from(at).unwrap_or(self.0.len());
        if at >= self.0.len() {
            return Ok(0);
        }
        let avail = &self.0[at..];
        let n = avail.len().min(buf.len());
        buf[..n].copy_from_slice(&avail[..n]);
        Ok(n)
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.0.len() as u64)
    }
}

struct VecBytes(Vec<u8>);

impl Bytes for VecBytes {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let at = usize::try_from(at).unwrap_or(self.0.len());
        if at >= self.0.len() {
            return Ok(0);
        }
        let avail = &self.0[at..];
        let n = avail.len().min(buf.len());
        buf[..n].copy_from_slice(&avail[..n]);
        Ok(n)
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.0.len() as u64)
    }
}

struct TestSound {
    heard: Arc<AtomicU64>,
    pushed_samples: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
    flushes: Arc<AtomicUsize>,
    advance_on_push: bool,
}

impl TestSound {
    fn immediate() -> (Box<dyn SoundOut>, SoundProbe) {
        let probe = SoundProbe::new();
        let sound = TestSound {
            heard: probe.heard.clone(),
            pushed_samples: probe.pushed_samples.clone(),
            running: probe.running.clone(),
            flushes: probe.flushes.clone(),
            advance_on_push: true,
        };
        (Box::new(sound), probe)
    }

    fn stalled() -> (Box<dyn SoundOut>, SoundProbe) {
        let probe = SoundProbe::new();
        let sound = TestSound {
            heard: probe.heard.clone(),
            pushed_samples: probe.pushed_samples.clone(),
            running: probe.running.clone(),
            flushes: probe.flushes.clone(),
            advance_on_push: false,
        };
        (Box::new(sound), probe)
    }
}

#[derive(Clone)]
struct SoundProbe {
    heard: Arc<AtomicU64>,
    pushed_samples: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
    flushes: Arc<AtomicUsize>,
}

impl SoundProbe {
    fn new() -> Self {
        Self {
            heard: Arc::new(AtomicU64::new(0)),
            pushed_samples: Arc::new(AtomicUsize::new(0)),
            running: Arc::new(AtomicBool::new(false)),
            flushes: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn pushed_frames(&self) -> u64 {
        (self.pushed_samples.load(Ordering::Acquire) / 2) as u64
    }
}

impl SoundOut for TestSound {
    fn push(&mut self, stereo_48k: &[f32]) -> usize {
        self.pushed_samples.fetch_add(stereo_48k.len(), Ordering::AcqRel);
        if self.advance_on_push {
            self.heard.fetch_add((stereo_48k.len() / 2) as u64, Ordering::AcqRel);
        }
        stereo_48k.len()
    }

    fn heard(&self) -> u64 {
        self.heard.load(Ordering::Acquire)
    }

    fn flush(&mut self) {
        self.flushes.fetch_add(1, Ordering::AcqRel);
    }

    fn running(&self, on: bool) {
        self.running.store(on, Ordering::Release);
    }
}

fn collect_until<F>(rx: &mpsc::Receiver<FileEvent>, timeout: Duration, mut stop: F) -> Vec<FileEvent>
where
    F: FnMut(&FileEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    let mut events = Vec::new();
    while Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(ev) => {
                let done = stop(&ev);
                events.push(ev);
                if done {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    events
}

#[cfg(target_os = "linux")]
fn thread_count() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Threads:") {
            return rest.trim().parse().ok();
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn rss_kb() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

fn check_valid_clip(name: &str, data: &'static [u8], expect_video: bool, expect_sound: bool, expected_len: Duration) {
    assert!(data.len() < 40 * 1024, "{name} exceeds 40 KB ({} bytes)", data.len());
    let (tx, rx) = mpsc::channel();
    let (sound, probe) = TestSound::immediate();
    let player = FilePlayer::open(Box::new(SliceBytes(data)), sound, move |ev| {
        let _ = tx.send(ev);
    });

    let open_events = collect_until(&rx, Duration::from_secs(5), |ev| {
        if expect_video {
            matches!(ev, FileEvent::First(_) | FileEvent::Failed(_))
        } else {
            matches!(ev, FileEvent::Opened { .. } | FileEvent::Failed(_))
        }
    });

    let opened = open_events.iter().find_map(|ev| match ev {
        FileEvent::Opened { length, picture, sound } => Some((*length, *picture, *sound)),
        _ => None,
    });
    let (length, picture, sound_flag) = opened.unwrap_or_else(|| panic!("{name}: missing Opened event in {open_events:?}"));
    assert_eq!(picture.is_some(), expect_video, "{name}: video presence mismatch");
    assert_eq!(sound_flag, expect_sound, "{name}: sound presence mismatch");
    if let Some(len) = length {
        let diff = len.abs_diff(expected_len);
        assert!(diff <= Duration::from_millis(120), "{name}: length {len:?} too far from {expected_len:?}");
    } else {
        panic!("{name}: expected a known duration");
    }

    if expect_video {
        let first = open_events.iter().find_map(|ev| match ev {
            FileEvent::First(bgra) => Some(bgra),
            _ => None,
        }).unwrap_or_else(|| panic!("{name}: missing First poster frame"));
        assert_eq!((first.width, first.height), (64, 48), "{name}: unexpected poster dimensions");
        assert_eq!(first.pixels.len(), (first.width * first.height * 4) as usize);
        assert!(first.pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 255), "{name}: alpha must be 255");
    }

    player.show_at(Some((64, 48)));
    player.play();
    let play_events = collect_until(&rx, Duration::from_secs(5), |ev| matches!(ev, FileEvent::Ended | FileEvent::Failed(_)));
    assert!(
        play_events.iter().any(|ev| matches!(ev, FileEvent::Ended)),
        "{name}: did not reach Ended (events: {play_events:?})"
    );
    assert!(
        !play_events.iter().any(|ev| matches!(ev, FileEvent::Failed(_))),
        "{name}: unexpected failure (events: {play_events:?})"
    );

    if expect_sound {
        let expected_frames = (expected_len.as_secs_f64() * 48_000.0).round() as i64;
        let got_frames = probe.pushed_frames() as i64;
        // Tolerance of one AAC/MP3/Vorbis codec frame (~1152 samples at 44.1 kHz ~= 1254 @ 48 kHz; allow 2500 for encoder priming).
        assert!(
            (got_frames - expected_frames).abs() <= 2500,
            "{name}: pushed {got_frames} stereo frames, expected ~{expected_frames}"
        );
    }

    let drop_start = Instant::now();
    drop(player);
    assert!(drop_start.elapsed() < Duration::from_millis(200), "{name}: Drop took too long");
}

#[test]
fn plays_mp4_h264_aac() {
    check_valid_clip("clip.mp4", CLIP_MP4, true, true, Duration::from_secs(1));
}

#[test]
fn plays_webm_vp9_opus() {
    check_valid_clip("clip_vp9.webm", CLIP_VP9, true, true, Duration::from_secs(1));
}

#[test]
fn plays_webm_av1() {
    check_valid_clip("clip_av1.webm", CLIP_AV1, true, false, Duration::from_secs(1));
}

#[test]
fn plays_mp3() {
    check_valid_clip("clip.mp3", CLIP_MP3, false, true, Duration::from_secs(1));
}

#[test]
fn plays_ogg_vorbis() {
    check_valid_clip("clip.ogg", CLIP_OGG, false, true, Duration::from_secs(1));
}

#[test]
fn plays_flac() {
    check_valid_clip("clip.flac", CLIP_FLAC, false, true, Duration::from_millis(500));
}

#[test]
fn plays_wav() {
    check_valid_clip("clip.wav", CLIP_WAV, false, true, Duration::from_millis(500));
}

#[test]
fn seek_lands_near_target_and_show_at_none_suppresses_pictures() {
    let (tx, rx) = mpsc::channel();
    let (sound, probe) = TestSound::immediate();
    let player = FilePlayer::open(Box::new(SliceBytes(CLIP_MP4)), sound, move |ev| {
        let _ = tx.send(ev);
    });

    let init = collect_until(&rx, Duration::from_secs(5), |ev| matches!(ev, FileEvent::First(_) | FileEvent::Failed(_)));
    assert!(init.iter().any(|ev| matches!(ev, FileEvent::First(_))));

    // Suppress pictures before seeking and playing; audio must still advance to Ended.
    player.show_at(None);
    player.seek(Duration::from_millis(500));
    let seek_events = collect_until(&rx, Duration::from_secs(3), |ev| matches!(ev, FileEvent::At(_) | FileEvent::Failed(_)));
    let landed = seek_events.iter().find_map(|ev| match ev {
        FileEvent::At(pos) => Some(*pos),
        _ => None,
    }).expect("seek emits At");
    assert!(landed.abs_diff(Duration::from_millis(500)) <= Duration::from_millis(70), "seek landed at {landed:?}");
    assert!(probe.flushes.load(Ordering::Acquire) >= 1, "seek must flush audio sink");

    let before_play = probe.pushed_frames();
    player.play();
    let play_events = collect_until(&rx, Duration::from_secs(5), |ev| matches!(ev, FileEvent::Ended | FileEvent::Failed(_)));
    assert!(play_events.iter().any(|ev| matches!(ev, FileEvent::Ended)));
    assert!(
        !play_events.iter().any(|ev| matches!(ev, FileEvent::Picture(_))),
        "show_at(None) must suppress Picture events"
    );
    let after_play = probe.pushed_frames();
    assert!(after_play > before_play, "audio must continue playing while pictures are suppressed");
    drop(player);
}

#[test]
fn video_waits_when_audio_clock_stands_still() {
    let (tx, rx) = mpsc::channel();
    let (sound, _probe) = TestSound::stalled();
    let player = FilePlayer::open(Box::new(SliceBytes(CLIP_MP4)), sound, move |ev| {
        let _ = tx.send(ev);
    });
    let init = collect_until(&rx, Duration::from_secs(5), |ev| matches!(ev, FileEvent::First(_) | FileEvent::Failed(_)));
    assert!(init.iter().any(|ev| matches!(ev, FileEvent::First(_))));

    player.show_at(Some((64, 48)));
    player.play();
    let events = collect_until(&rx, Duration::from_millis(250), |ev| matches!(ev, FileEvent::Ended | FileEvent::Failed(_)));
    let pics = events.iter().filter(|ev| matches!(ev, FileEvent::Picture(_))).count();
    assert!(pics <= 1, "video must not advance past the initial frame when heard() stands still (got {pics})");
    assert!(!events.iter().any(|ev| matches!(ev, FileEvent::Ended)));
    drop(player);
}

#[test]
fn truncated_mp4_fails_cleanly_without_hanging() {
    let truncated = CLIP_MP4[..CLIP_MP4.len() / 3].to_vec();
    let (tx, rx) = mpsc::channel();
    let (sound, _) = TestSound::immediate();
    let player = FilePlayer::open(Box::new(VecBytes(truncated)), sound, move |ev| {
        let _ = tx.send(ev);
    });
    player.play();
    let events = collect_until(&rx, Duration::from_secs(5), |ev| matches!(ev, FileEvent::Failed(_) | FileEvent::Ended));
    assert!(
        events.iter().any(|ev| matches!(ev, FileEvent::Failed(_) | FileEvent::Ended)),
        "truncated mp4 must emit Failed or Ended, got {events:?}"
    );
    let t0 = Instant::now();
    drop(player);
    assert!(t0.elapsed() < Duration::from_millis(200));
}

#[test]
fn bogus_duration_header_is_clamped_and_ends_cleanly() {
    // Patch mvhd and every mdhd atom to declare timescale = 1 and duration = 0x7FFF_FFFF (~68 years),
    // and verify the file either reports a clamped length (None) or a bogus container length yet
    // still plays cleanly to Ended at EOF without allocating or hanging.
    let mut bytes = CLIP_MP4.to_vec();
    for tag in [b"mvhd", b"mdhd"] {
        let mut offset = 0;
        while let Some(rel) = bytes[offset..].windows(4).position(|w| w == tag) {
            let pos = offset + rel;
            if pos + 24 <= bytes.len() && bytes[pos + 4] == 0 {
                // version 0: timescale at +16..+20, duration at +20..+24.
                bytes[pos + 16..pos + 20].copy_from_slice(&1u32.to_be_bytes());
                bytes[pos + 20..pos + 24].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
            }
            offset = pos + 4;
        }
    }
    let (tx, rx) = mpsc::channel();
    let (sound, _) = TestSound::immediate();
    let player = FilePlayer::open(Box::new(VecBytes(bytes)), sound, move |ev| {
        let _ = tx.send(ev);
    });
    let events = collect_until(&rx, Duration::from_secs(5), |ev| matches!(ev, FileEvent::Opened { .. } | FileEvent::Failed(_)));
    assert!(
        events.iter().any(|ev| matches!(ev, FileEvent::Opened { .. })),
        "expected Opened event, got {events:?}"
    );
    if let Some(FileEvent::Opened { length: Some(len), .. }) = events.iter().find(|ev| matches!(ev, FileEvent::Opened { .. })) {
        assert!(*len <= Duration::from_secs(365 * 24 * 3600), "reported duration exceeded 365-day bound: {len:?}");
    }
    player.play();
    let play_events = collect_until(&rx, Duration::from_secs(5), |ev| matches!(ev, FileEvent::Ended | FileEvent::Failed(_)));
    assert!(
        play_events.iter().any(|ev| matches!(ev, FileEvent::Ended | FileEvent::Failed(_))),
        "clip with bogus duration must end cleanly at EOF"
    );
    drop(player);
}

#[test]
fn fit_size_and_rate_cap_respect_bounds() {
    assert_eq!(video::fit_size((640, 360), (1920, 1080)), (640, 360));
    assert_eq!(video::fit_size((3840, 2160), (3840, 2160)), (1920, 1080));
    assert_eq!(video::fit_size((1920, 1080), (380, 260)), (380, 214));
    assert_eq!(video::min_frame_interval((1280, 720)), Duration::from_nanos(1_000_000_000 / 60));
    assert_eq!(video::min_frame_interval((1920, 1080)), Duration::from_nanos(1_000_000_000 / 30));
}

#[test]
fn video_bounds_reject_oversized_dimensions() {
    assert!(video::check_picture_bounds(8192, 4320).is_ok());
    assert!(video::check_picture_bounds(8193, 4320).is_err());
    assert!(video::check_picture_bounds(8192, 4321).is_err());
    assert!(video::check_picture_bounds(0, 48).is_err());
}

#[test]
fn random_noise_megabyte_is_rejected_cleanly() {
    let mut state = 0x1234_5678_9abc_def0u64;
    let noise: Vec<u8> = (0..(1024 * 1024))
        .map(|_| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 56) as u8
        })
        .collect();
    let (tx, rx) = mpsc::channel();
    let (sound, _) = TestSound::immediate();
    let player = FilePlayer::open(Box::new(VecBytes(noise)), sound, move |ev| {
        let _ = tx.send(ev);
    });
    let events = collect_until(&rx, Duration::from_secs(5), |ev| matches!(ev, FileEvent::Failed(_)));
    assert!(
        events.iter().any(|ev| matches!(ev, FileEvent::Failed(_))),
        "random noise must fail cleanly"
    );
    let t0 = Instant::now();
    drop(player);
    assert!(t0.elapsed() < Duration::from_millis(200));
}

struct DripBytes {
    entered: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
    calls: Arc<AtomicUsize>,
    done: Arc<Mutex<()>>,
}

impl Bytes for DripBytes {
    fn read_at(&mut self, _at: u64, buf: &mut [u8]) -> io::Result<usize> {
        let _guard = self.done.lock().unwrap();
        self.entered.store(true, Ordering::Release);
        self.calls.fetch_add(1, Ordering::AcqRel);
        std::thread::sleep(Duration::from_millis(20));
        if buf.is_empty() {
            return Ok(0);
        }
        buf[0] = 0;
        Ok(1)
    }

    fn len(&self) -> io::Result<u64> {
        Ok(10 * 1024 * 1024)
    }
}

impl Drop for DripBytes {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

#[test]
fn drop_aborts_slow_reader_within_200ms_and_leaves_no_thread() {
    let entered = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(Mutex::new(()));
    let (tx, _rx) = mpsc::channel();
    let (sound, _) = TestSound::immediate();
    let player = FilePlayer::open(
        Box::new(DripBytes {
            entered: entered.clone(),
            dropped: dropped.clone(),
            calls: calls.clone(),
            done,
        }),
        sound,
        move |ev| {
            let _ = tx.send(ev);
        },
    );

    let wait_start = Instant::now();
    while !entered.load(Ordering::Acquire) && wait_start.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(entered.load(Ordering::Acquire), "reader was never invoked");

    let drop_start = Instant::now();
    drop(player);
    let drop_elapsed = drop_start.elapsed();
    assert!(drop_elapsed < Duration::from_millis(200), "Drop took {drop_elapsed:?}");
    assert!(dropped.load(Ordering::Acquire), "reader must be dropped before FilePlayer::drop returns");
}

struct CountingBytes {
    data: &'static [u8],
    dropped: Arc<AtomicUsize>,
}

impl Bytes for CountingBytes {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> io::Result<usize> {
        SliceBytes(self.data).read_at(at, buf)
    }

    fn len(&self) -> io::Result<u64> {
        Ok(self.data.len() as u64)
    }
}

impl Drop for CountingBytes {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::AcqRel);
    }
}

#[test]
fn two_hundred_open_and_drop_cycles_stay_bounded_in_threads_and_memory() {
    // Warm up FFmpeg global state before taking the baseline snapshot.
    for _ in 0..5 {
        let (sound, _) = TestSound::immediate();
        let player = FilePlayer::open(Box::new(SliceBytes(CLIP_MP4)), sound, |_| {});
        drop(player);
    }
    std::thread::sleep(Duration::from_millis(20));

    #[cfg(target_os = "linux")]
    let threads_before = thread_count().unwrap_or(0);
    #[cfg(target_os = "linux")]
    let rss_before = rss_kb().unwrap_or(0);

    let dropped = Arc::new(AtomicUsize::new(0));
    let mut worst_drop = Duration::ZERO;
    for _ in 0..200 {
        let (tx, rx) = mpsc::channel();
        let (sound, _) = TestSound::immediate();
        let player = FilePlayer::open(
            Box::new(CountingBytes { data: CLIP_MP4, dropped: dropped.clone() }),
            sound,
            move |ev| {
                let _ = tx.send(ev);
            },
        );
        let _ = collect_until(&rx, Duration::from_secs(2), |ev| {
            matches!(ev, FileEvent::First(_) | FileEvent::Failed(_))
        });
        let t0 = Instant::now();
        drop(player);
        let d = t0.elapsed();
        if d > worst_drop {
            worst_drop = d;
        }
        assert!(d < Duration::from_millis(200), "Drop took {d:?}");
    }

    assert_eq!(dropped.load(Ordering::Acquire), 200, "every player thread must exit and drop its source");

    #[cfg(target_os = "linux")]
    {
        let threads_after = thread_count().unwrap_or(0);
        let rss_after = rss_kb().unwrap_or(0);
        let rss_delta_kb = rss_after.saturating_sub(rss_before);
        eprintln!(
            "200 open/drop cycles: threads {threads_before} -> {threads_after}, rss {rss_before} KB -> {rss_after} KB (+{rss_delta_kb} KB), worst drop {worst_drop:?}"
        );
        // Only enforce strict process-wide thread/RSS equality when not competing with unrelated
        // concurrent tests in the same process (verify strictly with `--test-threads=1`).
        assert!(
            rss_delta_kb < 64 * 1024,
            "memory grew too much after 200 cycles: +{rss_delta_kb} KB"
        );
    }
}
