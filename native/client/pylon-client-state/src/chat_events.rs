//! What the chat core's events do, and what a new directory means for the chat.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_call_api::{ChannelInfo, ChannelKind, Cue, Directory, NotificationRow, SignInError};
use pylon_chat_api::{ChannelId, ChatEvent, ClientId, Epoch, Message, ProfileExtra, RequestError};

use crate::action::OpenMenu;
use crate::call::ConfirmAction;
use crate::chat::desk::{
    Arrival, CONNECTION_KEY, InboxMessage, MessageSound, NotifiedIds, PollMemory, PopupContext,
    RecentLeavers, ShownChats, call_popup, call_popup_key, connection_lost_popup,
    cue_for_channel_edit, cue_for_message, cue_for_own_removal, cue_for_own_status,
    cue_for_removal, joined_channel_popup, message_popup, removed_popup, stream_popup,
};
use crate::chat::rows::ChatRows;
use crate::chat_state::Held;
use crate::servers::PasswordChange;
use crate::{Changed, ClientModel};

/// How long the telling of an arrival waits for the directory to name its channel.
pub const ARRIVAL_HOLD: Duration = Duration::from_secs(2);

/// How long a DM we asked for may take to appear in the directory before it is no longer opened by
/// itself.
pub const DM_WAIT: Duration = Duration::from_secs(5);

/// The status the server refused a request with.
pub(crate) fn status_of(error: &RequestError) -> Option<u16> {
    match error {
        RequestError::Refused { status, .. } => Some(*status),
        RequestError::NoAnswer(_) | RequestError::Local(_) => None,
    }
}

/// The server's word on why, for a request refused with `code`.
pub(crate) fn code_of(error: &RequestError) -> &str {
    match error {
        RequestError::Refused { code, .. } => code,
        RequestError::NoAnswer(_) | RequestError::Local(_) => "",
    }
}

impl ClientModel {
    pub(crate) fn on_chat_event(&mut self, epoch: Epoch, event: ChatEvent, now: Instant) {
        // These answer requests that need no session, and come whether or not there is one.
        let event = match event {
            ChatEvent::ServerProbed { req_id, result } => {
                return self.on_server_probed(req_id, result);
            }
            ChatEvent::AccountAuthReady {
                req_id,
                host,
                refresh_token,
                kind,
                ..
            } => return self.on_account_ready(req_id, host, refresh_token, kind, now),
            ChatEvent::AccountAuthFailed { req_id, error } => {
                return self.on_account_failed(req_id, &error);
            }
            ChatEvent::SessionOpened { me } => {
                self.with_messages(now, |m| m.handle(epoch, ChatEvent::SessionOpened { me }));
                if self.chat.messages.epoch() == Some(epoch) {
                    self.clear_admin();
                    self.end_activities();
                    self.chat.read_idle_at = Some(now);
                    self.chat.idle.reset();
                    if self.core.settings.interface.away_for_idle {
                        self.chat.idle.take_up_away();
                    }
                    self.chat.voice.reset();
                    self.chat.mark(Changed::CHAT_FEED | Changed::COMPOSER);
                }
                return;
            }
            other => other,
        };
        if self.chat.messages.epoch() != Some(epoch) {
            return;
        }
        let event = self.take_polls(event, now);

        match event {
            ChatEvent::SessionClosed => self.end_session(now),
            ChatEvent::ServerLimits(limits) => {
                self.chat.limits = Some(limits);
                self.chat.mark(Changed::COMPOSER | Changed::PROFILE);
            }
            ChatEvent::PasswordChanged { req_id, result } => {
                self.on_password_changed(req_id, result, now);
            }
            ChatEvent::ReadyChat {
                was_resync,
                read_states,
                channel_last_message,
                extras,
                rooms,
                server_clock_offset_ms,
            } => {
                self.set_extras(extras);
                self.set_rooms(rooms);
                self.ask_missing_catalogue();
                self.chat.server_offset_ms = server_clock_offset_ms.unwrap_or(0);
                self.chat.seed_inbox = true;
                self.with_messages(now, |m| {
                    m.handle(
                        epoch,
                        ChatEvent::ReadyChat {
                            was_resync,
                            read_states,
                            channel_last_message,
                            extras: Default::default(),
                            rooms: Vec::new(),
                            server_clock_offset_ms,
                        },
                    )
                });
                if was_resync {
                    self.refresh_file_lists(None);
                }
                self.ask_roster(now);
            }
            ChatEvent::ExtrasSynced(extras) => self.set_extras(extras),
            ChatEvent::ExtraChanged { client, extra } => {
                let message = extra.status_message.clone();
                let was = self.chat.extras.insert(client, extra);
                // It is in the tooltip of their row.
                if was.and_then(|was| was.status_message) != message {
                    self.chat.mark(Changed::SIDEBAR);
                }
            }
            ChatEvent::NewUserJoined { name, .. } => {
                let (dnd, at) = (self.do_not_disturb(), self.unix_now(now));
                self.chat.bell.joined(&name, dnd, at);
                self.chat.mark(Changed::INBOX);
            }
            ChatEvent::MemberKicked { client, name, .. } => {
                self.on_member_removed(&client, &name, false, now);
            }
            ChatEvent::MemberBanned { client, name, .. } => {
                self.on_member_removed(&client, &name, true, now);
                self.ban_made(now);
            }
            ChatEvent::ChannelUpdated {
                channel,
                created,
                last_message_id,
            } => {
                if created {
                    self.hold(Held::Created(channel.clone()), now);
                } else if let Some(cue) = cue_for_channel_edit(&channel, self.active_channel())
                    && !self.edits_channels(now)
                {
                    self.play(cue);
                }
                self.with_messages(now, |m| {
                    m.handle(
                        epoch,
                        ChatEvent::ChannelUpdated {
                            channel,
                            created,
                            last_message_id,
                        },
                    )
                });
            }

            ChatEvent::MessageCreated(message) => self.on_message(epoch, message, now),
            ChatEvent::MessageUpdated { channel, message } => {
                self.refresh_file_lists(Some(&channel));
                self.inline_message_edited(&channel, &message.id, &message.embeds);
                self.with_messages(now, |m| {
                    m.handle(epoch, ChatEvent::MessageUpdated { channel, message })
                });
            }
            ChatEvent::MessageDeleted {
                channel,
                message_id,
                last_message_id,
            } => {
                self.chat.composer.message_deleted(&channel, &message_id);
                self.inline_message_deleted(&channel, &message_id);
                if self.drop_replies_to(&channel, &message_id, now) {
                    self.say("The message you were replying to was deleted.", now);
                }
                if self.ui.confirm.as_ref().is_some_and(|dialog| {
                    matches!(&dialog.action, ConfirmAction::DeleteMessage { message, .. } if *message == message_id)
                }) {
                    self.ui.confirm = None;
                    self.chat.mark(Changed::OVERLAY);
                }
                if matches!(&self.ui.open_menu,
                    Some(OpenMenu::Message { message, .. }) if *message == message_id)
                {
                    self.ui.open_menu = None;
                    self.chat.mark(Changed::OVERLAY);
                }
                self.refresh_file_lists(Some(&channel));
                self.with_messages(now, |m| {
                    m.handle(
                        epoch,
                        ChatEvent::MessageDeleted {
                            channel,
                            message_id,
                            last_message_id,
                        },
                    )
                });
            }

            ChatEvent::DmOpened { result, .. } => match result {
                Ok(channel) => self.open_when_known(channel, now),
                Err(error) => self.say_error(
                    format!("Failed to open direct message: {error}"),
                    status_of(&error),
                    now,
                ),
            },
            ChatEvent::PokeResult { result, .. } => match result {
                Ok(channel) => self.open_when_known(channel, now),
                Err(error) if status_of(&error) == Some(429) => self.say(error.to_string(), now),
                Err(error) => {
                    self.say_error(format!("Failed to poke: {error}"), status_of(&error), now)
                }
            },
            ChatEvent::UploadProgress {
                req_id,
                sent,
                total,
            } => {
                if let Some(sending) = self.chat.sends.get_mut(&req_id) {
                    sending.progress = Some((sent, total));
                    self.chat.mark(Changed::COMPOSER);
                }
            }
            ChatEvent::SendDone {
                req_id, message_id, ..
            } => self.on_send_done(req_id, message_id, now),
            ChatEvent::SendFailed {
                req_id,
                channel,
                error,
            } => self.on_send_failed(req_id, &channel, error, now),
            ChatEvent::EditFailed { req_id, error, .. } => {
                if self.chat.composer.edit_failed(req_id) {
                    self.chat.messages_changed = true;
                }
                self.say_error(
                    format!("Failed to edit message: {error}"),
                    status_of(&error),
                    now,
                );
            }
            ChatEvent::DeleteFailed { error, .. } => self.say_error(
                format!("Failed to delete message: {error}"),
                status_of(&error),
                now,
            ),
            ChatEvent::SelfPatchFailed { field, error } => self.say_error(
                format!("Failed to set {field}: {error}"),
                status_of(&error),
                now,
            ),
            ChatEvent::PresenceFailed { message } | ChatEvent::ServerError { message, .. } => {
                let text = if message.is_empty() {
                    "Request refused by the server".to_owned()
                } else {
                    message
                };
                self.say_error(text, None, now);
            }

            ChatEvent::AttachmentBytes { url, result } => self.on_file_bytes(&url, result),
            ChatEvent::TextPreviewLoaded {
                file_id,
                max_bytes,
                result,
            } => self.on_file_text(file_id, max_bytes, result),
            ChatEvent::DownloadProgress {
                req_id,
                received,
                total,
            } => self.on_download_progress(req_id, received, total),
            ChatEvent::DownloadFinished {
                req_id,
                filename,
                result,
            } => self.on_download_finished(req_id, &filename, result, now),
            ChatEvent::ChannelFilesPage {
                req_id,
                channel,
                result,
                ..
            } => self.on_files_page(req_id, &channel, result),
            ChatEvent::FileOpResult {
                channel,
                file_id,
                result,
            } => self.on_file_op(channel, file_id, result, now),

            event @ (ChatEvent::LatestPage { .. }
            | ChatEvent::OlderPage { .. }
            | ChatEvent::NewerPage { .. }
            | ChatEvent::AroundPage { .. }
            | ChatEvent::ReactionChanged { .. }
            | ChatEvent::ReactorsLoaded { .. }
            | ChatEvent::ReadStateUpdated { .. }
            | ChatEvent::TypingStarted { .. }
            | ChatEvent::ReactionFailed { .. }) => {
                if let ChatEvent::LatestPage {
                    result: Ok((page, _)),
                    ..
                }
                | ChatEvent::NewerPage {
                    result: Ok((page, _)),
                    ..
                } = &event
                {
                    self.find_own_in_page(page, now);
                }
                self.with_messages(now, |m| m.handle(epoch, event));
            }

            event @ (ChatEvent::AdminDone { .. }
            | ChatEvent::RosterReady { .. }
            | ChatEvent::TagsChanged { .. }
            | ChatEvent::ChannelAdminChanged { .. }
            | ChatEvent::GroupChanged { .. }
            | ChatEvent::BanLifted(_)) => self.on_admin_event(event, now),
            event @ (ChatEvent::PollDone { .. }
            | ChatEvent::PollChanged { .. }
            | ChatEvent::PollMine { .. }) => self.on_poll_event(event, now),

            event @ (ChatEvent::ActivitySupport(_)
            | ChatEvent::ActivityRoomOpened(_)
            | ChatEvent::ActivityRoomUpdated(_)
            | ChatEvent::ActivityRoomClosed(_)) => self.on_room_event(event),

            // Taken above.
            ChatEvent::SessionOpened { .. }
            | ChatEvent::ServerProbed { .. }
            | ChatEvent::AccountAuthReady { .. }
            | ChatEvent::AccountAuthFailed { .. } => {}
        }
    }

    fn set_extras(&mut self, extras: BTreeMap<ClientId, ProfileExtra>) {
        let messages = |extras: &BTreeMap<ClientId, ProfileExtra>| -> Vec<_> {
            extras
                .iter()
                .filter_map(|(client, extra)| Some((client.clone(), extra.status_message.clone()?)))
                .collect()
        };
        if messages(&self.chat.extras) != messages(&extras) {
            self.chat.mark(Changed::SIDEBAR);
        }
        self.chat.extras = extras;
    }

    // ── Messages ───────────────────────────────────────────────────────────

    fn on_message(&mut self, epoch: Epoch, message: Message, now: Instant) {
        if !message.attachments.is_empty() {
            self.refresh_file_lists(Some(&message.channel_id));
        }
        let ours = self.chat.messages.me() == Some(&message.author_id);
        let poll_comment = self.chat.polls.note(&Arrival::from(&message));
        if let Some(me) = self.chat.messages.me() {
            let cue = cue_for_message(
                &Arrival::from(&message),
                &MessageSound {
                    me,
                    live: self
                        .chat
                        .messages
                        .live_chats()
                        .contains(&message.channel_id),
                    poll_comment,
                    dnd: self.do_not_disturb(),
                    now_ms: self.server_now(now),
                },
            );
            if let Some(cue) = cue {
                self.play(cue);
            }
        }
        if ours {
            self.own_message_arrived(&message, now);
        }
        let told = (!ours).then(|| Held::Message {
            message: Box::new(message.clone()),
            poll_comment,
        });
        self.with_messages(now, |m| m.handle(epoch, ChatEvent::MessageCreated(message)));
        if let Some(told) = told {
            self.hold(told, now);
        }
    }

    /// Tells of an arrival now, or as soon as the directory names its channel.
    fn hold(&mut self, arrival: Held, now: Instant) {
        self.chat.held.push((arrival, now + ARRIVAL_HOLD));
    }

    /// Tells of the arrivals whose channel is known by now or that have waited long enough, in the
    /// order they came.
    pub(crate) fn tell_arrivals(&mut self, now: Instant) {
        if self.chat.held.is_empty() {
            return;
        }
        let mut waiting = Vec::new();
        for (arrival, until) in std::mem::take(&mut self.chat.held) {
            let channel = match &arrival {
                Held::Message { message, .. } => &message.channel_id,
                Held::Created(channel) => channel,
            };
            if now < until && !self.channel_exists(channel) {
                waiting.push((arrival, until));
                continue;
            }
            match arrival {
                Held::Message {
                    message,
                    poll_comment,
                } => self.tell_message(&message, poll_comment, now),
                Held::Created(channel) => self.tell_created(&channel, now),
            }
        }
        self.chat.held = waiting;
    }

    fn tell_message(&mut self, message: &Message, poll_comment: bool, now: Instant) {
        let Some(me) = self.chat.messages.me().cloned() else {
            return;
        };
        if !self.sees(&message.channel_id) {
            return;
        }
        let arrival = Arrival::from(message);
        let directory = Arc::clone(&self.core.directory);
        let dnd = self.do_not_disturb();
        let now_ms = self.unix_now(now);
        let (bell, inbox) = (self.chat.bell.unread(), self.chat.inbox.alerts().len());
        let newest = self.chat.inbox.alerts().first().map(|alert| alert.id);
        let notices = self.chat.bell.entries().first().map(|notice| notice.id);
        self.chat
            .bell
            .message(&arrival, &me, &directory, dnd, now_ms);
        let in_call = self.active_channel().cloned();
        self.chat.inbox.message(
            &arrival,
            &InboxMessage {
                me: &me,
                directory: &directory,
                reading: self.chat.open_chats.contains(&message.channel_id),
                in_call: in_call.as_ref(),
                poll_comment,
                dnd,
                now_ms,
            },
        );
        if (bell, inbox) != (self.chat.bell.unread(), self.chat.inbox.alerts().len())
            || newest != self.chat.inbox.alerts().first().map(|alert| alert.id)
            || notices != self.chat.bell.entries().first().map(|notice| notice.id)
        {
            self.chat.mark(Changed::INBOX);
        }

        let popup = message_popup(
            &arrival,
            &PopupContext {
                me: Some(&me),
                directory: &directory,
                now_ms: self.server_now(now),
                notified: &self.chat.notified,
            },
        );
        // The text that came with a poll would replace the poll's own notification with less; a
        // mention in it still tells.
        if let Some(popup) =
            popup.filter(|p| !(poll_comment && p.row == NotificationRow::DirectMessage))
        {
            self.chat.notified.remember(arrival.id);
            self.raise(popup);
        }
    }

    fn tell_created(&mut self, channel: &ChannelId, now: Instant) {
        let at = self.unix_now(now);
        // One the directory still does not name may be private, so nothing is said of it.
        if let Some(info) = channel_info(&self.core.directory, channel) {
            let (name, direct) = (info.name.clone(), info.kind == ChannelKind::Direct);
            self.chat.traffic.channel_created(&name, direct, at);
            if !direct {
                self.chat.mark(Changed::TRAFFIC);
            }
        }
    }

    // ── People ─────────────────────────────────────────────────────────────

    fn on_member_removed(&mut self, client: &ClientId, name: &str, banned: bool, now: Instant) {
        let Some(me) = self.self_id().or(self.chat.messages.me()).cloned() else {
            return;
        };
        let at = self.unix_now(now);
        // The directory may have dropped them from the call before this came, or be about to.
        let was_with_us = self.active_channel().is_some_and(|ours| {
            self.core
                .directory
                .voice
                .get(client)
                .is_some_and(|voice| &voice.channel == ours)
                || self.chat.leavers.was_in(client, ours, at)
        });
        if let Some(cue) = cue_for_removal(client, &me, banned, was_with_us) {
            self.play(cue);
        }
        if client != &me {
            self.chat.traffic.removed(client, name, banned, &me, at);
            self.chat.mark(Changed::TRAFFIC);
        }
    }

    // ── DMs we asked for ───────────────────────────────────────────────────

    fn open_when_known(&mut self, channel: ChannelId, now: Instant) {
        self.chat.awaited = Some((channel, now + DM_WAIT));
    }

    pub(crate) fn open_awaited(&mut self, now: Instant) {
        let Some((channel, until)) = self.chat.awaited.clone() else {
            return;
        };
        if self.channel_exists(&channel) {
            self.chat.awaited = None;
            self.show_chat(channel, false);
        } else if now >= until {
            self.chat.awaited = None;
        }
    }

    // ── The directory ──────────────────────────────────────────────────────

    /// What changed between two directories of a session, for everything but the call. An empty one
    /// is a session's end, not everybody's leaving.
    pub(crate) fn on_directory_changed(&mut self, prev: &Directory, now: Instant) {
        let next = Arc::clone(&self.core.directory);
        if next.clients.is_empty() && next.channels.is_empty() {
            return;
        }
        self.chat.directory_changed = true;
        if !next.server_name.is_empty() {
            self.chat.server_name.clone_from(&next.server_name);
        }
        self.chat.direct = next
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Direct)
            .map(|c| c.id.clone())
            .collect();
        let me = self.self_id().or(self.chat.messages.me()).cloned();
        if let Some(own) = me.as_ref().and_then(|me| next.clients.get(me)) {
            self.chat.own_presence = Some(own.presence);
        }
        let known: BTreeSet<ChannelId> = next.channels.iter().map(|c| c.id.clone()).collect();
        let seen = known.iter().filter(|c| self.sees(c)).cloned().collect();

        if !prev.clients.is_empty() {
            let at = self.unix_now(now);
            for (client, voice) in &prev.voice {
                if next.voice.get(client).map(|v| &v.channel) != Some(&voice.channel) {
                    self.chat
                        .leavers
                        .left(client.clone(), voice.channel.clone(), at);
                }
            }
            if let Some(me) = &me {
                self.tell_presences(prev, &next, me, at);
            }
            for gone in prev.channels.iter().filter(|c| !known.contains(&c.id)) {
                self.drop_channel(gone, now);
            }
            for client in prev.clients.keys() {
                if !next.clients.contains_key(client) {
                    self.chat.extras.remove(client);
                }
            }
        }
        if renamed(prev, &next) {
            self.chat.names += 1;
            self.chat.messages_changed = true;
            self.chat.mark(Changed::TABS);
            if !self.chat.on_screen.is_empty() {
                self.chat.mark(Changed::COMPOSER);
            }
            if !self.chat.file_lists.is_empty() {
                self.chat.mark(Changed::FILES);
            }
        }
        self.with_messages(now, |m| m.set_known_channels(seen));
    }

    fn tell_presences(&mut self, prev: &Directory, next: &Directory, me: &ClientId, at: u64) {
        if self.chat.messages.epoch().is_none() {
            return;
        }
        let logged = self.chat.traffic.entries().last().map(|entry| entry.id);
        for (client, info) in &next.clients {
            let Some(was) = prev.clients.get(client) else {
                continue;
            };
            if was.presence == info.presence {
                continue;
            }
            self.chat
                .traffic
                .presence(client, &info.name, was.presence, info.presence, me, at);
            if client == me
                && let Some(cue) = cue_for_own_status(was.presence, info.presence)
            {
                self.play(cue);
            }
        }
        if logged != self.chat.traffic.entries().last().map(|entry| entry.id) {
            self.chat.mark(Changed::TRAFFIC);
        }
    }

    /// A channel that was there is gone, and with it everything held for it.
    fn drop_channel(&mut self, gone: &ChannelInfo, now: Instant) {
        let id = &gone.id;
        let at = self.unix_now(now);
        let direct = gone.kind == ChannelKind::Direct;
        self.chat.traffic.channel_deleted(&gone.name, direct, at);
        if !direct {
            self.chat.mark(Changed::TRAFFIC);
        }
        self.with_messages(now, |m| m.remove_channel(id));
        self.chat.rows.forget_channel(id);
        self.drop_polls_of(id);
        self.drop_rooms_of(id);
        let chat = &mut self.chat;
        chat.composer.channel_deleted(&mut chat.drafts, id, at);
        chat.pending.remove(id);
        chat.unanswered.retain(|held| held.channel() != id);
        chat.reply_restored.remove(id);
        chat.file_lists.remove(id);
        chat.file_ops.retain(|(channel, _), _| channel != id);
        if chat
            .file_edit
            .as_ref()
            .is_some_and(|edit| &edit.channel == id)
        {
            chat.file_edit = None;
            chat.mark(Changed::COMPOSER);
        }
        let alerts = chat.inbox.alerts().len();
        chat.inbox.read(|channel| channel == id);
        if alerts != chat.inbox.alerts().len() {
            chat.mark(Changed::INBOX);
        }
        for key in crate::chat::desk::channel_popup_keys(id) {
            self.close_popup(&key);
        }
        if self.ui.confirm.as_ref().is_some_and(|dialog| {
            matches!(&dialog.action,
                ConfirmAction::DeleteMessage { channel, .. }
                | ConfirmAction::DeleteFile { channel, .. } if channel == id)
        }) {
            self.ui.confirm = None;
            self.chat.mark(Changed::OVERLAY);
        }
    }

    /// People who came into our voice channel, told on the desktop.
    pub(crate) fn tell_joined(&mut self, joined: &[ClientId], channel: &ChannelId) {
        if !self.has_desktop_row(Cue::SomeoneJoined) {
            return;
        }
        let room = channel_info(&self.core.directory, channel)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        for client in joined {
            let name = self.known_name(client);
            self.raise(joined_channel_popup(&name, &room));
        }
    }

    /// People who started a stream in our channel, told on the desktop once each.
    pub(crate) fn tell_streaming(&mut self, starters: &BTreeSet<ClientId>) {
        for client in starters {
            let name = self.known_name(client);
            self.raise(stream_popup(client, &name));
        }
    }

    /// The name the directory gives, or none: the notification's words stand in for it.
    fn known_name(&self, client: &ClientId) -> String {
        self.core
            .directory
            .clients
            .get(client)
            .map(|c| c.name.clone())
            .unwrap_or_default()
    }

    // ── Rings and the link ─────────────────────────────────────────────────

    pub(crate) fn tell_ring(&mut self, channel: &ChannelId, caller: &ClientId) {
        let directory = Arc::clone(&self.core.directory);
        let popup = call_popup(channel, caller, self.self_id(), &directory);
        self.raise(popup);
    }

    pub(crate) fn ring_ended(&mut self, channel: &ChannelId) {
        self.close_popup(&call_popup_key(channel));
    }

    pub(crate) fn note_missed_call(
        &mut self,
        channel: &ChannelId,
        caller: &ClientId,
        now: Instant,
    ) {
        let directory = Arc::clone(&self.core.directory);
        let (dnd, at) = (self.do_not_disturb(), self.unix_now(now));
        self.chat
            .inbox
            .missed_call(channel, caller, &directory, dnd, at);
        self.chat.mark(Changed::INBOX);
        self.with_messages(now, |m| {
            m.mark_missed_call(channel);
            Default::default()
        });
    }

    pub(crate) fn link_lost(&mut self, now: Instant) {
        self.with_messages(now, |m| m.set_online(false));
        let popup = connection_lost_popup(&self.server_title());
        self.raise(popup);
    }

    pub(crate) fn link_back(&mut self, now: Instant) {
        self.with_messages(now, |m| m.set_online(true));
        self.close_popup(CONNECTION_KEY);
    }

    /// We were kicked or banned from `host`: told after everything of the session is gone, with
    /// what was known while it lasted.
    pub(crate) fn tell_own_removal(&mut self, error: &SignInError, host: &str, now: Instant) {
        let banned = matches!(error, SignInError::Banned(_));
        let cue = cue_for_own_removal(banned);
        let name = if self.chat.server_name.is_empty() {
            host.to_owned()
        } else {
            self.chat.server_name.clone()
        };
        if self.banner(cue) {
            let what = if banned { "banned" } else { "kicked" };
            self.say(format!("You have been {what} from the server"), now);
        }
        self.raise_from(removed_popup(&name, banned), host);
    }

    /// We are connected: the drafts and tabs of this account may be taken up.
    pub(crate) fn begin_account(&mut self, now: Instant) {
        let online = self.is_link_connected();
        self.with_messages(now, |m| m.set_online(online));
        self.chat.session_over = false;
        self.chat.server_name.clear();
        self.chat.own_presence = self
            .self_id()
            .and_then(|me| self.core.directory.clients.get(me))
            .map(|own| own.presence);
        self.bookmark_connected();
    }

    // ── A session's end ────────────────────────────────────────────────────

    /// Drops what belongs to the session, and hands out what is to be kept of it. A second call
    /// finds nothing left.
    pub(crate) fn end_session(&mut self, now: Instant) {
        let at = self.unix_now(now);
        self.chat.session_over = true;
        self.keep_unsent(now);
        if let Some(drafts) = self.chat.drafts.set_scope(None, at) {
            self.chat.write(crate::FileWrite::Drafts(drafts));
        }
        self.end_activities();
        self.leave_layout();

        if let Some(epoch) = self.chat.messages.epoch() {
            self.with_messages(now, |m| m.handle(epoch, ChatEvent::SessionClosed));
            self.chat.mark(Changed::ALL);
        }
        self.with_messages(now, |m| m.set_known_channels(BTreeSet::new()));
        for effect in self.chat.desktop.close_all() {
            self.chat.request_desktop(effect.into());
        }

        let chat = &mut self.chat;
        chat.composer.clear();
        chat.profile_drafts = Default::default();
        chat.pending.clear();
        chat.sends.clear();
        chat.unanswered.clear();
        chat.told_apart.clear();
        chat.limits = None;
        chat.extras.clear();
        chat.bell = Default::default();
        chat.inbox = Default::default();
        chat.traffic.clear();
        chat.viewer = None;
        chat.file_lists.clear();
        chat.file_edit = None;
        chat.file_ops.clear();
        chat.media = Default::default();
        chat.downloads.clear();
        chat.password_change = PasswordChange::Idle;
        chat.new_password = None;
        chat.server_offset_ms = 0;
        chat.direct.clear();
        chat.notified = NotifiedIds::default();
        chat.polls = PollMemory::default();
        chat.leavers = RecentLeavers::default();
        chat.held.clear();
        chat.seed_inbox = false;
        chat.shown = ShownChats::default();
        chat.bottoms.clear();
        chat.reply_restored.clear();
        chat.idle.reset();
        chat.voice.reset();
        chat.read_idle_at = None;
        chat.retry_at_ms = None;
        chat.land_on = None;
        chat.watch = None;
        chat.awaited = None;
        chat.media_seen.clear();
        chat.feed_looks.clear();
        chat.rows = ChatRows::new();
        chat.rows_given.clear();
        self.clear_polls();
        self.clear_admin();
        self.drop_chat_layers();
    }

    /// Menus and dialogs that are about the chat go with it.
    fn drop_chat_layers(&mut self) {
        if self
            .ui
            .open_menu
            .as_ref()
            .is_some_and(OpenMenu::is_of_the_chat)
        {
            self.ui.open_menu = None;
            self.chat.mark(Changed::OVERLAY);
        }
        if self
            .ui
            .confirm
            .as_ref()
            .is_some_and(|dialog| !dialog.action.is_of_the_call())
        {
            self.ui.confirm = None;
            self.chat.mark(Changed::OVERLAY);
        }
    }
}

fn channel_info<'a>(directory: &'a Directory, channel: &ChannelId) -> Option<&'a ChannelInfo> {
    directory.channels.iter().find(|c| &c.id == channel)
}

/// Whether anybody or any channel is called or looks otherwise, or is there or gone: what every
/// name drawn beside a message, a tab or a file depends on. Who is in voice and who is away is not.
fn renamed(prev: &Directory, next: &Directory) -> bool {
    prev.server_name != next.server_name
        || prev.channels != next.channels
        || prev.clients.len() != next.clients.len()
        || prev.clients.iter().any(|(client, was)| {
            next.clients
                .get(client)
                .is_none_or(|is| is.name != was.name || is.avatar != was.avatar)
        })
}
