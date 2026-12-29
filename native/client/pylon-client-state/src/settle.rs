//! The rules that need more than one part of the model. They run at the end of every entry point,
//! on whatever it left behind, so that the parts agree whichever of them the news came through.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_call_api::{CallPhase, ChannelId, ClockFormat, InterfaceSettings, NativeSettings};
use pylon_chat_api::{ChatCommand, PresenceKind};

use crate::activities::HostWindow;
use crate::chat::desk::{IDLE_POLL_INTERVAL_MS, IdleSettings, IdleTick, draft_scope};
use crate::chat::layout::{Content, GroupTab, SavedLayout};
use crate::chat_state::{FeedLook, LandOn};
use crate::desktop::{DesktopRequest, FileWrite};
use crate::profile::PROFILE_REFRESH_MS;
use crate::{Changed, ClientModel, cues};

/// The tabs are written once they have been left alone for this long.
pub const LAYOUT_WRITE_DELAY: Duration = Duration::from_millis(500);

impl ClientModel {
    /// Brings the parts in step and runs what is due.
    pub(crate) fn settle(&mut self, now: Instant) {
        self.sync_panels();
        self.follow_account(now);
        self.tell_arrivals(now);
        self.open_awaited(now);
        self.follow_call(now);
        self.follow_focus();
        self.prune_tabs();
        self.follow_rights(now);
        self.follow_watch(now);
        self.chat.directory_changed = false;
        self.follow_activities(now);

        self.follow_screen(now);
        self.follow_files_tabs(now);
        self.restore_replies(now);
        self.seed_inbox(now);
        self.run_due(now);
        self.follow_viewer();

        self.look_at_day(now);
        self.look_at_feeds();
        self.look_at_unread();
        self.look_at_profiles(now);
        self.look_at_toasts(now);
        self.look_at_desktop();
        self.save_layout(now);
        self.chat.messages_changed = false;
        self.chat.layout_changed = false;
    }

    // ── The account ────────────────────────────────────────────────────────

    /// The drafts and tabs of the account we are connected with.
    fn follow_account(&mut self, now: Instant) {
        if self.chat.session_over {
            return;
        }
        let (Some(host), Some(me)) = (self.server_host(), self.self_id()) else {
            // A new sign-in over one that never ended.
            if self.chat.layout_host.is_some() {
                self.end_session(now);
            }
            return;
        };
        let (host, scope) = (host.to_owned(), draft_scope(host, me));
        let at = self.unix_now(now);
        if let Some(drafts) = self.chat.drafts.set_scope(Some(scope), at) {
            self.chat.write(FileWrite::Drafts(drafts));
        }
        if self.chat.layout_host.as_ref() != Some(&host) {
            self.leave_layout();
            let saved = self.chat.layouts.get(&host).cloned().unwrap_or_default();
            let restored = self.chat.layout.restore(&saved);
            self.chat.tabs(restored);
            self.chat.layout_host = Some(host);
            self.chat.restored = true;
        }
    }

    /// Keeps the tabs of the server we leave, and starts over.
    pub(crate) fn leave_layout(&mut self) {
        let Some(host) = self.chat.layout_host.take() else {
            return;
        };
        // A pinned tab that was folded into the call's group is pinned again without it.
        self.chat.layout.set_connected(None, None);
        self.keep_layout(host);
        let reset = self.chat.layout.reset();
        self.chat.tabs(reset);
        self.chat.save_layout_at = None;
    }

    fn keep_layout(&mut self, host: String) {
        let saved = self.chat.layout.to_saved();
        let held = self.chat.layouts.get(&host).cloned().unwrap_or_default();
        if saved == held {
            return;
        }
        if saved == SavedLayout::default() {
            self.chat.layouts.remove(&host);
        } else {
            self.chat.layouts.insert(host, saved);
        }
        let layouts = self.chat.layouts.clone();
        self.chat.write(FileWrite::TabLayouts(layouts));
    }

    /// Writes the tabs a while after they changed, so that dragging the divider writes once.
    fn save_layout(&mut self, now: Instant) {
        let Some(host) = self.chat.layout_host.clone() else {
            return;
        };
        if self.chat.layout_changed && self.chat.save_layout_at.is_none() {
            self.chat.save_layout_at = Some(now + LAYOUT_WRITE_DELAY);
        }
        if self.chat.save_layout_at.is_some_and(|at| at <= now) {
            self.chat.save_layout_at = None;
            self.keep_layout(host);
        }
    }

    /// Writes at once whatever waits to be written: the window is being hidden or closed.
    pub(crate) fn flush_files(&mut self, now: Instant) {
        let at = self.unix_now(now);
        if let Some(drafts) = self.chat.drafts.flush(at) {
            self.chat.write(FileWrite::Drafts(drafts));
        }
        if let Some(host) = self.chat.layout_host.clone() {
            self.chat.save_layout_at = None;
            self.keep_layout(host);
        }
    }

    // ── The call and the tabs ──────────────────────────────────────────────

    /// The connected group follows the call's channel. It stays while a call is being joined, left
    /// or moved, and through a lost connection.
    fn follow_call(&mut self, now: Instant) {
        // A channel's streams come a moment after its call.
        let over = !self.in_call()
            || self.stage_only_without_stream()
                && !cues::in_stream_baseline(self.stream_baseline_until, now);
        if (self.ui.stage_only || self.ui.theatre) && over {
            let mut changed = Changed::EMPTY;
            self.leave_stage_only(&mut changed);
            self.leave_theatre(&mut changed);
            self.chat.mark(changed);
        }
        if self.ui.popped_out && !self.in_call() {
            self.ui.popped_out = false;
            self.chat
                .mark(Changed::STAGE | Changed::TABS | Changed::CALL_BAR);
        }
        if self.chat.layout_host.is_none() {
            return;
        }
        let channel = match &self.core.call.phase {
            CallPhase::Connected { channel } | CallPhase::Reconnecting { channel } => {
                Some(channel.clone())
            }
            CallPhase::None => None,
            CallPhase::Joining { .. } | CallPhase::Switching { .. } | CallPhase::Leaving { .. } => {
                return;
            }
        };
        let focus = self
            .chat
            .land_on
            .take_if(|land_on| channel.as_ref().is_some_and(|c| land_on.is_meant_for(c)))
            .map(|land_on| land_on.tab);
        let moved = self.chat.layout.set_connected(channel.as_ref(), focus);
        self.chat.tabs(moved);
    }

    /// Closes the tabs whose channel or person is gone, once the server's own list is here.
    fn prune_tabs(&mut self) {
        let due = self.chat.directory_changed || self.chat.restored;
        if !due || self.chat.layout_host.is_none() || !self.roster_is_here() {
            return;
        }
        let directory = Arc::clone(&self.core.directory);
        let gone = |content: &Content| {
            !content.subject_exists(
                |channel| directory.channels.iter().any(|c| &c.id == channel),
                |client| directory.clients.contains_key(client),
            )
        };
        let first = std::mem::take(&mut self.chat.restored);
        let pruned = self.chat.layout.prune(gone, first);
        self.chat.tabs(pruned);
    }

    // ── What is on screen ──────────────────────────────────────────────────

    /// Which chats are on screen, and whether somebody is there to read them.
    fn follow_screen(&mut self, now: Instant) {
        let layout = &self.chat.layout;
        let fronts: Vec<_> = if self.server_host().is_some() {
            layout
                .panes()
                .iter()
                .filter_map(|pane| match &layout.front_tab(pane)?.content {
                    Content::Chat(channel) => Some((pane.id, channel.clone())),
                    _ => None,
                })
                .collect()
        } else {
            Vec::new()
        };
        let on_screen: BTreeSet<ChannelId> = fronts.iter().map(|(_, c)| c.clone()).collect();
        let voice = self.active_channel().cloned();
        if on_screen != self.chat.on_screen || voice != self.chat.voice_chat {
            self.with_messages(now, |m| m.set_chats(on_screen.clone(), voice.as_ref()));
            for left in self.chat.on_screen.difference(&on_screen) {
                self.chat.reply_restored.remove(left);
            }
            self.chat.on_screen = on_screen;
            self.chat.voice_chat = voice;
        }

        // A pane that shows something else no longer has that chat's list at its bottom. Said only
        // now: before the chat has left the screen it would drop a held acknowledgement.
        let left: Vec<_> = self
            .chat
            .bottoms
            .iter()
            .filter(|(pane, channel)| !fronts.iter().any(|(p, c)| p == *pane && c == *channel))
            .map(|(pane, channel)| (*pane, channel.clone()))
            .collect();
        for (pane, channel) in left {
            self.chat.bottoms.remove(&pane);
            self.with_messages(now, |m| m.set_at_bottom(pane.0, &channel, false));
        }

        // A list that is no longer drawn starts afresh when it is drawn again.
        let gone: Vec<_> = self
            .chat
            .rows_given
            .iter()
            .filter(|given| !fronts.contains(given))
            .cloned()
            .collect();
        for given in gone {
            self.chat.rows.forget_list(given.0.0, &given.1);
            self.chat.rows_given.remove(&given);
        }

        let covered = self.panes_covered();
        let reading = self.host.window.focused && !covered;
        if reading != self.chat.reading {
            self.chat.reading = reading;
            self.with_messages(now, |m| m.set_focused(reading));
        }

        let open = if covered {
            BTreeSet::new()
        } else {
            self.chat.on_screen.clone()
        };
        if open != self.chat.open_chats {
            self.chat.open_chats = open;
            for key in self.chat.shown.shown(&self.chat.open_chats) {
                self.close_popup(&key);
            }
            for channel in &self.chat.open_chats {
                if self.ui.missed_calls.remove(channel).is_some() {
                    self.chat.gathered.changed.insert(Changed::SIDEBAR);
                }
            }
            self.read_inbox();
        }
    }

    /// The alerts of the chats on screen go.
    fn read_inbox(&mut self) {
        let before = self.chat.inbox.alerts().len();
        let open = &self.chat.open_chats;
        self.chat.inbox.read(|channel| open.contains(channel));
        if before != self.chat.inbox.alerts().len() {
            self.chat.mark(Changed::INBOX);
        }
    }

    /// The window gained the focus: what called for the user has been answered.
    pub(crate) fn focus_gained(&mut self) {
        if let Some(effect) = self.chat.desktop.attention.settle_all() {
            self.chat
                .request_desktop(crate::chat::desk::DesktopEffect::Attention(effect).into());
        }
        for key in self.chat.shown.focused() {
            self.close_popup(&key);
        }
    }

    /// Takes the reply target back from the draft once a chat's newest messages are here.
    fn restore_replies(&mut self, now: Instant) {
        let at = self.unix_now(now);
        for channel in self.chat.on_screen.clone() {
            let chat = &mut self.chat;
            if chat.reply_restored.contains(&channel)
                || !chat.messages.window(&channel).settled_at_latest()
            {
                continue;
            }
            chat.reply_restored.insert(channel.clone());
            let window = chat.messages.window(&channel);
            let before = chat.composer.reply(&channel).cloned();
            chat.composer.restore_reply(
                &mut chat.drafts,
                &channel,
                |id| window.message(id).map(|m| m.author_id.clone()),
                at,
            );
            if before != chat.composer.reply(&channel).cloned() {
                chat.mark(Changed::COMPOSER);
            }
        }
    }

    /// Lists the DMs found unread when the server's snapshot came, once the directory of the
    /// session is here too.
    fn seed_inbox(&mut self, now: Instant) {
        if !self.chat.seed_inbox || !self.roster_is_here() {
            return;
        }
        self.chat.seed_inbox = false;
        let Some(me) = self.self_id().cloned() else {
            return;
        };
        let (dnd, at) = (self.do_not_disturb(), self.unix_now(now));
        let chat = &mut self.chat;
        let cursors = chat.messages.cursors();
        let open = &chat.open_chats;
        let before = chat.inbox.clone();
        chat.inbox.seed_unread(
            &self.core.directory,
            &me,
            |channel| cursors.is_unread(channel) && !open.contains(channel),
            dnd,
            at,
        );
        if before != chat.inbox {
            chat.mark(Changed::INBOX);
        }
    }

    /// The sections of the settings the chat draws and acts by.
    pub(crate) fn on_chat_settings(&mut self, prev: &NativeSettings, changed: &mut Changed) {
        let is = Arc::clone(&self.core.settings);
        if prev.chat.sidebar_side != is.chat.sidebar_side {
            changed.insert(Changed::SIDEBAR | Changed::TABS);
        }
        if prev.chat.message_display != is.chat.message_display {
            self.feeds_changed();
        }
        let was_12 = match prev.chat.clock {
            ClockFormat::Auto => self.host.twelve_hour,
            ClockFormat::H12 => true,
            ClockFormat::H24 => false,
        };
        if was_12 != self.uses_12_hours() {
            self.times_changed();
        }
    }

    /// Times are written otherwise from now on: every view that shows some is drawn anew.
    pub(crate) fn times_changed(&mut self) {
        self.feeds_changed();
        if self.server_host().is_some() {
            self.chat
                .mark(Changed::FILES | Changed::TRAFFIC | Changed::INBOX | Changed::VIEWER);
        }
    }

    /// Every feed is drawn anew, though no message changed.
    fn feeds_changed(&mut self) {
        self.chat.names += 1;
        self.chat.messages_changed = true;
    }

    // ── What is due ────────────────────────────────────────────────────────

    fn run_due(&mut self, now: Instant) {
        let at = self.unix_now(now);
        self.chat.messages.expire_typing(at);
        self.chat.retry_at_ms = self.chat.messages.next_retry(at);
        if self.chat.retry_at_ms.is_some_and(|due| due <= at) {
            self.with_messages(now, |m| m.run_due_retries(at));
            self.chat.retry_at_ms = self.chat.messages.next_retry(at);
        }
        if let Some(drafts) = self.chat.drafts.take_due(at) {
            self.chat.write(FileWrite::Drafts(drafts));
        }
        if self.chat.test_note.is_some_and(|(_, until)| until <= now) {
            self.chat.test_note = None;
            self.chat.mark(Changed::SETTINGS);
        }

        let call = &self.core.call;
        let heard = self.in_call() && !call.muted && !self.effective_deafened() && !call.gagged;
        self.chat.voice.set(self.core.local_talking && heard, at);
        if self.chat.messages.epoch().is_some()
            && !self.ui.quitting
            && self.chat.read_idle_at.is_some_and(|due| due <= now)
        {
            self.chat.read_idle_at = Some(now + Duration::from_millis(IDLE_POLL_INTERVAL_MS));
            self.chat.request_desktop(DesktopRequest::ReadIdle);
        }
    }

    /// A reading of the system's idle time came: our status follows it.
    pub(crate) fn on_idle(&mut self, idle: Option<Duration>, now: Instant) {
        self.host.idle = idle;
        let Some(idle) = idle.filter(|_| self.is_link_connected()) else {
            return;
        };
        let at = self.unix_now(now);
        let tick = IdleTick {
            status: self.chat.own_presence,
            idle_seconds: self.chat.voice.idle_seconds(idle.as_secs_f64(), at),
            settings: IdleSettings::from(&self.core.settings.general),
            now_ms: at,
        };
        let mut wanted: Option<PresenceKind> = None;
        let open = self.chat.messages.epoch().is_some();
        self.chat.idle.tick(&tick, |status| {
            wanted = Some(status);
            open
        });
        if let Some(status) = wanted {
            self.chat.send(ChatCommand::SetPresence {
                status: Some(status),
                status_message: None,
                clear_after_secs: None,
            });
        }
        self.keep_whose_away();
    }

    /// Keeps on disk whether our Away was set by ourselves for want of input, so that the next
    /// input ends it after a restart too.
    pub(crate) fn keep_whose_away(&mut self) {
        let ours = self.chat.idle.away_is_ours();
        let held = &self.core.settings.interface;
        if held.away_for_idle == ours {
            return;
        }
        let iface = InterfaceSettings {
            away_for_idle: ours,
            ..held.clone()
        };
        // Nothing shows it.
        let mut commands = Vec::new();
        self.set_interface(iface, &mut Changed::default(), &mut commands);
        self.chat.gathered.commands.append(&mut commands);
    }

    // ── What is to be drawn anew ───────────────────────────────────────────

    /// "Today" and "Yesterday" are others once the local day is over.
    fn look_at_day(&mut self, now: Instant) {
        let today = crate::profile::local_date(self.unix_now(now), &self.host.zone);
        if today != self.chat.today {
            self.chat.today = today;
            self.feeds_changed();
        }
    }

    /// Counts the revision of each chat that is kept, and marks the feed and the typing line where
    /// a chat on screen looks otherwise than before.
    fn look_at_feeds(&mut self) {
        let mut typing = std::collections::BTreeMap::new();
        for channel in &self.chat.on_screen {
            let who = self.chat.messages.typing_in(channel);
            if !who.is_empty() {
                typing.insert(channel.clone(), who);
            }
        }
        let renamed_typing = !typing.is_empty()
            && self
                .chat
                .feed_looks
                .values()
                .any(|look| look.names != self.chat.names);
        if typing != self.chat.typing_seen || renamed_typing {
            self.chat.typing_seen = typing;
            self.chat.mark(Changed::TYPING);
        }

        if !self.chat.messages_changed {
            return;
        }
        let live = self.chat.messages.live_chats().clone();
        self.chat
            .feed_looks
            .retain(|channel, _| live.contains(channel));
        for channel in live {
            let messages = &self.chat.messages;
            let look = FeedLook {
                window: messages.window(&channel).revision(),
                names: self.chat.names,
                media: self.chat.media_seen.get(&channel).copied().unwrap_or(0),
                divider: messages.divider(&channel),
                search: messages.search(&channel),
                landing: messages.landing(&channel).map(|landing| landing.nonce),
                editing: self.chat.composer.editing(&channel).cloned(),
            };
            if self.chat.feed_looks.get(&channel) == Some(&look) {
                continue;
            }
            self.chat.feed_looks.insert(channel.clone(), look);
            *self.chat.feed_revisions.entry(channel.clone()).or_default() += 1;
            if self.chat.on_screen.contains(&channel) {
                self.chat.mark(Changed::CHAT_FEED);
            }
        }
    }

    /// The unread marks of the rows and tabs, and the number on the icon.
    fn look_at_unread(&mut self) {
        if self.chat.messages_changed {
            let messages = &self.chat.messages;
            let unread = messages.unread_channels();
            let cursors = messages.cursors();
            let mentioned = unread
                .iter()
                .filter(|channel| !self.chat.direct.contains(*channel))
                .filter_map(|channel| {
                    let count = u32::try_from(cursors.unread_mentions(channel)).ok()?;
                    (count > 0).then(|| (channel.clone(), count))
                })
                .collect();
            let seen = (unread, mentioned);
            if seen != self.chat.unread_seen {
                self.chat.unread_seen = seen;
                self.chat.mark(Changed::SIDEBAR);
            }
        }
        let layout = &self.chat.layout;
        let mut dots = Vec::new();
        for pane in layout.panes() {
            for &tab in pane.tabs.iter().filter(|&&tab| pane.active != Some(tab)) {
                if let Some(Content::Chat(channel)) = layout.tab(tab).map(|tab| &tab.content)
                    && self.chat.unread_seen.0.contains(channel)
                {
                    dots.push(tab);
                }
            }
        }
        if dots != self.chat.dots_seen {
            self.chat.dots_seen = dots;
            self.chat.mark(Changed::TABS);
        }

        if self.chat.messages.epoch().is_some() || self.chat.desktop.attention.count() > 0 {
            let badge = self.core.settings.notifications.unread_badge;
            let waiting = if self.chat.messages.epoch().is_some() {
                self.waiting_conversations()
            } else {
                0
            };
            if let Some(effect) = self.chat.desktop.attention.set_waiting(waiting, badge) {
                self.chat
                    .request_desktop(crate::chat::desk::DesktopEffect::Attention(effect).into());
            }
        }
    }

    fn look_at_profiles(&mut self, now: Instant) {
        let profiles = self.profiles_on_screen(now);
        if profiles != self.chat.profiles_seen {
            self.chat.profiles_seen = profiles;
            self.chat.mark(Changed::PROFILE);
        }
    }

    /// The toasts beside the bell and the inbox, which go by themselves.
    fn look_at_toasts(&mut self, now: Instant) {
        let toasts = (
            self.bell_toast(now).map(|notice| notice.id),
            self.inbox_toast(now).map(|alert| alert.id),
        );
        if toasts != self.chat.toasts_seen {
            self.chat.toasts_seen = toasts;
            self.chat.mark(Changed::INBOX);
        }
    }

    /// The window's title and the tray.
    fn look_at_desktop(&mut self) {
        let title = self.window_title();
        if title != self.chat.title_sent {
            self.chat.title_sent.clone_from(&title);
            self.chat.request_desktop(DesktopRequest::Title(title));
        }
        let tray = self.tray_state();
        if self.chat.tray_sent != Some(tray) {
            self.chat.tray_sent = Some(tray);
            self.chat.request_desktop(DesktopRequest::Tray(tray));
        }
    }

    // ── When to be called next ─────────────────────────────────────────────

    /// When the local day that was last looked at is over.
    fn next_day(&self) -> Option<u64> {
        let midnight = self.chat.today?.tomorrow().ok()?.at(0, 0, 0, 0);
        let at = self.host.zone.to_timestamp(midnight).ok()?;
        u64::try_from(at.as_millisecond()).ok()
    }

    /// The earliest time something of the chat is due by itself.
    pub(crate) fn chat_wake_at(&self, now: Instant) -> Option<Instant> {
        let chat = &self.chat;
        let at = self.unix_now(now);
        let toast = |until: Option<u64>| until.filter(|&until| until > at);
        let by_clock = [
            chat.messages.next_typing_expiry(),
            chat.retry_at_ms,
            chat.drafts.next_save_ms(),
            toast(chat.bell.toast_ends_ms()),
            toast(chat.inbox.toast_ends_ms()),
            chat.profiles_seen
                .iter()
                .any(|profile| profile.last_seen.is_some() || profile.clears_in.is_some())
                .then(|| at + PROFILE_REFRESH_MS),
            self.next_day()
                .filter(|_| !chat.on_screen.is_empty() || !chat.profiles_seen.is_empty()),
        ]
        .into_iter()
        .flatten()
        .map(|due| now + Duration::from_millis(due.saturating_sub(at)));
        by_clock
            .chain(chat.held.iter().map(|(_, until)| *until))
            .chain(chat.awaited.iter().map(|(_, until)| *until))
            .chain(chat.watch.iter().map(|watch| watch.until))
            .chain(chat.test_note.iter().map(|(_, until)| *until))
            .chain(chat.save_layout_at)
            .chain(self.next_file_search())
            .chain(chat.read_idle_at.filter(|_| !self.ui.quitting))
            .min()
            .map(|due| due.max(now))
    }

    // ── The stage's own fullscreen ─────────────────────────────────────────

    /// The stage is alone in the window of a running call and there is nothing to see on it. Not
    /// while the call is being got back or moved, when nobody knows yet.
    pub(crate) fn stage_only_without_stream(&self) -> bool {
        (self.ui.stage_only || self.ui.theatre)
            && self.is_connected_call()
            && self.all_tiles().is_empty()
    }

    /// The stage alone in a fullscreen window while there is a stream, or back to what the window
    /// was.
    pub(crate) fn toggle_stage_only(&mut self, changed: &mut Changed) {
        if self.ui.stage_only {
            self.leave_stage_only(changed);
        } else if !self.all_tiles().is_empty() {
            self.ui.stage_only = true;
            // The window may be fullscreen for an activity, which is not what it is to go back to.
            if !self.uncover_window(HostWindow::Main) {
                // What was asked of the window: it may not have got there yet.
                self.ui.was_fullscreen = self.ui.want_fullscreen;
            }
            self.ui.want_fullscreen = true;
            changed.insert(Changed::STAGE | Changed::TABS);
        }
    }

    pub(crate) fn leave_stage_only(&mut self, changed: &mut Changed) {
        if self.ui.stage_only {
            self.ui.stage_only = false;
            self.ui.want_fullscreen = self.ui.was_fullscreen;
            changed.insert(Changed::STAGE | Changed::TABS);
        }
    }

    /// Brings the group's Streams tab to the front, now or as soon as there is one.
    pub(crate) fn show_streams(&mut self) {
        self.uncover_panes();
        if let Some(group) = self.chat.layout.connected().map(|g| g.channel.clone()) {
            let moved = self
                .chat
                .layout
                .set_connected(Some(&group), Some(GroupTab::Streams));
            self.chat.tabs(moved);
        } else {
            self.chat.land_on = self.active_channel().map(|channel| LandOn {
                tab: GroupTab::Streams,
                channel: Some(channel.clone()),
                from: None,
            });
        }
    }
}
