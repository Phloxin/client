//! Every state of the several-line editor on one page, and the time its frames take while it is typed
//! into.
//!
//!   multi_line_gallery [--for <ms>] [--focus <section>] [--type [--long]]
//!
//! With `--type` it types 2 000 characters, one a frame, into a text of ten lines and prints the figures.
//! With `--long` the text it starts from has 14 000 characters, close to the most a message may have.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    AppContext as _, Bounds, Context, Entity, EntityInputHandler, FontWeight, SharedString, Window,
    WindowBounds, WindowOptions, canvas, div, prelude::*, px, size,
};
use pylon_ui::theme;
use pylon_ui::widgets::multi_line_input::MultiLineInput;

const TYPED: usize = 2_000;

const STYLED: &str = "**bold** *italic* __under__ ~~gone~~ ***both*** and \\*plain\\*\n\
    `inline code` with a [link](https://example.org) and https://pylon.example\n\
    # A heading with **bold** in it\n\
    > a quote with `code`\n\
    > and <@1> on its second line\n\
    ```rust\n\
    fn main() {\n\
    \tprintln!(\"hi\");\n\
    }\n\
    ```";

const PILLS: &str = "<@1> and <@2>, <@99> is gone; **<@1>** and *<@2>* in styled text @everyone \
    but not mail@everyone, and one more at the end of the row for <@3>";

fn name(id: &str) -> Option<String> {
    let name = match id {
        "1" => "alice",
        "2" => "Mary Ann",
        "3" => "somebody with quite a long name",
        _ => return None,
    };
    Some(name.to_string())
}

#[derive(Default)]
struct Figures {
    /// From the start of the page's layout to the end of its painting.
    frames: Vec<Duration>,
    /// What the key itself took: the edit, the styling, the new rows.
    keys: Vec<Duration>,
    /// Between the starts of two frames.
    apart: Vec<Duration>,
    started: Option<Instant>,
}

struct Page {
    sections: Vec<(SharedString, Entity<MultiLineInput>)>,
    typing: Option<Rc<RefCell<Figures>>>,
}

impl Page {
    fn new(
        focus: usize,
        typing: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lines = |count: usize| {
            let lines: Vec<String> = (1..=count)
                .map(|i| format!("line {i} of {count}"))
                .collect();
            lines.join("\n")
        };
        let mixed =
            "3️⃣ **3️⃣** ❤️ 😀 👨‍👩‍👧‍👦 🇯🇵 👍🏽 é e\u{301} 中文 日本語 한국어 हिन्दी עברית and `código`";
        let sections: Vec<(&str, String)> = if let Some(long) = typing {
            let text = format!("{STYLED}\n");
            let times = (long / text.len()).max(1);
            vec![("Typed into", text.repeat(times))]
        } else {
            vec![
                ("Empty", String::new()),
                ("One line", "Just one line of text.".into()),
                ("Other scripts and joined characters", mixed.into()),
                ("Styled markdown", STYLED.into()),
                ("Pills", PILLS.into()),
                (
                    "A selection across a pill",
                    "from here to <@2> and on\n\nto the third line".into(),
                ),
                ("Text being composed", "before  after".into()),
                ("Disabled", String::new()),
                ("Ten lines", lines(10)),
                ("More than ten", lines(14)),
            ]
        };
        let sections: Vec<(SharedString, Entity<MultiLineInput>)> = sections
            .into_iter()
            .map(|(title, wire)| {
                let input = cx.new(|cx| {
                    MultiLineInput::new(window, cx)
                        .placeholder(if title == "Disabled" {
                            "Join a channel to chat"
                        } else {
                            "Message..."
                        })
                        .names(name)
                        .with_wire(&wire)
                });
                (title.into(), input)
            })
            .collect();
        for (title, input) in &sections {
            input.update(cx, |input, cx| match title.as_ref() {
                "Disabled" => input.set_disabled(true, window, cx),
                "A selection across a pill" => input.set_selected_text_range(5..24, window, cx),
                "Text being composed" => {
                    input.set_selected_text_range(7..7, window, cx);
                    input.replace_and_mark_text_in_range(None, "にほんご", Some(4..4), window, cx);
                }
                _ => {}
            });
        }
        if let Some((_, input)) = sections.get(focus) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        Self {
            sections,
            typing: typing.map(|_| Rc::default()),
        }
    }

    /// One key of the typed text, right before a frame.
    fn type_one(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(figures) = self.typing.clone() else {
            return;
        };
        let text = "some **bold** words, `code` and *more* to <@1> now ";
        let done = figures.borrow().keys.len();
        if done == TYPED {
            report(&figures.borrow(), self.sections[0].1.read(cx));
            cx.quit();
            return;
        }
        let key = &text[done % text.len()..][..1];
        let start = Instant::now();
        self.sections[0].1.update(cx, |input, cx| {
            input.replace_text_in_range(None, key, window, cx);
        });
        figures.borrow_mut().keys.push(start.elapsed());
    }
}

fn report(figures: &Figures, input: &MultiLineInput) {
    let line = |what: &str, times: &[Duration]| {
        let mut times: Vec<f64> = times.iter().map(|t| t.as_secs_f64() * 1000.0).collect();
        times.sort_by(f64::total_cmp);
        let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
        println!(
            "{what}: n {} p50 {:.3} ms p99 {:.3} ms worst {:.3} ms",
            times.len(),
            at(0.5),
            at(0.99),
            at(1.0)
        );
    };
    line("frame, layout to painted", &figures.frames);
    line("key, edit to laid out", &figures.keys);
    line("between frames", &figures.apart);
    let (longest, passes) = input.styling_figures();
    println!(
        "styling: {passes} passes, longest {:.3} ms",
        longest.as_secs_f64() * 1000.0
    );
    println!(
        "text: {} bytes on the wire, {} rows",
        input.wire().len(),
        input.rows().0
    );
}

impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let start = Instant::now();
        let end = self.typing.clone().map(|figures| {
            {
                let mut figures = figures.borrow_mut();
                if let Some(before) = figures.started.replace(start) {
                    figures.apart.push(start - before);
                }
            }
            cx.on_next_frame(window, |this, window, cx| {
                this.type_one(window, cx);
                cx.notify();
            });
            canvas(
                |_, _, _| {},
                move |_, _, _, _| figures.borrow_mut().frames.push(start.elapsed()),
            )
            .absolute()
            .size_0()
        });
        let half = self.sections.len().div_ceil(2) + 1;
        let columns = self.sections.chunks(half).map(|sections| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(14.0))
                .children(sections.iter().map(|(title, input)| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_XS))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text_3())
                                .child(title.clone()),
                        )
                        .child(
                            div()
                                .px(px(12.0))
                                .py(px(8.0))
                                .rounded(px(theme::RADIUS_LG))
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::well())
                                .child(input.clone()),
                        )
                }))
        });
        div()
            .size_full()
            .bg(theme::canvas())
            .text_color(theme::text())
            .font(pylon_ui::fonts::ui_font())
            .p(px(20.0))
            .flex()
            .gap(px(20.0))
            .children(columns)
            .children(end)
    }
}

fn main() {
    let mut run_for = None;
    let mut focus = 0;
    let mut typing = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut number = || args.next().and_then(|value| value.parse::<u64>().ok());
        match arg.as_str() {
            "--for" => run_for = number(),
            "--focus" => focus = number().unwrap_or(0) as usize,
            "--type" => typing = typing.or(Some(0)),
            "--long" => typing = Some(14_000),
            other => eprintln!("unknown argument {other}"),
        }
    }
    pylon_ui::application().run(move |cx| {
        if let Err(error) = pylon_ui::init(cx) {
            eprintln!("start: {error}");
        }
        let bounds = Bounds::centered(None, size(px(1240.0), px(780.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_decorations: Some(gpui::WindowDecorations::Server),
            ..WindowOptions::default()
        };
        let opened = cx.open_window(options, move |window, cx| {
            cx.new(|cx| Page::new(focus, typing, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                eprintln!("window: {error}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
        if let Some(ms) = run_for {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(ms))
                    .await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });
}
