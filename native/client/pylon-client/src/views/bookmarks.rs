// The window while not connected: the saved servers in the sidebar's place, and the idle canvas.

use gpui::{
    App, Context, CursorStyle, FocusHandle, FontWeight, MouseButton, ScrollHandle, Window, div,
    prelude::*, px,
};
use pylon_call_api::AccountState;
use pylon_client_state::{Action, Changed, ServerAction, servers::ServerForm};
use pylon_ui::{
    Icon, code_font, emoji_text,
    motion::{Moves, moves},
    theme,
    widgets::{PylonTooltipExt, Scrollbar},
};

use crate::views::connection::ViewApp;

pub(crate) mod waves;

/// The rail while not connected: "Not connected" and the saved servers.
pub struct BookmarksView {
    app: ViewApp,
    scroll: ScrollHandle,
    add_focus: FocusHandle,
    hovered: bool,
}

impl BookmarksView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::BOOKMARKS | Changed::SIGN_IN) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            scroll: ScrollHandle::new(),
            add_focus: cx.focus_handle().tab_stop(true),
            hovered: false,
        }
    }

    /// A small button of a row, seen while the row is pointed at.
    fn row_button(
        &self,
        id: String,
        icon: Icon,
        tooltip: &'static str,
        danger: bool,
        action: ServerAction,
    ) -> impl IntoElement + use<> {
        let app = self.app.clone();
        let (selector, group) = (id.clone(), id.clone());
        let hover_color = if danger {
            theme::danger()
        } else {
            theme::text()
        };
        div()
            .id(gpui::ElementId::Name(id.into()))
            .debug_selector(move || selector)
            .group(group.clone())
            .size(px(24.0))
            .flex_none()
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .justify_center()
            .hover(move |s| {
                s.bg(if danger {
                    theme::danger_tint()
                } else {
                    theme::well()
                })
            })
            .pylon_tooltip(tooltip)
            .child(
                icon.render(px(15.0), theme::text_3())
                    .group_hover(group, move |s| s.text_color(hover_color)),
            )
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                app.act(Action::Servers(action.clone()), cx);
            })
    }
}

fn add_server(app: &ViewApp, cx: &mut App) {
    app.act(
        Action::Servers(ServerAction::OpenDialog(ServerForm::Register)),
        cx,
    );
}

impl Render for BookmarksView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self
            .app
            .read_model(cx, |m| m.chat.bookmarks.list().to_vec());
        let empty = list.is_empty();
        // The press that opens the dialog would leave the button's label lying over it.
        let adding = self.app.read_model(cx, |m| m.chat.server_dialog.is_some());
        let rows: Vec<_> = list
            .into_iter()
            .map(|bookmark| {
                let app = self.app.clone();
                let id = bookmark.id.clone();
                let selector = format!("bookmark-{id}");
                let row = selector.clone();
                div()
                    .id(gpui::ElementId::Name(selector.clone().into()))
                    .debug_selector(move || selector)
                    .group(row.clone())
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(theme::RADIUS_MD))
                    .cursor(CursorStyle::PointingHand)
                    .hover(|s| s.bg(theme::surface()))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        app.act(Action::Servers(ServerAction::Connect(id.clone())), cx);
                    })
                    .child(
                        div()
                            .size(px(32.0))
                            .flex_none()
                            .rounded(px(theme::RADIUS_MD))
                            .bg(theme::primary())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::Server.render(px(18.0), gpui::rgb(0xffffff))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_SM))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .truncate()
                                    .child(emoji_text(bookmark.nickname)),
                            )
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_XS))
                                    .text_color(theme::text_3())
                                    .truncate()
                                    .child(emoji_text(bookmark.host)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .opacity(0.0)
                            .group_hover(row, |s| s.opacity(1.0))
                            .child(self.row_button(
                                format!("bookmark-edit-{}", bookmark.id),
                                Icon::Pencil,
                                "Edit server bookmark",
                                false,
                                ServerAction::OpenDialog(ServerForm::Edit(bookmark.id.clone())),
                            ))
                            .child(self.row_button(
                                format!("bookmark-delete-{}", bookmark.id),
                                Icon::Trash,
                                "Delete server bookmark",
                                true,
                                ServerAction::Delete(bookmark.id),
                            )),
                    )
            })
            .collect();

        let (add_press, add_key) = (self.app.clone(), self.app.clone());
        let head = div().px(px(6.0)).pt(px(2.0)).child(
            div()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(theme::RADIUS_XL))
                .bg(theme::ground(theme::Ground::Server))
                .border_1()
                .border_color(theme::hairline())
                .flex()
                .items_center()
                .gap(px(9.0))
                .child(status_dot(false))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_MD))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child("Not connected"),
                ),
        );
        let label = div()
            .mt(px(10.0))
            .px(px(16.0))
            .pt(px(8.0))
            .pb(px(4.0))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .text_size(px(theme::TEXT_XS))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::text_muted())
                    .child("SERVER BOOKMARKS"),
            )
            .child(div().flex_1().h(px(1.0)).bg(theme::hairline()))
            .child(
                div()
                    .id("bookmark-add")
                    .debug_selector(|| "bookmark-add".to_string())
                    .group("bookmark-add")
                    .track_focus(&self.add_focus)
                    .size(px(22.0))
                    .flex_none()
                    .rounded(px(theme::RADIUS_SM))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .focus_visible(|s| s.border_color(theme::focus_ring()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(theme::surface()))
                    .when(!adding, |el| el.pylon_tooltip("Add server"))
                    .child(
                        Icon::Plus
                            .render(px(15.0), theme::text_muted())
                            .group_hover("bookmark-add", |s| s.text_color(theme::text())),
                    )
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        add_server(&add_press, cx);
                    })
                    .on_key_down(move |event: &gpui::KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space") {
                            cx.stop_propagation();
                            add_server(&add_key, cx);
                        }
                    }),
            );
        div()
            .id("bookmarks")
            .debug_selector(|| "bookmarks".to_string())
            .size_full()
            .flex()
            .flex_col()
            .on_hover(cx.listener(|this, hovered, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .child(head)
            .child(label)
            .child(if empty {
                div()
                    .p(px(10.0))
                    .text_center()
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text_muted())
                    .child("No saved servers yet")
                    .into_any_element()
            } else {
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("bookmarks-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .px(px(6.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(rows),
                    )
                    .child(
                        Scrollbar::new("bookmarks-scrollbar", self.scroll.clone())
                            .parent_hovered(self.hovered),
                    )
                    .into_any_element()
            })
    }
}

/// The dot before the server's name: lit green while connected, red while not.
pub(crate) fn status_dot(connected: bool) -> gpui::Div {
    let color = if connected {
        theme::success()
    } else {
        theme::danger()
    };
    div()
        .size(px(8.0))
        .flex_none()
        .rounded_full()
        .bg(color)
        .shadow(vec![gpui::BoxShadow {
            color: gpui::Hsla::from(color).opacity(0.8),
            offset: gpui::point(px(0.0), px(0.0)),
            blur_radius: px(6.0),
            spread_radius: px(0.0),
            inset: false,
        }])
}

const TOWER: [&str; 17] = [
    "          o          ",
    "          |          ",
    "          |          ",
    "         _|_         ",
    "         |\\|         ",
    "         |/|         ",
    "         |\\|         ",
    "         |/|         ",
    "         |\\|         ",
    "         |/|         ",
    "        /___\\        ",
    "       /\\   /\\       ",
    "      /  \\ /  \\      ",
    "     /    X    \\     ",
    "    /    / \\    \\    ",
    "   /    /   \\    \\   ",
    "  /____/_____\\____\\  ",
];

const WORDMARK: [&str; 6] = [
    "██████╗ ██╗   ██╗██╗      ██████╗ ███╗   ██╗",
    "██╔══██╗╚██╗ ██╔╝██║     ██╔═══██╗████╗  ██║",
    "██████╔╝ ╚████╔╝ ██║     ██║   ██║██╔██╗ ██║",
    "██╔═══╝   ╚██╔╝  ██║     ██║   ██║██║╚██╗██║",
    "██║        ██║   ███████╗╚██████╔╝██║ ╚████║",
    "╚═╝        ╚═╝   ╚══════╝ ╚═════╝ ╚═╝  ╚═══╝",
];

/// The canvas while not connected: the tower, and what to do or what is being done.
pub struct IdleCanvasView {
    app: ViewApp,
    scroll: ScrollHandle,
    hovered: bool,
}

impl IdleCanvasView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::BOOKMARKS | Changed::SIGN_IN | Changed::BANNER) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            scroll: ScrollHandle::new(),
            hovered: false,
        }
    }
}

/// A drawing in characters, each line on its own so that every row has the same height.
pub(crate) fn drawing(lines: &[String], size: f32, line_height: f32, cx: &App) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .font(code_font(cx))
        .text_size(px(size))
        .line_height(px(line_height))
        .text_color(theme::primary())
        .children(lines.iter().map(|line| {
            // Spaces that keep their place.
            div().whitespace_nowrap().child(line.replace(' ', "\u{a0}"))
        }))
}

impl Render for IdleCanvasView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (sidebar, connecting, resuming, bookmarks, crashed) = self.app.read_model(cx, |m| {
            let start = &m.host.start;
            (
                m.core.settings.interface.sidebar_width,
                matches!(m.core.account, AccountState::SigningIn),
                start.rejoined_after_crash || start.resuming_session,
                !m.chat.bookmarks.list().is_empty(),
                start.after_crashes.is_some(),
            )
        });
        let (title, line) = if connecting && resuming {
            ("Signing in again…", "Reaching the server.")
        } else if connecting {
            ("Connecting…", "Reaching the server.")
        } else if bookmarks {
            (
                "No Server Currently Connected",
                "Pick a server from your bookmarks to connect.",
            )
        } else {
            (
                "No Server Currently Connected",
                "Add a server to your bookmarks to connect.",
            )
        };
        let logs = crashed.then(|| format!("Logs: {}", self.app.log_dir(cx).display()));
        let [tower, wordmark] = [&TOWER[..], &WORDMARK[..]].map(|lines| {
            lines
                .iter()
                .map(|line| (*line).to_owned())
                .collect::<Vec<_>>()
        });
        // The tip stands about this far over the middle of the page.
        const TIP_OVER_MIDDLE: f32 = 170.0;
        let page = window.viewport_size();
        let reach = ((f32::from(page.width) - sidebar) / 2.0)
            .hypot(f32::from(page.height) / 2.0 + TIP_OVER_MIDDLE);
        let waves = if moves(Moves::Always, cx) {
            waves::moving(reach)
        } else {
            vec![waves::still(reach)]
        };
        let waves = waves
            .into_iter()
            .map(|ring| ring.text_color(theme::primary()));
        // As high as the page, or higher where that is too low for it: then it scrolls.
        let content = div()
            .relative()
            .flex_none()
            .w_full()
            .min_h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .relative()
                    // The line of the tip is empty over it, as the last line is under its words.
                    // Without that much the page just fits the least window.
                    .mt(px(-3.0))
                    .children(waves)
                    .debug_selector(|| "idle-tower".to_string())
                    .child(drawing(&tower, 13.0, 15.0, cx).opacity(0.85)),
            )
            // What is painted next lies over a ring wherever the ring goes: the window
            // orders by where things were painted, and a ring was painted at the tip. This
            // covers both, and is too faint to be seen.
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(theme::canvas().opacity(0.002)),
            )
            // Softens moving rings behind the wordmark and status lines.
            .child(
                div()
                    .relative()
                    .mt(px(theme::SPACE_4 + theme::SPACE_2))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .absolute()
                            .top(px(4.0))
                            .bottom(px(4.0))
                            .left(px(4.0))
                            .right(px(4.0))
                            .rounded(px(48.0))
                            .bg(gpui::Hsla::from(theme::canvas()).opacity(0.92))
                            .shadow(vec![gpui::BoxShadow {
                                color: gpui::Hsla::from(theme::canvas()).opacity(0.92),
                                offset: gpui::point(px(0.0), px(0.0)),
                                blur_radius: px(28.0),
                                spread_radius: px(16.0),
                                inset: false,
                            }]),
                    )
                    .child(
                        drawing(&wordmark, 10.0, 10.0, cx)
                            .mb(px(theme::SPACE_2))
                            .opacity(0.85),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_LG + 1.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(title),
                    )
                    .child(
                        div()
                            .debug_selector(|| "idle-line".to_string())
                            .when(!crashed, |el| el.mb(px(-3.0)))
                            .text_size(px(theme::TEXT_SM + 2.0))
                            .text_color(theme::text_2())
                            .child(line),
                    )
                    .children(logs.map(|logs| {
                        div()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::text_muted())
                            .child(logs)
                    })),
            );
        div()
            .debug_selector(|| "idle-canvas".to_string())
            .size_full()
            .flex()
            .flex_col()
            // The empty strip, so that the canvas looks as it will once connected.
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .h(px(pylon_ui::widgets::TAB_STRIP_HEIGHT))
                    .bg(gpui::Hsla::from(theme::well()).opacity(0.7))
                    .border_b_1()
                    .border_color(theme::hairline()),
            )
            .child(
                div()
                    .id("idle-page")
                    .debug_selector(|| "idle-page".to_string())
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        this.hovered = *hovered;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .id("idle-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(content),
                    )
                    .child(
                        Scrollbar::new("idle-scrollbar", self.scroll.clone())
                            .parent_hovered(self.hovered),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use pylon_call_api::{ClientEvent, EventLink};
    use pylon_chat_api::Bookmark;
    use pylon_client_state::{ClientModel, StoredFiles, chat::desk::BookmarkFile};

    use super::*;
    use crate::views::{
        sidebar::moving::tests::motion,
        test_window::{ME, open, open_sized, signed_out},
    };

    fn with_two() -> ClientModel {
        let bookmark = |id: &str, nickname: &str| Bookmark {
            id: id.into(),
            nickname: nickname.into(),
            host: format!("{id}.example"),
            username: "chris".into(),
        };
        let mut model = signed_out();
        let stored = StoredFiles {
            bookmarks: BookmarkFile {
                bookmarks: vec![bookmark("home", "Home"), bookmark("work", "Work")],
            },
            ..StoredFiles::default()
        };
        let _ = model.load(stored, Instant::now());
        model
    }

    #[gpui::test]
    fn each_row_edits_and_deletes_its_own_server(cx: &mut gpui::TestAppContext) {
        let mut w = open(with_two(), cx);
        w.click("bookmark-edit-work");
        assert_eq!(
            w.model(|m| m.chat.server_dialog.as_ref().map(|d| d.form.clone())),
            Some(ServerForm::Edit("work".into()))
        );
        w.keys("escape");
        w.click("bookmark-delete-home");
        let left = w.model(|m| m.chat.bookmarks.list().to_vec());
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, "work");
        assert!(w.shows("bookmark-work"));
        assert!(!w.shows("bookmark-home"));
    }

    /// How many frames were asked for in this many steps of a sixtieth of a second.
    fn asked(w: &mut crate::views::test_window::TestWindow<'_>, steps: usize) -> usize {
        (0..steps).filter(|_| w.frame(16)).count()
    }

    #[gpui::test]
    fn the_waves_ask_for_no_frame_of_the_views_and_are_gone_once_connected(
        cx: &mut gpui::TestAppContext,
    ) {
        for on in [true, false] {
            motion(|switches| switches.enabled = on, cx);
            let mut w = open(signed_out(), cx);
            w.rest();
            assert!(w.shows("idle-canvas"));
            assert_eq!(asked(&mut w, 300), 0);

            let online = AccountState::Online {
                me: ME.into(),
                server: "test.local".into(),
                link: EventLink::Connected,
            };
            w.app.update(w.cx, |app, cx| {
                app.hear_core_for_test(ClientEvent::Account(online), cx);
            });
            w.cx.run_until_parked();
            w.rest();
            assert!(!w.shows("idle-canvas"));
            assert_eq!(asked(&mut w, 300), 0);
        }
    }

    #[gpui::test]
    fn the_idle_page_scrolls_to_its_last_line_only_where_the_window_is_too_low_for_it(
        cx: &mut gpui::TestAppContext,
    ) {
        for (height, scrolls) in [(500.0, false), (400.0, true)] {
            let mut w = open_sized(signed_out(), 800.0, height, cx);
            let page = w.bounds("idle-page").expect("the page");
            let tower = w.bounds("idle-tower").expect("the tower");
            assert!(tower.top() >= page.top() - px(3.0), "{height}");
            let line = w.bounds("idle-line").expect("the line");
            // So much of the line is empty under its words.
            let lowest = page.bottom() + px(3.0);
            assert_eq!(line.bottom() > lowest, scrolls, "{height}");
            w.cx.simulate_event(gpui::ScrollEvent {
                position: page.center(),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-1000.0))),
                ..Default::default()
            });
            w.cx.run_until_parked();
            let after = w.bounds("idle-line").expect("the line");
            assert!(after.bottom() <= lowest, "{height}");
            assert_eq!(after != line, scrolls, "{height}");
        }
    }

    #[gpui::test]
    fn a_click_on_a_server_connects_and_the_plus_adds_one(cx: &mut gpui::TestAppContext) {
        let mut w = open(with_two(), cx);
        w.click("bookmark-add");
        assert_eq!(
            w.model(|m| m.chat.server_dialog.as_ref().map(|d| d.form.clone())),
            Some(ServerForm::Register)
        );
        assert!(w.shows("server-dialog-invite"));
        w.click("dialog-cancel");
        assert!(w.model(|m| m.chat.server_dialog.is_none()));
        // The keyring has nothing here, so the password is asked for.
        w.click("bookmark-work");
        w.cx.run_until_parked();
        w.act(Action::Servers(ServerAction::PasswordRead {
            bookmark: "work".into(),
            password: None,
        }));
        assert!(w.shows("password-question"));
    }
}
