//! The helper's start, its end and its failures, with a stand-in for the helper that needs no
//! browser engine.

use std::{
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use pylon_web_host::{
    CannotStart, HelperState, HostConfig, OpenError, Page, PageEvent, Stopped, Surface,
    SurfaceEvent, SurfaceSpec, WebHost,
};

struct Fake {
    host: WebHost,
    states: Arc<Mutex<Vec<HelperState>>>,
}

fn fake(wrong: &str, idle: Duration) -> Fake {
    let mut config = HostConfig::new(env!("CARGO_BIN_EXE_pylon-web-fake-helper").into());
    config.idle = idle;
    config.env.push(("PYLON_FAKE".into(), wrong.into()));
    config.log = None;
    with(config)
}

fn with(config: HostConfig) -> Fake {
    let states = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&states);
    let host = WebHost::new(config, move |state| heard.lock().unwrap().push(state));
    Fake { host, states }
}

const LONG: Duration = Duration::from_secs(60);

impl Fake {
    fn open(&self) -> (Surface, mpsc::Receiver<SurfaceEvent>) {
        let (tell, events) = mpsc::channel();
        let spec = SurfaceSpec::new(Page::Document("<p>".into()), 100, 50, 1.0);
        let surface = self.host.open(spec, move |event| {
            let _ = tell.send(event);
        });
        (surface.unwrap(), events)
    }

    fn reaches(&self, state: &HelperState) {
        let until = Instant::now() + Duration::from_secs(10);
        while self.host.state() != *state {
            assert!(
                Instant::now() < until,
                "{:?} and not {state:?}",
                self.host.state()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn next(events: &mpsc::Receiver<SurfaceEvent>) -> SurfaceEvent {
    let event = events.recv_timeout(Duration::from_secs(10));
    event.expect("something is told")
}

/// The next picture, once it is there.
fn frame(surface: &Surface, events: &mpsc::Receiver<SurfaceEvent>) -> pylon_web_host::Frame {
    loop {
        if next(events) == SurfaceEvent::FrameReady
            && let Some(frame) = surface.take_frame()
        {
            return frame;
        }
    }
}

#[test]
fn it_starts_with_the_first_page_and_ends_some_time_after_the_last() {
    let fake = fake("", Duration::from_millis(300));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(fake.host.state(), HelperState::NotStarted);
    assert_eq!(fake.host.helper_pid(), None);

    let (first, events) = fake.open();
    let picture = frame(&first, &events);
    assert_eq!(
        (picture.width, picture.height, picture.view),
        (100, 50, (100, 50))
    );
    assert_eq!(picture.pixels, vec![1; 100 * 50 * 4]);
    let pid = fake.host.helper_pid().unwrap();
    let (second, events) = fake.open();
    frame(&second, &events);
    assert_eq!(
        fake.host.helper_pid(),
        Some(pid),
        "one helper for all pages"
    );

    drop(first);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        fake.host.state(),
        HelperState::Running,
        "a page is still open"
    );
    let closed = Instant::now();
    drop(second);
    fake.reaches(&HelperState::NotStarted);
    assert!(closed.elapsed() >= Duration::from_millis(290));
    let until = Instant::now() + Duration::from_secs(3);
    while fake.host.helper_pid().is_some() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }

    // And again.
    let (third, events) = fake.open();
    frame(&third, &events);
    assert_ne!(fake.host.helper_pid(), Some(pid));
    let states = fake.states.lock().unwrap().clone();
    use HelperState::{NotStarted, Running, Starting};
    assert_eq!(states, [Starting, Running, NotStarted, Starting, Running]);
}

#[test]
fn it_can_be_started_ahead_of_a_page_and_does_not_stay_for_ever() {
    let fake = fake("", Duration::from_millis(400));
    fake.host.warm_up();
    fake.reaches(&HelperState::Running);
    let pid = fake.host.helper_pid();
    std::thread::sleep(Duration::from_millis(250));
    fake.host.warm_up();
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        fake.host.helper_pid(),
        pid,
        "asked for again, it stays longer"
    );
    fake.reaches(&HelperState::NotStarted);
}

#[test]
fn a_helper_that_does_not_end_when_asked_is_ended() {
    let fake = fake("stays", Duration::from_millis(50));
    fake.host.warm_up();
    fake.reaches(&HelperState::Running);
    fake.reaches(&HelperState::NotStarted);
    let asked = Instant::now();
    while fake.host.helper_pid().is_some() {
        assert!(asked.elapsed() < Duration::from_secs(4));
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_helper_that_dies_takes_its_pages_and_the_next_page_starts_another() {
    let fake = fake("", LONG);
    let (surface, events) = fake.open();
    frame(&surface, &events);
    let pid = fake.host.helper_pid().unwrap();
    end_process(pid);
    loop {
        match next(&events) {
            SurfaceEvent::Stopped(Stopped::Exited { .. }) => break,
            SurfaceEvent::FrameReady => {}
            other => panic!("{other:?}"),
        }
    }
    assert!(matches!(
        fake.host.state(),
        HelperState::Stopped(Stopped::Exited { .. })
    ));
    // The old page takes everything still, and does nothing.
    assert!(surface.resize(10, 10, 1.0));
    surface.set_hidden(true);
    surface.post_document("{}", None);
    assert_eq!(surface.take_frame(), None);
    let (again, new_events) = fake.open();
    frame(&again, &new_events);
    assert_ne!(fake.host.helper_pid(), Some(pid));
    drop(surface);
    assert!(events.try_recv().is_err(), "nothing after its end");
    assert_eq!(fake.host.state(), HelperState::Running);
}

#[cfg(target_os = "linux")]
fn end_process(pid: u32) {
    // SAFETY: a plain call, on the child of this very test.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
}

#[cfg(windows)]
fn end_process(pid: u32) {
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::*};
    // SAFETY: plain calls, on the child of this very test, whose handle is closed.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, pid);
        assert!(!process.is_null());
        assert_ne!(TerminateProcess(process, 9), 0);
        CloseHandle(process);
    }
}

#[test]
fn an_exit_is_told_with_its_code() {
    let fake = fake("dies", LONG);
    let (_surface, events) = fake.open();
    let stopped = Stopped::Exited { code: Some(7) };
    assert_eq!(next(&events), SurfaceEvent::Stopped(stopped.clone()));
    fake.reaches(&HelperState::Stopped(stopped));
}

#[test]
fn why_it_cannot_start_is_told_and_the_next_page_tries_again() {
    for (wrong, why) in [
        ("namespaces", CannotStart::NoUserNamespaces),
        ("version", CannotStart::WrongVersion),
        ("unconfined", CannotStart::SandboxOff),
    ] {
        let fake = fake(wrong, LONG);
        for _ in 0..2 {
            let (surface, events) = fake.open();
            let stopped = Stopped::CannotStart(why.clone());
            assert_eq!(next(&events), SurfaceEvent::Stopped(stopped), "{wrong}");
            assert_eq!(surface.take_frame(), None);
            fake.reaches(&HelperState::CannotStart(why.clone()));
        }
    }
}

#[test]
fn a_program_that_is_not_there_is_told() {
    let fake = with(HostConfig::new("/nowhere/pylon-web-helper".into()));
    let (_surface, events) = fake.open();
    let SurfaceEvent::Stopped(Stopped::CannotStart(why)) = next(&events) else {
        panic!("it stops");
    };
    assert!(matches!(why, CannotStart::NoProgram(_)));
    fake.reaches(&HelperState::CannotStart(why));
}

#[test]
fn nothing_is_shown_before_its_process_was_seen_to_be_confined() {
    let fake = fake("unseen", LONG);
    let (surface, events) = fake.open();
    surface.post_document("{}", None);
    assert!(events.recv_timeout(Duration::from_millis(500)).is_err());
    assert_eq!(surface.take_frame(), None);
}

#[test]
fn a_page_whose_process_ends_goes_alone() {
    let fake = fake("page dies", LONG);
    let (_surface, events) = fake.open();
    loop {
        match next(&events) {
            SurfaceEvent::FrameReady => {}
            SurfaceEvent::Stopped(Stopped::PageCrashed(_)) => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(fake.host.state(), HelperState::Running);
}

#[test]
fn no_picture_of_another_size_comes_after_a_resize() {
    let fake = fake("", LONG);
    let (surface, events) = fake.open();
    frame(&surface, &events);
    for turn in 0..200u32 {
        let (width, height) = (50 + turn * 13 % 900, 40 + turn * 7 % 600);
        assert!(surface.resize(width, height, 1.0));
        let picture = frame(&surface, &events);
        assert_eq!((picture.width, picture.height), (width, height), "{turn}");
        assert!(picture.pixels.iter().all(|byte| *byte == (turn + 2) as u8));
        surface.give_back(picture.pixels);
    }
    assert!(!surface.resize(0, 10, 1.0));
    assert!(!surface.resize(10, 10, f32::NAN));
}

#[test]
fn messages_cross_both_ways_in_order_with_their_bytes() {
    let fake = fake("", LONG);
    let (surface, events) = fake.open();
    let sizes = [0usize, 1, 1024, 70_000, 5_000_000, 3];
    for size in sizes {
        surface.post_document(&format!("{size}"), Some(&vec![size as u8; size]));
    }
    surface.post_document("last", None);
    // Too large to be sent: it is left out, and what follows it is not.
    surface.post_document("huge", Some(&vec![0; 10 * 1024 * 1024]));
    surface.post_document("after", None);
    let mut heard = Vec::new();
    while heard.len() < sizes.len() + 2 {
        if let SurfaceEvent::Page(PageEvent::Document { json, bytes }) = next(&events) {
            heard.push((json, bytes));
        }
    }
    for (size, (json, bytes)) in sizes.iter().zip(&heard) {
        assert_eq!(json, &size.to_string());
        assert!(bytes.as_ref().unwrap() == &vec![*size as u8; *size]);
    }
    assert_eq!(
        heard[sizes.len()..],
        [("last".into(), None), ("after".into(), None)]
    );
}

#[test]
fn a_page_that_cannot_be_is_refused_at_once() {
    let fake = fake("", LONG);
    let open = |page, width| {
        let spec = SurfaceSpec::new(page, width, 10, 1.0);
        fake.host.open(spec, |_| {}).err()
    };
    let document = || Page::Document(String::new());
    assert!(matches!(open(document(), 0), Some(OpenError::Size)));
    let large = Page::Document("x".repeat(9 * 1024 * 1024));
    assert!(matches!(open(large, 10), Some(OpenError::TooLarge)));
    let video = Page::YouTube {
        video_id: "no such id!".into(),
    };
    assert!(matches!(open(video, 10), Some(OpenError::NotAVideo)));
    let activity = Page::Activity {
        activity_id: "none".into(),
        theme: Default::default(),
        player: Default::default(),
    };
    assert!(matches!(
        open(activity, 10),
        Some(OpenError::UnknownActivity)
    ));
    assert_eq!(fake.host.state(), HelperState::NotStarted);
}

#[test]
fn the_end_of_the_host_ends_the_helper_and_stops_its_pages() {
    let fake = fake("stays", LONG);
    let (surface, events) = fake.open();
    frame(&surface, &events);
    let began = Instant::now();
    drop(fake.host);
    assert!(began.elapsed() < Duration::from_secs(2));
    loop {
        match next(&events) {
            SurfaceEvent::Stopped(Stopped::HostEnded) => break,
            SurfaceEvent::FrameReady => {}
            other => panic!("{other:?}"),
        }
    }
    surface.set_focused(true);
}

#[test]
fn dropping_host_while_starting_ends_promptly() {
    let fake = fake("starting", LONG);
    fake.host.warm_up();
    let until = Instant::now() + Duration::from_secs(5);
    while fake.host.helper_pid().is_none() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fake.host.state(), HelperState::Starting);
    let began = Instant::now();
    drop(fake.host);
    assert!(
        began.elapsed() < Duration::from_millis(300),
        "dropping while Starting took {:?}",
        began.elapsed()
    );
}

#[test]
fn empty_sandbox_report_keeps_page_unconfined_without_failing_helper() {
    let fake = fake("empty-sandbox", LONG);
    let (surface, events) = fake.open();
    surface.post_document("{}", None);
    assert!(events.recv_timeout(Duration::from_millis(300)).is_err());
    assert_eq!(surface.take_frame(), None);
    assert_eq!(fake.host.state(), HelperState::Running);
}
