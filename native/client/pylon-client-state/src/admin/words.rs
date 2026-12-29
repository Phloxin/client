//! What the administration says, and what it checks before it asks the server.

use pylon_chat_api::{AdminAsk, ChannelEdit, RegistrationMode, ServerLimits};

/// The longest reason of a kick or a ban, in characters.
pub const REASON_MAX: usize = 512;
/// The longest name of a group, in characters.
pub const GROUP_NAME_MAX: usize = 64;
/// The longest label of an invite, in characters.
pub const INVITE_LABEL_MAX: usize = 64;
/// How often an invite can be used at most, when it has a limit.
pub const INVITE_USES_MAX: u32 = 1000;
/// The most people a channel's limit can be set to.
pub const USER_LIMIT_MAX: u32 = 999;
/// The longest name and description of a channel when the server does not say.
pub const CHANNEL_NAME_MAX: usize = 100;
pub const CHANNEL_DESCRIPTION_MAX: usize = 1024;
/// The largest picture of a channel or a group when the server does not say.
pub const ICON_MAX_BYTES: u64 = 5 * 1024 * 1024;

const SECOND: u64 = 1_000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// The longest a ban with an end can last.
pub const BAN_MAX_MS: u64 = 28 * DAY;
const INVITE_MIN_MS: u64 = MINUTE;
const INVITE_MAX_MS: u64 = 30 * DAY;

/// How long a ban can be chosen to last, in milliseconds. After these comes "Custom…", whose
/// seconds [`custom_ban_ms`] reads.
pub const BAN_LENGTHS: [(&str, u64); 5] = [
    ("Permanent", 0),
    ("1 hour", HOUR),
    ("1 day", DAY),
    ("1 week", 7 * DAY),
    ("4 weeks", BAN_MAX_MS),
];

/// How long an invite of one's own making can be chosen to last, in milliseconds.
pub const INVITE_LENGTHS: [(&str, u64); 5] = [
    ("10 minutes", 10 * MINUTE),
    ("1 hour", HOUR),
    ("1 day", DAY),
    ("7 days", INVITE_LENGTH_DEFAULT),
    ("30 days", INVITE_MAX_MS),
];
/// The one chosen at first.
pub const INVITE_LENGTH_DEFAULT: u64 = 7 * DAY;

/// The invites made with one click: what the button says, how long it lasts, how often it can be
/// used.
pub const INVITE_PRESETS: [(&str, u64, Option<u32>); 2] = [
    ("Link (7 days, unlimited)", 7 * DAY, None),
    ("One-time code (10 min, 1 use)", 10 * MINUTE, Some(1)),
];

/// The two ways to register: the mode, its name and the line under it.
pub const REGISTRATION_MODES: [(RegistrationMode, &str, &str); 2] = [
    (
        RegistrationMode::Open,
        "Open",
        "Anyone who can reach the server can create an account.",
    ),
    (
        RegistrationMode::Invite,
        "Invite only",
        "New accounts need an invite code or link.",
    ),
];

/// What is said once the view has put it on the clipboard (`DeskAction::Say`).
pub const RESET_CODE_COPIED: &str = "Reset code copied";
pub const INVITE_CODE_COPIED: &str = "Invite code copied";
pub const INVITE_LINK_COPIED: &str = "Invite link copied";

/// How long a ban lasts whose seconds were typed.
pub fn custom_ban_ms(text: &str) -> Result<u64, String> {
    let seconds = text.trim().parse::<u64>().ok().filter(|&s| s > 0);
    let seconds = seconds.ok_or("Enter how many seconds the ban lasts.")?;
    seconds
        .checked_mul(SECOND)
        .filter(|&ms| ms <= BAN_MAX_MS)
        .ok_or_else(|| BAN_TOO_LONG.to_owned())
}

const BAN_TOO_LONG: &str = "A ban lasts at most 4 weeks.";

/// "2d 3h 14m": no leading units that are 0, and always the minutes.
pub fn uptime_text(ms: u64) -> String {
    let (days, hours, minutes) = (ms / DAY, ms % DAY / HOUR, ms % HOUR / MINUTE);
    let mut text = String::new();
    if days > 0 {
        text += &format!("{days}d ");
    }
    if hours > 0 {
        text += &format!("{hours}h ");
    }
    text + &format!("{minutes}m")
}

/// What failed, before the colon and the reason.
pub(super) fn failure(ask: &AdminAsk) -> &'static str {
    match ask {
        AdminAsk::Roles => "Failed to load roles",
        AdminAsk::Groups => "Failed to load groups",
        AdminAsk::GiveRole { give: true, .. } => "Failed to assign role",
        AdminAsk::GiveRole { give: false, .. } => "Failed to remove role",
        AdminAsk::GiveGroup { .. } => "Failed to update group",
        AdminAsk::CreateGroup { .. } => "Failed to create group",
        AdminAsk::Kick { .. } => "Failed to kick user",
        AdminAsk::Bans => "Failed to load bans",
        AdminAsk::Ban { .. } => "Failed to ban user",
        AdminAsk::Unban(_) => "Failed to unban user",
        AdminAsk::ResetCode(_) => "Failed to issue a reset code",
        AdminAsk::Move { .. } => "Failed to move user",
        AdminAsk::Gag { on: true, .. } => "Failed to gag user",
        AdminAsk::Gag { on: false, .. } => "Failed to ungag user",
        AdminAsk::CreateChannel { .. } => "Failed to create channel",
        AdminAsk::EditChannel { edit, .. } => match edit {
            ChannelEdit::Name(_) => "Failed to rename channel",
            ChannelEdit::Description(_) => "Failed to update channel description",
            ChannelEdit::UserLimit(_) => "Failed to update user limit",
            ChannelEdit::Icon(_) => "Failed to set channel icon",
            ChannelEdit::After(_) => "Failed to reorder channel",
        },
        AdminAsk::DeleteChannel(_) => "Failed to delete channel",
        AdminAsk::SetOverwrite { .. } => "Failed to update channel permissions",
        AdminAsk::RemoveOverwrite { .. } => "Failed to remove channel permission",
        AdminAsk::ServerFacts => "Could not load server info",
        AdminAsk::Settings => "Failed to load server settings",
        AdminAsk::SetRegistration(_) => "Failed to change registration",
        AdminAsk::Invites => "Failed to load invites",
        AdminAsk::CreateInvite { .. } => "Failed to create invite",
        AdminAsk::RevokeInvite(_) => "Failed to revoke invite",
    }
}

/// What is said when the server took a change of a channel.
pub(super) fn channel_changed(ask: &AdminAsk) -> Option<&'static str> {
    Some(match ask {
        AdminAsk::EditChannel { edit, .. } => match edit {
            ChannelEdit::Name(_) => "Channel renamed",
            ChannelEdit::Description(_) => "Channel description updated",
            ChannelEdit::UserLimit(_) => "User limit updated",
            ChannelEdit::Icon(Some(_)) => "Channel icon updated",
            ChannelEdit::Icon(None) => "Channel icon removed",
            ChannelEdit::After(_) => "Channel moved",
        },
        AdminAsk::SetOverwrite { .. } => "Channel permissions updated",
        AdminAsk::RemoveOverwrite { .. } => "Channel permission removed",
        _ => return None,
    })
}

fn too_long(what: &str, text: &str, max: usize) -> Result<(), String> {
    if text.chars().count() > max {
        return Err(format!("{what} is too long (max {max} characters)."));
    }
    Ok(())
}

fn trimmed(text: &mut Option<String>) {
    *text = text
        .take()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
}

/// The bytes a `data:` URL holds, from the length of its base64.
fn data_url_bytes(url: &str) -> u64 {
    let data = url.split_once(',').map_or(url, |(_, data)| data);
    (data.trim_end_matches('=').len() as u64) * 3 / 4
}

fn icon_fits(icon: Option<&str>, limits: Option<&ServerLimits>) -> Result<(), String> {
    let max = limits
        .and_then(|limits| limits.image_bytes)
        .unwrap_or(ICON_MAX_BYTES);
    if icon.is_some_and(|icon| data_url_bytes(icon) > max) {
        let max = crate::chat::desk::format_bytes(max);
        return Err(format!("The picture is larger than {max}."));
    }
    Ok(())
}

pub(super) fn name_max(limits: Option<&ServerLimits>) -> usize {
    limits
        .and_then(|limits| limits.channel_name_chars)
        .unwrap_or(CHANNEL_NAME_MAX)
}

pub(super) fn description_max(limits: Option<&ServerLimits>) -> usize {
    limits
        .and_then(|limits| limits.channel_description_chars)
        .unwrap_or(CHANNEL_DESCRIPTION_MAX)
}

/// Trims what was typed and says why the server would refuse it.
pub(super) fn check(ask: &mut AdminAsk, limits: Option<&ServerLimits>) -> Result<(), String> {
    match ask {
        AdminAsk::CreateGroup { name, icon } => {
            *name = name.trim().to_owned();
            if name.is_empty() {
                return Err("Group name is required.".to_owned());
            }
            too_long("Group name", name, GROUP_NAME_MAX)?;
            icon_fits(icon.as_deref(), limits)
        }
        AdminAsk::Kick { reason, .. } => {
            trimmed(reason);
            too_long("Reason", reason.as_deref().unwrap_or(""), REASON_MAX)
        }
        AdminAsk::Ban {
            reason,
            duration_ms,
            ..
        } => {
            trimmed(reason);
            too_long("Reason", reason.as_deref().unwrap_or(""), REASON_MAX)?;
            if *duration_ms > BAN_MAX_MS {
                return Err(BAN_TOO_LONG.to_owned());
            }
            Ok(())
        }
        AdminAsk::CreateChannel {
            name, user_limit, ..
        } => {
            *name = super::channel::checked_name(name, name_max(limits))?;
            limit_fits(*user_limit)
        }
        AdminAsk::EditChannel { edit, .. } => match edit {
            ChannelEdit::Name(name) => {
                *name = super::channel::checked_name(name, name_max(limits))?;
                Ok(())
            }
            ChannelEdit::Description(text) => {
                *text = text.trim().to_owned();
                too_long("Channel description", text, description_max(limits))
            }
            ChannelEdit::UserLimit(limit) => limit_fits(*limit),
            ChannelEdit::Icon(icon) => icon_fits(icon.as_deref(), limits),
            ChannelEdit::After(_) => Ok(()),
        },
        AdminAsk::CreateInvite {
            label,
            expires_in_ms,
            max_uses,
        } => {
            trimmed(label);
            too_long("Label", label.as_deref().unwrap_or(""), INVITE_LABEL_MAX)?;
            if !(INVITE_MIN_MS..=INVITE_MAX_MS).contains(expires_in_ms) {
                return Err("An invite lasts from 1 minute to 30 days.".to_owned());
            }
            if max_uses.is_some_and(|uses| !(1..=INVITE_USES_MAX).contains(&uses)) {
                return Err(INVITE_USES.to_owned());
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

const INVITE_USES: &str = "Max uses must be a whole number from 1 to 1000.";

/// How often an invite can be used, as typed: nothing typed is without a limit.
pub(super) fn typed_uses(text: &str) -> Result<Option<u32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    text.parse().map(Some).map_err(|_| INVITE_USES.to_owned())
}

fn limit_fits(limit: u32) -> Result<(), String> {
    if limit > USER_LIMIT_MAX {
        return Err(super::channel::LIMIT_TOO_HIGH.to_owned());
    }
    Ok(())
}
