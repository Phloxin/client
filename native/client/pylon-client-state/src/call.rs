use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use pylon_call_api::{
    AccountState, CallPhase, CallQuality, ChannelId, ChannelInfo, ChannelKind, ClientId, Directory,
    EventLink, Presence, TileKey,
};
use pylon_chat_api::{AnswerId, FileId, MessageId, RoomId};

use crate::activities::{HostWindow, TabClose};
use crate::stream_view::Zoom;
use crate::{Changed, ClientModel};

/// Pending action guarded by a confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmAction {
    Join(ChannelId),
    CallUser(ClientId),
    /// Join a channel to watch this share in it.
    JoinAndWatch(ChannelId, ClientId),
    SignOut,
    DeleteMessage {
        channel: ChannelId,
        message: MessageId,
    },
    DeleteFile {
        channel: ChannelId,
        file: FileId,
    },
    ClosePoll {
        channel: ChannelId,
        message: MessageId,
    },
    RemovePollOption {
        channel: ChannelId,
        message: MessageId,
        answer: AnswerId,
    },
    /// End an activity room for everyone.
    EndActivity(RoomId),
    /// Close tabs, one of them of a room where that costs us the round.
    LeaveRound(TabClose),
}

impl ConfirmAction {
    /// Whether it was asked because of the call we are in, and means nothing once that is another.
    pub(crate) fn is_of_the_call(&self) -> bool {
        !matches!(
            self,
            Self::DeleteMessage { .. }
                | Self::DeleteFile { .. }
                | Self::ClosePoll { .. }
                | Self::RemovePollOption { .. }
                | Self::EndActivity(_)
                | Self::LeaveRound(_)
        )
    }
}

/// Modal confirmation dialog: before leaving a call, signing out during one, or deleting something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmDialog {
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub cancel_label: String,
    pub action: ConfirmAction,
}

/// What kind of target a voice move enters, used to word the confirmation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveTargetKind {
    Channel,
    NewCall,
    RunningCall,
}

/// State of the call button in a DM's call page header and on a person/group row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallButtonState {
    Start {
        enabled: bool,
    },
    Join {
        in_call_names: Vec<String>,
        tooltip: String,
        enabled: bool,
    },
    Joining,
    Switching,
    Leaving,
    Leave,
}

impl CallButtonState {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Start { .. } => "Start call",
            Self::Join { .. } => "Join",
            Self::Joining => "Joining…",
            Self::Switching => "Switching call…",
            Self::Leaving => "Leaving…",
            Self::Leave => "Leave",
        }
    }

    pub fn enabled(&self) -> bool {
        match self {
            Self::Start { enabled } | Self::Join { enabled, .. } => *enabled,
            Self::Joining | Self::Switching | Self::Leaving => false,
            Self::Leave => true,
        }
    }
}

/// The call of a direct chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmCall {
    /// Others are in it.
    Live,
    /// We are in it.
    Joined,
}

/// Status of an absent participant in a DM call bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbsentStatus {
    CanRing,
    Ringing,
    Offline,
}

impl AbsentStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::CanRing => "Ring",
            Self::Ringing => "Ringing…",
            Self::Offline => "Offline",
        }
    }
}

/// One participant chip in the DM call bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallBarEntry {
    pub id: ClientId,
    pub name: String,
    pub avatar: Option<String>,
    pub is_self: bool,
    pub in_call: bool,
    pub speaking: bool,
    pub muted: bool,
    pub deafened: bool,
    pub streaming: bool,
    pub watchable: bool,
    pub absent_status: Option<AbsentStatus>,
}

impl CallBarEntry {
    /// Tooltip description of this chip.
    pub fn tooltip(&self) -> String {
        if !self.in_call {
            return match self.absent_status {
                Some(AbsentStatus::Ringing) => format!("{} · Ringing…", self.name),
                Some(AbsentStatus::Offline) => format!("{} · Offline", self.name),
                _ => format!("{} · Not in the call", self.name),
            };
        }
        if self.deafened {
            format!("{} · Deafened", self.name)
        } else if self.muted {
            format!("{} · Muted", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// Quality bucket for the voice connection bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionQuality {
    Measuring,
    Good,
    Fair,
    Poor,
}

impl ConnectionQuality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Measuring => "Measuring",
            Self::Good => "Good",
            Self::Fair => "Fair",
            Self::Poor => "Poor",
        }
    }

    pub fn signal_bars(self) -> u8 {
        match self {
            Self::Measuring | Self::Good => 3,
            Self::Fair => 2,
            Self::Poor => 1,
        }
    }
}

/// One entry in the connection popover's E2EE listener list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct E2eeListener {
    pub id: ClientId,
    pub is_self: bool,
    pub name: Option<String>,
}

impl E2eeListener {
    pub fn is_unknown(&self) -> bool {
        !self.is_self && self.name.is_none()
    }
}

/// Summary of E2EE state for the connection bar and connection popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct E2eeSummary {
    pub encrypted: bool,
    pub call_code: Option<String>,
    pub listeners: Vec<E2eeListener>,
    pub unknown_count: usize,
    pub warning: Option<String>,
}

/// Projection of the dock's voice connection bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionBarView {
    pub channel_id: ChannelId,
    pub channel_name: String,
    pub label: &'static str,
    pub signal_bars: u8,
    pub quality: ConnectionQuality,
    pub is_reconnecting: bool,
    pub ping: Option<String>,
    pub e2ee: E2eeSummary,
    pub tooltip: String,
}

/// Voice status icon for a member row in a voice channel, in strict priority order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberStatusIcon {
    Gagged,
    MutedByYou,
    Deafened,
    Muted,
    Speaking,
    Idle,
}

impl MemberStatusIcon {
    pub fn label(self) -> &'static str {
        match self {
            Self::Gagged => "Gagged",
            Self::MutedByYou => "Muted by you",
            Self::Deafened => "Deafened",
            Self::Muted => "Muted",
            Self::Speaking => "Speaking",
            Self::Idle => "Not speaking",
        }
    }
}

/// One member row rendered under a voice channel in the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    pub id: ClientId,
    pub name: String,
    pub avatar: Option<String>,
    pub is_self: bool,
    pub status: MemberStatusIcon,
    pub connecting: bool,
    pub connecting_tooltip: Option<String>,
    pub streaming: bool,
    pub stream_watchable: bool,
}

/// One voice channel row in the sidebar Channels tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRow {
    pub id: ChannelId,
    pub name: String,
    pub joined: bool,
    pub joining: bool,
    pub collapsed: bool,
    pub members: Vec<MemberRow>,
    pub error: Option<String>,
}

/// Section grouping in the sidebar People tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeopleSection {
    InCall,
    Groups,
    Online,
    Offline,
}

/// One row in the sidebar People tab (somebody on the server, us included, or a group DM).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeopleRow {
    pub section: PeopleSection,
    pub channel_id: Option<ChannelId>,
    pub client_id: Option<ClientId>,
    pub is_self: bool,
    pub name: String,
    pub avatar: Option<String>,
    pub presence: Presence,
    pub in_call: bool,
    pub we_are_in_call: bool,
    pub calling_you: bool,
    pub missed_call: bool,
}

/// One card in the incoming call overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingCallCard {
    pub channel: ChannelId,
    pub caller: ClientId,
    pub caller_name: String,
    pub caller_avatar: Option<String>,
    pub group_name: Option<String>,
    pub seconds_left: u64,
    pub subtitle: String,
    pub disconnect_warning: Option<String>,
}

/// Returns the other participants of a DM channel (excluding `self_id`).
pub fn dm_others<'a>(channel: &'a ChannelInfo, self_id: Option<&ClientId>) -> Vec<&'a ClientId> {
    channel
        .participants
        .iter()
        .filter(|id| self_id != Some(*id))
        .collect()
}

/// Display name of a DM or group DM channel (the other participants' names joined by ", ").
pub fn dm_display_name(
    channel: &ChannelInfo,
    self_id: Option<&ClientId>,
    directory: &Directory,
) -> String {
    let names: Vec<&str> = dm_others(channel, self_id)
        .into_iter()
        .map(|id| {
            directory
                .clients
                .get(id)
                .map(|c| c.name.as_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("Unknown")
        })
        .collect();
    if !names.is_empty() {
        names.join(", ")
    } else if !channel.name.is_empty() {
        channel.name.clone()
    } else {
        "Direct Message".into()
    }
}

/// Display name of any channel (a voice channel's own name, or a DM's participant names).
pub fn channel_display_name(
    channel_id: &ChannelId,
    self_id: Option<&ClientId>,
    directory: &Directory,
) -> String {
    match directory.channels.iter().find(|c| &c.id == channel_id) {
        Some(ch) if ch.kind == ChannelKind::Direct => dm_display_name(ch, self_id, directory),
        Some(ch) if !ch.name.is_empty() => ch.name.clone(),
        _ => "Voice".into(),
    }
}

/// Natural-language summary of who is in a call:
/// `"Alice is in the call"`, `"Alice and Bob are in the call"`,
/// `"Alice, Bob and Cara are in the call"`.
pub fn in_call_text(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => format!("{one} is in the call"),
        [head @ .., last] => format!("{} and {last} are in the call", head.join(", ")),
    }
}

/// Formats an elapsed duration in seconds as `m:ss`, or `h:mm:ss` once it reaches an hour.
pub fn format_elapsed(seconds: u64) -> String {
    if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            (seconds % 3600) / 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

/// Caption shown on the expanded DM call bar.
pub fn call_bar_caption(in_call: usize, away: usize) -> String {
    if away > 0 {
        format!("{in_call} in call · {away} not here")
    } else {
        format!("{in_call} in call")
    }
}

/// Formats the channel or call being left for confirmation dialogs and incoming call warnings.
pub fn leaving_text(name: &str, is_dm: bool) -> String {
    if is_dm {
        format!("your call with {name}")
    } else {
        name.to_owned()
    }
}

/// Pure rule for whether moving from `current_phase` to a target (`target_is_dm`) requires user
/// confirmation first.
///
/// Leaving a DM call for anything, or leaving a voice channel for a DM call, asks first. Moving
/// from one voice channel to another never asks. A move while not in a call, or while a switch is
/// already in flight, never asks.
pub fn needs_leave_confirm(
    current_phase: &CallPhase,
    current_is_dm: bool,
    target_is_dm: bool,
) -> bool {
    let in_stable_call = matches!(
        current_phase,
        CallPhase::Connected { .. } | CallPhase::Reconnecting { .. }
    );
    if !in_stable_call {
        return false;
    }
    current_is_dm || target_is_dm
}

/// Builds the confirmation dialog for leaving a voice channel or DM call for another target.
pub fn confirm_dialog_for_move(
    leaving_name: &str,
    leaving_is_dm: bool,
    target_name: &str,
    target_kind: MoveTargetKind,
    action: ConfirmAction,
) -> ConfirmDialog {
    let leaving = leaving_text(leaving_name, leaving_is_dm);
    let (verb, confirm_label) = match target_kind {
        MoveTargetKind::Channel => (format!("Joining {target_name}"), "Leave and join"),
        MoveTargetKind::NewCall => (format!("Calling {target_name}"), "Leave and call"),
        MoveTargetKind::RunningCall => (
            format!("Joining the call with {target_name}"),
            "Leave and join",
        ),
    };
    ConfirmDialog {
        title: format!("Leave {leaving}?"),
        body: format!("{verb} will disconnect you from {leaving}."),
        confirm_label: confirm_label.into(),
        cancel_label: "Cancel".into(),
        action,
    }
}

/// Builds the confirmation dialog for signing out while in a call.
pub fn confirm_dialog_for_sign_out() -> ConfirmDialog {
    ConfirmDialog {
        title: "Sign out?".into(),
        body: "You will leave the call.".into(),
        confirm_label: "Sign out".into(),
        cancel_label: "Cancel".into(),
        action: ConfirmAction::SignOut,
    }
}

/// Buckets a connection quality sample into Measuring / Good / Fair / Poor.
///
/// Loss is the worse of inbound and outbound. Thresholds: Poor above 300 ms or 8 % loss;
/// Fair above 150 ms or 2 % loss; Good otherwise; Measuring until RTT is available.
pub fn connection_quality(sample: Option<CallQuality>) -> ConnectionQuality {
    let Some(q) = sample else {
        return ConnectionQuality::Measuring;
    };
    let Some(rtt) = q.rtt_ms else {
        return ConnectionQuality::Measuring;
    };
    let loss = q.loss_in.unwrap_or(0.0).max(q.loss_out.unwrap_or(0.0));
    if rtt > 300.0 || loss > 0.08 {
        ConnectionQuality::Poor
    } else if rtt > 150.0 || loss > 0.02 {
        ConnectionQuality::Fair
    } else {
        ConnectionQuality::Good
    }
}

/// Computes the E2EE listener breakdown and warning string for the active call.
pub fn e2ee_summary(model: &ClientModel, media_down: bool) -> E2eeSummary {
    let me = model.self_id();
    let enc = &model.core.encryption;

    let listeners: Vec<E2eeListener> = enc
        .can_decrypt
        .iter()
        .map(|id| {
            let is_self = me == Some(id);
            let name = if is_self {
                Some("You".into())
            } else {
                model.core.directory.clients.get(id).map(|c| c.name.clone())
            };
            E2eeListener {
                id: id.clone(),
                is_self,
                name,
            }
        })
        .collect();

    let unknown_count = listeners.iter().filter(|l| l.is_unknown()).count();
    let warning = if enc.failed {
        Some("Encryption failed".into())
    } else if unknown_count == 1 {
        Some("1 unknown listener can decrypt this call".into())
    } else if unknown_count > 1 {
        Some(format!(
            "{unknown_count} unknown listeners can decrypt this call"
        ))
    } else {
        None
    };

    let encrypted = !media_down && !enc.failed && enc.call_code.is_some();

    E2eeSummary {
        encrypted,
        call_code: enc.call_code.clone(),
        listeners,
        unknown_count,
        warning,
    }
}

fn format_pct(fraction: Option<f32>) -> String {
    match fraction {
        Some(v) => format!("{:.1}%", v * 100.0),
        None => "—".into(),
    }
}

/// Computes the voice connection bar view, or `None` when not in a call.
pub fn connection_bar_view(model: &ClientModel) -> Option<ConnectionBarView> {
    let (channel_id, label, media_down, is_reconnecting) = match &model.core.call.phase {
        CallPhase::None => return None,
        CallPhase::Joining { channel } => (channel.clone(), "Joining…", true, false),
        CallPhase::Switching { to, .. } => (to.clone(), "Joining…", true, false),
        CallPhase::Connected { channel } => (channel.clone(), "Voice Connected", false, false),
        CallPhase::Reconnecting { channel } => (channel.clone(), "Reconnecting…", true, true),
        CallPhase::Leaving { channel } => (channel.clone(), "Leaving…", true, false),
    };

    let channel_name = channel_display_name(&channel_id, model.self_id(), &model.core.directory);
    let live_quality = if media_down { None } else { model.core.quality };
    let quality = connection_quality(live_quality);
    let signal_bars = if media_down { 0 } else { quality.signal_bars() };
    let ping = live_quality
        .and_then(|q| q.rtt_ms)
        .map(|ms| format!("{} ms", ms.round() as u32));
    let e2ee = e2ee_summary(model, media_down);

    let tooltip = if let Some(q) = live_quality {
        let mut lines = vec![
            format!("Connection: {}", quality.label()),
            format!("Ping: {}", ping.as_deref().unwrap_or("—")),
            format!(
                "Packet loss: {} in / {} out",
                format_pct(q.loss_in),
                format_pct(q.loss_out)
            ),
        ];
        if e2ee.encrypted
            && let Some(code) = &e2ee.call_code
        {
            lines.push(format!("End-to-end encrypted · call code {code}"));
        }
        lines.join("\n")
    } else {
        label.into()
    };

    Some(ConnectionBarView {
        channel_id,
        channel_name,
        label,
        signal_bars,
        quality,
        is_reconnecting,
        ping,
        e2ee,
        tooltip,
    })
}

/// Whether a direct chat has a call, and whether we are in it.
pub fn dm_call(m: &ClientModel, channel: &ChannelId) -> Option<DmCall> {
    if !m.is_dm_channel(channel) {
        return None;
    }
    if m.active_channel() == Some(channel) {
        return Some(DmCall::Joined);
    }
    let live = m
        .core
        .directory
        .voice
        .values()
        .any(|voice| &voice.channel == channel);
    live.then_some(DmCall::Live)
}

/// Computes the call button state for a DM channel.
pub fn dm_call_button_state(model: &ClientModel, channel: &ChannelId) -> CallButtonState {
    let link_connected = matches!(
        model.core.account,
        AccountState::Online {
            link: EventLink::Connected,
            ..
        }
    );

    match &model.core.call.phase {
        CallPhase::Connected { channel: ch } | CallPhase::Reconnecting { channel: ch }
            if ch == channel =>
        {
            return CallButtonState::Leave;
        }
        CallPhase::Joining { channel: ch } if ch == channel => {
            return CallButtonState::Joining;
        }
        CallPhase::Switching { to, .. } if to == channel => {
            return CallButtonState::Joining;
        }
        CallPhase::Leaving { .. } => {
            return CallButtonState::Leaving;
        }
        CallPhase::Joining { .. } | CallPhase::Switching { .. } => {
            return CallButtonState::Switching;
        }
        _ => {}
    }

    let in_call_names: Vec<String> = model
        .core
        .directory
        .voice
        .iter()
        .filter(|(_, v)| &v.channel == channel)
        .map(|(id, _)| {
            model
                .core
                .directory
                .clients
                .get(id)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| "Unknown".into())
        })
        .collect();

    if in_call_names.is_empty() {
        CallButtonState::Start {
            enabled: link_connected,
        }
    } else {
        let tooltip = format!("Join call — {}", in_call_text(&in_call_names));
        CallButtonState::Join {
            in_call_names,
            tooltip,
            enabled: link_connected,
        }
    }
}

/// Computes the ordered participant entries for a DM call bar.
///
/// When we are in the call: those in the call come first (with us first), followed by absent
/// participants with their Ring / Ringing… / Offline status. When we are not in the call: only
/// those currently in the call are listed.
pub fn call_bar_entries(model: &ClientModel, channel_id: &ChannelId) -> Vec<CallBarEntry> {
    let dir = &model.core.directory;
    let Some(channel) = dir.channels.iter().find(|c| &c.id == channel_id) else {
        return Vec::new();
    };
    let me = model.self_id();
    let joined = model.active_channel() == Some(channel_id);

    // Order: us first (if present), then the other DM participants.
    let mut ordered_ids: Vec<&ClientId> = Vec::with_capacity(channel.participants.len());
    if let Some(self_id) = me
        && channel.participants.contains(self_id)
    {
        ordered_ids.push(self_id);
    }
    for id in &channel.participants {
        if me != Some(id) && !ordered_ids.contains(&id) {
            ordered_ids.push(id);
        }
    }
    // Include any voice participant currently in this channel who wasn't in `participants`.
    for (id, v) in &dir.voice {
        if &v.channel == channel_id && !ordered_ids.contains(&id) {
            ordered_ids.push(id);
        }
    }

    let call_tiles: Vec<TileKey> = if joined {
        model.all_tiles()
    } else {
        Vec::new()
    };
    let tile_owners: BTreeSet<&ClientId> = call_tiles.iter().map(|t| &t.client).collect();
    let channel_streamers: BTreeSet<&ClientId> = dir
        .streams
        .iter()
        .filter(|s| &s.channel == channel_id)
        .map(|s| &s.owner)
        .collect();

    let outgoing_ringing: BTreeSet<&ClientId> = match &model.core.rings.outgoing {
        Some((ring_ch, clients)) if ring_ch == channel_id => clients.iter().collect(),
        _ => BTreeSet::new(),
    };

    let mut present = Vec::new();
    let mut absent = Vec::new();

    for id in ordered_ids {
        let is_self = me == Some(id);
        let client_info = dir.clients.get(id);
        let name = client_info
            .map(|c| c.name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Unknown".into());
        let avatar = client_info.and_then(|c| c.avatar.clone());
        let voice = dir.voice.get(id);
        let in_call = (is_self && joined) || voice.is_some_and(|v| &v.channel == channel_id);

        let (muted, deafened) = if !in_call {
            (false, false)
        } else if is_self && joined {
            (
                model.core.call.muted || model.core.call.gagged,
                model.core.call.deafened || model.core.call.server_deafened,
            )
        } else if let Some(v) = voice {
            (v.muted || v.gagged, v.deafened || v.server_deafened)
        } else {
            (false, false)
        };

        let speaking = in_call && model.is_client_speaking_in(id, channel_id);
        let streaming = in_call && (channel_streamers.contains(&id) || tile_owners.contains(&id));
        let watchable = joined && in_call && tile_owners.contains(&id);

        let absent_status = if in_call {
            None
        } else if outgoing_ringing.contains(&id) {
            Some(AbsentStatus::Ringing)
        } else if client_info.map(|c| c.presence).unwrap_or(Presence::Offline) == Presence::Offline
        {
            Some(AbsentStatus::Offline)
        } else {
            Some(AbsentStatus::CanRing)
        };

        let entry = CallBarEntry {
            id: id.clone(),
            name,
            avatar,
            is_self,
            in_call,
            speaking,
            muted,
            deafened,
            streaming,
            watchable,
            absent_status,
        };
        if in_call {
            present.push(entry);
        } else {
            absent.push(entry);
        }
    }

    if joined {
        present.extend(absent);
    }
    present
}

/// Computes the voice status icon for a member row in priority order:
/// Gagged > MutedByYou > Deafened > Muted > Speaking > Idle.
pub fn member_status_icon(
    gagged: bool,
    locally_muted: bool,
    deafened: bool,
    muted: bool,
    speaking: bool,
) -> MemberStatusIcon {
    if gagged {
        MemberStatusIcon::Gagged
    } else if locally_muted {
        MemberStatusIcon::MutedByYou
    } else if deafened {
        MemberStatusIcon::Deafened
    } else if muted {
        MemberStatusIcon::Muted
    } else if speaking {
        MemberStatusIcon::Speaking
    } else {
        MemberStatusIcon::Idle
    }
}

/// Builds the voice channel rows for the sidebar Channels tab.
pub fn channel_rows(model: &ClientModel, now: Instant) -> Vec<ChannelRow> {
    let dir = &model.core.directory;
    let me = model.self_id();
    let host_key = model.server_host().unwrap_or("");
    let active_ch = model.active_channel();
    let call_tiles = model.all_tiles();
    let tile_owners: BTreeSet<&ClientId> = call_tiles.iter().map(|t| &t.client).collect();

    dir.channels
        .iter()
        .filter(|ch| ch.kind == ChannelKind::Voice)
        .map(|ch| {
            let joined = active_ch == Some(&ch.id);
            let joining = matches!(
                &model.core.call.phase,
                CallPhase::Joining { channel } if channel == &ch.id
            ) || matches!(
                &model.core.call.phase,
                CallPhase::Switching { to, .. } if to == &ch.id
            );

            let mut members: Vec<MemberRow> = dir
                .voice
                .iter()
                .filter(|(_, v)| v.channel == ch.id)
                .map(|(client_id, voice)| {
                    let is_self = me == Some(client_id);
                    let info = dir.clients.get(client_id);
                    let name = info
                        .map(|c| c.name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| "Unknown".into());
                    let avatar = info.and_then(|c| c.avatar.clone());

                    let (gagged, deafened, muted) = if is_self && joined {
                        (
                            model.core.call.gagged,
                            model.core.call.deafened || model.core.call.server_deafened,
                            model.core.call.muted,
                        )
                    } else {
                        (
                            voice.gagged,
                            voice.deafened || voice.server_deafened,
                            voice.muted,
                        )
                    };

                    let locally_muted = !is_self
                        && model
                            .core
                            .settings
                            .peer_audio(host_key, client_id.as_str())
                            .muted;

                    let speaking = model.is_client_speaking_in(client_id, &ch.id);
                    let status =
                        member_status_icon(gagged, locally_muted, deafened, muted, speaking);

                    let connecting = !voice.connected;
                    let connecting_tooltip =
                        connecting.then(|| format!("{name} is connecting to voice…"));

                    let streaming = dir
                        .streams
                        .iter()
                        .any(|s| s.channel == ch.id && &s.owner == client_id)
                        || (joined && tile_owners.contains(&client_id));
                    let stream_watchable = joined && tile_owners.contains(&client_id);

                    MemberRow {
                        id: client_id.clone(),
                        name,
                        avatar,
                        is_self,
                        status,
                        connecting,
                        connecting_tooltip,
                        streaming,
                        stream_watchable,
                    }
                })
                .collect();

            members.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.id.cmp(&b.id))
            });

            let error = model
                .ui
                .channel_errors
                .get(&ch.id)
                .filter(|e| now < e.expires_at)
                .map(|e| e.text.clone());

            ChannelRow {
                id: ch.id.clone(),
                name: ch.name.clone(),
                joined,
                joining,
                collapsed: model.ui.collapsed_channels.contains(&ch.id),
                members,
                error,
            }
        })
        .collect()
}

/// Builds the grouped rows for the sidebar People tab (In a call, Groups, Online, Offline),
/// filtered by `ui.people_search`.
pub fn people_rows(model: &ClientModel) -> Vec<PeopleRow> {
    let dir = &model.core.directory;
    let me = model.self_id();
    let active_ch = model.active_channel();
    let query = model.ui.people_search.trim().to_lowercase();

    let matches_query = |name: &str| query.is_empty() || name.to_lowercase().contains(&query);

    let dm_has_call = |ch_id: &ChannelId| dir.voice.values().any(|v| &v.channel == ch_id);
    let dm_is_ringing = |ch_id: &ChannelId| {
        model
            .core
            .rings
            .incoming
            .iter()
            .any(|r| &r.channel == ch_id)
    };

    // Map 1:1 DM channels by the other client id.
    let mut dm_for_client: BTreeMap<&ClientId, &ChannelInfo> = BTreeMap::new();
    let mut group_dms: Vec<&ChannelInfo> = Vec::new();

    for ch in dir
        .channels
        .iter()
        .filter(|c| c.kind == ChannelKind::Direct)
    {
        let others = dm_others(ch, me);
        if others.len() == 1 {
            dm_for_client.entry(others[0]).or_insert(ch);
        } else if others.len() > 1 {
            group_dms.push(ch);
        }
    }

    let mut in_call_rows = Vec::new();
    let mut group_rows = Vec::new();
    let mut online_rows = Vec::new();
    let mut offline_rows = Vec::new();

    // Group DMs
    for ch in group_dms {
        let name = dm_display_name(ch, me, dir);
        if !matches_query(&name) {
            continue;
        }
        let in_call = dm_has_call(&ch.id) || active_ch == Some(&ch.id);
        let row = PeopleRow {
            section: if in_call {
                PeopleSection::InCall
            } else {
                PeopleSection::Groups
            },
            channel_id: Some(ch.id.clone()),
            client_id: None,
            is_self: false,
            name,
            avatar: None,
            presence: Presence::Online,
            in_call,
            we_are_in_call: active_ch == Some(&ch.id),
            calling_you: dm_is_ringing(&ch.id),
            missed_call: model.ui.missed_calls.contains_key(&ch.id),
        };
        if in_call {
            in_call_rows.push(row);
        } else {
            group_rows.push(row);
        }
    }

    // Everybody on the server, us included.
    for (client_id, info) in &dir.clients {
        if !matches_query(&info.name) {
            continue;
        }
        let dm = dm_for_client.get(client_id).copied();
        let ch_id = dm.map(|c| &c.id);
        let in_call = ch_id.is_some_and(|id| dm_has_call(id) || active_ch == Some(id));
        let we_are_in_call = ch_id.is_some_and(|id| active_ch == Some(id));
        let calling_you = ch_id.is_some_and(dm_is_ringing)
            || model
                .core
                .rings
                .incoming
                .iter()
                .any(|r| &r.caller == client_id);
        let missed_call = ch_id.is_some_and(|id| model.ui.missed_calls.contains_key(id))
            || model
                .ui
                .missed_calls
                .values()
                .any(|m| &m.caller == client_id);

        let section = if in_call {
            PeopleSection::InCall
        } else if info.presence == Presence::Offline {
            PeopleSection::Offline
        } else {
            PeopleSection::Online
        };

        let row = PeopleRow {
            section,
            channel_id: ch_id.cloned(),
            client_id: Some(client_id.clone()),
            is_self: me == Some(client_id),
            name: info.name.clone(),
            avatar: info.avatar.clone(),
            presence: info.presence,
            in_call,
            we_are_in_call,
            calling_you,
            missed_call,
        };
        match section {
            PeopleSection::InCall => in_call_rows.push(row),
            PeopleSection::Online => online_rows.push(row),
            PeopleSection::Offline => offline_rows.push(row),
            PeopleSection::Groups => group_rows.push(row),
        }
    }

    let sort_by_name = |rows: &mut Vec<PeopleRow>| {
        rows.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.client_id.cmp(&b.client_id))
                .then_with(|| a.channel_id.cmp(&b.channel_id))
        });
    };
    sort_by_name(&mut in_call_rows);
    sort_by_name(&mut group_rows);
    sort_by_name(&mut online_rows);
    sort_by_name(&mut offline_rows);

    let mut all = Vec::with_capacity(
        in_call_rows.len() + group_rows.len() + online_rows.len() + offline_rows.len(),
    );
    all.extend(in_call_rows);
    all.extend(group_rows);
    all.extend(online_rows);
    all.extend(offline_rows);
    all
}

/// Builds the incoming call overlay cards for the current moment `unix_ms`.
/// Returns an empty list when the overlay is hidden or there are no rings.
pub fn incoming_call_cards(model: &ClientModel, unix_ms: u64) -> Vec<IncomingCallCard> {
    if model.ui.hide_incoming_overlay || model.core.rings.incoming.is_empty() {
        return Vec::new();
    }

    let dir = &model.core.directory;
    let me = model.self_id();
    let disconnect_warning = model.active_channel().map(|current_ch| {
        let is_dm = model.is_dm_channel(current_ch);
        let name = channel_display_name(current_ch, me, dir);
        format!(
            "Answering will disconnect you from {}",
            leaving_text(&name, is_dm)
        )
    });

    model
        .core
        .rings
        .incoming
        .iter()
        .map(|ring| {
            let caller_info = dir.clients.get(&ring.caller);
            let caller_name = caller_info
                .map(|c| c.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Unknown".into());
            let caller_avatar = caller_info.and_then(|c| c.avatar.clone());

            let group_name = dir
                .channels
                .iter()
                .find(|c| c.id == ring.channel && c.kind == ChannelKind::Direct)
                .and_then(|ch| {
                    let others = dm_others(ch, me);
                    (others.len() > 1).then(|| dm_display_name(ch, me, dir))
                });

            let remaining_ms = ring.deadline_unix_ms.saturating_sub(unix_ms);
            let seconds_left = remaining_ms.div_ceil(1000);
            let subtitle = match &group_name {
                Some(group) => format!("Calling {group} · {seconds_left}s"),
                None => format!("Incoming call · {seconds_left}s"),
            };

            IncomingCallCard {
                channel: ring.channel.clone(),
                caller: ring.caller.clone(),
                caller_name,
                caller_avatar,
                group_name,
                seconds_left,
                subtitle,
                disconnect_warning: disconnect_warning.clone(),
            }
        })
        .collect()
}

/// The people in the call, by name, for the list on the stage in theatre mode.
pub fn people_on_stage(model: &ClientModel) -> Vec<CallBarEntry> {
    let Some(channel) = model.active_channel() else {
        return Vec::new();
    };
    let mut people = call_bar_entries(model, channel);
    people.retain(|person| person.in_call);
    people.sort_by_cached_key(|person| (person.name.to_lowercase(), person.id.clone()));
    people
}

impl ClientModel {
    /// The stage in theatre mode while there is a stream, or back among the panes.
    pub(crate) fn toggle_theatre(&mut self, changed: &mut Changed) {
        if self.ui.theatre {
            self.leave_theatre(changed);
        } else if !self.all_tiles().is_empty() {
            self.leave_activity_fullscreen(HostWindow::Main);
            self.ui.theatre = true;
            changed.insert(Changed::STAGE | Changed::TABS);
        }
    }

    pub(crate) fn leave_theatre(&mut self, changed: &mut Changed) {
        if self.ui.theatre {
            self.ui.theatre = false;
            changed.insert(Changed::STAGE | Changed::TABS);
        }
    }

    /// The focused stream, if there is a picture of it to look at more closely.
    fn zoomable(&self) -> Option<TileKey> {
        let focused = self.focus_resolution().focused?;
        let watched = self.watched_tiles().contains(&focused);
        (watched && self.host.video.sizes.contains_key(&focused)).then_some(focused)
    }

    /// How far the focused stream is zoomed in.
    pub fn stage_zoom(&self) -> Zoom {
        let Some((tile, zoom)) = &self.ui.zoomed else {
            return Zoom::NONE;
        };
        if self.zoomable().as_ref() == Some(tile) {
            *zoom
        } else {
            Zoom::NONE
        }
    }

    /// Whether the focused stream has a picture that can be zoomed.
    pub fn can_zoom(&self) -> bool {
        self.zoomable().is_some()
    }

    pub(crate) fn zoom_stream(&mut self, to: impl FnOnce(Zoom) -> Zoom, changed: &mut Changed) {
        let Some(tile) = self.zoomable() else {
            return;
        };
        let zoom = self.stage_zoom();
        let next = to(zoom);
        if next != zoom {
            self.ui.zoomed = (!next.is_none()).then_some((tile, next));
            changed.insert(Changed::STAGE);
        }
    }

    /// A stream is seen whole again once another one, or none, is focused.
    pub(crate) fn follow_focus(&mut self) {
        let Some((tile, _)) = &self.ui.zoomed else {
            return;
        };
        if self.focus_resolution().focused.as_ref() != Some(tile) {
            self.ui.zoomed = None;
            self.chat.mark(Changed::STAGE);
        }
    }
}
