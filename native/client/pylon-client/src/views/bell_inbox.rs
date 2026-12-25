// The panels of the bell and of the inbox, under their buttons in the header: the connection's
// notices, and one alert for each unread direct chat, both the newest first.
//
// Mounted by the window's root over the panes; open while the model's menu is `OpenMenu::Bell` or
// `OpenMenu::Inbox`. The buttons, their badges and the toasts beside them are the header's
// (`header.rs`), which notes where the buttons are in `HeaderButtons`.
//
// A click on an entry that leads somewhere is `DeskAction::OpenNotice` or `OpenAlert`, which close
// the panel; "Clear all" is `ClearBell` or `ClearInbox`.

use gpui::{
    AnyElement, Context, FocusHandle, FontWeight, ScrollHandle, SharedString, Window, div,
    prelude::*, px,
};
use pylon_client_state::{Action, Changed, ClientModel, DeskAction, OpenMenu};
use pylon_ui::{Icon, emoji_text, theme, widgets::Scrollbar};

use crate::views::{
    connection::ViewApp,
    parts::{BoundsSlot, focus_on_open, panel_under},
};

/// The width of both panels.
const PANEL_WIDTH: f32 = 300.0;
/// The most the list under the title takes: the panel's own limit less the title.
const LIST_HEIGHT: f32 = 320.0;

/// Where the header's two buttons are.
#[derive(Clone, Default)]
pub(crate) struct HeaderButtons {
    pub bell: BoundsSlot,
    pub inbox: BoundsSlot,
}

/// An entry of either panel.
struct Entry {
    id: u64,
    text: SharedString,
    time: String,
    /// What a click does; `None` where the entry leads nowhere.
    click: Option<DeskAction>,
}

/// What the open panel shows.
struct Shown {
    id: &'static str,
    title: &'static str,
    empty: &'static str,
    clear: DeskAction,
    entries: Vec<Entry>,
}

fn shown(m: &ClientModel) -> Option<Shown> {
    match m.ui.open_menu {
        Some(OpenMenu::Bell) => Some(Shown {
            id: "bell-panel",
            title: "Notifications",
            empty: "Nothing yet",
            clear: DeskAction::ClearBell,
            entries: m
                .chat
                .bell
                .entries()
                .iter()
                .map(|notice| Entry {
                    id: notice.id,
                    text: notice.text.clone().into(),
                    time: m.clock_text(notice.at_ms),
                    click: notice
                        .channel
                        .as_ref()
                        .map(|_| DeskAction::OpenNotice(notice.id)),
                })
                .collect(),
        }),
        Some(OpenMenu::Inbox) => Some(Shown {
            id: "inbox-panel",
            title: "Inbox",
            empty: "No new messages",
            clear: DeskAction::ClearInbox,
            entries: m
                .chat
                .inbox
                .alerts()
                .iter()
                .map(|alert| Entry {
                    id: alert.id,
                    text: alert.text.clone().into(),
                    time: m.clock_text(alert.at_ms),
                    click: Some(DeskAction::OpenAlert(alert.id)),
                })
                .collect(),
        }),
        _ => None,
    }
}

pub struct BellInboxView {
    app: ViewApp,
    buttons: HeaderButtons,
    focus: FocusHandle,
    was_open: bool,
    scroll: ScrollHandle,
}

impl BellInboxView {
    pub(crate) fn new(app: ViewApp, buttons: HeaderButtons, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::INBOX | Changed::OVERLAY) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            buttons,
            focus: cx.focus_handle(),
            was_open: false,
            scroll: ScrollHandle::new(),
        }
    }

    fn render_title(&self, shown: &Shown) -> impl IntoElement + use<> {
        let clear = (!shown.entries.is_empty()).then(|| {
            let (app, clear) = (self.app.clone(), shown.clear.clone());
            div()
                .id("panel-clear")
                .debug_selector(|| "panel-clear".to_owned())
                .group("panel-clear")
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(theme::RADIUS_SM))
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(theme::TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_muted())
                .cursor_pointer()
                .hover(|s| s.bg(theme::danger_tint()).text_color(theme::danger()))
                .on_click(move |_, _, cx| app.act(Action::Desk(clear.clone()), cx))
                .child(
                    Icon::Trash
                        .render(px(14.0), theme::text_muted())
                        .group_hover("panel-clear", |s| s.text_color(theme::danger())),
                )
                .child("Clear all")
        });
        div()
            .flex_none()
            // As high with "Clear all" as without.
            .h(px(40.0))
            .pl(px(12.0))
            .pr(px(8.0))
            .border_b_1()
            .border_color(theme::border())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .text_size(px(theme::TEXT_SM))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(shown.title)
            .children(clear)
    }

    fn render_entry(&self, entry: Entry, last: bool) -> AnyElement {
        let id = entry.id;
        let row = div()
            .id(("panel-entry", id))
            .debug_selector(move || format!("panel-entry-{id}"))
            .w_full()
            .px(px(12.0))
            .py(px(9.0))
            .when(!last, |el| el.border_b_1().border_color(theme::border()))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(theme::TEXT_SM))
                    .line_height(px(17.0))
                    .text_color(theme::text())
                    .child(emoji_text(entry.text)),
            )
            .child(
                div()
                    .text_size(px(theme::TEXT_XS))
                    .line_height(px(15.0))
                    .font_features(theme::tabular_nums())
                    .text_color(theme::text_muted())
                    .child(entry.time),
            );
        match entry.click {
            Some(click) => {
                let app = self.app.clone();
                row.cursor_pointer()
                    .hover(|s| s.bg(theme::well()))
                    .on_click(move |_, _, cx| app.act(Action::Desk(click.clone()), cx))
                    .into_any_element()
            }
            None => row.into_any_element(),
        }
    }
}

impl Render for BellInboxView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.app.read_model(cx, shown);
        if focus_on_open(&mut self.was_open, shown.is_some(), &self.focus, window, cx) {
            self.scroll = ScrollHandle::new();
        }
        let Some(shown) = shown else {
            return div().into_any_element();
        };
        let id = shown.id;
        let under = match id {
            "bell-panel" => self.buttons.bell.get(),
            _ => self.buttons.inbox.get(),
        };
        let title = self.render_title(&shown);
        let count = shown.entries.len();
        let body = if count == 0 {
            div()
                .debug_selector(|| "panel-empty".to_owned())
                .px(px(12.0))
                .py(px(18.0))
                .text_center()
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_muted())
                .child(shown.empty)
                .into_any_element()
        } else {
            let entries = shown.entries.into_iter().enumerate();
            let list = div()
                .id("panel-list")
                .debug_selector(|| "panel-list".to_owned())
                .w_full()
                .max_h(px(LIST_HEIGHT))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .children(entries.map(|(at, entry)| self.render_entry(entry, at + 1 == count)));
            div()
                .relative()
                .w_full()
                .child(list)
                .child(Scrollbar::new("panel-scrollbar", self.scroll.clone()).always_visible(true))
                .into_any_element()
        };
        let content = div().flex().flex_col().child(title).child(body);
        panel_under(id, under, PANEL_WIDTH, &self.focus, &self.app, content)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use gpui::{MouseButton, TestAppContext, point, px};
    use pylon_chat_api::{ChatEvent, Message, MessageKind};
    use pylon_client_state::{ClientModel, HostChange, OpenMenu, TimeZone};

    use crate::views::test_window::{
        ANA, DM_MIA, GAMES, GENERAL, GROUP, ME, MIA, chat, connected, open,
    };

    const NOW: u64 = 1_700_000_000_000;

    fn arrives(model: &mut ClientModel, id: u64, channel: u64, author: u64, content: &str) {
        let message = Message {
            id: id.into(),
            channel_id: channel.into(),
            author_id: author.into(),
            kind: MessageKind::Default,
            content: content.to_owned(),
            timestamp_ms: NOW,
            edited_timestamp_ms: None,
            mentions: if content.contains("<@1>") {
                vec![ME.into()]
            } else {
                Vec::new()
            },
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
        };
        let _ = model.chat_event(1, ChatEvent::MessageCreated(message), Instant::now());
    }

    fn joins(model: &mut ClientModel, id: u64, name: &str) {
        let event = ChatEvent::NewUserJoined {
            client: id.into(),
            name: name.to_owned(),
            at_unix_ms: NOW,
        };
        let _ = model.chat_event(1, event, Instant::now());
    }

    #[gpui::test]
    fn the_bell_lists_its_notices_the_newest_on_top_and_clears_them(cx: &mut TestAppContext) {
        let mut model = connected();
        joins(&mut model, 50, "rook");
        arrives(&mut model, 900, GAMES, MIA, "<@1> are you there?");
        let ids: Vec<u64> = model.chat.bell.entries().iter().map(|n| n.id).collect();
        assert_eq!(ids.len(), 2);
        let mut w = open(model, cx);
        w.click("header-bell");
        assert!(w.shows("bell-panel"));
        let [mention, joined] = [ids[0], ids[1]].map(|id| format!("panel-entry-{id}"));
        let (top, below) = (w.bounds(&mention).unwrap(), w.bounds(&joined).unwrap());
        assert!(top.bottom() <= below.top());

        // Somebody new leads nowhere: the panel stays.
        w.click(&joined);
        assert!(w.shows("bell-panel"));

        w.click("panel-clear");
        assert!(w.model(|m| m.chat.bell.entries().is_empty()));
        assert!(w.shows("panel-empty") && !w.shows("panel-clear"));
    }

    #[gpui::test]
    fn a_mention_in_the_bell_opens_its_channel_and_closes_the_panel(cx: &mut TestAppContext) {
        let mut model = connected();
        arrives(&mut model, 900, GAMES, MIA, "<@1> are you there?");
        let id = model.chat.bell.entries()[0].id;
        let mut w = open(model, cx);
        w.click("header-bell");
        w.click(&format!("panel-entry-{id}"));
        assert!(!w.shows("bell-panel"));
        assert!(w.fronts().contains(&chat(GAMES)));
    }

    #[gpui::test]
    fn the_inbox_has_one_alert_for_each_direct_chat_and_a_click_opens_it(cx: &mut TestAppContext) {
        let mut model = connected();
        arrives(&mut model, 900, DM_MIA, MIA, "one");
        arrives(&mut model, 901, GROUP, ANA, "two");
        arrives(&mut model, 902, DM_MIA, MIA, "three");
        arrives(&mut model, 903, GENERAL, MIA, "not a direct chat");
        let alerts: Vec<u64> = model.chat.inbox.alerts().iter().map(|a| a.id).collect();
        assert_eq!(alerts.len(), 2);
        let mut w = open(model, cx);
        w.click("header-inbox");
        let [mia, group] = [alerts[0], alerts[1]].map(|id| format!("panel-entry-{id}"));
        assert!(w.bounds(&mia).unwrap().bottom() <= w.bounds(&group).unwrap().top());
        w.click(&mia);
        assert!(!w.shows("inbox-panel"));
        assert!(w.fronts().contains(&chat(DM_MIA)));

        w.click("header-inbox");
        w.click("panel-clear");
        assert!(w.model(|m| m.chat.inbox.alerts().is_empty()));
        assert!(w.shows("panel-empty"));
    }

    #[gpui::test]
    fn a_panel_closes_by_escape_and_by_a_press_beside_it(cx: &mut TestAppContext) {
        let mut w = open(connected(), cx);
        w.click("header-bell");
        assert!(w.shows("bell-panel") && w.shows("panel-empty"));
        w.keys("escape");
        assert!(!w.shows("bell-panel"));
        w.click("header-inbox");
        assert!(w.shows("inbox-panel"));
        w.click_at(point(px(900.0), px(600.0)), MouseButton::Left, 1);
        assert!(!w.shows("inbox-panel"));
        assert_eq!(w.model(|m| m.ui.open_menu.clone()), None::<OpenMenu>);
    }

    #[test]
    fn times_are_written_in_the_zone_and_with_the_hours_of_the_model() {
        let mut model = connected();
        // 22:13:20 in UTC.
        assert_eq!(model.clock_text(NOW), "22:13");
        let _ = model.host(HostChange::TwelveHour(true), Instant::now());
        assert_eq!(model.clock_text(NOW), "10:13 PM");
        let two_hours = 2 * 3_600_000;
        assert_eq!(model.clock_text(NOW + two_hours), "12:13 AM");
        assert_eq!(model.clock_text(NOW + 7 * two_hours), "12:13 PM");
        let east = TimeZone::posix("XYZ-3").unwrap();
        let _ = model.host(HostChange::Zone(east), Instant::now());
        assert_eq!(model.clock_text(NOW), "1:13 AM");
    }

    #[gpui::test]
    fn what_a_panel_lists_comes_down_and_is_there_to_be_clicked(cx: &mut TestAppContext) {
        crate::views::sidebar::moving::tests::motion(|_| {}, cx);
        let mut model = connected();
        arrives(&mut model, 900, GAMES, MIA, "<@1> are you there?");
        let entry = format!("panel-entry-{}", model.chat.bell.entries()[0].id);
        let mut w = open(model, cx);
        w.rest();
        w.click("header-bell");
        let first = w.top_of(&entry);
        w.rest();
        assert_eq!(w.top_of(&entry) - first, 4.0);
        w.click("window-header");
        assert!(!w.shows("bell-panel"));
        w.click("header-bell");
        w.click(&entry);
        assert!(!w.shows("bell-panel"));
    }
}
