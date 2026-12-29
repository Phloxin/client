//! Which views each event, host change and action has drawn anew: exactly those.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use pylon_call_api::{ClientEvent, Cue, NotificationRow, Presence, Secret};
use pylon_chat_api::{
    Attachment, AttachmentKind, ChatEvent, FileFilter, Message, PresenceKind, UploadSource,
};
use pylon_client_state::chat::desk::{BookmarkForm, NewFile, Step};
use pylon_client_state::chat::layout::{AppShortcut, Content, Side};
use pylon_client_state::chat::messages::Edge;
use pylon_client_state::files::OpenedFrom;
use pylon_client_state::profile::ClearAfter;
use pylon_client_state::servers::ServerForm;
use pylon_client_state::{
    Action, Changed as C, ChatAction, DeskAction, FileAction, HostChange, MeAction, OpenMenu,
    Outcome, ServerAction, SettingsTab, TabAction,
};

use crate::support::*;

const NAMES: [(C, &str); 21] = [
    (C::SIGN_IN, "SIGN_IN"),
    (C::SIDEBAR, "SIDEBAR"),
    (C::DOCK, "DOCK"),
    (C::STAGE, "STAGE"),
    (C::CALL_BAR, "CALL_BAR"),
    (C::OVERLAY, "OVERLAY"),
    (C::SETTINGS, "SETTINGS"),
    (C::METER, "METER"),
    (C::BANNER, "BANNER"),
    (C::TABS, "TABS"),
    (C::CHAT_FEED, "CHAT_FEED"),
    (C::COMPOSER, "COMPOSER"),
    (C::PROFILE, "PROFILE"),
    (C::FILES, "FILES"),
    (C::TRAFFIC, "TRAFFIC"),
    (C::INBOX, "INBOX"),
    (C::VIEWER, "VIEWER"),
    (C::BOOKMARKS, "BOOKMARKS"),
    (C::DESKTOP, "DESKTOP"),
    (C::TYPING, "TYPING"),
    (C::ACTIVITIES, "ACTIVITIES"),
];

pub fn names(changed: C) -> Vec<&'static str> {
    NAMES
        .iter()
        .filter(|(bit, _)| changed.contains(*bit))
        .map(|(_, name)| *name)
        .collect()
}

/// Runs each step on a desk of its own and compares the bits.
fn check(prepare: impl Fn() -> Desk, steps: Vec<(&str, Step2, C)>) {
    let mut wrong = Vec::new();
    for (what, step, expected) in steps {
        let mut desk = prepare();
        let out = step(&mut desk);
        if out.changed != expected {
            wrong.push(format!(
                "{what}: {:?}, not {:?}",
                names(out.changed),
                names(expected)
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

type Step2 = Box<dyn Fn(&mut Desk) -> Outcome>;

fn chat(action: ChatAction) -> Step2 {
    Box::new(move |desk| desk.say(action.clone()))
}

fn tab(action: TabAction) -> Step2 {
    Box::new(move |desk| desk.tab(action.clone()))
}

fn act(action: Action) -> Step2 {
    Box::new(move |desk| desk.act(action.clone()))
}

fn files(action: FileAction) -> Step2 {
    act(Action::Files(action))
}

fn servers(action: ServerAction) -> Step2 {
    act(Action::Servers(action))
}

fn event(event: ChatEvent) -> Step2 {
    Box::new(move |desk| desk.chat(event.clone()))
}

pub fn picture() -> Attachment {
    Attachment {
        id: id(70),
        filename: "a.png".into(),
        content_type: "image/png".into(),
        size: 9,
        url: "/files/70".into(),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::Image,
    }
}

/// A message of Mia's with a picture, and one of ours: General is in front and read to the end.
pub fn at_general() -> Desk {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(11), Some(11))]);
    let with_picture = Message {
        attachments: vec![picture()],
        ..message(GENERAL, 10, MIA)
    };
    desk.open_with(GENERAL, vec![with_picture, message(GENERAL, 11, ME)]);
    desk.at_bottom(GENERAL);
    desk.wait(1_000);
    desk
}

#[test]
fn tabs() {
    let general = |desk: &Desk| desk.tab_of(&chat_of(GENERAL));
    check(
        at_general,
        vec![
            // Another chat in front: another feed and composer are mounted with the tab.
            (
                "open a chat",
                tab(TabAction::OpenChat(id(GAMES))),
                C::TABS | C::CHAT_FEED,
            ),
            (
                "open what is in front",
                tab(TabAction::OpenChat(id(GENERAL))),
                C::EMPTY,
            ),
            (
                "open a profile",
                tab(TabAction::OpenProfile(id(MIA))),
                C::TABS | C::PROFILE,
            ),
            (
                "open files",
                tab(TabAction::OpenFiles(id(GAMES))),
                C::TABS | C::FILES,
            ),
            ("open traffic", tab(TabAction::OpenTraffic), C::TABS),
            (
                "pin",
                Box::new(move |d| {
                    let tab = general(d);
                    d.tab(TabAction::Pin(tab))
                }),
                C::TABS,
            ),
            (
                "unpin a preview",
                Box::new(move |d| {
                    let tab = general(d);
                    d.tab(TabAction::Unpin(tab))
                }),
                C::EMPTY,
            ),
            (
                "close",
                Box::new(move |d| {
                    let tab = general(d);
                    d.tab(TabAction::Close(tab))
                }),
                C::TABS,
            ),
            (
                "split a lone tab",
                Box::new(move |d| {
                    let tab = general(d);
                    d.tab(TabAction::Split {
                        tab,
                        side: Side::Right,
                    })
                }),
                C::EMPTY,
            ),
            ("set the split", tab(TabAction::SetSplit(0.4)), C::TABS),
            ("reopen nothing", tab(TabAction::Reopen), C::EMPTY),
            (
                "drag",
                Box::new(move |d| {
                    let tab = general(d);
                    d.tab(TabAction::Drag(Some(tab)))
                }),
                C::TABS,
            ),
            (
                "a shortcut with nowhere to go",
                tab(TabAction::Shortcut(AppShortcut::NextTab)),
                C::EMPTY,
            ),
        ],
    );
}

#[test]
fn the_feed_and_the_composer() {
    let channel = || id(GENERAL);
    check(
        at_general,
        vec![
            (
                "type",
                chat(ChatAction::Typed {
                    channel: channel(),
                    text: "x".into(),
                }),
                C::EMPTY,
            ),
            (
                "send",
                chat(ChatAction::Send {
                    channel: channel(),
                    text: "x".into(),
                }),
                C::TABS | C::COMPOSER,
            ),
            (
                "send nothing",
                chat(ChatAction::Send {
                    channel: channel(),
                    text: " ".into(),
                }),
                C::EMPTY,
            ),
            (
                "send too much",
                chat(ChatAction::Send {
                    channel: channel(),
                    text: "x".repeat(21),
                }),
                C::OVERLAY,
            ),
            (
                "reply",
                chat(ChatAction::Reply {
                    channel: channel(),
                    message: id(10),
                }),
                C::COMPOSER,
            ),
            (
                "cancel no reply",
                chat(ChatAction::CancelReply(channel())),
                C::EMPTY,
            ),
            (
                "react",
                chat(ChatAction::React {
                    channel: channel(),
                    message: id(10),
                    emoji: "👍".into(),
                }),
                C::CHAT_FEED,
            ),
            (
                "edit",
                chat(ChatAction::StartEdit {
                    channel: channel(),
                    message: id(11),
                }),
                C::CHAT_FEED,
            ),
            (
                "edit another's",
                chat(ChatAction::StartEdit {
                    channel: channel(),
                    message: id(10),
                }),
                C::EMPTY,
            ),
            ("search", chat(ChatAction::OpenSearch), C::CHAT_FEED),
            (
                "ask to delete",
                chat(ChatAction::AskDelete {
                    channel: channel(),
                    message: id(11),
                }),
                C::OVERLAY,
            ),
            (
                "load newer at the present",
                chat(ChatAction::LoadNewer(channel())),
                C::EMPTY,
            ),
            (
                "retry the newest",
                chat(ChatAction::RetryLoad {
                    channel: channel(),
                    edge: Edge::Latest,
                }),
                C::CHAT_FEED,
            ),
            (
                "mark a read chat",
                chat(ChatAction::MarkRead(channel())),
                C::EMPTY,
            ),
            (
                "jump to a row",
                chat(ChatAction::JumpTo {
                    channel: channel(),
                    message: id(10),
                }),
                C::CHAT_FEED,
            ),
            (
                "attach",
                chat(ChatAction::Attach {
                    channel: channel(),
                    files: vec![NewFile {
                        source: UploadSource::Path(PathBuf::from("a")),
                        name: "a".into(),
                        content_type: "text/plain".into(),
                        size: 1,
                    }],
                }),
                C::COMPOSER,
            ),
            (
                "poke",
                chat(ChatAction::Poke {
                    client: id(MIA),
                    note: String::new(),
                }),
                C::EMPTY,
            ),
        ],
    );
}

#[test]
fn chat_events() {
    let mut edited = message(GENERAL, 10, MIA);
    edited.content = "other".into();
    check(
        at_general,
        vec![
            (
                "a message in front, read as it comes",
                event(ChatEvent::MessageCreated(message(GENERAL, 20, MIA))),
                C::CHAT_FEED,
            ),
            (
                "a message in another channel",
                event(ChatEvent::MessageCreated(message(GAMES, 20, MIA))),
                C::SIDEBAR,
            ),
            (
                "a mention in another channel",
                event(ChatEvent::MessageCreated(mentioning_us(GAMES, 20, MIA))),
                C::SIDEBAR | C::INBOX | C::DESKTOP,
            ),
            (
                "a direct message",
                event(ChatEvent::MessageCreated(message(MIA_DM, 20, MIA))),
                C::SIDEBAR | C::INBOX | C::DESKTOP,
            ),
            (
                "an edit",
                event(ChatEvent::MessageUpdated {
                    channel: id(GENERAL),
                    message: edited,
                }),
                C::CHAT_FEED,
            ),
            (
                "an edit of a message that is not held",
                event(ChatEvent::MessageUpdated {
                    channel: id(GAMES),
                    message: message(GAMES, 5, MIA),
                }),
                C::EMPTY,
            ),
            (
                "a delete",
                event(ChatEvent::MessageDeleted {
                    channel: id(GENERAL),
                    message_id: id(10),
                    last_message_id: Some(id(11)),
                }),
                C::CHAT_FEED,
            ),
            (
                "a reaction",
                event(ChatEvent::ReactionChanged {
                    channel: id(GENERAL),
                    message_id: id(10),
                    emoji: "👍".into(),
                    client: id(ANA),
                    added: true,
                }),
                C::CHAT_FEED,
            ),
            (
                "somebody typing",
                event(ChatEvent::TypingStarted {
                    channel: id(GENERAL),
                    client: id(MIA),
                    at_unix_ms: START_MS + 1_000,
                }),
                C::TYPING,
            ),
            (
                "an extra of nobody on screen",
                event(ChatEvent::ExtraChanged {
                    client: id(MIA),
                    extra: extra(|_| {}),
                }),
                C::EMPTY,
            ),
            (
                "somebody new",
                event(ChatEvent::NewUserJoined {
                    client: id(9),
                    name: "Otter".into(),
                    at_unix_ms: START_MS,
                }),
                C::INBOX,
            ),
            (
                "a kick",
                event(ChatEvent::MemberKicked {
                    client: id(MIA),
                    name: "Mia".into(),
                    reason: None,
                    at_unix_ms: START_MS,
                }),
                C::TRAFFIC,
            ),
            (
                "a refusal",
                event(ChatEvent::ServerError {
                    code: String::new(),
                    message: "no".into(),
                }),
                C::OVERLAY,
            ),
            (
                "the limits",
                event(ChatEvent::ServerLimits(limits())),
                C::COMPOSER | C::PROFILE,
            ),
        ],
    );
}

#[test]
fn the_directory_the_settings_and_the_host() {
    let every_time = C::SIDEBAR | C::CALL_BAR | C::STAGE | C::OVERLAY;
    check(
        at_general,
        vec![
            (
                "somebody joins a voice channel",
                Box::new(|d| {
                    d.change_directory(|dir| {
                        dir.voice.insert(id(MIA), voice_info(id(GAMES)));
                    })
                }),
                every_time,
            ),
            (
                "somebody comes online",
                Box::new(|d| {
                    d.change_directory(|dir| {
                        dir.clients.get_mut(&id(BEN)).unwrap().presence = Presence::Online;
                    })
                }),
                every_time | C::TRAFFIC,
            ),
            (
                "somebody is renamed",
                Box::new(|d| {
                    d.change_directory(|dir| {
                        dir.clients.get_mut(&id(BEN)).unwrap().name = "Benno".into();
                    })
                }),
                every_time | C::TABS | C::CHAT_FEED | C::COMPOSER,
            ),
            (
                "the badge is switched off with nothing waiting",
                Box::new(|d| d.settings(|s| s.notifications.unread_badge = false)),
                C::SETTINGS,
            ),
            (
                "a sound's row",
                Box::new(|d| {
                    d.settings(|s| {
                        let row = NotificationRow::Sound(Cue::Error);
                        s.notifications.banners.insert(row, false);
                    })
                }),
                C::SETTINGS,
            ),
            (
                "our own talking",
                Box::new(|d| d.event(ClientEvent::LocalTalking(true))),
                C::EMPTY,
            ),
            (
                "the idle time",
                Box::new(|d| d.host(HostChange::Idle(Some(Duration::from_secs(5))))),
                C::EMPTY,
            ),
            (
                "the focus lost",
                Box::new(|d| d.window(false, false, false)),
                C::EMPTY,
            ),
            (
                "notifications available",
                Box::new(|d| d.host(HostChange::Notifications(false))),
                C::SETTINGS,
            ),
            ("time alone", Box::new(|d| d.wait(1_000)), C::EMPTY),
        ],
    );
}

#[test]
fn files_viewers_and_menus() {
    check(
        at_general,
        vec![
            (
                "open a picture",
                files(FileAction::OpenImage {
                    channel: id(GENERAL),
                    message: id(10),
                    file: id(70),
                }),
                C::VIEWER,
            ),
            (
                "open a picture that is not there",
                files(FileAction::OpenImage {
                    channel: id(GENERAL),
                    message: id(10),
                    file: id(71),
                }),
                C::EMPTY,
            ),
            (
                "step without a viewer",
                files(FileAction::StepViewer(Step::Last)),
                C::EMPTY,
            ),
            ("close no viewer", files(FileAction::CloseViewer), C::EMPTY),
            (
                "fetch a picture",
                files(FileAction::FetchImage {
                    channel: id(GENERAL),
                    file: picture(),
                }),
                C::EMPTY,
            ),
            (
                "make a file of the feed public",
                files(FileAction::SetPublic {
                    channel: id(GENERAL),
                    file: id(70),
                    public: true,
                }),
                C::CHAT_FEED,
            ),
            (
                "open a zip",
                files(FileAction::Open {
                    channel: id(GENERAL),
                    file: Attachment {
                        content_type: "application/zip".into(),
                        filename: "a.zip".into(),
                        kind: AttachmentKind::File,
                        ..picture()
                    },
                    from: OpenedFrom::Feed,
                }),
                C::EMPTY,
            ),
            (
                "open the bell",
                act(Action::OpenMenu(OpenMenu::Bell)),
                C::OVERLAY | C::INBOX,
            ),
            (
                "open the emoji picker",
                act(Action::OpenMenu(OpenMenu::Emoji {
                    channel: id(GENERAL),
                    message: None,
                })),
                C::OVERLAY,
            ),
            (
                "clear the bell",
                act(Action::Desk(DeskAction::ClearBell)),
                C::INBOX,
            ),
            (
                "bring the window",
                act(Action::Desk(DeskAction::OpenWindow)),
                C::DESKTOP,
            ),
        ],
    );
    let at_files = || {
        let mut desk = Desk::connected();
        desk.tab(TabAction::OpenFiles(id(GENERAL)));
        assert_eq!(desk.fronts(), [Content::Files(id(GENERAL))]);
        desk
    };
    check(
        at_files,
        vec![
            (
                "search",
                files(FileAction::Search {
                    channel: id(GENERAL),
                    query: "a".into(),
                }),
                C::FILES,
            ),
            (
                "the same filter",
                files(FileAction::Filter {
                    channel: id(GENERAL),
                    filter: FileFilter::All,
                }),
                C::EMPTY,
            ),
            (
                "another filter",
                files(FileAction::Filter {
                    channel: id(GENERAL),
                    filter: FileFilter::Text,
                }),
                C::FILES,
            ),
            (
                "a message with a file",
                event(ChatEvent::MessageCreated(Message {
                    attachments: vec![picture()],
                    ..message(GENERAL, 20, MIA)
                })),
                C::FILES | C::SIDEBAR,
            ),
        ],
    );
}

#[test]
fn ourselves_the_servers_and_the_settings_pages() {
    check(
        at_general,
        vec![
            (
                "our status",
                act(Action::Me(MeAction::SetStatus(PresenceKind::Away))),
                C::EMPTY,
            ),
            (
                "our status message",
                act(Action::Me(MeAction::SaveStatusMessage {
                    text: "out".into(),
                    clear_after: ClearAfter::Never,
                })),
                C::EMPTY,
            ),
            (
                "too long a one",
                act(Action::Me(MeAction::SaveStatusMessage {
                    text: "x".repeat(13),
                    clear_after: ClearAfter::Never,
                })),
                C::OVERLAY,
            ),
            (
                "record a shortcut",
                act(Action::StartShortcutCapture(AppShortcut::NextTab)),
                C::SETTINGS,
            ),
            (
                "set the shortcuts",
                act(Action::SetShortcuts(Box::default())),
                C::EMPTY,
            ),
            (
                "open the settings",
                act(Action::OpenSettings(SettingsTab::Notifications)),
                C::SETTINGS | C::STAGE | C::DOCK,
            ),
            (
                "a password that cannot be",
                servers(ServerAction::ChangePassword {
                    current: Secret::new("a".into()),
                    password: Secret::new("b".into()),
                    confirm: Secret::new("b".into()),
                }),
                C::SETTINGS,
            ),
            (
                "connect while connected",
                servers(ServerAction::Connect("x".into())),
                C::EMPTY,
            ),
        ],
    );
    check(
        Desk::signed_out,
        vec![
            (
                "the dialog",
                servers(ServerAction::OpenDialog(ServerForm::Login)),
                C::BOOKMARKS,
            ),
            (
                "no dialog to close",
                servers(ServerAction::CloseDialog),
                C::EMPTY,
            ),
            (
                "save a login",
                servers(ServerAction::SaveLogin {
                    form: BookmarkForm {
                        nickname: "a".into(),
                        host: "b".into(),
                        username: "c".into(),
                    },
                    password: Secret::new("d".into()),
                }),
                C::BOOKMARKS | C::SIGN_IN,
            ),
        ],
    );
}

#[test]
fn bytes_that_came_draw_only_what_waits_for_them() {
    let mut desk = at_general();
    desk.act(Action::Files(FileAction::FetchImage {
        channel: id(GENERAL),
        file: picture(),
    }));
    let bytes = || ChatEvent::AttachmentBytes {
        url: "/files/70".into(),
        result: Ok(Arc::from([1_u8])),
    };
    assert_eq!(names(desk.chat(bytes()).changed), ["CHAT_FEED"]);
    assert_eq!(names(desk.chat(bytes()).changed), Vec::<&str>::new());
}
