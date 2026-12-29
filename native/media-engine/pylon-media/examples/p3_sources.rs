// The list of what can be shared, its pictures and the following of a window, against windows of
// this program's own. Run in the desktop session, on Windows:
//   cargo run --release -p pylon-media --features capture --example p3_sources -- <folder>
//
// The windows stand in processes of their own (this program started again), since the list leaves
// out its caller's. Into <folder> go the pictures of the test windows and of the screens, and of no
// other window: what else is listed is named by its title alone. Exit status 1 when a check fails.

#[cfg(not(all(windows, feature = "capture")))]
fn main() {
    eprintln!("p3_sources runs on Windows with the capture feature only");
    std::process::exit(2);
}

#[cfg(all(windows, feature = "capture"))]
fn main() {
    imp::run();
}

#[cfg(all(windows, feature = "capture"))]
mod imp {
    use std::{
        io::{BufRead, BufReader, Write},
        path::{Path, PathBuf},
        process::{Child, ChildStdin, Command, Stdio},
        sync::mpsc,
        time::{Duration, Instant},
    };

    use ::windows::{
        Win32::{
            Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM},
            Graphics::{
                Direct3D::D3D_DRIVER_TYPE_HARDWARE,
                Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D},
                Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute},
                Dxgi::{
                    Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
                    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    IDXGIDevice, IDXGIFactory2, IDXGISwapChain1,
                },
                Gdi::{BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT, UpdateWindow},
            },
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
                GetWindowLongPtrW, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_HIDE, SW_SHOWMINNOACTIVE,
                SW_SHOWNOACTIVATE, SetWindowLongPtrW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE,
                WM_PAINT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_POPUP,
            },
        },
        core::{BOOL, Interface, PCWSTR},
    };
    use audio_capture_core::{list_processes, window_pids};
    use pylon_media::video::{
        capture::{Source, Thumbnail, list_sources, make_dpi_aware},
        follow::{Candidate, FollowRule, SharedWindow, app_root, pick_follow_target},
    };

    // The titles of the test windows. Those that are to be left out say why.
    const QUARTERS: &str = "pylon p3 quarters";
    const SECOND: &str = "pylon p3 second";
    const FRAMED: &str = "pylon p3 framed";
    const GPU: &str = "pylon p3 gpu";
    const TOOL: &str = "pylon p3 left out: tool window";
    const MINIMISED: &str = "pylon p3 left out: minimised";
    const HIDDEN: &str = "pylon p3 left out: hidden";
    const CLOAKED: &str = "pylon p3 left out: cloaked";
    const OWN: &str = "pylon p3 left out: own process";

    /// BGR.
    const RED: [u8; 3] = [0, 0, 255];
    const GREEN: [u8; 3] = [0, 255, 0];
    const BLUE: [u8; 3] = [255, 0, 0];
    const WHITE: [u8; 3] = [255, 255, 255];
    const YELLOW: [u8; 3] = [0, 255, 255];
    const MAGENTA: [u8; 3] = [255, 0, 255];

    /// How long the thread of a test window stands still when it is told to hang.
    const HANG: Duration = Duration::from_secs(14);

    pub fn run() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        make_dpi_aware();
        match args.first().map(String::as_str) {
            Some("window-main") => windows_of(true),
            Some("window-framed") => windows_of(false),
            Some(folder) => {
                tracing_subscriber::fmt().with_writer(std::io::stderr).with_ansi(false).init();
                if !drive(Path::new(folder)) {
                    std::process::exit(1);
                }
            }
            None => {
                eprintln!("p3_sources <folder>");
                std::process::exit(2);
            }
        }
    }

    // ---- the test windows -----------------------------------------------------------------

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn colour([b, g, r]: [u8; 3]) -> COLORREF {
        COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16)
    }

    /// What a window of the test class paints, kept in its user data.
    const PAINT_NOTHING: isize = 0;
    const PAINT_QUARTERS: isize = 1;
    const PAINT_YELLOW: isize = 2;

    unsafe extern "system" fn procedure(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        // SAFETY: the window's own messages, on its thread.
        unsafe {
            if message != WM_PAINT {
                return DefWindowProcW(window, message, w, l);
            }
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(window, &mut paint);
            let mut client = RECT::default();
            let _ = GetClientRect(window, &mut client);
            let fill = |part: RECT, with: [u8; 3]| {
                let brush = CreateSolidBrush(colour(with));
                FillRect(dc, &part, brush);
                let _ = DeleteObject(brush.into());
            };
            let (x, y) = (client.right / 2, client.bottom / 2);
            match GetWindowLongPtrW(window, GWLP_USERDATA) {
                PAINT_QUARTERS => {
                    fill(RECT { left: 0, top: 0, right: x, bottom: y }, RED);
                    fill(RECT { left: x, top: 0, right: client.right, bottom: y }, GREEN);
                    fill(RECT { left: 0, top: y, right: x, bottom: client.bottom }, BLUE);
                    fill(RECT { left: x, top: y, right: client.right, bottom: client.bottom }, WHITE);
                }
                PAINT_YELLOW => fill(client, YELLOW),
                _ => {}
            }
            let _ = EndPaint(window, &paint);
            LRESULT(0)
        }
    }

    fn register() -> Vec<u16> {
        let class = wide("pylon-p3-sources");
        let description = WNDCLASSW { lpfnWndProc: Some(procedure), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
        // SAFETY: the description and the name live through the call.
        assert!(unsafe { RegisterClassW(&description) } != 0, "no window class");
        class
    }

    fn create(class: &[u16], title: &str, ex: WINDOW_EX_STYLE, style: WINDOW_STYLE, at: (i32, i32), paints: isize) -> HWND {
        let title = wide(title);
        // SAFETY: the strings live through the call.
        unsafe {
            let window = CreateWindowExW(ex, PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr()), style, at.0, at.1, 640, 360, None, None, None, None)
                .expect("a window");
            SetWindowLongPtrW(window, GWLP_USERDATA, paints);
            window
        }
    }

    fn show(window: HWND, how: ::windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD) {
        // SAFETY: a window of this thread.
        unsafe {
            let _ = ShowWindow(window, how);
            let _ = UpdateWindow(window);
        }
    }

    /// A window drawn by the GPU alone, as games and browsers are: one colour, through a swap chain.
    struct Swapped {
        chain: IDXGISwapChain1,
        context: ID3D11DeviceContext,
        view: ID3D11RenderTargetView,
    }

    impl Swapped {
        fn new(window: HWND) -> ::windows::core::Result<Swapped> {
            let (mut device, mut context) = (None, None);
            // SAFETY: plain creation calls with places for what they make.
            unsafe {
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))?;
                let device = device.expect("made");
                let factory: IDXGIFactory2 = device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
                let description = DXGI_SWAP_CHAIN_DESC1 {
                    Width: 640,
                    Height: 360,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    ..Default::default()
                };
                let chain = factory.CreateSwapChainForHwnd(&device, window, &description, None, None)?;
                let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
                let mut view = None;
                device.CreateRenderTargetView(&buffer, None, Some(&mut view))?;
                Ok(Swapped { chain, context: context.expect("made"), view: view.expect("made") })
            }
        }

        fn present(&self) {
            // SAFETY: the view is of the chain's buffer.
            unsafe {
                self.context.ClearRenderTargetView(&self.view, &[1.0, 0.0, 1.0, 1.0]);
                let _ = self.chain.Present(0, DXGI_PRESENT(0));
            }
        }
    }

    /// The windows of one process: says each one's handle on stdout, then does what stdin says.
    fn windows_of(main: bool) {
        let class = register();
        let say = |name: &str, window: HWND| println!("{name}={}", window.0 as isize);
        let mut second = None;
        let mut gpu = None;
        let first = if main {
            let popup = |title: &str, ex, at, paints| create(&class, title, ex, WS_POPUP, at, paints);
            let tool = popup(TOOL, WS_EX_TOOLWINDOW, (40, 40), PAINT_NOTHING);
            show(tool, SW_SHOWNOACTIVATE);
            let minimised = create(&class, MINIMISED, WINDOW_EX_STYLE(0), WS_OVERLAPPEDWINDOW, (40, 40), PAINT_NOTHING);
            show(minimised, SW_SHOWMINNOACTIVE);
            popup(HIDDEN, WINDOW_EX_STYLE(0), (40, 40), PAINT_NOTHING);
            let cloaked = popup(CLOAKED, WINDOW_EX_STYLE(0), (40, 40), PAINT_NOTHING);
            let yes = BOOL::from(true);
            // SAFETY: the call reads one BOOL.
            unsafe { DwmSetWindowAttribute(cloaked, DWMWA_CLOAK, (&raw const yes).cast(), size_of::<BOOL>() as u32) }.expect("cloaked");
            show(cloaked, SW_SHOWNOACTIVATE);
            // No title.
            show(popup("", WINDOW_EX_STYLE(0), (40, 40), PAINT_NOTHING), SW_SHOWNOACTIVATE);
            let first = popup(QUARTERS, WS_EX_TOPMOST, (60, 60), PAINT_QUARTERS);
            show(first, SW_SHOWNOACTIVATE);
            say(QUARTERS, first);
            first
        } else {
            let framed = create(&class, FRAMED, WINDOW_EX_STYLE(0), WS_OVERLAPPEDWINDOW, (720, 60), PAINT_YELLOW);
            show(framed, SW_SHOWNOACTIVATE);
            // Here and not beside the window that is made to hang: its thread must go on.
            let swapped = create(&class, GPU, WS_EX_TOPMOST, WS_POPUP, (720, 480), PAINT_NOTHING);
            show(swapped, SW_SHOWNOACTIVATE);
            gpu = Some(Swapped::new(swapped).expect("a swap chain"));
            say(GPU, swapped);
            say(FRAMED, framed);
            framed
        };
        println!("ready");
        let (send, commands) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        // Ends by itself when the program that drives it is gone, and after two minutes.
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(120) {
            let mut message = MSG::default();
            // SAFETY: this thread's own messages.
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
            if let Some(gpu) = &gpu {
                gpu.present();
            }
            match commands.recv_timeout(Duration::from_millis(20)) {
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(command) => {
                    match command.as_str() {
                        // The first window gives way to a new one of the same process.
                        "swap" => {
                            let new = create(&class, SECOND, WS_EX_TOPMOST, WS_POPUP, (60, 60), PAINT_QUARTERS);
                            show(new, SW_SHOWNOACTIVATE);
                            show(first, SW_HIDE);
                            second = Some(new);
                            say(SECOND, new);
                        }
                        // The new one goes and the first is back.
                        "back" => {
                            if let Some(new) = second.take() {
                                // SAFETY: a window of this thread.
                                let _ = unsafe { DestroyWindow(new) };
                            }
                            show(first, SW_SHOWNOACTIVATE);
                        }
                        "hang" => {
                            println!("hanging");
                            std::thread::sleep(HANG);
                        }
                        _ => break,
                    }
                    println!("ready");
                }
            }
        }
    }

    // ---- the program that looks at them ---------------------------------------------------

    /// A process with test windows, stopped when it goes.
    struct Windows {
        child: Child,
        stdin: ChildStdin,
        said: mpsc::Receiver<String>,
    }

    impl Windows {
        fn start(role: &str) -> Windows {
            let program = std::env::current_exe().expect("this program");
            let mut child = Command::new(program).arg(role).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("a child");
            let stdin = child.stdin.take().expect("piped");
            let stdout = child.stdout.take().expect("piped");
            let (send, said) = mpsc::channel();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
            Windows { child, stdin, said }
        }

        /// The handles said up to the next `until`.
        fn until(&self, until: &str) -> Vec<(String, isize)> {
            let mut handles = Vec::new();
            loop {
                let line = self.said.recv_timeout(Duration::from_secs(30)).expect("the windows answer");
                if line == until {
                    return handles;
                }
                if let Some((name, handle)) = line.split_once('=') {
                    handles.push((name.to_owned(), handle.parse().expect("a handle")));
                }
            }
        }

        fn tell(&mut self, command: &str) {
            writeln!(self.stdin, "{command}").expect("the windows listen");
        }
    }

    impl Drop for Windows {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    struct Checks(bool);

    impl Checks {
        fn check(&mut self, ok: bool, what: &str) {
            println!("{}  {what}", if ok { "ok  " } else { "FAIL" });
            self.0 &= ok;
        }
    }

    fn timed(thumbnails: bool) -> (Vec<Source>, Duration) {
        let began = Instant::now();
        let listed = list_sources(thumbnails);
        (listed, began.elapsed())
    }

    fn named<'a>(listed: &'a [Source], title: &str) -> Option<&'a Source> {
        listed.iter().find(|source| source.title == title)
    }

    fn at(picture: &Thumbnail, x: usize, y: usize) -> [u8; 4] {
        let at = (y * picture.width as usize + x) * 4;
        picture.pixels[at..at + 4].try_into().expect("four bytes")
    }

    fn near(pixel: [u8; 4], colour: [u8; 3]) -> bool {
        pixel[3] == 255 && pixel.iter().zip(colour).all(|(&a, b)| a.abs_diff(b) <= 4)
    }

    /// One colour wherever it is opaque: what a picture that failed quietly looks like.
    fn flat(picture: &Thumbnail) -> bool {
        let mut opaque = picture.pixels.as_chunks::<4>().0.iter().filter(|pixel| pixel[3] == 255);
        let first = opaque.next();
        opaque.all(|pixel| Some(pixel) == first)
    }

    /// A 32 bit BMP, the top row first.
    fn save(path: &Path, picture: &Thumbnail) {
        let bytes = picture.pixels.len() as u32;
        let mut file = Vec::with_capacity(54 + picture.pixels.len());
        file.extend(b"BM");
        for value in [54 + bytes, 0, 54, 40, picture.width, (picture.height as i32).wrapping_neg() as u32] {
            file.extend(value.to_le_bytes());
        }
        file.extend(1u16.to_le_bytes());
        file.extend(32u16.to_le_bytes());
        for value in [0, bytes, 0, 0, 0, 0] {
            file.extend(u32::to_le_bytes(value));
        }
        file.extend(&picture.pixels);
        std::fs::write(path, file).expect("the picture is written");
    }

    fn describe(source: &Source) -> String {
        let picture = match &source.thumbnail {
            None => "no picture".to_owned(),
            Some(p) if flat(p) => format!("{}x{} picture of one colour", p.width, p.height),
            Some(p) => format!("{}x{} picture", p.width, p.height),
        };
        format!("{:<24} {:?}  {picture}", source.id, source.title)
    }

    /// The windows of `listed` as the following sees them, with their processes.
    fn candidates(listed: &[Source]) -> Vec<Candidate> {
        let windows: Vec<_> = listed.iter().filter(|source| !source.is_screen).collect();
        let ids: Vec<String> = windows.iter().map(|source| source.id.clone()).collect();
        windows
            .iter()
            .zip(window_pids(&ids))
            .map(|(source, pid)| Candidate { id: source.id.clone(), name: source.title.clone(), pid })
            .collect()
    }

    fn drive(folder: &Path) -> bool {
        std::fs::create_dir_all(folder).expect("the folder");
        let mut checks = Checks(true);
        let path = |name: &str| -> PathBuf { folder.join(name) };

        let framed = Windows::start("window-framed");
        let framed_handles = framed.until("ready");
        let mut main = Windows::start("window-main");
        let mut handles = main.until("ready");
        handles.extend(framed_handles);
        let id = |handles: &[(String, isize)], name: &str| {
            let handle = handles.iter().find(|(title, _)| title == name).expect("said").1;
            format!("window:{handle}:0")
        };
        // A window of the looking process itself.
        let class = register();
        let own = create(&class, OWN, WINDOW_EX_STYLE(0), WS_POPUP, (40, 40), PAINT_NOTHING);
        show(own, SW_SHOWNOACTIVATE);
        std::thread::sleep(Duration::from_secs(1));

        let (names, took) = timed(false);
        // SAFETY: a window of this thread.
        let _ = unsafe { DestroyWindow(own) };
        println!("\n== list without pictures: {} entries in {took:.1?}", names.len());
        for source in &names {
            println!("    {}", describe(source));
        }
        checks.check(names.iter().all(|s| s.thumbnail.is_none()), "no pictures were made");
        checks.check(names.first().is_some_and(|s| s.is_screen && s.id.starts_with("screen:")), "a screen comes first");
        for title in [QUARTERS, FRAMED, GPU] {
            checks.check(named(&names, title).is_some_and(|s| s.id == id(&handles, title)), &format!("{title:?} is listed by its handle"));
        }
        for title in [TOOL, MINIMISED, HIDDEN, CLOAKED, OWN] {
            checks.check(named(&names, title).is_none(), &format!("{title:?} is not listed"));
        }
        checks.check(names.iter().all(|s| !s.title.is_empty()), "nothing without a title is listed");

        let (pictured, took) = timed(true);
        println!("\n== list with pictures: {} entries in {took:.1?}", pictured.len());
        for source in &pictured {
            println!("    {}", describe(source));
        }
        for (number, screen) in pictured.iter().filter(|s| s.is_screen).enumerate() {
            checks.check(screen.thumbnail.as_ref().is_some_and(|p| !flat(p)), &format!("screen {} has a picture", number + 1));
            if let Some(picture) = &screen.thumbnail {
                save(&path(&format!("screen{}.bmp", number + 1)), picture);
            }
        }
        let picture = |title: &str| named(&pictured, title).and_then(|s| s.thumbnail.clone());
        match picture(QUARTERS) {
            Some(p) => {
                save(&path("quarters.bmp"), &p);
                let ok = near(at(&p, 80, 45), RED) && near(at(&p, 240, 45), GREEN) && near(at(&p, 80, 135), BLUE) && near(at(&p, 240, 135), WHITE);
                checks.check(ok, "the quarters window's picture has its four colours where they are");
            }
            None => checks.check(false, "the quarters window has a picture"),
        }
        match picture(GPU) {
            Some(p) => {
                save(&path("gpu.bmp"), &p);
                checks.check(near(at(&p, 160, 90), MAGENTA), "the picture of the window the GPU draws has its colour");
            }
            None => checks.check(false, "the window the GPU draws has a picture"),
        }
        match picture(FRAMED) {
            Some(p) => {
                save(&path("framed.bmp"), &p);
                checks.check(near(at(&p, 160, 100), YELLOW), "the framed window's picture shows its inside");
            }
            None => checks.check(false, "the framed window has a picture"),
        }

        // Following.
        let quarters = id(&handles, QUARTERS);
        let pid = window_pids(std::slice::from_ref(&quarters))[0];
        let processes = list_processes().expect("the processes");
        let root = app_root(pid, &processes);
        let chain: Vec<_> = std::iter::successors(processes.iter().find(|p| p.pid == pid), |p| processes.iter().find(|q| q.pid == p.ppid))
            .take(5)
            .map(|p| format!("{} {}", p.pid, p.exe))
            .collect();
        println!("\n== following: pid {pid}, root {root:?}, parents: {}", chain.join(" <- "));
        let looked = |shared: &str, known: &[String], previous: &[String]| {
            let windows = candidates(&list_sources(false));
            let processes = list_processes().expect("the processes");
            pick_follow_target(&SharedWindow { id: shared, root }, &windows, &processes, known, previous)
        };
        let known: Vec<String> = candidates(&list_sources(false)).into_iter().map(|c| c.id).collect();
        checks.check(looked(&quarters, &known, &[]).is_none(), "the share stays while its window is there");
        main.tell("swap");
        handles.extend(main.until("ready"));
        std::thread::sleep(Duration::from_millis(500));
        let second = id(&handles, SECOND);
        let found = looked(&quarters, &known, &[]);
        println!("    after the window gave way: {found:?}");
        checks.check(found.is_some_and(|t| t.id == second && t.via == FollowRule::Related), "the share follows the new window of the process");
        let known: Vec<String> = candidates(&list_sources(false)).into_iter().map(|c| c.id).collect();
        main.tell("back");
        main.until("ready");
        std::thread::sleep(Duration::from_millis(500));
        let found = looked(&second, &known, std::slice::from_ref(&quarters));
        println!("    after it went again: {found:?}");
        checks.check(found.is_some_and(|t| t.id == quarters && t.via == FollowRule::Previous), "the share goes back");

        // A window that does not answer.
        main.tell("hang");
        main.until("hanging");
        let hung = Instant::now();
        std::thread::sleep(Duration::from_millis(200));
        for round in 1..=2 {
            let at_start = hung.elapsed();
            let (listed, took) = timed(true);
            println!("\n== list {round} with the window not answering, begun {at_start:.1?} into it: {took:.2?}");
            for source in &listed {
                println!("    {}", describe(source));
            }
            checks.check(took < Duration::from_millis(4300), "it comes within the limit");
            checks.check(named(&listed, QUARTERS).is_some_and(|s| s.thumbnail.is_none()), "the window is listed, without a picture");
            checks.check(listed.iter().filter(|s| s.is_screen).all(|s| s.thumbnail.is_some()), "the screens have their pictures");
            if round == 2 {
                checks.check(took < Duration::from_millis(1500), "it is not waited for a second time");
                checks.check(named(&listed, FRAMED).is_some_and(|s| s.thumbnail.is_some()), "another window has its picture");
            }
        }
        std::thread::sleep(Duration::from_secs(7).saturating_sub(hung.elapsed()));
        let (listed, took) = timed(true);
        println!("\n== list once Windows calls it hung, {:.1?} into it: {took:.2?}", hung.elapsed());
        checks.check(took < Duration::from_millis(1500), "a window Windows calls hung is not asked");
        checks.check(named(&listed, QUARTERS).is_some_and(|s| s.thumbnail.is_none()), "it is listed, without a picture");
        main.until("ready");
        std::thread::sleep(Duration::from_secs(1));
        let (listed, took) = timed(true);
        println!("\n== list after it answers again: {took:.2?}");
        checks.check(named(&listed, QUARTERS).and_then(|s| s.thumbnail.as_ref()).is_some_and(|p| near(at(p, 80, 45), RED)), "the window has its picture again");

        main.tell("quit");
        println!("\n{}", if checks.0 { "PASS" } else { "FAIL" });
        checks.0
    }
}
