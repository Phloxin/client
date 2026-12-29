// A tab's menu: what the model offers for the tab on the canvas as large as it is now.

use gpui::{App, Pixels, Size, Window};
use pylon_activities_api::RoomId;
use pylon_call_api::ChannelId;
use pylon_client_state::{
    Action, ActivityAction, ClientModel, OpenMenu, TabAction,
    chat::layout::{Content, TabId, TabMenuItem},
};
use pylon_ui::{Icon, widgets::MenuEntry};

use super::{danger, item, menu_view};
use crate::views::connection::ViewApp;

struct Canvas(Size<Pixels>);

impl gpui::Global for Canvas {}

/// Notes the size of the canvas the panes share, on which a split must have room.
pub(crate) fn set_canvas(size: Size<Pixels>, cx: &mut App) {
    cx.set_global(Canvas(size));
}

menu_view!(
    /// The menu of a tab, `OpenMenu::Tab`.
    TabMenuView,
    entries,
    chosen
);

/// Every item there can be, with the id its entry goes by.
const ITEMS: [(TabMenuItem, &str); 9] = [
    (TabMenuItem::Pin, "pin"),
    (TabMenuItem::Unpin, "unpin"),
    (TabMenuItem::Close, "close"),
    (TabMenuItem::CloseOthers, "close-others"),
    (TabMenuItem::CloseToRight, "close-right"),
    (TabMenuItem::Reopen, "reopen"),
    (TabMenuItem::SplitRight, "split-right"),
    (TabMenuItem::SplitDown, "split-down"),
    (TabMenuItem::LeaveCall, "leave"),
];

const DETAILS: &str = "channel-details";
const POP_OUT: &str = "pop-out";
const DOCK_BACK: &str = "dock-back";
const END_ACTIVITY: &str = "end-activity";

/// The room whose tab this is, where we may end it for everyone.
fn room_to_end(m: &ClientModel, tab: TabId) -> Option<&RoomId> {
    let Content::Activity(room) = &m.chat.layout.tab(tab)?.content else {
        return None;
    };
    m.can_end_room(room).then_some(room)
}

/// The server channel whose details the menu of this tab offers: none on the tab of the details, and
/// none before the roles are here, with which comes what is set on it.
fn channel_of(m: &ClientModel, tab: TabId) -> Option<&ChannelId> {
    let tab = m.chat.layout.tab(tab)?;
    let (Content::Chat(channel) | Content::Streams(channel) | Content::Files(channel)) =
        &tab.content
    else {
        return None;
    };
    (m.knows_rights() && !m.is_dm_channel(channel)).then_some(channel)
}

fn entries(m: &ClientModel, open: &OpenMenu, cx: &App) -> Option<Vec<MenuEntry>> {
    let OpenMenu::Tab(tab) = open else {
        return None;
    };
    let canvas = cx
        .try_global::<Canvas>()
        .map_or_else(Size::default, |c| c.0);
    let direct = m.chat.layout.tab(*tab).is_some_and(|tab| {
        matches!(&tab.content, Content::Chat(channel) | Content::Streams(channel)
            if m.is_dm_channel(channel))
    });
    let mut entries = Vec::new();
    let is_streams = m
        .chat
        .layout
        .tab(*tab)
        .is_some_and(|tab| matches!(tab.content, Content::Streams(_)));
    if is_streams && m.in_call() {
        if m.ui.popped_out {
            entries.push(item(DOCK_BACK, "Dock Back", Icon::ArrowBackUp));
        } else {
            entries.push(item(POP_OUT, "Pop Out", Icon::ExternalLink));
        }
        entries.push(MenuEntry::Separator);
    }
    if channel_of(m, *tab).is_some() {
        entries.push(item(DETAILS, "Channel Details", Icon::InfoCircle));
        entries.push(MenuEntry::Separator);
    }
    for offered in m.tab_menu(*tab, canvas.width.into(), canvas.height.into()) {
        let id = ITEMS.iter().find(|(item, _)| *item == offered)?.1;
        if offered == TabMenuItem::LeaveCall {
            entries.push(MenuEntry::Separator);
        }
        entries.push(match offered {
            TabMenuItem::Pin => item(id, "Pin", Icon::Pin),
            TabMenuItem::Unpin => item(id, "Unpin", Icon::PinnedOff),
            TabMenuItem::Close => item(id, "Close", Icon::X),
            TabMenuItem::CloseOthers => item(id, "Close Others", Icon::SquareX),
            TabMenuItem::CloseToRight => item(id, "Close to the Right", Icon::ArrowBarToRight),
            TabMenuItem::Reopen => item(id, "Reopen Closed Tab", Icon::ArrowBackUp),
            TabMenuItem::SplitRight => item(id, "Split Right", Icon::LayoutColumns),
            TabMenuItem::SplitDown => item(id, "Split Down", Icon::LayoutRows),
            TabMenuItem::LeaveCall if direct => danger(id, "Leave call", Icon::PhoneOff),
            TabMenuItem::LeaveCall => danger(id, "Leave voice channel", Icon::DoorExit),
        });
    }
    if room_to_end(m, *tab).is_some() {
        entries.push(MenuEntry::Separator);
        entries.push(danger(END_ACTIVITY, "End activity", Icon::PlayerStop));
    }
    Some(entries)
}

fn chosen(id: &str, of: &OpenMenu, app: &ViewApp, _: &mut Window, cx: &mut App) {
    let OpenMenu::Tab(tab) = of else {
        return;
    };
    if id == POP_OUT {
        app.act(Action::PopOutStage, cx);
        return;
    }
    if id == DOCK_BACK {
        app.act(Action::DockStage, cx);
        return;
    }
    if id == END_ACTIVITY {
        if let Some(room) = app.read_model(cx, |m| room_to_end(m, *tab).cloned()) {
            app.act(Action::Activity(ActivityAction::AskEnd(room)), cx);
        }
        return;
    }
    if id == DETAILS {
        if let Some(channel) = app.read_model(cx, |m| channel_of(m, *tab).cloned()) {
            let details = Content::ChannelDetails(channel);
            app.act(Action::Tabs(TabAction::Open(details)), cx);
        }
        return;
    }
    if let Some((item, _)) = ITEMS.iter().find(|(_, item_id)| *item_id == id) {
        let (tab, item) = (*tab, *item);
        app.act(Action::Tabs(TabAction::Menu { tab, item }), cx);
    }
}
