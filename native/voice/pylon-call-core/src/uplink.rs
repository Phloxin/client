// The upload of the call: what each video sender may send, and what each one reports.
//
// The allocator divides (allocator.rs); this feeds it what the engines report and who sends, and
// says which of its caps are worth telling an engine: one that moved by a twentieth, or fell by a
// fiftieth, and a shed large layer or its return at once. An engine that is new gets its caps
// whatever they are, and so does a share when the most it is ever to send or whether it is alone
// has changed, which its engine is told beside the cap. No I/O and no clock: time comes in, caps go
// out.
//
// An estimate is handed on as it is, also where it is over its sender's cap: that is what shows
// that the uplink has grown.

use std::time::Instant;

use pylon_media::{LayerCaps, MicStats, Stats};
use serde_json::{Value, json};

use crate::{
    allocator::{
        Allocator, CAMERA_LARGE_MIN_BPS, MicProfile, Sender, Senders, ShareState, TICK_INTERVAL,
        UplinkSample,
    },
    share::source::SenderId,
};

/// What a camera alone looks for with padding while its large layer is shed: enough that the
/// large layer's threshold and the microphone's sound fit, with something to spare. Its small
/// layer alone would never show that there is room.
const SEEK_BPS: u64 = 1_700_000;

/// A cap is told to its engine when it is over the last one told by this much, in percent.
const RISE_PERCENT: u64 = 5;
/// The same for one under it. Less, since until it is told more is sent than there is room for.
const FALL_PERCENT: u64 = 2;

/// What our own video senders are doing. Each is boxed so that the event that carries this is no
/// larger than the others.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SendingStats {
    /// `None` while there is no share.
    pub share: Option<Box<SenderStats>>,
    /// `None` while there is no camera.
    pub camera: Option<Box<SenderStats>>,
}

/// One video sender.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SenderStats {
    pub codec: &'static str,
    pub encoder: Option<&'static str>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// One captured picture in this many is encoded.
    pub frame_rate_divisor: Option<u32>,
    pub frames_sent: u64,
    /// The picture's packets over the last second.
    pub bitrate_bps: u64,
    /// All that left over the last second: a share's sound, resends and padding too.
    pub sent_bps: u64,
    /// The transport's bandwidth estimate.
    pub estimate_bps: Option<u64>,
    /// What this sender is allowed to send, a share's without its sound. `None` while it is paused.
    pub cap_bps: Option<u64>,
    /// The camera's large layer is not sent.
    pub shed: bool,
    pub rtt_ms: Option<f64>,
    pub loss_fraction: Option<f32>,
}

/// A share that takes part of the uplink now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendingShare {
    pub sender: SenderId,
    pub sound: bool,
    /// The most it may send whatever there is room for.
    pub limit_bps: u64,
}

/// A camera that takes part of the uplink now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendingCamera {
    pub sender: SenderId,
    /// It sends the large layer alone.
    pub one_layer: bool,
}

/// Who sends now: each once its transport is connected, and not while it is paused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sending {
    pub mic: MicProfile,
    pub share: Option<SendingShare>,
    pub camera: Option<SendingCamera>,
}

/// The caps to tell the engines now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Due {
    pub share_bps: Option<u64>,
    pub camera: Option<LayerCaps>,
}

/// The last report of an engine.
#[derive(Debug)]
struct Report {
    sender: SenderId,
    stats: SenderStats,
    /// Since its engine opened: the milliseconds, the picture's bytes, and all bytes.
    totals: [u64; 3],
    /// Actual send rate over the elapsed interval, `None` when no elapsed time was reported.
    measured_sent_bps: Option<u64>,
}

impl Report {
    /// `before` is the same engine's report before this one.
    fn new(sender: SenderId, stats: &Stats, before: Option<&Report>) -> Self {
        let sound = stats.audio.as_ref().map_or(0, |audio| audio.bytes_sent);
        let totals = [
            stats.ms_since_open,
            stats.media_bytes_sent,
            stats.media_bytes_sent + stats.rtx_bytes_sent + sound,
        ];
        let since = before.map_or([0; 3], |before| before.totals);
        let grown = |at: usize| totals[at].saturating_sub(since[at]);
        let rate = |at: usize| (grown(at) * 8_000).checked_div(grown(0)).unwrap_or(0);
        let measured_sent_bps = (grown(0) > 0).then(|| rate(2));
        Self {
            sender,
            stats: SenderStats {
                codec: stats.codec,
                encoder: stats.encoder,
                width: stats.encoded_width,
                height: stats.encoded_height,
                frame_rate_divisor: stats.frame_rate_divisor,
                frames_sent: stats.frames_sent,
                bitrate_bps: rate(1),
                sent_bps: rate(2),
                estimate_bps: stats.bandwidth_estimate_bps,
                cap_bps: None,
                shed: false,
                rtt_ms: stats.rtt_ms,
                loss_fraction: stats.loss_fraction,
            },
            totals,
            measured_sent_bps,
        }
    }
}

/// See the head of this file.
#[derive(Debug, Default)]
pub struct Uplink {
    allocator: Allocator,
    sending: Sending,
    /// The caps last told.
    share_cap: Option<u64>,
    camera_caps: Option<LayerCaps>,
    /// The share's limit and whether it was alone, when its cap was last told.
    share_beside: Option<(u64, bool)>,
    /// When the uplink is next divided. `None` while no video is sent.
    next: Option<Instant>,
    share: Option<Report>,
    camera: Option<Report>,
}

impl Uplink {
    /// Who sends from now on. To be called after anything that may have changed it; when nothing
    /// did, it does nothing. A change is divided at the next `tick`, which is then due at once.
    pub fn set_sending(&mut self, sending: Sending, now: Instant) {
        if sending == self.sending {
            return;
        }
        let share = |sending: &Sending| sending.share.map(|share| share.sender);
        let camera = |sending: &Sending| sending.camera.map(|camera| camera.sender);
        let same_share = share(&sending) == share(&self.sending);
        let same_camera = camera(&sending) == camera(&self.sending);
        // Another engine on another transport: what was known of the last says nothing of it.
        if !same_share || !same_camera {
            let staying = Sending {
                share: sending.share.filter(|_| same_share),
                camera: sending.camera.filter(|_| same_camera),
                ..sending
            };
            self.allocator.set_senders(senders(&staying), now);
        }
        if !same_share {
            self.share_cap = None;
            self.share_beside = None;
        }
        if !same_camera {
            self.camera_caps = None;
        }
        self.allocator.set_senders(senders(&sending), now);
        self.sending = sending;
        self.next = (sending.share.is_some() || sending.camera.is_some()).then_some(now);
    }

    /// The share engine's statistics.
    pub fn share_stats(&mut self, sender: SenderId, stats: &Stats, now: Instant) {
        let before = self.share.take().filter(|report| report.sender == sender);
        let report = Report::new(sender, stats, before.as_ref());
        let sent_bps = report.measured_sent_bps;
        self.share = Some(report);
        if self.sending.share.map(|share| share.sender) == Some(sender) {
            self.allocator
                .sample(Sender::Share, sample(stats, sent_bps, now));
        }
    }

    /// The camera engine's statistics.
    pub fn camera_stats(&mut self, sender: SenderId, stats: &Stats, now: Instant) {
        let before = self.camera.take().filter(|report| report.sender == sender);
        let report = Report::new(sender, stats, before.as_ref());
        let sent_bps = report.measured_sent_bps;
        self.camera = Some(report);
        if self.sending.camera.map(|camera| camera.sender) == Some(sender) {
            self.allocator
                .sample(Sender::Camera, sample(stats, sent_bps, now));
        }
    }

    /// The microphone's, which has no estimate.
    pub fn mic_stats(&mut self, stats: &MicStats, now: Instant) {
        let sample = UplinkSample {
            at: now,
            estimate_bps: None,
            sent_bps: None,
            rtt_ms: stats.rtt_ms.map(|ms| ms as u32),
            loss: stats.loss_fraction,
        };
        self.allocator.sample(Sender::Mic, sample);
    }

    /// When `tick` is next to be called.
    pub fn deadline(&self) -> Option<Instant> {
        self.next
    }

    /// Divides the uplink if that is due: the caps that are to be told.
    pub fn tick(&mut self, now: Instant) -> Due {
        if self.next.is_none_or(|at| now < at) {
            return Due::default();
        }
        self.next = Some(now + TICK_INTERVAL);
        let caps = self.allocator.tick(now);
        let beside = self
            .sending
            .share
            .map(|share| (share.limit_bps, self.share_alone()));
        let share_bps = caps.share_video_bps.filter(|cap| {
            beside != self.share_beside || self.share_cap.is_none_or(|told| moved(told, *cap))
        });
        self.share_cap = share_bps.or(self.share_cap);
        self.share_beside = beside;

        let camera = self.sending.camera.zip(caps.camera_small_bps);
        let camera = camera
            .map(|(camera, small)| self.layers(camera, small, caps.camera_large_bps))
            .filter(|caps| {
                self.camera_caps
                    .is_none_or(|told| layers_moved(told, *caps))
            });
        self.camera_caps = camera.or(self.camera_caps);
        Due { share_bps, camera }
    }

    /// Whether a share is all the video that is sent. Its cap is then made from its own estimate, so
    /// its engine is to look for room beyond it; beside a camera that would take the camera's.
    pub fn share_alone(&self) -> bool {
        self.sending.share.is_some() && self.sending.camera.is_none()
    }

    /// The camera's caps as its engine takes them. Padding is for a camera alone: beside a share
    /// the share's estimate finds the room, and padding would take it from the share.
    fn layers(&self, camera: SendingCamera, small_bps: u64, large_bps: Option<u64>) -> LayerCaps {
        let seeks = large_bps.is_none() && self.sending.share.is_none();
        // An engine with one layer sheds and pads nothing. Held to the small layer's cap it would
        // stay there; its pictures, up to where the large layer begins, show the room instead, and
        // it follows its estimate below that by itself.
        let pictures_seek = seeks && camera.one_layer;
        LayerCaps {
            small_bps,
            large_bps: large_bps.or(pictures_seek.then_some(CAMERA_LARGE_MIN_BPS)),
            seek_bps: if seeks && !camera.one_layer {
                SEEK_BPS
            } else {
                0
            },
        }
    }

    /// What each sender does, for the interface: `share` and `camera` are the engines there are,
    /// paused ones too.
    pub fn stats(&self, share: Option<SenderId>, camera: Option<SenderId>) -> SendingStats {
        let of = |report: &Option<Report>, sender: Option<SenderId>| {
            let report = report.as_ref()?;
            (Some(report.sender) == sender).then(|| Box::new(report.stats.clone()))
        };
        let mut stats = SendingStats {
            share: of(&self.share, share),
            camera: of(&self.camera, camera),
        };
        if let Some(share) = &mut stats.share {
            share.cap_bps = self.share_cap;
        }
        if let (Some(camera), Some(caps)) = (&mut stats.camera, self.camera_caps) {
            camera.cap_bps = Some(caps.small_bps + caps.large_bps.unwrap_or(0));
            let one_layer = self.sending.camera.is_some_and(|camera| camera.one_layer);
            camera.shed = caps.large_bps.is_none() && !one_layer;
        }
        stats
    }

    /// `stats` as the line written once a second, with the uplink they were divided from.
    pub fn line(&self, stats: &SendingStats) -> Value {
        let of = |sender: &Option<Box<SenderStats>>| {
            sender.as_ref().map(|sender| {
                json!({
                    "estimate_bps": sender.estimate_bps,
                    "cap_bps": sender.cap_bps,
                    "sent_bps": sender.sent_bps,
                    "width": sender.width,
                    "height": sender.height,
                    "divisor": sender.frame_rate_divisor,
                    "shed": sender.shed,
                })
            })
        };
        json!({
            "event": "uplink",
            "uplink_bps": self.allocator.uplink_bps(),
            "share": of(&stats.share),
            "camera": of(&stats.camera),
        })
    }
}

fn senders(sending: &Sending) -> Senders {
    Senders {
        mic: sending.mic,
        share: sending.share.map(|share| ShareState {
            sound: share.sound,
            limit_bps: share.limit_bps,
        }),
        camera: sending.camera.is_some(),
    }
}

fn sample(stats: &Stats, sent_bps: Option<u64>, now: Instant) -> UplinkSample {
    UplinkSample {
        at: now,
        estimate_bps: stats.bandwidth_estimate_bps,
        sent_bps,
        rtt_ms: stats.rtt_ms.map(|ms| ms as u32),
        loss: stats.loss_fraction,
    }
}

/// Whether a cap is far enough from the one last told to be told.
fn moved(told: u64, cap: u64) -> bool {
    let cap = cap.saturating_mul(100);
    cap >= told.saturating_mul(100 + RISE_PERCENT) || cap <= told.saturating_mul(100 - FALL_PERCENT)
}

fn layers_moved(told: LayerCaps, caps: LayerCaps) -> bool {
    let large = match (told.large_bps, caps.large_bps) {
        (Some(told), Some(cap)) => moved(told, cap),
        (None, None) => false,
        _ => true,
    };
    large || told.seek_bps != caps.seek_bps || moved(told.small_bps, caps.small_bps)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use pylon_media::AudioStats;

    use super::*;

    const MBPS: u64 = 1_000_000;
    const SHARE: SenderId = SenderId(1);
    const CAMERA: SenderId = SenderId(2);

    fn share(sender: SenderId) -> SendingShare {
        SendingShare {
            sender,
            sound: false,
            limit_bps: 10 * MBPS,
        }
    }

    fn camera(sender: SenderId) -> SendingCamera {
        SendingCamera {
            sender,
            one_layer: false,
        }
    }

    fn sending(share: Option<SendingShare>, camera: Option<SendingCamera>) -> Sending {
        Sending {
            mic: MicProfile::Speech,
            share,
            camera,
        }
    }

    fn layers(small_bps: u64, large_bps: Option<u64>, seek_bps: u64) -> LayerCaps {
        LayerCaps {
            small_bps,
            large_bps,
            seek_bps,
        }
    }

    fn estimate(bps: u64) -> Stats {
        Stats {
            bandwidth_estimate_bps: Some(bps),
            ..Stats::default()
        }
    }

    struct Rig {
        uplink: Uplink,
        now: Instant,
        /// What each engine was told last.
        share: Option<u64>,
        camera: Option<LayerCaps>,
        told: usize,
    }

    impl Rig {
        fn new(sending: Sending) -> Self {
            let mut rig = Self {
                uplink: Uplink::default(),
                now: Instant::now(),
                share: None,
                camera: None,
                told: 0,
            };
            rig.set(sending);
            rig
        }

        fn set(&mut self, sending: Sending) {
            self.uplink.set_sending(sending, self.now);
        }

        fn tick(&mut self) -> Due {
            let due = self.uplink.tick(self.now);
            self.share = due.share_bps.or(self.share);
            self.camera = due.camera.or(self.camera);
            self.told += usize::from(due.share_bps.is_some()) + usize::from(due.camera.is_some());
            due
        }

        /// Time passes with the engines there are each reporting an estimate every second.
        fn run(&mut self, seconds: u64, of_share: u64, of_camera: u64) {
            for _ in 0..seconds {
                self.uplink
                    .share_stats(SHARE, &estimate(of_share), self.now);
                self.uplink
                    .camera_stats(CAMERA, &estimate(of_camera), self.now);
                for _ in 0..2 {
                    self.tick();
                    self.now += TICK_INTERVAL;
                }
            }
        }
    }

    #[test]
    fn a_cap_is_told_when_it_is_a_twentieth_over_the_last_one_told_or_a_fiftieth_under() {
        for (cap, told) in [
            (1_000_000, false),
            (1_049_999, false),
            (1_050_000, true),
            (980_001, false),
            (980_000, true),
            (0, true),
        ] {
            assert_eq!(moved(1_000_000, cap), told, "{cap}");
        }
        let before = layers(300_000, Some(1_000_000), 0);
        for (caps, told) in [
            (before, false),
            (layers(300_000, Some(1_049_999), 0), false),
            (layers(300_000, Some(1_050_000), 0), true),
            (layers(290_000, Some(1_000_000), 0), true),
            (layers(300_000, None, 0), true),
        ] {
            assert_eq!(layers_moved(before, caps), told, "{caps:?}");
        }
        let shed = layers(300_000, None, 0);
        assert!(layers_moved(shed, before));
        assert!(layers_moved(shed, layers(300_000, None, SEEK_BPS)));
        assert!(!layers_moved(shed, shed));
    }

    #[test]
    fn what_an_engine_was_told_is_never_far_from_what_the_division_gives_it() {
        let both = sending(Some(share(SHARE)), Some(camera(CAMERA)));
        let mut rig = Rig::new(both);
        // The same division without the filter.
        let mut plain = Allocator::new();
        plain.set_senders(senders(&both), rig.now);
        let (mut noise, mut ticks, mut moves) = (1_u64, 0, 0);
        let mut last = None;
        for second in 0..600 {
            let link = [8, 3, 5, 12][second / 150] * MBPS;
            noise = noise
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let of_share = link * (97 + (noise >> 33) % 7) / 100;
            let of_camera = link * (97 + (noise >> 43) % 7) / 100;
            for (sender, bps) in [(Sender::Share, of_share), (Sender::Camera, of_camera)] {
                plain.sample(sender, sample(&estimate(bps), None, rig.now));
            }
            rig.uplink.share_stats(SHARE, &estimate(of_share), rig.now);
            rig.uplink
                .camera_stats(CAMERA, &estimate(of_camera), rig.now);
            for _ in 0..2 {
                let caps = plain.tick(rig.now);
                rig.tick();
                ticks += 1;
                moves += usize::from(last.replace(caps) != Some(caps));
                let camera = rig.camera.unwrap();
                assert_eq!(camera.large_bps.is_some(), caps.camera_large_bps.is_some());
                for (told, cap) in [
                    (rig.share, caps.share_video_bps),
                    (Some(camera.small_bps), caps.camera_small_bps),
                    (camera.large_bps, caps.camera_large_bps),
                ] {
                    let near = told.zip(cap).is_none_or(|(told, cap)| !moved(told, cap));
                    assert!(near, "{told:?} told of {cap:?}");
                }
                rig.now += TICK_INTERVAL;
            }
        }
        assert!(rig.told > 10 && moves > 10, "nothing moved: {moves}");
        assert!(rig.told < ticks / 4, "{} told in {ticks} ticks", rig.told);
    }

    #[test]
    fn it_divides_at_once_when_who_sends_changes_then_twice_a_second_and_never_without_video() {
        let mut rig = Rig::new(sending(None, None));
        assert_eq!(rig.uplink.deadline(), None);
        assert_eq!(rig.tick(), Due::default());
        let hifi = Sending {
            mic: MicProfile::HiFi,
            ..Sending::default()
        };
        rig.set(hifi);
        assert_eq!(rig.uplink.deadline(), None, "sound alone is not divided");

        let alone = sending(Some(share(SHARE)), None);
        rig.set(alone);
        assert_eq!(rig.uplink.deadline(), Some(rig.now));
        assert_eq!(rig.tick().share_bps, Some(5 * MBPS));
        assert_eq!(rig.uplink.deadline(), Some(rig.now + TICK_INTERVAL));
        rig.now += Duration::from_millis(100);
        rig.set(alone);
        assert_eq!(rig.tick(), Due::default(), "nothing changed");
        rig.set(sending(Some(share(SHARE)), Some(camera(CAMERA))));
        assert_eq!(rig.uplink.deadline(), Some(rig.now));
        assert_eq!(rig.tick().camera, Some(layers(300_000, Some(800_000), 0)));
        rig.set(sending(None, None));
        assert_eq!(rig.uplink.deadline(), None);
        assert_eq!(rig.tick(), Due::default());
    }

    #[test]
    fn another_engine_is_told_its_caps_whatever_the_last_one_had() {
        let mut rig = Rig::new(sending(Some(share(SHARE)), Some(camera(CAMERA))));
        rig.run(10, 20 * MBPS, 20 * MBPS);
        let told = rig.told;
        rig.run(5, 20 * MBPS, 20 * MBPS);
        assert_eq!(rig.told, told, "nothing moved");
        rig.set(sending(Some(share(SenderId(7))), Some(camera(CAMERA))));
        assert_eq!(
            rig.tick().share_bps,
            Some(5 * MBPS),
            "the start of one without an estimate"
        );
        rig.set(sending(Some(share(SenderId(7))), Some(camera(SenderId(8)))));
        assert_eq!(rig.tick().camera, Some(layers(300_000, Some(800_000), 0)));
        // The same caps again.
        rig.set(sending(
            Some(share(SenderId(9))),
            Some(camera(SenderId(10))),
        ));
        let due = Due {
            share_bps: Some(5 * MBPS),
            camera: Some(layers(300_000, Some(800_000), 0)),
        };
        assert_eq!(rig.tick(), due);
    }

    #[test]
    fn an_estimate_over_its_cap_is_what_lifts_it() {
        let mut rig = Rig::new(sending(None, Some(camera(CAMERA))));
        rig.run(1, 0, 1_100_000);
        assert_ne!(rig.camera.unwrap().large_bps, Some(2_500_000));
        rig.run(10, 0, 4 * MBPS);
        assert_eq!(rig.camera, Some(layers(300_000, Some(2_500_000), 0)));
    }

    #[test]
    fn a_camera_alone_seeks_room_while_its_large_layer_is_shed_and_beside_a_share_does_not() {
        let alone = sending(None, Some(camera(CAMERA)));
        let mut rig = Rig::new(alone);
        rig.run(8, 0, MBPS);
        assert_eq!(rig.camera, Some(layers(300_000, None, 1_700_000)));
        // The share comes and finds the room itself.
        rig.set(sending(Some(share(SHARE)), Some(camera(CAMERA))));
        rig.tick();
        rig.run(8, 800_000, 300_000);
        let camera = rig.camera.unwrap();
        assert_eq!((camera.large_bps, camera.seek_bps), (None, 0));
        // It pauses, or ends.
        rig.set(alone);
        rig.tick();
        assert_eq!(rig.camera.unwrap().seek_bps, 1_700_000);
        // Room at last: back with nothing more to seek.
        rig.run(8, 0, 1_700_000);
        let camera = rig.camera.unwrap();
        assert!(camera.large_bps.is_some(), "{camera:?}");
        assert_eq!(camera.seek_bps, 0);
    }

    #[test]
    fn a_share_is_told_its_cap_again_when_it_is_alone_or_no_longer_or_its_limit_is_another() {
        // On a link that gives it its limit of 1 Mbps in every case: the cap itself never moves.
        let limited = SendingShare {
            limit_bps: MBPS,
            ..share(SHARE)
        };
        let beside = sending(Some(limited), Some(camera(CAMERA)));
        let mut rig = Rig::new(beside);
        rig.run(10, 20 * MBPS, 20 * MBPS);
        assert_eq!((rig.share, rig.uplink.share_alone()), (Some(MBPS), false));
        assert_eq!(rig.tick().share_bps, None);
        for (now, alone) in [(sending(Some(limited), None), true), (beside, false)] {
            rig.now += TICK_INTERVAL;
            rig.set(now);
            assert_eq!(rig.uplink.share_alone(), alone);
            assert_eq!(rig.tick().share_bps, Some(MBPS), "alone: {alone}");
            rig.now += TICK_INTERVAL;
            assert_eq!(rig.tick().share_bps, None, "once");
        }
        // A limit that is raised by less than a cap must move to be told.
        rig.now += TICK_INTERVAL;
        let raised = SendingShare {
            limit_bps: MBPS + 1,
            ..limited
        };
        rig.set(sending(Some(raised), Some(camera(CAMERA))));
        assert_eq!(rig.tick().share_bps, Some(MBPS + 1));
        rig.set(sending(None, Some(camera(CAMERA))));
        assert!(!rig.uplink.share_alone());
    }

    #[test]
    fn a_camera_with_one_layer_alone_keeps_a_cap_that_can_show_room() {
        let one = SendingCamera {
            sender: CAMERA,
            one_layer: true,
        };
        let mut rig = Rig::new(sending(None, Some(one)));
        rig.run(8, 0, MBPS);
        assert_eq!(rig.camera, Some(layers(300_000, Some(800_000), 0)));
        let stats = rig.uplink.stats(None, Some(CAMERA));
        assert!(!stats.camera.unwrap().shed);
        // Beside a share it has what the small layer would have.
        rig.set(sending(Some(share(SHARE)), Some(one)));
        rig.run(8, 800_000, 300_000);
        let camera = rig.camera.unwrap();
        assert_eq!((camera.large_bps, camera.seek_bps), (None, 0));
    }

    #[test]
    fn a_share_beside_a_camera_that_pauses_gets_its_part() {
        let both = sending(Some(share(SHARE)), Some(camera(CAMERA)));
        let mut rig = Rig::new(both);
        rig.run(10, 2_900_000, 1_100_000);
        let beside = rig.share.unwrap();
        rig.set(sending(Some(share(SHARE)), None));
        let due = rig.tick();
        assert_eq!(due.camera, None);
        assert!(due.share_bps.unwrap() >= beside + MBPS, "{due:?}");
    }

    #[test]
    fn the_persons_limit_and_the_shares_sound_are_counted() {
        let mut rig = Rig::new(sending(Some(share(SHARE)), None));
        rig.run(10, 3 * MBPS, 0);
        assert_eq!(rig.share, Some(3 * MBPS));
        let with_sound = SendingShare {
            sound: true,
            ..share(SHARE)
        };
        rig.set(sending(Some(with_sound), None));
        assert_eq!(rig.tick().share_bps, Some(3 * MBPS - 160_000));
        let limited = SendingShare {
            limit_bps: MBPS,
            ..with_sound
        };
        rig.set(sending(Some(limited), None));
        assert_eq!(rig.tick().share_bps, Some(MBPS));
    }

    #[test]
    fn an_engine_that_is_not_sending_is_reported_and_changes_no_cap() {
        let mut rig = Rig::new(sending(Some(share(SHARE)), None));
        rig.run(10, 3 * MBPS, 100_000);
        assert_eq!(rig.share, Some(3 * MBPS), "the camera is not on");
        rig.uplink
            .share_stats(SenderId(9), &estimate(200_000), rig.now);
        rig.tick();
        assert_eq!(rig.share, Some(3 * MBPS), "another engine's estimate");
        let stats = rig.uplink.stats(Some(SHARE), Some(CAMERA));
        assert_eq!(stats.share, None, "its last report is another engine's");
        let camera = stats.camera.unwrap();
        assert_eq!((camera.estimate_bps, camera.cap_bps), (Some(100_000), None));
    }

    #[test]
    fn the_microphones_report_changes_nothing() {
        let mut rig = Rig::new(sending(Some(share(SHARE)), None));
        rig.run(10, 3 * MBPS, 0);
        let stats = MicStats {
            rtt_ms: Some(900.0),
            loss_fraction: Some(0.5),
            ..MicStats::default()
        };
        rig.uplink.mic_stats(&stats, rig.now);
        assert_eq!(rig.tick().share_bps, None);
    }

    #[test]
    fn rates_are_of_the_time_since_the_report_before_and_the_line_says_what_was_divided() {
        let mut rig = Rig::new(sending(Some(share(SHARE)), Some(camera(CAMERA))));
        let report = |seconds: u64| Stats {
            codec: "H264High",
            ms_since_open: seconds * 1_000,
            media_bytes_sent: seconds * 125_000,
            rtx_bytes_sent: seconds * 12_500,
            audio: Some(AudioStats {
                bytes_sent: seconds * 25_000,
                ..AudioStats::default()
            }),
            encoded_width: Some(1920),
            encoded_height: Some(1080),
            frame_rate_divisor: Some(2),
            bandwidth_estimate_bps: Some(900_000),
            ..Stats::default()
        };
        rig.uplink.share_stats(SHARE, &report(1), rig.now);
        // Two seconds at three times the rate.
        let second = Stats {
            ms_since_open: 3_000,
            ..report(7)
        };
        rig.uplink.share_stats(SHARE, &second, rig.now);
        rig.uplink.camera_stats(CAMERA, &estimate(400_000), rig.now);
        rig.tick();
        let stats = rig.uplink.stats(Some(SHARE), Some(CAMERA));
        let of_share = stats.share.as_ref().unwrap();
        assert_eq!(
            (of_share.bitrate_bps, of_share.sent_bps),
            (3_000_000, 3_900_000)
        );
        assert_eq!(of_share.cap_bps, rig.share);
        let line = rig.uplink.line(&stats);
        assert_eq!(line["event"], "uplink");
        assert_eq!(line["uplink_bps"], json!(rig.uplink.allocator.uplink_bps()));
        assert_eq!(
            line["share"],
            json!({
                "estimate_bps": 900_000, "cap_bps": rig.share, "sent_bps": 3_900_000,
                "width": 1920, "height": 1080, "divisor": 2, "shed": false,
            })
        );
        assert_eq!(line["camera"]["shed"], true);
        assert_eq!(line["camera"]["cap_bps"], rig.camera.unwrap().small_bps);
        let nobody = rig.uplink.stats(None, None);
        assert_eq!(nobody, SendingStats::default());
        assert_eq!(rig.uplink.line(&nobody)["camera"], Value::Null);
    }

    #[test]
    fn quiet_camera_sent_rate_prevents_share_cap_inflation() {
        let both = sending(Some(share(SHARE)), Some(camera(CAMERA)));
        let mut rig = Rig::new(both);
        let mut s_bytes = 0u64;
        let mut c_bytes = 0u64;
        // Settle at 2.5 Mbps with both sending steadily.
        for second in 1..=6u64 {
            s_bytes += 150_000;
            c_bytes += 137_500;
            rig.uplink.share_stats(
                SHARE,
                &Stats {
                    ms_since_open: second * 1_000,
                    media_bytes_sent: s_bytes,
                    bandwidth_estimate_bps: Some(1_272_000),
                    ..Stats::default()
                },
                rig.now,
            );
            rig.uplink.camera_stats(
                CAMERA,
                &Stats {
                    ms_since_open: second * 1_000,
                    media_bytes_sent: c_bytes,
                    bandwidth_estimate_bps: Some(1_100_000),
                    ..Stats::default()
                },
                rig.now,
            );
            for _ in 0..2 {
                rig.tick();
                rig.now += TICK_INTERVAL;
            }
        }
        // Camera goes quiet (350 kbps on the wire) while share's estimate rises to 2.0 Mbps.
        for second in 7..=16u64 {
            s_bytes += 150_000;
            c_bytes += 43_750; // 350 kbps
            rig.uplink.share_stats(
                SHARE,
                &Stats {
                    ms_since_open: second * 1_000,
                    media_bytes_sent: s_bytes,
                    bandwidth_estimate_bps: Some(2_000_000),
                    ..Stats::default()
                },
                rig.now,
            );
            rig.uplink.camera_stats(
                CAMERA,
                &Stats {
                    ms_since_open: second * 1_000,
                    media_bytes_sent: c_bytes,
                    bandwidth_estimate_bps: Some(1_100_000),
                    ..Stats::default()
                },
                rig.now,
            );
            for _ in 0..2 {
                rig.tick();
                rig.now += TICK_INTERVAL;
            }
        }
        // Without sent_bps forwarding, 2.0M + 1.1M + 128k = 3.228M would have lifted the share cap
        // near 2.0M. With sent_bps forwarded, measured_up = 2.0M + 525k + 128k = 2.653M, keeping
        // the share cap well bounded.
        assert!(
            rig.share.unwrap() < 1_600_000,
            "quiet camera inflated share cap to {:?}",
            rig.share
        );
    }
}
