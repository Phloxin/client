//! Pictures and files as a chat shows them, one page at a time.
//!
//! `--page inline | image | file`, with `--state <name>` for the state it opens in, `--size <w>x<h>` and
//! `--for <ms>`. `--measure zoom | scroll | colours` drives a page by itself and prints what it cost.

use std::cell::{Cell, RefCell};
use std::io::Cursor;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, DevicePixels, Entity, Modifiers, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent,
    SharedString, Window, WindowBounds, WindowDecorations, WindowOptions, canvas, div, point,
    prelude::*, px, size,
};
use image::codecs::gif::{GifEncoder, Repeat};
use image::{Delay, DynamicImage, Frame, ImageFormat, Rgba, RgbaImage};
use pylon_ui::widgets::viewers::*;
use pylon_ui::{Picture, decode_for_box, decode_full, theme, ui_font};

fn argument(name: &str) -> Option<String> {
    let mut args = std::env::args().skip_while(|arg| arg != name);
    args.next()?;
    args.next()
}

/// How many lines the file has that is scrolled.
fn lines() -> usize {
    argument("--lines")
        .and_then(|count| count.parse().ok())
        .unwrap_or(20_000)
}

fn state() -> String {
    argument("--state").unwrap_or_default()
}

fn encode(image: RgbaImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    let image = DynamicImage::ImageRgba8(image);
    let image = match format {
        ImageFormat::Jpeg => DynamicImage::ImageRgb8(image.into_rgb8()),
        _ => image,
    };
    image.write_to(&mut out, format).expect("it is encoded");
    out.into_inner()
}

/// Hills under a low sun, with thin lines that show a careless downscale at once.
fn landscape(width: u32, height: u32, tint: u8) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| {
        let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
        let ridge = |base: f32, swing: f32, pace: f32| base + swing * (u * pace).sin();
        let line = (x % (width / 24).max(8)) < (width / 1600).max(1)
            || (y % (width / 24).max(8)) < (width / 1600).max(1);
        let sun = ((u - 0.7) * width as f32).hypot((v - 0.35) * height as f32);
        let color = if v > ridge(0.78, 0.05, 9.0) {
            [28, 46, 52]
        } else if v > ridge(0.62, 0.07, 6.0) {
            [44, 74, 82]
        } else if sun < width.min(height) as f32 * 0.09 {
            [255, 226, 160]
        } else {
            let glow = (1.0 - v) * 90.0;
            [230 - glow as u8, 140 - (glow * 0.4) as u8, tint]
        };
        let lift = if line { 26 } else { 0 };
        let [r, g, b] = color.map(|c: u8| c.saturating_add(lift));
        Rgba([r, g, b, 255])
    })
}

/// A bar that crosses the picture in 24 frames of 80 ms.
fn moving() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new_with_speed(&mut out, 20);
        encoder.set_repeat(Repeat::Infinite).expect("it repeats");
        for step in 0..24u32 {
            let frame = RgbaImage::from_fn(360, 200, |x, y| match (x / 15 == step, y / 20 % 2) {
                (true, _) => Rgba([240, 166, 60, 255]),
                (_, 0) => Rgba([36, 44, 53, 255]),
                _ => Rgba([48, 58, 70, 255]),
            });
            let delay = Delay::from_numer_denom_ms(80, 1);
            encoder
                .encode_frame(Frame::from_parts(frame, 0, 0, delay))
                .expect("a frame is encoded");
        }
    }
    out
}

/// Decodes a picture for its box in the chat, as its owner does.
fn inline(bytes: &[u8], window: &Window) -> Picture {
    let device = |side: f32| DevicePixels((side * window.scale_factor()).ceil() as i32);
    let room = size(device(INLINE_MAX_WIDTH), device(INLINE_MAX_HEIGHT));
    decode_for_box(bytes, room).expect("it decodes")
}

const RUST: &str = include_str!("../src/widgets/viewers/geometry.rs");

const MARKDOWN: &str = "# Release notes\n\nThe **viewer** opens `text` files:\n\n- wheel to scroll\n\
    - *Source* shows this text\n\n> Tabs stand in the header.\n\n```rust\nfn main() {}\n```\n";

struct Inline {
    items: Vec<(&'static str, Entity<Shown>)>,
}

/// One file with what an owner keeps for it.
struct Shown {
    id: usize,
    item: AttachmentItem,
}

impl Render for Shown {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = cx.entity();
        AttachmentView::new(("file", self.id), self.item.clone()).on_event(move |event, _, cx| {
            println!("{event:?}");
            shown.update(cx, |shown, cx| {
                if let AttachmentEvent::ExpandText(all) = event
                    && let AttachmentBody::File {
                        text: TextPreview::Ready { expanded, .. },
                        ..
                    } = &mut shown.item.body
                {
                    *expanded = *all;
                }
                if *event == AttachmentEvent::Download
                    && let AttachmentBody::File { download, .. } = &mut shown.item.body
                {
                    *download = Download::Running(None);
                }
                cx.notify();
            });
        })
    }
}

impl Inline {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let picture = |size, picture| AttachmentBody::Picture { size, picture };
        let ready = |decoded: Picture| {
            let size = Some((decoded.width, decoded.height));
            picture(size, PictureState::Ready(decoded.image))
        };
        let file = |glyph, previews, download, text| AttachmentBody::File {
            glyph,
            previews,
            download,
            text,
        };
        let text = |text: &str, truncated, expanded| TextPreview::Ready {
            text: Arc::new(PreviewText::new(text, truncated)),
            expanded,
        };
        let jpeg = |width, height, tint| encode(landscape(width, height, tint), ImageFormat::Jpeg);
        let idle = Download::Idle;
        let none = || TextPreview::None;
        let items: Vec<(&'static str, &'static str, Option<u64>, AttachmentBody)> =
            match state().as_str() {
                "media" => vec![
                    (
                        "video",
                        "recording-of-the-whole-meeting-on-wednesday-afternoon.mp4",
                        Some(314_572_800),
                        file(FileGlyph::Video, false, idle, none()),
                    ),
                    (
                        "audio",
                        "voice memo.flac",
                        Some(31_000_000),
                        file(FileGlyph::Audio, false, idle, none()),
                    ),
                ],
                "files" => vec![
                    (
                        "picture that is no picture here",
                        "scan.tiff",
                        Some(8_400_000),
                        file(FileGlyph::Picture, false, idle, none()),
                    ),
                    (
                        "video",
                        "recording-of-the-whole-meeting-on-wednesday-afternoon.mp4",
                        Some(314_572_800),
                        file(
                            FileGlyph::Video,
                            false,
                            Download::Running(Some(0.62)),
                            none(),
                        ),
                    ),
                    (
                        "audio",
                        "Größere Übung für Klavier und Orchester in vier Sätzen.flac",
                        Some(31_000_000),
                        file(FileGlyph::Audio, false, Download::Running(None), none()),
                    ),
                    (
                        "other",
                        "backup.zip",
                        Some(1023),
                        file(FileGlyph::Other, false, idle, none()),
                    ),
                    (
                        "text, loading",
                        "server-2026-12-22.log",
                        Some(210_000),
                        file(FileGlyph::Text, true, idle, TextPreview::Loading),
                    ),
                    (
                        "text",
                        "geometry.rs",
                        Some(RUST.len() as u64),
                        file(FileGlyph::Text, true, idle, text(RUST, false, false)),
                    ),
                    (
                        "text of a few lines, cut",
                        "one-line.json",
                        Some(210_000),
                        file(
                            FileGlyph::Text,
                            true,
                            idle,
                            text(&"{\"key\": [1, 2, 3]}, ".repeat(400), true, false),
                        ),
                    ),
                    (
                        "text, all of it",
                        "geometry.rs",
                        Some(RUST.len() as u64),
                        file(FileGlyph::Text, true, idle, text(RUST, true, true)),
                    ),
                ],
                _ => vec![
                    (
                        "loading",
                        "a.png",
                        None,
                        picture(None, PictureState::Loading),
                    ),
                    (
                        "loading, size known",
                        "b.png",
                        None,
                        picture(Some((1000, 400)), PictureState::Loading),
                    ),
                    (
                        "ready, wide",
                        "c.jpeg",
                        None,
                        ready(inline(&jpeg(3200, 1500, 120), window)),
                    ),
                    (
                        "ready, tall",
                        "d.jpeg",
                        None,
                        ready(inline(&jpeg(1200, 2400, 170), window)),
                    ),
                    ("animated", "e.gif", None, ready(inline(&moving(), window))),
                    (
                        "tiny",
                        "f.png",
                        None,
                        ready(inline(
                            &encode(landscape(40, 24, 90), ImageFormat::Png),
                            window,
                        )),
                    ),
                    ("failed", "g.png", None, picture(None, PictureState::Failed)),
                ],
            };
        let items = items
            .into_iter()
            .enumerate()
            .map(|(id, (title, name, size, body))| {
                let item = AttachmentItem {
                    name: name.into(),
                    description: (id % 2 == 0).then(|| "What its sender wrote about it".into()),
                    size,
                    body,
                };
                (title, cx.new(|_| Shown { id, item }))
            })
            .collect();
        Self { items }
    }
}

impl Render for Inline {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .flex_wrap()
            .content_start()
            .gap(px(14.0))
            .p(px(20.0))
            .children(self.items.iter().map(|(title, item)| {
                div()
                    .w(px(395.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::text_3())
                            .child(*title),
                    )
                    .child(item.clone())
            }))
    }
}

/// A set of pictures and the viewer over it, stepping as an owner does.
fn image_viewer(window: &mut Window, cx: &mut App) -> Entity<ImageViewer> {
    let viewport = window.viewport_size();
    let scale = window.scale_factor();
    let decoded = move |width: u32, height: u32, tint: u8, item: ImageItem| {
        let bytes = encode(landscape(width, height, tint), ImageFormat::Png);
        let full = decode_full(&bytes).expect("it decodes");
        let item = ImageItem {
            size: Some((full.width, full.height)),
            picture: PictureState::Ready(full.image),
            ..item
        };
        let fitted = ImageViewer::fitted_size(&item, viewport).expect("the size is known");
        let device = |side: Pixels| DevicePixels((f32::from(side) * scale).ceil() as i32);
        let copy = decode_for_box(&bytes, size(device(fitted.width), device(fitted.height)));
        ImageItem {
            preview: Some(copy.expect("it decodes").image),
            ..item
        }
    };
    let set: Rc<Vec<ImageItem>> = Rc::new(match state().as_str() {
        "single" => vec![decoded(900, 1400, 120, named("a", "portrait.png", None))],
        "tiny" => vec![decoded(48, 32, 120, named("a", "icon.png", None))],
        "loading" | "failed" => vec![ImageItem {
            picture: if state() == "failed" {
                PictureState::Failed
            } else {
                PictureState::Loading
            },
            ..named("a", "gone.png", Some("Mira · Dec 23, 2:14 PM"))
        }],
        "rough" => {
            let item = decoded(4096, 4096, 120, named("a", "square.png", None));
            vec![ImageItem {
                preview: None,
                ..item
            }]
        }
        "large" => vec![decoded(4096, 4096, 120, named("a", "square.png", None))],
        _ => (0..12)
            .map(|ix| {
                let (width, height) = [(2400, 1500), (900, 1400), (3000, 700)][ix % 3];
                let names = ["evening-over-the-ridge.jpeg", "tall.png", "panorama.png"];
                let item = named(["a", "b", "c", "d"][ix / 3], names[ix % 3], None);
                ImageItem {
                    key: format!("{ix}").into(),
                    meta: Some("Mira · Dec 23, 2:14 PM".into()),
                    gallery: true,
                    position: Some((ix + 1, 12)),
                    has_previous: ix > 0,
                    has_next: ix < 11,
                    ..decoded(width, height, 90 + ix as u8 * 10, item)
                }
            })
            .collect(),
    });
    let at = Rc::new(Cell::new(if set.len() > 2 { 2 } else { 0 }));
    let first = set[at.get()].clone();
    let own = Rc::new(RefCell::new(None::<gpui::WeakEntity<ImageViewer>>));
    let viewer = cx.new(|cx| {
        let own = own.clone();
        ImageViewer::new(first, window, cx).on_event(move |event, _, cx| {
            println!("{event:?}");
            match event {
                ImageViewerEvent::Step(to) => {
                    at.set(match to {
                        GalleryMove::Previous => at.get() - 1,
                        GalleryMove::Next => at.get() + 1,
                        GalleryMove::First => 0,
                        GalleryMove::Last => set.len() - 1,
                    });
                    let viewer = own.borrow().clone().and_then(|viewer| viewer.upgrade());
                    if let Some(viewer) = viewer {
                        viewer.update(cx, |viewer, cx| viewer.set_item(set[at.get()].clone(), cx));
                    }
                }
                ImageViewerEvent::Download => {}
                ImageViewerEvent::Close => cx.quit(),
            }
        })
    });
    *own.borrow_mut() = Some(viewer.downgrade());
    viewer
}

fn named(key: &'static str, name: &'static str, meta: Option<&'static str>) -> ImageItem {
    ImageItem {
        key: key.into(),
        name: name.into(),
        meta: meta.map(SharedString::from),
        ..Default::default()
    }
}

fn file_viewer(window: &mut Window, cx: &mut App) -> Entity<FileViewer> {
    let state = state();
    let text = |text: String, truncated| FileContents::Ready {
        text: text.into(),
        truncated,
    };
    let (name, kind, contents) = match state.as_str() {
        "loading" => ("notes.txt", FileKind::Text, FileContents::Loading),
        "failed" => {
            let reason = "Server responded 404".into();
            ("notes.txt", FileKind::Text, FileContents::Failed(reason))
        }
        "empty" => ("empty.txt", FileKind::Text, text(String::new(), false)),
        "cut" => {
            let line = "2026-12-23 14:02:11.482  INFO session{id=81}: a picture of 1600 x 1200 was \
                decoded in 12 ms and handed to the window, which had 3 more waiting\n";
            let text = text(line.repeat(1024 * 1024 / line.len()), true);
            ("server.log", FileKind::Text, text)
        }
        "markdown" => ("notes.md", FileKind::Markdown, text(MARKDOWN.into(), false)),
        _ => ("geometry.rs", FileKind::Text, text(RUST.into(), false)),
    };
    let size = Some(match &contents {
        FileContents::Ready { text, truncated } => {
            text.len() as u64 * if *truncated { 9 } else { 1 }
        }
        _ => 48_000,
    });
    cx.new(|cx| {
        let mut viewer = FileViewer::new(name, size, kind, window, cx)
            .on_event(|event, _, cx| {
                println!("{event:?}");
                if *event == FileViewerEvent::Close {
                    cx.quit();
                }
            })
            .preview(|_, _| -> AnyElement {
                div()
                    .h(px(180.0))
                    .rounded(px(theme::RADIUS_MD))
                    .border_1()
                    .border_color(theme::border_light())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme::text_3())
                    .child("The owner's drawing of the markdown goes here")
                    .into_any_element()
            });
        viewer.set_contents(contents, cx);
        viewer
    })
}

enum Page {
    Inline(Entity<Inline>),
    Image(Entity<ImageViewer>),
    File(Entity<FileViewer>),
}

/// Frames before measuring begins: fonts, icons and pictures are loaded in them.
const WARM_UP: usize = 60;

/// The window's root: something for the overlays to lie over, the page, and the clock.
struct Root {
    page: Page,
    begun: Instant,
    /// Main-thread time of each frame, from the start of building it to the end of painting it.
    costs: Vec<Duration>,
    /// When each frame was built.
    built: Vec<Instant>,
    input: Rc<RefCell<Vec<Duration>>>,
}

impl Root {
    fn report(&self) {
        println!("frames {}", self.costs.len().saturating_sub(WARM_UP));
        let ms = |time: Duration| time.as_secs_f64() * 1000.0;
        let print = |what: &str, mut times: Vec<Duration>| {
            times.sort_unstable();
            let Some(worst) = times.last() else {
                return;
            };
            let at = |share: f64| ms(times[((times.len() - 1) as f64 * share) as usize]);
            println!(
                "{what}: p50 {:.3} ms, p99 {:.3} ms, worst {:.3} ms",
                at(0.5),
                at(0.99),
                ms(*worst)
            );
        };
        print(
            "build and paint",
            self.costs.iter().skip(WARM_UP).copied().collect(),
        );
        let built: Vec<_> = self.built.iter().skip(WARM_UP).collect();
        print(
            "between frames",
            built.windows(2).map(|pair| *pair[1] - *pair[0]).collect(),
        );
        print("answering an input", self.input.borrow().clone());
    }
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.begun = Instant::now();
        self.built.push(self.begun);
        let root = cx.entity();
        let behind = !matches!(self.page, Page::Inline(_));
        div()
            .size_full()
            .relative()
            .bg(theme::canvas())
            .text_color(theme::text())
            .text_size(px(theme::TEXT_BASE))
            .font(ui_font())
            .when(behind, |el| {
                el.child(div().p(px(20.0)).flex().flex_col().gap(px(10.0)).children(
                    (0..30).map(|line| format!("Message {line} in the chat behind the viewer")),
                ))
            })
            .map(|el| match &self.page {
                Page::Inline(page) => el.child(page.clone()),
                Page::Image(page) => el.child(page.clone()),
                Page::File(page) => el.child(page.clone()),
            })
            .child(
                // Painted last, so its painting marks the end of the frame's.
                canvas(
                    |_, _, _| {},
                    move |_, (), _, cx| {
                        root.update(cx, |root, _| root.costs.push(root.begun.elapsed()));
                    },
                )
                .absolute()
                .size_0(),
            )
    }
}

/// Sends a page the input of a hand that never rests, one event a frame.
fn drive(input: Rc<RefCell<Vec<Duration>>>, frame: usize, window: &mut Window, cx: &mut App) {
    let middle: Point<Pixels> = window.viewport_size().center();
    let send = |event: PlatformInput, window: &mut Window, cx: &mut App| {
        let begun = Instant::now();
        window.dispatch_event(event, cx);
        if frame > WARM_UP {
            input.borrow_mut().push(begun.elapsed());
        }
    };
    let wheel = |position: Point<Pixels>, lines: f32| {
        PlatformInput::Scroll(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(point(0.0, lines)),
            ..Default::default()
        })
    };
    match argument("--measure").as_deref() {
        // In for 60 frames, about for 120, out for 60.
        Some("zoom") => {
            let turn = frame % 240;
            let angle = turn as f32 / 60.0 * std::f32::consts::TAU;
            let around = middle + point(px(220.0 * angle.cos()), px(160.0 * angle.sin()));
            let button = MouseButton::Left;
            let modifiers = Modifiers::none();
            match turn {
                0..60 => send(wheel(around, 0.75), window, cx),
                60 => send(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button,
                        position: around,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    }),
                    window,
                    cx,
                ),
                61..180 => send(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: around,
                        pressed_button: Some(button),
                        modifiers,
                    }),
                    window,
                    cx,
                ),
                180 => send(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button,
                        position: around,
                        modifiers,
                        click_count: 1,
                    }),
                    window,
                    cx,
                ),
                _ => send(wheel(around, -0.75), window, cx),
            }
        }
        // From end to end, in rows of 18 pixels, in 600 frames, and back.
        Some("scroll") => {
            let down = (frame / 600).is_multiple_of(2);
            let step = lines() as f32 * 18.0 / 600.0;
            let delta = ScrollDelta::Pixels(point(px(0.0), px(if down { -step } else { step })));
            let event = ScrollEvent {
                position: middle,
                delta,
                ..Default::default()
            };
            send(PlatformInput::Scroll(event), window, cx);
        }
        _ => {}
    }
    window.refresh();
    window.on_next_frame(move |window, cx| drive(input, frame + 1, window, cx));
}

/// Gives the viewer 200 000 letters of code again and again, with the main thread ticking all the while.
async fn colour(viewer: Entity<FileViewer>, cx: &mut gpui::AsyncApp) {
    let code: String = RUST
        .repeat(200_000 / RUST.len() + 1)
        .chars()
        .take(200_000)
        .collect();
    let code = SharedString::from(code);
    for (what, given) in [("coloured", true), ("the same clock, nothing given", false)] {
        let (mut late, mut ticks) = (Vec::new(), 0);
        for _ in 0..40 {
            if given {
                let text = code.clone();
                let begun = Instant::now();
                cx.update(|cx| {
                    viewer.update(cx, |viewer, cx| {
                        let truncated = false;
                        viewer.set_contents(FileContents::Ready { text, truncated }, cx);
                    });
                });
                late.push(begun.elapsed());
            }
            let since = Instant::now();
            while since.elapsed() < Duration::from_millis(80) {
                let before = Instant::now();
                cx.background_executor()
                    .timer(Duration::from_millis(1))
                    .await;
                late.push(before.elapsed().saturating_sub(Duration::from_millis(1)));
                ticks += 1;
            }
        }
        late.sort_unstable();
        println!(
            "{what}: {ticks} ticks, main thread late by p50 {:?}, p99 {:?}, at most {:?}",
            late[late.len() / 2],
            late[late.len() * 99 / 100],
            late[late.len() - 1],
        );
    }
}

fn main() {
    let (width, height) = argument("--size")
        .and_then(|size| {
            let (w, h) = size.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1280.0, 800.0));
    pylon_ui::application().run(move |cx: &mut App| {
        pylon_ui::init(cx).expect("the widgets' fonts and keys are registered");
        let input = Rc::new(RefCell::new(Vec::new()));
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let measured = input.clone();
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_decorations: Some(WindowDecorations::Server),
                ..Default::default()
            },
            move |window, cx| {
                let page = match argument("--page").as_deref() {
                    Some("image") => Page::Image(image_viewer(window, cx)),
                    Some("file") => Page::File(file_viewer(window, cx)),
                    _ => Page::Inline(cx.new(|cx| Inline::new(window, cx))),
                };
                cx.new(|_| Root {
                    page,
                    begun: Instant::now(),
                    costs: Vec::new(),
                    built: Vec::new(),
                    input: measured,
                })
            },
        );
        cx.spawn(async move |cx| {
            let window = opened.await.expect("the window opens");
            let measure = argument("--measure");
            if let Some(what) = measure.as_deref() {
                let viewer = window.update(cx, |root, _, cx| match &root.page {
                    Page::File(viewer) => {
                        if what == "scroll" {
                            let count = lines();
                            let lines = (0..count).map(|n| {
                                format!("    let row_{n} = place(\"row\", {n}); // {n}\n")
                            });
                            let text = lines.collect::<String>().into();
                            viewer.update(cx, |viewer, cx| {
                                let truncated = false;
                                viewer.set_contents(FileContents::Ready { text, truncated }, cx);
                            });
                        }
                        Some(viewer.clone())
                    }
                    _ => None,
                });
                if what == "colours" {
                    let viewer = viewer
                        .expect("the window is there")
                        .expect("a file is shown");
                    colour(viewer, cx).await;
                } else {
                    let _ = window.update(cx, |_, window, _| {
                        window.on_next_frame(move |window, cx| drive(input, 0, window, cx));
                    });
                }
            }
            let Some(ms) = argument("--for").and_then(|ms| ms.parse().ok()) else {
                return;
            };
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            if measure.is_some() {
                let _ = window.update(cx, |root, _, _| root.report());
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
}
