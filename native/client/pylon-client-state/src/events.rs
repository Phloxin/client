use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use pylon_call_api::{
    AccountState, CallPhase, CallState, ChangedBy, ChannelId, ClientCommand, ClientId, Cue,
    DeviceState, DeviceTrouble, Directory, Encryption, EventLink, NativeSettings, Notice,
    RemoteVideo, Rings, ShareState, SignInError, TileKey, VideoSource, VoiceChangeReason,
    WatchState,
};

use crate::chat::desk::cue_for_own_removal;
use crate::{
    CHANNEL_ERROR_DURATION, Changed, ChannelError, ClientModel, ConfirmDialog, DeviceKind,
    MissedCall, OpenMenu, Page, cues, phase_active_channel, text,
};

impl ClientModel {
    pub(crate) fn on_account(
        &mut self,
        next: AccountState,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.core.account == next {
            return;
        }
        let prev = std::mem::replace(&mut self.core.account, next);

        // Being removed has a sound of its own.
        let removed = match (&prev, &self.core.account) {
            (
                AccountState::Online { .. },
                AccountState::SignedOut(Some(
                    error @ (SignInError::Kicked(_) | SignInError::Banned(_)),
                )),
            ) => Some(error.clone()),
            _ => None,
        };
        let cue = match &removed {
            Some(error) => Some(cue_for_own_removal(matches!(error, SignInError::Banned(_)))),
            None => {
                cues::cue_for_account_transition(&prev, &self.core.account, &self.core.call.phase)
            }
        };
        if let Some(cue) = cue {
            self.emit_cue(cue, commands);
        }

        match (&prev, &self.core.account) {
            (_, AccountState::SignedOut(_)) => {
                self.host.start.resuming_session = false;
                let was_online = matches!(prev, AccountState::Online { .. });
                if was_online {
                    self.leave_settings_if_open(changed, commands);
                    self.end_session(now);
                    self.clear_session_state();
                    self.ui.page = Page::SignIn;
                    changed.insert(Changed::ALL);
                    let host = match &prev {
                        AccountState::Online { server, .. } => server.as_str(),
                        _ => "",
                    };
                    self.chat.bookmarks.set_connected(None);
                    self.chat.signing_in = None;
                    self.keep_account("", "", commands);
                    if let Some(error) = &removed {
                        self.tell_own_removal(error, host, now);
                    }
                } else {
                    changed.insert(Changed::SIGN_IN | Changed::BANNER);
                    if let AccountState::SignedOut(Some(error)) = self.core.account.clone() {
                        self.bookmark_refused(&error, now);
                    }
                }
            }
            (_, AccountState::SigningIn) => {
                changed.insert(Changed::SIGN_IN | Changed::BANNER);
            }
            (AccountState::SignedOut(_) | AccountState::SigningIn, AccountState::Online { .. }) => {
                self.host.start.resuming_session = false;
                if self.ui.page == Page::SignIn {
                    self.ui.page = Page::Stage;
                }
                changed.insert(Changed::ALL);
                self.begin_account(now);
                if let (Some(host), Some(user)) = (self.server_host(), &self.chat.signing_in) {
                    let (host, user) = (host.to_owned(), user.clone());
                    self.keep_account(&host, &user, commands);
                }
            }
            (AccountState::Online { link: was, .. }, AccountState::Online { link: is, .. }) => {
                // Only link status changed.
                match (*was == EventLink::Connected, *is == EventLink::Connected) {
                    (true, false) => self.link_lost(now),
                    (false, true) => self.link_back(now),
                    _ => {}
                }
                changed.insert(Changed::SIDEBAR | Changed::CALL_BAR | Changed::BANNER);
            }
        }
    }

    /// Handles an incremental peer voice channel transition emitted ahead of `Directory`, playing
    /// the reason-specific cue and updating `prev_channel_members` so the subsequent `Directory`
    /// diff does not double-chime. Returns `(active_channel, client)` when a peer entered our call.
    pub(crate) fn on_voice_transition(
        &mut self,
        client: ClientId,
        from: Option<ChannelId>,
        to: Option<ChannelId>,
        reason: Option<VoiceChangeReason>,
        commands: &mut Vec<ClientCommand>,
    ) -> Option<(ChannelId, ClientId)> {
        let active_ch = self.active_channel()?.clone();
        if self.self_id() == Some(&client) {
            return None;
        }
        let Some((prev_ch, prev_set)) = &mut self.prev_channel_members else {
            return None;
        };
        if *prev_ch != active_ch {
            return None;
        }

        let entering = to.as_ref() == Some(&active_ch) && from.as_ref() != Some(&active_ch);
        let leaving = from.as_ref() == Some(&active_ch) && to.as_ref() != Some(&active_ch);
        if !entering && !leaving {
            return None;
        }

        if entering {
            prev_set.insert(client.clone());
        } else {
            prev_set.remove(&client);
        }

        if let Some(cue) =
            cues::cue_for_peer_voice_transition(&active_ch, from.as_ref(), to.as_ref(), reason)
        {
            self.emit_cue(cue, commands);
        }

        entering.then_some((active_ch, client))
    }

    /// Returns who came into the channel whose call we are in, if we are in one.
    pub(crate) fn on_directory(
        &mut self,
        directory: Arc<Directory>,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) -> Option<(ChannelId, Vec<ClientId>)> {
        let mut joined = None;
        if let Some(active_ch) = self.active_channel().cloned() {
            let me = self.self_id();
            let next_members: BTreeSet<ClientId> = directory
                .voice
                .iter()
                .filter(|(id, v)| v.channel == active_ch && me != Some(*id))
                .map(|(id, _)| id.clone())
                .collect();

            match &self.prev_channel_members {
                Some((prev_ch, prev_set)) if *prev_ch == active_ch => {
                    for cue in cues::cues_for_channel_members(prev_set, &next_members) {
                        self.emit_cue(cue, commands);
                    }
                    joined = Some((
                        active_ch.clone(),
                        next_members.difference(prev_set).cloned().collect(),
                    ));
                }
                _ => {}
            }
            self.prev_channel_members = Some((active_ch, next_members));
        }

        // Fetch any new client avatars and clean up stale/changed sources.
        let avatar_cmds = self.core.avatars.sync_directory(&directory);
        commands.extend(avatar_cmds);

        // Close a member context menu if that member left the directory or left the voice channel
        // it was opened in.
        if let Some(OpenMenu::MemberMenu {
            ref client,
            ref channel,
        }) = self.ui.open_menu
        {
            // The banned have a menu too, though the directory no longer names them.
            let still_in_dir = directory.clients.contains_key(client) || self.is_banned(client);
            let still_in_channel = match channel {
                Some(ch) => directory
                    .voice
                    .get(client)
                    .is_some_and(|v| &v.channel == ch),
                None => true,
            };
            if !still_in_dir || !still_in_channel {
                self.ui.open_menu = None;
                changed.insert(Changed::OVERLAY);
            }
        }

        self.core.directory = directory;
        changed.insert(Changed::SIDEBAR | Changed::CALL_BAR | Changed::STAGE | Changed::OVERLAY);
        joined
    }

    pub(crate) fn on_call(
        &mut self,
        call: CallState,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.core.call == call {
            return;
        }
        let prev = std::mem::replace(&mut self.core.call, call);

        // Cue on outage recovery (Reconnecting -> Connected).
        if let Some(cue) = cues::cue_for_call_phase_transition(&prev.phase, &self.core.call.phase) {
            self.emit_cue(cue, commands);
        }

        // Cue on server-mute (gag) change while in or entering a call.
        if (prev.phase != CallPhase::None || self.core.call.phase != CallPhase::None)
            && let Some(cue) = cues::cue_for_gag_change(prev.gagged, self.core.call.gagged)
        {
            self.emit_cue(cue, commands);
        }

        // Reset muted-talking warning budget if mute became enabled.
        if !prev.muted && self.core.call.muted {
            self.last_muted_warning_at = None;
        }

        // Track call join timer, stream baseline, and member baseline.
        let prev_active = phase_active_channel(&prev.phase).cloned();
        let next_active = phase_active_channel(&self.core.call.phase).cloned();

        if prev_active != next_active {
            // Confirm dialogs are dropped when our channel changes meanwhile.
            self.drop_call_confirm(changed);
            if let Some(ch) = next_active {
                self.seed_channel_members(&ch);
                self.ui.call_joined_at = Some(now);
                self.last_shown_call_secs = Some(0);
                self.stream_baseline_until = Some(now + cues::STREAM_BASELINE);
            } else {
                self.prev_channel_members = None;
                self.ui.call_joined_at = None;
                self.last_shown_call_secs = None;
            }
        } else if matches!(prev.phase, CallPhase::Reconnecting { .. })
            && matches!(self.core.call.phase, CallPhase::Connected { .. })
        {
            self.stream_baseline_until = Some(now + cues::STREAM_BASELINE);
        }

        // Media becoming ready clears normal channel errors early, keeping mic-fallback / share
        // sound lost messages intact.
        if let CallPhase::Connected { ref channel } = self.core.call.phase
            && self
                .ui
                .channel_errors
                .get(channel)
                .is_some_and(|e| e.clear_on_connected)
        {
            self.ui.channel_errors.remove(channel);
        }

        // Record a new call-end reason under the channel row / call bar (never a banner).
        if self.core.call.ended != self.last_ended_marker {
            self.last_ended_marker = self.core.call.ended.clone();
            if let Some((ref ch, ref end)) = self.core.call.ended
                && let Some(msg) = text::call_end_text(end)
            {
                self.ui.channel_errors.insert(
                    ch.clone(),
                    ChannelError {
                        text: msg,
                        expires_at: now + CHANNEL_ERROR_DURATION,
                        clear_on_connected: true,
                        from_mic_trouble: false,
                    },
                );
            }
        }

        // If the call ended completely, clear call-scoped UI state.
        if self.core.call.phase == CallPhase::None {
            self.ui.ptt_active = false;
            self.key_tracker.reset_ptt();
            self.ui.selected_tile = None;
            self.ui.popped_out = false;
            self.ui.loading_since.clear();
            self.loading_notified.clear();
            self.ui.self_preview_enabled.clear();
            self.last_view_roles.clear();
            self.chat.land_on = None;
            self.close_share_picker_if_open(changed, commands);
            if matches!(
                self.ui.open_menu,
                Some(
                    OpenMenu::TileMenu(_)
                        | OpenMenu::ConnectionPopover
                        | OpenMenu::ViewerList(_)
                        | OpenMenu::StreamSettings
                )
            ) {
                self.ui.open_menu = None;
                changed.insert(Changed::OVERLAY);
            }
        }

        changed.insert(Changed::DOCK | Changed::SIDEBAR | Changed::CALL_BAR | Changed::STAGE);
        if !self.core.rings.incoming.is_empty() {
            // Incoming call card disconnect warning depends on our current channel.
            changed.insert(Changed::OVERLAY);
        }
    }

    pub(crate) fn on_video(
        &mut self,
        videos: Vec<RemoteVideo>,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.core.video == videos {
            return;
        }
        let prev_tiles: BTreeSet<TileKey> =
            self.core.video.iter().map(|v| v.tile.clone()).collect();
        let next_tiles: BTreeSet<TileKey> = videos.iter().map(|v| v.tile.clone()).collect();

        if self.in_call() && !cues::in_stream_baseline(self.stream_baseline_until, now) {
            if next_tiles.iter().any(|t| !prev_tiles.contains(t)) {
                self.emit_cue(Cue::StreamStarted, commands);
                let starters = next_tiles
                    .difference(&prev_tiles)
                    .map(|tile| tile.client.clone())
                    .collect();
                self.tell_streaming(&starters);
            }
            if prev_tiles.iter().any(|t| !next_tiles.contains(t)) {
                self.emit_cue(Cue::StreamStopped, commands);
            }
        }

        // Update per-tile loading timers.
        self.ui
            .loading_since
            .retain(|tile, _| next_tiles.contains(tile));
        self.loading_notified
            .retain(|tile| next_tiles.contains(tile));
        for rv in &videos {
            let waiting = match rv.watch {
                WatchState::Asked => true,
                WatchState::Yes => {
                    !rv.paused
                        && (rv.sink.is_none() || !self.host.video.sizes.contains_key(&rv.tile))
                }
                _ => false,
            };
            if waiting {
                self.ui.loading_since.entry(rv.tile.clone()).or_insert(now);
            } else {
                self.ui.loading_since.remove(&rv.tile);
                self.loading_notified.remove(&rv.tile);
            }
        }

        // Drop stale picture sizes for removed tiles and remote tiles whose sink was torn down.
        let me = self.self_id().cloned();
        self.host.video.sizes.retain(|tile, _| {
            videos
                .iter()
                .any(|rv| &rv.tile == tile && rv.sink.is_some())
                || me.as_ref().is_some_and(|id| id == &tile.client)
        });

        // Close tile menu or viewer list if its tile disappeared.
        if let Some(OpenMenu::TileMenu(ref t) | OpenMenu::ViewerList(ref t)) = self.ui.open_menu
            && !next_tiles.contains(t)
            && !me.as_ref().is_some_and(|id| id == &t.client)
        {
            self.ui.open_menu = None;
            changed.insert(Changed::OVERLAY);
        }

        self.core.video = videos;
        changed.insert(Changed::STAGE | Changed::SIDEBAR | Changed::CALL_BAR);
    }

    pub(crate) fn on_local_talking(
        &mut self,
        talking: bool,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        self.core.local_talking = talking;
        if !talking || !self.is_connected_call() || !self.core.call.muted || self.ui.mic_test_active
        {
            return;
        }
        let cooldown_ready = self.last_muted_warning_at.is_none_or(|last| {
            now.saturating_duration_since(last) >= cues::TALKING_WHILE_MUTED_COOLDOWN
        });
        if cooldown_ready {
            self.last_muted_warning_at = Some(now);
            if self.banner(Cue::TalkingWhileMuted) {
                self.push_notice("Your microphone is muted".into(), now);
                changed.insert(Changed::OVERLAY);
            }
            self.emit_cue(Cue::TalkingWhileMuted, commands);
        }
    }

    pub(crate) fn on_rings(
        &mut self,
        rings: Rings,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        let prev_incoming_keys: BTreeSet<(ChannelId, ClientId)> = self
            .core
            .rings
            .incoming
            .iter()
            .map(|r| (r.channel.clone(), r.caller.clone()))
            .collect();
        let next_incoming_keys: BTreeSet<(ChannelId, ClientId)> = rings
            .incoming
            .iter()
            .map(|r| (r.channel.clone(), r.caller.clone()))
            .collect();

        // Any change in the set of incoming rings unhides a dismissed overlay.
        if prev_incoming_keys != next_incoming_keys {
            self.ui.hide_incoming_overlay = false;
        }

        // Play IncomingCall once for newly added rings with > 5 s left.
        let now_unix_ms = self.estimated_unix_ms(now);
        let mut fresh = Vec::new();
        for ring in &rings.incoming {
            if !prev_incoming_keys.contains(&(ring.channel.clone(), ring.caller.clone()))
                && cues::should_chime_incoming_ring(ring, now_unix_ms)
            {
                fresh.push((ring.channel.clone(), ring.caller.clone()));
            }
        }
        if !fresh.is_empty() {
            self.emit_cue(Cue::IncomingCall, commands);
        }

        if self.core.rings != rings {
            self.core.rings = rings;
            changed.insert(Changed::OVERLAY | Changed::CALL_BAR | Changed::SIDEBAR);
        }
        for (channel, _) in &prev_incoming_keys {
            if !next_incoming_keys
                .iter()
                .any(|(ringing, _)| ringing == channel)
            {
                self.ring_ended(channel);
            }
        }
        for (channel, caller) in fresh {
            self.tell_ring(&channel, &caller);
        }
    }

    pub(crate) fn on_devices(&mut self, devices: DeviceState, now: Instant, changed: &mut Changed) {
        if self.core.devices == devices {
            return;
        }
        let prev_input_trouble = self.core.devices.input_trouble.clone();
        let prev_output_trouble = self.core.devices.output_trouble.clone();
        self.core.devices = devices;
        changed.insert(Changed::SETTINGS);

        if self.core.devices.input_trouble != prev_input_trouble {
            match &self.core.devices.input_trouble {
                Some(trouble) => {
                    if let Some(ch) = self.active_channel().cloned() {
                        let is_fallback = matches!(trouble, DeviceTrouble::UsingDefault { .. });
                        self.ui.channel_errors.insert(
                            ch,
                            ChannelError {
                                text: text::device_trouble_text(trouble, DeviceKind::Input),
                                expires_at: now + CHANNEL_ERROR_DURATION,
                                clear_on_connected: !is_fallback,
                                from_mic_trouble: true,
                            },
                        );
                        changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
                    }
                }
                None => {
                    let before = self.ui.channel_errors.len();
                    self.ui.channel_errors.retain(|_, e| !e.from_mic_trouble);
                    if self.ui.channel_errors.len() != before {
                        changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
                    }
                }
            }
        }

        if self.core.devices.output_trouble != prev_output_trouble
            && let Some(trouble) = &self.core.devices.output_trouble
            && let Some(ch) = self.active_channel().cloned()
        {
            self.ui.channel_errors.insert(
                ch,
                ChannelError {
                    text: text::device_trouble_text(trouble, DeviceKind::Output),
                    expires_at: now + CHANNEL_ERROR_DURATION,
                    clear_on_connected: !matches!(trouble, DeviceTrouble::UsingDefault { .. }),
                    from_mic_trouble: false,
                },
            );
            changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
        }
    }

    pub(crate) fn on_settings(
        &mut self,
        settings: Arc<NativeSettings>,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        let prev = std::mem::replace(&mut self.core.settings, settings);
        if prev == self.core.settings {
            return;
        }
        changed.insert(Changed::SETTINGS);

        if prev.interface.sidebar_width != self.core.settings.interface.sidebar_width {
            changed.insert(Changed::SIDEBAR);
        }
        if prev.interface.call_bar_expanded != self.core.settings.interface.call_bar_expanded {
            changed.insert(Changed::CALL_BAR);
        }
        if prev.interface.server != self.core.settings.interface.server
            || prev.interface.user != self.core.settings.interface.user
        {
            changed.insert(Changed::SIGN_IN);
        }
        if prev.audio.input_mode != self.core.settings.audio.input_mode
            || prev.keys.talk != self.core.settings.keys.talk
        {
            self.reset_ptt_if_active(changed, commands);
            changed.insert(Changed::DOCK);
        }
        if prev.per_server != self.core.settings.per_server {
            changed.insert(Changed::SIDEBAR | Changed::STAGE);
        }
        self.on_chat_settings(&prev, changed);
    }

    pub(crate) fn on_share(
        &mut self,
        source: VideoSource,
        next: ShareState,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        let slot = match source {
            VideoSource::Screen => &mut self.core.share,
            VideoSource::Camera => &mut self.core.camera,
        };
        if *slot == next {
            return;
        }
        let was_live = matches!(slot, ShareState::Live { .. });
        let is_live = matches!(next, ShareState::Live { .. });
        *slot = next;

        if !was_live && is_live {
            self.ui.self_preview_enabled.insert(source, true);
            if let Some(me) = self.self_id().cloned() {
                self.ui.selected_tile = Some(TileKey { client: me, source });
            }
            if !cues::in_stream_baseline(self.stream_baseline_until, now) {
                self.emit_cue(Cue::StreamStarted, commands);
            }
        } else if was_live && !is_live {
            self.ui.self_preview_enabled.remove(&source);
            if let Some(me) = self.self_id().cloned() {
                let own_tile = TileKey { client: me, source };
                if self.ui.selected_tile.as_ref() == Some(&own_tile) {
                    self.ui.selected_tile = None;
                }
                let close_menu = match &self.ui.open_menu {
                    Some(OpenMenu::TileMenu(t) | OpenMenu::ViewerList(t)) => t == &own_tile,
                    Some(OpenMenu::StreamSettings) => source == VideoSource::Screen,
                    _ => false,
                };
                if close_menu {
                    self.ui.open_menu = None;
                    changed.insert(Changed::OVERLAY);
                }
            } else if source == VideoSource::Screen
                && matches!(self.ui.open_menu, Some(OpenMenu::StreamSettings))
            {
                self.ui.open_menu = None;
                changed.insert(Changed::OVERLAY);
            }
            if self.in_call() && !cues::in_stream_baseline(self.stream_baseline_until, now) {
                self.emit_cue(Cue::StreamStopped, commands);
            }
        }

        changed.insert(Changed::DOCK | Changed::STAGE | Changed::SIDEBAR | Changed::CALL_BAR);
    }

    pub(crate) fn on_channel_changed(
        &mut self,
        from: Option<ChannelId>,
        to: Option<ChannelId>,
        by: ChangedBy,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if let Some(cue) = cues::cue_for_channel_change(to.as_ref(), by) {
            self.emit_cue(cue, commands);
        }

        if from != to {
            self.drop_call_confirm(changed);
            self.ui.selected_tile = None;
            self.ui.popped_out = false;
            self.ui.loading_since.clear();
            self.loading_notified.clear();
            self.core.tile_stats.clear();
            self.close_share_picker_if_open(changed, commands);
            if matches!(
                self.ui.open_menu,
                Some(OpenMenu::TileMenu(_) | OpenMenu::ViewerList(_) | OpenMenu::StreamSettings)
            ) {
                self.ui.open_menu = None;
                changed.insert(Changed::OVERLAY);
            }
        }

        if let Some(ref ch) = to {
            self.stream_baseline_until = Some(now + cues::STREAM_BASELINE);
            self.seed_channel_members(ch);
            if from != to {
                self.ui.call_joined_at = Some(now);
                self.last_shown_call_secs = Some(0);
            }
        } else {
            self.prev_channel_members = None;
            self.ui.call_joined_at = None;
            self.last_shown_call_secs = None;
            self.ui.ptt_active = false;
            self.key_tracker.reset_ptt();
        }

        changed.insert(Changed::SIDEBAR | Changed::DOCK | Changed::STAGE | Changed::CALL_BAR);
    }

    pub(crate) fn on_notice(
        &mut self,
        notice: Notice,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        let message = text::notice_text(&notice, &self.core.directory);
        self.push_notice(message.clone(), now);
        changed.insert(Changed::OVERLAY);

        match notice {
            Notice::MissedCall { channel, caller } => {
                self.note_missed_call(&channel, &caller, now);
                self.ui
                    .missed_calls
                    .insert(channel.clone(), MissedCall { channel, caller });
                self.emit_cue(Cue::MissedCall, commands);
                changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
            }
            Notice::JoinFailed { channel, .. } => {
                self.ui.channel_errors.insert(
                    channel,
                    ChannelError {
                        text: message,
                        expires_at: now + CHANNEL_ERROR_DURATION,
                        clear_on_connected: true,
                        from_mic_trouble: false,
                    },
                );
                changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
            }
            Notice::ShareSoundLost(_) => {
                if let Some(ch) = self.active_channel().cloned() {
                    self.ui.channel_errors.insert(
                        ch,
                        ChannelError {
                            text: message,
                            expires_at: now + CHANNEL_ERROR_DURATION,
                            clear_on_connected: false,
                            from_mic_trouble: false,
                        },
                    );
                    changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
                }
            }
            _ => {}
        }
    }

    /// Drops a question that was about the call we were in.
    fn drop_call_confirm(&mut self, changed: &mut Changed) {
        let of_the_call = |dialog: &mut ConfirmDialog| dialog.action.is_of_the_call();
        if self.ui.confirm.take_if(of_the_call).is_some() {
            changed.insert(Changed::OVERLAY);
        }
    }

    pub(crate) fn seed_channel_members(&mut self, channel: &ChannelId) {
        let me = self.self_id();
        let members: BTreeSet<ClientId> = self
            .core
            .directory
            .voice
            .iter()
            .filter(|(id, v)| &v.channel == channel && me != Some(*id))
            .map(|(id, _)| id.clone())
            .collect();
        self.prev_channel_members = Some((channel.clone(), members));
    }

    pub(crate) fn clear_session_state(&mut self) {
        self.core.directory = Arc::new(Directory::default());
        self.core.call = CallState::default();
        self.core.video.clear();
        self.core.speaking.clear();
        self.core.local_sound = false;
        self.core.local_talking = false;
        self.core.quality = None;
        self.core.encryption = Encryption::default();
        self.core.rings = Rings::default();
        self.core.share = ShareState::Off;
        self.core.camera = ShareState::Off;
        self.core.tile_stats.clear();
        self.core.avatars.clear();
        self.host.video.sizes.clear();

        self.ui.selected_tile = None;
        self.ui.open_menu = None;
        self.ui.confirm = None;
        self.ui.share_picker = None;
        self.ui.hide_incoming_overlay = false;
        self.ui.channel_errors.clear();
        self.ui.missed_calls.clear();
        self.ui.ptt_active = false;
        self.ui.call_joined_at = None;
        self.ui.loading_since.clear();
        self.ui.self_preview_enabled.clear();
        self.ui.collapsed_channels.clear();
        self.ui.stage_only = false;
        self.ui.theatre = false;
        self.ui.popped_out = false;
        self.ui.zoomed = None;
        self.ui.tab_drag = None;

        self.key_tracker.reset_ptt();
        self.last_view_roles.clear();
        self.stream_baseline_until = None;
        self.last_muted_warning_at = None;
        self.prev_channel_members = None;
        self.last_shown_call_secs = None;
        self.last_shown_ring_secs.clear();
        self.last_ended_marker = None;
        self.loading_notified.clear();
    }
}
