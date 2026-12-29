//! Pages of the gallery that fill the window with one thing each, opened with `--page <name>`.
//!
//! `tabs`, `badges`, `emoji` (with `--query <text>` or `--category <n>`), `pictures`, `fonts`
//! (with `--only <row>`), `icons`. `--for <ms>` closes the window after that long; `--measure`
//! prints what drawing cost while the emoji grid scrolls from end to end or a GIF plays.

use std::time::{Duration, Instant};

use gpui::{
    AnyView, App, Bounds, Context, Div, Render, Window, WindowBounds, WindowDecorations,
    WindowOptions, canvas, div, prelude::*, px, size,
};
use pylon_ui::{theme, ui_font};

#[path = "badges.rs"]
mod badges;
#[path = "emoji.rs"]
mod emoji;
#[path = "fonts.rs"]
mod fonts;
#[path = "icons.rs"]
mod icons;
#[path = "pictures.rs"]
mod pictures;
#[path = "tabs.rs"]
mod tabs;

/// The value after `name` on the command line.
pub fn argument(name: &str) -> Option<String> {
    let mut args = std::env::args().skip_while(|arg| arg != name);
    args.next()?;
    args.next()
}

pub fn flag(name: &str) -> bool {
    std::env::args().any(|arg| arg == name)
}

/// Opens the page the command line asks for; `false` when it asks for none.
pub fn open_requested() -> bool {
    let Some(name) = argument("--page") else {
        return false;
    };
    let (width, height) = argument("--size")
        .and_then(|size| {
            let (w, h) = size.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((1280.0, 800.0));

    pylon_ui::application().run(move |cx: &mut App| {
        pylon_ui::init(cx).expect("the widgets' fonts and keys are registered");
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_decorations: Some(WindowDecorations::Server),
                ..Default::default()
            },
            move |window, cx| {
                let page: AnyView = match name.as_str() {
                    "tabs" => cx.new(|cx| tabs::Tabs::new(window, cx)).into(),
                    "badges" => cx.new(|_| badges::Badges).into(),
                    "emoji" => cx.new(|cx| emoji::EmojiPage::new(window, cx)).into(),
                    "pictures" => cx.new(|cx| pictures::Pictures::new(window, cx)).into(),
                    "fonts" => cx.new(fonts::Fonts::new).into(),
                    "icons" => cx.new(|_| icons::Icons).into(),
                    other => panic!("there is no page {other}"),
                };
                cx.new(|_| Frame {
                    page,
                    costs: Vec::new(),
                    begun: Instant::now(),
                    cpu: None,
                })
            },
        );
        cx.spawn(async move |cx| {
            let window = opened.await.expect("the window opens");
            let Some(ms) = argument("--for").and_then(|ms| ms.parse().ok()) else {
                return;
            };
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            let _ = window.update(cx, |frame, _, _| frame.report());
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    true
}

/// The window's root: draws the page and, when asked, times it.
struct Frame {
    page: AnyView,
    /// Main-thread time of each frame, from the start of building it to the end of painting it.
    costs: Vec<Duration>,
    begun: Instant,
    /// When measuring began, and the main thread's processor time then.
    cpu: Option<(Instant, Duration, usize)>,
}

/// Frames before measuring begins: fonts, icons and pictures are loaded in them.
const WARM_UP: usize = 30;

impl Frame {
    fn report(&self) {
        if !flag("--measure") {
            return;
        }
        if let Some(first) = self.costs.first() {
            println!("first frame: {:.1} ms", first.as_secs_f64() * 1000.0);
        }
        let mut costs: Vec<_> = self.costs.iter().skip(WARM_UP).copied().collect();
        costs.sort_unstable();
        let Some(worst) = costs.last() else {
            println!("no frames were drawn");
            return;
        };
        let ms = |time: Duration| time.as_secs_f64() * 1000.0;
        let at = |share: f64| ms(costs[((costs.len() - 1) as f64 * share) as usize]);
        println!(
            "frames {}: build and paint p50 {:.3} ms, p99 {:.3} ms, worst {:.3} ms",
            costs.len(),
            at(0.5),
            at(0.99),
            ms(*worst),
        );
        if let (Some((since, cpu, frames)), Some(now)) = (self.cpu, thread_time()) {
            let frames = self.costs.len() - frames;
            println!(
                "main thread: {:.3} ms of processor time per frame, {:.1} frames a second",
                ms(now - cpu) / frames as f64,
                frames as f64 / since.elapsed().as_secs_f64(),
            );
        }
    }
}

/// Processor time the calling thread has used.
fn thread_time() -> Option<Duration> {
    let text = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    Some(Duration::from_nanos(
        text.split_whitespace().next()?.parse().ok()?,
    ))
}

impl Render for Frame {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.begun = Instant::now();
        let frame = cx.entity();
        div()
            .size_full()
            .bg(theme::canvas())
            .text_color(theme::text())
            .text_size(px(theme::TEXT_BASE))
            .font(ui_font())
            .child(self.page.clone())
            .child(
                // Painted last, so its painting marks the end of the frame's.
                canvas(
                    |_, _, _| {},
                    move |_, (), _, cx| {
                        frame.update(cx, |frame, _| {
                            frame.costs.push(frame.begun.elapsed());
                            if frame.costs.len() == WARM_UP {
                                frame.cpu = thread_time().map(|cpu| (Instant::now(), cpu, WARM_UP));
                            }
                        });
                    },
                )
                .absolute()
                .size_0(),
            )
    }
}

/// A titled part of a page.
pub fn section(title: &'static str) -> Div {
    div().flex().flex_col().gap(px(6.0)).child(
        div()
            .px(px(16.0))
            .text_size(px(theme::TEXT_XS))
            .text_color(theme::text_3())
            .child(title),
    )
}
