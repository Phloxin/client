// The menu of the composer's "+".
//
// Opened by the composer with `attach::open(&app, channel, bounds of the button, cx)`; mounted
// over the panes. It stands above the button: under it the window ends.
//
// Its items and what they do:
// - Attach File: `app.pick_files(channel)`, the system's file dialog, which ends in
//   `ChatAction::Attach { channel, files }`
// - Poll, or Edit poll while one waits: `PollAction::Open(channel)`. Not on a server without polls.
//
// A poll is sent without files and files without a poll: each turns the other's item off, which then
// says why.

use gpui::{App, Bounds, Pixels, Window};
use pylon_call_api::ChannelId;
use pylon_client_state::{Action, ClientModel, OpenMenu, PollAccess, PollAction};
use pylon_ui::{Icon, widgets::MenuEntry};

use super::{item, menu_view, open_above};
use crate::views::connection::ViewApp;

const ATTACH_FILE: &str = "attach-file";
const POLL: &str = "poll";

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
    Some(entries)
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
    match app {
        ViewApp::Live(app) if id == ATTACH_FILE => {
            app.update(cx, |app, cx| app.pick_files(channel.clone(), cx));
        }
        _ => {}
    }
}
