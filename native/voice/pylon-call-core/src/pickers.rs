// The lists an interface picks from: what can be shared, the programs with sound, the cameras; and
// the look for the window that takes a shared one's place.
//
// A list asked for is made at once and again every 2 s until it is no longer asked for. Making one
// can take long or hang (it asks other programs' windows for pictures), so each is made off the
// call's task, one of a kind at a time: a newer list is never overtaken by an older one, and what
// hangs costs one thread. No I/O and no clock: time and answers come in, `Looks` is what is asked.

pub mod live;

use std::time::{Duration, Instant};

use pylon_call_api::{DeviceEntry, Listing, ShareSource, SoundApp};
use tracing::warn;

use crate::CallEvent;

/// From one look's start to the next one's.
const LOOK_EVERY: Duration = Duration::from_secs(2);
/// How long a list may take before that is said. It is still taken when it comes.
const LOOK_LIMIT: Duration = Duration::from_secs(5);

/// What is listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum List {
    ShareSources,
    SoundApps,
    Cameras,
}

impl List {
    const ALL: [List; 3] = [List::ShareSources, List::SoundApps, List::Cameras];

    fn loading(self) -> CallEvent {
        match self {
            List::ShareSources => CallEvent::ShareSources(Listing::Loading),
            List::SoundApps => CallEvent::SoundApps(Listing::Loading),
            List::Cameras => CallEvent::Cameras(Listing::Loading),
        }
    }

    fn failed(self, reason: String) -> CallEvent {
        match self {
            List::ShareSources => CallEvent::ShareSources(Listing::Failed(reason)),
            List::SoundApps => CallEvent::SoundApps(Listing::Failed(reason)),
            List::Cameras => CallEvent::Cameras(Listing::Failed(reason)),
        }
    }
}

/// One look. A number is never given again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LookId(pub u64);

/// What a look found.
#[derive(Debug)]
pub enum Found {
    ShareSources(Result<Vec<ShareSource>, String>),
    SoundApps(Result<Vec<SoundApp>, String>),
    Cameras(Result<Vec<DeviceEntry>, String>),
    /// The window that took the followed one's place.
    Window(Option<String>),
}

/// The looks at the system. Each runs off the call's task and answers once with `Pickers::found`,
/// however long it takes. One that hangs must not hold up those of another kind.
pub trait Looks {
    fn list(&mut self, id: LookId, list: List);
    /// Looks for the window that took `window`'s place. The first look for a window finds none: it
    /// remembers which windows there are, since only a newer one can take its place.
    fn find_window(&mut self, id: LookId, window: &str);
    /// No window is followed any more: what was remembered goes.
    fn forget_windows(&mut self);
}

/// What a look for the followed window found, for `Share::followed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Followed {
    /// When the look began.
    pub since: Instant,
    pub window: Option<String>,
}

/// The looks of one kind.
#[derive(Debug, Default)]
struct Watch {
    wanted: bool,
    running: Option<(LookId, Instant)>,
    /// When the running look has taken too long, unless that was said.
    late: Option<Instant>,
    /// When the next one is due, while none runs.
    next: Option<Instant>,
}

impl Watch {
    fn begins(&mut self, id: LookId, now: Instant) {
        self.running = Some((id, now));
        self.late = Some(now + LOOK_LIMIT);
        self.next = None;
    }

    /// The look is over: when it began, if it is the one running.
    fn ends(&mut self, id: LookId) -> Option<Instant> {
        let (_, since) = self.running.take_if(|(running, _)| *running == id)?;
        self.late = None;
        self.next = self.wanted.then_some(since + LOOK_EVERY);
        Some(since)
    }

    fn is_due(&self, now: Instant) -> bool {
        self.running.is_none() && self.next.is_some_and(|at| now >= at)
    }
}

/// See the head of this file.
#[derive(Debug, Default)]
pub struct Pickers {
    lists: [Watch; List::ALL.len()],
    windows: Watch,
    /// The window followed.
    window: Option<String>,
    /// The first look that can be for it: an older one's answer is for another window.
    first_for_it: u64,
    numbers: u64,
    out: Vec<CallEvent>,
}

impl Pickers {
    /// Lists `list` from now on, or no longer.
    pub fn ask(&mut self, list: List, on: bool, now: Instant, looks: &mut dyn Looks) {
        let watch = &mut self.lists[list as usize];
        if watch.wanted == on {
            return;
        }
        watch.wanted = on;
        if on {
            self.out.push(list.loading());
            // One left from before is as good as a new one, and gets as long.
            watch.late = watch.running.map(|_| now + LOOK_LIMIT);
            watch.next = Some(now);
        } else {
            watch.late = None;
            watch.next = None;
            // What was made and not handed on is not wanted either.
            self.out.retain(|event| of(event) != Some(list));
        }
        self.tick(now, looks);
    }

    /// The window shared (`Share::followed_window`), to be called whenever that may have changed.
    pub fn follow(&mut self, window: Option<&str>, now: Instant, looks: &mut dyn Looks) {
        if self.window.as_deref() == window {
            return;
        }
        self.window = window.map(str::to_owned);
        self.first_for_it = self.numbers + 1;
        self.windows.wanted = window.is_some();
        self.windows.next = window.map(|_| now);
        if window.is_none() {
            looks.forget_windows();
        }
        self.tick(now, looks);
    }

    /// Nothing is listed or followed any more: the call ends.
    pub fn stop(&mut self, now: Instant, looks: &mut dyn Looks) {
        for list in List::ALL {
            self.ask(list, false, now, looks);
        }
        self.follow(None, now, looks);
    }

    /// The answer of a look. What it says of the followed window is handed back.
    pub fn found(&mut self, id: LookId, found: Found, now: Instant) -> Option<Followed> {
        let (list, event) = match found {
            Found::ShareSources(found) => {
                (List::ShareSources, CallEvent::ShareSources(listing(found)))
            }
            Found::SoundApps(found) => (List::SoundApps, CallEvent::SoundApps(listing(found))),
            Found::Cameras(found) => (List::Cameras, CallEvent::Cameras(listing(found))),
            Found::Window(window) => {
                let since = self.windows.ends(id)?;
                if self.window.is_some() && id.0 >= self.first_for_it {
                    return Some(Followed { since, window });
                }
                // For the window before: the one there is now is looked for at once.
                self.windows.next = self.window.as_ref().map(|_| now);
                return None;
            }
        };
        let watch = &mut self.lists[list as usize];
        if watch.ends(id).is_some() && watch.wanted {
            self.out.push(event);
        }
        None
    }

    /// When `tick` is next to be called.
    pub fn deadline(&self) -> Option<Instant> {
        // A followed window has a limit of its own in the share.
        let next = |watch: &Watch| watch.next.filter(|_| watch.running.is_none());
        self.lists
            .iter()
            .flat_map(|watch| [next(watch), watch.late])
            .chain([next(&self.windows)])
            .flatten()
            .min()
    }

    /// Begins the looks that are due, and says which have taken too long.
    pub fn tick(&mut self, now: Instant, looks: &mut dyn Looks) {
        for list in List::ALL {
            let watch = &mut self.lists[list as usize];
            if watch.wanted && watch.late.take_if(|at| now >= *at).is_some() {
                warn!(?list, "a list takes too long");
                self.out
                    .push(list.failed("the system does not answer".into()));
            }
            if watch.is_due(now) {
                self.numbers += 1;
                watch.begins(LookId(self.numbers), now);
                looks.list(LookId(self.numbers), list);
            }
        }
        if let Some(window) = &self.window
            && self.windows.is_due(now)
        {
            self.numbers += 1;
            self.windows.begins(LookId(self.numbers), now);
            looks.find_window(LookId(self.numbers), window);
        }
    }

    pub fn take_events(&mut self) -> Vec<CallEvent> {
        std::mem::take(&mut self.out)
    }
}

fn listing<T>(found: Result<Vec<T>, String>) -> Listing<T> {
    match found {
        Ok(entries) => Listing::Ready(entries),
        Err(reason) => Listing::Failed(reason),
    }
}

fn of(event: &CallEvent) -> Option<List> {
    match event {
        CallEvent::ShareSources(_) => Some(List::ShareSources),
        CallEvent::SoundApps(_) => Some(List::SoundApps),
        CallEvent::Cameras(_) => Some(List::Cameras),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[derive(Default)]
    struct FakeLooks {
        /// The looks begun and not answered.
        running: Vec<(LookId, String)>,
        begun: Vec<String>,
        forgotten: usize,
    }

    impl FakeLooks {
        fn begin(&mut self, id: LookId, what: String) {
            assert!(
                self.running.iter().all(|(_, other)| *other != what),
                "two looks for {what} at once"
            );
            self.begun.push(what.clone());
            self.running.push((id, what));
        }
    }

    impl Looks for FakeLooks {
        fn list(&mut self, id: LookId, list: List) {
            self.begin(id, format!("{list:?}"));
        }

        fn find_window(&mut self, id: LookId, window: &str) {
            assert!(
                !self.running.iter().any(|(_, what)| what.contains("window")),
                "two looks for a window at once"
            );
            self.begin(id, window.into());
        }

        fn forget_windows(&mut self) {
            self.forgotten += 1;
        }
    }

    struct Rig {
        pickers: Pickers,
        looks: FakeLooks,
        now: Instant,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                pickers: Pickers::default(),
                looks: FakeLooks::default(),
                now: Instant::now(),
            }
        }

        fn ask(&mut self, list: List, on: bool) {
            self.pickers.ask(list, on, self.now, &mut self.looks);
        }

        fn follow(&mut self, window: Option<&str>) {
            self.pickers.follow(window, self.now, &mut self.looks);
        }

        /// Answers the oldest look for `what`.
        fn answer(&mut self, what: &str, found: Found) -> Option<Followed> {
            let is = |(_, running): &(LookId, String)| running == what;
            let at = self.looks.running.iter().position(is).expect("no look");
            let (id, _) = self.looks.running.remove(at);
            self.pickers.found(id, found, self.now)
        }

        fn pass(&mut self, time: Duration) {
            self.now += time;
            self.pickers.tick(self.now, &mut self.looks);
        }

        fn begun(&mut self) -> Vec<String> {
            std::mem::take(&mut self.looks.begun)
        }

        /// What was said, each as its list and its entries' names or its trouble.
        fn said(&mut self) -> Vec<String> {
            fn say<T>(list: &str, listing: Listing<T>, name: impl Fn(T) -> String) -> String {
                match listing {
                    Listing::Loading => format!("{list}: loading"),
                    Listing::Failed(reason) => format!("{list}: failed, {reason}"),
                    Listing::Ready(entries) => {
                        let names: Vec<String> = entries.into_iter().map(name).collect();
                        format!("{list}: {}", names.join(" "))
                    }
                }
            }
            let events = self.pickers.take_events().into_iter();
            events
                .map(|event| match event {
                    CallEvent::ShareSources(l) => say("sources", l, |source| source.title),
                    CallEvent::SoundApps(l) => say("apps", l, |app| app.name),
                    CallEvent::Cameras(l) => say("cameras", l, |camera| camera.name),
                    other => panic!("{other:?}"),
                })
                .collect()
        }
    }

    fn cameras(names: &[&str]) -> Found {
        let entry = |name: &&str| DeviceEntry {
            id: name.to_string(),
            name: name.to_string(),
            is_default: false,
        };
        Found::Cameras(Ok(names.iter().map(entry).collect()))
    }

    fn sources(names: &[&str]) -> Found {
        let entry = |name: &&str| ShareSource {
            id: name.to_string(),
            title: name.to_string(),
            is_screen: false,
            thumbnail: None,
            icon: None,
        };
        Found::ShareSources(Ok(names.iter().map(entry).collect()))
    }

    fn apps(names: &[&str]) -> Found {
        let entry = |name: &&str| SoundApp {
            id: name.to_string(),
            name: name.to_string(),
            binary: None,
        };
        Found::SoundApps(Ok(names.iter().map(entry).collect()))
    }

    #[test]
    fn a_list_is_made_at_once_and_every_two_seconds_until_it_is_no_longer_asked_for() {
        let mut rig = Rig::new();
        assert_eq!(rig.pickers.deadline(), None);
        rig.ask(List::Cameras, true);
        assert_eq!(rig.begun(), ["Cameras"]);
        assert_eq!(rig.said(), ["cameras: loading"]);
        rig.pass(SECOND / 2);
        rig.answer("Cameras", cameras(&["a"]));
        assert_eq!(rig.said(), ["cameras: a"]);
        // Two seconds from one look's start to the next one's.
        assert_eq!(rig.pickers.deadline(), Some(rig.now + SECOND * 3 / 2));
        rig.ask(List::Cameras, true);
        rig.pass(SECOND);
        assert_eq!(rig.begun(), [""; 0]);
        rig.pass(SECOND / 2);
        assert_eq!(rig.begun(), ["Cameras"]);
        rig.answer("Cameras", cameras(&[]));
        assert_eq!(rig.said(), ["cameras: "], "nothing to list is a list");
        rig.ask(List::Cameras, false);
        assert_eq!(rig.pickers.deadline(), None);
        rig.pass(SECOND * 10);
        assert_eq!((rig.begun(), rig.said()), (vec![], vec![]));
    }

    #[test]
    fn an_answer_that_comes_after_the_list_is_no_longer_asked_for_says_nothing() {
        let mut rig = Rig::new();
        rig.ask(List::SoundApps, true);
        rig.ask(List::SoundApps, false);
        assert_eq!(rig.said(), [""; 0], "what was not handed on is taken back");
        rig.answer("SoundApps", apps(&["a"]));
        assert_eq!(rig.said(), [""; 0]);
        assert_eq!(rig.pickers.deadline(), None);

        // One handed in and not taken when it is turned off goes too, and no other list's.
        rig.ask(List::SoundApps, true);
        rig.ask(List::Cameras, true);
        rig.answer("SoundApps", apps(&["a"]));
        rig.ask(List::SoundApps, false);
        assert_eq!(rig.said(), ["cameras: loading"]);
    }

    #[test]
    fn the_lists_are_made_beside_each_other() {
        let mut rig = Rig::new();
        rig.ask(List::ShareSources, true);
        rig.pass(SECOND);
        rig.ask(List::SoundApps, true);
        assert_eq!(rig.begun(), ["ShareSources", "SoundApps"]);
        rig.answer("SoundApps", apps(&["player"]));
        rig.answer("ShareSources", sources(&["window"]));
        assert_eq!(
            rig.said(),
            [
                "sources: loading",
                "apps: loading",
                "apps: player",
                "sources: window"
            ]
        );
        rig.ask(List::SoundApps, false);
        rig.pass(SECOND * 5);
        assert_eq!(rig.begun(), ["ShareSources"]);
    }

    #[test]
    fn a_list_that_fails_is_said_and_tried_again() {
        let mut rig = Rig::new();
        rig.ask(List::Cameras, true);
        rig.answer("Cameras", Found::Cameras(Err("no service".into())));
        assert_eq!(
            rig.said(),
            ["cameras: loading", "cameras: failed, no service"]
        );
        rig.pass(SECOND * 2);
        rig.answer("Cameras", cameras(&["a"]));
        assert_eq!(rig.said(), ["cameras: a"]);
    }

    #[test]
    fn a_list_that_hangs_is_said_once_and_never_made_twice_at_once() {
        let mut rig = Rig::new();
        rig.ask(List::ShareSources, true);
        rig.said();
        rig.pass(SECOND * 4);
        assert_eq!(rig.said(), [""; 0]);
        assert_eq!(rig.pickers.deadline(), Some(rig.now + SECOND));
        rig.pass(SECOND);
        assert_eq!(rig.said(), ["sources: failed, the system does not answer"]);
        assert_eq!(rig.pickers.deadline(), None);
        rig.pass(SECOND * 60);
        assert_eq!(rig.begun(), ["ShareSources"]);
        assert_eq!(rig.said(), [""; 0]);

        // Asked for anew, the hanging look gets as long again.
        rig.ask(List::ShareSources, false);
        rig.ask(List::ShareSources, true);
        assert_eq!(rig.said(), ["sources: loading"]);
        assert_eq!(rig.pickers.deadline(), Some(rig.now + SECOND * 5));
        // It answers after all: taken, and the next look is overdue.
        rig.answer("ShareSources", sources(&["window"]));
        assert_eq!(rig.said(), ["sources: window"]);
        rig.pass(Duration::ZERO);
        assert_eq!(rig.begun(), ["ShareSources"]);
    }

    #[test]
    fn a_followed_window_is_looked_for_at_once_and_every_two_seconds() {
        let mut rig = Rig::new();
        rig.follow(Some("window:1:0"));
        rig.follow(Some("window:1:0"));
        assert_eq!(rig.begun(), ["window:1:0"]);
        let since = rig.now;
        rig.pass(SECOND / 4);
        let followed = rig.answer("window:1:0", Found::Window(None));
        let window = None;
        assert_eq!(followed, Some(Followed { since, window }));
        rig.pass(SECOND * 7 / 4);
        assert_eq!(rig.begun(), ["window:1:0"]);
        let since = rig.now;
        let window = Some("window:2:0".to_string());
        let followed = rig.answer("window:1:0", Found::Window(window.clone()));
        assert_eq!(followed, Some(Followed { since, window }));
        assert_eq!(rig.looks.forgotten, 0);
        rig.follow(None);
        assert_eq!(rig.looks.forgotten, 1);
        assert_eq!(rig.pickers.deadline(), None);
        rig.pass(SECOND * 5);
        assert_eq!(rig.begun(), [""; 0]);
        assert_eq!(rig.said(), [""; 0]);
    }

    #[test]
    fn an_answer_for_the_window_before_is_dropped_and_the_new_one_looked_for() {
        let mut rig = Rig::new();
        rig.follow(Some("window:1:0"));
        rig.follow(Some("window:2:0"));
        assert_eq!(rig.begun(), ["window:1:0"], "one at a time");
        let old = Found::Window(Some("window:3:0".into()));
        assert_eq!(rig.answer("window:1:0", old), None);
        assert_eq!(rig.pickers.deadline(), Some(rig.now));
        rig.pass(Duration::ZERO);
        assert_eq!(rig.begun(), ["window:2:0"]);
        assert!(rig.answer("window:2:0", Found::Window(None)).is_some());

        // The same window followed again after a pause without one.
        rig.pass(SECOND * 2);
        rig.follow(None);
        rig.follow(Some("window:2:0"));
        assert_eq!(rig.answer("window:2:0", Found::Window(None)), None);
    }

    #[test]
    fn a_stop_ends_every_list_and_the_following() {
        let mut rig = Rig::new();
        for list in List::ALL {
            rig.ask(list, true);
        }
        rig.follow(Some("window:1:0"));
        rig.begun();
        rig.pickers.stop(rig.now, &mut rig.looks);
        assert_eq!(rig.pickers.deadline(), None);
        rig.answer("Cameras", cameras(&["a"]));
        rig.answer("ShareSources", sources(&["a"]));
        rig.answer("SoundApps", apps(&["a"]));
        assert_eq!(rig.answer("window:1:0", Found::Window(None)), None);
        rig.pass(SECOND * 10);
        assert_eq!((rig.begun(), rig.said()), (vec![], vec![]));
        assert_eq!(rig.pickers.deadline(), None);
    }
}
