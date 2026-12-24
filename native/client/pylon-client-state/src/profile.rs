//! What a person's profile shows, worked out from the directory, what the chat core says beyond it
//! and the time; and the changes we make to our own.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use pylon_call_api::{AudioLevel, ChannelKind, Directory, Presence, VideoSource, VoiceInfo};
use pylon_chat_api::{ChannelId, ChatCommand, ClientId, PresenceKind};

use crate::call;
use crate::chat::desk::{
    NOT_CONNECTED_PRESENCE, STATUS_MESSAGE_MAX, check_status_message, dm_with, status_label,
};
use crate::chat::layout::Content;
use crate::{Changed, ClientModel};

const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 60 * MINUTE_MS;
const DAY_MS: u64 = 24 * HOUR_MS;

/// The most days worded as "N d ago"; longer ago than that is a date.
const LAST_SEEN_MAX_DAYS: u64 = 7;
/// How often the times of a profile on screen are worded anew.
pub const PROFILE_REFRESH_MS: u64 = 30_000;

/// How long a share asked for from outside its channel waits for the join and the picture.
pub const JOIN_WATCH_WAIT: Duration = Duration::from_secs(15);

/// Ids carry the milliseconds since 2024-01-01T00:00:00Z above their lowest 22 bits.
const ID_EPOCH_MS: u64 = 1_704_067_200_000;
const ID_TIME_SHIFT: u32 = 22;

/// The least and the most a status message may last, in seconds.
const CLEAR_AFTER_MIN_SECS: u64 = 60;
const CLEAR_AFTER_MAX_SECS: u64 = 7 * 24 * 60 * 60;

/// How long a new status message lasts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClearAfter {
    /// Where the message has it already.
    Keep,
    Never,
    Minutes30,
    Hour,
    Hours4,
    Day,
    Week,
}

impl ClearAfter {
    fn seconds(self) -> Option<u64> {
        Some(match self {
            Self::Keep | Self::Never => return None,
            Self::Minutes30 => 30 * 60,
            Self::Hour => 60 * 60,
            Self::Hours4 => 4 * 60 * 60,
            Self::Day => 24 * 60 * 60,
            Self::Week => 7 * 24 * 60 * 60,
        })
    }
}

/// How long until a moment, in the largest unit it fills: "48 min", "3 h", "2 d". `None` once it
/// has passed.
pub fn time_left(until_ms: Option<u64>, now_ms: u64) -> Option<String> {
    let left = until_ms?.checked_sub(now_ms).filter(|&left| left > 0)?;
    let nearest = |unit: u64| (left + unit / 2) / unit;
    let minutes = nearest(MINUTE_MS).max(1);
    if minutes < 60 {
        return Some(format!("{minutes} min"));
    }
    let hours = nearest(HOUR_MS);
    if hours < 24 {
        return Some(format!("{hours} h"));
    }
    Some(format!("{} d", nearest(DAY_MS)))
}

/// The choices of the status editor with their words; the first is the one it opens on. A message
/// that is to clear itself may keep its time.
pub fn clear_after_choices(expires_at_ms: Option<u64>, now_ms: u64) -> Vec<(ClearAfter, String)> {
    let mut choices: Vec<_> = [
        (ClearAfter::Never, "Don't clear"),
        (ClearAfter::Minutes30, "30 minutes"),
        (ClearAfter::Hour, "1 hour"),
        (ClearAfter::Hours4, "4 hours"),
        (ClearAfter::Day, "1 day"),
        (ClearAfter::Week, "1 week"),
    ]
    .map(|(choice, label)| (choice, label.to_owned()))
    .into();
    if let Some(left) = time_left(expires_at_ms, now_ms) {
        choices.insert(0, (ClearAfter::Keep, format!("Keep ({left})")));
    }
    choices
}

/// What a "Clear after" choice sends, in seconds. Keeping a time sends what is left until it.
pub fn clear_after_secs(
    choice: ClearAfter,
    expires_at_ms: Option<u64>,
    now_ms: u64,
) -> Option<u64> {
    match choice {
        ClearAfter::Keep => {
            let left = expires_at_ms?.saturating_sub(now_ms) / 1000;
            Some(left.clamp(CLEAR_AFTER_MIN_SECS, CLEAR_AFTER_MAX_SECS))
        }
        other => other.seconds(),
    }
}

pub(crate) fn local_date(ms: u64, zone: &TimeZone) -> Option<Date> {
    let at = Timestamp::from_millisecond(i64::try_from(ms).ok()?).ok()?;
    Some(zone.to_datetime(at).date())
}

/// "12 Nov", or "12 Nov 2026".
fn short_date(date: Date, with_year: bool) -> String {
    date.strftime(if with_year { "%-d %b %Y" } else { "%-d %b" })
        .to_string()
}

/// "Last seen 3 h ago": "just now" under a minute, then whole minutes, hours and days as far as
/// "7 d ago", and after that the day it was, with its year when that is not this one. A moment
/// ahead of the clock is "just now".
pub fn last_seen_text(seen_ms: u64, now_ms: u64, zone: &TimeZone) -> String {
    let elapsed = now_ms.saturating_sub(seen_ms);
    let ago = if elapsed < MINUTE_MS {
        return "Last seen just now".to_owned();
    } else if elapsed < HOUR_MS {
        format!("{} min", elapsed / MINUTE_MS)
    } else if elapsed < DAY_MS {
        format!("{} h", elapsed / HOUR_MS)
    } else if elapsed / DAY_MS <= LAST_SEEN_MAX_DAYS {
        format!("{} d", elapsed / DAY_MS)
    } else {
        let Some(day) = local_date(seen_ms, zone) else {
            return "Last seen long ago".to_owned();
        };
        let this_year = local_date(now_ms, zone).is_some_and(|today| today.year() == day.year());
        return format!("Last seen {}", short_date(day, !this_year));
    };
    format!("Last seen {ago} ago")
}

/// When an account was made, from its id. `None` for the id 0.
pub fn member_since_ms(client: &ClientId) -> Option<u64> {
    let id = client.as_u64().filter(|&id| id != 0)?;
    Some((id >> ID_TIME_SHIFT) + ID_EPOCH_MS)
}

/// How long ago an account was made: "1 year, 12 days", "3 years", "40 days" or "Today". The years
/// are whole anniversaries on the calendar in the zone given, the days those since the last one.
/// `None` for a moment still to come.
pub fn member_for_text(since_ms: u64, now_ms: u64, zone: &TimeZone) -> Option<String> {
    if now_ms < since_ms {
        return None;
    }
    let (joined, today) = (local_date(since_ms, zone)?, local_date(now_ms, zone)?);
    // 29 February is 1 March in a year without one.
    let anniversary = |year: i16| {
        Date::new(year, joined.month(), joined.day())
            .or_else(|_| Date::new(year, 3, 1))
            .ok()
    };
    let mut year = today.year();
    if anniversary(year)? > today {
        year -= 1;
    }
    let years = year - joined.year();
    let days = (today - anniversary(year)?).get_days();
    let counted = |n: i32, unit: &str| match n {
        ..=0 => None,
        1 => Some(format!("1 {unit}")),
        n => Some(format!("{n} {unit}s")),
    };
    let parts: Vec<String> = [counted(i32::from(years), "year"), counted(days, "day")]
        .into_iter()
        .flatten()
        .collect();
    Some(if parts.is_empty() {
        "Today".to_owned()
    } else {
        parts.join(", ")
    })
}

/// The dot of a person in a voice channel's list, where only Away and Do Not Disturb have one.
pub fn voice_dot(presence: Presence) -> Option<Presence> {
    matches!(presence, Presence::Away | Presence::DoNotDisturb).then_some(presence)
}

/// How somebody is muted in voice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteKind {
    Muted,
    Deafened,
    MutedByModerator,
    DeafenedByModerator,
}

/// The mute shown beside where somebody is in voice. A moderator's hold outranks what they set
/// themselves, and deafened says more than muted.
pub fn mute_chip(voice: &VoiceInfo) -> Option<(MuteKind, &'static str)> {
    if voice.gagged {
        Some((MuteKind::MutedByModerator, "Muted by a moderator"))
    } else if voice.server_deafened {
        Some((MuteKind::DeafenedByModerator, "Deafened by a moderator"))
    } else if voice.deafened {
        Some((MuteKind::Deafened, "Deafened"))
    } else if voice.muted {
        Some((MuteKind::Muted, "Muted"))
    } else {
        None
    }
}

/// The accent button of somebody's profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileAction {
    /// Join them where they are in voice (`Action::JoinChannel`).
    Join { channel: ChannelId, label: String },
    /// Open the DM with them (`Action::OpenDirect`).
    Message,
}

/// Where somebody is in voice, when we can see the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRow {
    pub channel: ChannelId,
    /// "In voice · General", "In a call · Mia".
    pub title: String,
    /// `None` while they are alone.
    pub with: Option<Company>,
    /// How they are muted, and the words for it.
    pub chip: Option<(MuteKind, &'static str)>,
}

/// Who else is in somebody's voice channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Company {
    /// The one or two that are named. The id is `None` for ourselves, called "you".
    pub named: Vec<(Option<ClientId>, String)>,
    /// The names of the others, who are only counted.
    pub rest: Vec<String>,
}

impl Company {
    /// "With Brisk, Otter and 2 others"
    pub fn line(&self) -> String {
        let names: Vec<&str> = self.named.iter().map(|(_, name)| name.as_str()).collect();
        match self.rest.len() {
            0 => format!("With {}", names.join(" and ")),
            1 => format!("With {} and 1 other", names.join(", ")),
            more => format!("With {} and {more} others", names.join(", ")),
        }
    }
}

/// What the button of a share's row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchButton {
    /// Our own share (`Action::FocusClientStream`).
    Open,
    /// `Action::FocusClientStream`
    Watch,
    /// `Action::JoinAndWatch`
    JoinAndWatch,
}

/// Where somebody shares their screen, when we can see the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRow {
    pub channel: ChannelId,
    pub title: &'static str,
    pub detail: String,
    pub button: Option<WatchButton>,
}

/// A share to be watched once we are in its channel.
#[derive(Debug, Clone)]
pub(crate) struct PendingWatch {
    pub channel: ChannelId,
    pub client: ClientId,
    pub until: Instant,
    /// The call was seen heading there.
    pub joining: bool,
}

/// Everything a profile says.
#[derive(Debug, Clone, PartialEq)]
pub struct ProfileView {
    pub client: ClientId,
    pub is_self: bool,
    pub name: String,
    pub avatar: Option<String>,
    pub presence: Presence,
    pub status: &'static str,
    pub status_message: Option<String>,
    /// "Clears in 48 min"
    pub clears_in: Option<String>,
    /// Only while they are offline.
    pub last_seen: Option<String>,
    pub about: Option<String>,
    /// "14 Mar 2026"
    pub joined: Option<String>,
    /// "1 year, 12 days"
    pub member_for: Option<String>,
    /// "0.1.9 (Linux) · Desktop"
    pub version: Option<String>,
    /// `None` on our own.
    pub action: Option<ProfileAction>,
    /// Whether a call button beside it adds anything.
    pub can_call: bool,
    pub voice: Option<VoiceRow>,
    pub share: Option<ShareRow>,
    /// How loud we hear them, while they are in voice.
    pub volume: Option<AudioLevel>,
}

/// What we change about ourselves.
#[derive(Debug, Clone)]
pub enum MeAction {
    /// `Offline` is "Invisible".
    SetStatus(PresenceKind),
    /// The status editor was saved. Blank text clears the message.
    SaveStatusMessage {
        text: String,
        clear_after: ClearAfter,
    },
    ClearStatusMessage,
    SetName(String),
    /// Blank text removes it.
    SetAbout(String),
    /// A `data:` URL, or `None` to remove the picture.
    SetAvatar(Option<String>),
    /// An editor of a profile page opened, its text changed, or it closed.
    Typed(ProfileDraft),
}

/// What an editor of a profile page holds. `None`: it is closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileDraft {
    Name(Option<String>),
    /// The status message, and when it is to clear itself.
    Status(Option<(String, ClearAfter)>),
    About(Option<String>),
    /// The note of a poke for this person.
    Poke(ClientId, Option<String>),
}

/// What the open editors of the profile pages hold. A page's view goes when another tab comes to
/// the front, and a new one opens its editors again with this.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileDrafts {
    pub name: Option<String>,
    pub status: Option<(String, ClearAfter)>,
    pub about: Option<String>,
    pub pokes: BTreeMap<ClientId, String>,
}

impl ProfileDrafts {
    fn take(&mut self, draft: ProfileDraft) {
        match draft {
            ProfileDraft::Name(text) => self.name = text,
            ProfileDraft::Status(message) => self.status = message,
            ProfileDraft::About(text) => self.about = text,
            ProfileDraft::Poke(client, Some(note)) => {
                self.pokes.insert(client, note);
            }
            ProfileDraft::Poke(client, None) => {
                self.pokes.remove(&client);
            }
        }
    }
}

fn device_label(device: Option<&str>) -> Option<&'static str> {
    match device?.to_ascii_lowercase().as_str() {
        "desktop" => Some("Desktop"),
        "mobile" => Some("Mobile"),
        "web" => Some("Web"),
        _ => None,
    }
}

/// Who else is in somebody's channel: we come first as "you", then by name, two of them named.
fn company(
    directory: &Directory,
    client: &ClientId,
    channel: &ChannelId,
    me: Option<&ClientId>,
) -> Option<Company> {
    let mut named: Vec<(Option<ClientId>, String)> = directory
        .voice
        .iter()
        .filter(|(id, voice)| &voice.channel == channel && *id != client)
        .map(|(id, _)| {
            if Some(id) == me {
                return (None, "you".to_owned());
            }
            let name = directory.clients.get(id).map(|c| c.name.as_str());
            let name = name.filter(|name| !name.is_empty()).unwrap_or("Unknown");
            (Some(id.clone()), name.to_owned())
        })
        .collect();
    named.sort_by_cached_key(|(id, name)| (id.is_some(), name.to_lowercase()));
    let rest = named.split_off(named.len().min(2));
    (!named.is_empty()).then(|| Company {
        named,
        rest: rest.into_iter().map(|(_, name)| name).collect(),
    })
}

/// The count under an editor, measured as the server measures: trimmed, in code points. The `bool`:
/// too long to save.
pub fn text_counter(text: &str, limit: usize) -> (String, bool) {
    let count = text.trim().chars().count();
    (format!("{count} / {limit}"), count > limit)
}

impl ClientModel {
    /// The longest status message and the longest About me the server takes.
    /// The second is `None` when it names none.
    pub fn profile_limits(&self) -> (usize, Option<usize>) {
        let limits = self.chat.limits.as_ref();
        (
            limits
                .and_then(|l| l.status_message_chars)
                .unwrap_or(STATUS_MESSAGE_MAX),
            limits.and_then(|l| l.about_chars),
        )
    }

    /// What somebody's profile shows. `None` for one who is not on the server.
    pub fn profile_view(&self, client: &ClientId, now: Instant) -> Option<ProfileView> {
        let directory = &self.core.directory;
        let info = directory.clients.get(client)?;
        let me = self.self_id();
        let is_self = me == Some(client);
        let server_now = self.server_now(now);
        let extra = self.chat.extras.get(client);
        let connected = is_self || info.presence != Presence::Offline;
        let channel_name = |id: &ChannelId| call::channel_display_name(id, me, directory);
        let visible = |id: &ChannelId| {
            let mut channels = directory.channels.iter();
            channels.find(|c| &c.id == id && self.sees(id))
        };

        let version = if is_self {
            self.host.app_version.as_deref()
        } else {
            extra.and_then(|e| e.version.as_deref())
        };
        let version = version
            .filter(|v| connected && !v.is_empty() && *v != "unknown")
            .map(
                |v| match device_label(extra.and_then(|e| e.device.as_deref())) {
                    Some(device) => format!("{v} · {device}"),
                    None => v.to_owned(),
                },
            );

        let voice_info = directory.voice.get(client);
        let in_voice = voice_info.and_then(|voice| visible(&voice.channel));
        let ours = self.active_channel();
        let action = (!is_self).then(|| match in_voice {
            Some(channel) if Some(&channel.id) != ours => ProfileAction::Join {
                channel: channel.id.clone(),
                label: if channel.kind == ChannelKind::Direct {
                    "Join call".to_owned()
                } else {
                    format!("Join {}", channel_name(&channel.id))
                },
            },
            _ => ProfileAction::Message,
        });
        // While they are in our own DM's call, Call would open that same call.
        let our_dm = me.and_then(|me| dm_with(directory, me, client));
        let can_call =
            !is_self && in_voice.is_none_or(|channel| our_dm.as_ref() != Some(&channel.id));

        let voice = in_voice.zip(voice_info).map(|(channel, voice)| VoiceRow {
            channel: channel.id.clone(),
            title: format!(
                "{} · {}",
                if channel.kind == ChannelKind::Direct {
                    "In a call"
                } else {
                    "In voice"
                },
                channel_name(&channel.id)
            ),
            with: company(directory, client, &channel.id, me),
            chip: mute_chip(voice),
        });
        let share = directory
            .streams
            .iter()
            .filter(|stream| &stream.owner == client)
            .find_map(|stream| visible(&stream.channel))
            .map(|channel| {
                let here = Some(&channel.id) == ours;
                ShareRow {
                    channel: channel.id.clone(),
                    title: if is_self {
                        "Sharing your screen"
                    } else {
                        "Sharing their screen"
                    },
                    detail: format!("Live in {}", channel_name(&channel.id)),
                    button: match (is_self, here) {
                        (true, true) => Some(WatchButton::Open),
                        (true, false) => None,
                        (false, true) => Some(WatchButton::Watch),
                        (false, false) => Some(WatchButton::JoinAndWatch),
                    },
                }
            });
        let volume = (!is_self && voice.is_some()).then(|| {
            self.core
                .settings
                .peer_audio(self.server_host().unwrap_or(""), client.as_str())
        });

        Some(ProfileView {
            client: client.clone(),
            is_self,
            name: self.name_of(client).to_owned(),
            avatar: info.avatar.clone(),
            presence: info.presence,
            status: status_label(info.presence, is_self),
            status_message: extra.and_then(|e| e.status_message.clone()),
            clears_in: extra
                .and_then(|e| time_left(e.status_expires_at_ms, server_now))
                .map(|left| format!("Clears in {left}")),
            last_seen: extra
                .filter(|_| !connected)
                .and_then(|e| e.last_seen_ms)
                .map(|seen| last_seen_text(seen, server_now, &self.host.zone)),
            about: extra.and_then(|e| e.about.clone()),
            joined: member_since_ms(client)
                .and_then(|ms| local_date(ms, &self.host.zone))
                .map(|day| short_date(day, true)),
            member_for: member_since_ms(client)
                .and_then(|ms| member_for_text(ms, server_now, &self.host.zone)),
            version,
            action,
            can_call,
            voice,
            share,
            volume,
        })
    }

    /// What hovering somebody's status dot says: "Away — fishing". The message shows while they are
    /// offline too.
    pub fn status_tooltip(&self, client: &ClientId) -> Option<String> {
        let info = self.core.directory.clients.get(client)?;
        let label = status_label(info.presence, self.self_id() == Some(client));
        let message = self
            .chat
            .extras
            .get(client)
            .and_then(|extra| extra.status_message.as_deref())
            .filter(|message| !message.is_empty());
        Some(match message {
            Some(message) => format!("{label} — {message}"),
            None => label.to_owned(),
        })
    }

    /// The profiles some pane has in front.
    pub(crate) fn profiles_on_screen(&self, now: Instant) -> Vec<ProfileView> {
        if self.ui.page != crate::Page::Stage {
            return Vec::new();
        }
        let layout = &self.chat.layout;
        layout
            .panes()
            .iter()
            .filter_map(|pane| layout.front_tab(pane))
            .filter_map(|tab| match &tab.content {
                Content::Profile(client) => self.profile_view(client, now),
                _ => None,
            })
            .collect()
    }

    pub(crate) fn act_on_me(&mut self, action: MeAction, now: Instant) {
        match action {
            MeAction::SetStatus(status) => {
                if self.set_presence(Some(status), None, None, now) {
                    self.chat.idle.manual_status_selected();
                    self.keep_whose_away();
                }
            }
            MeAction::SaveStatusMessage { text, clear_after } => {
                let extra = self
                    .self_id()
                    .and_then(|me| self.chat.extras.get(me))
                    .cloned()
                    .unwrap_or_default();
                let limit = self.chat.limits.as_ref();
                let next = Some(text.trim()).filter(|text| !text.is_empty());
                let message =
                    match check_status_message(next, limit.and_then(|l| l.status_message_chars)) {
                        Ok(message) => message,
                        Err(error) => return self.say_error(error, None, now),
                    };
                let server_now = self.server_now(now);
                let opened_on = clear_after_choices(extra.status_expires_at_ms, server_now)[0].0;
                let unchanged = message == extra.status_message
                    && (message.is_none() || clear_after == opened_on);
                if unchanged {
                    return;
                }
                let secs = message.as_ref().and_then(|_| {
                    clear_after_secs(clear_after, extra.status_expires_at_ms, server_now)
                });
                self.set_presence(None, Some(message), secs, now);
            }
            MeAction::ClearStatusMessage => {
                self.set_presence(None, Some(None), None, now);
            }
            MeAction::SetName(name) => {
                let name = name.trim().to_owned();
                if !name.is_empty() {
                    self.patch_self(Some(name), None, None);
                }
            }
            MeAction::SetAbout(about) => {
                let about = about.trim();
                let limit = self.chat.limits.as_ref().and_then(|l| l.about_chars);
                if let Some(limit) = limit.filter(|&limit| about.chars().count() > limit) {
                    return self.say_error(
                        format!("About me is limited to {limit} characters"),
                        None,
                        now,
                    );
                }
                let about = (!about.is_empty()).then(|| about.to_owned());
                self.patch_self(None, Some(about), None);
            }
            MeAction::SetAvatar(avatar) => self.patch_self(None, None, Some(avatar)),
            MeAction::Typed(draft) => self.chat.profile_drafts.take(draft),
        }
    }

    fn set_presence(
        &mut self,
        status: Option<PresenceKind>,
        status_message: Option<Option<String>>,
        clear_after_secs: Option<u64>,
        now: Instant,
    ) -> bool {
        // It goes over the event socket, so a session is not enough.
        let sent = self.is_link_connected()
            && self.chat.send(ChatCommand::SetPresence {
                status,
                status_message,
                clear_after_secs,
            });
        if !sent {
            self.say_error(NOT_CONNECTED_PRESENCE, None, now);
        }
        sent
    }

    fn patch_self(
        &mut self,
        nickname: Option<String>,
        about: Option<Option<String>>,
        avatar: Option<Option<String>>,
    ) {
        self.chat.send(ChatCommand::PatchSelf {
            nickname,
            about,
            avatar,
        });
    }

    // ── Watching from outside the channel ──────────────────────────────────

    /// A share asked for from outside its channel: focused once we are there and have it, given up
    /// when we go elsewhere, when it ends, or when it takes too long.
    pub(crate) fn follow_watch(&mut self, now: Instant) {
        use pylon_call_api::CallPhase;

        let Some(watch) = self.chat.watch.clone() else {
            return;
        };
        let PendingWatch {
            channel,
            client,
            until,
            joining,
        } = watch;
        let heading = match &self.core.call.phase {
            CallPhase::Joining { channel }
            | CallPhase::Connected { channel }
            | CallPhase::Reconnecting { channel } => Some(channel),
            CallPhase::Switching { to, .. } => Some(to),
            CallPhase::None | CallPhase::Leaving { .. } => None,
        };
        let live = self
            .core
            .directory
            .streams
            .iter()
            .any(|stream| stream.channel == channel && stream.owner == client);
        if heading == Some(&channel)
            && let Some(watch) = &mut self.chat.watch
        {
            watch.joining = true;
        }
        // Until the join shows we are still where we were.
        let elsewhere = joining && heading != Some(&channel);
        if now >= until || !live || elsewhere {
            self.chat.watch = None;
            return;
        }
        if self.active_channel() != Some(&channel) {
            return;
        }
        let tile = self
            .all_tiles()
            .into_iter()
            .find(|tile| tile.client == client && tile.source == VideoSource::Screen);
        if let Some(tile) = tile {
            self.chat.watch = None;
            let (mut changed, mut commands) = (Changed::EMPTY, Vec::new());
            self.focus_stream(tile, now, &mut changed, &mut commands);
            self.chat.mark(changed);
            self.chat.gathered.commands.append(&mut commands);
        }
    }
}
