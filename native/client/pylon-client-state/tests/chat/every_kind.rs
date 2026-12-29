//! Every action, event and host change there is, each with the views it has drawn anew where it
//! does something. The other cases of a kind, above all those where nothing happens, are in
//! `changed`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use jiff::tz::TimeZone;
use pylon_call_api::{
    AccountState, AudioLevel, AudioSettings, CallPhase, CallQuality, CallState, ChangedBy,
    ClientEvent, Cue, DeviceState, DeviceTrouble, Encryption, EventLink, IncomingRing, KeyAction,
    KeyCombo, KeyStatus, Listing, MicLevel, Notice, Optimize, PreferredCodec, Rings, Secret,
    ShareOptions, ShareRequest, ShareSound, ShareState, ShareTarget, TileStats, VideoSource,
    WatchState, WindowBounds,
};
use pylon_chat_api::{
    ActivityError, ActivityProtocolSupport, ActivityRoom, ActivityRoomClosed, ActivityRoomUpdate,
    AdminAnswer, AdminAsk, Attachment, AttachmentKind, AuthReadyKind, Bookmark, ChannelFileEntry,
    ChatCommand, ChatEvent, Embed, EmbedMedia, FileFilter, Group, Message, OverwriteKind,
    Permissions, Poll, PollAnswer, PresenceKind, RequestError, RoomId, UploadSource,
};
use pylon_client_state::activities::{FullscreenTarget, HostWindow, PopoutId, RoomFacts};
use pylon_client_state::admin::{ChannelField, RightState, RolesTab, Tag};
use pylon_client_state::chat::desk::{BookmarkFile, BookmarkForm, NewFile, Step};
use pylon_client_state::chat::layout::{AppShortcut, Content, Side, TabMenuItem};
use pylon_client_state::chat::messages::Edge;
use pylon_client_state::debug::Party;
use pylon_client_state::files::{OpenedFrom, VIEWER_TEXT_BYTES};
use pylon_client_state::polls::{EmojiFor, PollEdit};
use pylon_client_state::profile::{ClearAfter, ProfileDraft};
use pylon_client_state::servers::ServerForm;
use pylon_client_state::{
    Action, ActivityAction, ActivityEvent, ActivityPlayer, AdminAction, Changed as C, ChatAction,
    DebugAction, DeskAction, FileAction, HostChange, InstallCapability, KeySource, MeAction,
    MigrationAction, MigrationHost, OpenMenu, Outcome, PollAction, ServerAction, SettingsTab,
    SharePickerTab, SidebarTab, StartHost, StoredFiles, TabAction, UpdateStatus, UpdaterAction,
    UpdaterHost, VideoState, WindowHost,
};

use crate::access::{OWNER, holding};
use crate::activities::{
    self, a_room, embed, in_a_room, join, opened, play, playing, with_a_video, with_activities,
};
use crate::changed::{at_general, names, picture};
use crate::common::{live_share, remote_video, screen};
use crate::polls::{dialog, option, poll, poll_limits, poll_message};
use crate::support::*;

/// Names the kind of a value, and lists all kinds. A kind that is left out does not compile, and
/// one no case is about fails the test.
macro_rules! kinds {
    ($of:ident, $name:ident, $all:ident: $($variant:ident)+) => {
        fn $name(value: &$of) -> &'static str {
            match value {
                $($of::$variant { .. } => stringify!($variant),)+
            }
        }

        const $all: &[&str] = &[$(stringify!($variant)),+];
    };
}

kinds!(Action, action_kind, ACTIONS:
    SignIn RequestSignOut Quit SelectSidebarTab SetPeopleSearch SelectDm SelectStage
    ToggleChannelCollapsed OpenSettings SelectSettingsTab CloseSettings JoinChannel CallUser
    JoinAndWatch LeaveCall Ring AnswerRing DeclineRing HideIncomingOverlay ToggleMute SetMuted
    ToggleDeafen SetDeafened SetPeerAudio SetStreamAudio ClickTile DoubleClickTile WatchTile
    FocusTile UnfocusTile FocusClientStream ToggleStripCollapsed StagePointerMoved
    SetStageControlFocused ToggleFullscreen ToggleTheatre PopOutStage DockStage FocusPopOut ZoomStream MoveZoom ToggleWindowFullscreen ToggleShare OpenSharePicker
    CloseSharePicker SelectSharePickerTab StartShare RetuneShare PauseShare StopShare ToggleCamera
    StartCamera PauseCamera StopCamera SetAudio SetVideo SetKeys SetSounds SetInterface SetChat
    SetMotion SetAppearance SetPlayer SetGeneral SetNotifications SetShortcuts SetWindowBounds SetLaunchOnStartup SetMicTest ToggleMicTest PreviewCue
    ToggleCallBarExpanded KeyPressed KeyReleased StartKeyCapture CancelKeyCapture KeyCaptured
    ClearKey RetryKey StartShortcutCapture ClearShortcut OpenMenu CloseMenu SetTooltip
    ConfirmDialog CancelDialog DismissNotice RetryVideo Escape Tabs Chat OpenDirect Files Me
    Servers Desk Admin Activity Poll Debug Migration Updater);
kinds!(TabAction, tab_kind, TABS:
    OpenChat OpenFiles OpenProfile OpenTraffic Open Activate FocusPane Pin Unpin Close CloseOthers
    CloseToRight ClosePane Reopen Move Split SetSplit Drag Shortcut Menu);
kinds!(ChatAction, chat_kind, CHAT:
    AtBottom DividerSeen LoadOlder LoadNewer RetryLoad MarkRead JumpToUnread JumpToPresent JumpTo
    Landed OpenSearch Search StepSearch CloseSearch Reply CancelReply React LoadReactors StartEdit
    EditLast EditTyped CancelEdit SaveEdit AskDelete Typed Send CancelSend Attach RemoveFile MoveFile
    EditFile SaveFile CancelFileEdit Poke);
kinds!(FileAction, file_kind, FILES:
    Search Filter LoadMore Reload SetPublic AskDelete Delete OpenImage OpenEmbed Open StepViewer ShowSource
    CloseViewer FetchImage FetchPreview ForgetImage Download);
kinds!(MeAction, me_kind, ME_ACTIONS:
    SetStatus SaveStatusMessage ClearStatusMessage SetName SetAbout SetAvatar Typed);
kinds!(ServerAction, server_kind, SERVERS:
    Connect PasswordRead PasswordTyped CancelPassword Delete OpenDialog OpenInvite SwitchForm
    CloseDialog Probe SaveLogin SaveEdit Register Recover ChangePassword);
kinds!(DeskAction, desk_kind, DESK:
    ClearBell ClearInbox OpenNotice OpenAlert NotificationClicked NotificationGone SendTest Say
    OpenWindow StartedAgain);
kinds!(PollAction, poll_kind, POLLS:
    Open Edit Save Cancel Remove PickEmoji ChooseEmoji Vote Unvote OpenAddOption EditAddOption
    AddOption CancelAddOption AskRemoveOption AskClose ShowVoters MoreVoters HideVoters);
kinds!(AdminAction, admin_kind, ADMIN_ACTIONS:
    Ask OpenRoles ShowRoles CloseRoles OpenAddChannel CreateChannel AskDeleteChannel DeleteChannel
    CloseDialog ToggleFilter ClearFilter CloseResetCode OpenEditor TypeEditor SaveEditor CloseEditor
    EditOverwrite SetRight SaveOverwrite CloseOverwrite CreateInvite);
kinds!(ActivityAction, activity_kind, ACTIVITIES:
    Open Join AskEnd PlayInline StopInline WatchTogether PopOut PopOutInline BringBack ClosePopout
    FocusPopout ToggleFullscreen LeaveFullscreen SetPlayer);
kinds!(ActivityEvent, activity_event_kind, ACTIVITY_EVENTS:
    Catalogue Opened Joined EndFailed VideoAdded Session Audible Fullscreen);
kinds!(DebugAction, debug_kind, DEBUG_ACTIONS: ShowOnTiles OpenConnectionInfo Filter);
kinds!(MigrationAction, migration_kind, MIGRATION_ACTIONS:
    DismissDeviceResetNotice DismissServersDecryptFailedNotice DeleteOldElectronData);
kinds!(UpdaterAction, updater_kind, UPDATER_ACTIONS:
    CheckForUpdates DownloadUpdate RestartAndInstall DismissLaunchPrompt OpenReleaseNotes DismissApplyErrorBanner);
kinds!(ClientEvent, call_event_kind, CALL_EVENTS:
    Account Directory Call Video Speaking LocalSound LocalTalking Quality Encryption Rings Devices
    Settings Share Camera ShareSources SoundApps MicLevel TileStats DebugStats ChannelChanged
    VoiceTransition Avatar Notice VideoOutputLost Heartbeat Ended);
kinds!(ChatEvent, chat_event_kind, CHAT_EVENTS:
    SessionOpened SessionClosed ServerLimits ServerProbed AccountAuthReady AccountAuthFailed
    PasswordChanged ReadyChat ExtrasSynced ExtraChanged NewUserJoined MemberKicked MemberBanned
    ChannelUpdated LatestPage OlderPage NewerPage AroundPage MessageCreated MessageUpdated
    MessageDeleted ReactionChanged ReactorsLoaded ReadStateUpdated TypingStarted DmOpened
    PokeResult UploadProgress SendDone SendFailed EditFailed DeleteFailed ReactionFailed
    SelfPatchFailed PresenceFailed ServerError AttachmentBytes TextPreviewLoaded DownloadProgress
    DownloadFinished ChannelFilesPage FileOpResult AdminDone RosterReady TagsChanged
    ChannelAdminChanged GroupChanged BanLifted PollDone PollChanged PollMine ActivitySupport
    ActivityRoomOpened ActivityRoomUpdated ActivityRoomClosed);
kinds!(HostChange, host_kind, HOST_CHANGES:
    Video NewLayer PictureSize Window Start Migration Updater Key Zone TwelveHour Notifications Idle AppVersion LaunchOnStartup);

/// What a case does, made on the desk it is done on.
type Make<T> = Box<dyn Fn(&mut Desk) -> T>;

struct Case<T> {
    on: fn() -> Desk,
    make: Make<T>,
    bits: C,
}

/// A case whose value depends on the desk: a tab's number, a request's.
fn made<T>(on: fn() -> Desk, make: impl Fn(&mut Desk) -> T + 'static, bits: C) -> Case<T> {
    Case {
        on,
        make: Box::new(make),
        bits,
    }
}

fn case<T: Clone + 'static>(on: fn() -> Desk, value: T, bits: C) -> Case<T> {
    made(on, move |_| value.clone(), bits)
}

/// Runs every case on a desk of its own, compares the bits, and sees that no kind is left out.
fn check<T>(
    cases: Vec<Case<T>>,
    all: &[&str],
    kind: impl Fn(&T) -> &'static str,
    run: impl Fn(&mut Desk, T) -> Outcome,
) {
    let mut wrong = Vec::new();
    let mut seen = BTreeSet::new();
    for case in cases {
        let mut desk = (case.on)();
        let value = (case.make)(&mut desk);
        let what = kind(&value);
        seen.insert(what);
        let out = run(&mut desk, value);
        if out.changed != case.bits {
            wrong.push(format!(
                "{what}: {:?}, not {:?}",
                names(out.changed),
                names(case.bits)
            ));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    let missing: Vec<_> = all.iter().filter(|kind| !seen.contains(*kind)).collect();
    assert!(missing.is_empty(), "no case for {missing:?}");
}

// ── Where the cases happen ─────────────────────────────────────────────────

fn general() -> pylon_call_api::ChannelId {
    id(GENERAL)
}

fn secret(text: &str) -> Secret {
    Secret::new(text.into())
}

/// Signed out, with one saved server.
fn signed_out() -> Desk {
    Desk::with_files(StoredFiles {
        bookmarks: BookmarkFile {
            bookmarks: vec![Bookmark {
                id: "b1".into(),
                nickname: "Home".into(),
                host: HOST.into(),
                username: "chris".into(),
            }],
        },
        ..StoredFiles::default()
    })
}

fn server(desk: &mut Desk, action: ServerAction) -> Outcome {
    desk.act(Action::Servers(action))
}

fn form() -> BookmarkForm {
    BookmarkForm {
        nickname: "a".into(),
        host: "b".into(),
        username: "c".into(),
    }
}

/// The dialog that saves a login.
fn login_dialog() -> Desk {
    let mut desk = signed_out();
    server(&mut desk, ServerAction::OpenDialog(ServerForm::Login));
    desk
}

fn register() -> ServerAction {
    ServerAction::Register {
        form: form(),
        password: secret("long enough"),
        confirm: secret("long enough"),
        invite: String::new(),
    }
}

/// In General's call with its chat in front and two streams.
fn in_call() -> Desk {
    let mut desk = at_general();
    desk.join(GENERAL);
    desk.event(ClientEvent::Video(vec![
        remote_video(MIA, VideoSource::Screen, WatchState::Yes),
        remote_video(ANA, VideoSource::Screen, WatchState::Yes),
    ]));
    desk.wait(3_000);
    desk
}

/// The same with the streams in front.
fn at_the_stage() -> Desk {
    let mut desk = in_call();
    desk.act(Action::SelectStage);
    desk.wait(1_000);
    desk
}

fn stream_focused() -> Desk {
    let mut desk = at_the_stage();
    desk.act(Action::FocusTile(screen(MIA)));
    desk
}

fn stream_zoomed() -> Desk {
    let mut desk = stream_focused();
    let size = HostChange::PictureSize(screen(MIA), (1920, 1080));
    desk.host(size);
    desk.act(Action::ZoomStream {
        closer: true,
        at: (1.0, 1.0),
    });
    desk
}

fn picking_a_share() -> Desk {
    let mut desk = at_the_stage();
    desk.act(Action::OpenSharePicker { replacing: false });
    desk
}

/// Sharing our screen and showing our camera.
fn sharing() -> Desk {
    let mut desk = at_the_stage();
    desk.event(ClientEvent::Share(live_share(Some(1), false)));
    desk.event(ClientEvent::Camera(live_share(Some(2), false)));
    desk
}

fn ring() -> Rings {
    Rings {
        incoming: vec![IncomingRing {
            channel: id(MIA_DM),
            caller: id(MIA),
            deadline_unix_ms: START_MS + 60_000,
        }],
        outgoing: None,
    }
}

/// Mia rings, and an earlier call of hers was missed.
fn ringing() -> Desk {
    let mut desk = at_general();
    desk.event(ClientEvent::Notice(Notice::MissedCall {
        channel: id(MIA_DM),
        caller: id(MIA),
    }));
    desk.event(ClientEvent::Rings(ring()));
    desk
}

fn in_the_audio_settings() -> Desk {
    let mut desk = at_general();
    desk.act(Action::OpenSettings(SettingsTab::Audio));
    desk
}

fn menu_open() -> Desk {
    let mut desk = at_general();
    desk.act(Action::OpenMenu(OpenMenu::Status));
    desk
}

fn recording_a_key() -> Desk {
    let mut desk = at_general();
    desk.act(Action::StartKeyCapture(KeyAction::Mute));
    desk
}

fn asked_to_delete() -> Desk {
    let mut desk = at_general();
    desk.say(ChatAction::AskDelete {
        channel: general(),
        message: id(11),
    });
    desk
}

/// General pinned, and Games in front as the preview behind it.
fn two_tabs() -> Desk {
    let mut desk = at_general();
    let tab = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(tab));
    desk.open_with(GAMES, vec![message(GAMES, 5, MIA)]);
    desk.wait(1_000);
    desk
}

/// General and Games beside each other, Games' pane the active one.
fn two_panes() -> Desk {
    let mut desk = two_tabs();
    let tab = desk.tab_of(&chat_of(GAMES));
    let out = desk.tab(TabAction::Split {
        tab,
        side: Side::Right,
    });
    let held = vec![message(GENERAL, 11, ME)];
    desk.answer_latest(GENERAL, held, &out.chat);
    desk.wait(1_000);
    desk
}

/// General with three pages of history around what is shown, and an unread message.
fn long_chat() -> Desk {
    let mut desk = Desk::connected();
    desk.ready(&[(GENERAL, Some(40), Some(39))]);
    let out = desk.open(GENERAL);
    let req_id = latest_request(&out);
    let newest = (31..=40).rev().map(|n| message(GENERAL, n, MIA)).collect();
    desk.chat(ChatEvent::LatestPage {
        req_id,
        channel: general(),
        result: Ok((newest, false)),
    });
    desk.wait(1_000);
    desk
}

/// The same after a jump to an old message, with newer ones not loaded.
fn far_back() -> Desk {
    let mut desk = long_chat();
    let out = desk.say(ChatAction::JumpTo {
        channel: general(),
        message: id(10),
    });
    let req_id = request(&out, |command| match command {
        ChatCommand::LoadAround { req_id, .. } => Some(*req_id),
        _ => None,
    });
    let around = (8..=12).rev().map(|n| message(GENERAL, n, MIA)).collect();
    desk.chat(ChatEvent::AroundPage {
        req_id,
        channel: general(),
        around: id(10),
        result: Ok((around, false, false)),
    });
    desk
}

fn searching() -> Desk {
    let mut desk = at_general();
    desk.say(ChatAction::OpenSearch);
    desk.say(ChatAction::Search {
        channel: general(),
        query: "m1".into(),
    });
    desk
}

fn replying() -> Desk {
    let mut desk = at_general();
    desk.say(ChatAction::Reply {
        channel: general(),
        message: id(10),
    });
    desk
}

fn editing() -> Desk {
    let mut desk = at_general();
    desk.say(ChatAction::StartEdit {
        channel: general(),
        message: id(11),
    });
    desk
}

/// A message on its way.
fn sending() -> (Desk, u64) {
    let mut desk = at_general();
    let out = desk.say(ChatAction::Send {
        channel: general(),
        text: "hi".into(),
    });
    let req_id = request(&out, |command| match command {
        ChatCommand::SendMessage { req_id, .. } => Some(*req_id),
        _ => None,
    });
    (desk, req_id)
}

/// Two files wait in the composer.
fn files_waiting() -> Desk {
    let mut desk = at_general();
    let file = |name: &str| NewFile {
        source: UploadSource::Path(PathBuf::from(name)),
        name: name.into(),
        content_type: "text/plain".into(),
        size: 1,
    };
    desk.say(ChatAction::Attach {
        channel: general(),
        files: vec![file("a"), file("b")],
    });
    desk
}

fn waiting_file(desk: &Desk, at: usize) -> u64 {
    desk.model.chat.pending_files(&general())[at].id
}

fn a_file_dialog() -> Desk {
    let mut desk = files_waiting();
    let file = waiting_file(&desk, 0);
    desk.say(ChatAction::EditFile {
        channel: general(),
        file,
    });
    desk
}

fn notes() -> Attachment {
    Attachment {
        id: id(71),
        filename: "a.md".into(),
        content_type: "text/markdown".into(),
        url: "/files/71".into(),
        kind: AttachmentKind::File,
        ..picture()
    }
}

fn file_row(file: Attachment) -> ChannelFileEntry {
    ChannelFileEntry {
        file,
        message_id: id(10),
        uploader_id: id(ME),
        uploaded_at_ms: START_MS,
    }
}

/// General's Files tab, its first page asked for.
fn files_loading() -> (Desk, u64) {
    let mut desk = Desk::connected();
    let out = desk.tab(TabAction::OpenFiles(general()));
    let req_id = request(&out, |command| match command {
        ChatCommand::ListChannelFiles { req_id, .. } => Some(*req_id),
        _ => None,
    });
    desk.wait(1_000);
    (desk, req_id)
}

/// The same with a file listed and more to come.
fn at_files() -> Desk {
    let (mut desk, req_id) = files_loading();
    desk.chat(ChatEvent::ChannelFilesPage {
        req_id,
        channel: general(),
        before: None,
        result: Ok((vec![file_row(picture())], true)),
    });
    desk
}

/// A picture open over the chat, with another to step to.
fn a_picture_open() -> Desk {
    let mut desk = at_general();
    let second = Attachment {
        id: id(72),
        url: "/files/72".into(),
        ..picture()
    };
    desk.arrives(Message {
        attachments: vec![second],
        ..message(GENERAL, 12, MIA)
    });
    desk.act(Action::Files(FileAction::OpenImage {
        channel: general(),
        message: id(12),
        file: id(72),
    }));
    desk
}

fn notes_open() -> Desk {
    let mut desk = at_general();
    desk.act(Action::Files(FileAction::Open {
        channel: general(),
        file: notes(),
        from: OpenedFrom::Feed,
    }));
    desk
}

/// A mention in another channel and a DM came while the window was away: the bell, the inbox and
/// the desktop have them.
fn told() -> Desk {
    let mut desk = at_general();
    desk.window(false, false, false);
    desk.arrives(mentioning_us(GAMES, 20, MIA));
    desk.arrives(message(MIA_DM, 21, MIA));
    desk.window(true, false, false);
    desk.wait(7_000);
    desk
}

fn mias_profile() -> Desk {
    let mut desk = at_general();
    desk.tab(TabAction::OpenProfile(id(MIA)));
    desk.wait(1_000);
    desk
}

/// The number of the request `find` is after, the last one of its kind.
fn request(out: &Outcome, find: impl Fn(&ChatCommand) -> Option<u64>) -> u64 {
    let mut commands = out.chat.iter().rev();
    commands
        .find_map(|(_, command)| find(command))
        .expect("it was asked for")
}

fn latest_request(out: &Outcome) -> u64 {
    request(out, |command| match command {
        ChatCommand::LoadLatest { req_id, .. } => Some(*req_id),
        _ => None,
    })
}

// ── The cases ──────────────────────────────────────────────────────────────

/// What our own mute and deafen look like, the tray's icon among it.
const VOICE: C = C::DOCK
    .union(C::SIDEBAR)
    .union(C::CALL_BAR)
    .union(C::DESKTOP);

fn share_options() -> ShareOptions {
    ShareOptions {
        fps: 30,
        height: 1080,
        optimize: Optimize::Motion,
        codec: PreferredCodec::Automatic,
        sound: ShareSound::Off,
    }
}

#[test]
fn every_action_of_the_call_and_the_window() {
    let loud = AudioLevel {
        gain: 1.5,
        muted: false,
    };
    let f9 = || KeyCombo::parse("F9").unwrap();
    // The settings, the talk key and the like answer with a new `Settings`; so nothing is drawn
    // anew by asking for them.
    let answered = C::EMPTY;
    let cases = vec![
        case(
            signed_out,
            Action::SignIn {
                server: HOST.into(),
                user: "chris".into(),
                password: secret("pw"),
            },
            C::SIGN_IN,
        ),
        case(in_call, Action::RequestSignOut, C::OVERLAY),
        case(at_general, Action::Quit, C::DOCK | C::BANNER),
        case(
            at_general,
            Action::SelectSidebarTab(SidebarTab::People),
            C::SIDEBAR,
        ),
        case(at_general, Action::SetPeopleSearch("m".into()), C::SIDEBAR),
        case(
            at_general,
            Action::SelectDm(id(MIA_DM)),
            C::TABS | C::CHAT_FEED | C::CALL_BAR | C::STAGE | C::SIDEBAR,
        ),
        case(in_call, Action::SelectStage, C::TABS),
        case(
            at_general,
            Action::ToggleChannelCollapsed(general()),
            C::SIDEBAR,
        ),
        // The menu that was open goes with it.
        case(
            menu_open,
            Action::OpenSettings(SettingsTab::Audio),
            C::SETTINGS | C::STAGE | C::DOCK | C::METER | C::OVERLAY,
        ),
        case(
            in_the_audio_settings,
            Action::SelectSettingsTab(SettingsTab::Keys),
            C::SETTINGS | C::METER,
        ),
        case(
            in_the_audio_settings,
            Action::CloseSettings,
            C::SETTINGS | C::STAGE | C::DOCK | C::METER,
        ),
        case(
            at_general,
            Action::JoinChannel(id(GAMES)),
            C::SIDEBAR | C::CALL_BAR,
        ),
        case(
            at_general,
            Action::CallUser(id(MIA)),
            C::TABS | C::CHAT_FEED | C::SIDEBAR | C::CALL_BAR,
        ),
        case(
            at_general,
            Action::JoinAndWatch {
                channel: id(GAMES),
                client: id(MIA),
            },
            C::SIDEBAR | C::CALL_BAR,
        ),
        case(in_call, Action::LeaveCall, C::DOCK | C::CALL_BAR),
        case(
            in_call,
            Action::Ring {
                channel: general(),
                clients: vec![id(BEN)],
            },
            C::CALL_BAR,
        ),
        case(
            ringing,
            Action::AnswerRing(id(MIA_DM)),
            C::OVERLAY | C::CALL_BAR | C::STAGE | C::TABS | C::CHAT_FEED | C::SIDEBAR | C::INBOX,
        ),
        case(
            ringing,
            Action::DeclineRing(id(MIA_DM)),
            C::OVERLAY | C::SIDEBAR,
        ),
        case(ringing, Action::HideIncomingOverlay, C::OVERLAY),
        case(at_general, Action::ToggleMute, VOICE),
        case(at_general, Action::SetMuted(true), VOICE),
        case(at_general, Action::ToggleDeafen, VOICE),
        case(at_general, Action::SetDeafened(true), VOICE),
        case(
            in_call,
            Action::SetPeerAudio {
                client: id(MIA),
                level: loud,
            },
            answered,
        ),
        case(
            in_call,
            Action::SetStreamAudio {
                client: id(MIA),
                level: loud,
            },
            answered,
        ),
        case(at_the_stage, Action::ClickTile(screen(MIA)), C::STAGE),
        case(
            at_the_stage,
            Action::DoubleClickTile(screen(MIA)),
            C::STAGE | C::TABS,
        ),
        case(
            at_the_stage,
            Action::WatchTile {
                tile: screen(MIA),
                on: false,
            },
            C::STAGE,
        ),
        case(at_the_stage, Action::FocusTile(screen(MIA)), C::STAGE),
        case(stream_focused, Action::UnfocusTile, C::STAGE),
        case(
            in_call,
            Action::FocusClientStream(id(MIA)),
            C::STAGE | C::CALL_BAR | C::TABS,
        ),
        case(at_the_stage, Action::ToggleStripCollapsed, C::STAGE),
        case(at_the_stage, Action::StagePointerMoved, C::STAGE),
        case(at_the_stage, Action::SetStageControlFocused(true), C::STAGE),
        case(at_the_stage, Action::ToggleFullscreen, C::STAGE | C::TABS),
        case(at_the_stage, Action::ToggleTheatre, C::STAGE | C::TABS),
        case(
            at_the_stage,
            Action::PopOutStage,
            C::STAGE | C::TABS | C::CALL_BAR,
        ),
        made(
            at_the_stage,
            |desk| {
                desk.act(Action::PopOutStage);
                Action::DockStage
            },
            C::STAGE | C::TABS | C::CALL_BAR,
        ),
        case(at_the_stage, Action::FocusPopOut, answered),
        case(
            stream_zoomed,
            Action::ZoomStream {
                closer: true,
                at: (0.5, 0.5),
            },
            C::STAGE,
        ),
        case(stream_zoomed, Action::MoveZoom { to: (0.0, 0.0) }, C::STAGE),
        case(at_general, Action::ToggleWindowFullscreen, C::STAGE),
        case(at_the_stage, Action::ToggleShare, C::OVERLAY),
        case(
            at_the_stage,
            Action::OpenSharePicker { replacing: false },
            C::OVERLAY,
        ),
        case(picking_a_share, Action::CloseSharePicker, C::OVERLAY),
        case(
            picking_a_share,
            Action::SelectSharePickerTab(SharePickerTab::Apps),
            C::OVERLAY,
        ),
        case(
            picking_a_share,
            Action::StartShare(ShareRequest {
                target: ShareTarget::AskTheDesktop,
                options: share_options(),
            }),
            C::DOCK | C::OVERLAY,
        ),
        // The share and the camera tell of themselves with `Share` and `Camera`.
        case(sharing, Action::RetuneShare(share_options()), answered),
        case(sharing, Action::PauseShare(true), answered),
        case(sharing, Action::StopShare, answered),
        case(sharing, Action::ToggleCamera, answered),
        case(at_the_stage, Action::StartCamera, answered),
        case(sharing, Action::PauseCamera(true), answered),
        case(sharing, Action::StopCamera, answered),
        case(
            at_general,
            Action::SetAudio(AudioSettings::default()),
            answered,
        ),
        case(at_general, Action::SetVideo(Default::default()), answered),
        case(at_general, Action::SetKeys(Default::default()), answered),
        case(at_general, Action::SetSounds(Default::default()), answered),
        // Shown before it is saved: a drag of the sidebar's edge follows the pointer.
        made(
            at_general,
            |desk| {
                let mut interface = desk.model.core.settings.interface.clone();
                interface.sidebar_width = 300.0;
                Action::SetInterface(interface)
            },
            C::SIDEBAR | C::SETTINGS,
        ),
        case(at_general, Action::SetChat(Default::default()), answered),
        case(at_general, Action::SetMotion(Default::default()), answered),
        case(
            at_general,
            Action::SetAppearance(Default::default()),
            answered,
        ),
        case(at_general, Action::SetPlayer(Default::default()), answered),
        case(at_general, Action::SetGeneral(Default::default()), answered),
        case(
            at_general,
            Action::SetNotifications(Default::default()),
            answered,
        ),
        case(at_general, Action::SetShortcuts(Box::default()), answered),
        case(
            at_general,
            Action::SetWindowBounds(Some(WindowBounds {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
                maximized: false,
            })),
            answered,
        ),
        case(at_general, Action::SetLaunchOnStartup(true), C::EMPTY),
        case(
            in_the_audio_settings,
            Action::SetMicTest(true),
            C::SETTINGS | C::METER,
        ),
        // Our own ring is dark while we hear ourselves.
        made(
            in_the_audio_settings,
            |desk| {
                desk.event(ClientEvent::LocalSound(true));
                Action::ToggleMicTest
            },
            C::SETTINGS | C::METER | C::SIDEBAR | C::CALL_BAR,
        ),
        case(at_general, Action::PreviewCue(Cue::Error), C::EMPTY),
        case(
            at_general,
            Action::ToggleCallBarExpanded,
            C::CALL_BAR | C::SETTINGS,
        ),
        case(
            at_general,
            Action::KeyPressed {
                action: KeyAction::Mute,
                source: KeySource::Global,
            },
            VOICE,
        ),
        case(
            at_general,
            Action::KeyReleased {
                action: KeyAction::Mute,
                source: KeySource::Global,
            },
            C::EMPTY,
        ),
        case(
            at_general,
            Action::StartKeyCapture(KeyAction::Mute),
            C::SETTINGS,
        ),
        case(recording_a_key, Action::CancelKeyCapture, C::SETTINGS),
        case(recording_a_key, Action::KeyCaptured(f9()), C::SETTINGS),
        case(
            recording_a_key,
            Action::ClearKey(KeyAction::Mute),
            C::SETTINGS,
        ),
        case(at_general, Action::RetryKey(KeyAction::Mute), C::SETTINGS),
        case(
            at_general,
            Action::StartShortcutCapture(AppShortcut::NextTab),
            C::SETTINGS,
        ),
        case(
            at_general,
            Action::ClearShortcut(AppShortcut::NextTab),
            C::SETTINGS,
        ),
        case(
            at_general,
            Action::OpenMenu(OpenMenu::ServerMenu),
            C::OVERLAY,
        ),
        case(menu_open, Action::CloseMenu, C::OVERLAY),
        case(at_general, Action::SetTooltip(Some("a".into())), C::OVERLAY),
        case(asked_to_delete, Action::ConfirmDialog, C::OVERLAY),
        case(asked_to_delete, Action::CancelDialog, C::OVERLAY),
        made(
            at_general,
            |desk| {
                desk.act(Action::Desk(DeskAction::Say("a".into())));
                Action::DismissNotice(desk.model.ui.notices[0].id)
            },
            C::OVERLAY,
        ),
        case(at_general, Action::RetryVideo, C::EMPTY),
        case(menu_open, Action::Escape, C::OVERLAY),
        case(
            at_general,
            Action::OpenDirect(id(MIA)),
            C::TABS | C::CHAT_FEED,
        ),
    ];
    // Those that hold others have a table of their own.
    let nested = [
        "Tabs",
        "Chat",
        "Files",
        "Me",
        "Servers",
        "Desk",
        "Admin",
        "Activity",
        "Poll",
        "Debug",
        "Migration",
        "Updater",
    ];
    let all: Vec<&str> = ACTIONS
        .iter()
        .copied()
        .filter(|kind| !nested.contains(kind))
        .collect();
    check(cases, &all, action_kind, |desk, action| desk.act(action));
}

#[test]
fn every_action_of_the_debug_views() {
    // The setting is the call core's to change: it comes back as an event.
    let cases = vec![
        case(at_general, DebugAction::ShowOnTiles(true), C::EMPTY),
        case(at_general, DebugAction::OpenConnectionInfo, C::TABS),
        case(at_general, DebugAction::Filter(Party::You), C::DEBUG),
    ];
    check(cases, DEBUG_ACTIONS, debug_kind, |desk, action| {
        desk.act(Action::Debug(action))
    });
}

#[test]
fn every_action_of_migration() {
    let with_migration = || {
        let mut desk = at_general();
        desk.host(HostChange::Migration(MigrationHost {
            device_reset_notice: true,
            servers_decrypt_failed_notice: true,
            can_delete_old_electron_data: true,
            old_electron_data_path: Some(PathBuf::from("/tmp/old-pylon")),
        }));
        desk
    };
    let cases = vec![
        case(
            with_migration,
            MigrationAction::DismissDeviceResetNotice,
            C::SETTINGS | C::BANNER | C::SIGN_IN,
        ),
        case(
            with_migration,
            MigrationAction::DismissServersDecryptFailedNotice,
            C::SETTINGS | C::BANNER | C::SIGN_IN,
        ),
        case(
            with_migration,
            MigrationAction::DeleteOldElectronData,
            C::EMPTY,
        ),
    ];
    check(cases, MIGRATION_ACTIONS, migration_kind, |desk, action| {
        desk.act(Action::Migration(action))
    });
}

#[test]
fn every_action_of_updater() {
    let with_available = || {
        let mut desk = at_general();
        desk.host(HostChange::Updater(UpdaterHost {
            current_version: "0.2.0".into(),
            install: InstallCapability::AutoInstall,
            status: UpdateStatus::Available {
                version: "0.2.1".into(),
                size: Some(1024),
                notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
                can_install: true,
                read_only_reason: None,
            },
            launch_prompt_visible: true,
            apply_error_banner: Some("The update was cancelled.".into()),
        }));
        desk
    };
    let with_downloaded = || {
        let mut desk = at_general();
        desk.host(HostChange::Updater(UpdaterHost {
            current_version: "0.2.0".into(),
            install: InstallCapability::AutoInstall,
            status: UpdateStatus::Downloaded {
                version: "0.2.1".into(),
                notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
            },
            launch_prompt_visible: true,
            apply_error_banner: None,
        }));
        desk
    };
    let cases = vec![
        case(at_general, UpdaterAction::CheckForUpdates, C::EMPTY),
        case(
            with_available,
            UpdaterAction::DownloadUpdate,
            C::OVERLAY | C::SETTINGS,
        ),
        case(
            with_downloaded,
            UpdaterAction::RestartAndInstall,
            C::OVERLAY | C::SETTINGS,
        ),
        case(
            with_available,
            UpdaterAction::DismissLaunchPrompt {
                dont_show_again: true,
            },
            C::OVERLAY | C::SETTINGS,
        ),
        case(with_available, UpdaterAction::OpenReleaseNotes, C::EMPTY),
        case(
            with_available,
            UpdaterAction::DismissApplyErrorBanner,
            C::BANNER | C::SETTINGS,
        ),
    ];
    check(cases, UPDATER_ACTIONS, updater_kind, |desk, action| {
        desk.act(Action::Updater(action))
    });
}

/// General in front on a server we own.
fn owner() -> Desk {
    let mut desk = holding(&[OWNER]);
    desk.open_with(GENERAL, vec![message(GENERAL, 10, MIA)]);
    desk.wait(1_000);
    desk
}

fn after(actions: Vec<AdminAction>) -> Desk {
    let mut desk = owner();
    for action in actions {
        desk.act(Action::Admin(action));
    }
    desk
}

fn naming() -> Desk {
    after(vec![AdminAction::OpenEditor {
        channel: general(),
        field: ChannelField::Name,
    }])
}

fn overwriting() -> Desk {
    after(vec![AdminAction::EditOverwrite {
        channel: general(),
        kind: OverwriteKind::User,
        id: id(MIA),
    }])
}

#[test]
fn every_action_of_the_administration() {
    let (channel, field) = (general(), ChannelField::Name);
    let overlay = C::ADMIN | C::OVERLAY;
    let filter = C::ADMIN | C::SIDEBAR;
    let popup = || after(vec![AdminAction::OpenRoles]);
    let adding = || after(vec![AdminAction::OpenAddChannel { after: None }]);
    let deleting = || after(vec![AdminAction::AskDeleteChannel(general())]);
    let filtered = || after(vec![AdminAction::ToggleFilter(Tag::Role(id(2)))]);
    let cases = vec![
        case(
            owner,
            AdminAction::Ask(AdminAsk::DeleteChannel(general())),
            C::ADMIN,
        ),
        case(owner, AdminAction::OpenRoles, overlay),
        case(popup, AdminAction::ShowRoles(RolesTab::Roles), C::ADMIN),
        case(popup, AdminAction::CloseRoles, overlay),
        case(owner, AdminAction::OpenAddChannel { after: None }, overlay),
        case(
            adding,
            AdminAction::CreateChannel {
                name: "a".into(),
                user_limit: String::new(),
            },
            overlay,
        ),
        case(owner, AdminAction::AskDeleteChannel(general()), overlay),
        case(deleting, AdminAction::DeleteChannel, overlay),
        case(deleting, AdminAction::CloseDialog, overlay),
        case(owner, AdminAction::CloseDialog, C::EMPTY),
        case(owner, AdminAction::ToggleFilter(Tag::Role(id(2))), filter),
        case(filtered, AdminAction::ClearFilter, filter),
        case(owner, AdminAction::ClearFilter, C::EMPTY),
        case(owner, AdminAction::CloseResetCode, C::EMPTY),
        case(
            owner,
            AdminAction::OpenEditor {
                channel: channel.clone(),
                field,
            },
            C::ADMIN,
        ),
        case(
            naming,
            AdminAction::TypeEditor {
                channel: channel.clone(),
                field,
                text: "a".into(),
            },
            C::ADMIN,
        ),
        case(
            naming,
            AdminAction::SaveEditor {
                channel: channel.clone(),
                field,
            },
            C::ADMIN,
        ),
        case(
            naming,
            AdminAction::CloseEditor {
                channel: channel.clone(),
                field,
            },
            C::ADMIN,
        ),
        case(
            owner,
            AdminAction::EditOverwrite {
                channel,
                kind: OverwriteKind::User,
                id: id(MIA),
            },
            C::ADMIN,
        ),
        case(
            overwriting,
            AdminAction::SetRight {
                right: Permissions::SPEAK,
                state: RightState::Deny,
            },
            C::ADMIN,
        ),
        case(overwriting, AdminAction::SaveOverwrite, C::ADMIN),
        case(overwriting, AdminAction::CloseOverwrite, C::ADMIN),
        case(
            owner,
            AdminAction::CreateInvite {
                label: String::new(),
                expires_in_ms: 60_000,
                max_uses: String::new(),
            },
            C::ADMIN,
        ),
    ];
    check(cases, ADMIN_ACTIONS, admin_kind, |desk, action| {
        desk.act(Action::Admin(action))
    });
}

#[test]
fn every_action_of_the_tabs() {
    let general_tab = |desk: &Desk| desk.tab_of(&chat_of(GENERAL));
    let games_tab = |desk: &Desk| desk.tab_of(&chat_of(GAMES));
    let another_chat = C::TABS | C::CHAT_FEED;
    let cases = vec![
        case(at_general, TabAction::OpenChat(id(GAMES)), another_chat),
        case(
            at_general,
            TabAction::OpenFiles(id(GAMES)),
            C::TABS | C::FILES,
        ),
        case(
            at_general,
            TabAction::OpenProfile(id(MIA)),
            C::TABS | C::PROFILE,
        ),
        case(at_general, TabAction::OpenTraffic, C::TABS),
        case(at_general, TabAction::Open(Content::Bans), C::TABS),
        made(
            two_tabs,
            move |desk| TabAction::Activate(general_tab(desk)),
            another_chat,
        ),
        made(
            two_panes,
            move |desk| {
                let pane = desk.model.chat.layout.pane_of(general_tab(desk));
                TabAction::FocusPane(pane.unwrap().id)
            },
            C::TABS,
        ),
        made(
            at_general,
            move |desk| TabAction::Pin(general_tab(desk)),
            C::TABS,
        ),
        // It takes the place of the preview tab there was.
        made(
            two_tabs,
            move |desk| TabAction::Unpin(general_tab(desk)),
            another_chat,
        ),
        made(
            two_tabs,
            move |desk| TabAction::Close(games_tab(desk)),
            another_chat,
        ),
        made(
            two_tabs,
            move |desk| TabAction::CloseOthers(general_tab(desk)),
            another_chat,
        ),
        made(
            two_tabs,
            move |desk| TabAction::CloseToRight(general_tab(desk)),
            another_chat,
        ),
        made(two_panes, |desk| TabAction::ClosePane(desk.pane()), C::TABS),
        made(
            two_tabs,
            move |desk| {
                let tab = games_tab(desk);
                desk.tab(TabAction::Close(tab));
                TabAction::Reopen
            },
            another_chat,
        ),
        made(
            two_tabs,
            move |desk| TabAction::Move {
                tab: games_tab(desk),
                pane: desk.pane(),
                index: 0,
            },
            C::TABS,
        ),
        // The chat behind the tab that moved comes to the front of its pane.
        made(
            two_tabs,
            move |desk| TabAction::Split {
                tab: games_tab(desk),
                side: Side::Right,
            },
            another_chat,
        ),
        case(two_panes, TabAction::SetSplit(0.4), C::TABS),
        made(
            at_general,
            move |desk| TabAction::Drag(Some(general_tab(desk))),
            C::TABS,
        ),
        case(
            two_tabs,
            TabAction::Shortcut(AppShortcut::NextTab),
            another_chat,
        ),
        made(
            two_tabs,
            move |desk| TabAction::Menu {
                tab: games_tab(desk),
                item: TabMenuItem::Close,
            },
            another_chat,
        ),
    ];
    check(cases, TABS, tab_kind, |desk, action| desk.tab(action));
}

#[test]
fn every_action_of_a_chat() {
    let feed = C::CHAT_FEED;
    let cases = vec![
        made(
            long_chat,
            |desk| ChatAction::AtBottom {
                pane: desk.pane(),
                channel: general(),
                at_bottom: true,
            },
            C::EMPTY,
        ),
        // It was at the bottom, so that the chat is read now: the divider's bar and the row.
        made(
            long_chat,
            |desk| {
                desk.at_bottom(GENERAL);
                ChatAction::DividerSeen {
                    channel: general(),
                    after: id(39),
                }
            },
            feed | C::SIDEBAR,
        ),
        case(long_chat, ChatAction::LoadOlder(general()), feed),
        case(far_back, ChatAction::LoadNewer(general()), feed),
        case(
            at_general,
            ChatAction::RetryLoad {
                channel: general(),
                edge: Edge::Latest,
            },
            feed,
        ),
        case(
            long_chat,
            ChatAction::MarkRead(general()),
            feed | C::SIDEBAR,
        ),
        case(long_chat, ChatAction::JumpToUnread(general()), feed),
        case(far_back, ChatAction::JumpToPresent(general()), feed),
        case(
            long_chat,
            ChatAction::JumpTo {
                channel: general(),
                message: id(33),
            },
            feed,
        ),
        made(
            far_back,
            |desk| {
                let landing = desk.model.chat.messages.landing(&general());
                ChatAction::Landed {
                    channel: general(),
                    nonce: landing.expect("it jumped").nonce,
                }
            },
            feed,
        ),
        case(at_general, ChatAction::OpenSearch, feed),
        case(
            searching,
            ChatAction::Search {
                channel: general(),
                query: "m10".into(),
            },
            feed,
        ),
        case(
            searching,
            ChatAction::StepSearch {
                channel: general(),
                delta: 1,
            },
            feed,
        ),
        case(searching, ChatAction::CloseSearch(general()), feed),
        case(
            at_general,
            ChatAction::Reply {
                channel: general(),
                message: id(10),
            },
            C::COMPOSER,
        ),
        case(replying, ChatAction::CancelReply(general()), C::COMPOSER),
        case(
            at_general,
            ChatAction::React {
                channel: general(),
                message: id(10),
                emoji: "👍".into(),
            },
            feed,
        ),
        // Who reacted is shown when the answer comes.
        case(
            at_general,
            ChatAction::LoadReactors {
                channel: general(),
                message: id(10),
                emoji: "👍".into(),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ChatAction::StartEdit {
                channel: general(),
                message: id(11),
            },
            feed,
        ),
        case(
            at_general,
            ChatAction::EditLast {
                channel: general(),
                text: String::new(),
            },
            feed,
        ),
        // The box is the view's.
        case(
            editing,
            ChatAction::EditTyped {
                channel: general(),
                text: "x".into(),
            },
            C::EMPTY,
        ),
        case(editing, ChatAction::CancelEdit(general()), feed),
        case(
            editing,
            ChatAction::SaveEdit {
                channel: general(),
                text: "other".into(),
            },
            feed,
        ),
        case(
            at_general,
            ChatAction::AskDelete {
                channel: general(),
                message: id(11),
            },
            C::OVERLAY,
        ),
        // The box is the view's.
        case(
            at_general,
            ChatAction::Typed {
                channel: general(),
                text: "x".into(),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ChatAction::Send {
                channel: general(),
                text: "x".into(),
            },
            C::COMPOSER | C::TABS,
        ),
        made(
            at_general,
            |desk| {
                let (sending, req_id) = sending();
                *desk = sending;
                ChatAction::CancelSend(req_id)
            },
            C::COMPOSER,
        ),
        case(
            at_general,
            ChatAction::Attach {
                channel: general(),
                files: vec![NewFile {
                    source: UploadSource::Path(PathBuf::from("a")),
                    name: "a".into(),
                    content_type: "text/plain".into(),
                    size: 1,
                }],
            },
            C::COMPOSER,
        ),
        made(
            files_waiting,
            |desk| ChatAction::RemoveFile {
                channel: general(),
                file: waiting_file(desk, 0),
            },
            C::COMPOSER,
        ),
        made(
            files_waiting,
            |desk| ChatAction::MoveFile {
                channel: general(),
                file: waiting_file(desk, 0),
                to: 1,
            },
            C::COMPOSER,
        ),
        made(
            files_waiting,
            |desk| ChatAction::EditFile {
                channel: general(),
                file: waiting_file(desk, 0),
            },
            C::COMPOSER,
        ),
        case(
            a_file_dialog,
            ChatAction::SaveFile {
                name: "c".into(),
                description: String::new(),
                public: false,
            },
            C::COMPOSER,
        ),
        case(a_file_dialog, ChatAction::CancelFileEdit, C::COMPOSER),
        case(
            at_general,
            ChatAction::Poke {
                client: id(MIA),
                note: String::new(),
            },
            C::EMPTY,
        ),
    ];
    check(cases, CHAT, chat_kind, |desk, action| desk.say(action));
}

#[test]
fn every_action_on_files() {
    let cases = vec![
        case(
            at_files,
            FileAction::Search {
                channel: general(),
                query: "a".into(),
            },
            C::FILES,
        ),
        case(
            at_files,
            FileAction::Filter {
                channel: general(),
                filter: FileFilter::Text,
            },
            C::FILES,
        ),
        case(at_files, FileAction::LoadMore(general()), C::FILES),
        case(at_files, FileAction::Reload(general()), C::FILES),
        case(
            at_files,
            FileAction::SetPublic {
                channel: general(),
                file: id(70),
                public: true,
            },
            C::FILES,
        ),
        case(
            at_files,
            FileAction::AskDelete {
                channel: general(),
                file: id(70),
                name: "a.png".into(),
            },
            C::OVERLAY,
        ),
        // In a feed the file is on its message.
        case(
            at_general,
            FileAction::Delete {
                channel: general(),
                file: id(70),
            },
            C::CHAT_FEED,
        ),
        case(
            at_general,
            FileAction::OpenImage {
                channel: general(),
                message: id(10),
                file: id(70),
            },
            C::VIEWER,
        ),
        case(
            with_a_preview,
            FileAction::OpenEmbed {
                channel: general(),
                message: id(12),
                embed: 0,
            },
            C::VIEWER,
        ),
        case(
            at_files,
            FileAction::Open {
                channel: general(),
                file: picture(),
                from: OpenedFrom::FilesTab,
            },
            C::VIEWER,
        ),
        case(
            a_picture_open,
            FileAction::StepViewer(Step::Older),
            C::VIEWER,
        ),
        case(notes_open, FileAction::ShowSource(true), C::VIEWER),
        case(a_picture_open, FileAction::CloseViewer, C::VIEWER),
        case(
            at_general,
            FileAction::FetchImage {
                channel: general(),
                file: picture(),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            FileAction::FetchPreview {
                channel: general(),
                file: notes(),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            FileAction::ForgetImage { url: picture().url },
            C::EMPTY,
        ),
        case(at_general, download(), C::CHAT_FEED),
    ];
    check(cases, FILES, file_kind, |desk, action| {
        desk.act(Action::Files(action))
    });
}

/// A link preview with a picture came last.
fn with_a_preview() -> Desk {
    let mut desk = at_general();
    let mut linked = message(GENERAL, 12, MIA);
    linked.embeds.push(Embed {
        title: None,
        description: None,
        url: None,
        image: Some(EmbedMedia {
            url: "https://a.example/i.png".into(),
            width: None,
            height: None,
        }),
        thumbnail: None,
        video: None,
    });
    desk.arrives(linked);
    desk
}

/// A poll of ours came last, with a vote and an option that was added.
fn at_a_poll() -> Desk {
    let mut desk = at_general();
    desk.chat(ChatEvent::ServerLimits(poll_limits()));
    let mut held = poll(1);
    held.custom = true;
    held.answers.pop();
    held.answers[0].count = 1;
    held.answers.push(option(3, "Sushi", 0));
    held.answers[1].custom = true;
    held.voters = 1;
    held.mine = Some(vec![id(1)]);
    desk.arrives(poll_message(GENERAL, 12, ME, held));
    desk
}

fn on_poll(desk: &mut Desk, action: PollAction) -> Outcome {
    desk.act(Action::Poll(action))
}

fn making_a_poll() -> Desk {
    let mut desk = at_a_poll();
    dialog(GENERAL)(&mut desk);
    desk
}

fn a_poll_waits() -> Desk {
    let mut desk = making_a_poll();
    on_poll(&mut desk, PollAction::Save);
    desk
}

fn first_row(desk: &Desk) -> EmojiFor {
    let dialog = desk.model.polls.dialog.as_ref().expect("the dialog");
    EmojiFor::Row(dialog.form.options[0].key)
}

fn picking_an_emoji() -> Desk {
    let mut desk = making_a_poll();
    let row = first_row(&desk);
    on_poll(&mut desk, PollAction::PickEmoji(row));
    desk
}

fn add_field(desk: &mut Desk) -> PollAction {
    PollAction::OpenAddOption {
        pane: desk.pane(),
        channel: general(),
        message: id(12),
    }
}

fn adding_an_option() -> Desk {
    let mut desk = at_a_poll();
    let open = add_field(&mut desk);
    on_poll(&mut desk, open);
    on_poll(&mut desk, PollAction::EditAddOption("Tea".into()));
    desk
}

fn voters(desk: &mut Desk) -> PollAction {
    PollAction::ShowVoters {
        pane: desk.pane(),
        channel: general(),
        message: id(12),
        answer: id(1),
    }
}

fn voters_open() -> Desk {
    let mut desk = at_a_poll();
    let show = voters(&mut desk);
    on_poll(&mut desk, show);
    desk
}

/// The page did not come.
fn voters_failed() -> Desk {
    let mut desk = at_a_poll();
    let show = voters(&mut desk);
    let out = on_poll(&mut desk, show);
    let req_id = request(&out, |command| match command {
        ChatCommand::Poll { req_id, .. } => Some(*req_id),
        _ => None,
    });
    desk.chat(ChatEvent::PollDone {
        req_id,
        channel: general(),
        message: id(12),
        result: Err(refused(500, "")),
    });
    desk
}

#[test]
fn every_action_on_polls() {
    let (channel, message) = (general, || id(12));
    let cases = vec![
        case(at_a_poll, PollAction::Open(general()), C::OVERLAY),
        case(
            making_a_poll,
            PollAction::Edit(PollEdit::Multi(true)),
            C::OVERLAY,
        ),
        case(making_a_poll, PollAction::Save, C::OVERLAY | C::COMPOSER),
        case(making_a_poll, PollAction::Cancel, C::OVERLAY),
        case(a_poll_waits, PollAction::Remove(general()), C::COMPOSER),
        made(
            making_a_poll,
            |desk| PollAction::PickEmoji(first_row(desk)),
            C::OVERLAY,
        ),
        case(
            picking_an_emoji,
            PollAction::ChooseEmoji(Some("🍕".into())),
            C::OVERLAY,
        ),
        case(
            at_a_poll,
            PollAction::Vote {
                channel: channel(),
                message: message(),
                answer: id(3),
            },
            C::CHAT_FEED,
        ),
        case(
            at_a_poll,
            PollAction::Unvote {
                channel: channel(),
                message: message(),
                answer: id(1),
            },
            C::CHAT_FEED,
        ),
        made(at_a_poll, add_field, C::CHAT_FEED),
        case(
            adding_an_option,
            PollAction::EditAddOption("a".into()),
            C::CHAT_FEED,
        ),
        case(adding_an_option, PollAction::AddOption, C::CHAT_FEED),
        case(adding_an_option, PollAction::CancelAddOption, C::CHAT_FEED),
        case(
            at_a_poll,
            PollAction::AskRemoveOption {
                channel: channel(),
                message: message(),
                answer: id(3),
            },
            C::OVERLAY,
        ),
        case(
            at_a_poll,
            PollAction::AskClose {
                channel: channel(),
                message: message(),
            },
            C::OVERLAY,
        ),
        made(at_a_poll, voters, C::CHAT_FEED),
        case(voters_failed, PollAction::MoreVoters, C::CHAT_FEED),
        case(voters_open, PollAction::HideVoters, C::CHAT_FEED),
    ];
    check(cases, POLLS, poll_kind, on_poll);
}

fn download() -> FileAction {
    FileAction::Download {
        channel: general(),
        url: picture().url,
        filename: "a.png".into(),
        dest: PathBuf::from("/tmp/a.png"),
    }
}

/// What we change about ourselves is drawn when the server says so.
#[test]
fn every_action_on_ourselves() {
    let cases = vec![
        case(
            at_general,
            MeAction::SetStatus(PresenceKind::Away),
            C::EMPTY,
        ),
        case(
            at_general,
            MeAction::SaveStatusMessage {
                text: "out".into(),
                clear_after: ClearAfter::Never,
            },
            C::EMPTY,
        ),
        case(at_general, MeAction::ClearStatusMessage, C::EMPTY),
        case(at_general, MeAction::SetName("a".into()), C::EMPTY),
        case(at_general, MeAction::SetAbout("a".into()), C::EMPTY),
        case(at_general, MeAction::SetAvatar(None), C::EMPTY),
        case(
            at_general,
            MeAction::Typed(ProfileDraft::Name(Some("a".into()))),
            C::EMPTY,
        ),
    ];
    check(cases, ME_ACTIONS, me_kind, |desk, action| {
        desk.act(Action::Me(action))
    });
}

#[test]
fn every_action_on_the_saved_servers() {
    let b1 = || "b1".to_owned();
    let cases = vec![
        case(signed_out, ServerAction::Connect(b1()), C::BOOKMARKS),
        made(
            signed_out,
            move |desk| {
                server(desk, ServerAction::Connect(b1()));
                ServerAction::PasswordRead {
                    bookmark: b1(),
                    password: Some(secret("pw")),
                }
            },
            C::BOOKMARKS | C::SIGN_IN,
        ),
        case(
            signed_out,
            ServerAction::PasswordTyped {
                bookmark: b1(),
                password: secret("pw"),
            },
            C::BOOKMARKS | C::SIGN_IN,
        ),
        made(
            signed_out,
            move |desk| {
                server(desk, ServerAction::Connect(b1()));
                let unknown = ServerAction::PasswordRead {
                    bookmark: b1(),
                    password: None,
                };
                server(desk, unknown);
                ServerAction::CancelPassword
            },
            C::BOOKMARKS,
        ),
        case(signed_out, ServerAction::Delete(b1()), C::BOOKMARKS),
        case(
            signed_out,
            ServerAction::OpenDialog(ServerForm::Edit(b1())),
            C::BOOKMARKS,
        ),
        case(
            signed_out,
            ServerAction::OpenInvite {
                host: None,
                code: "c".into(),
            },
            C::BOOKMARKS,
        ),
        case(
            login_dialog,
            ServerAction::SwitchForm(ServerForm::Register),
            C::BOOKMARKS,
        ),
        case(login_dialog, ServerAction::CloseDialog, C::BOOKMARKS),
        case(login_dialog, ServerAction::Probe("b".into()), C::BOOKMARKS),
        case(
            login_dialog,
            ServerAction::SaveLogin {
                form: form(),
                password: secret("pw"),
            },
            C::BOOKMARKS | C::SIGN_IN,
        ),
        made(
            signed_out,
            move |desk| {
                server(desk, ServerAction::OpenDialog(ServerForm::Edit(b1())));
                ServerAction::SaveEdit {
                    form: form(),
                    password: None,
                }
            },
            C::BOOKMARKS,
        ),
        made(
            signed_out,
            |desk| {
                server(desk, ServerAction::OpenDialog(ServerForm::Register));
                register()
            },
            C::BOOKMARKS,
        ),
        made(
            signed_out,
            |desk| {
                server(desk, ServerAction::OpenDialog(ServerForm::Recover));
                ServerAction::Recover {
                    host: "b".into(),
                    username: "c".into(),
                    code: secret("code"),
                    password: secret("long enough"),
                    confirm: secret("long enough"),
                }
            },
            C::BOOKMARKS,
        ),
        case(at_general, change_password(), C::SETTINGS),
    ];
    check(cases, SERVERS, server_kind, |desk, action| {
        desk.act(Action::Servers(action))
    });
}

fn change_password() -> ServerAction {
    ServerAction::ChangePassword {
        current: secret("old password"),
        password: secret("new password"),
        confirm: secret("new password"),
    }
}

#[test]
fn every_action_around_the_window() {
    // The panel closes, the chat comes to the front, and its notification leaves the desktop.
    let opened = C::OVERLAY | C::INBOX | C::TABS | C::CHAT_FEED | C::DESKTOP;
    let cases = vec![
        case(told, DeskAction::ClearBell, C::INBOX),
        case(told, DeskAction::ClearInbox, C::INBOX),
        made(
            told,
            |desk| {
                desk.act(Action::OpenMenu(OpenMenu::Bell));
                DeskAction::OpenNotice(desk.model.chat.bell.entries()[0].id)
            },
            opened,
        ),
        made(
            told,
            |desk| {
                desk.act(Action::OpenMenu(OpenMenu::Inbox));
                DeskAction::OpenAlert(desk.model.chat.inbox.alerts()[0].id)
            },
            opened,
        ),
        case(
            told,
            DeskAction::NotificationClicked {
                key: format!("dm:{MIA_DM}"),
            },
            C::DESKTOP | C::INBOX | C::TABS | C::CHAT_FEED,
        ),
        case(
            told,
            DeskAction::NotificationGone {
                key: format!("dm:{MIA_DM}"),
            },
            C::EMPTY,
        ),
        case(at_general, DeskAction::SendTest, C::SETTINGS | C::DESKTOP),
        case(at_general, DeskAction::Say("a".into()), C::OVERLAY),
        case(at_general, DeskAction::OpenWindow, C::DESKTOP),
        case(
            at_general,
            DeskAction::StartedAgain {
                invite: Some((None, "abcd".into())),
            },
            C::DESKTOP | C::BOOKMARKS,
        ),
    ];
    check(cases, DESK, desk_kind, |desk, action| {
        desk.act(Action::Desk(action))
    });
}

#[test]
fn every_event_of_the_call_core() {
    let everywhere = C::DOCK | C::SIDEBAR | C::CALL_BAR | C::STAGE;
    let cases = vec![
        // The connection to the server was lost, which the desktop is told of too.
        case(
            at_general,
            ClientEvent::Account(AccountState::Online {
                me: id(ME),
                server: HOST.into(),
                link: EventLink::Offline,
            }),
            C::SIDEBAR | C::CALL_BAR | C::BANNER,
        ),
        made(
            at_general,
            |desk| {
                let mut directory = (*desk.model.core.directory).clone();
                directory.voice.insert(id(MIA), voice_info(id(GAMES)));
                ClientEvent::Directory(Arc::new(directory))
            },
            C::SIDEBAR | C::CALL_BAR | C::STAGE | C::OVERLAY,
        ),
        // The call brings its two tabs.
        case(
            at_general,
            ClientEvent::Call(CallState {
                phase: CallPhase::Connected { channel: general() },
                ..CallState::default()
            }),
            everywhere | C::TABS,
        ),
        case(
            in_call,
            ClientEvent::Video(Vec::new()),
            C::STAGE | C::SIDEBAR | C::CALL_BAR,
        ),
        case(
            in_call,
            ClientEvent::Speaking(vec![id(MIA)]),
            C::SIDEBAR | C::CALL_BAR,
        ),
        case(
            in_call,
            ClientEvent::LocalSound(true),
            C::SIDEBAR | C::CALL_BAR | C::DESKTOP,
        ),
        made(
            in_call,
            |desk| {
                desk.act(Action::SetMuted(true));
                ClientEvent::LocalTalking(true)
            },
            C::OVERLAY,
        ),
        case(
            in_call,
            ClientEvent::Quality(Some(CallQuality::default())),
            C::DOCK,
        ),
        case(
            in_call,
            ClientEvent::Encryption(Encryption {
                failed: true,
                ..Encryption::default()
            }),
            C::DOCK,
        ),
        case(
            at_general,
            ClientEvent::Rings(ring()),
            C::OVERLAY | C::CALL_BAR | C::SIDEBAR,
        ),
        // The trouble stands under the channel we are in.
        case(
            in_call,
            ClientEvent::Devices(DeviceState {
                input_trouble: Some(DeviceTrouble::Denied),
                ..DeviceState::default()
            }),
            C::SETTINGS | C::SIDEBAR | C::CALL_BAR,
        ),
        made(
            at_general,
            |desk| {
                let mut settings = (*desk.model.core.settings).clone();
                settings.video.share_fps = 5;
                ClientEvent::Settings(Arc::new(settings))
            },
            C::SETTINGS,
        ),
        case(
            in_call,
            ClientEvent::Share(live_share(Some(1), false)),
            everywhere,
        ),
        case(
            in_call,
            ClientEvent::Camera(ShareState::Starting),
            everywhere,
        ),
        case(
            picking_a_share,
            ClientEvent::ShareSources(Listing::Loading),
            C::OVERLAY,
        ),
        case(
            picking_a_share,
            ClientEvent::SoundApps(Listing::Loading),
            C::OVERLAY,
        ),
        case(
            in_the_audio_settings,
            ClientEvent::MicLevel(MicLevel {
                level: 1.0,
                ..MicLevel::default()
            }),
            C::METER,
        ),
        case(
            in_call,
            ClientEvent::TileStats(vec![TileStats {
                tile: screen(MIA),
                width: None,
                height: None,
                fps: 1.0,
                hardware: None,
                codec: String::new(),
            }]),
            C::STAGE,
        ),
        case(
            in_call,
            ClientEvent::ChannelChanged {
                from: Some(general()),
                to: Some(id(GAMES)),
                by: ChangedBy::Us,
            },
            everywhere,
        ),
        case(
            at_general,
            ClientEvent::VoiceTransition {
                client: id(MIA),
                from: Some(id(GENERAL)),
                to: Some(id(GAMES)),
                reason: None,
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ClientEvent::Avatar {
                client: id(MIA),
                source: "a".into(),
                bytes: None,
            },
            C::SIDEBAR | C::STAGE | C::CALL_BAR | C::OVERLAY,
        ),
        case(
            at_general,
            ClientEvent::Notice(Notice::RingLimited("a".into())),
            C::OVERLAY,
        ),
        case(
            in_call,
            ClientEvent::VideoOutputLost("a".into()),
            C::STAGE | C::BANNER,
        ),
        case(
            at_general,
            ClientEvent::DebugStats(Arc::default()),
            C::EMPTY,
        ),
        case(at_general, ClientEvent::Heartbeat, C::EMPTY),
        case(at_general, ClientEvent::Ended, C::EMPTY),
    ];
    check(cases, CALL_EVENTS, call_event_kind, |desk, event| {
        desk.event(event)
    });
}

#[test]
fn every_event_of_the_chat_core() {
    let feed = C::CHAT_FEED;
    let lost = || RequestError::NoAnswer("lost".into());
    let status = |text: &str| {
        let text = text.to_owned();
        extra(move |extra| extra.status_message = Some(text))
    };
    let extras = [(id(MIA), status("out"))].into_iter().collect();
    let cases = vec![
        // The badge is set for the first time.
        made(
            signed_out,
            |desk| {
                desk.account(EventLink::Connected);
                desk.epoch += 1;
                ChatEvent::SessionOpened { me: id(ME) }
            },
            feed | C::COMPOSER | C::DESKTOP,
        ),
        case(at_general, ChatEvent::SessionClosed, C::ALL),
        case(
            at_general,
            ChatEvent::ServerLimits(limits()),
            C::COMPOSER | C::PROFILE,
        ),
        made(
            login_dialog,
            |desk| {
                let out = server(desk, ServerAction::Probe("b".into()));
                let req_id = request(&out, |command| match command {
                    ChatCommand::ProbeServer { req_id, .. } => Some(*req_id),
                    _ => None,
                });
                ChatEvent::ServerProbed {
                    req_id,
                    result: Err(RequestError::NoAnswer("lost".into())),
                }
            },
            C::BOOKMARKS,
        ),
        made(
            signed_out,
            |desk| ChatEvent::AccountAuthReady {
                req_id: registering_on(desk),
                host: "b".into(),
                username: "c".into(),
                refresh_token: pylon_chat_api::Secret::new("t".into()),
                kind: AuthReadyKind::Registered,
            },
            C::BOOKMARKS | C::OVERLAY,
        ),
        made(
            signed_out,
            |desk| ChatEvent::AccountAuthFailed {
                req_id: registering_on(desk),
                error: refused(409, "username_taken"),
            },
            C::BOOKMARKS,
        ),
        made(
            at_general,
            |desk| {
                let out = desk.act(Action::Servers(change_password()));
                let req_id = request(&out, |command| match command {
                    ChatCommand::ChangePassword { req_id, .. } => Some(*req_id),
                    _ => None,
                });
                ChatEvent::PasswordChanged {
                    req_id,
                    result: Ok(()),
                }
            },
            C::SETTINGS | C::OVERLAY,
        ),
        // Another channel is unread, and a DM waits.
        case(
            at_general,
            ChatEvent::ReadyChat {
                was_resync: false,
                read_states: [(general(), Some(id(11)))].into_iter().collect(),
                channel_last_message: [
                    (general(), Some(id(11))),
                    (id(GAMES), Some(id(12))),
                    (id(MIA_DM), Some(id(13))),
                ]
                .into_iter()
                .collect(),
                extras: Default::default(),
                rooms: Vec::new(),
                server_clock_offset_ms: None,
            },
            C::SIDEBAR | C::INBOX | C::DESKTOP,
        ),
        // A status message is in the tooltip of its row.
        case(at_general, ChatEvent::ExtrasSynced(extras), C::SIDEBAR),
        case(
            mias_profile,
            ChatEvent::ExtraChanged {
                client: id(MIA),
                extra: status("back"),
            },
            C::PROFILE | C::SIDEBAR,
        ),
        case(
            at_general,
            ChatEvent::NewUserJoined {
                client: id(9),
                name: "Otter".into(),
                at_unix_ms: START_MS,
            },
            C::INBOX,
        ),
        case(
            at_general,
            ChatEvent::MemberKicked {
                client: id(MIA),
                name: "Mia".into(),
                reason: None,
                at_unix_ms: START_MS,
            },
            C::TRAFFIC,
        ),
        case(
            at_general,
            ChatEvent::MemberBanned {
                client: id(MIA),
                name: "Mia".into(),
                reason: None,
                at_unix_ms: START_MS,
            },
            C::TRAFFIC,
        ),
        case(
            at_general,
            ChatEvent::ChannelUpdated {
                channel: id(GAMES),
                created: true,
                last_message_id: None,
            },
            C::TRAFFIC,
        ),
        made(
            at_general,
            |desk| {
                let out = desk.say(ChatAction::RetryLoad {
                    channel: general(),
                    edge: Edge::Latest,
                });
                ChatEvent::LatestPage {
                    req_id: latest_request(&out),
                    channel: general(),
                    result: Ok((vec![message(GENERAL, 11, ME)], true)),
                }
            },
            feed,
        ),
        made(
            long_chat,
            |desk| {
                let out = desk.say(ChatAction::LoadOlder(general()));
                let (req_id, before) = out
                    .chat
                    .iter()
                    .find_map(|(_, command)| match command {
                        ChatCommand::LoadOlder { req_id, before, .. } => {
                            Some((*req_id, before.clone()))
                        }
                        _ => None,
                    })
                    .unwrap();
                ChatEvent::OlderPage {
                    req_id,
                    channel: general(),
                    before,
                    result: Ok((vec![message(GENERAL, 30, MIA)], true)),
                }
            },
            feed,
        ),
        made(
            far_back,
            |desk| {
                let out = desk.say(ChatAction::LoadNewer(general()));
                let (req_id, after) = out
                    .chat
                    .iter()
                    .find_map(|(_, command)| match command {
                        ChatCommand::LoadNewer { req_id, after, .. } => {
                            Some((*req_id, after.clone()))
                        }
                        _ => None,
                    })
                    .unwrap();
                ChatEvent::NewerPage {
                    req_id,
                    channel: general(),
                    after,
                    result: Ok((vec![message(GENERAL, 13, MIA)], false)),
                }
            },
            feed,
        ),
        made(
            long_chat,
            |desk| {
                let out = desk.say(ChatAction::JumpTo {
                    channel: general(),
                    message: id(10),
                });
                let req_id = request(&out, |command| match command {
                    ChatCommand::LoadAround { req_id, .. } => Some(*req_id),
                    _ => None,
                });
                ChatEvent::AroundPage {
                    req_id,
                    channel: general(),
                    around: id(10),
                    result: Ok((vec![message(GENERAL, 10, MIA)], false, false)),
                }
            },
            feed,
        ),
        case(
            at_general,
            ChatEvent::MessageCreated(message(GENERAL, 20, MIA)),
            feed,
        ),
        case(
            at_general,
            ChatEvent::MessageUpdated {
                channel: general(),
                message: Message {
                    content: "other".into(),
                    ..message(GENERAL, 10, MIA)
                },
            },
            feed,
        ),
        case(
            at_general,
            ChatEvent::MessageDeleted {
                channel: general(),
                message_id: id(10),
                last_message_id: Some(id(11)),
            },
            feed,
        ),
        case(at_general, reaction(), feed),
        made(
            at_general,
            |desk| {
                desk.chat(reaction());
                desk.say(ChatAction::LoadReactors {
                    channel: general(),
                    message: id(10),
                    emoji: "👍".into(),
                });
                ChatEvent::ReactorsLoaded {
                    channel: general(),
                    message_id: id(10),
                    emoji: "👍".into(),
                    expected_count: 1,
                    result: Ok(vec![id(ANA)]),
                }
            },
            feed,
        ),
        // Read on another device: the DM's alert goes with it.
        made(
            told,
            |_| ChatEvent::ReadStateUpdated {
                channel: id(MIA_DM),
                last_acknowledged_message_id: Some(id(21)),
            },
            C::SIDEBAR | C::INBOX | C::DESKTOP,
        ),
        case(
            at_general,
            ChatEvent::TypingStarted {
                channel: general(),
                client: id(MIA),
                at_unix_ms: START_MS + 1_000,
            },
            C::TYPING,
        ),
        case(
            at_general,
            ChatEvent::DmOpened {
                recipient: id(MIA),
                result: Ok(id(MIA_DM)),
            },
            C::TABS | feed,
        ),
        case(
            at_general,
            ChatEvent::PokeResult {
                client: id(MIA),
                result: Ok(id(MIA_DM)),
            },
            C::TABS | feed,
        ),
        made(
            at_general,
            |desk| {
                let (sending, req_id) = sending();
                *desk = sending;
                ChatEvent::UploadProgress {
                    req_id,
                    sent: 1,
                    total: 2,
                }
            },
            C::COMPOSER,
        ),
        made(
            at_general,
            |desk| {
                let (sending, req_id) = sending();
                *desk = sending;
                ChatEvent::SendDone {
                    req_id,
                    channel: general(),
                    message_id: id(12),
                }
            },
            C::COMPOSER,
        ),
        made(
            at_general,
            move |desk| {
                let (sending, req_id) = sending();
                *desk = sending;
                ChatEvent::SendFailed {
                    req_id,
                    channel: general(),
                    error: lost(),
                }
            },
            C::COMPOSER | C::OVERLAY,
        ),
        case(
            at_general,
            ChatEvent::EditFailed {
                req_id: 1,
                channel: general(),
                error: lost(),
            },
            C::OVERLAY,
        ),
        case(
            at_general,
            ChatEvent::DeleteFailed {
                req_id: 1,
                channel: general(),
                error: lost(),
            },
            C::OVERLAY,
        ),
        made(
            at_general,
            move |desk| {
                desk.say(ChatAction::React {
                    channel: general(),
                    message: id(10),
                    emoji: "👍".into(),
                });
                ChatEvent::ReactionFailed {
                    channel: general(),
                    message_id: id(10),
                    emoji: "👍".into(),
                    added: true,
                    error: lost(),
                }
            },
            feed | C::OVERLAY,
        ),
        case(
            at_general,
            ChatEvent::SelfPatchFailed {
                field: "nickname",
                error: lost(),
            },
            C::OVERLAY,
        ),
        case(
            at_general,
            ChatEvent::PresenceFailed {
                message: "a".into(),
            },
            C::OVERLAY,
        ),
        case(
            at_general,
            ChatEvent::ServerError {
                code: String::new(),
                message: "a".into(),
            },
            C::OVERLAY,
        ),
        case(
            a_picture_open,
            ChatEvent::AttachmentBytes {
                url: "/files/72".into(),
                result: Ok(Arc::from([1_u8])),
            },
            C::VIEWER,
        ),
        case(
            notes_open,
            ChatEvent::TextPreviewLoaded {
                file_id: id(71),
                max_bytes: VIEWER_TEXT_BYTES,
                result: Ok(("a".into(), false)),
            },
            C::VIEWER,
        ),
        made(
            at_general,
            |desk| ChatEvent::DownloadProgress {
                req_id: downloading(desk),
                received: 1,
                total: None,
            },
            feed,
        ),
        made(
            at_general,
            |desk| ChatEvent::DownloadFinished {
                req_id: downloading(desk),
                filename: "a.png".into(),
                result: Ok(PathBuf::from("/tmp/a.png")),
            },
            feed,
        ),
        made(
            at_files,
            |desk| {
                let (loading, req_id) = files_loading();
                *desk = loading;
                ChatEvent::ChannelFilesPage {
                    req_id,
                    channel: general(),
                    before: None,
                    result: Ok((Vec::new(), false)),
                }
            },
            C::FILES,
        ),
        case(
            at_files,
            ChatEvent::FileOpResult {
                channel: general(),
                file_id: id(70),
                result: Ok(()),
            },
            C::FILES,
        ),
        // An answer nobody waits for, a roster that says nothing new, and a poll whose message is
        // none.
        case(
            at_general,
            ChatEvent::AdminDone {
                req_id: 1,
                result: Ok(AdminAnswer::Done),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ChatEvent::RosterReady {
                tags: Default::default(),
                channels: Default::default(),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ChatEvent::TagsChanged {
                client: id(MIA),
                tags: Default::default(),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ChatEvent::ChannelAdminChanged {
                channel: general(),
                admin: Default::default(),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ChatEvent::GroupChanged {
                group: Group {
                    id: id(42),
                    name: "a".into(),
                    icon: None,
                },
                gone: false,
            },
            C::ROSTER | C::SIDEBAR,
        ),
        case(at_general, ChatEvent::BanLifted(id(MIA)), C::EMPTY),
        case(
            at_general,
            ChatEvent::PollDone {
                req_id: 1,
                channel: general(),
                message: id(10),
                result: Err(lost()),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ChatEvent::PollChanged {
                channel: general(),
                message: id(10),
                poll: Poll {
                    generation: 1,
                    question: "a".into(),
                    answers: Vec::new(),
                    multi: false,
                    custom: false,
                    anonymous: false,
                    voters: 0,
                    expires_at_ms: 0,
                    closed_at_ms: None,
                    mine: None,
                },
            },
            C::EMPTY,
        ),
        case(
            at_a_poll,
            ChatEvent::PollDone {
                req_id: 1,
                channel: general(),
                message: id(12),
                result: Ok(PollAnswer::Poll(poll(2))),
            },
            C::CHAT_FEED,
        ),
        case(
            at_a_poll,
            ChatEvent::PollChanged {
                channel: general(),
                message: id(12),
                poll: poll(2),
            },
            C::CHAT_FEED,
        ),
        case(
            at_a_poll,
            ChatEvent::PollMine {
                channel: general(),
                message: id(12),
                generation: 2,
                answers: vec![id(3)],
            },
            C::CHAT_FEED,
        ),
        case(
            at_general,
            ChatEvent::PollMine {
                channel: general(),
                message: id(10),
                generation: 1,
                answers: Vec::new(),
            },
            C::EMPTY,
        ),
        case(
            at_general,
            ChatEvent::ActivitySupport(ActivityProtocolSupport {
                activities: Some(vec![1]),
            }),
            C::ACTIVITIES,
        ),
        case(
            at_general,
            ChatEvent::ActivityRoomOpened(ActivityRoom {
                id: room_id(),
                channel_id: general(),
                activity_id: "chess".into(),
                creator: id(MIA),
                clients: Vec::new(),
                opened_at: START_MS,
                detail: None,
            }),
            C::ACTIVITIES,
        ),
        case(
            room_listed,
            ChatEvent::ActivityRoomUpdated(ActivityRoomUpdate {
                room_id: room_id(),
                channel_id: general(),
                clients: vec![id(MIA)],
                detail: Some("Move 3".into()),
            }),
            C::ACTIVITIES,
        ),
        case(
            room_listed,
            ChatEvent::ActivityRoomClosed(ActivityRoomClosed {
                room_id: room_id(),
                channel_id: general(),
            }),
            C::ACTIVITIES,
        ),
    ];
    check(cases, CHAT_EVENTS, chat_event_kind, |desk, event| {
        desk.chat(event)
    });
}

fn room_id() -> RoomId {
    activities::room_id("r1")
}

fn room_listed() -> Desk {
    let mut desk = with_activities();
    opened(&mut desk, a_room("r1", GENERAL, "chess", ME));
    desk
}

/// In the room, which has a window of its own.
fn room_popped_out() -> Desk {
    let mut desk = in_a_room();
    activities::activity(&mut desk, ActivityAction::PopOut(room_id()));
    desk
}

fn popout_of_room(desk: &Desk) -> PopoutId {
    let popout = desk.model.activities.popout_of(&room_id());
    popout.expect("a window")
}

#[test]
fn every_action_on_an_activity() {
    let of_room = || FullscreenTarget::Activity(room_id());
    let cases = vec![
        // Whether it opens is known only with the answer.
        case(
            with_activities,
            ActivityAction::Open {
                channel: general(),
                activity_id: "chess".into(),
            },
            C::EMPTY,
        ),
        case(room_listed, ActivityAction::Join(room_id()), C::EMPTY),
        case(room_listed, ActivityAction::AskEnd(room_id()), C::OVERLAY),
        made(
            with_a_video,
            |desk| ActivityAction::PlayInline {
                pane: desk.pane(),
                embed: embed(GENERAL, 10, 0),
            },
            C::ACTIVITIES,
        ),
        case(playing, ActivityAction::StopInline, C::ACTIVITIES),
        case(
            with_a_video,
            ActivityAction::WatchTogether(embed(GENERAL, 10, 0)),
            C::ACTIVITIES,
        ),
        case(in_a_room, ActivityAction::PopOut(room_id()), C::ACTIVITIES),
        case(playing, ActivityAction::PopOutInline, C::ACTIVITIES),
        made(
            room_popped_out,
            |desk| ActivityAction::BringBack(popout_of_room(desk)),
            C::ACTIVITIES,
        ),
        made(
            room_popped_out,
            |desk| ActivityAction::ClosePopout(popout_of_room(desk)),
            C::ACTIVITIES,
        ),
        // The window itself does it.
        made(
            room_popped_out,
            |desk| ActivityAction::FocusPopout(popout_of_room(desk)),
            C::EMPTY,
        ),
        case(
            in_a_room,
            ActivityAction::ToggleFullscreen(of_room()),
            C::ACTIVITIES | C::STAGE | C::TABS,
        ),
        made(
            in_a_room,
            move |desk| {
                activities::activity(desk, ActivityAction::ToggleFullscreen(of_room()));
                ActivityAction::LeaveFullscreen(HostWindow::Main)
            },
            C::ACTIVITIES | C::STAGE | C::TABS,
        ),
        case(
            at_general,
            ActivityAction::SetPlayer(ActivityPlayer {
                volume: 10,
                ..ActivityPlayer::default()
            }),
            C::ACTIVITIES,
        ),
    ];
    check(cases, ACTIVITIES, activity_kind, activities::activity);
}

#[test]
fn every_event_of_an_activity() {
    let request = |out: &Outcome| activities::request(out);
    let no = || ActivityError::Other("no".into());
    let cases = vec![
        made(
            Desk::connected,
            move |desk| ActivityEvent::Catalogue {
                req_id: request(&activities::support(desk)),
                result: Ok(Vec::new()),
            },
            C::ACTIVITIES,
        ),
        made(
            with_activities,
            move |desk| {
                let open = ActivityAction::Open {
                    channel: general(),
                    activity_id: "chess".into(),
                };
                ActivityEvent::Opened {
                    req_id: request(&activities::activity(desk, open)),
                    result: Ok(a_room("r1", GENERAL, "chess", ME)),
                }
            },
            C::ACTIVITIES | C::TABS,
        ),
        made(
            room_listed,
            move |desk| {
                let join = ActivityAction::Join(room_id());
                ActivityEvent::Joined {
                    req_id: request(&activities::activity(desk, join)),
                    room: room_id(),
                    result: Ok(()),
                }
            },
            C::ACTIVITIES | C::TABS,
        ),
        case(
            room_listed,
            ActivityEvent::EndFailed {
                room: room_id(),
                error: no(),
            },
            C::OVERLAY,
        ),
        made(
            || {
                let mut desk = with_a_video();
                opened(&mut desk, a_room("r1", GENERAL, "watch_together", ME));
                join(&mut desk, "r1");
                desk.open(GENERAL);
                play(&mut desk, embed(GENERAL, 10, 0));
                desk
            },
            move |desk| {
                let watch = ActivityAction::WatchTogether(embed(GENERAL, 10, 0));
                ActivityEvent::VideoAdded {
                    req_id: request(&activities::activity(desk, watch)),
                    result: Ok(()),
                }
            },
            C::ACTIVITIES,
        ),
        case(
            in_a_room,
            ActivityEvent::Session {
                room: room_id(),
                facts: RoomFacts::default(),
            },
            C::ACTIVITIES,
        ),
        made(
            in_a_room,
            |desk| {
                desk.open(GENERAL);
                ActivityEvent::Audible {
                    room: room_id(),
                    on: true,
                }
            },
            C::TABS,
        ),
        case(
            in_a_room,
            ActivityEvent::Fullscreen {
                room: room_id(),
                on: true,
            },
            C::ACTIVITIES | C::STAGE | C::TABS,
        ),
    ];
    check(
        cases,
        ACTIVITY_EVENTS,
        activity_event_kind,
        activities::told,
    );
}

/// Sends a registration from the dialog and returns its request's number.
fn registering_on(desk: &mut Desk) -> u64 {
    server(desk, ServerAction::OpenDialog(ServerForm::Register));
    request(&server(desk, register()), |command| match command {
        ChatCommand::Register { req_id, .. } => Some(*req_id),
        _ => None,
    })
}

fn downloading(desk: &mut Desk) -> u64 {
    let out = desk.act(Action::Files(download()));
    request(&out, |command| match command {
        ChatCommand::DownloadFile { req_id, .. } => Some(*req_id),
        _ => None,
    })
}

fn reaction() -> ChatEvent {
    ChatEvent::ReactionChanged {
        channel: general(),
        message_id: id(10),
        emoji: "👍".into(),
        client: id(ANA),
        added: true,
    }
}

#[test]
fn every_change_of_the_host() {
    let cases = vec![
        case(
            in_call,
            HostChange::Video(VideoState::SafeMode),
            C::STAGE | C::BANNER,
        ),
        case(in_call, HostChange::NewLayer, C::STAGE),
        case(
            in_call,
            HostChange::PictureSize(screen(MIA), (640, 360)),
            C::STAGE,
        ),
        case(
            at_general,
            HostChange::Window(WindowHost {
                focused: true,
                minimised: false,
                fullscreen: true,
            }),
            C::STAGE | C::SIDEBAR | C::DOCK | C::CALL_BAR | C::BANNER,
        ),
        case(
            signed_out,
            HostChange::Start(StartHost {
                resuming_session: true,
                ..StartHost::default()
            }),
            C::SIGN_IN | C::BANNER,
        ),
        case(
            signed_out,
            HostChange::Migration(MigrationHost {
                device_reset_notice: true,
                ..MigrationHost::default()
            }),
            C::SETTINGS | C::BANNER | C::SIGN_IN,
        ),
        case(
            signed_out,
            HostChange::Updater(UpdaterHost {
                current_version: "0.2.0".into(),
                launch_prompt_visible: true,
                ..UpdaterHost::default()
            }),
            C::SETTINGS | C::OVERLAY | C::BANNER,
        ),
        case(
            at_general,
            HostChange::Key(KeyAction::Mute, KeyStatus::Refused),
            C::SETTINGS,
        ),
        case(
            at_general,
            HostChange::Zone(TimeZone::fixed(jiff::tz::offset(2))),
            C::CHAT_FEED | C::FILES | C::TRAFFIC | C::INBOX | C::VIEWER,
        ),
        case(
            at_general,
            HostChange::TwelveHour(true),
            C::CHAT_FEED | C::FILES | C::TRAFFIC | C::INBOX | C::VIEWER,
        ),
        case(at_general, HostChange::Notifications(false), C::SETTINGS),
        case(
            at_general,
            HostChange::Idle(Some(Duration::from_secs(1))),
            C::EMPTY,
        ),
        made(
            at_general,
            |desk| {
                desk.tab(TabAction::OpenProfile(id(ME)));
                HostChange::AppVersion("0.1.10 (Linux)".into())
            },
            C::PROFILE,
        ),
        case(
            at_general,
            HostChange::LaunchOnStartup(Some(true)),
            C::SETTINGS,
        ),
    ];
    check(cases, HOST_CHANGES, host_kind, |desk, change| {
        desk.host(change)
    });
}

#[test]
fn what_a_profile_adds_beyond_the_status_message_leaves_the_sidebar_alone() {
    let mut desk = mias_profile();
    let about = extra(|extra| extra.about = Some("hello".into()));
    let out = desk.chat(ChatEvent::ExtraChanged {
        client: id(MIA),
        extra: about,
    });
    assert_eq!(names(out.changed), ["PROFILE"]);
}

#[test]
fn a_missed_calls_mark_is_drawn_away_though_the_call_back_waits_for_an_answer() {
    let mut desk = ringing();
    desk.join(GENERAL);
    desk.wait(1_000);
    assert!(!desk.model.ui.missed_calls.is_empty());
    let out = desk.act(Action::CallUser(id(MIA)));
    assert!(desk.model.ui.confirm.is_some() && desk.model.ui.missed_calls.is_empty());
    assert!(out.changed.contains(C::SIDEBAR));
}
