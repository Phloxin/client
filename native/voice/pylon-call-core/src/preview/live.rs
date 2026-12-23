// The engines and the video output a preview runs between, as they are in a call.
//
// Nothing is held here: the share's and the camera's media sides own the engines, the receiving
// session its video output, and `LivePreview` borrows all three for one entry into `Previews`. The
// tap goes to the engine's thread and ends there; the sink's decoder and its thread belong to the
// video output, which ends them on a thread of their own when the sink is removed.

use pylon_call_api::{SinkId, VideoSource};
use pylon_media::{PreviewTap, video::watch::WatchedSink};

use super::PreviewMedia;
use crate::{
    camera::live::LiveCameraMedia,
    share::{live::LiveShareMedia, source::SenderId},
    watch::Watching,
};

/// The real `PreviewMedia`.
pub struct LivePreview<'a> {
    pub share: &'a LiveShareMedia,
    pub camera: &'a LiveCameraMedia,
    /// The receiving session's video output, while there is one.
    pub video: Option<&'a mut Watching>,
}

impl PreviewMedia for LivePreview<'_> {
    fn set_tap(
        &mut self,
        source: VideoSource,
        sender: SenderId,
        tap: Option<PreviewTap>,
    ) -> Result<(), String> {
        match source {
            VideoSource::Screen => self.share.set_preview_tap(sender, tap),
            VideoSource::Camera => self.camera.set_preview_tap(sender, tap),
        }
    }

    fn add(&mut self, sink: WatchedSink) -> Result<(), String> {
        let video = self.video.as_mut().ok_or("there is no video output")?;
        // Our own sound is not played: there is none the picture could be held to.
        video.add(sink, &[])
    }

    fn remove(&mut self, sink: SinkId) {
        if let Some(video) = &mut self.video {
            // Nothing of it was received.
            video.remove(sink, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
        thread,
        time::{Duration, Instant},
    };

    use pylon_media::{
        Degrade, E2eeParams, Event, KEY_LEN, OpenParams, PlayedClocks, SenderReports,
        SourceBinding, Stats, VideoCodec, VideoParams,
        stand_in::StandInNode,
        video::{
            EncoderChoice,
            decode::{
                DecodeAdapter, DecodeProbe, DecodedFrame, GpuDevice, SurfaceLayout, probe_software,
            },
            present::{FrameOutput, PresentedFrame},
            watch::VideoKind,
        },
    };
    use pylon_video_output::Picture;
    use serde_json::Value;

    use super::{
        super::{FIRST_PREVIEW_SINK, Previews, Sent},
        *,
    };
    use crate::{
        CustomVideoOutput,
        camera::{CameraDevice, CameraId, CameraInput, CameraMedia},
        share::{
            plan::CaptureTarget,
            source::{CaptureId, CaptureSpec, ShareInput, ShareMedia, SourceId, SourcePlan},
        },
    };

    /// The longest a test waits for something that should come at once.
    const SOON: Duration = Duration::from_secs(10);

    fn router() -> Value {
        serde_json::from_str(include_str!(
            "../../../../media-engine/pylon-media/testdata/router_rtp_capabilities_opus.json"
        ))
        .unwrap()
    }

    /// An engine's parameters toward `node`.
    fn params(node: &StandInNode, source: SourceBinding) -> OpenParams {
        OpenParams {
            router_rtp_capabilities: router(),
            transport: node.transport().clone(),
            e2ee: Some(E2eeParams {
                format: 1,
                epoch: 1,
                key: [1; KEY_LEN],
                kid: 1,
                counter: 5,
                source,
            }),
            video: VideoParams {
                start_bitrate: 1_100_000,
                max_bitrate: 1_100_000,
                codec: VideoCodec::H264,
            },
            audio: None,
        }
    }

    /// The first of `news` that `wanted` takes.
    fn next<T, U>(
        news: &mut tokio::sync::mpsc::UnboundedReceiver<T>,
        wanted: impl Fn(T) -> Option<U>,
    ) -> U {
        let deadline = Instant::now() + SOON;
        loop {
            match news.try_recv() {
                Ok(input) => {
                    if let Some(found) = wanted(input) {
                        return found;
                    }
                }
                Err(_) => {
                    assert!(Instant::now() < deadline, "no such news within {SOON:?}");
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// Statistics of an engine that encodes.
    fn encodes(event: Event) -> Option<Stats> {
        match event {
            Event::Stats(stats) if stats.encoded_width.is_some() => Some(stats),
            _ => None,
        }
    }

    /// What reached the video output: the size of every picture, by its sink, and the sinks gone.
    #[derive(Default)]
    struct Shown {
        pictures: HashMap<SinkId, Vec<(u32, u32)>>,
        gone: Vec<SinkId>,
    }

    struct Output(Arc<Mutex<Shown>>);

    impl FrameOutput<DecodedFrame> for Output {
        fn present(&mut self, frame: PresentedFrame) {
            let visible = frame.picture.visible();
            let mut shown = self.0.lock().unwrap();
            let pictures = shown.pictures.entry(frame.picture.sink()).or_default();
            pictures.push((visible.width, visible.height));
        }

        fn sink_removed(&mut self, sink: SinkId) {
            self.0.lock().unwrap().gone.push(sink);
        }
    }

    impl Shown {
        fn count(shown: &Mutex<Self>, sink: SinkId) -> usize {
            let shown = shown.lock().unwrap();
            shown.pictures.get(&sink).map_or(0, Vec::len)
        }
    }

    /// A video output that decodes on the CPU, without a window.
    fn output() -> (Watching, Arc<Mutex<Shown>>) {
        let shown = Arc::<Mutex<Shown>>::default();
        let custom = CustomVideoOutput {
            output: Box::new(Output(shown.clone())),
            device: Some(GpuDevice::software_only()),
            layout: SurfaceLayout::Linear,
            on_feedback: None,
        };
        let decodes: DecodeProbe = probe_software();
        let (watching, _notices) = Watching::start_custom(
            decodes,
            DecodeAdapter::System,
            PlayedClocks::new(8),
            SenderReports::default(),
            Instant::now(),
            custom,
        )
        .unwrap();
        (watching, shown)
    }

    fn soon(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + SOON;
        while !done() {
            assert!(Instant::now() < deadline, "not within {SOON:?}: {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Both engines have the number 1. The pattern and the drawn camera are told apart by size.
    #[test]
    fn our_own_share_and_camera_come_decoded_out_of_the_video_output_until_they_are_removed() {
        const ONE: SenderId = SenderId(1);
        let (mut share, mut share_news) = LiveShareMedia::new();
        let mut share_node = StandInNode::new(&router());
        let pattern = CaptureTarget::Pattern {
            width: 320,
            height: 180,
            fps: 30,
            stress: false,
        };
        let spec = CaptureSpec {
            target: pattern,
            choice: EncoderChoice::Software,
            max_fps: 60,
            restore_token: None,
        };
        share.open_capture(CaptureId(1), &spec).unwrap();
        let plan = SourcePlan {
            capture: CaptureId(1),
            fps: 30,
            max_width: 1280,
            max_height: 720,
            max_bitrate: 1_100_000,
            codec: VideoCodec::H264,
            choice: EncoderChoice::Software,
            degrade: Degrade::Size,
        };
        share.build_source(SourceId(1), &plan);
        let built = next(&mut share_news, |input| match input {
            ShareInput::Source(_, built) => Some(built),
            _ => None,
        });
        built.unwrap();
        let stream = SourceBinding {
            tag: 3,
            stream_key: Some("k1".into()),
        };
        let opened = share.open_engine(ONE, params(&share_node, stream)).unwrap();
        share_node.connect(&opened.dtls_parameters);
        share.start(ONE, SourceId(1)).unwrap();

        let (mut camera, mut camera_news) = LiveCameraMedia::new();
        let mut camera_node = StandInNode::new(&router());
        camera
            .open_camera(CameraId(1), &CameraDevice::Synthetic)
            .unwrap();
        next(&mut camera_news, |input| {
            matches!(input, CameraInput::Device(..)).then_some(())
        });
        let webcam = SourceBinding {
            tag: 2,
            stream_key: None,
        };
        let opened = camera
            .open_engine(ONE, params(&camera_node, webcam))
            .unwrap();
        camera_node.connect(&opened.dtls_parameters);
        camera.start(ONE, CameraId(1)).unwrap();

        let share_stats = next(&mut share_news, |input| match input {
            ShareInput::Engine(_, event) => encodes(*event),
            _ => None,
        });
        let camera_stats = next(&mut camera_news, |input| match input {
            CameraInput::Engine(_, event) => encodes(*event),
            _ => None,
        });

        // Long after both began: what is shown goes on from a key frame asked for.
        let (mut watching, shown) = output();
        let mut media = LivePreview {
            share: &share,
            camera: &camera,
            video: Some(&mut watching),
        };
        let mut previews = Previews::new(7);
        previews.output(true, &mut media);
        let mut sinks = [
            (VideoSource::Screen, &share_stats, (320, 180)),
            (VideoSource::Camera, &camera_stats, (1280, 720)),
        ]
        .map(|(source, stats, size)| {
            previews.want(source, true);
            let sent = Sent::of(Some(ONE), Some(stats));
            let sink = previews.settle(source, sent, &mut media).expect("no sink");
            assert!(sink.0 >= FIRST_PREVIEW_SINK);
            (source, sink, sent, size)
        });
        for (_, sink, _, size) in &sinks {
            soon("decoded pictures", || Shown::count(&shown, *sink) >= 5);
            let pictures = shown.lock().unwrap().pictures[sink].clone();
            assert!(
                pictures.iter().any(|picture| picture == size),
                "{pictures:?}"
            );
        }
        let kinds: Vec<_> = {
            let rows = media.video.as_mut().unwrap().second(&Default::default());
            rows.iter().map(|row| (row.kind, row.client)).collect()
        };
        assert_eq!(kinds, [(VideoKind::Stream, 7), (VideoKind::Webcam, 7)]);

        // One goes and the other goes on.
        sinks.reverse();
        for (n, (source, sink, sent, _)) in sinks.iter().enumerate() {
            previews.want(*source, false);
            assert_eq!(previews.settle(*source, *sent, &mut media), None);
            assert!(!media.video.as_ref().unwrap().has(*sink));
            soon("its end at the output", || {
                shown.lock().unwrap().gone.contains(sink)
            });
            let ended = Shown::count(&shown, *sink);
            if let Some((_, other, ..)) = sinks.get(n + 1) {
                let before = Shown::count(&shown, *other);
                soon("more of the other", || {
                    Shown::count(&shown, *other) >= before + 5
                });
            }
            assert_eq!(Shown::count(&shown, *sink), ended);
        }

        share.close_engine(ONE);
        share.drop_capture(CaptureId(1));
        camera.close_engine(ONE);
        camera.close_camera(CameraId(1));
        soon("nothing is left", || {
            share.is_at_rest() && camera.is_at_rest()
        });
    }

    #[test]
    fn without_a_video_output_or_an_engine_nothing_is_shown_and_no_sink_is_left() {
        let (share, _share_news) = LiveShareMedia::new();
        let (camera, _camera_news) = LiveCameraMedia::new();
        let (mut watching, _shown) = output();
        let mut previews = Previews::new(7);
        let stats = Stats {
            codec: VideoCodec::H264.name(),
            ..Stats::default()
        };
        let sent = Sent::of(Some(SenderId(1)), Some(&stats));
        for source in [VideoSource::Screen, VideoSource::Camera] {
            let mut media = LivePreview {
                share: &share,
                camera: &camera,
                video: None,
            };
            previews.output(true, &mut media);
            previews.want(source, true);
            assert_eq!(previews.settle(source, sent, &mut media), None);
            // With an output the engine is missing.
            media.video = Some(&mut watching);
            previews.want(source, true);
            assert_eq!(previews.settle(source, sent, &mut media), None);
        }
        let rows = watching.second(&Default::default());
        assert!(rows.is_empty(), "a sink is left");
    }
}
