// The menu of our picture, on our own profile: look at it, change it, take it away.
//
// Opened by the profile with `menus::open(&app, OpenMenu::Avatar, below the picture, cx)`; mounted
// over the panes. Without a picture a press on its place asks for a file at once, and this menu, when it
// is open all the same, offers only that.
//
// (The own row's menu in the sidebar sets and removes it too: `member_menu.rs`.)

use gpui::{App, Window};
use pylon_client_state::{Action, ClientModel, MeAction, OpenMenu};
use pylon_ui::{Icon, widgets::MenuEntry};

use super::{danger, item, menu_view};
use crate::views::{connection::ViewApp, profile::view_avatar};

const VIEW: &str = "avatar-view";
const CHANGE: &str = "avatar-change";
const REMOVE: &str = "avatar-remove";

menu_view!(
    /// The menu of our picture, `OpenMenu::Avatar`.
    AvatarMenuView,
    entries,
    chosen
);

fn entries(m: &ClientModel, open: &OpenMenu, _: &App) -> Option<Vec<MenuEntry>> {
    let me = m.self_id().filter(|_| *open == OpenMenu::Avatar)?;
    if m.core.directory.clients.get(me)?.avatar.is_none() {
        return Some(vec![item(CHANGE, "Set avatar", Icon::PhotoUp)]);
    }
    Some(vec![
        item(VIEW, "View avatar", Icon::ZoomIn),
        item(CHANGE, "Change avatar", Icon::PhotoUp),
        danger(REMOVE, "Remove avatar", Icon::Trash),
    ])
}

fn chosen(id: &str, _of: &OpenMenu, app: &ViewApp, window: &mut Window, cx: &mut App) {
    match id {
        VIEW => view_avatar(window, cx),
        CHANGE => app.pick_avatar(cx),
        REMOVE => app.act(Action::Me(MeAction::SetAvatar(None)), cx),
        _ => {}
    }
}
