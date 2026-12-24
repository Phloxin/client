//! The Files tabs, the viewers, and what is fetched for them and the feed.

use std::path::PathBuf;
use std::sync::Arc;

use pylon_call_api::{AccountState, ClientEvent};
use pylon_chat_api::{
    Attachment, AttachmentKind, ChannelFileEntry, ChatCommand, ChatEvent, FileFilter, Message,
};
use pylon_client_state::chat::desk::Step;
use pylon_client_state::files::{
    Fetched, FilesLoad, OpenedFrom, VIEWER_TEXT_BYTES, Viewer, preview_lines,
};
use pylon_client_state::{Action, Changed, FileAction, Outcome, TabAction};

use crate::support::*;

fn attachment(n: u64, name: &str, content_type: &str, size: u64) -> Attachment {
    Attachment {
        id: id(n),
        filename: name.into(),
        content_type: content_type.into(),
        size,
        url: format!("/files/{n}"),
        share_url: None,
        description: None,
        public: false,
        kind: if content_type.starts_with("image/") {
            AttachmentKind::Image
        } else {
            AttachmentKind::File
        },
    }
}

fn picture(n: u64) -> Attachment {
    attachment(n, &format!("{n}.png"), "image/png", 100)
}

fn with(message: Message, attachments: Vec<Attachment>) -> Message {
    Message {
        attachments,
        ..message
    }
}

fn row(file: Attachment) -> ChannelFileEntry {
    ChannelFileEntry {
        message_id: id(5),
        uploader_id: id(ME),
        uploaded_at_ms: START_MS,
        file,
    }
}

fn files(desk: &mut Desk, action: FileAction) -> Outcome {
    desk.act(Action::Files(action))
}

/// The list requests of an outcome: number, search, filter, and the file it goes on from.
fn listed(desk: &Desk, out: &Outcome) -> Vec<(u64, String, FileFilter, Option<String>)> {
    asked(desk, out)
        .into_iter()
        .filter_map(|command| match command {
            ChatCommand::ListChannelFiles {
                req_id,
                query,
                filter,
                before,
                ..
            } => Some((req_id, query, filter, before.map(|b| b.to_string()))),
            _ => None,
        })
        .collect()
}

fn answer(desk: &mut Desk, req_id: u64, rows: Vec<ChannelFileEntry>, more: bool) -> Outcome {
    desk.chat(ChatEvent::ChannelFilesPage {
        req_id,
        channel: id(GENERAL),
        before: None,
        result: Ok((rows, more)),
    })
}

/// A Files tab with one page.
fn listing() -> (Desk, u64) {
    let mut desk = Desk::connected();
    let out = desk.tab(TabAction::OpenFiles(id(GENERAL)));
    let first = listed(&desk, &out)[0].0;
    answer(
        &mut desk,
        first,
        vec![row(picture(9)), row(picture(8))],
        true,
    );
    (desk, first)
}

#[test]
fn a_files_tab_loads_its_first_page_and_more_at_its_end() {
    let (mut desk, first) = listing();
    let out = files(&mut desk, FileAction::LoadMore(id(GENERAL)));
    let more = listed(&desk, &out);
    assert_eq!(more[0].3.as_deref(), Some("8"));
    assert_eq!(
        desk.model.chat.file_lists[&id(GENERAL)].loading,
        Some(FilesLoad::More)
    );
    assert!(
        files(&mut desk, FileAction::LoadMore(id(GENERAL)))
            .chat
            .is_empty()
    );
    // A late answer to the first request has nothing to say any more.
    answer(&mut desk, first, vec![], false);
    let out = answer(
        &mut desk,
        more[0].0,
        vec![row(picture(8)), row(picture(7))],
        false,
    );
    assert_eq!(out.changed, Changed::FILES);
    let list = &desk.model.chat.file_lists[&id(GENERAL)];
    let ids: Vec<String> = list.rows.iter().map(|r| r.file.id.to_string()).collect();
    assert_eq!(ids, ["9", "8", "7"]);
    assert!(!list.wants_more());
}

#[test]
fn a_search_is_sent_a_quarter_second_after_the_last_key_and_a_filter_at_once() {
    let (mut desk, _) = listing();
    let search = |query: &str| FileAction::Search {
        channel: id(GENERAL),
        query: query.into(),
    };
    assert!(files(&mut desk, search("ca")).chat.is_empty());
    assert!(desk.wait(200).chat.is_empty());
    files(&mut desk, search(" cat "));
    assert!(desk.wait(249).chat.is_empty());
    let out = desk.wait(1);
    assert_eq!(listed(&desk, &out)[0].1, "cat");
    assert!(desk.model.chat.file_lists[&id(GENERAL)].is_filtered());

    let out = files(
        &mut desk,
        FileAction::Filter {
            channel: id(GENERAL),
            filter: FileFilter::Images,
        },
    );
    let asked = listed(&desk, &out);
    assert_eq!(
        (asked[0].1.as_str(), asked[0].2),
        ("cat", FileFilter::Images)
    );

    files(&mut desk, search(&"é".repeat(300)));
    let out = desk.wait(250);
    assert_eq!(listed(&desk, &out)[0].1.chars().count(), 256);
}

#[test]
fn a_failed_list_says_why_and_is_asked_for_again_by_hand() {
    let mut desk = Desk::connected();
    let out = desk.tab(TabAction::OpenFiles(id(GENERAL)));
    let req_id = listed(&desk, &out)[0].0;
    desk.chat(ChatEvent::ChannelFilesPage {
        req_id,
        channel: id(GENERAL),
        before: None,
        result: Err(refused(500, "")),
    });
    let list = &desk.model.chat.file_lists[&id(GENERAL)];
    assert_eq!(
        list.error.as_deref(),
        Some("Couldn't load files: refused with 500")
    );
    let out = files(&mut desk, FileAction::Reload(id(GENERAL)));
    assert_eq!(listed(&desk, &out).len(), 1);
}

#[test]
fn a_changed_message_refreshes_the_list_in_front_at_once_and_another_when_it_comes_forward() {
    let (mut desk, _) = listing();
    let changed = |desk: &mut Desk| {
        let out = desk.chat(ChatEvent::MessageUpdated {
            channel: id(GENERAL),
            message: message(GENERAL, 5, ME),
        });
        listed(desk, &out).len()
    };
    assert_eq!(changed(&mut desk), 1);
    assert_eq!(
        desk.model.chat.file_lists[&id(GENERAL)].rows.len(),
        2,
        "kept meanwhile"
    );
    let out = desk.arrives(message(GENERAL, 20, MIA));
    assert!(listed(&desk, &out).is_empty(), "it brought no file");
    let out = desk.arrives(with(message(GENERAL, 21, MIA), vec![picture(10)]));
    assert_eq!(listed(&desk, &out).len(), 1);
    let out = desk.arrives(with(message(GAMES, 22, MIA), vec![picture(11)]));
    assert!(listed(&desk, &out).is_empty());

    let tab = desk.tab_of(&pylon_client_state::chat::layout::Content::Files(id(
        GENERAL,
    )));
    desk.tab(TabAction::Pin(tab));
    desk.open(GAMES);
    assert_eq!(changed(&mut desk), 0);
    let out = desk.tab(TabAction::Activate(tab));
    assert_eq!(listed(&desk, &out).len(), 1);
    desk.tab(TabAction::Close(tab));
    assert!(desk.model.chat.file_lists.is_empty());
}

#[test]
fn a_file_is_made_public_and_deleted_one_request_at_a_time() {
    let (mut desk, _) = listing();
    let public = FileAction::SetPublic {
        channel: id(GENERAL),
        file: id(9),
        public: true,
    };
    assert_eq!(files(&mut desk, public.clone()).chat.len(), 1);
    assert!(files(&mut desk, public).chat.is_empty());
    let done = |desk: &mut Desk, result| {
        desk.chat(ChatEvent::FileOpResult {
            channel: id(GENERAL),
            file_id: id(9),
            result,
        })
    };
    done(&mut desk, Err(refused(403, "")));
    assert_eq!(
        notices(&desk),
        ["Failed to make file public: refused with 403"]
    );
    files(
        &mut desk,
        FileAction::AskDelete {
            channel: id(GENERAL),
            file: id(9),
            name: "9.png".into(),
        },
    );
    let dialog = desk.model.ui.confirm.clone().unwrap();
    assert!(dialog.body.contains("9.png"));
    let out = desk.act(Action::ConfirmDialog);
    assert!(matches!(&asked(&desk, &out)[..],
        [ChatCommand::DeleteFile { file_id, .. }] if *file_id == id(9)));
}

#[test]
fn a_picture_opens_over_the_chat_steps_through_all_of_them_and_goes_with_the_chat() {
    let mut desk = Desk::connected();
    desk.open_with(
        GENERAL,
        vec![
            with(message(GENERAL, 10, MIA), vec![picture(1), picture(2)]),
            with(message(GENERAL, 11, ANA), vec![picture(3)]),
        ],
    );
    let out = files(
        &mut desk,
        FileAction::OpenImage {
            channel: id(GENERAL),
            message: id(10),
            file: id(2),
        },
    );
    assert_eq!(out.changed, Changed::VIEWER);
    let urls: Vec<String> = asked(&desk, &out)
        .into_iter()
        .filter_map(|c| match c {
            ChatCommand::FetchAttachmentBytes { url, .. } => Some(url),
            _ => None,
        })
        .collect();
    assert_eq!(
        urls,
        ["/files/2", "/files/1", "/files/3"],
        "and its neighbours"
    );

    let shown = |desk: &Desk| match &desk.model.chat.viewer {
        Some(Viewer::Image(view)) => (view.shown.name.clone(), view.shown.author.clone()),
        _ => panic!("no picture is open"),
    };
    files(&mut desk, FileAction::StepViewer(Step::Newer));
    assert_eq!(shown(&desk), ("3.png".into(), Some("Ana".into())));
    assert!(
        files(&mut desk, FileAction::StepViewer(Step::Newer))
            .changed
            .is_empty()
    );

    let out = desk.chat(ChatEvent::AttachmentBytes {
        url: "/files/3".into(),
        result: Ok(Arc::from([1_u8, 2])),
    });
    assert_eq!(out.changed, Changed::VIEWER);
    assert!(matches!(
        desk.model.chat.media.image("/files/3"),
        Some(Fetched::Ready(_))
    ));

    // A picture whose message was deleted stays on show.
    desk.chat(ChatEvent::MessageDeleted {
        channel: id(GENERAL),
        message_id: id(11),
        last_message_id: Some(id(10)),
    });
    assert_eq!(shown(&desk).0, "3.png");
    files(&mut desk, FileAction::StepViewer(Step::Older));
    assert_eq!(shown(&desk).0, "2.png");

    desk.open(GAMES);
    assert!(desk.model.chat.viewer.is_none());
}

#[test]
fn a_text_file_opens_with_a_megabyte_of_it_and_escape_closes_it() {
    let (mut desk, _) = listing();
    let notes = attachment(4, "notes.md", "text/markdown", 50);
    let open = |file: Attachment| FileAction::Open {
        channel: id(GENERAL),
        file,
        from: OpenedFrom::FilesTab,
    };
    let out = files(&mut desk, open(notes));
    assert!(matches!(&asked(&desk, &out)[..],
        [ChatCommand::FetchTextPreview { max_bytes, .. }] if *max_bytes == VIEWER_TEXT_BYTES));
    let out = desk.chat(ChatEvent::TextPreviewLoaded {
        file_id: id(4),
        max_bytes: VIEWER_TEXT_BYTES,
        result: Ok(("# hi".into(), true)),
    });
    assert_eq!(out.changed, Changed::VIEWER);
    let Some(Fetched::Ready(text)) = desk.model.chat.media.text(&id(4), VIEWER_TEXT_BYTES) else {
        panic!();
    };
    assert!(text.cut && &*text.text == "# hi");
    files(&mut desk, FileAction::ShowSource(true));
    assert!(matches!(&desk.model.chat.viewer, Some(Viewer::File(view)) if view.as_source));
    desk.act(Action::Escape);
    assert!(desk.model.chat.viewer.is_none());
    assert!(
        desk.contents().len() == 1 && desk.model.chat.file_lists.len() == 1,
        "the tab under it stays"
    );

    files(
        &mut desk,
        open(attachment(5, "a.zip", "application/zip", 50)),
    );
    assert!(desk.model.chat.viewer.is_none(), "nothing shows a zip");
    files(&mut desk, open(picture(9)));
    assert!(matches!(&desk.model.chat.viewer, Some(Viewer::Image(view)) if view.items.len() == 1));
}

#[test]
fn a_picture_of_the_feed_is_fetched_once_and_redraws_only_its_chat() {
    let mut desk = Desk::connected();
    desk.open_with(
        GENERAL,
        vec![with(message(GENERAL, 10, MIA), vec![picture(1)])],
    );
    let fetch = |file| FileAction::FetchImage {
        channel: id(GENERAL),
        file,
    };
    let out = files(&mut desk, fetch(picture(1)));
    assert_eq!(out.chat.len(), 1);
    assert!(files(&mut desk, fetch(picture(1))).chat.is_empty());
    let revision = desk.model.chat.feed_revision(&id(GENERAL));
    let came = |desk: &mut Desk, n: u64| {
        desk.chat(ChatEvent::AttachmentBytes {
            url: format!("/files/{n}"),
            result: Ok(Arc::from([1_u8])),
        })
    };
    assert_eq!(came(&mut desk, 1).changed, Changed::CHAT_FEED);
    assert!(desk.model.chat.feed_revision(&id(GENERAL)) > revision);
    assert!(came(&mut desk, 2).changed.is_empty(), "nobody asked for it");

    let huge = attachment(6, "6.png", "image/png", 17 * 1024 * 1024);
    assert!(files(&mut desk, fetch(huge)).chat.is_empty());

    files(&mut desk, fetch(picture(7)));
    let forget = FileAction::ForgetImage {
        url: "/files/7".into(),
    };
    let out = files(&mut desk, forget);
    assert!(
        matches!(&asked(&desk, &out)[..], [ChatCommand::CancelFetch { url }] if url == "/files/7")
    );
}

#[test]
fn a_text_preview_is_kept_for_the_last_hundred_files() {
    let mut desk = Desk::connected();
    let preview = |desk: &mut Desk, n: u64| {
        files(
            desk,
            FileAction::FetchPreview {
                channel: id(GENERAL),
                file: attachment(n, "a.txt", "text/plain", 5),
            },
        )
        .chat
        .len()
    };
    for n in 1..=100 {
        assert_eq!(preview(&mut desk, n), 1);
    }
    assert_eq!(
        preview(&mut desk, 1),
        0,
        "asked for again, it counts as the newest"
    );
    preview(&mut desk, 101);
    assert!(desk.model.chat.media.preview(&id(1)).is_some());
    assert!(desk.model.chat.media.preview(&id(2)).is_none());
}

#[test]
fn a_card_shows_six_lines_of_a_text_and_whether_there_are_more() {
    assert_eq!(preview_lines("a\r\nb\n", 2), ("a\nb".to_owned(), false));
    assert_eq!(preview_lines("a\nb\nc", 2), ("a\nb".to_owned(), true));
    assert_eq!(preview_lines("", 6), (String::new(), false));
}

#[test]
fn a_download_shows_its_progress_and_says_when_it_failed() {
    let mut desk = Desk::connected();
    let out = files(
        &mut desk,
        FileAction::Download {
            channel: id(GENERAL),
            url: "/files/1".into(),
            filename: "a.txt".into(),
            dest: PathBuf::from("a.txt"),
        },
    );
    let commands = asked(&desk, &out);
    let [ChatCommand::DownloadFile { req_id, .. }] = &commands[..] else {
        panic!("{commands:?}");
    };
    desk.chat(ChatEvent::DownloadProgress {
        req_id: *req_id,
        received: 3,
        total: Some(9),
    });
    let transfer = &desk.model.chat.downloads[req_id];
    assert_eq!((transfer.received, transfer.total), (3, Some(9)));
    desk.chat(ChatEvent::DownloadFinished {
        req_id: *req_id,
        filename: "a.txt".into(),
        result: Err(pylon_chat_api::RequestError::Local("disk full".into())),
    });
    assert!(desk.model.chat.downloads.is_empty());
    assert_eq!(notices(&desk), ["Failed to download a.txt: disk full"]);
}

#[test]
fn only_the_one_who_sent_a_file_may_change_it() {
    let mut desk = Desk::connected();
    let may = |desk: &Desk, who| desk.model.can_change_file(&id(GENERAL), &id(who));
    assert!(may(&desk, ME) && !may(&desk, MIA));
    desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    assert!(!may(&desk, ME), "nobody is signed in");
}
