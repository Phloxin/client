//! The presets: each state of the window that can be opened by its name. A preset brings the model
//! there through what the model takes from the program, the cores and the user, and nothing else.

use std::{sync::Arc, time::Instant};

use pylon_call_api::{
    AccountState, AppearanceSettings, CallPhase, CallState, ChannelId, ClientEvent, ClientId,
    ClientInfo, EventLink, IncomingRing, KeyCombo, MessageDisplay, NativeSettings, Notice,
    Presence, Rings, Secret, SidebarSide, StreamInfo, StreamKey, ThemeId, VoiceInfo,
};
use pylon_chat_api::{AdminAsk, ChatEvent, Message, OverwriteKind, ProfileExtra};
use pylon_client_state::{
    Action, ActivityAction, ActivityEvent, AdminAction, ChatAction, ClientModel, DebugAction,
    FileAction, HostChange, OpenMenu, PollAction, ServerAction, SettingsTab, SidebarTab, StartHost,
    TabAction, VideoState,
    activities::{FullscreenTarget, RoomFacts},
    admin::ChannelField,
    chat::layout::Content,
    files::OpenedFrom,
    polls::{EmojiFor, PollEdit},
};

use pylon_activities_api::RoomStatus;

use super::{
    CH_DM, CH_GAMES, CH_GENERAL, CLIENT_ANA, CLIENT_BEN, CLIENT_ME, CLIENT_MIA,
    activities::{BOARD, CHESS, VIDEO_MESSAGE, WATCH, facts, room_id},
    chat::{self, MINUTE, Seed, Shown, waiting},
    figures,
    office::{CH_BACKSTAGE, CLIENT_OTTER, Office, Us},
    polls::{
        self, POLL_ADDED, POLL_ANONYMOUS, POLL_GONE, POLL_MINE, POLL_MULTI, POLL_OPEN, POLL_TIE,
        POLL_WON,
    },
    seed_in_call, seed_online, streams,
    world::{
        self, AVATAR_ME, AVATAR_MIA, CH_ANSWERED, CH_ARCHIVE, CH_BACKLOG, CH_BROKEN,
        CH_BROKEN_HISTORY, CH_CHEERED, CH_DM_ANA, CH_DM_BEN, CH_LINKS, CH_LOUNGE, CH_MEDIA, CH_NEW,
        CH_PHOTOS, CH_PLAY, CH_PLAYED, CH_POLLS, CH_RECORDINGS, CH_RESULTS, CH_SIGNS, CH_SLOW,
        CH_SLOW_HISTORY, CH_SURVEY, CH_SURVEY_TALK, HANDBOOK_FILE, LARGE_FILE, LOG_FILE,
        NOTES_FILE, PANORAMA_FILE, PANORAMA_MESSAGE, PICTURE_MESSAGE, RIDGE_FILE, WAITING_FILE,
    },
};

const CH_WORKSHOP: u64 = 120;
pub(super) const CLIENT_BRISK: u64 = 22;
pub(super) const CLIENT_WREN: u64 = 23;
/// Names with a family, a flag and a keycap.
const NAMES_WITH_SIGNS: [(u64, &str); 3] = [
    (CLIENT_MIA, "mia 👨‍👩‍👧‍👦"),
    (CLIENT_ANA, "ana 🇯🇵"),
    (CLIENT_BEN, "ben 3️⃣"),
];

/// What a preset starts from: a model that has heard nothing yet, and what the time is.
pub(super) struct Start<'a> {
    pub model: &'a mut ClientModel,
    pub now: Instant,
    pub unix_ms: u64,
}

pub struct Preset {
    pub name: &'static str,
    /// What it shows, in one line.
    pub shows: &'static str,
    pub(super) open: fn(Start<'_>),
}

const fn preset(name: &'static str, shows: &'static str, open: fn(Start<'_>)) -> Preset {
    Preset { name, shows, open }
}

pub const PRESETS: &[Preset] = &[
    // Not connected.
    preset("sign-in", "signed out, no saved server", sign_in),
    preset("bookmarks", "signed out, three saved servers", bookmarks),
    preset(
        "ask-password",
        "a saved server asks for its password",
        ask_password,
    ),
    preset("connecting", "signing in to a saved server", connecting),
    preset(
        "after-crashes",
        "the start after the program failed too often",
        after_crashes,
    ),
    // The window and calls.
    preset("channels", "connected, no call and no chat open", |start| {
        start.online(&[]);
    }),
    preset(
        "reconnecting",
        "the server's connection is lost and tried again",
        reconnecting,
    ),
    preset(
        "sidebar-right",
        "a chat with the sidebar on the right",
        |start| {
            start
                .online(&[])
                .settings(|settings| settings.chat.sidebar_side = SidebarSide::Right)
                .open_chat(CH_GENERAL);
        },
    ),
    preset(
        "in-call",
        "in a voice channel, one share and one camera",
        |start| {
            start.in_call();
        },
    ),
    preset(
        "safe-mode",
        "the same call with video turned off",
        |start| {
            let seed = start.in_call();
            let video = HostChange::Video(VideoState::SafeMode);
            let _ = seed.model.host(video, seed.now);
        },
    ),
    preset(
        "connection-info",
        "the Connection Info tab with two minutes of figures",
        |start| {
            let unix_ms = start.unix_ms;
            let mut seed = start.in_call();
            figures::share(&mut seed);
            seed.act(Action::Debug(DebugAction::OpenConnectionInfo));
            figures::looked_at(&mut seed, unix_ms);
        },
    ),
    preset(
        "debug-box",
        "mia's screen with its figures on it, and Connection Info beside it",
        |start| {
            let unix_ms = start.unix_ms;
            figures::boxes(&mut start.in_call(), false, unix_ms);
        },
    ),
    preset("debug-box-own", "the same with our own screen", |start| {
        let unix_ms = start.unix_ms;
        figures::boxes(&mut start.in_call(), true, unix_ms);
    }),
    preset(
        "zoomed",
        "mia's screen, four steps closer, with the small map",
        |start| {
            let mut seed = start.in_call();
            seed.act(Action::FocusClientStream(CLIENT_MIA.into()));
            for _ in 0..4 {
                seed.act(Action::ZoomStream {
                    closer: true,
                    at: (0.8, 0.3),
                });
            }
            seed.act(Action::StagePointerMoved);
        },
    ),
    preset(
        "theatre",
        "the stage in theatre mode, with the people of the call",
        |start| {
            let mut seed = start.in_call();
            seed.act(Action::FocusClientStream(CLIENT_MIA.into()));
            seed.act(Action::ToggleTheatre);
            seed.act(Action::StagePointerMoved);
        },
    ),
    preset(
        "popped-out",
        "in a call with the stage popped out into its own window",
        |start| {
            let mut seed = start.in_call();
            seed.act(Action::SelectStage);
            seed.act(Action::PopOutStage);
            seed.act(Action::StagePointerMoved);
        },
    ),
    preset(
        "tiles",
        "three streams, watched all together and one by one in turn, with motion on",
        |start| {
            let mut seed = start.in_call();
            streams::seed(&mut seed);
            let _ = seed.settings(|settings| settings.motion.enabled = true);
        },
    ),
    preset(
        "dm-call",
        "a call in a group chat, its bar over the chat",
        dm_call,
    ),
    preset(
        "incoming-call",
        "somebody calls while we are in a call",
        incoming_call,
    ),
    // Settings.
    preset(
        "settings",
        "the settings during a call, on Audio",
        |start| {
            let open = Action::OpenSettings(SettingsTab::Audio);
            start.in_call().act(open);
        },
    ),
    preset("settings-audio", "the settings on Audio", |start| {
        start.settings_page(SettingsTab::Audio);
    }),
    preset("settings-video", "the settings on Video", |start| {
        start.settings_page(SettingsTab::Video);
    }),
    preset("settings-keys", "the settings on Keys", |start| {
        start.settings_page(SettingsTab::Keys);
    }),
    preset("settings-general", "the settings on General", |start| {
        start.settings_page(SettingsTab::General);
    }),
    preset("settings-account", "the settings on Account", |start| {
        start.settings_page(SettingsTab::Account);
    }),
    preset(
        "settings-appearance",
        "the settings on Appearance",
        |start| {
            let open = Action::OpenSettings(SettingsTab::Appearance);
            start
                .online(&[])
                .settings(|settings| settings.motion.enabled = true)
                .act(open);
        },
    ),
    preset(
        "settings-notifications",
        "the settings on Notifications",
        |start| {
            start.settings_page(SettingsTab::Notifications);
        },
    ),
    preset(
        "shortcut-conflict",
        "two tab shortcuts on the same keys, a third without any",
        shortcut_conflict,
    ),
    // Chats.
    preset(
        "chat",
        "a channel, with a reply and two files in the composer",
        |start| {
            start.show(Shown::Channel);
        },
    ),
    preset(
        "motion",
        "the same with motion on: three messages arrive, reactions come and go",
        motion,
    ),
    preset("chat-dm", "a group chat with calls and pokes", |start| {
        start.show(Shown::Direct);
    }),
    preset(
        "chat-split",
        "a channel and a group chat side by side",
        |start| {
            start.show(Shown::Both);
        },
    ),
    preset(
        "chat-busy",
        "a message of every kind, the last three unread",
        |start| {
            start.chat(CH_LOUNGE);
        },
    ),
    // The same chat in every look.
    preset("theme-studio", "a chat in the theme Studio", |start| {
        start.look(|look| look.theme = ThemeId::Studio);
    }),
    preset("theme-daylight", "a chat in the theme Daylight", |start| {
        start.look(|look| look.theme = ThemeId::Daylight);
    }),
    preset("theme-midnight", "a chat in the theme Midnight", |start| {
        start.look(|look| look.theme = ThemeId::Midnight);
    }),
    preset("theme-aurora", "a chat in the theme Aurora", |start| {
        start.look(|look| look.theme = ThemeId::Aurora);
    }),
    preset("theme-mocha", "a chat in the theme Mocha", |start| {
        start.look(|look| look.theme = ThemeId::Mocha);
    }),
    preset("theme-terra", "a chat in the theme Terra", |start| {
        start.look(|look| look.theme = ThemeId::Terra);
    }),
    preset("theme-frappe", "a chat in the theme Frappé", |start| {
        start.look(|look| look.theme = ThemeId::Frappe);
    }),
    preset("theme-dracula", "a chat in the theme Dracula", |start| {
        start.look(|look| look.theme = ThemeId::Dracula);
    }),
    preset(
        "theme-rose-pine",
        "a chat in the theme Rosé Pine",
        |start| {
            start.look(|look| look.theme = ThemeId::RosePine);
        },
    ),
    preset("theme-gruvbox", "a chat in the theme Gruvbox", |start| {
        start.look(|look| look.theme = ThemeId::Gruvbox);
    }),
    preset(
        "see-through",
        "a chat with what is behind the window showing through",
        |start| {
            start.look(|look| look.transparent = true);
        },
    ),
    preset(
        "chat-unread",
        "forty unread messages, their line above the view",
        |start| {
            start.chat(CH_BACKLOG);
        },
    ),
    preset(
        "chat-long",
        "500 messages with 50 pictures, loaded in pages",
        |start| {
            start.chat(CH_ARCHIVE);
        },
    ),
    preset("chat-empty", "a chat without a message", |start| {
        start.chat(CH_NEW);
    }),
    preset(
        "chat-loading",
        "a chat whose first messages never come",
        |start| {
            start.chat(CH_SLOW);
        },
    ),
    preset(
        "chat-failed",
        "a chat whose first messages cannot be loaded",
        |start| {
            start.chat(CH_BROKEN);
        },
    ),
    preset(
        "chat-compact",
        "the messages of chat-busy in the compact display",
        |start| {
            start
                .chat(CH_LOUNGE)
                .settings(|settings| settings.chat.message_display = MessageDisplay::Compact);
        },
    ),
    preset(
        "chat-reactions",
        "many reactions on messages, some on a call line",
        |start| {
            start.chat(CH_CHEERED);
        },
    ),
    preset(
        "chat-replies",
        "replies to a message far up and to one that is gone",
        |start| {
            start.chat(CH_ANSWERED);
        },
    ),
    preset(
        "names-signs",
        "names, a channel, a status and a file with a keycap, a flag and a family",
        names_signs,
    ),
    preset(
        "chat-older-loading",
        "older messages that never come, at the top of the chat",
        |start| {
            start.history(CH_SLOW_HISTORY);
        },
    ),
    preset(
        "chat-older-failed",
        "older messages that cannot be loaded, at the top of the chat",
        |start| {
            start.history(CH_BROKEN_HISTORY);
        },
    ),
    preset(
        "chat-pictures",
        "pictures: one here, one still coming, one broken, one over 16 MiB",
        |start| {
            start
                .chat(CH_RECORDINGS)
                .act(Action::Chat(ChatAction::JumpTo {
                    channel: CH_RECORDINGS.into(),
                    message: PICTURE_MESSAGE.into(),
                }));
        },
    ),
    preset(
        "chat-attachments",
        "files on messages, public ones and ours among them, with their previews",
        |start| {
            start.chat(CH_RECORDINGS);
        },
    ),
    // The composer.
    preset("composer-empty", "an empty composer", |start| {
        start.chat(CH_GENERAL);
    }),
    preset(
        "composer-styled",
        "a draft with styles, a quote, code and a mention",
        |start| {
            start.draft(STYLED_DRAFT);
        },
    ),
    preset("composer-long", "a draft of 14 lines", |start| {
        start.draft(&long_draft());
    }),
    preset(
        "composer-files",
        "five waiting files, one public, and the notice of a refused sixth",
        composer_files,
    ),
    preset("composer-sending", "an upload half done", composer_sending),
    preset(
        "composer-closed",
        "a chat that cannot be written in",
        composer_closed,
    ),
    // Polls.
    preset("poll-open", "an open poll we have not voted in", |start| {
        start.poll(CH_POLLS, POLL_OPEN);
    }),
    preset(
        "poll-mine",
        "a poll in its last minutes with our vote",
        |start| {
            start.poll(CH_POLLS, POLL_MINE);
        },
    ),
    preset(
        "poll-multi",
        "a poll of which several options may be picked",
        |start| {
            start.poll(CH_POLLS, POLL_MULTI);
        },
    ),
    preset("poll-anonymous", "a poll that names nobody", |start| {
        start.poll(CH_POLLS, POLL_ANONYMOUS);
    }),
    preset(
        "poll-added",
        "our poll with options that others added",
        |start| {
            start.poll(CH_POLLS, POLL_ADDED);
        },
    ),
    preset(
        "poll-adding",
        "the field that adds an option, with a mistake in it",
        |start| {
            let mut seed = start.poll(CH_POLLS, POLL_ADDED);
            let pane = seed.model.chat.layout.active_pane_id();
            for step in [
                PollAction::OpenAddOption {
                    pane,
                    channel: CH_POLLS.into(),
                    message: POLL_ADDED.into(),
                },
                PollAction::EditAddOption("On the ridge".into()),
                PollAction::AddOption,
            ] {
                seed.act(Action::Poll(step));
            }
        },
    ),
    preset("poll-voters", "who voted for an option", |start| {
        let mut seed = start.poll(CH_POLLS, POLL_MINE);
        let pane = seed.model.chat.layout.active_pane_id();
        seed.act(Action::Poll(PollAction::ShowVoters {
            pane,
            channel: CH_POLLS.into(),
            message: POLL_MINE.into(),
            answer: polls::answer_id(POLL_MINE, 1),
        }));
    }),
    preset("poll-closed", "a closed poll with a winner", |start| {
        start.poll(CH_RESULTS, POLL_WON);
    }),
    preset("poll-tie", "a closed poll that two options won", |start| {
        start.poll(CH_RESULTS, POLL_TIE);
    }),
    preset(
        "poll-no-data",
        "a poll that did not come with its message, and one without votes",
        |start| {
            start.poll(CH_RESULTS, POLL_GONE);
        },
    ),
    preset("polls-many", "a page with twenty open polls", |start| {
        start.chat(CH_SURVEY);
    }),
    preset("polls-none", "the same page without them", |start| {
        start.chat(CH_SURVEY_TALK);
    }),
    preset("poll-dialog", "the dialog that makes a poll", |start| {
        let open = PollAction::Open(CH_GENERAL.into());
        start.chat(CH_GENERAL).act(Action::Poll(open));
    }),
    preset("poll-dialog-filled", "the same, filled in", |start| {
        start.poll_form(true);
    }),
    preset(
        "poll-dialog-errors",
        "the same with every mistake there can be at once",
        |start| {
            let mut seed = start.poll_form(false);
            seed.act(Action::Poll(PollAction::Save));
        },
    ),
    preset(
        "poll-waiting",
        "a poll that goes with the next message",
        |start| {
            let mut seed = start.poll_form(true);
            seed.act(Action::Poll(PollAction::Save));
        },
    ),
    // Link previews.
    preset(
        "embeds",
        "link previews: a picture, a video, a film, words alone and nothing",
        |start| {
            start.chat(CH_LINKS);
        },
    ),
    // In-chat media playback.
    preset(
        "media",
        "sound and film cards ready to play from fixture clips",
        |start| {
            start.chat(CH_MEDIA);
        },
    ),
    preset(
        "media-playing",
        "sound and film cards with active fixture clip playback",
        |start| {
            start.chat(CH_MEDIA);
        },
    ),
    // Files.
    // Activities.
    preset(
        "activity-live",
        "the cards of four open rooms, with 7, 3, 1 and 0 people",
        |start| {
            start.plays(CH_PLAY);
        },
    ),
    preset(
        "activity-motion",
        "the same cards while people come and go and one room ends",
        |start| {
            let _ = start
                .plays(CH_PLAY)
                .settings(|settings| settings.motion.enabled = true);
        },
    ),
    preset(
        "activity-ended",
        "the cards of rooms that are over: scores below 0, people, and nobody",
        |start| {
            start.plays(CH_PLAYED);
        },
    ),
    preset(
        "activity-unsupported",
        "open rooms on a server whose activities are not ours",
        |start| {
            let unix_ms = start.unix_ms;
            let mut seed = start.crowd(&[CH_PLAY]);
            seed.has_rooms(unix_ms);
            seed.open_chat(CH_PLAY);
        },
    ),
    preset(
        "activity-menu",
        "the menu of the composer's plus, with rooms to join and activities to start",
        |start| {
            let menu = OpenMenu::Attach(CH_PLAY.into());
            start.plays(CH_PLAY).act(Action::OpenMenu(menu));
        },
    ),
    preset(
        "activity-forbidden",
        "the same menu where we may join and not start",
        |start| {
            let unix_ms = start.unix_ms;
            let mut seed = start.crowd(&[CH_PLAY]);
            let office = Office::new(Us::Member, unix_ms);
            seed.staff(office.without_activities(CH_PLAY));
            seed.has_activities(unix_ms);
            seed.open_chat(CH_PLAY);
            seed.act(Action::OpenMenu(OpenMenu::Attach(CH_PLAY.into())));
        },
    ),
    preset(
        "activity-watch",
        "a video with \"Watch together\" under it",
        |start| {
            start.watches();
        },
    ),
    preset(
        "activity-watch-busy",
        "the same while the room is being opened",
        |start| {
            let mut seed = start.watches();
            seed.answers_activities = false;
            seed.activity(ActivityAction::WatchTogether(Seed::video()));
        },
    ),
    preset(
        "activity-watch-added",
        "the same with the video in the room we are in",
        |start| {
            let mut seed = start.watches();
            seed.watches_in_links();
            seed.activity(ActivityAction::WatchTogether(Seed::video()));
            seed.shows_video();
        },
    ),
    preset(
        "activity-player",
        "a video that plays in its card",
        |start| {
            start.watches().plays_video();
        },
    ),
    preset(
        "activity-tab",
        "the tab of a room we opened and may end",
        |start| {
            start.plays(CH_PLAY).join(BOARD);
        },
    ),
    preset(
        "activity-tab-player",
        "the tab of Watch Together, whose controls float",
        |start| {
            start.plays(CH_PLAY).join(WATCH);
        },
    ),
    preset(
        "activity-no-ui",
        "the tab of an activity this client cannot draw",
        |start| {
            let unix_ms = start.unix_ms;
            start.plays(CH_PLAY).plays_golf(unix_ms);
        },
    ),
    preset("activity-connecting", "a room on its way", |start| {
        start.banner(facts(RoomStatus::Connecting));
    }),
    preset("activity-reconnecting", "a room that is lost", |start| {
        start.banner(facts(RoomStatus::Reconnecting));
    }),
    preset(
        "activity-failed",
        "a room on a server without a room endpoint",
        |start| {
            start.banner(facts(RoomStatus::Failed));
        },
    ),
    preset(
        "activity-empty",
        "a room that is over: Everyone left",
        |start| {
            start.over("empty");
        },
    ),
    preset(
        "activity-forced",
        "a room that is over: The activity was ended",
        |start| {
            start.over("forced");
        },
    ),
    preset(
        "activity-shutdown",
        "a room that is over: The server is restarting",
        |start| {
            start.over("shutdown");
        },
    ),
    preset(
        "activity-deleted",
        "a room that is over: The channel was deleted",
        |start| {
            start.over("channel_deleted");
        },
    ),
    preset(
        "activity-error",
        "a room that is over: The activity stopped because of an error",
        |start| {
            start.over("error");
        },
    ),
    preset(
        "activity-removed",
        "a room that is over: You were removed from this activity",
        |start| {
            start.over("removed");
        },
    ),
    preset(
        "activity-over",
        "a room that is over: The activity ended",
        |start| {
            start.over("");
        },
    ),
    preset(
        "activity-popped-out",
        "the tab of a room with a window of its own",
        |start| {
            let mut seed = start.plays(CH_PLAY);
            seed.join(CHESS);
            seed.activity(ActivityAction::PopOut(room_id(CHESS)));
        },
    ),
    preset(
        "activity-windows",
        "two activities and a video, each in a window of its own",
        |start| {
            let unix_ms = start.unix_ms;
            let mut seed = start.crowd(&[CH_PLAY, CH_LINKS]);
            seed.has_activities(unix_ms);
            seed.shows_video();
            seed.pops_out_video();
            for room in [CHESS, BOARD] {
                seed.join(room);
                seed.activity(ActivityAction::PopOut(room_id(room)));
            }
        },
    ),
    preset(
        "activity-popped-out-fullscreen",
        "Watch Together in a window of its own, which is fullscreen",
        |start| {
            let mut seed = start.plays(CH_PLAY);
            seed.join(WATCH);
            seed.activity(ActivityAction::PopOut(room_id(WATCH)));
            seed.fills(FullscreenTarget::Activity(room_id(WATCH)));
        },
    ),
    preset(
        "activity-fullscreen",
        "an activity that fills the window",
        |start| {
            let mut seed = start.plays(CH_PLAY);
            seed.join(BOARD);
            seed.fills(FullscreenTarget::Activity(room_id(BOARD)));
        },
    ),
    preset(
        "activity-fullscreen-player",
        "Watch Together filling the window",
        |start| {
            let mut seed = start.plays(CH_PLAY);
            seed.join(WATCH);
            seed.fills(FullscreenTarget::Activity(room_id(WATCH)));
        },
    ),
    preset(
        "activity-player-fullscreen",
        "a video of the chat filling the window",
        |start| {
            let mut seed = start.watches();
            seed.plays_video();
            seed.fills(FullscreenTarget::InlineYouTube);
        },
    ),
    preset(
        "activity-speaker",
        "a video that is heard while another tab is in front",
        |start| {
            let mut seed = start.plays(CH_PLAY);
            seed.join(WATCH);
            seed.activity_event(ActivityEvent::Audible {
                room: room_id(WATCH),
                on: true,
            });
            seed.open_chat(CH_PLAY);
        },
    ),
    preset("activity-end", "the question before a room ends", |start| {
        let mut seed = start.plays(CH_PLAY);
        seed.join(BOARD);
        seed.activity(ActivityAction::AskEnd(room_id(BOARD)));
    }),
    preset(
        "activity-leave",
        "the question before a round is given up",
        |start| {
            let mut seed = start.plays(CH_PLAY);
            seed.join(CHESS);
            let busy = true;
            let playing = facts(RoomStatus::Joined);
            seed.session(CHESS, RoomFacts { busy, ..playing });
            if let Some(tab) = seed.model.chat.layout.active_tab().map(|tab| tab.id) {
                seed.act(Action::Tabs(TabAction::Close(tab)));
            }
        },
    ),
    preset("chat-files", "a channel's files", |start| {
        start.show(Shown::Files);
    }),
    preset(
        "files-kinds",
        "files of every kind, ours and public ones among them",
        |start| {
            start.files(CH_RECORDINGS);
        },
    ),
    preset("files-many", "200 files, loaded in pages", |start| {
        start.files(CH_PHOTOS);
    }),
    preset("files-empty", "a channel without a file", |start| {
        start.files(CH_NEW);
    }),
    preset(
        "files-failed",
        "a list of files that cannot be loaded",
        |start| {
            start.files(CH_BROKEN);
        },
    ),
    preset("picture", "a picture opened from a chat", |start| {
        start.picture(PICTURE_MESSAGE, RIDGE_FILE);
    }),
    preset(
        "picture-loading",
        "an opened picture that never comes",
        |start| {
            start.picture(PICTURE_MESSAGE, WAITING_FILE);
        },
    ),
    preset(
        "picture-over-16mb",
        "an opened picture too large for the chat",
        |start| {
            start.picture(PICTURE_MESSAGE, LARGE_FILE);
        },
    ),
    preset(
        "picture-4096",
        "an opened picture of 4096 x 4096",
        |start| {
            start.picture(PANORAMA_MESSAGE, PANORAMA_FILE);
        },
    ),
    preset(
        "text-cut",
        "a text file longer than what is read of it",
        |start| {
            start.document(LOG_FILE);
        },
    ),
    preset("markdown", "a markdown file, public and ours", |start| {
        start.document(NOTES_FILE);
    }),
    preset("markdown-1mb", "a markdown file of 1 MB", |start| {
        start.document(HANDBOOK_FILE);
    }),
    // People, and what waits for us.
    preset(
        "profile",
        "somebody's profile: in voice, sharing, a status that clears, About me",
        |start| {
            start
                .people()
                .act(Action::Tabs(TabAction::OpenProfile(CLIENT_MIA.into())));
        },
    ),
    preset(
        "statuses",
        "our own profile, with others away, not to be disturbed and invisible",
        |start| {
            start
                .statuses()
                .act(Action::Tabs(TabAction::OpenProfile(CLIENT_ME.into())));
        },
    ),
    preset("profile-own", "our own profile", |start| {
        start
            .people()
            .act(Action::Tabs(TabAction::OpenProfile(CLIENT_ME.into())));
    }),
    preset(
        "bell",
        "the bell open, with mentions and new members",
        |start| {
            start.eventful().act(Action::OpenMenu(OpenMenu::Bell));
        },
    ),
    preset(
        "inbox",
        "the inbox open: a message, a poke and a missed call",
        |start| {
            start.eventful().act(Action::OpenMenu(OpenMenu::Inbox));
        },
    ),
    preset(
        "traffic",
        "Server Traffic filled; unread counts on the bell, the inbox and the channels",
        |start| {
            start.eventful().act(Action::Tabs(TabAction::OpenTraffic));
        },
    ),
    // Roles, groups and administration.
    preset(
        "admin",
        "we are an administrator: tags and pictures of groups, a channel only we see",
        |start| {
            start.office(Us::Administrator);
        },
    ),
    preset(
        "admin-people",
        "the people, two of them banned, with the filter open",
        |start| {
            let mut seed = start.office(Us::Administrator);
            seed.act(Action::SelectSidebarTab(SidebarTab::People));
            seed.act(Action::OpenMenu(OpenMenu::PeopleFilter));
        },
    ),
    preset(
        "admin-menu",
        "the menu of somebody in voice, with all there is to moderate",
        |start| {
            start
                .office(Us::Administrator)
                .act(Action::OpenMenu(OpenMenu::MemberMenu {
                    client: CLIENT_MIA.into(),
                    channel: Some(CH_GENERAL.into()),
                }));
        },
    ),
    preset(
        "admin-profile",
        "a profile with roles and twelve groups, which we may change",
        |start| {
            let mut seed = start.office(Us::Administrator);
            let open = TabAction::OpenProfile(CLIENT_MIA.into());
            seed.act(Action::Tabs(open));
        },
    ),
    preset("admin-roles", "\"Roles and Groups\"", |start| {
        start.administration(AdminAction::OpenRoles);
    }),
    preset(
        "admin-add-channel",
        "\"Add Channel\", with a mistake in it",
        |start| {
            let after = Some(CH_GENERAL.into());
            let mut seed = start.administration(AdminAction::OpenAddChannel { after });
            seed.act(Action::Admin(AdminAction::CreateChannel {
                name: String::new(),
                user_limit: "0".into(),
            }));
        },
    ),
    preset(
        "admin-delete-channel",
        "the question before a channel with people in it is deleted",
        |start| {
            start.administration(AdminAction::AskDeleteChannel(CH_GENERAL.into()));
        },
    ),
    preset("admin-reset-code", "a password reset code", |start| {
        let ask = AdminAsk::ResetCode(CLIENT_MIA.into());
        start.administration(AdminAction::Ask(ask));
    }),
    preset(
        "channel-details",
        "a channel with an icon, a limit, and rights set for two roles and a person",
        |start| {
            start.details(CH_GAMES);
        },
    ),
    preset(
        "channel-editing",
        "its editors open: a name that is too long, a description, a limit below who is there",
        |start| {
            let mut seed = start.details(CH_GENERAL);
            for (field, text) in [
                (ChannelField::Name, "General ".repeat(14)),
                (
                    ChannelField::Description,
                    "Anything goes. *Be kind.*\nNobody records without asking.".into(),
                ),
                (ChannelField::UserLimit, "2".into()),
            ] {
                let channel = ChannelId::from(CH_GENERAL);
                let (of, opened) = (channel.clone(), channel.clone());
                for action in [
                    AdminAction::OpenEditor {
                        channel: opened,
                        field,
                    },
                    AdminAction::TypeEditor {
                        channel: of,
                        field,
                        text,
                    },
                ] {
                    seed.act(Action::Admin(action));
                }
                if field == ChannelField::Name {
                    let save = AdminAction::SaveEditor { channel, field };
                    seed.act(Action::Admin(save));
                }
            }
        },
    ),
    preset(
        "channel-permissions",
        "the thirteen rights of a role in a channel, being edited",
        |start| {
            let mut seed = start.details(CH_GAMES);
            seed.act(Action::Admin(AdminAction::EditOverwrite {
                channel: CH_GAMES.into(),
                kind: OverwriteKind::Role,
                id: 5.into(),
            }));
        },
    ),
    preset("bans", "two people who are banned", |start| {
        start.administers(Content::Bans);
    }),
    preset(
        "server-settings",
        "who may register, and three invites of which one can be used",
        |start| {
            start.administers(Content::ServerSettings);
        },
    ),
    preset(
        "server-summary",
        "the server's name, version and uptime",
        |start| {
            start.administers(Content::ServerSummary);
        },
    ),
    preset(
        "admin-moderator",
        "we moderate Games alone: others' messages can be deleted there",
        |start| {
            start.office(Us::Moderator).open_chat(CH_GAMES);
        },
    ),
    preset(
        "member",
        "the same server without any right of ours",
        |start| {
            start.office(Us::Member);
        },
    ),
];

pub(super) fn find(name: &str) -> Option<&'static Preset> {
    let name = match name {
        "idle" => "channels",
        "stage" => "in-call",
        name => name,
    };
    PRESETS.iter().find(|preset| preset.name == name)
}

impl<'a> Start<'a> {
    fn online(self, rooms: &[u64]) -> Seed<'a> {
        seed_online(self.model, self.now, self.unix_ms, rooms);
        Seed::new(self.model, self.now, self.unix_ms)
    }

    fn in_call(self) -> Seed<'a> {
        let mut seed = self.online(&[]);
        seed_in_call(&mut seed);
        seed
    }

    fn settings_page(self, page: SettingsTab) {
        self.online(&[]).act(Action::OpenSettings(page));
    }

    fn show(self, shown: Shown) {
        let Self {
            model,
            now,
            unix_ms,
        } = self;
        seed_online(model, now, unix_ms, &[]);
        chat::show(model, shown, now, unix_ms);
    }

    /// One chat, with its room in the sidebar.
    fn chat(self, channel: u64) -> Seed<'a> {
        let rooms: &[u64] = if channel == CH_GENERAL {
            &[]
        } else {
            &[channel]
        };
        let mut seed = self.online(rooms);
        seed.open_chat(channel);
        seed
    }

    /// A chat that has asked for what is before its first page.
    fn history(self, channel: u64) {
        let older = ChatAction::LoadOlder(channel.into());
        self.chat(channel).act(Action::Chat(older));
    }

    /// A chat with the message of a poll in its middle.
    fn poll(self, channel: u64, message: u64) -> Seed<'a> {
        let mut seed = self.chat(channel);
        seed.act(Action::Chat(ChatAction::JumpTo {
            channel: channel.into(),
            message: message.into(),
        }));
        seed
    }

    /// The dialog filled in, or with a mistake in each field that can have one.
    fn poll_form(self, right: bool) -> Seed<'a> {
        let mut seed = self.chat(CH_GENERAL);
        let edit = |seed: &mut Seed<'a>, edit| seed.act(Action::Poll(PollAction::Edit(edit)));
        seed.act(Action::Poll(PollAction::Open(CH_GENERAL.into())));
        let options: [&str; 3] = if right {
            edit(
                &mut seed,
                PollEdit::Question("Which evening for the listening session?".into()),
            );
            ["Friday", "Saturday", "Sunday"]
        } else {
            [&"far too long ".repeat(12), "Friday", "friday"]
        };
        edit(&mut seed, PollEdit::AddRow);
        let dialog = seed.model.polls.dialog.as_ref();
        let keys: Vec<u64> = dialog.map_or_else(Vec::new, |dialog| {
            dialog
                .form
                .options
                .iter()
                .map(|option| option.key)
                .collect()
        });
        for (key, text) in keys.iter().zip(options) {
            let text = text.to_owned();
            edit(&mut seed, PollEdit::Option { key: *key, text });
        }
        edit(&mut seed, PollEdit::Multi(true));
        edit(&mut seed, PollEdit::Custom(true));
        if right && let Some(first) = keys.first() {
            let pick = PollAction::PickEmoji(EmojiFor::Row(*first));
            seed.act(Action::Poll(pick));
            seed.act(Action::Poll(PollAction::ChooseEmoji(Some("🎧".into()))));
        }
        seed
    }

    fn draft(self, text: &str) {
        self.chat(CH_GENERAL).act(Action::Chat(ChatAction::Typed {
            channel: CH_GENERAL.into(),
            text: text.to_owned(),
        }));
    }

    fn files(self, channel: u64) {
        let mut seed = self.online(&[channel]);
        seed.act(Action::Tabs(TabAction::OpenFiles(channel.into())));
    }

    fn picture(self, message: u64, file: u64) {
        self.chat(CH_RECORDINGS)
            .act(Action::Files(FileAction::OpenImage {
                channel: CH_RECORDINGS.into(),
                message: message.into(),
                file: file.into(),
            }));
    }

    fn document(self, file: u64) {
        let mut seed = self.chat(CH_RECORDINGS);
        let held = seed.held(CH_RECORDINGS).iter();
        let found = held
            .flat_map(|message| &message.attachments)
            .find(|held| held.id == file.into())
            .cloned();
        if let Some(file) = found {
            seed.act(Action::Files(FileAction::Open {
                channel: CH_RECORDINGS.into(),
                file,
                from: OpenedFrom::Feed,
            }));
        }
    }

    /// Everybody has a picture and something to say, and mia shares their screen in a voice
    /// channel with others.
    fn people(self) -> Seed<'a> {
        let unix_ms = self.unix_ms;
        let mut seed = self.online(&[]);
        let mut directory = (*seed.model.core.directory).clone();
        for (client, source) in [(CLIENT_ME, AVATAR_ME), (CLIENT_MIA, AVATAR_MIA)] {
            if let Some(info) = directory.clients.get_mut(&client.into()) {
                info.avatar = Some(source.into());
            }
        }
        if let Some(voice) = directory.voice.get_mut(&CLIENT_MIA.into()) {
            voice.muted = true;
        }
        for (client, name) in OTHERS {
            directory
                .clients
                .insert(client.into(), person(name, Presence::Online));
            directory.voice.insert(client.into(), in_voice(CH_GENERAL));
        }
        // The key has no constructor: only a server names a stream.
        directory.streams.extend(stream_key().map(|key| StreamInfo {
            key,
            owner: CLIENT_MIA.into(),
            channel: CH_GENERAL.into(),
            viewers: Vec::new(),
        }));
        seed.event(ClientEvent::Directory(Arc::new(directory)));
        for (client, about, status) in [
            (
                CLIENT_MIA,
                ABOUT_MIA,
                "mixing until **six**, see https://example.com/live",
            ),
            (
                CLIENT_ME,
                "Runs the servers. Breaks the servers.\nMostly in that order, with <@2>.",
                "back at the *desk*",
            ),
        ] {
            seed.chat_event(ChatEvent::ExtraChanged {
                client: client.into(),
                extra: ProfileExtra {
                    about: Some(about.into()),
                    status_message: Some(status.into()),
                    status_expires_at_ms: Some(unix_ms + 48 * MINUTE),
                    version: Some("0.1.9 (Windows)".into()),
                    device: Some("desktop".into()),
                    ..ProfileExtra::default()
                },
            });
        }
        seed
    }

    /// Connected, with this room and everybody there is on the server, two of them with a picture.
    fn crowd(self, rooms: &[u64]) -> Seed<'a> {
        let mut seed = self.online(rooms);
        let mut directory = (*seed.model.core.directory).clone();
        for (client, name) in OTHERS {
            directory
                .clients
                .insert(client.into(), person(name, Presence::Online));
        }
        for (client, source) in [(CLIENT_ME, AVATAR_ME), (CLIENT_MIA, AVATAR_MIA)] {
            if let Some(info) = directory.clients.get_mut(&client.into()) {
                info.avatar = Some(source.into());
            }
        }
        seed.event(ClientEvent::Directory(Arc::new(directory)));
        seed
    }

    /// This chat in front, on a server with activities.
    fn plays(self, channel: u64) -> Seed<'a> {
        let unix_ms = self.unix_ms;
        let mut seed = self.crowd(&[channel]);
        seed.has_activities(unix_ms);
        seed.open_chat(channel);
        seed
    }

    /// The chat with a video of YouTube, on a server with activities.
    fn watches(self) -> Seed<'a> {
        let mut seed = self.plays(CH_LINKS);
        seed.shows_video();
        seed
    }

    /// The tab of a room whose session is this.
    fn banner(self, facts: RoomFacts) {
        let mut seed = self.plays(CH_PLAY);
        seed.join(BOARD);
        seed.session(BOARD, facts);
    }

    /// The tab of a room that closed with the server's word for why.
    fn over(self, reason: &str) {
        self.banner(RoomFacts {
            close_reason: (!reason.is_empty()).then(|| reason.to_owned()),
            ..facts(RoomStatus::Closed)
        });
    }

    /// The same people on a server with roles, groups and bans.
    fn office(self, us: Us) -> Seed<'a> {
        let unix_ms = self.unix_ms;
        let mut seed = self.people();
        let mut directory = (*seed.model.core.directory).clone();
        directory.channels.push(world::room(CH_BACKSTAGE));
        for channel in &mut directory.channels {
            if channel.id == CH_GAMES.into() {
                channel.icon = Some(world::CHANNEL_ICON.into());
            }
        }
        seed.event(ClientEvent::Directory(Arc::new(directory)));
        seed.employ(us, unix_ms);
        seed.open_chat(CH_GENERAL);
        seed
    }

    fn administration(self, action: AdminAction) -> Seed<'a> {
        let mut seed = self.office(Us::Administrator);
        seed.act(Action::Admin(action));
        seed
    }

    /// Our administration with this page of it in front.
    fn administers(self, page: Content) -> Seed<'a> {
        let mut seed = self.office(Us::Administrator);
        seed.act(Action::Tabs(TabAction::Open(page)));
        seed
    }

    fn details(self, channel: u64) -> Seed<'a> {
        self.administers(Content::ChannelDetails(channel.into()))
    }

    /// The same with otter away, brisk not to be disturbed and wren invisible.
    fn statuses(self) -> Seed<'a> {
        let mut seed = self.people();
        let mut directory = (*seed.model.core.directory).clone();
        for ((client, _), presence) in
            OTHERS
                .iter()
                .zip([Presence::Away, Presence::DoNotDisturb, Presence::Offline])
        {
            if let Some(info) = directory.clients.get_mut(&(*client).into()) {
                info.presence = presence;
            }
        }
        seed.event(ClientEvent::Directory(Arc::new(directory)));
        seed
    }

    /// The last hours of a server where much happened while nobody looked.
    fn eventful(self) -> Seed<'a> {
        let unix_ms = self.unix_ms;
        let mut seed = self.online(&[CH_LOUNGE, CH_BACKLOG, CH_DM_BEN, CH_DM_ANA]);
        let mut directory = (*seed.model.core.directory).clone();
        for (client, name) in OTHERS {
            directory
                .clients
                .insert(client.into(), person(name, Presence::Online));
        }
        seed.event(ClientEvent::Directory(Arc::new(directory)));

        let mut happened = arrivals(&seed, unix_ms);
        happened.extend(comings_and_goings(unix_ms));
        happened.sort_by_key(|(at, _)| *at);
        for (at, what) in happened {
            // What the model notes down has the time of this clock.
            let _ = seed.model.tick(seed.now, at);
            seed.happen(what);
        }
        let _ = seed.model.tick(seed.now, unix_ms);
        seed
    }
}

impl Seed<'_> {
    /// Goes to the message with the video.
    fn shows_video(&mut self) {
        self.open_chat(CH_LINKS);
        self.act(Action::Chat(ChatAction::JumpTo {
            channel: CH_LINKS.into(),
            message: VIDEO_MESSAGE.into(),
        }));
    }
}

fn motion(start: Start<'_>) {
    let Start {
        model,
        now,
        unix_ms,
    } = start;
    seed_online(model, now, unix_ms, &[]);
    chat::show(model, Shown::Channel, now, unix_ms);
    let _ = Seed::new(model, now, unix_ms).settings(|settings| settings.motion.enabled = true);
}

impl Start<'_> {
    /// A chat with messages of every kind, looking as somebody chose it to.
    fn look(self, change: impl FnOnce(&mut AppearanceSettings)) {
        self.chat(CH_LOUNGE)
            .settings(|settings| change(&mut settings.appearance));
    }
}

impl Seed<'_> {
    /// The settings as somebody left them.
    fn settings(mut self, change: impl FnOnce(&mut NativeSettings)) -> Self {
        let mut settings = (*self.model.core.settings).clone();
        change(&mut settings);
        self.event(ClientEvent::Settings(Arc::new(settings)));
        self
    }

    fn happen(&mut self, what: Happened) {
        let mut directory = (*self.model.core.directory).clone();
        match what {
            Happened::Chat(event) => return self.chat_event(*event),
            Happened::Call(event) => return self.event(*event),
            Happened::Presence(client, presence) => {
                if let Some(info) = directory.clients.get_mut(&client.into()) {
                    info.presence = presence;
                }
            }
            Happened::Channel { there: true } => {
                directory.channels.push(world::room(CH_WORKSHOP));
            }
            Happened::Channel { there: false } => {
                directory
                    .channels
                    .retain(|channel| channel.id != CH_WORKSHOP.into());
            }
        }
        self.event(ClientEvent::Directory(Arc::new(directory)));
    }
}

const OTHERS: [(u64, &str); 3] = [
    (CLIENT_OTTER, "otter"),
    (CLIENT_BRISK, "brisk"),
    (CLIENT_WREN, "wren"),
];

const ABOUT_MIA: &str = "Sound and **light**, mostly at night. Ask me about the *ridge*, or about \
    <@3>'s lamp.\n\n## Lately\n- a new [console](https://example.com/console) with far too many \
    faders\n- `ring.rs`, which <@1> keeps rewriting\n\n> The best mix is the one nobody \
    notices.\n\n```rust\nfn gain(db: f32) -> f32 {\n    10f32.powf(db / 20.0)\n}\n```\nMore on \
    the wiki.";

const STYLED_DRAFT: &str = "Hey <@2>, the **new build** is *much* smoother, ~~finally~~.\n\
    > It still has to be tried on Windows.\n\
    Run `cargo test` first, then https://example.org/notes";

fn long_draft() -> String {
    let lines = (1..=14)
        .map(|n| format!("Line {n} of a **longer** message to <@3>, about one thing and another."));
    lines.collect::<Vec<_>>().join("\n")
}

fn names_signs(start: Start<'_>) {
    let mut seed = start.chat(CH_SIGNS);
    let mut directory = (*seed.model.core.directory).clone();
    for (client, name) in NAMES_WITH_SIGNS {
        if let Some(info) = directory.clients.get_mut(&client.into()) {
            name.clone_into(&mut info.name);
        }
    }
    for client in [CLIENT_MIA, CLIENT_ANA] {
        directory.voice.insert(
            client.into(),
            VoiceInfo {
                channel: CH_SIGNS.into(),
                connected: true,
                muted: false,
                deafened: false,
                gagged: false,
                server_deafened: false,
            },
        );
    }
    seed.event(ClientEvent::Directory(Arc::new(directory)));
    seed.chat_event(ChatEvent::ExtraChanged {
        client: CLIENT_MIA.into(),
        extra: ProfileExtra {
            status_message: Some("on air 3️⃣ 🇩🇪 👨‍👩‍👧‍👦".into()),
            ..ProfileExtra::default()
        },
    });
}

fn stream_key() -> Option<StreamKey> {
    serde_json::from_str("\"fixture\"").ok()
}

fn person(name: &str, presence: Presence) -> ClientInfo {
    ClientInfo {
        name: name.into(),
        presence,
        avatar: None,
    }
}

fn in_voice(channel: u64) -> VoiceInfo {
    VoiceInfo {
        channel: channel.into(),
        connected: true,
        muted: false,
        deafened: false,
        gagged: false,
        server_deafened: false,
    }
}

/// Something that happened on the server.
enum Happened {
    Chat(Box<ChatEvent>),
    Call(Box<ClientEvent>),
    Presence(u64, Presence),
    /// The workshop is made or deleted.
    Channel {
        there: bool,
    },
}

/// What the bell and the inbox tell of.
fn arrivals(seed: &Seed<'_>, unix_ms: u64) -> Vec<(u64, Happened)> {
    let me = ClientId::from(CLIENT_ME);
    // The messages the server holds, so that a click on a notice finds what it tells of.
    let named: Vec<Message> = [CH_GENERAL, CH_LOUNGE, CH_BACKLOG]
        .into_iter()
        .flat_map(|channel| seed.held(channel))
        .filter(|message| message.mention_everyone || message.mentions.contains(&me))
        .cloned()
        .collect();
    let direct = [CH_DM_BEN, CH_DM_ANA]
        .into_iter()
        .filter_map(|channel| seed.held(channel).last().cloned());
    let mut all: Vec<_> = named
        .into_iter()
        .chain(direct)
        .map(|message| {
            let at = message.timestamp_ms;
            (
                at,
                Happened::Chat(Box::new(ChatEvent::MessageCreated(message))),
            )
        })
        .collect();
    for (n, name) in (1..).zip([
        "lark",
        "Maximiliana Featherstonehaugh-Cholmondeley",
        "dunnock",
    ]) {
        let at_unix_ms = unix_ms - n * 53 * MINUTE;
        let joined = ChatEvent::NewUserJoined {
            client: (30 + n).into(),
            name: name.into(),
            at_unix_ms,
        };
        all.push((at_unix_ms, Happened::Chat(Box::new(joined))));
    }
    let missed = Notice::MissedCall {
        channel: CH_DM.into(),
        caller: CLIENT_MIA.into(),
    };
    all.push((
        unix_ms - 17 * MINUTE,
        Happened::Call(Box::new(ClientEvent::Notice(missed))),
    ));
    all
}

/// What Server Traffic tells of. Everybody is in the end as they were.
fn comings_and_goings(unix_ms: u64) -> Vec<(u64, Happened)> {
    let at = |step: u64| unix_ms - (60 - step) * 7 * MINUTE;
    let mut all: Vec<_> = (0..40)
        .map(|step| {
            let who = [CLIENT_OTTER, CLIENT_BRISK, CLIENT_WREN, CLIENT_MIA][(step % 4) as usize];
            let presence = match step / 4 % 2 {
                0 => Presence::Offline,
                _ => Presence::Online,
            };
            (at(step), Happened::Presence(who, presence))
        })
        .collect();
    let removed = |step, client: u64, name: &str, banned| {
        let (client, name, at_unix_ms) = (client.into(), name.to_owned(), at(step));
        let reason = None;
        let event = if banned {
            ChatEvent::MemberBanned {
                client,
                name,
                reason,
                at_unix_ms,
            }
        } else {
            ChatEvent::MemberKicked {
                client,
                name,
                reason,
                at_unix_ms,
            }
        };
        (at_unix_ms, Happened::Chat(Box::new(event)))
    };
    let made = ChatEvent::ChannelUpdated {
        channel: CH_WORKSHOP.into(),
        created: true,
        last_message_id: None,
    };
    all.extend([
        removed(41, 41, "rook", false),
        removed(42, 41, "rook", true),
        (at(43), Happened::Channel { there: true }),
        (at(43), Happened::Chat(Box::new(made))),
        (at(50), Happened::Channel { there: false }),
    ]);
    all
}

fn sign_in(start: Start<'_>) {
    let mut settings = super::settings();
    settings.interface.server = "pylon.example:8443".into();
    settings.interface.user = "chris".into();
    let settings = ClientEvent::Settings(Arc::new(settings));
    let _ = start.model.event(settings, start.now);
    signed_out(start);
}

fn signed_out(start: Start<'_>) -> Seed<'_> {
    let mut seed = Seed::new(start.model, start.now, start.unix_ms);
    seed.event(ClientEvent::Account(AccountState::SignedOut(None)));
    seed
}

fn bookmarks(start: Start<'_>) {
    saved_servers(start);
}

fn saved_servers(start: Start<'_>) -> Seed<'_> {
    let _ = start.model.load(chat::saved_servers(), start.now);
    signed_out(start)
}

fn ask_password(start: Start<'_>) {
    let mut seed = saved_servers(start);
    seed.act(Action::Servers(ServerAction::Connect("a".into())));
    // The keyring holds nothing for it.
    seed.act(Action::Servers(ServerAction::PasswordRead {
        bookmark: "a".into(),
        password: None,
    }));
}

fn connecting(start: Start<'_>) {
    let mut seed = saved_servers(start);
    seed.act(Action::Servers(ServerAction::Connect("a".into())));
    seed.act(Action::Servers(ServerAction::PasswordRead {
        bookmark: "a".into(),
        password: Some(Secret::new("made up".into())),
    }));
    seed.event(ClientEvent::Account(AccountState::SigningIn));
}

fn after_crashes(start: Start<'_>) {
    let seed = signed_out(start);
    let after = StartHost {
        rejoined_after_crash: false,
        resuming_session: false,
        after_crashes: Some(
            "Stopping after 3 worker failures within 60 s (last: decoder fault). Check \
             logs/client-crash-last.log."
                .into(),
        ),
    };
    let _ = seed.model.host(HostChange::Start(after), seed.now);
}

fn reconnecting(start: Start<'_>) {
    let mut seed = start.chat(CH_GENERAL);
    seed.event(ClientEvent::Account(AccountState::Online {
        me: CLIENT_ME.into(),
        server: "pylon.example:8443".into(),
        link: EventLink::Reconnecting { attempt: 2 },
    }));
}

fn dm_call(start: Start<'_>) {
    let mut seed = start.online(&[]);
    let direct = ChannelId::from(CH_DM);
    let mut directory = (*seed.model.core.directory).clone();
    for client in [CLIENT_ME, CLIENT_MIA] {
        directory.voice.insert(client.into(), in_voice(CH_DM));
    }
    seed.event(ClientEvent::Directory(Arc::new(directory)));
    seed.event(ClientEvent::Call(CallState {
        phase: CallPhase::Connected {
            channel: direct.clone(),
        },
        ..CallState::default()
    }));
    seed.act(Action::SelectDm(direct));
}

fn incoming_call(start: Start<'_>) {
    let deadline_unix_ms = start.unix_ms + 24_000;
    start.in_call().event(ClientEvent::Rings(Rings {
        incoming: vec![IncomingRing {
            channel: CH_DM.into(),
            caller: CLIENT_MIA.into(),
            deadline_unix_ms,
        }],
        outgoing: None,
    }));
}

fn shortcut_conflict(start: Start<'_>) {
    start
        .online(&[])
        .settings(|settings| {
            settings.shortcuts.previous_tab = KeyCombo::parse("Ctrl+Tab");
            settings.shortcuts.last_tab = None;
        })
        .act(Action::OpenSettings(SettingsTab::Keys));
}

fn composer_files(start: Start<'_>) {
    let mut seed = start.chat(CH_GENERAL);
    let channel = ChannelId::from(CH_GENERAL);
    // As large as it says it is; nobody reads its bytes.
    let of_size = |name: &str, kind: &str, size| {
        let mut file = waiting(name, kind, vec![0; 16]);
        file.size = size;
        file
    };
    let log = "12:00:00 INFO  a line of the log\n".repeat(2000);
    seed.act(Action::Chat(ChatAction::Attach {
        channel: channel.clone(),
        files: vec![
            waiting("screenshot.png", "image/png", world::ridge(640, 360)),
            waiting(
                "notes.md",
                "text/markdown",
                b"# Notes\n\n- one\n- two\n\nCall *mia* about the **ridge**.\n".to_vec(),
            ),
            of_size(
                "a rather long name for a recording of the evening session.tar.gz",
                "application/gzip",
                48_213_004,
            ),
            waiting("tower.png", "image/png", world::ridge(300, 520)),
            waiting("session.log", "text/plain", log.into_bytes()),
        ],
    }));
    let tower = seed.model.chat.pending_files(&channel).get(3).map(|f| f.id);
    if let Some(file) = tower {
        seed.act(Action::Chat(ChatAction::EditFile {
            channel: channel.clone(),
            file,
        }));
        seed.act(Action::Chat(ChatAction::SaveFile {
            name: "tower.png".into(),
            description: "The tower at dusk".into(),
            public: true,
        }));
    }
    seed.act(Action::Chat(ChatAction::Attach {
        channel,
        files: vec![of_size(
            "whole disk.img",
            "application/octet-stream",
            900 << 20,
        )],
    }));
}

fn composer_sending(start: Start<'_>) {
    let mut seed = start.chat(CH_GENERAL);
    let channel = ChannelId::from(CH_GENERAL);
    let files = ["one.mov", "two.mov"].map(|name| {
        let mut file = waiting(name, "video/quicktime", vec![0; 16]);
        file.size = 30 << 20;
        file
    });
    seed.act(Action::Chat(ChatAction::Attach {
        channel: channel.clone(),
        files: files.into(),
    }));
    // The server never hears of it, so it is on its way until it is cancelled.
    let send = Action::Chat(ChatAction::Send {
        channel,
        text: "Both of them".into(),
    });
    let _ = seed.model.act(send, seed.now);
    let sent = seed.model.chat.sends.keys().next().copied();
    if let Some(req_id) = sent {
        seed.chat_event(ChatEvent::UploadProgress {
            req_id,
            sent: 30 << 20,
            total: 60 << 20,
        });
    }
}

fn composer_closed(start: Start<'_>) {
    let mut seed = start.chat(CH_GENERAL);
    // Signed in, but the chat's session is over: the chat stays open and takes no text.
    seed.chat_event(ChatEvent::SessionClosed);
    seed.open_chat(CH_GENERAL);
}

#[cfg(test)]
mod tests {
    use pylon_call_api::VideoSource;
    use pylon_chat_api::{AttachmentKind, MessageKind, Permissions};
    use pylon_client_state::{
        Page,
        activities::{HostWindow, PopoutTarget, WatchButton},
        admin::ChannelDialog,
        chat::{
            desk::{AlertKind, PreviewKind},
            layout::{Content, shortcut_conflicts},
            messages::{Edge, LoadKind},
        },
        files::{Fetched, INLINE_IMAGE_MAX_BYTES, VIEWER_TEXT_BYTES, Viewer},
    };
    use pylon_ui::picture_header;

    use super::*;
    use crate::fixture::{apply_fixture, polls::SURVEY_POLLS, world};

    const NOW_MS: u64 = 1_700_000_000_000;

    fn open(name: &str) -> ClientModel {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, NOW_MS);
        apply_fixture(&mut model, name, now, NOW_MS).unwrap();
        model
    }

    /// What the active pane has in front.
    fn front(model: &ClientModel) -> Option<Content> {
        let layout = &model.chat.layout;
        layout.active_tab().map(|tab| tab.content.clone())
    }

    fn chat_of(channel: u64) -> Option<Content> {
        Some(Content::Chat(channel.into()))
    }

    fn viewed_text(model: &ClientModel) -> (PreviewKind, usize, bool, bool) {
        let Some(Viewer::File(view)) = &model.chat.viewer else {
            panic!("no file is open");
        };
        let held = model.chat.media.text(&view.file.id, VIEWER_TEXT_BYTES);
        let Some(Fetched::Ready(text)) = held else {
            panic!("{held:?}");
        };
        (view.kind, text.text.len(), text.cut, view.file.public)
    }

    /// The opened picture's size as its message says it, and what came of fetching it.
    fn viewed_picture(model: &ClientModel) -> (u64, &Fetched<Arc<[u8]>>) {
        let Some(Viewer::Image(view)) = &model.chat.viewer else {
            panic!("no picture is open");
        };
        let held = model.chat.media.image(&view.shown.url);
        (view.shown.size.unwrap(), held.unwrap())
    }

    fn picture_size(held: &Fetched<Arc<[u8]>>) -> (u32, u32) {
        let Fetched::Ready(bytes) = held else {
            panic!("{held:?}");
        };
        let header = picture_header(bytes).unwrap();
        (header.width, header.height)
    }

    fn settings_page(model: &ClientModel, page: SettingsTab) {
        assert_eq!(model.ui.page, Page::Settings);
        assert_eq!(model.ui.settings_tab, page);
    }

    /// What makes a preset the one its name says.
    fn check(name: &str, model: &ClientModel) {
        let chat = &model.chat;
        let window = |channel: u64| chat.messages.window(&channel.into());
        let files = |channel: u64| &chat.file_lists[&ChannelId::from(channel)];
        let pending = chat.pending_files(&CH_GENERAL.into());
        let draft = chat.draft_text(&CH_GENERAL.into());
        match name {
            "sign-in" => {
                assert_eq!(model.ui.page, Page::SignIn);
                assert!(chat.bookmarks.list().is_empty());
                assert_eq!(model.core.settings.interface.user, "chris");
            }
            "bookmarks" => {
                assert_eq!(chat.bookmarks.list().len(), 3);
                assert_eq!(chat.ask_password, None);
            }
            "ask-password" => assert_eq!(chat.ask_password.as_deref(), Some("a")),
            "connecting" => {
                assert_eq!(model.core.account, AccountState::SigningIn);
                assert_eq!(chat.ask_password, None);
                assert_eq!(model.ui.page, Page::SignIn);
            }
            "after-crashes" => assert!(model.host.start.after_crashes.is_some()),
            "channels" => {
                assert!(model.is_link_connected() && !model.in_call());
                assert_eq!(front(model), Some(Content::ServerTraffic));
            }
            "reconnecting" => {
                assert!(model.server_host().is_some() && !model.is_link_connected());
                assert_eq!(front(model), chat_of(CH_GENERAL));
            }
            "sidebar-right" => {
                assert_eq!(model.core.settings.chat.sidebar_side, SidebarSide::Right);
                assert_eq!(front(model), chat_of(CH_GENERAL));
            }
            "in-call" => {
                assert!(model.is_connected_to(&CH_GENERAL.into()));
                let sources = model.core.video.iter().map(|video| video.tile.source);
                let sources: Vec<_> = sources.collect();
                assert_eq!(sources, [VideoSource::Screen, VideoSource::Camera]);
                assert_eq!(model.host.video.state, VideoState::Running);
                // The channel's chat is loaded with the call.
                assert_eq!(window(CH_GENERAL).rows().len(), 50);
            }
            "safe-mode" => {
                assert!(model.in_call());
                assert_eq!(model.host.video.state, VideoState::SafeMode);
            }
            "connection-info" => {
                assert_eq!(front(model), Some(Content::ConnectionInfo));
                let info = model.connection_info();
                assert_eq!((info.sent.len(), info.received.len()), (3, 4));
                assert!(info.chips.iter().any(|chip| chip.warns));
                assert_eq!(info.received[0].charts[0].times.len(), 120);
            }
            "debug-box" | "debug-box-own" => {
                assert_eq!(chat.layout.panes().len(), 2);
                let focused = model.focus_resolution().focused.unwrap();
                let tiles = model.stage_tiles(Instant::now());
                let tile = tiles.iter().find(|tile| tile.key == focused).unwrap();
                assert_eq!(tile.is_self, name == "debug-box-own");
                assert!(model.debug_box(tile).unwrap().len() > 8);
                assert!(!model.connection_info().empty);
            }
            "zoomed" => {
                let (_, _, size) = model.stage_zoom().shown();
                assert!((size - 0.8_f32.powi(4)).abs() < 1e-4);
                assert!(model.ui.stage_chrome_visible);
            }
            "theatre" => {
                assert!(model.ui.theatre && !model.ui.stage_only);
                let people = pylon_client_state::call::people_on_stage(model);
                assert!(people.len() > 2 && people.iter().any(|person| person.speaking));
            }
            "popped-out" => {
                assert!(model.ui.popped_out);
                assert_eq!(
                    model.stage_owner(),
                    Some(pylon_client_state::chat::layout::StageOwner::PoppedOut)
                );
            }
            "tiles" => {
                assert!(model.core.settings.motion.enabled);
                assert_eq!(model.stream_partition().main.len(), 3);
            }
            "dm-call" => {
                assert!(model.is_connected_to(&CH_DM.into()));
                assert_eq!(front(model), chat_of(CH_DM));
                assert_eq!(model.ui.page, Page::Stage);
                assert!(!model.call_bar_entries(&CH_DM.into()).is_empty());
            }
            "incoming-call" => assert_eq!(model.core.rings.incoming.len(), 1),
            "settings" => {
                settings_page(model, SettingsTab::Audio);
                assert!(model.in_call());
            }
            "settings-audio" => settings_page(model, SettingsTab::Audio),
            "settings-video" => settings_page(model, SettingsTab::Video),
            "settings-keys" => {
                settings_page(model, SettingsTab::Keys);
                assert!(shortcut_conflicts(&model.core.settings.shortcuts).is_empty());
            }
            "settings-general" => settings_page(model, SettingsTab::General),
            "settings-account" => settings_page(model, SettingsTab::Account),
            "settings-appearance" => settings_page(model, SettingsTab::Appearance),
            "settings-notifications" => settings_page(model, SettingsTab::Notifications),
            "shortcut-conflict" => {
                settings_page(model, SettingsTab::Keys);
                let shortcuts = &model.core.settings.shortcuts;
                assert_eq!(shortcut_conflicts(shortcuts).len(), 1);
                assert_eq!(shortcuts.last_tab, None);
            }
            "chat" => {
                assert_eq!(front(model), chat_of(CH_GENERAL));
                assert_eq!(pending.len(), 2);
                assert!(chat.composer.reply(&CH_GENERAL.into()).is_some());
            }
            "chat-dm" => assert_eq!(front(model), chat_of(CH_DM)),
            "chat-split" => assert_eq!(chat.layout.panes().len(), 2),
            "motion" => {
                assert!(chat.composer.reply(&CH_GENERAL.into()).is_some());
                assert!(model.core.settings.motion.enabled);
            }
            "chat-busy" => busy(model),
            "see-through" => {
                busy(model);
                let look = &model.core.settings.appearance;
                assert_eq!((look.transparent, look.opacity), (true, 85));
            }
            theme if theme.starts_with("theme-") => {
                busy(model);
                let look = &model.core.settings.appearance;
                let named = serde_json::to_value(look.theme).unwrap();
                let named = named.as_str().unwrap().replace('_', "-");
                assert_eq!(theme, format!("theme-{named}"));
                assert!(!look.transparent);
            }
            "chat-unread" => {
                assert_eq!(front(model), chat_of(CH_BACKLOG));
                let divider = chat.messages.divider(&CH_BACKLOG.into()).unwrap();
                let rows = window(CH_BACKLOG).rows();
                let first = rows
                    .iter()
                    .position(|row| Some(&row.id) == divider.first.as_ref());
                // Below the line are more messages than a window shows, above it some.
                assert_eq!((rows.len(), first), (50, Some(10)));
            }
            "chat-long" => {
                assert_eq!(front(model), chat_of(CH_ARCHIVE));
                assert_eq!(window(CH_ARCHIVE).rows().len(), 50);
                assert!(!window(CH_ARCHIVE).at_start());
            }
            "chat-reactions" => {
                assert_eq!(front(model), chat_of(CH_CHEERED));
                let rows = window(CH_CHEERED).rows();
                assert!(rows.iter().any(|row| row.reactions.len() >= 20));
                assert!(rows.iter().any(|row| {
                    row.kind == MessageKind::CallEnded && !row.reactions.is_empty()
                }));
            }
            "names-signs" => {
                assert_eq!(front(model), chat_of(CH_SIGNS));
                let clients = &model.core.directory.clients;
                for (client, name) in NAMES_WITH_SIGNS {
                    assert_eq!(clients[&client.into()].name, name);
                }
                assert_eq!(window(CH_SIGNS).rows().len(), 4);
            }
            "chat-replies" => {
                assert_eq!(front(model), chat_of(CH_ANSWERED));
                let rows = window(CH_ANSWERED).rows();
                let replies: Vec<_> = rows.iter().filter_map(|row| row.reply.as_ref()).collect();
                assert_eq!(replies.len(), 2);
                // Neither original is among the messages held: one is further up, one is gone.
                for reply in &replies {
                    assert!(rows.iter().all(|row| row.id != reply.message_id));
                }
                assert!(!replies[0].deleted && replies[1].deleted);
            }
            "chat-empty" => {
                assert_eq!(front(model), chat_of(CH_NEW));
                let window = window(CH_NEW);
                assert!(window.at_start() && window.at_latest() && window.rows().is_empty());
            }
            "chat-loading" => {
                assert_eq!(front(model), chat_of(CH_SLOW));
                assert_eq!(window(CH_SLOW).loading(), Some(LoadKind::Latest));
            }
            "chat-failed" => {
                assert_eq!(front(model), chat_of(CH_BROKEN));
                assert_eq!(window(CH_BROKEN).error(), Some(Edge::Latest));
            }
            "chat-compact" => {
                busy(model);
                let display = model.core.settings.chat.message_display;
                assert_eq!(display, MessageDisplay::Compact);
            }
            "chat-older-loading" => {
                let window = window(CH_SLOW_HISTORY);
                assert_eq!(window.rows().len(), 50);
                assert_eq!(window.loading(), Some(LoadKind::Older));
            }
            "chat-older-failed" => {
                let window = window(CH_BROKEN_HISTORY);
                assert_eq!(window.rows().len(), 50);
                assert_eq!(window.error(), Some(Edge::Older));
            }
            "chat-pictures" => {
                assert_eq!(front(model), chat_of(CH_RECORDINGS));
                let landing = chat.messages.landing(&CH_RECORDINGS.into());
                assert_eq!(landing.unwrap().message, PICTURE_MESSAGE.into());
            }
            "chat-attachments" => {
                assert_eq!(front(model), chat_of(CH_RECORDINGS));
                let rows = window(CH_RECORDINGS).rows();
                let files = || rows.iter().flat_map(|row| &row.attachments);
                assert_eq!(files().count(), 12);
                let large = |file: &&pylon_chat_api::Attachment| {
                    file.kind == AttachmentKind::Image && file.size > INLINE_IMAGE_MAX_BYTES
                };
                assert_eq!(files().filter(large).count(), 1);
                assert_eq!(files().filter(|file| file.public).count(), 2);
                assert!(rows.iter().any(|row| row.author_id == CLIENT_ME.into()));
            }
            "composer-empty" => {
                assert!(draft.is_empty() && pending.is_empty());
                assert!(model.can_write_in(&CH_GENERAL.into()));
            }
            "composer-styled" => {
                for part in [
                    "<@2>",
                    "**new build**",
                    "*much*",
                    "~~finally~~",
                    "\n> ",
                    "`cargo test`",
                ] {
                    assert!(draft.contains(part), "{part}");
                }
            }
            "composer-long" => assert_eq!(draft.lines().count(), 14),
            "composer-files" => {
                assert_eq!(pending.len(), 5);
                assert_eq!(pending.iter().filter(|file| file.public).count(), 1);
                assert!(pending.iter().any(|file| file.name.len() > 60));
                assert_eq!(chat.file_edit, None);
                let told = &model.ui.notices.last().unwrap().text;
                assert!(told.contains("whole disk.img"), "{told}");
            }
            "composer-sending" => {
                let sending: Vec<_> = chat.sends.values().collect();
                assert_eq!(sending.len(), 1);
                assert_eq!(sending[0].files, 2);
                assert_eq!(sending[0].progress, Some((30 << 20, 60 << 20)));
            }
            "composer-closed" => {
                assert_eq!(front(model), chat_of(CH_GENERAL));
                assert!(!model.can_write_in(&CH_GENERAL.into()));
            }
            "chat-files" => assert_eq!(files(CH_GENERAL).rows.len(), 5),
            "files-kinds" => {
                let rows = &files(CH_RECORDINGS).rows;
                assert_eq!(rows.len(), 12);
                assert!(rows.iter().any(|row| row.file.public));
                assert!(rows.iter().any(|row| row.uploader_id == CLIENT_ME.into()));
                assert!(rows.iter().any(|row| row.uploader_id == CLIENT_MIA.into()));
            }
            "activity-live" | "activity-motion" => {
                assert_eq!(front(model), chat_of(CH_PLAY));
                let people = |room: &pylon_activities_api::ActivityRoom| room.clients.len();
                let rooms = model.activities.rooms().iter().map(people);
                assert_eq!(rooms.collect::<Vec<_>>(), [7, 3, 1, 0]);
                assert!(model.room_button(&room_id(CHESS)).disabled.is_none());
            }
            "activity-ended" => {
                let held =
                    window(CH_PLAYED).message(&crate::fixture::activities::SCORES_MESSAGE.into());
                let ended = held.unwrap().activity.as_ref().unwrap().ended.as_ref();
                let results = ended.unwrap().results.as_ref().unwrap();
                assert_eq!(results.len(), 6);
                assert!(results.iter().any(|result| result.score < 0));
            }
            "activity-unsupported" => {
                assert_eq!(model.activities.rooms().len(), 4);
                assert!(model.room_button(&room_id(CHESS)).disabled.is_some());
                assert!(model.activity_menu(&CH_PLAY.into()).disabled.is_some());
            }
            "activity-menu" => {
                let channel = ChannelId::from(CH_PLAY);
                let menu = model.activity_menu(&channel);
                assert_eq!((menu.rooms.len(), menu.start.len()), (4, 10));
                assert_eq!(model.ui.open_menu, Some(OpenMenu::Attach(channel)));
            }
            "activity-forbidden" => {
                let menu = model.activity_menu(&CH_PLAY.into());
                assert_eq!((menu.disabled, menu.rooms.len()), (None, 4));
                assert!(menu.start_disabled.is_some());
            }
            "activity-watch" | "activity-watch-busy" | "activity-watch-added" => {
                assert_eq!(front(model), chat_of(CH_LINKS));
                assert!(model.offers_watch_together(&CH_LINKS.into()));
                let wanted = match name {
                    "activity-watch" => WatchButton::Idle,
                    "activity-watch-busy" => WatchButton::Busy,
                    _ => WatchButton::Added,
                };
                assert_eq!(model.watch_button(&Seed::video()), wanted);
            }
            "activity-player" => {
                let playing = model.activities.inline().unwrap();
                assert_eq!(playing.embed, Seed::video());
            }
            "activity-tab" => {
                assert_eq!(front(model), Some(Content::Activity(room_id(BOARD))));
                assert!(model.can_end_room(&room_id(BOARD)));
                assert_eq!(model.room_banner(&room_id(BOARD)), None);
            }
            "activity-tab-player" => {
                assert_eq!(front(model), Some(Content::Activity(room_id(WATCH))));
            }
            "activity-no-ui" => {
                let golf = room_id(crate::fixture::activities::GOLF);
                assert_eq!(front(model), Some(Content::Activity(golf)));
                assert!(pylon_activities_bundles::bundle("mini_golf").is_none());
            }
            "activity-connecting" => banner(model, "Connecting"),
            "activity-reconnecting" => banner(model, "Reconnecting"),
            "activity-failed" => banner(model, "This server has no room endpoint configured"),
            "activity-empty" => banner(model, "Everyone left"),
            "activity-forced" => banner(model, "The activity was ended"),
            "activity-shutdown" => banner(model, "The server is restarting"),
            "activity-deleted" => banner(model, "The channel was deleted"),
            "activity-error" => banner(model, "The activity stopped because of an error"),
            "activity-removed" => banner(model, "You were removed from this activity"),
            "activity-over" => banner(model, "The activity ended"),
            "activity-popped-out" => {
                let out = model.popped_out_room(&room_id(CHESS)).unwrap();
                assert_eq!(out.name, "Chess");
            }
            "activity-windows" => {
                let popouts = model.activities.popouts().values();
                let rooms = popouts.filter(|out| matches!(out.target, PopoutTarget::Activity(_)));
                assert_eq!(rooms.count(), 2);
                assert_eq!(model.activities.popouts().len(), 3);
                assert!(model.activities.inline().is_none());
            }
            "activity-popped-out-fullscreen" => {
                let out = model.activities.popout_of(&room_id(WATCH)).unwrap();
                let fills = model.activities.fullscreen(HostWindow::Popout(out));
                assert!(fills.is_some() && !model.activity_covers_window());
            }
            "activity-fullscreen" | "activity-fullscreen-player" | "activity-player-fullscreen" => {
                assert!(model.activity_covers_window() && model.wants_fullscreen());
                let fills = model.activities.fullscreen(HostWindow::Main);
                let video = fills == Some(&FullscreenTarget::InlineYouTube);
                assert_eq!(video, name == "activity-player-fullscreen");
            }
            "activity-speaker" => {
                assert_eq!(front(model), chat_of(CH_PLAY));
                assert!(model.plays_in_background(&room_id(WATCH)));
            }
            "activity-end" | "activity-leave" => {
                let asks = model.ui.confirm.as_ref().unwrap();
                assert_eq!(asks.title.is_empty(), name == "activity-leave");
            }
            "files-many" => {
                assert_eq!(files(CH_PHOTOS).rows.len(), 50);
                assert!(files(CH_PHOTOS).more);
            }
            "files-empty" => {
                let list = files(CH_NEW);
                assert!(list.rows.is_empty() && list.error.is_none() && list.loading.is_none());
            }
            "files-failed" => assert!(files(CH_BROKEN).error.is_some()),
            "picture" => {
                let (_, held) = viewed_picture(model);
                assert_eq!(picture_size(held), (1200, 700));
            }
            "picture-loading" => assert_eq!(viewed_picture(model).1, &Fetched::Waiting),
            "picture-over-16mb" => {
                let (size, held) = viewed_picture(model);
                assert!(size > INLINE_IMAGE_MAX_BYTES);
                assert_eq!(picture_size(held), (1600, 1100));
            }
            "picture-4096" => {
                assert_eq!(picture_size(viewed_picture(model).1), (4096, 4096));
            }
            "text-cut" => assert_eq!(
                viewed_text(model),
                (PreviewKind::Text, VIEWER_TEXT_BYTES, true, false)
            ),
            "markdown" => {
                let (kind, bytes, cut, public) = viewed_text(model);
                assert_eq!((kind, cut, public), (PreviewKind::Markdown, false, true));
                assert_eq!(bytes, 6_420);
            }
            "markdown-1mb" => assert_eq!(
                viewed_text(model),
                (PreviewKind::Markdown, 1 << 20, false, false)
            ),
            "profile" => {
                assert_eq!(front(model), Some(Content::Profile(CLIENT_MIA.into())));
                let view = model
                    .profile_view(&CLIENT_MIA.into(), Instant::now())
                    .unwrap();
                assert!(!view.is_self && view.avatar.is_some());
                assert!(view.voice.is_some() && view.share.is_some());
                assert!(view.about.is_some() && view.status_message.is_some());
                assert!(view.clears_in.is_some());
            }
            "profile-own" => {
                assert_eq!(front(model), Some(Content::Profile(CLIENT_ME.into())));
                let view = model
                    .profile_view(&CLIENT_ME.into(), Instant::now())
                    .unwrap();
                assert!(view.is_self && view.avatar.is_some());
                assert!(view.about.is_some() && view.clears_in.is_some());
            }
            "statuses" => {
                assert_eq!(front(model), Some(Content::Profile(CLIENT_ME.into())));
                let presence = |client: u64| model.core.directory.clients[&client.into()].presence;
                assert_eq!(
                    [CLIENT_OTTER, CLIENT_BRISK, CLIENT_WREN].map(presence),
                    [Presence::Away, Presence::DoNotDisturb, Presence::Offline]
                );
            }
            "bell" => {
                eventful(model);
                assert!(chat.bell.is_open() && !chat.inbox.is_open());
            }
            "inbox" => {
                eventful(model);
                assert!(chat.inbox.is_open() && !chat.bell.is_open());
            }
            "traffic" => {
                eventful(model);
                assert_eq!(front(model), Some(Content::ServerTraffic));
                assert_eq!((chat.bell.unread(), chat.inbox.unread()), (11, 3));
                assert_eq!(model.ui.open_menu, None);
                assert!(model.has_unread_mention(&CH_BACKLOG.into()));
            }
            "poll-open" | "poll-mine" | "poll-multi" | "poll-anonymous" | "poll-added" => {
                assert_eq!(front(model), chat_of(CH_POLLS));
                let shown = |id: u64| window(CH_POLLS).message(&id.into()).unwrap();
                let poll = |id| shown(id).poll.as_ref().unwrap();
                assert!(poll(POLL_OPEN).mine.as_ref().unwrap().is_empty());
                assert_eq!(poll(POLL_MINE).mine.as_ref().unwrap().len(), 1);
                assert!(poll(POLL_MULTI).multi && poll(POLL_ANONYMOUS).anonymous);
                assert!(
                    poll(POLL_ADDED)
                        .answers
                        .iter()
                        .any(|a| a.custom && a.by.is_none())
                );
                assert!(model.can_manage_poll(&CH_POLLS.into(), &POLL_ADDED.into()));
            }
            "poll-adding" => {
                let add = model.polls.add_option.as_ref().unwrap();
                assert!(add.error.is_some());
            }
            "poll-voters" => {
                let voters = model.polls.voters.as_ref().unwrap();
                assert_eq!((voters.ids.len(), voters.done), (3, true));
            }
            "poll-closed" | "poll-tie" | "poll-no-data" => {
                assert_eq!(front(model), chat_of(CH_RESULTS));
                let rows = window(CH_RESULTS).rows();
                let closed = |row: &&Message| {
                    let poll = row.poll.as_ref();
                    poll.is_some_and(|poll| poll.closed_at_ms.is_some())
                };
                assert_eq!(rows.iter().filter(closed).count(), 3);
                assert!(rows.iter().any(|row| row.poll.is_none()));
            }
            "polls-many" | "polls-none" => {
                let channel = if name == "polls-many" {
                    CH_SURVEY
                } else {
                    CH_SURVEY_TALK
                };
                let rows = window(channel).rows();
                let polls = rows.iter().filter(|row| row.poll.is_some()).count() as u64;
                let expected = if name == "polls-many" {
                    SURVEY_POLLS
                } else {
                    0
                };
                assert_eq!((rows.len(), polls), (50, expected));
            }
            "poll-dialog" => assert!(model.polls.dialog.is_some()),
            "poll-dialog-filled" => {
                let dialog = model.polls.dialog.as_ref().unwrap();
                assert!(dialog.form.errors(&dialog.limits).is_empty());
            }
            "poll-dialog-errors" => {
                let errors = model.polls.dialog.as_ref().unwrap().shown_errors();
                assert!(errors.question.is_some() && errors.list.is_some());
                assert_eq!(errors.options.len(), 2);
            }
            "poll-waiting" => {
                assert!(model.polls.dialog.is_none());
                assert!(model.polls.waiting(&CH_GENERAL.into()).is_some());
            }
            "embeds" => {
                let rows = window(CH_LINKS).rows();
                assert_eq!(rows.iter().map(|row| row.embeds.len()).sum::<usize>(), 8);
            }
            "media" | "media-playing" => {
                let rows = window(CH_MEDIA).rows();
                assert_eq!(rows.len(), 3);
                assert_eq!(
                    rows.iter().map(|row| row.attachments.len()).sum::<usize>(),
                    4
                );
            }
            "channel-details" => {
                let details = model.channel_details(&CH_GAMES.into()).unwrap();
                assert!(details.icon.is_some() && details.can_edit);
                assert_eq!(model.overwrite_rows(&CH_GAMES.into()).len(), 3);
                let page = Content::ChannelDetails(CH_GAMES.into());
                assert_eq!(front(model), Some(page));
            }
            "channel-editing" => {
                let of = |field| model.channel_editor(&CH_GENERAL.into(), field).unwrap();
                assert!(of(ChannelField::Name).error.is_some());
                assert!(of(ChannelField::Description).text.contains('\n'));
                assert_eq!(of(ChannelField::UserLimit).text, "2");
            }
            "channel-permissions" => assert_eq!(model.right_rows().len(), 13),
            "bans" => assert_eq!(model.ban_rows("").len(), 2),
            "server-settings" => {
                assert_eq!(model.invite_rows().len(), 3);
                assert!(model.admin.registration.value.is_some());
            }
            "server-summary" => assert!(model.admin.summary.value.is_some()),
            name if name.starts_with("admin") || name == "member" => office(name, model),
            other => panic!("{other} says nothing of what makes it that preset"),
        }
    }

    /// Who we are on the server with roles, and which dialog is open.
    fn banner(model: &ClientModel, says: &str) {
        let board = room_id(BOARD);
        assert_eq!(model.room_banner(&board), Some(says));
        assert_eq!(front(model), Some(Content::Activity(board)));
    }

    fn office(name: &str, model: &ClientModel) {
        let backstage = ChannelId::from(CH_BACKSTAGE);
        let administrator = !matches!(name, "admin-moderator" | "member");
        assert_eq!(model.can(Permissions::ADMINISTRATOR), administrator);
        assert_eq!(model.sees(&backstage), administrator);
        assert_eq!(model.moderates(&CH_GAMES.into()), name != "member");
        assert_eq!(model.moderates(&CH_GENERAL.into()), administrator);
        assert_eq!(
            model.banned_people().len(),
            if administrator { 2 } else { 0 }
        );
        let mia = ClientId::from(CLIENT_MIA);
        assert_eq!(model.groups_held(&mia).len(), 12);
        assert_eq!(model.roles_held(&mia).len(), 2);
        assert_eq!(model.person_rights(&mia).any(), administrator);
        let admin = &model.admin;
        assert_eq!(admin.roles_popup.is_some(), name == "admin-roles");
        assert_eq!(admin.reset_code.is_some(), name == "admin-reset-code");
        match name {
            "admin-add-channel" => assert!(matches!(
                &admin.channel_dialog,
                Some(ChannelDialog::Add { error: Some(_), .. })
            )),
            "admin-delete-channel" => {
                assert!(model.delete_channel_text().unwrap().presence.is_some());
            }
            _ => assert_eq!(admin.channel_dialog, None),
        }
    }

    fn busy(model: &ClientModel) {
        assert_eq!(front(model), chat_of(CH_LOUNGE));
        let rows = model.chat.messages.window(&CH_LOUNGE.into()).rows();
        for kind in [
            MessageKind::Default,
            MessageKind::CallStarted,
            MessageKind::CallEnded,
            MessageKind::Poke,
            MessageKind::Interactable,
            MessageKind::Activity,
            MessageKind::Unknown,
        ] {
            assert!(rows.iter().any(|row| row.kind == kind), "{kind:?}");
        }
        let has = |what: &str, found: &dyn Fn(&Message) -> bool| {
            assert!(rows.iter().any(found), "{what}");
        };
        has("an edit", &|row| row.edited_timestamp_ms.is_some());
        has("a mention of us", &|row| {
            row.mentions.contains(&CLIENT_ME.into())
        });
        has("a reaction of ours", &|row| {
            row.reactions.iter().any(|r| r.me)
        });
        has("a reply to a message held", &|row| {
            let to = row.reply.as_ref().map(|reply| &reply.message_id);
            to.is_some_and(|to| rows.iter().any(|row| &row.id == to))
        });
        has("a reply to a deleted one", &|row| {
            row.reply.as_ref().is_some_and(|reply| reply.deleted)
        });
        has("one emoji", &|row| row.content == "🎉");
        has("three emoji", &|row| row.content == "😀🎉👍");
        has("code and a table", &|row| {
            row.content.contains("```rust") && row.content.contains("|:--|")
        });
        has("a file that was removed", &|row| {
            row.kind == MessageKind::Default && row.content.is_empty() && row.attachments.is_empty()
        });
        let divider = model.chat.messages.divider(&CH_LOUNGE.into()).unwrap();
        let first = rows
            .iter()
            .position(|row| Some(&row.id) == divider.first.as_ref());
        assert_eq!(first, Some(rows.len() - 3));
    }

    fn eventful(model: &ClientModel) {
        let chat = &model.chat;
        // Five mentions in the backlog, one in the lounge, two in General, three new members.
        assert_eq!(chat.bell.entries().len(), 11);
        let kinds: Vec<_> = chat
            .inbox
            .alerts()
            .iter()
            .map(|alert| &alert.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                &AlertKind::MissedCall,
                &AlertKind::Poke,
                &AlertKind::DirectMessage
            ]
        );
        assert_eq!(chat.traffic.entries().len(), 44);
        let newest_first = |times: Vec<u64>| times.is_sorted_by(|a, b| a >= b);
        assert!(newest_first(
            chat.bell.entries().iter().map(|n| n.at_ms).collect()
        ));
        assert!(newest_first(
            chat.inbox.alerts().iter().map(|a| a.at_ms).collect()
        ));
        assert!(chat.traffic.entries().map(|entry| entry.at_ms).is_sorted());
    }

    #[test]
    fn every_preset_opens_by_its_name_and_is_what_it_says() {
        for preset in PRESETS {
            check(preset.name, &open(preset.name));
        }
    }

    #[test]
    fn nothing_moves_but_in_the_presets_that_are_about_it() {
        let moves = |preset: &&Preset| open(preset.name).core.settings.motion.enabled;
        let moving = PRESETS.iter().filter(moves).map(|preset| preset.name);
        assert_eq!(
            moving.collect::<Vec<_>>(),
            ["tiles", "settings-appearance", "motion", "activity-motion"]
        );
    }

    #[test]
    fn no_two_presets_share_a_name_and_an_unknown_one_is_answered_with_all() {
        let mut names: Vec<_> = PRESETS.iter().map(|preset| preset.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), PRESETS.len());
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, NOW_MS);
        let error = apply_fixture(&mut model, "no-such-state", now, NOW_MS).unwrap_err();
        assert!(names.iter().all(|name| error.contains(name)), "{error}");
    }

    /// Asks for more until there is none, as a list does that is scrolled to its end.
    fn until_the_end(model: &mut ClientModel, more: impl Fn(&ClientModel) -> Option<Action>) {
        let mut seed = Seed::new(model, Instant::now(), NOW_MS);
        for _ in 0..30 {
            let Some(action) = more(seed.model) else {
                return;
            };
            seed.act(action);
        }
        panic!("it has no end");
    }

    #[test]
    fn the_long_chat_loads_page_by_page_to_its_beginning() {
        let mut model = open("chat-long");
        let channel = ChannelId::from(CH_ARCHIVE);
        until_the_end(&mut model, |model| {
            let window = model.chat.messages.window(&channel);
            (!window.at_start()).then(|| Action::Chat(ChatAction::LoadOlder(CH_ARCHIVE.into())))
        });
        let rows = model.chat.messages.window(&channel).rows();
        assert_eq!(rows.len() as u64, world::ARCHIVE_MESSAGES);
        let pictures = rows.iter().flat_map(|row| &row.attachments).count();
        assert_eq!(pictures, 50);
    }

    #[test]
    fn the_long_list_of_files_loads_page_by_page_to_its_end() {
        let mut model = open("files-many");
        let channel = ChannelId::from(CH_PHOTOS);
        until_the_end(&mut model, |model| {
            model.chat.file_lists[&channel]
                .more
                .then(|| Action::Files(FileAction::LoadMore(CH_PHOTOS.into())))
        });
        let rows = &model.chat.file_lists[&channel].rows;
        assert_eq!(rows.len() as u64, world::PHOTOS);
    }

    #[test]
    fn a_file_is_made_private_and_deleted() {
        let mut model = open("files-kinds");
        let channel = ChannelId::from(CH_RECORDINGS);
        let mut seed = Seed::new(&mut model, Instant::now(), NOW_MS);
        let notes = |model: &ClientModel| {
            let rows = &model.chat.file_lists[&channel].rows;
            let row = rows.iter().find(|row| row.file.id == NOTES_FILE.into());
            row.map(|row| (row.file.public, row.file.share_url.is_some()))
        };
        assert_eq!(notes(seed.model), Some((true, true)));
        seed.act(Action::Files(FileAction::SetPublic {
            channel: channel.clone(),
            file: NOTES_FILE.into(),
            public: false,
        }));
        assert_eq!(notes(seed.model), Some((false, false)));
        seed.act(Action::Files(FileAction::Delete {
            channel: channel.clone(),
            file: NOTES_FILE.into(),
        }));
        assert_eq!(notes(seed.model), None);
        assert!(seed.model.chat.file_ops.is_empty());
    }

    #[test]
    fn a_jump_lands_on_a_message_that_is_not_loaded() {
        let mut model = open("chat-long");
        let loaded = model.chat.messages.window(&CH_ARCHIVE.into()).oldest_id();
        let old = loaded.and_then(ChannelId::as_u64).unwrap() - 300;
        Seed::new(&mut model, Instant::now(), NOW_MS).act(Action::Chat(ChatAction::JumpTo {
            channel: CH_ARCHIVE.into(),
            message: old.into(),
        }));
        let window = model.chat.messages.window(&CH_ARCHIVE.into());
        assert!(window.message(&old.into()).is_some());
        assert!(!window.at_latest() && !window.at_start());
        assert_eq!(window.rows().len(), 50);
    }
}
