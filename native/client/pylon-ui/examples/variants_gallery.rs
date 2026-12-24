//! Fields, menus, popovers and switches in the forms their owners ask for: a mention being written beside
//! a sent one, a menu above its button with coloured icons, popovers at every side with a gap, a field in
//! red and one with large letters, a status text of one line, a switch whose description wraps.
//!
//!   variants_gallery [--for <ms>]

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Anchor, App, Bounds, Context, Div, Entity, FontWeight, Pixels, Window, WindowBounds,
    WindowOptions, div, point, prelude::*, px, size,
};
use pylon_ui::widgets::markdown_view::{
    MarkdownOptions, MarkdownSelection, MarkdownView, PreparedMarkdown,
};
use pylon_ui::widgets::multi_line_input::MultiLineInput;
use pylon_ui::widgets::{ContextMenu, MenuEntry, Popover, TextInput, TextInputModel, Toggle};
use pylon_ui::{Icon, theme};

const MENTIONS: &str = "Hey <@1>, ask <@2> or @everyone";
const STATUS: &str = "# back at **5**, see `notes` <@1> 🎉";

/// The buttons the menus and popovers belong to.
const BUTTONS: [(&str, f32, f32); 5] = [
    ("Menu above", 40.0, 860.0),
    ("Popover above", 420.0, 720.0),
    ("Popover below", 420.0, 760.0),
    ("Popover right", 760.0, 740.0),
    ("Two items above", 1160.0, 860.0),
];

fn button(i: usize) -> Bounds<Pixels> {
    let (_, x, y) = BUTTONS[i];
    Bounds::new(point(px(x), px(y)), size(px(130.0), px(30.0)))
}

fn name(id: &str) -> Option<String> {
    let name = match id {
        "1" => "alice",
        "2" => "Mary Ann",
        _ => return None,
    };
    Some(name.to_string())
}

struct Page {
    editor: Entity<MultiLineInput>,
    selection: MarkdownSelection,
    message: Arc<PreparedMarkdown>,
    status: Arc<PreparedMarkdown>,
    fields: Vec<(&'static str, Entity<TextInput>)>,
    menus: Vec<Entity<ContextMenu>>,
    popovers: Vec<Entity<Popover>>,
    checked: bool,
}

impl Page {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let statuses = || {
            vec![
                MenuEntry::item("online", "Online"),
                MenuEntry::item("away", "Away"),
                MenuEntry::item("dnd", "Do Not Disturb"),
                MenuEntry::item("gone", "Invisible"),
            ]
            .into_iter()
            .zip([
                theme::success(),
                theme::warning(),
                theme::danger(),
                theme::text_muted(),
            ])
            .map(|(mut entry, color)| {
                if let MenuEntry::Item { icon, .. } = &mut entry {
                    *icon = Some(Icon::User);
                }
                entry.icon_color(color)
            })
            .collect::<Vec<_>>()
        };
        let mut plain = statuses();
        plain.truncate(2);
        let menus = [(0, statuses()), (4, plain)].map(|(at, entries)| {
            cx.new(|cx| {
                let mut menu = ContextMenu::new(cx);
                menu.open_above(button(at), None, entries, None, window, cx);
                menu
            })
        });
        let popovers = [
            (1, Anchor::TopLeft, Anchor::BottomLeft),
            (2, Anchor::BottomLeft, Anchor::TopLeft),
            (3, Anchor::TopRight, Anchor::TopLeft),
        ]
        .map(|(at, corner, anchor)| {
            cx.new(|cx| {
                let mut popover = Popover::new(cx)
                    .width(px(220.0))
                    .placement(corner, anchor)
                    .gap(px(10.0))
                    .content(|_, _| {
                        div()
                            .text_size(px(theme::TEXT_SM))
                            .text_color(theme::text_2())
                            .child("Ten pixels from its button")
                            .into_any_element()
                    });
                popover.open_for(button(at), None, window, cx);
                popover
            })
        });
        let field = |text: &str| TextInputModel::new().with_text(text);
        let fields = vec![
            (
                "Valid",
                cx.new(|cx| TextInput::new(cx).with_model(field("alice"))),
            ),
            (
                "Invalid",
                cx.new(|cx| TextInput::new(cx).with_model(field("a")).invalid(true)),
            ),
            (
                "28 px",
                cx.new(|cx| {
                    TextInput::new(cx)
                        .with_model(field("alice Ågy"))
                        .text_size(28.0)
                }),
            ),
            (
                "28 px, embedded",
                cx.new(|cx| {
                    let input = TextInput::new(cx).with_model(field("alice Ågy"));
                    input.embedded(true).text_size(28.0)
                }),
            ),
        ];
        Self {
            editor: cx.new(|cx| {
                MultiLineInput::new(window, cx)
                    .names(name)
                    .with_wire(MENTIONS)
            }),
            selection: MarkdownSelection::new(cx),
            message: Arc::new(PreparedMarkdown::new(MENTIONS, MarkdownOptions::default())),
            status: Arc::new(PreparedMarkdown::inline(STATUS, MarkdownOptions::default())),
            fields,
            menus: menus.into(),
            popovers: popovers.into(),
            checked: true,
        }
    }

    fn card(title: &'static str) -> Div {
        div()
            .w(px(420.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .text_size(px(theme::TEXT_XS))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::primary())
                    .child(title),
            )
    }

    fn toggle(&self, id: &'static str, disabled: bool, cx: &mut Context<Self>) -> Toggle {
        let page = cx.entity();
        Toggle::new(id, self.checked)
            .label("Lower streams while somebody talks")
            .description(
                "The sound of what is watched is turned down as long as a person speaks, and comes \
                 back when nobody does. This text wraps beside the switch.",
            )
            .disabled(disabled)
            .on_change(move |on, _, cx| {
                page.update(cx, |page, cx| {
                    page.checked = on;
                    cx.notify();
                });
            })
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = |id: &'static str, text: &Arc<PreparedMarkdown>| {
            MarkdownView::new(id, text.clone(), &self.selection).names(name)
        };
        let fields = self.fields.iter().map(|(label, field)| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .text_size(px(theme::TEXT_XS))
                .text_color(theme::text_3())
                .child(*label)
                .child(field.clone())
        });
        div()
            .size_full()
            .relative()
            .bg(theme::background())
            .text_color(theme::text())
            .font(pylon_ui::ui_font())
            .p(px(20.0))
            .flex()
            .items_start()
            .gap(px(20.0))
            .child(
                Self::card("A mention, sent and being written")
                    .child(view("message", &self.message))
                    .child(
                        div()
                            .p(px(8.0))
                            .rounded(px(theme::RADIUS_MD))
                            .bg(theme::well())
                            .text_size(px(theme::TEXT_MD))
                            .child(self.editor.clone()),
                    )
                    .child(div().child("Status:"))
                    .child(view("status", &self.status)),
            )
            .child(Self::card("Fields").children(fields))
            .child(
                Self::card("Switches")
                    .child(self.toggle("wrapping", false, cx))
                    .child(self.toggle("disabled", true, cx))
                    .child(Toggle::new("short", self.checked).label("Without a description")),
            )
            .children(BUTTONS.iter().enumerate().map(|(i, (label, ..))| {
                let at = button(i);
                div()
                    .absolute()
                    .left(at.left())
                    .top(at.top())
                    .w(at.size.width)
                    .h(at.size.height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme::RADIUS_SM))
                    .bg(theme::surface())
                    .text_size(px(theme::TEXT_SM))
                    .child(*label)
            }))
            .children(self.menus.clone())
            .children(self.popovers.clone())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let run_for = args
        .iter()
        .position(|arg| arg == "--for")
        .and_then(|at| args.get(at + 1)?.parse::<u64>().ok());
    pylon_ui::application().run(move |cx: &mut App| {
        if let Err(error) = pylon_ui::init(cx) {
            eprintln!("start: {error}");
        }
        let bounds = Bounds::centered(None, size(px(1400.0), px(1000.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_decorations: Some(gpui::WindowDecorations::Server),
            ..WindowOptions::default()
        };
        let opened = cx.open_window(options, |window, cx| cx.new(|cx| Page::new(window, cx)));
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                eprintln!("window: {error}");
                cx.update(|cx| cx.quit());
            }
            if let Some(ms) = run_for {
                cx.background_executor()
                    .timer(Duration::from_millis(ms))
                    .await;
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}
