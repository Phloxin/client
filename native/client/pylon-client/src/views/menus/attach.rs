// The menu of the composer's "+".
//
// Opened by the composer with `attach::open(&app, channel, bounds of the button, cx)`; mounted
// over the panes. It stands above the button: under it the window ends.
//
// Its items and what they do:
// - Attach File: `app.pick_files(channel)`, the system's file dialog, which ends in
//   `ChatAction::Attach { channel, files }`
// - Poll, or Edit poll while one waits: `PollAction::Open(channel)`. Not on a server without polls.
// - Activities: the rooms open in the channel, `ActivityAction::Join(room)`, and what can be started in
//   it, `ActivityAction::Open { channel, activity_id }`
//
// A poll is sent without files and files without a poll: each turns the other's item off, which then
// says why.

use gpui::{App, Bounds, Pixels, Window};
use pylon_activities_api::{ActivityCatalogItem, RoomId};
use pylon_call_api::ChannelId;
use pylon_client_state::{
    Action, ActivityAction, ClientModel, OpenMenu, PollAccess, PollAction, activities::MenuRoom,
};
use pylon_ui::{Icon, widgets::MenuEntry};

use super::{item, menu_view, open_above};
use crate::views::{activity_card::activity_icon, connection::ViewApp};

const ATTACH_FILE: &str = "attach-file";
const POLL: &str = "poll";
const ACTIVITIES: &str = "activities";
/// Before a room's id, and before that of an activity.
const ROOM: &str = "join-room-";
const START: &str = "start-activity-";

menu_view!(
    /// The menu of the composer's "+", `OpenMenu::Attach`.
    AttachMenuView,
    entries,
    chosen
);

/// Opens the menu above `button`.
pub(crate) fn open(app: &ViewApp, channel: ChannelId, button: Bounds<Pixels>, cx: &mut App) {
    open_above(app, OpenMenu::Attach(channel), button, cx);
}

fn entries(m: &ClientModel, open: &OpenMenu, _: &App) -> Option<Vec<MenuEntry>> {
    let OpenMenu::Attach(channel) = open else {
        return None;
    };
    if !m.can_write_in(channel) {
        return None;
    }
    let attach = item(ATTACH_FILE, "Attach File", Icon::Paperclip);
    let mut entries = vec![attach.off_because(m.attach_blocked(channel))];
    if m.poll_access(channel) != PollAccess::Unsupported {
        let waiting = m.polls.waiting(channel);
        let label = if waiting.is_some() {
            "Edit poll"
        } else {
            "Poll"
        };
        // One that is on its way can no longer change.
        let fixed = waiting.is_some_and(|poll| poll.is_sending());
        let poll = off_when(fixed, item(POLL, label, Icon::AlignLeft2));
        entries.push(poll.off_because(m.poll_blocked(channel)));
    }
    entries.push(activities(m, channel));
    Some(entries)
}

/// What is played in the channel, and what can be.
pub(crate) fn activities(m: &ClientModel, channel: &ChannelId) -> MenuEntry {
    let menu = m.activity_menu(channel);
    let mut items = Vec::new();
    if !menu.rooms.is_empty() {
        items.push(MenuEntry::Heading("In this channel".into()));
        items.extend(menu.rooms.iter().map(|room| room_item(m, room)));
        items.push(MenuEntry::Separator);
    }
    items.push(MenuEntry::Heading("Start an activity".into()));
    if menu.start.is_empty() {
        if let Some(why) = menu.start_disabled {
            items.push(MenuEntry::Item {
                id: "activities-start-disabled".into(),
                label: why.into(),
                icon: None,
                checked: None,
                danger: false,
                disabled: true,
                shortcut: None,
            });
        }
    } else {
        let start = menu.start.iter();
        items.extend(start.map(|activity| start_item(activity).off_because(menu.start_disabled)));
    }
    let entry = MenuEntry::Submenu {
        id: ACTIVITIES.into(),
        label: "Activities".into(),
        icon: Some(Icon::DeviceGamepad2),
        disabled: false,
        items,
    };
    entry.off_because(menu.disabled)
}

fn room_item(m: &ClientModel, room: &MenuRoom) -> MenuEntry {
    let id = format!("{ROOM}{}", room.room);
    let playing = m.activities.room(&room.room);
    let glyph = activity_icon(playing.map_or("", |room| room.activity_id.as_str()));
    let entry = hinted(item(&id, room.name.clone(), glyph), room.button.label());
    let note = format!("{} · {} in room", m.name_of(&room.creator), room.clients);
    entry.noted(note).off_because(room.button.disabled)
}

fn start_item(activity: &ActivityCatalogItem) -> MenuEntry {
    let id = format!("{START}{}", activity.id);
    let entry = item(&id, activity.name.clone(), activity_icon(&activity.id));
    hinted(entry, &player_count(activity))
}

/// How many it is for: nothing where any number can take part.
fn player_count(activity: &ActivityCatalogItem) -> String {
    match (activity.min_clients, activity.max_clients) {
        (_, 0) => String::new(),
        (1, 1) => "1 player".into(),
        (min, max) if min == max => format!("{max} players"),
        (min, max) => format!("{min} to {max} players"),
    }
}

/// With these words at its end.
fn hinted(mut entry: MenuEntry, words: &str) -> MenuEntry {
    if let MenuEntry::Item { shortcut, .. } = &mut entry {
        *shortcut = (!words.is_empty()).then(|| words.to_owned());
    }
    entry
}

fn off_when(off: bool, mut entry: MenuEntry) -> MenuEntry {
    if let MenuEntry::Item { disabled, .. } = &mut entry {
        *disabled = off;
    }
    entry
}

fn chosen(id: &str, of: &OpenMenu, app: &ViewApp, _: &mut Window, cx: &mut App) {
    let OpenMenu::Attach(channel) = of else {
        return;
    };
    if id == POLL {
        return app.act(Action::Poll(PollAction::Open(channel.clone())), cx);
    }
    if let Some(room) = id.strip_prefix(ROOM).and_then(RoomId::new) {
        let join = ActivityAction::Join(room);
        return app.act(Action::Activity(join), cx);
    }
    if let Some(activity) = id.strip_prefix(START) {
        let open = ActivityAction::Open {
            channel: channel.clone(),
            activity_id: activity.to_owned(),
        };
        return app.act(Action::Activity(open), cx);
    }
    match app {
        ViewApp::Live(app) if id == ATTACH_FILE => {
            app.update(cx, |app, cx| app.pick_files(channel.clone(), cx));
        }
        _ => {}
    }
}
