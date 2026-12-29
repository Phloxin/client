// The right-click menu of a message.
//
// Opened by the message's row through `open`; mounted over the panes. The message is
// `m.chat.messages.window(channel).message(message)`. A file on it has a menu of its own (`file.rs`).
//
// Reply sends `ChatAction::Reply`, Edit Message `StartEdit`, Delete Message `AskDelete`, after which the
// window asks. Close Poll sends `PollAction::AskClose`, which asks too. Copying goes to the clipboard:
// what is selected, also over several messages, the whole message as it was sent, or its first picture through the program.

use gpui::{App, ClipboardItem, Global, Pixels, Point, Window};
use pylon_chat_api::{AttachmentKind, ChannelId, Message, MessageId};
use pylon_client_state::{
    Action, ChatAction, ClientModel, OpenMenu, PollAction, chat::desk::can_edit,
    embeds::shown_attachments,
};
use pylon_ui::{
    Icon,
    widgets::{
        MenuEntry,
        multi_line_input::{Copied, copy_with_mentions},
    },
};

use super::{danger, item, menu_view};
use crate::views::{attachment_inline::attachments::calls, connection::ViewApp};

menu_view!(
    /// The menu of a message, `OpenMenu::Message`.
    MessageMenuView,
    entries,
    chosen
);

/// What was selected when the menu of a message with some of it opened. A press in the menu may end the selection.
#[derive(Default)]
struct Selected(Option<String>);

impl Global for Selected {}

/// Opens the menu of `message` with its corner at `position` in the window, unless it has nothing to
/// offer. `selected` is all that is selected, if some of it is in this message.
pub(crate) fn open(
    app: &ViewApp,
    channel: ChannelId,
    message: MessageId,
    selected: Option<String>,
    position: Point<Pixels>,
    cx: &mut App,
) {
    cx.set_global(Selected(selected));
    let menu = OpenMenu::Message { channel, message };
    let offers = {
        let cx: &App = cx;
        app.read_model(cx, |m| entries(m, &menu, cx))
    };
    if offers.is_some_and(|entries| !entries.is_empty()) {
        super::open(app, menu, position, cx);
    }
}

fn held<'a>(m: &'a ClientModel, channel: &ChannelId, message: &MessageId) -> Option<&'a Message> {
    m.chat.messages.window(channel).message(message)
}

/// Where the message's first picture lies: a file's, else a link preview's.
fn picture(message: &Message) -> Option<&str> {
    let mut files = shown_attachments(message);
    let file = files.find(|file| file.kind == AttachmentKind::Image);
    file.map(|file| file.url.as_str()).or_else(|| {
        let mut embeds = message.embeds.iter();
        embeds.find_map(|embed| {
            let picture = embed.image.as_ref().or(embed.thumbnail.as_ref())?;
            Some(picture.url.as_str())
        })
    })
}

fn entries(m: &ClientModel, open: &OpenMenu, cx: &App) -> Option<Vec<MenuEntry>> {
    let OpenMenu::Message { channel, message } = open else {
        return None;
    };
    let row = held(m, channel, message)?;
    // Not while its text is being changed.
    let acts = m.can_write_in(channel) && m.chat.composer.editing(channel) != Some(message);
    let mut groups = [Vec::new(), Vec::new(), Vec::new()];
    if acts {
        groups[0].push(item("reply", "Reply", Icon::ArrowBackUp));
    }
    if cx
        .try_global::<Selected>()
        .is_some_and(|Selected(text)| text.is_some())
    {
        groups[1].push(item("copy", "Copy", Icon::Copy));
    }
    if !row.content.is_empty() {
        groups[1].push(item("copy-message", "Copy Message", Icon::Copy));
    }
    if picture(row).is_some() {
        groups[1].push(item("copy-image", "Copy Image", Icon::Photo));
    }
    if m.can_manage_poll(channel, message) && m.can_vote(channel, message) {
        groups[2].push(item("close-poll", "Close Poll", Icon::ClockStop));
    }
    if let Some(me) = m.self_id().filter(|_| acts) {
        if can_edit(row, me) {
            groups[2].push(item("edit", "Edit Message", Icon::Pencil));
        }
        if m.can_delete_message(row) {
            groups[2].push(danger("delete", "Delete Message", Icon::Trash));
        }
    }
    let mut entries = Vec::new();
    for group in groups.into_iter().filter(|group| !group.is_empty()) {
        if !entries.is_empty() {
            entries.push(MenuEntry::Separator);
        }
        entries.extend(group);
    }
    Some(entries)
}

fn chosen(id: &str, of: &OpenMenu, app: &ViewApp, _: &mut Window, cx: &mut App) {
    let OpenMenu::Message { channel, message } = of else {
        return;
    };
    let (channel, message) = (channel.clone(), message.clone());
    // It may have changed, or gone, while the menu was open.
    let row = app.read_model(cx, |m| held(m, &channel, &message).cloned());
    match id {
        "reply" => app.act(Action::Chat(ChatAction::Reply { channel, message }), cx),
        "edit" => app.act(Action::Chat(ChatAction::StartEdit { channel, message }), cx),
        "delete" => app.act(Action::Chat(ChatAction::AskDelete { channel, message }), cx),
        "close-poll" => app.act(Action::Poll(PollAction::AskClose { channel, message }), cx),
        "copy" => {
            if let Some(text) = cx.default_global::<Selected>().0.take() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
        "copy-message" => {
            if let Some(row) = row {
                // As it was sent, for other programs too.
                let (plain, wire) = (row.content.clone(), row.content);
                copy_with_mentions(Copied { plain, wire }, cx);
            }
        }
        "copy-image" => {
            if let Some(url) = row.as_ref().and_then(picture) {
                calls::copy_picture(app, url, cx);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, TestAppContext, VisualTestContext, point, px};
    use pylon_chat_api::{ChatEvent, MessageKind};

    use super::*;
    use crate::views::{
        attachment_inline::attachments::tests::{Desk, calls, file, message, picture_file, window},
        test_window::{GENERAL, ME, MIA, id_of},
    };

    fn menu() -> OpenMenu {
        OpenMenu::Message {
            channel: id_of(GENERAL),
            message: 5.into(),
        }
    }

    fn of(author: u64, kind: MessageKind, content: &str) -> Message {
        Message {
            kind,
            content: content.into(),
            ..message(5, author, Vec::new())
        }
    }

    /// What the menu offers for this message, `-` between the groups.
    fn offered(desk: &Desk, cx: &mut TestAppContext) -> Vec<String> {
        let entries = cx.update(|cx| desk.app().read_model(cx, |m| entries(m, &menu(), cx)));
        let label = |entry| match entry {
            MenuEntry::Item { label, .. } => label,
            _ => "-".to_owned(),
        };
        entries.unwrap_or_default().into_iter().map(label).collect()
    }

    #[gpui::test]
    fn each_message_offers_what_can_be_done_with_it(cx: &mut TestAppContext) {
        use MessageKind::{Activity, CallEnded, CallStarted, Default, Poke, Unknown};
        let ours = ["Reply", "-", "Copy Message", "-", "Delete Message"];
        for (message, expected) in [
            (
                of(ME, Default, "text"),
                &[
                    "Reply",
                    "-",
                    "Copy Message",
                    "-",
                    "Edit Message",
                    "Delete Message",
                ][..],
            ),
            (of(MIA, Default, "text"), &["Reply", "-", "Copy Message"]),
            // Nothing but its file is left of it.
            (
                of(ME, Default, ""),
                &["Reply", "-", "Edit Message", "Delete Message"],
            ),
            (of(ME, Poke, "a note"), &ours),
            (of(ME, Poke, ""), &["Reply", "-", "Delete Message"]),
            (of(MIA, Poke, ""), &["Reply"]),
            (of(ME, CallStarted, ""), &["Reply"]),
            (of(ME, CallEnded, ""), &["Reply"]),
            (of(ME, Activity, ""), &["Reply"]),
            (of(ME, Unknown, ""), &["Reply", "-", "Delete Message"]),
        ] {
            let what = format!("{message:?}");
            let desk = Desk::with_messages(vec![message], cx);
            assert_eq!(offered(&desk, cx), expected, "{what}");
        }
    }

    #[gpui::test]
    fn a_message_that_is_being_changed_can_only_be_copied(cx: &mut TestAppContext) {
        let desk = Desk::with_messages(vec![of(ME, MessageKind::Default, "text")], cx);
        let (channel, message) = (id_of(GENERAL), 5.into());
        let edit = ChatAction::StartEdit { channel, message };
        desk.act(Action::Chat(edit), cx);
        assert_eq!(offered(&desk, cx), ["Copy Message"]);
        desk.act(Action::Chat(ChatAction::CancelEdit(id_of(GENERAL))), cx);
        assert_eq!(offered(&desk, cx).len(), 6);
    }

    #[gpui::test]
    fn the_first_picture_is_copied_by_the_program(cx: &mut TestAppContext) {
        let pdf = file(6, "a.pdf", "application/pdf");
        let files = vec![pdf, picture_file(7), picture_file(8)];
        let desk = Desk::with_messages(vec![message(5, MIA, files)], cx);
        assert_eq!(offered(&desk, cx), ["Reply", "-", "Copy Image"]);
        let app = desk.app();
        let (_, cx): (Entity<MessageMenuView>, &mut VisualTestContext) =
            window(cx, |_, cx| MessageMenuView::new(app.clone(), cx));
        cx.update(|_, cx| {
            let at = point(px(10.0), px(10.0));
            open(&app, id_of(GENERAL), 5.into(), None, at, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(calls(cx), ["copy_picture /files/7"]);
        assert_eq!(desk.read(cx, |m| m.ui.open_menu.clone()), None);
    }

    #[gpui::test]
    fn our_open_poll_can_be_closed_and_nobody_elses(cx: &mut TestAppContext) {
        let poll = |author: u64, closed: Option<u64>| Message {
            poll: Some(std::sync::Arc::new(pylon_chat_api::Poll {
                generation: 1,
                question: "When?".into(),
                answers: Vec::new(),
                multi: false,
                custom: false,
                anonymous: false,
                voters: 0,
                expires_at_ms: 1_700_000_000_000 + 3_600_000,
                closed_at_ms: closed,
                mine: None,
            })),
            ..of(author, MessageKind::Interactable, "")
        };
        let desk = Desk::with_messages(vec![poll(MIA, None)], cx);
        assert_eq!(offered(&desk, cx), ["Reply"]);
        let desk = Desk::with_messages(vec![poll(ME, Some(1))], cx);
        assert!(!offered(&desk, cx).contains(&"Close Poll".to_owned()));

        let desk = Desk::with_messages(vec![poll(ME, None)], cx);
        assert_eq!(offered(&desk, cx)[..3], ["Reply", "-", "Close Poll"]);
        let app = desk.app();
        let (_, cx): (Entity<MessageMenuView>, &mut VisualTestContext) =
            window(cx, |_, cx| MessageMenuView::new(app.clone(), cx));
        cx.update(|_, cx| {
            let at = point(px(10.0), px(10.0));
            open(&app, id_of(GENERAL), 5.into(), None, at, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        let asked = desk.read(cx, |m| m.ui.confirm.as_ref().map(|ask| ask.title.clone()));
        assert_eq!(asked.as_deref(), Some("Close poll"));
    }

    #[gpui::test]
    fn a_message_that_is_gone_opens_no_menu(cx: &mut TestAppContext) {
        let desk = Desk::with_messages(vec![of(MIA, MessageKind::Default, "text")], cx);
        let gone = ChatEvent::MessageDeleted {
            channel: id_of(GENERAL),
            message_id: 5.into(),
            last_message_id: None,
        };
        desk.hear(gone, cx);
        let app = desk.app();
        let at = point(px(10.0), px(10.0));
        cx.update(|cx| open(&app, id_of(GENERAL), 5.into(), None, at, cx));
        assert_eq!(desk.read(cx, |m| m.ui.open_menu.clone()), None);
    }
}
