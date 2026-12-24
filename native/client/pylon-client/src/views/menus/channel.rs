// A channel row's menu: its details, its files, and with the right to manage channels a new one under
// it and deleting it.

use gpui::{App, Window};
use pylon_client_state::{
    Action, AdminAction, ClientModel, OpenMenu, TabAction, chat::layout::Content,
};
use pylon_ui::{Icon, widgets::MenuEntry};

use super::{danger, item, menu_view};
use crate::views::connection::ViewApp;

menu_view!(
    /// The menu of a channel's row, `OpenMenu::Channel`.
    ChannelMenuView,
    entries,
    chosen
);

fn entries(m: &ClientModel, open: &OpenMenu, _: &App) -> Option<Vec<MenuEntry>> {
    let OpenMenu::Channel(channel) = open else {
        return None;
    };
    let mut entries = Vec::new();
    // What its administrators set comes with the roles.
    if m.knows_rights() {
        entries.push(item("details", "Channel Details", Icon::InfoCircle));
    }
    entries.push(item("files", "Files", Icon::Files));
    if m.can_manage_channels() {
        entries.push(item("add-channel", "Add Channel", Icon::Plus));
    }
    if m.can_edit_channel(channel) {
        entries.push(danger("delete-channel", "Delete Channel", Icon::Trash));
    }
    Some(entries)
}

fn chosen(id: &str, of: &OpenMenu, app: &ViewApp, _: &mut Window, cx: &mut App) {
    let OpenMenu::Channel(channel) = of else {
        return;
    };
    let channel = channel.clone();
    let action = match id {
        "details" => Action::Tabs(TabAction::Open(Content::ChannelDetails(channel))),
        "files" => Action::Tabs(TabAction::OpenFiles(channel)),
        "add-channel" => Action::Admin(AdminAction::OpenAddChannel {
            after: Some(channel),
        }),
        "delete-channel" => Action::Admin(AdminAction::AskDeleteChannel(channel)),
        _ => return,
    };
    app.act(action, cx);
}
