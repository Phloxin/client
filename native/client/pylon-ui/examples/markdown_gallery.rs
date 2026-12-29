//! A message's text as it is drawn: styles, links, mentions, code, tables, and a selection.
//!
//!   markdown_gallery [--page <all|cut|feed|looks>] [--for <ms>]
//!   markdown_gallery --measure          times preparing, and frames of 30 messages, still and dragged over
//!   markdown_gallery --measure-heavy    times the frame in which a very long message comes into view
//!   markdown_gallery --page long --text <kind> [--at <0..1>]    a text of 1 MiB, scrolled so far down
//!   markdown_gallery --measure-long --text <kind>    times the frame that first shows it and a scroll
//!   markdown_gallery --random <count>   draws so many random messages at three widths and quits
//!
//! The kinds: paragraph, paragraphs, lines, word, code, code-line, cell, cells, quote, arabic, chinese, styles,
//! mentions, short-cells, short-code, signs.
//!
//! What the views tell their owner is printed.

use std::cell::RefCell;
use std::hint::black_box;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, Context, Div, FontWeight, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    PlatformInput, ScrollHandle, SharedString, Window, WindowBounds, WindowOptions, canvas, div,
    point, prelude::*, px, size,
};
use pylon_ui::theme;
use pylon_ui::widgets::markdown_view::{
    MarkdownEvent, MarkdownLook, MarkdownOptions, MarkdownSelection, MarkdownSize, MarkdownView,
    PreparedMarkdown,
};

const STYLES: &str = "**bold** *italic* __under__ ~~gone~~ ***both*** and \\*plain\\*, then a line \
    that is long enough to wrap in this column\nand a second line right under it.\n\n\
    A new paragraph with `inline code` in it, a [named link](https://example.org/somewhere) and a bare \
    one: https://pylon.example/a/rather/long/path?with=query&and=more#fragment. **[Bold link](https://e.org)**, \
    [refused](javascript:alert), **`bold code`**, __underlined with **bold** inside__.";

const HEADINGS: &str = "# The first size\nText under it.\n## The second *size*\nText under it.\n\
    ### The third with `code`\nText under it.\n\n###### Deeper ones are drawn as the third";

const QUOTES: &str = "Somebody wrote:\n> A quote with **bold**, `code` and <@1>\n> on two lines\n>\n> > and one \
    inside of it\n> >\n> > # with a heading\n\nand an answer.";

const CODE: &str = "```rust\n/// Adds one.\nfn next(value: u32) -> Option<u32> {\n    let name = \"text\";\n    \
    value.checked_add(1) // or nothing\n}\n```\n```js\nconst answer = async (x) => `${x} is ${40 + 2}`\n```\n\
    ```python\n@cached\ndef total(items: list[int]) -> int:\n    \"\"\"All of them.\"\"\"\n    return sum(items) or None\n```\n\
    ```json\n{ \"name\": \"pylon\", \"ports\": [3000, 3100], \"open\": true }\n```\n\
    ```\nno language, and a line that is much too long for the block, so that it scrolls sideways inside of it 0123456789\n```\n\
    ```mermaid\ngraph TD; A-->B\n```";

const TABLES: &str = "| Name | Role | Count |\n|:---|:---:|---:|\n| <@1> | **admin** | 12 |\n| Mary Ann | `guest` | 3 |\n\
    | a longer name that wraps | [link](https://example.org) | 1024 |\n\nA ragged one:\n\n\
    a | b | c\n--- | --- | ---\n1 | 2\n1 | 2 | 3 | 4\nx\n\nA wide one:\n\n\
    | one_long_word_here | another_long_word | and_a_third_one_too | the_fourth_is_long | fifth_and_last |\n\
    |---|---|---|---|---|\n| 1 | 2 | 3 | 4 | 5 |";

const PILLS: &str = "<@1> and <@2>, <@99> is gone; **<@1>** and *<@2>* in styled text @everyone but not \
    mail@everyone, and one more near the end of the row for <@3> to wrap";

const SCRIPTS: &str = "中文的一段话需要在任何地方换行，因为没有空格，所以这一行会很长很长很长很长很长很长。\n\
    日本語の文章も同じように、どこでも改行できます。「かっこ」は行頭に来ません。\n한국어 문장입니다. हिन्दी\n\
    مرحبا بالعالم، هذه رسالة طويلة بما يكفي لتلتف على أكثر من سطر واحد في هذا العمود الضيق\nשלום עולם with English between\n\
    averyveryveryveryveryverylongwordwithoutanyplacetobreakitthatgoesonandonandonandon";

const EMOJI: &str =
    "Words with 😀 and 👍🏽 and 👨‍👩‍👧‍👦 and 🇯🇵 and 1️⃣ and ❤️ and ✈️ between, `code 🎉` too";

const SEARCHED: &str = "Pylon finds pylon in PYLON, across a st**yle: py**lon, in `pylon --help`, in \
    [a pylon link](https://pylon.example) and in <@4>, not in the id of <@1>.";

const LONG: &str = "Here is a text for the page about somebody.\nIt has a **second** line,\na third one,\n\
    and a fourth that is long enough to be wrapped into two rows of its own in this column.\nThe next one is \
    cut and fades out, whatever is in it: `code` <@1> 😀\nThis is not seen.\nNor this.";

const LOOKS: &str = "# The first size\nText with **bold**, `code`, <@1> and a [link](https://example.org).\n\
    ## The second size\nIts text.\n### The third size\nIts text.\n\nA paragraph after another, which is long \
    enough to be wrapped.\n> A quote\n\n```rust\nlet a = 1;\n```\n\
    | a_long_word_in_the_first | a_long_word_in_the_second | third |\n|---|---|---:|\n| 1 | <@2> | 3 |";

const SHORT: &str = "Hey <@1>, the build is **green** again.\nThe notes are at https://pylon.example/notes/42 and\n\
    `cargo test` passes on both machines 🎉";

fn name(id: &str) -> Option<String> {
    let name = match id {
        "1" => "alice",
        "2" => "Mary Ann",
        "3" => "somebody with quite a long name",
        "4" => "pylon fan",
        _ => return None,
    };
    Some(name.to_string())
}

fn prepare(source: &str) -> Arc<PreparedMarkdown> {
    Arc::new(PreparedMarkdown::new(source, MarkdownOptions::default()))
}

/// The same numbers on every run.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }

    fn message(&mut self) -> String {
        #[rustfmt::skip]
        const PIECES: &[&str] = &[
            "**", "*", "_", "__", "~~", "`", "```", "```rust\n", "\n", "\n\n", "> ", ">> ", "# ", "### ", "|",
            "| a | b |\n|---|:-:|\n", "    ", "\\", "[", "](", ")", "[x](https://e.org)", "https://e.org/a-b",
            "<@1>", "<@99>", "@everyone", " ", "  ", "word", "longlonglonglonglonglong", "fn main() { 1 }",
            "😀", "👨‍👩‍👧", "🇯🇵", "1️⃣", "❤", "\u{fe0f}", "\u{200d}", "中文", "ー", "مرحبا", "עולם", "e\u{301}",
            "\u{0}", "\u{2028}", "\u{85}", "\t", "\r\n", "\u{ad}", "\u{202e}", "\u{e123}", "\u{fffc}", "न्दी", "-", "'",
        ];
        (0..1 + self.below(40))
            .map(|_| PIECES[self.below(PIECES.len())])
            .collect()
    }
}

/// A 200-line code block and a table of 20 rows.
fn heavy() -> String {
    let code: String = (0..200)
        .map(|i| {
            format!("    let value_{i} = compute(\"text {i}\", {i}) + 0x{i:x}; // number {i}\n")
        })
        .collect();
    let rows: String = (0..20)
        .map(|i| format!("| row {i} | **{i}** | `code {i}` | <@1> |\n"))
        .collect();
    format!("```rust\n{code}```\n| a | b | c | d |\n|---|:-:|--:|---|\n{rows}")
}

fn argument(name: &str) -> Option<String> {
    std::env::args().skip_while(|arg| arg != name).nth(1)
}

/// How long the long texts are.
const LONG_BYTES: usize = 1024 * 1024;

/// A text of 1 MiB in which the words differ, so that no two rows are alike.
fn long_text(kind: &str) -> String {
    #[rustfmt::skip]
    const WORDS: &[&str] = &[
        "the", "window", "shows", "a", "message", "from", "somebody", "who", "writes", "at", "length",
        "about", "Voice", "and", "AVAIL", "To", "type", "it", "takes", "far-reaching", "patience,", "yet",
        "nobody", "reads", "all", "of", "it.", "We", "wait", "(for", "now)", "quietly;", "0123", "WiFi",
    ];
    #[rustfmt::skip]
    const ARABIC: &[&str] = &["مرحبا", "بالعالم", "هذه", "رسالة", "طويلة", "بما", "يكفي", "لتلتف", "على"];
    #[rustfmt::skip]
    const STYLED: &[&str] = &[
        "**bold**", "plain", "*leaning*", "`code`", "[a link](https://e.org)", "😀", "words", "<@1>",
    ];
    fn words(random: &mut Random, from: &[&str], bytes: usize, between: &str) -> String {
        let mut out = String::with_capacity(bytes + 32);
        while out.len() < bytes {
            out.push_str(from[random.below(from.len())]);
            out.push_str(between);
        }
        out
    }
    fn repeated(mut make: impl FnMut(usize) -> String) -> String {
        let mut out = String::new();
        let mut count = 0;
        while out.len() < LONG_BYTES {
            out.push_str(&make(count));
            count += 1;
        }
        out
    }
    let random = &mut Random(0x2545_f491_4f6c_dd1d);
    match kind {
        "paragraphs" => repeated(|i| {
            let text = words(random, WORDS, 100 + i * 37 % 700, " ");
            if i % 9 == 0 {
                format!("## Part {i}\n{text}\n\n")
            } else {
                format!("{text}\n\n")
            }
        }),
        "lines" => "a\n".repeat(LONG_BYTES / 2),
        "word" => words(random, WORDS, LONG_BYTES, "").replace(['(', ')', ' '], ""),
        "code" => {
            let code = repeated(|i| {
                format!("    let value_{i} = compute(\"text {i}\", {i}) + 0x{i:x}; // number {i}\n")
            });
            format!("```rust\n{code}```")
        }
        "code-line" => format!("```\n{}\n```", words(random, WORDS, LONG_BYTES, " ")),
        "cell" => {
            let text = words(random, WORDS, LONG_BYTES, " ");
            format!("| a | b |\n|---|---|\n| {text} | 2 |")
        }
        "cells" => {
            let rows = repeated(|i| {
                format!(
                    "| row {i} | **{i}** | {} |\n",
                    words(random, WORDS, 30, " ")
                )
            });
            format!("| a | b | c |\n|---|:-:|--:|\n{rows}")
        }
        "quote" => format!("> {}", words(random, WORDS, LONG_BYTES, " ")),
        "arabic" => words(random, ARABIC, LONG_BYTES, " "),
        "chinese" => "中文的一段话需要在任何地方换行，因为没有空格。".repeat(LONG_BYTES / 69),
        "styles" => words(random, STYLED, LONG_BYTES, " "),
        "short-cells" => format!("|a|\n|-|\n{}", "|a|\n".repeat(LONG_BYTES / 4)),
        "short-code" => format!("```\n{}```", "a\n".repeat(LONG_BYTES / 2)),
        // More different characters than any language has.
        "signs" => {
            let mut out = String::new();
            while out.len() < LONG_BYTES {
                out.extend(char::from_u32(0xa1 + random.below(0x1f000) as u32));
            }
            out
        }
        "mentions" => "<@1> <@2> ".repeat(LONG_BYTES / 10),
        _ => words(random, WORDS, LONG_BYTES, " "),
    }
}

fn report(what: &str, times: &[Duration]) {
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
}

#[derive(Default)]
struct Figures {
    frames: Vec<Duration>,
    /// Handling one movement of the pointer.
    moves: Vec<Duration>,
    /// One movement and the frame it leads to.
    both: Vec<Duration>,
}

const FRAMES: usize = 600;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    All,
    Cut,
    Looks,
    Feed,
    Measure,
    Heavy,
    Long,
    MeasureLong,
    Random(usize),
}

struct Page {
    mode: Mode,
    selection: MarkdownSelection,
    messages: Vec<(SharedString, Arc<PreparedMarkdown>)>,
    figures: Rc<RefCell<Figures>>,
    frame: usize,
    random: Random,
    scroll: ScrollHandle,
}

impl Page {
    fn new(mode: Mode, cx: &mut Context<Self>) -> Self {
        let sized = |source: &str, size| {
            let options = MarkdownOptions {
                size,
                ..MarkdownOptions::default()
            };
            Arc::new(PreparedMarkdown::new(source, options))
        };
        let messages: Vec<(&str, Arc<PreparedMarkdown>)> = match mode {
            Mode::All => vec![
                ("Styles, links, inline code", prepare(STYLES)),
                ("Headings", prepare(HEADINGS)),
                ("Quotes", prepare(QUOTES)),
                ("Mentions", prepare(PILLS)),
                ("Emoji in a text", prepare(EMOJI)),
                ("One emoji", sized("😀", MarkdownSize::Large)),
                ("Three emoji", sized("👍🏽 ❤️ 🇯🇵", MarkdownSize::Medium)),
                ("Code", prepare(CODE)),
                ("Other scripts", prepare(SCRIPTS)),
                ("Tables", prepare(TABLES)),
                (
                    "Matches of \"pylon\", the second is the current one",
                    prepare(SEARCHED),
                ),
                ("Six lines", prepare(LONG)),
                (
                    "Compact, beside a name",
                    Arc::new(PreparedMarkdown::new(
                        "## A heading first\nand its text",
                        MarkdownOptions {
                            compact: true,
                            ..MarkdownOptions::default()
                        },
                    )),
                ),
            ],
            Mode::Looks => ["Chat", "Profile", "Document"]
                .into_iter()
                .flat_map(|look| [(look, prepare(LOOKS)), (look, prepare(LONG))])
                .collect(),
            Mode::Cut => vec![
                ("Six lines", prepare(LONG)),
                ("Six lines of a table", prepare(TABLES)),
                ("Six lines of code", prepare(CODE)),
                ("Fits", prepare("Two lines\nof text")),
            ],
            Mode::Feed | Mode::Measure => {
                let kinds = [
                    SHORT,
                    "ok",
                    "> quoted\nand *answered* by <@2>",
                    "```rust\nlet a = \"b\"; // c\n```",
                    "| a | b |\n|---|---|\n| 1 | **2** |",
                    PILLS,
                ];
                (0..30)
                    .map(|i| ("", prepare(kinds[i % kinds.len()])))
                    .collect()
            }
            Mode::Heavy => vec![("", prepare(&heavy()))],
            Mode::Long | Mode::MeasureLong => {
                let kind = argument("--text").unwrap_or_default();
                let source = long_text(&kind);
                let start = Instant::now();
                let text = prepare(&source);
                println!(
                    "{kind}: {} bytes, prepared in {:?}",
                    source.len(),
                    start.elapsed()
                );
                vec![("Document", text)]
            }
            Mode::Random(_) => Vec::new(),
        };
        Self {
            mode,
            selection: MarkdownSelection::new(cx),
            messages: messages
                .into_iter()
                .map(|(title, text)| (title.into(), text))
                .collect(),
            figures: Rc::default(),
            frame: 0,
            random: Random(0x9e37_79b9_7f4a_7c15),
            scroll: ScrollHandle::new(),
        }
    }

    fn view(&self, i: usize) -> MarkdownView {
        let (title, text) = &self.messages[i];
        let view = MarkdownView::new(("message", i), text.clone(), &self.selection)
            .names(name)
            .on_event(move |event: &MarkdownEvent, _, _: &mut App| {
                println!("message {i}: {event:?}")
            });
        let view = match title.as_ref() {
            "Profile" => view.look(MarkdownLook::Profile),
            "Document" => view.look(MarkdownLook::Document),
            _ => view,
        };
        // The second of each look is the cut one.
        if self.mode == Mode::Looks && i % 2 == 1 {
            view.max_lines(6)
        } else if title.starts_with("Matches") {
            view.highlight("pylon").current(1)
        } else if title.starts_with("Six") || title.as_ref() == "Fits" {
            view.max_lines(6)
        } else {
            view
        }
    }

    fn column(&self, range: std::ops::Range<usize>) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(if self.messages[0].0.is_empty() {
                6.0
            } else {
                14.0
            }))
            .children(range.map(|i| {
                let title = &self.messages[i].0;
                let compact = title.starts_with("Compact");
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .when(!title.is_empty(), |card| {
                        card.child(
                            div()
                                .text_size(px(theme::TEXT_XS))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::primary())
                                .child(title.clone()),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .when(compact, |row| {
                                row.child(
                                    div()
                                        .text_size(px(theme::TEXT_MD))
                                        .line_height(px(21.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("alice"),
                                )
                            })
                            .child(div().flex_1().min_w_0().child(self.view(i))),
                    )
            }))
    }

    /// The long text in a page that scrolls, as a file is shown.
    fn long(&mut self, window: &mut Window, cx: &mut Context<Self>, start: Instant) -> Div {
        const STEPS: usize = 600;
        self.frame += 1;
        let frame = self.frame;
        let measures = self.mode == Mode::MeasureLong;
        // A few frames without it, so that the first one with it has nothing else to do.
        let shown = !measures || frame > 30;
        let end = f32::from(self.scroll.max_offset().y);
        if measures {
            if frame > 40 {
                let part = (frame - 40) as f32 / STEPS as f32;
                let to = -end * part.min(1.0);
                self.scroll.set_offset(point(px(0.0), px(to)));
            }
            if frame == 40 + STEPS {
                let figures = self.figures.borrow();
                println!("the frame that first shows it: {:?}", figures.frames[30]);
                report("scrolled from end to end", &figures.frames[40..]);
                println!("{end} pixels");
                cx.quit();
            }
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        } else if frame < 5 {
            let at = argument("--at").and_then(|at| at.parse::<f32>().ok());
            let to = -end * at.unwrap_or(0.0);
            self.scroll.set_offset(point(px(0.0), px(to)));
            cx.on_next_frame(window, |_, _, cx| cx.notify());
        }
        let figures = self.figures.clone();
        div()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .id("page")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .when(shown, |page| page.child(self.view(0))),
            )
            .child(
                canvas(
                    |_, _, _| {},
                    move |_, _, _, _| figures.borrow_mut().frames.push(start.elapsed()),
                )
                .absolute()
                .size_0(),
            )
    }

    /// Moves the pointer over the first column with the button down, right before a frame.
    fn measure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.frame += 1;
        let frame = self.frame;
        if frame == FRAMES {
            let figures = self.figures.borrow();
            println!("the first frame, all laid out: {:?}", figures.frames[0]);
            report("30 messages, still", &figures.frames[1..]);
        }
        if frame < FRAMES {
            cx.notify();
            return;
        }
        if frame == 2 * FRAMES {
            let figures = self.figures.borrow();
            report("30 messages, dragged: frame", &figures.frames[FRAMES..]);
            report("30 messages, dragged: pointer", &figures.moves);
            report("30 messages, dragged: both", &figures.both);
            println!(
                "selected at the end: {:?}",
                self.selection.selected_text(cx)
            );
            cx.quit();
            return;
        }
        let step = frame - FRAMES;
        // Over the first message, whose three lines are selected again and again.
        let position = point(
            px(24.0 + (step * 7 % 560) as f32),
            px(26.0 + (step % 60) as f32),
        );
        let page = cx.entity();
        window.defer(cx, move |window, cx| {
            if step == 0 {
                let down = MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    click_count: 1,
                    ..MouseDownEvent::default()
                };
                window.dispatch_event(PlatformInput::MouseDown(down), cx);
            }
            let start = Instant::now();
            let moved = MouseMoveEvent {
                position,
                pressed_button: Some(MouseButton::Left),
                modifiers: Modifiers::default(),
            };
            window.dispatch_event(PlatformInput::MouseMove(moved), cx);
            let took = start.elapsed();
            page.update(cx, |page, cx| {
                page.figures.borrow_mut().moves.push(took);
                cx.notify();
            });
        });
    }
}

impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let start = Instant::now();
        let root = div()
            .size_full()
            .overflow_hidden()
            .bg(theme::canvas())
            .text_color(theme::text())
            .font(pylon_ui::ui_font())
            .p(px(20.0))
            .flex()
            .gap(px(24.0));
        if let Mode::Random(count) = self.mode {
            let sources: Vec<String> = (0..20).map(|_| self.random.message()).collect();
            self.frame += sources.len();
            if self.frame >= count {
                println!("{} random messages drawn at three widths", self.frame);
                cx.quit();
            }
            cx.on_next_frame(window, |_, _, cx| cx.notify());
            let frame = self.frame;
            return root.children([40.0, 260.0, 700.0].map(|width| {
                div()
                    .w(px(width))
                    .flex_none()
                    .children(sources.iter().enumerate().map(|(i, source)| {
                        let id = SharedString::from(format!("{frame}-{i}-{width}"));
                        MarkdownView::new(id, prepare(source), &self.selection)
                            .names(name)
                            .highlight("o")
                    }))
            }));
        }
        if matches!(self.mode, Mode::Long | Mode::MeasureLong) {
            let page = self.long(window, cx, start);
            return root.child(page);
        }
        let count = self.messages.len();
        if self.mode == Mode::Heavy {
            self.frame += 1;
            cx.on_next_frame(window, |_, _, cx| cx.notify());
            // In between it is out of sight long enough for nothing of it to be kept.
            if !self.frame.is_multiple_of(5) {
                return root;
            }
            if self.frame == 500 {
                report(
                    "a very long message comes into view",
                    &self.figures.borrow().frames,
                );
                cx.quit();
            }
            let figures = self.figures.clone();
            return root.child(self.column(0..count)).child(
                canvas(
                    |_, _, _| {},
                    move |_, _, _, _| figures.borrow_mut().frames.push(start.elapsed()),
                )
                .absolute()
                .size_0(),
            );
        }
        let columns = match self.mode {
            Mode::All => vec![0..7, 7..9, 9..count],
            Mode::Cut => vec![0..2, 2..count],
            Mode::Looks => vec![0..2, 2..4, 4..6],
            _ => vec![0..count / 2, count / 2..count],
        };
        let columns: Vec<Div> = columns
            .into_iter()
            .map(|range| self.column(range))
            .collect();
        let end = (self.mode == Mode::Measure).then(|| {
            cx.on_next_frame(window, |this, window, cx| this.measure(window, cx));
            let figures = self.figures.clone();
            canvas(
                |_, _, _| {},
                move |_, _, _, _| {
                    let took = start.elapsed();
                    let mut figures = figures.borrow_mut();
                    figures.frames.push(took);
                    if let Some(moved) = figures.moves.last().copied() {
                        figures.both.push(moved + took);
                    }
                },
            )
            .absolute()
            .size_0()
        });
        root.children(columns).children(end)
    }
}

fn time_preparing() {
    let heavy = heavy();
    for (what, source, count) in [
        (
            "prepare, three lines with a link and a mention",
            SHORT,
            5_000,
        ),
        (
            "prepare, 200 lines of code and a table of 20 rows",
            &heavy,
            300,
        ),
    ] {
        let times: Vec<Duration> = (0..count)
            .map(|_| {
                let start = Instant::now();
                black_box(PreparedMarkdown::new(
                    black_box(source),
                    MarkdownOptions::default(),
                ));
                start.elapsed()
            })
            .collect();
        report(what, &times);
    }
}

fn main() {
    let mut run_for = None;
    let mut mode = Mode::All;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--for" => run_for = args.next().and_then(|value| value.parse::<u64>().ok()),
            "--measure" => mode = Mode::Measure,
            "--measure-heavy" => mode = Mode::Heavy,
            "--measure-long" => mode = Mode::MeasureLong,
            // Read where they are needed.
            "--text" | "--at" => {
                args.next();
            }
            "--random" => {
                let count = args.next().and_then(|value| value.parse().ok());
                mode = Mode::Random(count.unwrap_or(2_000));
            }
            "--page" => {
                mode = match args.next().as_deref() {
                    Some("cut") => Mode::Cut,
                    Some("looks") => Mode::Looks,
                    Some("feed") => Mode::Feed,
                    Some("long") => Mode::Long,
                    _ => Mode::All,
                };
            }
            other => eprintln!("unknown argument {other}"),
        }
    }
    if mode == Mode::Measure {
        time_preparing();
    }
    pylon_ui::application().run(move |cx| {
        if let Err(error) = pylon_ui::init(cx) {
            eprintln!("start: {error}");
        }
        let bounds = Bounds::centered(None, size(px(1400.0), px(1000.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_decorations: Some(gpui::WindowDecorations::Server),
            ..WindowOptions::default()
        };
        let opened = cx.open_window(options, move |_, cx| cx.new(|cx| Page::new(mode, cx)));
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
