// The strip at the top of the window: the bell and the inbox with their badges and toasts, the
// title, and where the compositor draws no frame the window's own buttons.

use std::time::{Duration, Instant};

use gpui::{
    Anchor, App, Context, Decorations, FontWeight, MouseButton, MouseDownEvent, SharedString,
    Transformation, Window, anchored, deferred, div, point, prelude::*, px, radians,
};
use pylon_client_state::{Action, Changed, OpenMenu};
use pylon_ui::{
    Icon, emoji_text,
    motion::{EASE, Moves, SIDE_TOAST, appears, moves},
    theme,
    widgets::{Badge, BadgePlace, PylonTooltipExt},
};

use crate::views::{
    bell_inbox::HeaderButtons,
    connection::ViewApp,
    parts::{BoundsSlot, measure},
};

/// Height in logical pixels of the strip.
pub const HEADER_HEIGHT: f32 = 32.0;

const BUTTON_WIDTH: f32 = 40.0;
const BUTTON_HEIGHT: f32 = 30.0;
/// The room of three window buttons. The left side keeps as much, so that the title is centred.
const SIDE_WIDTH: f32 = 132.0;
const TOAST_MAX_WIDTH: f32 = 320.0;

const ICON_SIZE: f32 = 16.0;

/// How long the bell rings, and how far it is turned at which part of that time.
const RINGS: Duration = Duration::from_millis(500);
const RING: [(f32, f32); 7] = [
    (0.0, 0.0),
    (0.15, 14.0),
    (0.30, -12.0),
    (0.45, 9.0),
    (0.60, -6.0),
    (0.75, 3.0),
    (1.0, 0.0),
];

/// The bell when `t` of its ringing is over: it hangs from its top, and each swing is eased by
/// itself.
fn rung(t: f32) -> Transformation {
    let swing = RING.windows(2).find(|two| t < two[1].0);
    let turn = swing.map_or(0.0, |two| {
        let ((since, from), (until, to)) = (two[0], two[1]);
        from + (to - from) * EASE.at((t - since) / (until - since))
    });
    let turn = turn.to_radians();
    // It is turned around its middle, which then goes where hanging from the top takes it.
    let half = ICON_SIZE / 2.0;
    let middle = point(px(-turn.sin() * half), px((turn.cos() - 1.0) * half));
    Transformation::rotate(radians(turn)).with_translation(middle)
}

/// What the bell rings for: news that also shows beside it, so none in Do Not Disturb, and its own
/// list being opened.
#[derive(Default)]
struct Ringing {
    news: Option<u64>,
    open: bool,
    since: Option<gpui::Instant>,
}

impl Ringing {
    /// How far it is through its ringing, if it rings.
    fn take(&mut self, news: Option<u64>, open: bool, cx: &App) -> Option<f32> {
        let now = cx.background_executor().now();
        let new = news.is_some() && news != self.news;
        if new || (open && !self.open) {
            self.since = Some(now);
        }
        self.news = news.or(self.news);
        self.open = open;
        let gone = now.saturating_duration_since(self.since?);
        if gone >= RINGS || !moves(Moves::Always, cx) {
            self.since = None;
            return None;
        }
        Some(gone.as_secs_f32() / RINGS.as_secs_f32())
    }
}

type OnClose = std::rc::Rc<dyn Fn(&mut Window, &mut gpui::App)>;

/// A button of the strip that opens a list, and how many of its entries are unread.
struct ListButton {
    id: &'static str,
    icon: Icon,
    tooltip: &'static str,
    unread: u32,
    menu: OpenMenu,
    open: bool,
    /// How far it is through its ringing.
    rings: Option<f32>,
}

pub struct HeaderView {
    app: ViewApp,
    buttons: HeaderButtons,
    /// Closes the window as its own close button does.
    close: OnClose,
    ringing: Ringing,
}

impl HeaderView {
    pub(crate) fn new(
        app: ViewApp,
        buttons: HeaderButtons,
        close: impl Fn(&mut Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            let shown = Changed::INBOX
                | Changed::DESKTOP
                | Changed::OVERLAY
                | Changed::SIGN_IN
                | Changed::BOOKMARKS;
            if changed.intersects(shown) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            buttons,
            close: std::rc::Rc::new(close),
            ringing: Ringing::default(),
        }
    }

    fn list_button(&self, button: ListButton, bounds: &BoundsSlot) -> impl IntoElement + use<> {
        let ListButton {
            id,
            icon,
            tooltip,
            unread,
            menu,
            open,
            rings,
        } = button;
        let app = self.app.clone();
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .group(id)
            .relative()
            .w(px(BUTTON_WIDTH))
            .h(px(BUTTON_HEIGHT))
            .flex_none()
            .rounded(px(theme::RADIUS_MD))
            .flex()
            .items_center()
            .justify_center()
            .when(open, |el| el.bg(theme::surface()))
            .hover(|s| s.bg(theme::surface()))
            .when(!open, |el| el.pylon_tooltip(tooltip))
            .child(measure(bounds))
            .child(
                icon.render(
                    px(ICON_SIZE),
                    if open { theme::text() } else { theme::text_3() },
                )
                .group_hover(id, |s| s.text_color(theme::text()))
                .when_some(rings, |icon, at| icon.with_transformation(rung(at))),
            )
            .when(unread > 0, |el| {
                // Over the whole button, so that the pill keeps its corner.
                el.child(
                    div()
                        .debug_selector(move || format!("{id}-pill"))
                        .absolute()
                        .inset_0()
                        .child(Badge::mention(unread, BadgePlace::Header)),
                )
            })
            // A press while it is open lands on the panel's backdrop, which closes it.
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                app.act(Action::OpenMenu(menu.clone()), cx);
            })
    }

    fn toast((id, text): (u64, String), beside: &BoundsSlot, of: &str) -> impl IntoElement + use<> {
        let toast = div()
            .debug_selector(|| "header-toast".to_string())
            .max_w(px(TOAST_MAX_WIDTH))
            .px(px(12.0))
            .py(px(5.0))
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::well())
            .border_1()
            .border_color(theme::hairline())
            .shadow(theme::shadow_2())
            .text_size(px(theme::TEXT_SM))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::text())
            .truncate()
            .child(emoji_text(text));
        let id = SharedString::from(format!("{of}-toast-{id}"));
        let toast = appears(toast, id, SIDE_TOAST, Moves::Overlays);
        deferred(
            anchored()
                .anchor(Anchor::TopLeft)
                .attach(beside.get(), Anchor::TopRight)
                .offset(point(px(7.0), px(2.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(toast),
        )
        .with_priority(15)
    }

    fn window_button(
        id: &'static str,
        icon: Icon,
        size: f32,
        closes: bool,
        click: impl Fn(&mut Window, &mut gpui::App) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .debug_selector(move || id.to_string())
            .group(id)
            .w(px(BUTTON_WIDTH))
            .h(px(BUTTON_HEIGHT))
            .flex_none()
            .rounded(px(theme::RADIUS_MD))
            .flex()
            .items_center()
            .justify_center()
            .hover(move |s| {
                s.bg(if closes {
                    theme::danger()
                } else {
                    theme::surface()
                })
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| click(window, cx))
            .child(
                icon.render(px(size), theme::text_3())
                    .group_hover(id, |s| s.text_color(theme::text())),
            )
    }
}

impl Render for HeaderView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let (title, online, bell, inbox, bell_open, inbox_open, bell_toast, inbox_toast) =
            self.app.read_model(cx, |m| {
                (
                    m.window_title(),
                    m.server_host().is_some(),
                    m.chat.bell.unread(),
                    m.chat.inbox.unread(),
                    m.ui.open_menu == Some(OpenMenu::Bell),
                    m.ui.open_menu == Some(OpenMenu::Inbox),
                    m.bell_toast(now)
                        .map(|notice| (notice.id, notice.text.clone())),
                    m.inbox_toast(now)
                        .map(|alert| (alert.id, alert.text.clone())),
                )
            });
        let news = bell_toast.as_ref().map(|(id, _)| *id);
        let rings = self.ringing.take(news, bell_open, cx);
        if rings.is_some() {
            window.request_animation_frame();
        }
        // The compositor draws no frame: the strip is what the window is held by.
        let own_frame = matches!(window.window_decorations(), Decorations::Client { .. })
            && !window.is_fullscreen();
        let maximized = window.is_maximized();
        let close = self.close.clone();

        let left = div()
            .flex_none()
            .w(px(SIDE_WIDTH))
            .pl(px(6.0))
            .flex()
            .items_center()
            .gap(px(2.0))
            .when(online, |el| {
                el.child(self.list_button(
                    ListButton {
                        id: "header-bell",
                        icon: Icon::Bell,
                        tooltip: "Notifications",
                        unread: bell,
                        menu: OpenMenu::Bell,
                        open: bell_open,
                        rings,
                    },
                    &self.buttons.bell,
                ))
                .child(self.list_button(
                    ListButton {
                        id: "header-inbox",
                        icon: Icon::Inbox,
                        tooltip: "Direct Messages",
                        unread: inbox,
                        menu: OpenMenu::Inbox,
                        open: inbox_open,
                        rings: None,
                    },
                    &self.buttons.inbox,
                ))
            })
            .children(bell_toast.map(|text| Self::toast(text, &self.buttons.bell, "bell")))
            .children(inbox_toast.map(|text| Self::toast(text, &self.buttons.inbox, "inbox")));

        let right = div()
            .flex_none()
            .w(px(SIDE_WIDTH))
            .pr(px(6.0))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(2.0))
            .when(own_frame, |el| {
                el.child(Self::window_button(
                    "titlebar-minimize",
                    Icon::Minus,
                    16.0,
                    false,
                    |window, _| window.minimize_window(),
                ))
                .child(Self::window_button(
                    "titlebar-maximize",
                    if maximized { Icon::Copy } else { Icon::Square },
                    14.0,
                    false,
                    |window, _| window.zoom_window(),
                ))
                .child(Self::window_button(
                    "titlebar-close",
                    Icon::X,
                    16.0,
                    true,
                    move |window, cx| close(window, cx),
                ))
            });

        div()
            .id("window-header")
            .debug_selector(|| "window-header".to_string())
            .h(px(HEADER_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .items_center()
            .bg(theme::ground(theme::Ground::Window))
            .when(own_frame, |el| {
                el.on_mouse_down(MouseButton::Left, |event: &MouseDownEvent, window, _| {
                    if event.click_count >= 2 {
                        window.zoom_window();
                    } else {
                        window.start_window_move();
                    }
                })
            })
            .child(left)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px(px(theme::SPACE_2))
                    .text_center()
                    .text_size(px(theme::TEXT_SM))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_3())
                    .truncate()
                    .child(emoji_text(title)),
            )
            .child(right)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use gpui::TestAppContext;
    use pylon_chat_api::{ChatEvent, Message, MessageKind};

    use crate::views::test_window::{DM_MIA, MIA, connected, open};

    fn from_mia(id: u64) -> Message {
        Message {
            id: id.into(),
            channel_id: DM_MIA.into(),
            author_id: MIA.into(),
            kind: MessageKind::Default,
            content: "hello".to_owned(),
            timestamp_ms: 1_700_000_000_000,
            edited_timestamp_ms: None,
            mentions: Vec::new(),
            mention_everyone: false,
            attachments: Vec::new(),
            embeds: Vec::new(),
            poll: None,
            other_interactable: false,
            reactions: Vec::new(),
            reply: None,
            call_duration_ms: None,
            activity: None,
            label: None,
            missed_call: false,
        }
    }

    #[gpui::test]
    fn the_pill_on_the_inbox_goes_when_its_message_is_read_elsewhere(cx: &mut TestAppContext) {
        let mut model = connected();
        let arrived = ChatEvent::MessageCreated(from_mia(900));
        let _ = model.chat_event(1, arrived, Instant::now());
        let mut w = open(model, cx);
        assert!(w.shows("header-inbox-pill"));
        let read = ChatEvent::ReadStateUpdated {
            channel: DM_MIA.into(),
            last_acknowledged_message_id: Some(900.into()),
        };
        w.app.update(w.cx, |app, cx| app.hear_for_test(read, cx));
        w.cx.run_until_parked();
        assert!(!w.shows("header-inbox-pill"));
        assert!(!w.shows("header-bell-pill"));
    }

    #[test]
    fn the_bell_hangs_from_its_top_while_it_rings() {
        assert_eq!(super::rung(0.0), gpui::Transformation::default());
        let most = |t| {
            let expected = gpui::radians(14.0_f32.to_radians());
            let half = super::ICON_SIZE / 2.0;
            // Where its top is taken to, which has to be where it was.
            let (sin, cos) = expected.0.sin_cos();
            let top = gpui::point(gpui::px(half * sin), gpui::px(-half * cos));
            let hung = gpui::point(-top.x, gpui::px(-half) - top.y);
            (
                super::rung(t),
                gpui::Transformation::rotate(expected).with_translation(hung),
            )
        };
        let (drawn, expected) = most(0.15);
        assert_eq!(format!("{drawn:?}"), format!("{expected:?}"));
    }

    #[gpui::test]
    fn the_bell_rings_for_news_and_when_it_is_opened_and_then_hangs_still(cx: &mut TestAppContext) {
        use pylon_ui::motion::{MotionSwitches, set_motion};
        use std::time::Duration;
        cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
        let mut bell = super::Ringing::default();
        let mut later = |news, open, ms, cx: &mut TestAppContext| {
            cx.executor().advance_clock(Duration::from_millis(ms));
            cx.update(|cx| bell.take(news, open, cx))
        };
        assert_eq!(later(None, false, 0, cx), None);
        assert_eq!(later(Some(1), false, 0, cx), Some(0.0));
        assert_eq!(later(Some(1), false, 250, cx), Some(0.5));
        // More news begins it anew; that they are shown no more does nothing.
        assert_eq!(later(Some(2), false, 0, cx), Some(0.0));
        assert_eq!(later(None, false, 499, cx), Some(0.998));
        assert_eq!(later(None, false, 1, cx), None);
        assert_eq!(later(None, true, 1000, cx), Some(0.0));
        assert_eq!(later(None, true, 500, cx), None);
        assert_eq!(later(None, false, 16, cx), None);
        cx.update(|cx| {
            let switches = MotionSwitches {
                enabled: false,
                ..MotionSwitches::ALL_ON
            };
            set_motion(switches, cx);
        });
        assert_eq!(later(Some(3), true, 16, cx), None);
    }

    #[gpui::test]
    fn a_toast_comes_out_of_its_button(cx: &mut TestAppContext) {
        for on in [true, false] {
            crate::views::sidebar::moving::tests::motion(|switches| switches.overlays = on, cx);
            let mut w = open(connected(), cx);
            w.rest();
            let arrived = ChatEvent::MessageCreated(from_mia(900));
            w.app.update(w.cx, |app, cx| app.hear_for_test(arrived, cx));
            w.cx.run_until_parked();
            let first = w.bounds("header-toast").expect("a toast").left();
            assert_eq!(w.frame(100), on);
            w.frame(600);
            let there = w.bounds("header-toast").expect("a toast").left();
            assert_eq!(f32::from(there - first), if on { 12.0 } else { 0.0 });
            assert!(!w.frame(16));
        }
    }
}
