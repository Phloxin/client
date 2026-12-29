// Our own share or camera shown back to us, decoded from what is sent.
//
// An engine hands every encoded picture to a tap, and the tap to a decoder as if it had been
// received: what is shown is what viewers get, whatever captured and encoded it. The large one of
// two layers is chosen in the engine, the small one while that is shed.
//
// A preview is a sink like those of received pictures, with an id of a range of its own that
// receiving sessions never reach. It is made again, under a new id, for another engine, another
// codec and another video output.

pub mod live;

use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{SyncSender, sync_channel},
    },
    time::Instant,
};

use pylon_call_api::{SinkId, VideoSource};
use pylon_media::{
    LayerSpan, PreviewFrame, PreviewTap, ReceivedFrame, RecvCodec, Stats, VIDEO_FRAME_QUEUE,
    VideoCodec,
    video::watch::{VideoKind, WatchedSink},
};
use tracing::{info, warn};

use crate::share::source::SenderId;

/// The first id of a preview's sink. Receiving sessions number theirs from 1, one for each sink a
/// process ever makes.
pub const FIRST_PREVIEW_SINK: u64 = 1 << 32;

/// An id is never given to another sink while the process lives, whatever call it was for.
static NEXT_PREVIEW_SINK: AtomicU64 = AtomicU64::new(FIRST_PREVIEW_SINK);

fn next_sink() -> SinkId {
    SinkId(NEXT_PREVIEW_SINK.fetch_add(1, Ordering::Relaxed))
}

/// Whether `sink` is a preview's. The receiving side's count must not go past one of these: it
/// would give every later received picture an id of this range.
pub fn is_preview(sink: SinkId) -> bool {
    sink.0 >= FIRST_PREVIEW_SINK
}

fn recv_codec(codec: VideoCodec) -> RecvCodec {
    match codec {
        VideoCodec::H264 => RecvCodec::H264,
        VideoCodec::H264High => RecvCodec::H264High,
        VideoCodec::Av1 => RecvCodec::Av1,
    }
}

/// The engine whose pictures are shown, and their codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sent {
    pub sender: SenderId,
    pub codec: RecvCodec,
}

impl Sent {
    /// `sender` by its last statistics; `None` before there are any.
    pub fn of(sender: Option<SenderId>, stats: Option<&Stats>) -> Option<Self> {
        let codec = [VideoCodec::H264, VideoCodec::H264High, VideoCodec::Av1]
            .into_iter()
            .find(|codec| stats.is_some_and(|stats| stats.codec == codec.name()))?;
        Some(Self {
            sender: sender?,
            codec: recv_codec(codec),
        })
    }
}

/// The engines and the video output, as far as a preview needs them.
pub trait PreviewMedia {
    /// `Engine::set_stream_preview` on the engine `sender` of the share or the camera: each
    /// numbers its engines by itself.
    fn set_tap(
        &mut self,
        source: VideoSource,
        sender: SenderId,
        tap: Option<PreviewTap>,
    ) -> Result<(), String>;
    /// `WatchedVideo::add`.
    fn add(&mut self, sink: WatchedSink) -> Result<(), String>;
    /// `WatchedVideo::remove`; nothing when it has gone with its output.
    fn remove(&mut self, sink: SinkId);
}

/// The preview of the share or of the camera.
#[derive(Debug)]
struct Preview {
    source: VideoSource,
    wanted: bool,
    shown: Option<(SinkId, Sent)>,
    /// What could not be shown: not tried again until something is different.
    failed: Option<Sent>,
}

impl Preview {
    fn new(source: VideoSource) -> Self {
        Self {
            source,
            wanted: false,
            shown: None,
            failed: None,
        }
    }

    fn take_down(&mut self, media: &mut dyn PreviewMedia) {
        if let Some((sink, sent)) = self.shown.take() {
            // An engine that has stopped has no tap any more.
            let _ = media.set_tap(self.source, sent.sender, None);
            media.remove(sink);
        }
    }

    fn settle(&mut self, sent: Option<Sent>, client: u64, media: &mut dyn PreviewMedia) {
        let sent = sent.filter(|_| self.wanted);
        if self.shown.map(|(_, sent)| sent) == sent {
            return;
        }
        self.take_down(media);
        let Some(sent) = sent.filter(|sent| self.failed != Some(*sent)) else {
            return;
        };
        self.failed = None;
        match self.show(sent, client, media) {
            Ok(sink) => {
                info!(sink = sink.0, source = ?self.source, "our own picture is shown");
                self.shown = Some((sink, sent));
            }
            Err(reason) => {
                warn!(reason, source = ?self.source, "our own picture cannot be shown");
                self.failed = Some(sent);
            }
        }
    }

    fn show(
        &self,
        sent: Sent,
        client: u64,
        media: &mut dyn PreviewMedia,
    ) -> Result<SinkId, String> {
        let id = next_sink();
        let (pictures, frames) = sync_channel(VIDEO_FRAME_QUEUE);
        media.add(WatchedSink {
            id,
            codec: sent.codec,
            spatial_layers: 1,
            frames,
            kind: match self.source {
                VideoSource::Screen => VideoKind::Stream,
                VideoSource::Camera => VideoKind::Webcam,
            },
            client,
            stream_key: None,
        })?;
        let tap = tap(id, sent.codec, pictures);
        if let Err(error) = media.set_tap(self.source, sent.sender, Some(tap)) {
            media.remove(id);
            return Err(error);
        }
        Ok(id)
    }
}

/// Both previews of a call.
#[derive(Debug)]
pub struct Previews {
    /// Our own client id.
    client: u64,
    /// Whether there is a video output to show anything on.
    output: bool,
    share: Preview,
    camera: Preview,
}

impl Previews {
    pub fn new(client: u64) -> Self {
        Self {
            client,
            output: false,
            share: Preview::new(VideoSource::Screen),
            camera: Preview::new(VideoSource::Camera),
        }
    }

    fn of(&mut self, source: VideoSource) -> &mut Preview {
        match source {
            VideoSource::Screen => &mut self.share,
            VideoSource::Camera => &mut self.camera,
        }
    }

    /// Whether the preview of `source` is asked for. Acted on by the next `settle`.
    pub fn want(&mut self, source: VideoSource, on: bool) {
        let preview = self.of(source);
        preview.wanted = on;
        preview.failed = None;
    }

    /// The video output is another one now, or none: the sinks that were on the last are gone.
    pub fn output(&mut self, there: bool, media: &mut dyn PreviewMedia) {
        self.output = there;
        for preview in [&mut self.share, &mut self.camera] {
            preview.take_down(media);
            preview.failed = None;
        }
    }

    /// Whose picture `sink` shows, while it shows one of ours.
    pub fn source_of(&self, sink: SinkId) -> Option<VideoSource> {
        [&self.share, &self.camera]
            .into_iter()
            .find(|preview| preview.shown.is_some_and(|(shown, _)| shown == sink))
            .map(|preview| preview.source)
    }

    /// The decoder of `sink` failed. False when it is no preview of ours.
    pub fn sink_failed(&mut self, sink: SinkId, media: &mut dyn PreviewMedia) -> bool {
        for preview in [&mut self.share, &mut self.camera] {
            if let Some((_, sent)) = preview.shown.filter(|(shown, _)| *shown == sink) {
                preview.take_down(media);
                preview.failed = Some(sent);
                return true;
            }
        }
        false
    }

    /// Brings the preview of `source` to what is sent now, to be called whenever that or the wish
    /// may have changed. The sink it is shown as, for the share's or the camera's `set_preview`.
    pub fn settle(
        &mut self,
        source: VideoSource,
        sent: Option<Sent>,
        media: &mut dyn PreviewMedia,
    ) -> Option<SinkId> {
        let client = self.client;
        let sent = sent.filter(|_| self.output);
        let preview = self.of(source);
        preview.settle(sent, client, media);
        preview.shown.map(|(sink, _)| sink)
    }
}

/// Hands an engine's pictures to the decoder of `sink`. It never waits: a picture there is no room
/// for is not taken, and the engine then waits for a key frame. Neither is one of another codec:
/// its decoder is still to be made.
fn tap(sink: SinkId, codec: RecvCodec, pictures: SyncSender<ReceivedFrame>) -> PreviewTap {
    Box::new(move |frame| {
        recv_codec(frame.codec) == codec
            && pictures
                .try_send(received(sink, frame, Instant::now()))
                .is_ok()
    })
}

/// A picture of ours as if it had been received whole at `now`.
fn received(sink: SinkId, frame: PreviewFrame, now: Instant) -> ReceivedFrame {
    ReceivedFrame {
        sink,
        codec: recv_codec(frame.codec),
        key: frame.key,
        // 90 kHz, and wrapping as on the wire.
        rtp_time: (frame.t_ms * 90.0).round() as u64 as u32,
        // Nothing of ours is played that it could be held to.
        capture_time: None,
        arrival: now,
        complete: now,
        layers: vec![LayerSpan {
            spatial: 0,
            range: 0..frame.data.len(),
        }],
        data: frame.data,
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::mpsc::Receiver};

    use pylon_media::{RecvParams, RecvSession, VideoSinkParams};
    use serde_json::Value;

    use super::*;
    use crate::media::tests::{node_consumer, node_transport};

    const CLIENT: u64 = 42;

    #[derive(Default)]
    struct FakeMedia {
        log: Vec<String>,
        taps: BTreeMap<(VideoSource, u64), PreviewTap>,
        sinks: BTreeMap<SinkId, Receiver<ReceivedFrame>>,
        refuses_sink: bool,
        stopped: bool,
    }

    impl PreviewMedia for FakeMedia {
        fn set_tap(
            &mut self,
            source: VideoSource,
            sender: SenderId,
            tap: Option<PreviewTap>,
        ) -> Result<(), String> {
            if self.stopped {
                // Its tap went with it.
                self.taps.remove(&(source, sender.0));
                return Err("the engine has stopped".into());
            }
            let on = if tap.is_some() { "on" } else { "off" };
            self.log.push(format!("tap {source:?} {} {on}", sender.0));
            match tap {
                Some(tap) => self.taps.insert((source, sender.0), tap),
                None => self.taps.remove(&(source, sender.0)),
            };
            Ok(())
        }

        fn add(&mut self, sink: WatchedSink) -> Result<(), String> {
            if self.refuses_sink {
                return Err("no decoder".into());
            }
            assert_eq!((sink.client, sink.spatial_layers), (CLIENT, 1));
            assert_eq!(sink.stream_key, None);
            self.log
                .push(format!("add {:?} {}", sink.kind, sink.codec.name()));
            self.sinks.insert(sink.id, sink.frames);
            Ok(())
        }

        fn remove(&mut self, sink: SinkId) {
            self.log.push("remove".into());
            self.sinks.remove(&sink);
        }
    }

    impl FakeMedia {
        fn take_log(&mut self) -> Vec<String> {
            std::mem::take(&mut self.log)
        }

        fn tap(&mut self, source: VideoSource, sender: u64) -> &mut PreviewTap {
            self.taps.get_mut(&(source, sender)).expect("no tap")
        }
    }

    fn sent(sender: u64, codec: RecvCodec) -> Option<Sent> {
        let sender = SenderId(sender);
        Some(Sent { sender, codec })
    }

    fn picture(codec: VideoCodec, t_ms: f64) -> PreviewFrame {
        PreviewFrame {
            codec,
            key: t_ms == 0.0,
            t_ms,
            data: vec![1, 2, 3],
        }
    }

    /// Previews with an output, the share's asked for.
    fn previews() -> (Previews, FakeMedia) {
        let (mut previews, mut media) = (Previews::new(CLIENT), FakeMedia::default());
        previews.output(true, &mut media);
        previews.want(VideoSource::Screen, true);
        (previews, media)
    }

    const NOTHING: [&str; 0] = [];

    #[test]
    fn a_preview_is_shown_only_while_it_is_asked_for_sent_and_can_be_shown() {
        use VideoSource::Screen;
        let (mut previews, mut media) = previews();
        let high = sent(3, RecvCodec::H264High);
        assert_eq!(previews.settle(Screen, None, &mut media), None);
        let sink = previews.settle(Screen, high, &mut media).unwrap();
        assert_eq!(media.take_log(), ["add Stream H264High", "tap Screen 3 on"]);
        assert_eq!(previews.settle(Screen, high, &mut media), Some(sink));
        assert_eq!(media.take_log(), NOTHING);
        previews.want(Screen, false);
        assert_eq!(previews.settle(Screen, high, &mut media), None);
        assert_eq!(media.take_log(), ["tap Screen 3 off", "remove"]);

        previews.want(Screen, true);
        previews.output(false, &mut media);
        assert_eq!(previews.settle(Screen, high, &mut media), None);
        assert_eq!(media.take_log(), NOTHING, "nothing to show it on");
    }

    #[test]
    fn the_share_and_the_camera_are_shown_beside_each_other() {
        use VideoSource::{Camera, Screen};
        let (mut previews, mut media) = previews();
        previews.want(Camera, true);
        let share = previews.settle(Screen, sent(3, RecvCodec::Av1), &mut media);
        // Each numbers its engines by itself.
        let camera = previews.settle(Camera, sent(3, RecvCodec::H264), &mut media);
        assert!(share.is_some() && camera.is_some() && share != camera);
        let (share, camera) = (share.unwrap(), camera.unwrap());
        assert_eq!(previews.source_of(share), Some(Screen));
        assert_eq!(previews.source_of(camera), Some(Camera));
        assert_eq!(previews.source_of(SinkId(1)), None);
        assert_eq!(
            media.take_log(),
            [
                "add Stream AV1",
                "tap Screen 3 on",
                "add Webcam H264",
                "tap Camera 3 on"
            ]
        );
        assert_eq!(previews.settle(Camera, None, &mut media), None);
        assert_eq!(media.take_log(), ["tap Camera 3 off", "remove"]);
        assert_eq!(previews.source_of(camera), None, "it is shown no more");
    }

    #[test]
    fn another_engine_codec_or_output_is_another_sink() {
        use VideoSource::Screen;
        let (mut previews, mut media) = previews();
        let mut seen = Vec::new();
        let mut show = |previews: &mut Previews, media: &mut FakeMedia, sent| {
            let sink = previews.settle(Screen, sent, media).expect("not shown");
            assert!(!seen.contains(&sink), "an id came twice");
            seen.push(sink);
            assert_eq!(media.sinks.len(), 1);
            assert_eq!(media.taps.len(), 1);
        };
        show(&mut previews, &mut media, sent(1, RecvCodec::H264High));
        show(&mut previews, &mut media, sent(1, RecvCodec::H264));
        show(&mut previews, &mut media, sent(2, RecvCodec::H264));
        previews.output(true, &mut media);
        assert!(media.sinks.is_empty() && media.taps.is_empty());
        show(&mut previews, &mut media, sent(2, RecvCodec::H264));
    }

    #[test]
    fn what_cannot_be_shown_is_tried_again_only_when_something_is_different() {
        use VideoSource::Screen;
        let (mut previews, mut media) = previews();
        let high = sent(1, RecvCodec::H264High);
        media.refuses_sink = true;
        assert_eq!(previews.settle(Screen, high, &mut media), None);
        media.refuses_sink = false;
        assert_eq!(previews.settle(Screen, high, &mut media), None);
        assert_eq!(media.take_log(), NOTHING);
        assert!(
            previews
                .settle(Screen, sent(2, RecvCodec::H264High), &mut media)
                .is_some()
        );

        // An engine that takes no tap leaves no sink behind.
        media.stopped = true;
        assert_eq!(previews.settle(Screen, high, &mut media), None);
        assert!(media.sinks.is_empty());
        media.stopped = false;
        assert_eq!(previews.settle(Screen, high, &mut media), None);
        previews.want(Screen, true);
        let sink = previews.settle(Screen, high, &mut media).unwrap();

        // Its decoder fails.
        assert!(!previews.sink_failed(SinkId(7), &mut media));
        assert!(previews.sink_failed(sink, &mut media));
        assert!(media.sinks.is_empty() && media.taps.is_empty());
        assert_eq!(previews.settle(Screen, high, &mut media), None);
        previews.output(true, &mut media);
        assert!(previews.settle(Screen, high, &mut media).is_some());
    }

    #[test]
    fn a_sent_picture_reaches_the_decoder_whole_as_if_it_had_been_received() {
        use VideoSource::Screen;
        let (mut previews, mut media) = previews();
        let high = sent(1, RecvCodec::H264High);
        let sink = previews.settle(Screen, high, &mut media).unwrap();
        let tap = media.tap(Screen, 1);
        assert!(tap(picture(VideoCodec::H264High, 0.0)));
        // Thirteen and a half hours in, the 90 kHz clock has come round.
        let wrapped = f64::from(u32::MAX) / 90.0 + 1_000.0;
        assert!(tap(picture(VideoCodec::H264High, wrapped)));
        let frames = &media.sinks[&sink];
        let first = frames.try_recv().unwrap();
        assert_eq!((first.sink, first.codec), (sink, RecvCodec::H264High));
        assert_eq!((first.key, first.rtp_time), (true, 0));
        assert_eq!(first.data, [1, 2, 3]);
        let whole = LayerSpan {
            spatial: 0,
            range: 0..3,
        };
        assert_eq!(first.layers, [whole]);
        assert_eq!(first.capture_time, None);
        let second = frames.try_recv().unwrap();
        assert!(!second.key);
        assert!(
            (89_998..=90_000).contains(&second.rtp_time),
            "{}",
            second.rtp_time
        );
    }

    #[test]
    fn a_picture_there_is_no_room_for_or_of_another_codec_is_not_taken() {
        use VideoSource::Screen;
        let (mut previews, mut media) = previews();
        let sink = previews.settle(Screen, sent(1, RecvCodec::H264), &mut media);
        let tap = media.tap(Screen, 1);
        assert!(!tap(picture(VideoCodec::Av1, 0.0)), "its decoder is H264's");
        for _ in 0..VIDEO_FRAME_QUEUE {
            assert!(tap(picture(VideoCodec::H264, 0.0)));
        }
        assert!(!tap(picture(VideoCodec::H264, 0.0)), "it waited");
        media.sinks[&sink.unwrap()].try_recv().unwrap();
        assert!(media.tap(Screen, 1)(picture(VideoCodec::H264, 0.0)));
        // The decoder ended.
        media.sinks.clear();
        assert!(!media.tap(Screen, 1)(picture(VideoCodec::H264, 0.0)));
    }

    #[test]
    fn what_is_sent_is_known_from_the_engines_statistics() {
        let stats = |codec: &'static str| Stats {
            codec,
            ..Stats::default()
        };
        let of = |codec| Sent::of(Some(SenderId(1)), Some(&stats(codec)));
        assert_eq!(of("H264"), sent(1, RecvCodec::H264));
        assert_eq!(of("H264High"), sent(1, RecvCodec::H264High));
        assert_eq!(of("AV1"), sent(1, RecvCodec::Av1));
        assert_eq!(of(""), None);
        assert_eq!(Sent::of(None, Some(&stats("H264"))), None);
        assert_eq!(Sent::of(Some(SenderId(1)), None), None);
    }

    #[test]
    fn previews_are_numbered_from_1_shl_32_up_and_a_receiving_session_beside_them_from_1() {
        let router = include_str!("../testdata/router-rtp-capabilities-dev-node.json");
        let node = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let params = RecvParams {
            router_rtp_capabilities: serde_json::from_str::<Value>(router).unwrap(),
            transport: node_transport(node.local_addr().unwrap().port()),
            e2ee: false,
            video: true,
        };
        let (mut session, ..) = RecvSession::open_numbered(params, 1).unwrap();
        let mut last = 0;
        for n in 0..3 {
            let preview = next_sink();
            assert!(preview.0 >= 1 << 32 && preview.0 > last, "{preview:?}");
            assert!(is_preview(preview));
            last = preview.0;
            let received = session
                .add_video_sink(VideoSinkParams {
                    rtp_parameters: node_consumer(false, 1_000 + n * 2),
                    e2ee: None,
                })
                .unwrap();
            assert_eq!(received.id, SinkId(u64::from(n) + 1));
            assert!(!is_preview(received.id));
        }
        assert!(!is_preview(SinkId((1 << 32) - 1)));
    }
}
