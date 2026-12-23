// The machine's real camera: listed, opened, read for some seconds, closed, and opened again and
// again. Run in the desktop session, on Windows:
//   cargo run --release -p pylon-media --features capture --example p3_camera -- list
//   cargo run --release -p pylon-media --features capture --example p3_camera -- <folder> [camera's id]
//
// Into <folder> goes one picture, camera.bmp. Whether the camera is in use is asked of Windows, which
// keeps for each program when it last began and ended to use one. Exit status 1 when a check fails.

#[cfg(not(all(windows, feature = "capture")))]
fn main() {
    eprintln!("p3_camera runs on Windows with the capture feature only");
    std::process::exit(2);
}

#[cfg(all(windows, feature = "capture"))]
fn main() {
    imp::run();
}

#[cfg(all(windows, feature = "capture"))]
mod imp {
    use std::{
        path::Path,
        process::Command,
        sync::mpsc::{self, Receiver},
        time::{Duration, Instant},
    };

    use ::windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    use pylon_media::video::{
        Produced,
        camera::{Camera, CameraEvent, I420Frame, list_cameras, open_camera},
        software::picture::I420,
    };

    /// How long the camera is read for its rate.
    const WATCHED: Duration = Duration::from_secs(10);
    /// How often it is opened and closed again.
    const TIMES: u32 = 20;

    pub fn run() {
        let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_ansi(false).init();
        let args: Vec<String> = std::env::args().skip(1).collect();
        let is_well = match args.first().map(String::as_str) {
            Some("list") => list().is_some(),
            Some(folder) => drive(Path::new(folder), args.get(1)),
            None => {
                eprintln!("p3_camera list | <folder> [camera's id]");
                std::process::exit(2);
            }
        };
        if !is_well {
            std::process::exit(1);
        }
    }

    struct Checks {
        failed: u32,
    }

    impl Checks {
        fn check(&mut self, what: &str, is_so: bool) {
            println!("{} {what}", if is_so { "PASS" } else { "FAIL" });
            self.failed += u32::from(!is_so);
        }
    }

    fn list() -> Option<String> {
        let before = usage();
        let began = Instant::now();
        let cameras = list_cameras();
        println!("listed in {:.1} ms; Windows' record of our use: before {before:?}, after {:?}", ms(began.elapsed()), usage());
        match cameras {
            Ok(cameras) => {
                cameras.iter().for_each(|camera| println!("  \"{}\"  {}", camera.name, camera.id));
                cameras.into_iter().next().map(|camera| camera.id)
            }
            Err(e) => {
                println!("  {e}");
                None
            }
        }
    }

    fn ms(time: Duration) -> f64 {
        time.as_secs_f64() * 1000.0
    }

    /// When this program last began and ended to use a camera, as Windows has it: an end of 0 while it
    /// does. `None` when it never did.
    fn usage() -> Option<(u64, u64)> {
        const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam\NonPackaged";
        let told = Command::new("reg").args(["query", KEY, "/s"]).output().ok()?;
        let told = String::from_utf8_lossy(&told.stdout).into_owned();
        let ours: Vec<&str> = told.lines().skip_while(|line| !(line.starts_with("HKEY") && line.contains("p3_camera.exe"))).skip(1).take_while(|line| !line.starts_with("HKEY")).collect();
        let value = |name: &str| {
            let line = ours.iter().find(|line| line.trim_start().starts_with(name))?;
            u64::from_str_radix(line.rsplit("0x").next()?.trim(), 16).ok()
        };
        Some((value("LastUsedTimeStart")?, value("LastUsedTimeStop")?))
    }

    fn is_in_use() -> bool {
        usage().is_some_and(|(_, end)| end == 0)
    }

    /// Whether Windows says that the camera is not in use, within a second, and after how long.
    fn is_let_go() -> (bool, f64) {
        let began = Instant::now();
        while is_in_use() && began.elapsed() < Duration::from_secs(1) {
            std::thread::sleep(Duration::from_millis(20));
        }
        (!is_in_use(), ms(began.elapsed()))
    }

    fn handles() -> u32 {
        let mut count = 0;
        // SAFETY: this process's own handle; the count is written to.
        let _ = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        count
    }

    struct Opened {
        camera: Box<dyn Camera>,
        events: Receiver<CameraEvent>,
        /// How long the opening took.
        took: Duration,
        began: Instant,
    }

    fn open(id: &str) -> Result<Opened, String> {
        let (tell, events) = mpsc::channel();
        let began = Instant::now();
        let camera = open_camera(id, move |event| {
            let _ = tell.send(event);
        })
        .map_err(|e| e.to_string())?;
        Ok(Opened { camera, events, took: began.elapsed(), began })
    }

    /// The next picture, asked for in turns of 20 ms.
    fn next(camera: &mut dyn Camera, until: Instant) -> Result<I420Frame, String> {
        while Instant::now() < until {
            match camera.next(Instant::now() + Duration::from_millis(20)) {
                Ok(Produced::Frame(frame)) => return Ok(frame),
                Ok(Produced::Idle) => {}
                Ok(Produced::End) => return Err("the camera ended".into()),
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("no picture came".into())
    }

    fn drive(folder: &Path, id: Option<&String>) -> bool {
        let mut checks = Checks { failed: 0 };
        let first = list();
        checks.check("a listing leaves the camera unused", !is_in_use());
        let Some(id) = id.cloned().or(first) else {
            println!("FAIL there is no camera");
            return false;
        };
        if let Err(reason) = std::fs::create_dir_all(folder).map_err(|e| e.to_string()).and_then(|()| watched(&id, folder, &mut checks)) {
            checks.check(&format!("the camera is read: {reason}"), false);
            return false;
        }
        again(&id, &mut checks);
        beside(&id);
        println!("{} failed", checks.failed);
        checks.failed == 0
    }

    /// Reads the camera for some seconds.
    fn watched(id: &str, folder: &Path, checks: &mut Checks) -> Result<(), String> {
        let mut opened = open(id)?;
        let mut newest = next(&mut *opened.camera, opened.began + Duration::from_secs(10)).map_err(|e| format!("{e}; events {:?}", opened.events.try_iter().collect::<Vec<_>>()))?;
        println!("opened in {:.0} ms, first picture after {:.0} ms", ms(opened.took), ms(opened.began.elapsed()));
        let told = opened.events.try_recv();
        println!("event {told:?}");
        let Ok(CameraEvent::Ready { width, height, .. }) = told else { return Err("it is not said to be ready".into()) };
        checks.check("the pictures have the size that was told", (newest.picture.width(), newest.picture.height()) == (width, height));
        checks.check("Windows says that the camera is in use", is_in_use());

        // From here on for the rate: what waited meanwhile is taken first.
        newest = next(&mut *opened.camera, Instant::now() + Duration::from_secs(5)).unwrap_or(newest);
        let (began, begun_at) = (Instant::now(), newest.capture_time);
        let (mut count, mut last, mut gaps, mut ages) = (0u32, begun_at, Vec::new(), Vec::new());
        while began.elapsed() < WATCHED {
            let frame = next(&mut *opened.camera, Instant::now() + Duration::from_secs(6))?;
            ages.push(ms(frame.capture_time.elapsed()));
            gaps.push(ms(frame.capture_time - last));
            last = frame.capture_time;
            count += 1;
            newest = frame;
        }
        println!("{count} pictures in {:.1} s: {:.2} a second by their capture times", began.elapsed().as_secs_f64(), f64::from(count) / (last - begun_at).as_secs_f64());
        println!("  ms between capture times: {}", spread(&mut gaps));
        println!("  ms from the capture to the picture in hand: {}", spread(&mut ages));
        for (name, plane) in ["Y", "U", "V"].into_iter().zip(newest.picture.planes()) {
            let mut samples: Vec<f64> = (0..plane.height).flat_map(|y| plane.line(y)[..plane.width].iter().copied().map(f64::from)).collect();
            println!("  {name} of the last picture: {}", spread(&mut samples));
        }
        let luma = newest.picture.planes()[0];
        checks.check("the last picture is not all one value", (0..luma.height).any(|y| luma.line(y)[..luma.width].iter().any(|&sample| sample != luma.line(0)[0])));
        let path = folder.join("camera.bmp");
        std::fs::write(&path, bmp(&newest.picture)).map_err(|e| e.to_string())?;
        println!("saved {}", path.display());

        let began = Instant::now();
        drop(opened.camera);
        println!("dropped in {:.0} ms", ms(began.elapsed()));
        let (is_so, after) = is_let_go();
        checks.check(&format!("Windows says that it is not in use any more, {after:.0} ms after the drop returned"), is_so);
        checks.check("dropping it is no event", opened.events.try_iter().next().is_none());
        Ok(())
    }

    /// Opens the camera, takes a picture and drops it, again and again with nothing in between; then
    /// the same with four of every 25 read and the others dropped as soon as they are open, while the
    /// device is still starting.
    fn again(id: &str, checks: &mut Checks) {
        for (times, read, of) in [(TIMES, 1, 1), (100, 4, 25)] {
            let (mut opens, mut firsts, mut drops, mut counts, mut failures) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for number in 0..times {
                let mut opened = match open(id) {
                    Ok(opened) => opened,
                    Err(e) => {
                        failures.push(format!("{number}: {e}"));
                        continue;
                    }
                };
                opens.push(ms(opened.took));
                if number % of < read {
                    match next(&mut *opened.camera, opened.began + Duration::from_secs(10)) {
                        Ok(_) => firsts.push(ms(opened.began.elapsed())),
                        Err(e) => failures.push(format!("{number}: {e}")),
                    }
                }
                let began = Instant::now();
                drop(opened.camera);
                drops.push(ms(began.elapsed()));
                counts.push(handles());
            }
            checks.check(&format!("{times} times opened and dropped without a wait, the first {read} of every {of} read; failures {failures:?}"), failures.is_empty());
            println!("  ms to open: {}", spread(&mut opens));
            println!("  ms to the first picture: {}", spread(&mut firsts));
            println!("  ms to drop: {}", spread(&mut drops));
            println!("  handles of this process: {:?} after the first, {:?} after the last, at most {:?}", counts.first(), counts.last(), counts.iter().max());
            let (is_so, _) = is_let_go();
            checks.check("Windows says that it is not in use any more", is_so);
        }
    }

    /// What a second opening beside the first does, which is the system's to say.
    fn beside(id: &str) {
        let Ok(mut first) = open(id) else { return println!("beside: the first did not open") };
        let first_gives = next(&mut *first.camera, Instant::now() + Duration::from_secs(10)).map(drop);
        let second = open(id).and_then(|mut second| next(&mut *second.camera, Instant::now() + Duration::from_secs(10)).map(drop));
        let first_still = next(&mut *first.camera, Instant::now() + Duration::from_secs(2)).and_then(|_| next(&mut *first.camera, Instant::now() + Duration::from_secs(2))).map(drop);
        println!("a second opening beside the first: first {first_gives:?}, second {second:?}, first after it {first_still:?}");
    }

    fn spread(values: &mut [f64]) -> String {
        values.sort_by(f64::total_cmp);
        let at = |part: f64| values.get(((values.len().max(1) - 1) as f64 * part).round() as usize).copied().unwrap_or(f64::NAN);
        format!("least {:.1}, p50 {:.1}, p95 {:.1}, most {:.1}", at(0.0), at(0.5), at(0.95), at(1.0))
    }

    /// The picture as a bitmap of 24 bits, out of BT.709 in limited range.
    fn bmp(picture: &I420) -> Vec<u8> {
        let (width, height) = (picture.width() as usize, picture.height() as usize);
        let line = (3 * width).next_multiple_of(4);
        let mut file = Vec::with_capacity(54 + line * height);
        file.extend_from_slice(b"BM");
        for number in [(54 + line * height) as u32, 0, 54, 40, width as u32, height as u32] {
            file.extend_from_slice(&number.to_le_bytes());
        }
        file.extend_from_slice(&[1, 0, 24, 0]);
        file.resize(54, 0);
        let [y, u, v] = picture.planes();
        for row in (0..height).rev() {
            let begin = file.len();
            for x in 0..width {
                let luma = 1.1644 * (f32::from(y.line(row)[x]) - 16.0);
                let (u, v) = (f32::from(u.line(row / 2)[x / 2]) - 128.0, f32::from(v.line(row / 2)[x / 2]) - 128.0);
                file.extend_from_slice(&[luma + 2.1124 * u, luma - 0.2132 * u - 0.5329 * v, luma + 1.7927 * v].map(|c| c.round().clamp(0.0, 255.0) as u8));
            }
            file.resize(begin + line, 0);
        }
        file
    }
}
