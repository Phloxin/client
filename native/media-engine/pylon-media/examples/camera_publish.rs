// A camera that is no camera, published in a private PipeWire instance, so that opening, reading and
// losing a camera on Linux runs as it does with a real one; and a reader that opens it as the client
// does and judges what it gets. Best built with --release: the pictures are made on the CPU.
//
//   camera_publish [--name pylon-test-camera] [--format yuy2|nv12|i420|mjpg] [--seconds S]
//                  [--then silent|broken|gone --after S]
//       Publishes the test pattern as a video source at 1280x720 and 30 a second in `--format`, among
//       modes that are to be passed over, until it is stopped. With --then it gives no more
//       pictures, or none that can be read, or ends, S seconds after its first picture.
//   camera_publish list
//       The cameras the client would list.
//   camera_publish receive [--name pylon-test-camera] [--seconds S] [--times N] [--until-ended]
//                          [--linger S]
//       Opens it (N times one after the other), reads for S seconds each, and says how many pictures
//       came, how far apart, how old, and how far the pattern's bars are off. With --until-ended it
//       goes on until the camera ends, with --linger it stays S seconds with the camera closed. Exit 1 when a picture was wrong or too few came.
//
// Each line on stdout is JSON with the time `t` in milliseconds since 1970.
//
// Runs only inside the harness's private instance (e2e/rig/in-private.sh): it exits with 97 unless
// PYLON_RIG_DIR is set and the PipeWire that answers carries that rig's marker. No real camera and
// no desktop session can be reached with it.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    linux::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("camera_publish: for Linux only, where cameras come from PipeWire");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        cell::{Cell, RefCell},
        io::Cursor,
        process::ExitCode,
        ptr,
        rc::Rc,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use ffmpeg_sys_next as ff;
    use pipewire as pw;
    use pw::spa::{
        self,
        param::{
            ParamType,
            format::{MediaSubtype, MediaType},
            video::VideoFormat,
        },
        pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value, deserialize::PodDeserializer, serialize::PodSerializer},
        sys as spa_sys,
        utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes},
    };
    use pylon_media::{
        SourceControl,
        video::{
            FrameProducer, PatternKind, Produced,
            camera::{CameraEvent, I420Frame, list_cameras, open_camera},
            software::MemoryPattern,
        },
    };
    use serde_json::{Value as Json, json};

    type Failure = Box<dyn std::error::Error>;

    const NAME: &str = "pylon-test-camera";
    const WIDTH: usize = 1280;
    const HEIGHT: usize = 720;
    const FPS: u32 = 30;
    /// What the harness's in-private.sh asks of an instance.
    const MARKER: &str = "pylon.private-instance";

    /// Red, green and blue of the pattern's seven bars, left to right.
    const BARS: [[f64; 3]; 7] = [
        [191.0, 191.0, 191.0],
        [191.0, 191.0, 0.0],
        [0.0, 191.0, 191.0],
        [0.0, 191.0, 0.0],
        [191.0, 0.0, 191.0],
        [191.0, 0.0, 0.0],
        [0.0, 0.0, 191.0],
    ];

    fn say(mut line: Json) {
        line["t"] = json!(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64);
        println!("{line}");
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Format {
        Yuy2,
        Nv12,
        I420,
        Mjpg,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Then {
        Silent,
        Broken,
        Gone,
    }

    struct Options {
        command: String,
        name: String,
        format: Format,
        seconds: Option<u64>,
        then: Option<Then>,
        after: u64,
        times: u32,
        until_ended: bool,
        linger: u64,
    }

    fn options() -> Result<Options, Failure> {
        let mut options = Options { command: "publish".into(), name: NAME.into(), format: Format::Yuy2, seconds: None, then: None, after: 5, times: 1, until_ended: false, linger: 0 };
        let mut args = std::env::args().skip(1).peekable();
        if let Some(command) = args.next_if(|arg| !arg.starts_with('-')) {
            options.command = command;
        }
        while let Some(flag) = args.next() {
            if flag == "--until-ended" {
                options.until_ended = true;
                continue;
            }
            let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
            match flag.as_str() {
                "--name" => options.name = value,
                "--seconds" => options.seconds = Some(value.parse()?),
                "--after" => options.after = value.parse()?,
                "--linger" => options.linger = value.parse()?,
                "--times" => options.times = value.parse()?,
                "--format" => {
                    options.format = match value.as_str() {
                        "yuy2" => Format::Yuy2,
                        "nv12" => Format::Nv12,
                        "i420" => Format::I420,
                        "mjpg" => Format::Mjpg,
                        _ => return Err(format!("no format {value}: yuy2, nv12, i420 or mjpg").into()),
                    }
                }
                "--then" => {
                    options.then = Some(match value.as_str() {
                        "silent" => Then::Silent,
                        "broken" => Then::Broken,
                        "gone" => Then::Gone,
                        _ => return Err(format!("no end {value}: silent, broken or gone").into()),
                    })
                }
                _ => return Err(format!("unknown argument {flag}").into()),
            }
        }
        Ok(options)
    }

    pub fn main() -> ExitCode {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
            .with_writer(std::io::stderr)
            .init();
        let options = match options() {
            Ok(options) => options,
            Err(error) => {
                eprintln!("camera_publish: {error}");
                return ExitCode::from(2);
            }
        };
        if let Err(error) = is_private() {
            eprintln!("camera_publish: REFUSED: {error}");
            return ExitCode::from(97);
        }
        let done = match options.command.as_str() {
            "publish" => publish(&options).map(|()| true),
            "list" => list(),
            "receive" => receive(&options),
            other => Err(format!("no command {other}: list, receive, or none to publish").into()),
        };
        match done {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
            Err(error) => {
                eprintln!("camera_publish: {error}");
                ExitCode::FAILURE
            }
        }
    }

    // ─── Where it may run ────────────────────────────────────────────

    /// An error unless the PipeWire that a client reaches from here is the rig's of PYLON_RIG_DIR.
    fn is_private() -> Result<(), Failure> {
        let rig = std::env::var("PYLON_RIG_DIR").map_err(|_| "PYLON_RIG_DIR is not set: run it through e2e/rig/in-private.sh")?;
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let marker = Rc::new(RefCell::new(None));
        let _listener = core
            .add_listener_local()
            .info({
                let marker = marker.clone();
                move |info| *marker.borrow_mut() = info.props().and_then(|props| props.get(MARKER)).map(str::to_owned)
            })
            .done({
                let mainloop = mainloop.clone();
                move |_, _| mainloop.quit()
            })
            .register();
        core.sync(0)?;
        let limit = mainloop.loop_().add_timer({
            let mainloop = mainloop.clone();
            move |_| mainloop.quit()
        });
        limit.update_timer(Some(Duration::from_secs(3)), None).into_result()?;
        mainloop.run();
        match marker.borrow().as_deref() {
            Some(marker) if marker == format!("pylon-rig:{rig}") => Ok(()),
            Some(marker) => Err(format!("the PipeWire that answers is another rig's ({marker}, not {rig})").into()),
            None => Err("the PipeWire that answers is no rig's".into()),
        }
    }

    // ─── The camera ──────────────────────────────────────────────────

    fn property(key: u32, value: Value) -> Property {
        Property { key, flags: PropertyFlags::empty(), value }
    }

    fn serialize(object: Object) -> Result<Vec<u8>, Failure> {
        let (cursor, _) = PodSerializer::serialize(Cursor::new(Vec::new()), &Value::Object(object)).map_err(|e| format!("pod: {e:?}"))?;
        Ok(cursor.into_inner())
    }

    fn pods(bytes: &[Vec<u8>]) -> Result<Vec<&Pod>, Failure> {
        bytes.iter().map(|bytes| Pod::from_bytes(bytes).ok_or_else(|| "pod".into())).collect()
    }

    fn id_of(format: Format) -> Option<VideoFormat> {
        match format {
            Format::Yuy2 => Some(VideoFormat::YUY2),
            Format::Nv12 => Some(VideoFormat::NV12),
            Format::I420 => Some(VideoFormat::I420),
            Format::Mjpg => None,
        }
    }

    /// One mode as a camera lists it: a size, and the rates it has at that size.
    fn mode(format: Format, (width, height): (usize, usize), rates: &[u32]) -> Result<Vec<u8>, Failure> {
        let subtype = if format == Format::Mjpg { MediaSubtype::Mjpg } else { MediaSubtype::Raw };
        let mut properties = vec![
            property(spa_sys::SPA_FORMAT_mediaType, Value::Id(Id(MediaType::Video.as_raw()))),
            property(spa_sys::SPA_FORMAT_mediaSubtype, Value::Id(Id(subtype.as_raw()))),
        ];
        properties.extend(id_of(format).map(|id| property(spa_sys::SPA_FORMAT_VIDEO_format, Value::Id(Id(id.as_raw())))));
        let rates: Vec<Fraction> = rates.iter().map(|&num| Fraction { num, denom: 1 }).collect();
        properties.push(property(spa_sys::SPA_FORMAT_VIDEO_size, Value::Rectangle(Rectangle { width: width as u32, height: height as u32 })));
        properties.push(property(
            spa_sys::SPA_FORMAT_VIDEO_framerate,
            Value::Choice(ChoiceValue::Fraction(Choice(ChoiceFlags::empty(), ChoiceEnum::Enum { default: rates[0], alternatives: rates }))),
        ));
        serialize(Object { type_: SpaTypes::ObjectParamFormat.as_raw(), id: ParamType::EnumFormat.as_raw(), properties })
    }

    /// As a webcam lists them: the wanted mode behind a small one that comes first, a larger one, and
    /// for MJPG an uncompressed one that is too slow.
    fn modes(format: Format) -> Result<Vec<Vec<u8>>, Failure> {
        let mut modes = vec![mode(Format::Yuy2, (640, 480), &[30, 15])?];
        if format == Format::Mjpg {
            modes.push(mode(Format::Yuy2, (WIDTH, HEIGHT), &[10, 5])?);
            modes.push(mode(Format::Mjpg, (1920, 1080), &[30])?);
        } else {
            modes.push(mode(Format::Mjpg, (WIDTH, HEIGHT), &[30])?);
            modes.push(mode(format, (1920, 1080), &[30, 5])?);
        }
        modes.push(mode(format, (WIDTH, HEIGHT), &[60, FPS, 15])?);
        Ok(modes)
    }

    fn buffers(size: usize, stride: usize) -> Result<Vec<Vec<u8>>, Failure> {
        // One kind of memory, stated as the only one: who watches has to take it among those it can.
        let types = 1 << spa_sys::SPA_DATA_MemFd;
        let buffers = vec![
            property(spa_sys::SPA_PARAM_BUFFERS_buffers, Value::Int(4)),
            property(spa_sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
            property(spa_sys::SPA_PARAM_BUFFERS_size, Value::Int(size as i32)),
            property(spa_sys::SPA_PARAM_BUFFERS_stride, Value::Int(stride as i32)),
            property(spa_sys::SPA_PARAM_BUFFERS_dataType, Value::Int(types)),
        ];
        let header = vec![
            property(spa_sys::SPA_PARAM_META_type, Value::Id(Id(spa_sys::SPA_META_Header))),
            property(spa_sys::SPA_PARAM_META_size, Value::Int(size_of::<spa_sys::spa_meta_header>() as i32)),
        ];
        Ok(vec![
            serialize(Object { type_: SpaTypes::ObjectParamBuffers.as_raw(), id: ParamType::Buffers.as_raw(), properties: buffers })?,
            serialize(Object { type_: SpaTypes::ObjectParamMeta.as_raw(), id: ParamType::Meta.as_raw(), properties: header })?,
        ])
    }

    /// A picture in the camera's format, for the loop to hand on.
    struct Painted {
        bytes: Vec<u8>,
        at: Instant,
    }

    /// What draws the pictures, on a thread of its own while somebody watches.
    struct Painter {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Painter {
        fn start(format: Format, out: pw::channel::Sender<Painted>) -> Painter {
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = stop.clone();
            let thread = std::thread::spawn(move || {
                if let Err(error) = paint(format, &stopped, &out) {
                    eprintln!("camera_publish: {error}");
                    std::process::exit(1);
                }
            });
            Painter { stop, thread: Some(thread) }
        }
    }

    impl Drop for Painter {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn paint(format: Format, stop: &AtomicBool, out: &pw::channel::Sender<Painted>) -> Result<(), Failure> {
        let mut pattern = MemoryPattern::new(WIDTH as u32, HEIGHT as u32, FPS, false, PatternKind::Screen)?;
        let control = SourceControl::default();
        let mut jpeg = if format == Format::Mjpg { Some(Jpeg::new()?) } else { None };
        while !stop.load(Ordering::Relaxed) {
            let Produced::Frame(frame) = pattern.next_frame(&control, Instant::now())? else { return Ok(()) };
            let planes = Planes::of(frame.bytes(), frame.stride, format);
            let bytes = match &mut jpeg {
                Some(jpeg) => jpeg.encode(&planes)?,
                None => planes.packed(format),
            };
            if out.send(Painted { bytes, at: frame.capture_time }).is_err() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// Y for every pixel, U and V for two beside each other, in BT.601: in full range for MJPG, else
    /// limited, as a camera has them that says nothing of its colours.
    struct Planes {
        y: Vec<u8>,
        u: Vec<u8>,
        v: Vec<u8>,
    }

    impl Planes {
        fn of(bgrx: &[u8], stride: usize, format: Format) -> Planes {
            let (black, luma, chroma) = if format == Format::Mjpg { (0.0, 1.0, 1.0) } else { (16.0, 219.0 / 255.0, 224.0 / 255.0) };
            let fixed = |weights: [f64; 3], scale: f64| weights.map(|weight| (weight * scale * 65536.0).round() as i32);
            // Of blue, green and red.
            let to_y = fixed([0.114, 0.587, 0.299], luma);
            let to_u = fixed([0.5, -0.587 / 1.772, -0.299 / 1.772], chroma);
            let to_v = fixed([-0.114 / 1.402, -0.587 / 1.402, 0.5], chroma);
            let sum = |weights: [i32; 3], pixel: [i32; 3]| weights[0] * pixel[0] + weights[1] * pixel[1] + weights[2] * pixel[2];
            let (y_bias, chroma_bias) = (((black + 0.5) * 65536.0) as i32, (128 << 17) + (1 << 16));
            let mut planes = Planes { y: Vec::with_capacity(WIDTH * HEIGHT), u: Vec::with_capacity(WIDTH * HEIGHT / 2), v: Vec::with_capacity(WIDTH * HEIGHT / 2) };
            for line in bgrx.chunks(stride).take(HEIGHT) {
                for pair in line[..WIDTH * 4].as_chunks::<8>().0 {
                    let [left, right] = [0, 4].map(|at| [0, 1, 2].map(|c| i32::from(pair[at + c])));
                    planes.y.extend([left, right].map(|pixel| ((sum(to_y, pixel) + y_bias) >> 16).clamp(0, 255) as u8));
                    let both = [0, 1, 2].map(|c| left[c] + right[c]);
                    planes.u.push(((sum(to_u, both) + chroma_bias) >> 17).clamp(0, 255) as u8);
                    planes.v.push(((sum(to_v, both) + chroma_bias) >> 17).clamp(0, 255) as u8);
                }
            }
            planes
        }

        /// The picture in one of the uncompressed formats, its lines right behind each other.
        fn packed(&self, format: Format) -> Vec<u8> {
            if format == Format::Yuy2 {
                let chroma = self.u.iter().zip(&self.v);
                return self.y.as_chunks::<2>().0.iter().zip(chroma).flat_map(|(y, (u, v))| [y[0], *u, y[1], *v]).collect();
            }
            // Of two lines' chroma the mean.
            let half = |plane: &[u8]| -> Vec<u8> {
                let pairs = plane.chunks(WIDTH);
                pairs.flat_map(|lines| (0..WIDTH / 2).map(|x| (u16::from(lines[x]) + u16::from(lines[x + WIDTH / 2])).div_ceil(2) as u8)).collect()
            };
            let (u, v) = (half(&self.u), half(&self.v));
            let mut bytes = self.y.clone();
            if format == Format::Nv12 {
                bytes.extend(u.iter().zip(&v).flat_map(|(u, v)| [*u, *v]));
            } else {
                bytes.extend(u);
                bytes.extend(v);
            }
            bytes
        }
    }

    /// FFmpeg's MJPG encoder, 4:2:2 as most webcams have it.
    struct Jpeg {
        codec: *mut ff::AVCodecContext,
        frame: *mut ff::AVFrame,
        packet: *mut ff::AVPacket,
    }

    impl Jpeg {
        fn new() -> Result<Jpeg, Failure> {
            // SAFETY: each object is checked before it is used and freed by the drop.
            unsafe {
                let encoder = ff::avcodec_find_encoder_by_name(c"mjpeg".as_ptr());
                if encoder.is_null() {
                    return Err("this FFmpeg has no mjpeg encoder".into());
                }
                let jpeg = Jpeg { codec: ff::avcodec_alloc_context3(encoder), frame: ff::av_frame_alloc(), packet: ff::av_packet_alloc() };
                if jpeg.codec.is_null() || jpeg.frame.is_null() || jpeg.packet.is_null() {
                    return Err("FFmpeg has no memory".into());
                }
                let (codec, frame) = (&mut *jpeg.codec, &mut *jpeg.frame);
                (codec.width, codec.height, codec.pix_fmt) = (WIDTH as i32, HEIGHT as i32, ff::AVPixelFormat::AV_PIX_FMT_YUV422P);
                codec.time_base = ff::AVRational { num: 1, den: FPS as i32 };
                codec.color_range = ff::AVColorRange::AVCOL_RANGE_JPEG;
                let fixed_quality: i32 = ff::AV_CODEC_FLAG_QSCALE as _;
                codec.flags |= fixed_quality;
                codec.global_quality = ff::FF_QP2LAMBDA * 3;
                codec.thread_count = 1;
                check(ff::avcodec_open2(jpeg.codec, encoder, ptr::null_mut()), "open the mjpeg encoder")?;
                (frame.width, frame.height, frame.format) = (codec.width, codec.height, codec.pix_fmt as i32);
                frame.color_range = codec.color_range;
                frame.quality = codec.global_quality;
                check(ff::av_frame_get_buffer(jpeg.frame, 0), "picture")?;
                Ok(jpeg)
            }
        }

        fn encode(&mut self, planes: &Planes) -> Result<Vec<u8>, Failure> {
            // SAFETY: the frame has three planes of the size set, whose lines are written within their
            // length; the packet is the encoder's until it is unreferenced.
            unsafe {
                check(ff::av_frame_make_writable(self.frame), "picture")?;
                for (n, (plane, width)) in [(&planes.y, WIDTH), (&planes.u, WIDTH / 2), (&planes.v, WIDTH / 2)].into_iter().enumerate() {
                    let (to, stride) = ((*self.frame).data[n], (*self.frame).linesize[n] as usize);
                    for (y, line) in plane.chunks(width).enumerate() {
                        ptr::copy_nonoverlapping(line.as_ptr(), to.add(y * stride), width);
                    }
                }
                check(ff::avcodec_send_frame(self.codec, self.frame), "encode")?;
                check(ff::avcodec_receive_packet(self.codec, self.packet), "encoded")?;
                let bytes = std::slice::from_raw_parts((*self.packet).data, (*self.packet).size as usize).to_vec();
                ff::av_packet_unref(self.packet);
                Ok(bytes)
            }
        }
    }

    impl Drop for Jpeg {
        fn drop(&mut self) {
            // SAFETY: each is owned here, and null is allowed.
            unsafe {
                ff::av_packet_free(&mut self.packet);
                ff::av_frame_free(&mut self.frame);
                ff::avcodec_free_context(&mut self.codec);
            }
        }
    }

    fn check(code: i32, what: &str) -> Result<(), Failure> {
        if code < 0 { Err(format!("{what}: FFmpeg error {code}").into()) } else { Ok(()) }
    }

    fn publish(options: &Options) -> Result<(), Failure> {
        let format = options.format;
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let stream = pw::stream::StreamRc::new(
            core.clone(),
            &options.name,
            pw::properties::properties! {
                *pw::keys::MEDIA_TYPE => "Video",
                *pw::keys::MEDIA_CLASS => "Video/Source",
                *pw::keys::MEDIA_ROLE => "Camera",
                *pw::keys::NODE_NAME => options.name.as_str(),
                *pw::keys::NODE_DESCRIPTION => format!("Test camera {}", options.name),
            },
        )?;

        let painted: Rc<RefCell<Option<Painted>>> = Rc::default();
        let painter: Rc<RefCell<Option<Painter>>> = Rc::default();
        let (out, pictures) = pw::channel::channel::<Painted>();
        let first: Rc<Cell<Option<Instant>>> = Rc::default();
        let (then, after) = (options.then, Duration::from_secs(options.after));

        let _pictures = pictures.attach(mainloop.loop_(), {
            let (stream, painted, first) = (stream.clone(), painted.clone(), first.clone());
            move |picture| {
                let since = first.get().unwrap_or_else(|| {
                    first.set(Some(Instant::now()));
                    Instant::now()
                });
                let over = since.elapsed() >= after;
                if over && then == Some(Then::Silent) {
                    return;
                }
                if over && then == Some(Then::Gone) {
                    say(json!({ "event": "gone" }));
                    std::process::exit(0);
                }
                *painted.borrow_mut() = Some(if over && then == Some(Then::Broken) { Painted { bytes: vec![0; 1000], ..picture } } else { picture });
                if let Err(error) = stream.trigger_process() {
                    eprintln!("camera_publish: trigger: {error}");
                }
            }
        });

        let stride = match format {
            Format::Yuy2 => WIDTH * 2,
            Format::Nv12 | Format::I420 => WIDTH,
            Format::Mjpg => 0,
        };
        let _listener = stream
            .add_local_listener_with_user_data(())
            .state_changed({
                let painter = painter.clone();
                move |_, _, old, new| {
                    say(json!({ "event": "state", "from": format!("{old:?}"), "to": format!("{new:?}") }));
                    let running = new == pw::stream::StreamState::Streaming;
                    if let pw::stream::StreamState::Error(error) = new {
                        eprintln!("camera_publish: {error}");
                        std::process::exit(1);
                    }
                    *painter.borrow_mut() = running.then(|| Painter::start(format, out.clone()));
                }
            })
            .param_changed(move |stream, _, id, pod| {
                let Some(pod) = pod.filter(|_| id == ParamType::Format.as_raw()) else { return };
                let agreed = agreed(pod);
                let is_drawn = agreed == drawn(format);
                say(json!({ "event": "format", "is_the_wanted_mode": is_drawn }));
                if !is_drawn {
                    eprintln!("camera_publish: asked for {agreed:?}, and only {:?} is drawn", drawn(format));
                    std::process::exit(1);
                }
                let asked = buffers(WIDTH * HEIGHT * 2, stride).and_then(|bytes| Ok(stream.update_params(&mut pods(&bytes)?)?));
                if let Err(error) = asked {
                    eprintln!("camera_publish: buffers: {error}");
                }
            })
            .process(move |stream, _| {
                let Some(picture) = painted.borrow_mut().take() else { return };
                // SAFETY: dequeued, written and queued on this thread; the block is mapped and the bytes
                // written stay within it.
                unsafe {
                    let buffer = stream.dequeue_raw_buffer();
                    if buffer.is_null() {
                        return;
                    }
                    let spa = &*(*buffer).buffer;
                    let block = &mut *spa.datas;
                    let length = picture.bytes.len().min(block.maxsize as usize);
                    if !block.data.is_null() {
                        ptr::copy_nonoverlapping(picture.bytes.as_ptr(), block.data.cast::<u8>(), length);
                    }
                    *block.chunk = spa_sys::spa_chunk { offset: 0, size: length as u32, stride: stride as i32, flags: 0 };
                    let metas: &[spa_sys::spa_meta] = if spa.metas.is_null() { &[] } else { std::slice::from_raw_parts(spa.metas, spa.n_metas as usize) };
                    for meta in metas.iter().filter(|meta| meta.type_ == spa_sys::SPA_META_Header && !meta.data.is_null()) {
                        let header = &mut *meta.data.cast::<spa_sys::spa_meta_header>();
                        let now = pw::sys::pw_stream_get_nsec(stream.as_raw_ptr());
                        header.pts = now as i64 - picture.at.elapsed().as_nanos() as i64;
                        header.flags = 0;
                    }
                    stream.queue_raw_buffer(buffer);
                }
            })
            .register()?;

        let modes = modes(format)?;
        // It keeps the time, as a camera does; nobody is looked for to watch it.
        let flags = pw::stream::StreamFlags::DRIVER | pw::stream::StreamFlags::MAP_BUFFERS;
        stream.connect(spa::utils::Direction::Output, None, flags, &mut pods(&modes)?)?;
        say(json!({ "event": "publishing", "name": options.name, "format": format!("{format:?}"), "pid": std::process::id() }));

        let limit = mainloop.loop_().add_timer({
            let mainloop = mainloop.clone();
            move |_| mainloop.quit()
        });
        if let Some(seconds) = options.seconds {
            limit.update_timer(Some(Duration::from_secs(seconds.max(1))), None).into_result()?;
        }
        mainloop.run();
        painter.borrow_mut().take();
        stream.disconnect()?;
        Ok(())
    }

    /// The one value of a property that was agreed on.
    fn fixed(value: &Value) -> Value {
        match value {
            Value::Choice(ChoiceValue::Rectangle(Choice(_, ChoiceEnum::None(size)))) => Value::Rectangle(*size),
            Value::Choice(ChoiceValue::Fraction(Choice(_, ChoiceEnum::None(rate)))) => Value::Fraction(*rate),
            Value::Choice(ChoiceValue::Id(Choice(_, ChoiceEnum::None(id)))) => Value::Id(*id),
            other => other.clone(),
        }
    }

    /// The properties agreed on that `mode` states, which are all that tell one mode from another.
    fn agreed(pod: &Pod) -> Vec<(u32, Value)> {
        let keys = [spa_sys::SPA_FORMAT_mediaSubtype, spa_sys::SPA_FORMAT_VIDEO_format, spa_sys::SPA_FORMAT_VIDEO_size, spa_sys::SPA_FORMAT_VIDEO_framerate];
        let Ok((_, Value::Object(object))) = PodDeserializer::deserialize_any_from(pod.as_bytes()) else { return Vec::new() };
        let mut agreed: Vec<_> = object.properties.iter().filter(|property| keys.contains(&property.key)).map(|property| (property.key, fixed(&property.value))).collect();
        agreed.sort_by_key(|(key, _)| *key);
        agreed
    }

    /// The same of the mode that is drawn.
    fn drawn(format: Format) -> Vec<(u32, Value)> {
        let subtype = if format == Format::Mjpg { MediaSubtype::Mjpg } else { MediaSubtype::Raw };
        let mut drawn = vec![(spa_sys::SPA_FORMAT_mediaSubtype, Value::Id(Id(subtype.as_raw())))];
        drawn.extend(id_of(format).map(|id| (spa_sys::SPA_FORMAT_VIDEO_format, Value::Id(Id(id.as_raw())))));
        drawn.push((spa_sys::SPA_FORMAT_VIDEO_size, Value::Rectangle(Rectangle { width: WIDTH as u32, height: HEIGHT as u32 })));
        drawn.push((spa_sys::SPA_FORMAT_VIDEO_framerate, Value::Fraction(Fraction { num: FPS, denom: 1 })));
        drawn
    }

    // ─── Whoever watches it ──────────────────────────────────────────

    fn list() -> Result<bool, Failure> {
        let cameras: Vec<Json> = list_cameras()?.into_iter().map(|camera| json!({ "id": camera.id, "name": camera.name })).collect();
        say(json!({ "event": "cameras", "cameras": cameras }));
        Ok(true)
    }

    fn receive(options: &Options) -> Result<bool, Failure> {
        let mut good = true;
        for _ in 0..options.times.max(1) {
            good &= receive_once(options)?;
        }
        std::thread::sleep(Duration::from_secs(options.linger));
        Ok(good)
    }

    fn receive_once(options: &Options) -> Result<bool, Failure> {
        let is_listed = list_cameras()?.iter().any(|camera| camera.id == options.name);
        let began = Instant::now();
        let mut camera = open_camera(&options.name, |event| {
            say(match event {
                CameraEvent::Ready { width, height, fps, format } => json!({ "event": "ready", "width": width, "height": height, "fps": fps, "format": format }),
                CameraEvent::Ended(reason) => json!({ "event": "ended", "reason": reason }),
            });
        })?;
        say(json!({ "event": "open", "ms": began.elapsed().as_millis() as u64 }));

        let length = Duration::from_secs(options.seconds.unwrap_or(5));
        let (mut arrivals, mut ages, mut worst, mut bars) = (Vec::new(), Vec::new(), 0.0f64, 0);
        let mut end = None;
        while options.until_ended || arrivals.first().is_none_or(|first: &Instant| first.elapsed() < length) {
            match camera.next(Instant::now() + Duration::from_millis(20)) {
                Ok(Produced::Frame(frame)) => {
                    arrivals.push(Instant::now());
                    ages.push(frame.capture_time.elapsed());
                    if let Some(off) = bars_off(&frame) {
                        bars += 1;
                        worst = worst.max(off);
                    }
                }
                Ok(Produced::Idle) => {}
                Ok(Produced::End) => {
                    end = Some("gone".to_owned());
                    break;
                }
                Err(error) => {
                    end = Some(error.to_string());
                    break;
                }
            }
        }
        let closing = Instant::now();
        drop(camera);
        let closed = closing.elapsed();
        let ms = |span: Duration| (span.as_secs_f64() * 10_000.0).round() / 10.0;
        let span = arrivals.last().zip(arrivals.first()).map_or(Duration::ZERO, |(last, first)| *last - *first);
        let rate = if span.is_zero() { 0.0 } else { (arrivals.len() - 1) as f64 / span.as_secs_f64() };
        let gap = arrivals.windows(2).map(|pair| pair[1] - pair[0]).max().unwrap_or_default();
        ages.sort();
        say(json!({
            "event": "received", "listed": is_listed, "threads": std::fs::read_dir("/proc/self/task")?.count(), "pictures": arrivals.len(), "per_second": (rate * 100.0).round() / 100.0, "longest_gap_ms": ms(gap),
            "age_ms": { "median": ages.get(ages.len() / 2).copied().map(ms), "most": ages.last().copied().map(ms) },
            "bars_seen": bars, "worst_off": (worst * 100.0).round() / 100.0, "end": end, "close_ms": ms(closed),
        }));
        let right = is_listed && bars > 0 && worst <= 3.0;
        Ok(right && (options.until_ended == end.is_some()) && (options.until_ended || (rate - f64::from(FPS)).abs() <= 1.0))
    }

    /// How far the middle of the worst of the pattern's bars is off, in steps of 256, in any of Y, U and
    /// V in BT.709 and limited range. None for a picture without the bars.
    fn bars_off(frame: &I420Frame) -> Option<f64> {
        let planes = frame.picture.planes();
        let y = planes[0].height * 42 / 100;
        let mut worst = 0.0f64;
        for (n, [r, g, b]) in BARS.into_iter().enumerate() {
            let x = (2 * n + 1) * planes[0].width / 14;
            let luma = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255.0;
            let wanted = [16.0 + 219.0 * luma, 128.0 + 224.0 * (b / 255.0 - luma) / 1.8556, 128.0 + 224.0 * (r / 255.0 - luma) / 1.5748];
            let is = [planes[0].line(y)[x], planes[1].line(y / 2)[x / 2], planes[2].line(y / 2)[x / 2]];
            for (is, wanted) in is.into_iter().zip(wanted) {
                worst = worst.max((f64::from(is) - wanted).abs());
            }
        }
        (worst < 60.0).then_some(worst)
    }
}
