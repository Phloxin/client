// The menu of our status, under the status on our own profile: Online, Away, Do Not Disturb and
// Invisible, each with its dot in its colour (a bar in it for Do Not Disturb, a ring for
// Invisible), and a tick at the one we have.
//
// Opened by the profile with `menus::open_at(&app, OpenMenu::Status, MenuAnchor::Target(bounds of
// the status), cx)`; mounted over the panes. Each item sends `MeAction::SetStatus`.
//
// (The own row's menu in the sidebar has the same four: `member_menu.rs`.)

use gpui::{App, Context, IntoElement, Render, Window};
use pylon_call_api::Presence;
use pylon_chat_api::PresenceKind;
use pylon_client_state::{Action, Changed, MeAction, OpenMenu, chat::desk::status_label};
use pylon_ui::widgets::MenuEntry;

use super::{FollowedMenu, item};
use crate::views::{
    connection::ViewApp,
    member_menu::{status_color, status_icon},
};

const STATUSES: [(PresenceKind, Presence, &str); 4] = [
    (PresenceKind::Online, Presence::Online, "own-status-online"),
    (PresenceKind::Away, Presence::Away, "own-status-away"),
    (
        PresenceKind::DoNotDisturb,
        Presence::DoNotDisturb,
        "own-status-dnd",
    ),
    (
        PresenceKind::Offline,
        Presence::Offline,
        "own-status-invisible",
    ),
];

/// The menu of our status, `OpenMenu::Status`.
pub struct StatusMenuView {
    app: ViewApp,
    menu: FollowedMenu,
}

impl StatusMenuView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::OVERLAY | Changed::PROFILE) {
                cx.notify();
            }
        })
        .detach();
        let menu = FollowedMenu::new(&app, chosen, cx);
        Self { app, menu }
    }
}

/// The four statuses, with a tick at `ours`.
fn entries(ours: Presence) -> Vec<MenuEntry> {
    STATUSES
        .iter()
        .map(|&(_, presence, id)| {
            let mut entry = item(id, status_label(presence, true), status_icon(presence));
            if let MenuEntry::Item { checked, .. } = &mut entry {
                *checked = Some(presence == ours);
            }
            entry.icon_color(status_color(presence))
        })
        .collect()
}

fn chosen(id: &str, _: &OpenMenu, app: &ViewApp, _: &mut Window, cx: &mut App) {
    if let Some(&(status, ..)) = STATUSES.iter().find(|status| status.2 == id) {
        app.act(Action::Me(MeAction::SetStatus(status)), cx);
    }
}

impl Render for StatusMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wanted = self.app.read_model(cx, |m| {
            let me = m
                .self_id()
                .filter(|_| m.ui.open_menu == Some(OpenMenu::Status))?;
            let ours = m.core.directory.clients.get(me)?.presence;
            Some((OpenMenu::Status, entries(ours)))
        });
        self.menu.follow(wanted, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use pylon_ui::Icon;

    use super::*;

    #[test]
    fn do_not_disturb_has_a_bar_in_its_dot_and_invisible_is_a_ring() {
        let drawn: Vec<Icon> = entries(Presence::Online)
            .iter()
            .filter_map(|entry| {
                let MenuEntry::Colored { item, .. } = entry else {
                    return None;
                };
                match item.as_ref() {
                    MenuEntry::Item { icon, .. } => *icon,
                    _ => None,
                }
            })
            .collect();
        let expected = [
            Icon::StatusDot,
            Icon::StatusDot,
            Icon::StatusDnd,
            Icon::StatusInvisible,
        ];
        assert_eq!(drawn, expected);
    }
}
