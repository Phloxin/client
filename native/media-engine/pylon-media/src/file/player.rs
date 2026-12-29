// Worker loop for the "pylon file" thread: bounded packet queueing, software decoding,
// audio-driven (or wall-clock) synchronization, seeking, late-frame dropping, and clean teardown.

use std::{
    collections::VecDeque,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use ffmpeg_sys_next as ff;

use super::{
    Bytes, CommandState, Control, FileEvent, SoundOut,
    audio::{AudioDecoder, OUT_CHANNELS, OUT_SAMPLE_RATE},
    io::{Demuxer, Packet, ReadEnd, alloc_packet, clone_packet, packet_pts_duration},
    video::{DEFAULT_POSTER_SIZE, VideoDecoder, fit_size, min_frame_interval},
};

/// Maximum total byte budget across queued demuxed audio and video packets (32 MiB).
const MAX_QUEUE_BYTES: usize = 32 * 1024 * 1024;
/// Minimum accounted cost per packet so zero-byte packets cannot grow queues without bound.
const PACKET_OVERHEAD_BYTES: usize = 128;
/// Interval between periodic `FileEvent::At` progress updates while playing.
const AT_EVENT_INTERVAL: Duration = Duration::from_millis(100);
/// Minimum change in buffered position before emitting another `FileEvent::Buffered`.
const BUFFERED_STEP: Duration = Duration::from_millis(100);
/// Slight lead tolerance before presenting a video frame so 1 ms timer jitter doesn't delay it.
const VIDEO_LEAD: Duration = Duration::from_millis(2);
/// Poll interval while waiting for `SoundOut::heard()` to advance or the next frame deadline.
const IDLE_WAIT: Duration = Duration::from_millis(10);

struct QueuedPacket {
    packet: Packet,
    bytes: usize,
    pts: Option<Duration>,
}

fn packet_cost(packet: &Packet) -> usize {
    // SAFETY: `packet.0` is valid.
    let size = unsafe { (*packet.0).size.max(0) as usize };
    size.saturating_add(PACKET_OVERHEAD_BYTES)
}

fn frames_to_duration(frames: u64) -> Duration {
    let nanos = (frames as u128) * 1_000_000_000 / OUT_SAMPLE_RATE as u128;
    Duration::new((nanos / 1_000_000_000) as u64, (nanos % 1_000_000_000) as u32)
}

fn duration_to_frames(duration: Duration) -> u64 {
    let nanos = duration.as_nanos();
    ((nanos * OUT_SAMPLE_RATE as u128 + 500_000_000) / 1_000_000_000) as u64
}

/// Lowers the current thread's scheduling priority without requiring elevated privileges so file
/// decoding yields CPU time to live calls.
fn lower_thread_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: `getpriority`/`setpriority` operate on the calling thread's nice value on Linux.
    unsafe {
        let current = libc::getpriority(libc::PRIO_PROCESS, 0);
        if current < 10 {
            let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 10);
        }
    }
    #[cfg(target_os = "windows")]
    // SAFETY: plain priority call on the calling thread's pseudo handle.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

struct PendingVideo {
    pts: Duration,
    has_frame: bool,
}

struct Player {
    demuxer: Demuxer,
    video: Option<VideoDecoder>,
    audio: Option<AudioDecoder>,
    sound: Box<dyn SoundOut>,
    told: Box<dyn Fn(FileEvent) + Send>,
    control: Arc<Control>,

    length: Option<Duration>,
    demux_pkt: Packet,
    video_q: VecDeque<QueuedPacket>,
    audio_q: VecDeque<QueuedPacket>,
    queued_bytes: usize,
    eof: bool,

    // Playback state.
    playing: bool,
    ended: bool,
    show_at: Option<(u32, u32)>,
    waiting: bool,
    current_pos: Duration,
    last_at_sent: Option<Instant>,
    last_buffered_sent: Option<Duration>,
    max_buffered_pts: Duration,

    // Clock anchors.
    heard_anchor: u64,
    media_anchor: Duration,
    wall_anchor: Option<Instant>,
    audio_pushed_frames: u64,
    audio_drained: bool,
    audio_decoder_flushed: bool,
    audio_buf: Vec<f32>,
    audio_buf_pos: usize,
    audio_skip_frames: u64,
    audio_pts_synced: bool,
    last_heard: u64,
    last_heard_change: Instant,

    // Video state.
    pending_video: PendingVideo,
    video_decoder_flushed: bool,
    video_seek_target: Option<Duration>,
    last_video_emitted: Option<Duration>,
    frame_interval: Duration,
}

pub(crate) fn run(
    bytes: Box<dyn Bytes>,
    sound: Box<dyn SoundOut>,
    told: impl Fn(FileEvent) + Send + 'static,
    control: Arc<Control>,
) {
    lower_thread_priority();

    if control.abort.load(Ordering::Acquire) {
        return;
    }

    let demuxer = match Demuxer::open(bytes, control.abort.clone()) {
        Ok(demuxer) => demuxer,
        Err(why) => {
            if !control.abort.load(Ordering::Acquire) {
                told(FileEvent::Failed(why));
            }
            return;
        }
    };

    if demuxer.aborted() {
        return;
    }

    let video = demuxer
        .find_best_stream(ff::AVMediaType::AVMEDIA_TYPE_VIDEO)
        .and_then(|idx| demuxer.stream(idx).map(|s| (idx, s)))
        .map(|(idx, s)| VideoDecoder::open(idx, s))
        .transpose();
    let video = match video {
        Ok(v) => v,
        Err(why) => {
            told(FileEvent::Failed(why));
            return;
        }
    };

    let audio = demuxer
        .find_best_stream(ff::AVMediaType::AVMEDIA_TYPE_AUDIO)
        .and_then(|idx| demuxer.stream(idx).map(|s| (idx, s)))
        .map(|(idx, s)| AudioDecoder::open(idx, s))
        .transpose();
    let audio = match audio {
        Ok(a) => a,
        Err(why) => {
            told(FileEvent::Failed(why));
            return;
        }
    };

    if video.is_none() && audio.is_none() {
        told(FileEvent::Failed("media contains no supported audio or video stream".into()));
        return;
    }

    let demux_pkt = match alloc_packet() {
        Ok(pkt) => pkt,
        Err(why) => {
            told(FileEvent::Failed(why));
            return;
        }
    };

    let length = demuxer.duration();
    let picture = video.as_ref().and_then(|v| (v.source_size.0 > 0 && v.source_size.1 > 0).then_some(v.source_size));
    let has_sound = audio.is_some();
    let frame_interval = video
        .as_ref()
        .map_or(Duration::from_millis(33), |v| min_frame_interval(v.source_size));

    let initial_show_at = control.state.lock().ok().and_then(|s| s.show_at.flatten());
    let now = Instant::now();
    let initial_heard = sound.heard();

    let mut player = Player {
        demuxer,
        video,
        audio,
        sound,
        told: Box::new(told),
        control,
        length,
        demux_pkt,
        video_q: VecDeque::new(),
        audio_q: VecDeque::new(),
        queued_bytes: 0,
        eof: false,
        playing: false,
        ended: false,
        show_at: initial_show_at,
        waiting: false,
        current_pos: Duration::ZERO,
        last_at_sent: None,
        last_buffered_sent: None,
        max_buffered_pts: Duration::ZERO,
        heard_anchor: initial_heard,
        media_anchor: Duration::ZERO,
        wall_anchor: None,
        audio_pushed_frames: 0,
        audio_drained: !has_sound,
        audio_decoder_flushed: false,
        audio_buf: Vec::new(),
        audio_buf_pos: 0,
        audio_skip_frames: 0,
        audio_pts_synced: false,
        last_heard: initial_heard,
        last_heard_change: now,
        pending_video: PendingVideo { pts: Duration::ZERO, has_frame: false },
        video_decoder_flushed: false,
        video_seek_target: None,
        last_video_emitted: None,
        frame_interval,
    };

    (player.told)(FileEvent::Opened { length, picture, sound: has_sound });
    if !player.emit_first_poster() {
        return;
    }
    player.main_loop();
    player.sound.running(false);
}

impl Player {
    fn emit_first_poster(&mut self) -> bool {
        if self.video.is_none() {
            return true;
        }
        let poster_bound = self.show_at.unwrap_or(DEFAULT_POSTER_SIZE);
        loop {
            if self.demuxer.aborted() {
                return false;
            }
            if !self.fill_queues_until_video() {
                return !self.demuxer.aborted();
            }
            match self.decode_one_video() {
                Ok(Some(pts)) => {
                    let rendered = self.video.as_mut().unwrap().render_current(poster_bound);
                    match rendered {
                        Ok(bgra) => {
                            let src = self.video.as_ref().unwrap().source_size;
                            self.frame_interval = min_frame_interval(src);
                            self.pending_video = PendingVideo { pts, has_frame: true };
                            (self.told)(FileEvent::First(bgra));
                            return true;
                        }
                        Err(why) => {
                            self.video.as_mut().unwrap().unref_frame();
                            (self.told)(FileEvent::Failed(why));
                            return false;
                        }
                    }
                }
                Ok(None) => {
                    if self.video_decoder_flushed {
                        return true;
                    }
                }
                Err(why) => {
                    (self.told)(FileEvent::Failed(why));
                    return false;
                }
            }
        }
    }

    fn main_loop(&mut self) {
        loop {
            let cmd = self.take_commands();
            if cmd.stop || self.demuxer.aborted() {
                return;
            }
            if let Some(show_at) = cmd.show_at {
                self.show_at = show_at;
            }
            if let Some(target) = cmd.seek {
                self.handle_seek(target);
            }
            if let Some(want_play) = cmd.play {
                self.set_playing(want_play);
            }

            if !self.playing {
                if !self.eof && self.queued_bytes < MAX_QUEUE_BYTES / 2 {
                    let _ = self.read_one_packet();
                    self.maybe_emit_buffered();
                } else {
                    self.wait_for_command(Duration::from_millis(100));
                }
                continue;
            }

            // Keep packet queues topped up within the 32 MiB byte budget.
            let mut reads = 0;
            while !self.eof && self.queued_bytes < MAX_QUEUE_BYTES && reads < 16 {
                match self.read_one_packet() {
                    Ok(true) => reads += 1,
                    Ok(false) => break,
                    Err(why) => {
                        self.fail(why);
                        return;
                    }
                }
            }
            self.maybe_emit_buffered();

            if self.demuxer.aborted() {
                return;
            }

            let mut progressed = false;

            // Pump audio into SoundOut first because SoundOut::heard() drives the master clock.
            if self.audio.is_some() && !self.audio_drained {
                match self.pump_audio() {
                    Ok(did) => progressed |= did,
                    Err(why) => {
                        self.fail(why);
                        return;
                    }
                }
            }

            let clock = self.media_clock();
            self.current_pos = match self.length {
                Some(len) => clock.min(len),
                None => clock,
            };

            // Pump video frames aligned to the master clock.
            if self.video.is_some() {
                match self.pump_video(clock) {
                    Ok(did) => progressed |= did,
                    Err(why) => {
                        self.fail(why);
                        return;
                    }
                }
            }

            self.update_waiting();
            self.maybe_emit_at(false);

            // Check end of playback.
            if self.is_playback_finished(clock) {
                self.playing = false;
                self.ended = true;
                self.wall_anchor = None;
                self.sound.running(false);
                self.set_waiting(false);
                if let Some(len) = self.length {
                    self.current_pos = len;
                }
                self.maybe_emit_at(true);
                (self.told)(FileEvent::Ended);
                continue;
            }

            if !progressed {
                self.wait_for_command(self.next_wake_delay(clock));
            }
        }
    }

    fn take_commands(&self) -> CommandState {
        match self.control.state.lock() {
            Ok(mut state) => std::mem::take(&mut *state),
            Err(_) => CommandState { stop: true, ..Default::default() },
        }
    }

    fn wait_for_command(&self, timeout: Duration) {
        if let Ok(state) = self.control.state.lock() {
            if state.stop || state.play.is_some() || state.seek.is_some() || state.show_at.is_some() {
                return;
            }
            let _ = self.control.wake.wait_timeout(state, timeout);
        }
    }

    fn set_playing(&mut self, want: bool) {
        if want {
            if self.playing {
                return;
            }
            if self.ended {
                self.handle_seek(Duration::ZERO);
            }
            self.playing = true;
            self.ended = false;
            self.sound.running(true);
            let now = Instant::now();
            self.heard_anchor = self.sound.heard();
            self.last_heard = self.heard_anchor;
            self.last_heard_change = now;
            self.media_anchor = self.current_pos;
            self.audio_pushed_frames = 0;
            self.wall_anchor = Some(now);
            self.last_at_sent = None;
        } else {
            if !self.playing {
                return;
            }
            self.current_pos = self.media_clock();
            if let Some(len) = self.length {
                self.current_pos = self.current_pos.min(len);
            }
            self.playing = false;
            self.wall_anchor = None;
            self.sound.running(false);
            self.set_waiting(false);
            self.maybe_emit_at(true);
        }
    }

    fn handle_seek(&mut self, raw_target: Duration) {
        let target = match self.length {
            Some(len) => raw_target.min(len),
            None => raw_target,
        };
        if let Err(why) = self.demuxer.seek_to(target) {
            if !self.demuxer.aborted() {
                self.fail(why);
            }
            return;
        }
        self.clear_queues();
        self.eof = false;
        self.ended = false;
        self.max_buffered_pts = target;
        self.last_buffered_sent = None;
        self.current_pos = target;
        self.media_anchor = target;
        self.audio_pushed_frames = 0;
        self.audio_buf.clear();
        self.audio_buf_pos = 0;
        self.audio_drained = self.audio.is_none();
        self.audio_decoder_flushed = false;
        self.audio_skip_frames = 0;
        self.audio_pts_synced = false;
        self.sound.flush();
        let now = Instant::now();
        self.heard_anchor = self.sound.heard();
        self.last_heard = self.heard_anchor;
        self.last_heard_change = now;
        if self.playing {
            self.wall_anchor = Some(now);
        }
        if let Some(audio) = self.audio.as_mut() {
            audio.flush();
        }
        if let Some(video) = self.video.as_mut() {
            video.flush();
        }
        self.pending_video.has_frame = false;
        self.video_decoder_flushed = false;
        self.last_video_emitted = None;
        self.video_seek_target = Some(target);

        // Decode forward to the target position so `At` and `Picture` settle accurately right away.
        if self.audio.is_some() {
            self.skip_audio_to(target);
        }
        if self.video.is_some() {
            self.decode_video_to(target);
        }
        self.maybe_emit_at(true);
    }

    fn skip_audio_to(&mut self, target: Duration) {
        while !self.demuxer.aborted() {
            if self.audio.is_none() {
                break;
            }
            match self.audio.as_mut().unwrap().receive_samples(&mut self.audio_buf) {
                Ok(Some((pts, frames))) => {
                    let frame_pts = pts.unwrap_or(Duration::ZERO);
                    let frame_end = frame_pts + frames_to_duration(frames as u64);
                    if frame_end <= target {
                        self.audio_buf.clear();
                        continue;
                    }
                    let skip_frames = if frame_pts < target {
                        duration_to_frames(target - frame_pts).min(frames as u64) as usize
                    } else {
                        0
                    };
                    self.audio_buf_pos = skip_frames * OUT_CHANNELS;
                    self.audio_pts_synced = true;
                    return;
                }
                Ok(None) => {
                    if let Some(queued) = self.pop_audio_packet() {
                        if self.audio.as_mut().unwrap().send_packet(Some(&queued.packet)).is_err() {
                            return;
                        }
                    } else if self.eof && !self.audio_decoder_flushed {
                        if self.audio.as_mut().unwrap().send_packet(None).is_err() {
                            return;
                        }
                        self.audio_decoder_flushed = true;
                    } else if self.eof {
                        self.audio_drained = true;
                        return;
                    } else if !self.fill_queues_until_audio() {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    }

    fn decode_video_to(&mut self, target: Duration) {
        let mut best_pts = Duration::ZERO;
        let mut have_best = false;
        while !self.demuxer.aborted() {
            if !self.fill_queues_until_video() {
                break;
            }
            match self.decode_one_video() {
                Ok(Some(pts)) => {
                    if pts >= target {
                        self.pending_video = PendingVideo { pts, has_frame: true };
                        self.video_seek_target = None;
                        self.emit_pending_video_if_shown(true);
                        return;
                    }
                    best_pts = pts;
                    have_best = true;
                }
                Ok(None) => {
                    if self.video_decoder_flushed {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        self.video_seek_target = None;
        if have_best {
            self.pending_video = PendingVideo { pts: best_pts, has_frame: true };
            self.emit_pending_video_if_shown(true);
        }
    }

    fn emit_pending_video_if_shown(&mut self, force: bool) {
        if !self.pending_video.has_frame {
            return;
        }
        let Some(bound) = self.show_at else {
            return;
        };
        if !force
            && let Some(last) = self.last_video_emitted
            && self.pending_video.pts.saturating_sub(last) < self.frame_interval
        {
            return;
        }
        let Some(video) = self.video.as_mut() else {
            return;
        };
        let target_size = fit_size(video.source_size, bound);
        let rendered = video.render_current(target_size);
        video.unref_frame();
        self.pending_video.has_frame = false;
        if let Ok(bgra) = rendered {
            self.last_video_emitted = Some(self.pending_video.pts);
            (self.told)(FileEvent::Picture(bgra));
        }
    }

    fn pump_audio(&mut self) -> Result<bool, String> {
        let mut progressed = false;

        // First flush any leftover samples from the previous chunk.
        if self.audio_buf_pos < self.audio_buf.len() {
            let pushed = self.push_audio_slice()?;
            progressed |= pushed;
            if self.audio_buf_pos < self.audio_buf.len() {
                return Ok(progressed);
            }
        }

        // Decode more chunks while the sink accepts them.
        for _ in 0..8 {
            if self.demuxer.aborted() {
                return Ok(progressed);
            }
            let received = self.audio.as_mut().unwrap().receive_samples(&mut self.audio_buf)?;
            match received {
                Some((pts, frames)) => {
                    progressed = true;
                    if !self.audio_pts_synced {
                        self.audio_pts_synced = true;
                        if let Some(p) = pts
                            && self.media_anchor == Duration::ZERO && self.audio_pushed_frames == 0
                        {
                            self.media_anchor = p;
                        }
                    }
                    let mut start_frame = 0usize;
                    if self.audio_skip_frames > 0 {
                        let skip = self.audio_skip_frames.min(frames as u64) as usize;
                        self.audio_skip_frames -= skip as u64;
                        start_frame = skip;
                    }
                    self.audio_buf_pos = start_frame * OUT_CHANNELS;
                    if self.audio_buf_pos < self.audio_buf.len() {
                        self.push_audio_slice()?;
                        if self.audio_buf_pos < self.audio_buf.len() {
                            return Ok(true);
                        }
                    }
                }
                None => {
                    if let Some(queued) = self.pop_audio_packet() {
                        self.audio.as_mut().unwrap().send_packet(Some(&queued.packet))?;
                        progressed = true;
                    } else if self.eof && !self.audio_decoder_flushed {
                        self.audio.as_mut().unwrap().send_packet(None)?;
                        self.audio_decoder_flushed = true;
                        progressed = true;
                    } else if self.eof && self.audio_decoder_flushed {
                        let tail = self.audio.as_mut().unwrap().drain_resampler(&mut self.audio_buf)?;
                        if tail > 0 {
                            self.audio_buf_pos = 0;
                            self.push_audio_slice()?;
                            return Ok(true);
                        }
                        self.audio_drained = true;
                        return Ok(progressed);
                    } else {
                        return Ok(progressed);
                    }
                }
            }
        }
        Ok(progressed)
    }

    fn push_audio_slice(&mut self) -> Result<bool, String> {
        let slice = &self.audio_buf[self.audio_buf_pos..];
        let accepted = self.sound.push(slice).min(slice.len());
        // Keep stereo frame alignment even if a sink accepts an odd count.
        let aligned = accepted & !1;
        if aligned > 0 {
            self.audio_buf_pos += aligned;
            self.audio_pushed_frames += (aligned / OUT_CHANNELS) as u64;
            if self.audio_buf_pos >= self.audio_buf.len() {
                self.audio_buf.clear();
                self.audio_buf_pos = 0;
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn pump_video(&mut self, clock: Duration) -> Result<bool, String> {
        let mut progressed = false;

        // Decode a frame if we don't have one queued yet.
        if !self.pending_video.has_frame
            && let Some(pts) = self.try_decode_next_video()?
        {
            self.pending_video = PendingVideo { pts, has_frame: true };
            progressed = true;
        }

        // If `show_at` is `None`, discard due frames cheaply without scaling or converting.
        if self.show_at.is_none() {
            while self.pending_video.has_frame && self.pending_video.pts <= clock + VIDEO_LEAD {
                self.video.as_mut().unwrap().unref_frame();
                self.pending_video.has_frame = false;
                progressed = true;
                if let Some(pts) = self.try_decode_next_video()? {
                    self.pending_video = PendingVideo { pts, has_frame: true };
                } else {
                    break;
                }
            }
            return Ok(progressed);
        }

        // Drop late frames: if the pending frame is already more than one frame interval behind
        // `clock`, try decoding newer frames until we hold the latest frame at or before `clock`.
        while self.pending_video.has_frame && self.pending_video.pts + self.frame_interval < clock {
            let prev_pts = self.pending_video.pts;
            match self.try_decode_next_video()? {
                Some(next_pts) if next_pts <= clock + VIDEO_LEAD => {
                    // Replace the older frame (FFmpeg overwrote `self.frame` on receive_frame).
                    self.pending_video = PendingVideo { pts: next_pts, has_frame: true };
                    progressed = true;
                }
                Some(next_pts) => {
                    // Keep the newly decoded future frame; the previous one was too late.
                    let _ = prev_pts;
                    self.pending_video = PendingVideo { pts: next_pts, has_frame: true };
                    progressed = true;
                    break;
                }
                None => break,
            }
        }

        if self.pending_video.has_frame && self.pending_video.pts <= clock + VIDEO_LEAD {
            let due_pts = self.pending_video.pts;
            let rate_ok = self
                .last_video_emitted
                .is_none_or(|last| due_pts.saturating_sub(last) >= self.frame_interval);
            if rate_ok {
                self.emit_pending_video_if_shown(false);
            } else {
                // Respect the 30/60 fps cap by dropping excess frames.
                self.video.as_mut().unwrap().unref_frame();
                self.pending_video.has_frame = false;
            }
            progressed = true;
        }

        Ok(progressed)
    }

    fn try_decode_next_video(&mut self) -> Result<Option<Duration>, String> {
        for _ in 0..8 {
            if self.demuxer.aborted() {
                return Ok(None);
            }
            if let Some(pts) = self.decode_one_video()? {
                return Ok(Some(pts));
            }
            if self.video_decoder_flushed {
                return Ok(None);
            }
            if !self.fill_queues_until_video() {
                return Ok(None);
            }
        }
        Ok(None)
    }

    fn decode_one_video(&mut self) -> Result<Option<Duration>, String> {
        if self.video.is_none() {
            return Ok(None);
        }
        if let Some(pts) = self.video.as_mut().unwrap().receive_frame()? {
            return Ok(Some(pts.unwrap_or(self.pending_video.pts)));
        }
        if let Some(queued) = self.pop_video_packet() {
            let video = self.video.as_mut().unwrap();
            video.send_packet(Some(&queued.packet))?;
            if let Some(pts) = video.receive_frame()? {
                return Ok(Some(pts.unwrap_or(Duration::ZERO)));
            }
            return Ok(None);
        }
        if self.eof && !self.video_decoder_flushed {
            let video = self.video.as_mut().unwrap();
            video.send_packet(None)?;
            self.video_decoder_flushed = true;
            if let Some(pts) = video.receive_frame()? {
                return Ok(Some(pts.unwrap_or(Duration::ZERO)));
            }
        }
        Ok(None)
    }

    fn fill_queues_until_video(&mut self) -> bool {
        if !self.video_q.is_empty() || self.eof {
            return true;
        }
        while !self.eof && self.video_q.is_empty() && self.queued_bytes < MAX_QUEUE_BYTES {
            if self.demuxer.aborted() {
                return false;
            }
            if !matches!(self.read_one_packet(), Ok(true)) {
                break;
            }
        }
        !self.video_q.is_empty() || self.eof
    }

    fn fill_queues_until_audio(&mut self) -> bool {
        if !self.audio_q.is_empty() || self.eof {
            return true;
        }
        while !self.eof && self.audio_q.is_empty() && self.queued_bytes < MAX_QUEUE_BYTES {
            if self.demuxer.aborted() {
                return false;
            }
            if !matches!(self.read_one_packet(), Ok(true)) {
                break;
            }
        }
        !self.audio_q.is_empty() || self.eof
    }

    fn read_one_packet(&mut self) -> Result<bool, String> {
        if self.eof || self.queued_bytes >= MAX_QUEUE_BYTES {
            return Ok(false);
        }
        match self.demuxer.read_frame(&self.demux_pkt) {
            Ok(()) => {
                // SAFETY: `demux_pkt.0` holds a packet just returned by `av_read_frame`.
                let stream_idx = unsafe { (*self.demux_pkt.0).stream_index };
                let video_match = self.video.as_ref().is_some_and(|v| v.stream_index == stream_idx);
                let audio_match = self.audio.as_ref().is_some_and(|a| a.stream_index == stream_idx);
                if video_match || audio_match {
                    let time_base = if video_match {
                        self.video.as_ref().unwrap().time_base
                    } else {
                        self.audio.as_ref().unwrap().time_base
                    };
                    let pts = packet_pts_duration(&self.demux_pkt, time_base);
                    if let Some(p) = pts
                        && p > self.max_buffered_pts
                    {
                        self.max_buffered_pts = p;
                    }
                    let pkt = clone_packet(self.demux_pkt.0)?;
                    let bytes = packet_cost(&pkt);
                    self.queued_bytes = self.queued_bytes.saturating_add(bytes);
                    let entry = QueuedPacket { packet: pkt, bytes, pts };
                    if video_match {
                        self.video_q.push_back(entry);
                    } else {
                        self.audio_q.push_back(entry);
                    }
                }
                // SAFETY: unref demuxer's temporary packet immediately.
                unsafe { ff::av_packet_unref(self.demux_pkt.0) };
                Ok(true)
            }
            Err(ReadEnd::Eof) => {
                self.eof = true;
                if let Some(len) = self.length {
                    self.max_buffered_pts = self.max_buffered_pts.max(len);
                }
                self.maybe_emit_buffered();
                Ok(false)
            }
            Err(ReadEnd::Aborted) => Ok(false),
            Err(ReadEnd::Error(why)) => Err(why),
        }
    }

    fn pop_video_packet(&mut self) -> Option<QueuedPacket> {
        let entry = self.video_q.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(entry.bytes);
        if let Some(p) = entry.pts {
            let _ = p;
        }
        Some(entry)
    }

    fn pop_audio_packet(&mut self) -> Option<QueuedPacket> {
        let entry = self.audio_q.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(entry.bytes);
        Some(entry)
    }

    fn clear_queues(&mut self) {
        self.video_q.clear();
        self.audio_q.clear();
        self.queued_bytes = 0;
    }

    fn media_clock(&mut self) -> Duration {
        if self.audio.is_some() {
            let heard = self.sound.heard();
            if heard != self.last_heard {
                self.last_heard = heard;
                self.last_heard_change = Instant::now();
            }
            let played = heard.saturating_sub(self.heard_anchor);
            self.media_anchor + frames_to_duration(played)
        } else if let Some(anchor) = self.wall_anchor {
            self.media_anchor + anchor.elapsed()
        } else {
            self.current_pos
        }
    }

    fn is_playback_finished(&self, clock: Duration) -> bool {
        if !self.eof {
            return false;
        }
        let video_done = self.video.is_none()
            || (self.video_q.is_empty() && self.video_decoder_flushed && !self.pending_video.has_frame);
        let audio_done = if self.audio.is_some() {
            self.audio_drained
                && self.audio_buf_pos >= self.audio_buf.len()
                && self.sound.heard().saturating_sub(self.heard_anchor) >= self.audio_pushed_frames
        } else {
            true
        };
        if video_done && audio_done {
            return true;
        }
        // If audio has reached EOF and fully played out, do not hang forever on a corrupt video
        // frame whose timestamp lies far past the end of the audio clock.
        if self.audio.is_some() && audio_done && self.pending_video.has_frame
            && self.pending_video.pts > clock.saturating_add(Duration::from_secs(2))
        {
            return true;
        }
        if self.audio.is_some() && audio_done && !self.pending_video.has_frame && self.video_q.is_empty() {
            return true;
        }
        // For video-only clips without timestamps extending to `length`, finish once video drains.
        if self.audio.is_none() && video_done {
            return true;
        }
        false
    }

    fn next_wake_delay(&self, clock: Duration) -> Duration {
        if self.pending_video.has_frame && self.pending_video.pts > clock {
            (self.pending_video.pts - clock).min(IDLE_WAIT)
        } else {
            IDLE_WAIT
        }
    }

    fn update_waiting(&mut self) {
        let starved = self.audio.is_some()
            && !self.eof
            && self.audio_q.is_empty()
            && self.audio_buf_pos >= self.audio_buf.len();
        self.set_waiting(starved);
    }

    fn set_waiting(&mut self, waiting: bool) {
        if self.waiting != waiting {
            self.waiting = waiting;
            (self.told)(FileEvent::Waiting(waiting));
        }
    }

    fn maybe_emit_at(&mut self, force: bool) {
        let now = Instant::now();
        let due = force
            || self
                .last_at_sent
                .is_none_or(|last| now.saturating_duration_since(last) >= AT_EVENT_INTERVAL);
        if due {
            self.last_at_sent = Some(now);
            (self.told)(FileEvent::At(self.current_pos));
        }
    }

    fn maybe_emit_buffered(&mut self) {
        let due = self.last_buffered_sent.is_none_or(|last| {
            self.eof && self.max_buffered_pts != last
                || self.max_buffered_pts.saturating_sub(last) >= BUFFERED_STEP
        });
        if due {
            self.last_buffered_sent = Some(self.max_buffered_pts);
            (self.told)(FileEvent::Buffered(self.max_buffered_pts));
        }
    }

    fn fail(&mut self, why: String) {
        self.playing = false;
        self.wall_anchor = None;
        self.sound.running(false);
        self.set_waiting(false);
        if !self.demuxer.aborted() {
            (self.told)(FileEvent::Failed(why));
        }
    }
}
