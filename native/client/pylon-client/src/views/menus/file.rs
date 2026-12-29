// The right-click menu of a file on a message.
//
// Opened by the attachment on a row with `menus::open(&app, OpenMenu::File { channel, message,
// file }, position, cx)`; mounted over the panes. The file is among the `attachments` of
// `m.chat.messages.window(channel).message(message)`; what is on its way for it is
// `m.chat.file_ops`.
//
// Copying and saving are the program's; Make Public and Make Private send `FileAction::SetPublic`,
// Delete File sends `FileAction::AskDelete`, and the window asks.

use gpui::{App, Window};
use pylon_chat_api::{Attachment, AttachmentKind, ChannelId, FileId, MessageId};
use pylon_client_state::{Action, ClientModel, FileAction, OpenMenu};
use pylon_ui::{Icon, widgets::MenuEntry};

use super::{danger, item, menu_view};
use crate::views::{attachment_inline::attachments::calls, connection::ViewApp};

menu_view!(
    /// The menu of a file on a message, `OpenMenu::File`.
    FileMenuView,
    entries,
    chosen
);

/// The file as its message has it now, and whether we sent it.
fn held<'a>(
    m: &'a ClientModel,
    channel: &ChannelId,
    message: &MessageId,
    file: &FileId,
) -> Option<(&'a Attachment, bool)> {
    let row = m.chat.messages.window(channel).message(message)?;
    let file = row.attachments.iter().find(|held| &held.id == file)?;
    Some((file, m.can_change_file(channel, &row.author_id)))
}

fn entries(m: &ClientModel, open: &OpenMenu, _: &App) -> Option<Vec<MenuEntry>> {
    let OpenMenu::File {
        channel,
        message,
        file,
    } = open
    else {
        return None;
    };
    let (file, ours) = held(m, channel, message, file)?;
    let mut entries = Vec::new();
    if file.share_url.is_some() {
        entries.push(item("copy-link", "Copy Link", Icon::Link));
    }
    if file.kind == AttachmentKind::Image {
        entries.push(item("copy-image", "Copy Image", Icon::Photo));
    }
    entries.push(item("download", "Download", Icon::Download));
    if ours {
        let busy = m
            .chat
            .file_ops
            .contains_key(&(channel.clone(), file.id.clone()));
        let (label, icon) = if file.public {
            ("Make Private", Icon::Lock)
        } else {
            ("Make Public", Icon::World)
        };
        entries.push(waiting(item("visibility", label, icon), busy));
        entries.push(waiting(danger("delete", "Delete File", Icon::Trash), busy));
    }
    Some(entries)
}

/// The entry, which cannot be chosen while an earlier request for the file is on its way.
fn waiting(mut entry: MenuEntry, busy: bool) -> MenuEntry {
    if let MenuEntry::Item { disabled, .. } = &mut entry {
        *disabled = busy;
    }
    entry
}

fn chosen(id: &str, of: &OpenMenu, app: &ViewApp, _: &mut Window, cx: &mut App) {
    let OpenMenu::File {
        channel,
        message,
        file,
    } = of
    else {
        return;
    };
    // It may have changed, or gone, while the menu was open.
    let file = app.read_model(cx, |m| {
        held(m, channel, message, file).map(|(file, _)| file.clone())
    });
    let Some(file) = file else { return };
    let channel = channel.clone();
    match id {
        "copy-link" => {
            if let Some(address) = file.share_url {
                calls::copy_text(app, address, Some("Link copied"), cx);
            }
        }
        "copy-image" => calls::copy_picture(app, &file.url, cx),
        "download" => calls::save_file(app, channel, file.url, file.filename, cx),
        "visibility" => {
            let change = FileAction::SetPublic {
                channel,
                file: file.id,
                public: !file.public,
            };
            app.act(Action::Files(change), cx);
        }
        "delete" => {
            let ask = FileAction::AskDelete {
                channel,
                file: file.id,
                name: file.filename,
            };
            app.act(Action::Files(ask), cx);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use pylon_chat_api::{ChatCommand, ChatEvent};

    use super::*;
    use crate::views::{
        attachment_inline::attachments::tests::{
            Desk, calls, file, message, picture_file, public, window,
        },
        test_window::{GENERAL, ME, MIA, id_of},
    };

    fn menu() -> OpenMenu {
        OpenMenu::File {
            channel: id_of(GENERAL),
            message: 5.into(),
            file: 7.into(),
        }
    }

    /// What the menu offers for a file of this person's message; what cannot be chosen in brackets.
    fn offered(desk: &Desk, cx: &mut TestAppContext) -> Vec<String> {
        let entries = cx.update(|cx| desk.app().read_model(cx, |m| entries(m, &menu(), cx)));
        let label = |entry| match entry {
            MenuEntry::Item {
                label, disabled, ..
            } if disabled => format!("({label})"),
            MenuEntry::Item { label, .. } => label,
            _ => "-".to_owned(),
        };
        entries.unwrap_or_default().into_iter().map(label).collect()
    }

    fn with(author: u64, file: Attachment, cx: &mut TestAppContext) -> Desk {
        Desk::with_messages(vec![message(5, author, vec![file])], cx)
    }

    #[gpui::test]
    fn the_uploader_may_change_a_file_and_others_may_not(cx: &mut TestAppContext) {
        let pdf = || file(7, "a.pdf", "application/pdf");
        for (author, file, expected) in [
            (ME, pdf(), &["Download", "Make Public", "Delete File"][..]),
            (
                ME,
                public(pdf()),
                &["Copy Link", "Download", "Make Private", "Delete File"],
            ),
            (MIA, pdf(), &["Download"]),
            (MIA, public(pdf()), &["Copy Link", "Download"]),
            (
                MIA,
                public(picture_file(7)),
                &["Copy Link", "Copy Image", "Download"],
            ),
        ] {
            let desk = with(author, file, cx);
            assert_eq!(offered(&desk, cx), expected);
        }
    }

    /// Opens the menu in a window, where its first entry is lit, and chooses the one `place` below it.
    fn choose(desk: &Desk, place: usize, cx: &mut TestAppContext) {
        let app = desk.app();
        let (_, cx): (Entity<FileMenuView>, &mut VisualTestContext) =
            window(cx, |_, cx| FileMenuView::new(app, cx));
        desk.act(Action::OpenMenu(menu()), cx);
        for _ in 0..place {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(desk.read(cx, |m| m.ui.open_menu.clone()), None);
    }

    #[gpui::test]
    fn each_entry_does_what_it_says(cx: &mut TestAppContext) {
        let desk = with(ME, public(picture_file(7)), cx);
        for (place, call) in [
            r#"copy_text "https://pylon.example/files/7" Some("Link copied")"#,
            "copy_picture /files/7",
            "save_file 100 /files/7 7.png",
        ]
        .into_iter()
        .enumerate()
        {
            choose(&desk, place, cx);
            assert_eq!(calls(cx), [call]);
        }
        desk.commands(cx);
        choose(&desk, 3, cx);
        assert!(matches!(
            &desk.commands(cx)[..],
            [ChatCommand::SetFilePublic { public: false, .. }]
        ));
        assert_eq!(
            offered(&desk, cx)[3..],
            ["(Make Private)", "(Delete File)"],
            "until the server answered"
        );
        let answered = ChatEvent::FileOpResult {
            channel: id_of(GENERAL),
            file_id: 7.into(),
            result: Ok(()),
        };
        desk.hear(answered, cx);
        choose(&desk, 4, cx);
        let asked = desk.read(cx, |m| m.ui.confirm.as_ref().map(|c| c.body.clone()));
        assert!(asked.is_some_and(|body| body.contains("7.png")));
        assert!(desk.commands(cx).is_empty(), "the window asks first");
    }
}
