//! One page, off screen: what the engine tells about it, and what is done to it.
//!
//! Everything here runs on the engine's main thread except the sound, which the engine hands over on
//! a thread of its own, and the page's document, which it asks for on another.

use std::{
    cell::Cell,
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
};

use cef::*;
use pylon_web_ipc::{
    Composition, Cursor, Edit, Key, Pointer, SHELL_ORIGIN, SharedMemory, SurfaceId, ToHost, View,
    Wheel, clock,
    pictures::{self, Drawn, Over, PictureWriter},
    sound::{self, SoundWriter},
};

use crate::{browser, confined, input, link, page, text};

type Area = pylon_web_ipc::Rect;

/// The longest address passed on to be opened elsewhere.
const LONGEST_ADDRESS: usize = 8 * 1024;
/// The most text told of a tooltip or a selection.
const MOST_TEXT: usize = 1024 * 1024;

static SURFACES: Mutex<BTreeMap<SurfaceId, Arc<Surface>>> = Mutex::new(BTreeMap::new());

pub fn find(id: SurfaceId) -> Option<Arc<Surface>> {
    SURFACES.lock().unwrap().get(&id).cloned()
}

pub fn none_open() -> bool {
    SURFACES.lock().unwrap().is_empty()
}

pub fn close_all() {
    let all: Vec<_> = SURFACES.lock().unwrap().values().cloned().collect();
    for surface in all {
        surface.close();
    }
}

/// What a page is opened with.
pub struct Open {
    pub id: SurfaceId,
    pub document: Vec<u8>,
    pub pictures: SharedMemory,
    pub view: View,
    pub generation: u32,
    pub frame_rate: u32,
    pub checksums: bool,
}

pub struct Surface {
    id: SurfaceId,
    address: String,
    document: Arc<Vec<u8>>,
    checksums: bool,
    frame_rate: i32,
    shown: Mutex<Shown>,
    sound: Mutex<Option<SoundWriter>>,
    browser: Mutex<Option<Browser>>,
    /// To be closed, also when it is not there yet.
    closing: AtomicBool,
    /// Whether the page should have focus once the browser exists.
    focused: AtomicBool,
    /// The process that runs the page has been seen to be confined. Nothing of the page is passed on
    /// before.
    confined: AtomicBool,
    /// Whether the engine currently reports an active audio stream for this page.
    sounding: AtomicBool,
    /// Serializes `confined`/`sounding` transitions so `ToHost::Sandbox` always precedes
    /// `ToHost::Sounding` and audio start/stop events cannot reorder around confinement.
    sounding_lock: Mutex<()>,
    /// Number of channels reported by `on_audio_stream_started`.
    channels: AtomicI32,
    /// The frame whose focused element takes text.
    field: Mutex<Option<String>>,
}

/// How the page is drawn.
struct Shown {
    view: View,
    generation: u32,
    hidden: bool,
    pictures: PictureWriter,
    /// An open list of choices, which the engine draws apart.
    popup: Option<Popup>,
}

#[derive(Default)]
struct Popup {
    /// In CSS pixels.
    at: Area,
    pixels: Vec<u8>,
    size: (i32, i32),
}

pub fn open(open: Open) {
    let address = format!("{SHELL_ORIGIN}/{}", open.id.0);
    let surface = Arc::new(Surface {
        id: open.id,
        address: address.clone(),
        document: Arc::new(open.document),
        checksums: open.checksums,
        frame_rate: open.frame_rate.clamp(1, 60) as i32,
        shown: Mutex::new(Shown {
            view: open.view,
            generation: open.generation,
            hidden: false,
            pictures: PictureWriter::new(open.pictures),
            popup: None,
        }),
        sound: Mutex::default(),
        browser: Mutex::default(),
        closing: AtomicBool::new(false),
        focused: AtomicBool::new(false),
        confined: AtomicBool::new(false),
        sounding: AtomicBool::new(false),
        sounding_lock: Mutex::new(()),
        channels: AtomicI32::new(0),
        field: Mutex::new(None),
    });
    let mut surfaces = SURFACES.lock().unwrap();
    if surfaces.contains_key(&open.id) {
        return;
    }
    surfaces.insert(open.id, Arc::clone(&surface));
    drop(surfaces);

    let window = WindowInfo::default().set_as_windowless(Default::default());
    let settings = BrowserSettings {
        windowless_frame_rate: surface.frame_rate,
        javascript_close_windows: State::DISABLED,
        // The clipboard is the client's: a page gets what the user pastes and no more.
        javascript_access_clipboard: State::DISABLED,
        javascript_dom_paste: State::DISABLED,
        background_color: 0xff00_0000,
        ..Default::default()
    };
    let made = browser::pages_context().is_some_and(|mut context| {
        let made = browser_host_create_browser(
            Some(&window),
            Some(&mut Handlers::new(Arc::clone(&surface))),
            Some(&text(&address)),
            Some(&settings),
            None,
            Some(&mut context),
        );
        made == 1
    });
    if !made {
        let why = "the page could not be made".to_owned();
        link::say(ToHost::Crashed {
            surface: surface.id,
            why,
        });
        surface.gone();
    }
}

impl Surface {
    fn host(&self) -> Option<BrowserHost> {
        self.browser.lock().unwrap().as_ref()?.host()
    }

    fn main_frame(&self) -> Option<Frame> {
        let browser = self.browser.lock().unwrap().clone()?;
        browser.main_frame().filter(|frame| self.is_page(frame))
    }

    /// Whether a frame is the page itself: the main one, at the page's own address.
    fn is_page(&self, frame: &Frame) -> bool {
        frame.is_main() == 1 && CefString::from(&frame.url()).to_string() == self.address
    }

    pub fn set_sound(&self, memory: SharedMemory) {
        *self.sound.lock().unwrap() = SoundWriter::new(memory);
    }

    pub fn set_view(&self, view: View, generation: u32, memory: Option<SharedMemory>) {
        {
            let mut shown = self.shown.lock().unwrap();
            shown.view = view;
            shown.generation = generation;
            // Where an open list belongs in the new view is told anew.
            shown.popup = None;
            if let Some(memory) = memory {
                shown.pictures.replace(memory);
            }
        }
        if let Some(host) = self.host() {
            host.notify_screen_info_changed();
            host.was_resized();
            host.invalidate(PaintElementType::VIEW);
        }
    }

    /// The engine goes on painting a hidden page that makes sound, so hidden is one picture a second
    /// that goes nowhere, and not the engine's own idea of it, which would also slow the page down.
    pub fn set_hidden(&self, hidden: bool) {
        {
            let mut shown = self.shown.lock().unwrap();
            if shown.hidden == hidden {
                return;
            }
            shown.hidden = hidden;
        }
        if let Some(host) = self.host() {
            host.set_windowless_frame_rate(if hidden { 1 } else { self.frame_rate });
            if !hidden {
                host.invalidate(PaintElementType::VIEW);
            }
        }
    }

    pub fn set_focus(&self, focused: bool) {
        self.focused.store(focused, Ordering::Relaxed);
        if let Some(host) = self.host() {
            host.set_focus(focused.into());
        }
    }

    pub fn pointer(&self, pointer: &Pointer) {
        if let Some(host) = self.host() {
            input::pointer(&host, pointer);
        }
    }

    pub fn wheel(&self, wheel: &Wheel) {
        if let Some(host) = self.host() {
            input::wheel(&host, wheel);
        }
    }

    pub fn key(&self, key: &Key) {
        if let Some(host) = self.host() {
            input::key(&host, key);
        }
    }

    pub fn text(&self, value: &str) {
        if let Some(host) = self.host() {
            host.ime_commit_text(Some(&text(value)), Some(&NOWHERE), 0);
        }
    }

    pub fn compose(&self, composition: &Composition) {
        let Some(host) = self.host() else {
            return;
        };
        match composition {
            Composition::Set {
                text: value,
                selected,
            } => {
                let to = value.encode_utf16().count() as u32;
                let underline = CompositionUnderline {
                    range: Range { from: 0, to },
                    color: 0xff88_8888,
                    style: CompositionUnderlineStyle::SOLID,
                    ..Default::default()
                };
                let selection = composition_selection(*selected, to);
                host.ime_set_composition(
                    Some(&text(value)),
                    Some(&[underline]),
                    Some(&NOWHERE),
                    Some(&selection),
                );
            }
            Composition::Finish => host.ime_finish_composing_text(0),
            Composition::Cancel => host.ime_cancel_composition(),
        }
    }

    pub fn edit(&self, edit: Edit) {
        let browser = self.browser.lock().unwrap().clone();
        let Some(frame) = browser.and_then(|browser| browser.focused_frame()) else {
            return;
        };
        match edit {
            Edit::Delete => frame.del(),
            Edit::SelectAll => frame.select_all(),
            Edit::Undo => frame.undo(),
            Edit::Redo => frame.redo(),
        }
    }

    pub fn post(&self, data: &[u8]) {
        if let (Some(frame), Some(mut message)) = (self.main_frame(), page::message(data)) {
            frame.send_process_message(ProcessId::RENDERER, Some(&mut message));
        }
    }

    pub fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        if let Some(host) = self.host() {
            host.close_browser(1);
        }
    }

    fn gone(&self) {
        *self.browser.lock().unwrap() = None;
        SURFACES.lock().unwrap().remove(&self.id);
        link::say(ToHost::Closed { surface: self.id });
        browser::end_if_empty();
    }

    /// Updates whether an audio stream is active and forwards it once the page is confined.
    fn set_sounding(&self, on: bool) {
        let _guard = self.sounding_lock.lock().unwrap();
        self.sounding.store(on, Ordering::Release);
        if self.confined.load(Ordering::Acquire) {
            link::say(ToHost::Sounding {
                surface: self.id,
                on,
            });
        }
    }

    /// A process that runs a frame of the page has begun. Until each has been seen to be confined
    /// the page stays silent, and the client, told of one that is not, ends the helper.
    fn process_began(&self, pid: u32) {
        let report = confined::report(pid);
        let confined = report.renderers_confined;
        {
            let _guard = self.sounding_lock.lock().unwrap();
            link::say(ToHost::Sandbox(report));
            self.confined.store(confined, Ordering::Release);
            if confined && self.sounding.load(Ordering::Acquire) {
                link::say(ToHost::Sounding {
                    surface: self.id,
                    on: true,
                });
            }
        }
        if confined && let Some(host) = self.host() {
            host.invalidate(PaintElementType::VIEW);
        }
    }

    /// Something else in a frame has the focus. The engine's own request for a keyboard comes only
    /// after a click or a tap, and a field can be reached with the Tab key.
    fn focus_moved(&self, frame: &Frame, takes_text: bool) {
        let frame = CefString::from(&frame.identifier()).to_string();
        let mut field = self.field.lock().unwrap();
        let had = field.is_some();
        if takes_text {
            *field = Some(frame);
        } else if field.as_ref() == Some(&frame) {
            // Another frame's word can come after the one of the frame that has the focus now.
            *field = None;
        }
        let focused = field.is_some();
        if focused != had {
            let surface = self.id;
            link::say(ToHost::TextField { surface, focused });
        }
    }

    fn painted(&self, pixels: &[u8], width: u32, height: u32) {
        let painted_us = clock::now_us();
        let mut shown = self.shown.lock().unwrap();
        let shown = &mut *shown;
        // A picture of a size the page no longer has is one made before the page knew.
        if shown.hidden
            || !self.confined.load(Ordering::Acquire)
            || shown.view.picture() != (width, height)
        {
            return;
        }
        let scale = shown.view.scale;
        let over = shown.popup.as_ref().filter(|p| !p.pixels.is_empty());
        let over = over.map(|popup| Over {
            pixels: &popup.pixels,
            at: Area {
                x: (popup.at.x as f32 * scale).round() as i32,
                y: (popup.at.y as f32 * scale).round() as i32,
                width: popup.size.0,
                height: popup.size.1,
            },
        });
        let drawn = Drawn {
            pixels,
            width,
            height,
            over,
        };
        let Some(mut picture) = shown.pictures.write(drawn, shown.generation) else {
            return;
        };
        picture.painted_us = painted_us;
        picture.copy_us = clock::since(painted_us).as_micros() as u32;
        if self.checksums {
            // What the engine gave, not what was written: the two are to be the same. An open list
            // is no part of it.
            picture.checksum = drawn.over.is_none().then(|| pictures::checksum(pixels));
        }
        link::say(ToHost::Painted {
            surface: self.id,
            picture,
        });
    }

    fn open_elsewhere(&self, address: Option<&CefString>, by_user: bool) {
        let url = address.map(ToString::to_string).unwrap_or_default();
        let web = url.starts_with("https://") || url.starts_with("http://");
        if web && url.len() <= LONGEST_ADDRESS && !url.starts_with(SHELL_ORIGIN) {
            link::say(ToHost::OpenExternal {
                surface: self.id,
                url,
                by_user,
            });
        }
    }
}

/// Clamps and normalizes a UTF-16 composition selection range so `from <= to <= len_utf16`.
fn composition_selection(selected: (u32, u32), len_utf16: u32) -> Range {
    let (from, to) = (selected.0.min(selected.1), selected.0.max(selected.1));
    Range {
        from: from.min(len_utf16),
        to: to.min(len_utf16),
    }
}

/// "No range": what is composed or selected.
const NOWHERE: Range = Range {
    from: u32::MAX,
    to: u32::MAX,
};

fn area(rect: &Rect) -> Area {
    Area {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}

/// The start of a text, no longer than what is passed on.
fn told(value: Option<&CefString>) -> String {
    let mut value = value.map(ToString::to_string).unwrap_or_default();
    value.truncate(value.floor_char_boundary(MOST_TEXT));
    value
}

wrap_client! {
    struct Handlers {
        surface: Arc<Surface>,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(Painter::new(Arc::clone(&self.surface)))
        }

        fn audio_handler(&self) -> Option<AudioHandler> {
            Some(Listener::new(Arc::clone(&self.surface)))
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(Display::new(Arc::clone(&self.surface)))
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(Requests::new(Arc::clone(&self.surface)))
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(Life::new(Arc::clone(&self.surface)))
        }

        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(NoMenu::new())
        }

        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(NoFiles::new())
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(NoDownloads::new())
        }

        fn drag_handler(&self) -> Option<DragHandler> {
            Some(NoDrags::new())
        }

        fn focus_handler(&self) -> Option<FocusHandler> {
            Some(Focus::new())
        }

        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(NoQuestions::new())
        }

        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(NoPermissions::new())
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> i32 {
            let (Some(frame), Some(message)) = (frame, message) else {
                return 0;
            };
            let name = CefString::from(&message.name()).to_string();
            if name == page::HERE {
                let pid = message.argument_list().map_or(0, |a| a.int(0));
                self.surface.process_began(pid as u32);
                return 1;
            }
            if name == page::FIELD {
                let takes_text = message.argument_list().is_some_and(|a| a.bool(0) == 1);
                self.surface.focus_moved(frame, takes_text);
                return 1;
            }
            // The page's side gives only the page itself something to send with. That side runs
            // where pages run, so the frame a message came from is looked at again here.
            if name == page::POST
                && self.surface.is_page(frame)
                && self.surface.confined.load(Ordering::Acquire)
                && let Some(data) = page::data(message)
            {
                let surface = self.surface.id;
                link::say_with(ToHost::Posted { surface }, data);
            }
            1
        }
    }
}

/// Minimum desktop screen dimensions reported to off-screen pages, with a reserved work-area bar.
/// Mirroring `screen == available == view` (e.g. a 1280x720 embedded surface) trips headless
/// attestation checks on YouTube SABR playback after ~45 s (`onError: 5`).
const MIN_SCREEN_WIDTH: i32 = 1920;
const MIN_SCREEN_HEIGHT: i32 = 1080;
const WORK_AREA_BAR: i32 = 32;

wrap_render_handler! {
    struct Painter {
        surface: Arc<Surface>,
    }

    impl RenderHandler {
        fn root_screen_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) -> i32 {
            let view = self.surface.shown.lock().unwrap().view;
            if let Some(rect) = rect {
                *rect = root_rect(view);
            }
            1
        }

        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let view = self.surface.shown.lock().unwrap().view;
            if let Some(rect) = rect {
                *rect = whole(view);
            }
        }

        fn screen_info(
            &self,
            _browser: Option<&mut Browser>,
            info: Option<&mut ScreenInfo>,
        ) -> i32 {
            let Some(info) = info else {
                return 0;
            };
            let view = self.surface.shown.lock().unwrap().view;
            let (rect, available) = screen_rects(view);
            info.device_scale_factor = view.scale;
            info.depth = 24;
            info.depth_per_component = 8;
            info.rect = rect;
            info.available_rect = available;
            1
        }

        fn on_popup_show(&self, browser: Option<&mut Browser>, show: i32) {
            let mut shown = self.surface.shown.lock().unwrap();
            shown.popup = (show == 1).then(Popup::default);
            drop(shown);
            repaint(browser);
        }

        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            let mut shown = self.surface.shown.lock().unwrap();
            if let (Some(popup), Some(rect)) = (&mut shown.popup, rect) {
                popup.at = area(rect);
            }
        }

        fn on_paint(
            &self,
            browser: Option<&mut Browser>,
            kind: PaintElementType,
            _dirty: Option<&[Rect]>,
            buffer: *const u8,
            width: i32,
            height: i32,
        ) {
            if buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let len = width as usize * height as usize * pictures::PIXEL;
            // SAFETY: the engine's buffer has a picture of this size until this returns.
            let pixels = unsafe { std::slice::from_raw_parts(buffer, len) };
            if kind == PaintElementType::VIEW {
                self.surface.painted(pixels, width as u32, height as u32);
                return;
            }
            let mut shown = self.surface.shown.lock().unwrap();
            if let Some(popup) = &mut shown.popup {
                popup.size = (width, height);
                popup.pixels.clear();
                popup.pixels.extend_from_slice(pixels);
            }
            drop(shown);
            // It goes on top of the page's next picture.
            repaint(browser);
        }

        fn on_text_selection_changed(
            &self,
            _browser: Option<&mut Browser>,
            selected: Option<&CefString>,
            _range: Option<&Range>,
        ) {
            let surface = self.surface.id;
            let text = told(selected);
            link::say(ToHost::Selected { surface, text });
        }

        fn on_ime_composition_range_changed(
            &self,
            _browser: Option<&mut Browser>,
            _range: Option<&Range>,
            characters: Option<&[Rect]>,
        ) {
            let surface = self.surface.id;
            let characters = characters.unwrap_or_default().iter().map(area).collect();
            link::say(ToHost::Composing { surface, characters });
        }
    }
}

fn whole(view: View) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: view.width as i32,
        height: view.height as i32,
    }
}

fn root_rect(view: View) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: view.width as i32,
        height: (view.height as i32).saturating_add(WORK_AREA_BAR),
    }
}

fn screen_rects(view: View) -> (Rect, Rect) {
    let width = (view.width as i32).max(MIN_SCREEN_WIDTH);
    let height = (view.height as i32).max(MIN_SCREEN_HEIGHT);
    let rect = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let available = Rect {
        x: 0,
        y: 0,
        width,
        height: height - WORK_AREA_BAR,
    };
    (rect, available)
}

fn repaint(browser: Option<&mut Browser>) {
    if let Some(host) = browser.and_then(|browser| browser.host()) {
        host.invalidate(PaintElementType::VIEW);
    }
}

wrap_audio_handler! {
    struct Listener {
        surface: Arc<Surface>,
    }

    impl AudioHandler {
        fn audio_parameters(
            &self,
            _browser: Option<&mut Browser>,
            params: Option<&mut AudioParameters>,
        ) -> i32 {
            let Some(params) = params else {
                return 0;
            };
            params.sample_rate = sound::RATE as i32;
            params.frames_per_buffer = sound::PACKET_FRAMES as i32;
            params.channel_layout = ChannelLayout::LAYOUT_STEREO;
            1
        }

        fn on_audio_stream_started(
            &self,
            _browser: Option<&mut Browser>,
            _params: Option<&AudioParameters>,
            channels: i32,
        ) {
            self.surface.channels.store(channels, Ordering::Release);
            self.surface.set_sounding(true);
        }

        fn on_audio_stream_packet(
            &self,
            _browser: Option<&mut Browser>,
            data: *mut *const f32,
            frames: i32,
            pts: i64,
        ) {
            let meant = meant(pts, clock::now_us());
            let channels = self.surface.channels.load(Ordering::Acquire);
            if data.is_null()
                || frames <= 0
                || channels <= 0
                || !self.surface.confined.load(Ordering::Acquire)
            {
                return;
            }
            let frames = frames as usize;
            // SAFETY: `data` is non-null and holds at least `channels` channel pointers for the
            // duration of this callback; each pointer is checked for null before creating a slice
            // of `frames` samples.
            let (left, right) = unsafe {
                let left_ptr = *data;
                if left_ptr.is_null() {
                    return;
                }
                let right_ptr = if channels >= 2 {
                    let ptr = *data.add(1);
                    if ptr.is_null() {
                        return;
                    }
                    ptr
                } else {
                    left_ptr
                };
                (
                    std::slice::from_raw_parts(left_ptr, frames),
                    std::slice::from_raw_parts(right_ptr, frames),
                )
            };
            if let Some(sound) = &mut *self.surface.sound.lock().unwrap() {
                sound.write(left, right, meant);
            }
        }

        fn on_audio_stream_stopped(&self, _browser: Option<&mut Browser>) {
            self.surface.channels.store(0, Ordering::Release);
            self.surface.set_sounding(false);
        }

        fn on_audio_stream_error(&self, _browser: Option<&mut Browser>, _why: Option<&CefString>) {
            self.surface.channels.store(0, Ordering::Release);
            self.surface.set_sounding(false);
        }
    }
}

/// When a packet of sound was to be heard, by the engine's own time for it: about 20 ms before it
/// hands the packet over. Its pictures are drawn for that moment. The time is said to be the time of
/// day, and is that of the clock both processes have, in milliseconds.
fn meant(pts: i64, now_us: u64) -> u64 {
    let at_us = u64::try_from(pts).unwrap_or_default().saturating_mul(1000);
    // Anything else is another kind of time.
    let near = at_us <= now_us && now_us - at_us <= 100_000;
    if near { at_us } else { now_us }
}

#[cfg(target_os = "linux")]
type CursorHandle = std::os::raw::c_ulong;
#[cfg(windows)]
type CursorHandle = sys::HCURSOR;

wrap_display_handler! {
    struct Display {
        surface: Arc<Surface>,
    }

    impl DisplayHandler {
        fn on_tooltip(&self, _browser: Option<&mut Browser>, text: Option<&mut CefString>) -> i32 {
            let surface = self.surface.id;
            let text = Some(told(text.as_deref())).filter(|text| !text.is_empty());
            link::say(ToHost::Tooltip { surface, text });
            1
        }

        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            _level: LogSeverity,
            _text: Option<&CefString>,
            _source: Option<&CefString>,
            _line: i32,
        ) -> i32 {
            // Other people's words: not for our log.
            1
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _handle: CursorHandle,
            kind: CursorType,
            _custom: Option<&CursorInfo>,
        ) -> i32 {
            let surface = self.surface.id;
            let cursor = cursor(kind);
            link::say(ToHost::Cursor { surface, cursor });
            1
        }
    }
}

/// A picture of the page's own as the pointer is shown as the usual one.
fn cursor(kind: CursorType) -> Cursor {
    use CursorType as T;
    match kind {
        T::NONE => Cursor::None,
        T::HAND => Cursor::Pointer,
        T::IBEAM => Cursor::Text,
        T::VERTICALTEXT => Cursor::VerticalText,
        T::CROSS => Cursor::Crosshair,
        T::MOVE | T::DND_MOVE => Cursor::Move,
        T::GRAB => Cursor::Grab,
        T::GRABBING => Cursor::Grabbing,
        T::NOTALLOWED | T::DND_NONE => Cursor::NotAllowed,
        T::WAIT => Cursor::Wait,
        T::PROGRESS => Cursor::Progress,
        T::HELP => Cursor::Help,
        T::CONTEXTMENU => Cursor::ContextMenu,
        T::CELL => Cursor::Cell,
        T::COPY | T::DND_COPY => Cursor::Copy,
        T::ALIAS | T::DND_LINK => Cursor::Alias,
        T::NODROP => Cursor::NoDrop,
        T::MIDDLEPANNING => Cursor::AllScroll,
        T::COLUMNRESIZE => Cursor::ColResize,
        T::ROWRESIZE => Cursor::RowResize,
        T::EASTRESIZE | T::WESTRESIZE | T::EASTWESTRESIZE => Cursor::EwResize,
        T::NORTHRESIZE | T::SOUTHRESIZE | T::NORTHSOUTHRESIZE => Cursor::NsResize,
        T::NORTHEASTRESIZE | T::SOUTHWESTRESIZE | T::NORTHEASTSOUTHWESTRESIZE => Cursor::NeswResize,
        T::NORTHWESTRESIZE | T::SOUTHEASTRESIZE | T::NORTHWESTSOUTHEASTRESIZE => Cursor::NwseResize,
        T::ZOOMIN => Cursor::ZoomIn,
        T::ZOOMOUT => Cursor::ZoomOut,
        _ => Cursor::Default,
    }
}

wrap_request_handler! {
    struct Requests {
        surface: Arc<Surface>,
    }

    impl RequestHandler {
        /// The page itself goes nowhere; the frames in it are held by the page's own policy.
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            user_gesture: i32,
            _is_redirect: i32,
        ) -> i32 {
            let (Some(frame), Some(request)) = (frame, request) else {
                return 1;
            };
            let url = CefString::from(&request.url());
            if frame.is_main() != 1 || url.to_string() == self.surface.address {
                return 0;
            }
            self.surface.open_elsewhere(Some(&url), user_gesture == 1);
            1
        }

        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            url: Option<&CefString>,
            _disposition: WindowOpenDisposition,
            user_gesture: i32,
        ) -> i32 {
            self.surface.open_elsewhere(url, user_gesture == 1);
            1
        }

        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            status: TerminationStatus,
            code: i32,
            _text: Option<&CefString>,
        ) {
            {
                let _guard = self.surface.sounding_lock.lock().unwrap();
                self.surface.confined.store(false, Ordering::Release);
                self.surface.sounding.store(false, Ordering::Release);
                self.surface.channels.store(0, Ordering::Release);
            }
            let why = match status {
                TerminationStatus::PROCESS_OOM => "out of memory".to_owned(),
                TerminationStatus::LAUNCH_FAILED => "it could not start".to_owned(),
                _ => format!("it ended with code {code}"),
            };
            let surface = self.surface.id;
            link::say(ToHost::Crashed { surface, why });
        }
    }
}

wrap_life_span_handler! {
    struct Life {
        surface: Arc<Surface>,
    }

    impl LifeSpanHandler {
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            url: Option<&CefString>,
            _name: Option<&CefString>,
            _disposition: WindowOpenDisposition,
            user_gesture: i32,
            _features: Option<&PopupFeatures>,
            _window: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra: Option<&mut Option<DictionaryValue>>,
            _no_access: Option<&mut i32>,
        ) -> i32 {
            self.surface.open_elsewhere(url, user_gesture == 1);
            1
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            *self.surface.browser.lock().unwrap() = browser.cloned();
            if self.surface.closing.load(Ordering::Relaxed) {
                self.surface.close();
                return;
            }
            if let Some(host) = self.surface.host() {
                if self.surface.shown.lock().unwrap().hidden {
                    host.set_windowless_frame_rate(1);
                }
                if self.surface.focused.load(Ordering::Relaxed) {
                    host.set_focus(1);
                }
            }
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            self.surface.gone();
        }
    }
}

wrap_context_menu_handler! {
    struct NoMenu {}

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            if let Some(model) = model {
                model.clear();
            }
        }
    }
}

wrap_dialog_handler! {
    struct NoFiles {}

    impl DialogHandler {
        fn on_file_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _mode: FileDialogMode,
            _title: Option<&CefString>,
            _path: Option<&CefString>,
            _filters: Option<&mut CefStringList>,
            _extensions: Option<&mut CefStringList>,
            _descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }
    }
}

wrap_download_handler! {
    struct NoDownloads {}

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _method: Option<&CefString>,
        ) -> i32 {
            0
        }
    }
}

wrap_drag_handler! {
    struct NoDrags {}

    impl DragHandler {
        fn on_drag_enter(
            &self,
            _browser: Option<&mut Browser>,
            _data: Option<&mut DragData>,
            _mask: DragOperationsMask,
        ) -> i32 {
            1
        }
    }
}

wrap_focus_handler! {
    struct Focus {}

    impl FocusHandler {
        fn on_set_focus(&self, _browser: Option<&mut Browser>, source: FocusSource) -> i32 {
            // Only the client gives a page the keyboard, not the page's own loading.
            i32::from(source == FocusSource::NAVIGATION)
        }
    }
}

wrap_jsdialog_handler! {
    struct NoQuestions {}

    impl JsdialogHandler {
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            _origin: Option<&CefString>,
            _kind: JsdialogType,
            _text: Option<&CefString>,
            _default: Option<&CefString>,
            _callback: Option<&mut JsdialogCallback>,
            suppress: Option<&mut i32>,
        ) -> i32 {
            if let Some(suppress) = suppress {
                *suppress = 1;
            }
            0
        }

        fn on_before_unload_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _text: Option<&CefString>,
            _is_reload: i32,
            callback: Option<&mut JsdialogCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.cont(1, None);
            }
            1
        }
    }
}

wrap_permission_handler! {
    struct NoPermissions {}

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _origin: Option<&CefString>,
            _permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.cancel();
            }
            1
        }

        fn on_show_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            _id: u64,
            _origin: Option<&CefString>,
            _permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> i32 {
            if let Some(callback) = callback {
                callback.cont(PermissionRequestResult::DENY);
            }
            1
        }
    }
}

// Answers for the made-up address every page of ours has: with the page's document, to the page
// itself, and with nothing to anyone else.
wrap_scheme_handler_factory! {
    pub struct Pages {}

    impl SchemeHandlerFactory {
        fn create(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _scheme: Option<&CefString>,
            request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            let request = request?;
            let url = CefString::from(&request.url()).to_string();
            let main = request.resource_type() == ResourceType::MAIN_FRAME;
            let surfaces = SURFACES.lock().unwrap();
            let asked = surfaces.values().find(|surface| main && surface.address == url);
            let (status, document) = match asked {
                Some(surface) => (200, Arc::clone(&surface.document)),
                None => (404, Arc::default()),
            };
            Some(Document::new(status, document, Cell::new(0)))
        }
    }
}

wrap_resource_handler! {
    struct Document {
        status: i32,
        body: Arc<Vec<u8>>,
        at: Cell<usize>,
    }

    impl ResourceHandler {
        fn open(
            &self,
            _request: Option<&mut Request>,
            handle_request: Option<&mut i32>,
            _callback: Option<&mut Callback>,
        ) -> i32 {
            if let Some(now) = handle_request {
                *now = 1;
            }
            1
        }

        fn response_headers(
            &self,
            response: Option<&mut Response>,
            length: Option<&mut i64>,
            _redirect: Option<&mut CefString>,
        ) {
            if let Some(response) = response {
                response.set_status(self.status);
                response.set_mime_type(Some(&text("text/html")));
                response.set_charset(Some(&text("utf-8")));
                for (name, value) in [("X-Content-Type-Options", "nosniff"), ("Cache-Control", "no-store")] {
                    response.set_header_by_name(Some(&text(name)), Some(&text(value)), 1);
                }
            }
            if let Some(length) = length {
                *length = self.body.len() as i64;
            }
        }

        fn read(
            &self,
            out: *mut u8,
            wanted: i32,
            got: Option<&mut i32>,
            _callback: Option<&mut ResourceReadCallback>,
        ) -> i32 {
            let left = &self.body[self.at.get()..];
            let now = left.len().min(wanted.max(0) as usize);
            if now > 0 {
                // SAFETY: the engine's buffer takes `wanted` bytes.
                unsafe { std::ptr::copy_nonoverlapping(left.as_ptr(), out, now) };
            }
            self.at.set(self.at.get() + now);
            if let Some(got) = got {
                *got = now as i32;
            }
            i32::from(now > 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composition_selection_normalizes_reversed_and_out_of_bounds_ranges() {
        let range = |selected, len| {
            let r = composition_selection(selected, len);
            (r.from, r.to)
        };
        assert_eq!(range((1, 3), 5), (1, 3));
        assert_eq!(range((3, 1), 5), (1, 3));
        assert_eq!(range((10, 2), 5), (2, 5));
        assert_eq!(range((10, 8), 5), (5, 5));
    }

    #[test]
    fn screen_geometry_reports_desktop_floor_and_work_area() {
        let embedded = View {
            width: 1280,
            height: 720,
            scale: 1.0,
        };
        let (rect, avail) = screen_rects(embedded);
        assert_eq!((rect.width, rect.height), (1920, 1080));
        assert_eq!((avail.width, avail.height), (1920, 1048));
        let outer = root_rect(embedded);
        assert_eq!((outer.width, outer.height), (1280, 752));

        let large = View {
            width: 2560,
            height: 1440,
            scale: 1.0,
        };
        let (rect, avail) = screen_rects(large);
        assert_eq!((rect.width, rect.height), (2560, 1440));
        assert_eq!((avail.width, avail.height), (2560, 1408));
    }
}
