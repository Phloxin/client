//! What the server of the fixtures holds beyond its first three chats: rooms made for one state
//! each, so that a preset shows a state by opening its room, and the rooms' files. Everybody and
//! everything in it is made up.

use std::{fmt::Write as _, time::Duration};

use gpui::{ImageFrame, RenderImage};
use pylon_call_api::{ChannelInfo, ChannelKind};
use pylon_chat_api::{Attachment, Message, MessageKind};
use pylon_ui::encode_png;

use super::{
    CLIENT_ANA, CLIENT_BEN, CLIENT_ME, CLIENT_MIA, activities,
    chat::{MINUTE, deleted_reply, file, reaction, reply_to, text},
    office::CH_BACKSTAGE,
    polls,
};

/// A message of every kind, the last three unread.
pub(super) const CH_LOUNGE: u64 = 110;
/// 500 messages, every tenth with a picture.
pub(super) const CH_ARCHIVE: u64 = 111;
/// No message and no file.
pub(super) const CH_NEW: u64 = 112;
/// Its first page never comes.
pub(super) const CH_SLOW: u64 = 113;
/// Neither its messages nor its files can be loaded.
pub(super) const CH_BROKEN: u64 = 114;
/// Files of every kind, some of which do not come.
pub(super) const CH_RECORDINGS: u64 = 115;
/// 200 files.
pub(super) const CH_PHOTOS: u64 = 116;
/// The last forty messages unread.
pub(super) const CH_BACKLOG: u64 = 117;
/// Its older messages never come.
pub(super) const CH_SLOW_HISTORY: u64 = 118;
/// Its older messages cannot be loaded.
pub(super) const CH_BROKEN_HISTORY: u64 = 119;
/// Messages with many reactions, a call line among them. (120 is the workshop.)
pub(super) const CH_CHEERED: u64 = 121;
/// A reply to a message far up, and one to a message that is gone.
pub(super) const CH_ANSWERED: u64 = 122;
/// A room, its file and its people with a keycap, a flag and a family in their names.
pub(super) const CH_SIGNS: u64 = 123;
/// Open polls of every kind.
pub(super) const CH_POLLS: u64 = 124;
/// Polls that are closed.
pub(super) const CH_RESULTS: u64 = 125;
/// Link previews of every kind.
pub(super) const CH_LINKS: u64 = 126;
/// A page with twenty open polls, and the same page without them.
pub(super) const CH_SURVEY: u64 = 127;
pub(super) const CH_SURVEY_TALK: u64 = 128;
/// Playable fixture sound and film clips.
pub(super) const CH_MEDIA: u64 = 129;
/// Rooms of activities, open and over.
pub(super) const CH_PLAY: u64 = 132;
pub(super) const CH_PLAYED: u64 = 133;
pub(super) const CH_DM_BEN: u64 = 201;
pub(super) const CH_DM_ANA: u64 = 202;

pub(super) const MEDIA_MP3_URL: &str = "/files/attachments/fixture/field-tone.mp3";
pub(super) const MEDIA_WAV_URL: &str = "/files/attachments/fixture/chime.wav";
pub(super) const MEDIA_MP4_URL: &str = "/files/attachments/fixture/mast.mp4";
pub(super) const MEDIA_OGG_URL: &str = "/files/attachments/fixture/signal.ogg";
const MEDIA_FIRST: u64 = 39_000;

pub(super) const ARCHIVE_MESSAGES: u64 = 500;
pub(super) const PHOTOS: u64 = 200;
/// In each room that is there for its history.
const BACKLOG_MESSAGES: u64 = 120;
const BACKLOG_UNREAD: u64 = 40;

const LOUNGE_FIRST: u64 = 30_000;
const BACKLOG_FIRST: u64 = 31_000;
const SLOW_FIRST: u64 = 31_300;
const BROKEN_FIRST: u64 = 31_600;
const ARCHIVE_FIRST: u64 = 32_000;
const PHOTOS_FIRST: u64 = 33_000;
const CHEERED_FIRST: u64 = 36_000;
const ANSWERED_FIRST: u64 = 37_000;
const SIGNS_FIRST: u64 = 38_000;
/// Clear of the ids of every message.
const PHOTO_FILES: u64 = 60_000;
const ARCHIVE_FILES: u64 = 70_000;

pub(super) const PICTURE_MESSAGE: u64 = 34_000;
pub(super) const RIDGE_FILE: u64 = 5101;
pub(super) const WAITING_FILE: u64 = 5102;
pub(super) const LARGE_FILE: u64 = 5104;
pub(super) const PANORAMA_MESSAGE: u64 = 34_002;
pub(super) const PANORAMA_FILE: u64 = 5121;
pub(super) const NOTES_FILE: u64 = 5111;
pub(super) const LOG_FILE: u64 = 5122;
pub(super) const HANDBOOK_FILE: u64 = 5123;

/// The size of the picture that tests how large a picture the program takes.
pub(super) const PANORAMA_SIDE: u32 = 4096;
const HANDBOOK_BYTES: usize = 1024 * 1024;
const NOTES_BYTES: usize = 6_420;

const RIDGE: &str = "/files/attachments/fixture/ridge.png";
const NEVER: &str = "/files/attachments/fixture/never.png";
const SCAN: &str = "/files/attachments/fixture/scan.png";
const PANORAMA: &str = "/files/attachments/fixture/panorama.png";
const NOTES: &str = "/files/attachments/fixture/field-notes.md";
const HANDBOOK: &str = "/files/attachments/fixture/handbook.md";
const LOG: &str = "/files/attachments/fixture/mixer.log";
const LATER: &str = "/files/attachments/fixture/later.txt";
const PHOTO: &str = "/files/attachments/fixture/photo/";
/// What nobody can fetch.
const GONE: &str = "/files/attachments/fixture/gone";
/// The pictures of groups, each with its number.
pub(super) const GROUP_ICON: &str = "/files/groups/fixture/";

pub(super) const AVATAR_ME: &str = "/files/avatars/fixture/me.png";
/// A channel's own icon.
pub(super) const CHANNEL_ICON: &str = "/files/channels/fixture/games.png";
pub(super) const AVATAR_MIA: &str = "/files/avatars/fixture/mia.png";

/// How the directory names a room. A direct chat is with us and one other.
pub(super) fn room(id: u64) -> ChannelInfo {
    let (name, with) = match id {
        CH_LOUNGE => ("Lounge", None),
        CH_ARCHIVE => ("Archive", None),
        CH_NEW => ("Fresh start", None),
        CH_SLOW => ("Slow to load", None),
        CH_BROKEN => ("Fails to load", None),
        CH_RECORDINGS => ("Field recordings", None),
        CH_PHOTOS => ("Photo walk", None),
        CH_BACKLOG => ("Backlog", None),
        CH_SLOW_HISTORY => ("Slow history", None),
        CH_BROKEN_HISTORY => ("Broken history", None),
        CH_CHEERED => ("Cheers", None),
        CH_ANSWERED => ("Answers", None),
        CH_SIGNS => ("3️⃣ Studio 🇩🇪", None),
        CH_POLLS => ("Polls", None),
        CH_RESULTS => ("Results", None),
        CH_LINKS => ("Links", None),
        CH_SURVEY => ("Survey", None),
        CH_SURVEY_TALK => ("Survey talk", None),
        CH_MEDIA => ("Media", None),
        CH_PLAY => ("Game night", None),
        CH_PLAYED => ("Game nights before", None),
        CH_BACKSTAGE => ("Backstage", None),
        CH_DM_BEN => ("", Some(CLIENT_BEN)),
        CH_DM_ANA => ("", Some(CLIENT_ANA)),
        _ => ("Workshop", None),
    };
    ChannelInfo {
        id: id.into(),
        name: name.into(),
        kind: match with {
            Some(_) => ChannelKind::Direct,
            None => ChannelKind::Voice,
        },
        participants: with
            .into_iter()
            .flat_map(|other| [CLIENT_ME.into(), other.into()])
            .collect(),
        icon: None,
    }
}

/// The messages of every room, and up to which one we have read it. The rooms that are missing
/// here are the ones without a message to give.
pub(super) fn rooms(now_ms: u64) -> Vec<(u64, Vec<Message>, u64)> {
    let mut rooms = vec![
        (CH_LOUNGE, lounge(now_ms), LOUNGE_FIRST + 117),
        (
            CH_BACKLOG,
            history(now_ms, CH_BACKLOG, BACKLOG_FIRST, BACKLOG_UNREAD),
            BACKLOG_FIRST + BACKLOG_MESSAGES - BACKLOG_UNREAD - 1,
        ),
        (
            CH_ARCHIVE,
            archive(now_ms),
            ARCHIVE_FIRST + ARCHIVE_MESSAGES - 1,
        ),
        (
            CH_SLOW_HISTORY,
            history(now_ms, CH_SLOW_HISTORY, SLOW_FIRST, 0),
            SLOW_FIRST + BACKLOG_MESSAGES - 1,
        ),
        (
            CH_BROKEN_HISTORY,
            history(now_ms, CH_BROKEN_HISTORY, BROKEN_FIRST, 0),
            BROKEN_FIRST + BACKLOG_MESSAGES - 1,
        ),
        (CH_NEW, Vec::new(), 0),
        (CH_RECORDINGS, recordings(now_ms), PANORAMA_MESSAGE),
        (CH_PHOTOS, photos(now_ms), PHOTOS_FIRST + PHOTOS - 1),
        (CH_CHEERED, cheered(now_ms), CHEERED_FIRST + 3),
        (CH_SIGNS, signs(now_ms), SIGNS_FIRST + 3),
        (
            CH_ANSWERED,
            answered(now_ms),
            ANSWERED_FIRST + BACKLOG_MESSAGES + 1,
        ),
    ];
    let of_kinds = [
        (CH_POLLS, polls::open(now_ms)),
        (CH_RESULTS, polls::closed(now_ms)),
        (CH_LINKS, polls::links(now_ms)),
        (CH_SURVEY, polls::survey(now_ms, true)),
        (CH_SURVEY_TALK, polls::survey(now_ms, false)),
        (CH_MEDIA, media(now_ms)),
        (CH_PLAY, activities::open(now_ms)),
        (CH_PLAYED, activities::ended(now_ms)),
    ];
    rooms.extend(of_kinds.into_iter().map(|(channel, messages)| {
        let last = messages.last().and_then(|message| message.id.as_u64());
        (channel, messages, last.unwrap_or_default())
    }));
    let mut poke = text(CH_DM_ANA, 35_011, CLIENT_ANA, ago(now_ms, 26), "tea?");
    poke.kind = MessageKind::Poke;
    rooms.extend([
        (
            CH_DM_BEN,
            vec![
                text(
                    CH_DM_BEN,
                    35_000,
                    CLIENT_ME,
                    ago(now_ms, 900),
                    "Is the desk free tonight?",
                ),
                text(
                    CH_DM_BEN,
                    35_001,
                    CLIENT_BEN,
                    ago(now_ms, 43),
                    "It is, from eight.",
                ),
            ],
            35_000,
        ),
        (
            CH_DM_ANA,
            vec![
                text(
                    CH_DM_ANA,
                    35_010,
                    CLIENT_ANA,
                    ago(now_ms, 1500),
                    "Thanks for the notes!",
                ),
                poke,
            ],
            35_010,
        ),
    ]);
    rooms
}

fn ago(now_ms: u64, minutes: u64) -> u64 {
    now_ms.saturating_sub(minutes * MINUTE)
}

fn cheered(now_ms: u64) -> Vec<Message> {
    let of = |n: u64, author, minutes_ago, content: &str| {
        let at = ago(now_ms, minutes_ago);
        text(CH_CHEERED, CHEERED_FIRST + n, author, at, content)
    };
    let mut news = of(0, CLIENT_MIA, 50, "The new mast is up!");
    news.reactions = [
        "👍", "🎉", "🔥", "❤️", "😂", "👏", "🚀", "👀", "🙌", "😮", "💯", "🤝", "📡", "🛠️", "🌅",
        "☕", "✅", "🥳", "😎", "🎶",
    ]
    .iter()
    .zip(0..)
    .map(|(emoji, n)| reaction(emoji, 1 + n * 5 % 13, n % 4 == 0))
    .collect();
    let mut short = of(1, CLIENT_BEN, 44, "Nice work, all of you.");
    short.reactions = vec![reaction("👍", 1, true)];
    let mut ended = of(2, CLIENT_ANA, 30, "");
    ended.kind = MessageKind::CallEnded;
    ended.call_duration_ms = Some(754_000);
    ended.reactions = vec![reaction("👏", 4, false), reaction("📡", 1, true)];
    let mut party = of(3, CLIENT_ANA, 5, "🎉");
    party.reactions = vec![reaction("🎉", 128, false)];
    vec![news, short, ended, party]
}

fn answered(now_ms: u64) -> Vec<Message> {
    let mut all = history(now_ms, CH_ANSWERED, ANSWERED_FIRST, 0);
    "Who has the key to the **mast** shed?".clone_into(&mut all[0].content);
    let of = |n: u64, author, minutes_ago, content: &str| {
        let at = ago(now_ms, minutes_ago);
        text(CH_ANSWERED, ANSWERED_FIRST + n, author, at, content)
    };
    // The first is further up than the newest page reaches.
    let mut late = of(
        BACKLOG_MESSAGES,
        CLIENT_ME,
        4,
        "I do. I will bring it on *Friday*.",
    );
    late.reply = reply_to(&all[0]);
    let mut lost = of(BACKLOG_MESSAGES + 1, CLIENT_BEN, 3, "What did that say?");
    lost.reply = Some(deleted_reply((ANSWERED_FIRST + 500).into()));
    all.extend([late, lost]);
    all
}

fn signs(now_ms: u64) -> Vec<Message> {
    let of = |n: u64, author, minutes_ago, content: &str| {
        let at = ago(now_ms, minutes_ago);
        text(CH_SIGNS, SIGNS_FIRST + n, author, at, content)
    };
    let mut first = of(0, CLIENT_MIA, 30, "The mast is set up.");
    // Its chip names who reacted, when hovered.
    let mut up = reaction("👍", 2, false);
    up.reactors = vec![CLIENT_MIA.into(), CLIENT_ANA.into()];
    up.reactors_loaded = true;
    first.reactions = vec![up];
    let mut plan = of(1, CLIENT_ANA, 20, "The plan:");
    plan.attachments = vec![file(
        5201,
        "3️⃣ 🇩🇪 plan for the 👨‍👩‍👧‍👦 evening at the old station, final.pdf",
        "application/pdf",
        88_000,
        GONE,
    )];
    let mut answer = of(2, CLIENT_BEN, 10, "Got it.");
    answer.reply = reply_to(&first);
    let mut call = of(3, CLIENT_BEN, 5, "");
    call.kind = MessageKind::CallStarted;
    vec![first, plan, answer, call]
}

fn lounge(now_ms: u64) -> Vec<Message> {
    let mut all: Vec<Message> = (0..60)
        .map(|n| {
            let author = [CLIENT_ANA, CLIENT_MIA, CLIENT_BEN][(n / 3 % 3) as usize];
            let content = format!("An older message, number {}.", n + 1);
            let at = ago(now_ms, 9000 - n * 9);
            text(CH_LOUNGE, LOUNGE_FIRST + n, author, at, &content)
        })
        .collect();
    let of = |id: u64, author, minutes_ago, content: &str| {
        text(
            CH_LOUNGE,
            LOUNGE_FIRST + id,
            author,
            ago(now_ms, minutes_ago),
            content,
        )
    };
    let kind = |kind, message: Message| Message { kind, ..message };

    let question = of(
        100,
        CLIENT_ANA,
        1640,
        "Did anybody try the new build on the laptop?",
    );
    let mut edited = of(102, CLIENT_ANA, 1638, "It starts, that much I know.");
    edited.edited_timestamp_ms = Some(ago(now_ms, 1630));
    let mut answer = of(
        103,
        CLIENT_ME,
        1600,
        "Yes, it runs. The share is **much** smoother, see https://example.org/notes for the \
         numbers.",
    );
    answer.reply = reply_to(&question);
    answer.reactions = vec![
        reaction("🔥", 3, true),
        reaction("👍", 1, false),
        reaction("🎉", 12, false),
    ];
    let mut lost = of(104, CLIENT_BEN, 1580, "What did that say?");
    lost.reply = Some(deleted_reply((LOUNGE_FIRST + 99).into()));
    let mut ended = kind(MessageKind::CallEnded, of(109, CLIENT_MIA, 160, ""));
    ended.call_duration_ms = Some(754_000);
    let mut poll = kind(MessageKind::Interactable, of(113, CLIENT_ANA, 90, ""));
    poll.label = Some("Which evening?".into());
    let mut activity = kind(MessageKind::Activity, of(114, CLIENT_BEN, 88, ""));
    activity.label = Some("Chess".into());
    let mut mention = of(
        118,
        CLIENT_ANA,
        12,
        "<@1> have a look when you are back, <@2> has the numbers",
    );
    mention.mentions = vec![CLIENT_ME.into(), CLIENT_MIA.into()];
    all.extend([
        question,
        of(101, CLIENT_ANA, 1639, "I only have it on the desk here."),
        edited,
        answer,
        lost,
        of(105, CLIENT_MIA, 200, "🎉"),
        of(106, CLIENT_BEN, 190, "😀🎉👍"),
        of(
            107,
            CLIENT_BEN,
            189,
            "Before:\n```rust\nfn frames(ring: &Ring) -> usize {\n    // two are kept back\n    \
             ring.len().saturating_sub(2)\n}\n```\n| Codec | fps | GPU |\n|:--|--:|:-:|\n\
             | H264 | 60 | yes |\n| AV1 | 58 | *yes* |",
        ),
        kind(MessageKind::CallStarted, of(108, CLIENT_MIA, 173, "")),
        ended,
        kind(
            MessageKind::Poke,
            of(110, CLIENT_MIA, 150, "are you *there*?"),
        ),
        // Its only file was deleted.
        of(111, CLIENT_MIA, 149, ""),
        kind(MessageKind::Unknown, of(112, CLIENT_BEN, 120, "")),
        poll,
        activity,
        of(
            115,
            // Nobody the directory knows.
            77,
            60,
            "I will be gone by the time you read this, but the text of somebody who left stays, \
             however long it gets and however many lines it needs in a pane of this width.",
        ),
        of(116, CLIENT_ME, 40, "Good to know."),
        of(117, CLIENT_ME, 39, "> however long it gets\n\nQuite."),
        mention,
        of(119, CLIENT_ANA, 11, "They are good."),
        of(120, CLIENT_MIA, 4, "Better than good."),
    ]);
    all
}

const WORDS: [&str; 13] = [
    "the",
    "encoder",
    "keeps",
    "sixty",
    "frames",
    "while",
    "everybody",
    "talks",
    "about",
    "lunch",
    "and",
    "nothing",
    "drops",
];

/// Between one word and three lines, never the same twice in a row.
fn chatter(n: u64) -> String {
    let words = (0..n * 7 % 31 + 2).map(|w| WORDS[((n * 5 + w * w * 2 + w * 3) % 13) as usize]);
    words.collect::<Vec<_>>().join(" ")
}

fn history(now_ms: u64, channel: u64, first: u64, unread: u64) -> Vec<Message> {
    (0..BACKLOG_MESSAGES)
        .map(|n| {
            let author = [CLIENT_ANA, CLIENT_MIA, CLIENT_BEN][(n / 3 % 3) as usize];
            let names_us = n + unread >= BACKLOG_MESSAGES && n % 8 == 4;
            let mut content = chatter(n);
            if names_us {
                content.insert_str(0, "<@1> ");
            }
            let at = ago(now_ms, (BACKLOG_MESSAGES - n) * 6);
            let mut message = text(channel, first + n, author, at, &content);
            if names_us {
                message.mentions = vec![CLIENT_ME.into()];
            }
            message
        })
        .collect()
}

fn archive(now_ms: u64) -> Vec<Message> {
    (0..ARCHIVE_MESSAGES)
        .map(|n| {
            let author = [CLIENT_ANA, CLIENT_MIA, CLIENT_BEN, CLIENT_ME][(n / 3 % 4) as usize];
            let mut content = chatter(n);
            if n % 9 == 0 {
                content = format!("**{content}** and a [link](https://example.org/{n}) for <@2>");
            }
            if n % 23 == 0 {
                content.push_str("\n```rust\nlet frames = 60;\nprintln!(\"{frames}\");\n```");
            }
            if n % 31 == 0 {
                content.push_str("\n\n| Codec | fps |\n|---|---|\n| H264 | 60 |\n| AV1 | 58 |");
            }
            let at = ago(now_ms, (ARCHIVE_MESSAGES - n) * 17);
            let mut message = text(CH_ARCHIVE, ARCHIVE_FIRST + n, author, at, &content);
            if n % 10 == 5 {
                message.attachments = vec![photo(ARCHIVE_FILES + n, n)];
            }
            message
        })
        .collect()
}

fn photo(id: u64, n: u64) -> Attachment {
    file(
        id,
        &format!("photo-{n:03}.png"),
        "image/png",
        310_000 + n * 977,
        &format!("{PHOTO}{n}.png"),
    )
}

fn photos(now_ms: u64) -> Vec<Message> {
    (0..PHOTOS)
        .map(|n| {
            let author = if n % 3 == 0 { CLIENT_ME } else { CLIENT_MIA };
            let at = ago(now_ms, (PHOTOS - n) * 11);
            let mut message = text(CH_PHOTOS, PHOTOS_FIRST + n, author, at, "");
            let id = PHOTO_FILES + n;
            message.attachments = vec![match n % 4 {
                0 => photo(id, n),
                1 => file(
                    id,
                    &format!("take-{n:03}.wav"),
                    "audio/wav",
                    9_000_000 + n * 9_999,
                    GONE,
                ),
                2 => file(
                    id,
                    &format!("notes-{n:03}.md"),
                    "text/markdown",
                    NOTES_BYTES as u64,
                    NOTES,
                ),
                _ => file(
                    id,
                    &format!("export-{n:03}.zip"),
                    "application/zip",
                    40_000_000 + n * 9_999,
                    GONE,
                ),
            }];
            message
        })
        .collect()
}

/// Makes a file public, as the server does, or private again.
pub(super) fn set_public(file: &mut Attachment, public: bool) {
    file.public = public;
    file.share_url = public.then(|| format!("https://pylon.example/share/{}", file.id));
}

fn recordings(now_ms: u64) -> Vec<Message> {
    let public = |mut file: Attachment| {
        set_public(&mut file, true);
        file
    };
    let mut ridge = file(RIDGE_FILE, "ridge at dusk.png", "image/png", 48_213, RIDGE);
    ridge.description = Some("The ridge at dusk, seen from the old station".into());
    let mut pictures = text(
        CH_RECORDINGS,
        PICTURE_MESSAGE,
        CLIENT_MIA,
        ago(now_ms, 60),
        "Pictures, as they come:",
    );
    pictures.attachments = vec![
        ridge,
        file(WAITING_FILE, "slow.png", "image/png", 512_000, NEVER),
        file(5103, "broken.png", "image/png", 7_300, GONE),
        file(
            LARGE_FILE,
            "scan of the whole map, both sheets.png",
            "image/png",
            23 << 20,
            SCAN,
        ),
    ];
    let mut ours = text(
        CH_RECORDINGS,
        PICTURE_MESSAGE + 1,
        CLIENT_ME,
        ago(now_ms, 58),
        "And files:",
    );
    ours.attachments = vec![
        public(file(
            NOTES_FILE,
            "field-notes.md",
            "text/markdown",
            NOTES_BYTES as u64,
            NOTES,
        )),
        file(
            5112,
            "recording of the ridge walk, second draft with corrections.pdf",
            "application/pdf",
            1_204_224,
            GONE,
        ),
        file(5113, "interview.mp3", "audio/mpeg", 5_612_000, GONE),
        file(5114, "later.txt", "text/plain", 900, LATER),
        file(5115, "gone.rs", "text/plain", 900, GONE),
    ];
    let mut theirs = text(
        CH_RECORDINGS,
        PANORAMA_MESSAGE,
        CLIENT_MIA,
        ago(now_ms, 55),
        "",
    );
    theirs.attachments = vec![
        public(file(
            PANORAMA_FILE,
            "panorama.png",
            "image/png",
            // Too large to be fetched before somebody opens it.
            11_310_000,
            PANORAMA,
        )),
        file(LOG_FILE, "mixer.log", "text/plain", 9 << 20, LOG),
        file(
            HANDBOOK_FILE,
            "handbook.md",
            "text/markdown",
            HANDBOOK_BYTES as u64,
            HANDBOOK,
        ),
    ];
    vec![pictures, ours, theirs]
}

fn media(now_ms: u64) -> Vec<Message> {
    let mut sound = text(
        CH_MEDIA,
        MEDIA_FIRST,
        CLIENT_MIA,
        ago(now_ms, 20),
        "Sound clips from the field:",
    );
    sound.attachments = vec![
        file(5401, "field-tone.mp3", "audio/mpeg", 4_406, MEDIA_MP3_URL),
        file(5402, "chime.wav", "audio/wav", 16_078, MEDIA_WAV_URL),
    ];

    let mut broken = text(
        CH_MEDIA,
        MEDIA_FIRST + 1,
        CLIENT_BEN,
        ago(now_ms, 12),
        "Corrupted recording:",
    );
    broken.attachments = vec![file(5403, "broken-take.mp3", "audio/mpeg", 24_576, GONE)];

    let mut film = text(
        CH_MEDIA,
        MEDIA_FIRST + 2,
        CLIENT_ANA,
        ago(now_ms, 5),
        "Test clip from the mast:",
    );
    film.attachments = vec![file(5404, "mast.mp4", "video/mp4", 7_585, MEDIA_MP4_URL)];

    vec![sound, broken, film]
}

/// What becomes of asking for a file.
pub(super) enum Fetched<T> {
    Here(T),
    Refused,
    /// No answer comes.
    Never,
}

/// Whether making a picture takes so long that the window would stand still meanwhile.
pub(super) fn takes_long(url: &str) -> bool {
    url == PANORAMA || url.starts_with(PHOTO)
}

pub(super) fn picture_of(url: &str) -> Fetched<Vec<u8>> {
    let number = |prefix: &str| {
        let rest = url.strip_prefix(prefix)?;
        rest.strip_suffix(".png")?.parse().ok()
    };
    if let Some(n) = number(GROUP_ICON) {
        return Fetched::Here(tiles(80, 80, n * 3));
    }
    if let Some(picture) = avatar(url) {
        return Fetched::Here(picture);
    }
    let photo = number(PHOTO);
    Fetched::Here(match (url, photo) {
        (RIDGE, _) => ridge(1200, 700),
        (SCAN, _) => ridge(1600, 1100),
        (PANORAMA, _) => grid(PANORAMA_SIDE),
        (NEVER, _) => return Fetched::Never,
        (_, Some(n)) => tiles(800, 600, n),
        _ => match polls::picture_elsewhere(url) {
            Some((width, height)) => ridge(width, height),
            None => return Fetched::Refused,
        },
    })
}

/// The text of a file up to `max_bytes`, and whether it goes on.
pub(super) fn text_of(url: &str, max_bytes: usize) -> Fetched<(String, bool)> {
    let (mut whole, more) = match url {
        NOTES => (notes(NOTES_BYTES), false),
        HANDBOOK => (notes(HANDBOOK_BYTES), false),
        // Its size says that it is longer than what is ever read of it.
        LOG => (log(max_bytes), true),
        LATER => return Fetched::Never,
        _ => return Fetched::Refused,
    };
    let cut = whole.floor_char_boundary(max_bytes);
    let more = more || cut < whole.len();
    whole.truncate(cut);
    Fetched::Here((whole, more))
}

const NOTES_PART: &str = "## Section\n\nThe ridge walk starts at the *old* station and goes up \
    through the **pine forest**. See [the map](https://example.org/map) for the way back, and \
    `ring.rs` for the sampler.\n\n- water, two litres\n- a warm layer, \
    [notes](https://example.org)\n- the small recorder 🎙️\n\n> It rained the whole afternoon, so \
    the levels are low.\n\n```rust\npub fn push(&mut self, sample: f32) {\n    \
    self.samples[self.at] = sample; // wraps around\n}\n```\n\n| Take | Length | Level |\n\
    |---|---|---|\n| one | 3:12 | -18 dB |\n| two | 4:40 | -21 dB |\n\n";

/// Markdown of exactly this many bytes.
fn notes(bytes: usize) -> String {
    let mut text = "# Field notes\n\n".to_owned();
    while text.len() + NOTES_PART.len() <= bytes {
        text.push_str(NOTES_PART);
    }
    while text.len() < bytes {
        text.push('.');
    }
    text
}

fn log(bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 100);
    let mut n = 0;
    while text.len() < bytes {
        n += 1;
        let (minute, second, took) = (n / 60 % 60, n % 60, 80 + n * 7 % 41);
        let _ = writeln!(
            text,
            "2026-12-23T19:{minute:02}:{second:02}Z INFO mixer: block {n} rendered in {took} us"
        );
    }
    text
}

fn draw(width: u32, height: u32, bgr: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        for x in 0..width {
            let [b, g, r] = bgr(x, y);
            pixels.extend([b, g, r, 255]);
        }
    }
    let frame = ImageFrame::from_bgra(width, height, pixels, Duration::ZERO);
    encode_png(&RenderImage::from_frames(frame)).unwrap_or_default()
}

/// Hills under an evening sky.
pub(super) fn ridge(width: u32, height: u32) -> Vec<u8> {
    draw(width, height, |x, y| {
        let ridge = height / 2 + (x * 7 % 160).abs_diff(80) + x / 9;
        let sky = (y * 255 / height) as u8;
        if y > ridge {
            [58, 46, 40]
        } else {
            [140 - sky / 3, 90 + sky / 3, 120 + sky / 2]
        }
    })
}

/// A checkered picture whose colour tells its number.
fn tiles(width: u32, height: u32, n: u32) -> Vec<u8> {
    draw(width, height, |x, y| {
        let wave = ((x / 40 + y / 40 + n) % 2) as u8 * 30;
        [
            60 + (n * 37 % 150) as u8 + wave,
            50 + (x * 120 / width) as u8 + wave,
            40 + (y * 150 / height) as u8,
        ]
    })
}

/// Fine lines, which show whether a large picture is drawn sharp.
fn grid(side: u32) -> Vec<u8> {
    draw(side, side, |x, y| {
        if x % 64 < 2 || y % 64 < 2 || (x + side - y) % 256 < 3 {
            [230, 200, 160]
        } else {
            [
                70 - (y * 45 / side) as u8,
                40 + (x * 68 / side) as u8,
                30 + (y * 68 / side) as u8,
            ]
        }
    })
}

/// Somebody's picture: a head and shoulders in two colours. Or the icon of a channel.
pub(super) fn avatar(source: &str) -> Option<Vec<u8>> {
    if source == CHANNEL_ICON {
        return Some(tiles(256, 256, 3));
    }
    let (ground, person) = match source {
        AVATAR_MIA => ([200_u8, 130, 70], [90, 160, 230]),
        AVATAR_ME => ([70, 90, 60], [120, 200, 220]),
        _ => return None,
    };
    Some(draw(256, 256, |x, y| {
        let within = |cx: u32, cy: u32, radius: u32| {
            x.abs_diff(cx).pow(2) + y.abs_diff(cy).pow(2) < radius.pow(2)
        };
        if within(128, 105, 50) || within(128, 280, 110) {
            person
        } else {
            ground.map(|part| part.saturating_sub((y / 4) as u8))
        }
    }))
}
