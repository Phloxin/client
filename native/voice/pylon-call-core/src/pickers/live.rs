// The lists as this machine gives them, and the look for the window that takes a followed one's
// place.
//
// Each look runs on a thread of its own that nobody waits for: `Pickers` begins one of a kind at a
// time, so what hangs costs one thread for each kind and holds up no other kind, not the leave and
// not the end of the process. Such a thread stays until the system answers it or the process ends;
// a thread cannot be ended from outside. What a look finds goes to one channel, under its number;
// `Pickers` says whether anybody still wants it.
//
// What is remembered of a followed window is kept by the looks for it (`Memory`) and shared with
// the call's task only to be let go of: the task never waits for its lock.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, PoisonError},
    thread,
};

use audio_capture_core::{ProcessEntry, list_apps, list_processes, window_pids};
use pylon_call_api::{DeviceEntry, ShareSource, SoundApp};
use pylon_media::video::{
    camera::list_cameras,
    follow::{Candidate, FollowRule, SharedWindow, app_root, pick_follow_target},
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, info, warn};

use super::{Found, List, LookId, Looks};

/// What is asked of this machine, apart from the rest so that a test can hold any of it up or
/// answer in its place. All of it may take long.
trait System: Send + Sync + 'static {
    fn sources(&self) -> Result<Vec<ShareSource>, String>;
    fn apps(&self) -> Result<Vec<SoundApp>, String>;
    fn cameras(&self) -> Result<Vec<DeviceEntry>, String>;
    /// The windows that can be shared now.
    fn windows(&self) -> Vec<Candidate>;
    /// The process that owns `window`, 0 once the window is gone.
    fn owner(&self, window: &str) -> u32;
    fn processes(&self) -> Result<Vec<ProcessEntry>, String>;
}

/// This machine.
struct Machine;

impl System for Machine {
    fn sources(&self) -> Result<Vec<ShareSource>, String> {
        Ok(share_sources())
    }

    fn apps(&self) -> Result<Vec<SoundApp>, String> {
        let apps = list_apps()?.into_iter();
        Ok(apps
            .map(|app| SoundApp {
                id: app.id,
                name: app.name,
                binary: app.binary,
            })
            .collect())
    }

    fn cameras(&self) -> Result<Vec<DeviceEntry>, String> {
        let cameras = list_cameras().map_err(|error| error.to_string())?;
        let cameras = cameras.into_iter().enumerate();
        Ok(cameras
            .map(|(at, camera)| DeviceEntry {
                id: camera.id,
                name: camera.name,
                // The one that is opened when none is chosen.
                is_default: at == 0,
            })
            .collect())
    }

    fn windows(&self) -> Vec<Candidate> {
        windows()
    }

    fn owner(&self, window: &str) -> u32 {
        window_pids(&[window.to_owned()])
            .first()
            .copied()
            .unwrap_or(0)
    }

    fn processes(&self) -> Result<Vec<ProcessEntry>, String> {
        list_processes()
    }
}

/// Nothing: the desktop's own dialog lists what can be shared.
#[cfg(target_os = "linux")]
fn share_sources() -> Vec<ShareSource> {
    Vec::new()
}

#[cfg(target_os = "windows")]
fn share_sources() -> Vec<ShareSource> {
    use pylon_call_api::Bgra;
    use pylon_media::video::capture::list_sources;
    let sources = list_sources(true).into_iter();
    sources
        .map(|source| ShareSource {
            id: source.id,
            title: source.title,
            is_screen: source.is_screen,
            thumbnail: source.thumbnail.map(|picture| {
                Arc::new(Bgra {
                    width: picture.width,
                    height: picture.height,
                    pixels: picture.pixels,
                })
            }),
            icon: None,
        })
        .collect()
}

/// None: a window is shared through the desktop's own dialog, which does not say which it is.
#[cfg(target_os = "linux")]
fn windows() -> Vec<Candidate> {
    Vec::new()
}

#[cfg(target_os = "windows")]
fn windows() -> Vec<Candidate> {
    use pylon_media::video::capture::list_sources;
    let mut sources = list_sources(false);
    sources.retain(|source| !source.is_screen);
    let ids: Vec<String> = sources.iter().map(|source| source.id.clone()).collect();
    let owned = sources.into_iter().zip(window_pids(&ids));
    owned
        .map(|(source, pid)| Candidate {
            id: source.id,
            name: source.title,
            pid,
        })
        .collect()
}

/// What the looks for a followed window know from one to the next.
#[derive(Debug)]
struct Trail {
    window: String,
    /// The root process of its program.
    root: Option<u32>,
    /// The windows there were when it was first looked for, or when it took the last one's place.
    known: Vec<String>,
    /// The windows it took the place of, oldest first.
    previous: Vec<String>,
    /// The trail as it is once the window found last is the one followed.
    next: Option<Box<Trail>>,
}

type Memory = Arc<Mutex<Option<Trail>>>;

fn ids(windows: Vec<Candidate>) -> Vec<String> {
    windows.into_iter().map(|window| window.id).collect()
}

/// The window that took `window`'s place, by what `memory` holds of it. The first look for a window
/// that did not come out of the look before begins its trail, and finds none.
fn look(system: &dyn System, memory: &mut Option<Trail>, window: &str) -> Option<String> {
    let windows = system.windows();
    let processes = system.processes().unwrap_or_else(|reason| {
        warn!(reason, "which programs belong together is not known");
        Vec::new()
    });
    let owner = system.owner(window);
    let trail = match memory.take() {
        Some(trail) if trail.window == window => memory.insert(trail),
        Some(Trail {
            next: Some(next), ..
        }) if next.window == window => memory.insert(*next),
        _ => {
            *memory = Some(Trail {
                window: window.to_owned(),
                root: app_root(owner, &processes),
                known: ids(windows),
                previous: Vec::new(),
                next: None,
            });
            return None;
        }
    };
    // A window that is only minimised or hidden is in no list, and still there.
    if owner != 0 {
        return None;
    }
    let shared = SharedWindow {
        id: window,
        root: trail.root,
    };
    let known = &trail.known;
    let target = pick_follow_target(&shared, &windows, &processes, known, &trail.previous)?;
    info!(from = window, to = target.id, via = ?target.via, "a window took the shared one's place");
    let mut previous = trail.previous.clone();
    match target.via {
        FollowRule::Previous => {
            let back = previous.iter().rposition(|id| *id == target.id);
            previous.truncate(back.unwrap_or(0));
        }
        FollowRule::Related => previous.push(window.to_owned()),
    }
    trail.next = Some(Box::new(Trail {
        window: target.id.clone(),
        root: trail.root,
        known: ids(windows),
        previous,
        next: None,
    }));
    Some(target.id)
}

/// The real `Looks`. What they find comes out of the channel `new` returns, to be handed to
/// `Pickers::found`.
pub struct LiveLooks {
    system: Arc<dyn System>,
    out: UnboundedSender<(LookId, Found)>,
    memory: Memory,
}

impl LiveLooks {
    pub fn new() -> (Self, UnboundedReceiver<(LookId, Found)>) {
        Self::with(Arc::new(Machine))
    }

    fn with(system: Arc<dyn System>) -> (Self, UnboundedReceiver<(LookId, Found)>) {
        let (out, found) = unbounded_channel();
        let looks = Self {
            system,
            out,
            memory: Memory::default(),
        };
        (looks, found)
    }

    /// Answers `id` with what `work` finds, or with what `failed` makes of the reason it does not:
    /// a look without an answer would be the last of its kind.
    fn begin(
        &self,
        id: LookId,
        work: impl FnOnce(&dyn System) -> Found + Send + 'static,
        failed: impl Fn(String) -> Found + Send + Copy + 'static,
    ) {
        let (system, out) = (self.system.clone(), self.out.clone());
        let looking = thread::Builder::new()
            .name("pylon-look".into())
            .spawn(move || {
                let found = catch_unwind(AssertUnwindSafe(|| work(&*system)))
                    .unwrap_or_else(|_| failed("the look panicked".into()));
                // After the call nobody asks any more.
                let _ = out.send((id, found));
            });
        if let Err(error) = looking {
            let _ = self
                .out
                .send((id, failed(format!("no thread to look on: {error}"))));
        }
    }
}

impl Looks for LiveLooks {
    fn list(&mut self, id: LookId, list: List) {
        match list {
            List::ShareSources => self.begin(
                id,
                |system| Found::ShareSources(system.sources()),
                |reason| Found::ShareSources(Err(reason)),
            ),
            List::SoundApps => self.begin(
                id,
                |system| Found::SoundApps(system.apps()),
                |reason| Found::SoundApps(Err(reason)),
            ),
            List::Cameras => self.begin(
                id,
                |system| Found::Cameras(system.cameras()),
                |reason| Found::Cameras(Err(reason)),
            ),
        }
    }

    fn find_window(&mut self, id: LookId, window: &str) {
        let (memory, window) = (self.memory.clone(), window.to_owned());
        self.begin(
            id,
            move |system| {
                let mut memory = memory.lock().unwrap_or_else(PoisonError::into_inner);
                Found::Window(look(system, &mut memory, &window))
            },
            |reason| {
                debug!(reason, "no look for the shared window's place");
                Found::Window(None)
            },
        );
    }

    /// A look under way keeps the memory it began with, which goes with it.
    fn forget_windows(&mut self) {
        self.memory = Memory::default();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Condvar,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };

    use pylon_call_api::Listing;

    use super::{super::Pickers, *};
    use crate::CallEvent;

    /// The longest a test waits for something that should come at once.
    const SOON: Duration = Duration::from_secs(10);

    /// Holds up whoever comes to it while it is shut.
    #[derive(Default)]
    struct Gate {
        shut: Mutex<bool>,
        changed: Condvar,
        waited: AtomicBool,
    }

    impl Gate {
        fn pass(&self) {
            let mut shut = self.shut.lock().unwrap();
            while *shut {
                self.waited.store(true, Ordering::SeqCst);
                shut = self.changed.wait(shut).unwrap();
            }
        }

        fn set(&self, shut: bool) {
            *self.shut.lock().unwrap() = shut;
            self.changed.notify_all();
        }

        /// Until somebody waits at it.
        fn reached(&self) {
            soon("somebody at the gate", || {
                self.waited.load(Ordering::SeqCst)
            });
        }
    }

    fn soon(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + SOON;
        while !done() {
            assert!(Instant::now() < deadline, "not within {SOON:?}: {what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// A machine with the windows and programs a test gives it.
    #[derive(Default)]
    struct Scripted {
        /// What a list of what can be shared waits at.
        sources: Gate,
        /// And a look at the windows.
        looks: Gate,
        windows: Mutex<Vec<Candidate>>,
        /// Windows that are there and in no list.
        hidden: Mutex<Vec<Candidate>>,
        processes: Mutex<Vec<ProcessEntry>>,
        apps_panic: AtomicBool,
    }

    impl System for Scripted {
        fn sources(&self) -> Result<Vec<ShareSource>, String> {
            self.sources.pass();
            Ok(vec![ShareSource {
                id: "screen:1,1".into(),
                title: "Entire screen".into(),
                is_screen: true,
                thumbnail: None,
                icon: None,
            }])
        }

        fn apps(&self) -> Result<Vec<SoundApp>, String> {
            assert!(!self.apps_panic.load(Ordering::SeqCst), "on purpose");
            Ok(Vec::new())
        }

        fn cameras(&self) -> Result<Vec<DeviceEntry>, String> {
            Err("no service".into())
        }

        fn windows(&self) -> Vec<Candidate> {
            self.looks.pass();
            self.windows.lock().unwrap().clone()
        }

        fn owner(&self, window: &str) -> u32 {
            let there = [&self.windows, &self.hidden].map(|list| list.lock().unwrap().clone());
            let mut there = there.iter().flatten();
            let found = there.find(|candidate| candidate.id == window);
            found.map_or(0, |candidate| candidate.pid)
        }

        fn processes(&self) -> Result<Vec<ProcessEntry>, String> {
            Ok(self.processes.lock().unwrap().clone())
        }
    }

    impl Scripted {
        /// A launcher (10) and its game (11), a program of its own (20), and the windows given,
        /// each by its name and its process.
        fn with(windows: &[(&str, u32)]) -> Arc<Self> {
            let scripted = Self::default();
            let process = |(pid, ppid)| ProcessEntry {
                pid,
                ppid,
                exe: format!("{pid}.exe"),
            };
            *scripted.processes.lock().unwrap() =
                [(10, 1), (11, 10), (20, 1)].map(process).to_vec();
            scripted.show(windows);
            Arc::new(scripted)
        }

        fn show(&self, windows: &[(&str, u32)]) {
            *self.windows.lock().unwrap() = candidates(windows);
        }

        fn hide(&self, windows: &[(&str, u32)]) {
            *self.hidden.lock().unwrap() = candidates(windows);
        }
    }

    fn candidates(windows: &[(&str, u32)]) -> Vec<Candidate> {
        let candidate = |(id, pid): &(&str, u32)| Candidate {
            id: id.to_string(),
            name: id.to_string(),
            pid: *pid,
        };
        windows.iter().map(candidate).collect()
    }

    struct Rig {
        looks: LiveLooks,
        found: UnboundedReceiver<(LookId, Found)>,
        numbers: u64,
    }

    impl Rig {
        fn new(system: Arc<dyn System>) -> Self {
            let (looks, found) = LiveLooks::with(system);
            Self {
                looks,
                found,
                numbers: 0,
            }
        }

        fn number(&mut self) -> LookId {
            self.numbers += 1;
            LookId(self.numbers)
        }

        fn answer(&mut self) -> (LookId, Found) {
            let deadline = Instant::now() + SOON;
            loop {
                match self.found.try_recv() {
                    Ok(answer) => return answer,
                    Err(_) => assert!(Instant::now() < deadline, "no answer within {SOON:?}"),
                }
                thread::sleep(Duration::from_millis(1));
            }
        }

        /// What one look for `window` finds.
        fn find(&mut self, window: &str) -> Option<String> {
            let id = self.number();
            self.looks.find_window(id, window);
            match self.answer() {
                (of, Found::Window(found)) if of == id => found,
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_list_that_hangs_holds_up_no_other_and_its_thread_ends_when_it_answers() {
        let system = Scripted::with(&[]);
        system.sources.set(true);
        let mut rig = Rig::new(system.clone());
        let mut pickers = Pickers::default();
        let mut now = Instant::now();
        for list in List::ALL {
            pickers.ask(list, true, now, &mut rig.looks);
        }
        pickers.follow(Some("window:1:0"), now, &mut rig.looks);
        let mut followed = None;
        for _ in 0..3 {
            let (id, found) = rig.answer();
            followed = followed.or(pickers.found(id, found, now));
        }
        assert_eq!(followed.unwrap().window, None);
        let events = pickers.take_events();
        assert!(events.iter().any(|event| matches!(
            event, CallEvent::SoundApps(Listing::Ready(apps)) if apps.is_empty()
        )));
        assert!(events.iter().any(|event| matches!(
            event, CallEvent::Cameras(Listing::Failed(reason)) if reason == "no service"
        )));

        // It is given up, and not begun beside itself.
        for list in [List::SoundApps, List::Cameras] {
            pickers.ask(list, false, now, &mut rig.looks);
        }
        pickers.follow(None, now, &mut rig.looks);
        for _ in 0..5 {
            now += Duration::from_secs(5);
            pickers.tick(now, &mut rig.looks);
        }
        let events = pickers.take_events();
        assert!(
            matches!(&events[..], [CallEvent::ShareSources(Listing::Failed(_))]),
            "{events:?}"
        );
        // The test, the looks and the one thread.
        soon("the ends of the other looks", || {
            Arc::strong_count(&system) == 3
        });

        system.sources.set(false);
        let (id, found) = rig.answer();
        assert_eq!(pickers.found(id, found, now), None);
        let events = pickers.take_events();
        assert!(
            matches!(&events[..], [CallEvent::ShareSources(Listing::Ready(all))] if all.len() == 1),
            "{events:?}"
        );
        soon("the end of its thread", || Arc::strong_count(&system) == 2);
    }

    #[test]
    fn looks_let_go_of_while_one_is_under_way_are_not_waited_for() {
        let system = Scripted::with(&[]);
        system.sources.set(true);
        let mut rig = Rig::new(system.clone());
        let id = rig.number();
        rig.looks.list(id, List::ShareSources);
        system.sources.reached();
        // It cannot have waited: the list is held up until the gate opens.
        drop(rig);
        assert_eq!(Arc::strong_count(&system), 2);
        system.sources.set(false);
        soon("the end of its thread", || Arc::strong_count(&system) == 1);
    }

    #[test]
    fn a_look_that_panics_is_answered() {
        let system = Scripted::with(&[]);
        system.apps_panic.store(true, Ordering::SeqCst);
        let mut rig = Rig::new(system);
        let id = rig.number();
        rig.looks.list(id, List::SoundApps);
        let (of, found) = rig.answer();
        assert_eq!(of, id);
        assert!(matches!(found, Found::SoundApps(Err(reason)) if reason == "the look panicked"));
    }

    #[test]
    fn a_new_window_of_the_program_takes_the_place_of_one_that_is_gone_and_gives_it_back() {
        let system = Scripted::with(&[("launcher", 10), ("editor", 20)]);
        let mut rig = Rig::new(system.clone());
        // Gone before anything was remembered, it could not be told what is new.
        assert_eq!(rig.find("launcher"), None);
        system.show(&[("editor", 20), ("other", 20), ("game", 11)]);
        assert_eq!(rig.find("launcher").as_deref(), Some("game"));
        assert_eq!(rig.find("game"), None);
        // Two that are new, and one of them it was on before.
        system.show(&[("launcher", 10), ("editor", 20), ("crash report", 11)]);
        assert_eq!(rig.find("game").as_deref(), Some("launcher"));
        assert_eq!(rig.find("launcher"), None);
        system.show(&[("editor", 20), ("second game", 11)]);
        assert_eq!(rig.find("launcher").as_deref(), Some("second game"));
    }

    #[test]
    fn a_window_that_was_there_when_the_share_moved_and_one_it_came_back_from_are_not_taken() {
        let system = Scripted::with(&[("launcher", 10), ("settings", 10)]);
        let mut rig = Rig::new(system.clone());
        rig.find("launcher");
        system.show(&[("settings", 10), ("game", 11)]);
        assert_eq!(rig.find("launcher").as_deref(), Some("game"));
        system.show(&[("settings", 10)]);
        assert_eq!(rig.find("game"), None);

        // Two windows on, and back to the first.
        system.show(&[("second game", 11)]);
        assert_eq!(rig.find("game").as_deref(), Some("second game"));
        system.show(&[("launcher", 10)]);
        assert_eq!(rig.find("second game").as_deref(), Some("launcher"));
        // Of two new ones neither is taken, though the share was on one of them before.
        system.show(&[("game", 11), ("third game", 11)]);
        assert_eq!(rig.find("launcher"), None);
    }

    #[test]
    fn a_window_that_is_there_in_no_list_is_not_left() {
        let system = Scripted::with(&[("launcher", 10)]);
        let mut rig = Rig::new(system.clone());
        assert_eq!(rig.find("launcher"), None);
        system.hide(&[("launcher", 10)]);
        system.show(&[("game", 11)]);
        assert_eq!(rig.find("launcher"), None);
        system.hide(&[]);
        assert_eq!(rig.find("launcher").as_deref(), Some("game"));
    }

    #[test]
    fn a_window_found_is_found_again_until_the_share_is_on_it() {
        let system = Scripted::with(&[("launcher", 10)]);
        let mut rig = Rig::new(system.clone());
        rig.find("launcher");
        system.show(&[("game", 11)]);
        for _ in 0..2 {
            assert_eq!(rig.find("launcher").as_deref(), Some("game"));
        }
        // The share is on it only now: the launcher is where it came from.
        assert_eq!(rig.find("game"), None);
        system.show(&[("launcher", 10)]);
        assert_eq!(rig.find("game").as_deref(), Some("launcher"));
    }

    #[test]
    fn another_window_and_one_followed_after_a_pause_begin_anew() {
        let system = Scripted::with(&[("launcher", 10), ("editor", 20)]);
        let mut rig = Rig::new(system.clone());
        rig.find("launcher");
        // The person shares another one.
        system.show(&[("launcher", 10), ("editor", 20), ("game", 11)]);
        assert_eq!(rig.find("editor"), None);
        system.show(&[("launcher", 10), ("game", 11)]);
        assert_eq!(rig.find("editor"), None, "none of its program");

        rig.find("launcher");
        rig.looks.forget_windows();
        system.show(&[("game", 11)]);
        assert_eq!(rig.find("launcher"), None, "nothing is remembered");
    }

    #[test]
    fn a_look_under_way_when_all_is_forgotten_leaves_nothing_behind() {
        let system = Scripted::with(&[("launcher", 10)]);
        system.looks.set(true);
        let mut rig = Rig::new(system.clone());
        let id = rig.number();
        rig.looks.find_window(id, "launcher");
        system.looks.reached();
        // Nor is it waited for.
        rig.looks.forget_windows();
        system.looks.set(false);
        assert!(matches!(rig.answer(), (of, Found::Window(None)) if of == id));
        system.show(&[("game", 11)]);
        assert_eq!(rig.find("launcher"), None, "this is the first look");
    }

    /// What programs and cameras there are here is not known, only that both lists come. Neither
    /// opens a device. On Windows what can be shared is left out: it takes pictures of the screen.
    #[test]
    fn this_machines_lists_answer() {
        let (looks, found) = LiveLooks::new();
        let mut rig = Rig {
            looks,
            found,
            numbers: 0,
        };
        for list in List::ALL {
            if list == List::ShareSources && cfg!(windows) {
                continue;
            }
            let id = rig.number();
            rig.looks.list(id, list);
            let (of, found) = rig.answer();
            assert_eq!(of, id);
            match (list, found) {
                (List::ShareSources, Found::ShareSources(Ok(sources))) => {
                    assert!(sources.is_empty(), "the desktop's dialog lists them");
                }
                (List::SoundApps, Found::SoundApps(Ok(_))) => {}
                (List::Cameras, Found::Cameras(Ok(cameras))) => {
                    let default = |camera: &&DeviceEntry| camera.is_default;
                    let defaults = cameras.iter().filter(default).count();
                    assert_eq!(defaults, cameras.len().min(1));
                }
                (List::SoundApps, Found::SoundApps(Err(reason)))
                | (List::Cameras, Found::Cameras(Err(reason))) => assert_ne!(reason, ""),
                (_, other) => panic!("{list:?} was answered with another list: {other:?}"),
            }
        }
        assert_eq!(rig.find("window:0:0"), None);
    }
}
