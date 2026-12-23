// Divides the upload between a call's senders. The microphone, the share and the camera are on
// transports of their own, each with its own bandwidth estimator, and all of them leave through
// one uplink: left alone, a share takes what the camera needs. Pure: time and estimates come in,
// caps go out.
//
// Who gets what. Sound is reserved first. The camera has its least with both layers next, so that
// a share cannot starve it. The share has the rest up to the person's limit: at its least the
// camera already sends its full size, while a share gives up size and frames for want of bits. Only
// what the share may not use lifts the camera to its upper rates.
//
// What the uplink is. A transport's estimate is what that transport could send beside what the
// others send now. So the uplink holds one transport's estimate plus what the others are known to
// get through, which is their estimate but never more than their cap (above its cap a sender
// sends nothing). The largest such sum is taken. The plain sum of the estimates would count the
// same free room once for each transport, and the largest estimate alone would forget what the
// others send. The microphone has no estimator: its traffic is what its reservation says.
//
// No estimate. A sender that just went live gets a cautious start, and one whose estimate stopped
// coming (its path is being restarted) keeps what it had. Either is counted as getting its cap
// through, so its silence takes nothing from the others, and while one is silent the uplink is not
// taken to have grown.
//
// Senders chasing each other's caps. A cap keeps its sender's estimate down too, since an
// estimator only believes in about what it has sent, so a low estimate alone does not say the link
// is narrow. The uplink is taken to have shrunk only when
// some sender's estimate is under the lowest cap it had over the last few seconds and has not grown
// in them: under a cap it had time to grow into, only the link holds it down.
//
// Falling and rising. A shrunk uplink counts at once: until the caps follow, sound waits behind
// video in one queue. A grown one counts once it has held for 3 s, so an estimate's noise leaves
// the caps near its lower edge instead of moving them. While share and camera are both live it
// also rises by a bounded part a second, so that a share growing into room that is not there is
// noticed while the excess is small. An uncongested estimator may run up to half as much again as
// is sent, so two of them promise room that is not there again and again. A rise that ends in a
// fall is therefore taken back to where it began, not to the estimates of that moment, which
// overuse has pushed under what the link holds; and the uplink then stays a tenth under where it
// failed for a while.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub use pylon_voice_audio::Profile as MicProfile;

/// How often `Allocator::tick` is to be called.
pub const TICK_INTERVAL: Duration = Duration::from_millis(500);

/// The microphone's sound with its packets' overhead.
pub const MIC_SPEECH_BPS: u64 = 128_000;
pub const MIC_HIFI_BPS: u64 = 160_000;
/// A share's sound with its packets' overhead.
pub const SHARE_SOUND_BPS: u64 = 160_000;

/// The camera's small layer.
pub const CAMERA_SMALL_BPS: u64 = 300_000;
/// The least the large layer is worth sending at.
pub const CAMERA_LARGE_MIN_BPS: u64 = 800_000;
/// Both layers at their upper rates.
pub const CAMERA_MAX_BPS: u64 = 2_800_000;
/// The large layer is sent while at least this is left after sound.
pub const LARGE_LAYER_FROM_BPS: u64 = 1_500_000;
/// How long that must have been left before a shed large layer comes back.
pub const LARGE_LAYER_BACK_AFTER: Duration = Duration::from_secs(3);
/// A large layer shed again within this of coming back waits twice as long the next time: on a
/// link that hovers around the threshold each return costs viewers a change of size and the link
/// a key frame.
pub const LARGE_LAYER_RELAPSE: Duration = Duration::from_secs(60);
/// The longest it waits.
pub const LARGE_LAYER_BACK_AFTER_MAX: Duration = Duration::from_secs(48);
/// What the small layer keeps on a link too narrow for everything: 320x180 at 30 frames a second
/// with 0.030 bits a pixel, what the pipeline asks for an H264 picture of any size.
pub const CAMERA_SMALL_FLOOR_BPS: u64 = 52_000;

/// What keeps a share alive: the pipeline's smallest picture, 960x540, at 10 frames a second with
/// 0.030 bits a pixel is 155 520. The pipeline can go on to 6 frames a second, but below 10 a
/// moving pointer no longer reads as moving.
pub const SHARE_FLOOR_BPS: u64 = 160_000;
/// The most a share gets before its first estimate.
pub const SHARE_START_BPS: u64 = 5_000_000;

/// An estimate older than this is no longer one: three of the once-a-second reports are missing.
pub const ESTIMATE_STALE_AFTER: Duration = Duration::from_millis(3_500);
/// The uplink has grown once every measurement over this span says so.
pub const UPLINK_RISE_AFTER: Duration = Duration::from_secs(3);
/// A smaller growth than this percentage is left alone.
pub const UPLINK_RISE_MIN_PERCENT: u64 = 5;
/// The most the uplink rises by in a second while share and camera are both live, in percent:
/// cautiously at first, then faster once the rise has gone on uncongested.
pub const UPLINK_RISE_MAX_PERCENT: u64 = 10;
pub const UPLINK_RISE_FAST_PERCENT: u64 = 30;
pub const UPLINK_RISE_FAST_AFTER: Duration = Duration::from_secs(3);
/// A fall by this percentage or more soon after a rise is taken as the rise's doing, and the uplink
/// then stays at least this much under where it failed.
pub const FAILED_RISE_PERCENT: u64 = 10;
/// How long after a rise last went on a fall is still taken for its doing.
pub const RISE_BLAMED_FOR: Duration = Duration::from_secs(15);
/// The rise is only taken back while the link still carries this part of what it did before; with
/// less, the link itself has narrowed. Estimators fall by 15 % of what arrives.
pub const FAILED_RISE_LEAST_PERCENT: u64 = 70;
/// For how long the uplink stays under it, the first time; twice as long each time the next rise
/// fails too.
pub const FAILED_RISE_WAIT: Duration = Duration::from_secs(8);
pub const FAILED_RISE_WAIT_MAX: Duration = Duration::from_secs(15);
/// Extra headroom above a failed rise's level, as a percentage of the largest active sender cap,
/// that ends the hold early once sustained for `UPLINK_RISE_AFTER`.
pub const FAILED_RISE_EXIT_PERCENT: u64 = 60;
/// How long a sender has to grow into a raised cap before an estimate under it counts as the
/// link's doing.
pub const CAP_GROW_TIME: Duration = Duration::from_secs(5);
/// An estimate this much over its lowest of that time is still growing, so the link is not what
/// holds it under its cap.
pub const GROWING_PERCENT: u64 = 5;

/// One report of a send transport.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UplinkSample {
    pub at: Instant,
    /// `None` until the transport's estimator has one, and always for the microphone.
    pub estimate_bps: Option<u64>,
    /// What this transport actually put on the wire over the last report interval, when known.
    /// Used only to bound upward uplink measurements so a quiet sender does not inflate the
    /// uplink beyond what it actually sent.
    pub sent_bps: Option<u64>,
    /// Neither this nor `loss` changes the division: a transport's estimator has already lowered
    /// its estimate for both, and the microphone's packets wait in the same queue as theirs.
    pub rtt_ms: Option<u32>,
    pub loss: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sender {
    Mic,
    Share,
    Camera,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShareState {
    pub sound: bool,
    /// The person's own limit for the picture.
    pub limit_bps: u64,
}

/// Who sends now. A paused share or camera is not live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Senders {
    pub mic: MicProfile,
    pub share: Option<ShareState>,
    pub camera: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Caps {
    /// `None` while no share is live. Without its sound.
    pub share_video_bps: Option<u64>,
    /// `None` while no camera is live.
    pub camera_small_bps: Option<u64>,
    /// `None` while no camera is live, and while the large layer is shed.
    pub camera_large_bps: Option<u64>,
}

/// The lowest of the values of a span of time that ends now.
#[derive(Debug, Clone, Default)]
struct Lowest(VecDeque<(Instant, u64)>);

impl Lowest {
    fn push(&mut self, now: Instant, value: u64, span: Duration) {
        self.0
            .retain(|&(at, _)| now.saturating_duration_since(at) <= span);
        self.0.push_back((now, value));
    }

    fn get(&self) -> Option<u64> {
        self.0.iter().map(|&(_, value)| value).min()
    }
}

/// A live video sender's transport.
#[derive(Debug, Clone)]
struct Path {
    since: Instant,
    estimate: Option<(Instant, u64)>,
    /// What it actually sent over the last report interval, when known.
    sent: Option<(Instant, u64)>,
    /// All it may send, a share's sound included.
    cap: u64,
    recent_caps: Lowest,
    recent_estimates: Lowest,
}

impl Path {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            estimate: None,
            sent: None,
            cap: 0,
            recent_caps: Lowest::default(),
            recent_estimates: Lowest::default(),
        }
    }

    fn fresh(&self, now: Instant) -> Option<u64> {
        self.estimate
            .filter(|&(at, _)| now.saturating_duration_since(at) <= ESTIMATE_STALE_AFTER)
            .map(|(_, bps)| bps)
    }

    fn fresh_sent(&self, now: Instant) -> Option<u64> {
        self.sent
            .filter(|&(at, _)| now.saturating_duration_since(at) <= ESTIMATE_STALE_AFTER)
            .map(|(_, bps)| bps)
    }

    /// What it is known to get through (used for downward measurements so going quiet never
    /// shrinks caps).
    fn carries(&self, now: Instant) -> u64 {
        self.fresh(now).map_or(self.cap, |bps| bps.min(self.cap))
    }

    /// What it is known to get through on the wire (used only for upward measurements so a quiet
    /// sender cannot inflate the uplink past what it actually sends).
    fn carries_up(&self, now: Instant) -> u64 {
        let base = self.carries(now);
        match self.fresh_sent(now) {
            Some(sent) => base.min(sent.saturating_mul(3) / 2),
            None => base,
        }
    }

    fn held_down(&self, now: Instant) -> bool {
        let reachable = self.recent_caps.get().unwrap_or(0);
        let lowest = self.recent_estimates.get().unwrap_or(0);
        self.fresh(now).is_some_and(|bps| {
            let growing = bps.saturating_mul(100) > lowest.saturating_mul(100 + GROWING_PERCENT);
            bps < reachable && !growing
        })
    }

    fn capped(&mut self, now: Instant, cap: u64) {
        self.cap = cap;
        self.recent_caps.push(now, cap, CAP_GROW_TIME);
    }
}

/// Whether the camera's large layer is sent.
#[derive(Debug, Clone)]
struct LargeLayer {
    shed: bool,
    /// Since when enough has been left for it.
    room_since: Option<Instant>,
    back_after: Duration,
    came_back: Option<Instant>,
}

impl LargeLayer {
    fn new() -> Self {
        Self {
            shed: false,
            room_since: None,
            back_after: LARGE_LAYER_BACK_AFTER,
            came_back: None,
        }
    }

    fn shed(&mut self, now: Instant) {
        let relapsed = self
            .came_back
            .is_some_and(|at| now.saturating_duration_since(at) <= LARGE_LAYER_RELAPSE);
        self.back_after = if relapsed {
            (self.back_after * 2).min(LARGE_LAYER_BACK_AFTER_MAX)
        } else {
            LARGE_LAYER_BACK_AFTER
        };
        self.shed = true;
    }

    fn comes_back(&mut self, now: Instant) -> bool {
        let held = self
            .room_since
            .is_some_and(|since| now.saturating_duration_since(since) >= self.back_after);
        if self.shed && held {
            self.shed = false;
            self.came_back = Some(now);
            return true;
        }
        false
    }
}

/// A rise of the uplink currently under way.
#[derive(Debug, Clone, Copy)]
struct Rise {
    /// The uplink the rise began at.
    began: u64,
    /// When the rise started.
    started: Instant,
    /// When it last went on.
    last: Instant,
}

/// A rise of the uplink that ended in a fall.
#[derive(Debug, Clone, Copy)]
struct FailedRise {
    /// What the uplink is kept to.
    level: u64,
    at: Instant,
    until: Instant,
    wait: Duration,
    /// Since when sustained headroom above `level` has justified ending the hold early.
    clear_since: Option<Instant>,
}

/// See the head of this file.
#[derive(Debug, Clone)]
pub struct Allocator {
    senders: Senders,
    share: Option<Path>,
    camera: Option<Path>,
    large: LargeLayer,
    /// What the whole uplink carries, sound included. `None` before the first estimate.
    uplink: Option<u64>,
    measured: Lowest,
    rise: Option<Rise>,
    failed_rise: Option<FailedRise>,
    last_tick: Option<Instant>,
}

impl Default for Allocator {
    fn default() -> Self {
        Self::new()
    }
}

impl Allocator {
    pub fn new() -> Self {
        Self {
            senders: Senders::default(),
            share: None,
            camera: None,
            large: LargeLayer::new(),
            uplink: None,
            measured: Lowest::default(),
            rise: None,
            failed_rise: None,
            last_tick: None,
        }
    }

    /// The uplink the last caps were made from, sound included; `None` before any estimate.
    pub fn uplink_bps(&self) -> Option<u64> {
        self.uplink
    }

    /// The latest report of a transport. One of a sender that is not live, or from before it went
    /// live, is ignored; one without an estimate leaves the last to go stale.
    pub fn sample(&mut self, sender: Sender, sample: UplinkSample) {
        let path = match sender {
            Sender::Mic => None,
            Sender::Share => self.share.as_mut(),
            Sender::Camera => self.camera.as_mut(),
        };
        let (Some(path), Some(bps)) = (path, sample.estimate_bps) else {
            return;
        };
        let newest = path.estimate.map_or(path.since, |(at, _)| at);
        if sample.at >= newest {
            path.estimate = Some((sample.at, bps));
            path.sent = sample.sent_bps.map(|sent| (sample.at, sent));
            path.recent_estimates.push(sample.at, bps, CAP_GROW_TIME);
        }
    }

    /// Who sends from now on. The next tick divides anew.
    pub fn set_senders(&mut self, senders: Senders, now: Instant) {
        self.senders = senders;
        match (senders.share.is_some(), self.share.is_some()) {
            (true, false) => self.share = Some(Path::new(now)),
            (false, true) => self.share = None,
            _ => {}
        }
        match (senders.camera, self.camera.is_some()) {
            (true, false) => {
                self.camera = Some(Path::new(now));
                self.large = LargeLayer::new();
            }
            (false, true) => self.camera = None,
            _ => {}
        }
        if self.share.is_none() && self.camera.is_none() {
            // Nobody measures the link from here on: what is known of it goes out of date.
            self.uplink = None;
            self.measured = Lowest::default();
        }
        if self.share.is_none() || self.camera.is_none() {
            // One estimator alone finds the link's end by itself.
            self.rise = None;
            self.failed_rise = None;
        }
    }

    /// Every `TICK_INTERVAL`: the caps to apply now.
    pub fn tick(&mut self, now: Instant) -> Caps {
        let since_last = self
            .last_tick
            .replace(now)
            .map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        if let Some(measured) = self.measure(now) {
            self.follow(measured, since_last, now);
        }
        let sound = self.sound();
        let left = match self.uplink {
            Some(uplink) => {
                let left = uplink.saturating_sub(sound);
                if self.camera.is_some() && !self.large.shed && left < LARGE_LAYER_FROM_BPS {
                    self.large.shed(now);
                }
                left
            }
            // Nothing is known yet: exactly the starts.
            None => {
                let share = self.senders.share.map_or(0, |_| SHARE_START_BPS);
                let camera = u64::from(self.senders.camera) * camera_min();
                share + camera
            }
        };
        self.divide(left, now)
    }

    fn sound(&self) -> u64 {
        let mic = self.mic();
        let share = self.senders.share.is_some_and(|share| share.sound);
        mic + u64::from(share) * SHARE_SOUND_BPS
    }

    fn mic(&self) -> u64 {
        match self.senders.mic {
            MicProfile::Speech => MIC_SPEECH_BPS,
            MicProfile::HiFi => MIC_HIFI_BPS,
        }
    }

    /// Total uplink currently allocated to all live senders, sound included. Returns 0 while any
    /// live video sender has not yet been capped.
    fn allocated_bps(&self) -> u64 {
        let paths = || self.share.iter().chain(&self.camera);
        if paths().any(|path| path.cap == 0) {
            return 0;
        }
        self.mic() + paths().map(|path| path.cap).sum::<u64>()
    }

    /// The most uplink all currently live senders could ever consume together, sound included.
    fn max_demand_bps(&self) -> u64 {
        let share = self.senders.share.map_or(0, |share| share.limit_bps);
        let camera = u64::from(self.senders.camera) * CAMERA_MAX_BPS;
        self.sound() + share + camera
    }

    /// Largest current cap among live video senders.
    fn max_active_cap(&self) -> u64 {
        self.share
            .iter()
            .chain(&self.camera)
            .map(|path| path.cap)
            .max()
            .unwrap_or(0)
    }

    /// What the uplink carries by the estimates at hand, `None` without one.
    fn measure(&self, now: Instant) -> Option<u64> {
        let paths = || self.share.iter().chain(&self.camera);
        let carried_down: u64 = paths().map(|path| path.carries(now)).sum();
        let measured_down = paths()
            .filter_map(|path| Some(path.fresh(now)? + (carried_down - path.carries(now))))
            .max()?
            + self.mic();
        let carried_up: u64 = paths().map(|path| path.carries_up(now)).sum();
        let measured_up = paths()
            .filter_map(|path| Some(path.fresh(now)? + (carried_up - path.carries_up(now))))
            .max()?
            + self.mic();
        let Some(uplink) = self.uplink else {
            return Some(measured_up);
        };
        let shrunk = paths().any(|path| path.held_down(now));
        let all_known = paths().all(|path| path.fresh(now).is_some());
        // The estimates a failed rise left behind are still on their way back up; only suppress
        // further drops while the uplink itself is already at or below the backoff level.
        let recovering = self
            .failed_rise
            .is_some_and(|failed| recent(failed.at, now) && uplink <= failed.level)
            && measured_down >= uplink / 100 * FAILED_RISE_LEAST_PERCENT;
        if measured_down < uplink {
            Some(if !shrunk || recovering {
                uplink
            } else {
                measured_down
            })
        } else if measured_up > uplink {
            Some(if !all_known { uplink } else { measured_up })
        } else {
            // Going quiet lowered `measured_up` below `uplink` while `measured_down` stayed at
            // or above it: neither shrunk nor grown.
            Some(uplink)
        }
    }

    /// Falls to a lower measurement at once, rises to what all of the last ones allow.
    fn follow(&mut self, measured: u64, since_last: Duration, now: Instant) {
        self.measured.push(now, measured, UPLINK_RISE_AFTER);
        let held = self.measured.get().unwrap_or(measured);
        let max_cap = self.max_active_cap();
        if let Some(failed) = &mut self.failed_rise
            && now < failed.until
        {
            let threshold = failed
                .level
                .saturating_add(max_cap.saturating_mul(FAILED_RISE_EXIT_PERCENT) / 100);
            if measured >= threshold {
                let since = *failed.clear_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= UPLINK_RISE_AFTER {
                    failed.until = now;
                }
            } else {
                failed.clear_since = None;
            }
        }
        let uplink = self
            .uplink
            .unwrap_or_else(|| held.min(self.max_demand_bps()));
        self.uplink = Some(if held <= uplink {
            self.falls(uplink, held, now)
        } else {
            self.rises(uplink, held, since_last, now)
        });

        let needed = self.sound() + LARGE_LAYER_FROM_BPS;
        if measured < needed {
            self.large.room_since = None;
        } else {
            self.large.room_since.get_or_insert(now);
        }
        if self.camera.is_some() && self.large.comes_back(now) {
            // Its wait is over, whatever is left of the slower rise.
            self.uplink = self.uplink.max(Some(needed));
        }
    }

    /// The uplink after it was measured at `to`, under the `from` it was.
    fn falls(&mut self, from: u64, to: u64, now: Instant) -> u64 {
        let shared = self.share.is_some() && self.camera.is_some();
        let allocated = self.allocated_bps();
        let failed_at = if allocated > 0 {
            from.min(allocated)
        } else {
            from
        };
        let kept = failed_at.saturating_mul(100 - FAILED_RISE_PERCENT) / 100;
        let at_ceiling = shared && allocated >= self.max_demand_bps();
        let began = match self
            .rise
            .take_if(|rise| to <= kept || !recent(rise.last, now))
            .filter(|rise| now.saturating_duration_since(rise.last) <= RISE_BLAMED_FOR)
        {
            Some(rise) => rise.began.min(failed_at),
            None if at_ceiling => failed_at,
            None => return to,
        };
        if to > kept || to < began.saturating_mul(FAILED_RISE_LEAST_PERCENT) / 100 {
            return to;
        }
        let wait = match self.failed_rise {
            Some(last) if now.saturating_duration_since(last.until) <= FAILED_RISE_WAIT_MAX => {
                (last.wait * 2).min(FAILED_RISE_WAIT_MAX)
            }
            _ => FAILED_RISE_WAIT,
        };
        self.failed_rise = Some(FailedRise {
            level: kept,
            at: now,
            until: now + wait,
            wait,
            clear_since: None,
        });
        self.measured = Lowest::default();
        to.max(began.min(kept))
    }

    /// The uplink after a tick at which it could go from `from` up to `to`.
    fn rises(&mut self, from: u64, to: u64, since_last: Duration, now: Instant) -> u64 {
        let shared = self.share.is_some() && self.camera.is_some();
        let to = to.min(self.max_demand_bps());
        let to = match self.failed_rise {
            Some(failed) if now < failed.until => to.min(failed.level),
            _ => to,
        };
        if to.saturating_mul(100) < from.saturating_mul(100 + UPLINK_RISE_MIN_PERCENT) {
            return from;
        }
        if !shared {
            return to;
        }
        let rise = match self.rise {
            Some(rise) if recent(rise.last, now) => Rise { last: now, ..rise },
            _ => Rise {
                began: from,
                started: now,
                last: now,
            },
        };
        self.rise = Some(rise);
        let rate = if now.saturating_duration_since(rise.started) >= UPLINK_RISE_FAST_AFTER {
            UPLINK_RISE_FAST_PERCENT
        } else {
            UPLINK_RISE_MAX_PERCENT
        };
        let millis = since_last.min(Duration::from_secs(1)).as_millis() as u64;
        let step = from.saturating_mul(rate * millis) / 100_000;
        to.min(from.saturating_add(step))
    }

    /// Divides what is left after sound: the camera's least, the share up to its limit, the camera
    /// what that leaves.
    fn divide(&mut self, left: u64, now: Instant) -> Caps {
        let mut caps = Caps::default();
        let share_floor = self
            .senders
            .share
            .map_or(0, |share| SHARE_FLOOR_BPS.min(share.limit_bps));
        let mut rest = left;
        if let Some(camera) = &mut self.camera {
            let most = left.saturating_sub(share_floor);
            let small = CAMERA_SMALL_BPS.min(most).max(CAMERA_SMALL_FLOOR_BPS);
            let large = (!self.large.shed).then(|| {
                // By the person's limit and not by a share's start, so that the camera does not
                // grow for the second until the share's first estimate.
                let limit = self.senders.share.map_or(0, |share| share.limit_bps);
                let spare = left.saturating_sub(camera_min()).saturating_sub(limit);
                let both = if camera.estimate.is_some() {
                    (camera_min() + spare).min(CAMERA_MAX_BPS)
                } else {
                    camera_min()
                };
                both - small
            });
            let total = small + large.unwrap_or(0);
            camera.capped(now, total);
            caps.camera_small_bps = Some(small);
            caps.camera_large_bps = large;
            rest = left.saturating_sub(total);
        }
        if let (Some(path), Some(share)) = (&mut self.share, self.senders.share) {
            let most = if path.estimate.is_some() {
                share.limit_bps
            } else {
                share.limit_bps.min(SHARE_START_BPS)
            };
            let video = rest.min(most).max(share_floor);
            path.capped(now, video + u64::from(share.sound) * SHARE_SOUND_BPS);
            caps.share_video_bps = Some(video);
        }
        caps
    }
}

fn recent(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) <= CAP_GROW_TIME
}

/// What is kept for the camera while its large layer is sent, and what it starts with.
const fn camera_min() -> u64 {
    CAMERA_SMALL_BPS + CAMERA_LARGE_MIN_BPS
}

#[cfg(test)]
mod tests {
    use super::*;

    const MBPS: u64 = 1_000_000;
    const LIMIT: u64 = 10 * MBPS;

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn senders(share: Option<bool>, camera: bool) -> Senders {
        Senders {
            mic: MicProfile::Speech,
            share: share.map(|sound| ShareState {
                sound,
                limit_bps: LIMIT,
            }),
            camera,
        }
    }

    /// Even noise from a fixed start: the same in every run.
    struct Noise(u64);

    impl Noise {
        /// Within `percent` of `value` either way.
        fn around(&mut self, value: u64, percent: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let span = value * percent / 100;
            value - span + (self.0 >> 33) % (2 * span + 1)
        }
    }

    /// An allocator with its clock. Every tick checks that the caps and the sound fit the uplink.
    struct Rig {
        allocator: Allocator,
        senders: Senders,
        now: Instant,
        caps: Caps,
        history: Vec<Caps>,
        /// The uplink holds less than sound and the floors, which stand all the same.
        under_the_floors: bool,
    }

    impl Rig {
        fn new(senders: Senders) -> Self {
            let mut rig = Self {
                allocator: Allocator::new(),
                senders,
                now: Instant::now(),
                caps: Caps::default(),
                history: Vec::new(),
                under_the_floors: false,
            };
            rig.set(senders);
            rig
        }

        fn set(&mut self, senders: Senders) {
            self.senders = senders;
            self.allocator.set_senders(senders, self.now);
        }

        fn estimate(&mut self, sender: Sender, bps: u64) {
            self.estimate_with_sent(sender, bps, None);
        }

        fn estimate_with_sent(&mut self, sender: Sender, bps: u64, sent_bps: Option<u64>) {
            let sample = UplinkSample {
                at: self.now,
                estimate_bps: Some(bps),
                sent_bps,
                rtt_ms: Some(20),
                loss: Some(0.0),
            };
            self.allocator.sample(sender, sample);
        }

        fn sound(&self) -> u64 {
            let mic = match self.senders.mic {
                MicProfile::Speech => 128_000,
                MicProfile::HiFi => 160_000,
            };
            mic + self.share_sound()
        }

        fn share_sound(&self) -> u64 {
            match self.senders.share {
                Some(share) if share.sound => 160_000,
                _ => 0,
            }
        }

        /// One tick now, then the clock goes on by `step`.
        fn tick_for(&mut self, step: Duration) -> Caps {
            self.caps = self.allocator.tick(self.now);
            let caps = self.caps;
            let camera = caps.camera_small_bps.unwrap_or(0) + caps.camera_large_bps.unwrap_or(0);
            let sum = camera + caps.share_video_bps.unwrap_or(0);
            assert_eq!(caps.share_video_bps.is_some(), self.senders.share.is_some());
            assert_eq!(caps.camera_small_bps.is_some(), self.senders.camera);
            assert!(caps.camera_large_bps.is_none() || caps.camera_small_bps.is_some());
            if let Some(uplink) = self.allocator.uplink_bps() {
                if self.under_the_floors {
                    assert!(uplink < self.sound() + 160_000 + 52_000);
                } else {
                    assert!(sum + self.sound() <= uplink, "{caps:?} of {uplink}");
                }
            }
            self.history.push(caps);
            self.now += step;
            caps
        }

        /// A link of `link` for `time`: each transport's estimate, once a second, is what the
        /// others leave of it, and when the caps together are over it each gets its part.
        fn run(&mut self, link: u64, time: Duration) -> Caps {
            self.run_noisy(link, time, &mut Noise(1), 0)
        }

        fn run_noisy(&mut self, link: u64, time: Duration, noise: &mut Noise, by: u64) -> Caps {
            for tick in 0..time.as_millis() / 500 {
                if tick % 2 == 0 {
                    let link = noise.around(link, by) - (self.sound() - self.share_sound());
                    let share = self
                        .caps
                        .share_video_bps
                        .map_or(0, |video| video + self.share_sound());
                    let camera = self.caps.camera_small_bps.unwrap_or(0)
                        + self.caps.camera_large_bps.unwrap_or(0);
                    let sent = share + camera;
                    let (of_share, of_camera) = if sent > link {
                        let of_share = share * link / sent;
                        (of_share, link - of_share)
                    } else {
                        (link - camera, link - share)
                    };
                    self.estimate(Sender::Share, of_share);
                    self.estimate(Sender::Camera, of_camera);
                }
                self.tick_for(TICK_INTERVAL);
                // The link did not change since the last report: what is known of it fits it.
                if by == 0 && !self.under_the_floors {
                    assert!(self.allocator.uplink_bps().unwrap() <= link);
                }
            }
            self.caps
        }

        fn sheds_and_returns(&self) -> (usize, usize) {
            let turns = |from: bool| {
                self.history
                    .windows(2)
                    .filter(|pair| pair[0].camera_large_bps.is_some() == from)
                    .filter(|pair| pair[1].camera_large_bps.is_some() != from)
                    .count()
            };
            (turns(true), turns(false))
        }
    }

    fn caps(share: Option<u64>, small: Option<u64>, large: Option<u64>) -> Caps {
        Caps {
            share_video_bps: share,
            camera_small_bps: small,
            camera_large_bps: large,
        }
    }

    #[test]
    fn a_share_alone_gets_the_persons_limit_on_a_wide_link_and_the_link_less_sound_on_a_narrow_one()
    {
        let mut rig = Rig::new(senders(Some(true), false));
        assert_eq!(rig.run(20 * MBPS, ms(5_000)), caps(Some(LIMIT), None, None));
        assert_eq!(
            rig.run(3 * MBPS, ms(1_000)),
            caps(Some(3 * MBPS - 128_000 - 160_000), None, None)
        );
        for limit in [4, 6, 8, 15, 20] {
            let mut senders = senders(Some(true), false);
            senders.share.as_mut().unwrap().limit_bps = limit * MBPS;
            let mut rig = Rig::new(senders);
            rig.run(50 * MBPS, ms(5_000));
            assert_eq!(rig.caps.share_video_bps, Some(limit * MBPS));
        }
    }

    #[test]
    fn hifi_and_share_sound_come_off_first_exactly() {
        for (mic, mic_bps) in [(MicProfile::Speech, 128_000), (MicProfile::HiFi, 160_000)] {
            for (sound, sound_bps) in [(false, 0), (true, 160_000)] {
                let mut senders = senders(Some(sound), false);
                senders.mic = mic;
                let mut rig = Rig::new(senders);
                let share = rig.run(3 * MBPS, ms(5_000)).share_video_bps;
                assert_eq!(share, Some(3 * MBPS - mic_bps - sound_bps));
            }
        }
    }

    #[test]
    fn a_camera_alone_has_both_layers_on_a_wide_link_and_the_small_one_under_the_threshold() {
        let mut rig = Rig::new(senders(None, true));
        let both = caps(None, Some(300_000), Some(2_500_000));
        assert_eq!(rig.run(20 * MBPS, ms(5_000)), both);
        assert_eq!(
            rig.run(128_000 + 1_500_000, ms(1_000)),
            caps(None, Some(300_000), Some(1_200_000))
        );
        assert_eq!(
            rig.run(128_000 + 1_499_999, ms(1_000)),
            caps(None, Some(300_000), None)
        );
        assert_eq!(rig.run(20 * MBPS, ms(5_000)), both);
    }

    #[test]
    fn a_shed_large_layer_comes_back_after_3_s_of_room_and_not_after_2_9() {
        let mut rig = Rig::new(senders(None, true));
        rig.estimate(Sender::Camera, 1_200_000);
        assert_eq!(rig.tick_for(ms(500)).camera_large_bps, None);
        for _ in 0..29 {
            rig.estimate(Sender::Camera, 1_500_000);
            assert_eq!(rig.tick_for(ms(100)).camera_large_bps, None);
        }
        rig.estimate(Sender::Camera, 1_500_000);
        assert_eq!(rig.tick_for(ms(100)).camera_large_bps, None, "after 2.9 s");
        rig.estimate(Sender::Camera, 1_500_000);
        let back = rig.tick_for(ms(100)).camera_large_bps;
        assert_eq!(back, Some(1_200_000), "after 3 s");
    }

    #[test]
    fn a_dip_during_the_3_s_starts_them_again() {
        let mut rig = Rig::new(senders(None, true));
        // Once a second, in kbps.
        for kbps in [1_200, 1_600, 1_600, 1_600, 1_400, 1_600, 1_600, 1_600] {
            rig.estimate(Sender::Camera, kbps * 1_000);
            assert_eq!(rig.tick_for(ms(1_000)).camera_large_bps, None);
        }
        rig.estimate(Sender::Camera, 1_600_000);
        assert_eq!(rig.tick_for(ms(1_000)).camera_large_bps, Some(1_300_000));
    }

    /// The waits before a return are 3, 6, 12 and 24 s: four of them are 45 s, and the fifth is
    /// over at 93 s, so no estimate, whatever its shape, brings the layer back a fifth time.
    #[test]
    fn an_estimate_around_the_threshold_for_60_s_brings_the_large_layer_back_at_most_4_times() {
        for seed in 0..200 {
            let mut noise = Noise(seed);
            let mut rig = Rig::new(senders(None, true));
            for _ in 0..60 {
                // 1.4 to 1.6 Mbps.
                let bps = noise.around(1_500_000, 7);
                rig.estimate(Sender::Camera, bps.clamp(1_400_000, 1_600_000));
                rig.tick_for(TICK_INTERVAL);
                rig.tick_for(TICK_INTERVAL);
            }
            let (sheds, returns) = rig.sheds_and_returns();
            assert!(returns <= 4 && sheds <= 5, "{sheds} and {returns}");
        }
        // The worst shape: under the threshold exactly when the layer has come back.
        let mut rig = Rig::new(senders(None, true));
        rig.estimate(Sender::Camera, 1_600_000);
        rig.tick_for(TICK_INTERVAL);
        for _ in 0..120 {
            let sent = rig.caps.camera_large_bps.is_some();
            rig.estimate(Sender::Camera, if sent { 1_400_000 } else { 1_600_000 });
            rig.tick_for(TICK_INTERVAL);
        }
        assert_eq!(rig.sheds_and_returns(), (4, 3));
    }

    #[test]
    fn share_and_camera_divide_the_link_by_priority_as_it_narrows_and_widens() {
        let mut rig = Rig::new(senders(Some(true), true));
        let small = Some(300_000);
        let wide = caps(Some(LIMIT), small, Some(2_500_000));
        assert_eq!(rig.run(20 * MBPS, ms(20_000)), wide);

        // 3.712 Mbps after sound: the camera has its least, the share the rest.
        let four = rig.run(4 * MBPS, ms(5_000));
        assert_eq!(four, caps(Some(2_612_000), small, Some(800_000)));

        // 1.712 Mbps after sound: the same.
        let two = rig.run(2 * MBPS, ms(5_000));
        assert_eq!(two, caps(Some(612_000), small, Some(800_000)));

        // 912 kbps after sound: the small layer, the share the rest.
        let narrow = rig.run(1_200_000, ms(5_000));
        assert_eq!(narrow, caps(Some(612_000), small, None));

        // Back up. The uplink is left alone within 5 % of what it is.
        let two = rig.run(2 * MBPS, ms(10_000));
        assert_eq!(two.camera_large_bps, Some(800_000));
        assert!((512_000..=612_000).contains(&two.share_video_bps.unwrap()));
        let four = rig.run(4 * MBPS, ms(15_000));
        assert_eq!(four.camera_large_bps, Some(800_000));
        assert!((2_412_000..=2_612_000).contains(&four.share_video_bps.unwrap()));
        assert_eq!(rig.run(20 * MBPS, ms(20_000)), wide);
        assert_eq!(rig.sheds_and_returns(), (1, 1));
    }

    #[test]
    fn the_camera_grows_past_its_least_only_into_what_the_share_may_not_use() {
        let small = Some(300_000);
        let after =
            |link: u64, share: Option<bool>| Rig::new(senders(share, true)).run(link, ms(20_000));
        // Speech and a share without sound: 3.872 Mbps are left.
        let four = after(4 * MBPS, Some(false));
        assert_eq!(four, caps(Some(2_772_000), small, Some(800_000)));
        // The share exactly at its limit, then 700 kbps more than that, then more than enough.
        let limit = 128_000 + 1_100_000 + LIMIT;
        for (link, large) in [
            (limit, 800_000),
            (limit + 700_000, 1_500_000),
            (20 * MBPS, 2_500_000),
        ] {
            let wide = after(link, Some(false));
            assert_eq!(wide, caps(Some(LIMIT), small, Some(large)));
        }
        let alone = after(4 * MBPS, None);
        assert_eq!(alone, caps(None, small, Some(2_500_000)));
    }

    #[test]
    fn with_the_large_layer_sent_the_camera_never_has_less_than_1_1_mbps() {
        let mut rig = Rig::new(senders(Some(true), true));
        for link in (0..=42).rev().map(|step| 1_788_000 + step * 100_000) {
            let caps = rig.run(link, ms(2_000));
            let camera = caps.camera_small_bps.unwrap() + caps.camera_large_bps.unwrap();
            assert!(camera >= 1_100_000, "{camera} of {link}");
            assert!(caps.share_video_bps.unwrap() >= 160_000);
        }
    }

    #[test]
    fn on_a_link_too_narrow_for_all_the_small_layer_gives_way_to_the_shares_floor() {
        let mut rig = Rig::new(senders(Some(true), true));
        // 400 kbps after sound.
        assert_eq!(
            rig.run(688_000, ms(5_000)),
            caps(Some(160_000), Some(240_000), None)
        );
        // Under both floors: they stand, since a stopped picture frees less than it costs.
        rig.under_the_floors = true;
        assert_eq!(
            rig.run(400_000, ms(5_000)),
            caps(Some(160_000), Some(52_000), None)
        );
    }

    #[test]
    fn a_limit_under_the_floor_is_kept() {
        let mut senders = senders(Some(false), false);
        senders.share.as_mut().unwrap().limit_bps = 100_000;
        let mut rig = Rig::new(senders);
        assert_eq!(rig.run(MBPS, ms(3_000)).share_video_bps, Some(100_000));
    }

    #[test]
    fn a_sender_that_starts_or_stops_changes_the_division_at_the_next_tick() {
        let mut rig = Rig::new(senders(Some(true), false));
        rig.run(4 * MBPS, ms(5_000));
        assert_eq!(rig.caps.share_video_bps, Some(3_712_000));

        // The camera starts with 1.1 Mbps until it has an estimate.
        rig.set(senders(Some(true), true));
        let started = rig.tick_for(TICK_INTERVAL);
        assert_eq!(started, caps(Some(2_612_000), Some(300_000), Some(800_000)));
        let both = rig.run(4 * MBPS, ms(5_000));
        assert_eq!(both, caps(Some(2_612_000), Some(300_000), Some(800_000)));

        rig.set(senders(Some(false), true));
        assert_eq!(rig.tick_for(ms(0)).share_video_bps, Some(2_772_000));

        rig.set(senders(None, true));
        let camera = rig.tick_for(TICK_INTERVAL);
        assert_eq!(camera, caps(None, Some(300_000), Some(2_500_000)));

        // The share comes back and the camera gives up what it had beyond its least.
        rig.set(senders(Some(true), true));
        assert_eq!(rig.tick_for(TICK_INTERVAL).share_video_bps, Some(2_612_000));

        rig.set(senders(None, false));
        assert_eq!(rig.tick_for(TICK_INTERVAL), Caps::default());
    }

    #[test]
    fn without_any_estimate_each_sender_has_its_start() {
        let mut rig = Rig::new(senders(Some(true), true));
        for _ in 0..20 {
            // The microphone's transport reports and never has an estimate.
            let sample = UplinkSample {
                at: rig.now,
                estimate_bps: None,
                sent_bps: None,
                rtt_ms: Some(15),
                loss: Some(0.01),
            };
            rig.allocator.sample(Sender::Mic, sample);
            let start = rig.tick_for(TICK_INTERVAL);
            assert_eq!(start, caps(Some(5 * MBPS), Some(300_000), Some(800_000)));
        }
        rig.set(senders(None, true));
        let start = rig.tick_for(TICK_INTERVAL);
        assert_eq!(start, caps(None, Some(300_000), Some(800_000)));
    }

    #[test]
    fn a_silent_sender_takes_nothing_from_the_other_and_keeps_its_cap() {
        for silent in [Sender::Camera, Sender::Share] {
            let mut rig = Rig::new(senders(Some(true), true));
            let before = rig.run(6 * MBPS, ms(10_000));
            // What each has beside the other's cap.
            let (heard, bps) = match silent {
                Sender::Camera => (Sender::Share, 4_772_000),
                _ => (Sender::Camera, 1_100_000),
            };
            for _ in 0..60 {
                rig.estimate(heard, bps);
                assert_eq!(rig.tick_for(TICK_INTERVAL), before, "{silent:?} is silent");
            }
        }
    }

    #[test]
    fn a_shrinking_link_leaves_a_silent_camera_its_cap() {
        let mut rig = Rig::new(senders(Some(true), true));
        let before = rig.run(6 * MBPS, ms(10_000));
        rig.now += ESTIMATE_STALE_AFTER;
        rig.estimate(Sender::Share, 2 * MBPS);
        let after = rig.tick_for(TICK_INTERVAL);
        assert_eq!(after.camera_large_bps, before.camera_large_bps);
        assert_eq!(after.share_video_bps, Some(2 * MBPS - 160_000));
    }

    #[test]
    fn the_uplink_does_not_grow_while_a_sender_is_silent() {
        let mut rig = Rig::new(senders(Some(true), true));
        let before = rig.run(4 * MBPS, ms(5_000));
        for second in 0..30 {
            rig.estimate(Sender::Share, 8 * MBPS);
            rig.tick_for(ms(1_000));
            if second > 4 {
                assert_eq!(rig.caps, before);
            }
        }
    }

    #[test]
    fn an_estimate_from_before_a_sender_went_live_is_ignored() {
        let mut rig = Rig::new(senders(None, true));
        let old = rig.now;
        rig.now += ms(2_000);
        rig.set(senders(Some(true), true));
        let sample = UplinkSample {
            at: old,
            estimate_bps: Some(200_000),
            sent_bps: None,
            rtt_ms: None,
            loss: None,
        };
        rig.allocator.sample(Sender::Share, sample);
        rig.tick_for(TICK_INTERVAL);
        assert_eq!(rig.allocator.uplink_bps(), None);
    }

    /// The most a cap moves by in a second is the noise's whole width; after the first 10 s the
    /// uplink sits at the noise's lower edge and moves only when a new lowest comes.
    #[test]
    fn on_a_steady_link_with_3_percent_noise_the_caps_settle() {
        for (link, who) in [
            (3 * MBPS, senders(Some(true), false)),
            (2 * MBPS, senders(None, true)),
            (4 * MBPS, senders(Some(true), true)),
            (6 * MBPS, senders(Some(true), true)),
            // The share at its limit: the camera takes the noise.
            (13 * MBPS, senders(Some(true), true)),
        ] {
            for seed in 0..20 {
                let mut rig = Rig::new(who);
                rig.run_noisy(link, ms(300_000), &mut Noise(seed), 3);
                assert_eq!(rig.history.len(), 600);
                assert_eq!(rig.sheds_and_returns(), (0, 0));
                let settled = &rig.history[20..];
                for of in [
                    (|caps: &Caps| caps.share_video_bps) as fn(&Caps) -> Option<u64>,
                    |caps| caps.camera_large_bps,
                ] {
                    let values: Vec<i64> = settled
                        .iter()
                        .map(|caps| of(caps).unwrap_or(0) as i64)
                        .collect();
                    let widest = (link * 6 / 100) as i64;
                    let steps: Vec<i64> = values.windows(2).map(|v| v[1] - v[0]).collect();
                    let within_a_second = values.windows(3).map(|v| (v[2] - v[0]).abs()).max();
                    assert!(within_a_second.unwrap() <= widest);
                    let moves: Vec<i64> = steps.into_iter().filter(|&step| step != 0).collect();
                    let turns = moves
                        .windows(2)
                        .filter(|pair| (pair[0] > 0) != (pair[1] > 0))
                        .count();
                    assert!(moves.len() <= 15, "{} moves", moves.len());
                    assert!(turns <= 4, "{turns} turns");
                }
            }
        }
    }

    /// One transport's estimator, as delay-based ones behave: it grows by at most 8 % a second
    /// and to 1.5 times what it sends, tries twice its cap every 5 s while it sends little of
    /// its estimate, and falls to 85 % of what arrived when the link is full.
    struct Estimator {
        bps: u64,
        demand: u64,
        /// Whether a raised cap makes it try twice its estimate until that fails.
        tries_raised_caps: bool,
        last_cap: u64,
        trying: bool,
    }

    impl Estimator {
        fn new(bps: u64, demand: u64, tries_raised_caps: bool) -> Self {
            Self {
                bps,
                demand,
                tries_raised_caps,
                last_cap: 0,
                trying: false,
            }
        }

        fn sends(&self, cap: u64) -> u64 {
            (self.bps * 9 / 10).min(cap).min(self.demand)
        }

        fn second(&mut self, second: u64, link: u64, sent: u64, others: u64, cap: u64) {
            let raised = cap > std::mem::replace(&mut self.last_cap, cap);
            self.trying |= self.tries_raised_caps && raised && cap > self.bps;
            if sent + others > link {
                self.trying = false;
                self.bps = self.bps.min(sent * link / (sent + others) * 85 / 100);
                return;
            }
            let grown = (self.bps * 108 / 100).min(sent * 3 / 2 + 10_000);
            self.bps = self.bps.max(grown);
            if self.trying {
                let tried = (self.bps * 2).min(2 * cap);
                self.trying = tried < cap && tried <= link - others;
                self.bps = self.bps.max(tried.min(link - others));
            }
            if second.is_multiple_of(5) && sent * 100 < self.bps * 65 {
                self.bps = (2 * cap).min(link - others);
            }
        }
    }

    /// Share and camera over one link, each following its own estimator under its cap.
    fn over_one_link(
        rig: &mut Rig,
        share: &mut Estimator,
        camera: &mut Estimator,
        link: u64,
        seconds: u64,
    ) {
        let link = link - 128_000;
        for second in 1..=seconds {
            let share_cap = rig.caps.share_video_bps.unwrap() + rig.share_sound();
            let camera_cap =
                rig.caps.camera_small_bps.unwrap() + rig.caps.camera_large_bps.unwrap_or(0);
            let (of_share, of_camera) = (share.sends(share_cap), camera.sends(camera_cap));
            share.second(second, link, of_share, of_camera, share_cap);
            camera.second(second, link, of_camera, of_share, camera_cap);
            rig.estimate(Sender::Share, share.bps);
            rig.estimate(Sender::Camera, camera.bps);
            rig.tick_for(TICK_INTERVAL);
            rig.tick_for(TICK_INTERVAL);
        }
    }

    fn two_estimators(share_bps: u64, camera_bps: u64, tries: bool) -> (Estimator, Estimator) {
        let greedy = 20 * MBPS;
        (
            Estimator::new(share_bps, greedy, tries),
            Estimator::new(camera_bps, greedy, tries),
        )
    }

    /// How often in 5 minutes two greedy estimators on a steady link bring the caps down.
    fn falls_of_the_caps(link: u64, tries: bool) -> usize {
        let mut rig = Rig::new(senders(Some(true), true));
        rig.tick_for(ms(0));
        let (mut share, mut camera) = two_estimators(5 * MBPS, 1_500_000, tries);
        over_one_link(&mut rig, &mut share, &mut camera, link, 60);
        rig.history.clear();
        over_one_link(&mut rig, &mut share, &mut camera, link, 300);
        assert_eq!(rig.sheds_and_returns(), (0, 0));
        let sums: Vec<u64> = rig
            .history
            .iter()
            .map(|caps| {
                caps.share_video_bps.unwrap()
                    + caps.camera_small_bps.unwrap()
                    + caps.camera_large_bps.unwrap()
                    + 288_000
            })
            .collect();
        let (low, high) = (sums.iter().min().unwrap(), sums.iter().max().unwrap());
        assert!(
            *low >= link * 80 / 100 && *high <= link * 115 / 100,
            "{low} to {high}"
        );
        sums.windows(2).filter(|pair| pair[1] < pair[0]).count()
    }

    /// Without the wait after a failed rise they would every few seconds; bounded by
    /// `FAILED_RISE_WAIT_MAX` (15 s -> at most 20 falls in 5 minutes).
    #[test]
    fn two_uncongested_estimators_on_a_steady_link_are_bounded_by_the_failed_rise_wait() {
        for tries in [true, false] {
            for link in [4 * MBPS, 6 * MBPS, 9 * MBPS] {
                let falls = falls_of_the_caps(link, tries);
                assert!(falls <= 20, "{falls} falls in 5 minutes at {link}");
            }
        }
    }

    /// Here the caps reach their upper ends just over the link, and the uplink is taken to grow on
    /// past them, so a rise can fail a second time before the wait holds it.
    #[test]
    fn on_a_link_just_short_of_all_the_upper_rates_the_caps_fall_at_most_15_times_in_5_minutes() {
        for tries in [true, false] {
            let falls = falls_of_the_caps(13 * MBPS, tries);
            assert!(falls <= 15, "{falls} falls");
        }
    }

    #[test]
    fn a_camera_that_is_still_growing_into_a_raised_cap_keeps_it() {
        let mut rig = Rig::new(senders(Some(true), true));
        rig.run(4 * MBPS, ms(5_000));
        rig.set(senders(None, true));
        rig.tick_for(ms(0));
        let link = 4 * MBPS - 128_000;
        // 8 % a second from 1.3 Mbps is at the cap after 10 s.
        let mut camera = Estimator::new(1_300_000, 20 * MBPS, false);
        for second in 1..=30 {
            let cap = 300_000 + rig.caps.camera_large_bps.unwrap();
            assert_eq!(cap, 2_800_000, "after {second} s");
            camera.second(second, link, camera.sends(cap), 0, cap);
            rig.estimate(Sender::Camera, camera.bps);
            rig.tick_for(TICK_INTERVAL);
            rig.tick_for(TICK_INTERVAL);
        }
        assert!(camera.bps >= 2_800_000);
    }

    #[test]
    fn a_failed_rise_on_a_2_mbps_link_does_not_shed_the_large_layer() {
        for tries in [true, false] {
            for link in [2_000_000, 2_050_000] {
                let mut rig = Rig::new(senders(Some(true), true));
                rig.tick_for(ms(0));
                let (mut share, mut camera) = two_estimators(5 * MBPS, 1_500_000, tries);
                over_one_link(&mut rig, &mut share, &mut camera, link, 60);
                rig.history.clear();
                over_one_link(&mut rig, &mut share, &mut camera, link, 300);
                assert_eq!(rig.sheds_and_returns().0, 0);
            }
        }
    }

    #[test]
    fn a_camera_whose_estimator_starts_low_beside_a_greedy_share_comes_to_fill_its_cap() {
        for tries in [true, false] {
            let mut rig = Rig::new(senders(Some(true), false));
            rig.run(6 * MBPS, ms(5_000));
            rig.set(senders(Some(true), true));
            rig.tick_for(ms(0));
            rig.history.clear();
            let (mut share, mut camera) = two_estimators(5_800_000, 300_000, tries);
            over_one_link(&mut rig, &mut share, &mut camera, 6 * MBPS, 45);
            assert_eq!(rig.caps.camera_large_bps, Some(800_000));
            assert_eq!(camera.sends(1_100_000), 1_100_000);
            assert_eq!(rig.sheds_and_returns(), (0, 0));
        }
    }

    #[test]
    fn a_share_and_a_camera_that_send_little_do_not_shrink_the_uplink() {
        for tries in [true, false] {
            let mut rig = Rig::new(senders(Some(true), true));
            rig.tick_for(ms(0));
            let mut share = Estimator::new(5 * MBPS, 100_000, tries);
            let mut camera = Estimator::new(1_500_000, 800_000, tries);
            over_one_link(&mut rig, &mut share, &mut camera, 6 * MBPS, 300);
            let caps = rig.caps;
            assert!(caps.camera_large_bps.unwrap() >= 800_000);
            assert!(caps.share_video_bps.unwrap() >= 4 * MBPS, "{caps:?}");
            assert_eq!(rig.sheds_and_returns(), (0, 0));
        }
    }

    #[test]
    fn a_freed_link_brings_the_large_layer_back_within_45_s_beside_a_share() {
        for tries in [true, false] {
            for narrow_for in [20, 60, 120, 121, 127, 135] {
                let mut rig = Rig::new(senders(Some(true), true));
                rig.tick_for(ms(0));
                let (mut share, mut camera) = two_estimators(5 * MBPS, 1_500_000, tries);
                over_one_link(&mut rig, &mut share, &mut camera, 1_200_000, narrow_for);
                assert_eq!(rig.caps.camera_large_bps, None);
                rig.history.clear();
                over_one_link(&mut rig, &mut share, &mut camera, 10 * MBPS, 120);
                let shed = rig
                    .history
                    .iter()
                    .filter(|caps| caps.camera_large_bps.is_none());
                assert!(shed.count() <= 90);
                assert_eq!(rig.sheds_and_returns(), (0, 1));
            }
        }
    }

    #[test]
    fn a_link_that_narrows_during_a_rise_is_followed_at_the_next_report() {
        let mut rig = Rig::new(senders(Some(true), true));
        rig.run(4 * MBPS, ms(5_000));
        let before = rig.allocator.uplink_bps().unwrap();
        rig.run(20 * MBPS, ms(5_000));
        assert!(rig.allocator.uplink_bps().unwrap() > before);
        rig.run(1_200_000, ms(500));
        assert!(rig.allocator.uplink_bps().unwrap() <= 1_200_000);
        assert_eq!(rig.caps.camera_large_bps, None);
    }

    #[test]
    fn asymmetric_sent_cap_blocks_quiet_inflation_without_shrinking_caps() {
        // On a 2.5 Mbps link, a quiet camera (sending 350 kbps under a 1.1 Mbps cap) must not
        // inflate the uplink past 2.5 Mbps when the share's estimator sees 2.1 Mbps.
        let mut rig = Rig::new(senders(Some(true), true));
        rig.run(2_500_000, ms(5_000));
        let baseline = rig.allocator.uplink_bps().unwrap();
        assert!(baseline <= 2_500_000);
        for _ in 0..20 {
            rig.estimate_with_sent(Sender::Share, 2_100_000, Some(1_100_000));
            rig.estimate_with_sent(Sender::Camera, 1_100_000, Some(350_000));
            rig.tick_for(TICK_INTERVAL);
        }
        // Without the asymmetric sent cap, 2.1M + 1.1M + 128k = 3.328M would have lifted uplink.
        // With it, measured_up = 2.1M + 525k + 128k = 2.753M, well below 3.3M.
        assert!(rig.allocator.uplink_bps().unwrap() < 2_800_000);

        // Going quiet on a 13 Mbps link never shrinks caps.
        let mut rig = Rig::new(senders(Some(true), true));
        rig.run(13 * MBPS, ms(10_000));
        let before = rig.caps;
        for _ in 0..20 {
            rig.estimate_with_sent(Sender::Share, 11 * MBPS, Some(300_000));
            rig.estimate_with_sent(Sender::Camera, 3 * MBPS, Some(300_000));
            rig.tick_for(TICK_INTERVAL);
        }
        assert_eq!(rig.caps, before);
    }

    #[test]
    fn uplink_caps_at_max_demand_and_backs_off_immediately_on_ceiling_congestion() {
        let mut rig = Rig::new(senders(Some(true), true));
        // Estimators well above max_demand (13.088 Mbps): uplink never runs away past demand.
        for _ in 0..30 {
            rig.estimate(Sender::Share, 18 * MBPS);
            rig.estimate(Sender::Camera, 6 * MBPS);
            rig.tick_for(TICK_INTERVAL);
        }
        let max_demand = rig.allocator.max_demand_bps();
        assert_eq!(max_demand, 13_088_000);
        assert_eq!(rig.allocator.uplink_bps(), Some(max_demand));

        // Even long after any rise expired (> 5 s sitting at ceiling), congestion at the ceiling
        // backs off to 90 % of allocated demand and holds there for FAILED_RISE_WAIT.
        rig.allocator.rise = None;
        for _ in 0..12 {
            rig.estimate(Sender::Share, 9 * MBPS);
            rig.estimate(Sender::Camera, 2 * MBPS);
            rig.tick_for(TICK_INTERVAL);
        }
        let expected_backoff = max_demand * (100 - FAILED_RISE_PERCENT) / 100;
        let after_drop = rig.allocator.uplink_bps().unwrap();
        assert!(
            after_drop <= expected_backoff,
            "expected backoff <= {expected_backoff}, got {after_drop}"
        );
        assert!(rig.allocator.failed_rise.is_some());
        assert_eq!(rig.allocator.failed_rise.unwrap().level, expected_backoff);
    }

    #[test]
    fn failed_rise_exits_early_on_sustained_headroom_and_growth_accelerates_after_3_s() {
        let mut rig = Rig::new(senders(Some(true), true));
        rig.run(2_500_000, ms(5_000));
        // Force a failed rise at 2.5 Mbps (level = 2.25 Mbps, wait = 8 s).
        rig.allocator.failed_rise = Some(FailedRise {
            level: 2_250_000,
            at: rig.now,
            until: rig.now + FAILED_RISE_WAIT,
            wait: FAILED_RISE_WAIT,
            clear_since: None,
        });
        rig.allocator.uplink = Some(2_250_000);
        let held_until = rig.allocator.failed_rise.unwrap().until;

        // Sustained headroom well above level + 60 % of max_active_cap exits early after 3 s
        // instead of waiting the full 8 s.
        for _ in 0..7 {
            rig.estimate(Sender::Share, 6 * MBPS);
            rig.estimate(Sender::Camera, 2 * MBPS);
            rig.tick_for(TICK_INTERVAL);
        }
        assert!(rig.now < held_until);
        assert!(
            rig.allocator.uplink_bps().unwrap() > 2_250_000,
            "should exit failed_rise early after 3 s of sustained headroom"
        );

        // Two-stage growth: first 3 s at 10 %/s, then accelerates to 30 %/s.
        let mut rig = Rig::new(senders(Some(true), true));
        rig.run(2_500_000, ms(5_000));
        // Hold high estimates for 3 s to begin the rise.
        for _ in 0..7 {
            rig.estimate(Sender::Share, 10 * MBPS);
            rig.estimate(Sender::Camera, 2_800_000);
            rig.tick_for(TICK_INTERVAL);
        }
        let u0 = rig.allocator.uplink_bps().unwrap();
        // Advance 2 s inside the cautious 10 %/s window.
        for _ in 0..4 {
            rig.estimate(Sender::Share, 10 * MBPS);
            rig.estimate(Sender::Camera, 2_800_000);
            rig.tick_for(TICK_INTERVAL);
        }
        let u_slow = rig.allocator.uplink_bps().unwrap();
        // Advance 2 more s past the 3 s threshold into the 30 %/s stage.
        for _ in 0..6 {
            rig.estimate(Sender::Share, 10 * MBPS);
            rig.estimate(Sender::Camera, 2_800_000);
            rig.tick_for(TICK_INTERVAL);
        }
        let u_fast = rig.allocator.uplink_bps().unwrap();
        let slow_ratio = u_slow as f64 / u0 as f64;
        let fast_ratio = u_fast as f64 / u_slow as f64;
        assert!(
            slow_ratio < 1.35 && fast_ratio > 1.7,
            "expected cautious then fast growth, got slow={slow_ratio:.2} fast={fast_ratio:.2}"
        );
    }

    #[test]
    fn a_link_that_narrows_ten_minutes_after_the_last_rise_is_followed_at_the_next_report() {
        for links in [&[(1_700_000, 10)][..], &[(4 * MBPS, 1), (2_900_000, 9)]] {
            let mut rig = Rig::new(senders(Some(true), true));
            rig.run(2_400_000, ms(20_000));
            rig.run(20 * MBPS, ms(20_000));
            assert!(rig.allocator.uplink_bps().unwrap() > 12_400_000);
            // Ten minutes on the wide link with no further rise.
            rig.run(20 * MBPS, Duration::from_secs(600));
            for &(link, seconds) in links {
                for _ in 0..seconds {
                    let rest = link - 128_000;
                    let s = rig.caps.share_video_bps.unwrap() + 160_000;
                    let c =
                        rig.caps.camera_small_bps.unwrap() + rig.caps.camera_large_bps.unwrap_or(0);
                    let of_share = if s + c > rest {
                        s * rest / (s + c)
                    } else {
                        rest - c
                    };
                    let of_camera = if s + c > rest {
                        rest - of_share
                    } else {
                        rest - s
                    };
                    rig.estimate(Sender::Share, of_share);
                    rig.estimate(Sender::Camera, of_camera);
                    rig.tick_for(TICK_INTERVAL);
                    rig.tick_for(TICK_INTERVAL);
                    let uplink = rig.allocator.uplink_bps().unwrap();
                    assert!(uplink <= link, "{uplink} on a link of {link}");
                }
            }
        }
    }
}
