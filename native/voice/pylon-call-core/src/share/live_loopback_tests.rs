// The share with its real media side toward a stand-in for the node on loopback: its engines
// connect, its sources run, and what arrives is put together and opened as a viewer would.

use std::sync::MutexGuard;

use pylon_media::stand_in::{Seen, StandInNode, open_stream_frame};

use super::*;

/// The router of the test data with an entry for H264 High beside its Baseline one.
fn router_with_high() -> Value {
    let mut router = router();
    let codecs = router["codecs"].as_array_mut().unwrap();
    let baseline = codecs
        .iter()
        .position(|codec| codec["mimeType"] == "video/H264");
    let mut high = codecs[baseline.unwrap()].clone();
    high["parameters"]["profile-level-id"] = json!("640034");
    high["preferredPayloadType"] = json!(110);
    let mut resends = codecs[baseline.unwrap() + 1].clone();
    resends["parameters"]["apt"] = json!(110);
    resends["preferredPayloadType"] = json!(111);
    codecs.extend([high, resends]);
    router
}

/// A share toward a stand-in for the node, which connects when the server is asked to.
struct Call {
    world: World<Live>,
    node: Arc<Mutex<StandInNode>>,
}

impl Call {
    fn new(scripted: Scripted, software_only: bool) -> Self {
        let node = StandInNode::new(&router_with_high());
        let transport = node.transport().clone();
        let mut world = World::real(scripted, software_only, transport);
        let router = router_with_high();
        world.with(|share, cx| share.set_router_capabilities(router, cx));
        let node = Arc::new(Mutex::new(node));
        let connected = node.clone();
        world.server.connects = Some(Box::new(move |dtls| {
            connected.lock().unwrap().connect(dtls);
        }));
        Self { world, node }
    }

    fn node(&self) -> MutexGuard<'_, StandInNode> {
        self.node.lock().unwrap()
    }

    fn seen(&self) -> Seen {
        self.node().seen()
    }

    /// The SSRC the picture is sent on.
    fn picture(&self) -> u32 {
        let run = self.world.share.run.as_ref().unwrap();
        let rtp = &run.sender.as_ref().unwrap().rtp_parameters;
        rtp["encodings"][0]["ssrc"].as_u64().unwrap() as u32
    }

    fn until_live(&mut self) {
        self.world.until("it is live", |world| {
            matches!(world.share.shown, ShareState::Live { .. })
        });
    }

    /// Until `more` pictures have come beside those that had.
    fn until_more(&mut self, more: usize) {
        let ssrc = self.picture();
        let before = self.seen().ends(ssrc);
        let node = self.node.clone();
        self.world.until("more pictures", |_| {
            node.lock().unwrap().seen().ends(ssrc) >= before + more
        });
    }

    /// Every picture that came: whole, in sequence without a gap, opening with the key 1 or 2 of the
    /// stream `k1` and as no other stream's, sealed under one kid with rising counters, the first a
    /// key frame. How many of each key.
    fn check_pictures(&self, ssrc: u32) -> [usize; 2] {
        let seen = self.seen();
        assert!(seen.unbroken(ssrc), "a sequence number is missing");
        let mut last = None;
        let mut keyed = [0, 0];
        for frame in &seen.frames(ssrc) {
            let open = |epoch: u8, stream: &str| {
                open_stream_frame(epoch, &key(epoch).key, stream, &frame.data)
            };
            let opened = [open(1, "k1"), open(2, "k1")];
            let with = opened.iter().position(Option::is_some);
            let with = with.expect("a picture that opens");
            keyed[with] += 1;
            let (plain, kid, counter) = opened[with].clone().unwrap();
            assert_eq!(kid, 1);
            assert!(last.is_none_or(|last| counter > last), "{last:?} {counter}");
            if last.is_none() {
                let sps = plain
                    .windows(5)
                    .any(|w| w[..4] == [0, 0, 0, 1] && w[4] & 31 == 7);
                assert!(sps, "it begins with a key frame");
            }
            last = Some(counter);
            assert_eq!([open(1, "k2"), open(2, "k2")], [None, None]);
        }
        keyed
    }
}

fn a_share_a_viewer_can_watch(choice: EncoderChoice) {
    let scripted = Scripted::default();
    let sources = scripted.sources.clone();
    let mut call = Call::new(scripted, choice == EncoderChoice::Software);
    call.world.start(pattern(at(30, ShareSound::System)));
    call.until_live();
    let hardware = choice == EncoderChoice::Hardware;
    let state = call.world.share.shown.clone();
    assert!(
        matches!(&state, ShareState::Live { hardware: h, codec, width: 320, height: 180, .. }
            if *h == hardware && codec == "H264"),
        "{state:?}"
    );
    let ssrc = call.picture();
    call.until_more(5);
    let [under_the_first, 0] = call.check_pictures(ssrc) else {
        panic!("sealed under a key nobody has");
    };
    assert!(under_the_first > 5);
    let others = |seen: &Seen| seen.ssrcs().iter().filter(|other| **other != ssrc).count();
    assert_eq!(others(&call.seen()), 1, "the sound comes beside it");

    // Another rate: another source in the same engine, on the same stream.
    call.world.with(|share, cx| share.retune(slower(), cx));
    call.world.until("another source in the engine", |world| {
        world.given().is_some_and(|given| given.fps == 15)
    });
    soon("the end of the source before it", || sources.there() == 1);
    call.until_more(10);
    assert_eq!(call.picture(), ssrc);
    call.check_pictures(ssrc);

    // Another key, a lower cap and a key frame, all on the running stream.
    call.world.keys.epoch = Some(2);
    let made = call.world.share.stats().unwrap().key_frames_forced;
    call.world.with(|share, cx| {
        share.sending_key(Some(key(2)), cx);
        share.send_key_frame(cx);
        share.set_cap(400_000, true, cx);
    });
    call.world.until("the cap and the key frame", |world| {
        let stats = world.share.stats().unwrap();
        stats.target_bitrate_bps <= 400_000 && stats.key_frames_forced > made
    });
    assert!(call.check_pictures(ssrc)[1] > 0, "sealed with the next key");

    let shown = Arc::new(AtomicUsize::new(0));
    let tapped = shown.clone();
    let tap = move |_| {
        tapped.fetch_add(1, Ordering::SeqCst);
        true
    };
    let sender = call.world.share.sender().unwrap();
    let media = &call.world.media.media;
    media.set_preview_tap(sender, Some(Box::new(tap))).unwrap();

    call.world.with(|share, cx| share.pause(true, cx));
    // What was sealed before the pause still arrives.
    thread::sleep(Duration::from_millis(300));
    let paused = call.seen().ends(ssrc);
    let tapped = shown.load(Ordering::SeqCst);
    thread::sleep(Duration::from_millis(400));
    assert_eq!(call.seen().ends(ssrc), paused, "nothing comes while paused");
    assert!(shown.load(Ordering::SeqCst) > tapped, "the preview goes on");
    call.world.with(|share, cx| share.pause(false, cx));
    call.until_more(5);
    call.check_pictures(ssrc);

    call.world.stop_to_nothing();
    assert_eq!(sources.there(), 0);
    call.check_pictures(ssrc);
}

#[test]
fn a_pattern_encoded_on_the_cpu_can_be_watched_through_a_retune_and_a_pause() {
    a_share_a_viewer_can_watch(EncoderChoice::Software);
}

#[test]
fn a_pattern_encoded_on_the_gpu_can_be_watched_through_a_retune_and_a_pause() {
    if !video::share_codecs(EncoderChoice::Hardware).contains(&VideoCodec::H264) {
        eprintln!("skipped: this machine's GPU encodes no H264");
        return;
    }
    a_share_a_viewer_can_watch(EncoderChoice::Hardware);
}

#[test]
fn another_codec_is_another_stream_of_the_running_source() {
    let scripted = Scripted {
        codecs: vec![VideoCodec::H264High, VideoCodec::H264],
        ..Scripted::default()
    };
    let sources = scripted.sources.clone();
    let mut call = Call::new(scripted, true);
    call.world.start(pattern(at(30, ShareSound::Off)));
    call.until_live();
    call.until_more(5);
    let high = call.picture();
    call.check_pictures(high);
    let baseline = codecs(&[pylon_voice_signal::VideoCodec::H264]);
    call.world
        .with(|share, cx| share.set_codecs(Some(&baseline), cx));
    let before = call.world.share.sender();
    call.world.until(
        "the other codec",
        |world| matches!(&world.share.shown, ShareState::Live { codec, .. } if codec == "H264"),
    );
    assert_eq!(call.world.share.sender(), before);
    let next = call.picture();
    assert_ne!(next, high);
    call.until_more(5);
    call.check_pictures(next);
    assert_eq!(sources.made.load(Ordering::SeqCst), 1, "the source stays");
    call.world.stop_to_nothing();
}

/// A source that fails once `gate` is open.
struct Fails {
    source: Box<dyn Source>,
    gate: Arc<Gate>,
}

impl Source for Fails {
    fn run(&mut self, sink: FrameSink, control: &SourceControl) {
        thread::scope(|scope| {
            scope.spawn(|| {
                self.gate.pass();
                control.fail("the device is lost");
            });
            self.source.run(sink, control);
        });
    }
}

#[test]
fn a_running_source_that_fails_gives_way_to_one_on_the_cpu_on_the_same_stream() {
    let gate = Arc::new(Gate::default());
    let fails = gate.clone();
    let scripted = Scripted {
        build: Arc::new(move |capture, plan| {
            let on_the_cpu = SourcePlan {
                choice: EncoderChoice::Software,
                ..plan.clone()
            };
            let source = capture.source(&on_the_cpu)?;
            Ok(match plan.choice {
                EncoderChoice::Software => source,
                EncoderChoice::Hardware => Box::new(Fails {
                    source,
                    gate: fails.clone(),
                }),
            })
        }),
        ..Scripted::default()
    };
    let sources = scripted.sources.clone();
    let mut call = Call::new(scripted, false);
    call.world.start(pattern(at(30, ShareSound::Off)));
    call.until_live();
    let ssrc = call.picture();
    call.until_more(5);
    gate.open();
    call.world
        .until("a source on the CPU in the engine", |world| {
            world.given().unwrap().choice == EncoderChoice::Software
        });
    call.until_more(10);
    assert_eq!(call.picture(), ssrc);
    call.check_pictures(ssrc);
    soon("the end of the source that failed", || {
        sources.ended() == [0]
    });
    call.world.stop_to_nothing();
}

/// A source that comes back only once `gate` is open, whatever it is told.
struct Stuck(Arc<Gate>);

impl Source for Stuck {
    fn run(&mut self, _sink: FrameSink, _control: &SourceControl) {
        self.0.pass();
    }
}

#[test]
fn a_source_that_never_returns_holds_up_neither_the_one_in_its_place_nor_the_stop() {
    let gate = Arc::new(Gate::default());
    let stuck = gate.clone();
    let scripted = Scripted {
        build: Arc::new(move |capture, plan| match plan.fps {
            30 => Ok(Box::new(Stuck(stuck.clone()))),
            _ => capture.source(plan),
        }),
        ..Scripted::default()
    };
    let mut call = Call::new(scripted, true);
    call.world.start(pattern(at(30, ShareSound::Off)));
    call.world
        .until("a source in the engine", |world| world.given().is_some());
    gate.reached();
    call.world
        .with(|share, cx| share.retune(at(15, ShareSound::Off), cx));
    call.until_live();
    call.until_more(5);
    call.check_pictures(call.picture());

    call.world.stop();
    call.world
        .until("the node and the backend have it back", |world| {
            world.server.transports.is_empty() && world.server.streams.is_empty()
        });
    assert_eq!(call.world.keys.held.len(), 1);
    assert_eq!(call.world.next_deadline(), CLOSE_LIMIT);
    assert!(call.world.keys.held.is_empty());
    assert_eq!(call.world.share.shown, ShareState::Off);
    assert!(!call.world.media.media.is_at_rest(), "it is left behind");
    gate.open();
    call.world
        .until("nothing is left", |world| world.media.media.is_at_rest());
}
