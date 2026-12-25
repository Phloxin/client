//! One page, as the client holds it.

use std::{
    fmt, io,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use pylon_activities_api::ThemeVars;
use pylon_activities_bundles::{Capability, PlayerChoice, activity_shell, bundle, youtube_shell};
use pylon_voice_audio::program::{ProgramFeed, ProgramFigures};
use pylon_web_ipc::{
    Composition, Cursor, Edit, Key, KeyName, MAX_MESSAGE, Painted, Pointer, Rect, SharedMemory,
    SurfaceId, ToHelper, View, Wheel, clock,
    messages::{pack, unpack},
    pictures::{self, PIXEL, PictureReader},
    sound::SoundReader,
};

use crate::{
    frames::{Frame, Frames, SoundDelay},
    host::{Host, Outgoing, Stopped},
    page::{self, PageEvent, PageMessage},
    pump::{SoundPath, next_look},
};

/// What a page shows.
#[derive(Debug, Clone)]
pub enum Page {
    /// An activity's bundle. `player` is the viewer's choice, for a bundle that plays videos.
    Activity {
        activity_id: String,
        theme: ThemeVars,
        player: PlayerChoice,
    },
    /// A YouTube video, which plays at once.
    YouTube { video_id: String },
    /// A document of the caller's own, for tests and measurements. What it posts comes as
    /// `PageEvent::Document`.
    Document(String),
}

pub struct SurfaceSpec {
    pub page: Page,
    /// In CSS pixels.
    pub width: u32,
    pub height: u32,
    /// Pixels of the screen for one of those.
    pub scale: f32,
    /// Where the page's sound goes. Without one it is not heard.
    pub sound: Option<ProgramFeed>,
    /// Counts pictures that did not cross whole (`SurfaceFigures::wrong`). Costs time: for tests.
    pub check_pictures: bool,
}

impl SurfaceSpec {
    pub fn new(page: Page, width: u32, height: u32, scale: f32) -> Self {
        Self {
            page,
            width,
            height,
            scale,
            sound: None,
            check_pictures: false,
        }
    }
}

/// Why a page could not be opened.
#[derive(Debug)]
pub enum OpenError {
    /// This client has no bundle for the activity.
    UnknownActivity,
    /// That is not a video's id.
    NotAVideo,
    /// A side is 0 or beyond all screens, or the scale is no scale.
    Size,
    /// The document is larger than one message may be.
    TooLarge,
    /// No memory for its pictures or its sound.
    Memory(io::Error),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownActivity => f.write_str("no such activity in this client"),
            Self::NotAVideo => f.write_str("not a video's id"),
            Self::Size => f.write_str("a page cannot have this size"),
            Self::TooLarge => f.write_str("the page is too large"),
            Self::Memory(error) => write!(f, "no memory for the page: {error}"),
        }
    }
}

impl std::error::Error for OpenError {}

/// What a page tells. Called on a thread of the library: take it and return at once.
#[derive(Debug, Clone, PartialEq)]
pub enum SurfaceEvent {
    /// There is a picture to show now: `Surface::take_frame`. Not said again until it is taken.
    FrameReady,
    Page(PageEvent),
    Cursor(Cursor),
    /// A tooltip to show at the pointer, or none any more.
    Tooltip(Option<String>),
    /// Whether a text field has the caret, so that an input method is wanted.
    TextField(bool),
    /// Where the characters being composed are, in CSS pixels.
    Composing(Vec<Rect>),
    /// The page asked for another page to be opened; it was not. Always http or https. `by_user` is
    /// whether it followed something the user did in the page: without it, open nothing.
    OpenExternal {
        url: String,
        by_user: bool,
    },
    /// The page is gone, and nothing more comes. Drop the surface and open another.
    Stopped(Stopped),
}

pub(crate) type Events = Box<dyn Fn(SurfaceEvent) + Send + Sync>;

/// What a key that has to do with the clipboard asks of the caller, who has the clipboard: the
/// helper is no window's and may not use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardRequest {
    /// Put this on it.
    Write(String),
    /// `Surface::paste` what text it has.
    Read,
}

/// How a page's pictures and sound are doing, since it was opened.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SurfaceFigures {
    /// Pictures the helper put into the shared memory.
    pub painted: u64,
    /// Of those, written over there before they were taken from it.
    pub overwritten: u64,
    /// Of an earlier size, and so not used.
    pub outdated: u64,
    /// Taken from it, and then passed over for a newer one before they were shown.
    pub passed_over: u64,
    /// Given out by `Surface::take_frame`.
    pub shown: u64,
    /// Pictures that were not what the engine drew. Only counted when asked for.
    pub wrong: u64,
    /// The time the helper took to copy pictures in, and this process to copy them out.
    pub copy_in: Duration,
    pub copy_out: Duration,
    /// How late the page's sound is heard now, which its pictures wait for. Zero in silence.
    pub sound_delay: Duration,
    /// How the sound plays, when the page was given somewhere to play it.
    pub sound: Option<ProgramFigures>,
}

/// What the library's threads and the caller's `Surface` share.
pub(crate) struct Shared {
    pub id: SurfaceId,
    capabilities: &'static [Capability],
    /// A page of the caller's own.
    is_document: bool,
    /// Serializes event delivery with `stop`; cleared once `Stopped` has been delivered.
    events: Mutex<Option<Events>>,
    /// Nothing is told any more.
    closed: AtomicBool,
    screen: Mutex<Screen>,
    pictures: Mutex<Pictures>,
    selected: Mutex<String>,
}

/// The size the page has now.
struct Screen {
    view: View,
    generation: u32,
    /// The memory for pictures of that size.
    reader: Arc<PictureReader>,
}

#[derive(Default)]
struct Pictures {
    frames: Frames,
    sound: Option<SoundPath>,
    delay: SoundDelay,
    figures: SurfaceFigures,
}

/// A memory for pictures of a view, with room for a little more.
fn picture_memory(view: View) -> io::Result<SharedMemory> {
    let slot = (view.pixels() as usize * PIXEL).next_multiple_of(4096);
    SharedMemory::new(pictures::memory_len(slot))
}

impl Shared {
    fn pictures(&self) -> MutexGuard<'_, Pictures> {
        self.pictures.lock().unwrap()
    }

    pub fn tell(&self, event: SurfaceEvent) {
        let events = self.events.lock().unwrap();
        if !self.closed.load(Ordering::Acquire)
            && let Some(events) = events.as_ref()
        {
            events(event);
        }
    }

    /// The page's end, told once after any in-flight event callback finishes.
    pub fn stop(&self, why: Stopped) {
        let mut events = self.events.lock().unwrap();
        let was_open = !self.closed.swap(true, Ordering::AcqRel);
        let listener = events.take();
        if was_open {
            {
                // Dropping the feed is what silences it.
                let mut pictures = self.pictures();
                pictures.frames.clear_all();
                pictures.sound = None;
                pictures.delay.silent();
            }
            if let Some(listener) = listener {
                listener(SurfaceEvent::Stopped(why));
            }
        }
    }

    /// Takes a picture out of the shared memory. Whether the pump has to see to it.
    pub fn painted(&self, painted: &Painted) -> bool {
        let began = Instant::now();
        let (view, reader) = {
            let screen = self.screen.lock().unwrap();
            let current = painted.generation == screen.generation
                && (painted.width, painted.height) == screen.view.picture();
            (current.then_some(screen.view), Arc::clone(&screen.reader))
        };
        let mut pixels = {
            let mut pictures = self.pictures();
            pictures.figures.painted += 1;
            pictures.figures.overwritten = painted.overwritten;
            pictures.figures.copy_in += Duration::from_micros(painted.copy_us.into());
            if view.is_none() {
                pictures.figures.outdated += 1;
                return false;
            }
            pictures.frames.buffer()
        };
        let view = view.expect("checked above");
        let taken = reader.take(painted, &mut pixels);
        let copy_out = began.elapsed();
        let wrong = taken
            && painted
                .checksum
                .is_some_and(|sum| pictures::checksum(&pixels) != sum);

        let mut news = false;
        let mut waits = false;
        {
            // In this order, as `resize` has it: no picture of the old size comes after it.
            let screen = self.screen.lock().unwrap();
            let mut pictures = self.pictures();
            pictures.figures.copy_out += copy_out;
            pictures.figures.wrong += u64::from(wrong);
            if !taken || screen.generation != painted.generation {
                pictures.frames.give_back(pixels);
            } else {
                let painted_at = clock::instant(painted.painted_us);
                let frame = Frame {
                    pixels,
                    width: painted.width,
                    height: painted.height,
                    view: (view.width, view.height),
                    painted_at,
                    present_at: painted_at + pictures.delay.get(),
                };
                news = pictures.frames.add(frame, Instant::now());
                waits = pictures.frames.next_due().is_some();
            }
        }
        if news {
            self.tell(SurfaceEvent::FrameReady);
        }
        waits
    }

    pub fn sounding(&self, on: bool) {
        let mut pictures = self.pictures();
        let Pictures { sound, delay, .. } = &mut *pictures;
        if let Some(sound) = sound {
            sound.set_on(on, delay);
        }
    }

    /// The pump's turn: moves the sound on, and gives out the picture that is due. When to look
    /// again.
    pub fn keep_time(&self, output: Duration) -> Option<Instant> {
        let (news, next) = {
            let mut pictures = self.pictures();
            let Pictures {
                sound,
                delay,
                frames,
                ..
            } = &mut *pictures;
            if let Some(sound) = sound {
                sound.keep_time(output, delay);
            }
            let news = frames.advance(Instant::now());
            let on = sound.as_ref().is_some_and(SoundPath::is_on);
            (news, next_look(on, frames.next_due()))
        };
        if news {
            self.tell(SurfaceEvent::FrameReady);
        }
        next
    }

    /// What the page posted. An answer that is owed whatever the caller does, to be sent back.
    pub fn posted(&self, packed: &[u8]) -> Option<Vec<u8>> {
        let Some((json, bytes)) = unpack(packed) else {
            self.tell(SurfaceEvent::Page(PageEvent::Dropped(
                "not a message".to_owned(),
            )));
            return None;
        };
        let bytes = bytes.map(<[u8]>::to_vec);
        if self.is_document {
            let json = json.to_owned();
            self.tell(SurfaceEvent::Page(PageEvent::Document { json, bytes }));
            return None;
        }
        let (event, owed) = page::read(json, bytes, self.capabilities);
        self.tell(SurfaceEvent::Page(event));
        owed.map(|owed| {
            let (json, bytes) = owed.message().encode();
            pack(&json, bytes.as_deref())
        })
    }

    pub fn selected(&self, text: String) {
        *self.selected.lock().unwrap() = text;
    }
}

/// A page. It closes when this is dropped.
///
/// Nothing here waits for the helper. Once the page has stopped (`SurfaceEvent::Stopped`) every call
/// does nothing.
pub struct Surface {
    host: Arc<Host>,
    shared: Arc<Shared>,
}

impl Surface {
    pub(crate) fn open(
        host: Arc<Host>,
        id: SurfaceId,
        spec: SurfaceSpec,
        events: Events,
    ) -> Result<Self, OpenError> {
        let SurfaceSpec {
            page,
            width,
            height,
            scale,
            sound,
            check_pictures,
        } = spec;
        let is_document = matches!(page, Page::Document(_));
        let mut capabilities: &'static [Capability] = &[];
        let document = match page {
            Page::Activity {
                activity_id,
                theme,
                player,
            } => {
                let bundle = bundle(&activity_id).ok_or(OpenError::UnknownActivity)?;
                capabilities = bundle.capabilities;
                activity_shell(&activity_id, &theme, player).ok_or(OpenError::UnknownActivity)?
            }
            Page::YouTube { video_id } => youtube_shell(&video_id).ok_or(OpenError::NotAVideo)?,
            Page::Document(document) => document,
        };
        // Beside it goes a message of a few hundred bytes.
        if document.len() > MAX_MESSAGE - 64 * 1024 {
            return Err(OpenError::TooLarge);
        }
        let view = View::drawn(width, height, scale).ok_or(OpenError::Size)?;
        let reader = PictureReader::new(picture_memory(view).map_err(OpenError::Memory)?);
        let reader = Arc::new(reader);
        let mut to_helper = vec![Outgoing {
            message: ToHelper::Open {
                surface: id,
                view,
                generation: 1,
                frame_rate: 60,
                checksums: check_pictures,
            },
            bytes: document.into_bytes(),
            memory: Some(Arc::clone(reader.memory())),
        }];
        let mut sounds = None;
        if let Some(feed) = sound {
            let sound = SoundReader::new().map_err(OpenError::Memory)?;
            to_helper.push(Outgoing {
                message: ToHelper::Sound { surface: id },
                bytes: Vec::new(),
                memory: Some(Arc::clone(sound.memory())),
            });
            sounds = Some(SoundPath::new(sound, feed));
        }
        let shared = Arc::new(Shared {
            id,
            capabilities,
            is_document,
            events: Mutex::new(Some(events)),
            closed: AtomicBool::new(false),
            screen: Mutex::new(Screen {
                view,
                generation: 1,
                reader,
            }),
            pictures: Mutex::new(Pictures {
                sound: sounds,
                ..Default::default()
            }),
            selected: Mutex::default(),
        });
        host.opened(&shared, to_helper);
        Ok(Self { host, shared })
    }

    fn send(&self, message: ToHelper) {
        self.send_with(message, Vec::new());
    }

    fn send_with(&self, message: ToHelper, bytes: Vec<u8>) {
        if !self.shared.closed.load(Ordering::Acquire) {
            self.host.send(Outgoing {
                message,
                bytes,
                memory: None,
            });
        }
    }

    /// Gives the page another size, in CSS pixels, on a screen with this many pixels for one. No
    /// picture of the old size is given out after this. False for a size a page cannot have, or when
    /// there is no memory for it; then nothing changes.
    pub fn resize(&self, width: u32, height: u32, scale: f32) -> bool {
        let Some(view) = View::drawn(width, height, scale) else {
            return false;
        };
        let mut screen = self.shared.screen.lock().unwrap();
        if screen.view == view {
            return true;
        }
        let needed = view.pixels() as usize * PIXEL;
        // New memory when it does not fit, and when most of it would be of no use any more.
        let wasteful = pictures::slot_len(screen.reader.memory()) / 4 > needed.max(1 << 20);
        let mut memory = None;
        if !screen.reader.fits(needed) || wasteful {
            let Ok(new) = picture_memory(view) else {
                return false;
            };
            screen.reader = Arc::new(PictureReader::new(new));
            memory = Some(Arc::clone(screen.reader.memory()));
        }
        screen.view = view;
        screen.generation = screen.generation.wrapping_add(1);
        self.shared.pictures().frames.clear();
        let message = ToHelper::View {
            surface: self.shared.id,
            view,
            generation: screen.generation,
        };
        if !self.shared.closed.load(Ordering::Acquire) {
            self.host.send(Outgoing {
                message,
                bytes: Vec::new(),
                memory,
            });
        }
        true
    }

    /// Hidden, a page gives no pictures and costs next to nothing to draw. Its sound and its script
    /// go on.
    pub fn set_hidden(&self, hidden: bool) {
        let surface = self.shared.id;
        self.send(ToHelper::Hidden { surface, hidden });
    }

    /// Whether the page has the keyboard.
    pub fn set_focused(&self, focused: bool) {
        let surface = self.shared.id;
        self.send(ToHelper::Focus { surface, focused });
    }

    /// The engine drops what is done to a page before its first picture.
    pub fn pointer(&self, pointer: Pointer) {
        let surface = self.shared.id;
        self.send(ToHelper::Pointer { surface, pointer });
    }

    pub fn wheel(&self, wheel: Wheel) {
        let surface = self.shared.id;
        self.send(ToHelper::Wheel { surface, wheel });
    }

    /// A key going down or up. The keys for copy, cut and paste do not go to the page: they come
    /// back as what to do with the clipboard.
    #[must_use = "the caller has the clipboard"]
    pub fn key(&self, key: Key) -> Option<ClipboardRequest> {
        if let Some(edit) = clipboard_key(&key) {
            if !key.down {
                return None;
            }
            return match edit {
                ClipboardKey::Paste => Some(ClipboardRequest::Read),
                ClipboardKey::Copy => self.selected_text().map(ClipboardRequest::Write),
                ClipboardKey::Cut => {
                    let text = self.selected_text()?;
                    self.edit(Edit::Delete);
                    Some(ClipboardRequest::Write(text))
                }
            };
        }
        let surface = self.shared.id;
        self.send(ToHelper::Key { surface, key });
        None
    }

    /// Puts text in at the caret, over what is selected: what an input method has finished.
    pub fn commit_text(&self, text: &str) {
        let (surface, text) = (self.shared.id, text.to_owned());
        self.send(ToHelper::Text { surface, text });
    }

    /// The clipboard's text, for the page.
    pub fn paste(&self, text: &str) {
        self.commit_text(text);
    }

    pub fn compose(&self, composition: Composition) {
        let surface = self.shared.id;
        self.send(ToHelper::Compose {
            surface,
            composition,
        });
    }

    pub fn edit(&self, edit: Edit) {
        let surface = self.shared.id;
        self.send(ToHelper::Edit { surface, edit });
    }

    /// The text selected in the page, if any.
    pub fn selected_text(&self) -> Option<String> {
        let selected = self.shared.selected.lock().unwrap();
        (!selected.is_empty()).then(|| selected.clone())
    }

    /// Says something to the page. The page listens once it has said something itself: a bundle once
    /// it is `Ready`. Messages stay in order.
    pub fn post(&self, message: PageMessage<'_>) {
        let (json, bytes) = message.encode();
        self.post_document(&json, bytes.as_deref());
    }

    /// Says something to a page of `Page::Document`.
    pub fn post_document(&self, json: &str, bytes: Option<&[u8]>) {
        let surface = self.shared.id;
        self.send_with(ToHelper::Post { surface }, pack(json, bytes));
    }

    /// The picture to show now, once. None when it was taken already, and after a resize until the
    /// page has been drawn at its new size.
    pub fn take_frame(&self) -> Option<Frame> {
        let mut pictures = self.shared.pictures();
        let frame = pictures.frames.take()?;
        pictures.figures.shown += 1;
        Some(frame)
    }

    /// Gives a frame's pixels back once they are no longer needed. Not a must: it saves the next
    /// frame from asking the system for memory.
    pub fn give_back(&self, pixels: Vec<u8>) {
        self.shared.pictures().frames.give_back(pixels);
    }

    pub fn figures(&self) -> SurfaceFigures {
        let pictures = self.shared.pictures();
        SurfaceFigures {
            passed_over: pictures.frames.passed_over,
            sound_delay: pictures.delay.get(),
            sound: pictures.sound.as_ref().map(SoundPath::figures),
            ..pictures.figures
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        let surface = self.shared.id;
        let open = !self.shared.closed.swap(true, Ordering::AcqRel);
        if open {
            let message = ToHelper::Close { surface };
            self.host.send(Outgoing {
                message,
                bytes: Vec::new(),
                memory: None,
            });
        }
        let mut pictures = self.shared.pictures();
        pictures.frames.clear_all();
        // Its sound ends now, and not when the helper has heard of it.
        pictures.sound = None;
        drop(pictures);
        self.host.closed(surface);
    }
}

impl fmt::Debug for Surface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Surface").field(&self.shared.id.0).finish()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ClipboardKey {
    Copy,
    Cut,
    Paste,
}

fn clipboard_key(key: &Key) -> Option<ClipboardKey> {
    let held = key.modifiers;
    if held.alt || held.meta {
        return None;
    }
    match (key.name, held.control, held.shift) {
        (KeyName::Character('c' | 'C'), true, false) => Some(ClipboardKey::Copy),
        (KeyName::Character('x' | 'X'), true, false) => Some(ClipboardKey::Cut),
        // With Shift: as plain text, which is all there is.
        (KeyName::Character('v' | 'V'), true, _) => Some(ClipboardKey::Paste),
        (KeyName::Insert, true, false) => Some(ClipboardKey::Copy),
        (KeyName::Insert, false, true) => Some(ClipboardKey::Paste),
        (KeyName::Delete, false, true) => Some(ClipboardKey::Cut),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_web_ipc::Modifiers;

    #[test]
    fn the_clipboards_keys_are_known() {
        let key = |name, control, shift, alt| Key {
            name,
            down: true,
            repeat: false,
            modifiers: Modifiers {
                control,
                shift,
                alt,
                meta: false,
            },
            text: None,
        };
        use KeyName::*;
        for (key, expected) in [
            (
                key(Character('c'), true, false, false),
                Some(ClipboardKey::Copy),
            ),
            (
                key(Character('x'), true, false, false),
                Some(ClipboardKey::Cut),
            ),
            (
                key(Character('v'), true, false, false),
                Some(ClipboardKey::Paste),
            ),
            (
                key(Character('V'), true, true, false),
                Some(ClipboardKey::Paste),
            ),
            (key(Insert, false, true, false), Some(ClipboardKey::Paste)),
            (key(Insert, true, false, false), Some(ClipboardKey::Copy)),
            (key(Delete, false, true, false), Some(ClipboardKey::Cut)),
            (key(Character('v'), false, false, false), None),
            (key(Character('v'), true, false, true), None),
            (key(Delete, false, false, false), None),
            (key(Character('z'), true, false, false), None),
        ] {
            assert_eq!(clipboard_key(&key), expected, "{key:?}");
        }
    }

    #[test]
    fn tell_and_stop_are_serialized_and_nothing_runs_after_stopped() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };

        for _ in 0..40 {
            let active = Arc::new(AtomicUsize::new(0));
            let overlap = Arc::new(AtomicBool::new(false));
            let stopped_count = Arc::new(AtomicUsize::new(0));
            let after_stopped = Arc::new(AtomicBool::new(false));

            let (a, o, sc, aft) = (
                Arc::clone(&active),
                Arc::clone(&overlap),
                Arc::clone(&stopped_count),
                Arc::clone(&after_stopped),
            );
            let view = View::drawn(10, 10, 1.0).unwrap();
            let reader = Arc::new(PictureReader::new(picture_memory(view).unwrap()));
            let shared = Arc::new(Shared {
                id: SurfaceId(1),
                capabilities: &[],
                is_document: true,
                events: Mutex::new(Some(Box::new(move |event| {
                    if a.fetch_add(1, Ordering::SeqCst) != 0 {
                        o.store(true, Ordering::SeqCst);
                    }
                    if sc.load(Ordering::SeqCst) > 0 {
                        aft.store(true, Ordering::SeqCst);
                    }
                    std::thread::yield_now();
                    if matches!(event, SurfaceEvent::Stopped(_)) {
                        sc.fetch_add(1, Ordering::SeqCst);
                    }
                    a.fetch_sub(1, Ordering::SeqCst);
                }))),
                closed: AtomicBool::new(false),
                screen: Mutex::new(Screen {
                    view,
                    generation: 1,
                    reader,
                }),
                pictures: Mutex::default(),
                selected: Mutex::default(),
            });

            let barrier = Arc::new(Barrier::new(4));
            let mut threads = Vec::new();
            for _ in 0..2 {
                let s = Arc::clone(&shared);
                let b = Arc::clone(&barrier);
                threads.push(std::thread::spawn(move || {
                    b.wait();
                    for _ in 0..200 {
                        s.tell(SurfaceEvent::FrameReady);
                    }
                }));
            }
            for _ in 0..2 {
                let s = Arc::clone(&shared);
                let b = Arc::clone(&barrier);
                threads.push(std::thread::spawn(move || {
                    b.wait();
                    std::thread::yield_now();
                    s.stop(Stopped::HostEnded);
                }));
            }
            for thread in threads {
                thread.join().unwrap();
            }
            // Any subsequent tell must also be ignored.
            shared.tell(SurfaceEvent::FrameReady);
            assert!(!overlap.load(Ordering::SeqCst));
            assert_eq!(stopped_count.load(Ordering::SeqCst), 1);
            assert!(!after_stopped.load(Ordering::SeqCst));
        }
    }
}
