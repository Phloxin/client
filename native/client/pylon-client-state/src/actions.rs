use std::sync::Arc;
use std::time::Instant;

use pylon_call_api::{
    AccountState, CallPhase, ChannelId, ChannelKind, ClientCommand, ClientId, Cue,
    InterfaceSettings, KeyAction, KeyCombo, Optimize, ShareSound, ShareState, TileKey, WatchState,
};

use crate::activities::HostWindow;
use crate::chat::layout::{AppShortcut, GroupTab};
use crate::chat_state::LandOn;
use crate::profile::{JOIN_WATCH_WAIT, PendingWatch};
use crate::{
    Action, Changed, ClientModel, ConfirmAction, MigrationAction, MoveTargetKind, OpenMenu, Page,
    STAGE_CHROME_DURATION, SettingsTab, SharePickerState, SharePickerTab, UpdateStatus,
    UpdaterAction, call, desktop::DesktopRequest, keys, stream_view,
};

impl ClientModel {
    pub(crate) fn dispatch_action(
        &mut self,
        action: Action,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        match action {
            Action::SignIn {
                server,
                user,
                password,
            } => {
                if !server.trim().is_empty()
                    && !user.trim().is_empty()
                    && !password.expose().is_empty()
                    && matches!(self.core.account, AccountState::SignedOut(_))
                {
                    self.chat.signing_in = Some(user.clone());
                    commands.push(ClientCommand::SignIn {
                        server,
                        user,
                        password,
                    });
                    changed.insert(Changed::SIGN_IN);
                }
            }
            Action::RequestSignOut => {
                if self.in_call() {
                    self.ui.confirm = Some(call::confirm_dialog_for_sign_out());
                    self.ui.open_menu = None;
                    changed.insert(Changed::OVERLAY);
                } else if !matches!(self.core.account, AccountState::SignedOut(_)) {
                    // A running round is deliberately not asked about: the user chose to leave it all.
                    self.ui.open_menu = None;
                    commands.push(ClientCommand::SignOut);
                    changed.insert(Changed::OVERLAY);
                }
            }
            Action::Quit => {
                if !self.ui.quitting {
                    // A running round is deliberately not asked about: the user chose to leave the
                    // whole program.
                    self.ui.quitting = true;
                    self.keep_unsent(now);
                    self.flush_files(now);
                    self.end_activities();
                    for effect in self.chat.desktop.close_all() {
                        self.chat.request_desktop(effect.into());
                    }
                    commands.push(ClientCommand::Shutdown);
                    changed.insert(Changed::DOCK | Changed::BANNER);
                }
            }
            Action::SelectSidebarTab(tab) => {
                if self.ui.sidebar_tab != tab {
                    self.ui.sidebar_tab = tab;
                    changed.insert(Changed::SIDEBAR);
                }
            }
            Action::SetPeopleSearch(query) => {
                if self.ui.people_search != query {
                    self.ui.people_search = query;
                    changed.insert(Changed::SIDEBAR);
                }
            }
            Action::SelectDm(ch) => {
                self.leave_settings_if_open(changed, commands);
                self.show_chat(ch.clone(), false);
                self.ui.missed_calls.remove(&ch);
                changed.insert(Changed::CALL_BAR | Changed::STAGE | Changed::SIDEBAR);
            }
            Action::SelectStage => {
                self.leave_settings_if_open(changed, commands);
                self.show_streams();
            }
            Action::ToggleChannelCollapsed(ch) => {
                if !self.ui.collapsed_channels.remove(&ch) {
                    self.ui.collapsed_channels.insert(ch);
                }
                changed.insert(Changed::SIDEBAR);
            }
            Action::OpenSettings(tab) => {
                if self.ui.page != Page::Settings {
                    self.ui.page = Page::Settings;
                    if self.ui.open_menu.take().is_some() {
                        changed.insert(Changed::OVERLAY);
                    }
                    changed.insert(Changed::SETTINGS | Changed::STAGE | Changed::DOCK);
                }
                if self.ui.settings_tab != tab {
                    self.ui.settings_tab = tab;
                    changed.insert(Changed::SETTINGS);
                }
                self.sync_settings_audio_probes(changed, commands);
            }
            Action::SelectSettingsTab(tab) => {
                if self.ui.settings_tab != tab {
                    self.ui.settings_tab = tab;
                    self.ui.capturing_key = None;
                    self.ui.capturing_shortcut = None;
                    changed.insert(Changed::SETTINGS);
                    self.sync_settings_audio_probes(changed, commands);
                }
            }
            Action::CloseSettings => {
                self.leave_settings_if_open(changed, commands);
            }
            Action::JoinChannel(target) => {
                self.request_join_channel(target.clone(), false, changed, commands);
                self.keep_direct_tab(&target, commands);
            }
            Action::CallUser(target_client) => {
                self.request_call_user(target_client, changed, commands);
            }
            Action::JoinAndWatch { channel, client } => {
                self.request_join_and_watch(channel, client, false, now, changed, commands);
            }
            Action::LeaveCall => {
                if self.can_leave_call() {
                    if self.ui.ptt_active {
                        self.ui.ptt_active = false;
                        self.key_tracker.reset_ptt();
                        commands.push(ClientCommand::SetPttActive(false));
                    }
                    self.close_share_picker_if_open(changed, commands);
                    commands.push(ClientCommand::Leave);
                    changed.insert(Changed::DOCK | Changed::CALL_BAR);
                }
            }
            Action::Ring { channel, clients } => {
                if !clients.is_empty() && self.is_connected_to(&channel) && self.is_link_connected()
                {
                    commands.push(ClientCommand::Ring { channel, clients });
                    changed.insert(Changed::CALL_BAR);
                }
            }
            Action::AnswerRing(channel) => {
                self.ui.confirm = None;
                self.leave_settings_if_open(changed, commands);
                self.show_chat(channel.clone(), false);
                self.answer_missed_call(&channel, changed);
                self.request_join_channel(channel, true, changed, commands);
                changed.insert(Changed::OVERLAY | Changed::CALL_BAR | Changed::STAGE);
            }
            Action::DeclineRing(channel) => {
                if self.is_link_connected()
                    && self
                        .core
                        .rings
                        .incoming
                        .iter()
                        .any(|r| r.channel == channel)
                {
                    self.core.rings.incoming.retain(|r| r.channel != channel);
                    self.ring_ended(&channel);
                    commands.push(ClientCommand::DeclineRing(channel));
                    changed.insert(Changed::OVERLAY | Changed::SIDEBAR);
                }
            }
            Action::HideIncomingOverlay => {
                if !self.core.rings.incoming.is_empty() && !self.ui.hide_incoming_overlay {
                    self.ui.hide_incoming_overlay = true;
                    changed.insert(Changed::OVERLAY);
                }
            }
            Action::ToggleMute => {
                self.set_muted(!self.core.call.muted, changed, commands);
            }
            Action::SetMuted(muted) => {
                self.set_muted(muted, changed, commands);
            }
            Action::ToggleDeafen => {
                self.set_deafened(!self.core.call.deafened, changed, commands);
            }
            Action::SetDeafened(deafened) => {
                self.set_deafened(deafened, changed, commands);
            }
            Action::SetPeerAudio { client, mut level } => {
                level.clamp();
                commands.push(ClientCommand::SetPeerAudio { client, level });
            }
            Action::SetStreamAudio { client, mut level } => {
                level.clamp();
                commands.push(ClientCommand::SetStreamAudio { client, level });
            }
            Action::ClickTile(tile) => {
                self.on_click_tile(tile, now, changed, commands);
            }
            Action::DoubleClickTile(tile) => {
                if self.all_tiles().contains(&tile) {
                    self.ensure_tile_watched(&tile, now, changed, commands);
                    self.ui.selected_tile = Some(tile);
                    if !self.ui.popped_out {
                        self.toggle_stage_only(changed);
                    }
                    changed.insert(Changed::STAGE);
                }
            }
            Action::WatchTile { tile, on } => {
                if self.in_call() {
                    if self.is_self_tile(&tile) {
                        self.ui.self_preview_enabled.insert(tile.source, on);
                    } else if on {
                        self.ui.loading_since.entry(tile.clone()).or_insert(now);
                        self.loading_notified.remove(&tile);
                    } else {
                        self.ui.loading_since.remove(&tile);
                        self.loading_notified.remove(&tile);
                    }
                    commands.push(ClientCommand::Watch { tile, on });
                    changed.insert(Changed::STAGE);
                }
            }
            Action::FocusTile(tile) => {
                if self.all_tiles().contains(&tile) && self.ui.selected_tile.as_ref() != Some(&tile)
                {
                    self.ui.selected_tile = Some(tile);
                    changed.insert(Changed::STAGE);
                }
            }
            Action::UnfocusTile => {
                let focus = self.focus_resolution();
                if focus.can_unfocus {
                    self.ui.selected_tile = None;
                    changed.insert(Changed::STAGE);
                }
            }
            Action::FocusClientStream(client) => {
                if let Some(tile) = stream_view::preferred_tile_of(&self.all_tiles(), &client) {
                    self.focus_stream(tile, now, changed, commands);
                }
            }
            Action::ToggleStripCollapsed => {
                self.ui.strip_collapsed = !self.ui.strip_collapsed;
                changed.insert(Changed::STAGE);
            }
            Action::StagePointerMoved => {
                let was_hidden = !self.ui.stage_chrome_visible;
                self.ui.stage_chrome_visible = true;
                self.ui.stage_chrome_hide_at = Some(now + STAGE_CHROME_DURATION);
                if was_hidden {
                    changed.insert(Changed::STAGE);
                }
            }
            Action::SetStageControlFocused(focused) => {
                if self.ui.stage_control_focused != focused {
                    self.ui.stage_control_focused = focused;
                    if focused {
                        self.ui.stage_chrome_visible = true;
                        changed.insert(Changed::STAGE);
                    } else if self.ui.stage_chrome_visible {
                        self.ui.stage_chrome_hide_at = Some(now + STAGE_CHROME_DURATION);
                    }
                }
            }
            Action::ToggleFullscreen => {
                if !self.ui.popped_out {
                    self.toggle_stage_only(changed);
                    changed.insert(Changed::STAGE);
                }
            }
            Action::ToggleTheatre => {
                if !self.ui.popped_out {
                    self.toggle_theatre(changed);
                }
            }
            Action::PopOutStage => {
                if self.in_call() && !self.ui.popped_out {
                    self.ui.popped_out = true;
                    self.leave_stage_only(changed);
                    self.leave_theatre(changed);
                    changed.insert(Changed::STAGE | Changed::TABS | Changed::CALL_BAR);
                }
            }
            Action::DockStage => {
                if self.ui.popped_out {
                    self.ui.popped_out = false;
                    changed.insert(Changed::STAGE | Changed::TABS | Changed::CALL_BAR);
                }
            }
            Action::FocusPopOut => {}
            Action::ZoomStream { closer, at } => {
                self.zoom_stream(|zoom| zoom.stepped(closer, at), changed);
            }
            Action::MoveZoom { to } => {
                self.zoom_stream(|zoom| zoom.moved_to(to.0, to.1), changed);
            }
            Action::ToggleWindowFullscreen => {
                if self.uncover_window(HostWindow::Main) {
                    self.ui.want_fullscreen = false;
                } else if self.ui.stage_only {
                    // The stage alone has no window of its own to stay in.
                    self.ui.stage_only = false;
                    self.ui.want_fullscreen = false;
                    changed.insert(Changed::TABS);
                } else {
                    self.ui.want_fullscreen = !self.host.window.fullscreen;
                }
                changed.insert(Changed::STAGE);
            }
            Action::ToggleShare => {
                if self.is_connected_call() {
                    match &self.core.share {
                        ShareState::Off => {
                            self.open_share_picker(false, changed, commands);
                        }
                        ShareState::Live { .. } => {
                            commands.push(ClientCommand::StopShare);
                        }
                        ShareState::Starting => {}
                    }
                }
            }
            Action::OpenSharePicker { replacing } => {
                if self.is_connected_call() {
                    self.open_share_picker(replacing, changed, commands);
                }
            }
            Action::CloseSharePicker => {
                self.close_share_picker_if_open(changed, commands);
            }
            Action::SelectSharePickerTab(tab) => {
                if let Some(picker) = &mut self.ui.share_picker
                    && picker.tab != tab
                {
                    picker.tab = tab;
                    changed.insert(Changed::OVERLAY);
                }
            }
            Action::StartShare(req) => {
                if self.is_connected_call() {
                    self.close_share_picker_if_open(changed, commands);
                    let mut video_settings = self.core.settings.video.clone();
                    video_settings.share_fps = req.options.fps;
                    video_settings.share_height = req.options.height;
                    video_settings.share_prefer_motion = req.options.optimize == Optimize::Motion;
                    video_settings.share_codec = req.options.codec;
                    video_settings.share_sound = req.options.sound != ShareSound::Off;
                    if video_settings != self.core.settings.video {
                        commands.push(ClientCommand::SetVideo(video_settings));
                    }
                    commands.push(ClientCommand::StartShare(req));
                    changed.insert(Changed::DOCK | Changed::OVERLAY);
                }
            }
            Action::RetuneShare(options) => {
                if self.is_connected_call() && matches!(self.core.share, ShareState::Live { .. }) {
                    commands.push(ClientCommand::RetuneShare(options));
                }
            }
            Action::PauseShare(paused) => {
                if self.is_connected_call() && matches!(self.core.share, ShareState::Live { .. }) {
                    commands.push(ClientCommand::PauseShare(paused));
                }
            }
            Action::StopShare => {
                if self.in_call() && !matches!(self.core.share, ShareState::Off) {
                    commands.push(ClientCommand::StopShare);
                }
            }
            Action::ToggleCamera => {
                if self.is_connected_call() {
                    match &self.core.camera {
                        ShareState::Off => commands.push(ClientCommand::StartCamera),
                        ShareState::Live { .. } => commands.push(ClientCommand::StopCamera),
                        ShareState::Starting => {}
                    }
                }
            }
            Action::StartCamera => {
                if self.is_connected_call() && matches!(self.core.camera, ShareState::Off) {
                    commands.push(ClientCommand::StartCamera);
                }
            }
            Action::PauseCamera(paused) => {
                if self.is_connected_call() && matches!(self.core.camera, ShareState::Live { .. }) {
                    commands.push(ClientCommand::PauseCamera(paused));
                }
            }
            Action::StopCamera => {
                if self.in_call() && !matches!(self.core.camera, ShareState::Off) {
                    commands.push(ClientCommand::StopCamera);
                }
            }
            Action::SetAudio(mut audio) => {
                audio.clamp();
                let current = &self.core.settings.audio;
                let capture_changed = audio.input_device != current.input_device
                    || audio.gate != current.gate
                    || audio.profile != current.profile
                    || audio.echo_cancellation != current.echo_cancellation
                    || audio.noise_suppression != current.noise_suppression
                    || audio.gain_control != current.gain_control
                    || audio.echo_reference != current.echo_reference;
                if self.ui.mic_test_active && capture_changed {
                    self.ui.mic_test_active = false;
                    commands.push(ClientCommand::SetMicTest(false));
                    changed.insert(Changed::SETTINGS);
                }
                if audio.input_mode != current.input_mode {
                    self.reset_ptt_if_active(changed, commands);
                }
                commands.push(ClientCommand::SetAudio(audio));
            }
            Action::SetVideo(video) => {
                commands.push(ClientCommand::SetVideo(video));
            }
            Action::SetKeys(keys) => {
                if keys.talk != self.core.settings.keys.talk {
                    self.reset_ptt_if_active(changed, commands);
                }
                commands.push(ClientCommand::SetKeys(keys));
            }
            Action::SetSounds(mut sounds) => {
                sounds.clamp();
                commands.push(ClientCommand::SetSounds(sounds));
            }
            Action::SetInterface(iface) => self.set_interface(iface, changed, commands),
            Action::SetChat(chat) => commands.push(ClientCommand::SetChat(chat)),
            Action::SetMotion(motion) => commands.push(ClientCommand::SetMotion(motion)),
            Action::SetAppearance(mut appearance) => {
                appearance.clamp();
                commands.push(ClientCommand::SetAppearance(appearance));
            }
            Action::SetPlayer(mut player) => {
                player.clamp();
                commands.push(ClientCommand::SetPlayer(player));
            }
            Action::Admin(action) => self.act_on_admin(action, now),
            Action::Poll(action) => self.act_on_poll(action, now),
            Action::Activity(action) => self.act_on_activities(action),
            Action::Debug(action) => self.act_on_debug(action, now),
            Action::Migration(action) => match action {
                MigrationAction::DismissDeviceResetNotice => {
                    if self.host.migration.device_reset_notice {
                        self.host.migration.device_reset_notice = false;
                        changed.insert(Changed::SETTINGS | Changed::BANNER | Changed::SIGN_IN);
                        self.chat
                            .request_desktop(DesktopRequest::DismissMigrationDeviceResetNotice);
                    }
                }
                MigrationAction::DismissServersDecryptFailedNotice => {
                    if self.host.migration.servers_decrypt_failed_notice {
                        self.host.migration.servers_decrypt_failed_notice = false;
                        changed.insert(Changed::SETTINGS | Changed::BANNER | Changed::SIGN_IN);
                        self.chat.request_desktop(
                            DesktopRequest::DismissMigrationServersDecryptFailedNotice,
                        );
                    }
                }
                MigrationAction::DeleteOldElectronData => {
                    if self.host.migration.can_delete_old_electron_data {
                        self.chat
                            .request_desktop(DesktopRequest::DeleteOldElectronData);
                    }
                }
            },
            Action::Updater(action) => match action {
                UpdaterAction::CheckForUpdates => {
                    if !matches!(
                        self.host.updater.status,
                        UpdateStatus::Checking | UpdateStatus::Downloading { .. }
                    ) {
                        self.chat.request_desktop(DesktopRequest::CheckForUpdates);
                    }
                }
                UpdaterAction::DownloadUpdate => {
                    if matches!(
                        self.host.updater.status,
                        UpdateStatus::Available {
                            can_install: true,
                            ..
                        }
                    ) {
                        if self.host.updater.launch_prompt_visible {
                            self.host.updater.launch_prompt_visible = false;
                            changed.insert(Changed::OVERLAY | Changed::SETTINGS);
                        }
                        self.chat.request_desktop(DesktopRequest::DownloadUpdate);
                    }
                }
                UpdaterAction::RestartAndInstall => {
                    if matches!(self.host.updater.status, UpdateStatus::Downloaded { .. }) {
                        if self.host.updater.launch_prompt_visible {
                            self.host.updater.launch_prompt_visible = false;
                            changed.insert(Changed::OVERLAY | Changed::SETTINGS);
                        }
                        self.chat
                            .request_desktop(DesktopRequest::RestartAndInstallUpdate);
                    }
                }
                UpdaterAction::DismissLaunchPrompt { dont_show_again } => {
                    if self.host.updater.launch_prompt_visible {
                        self.host.updater.launch_prompt_visible = false;
                        changed.insert(Changed::OVERLAY | Changed::SETTINGS);
                    }
                    if dont_show_again && self.core.settings.general.check_updates_on_launch {
                        let mut settings = (*self.core.settings).clone();
                        settings.general.check_updates_on_launch = false;
                        let general = settings.general.clone();
                        self.core.settings = Arc::new(settings);
                        commands.push(ClientCommand::SetGeneral(general));
                        changed.insert(Changed::SETTINGS);
                    }
                }
                UpdaterAction::OpenReleaseNotes => {
                    if let Some(url) = self.host.updater.release_notes_url() {
                        self.chat
                            .request_desktop(DesktopRequest::OpenExternalUrl(url.to_owned()));
                    }
                }
                UpdaterAction::DismissApplyErrorBanner => {
                    if self.host.updater.apply_error_banner.take().is_some() {
                        changed.insert(Changed::BANNER | Changed::SETTINGS);
                    }
                }
            },
            Action::SetGeneral(mut general) => {
                general.clamp();
                commands.push(ClientCommand::SetGeneral(general));
            }
            Action::SetNotifications(notifications) => {
                commands.push(ClientCommand::SetNotifications(notifications));
            }
            Action::SetShortcuts(shortcuts) => {
                commands.push(ClientCommand::SetShortcuts(shortcuts));
            }
            Action::SetWindowBounds(bounds) => {
                if self.core.settings.window_bounds != bounds {
                    commands.push(ClientCommand::SetWindowBounds(bounds));
                }
            }
            Action::SetLaunchOnStartup(enabled) => {
                self.chat
                    .request_desktop(DesktopRequest::SetLaunchOnStartup(enabled));
            }
            Action::SetMicTest(on) => {
                if self.ui.page == Page::Settings
                    && self.ui.settings_tab == SettingsTab::Audio
                    && self.ui.mic_test_active != on
                {
                    self.ui.mic_test_active = on;
                    commands.push(ClientCommand::SetMicTest(on));
                    changed.insert(Changed::SETTINGS | Changed::METER);
                }
            }
            Action::ToggleMicTest => {
                if self.ui.page == Page::Settings && self.ui.settings_tab == SettingsTab::Audio {
                    self.ui.mic_test_active = !self.ui.mic_test_active;
                    commands.push(ClientCommand::SetMicTest(self.ui.mic_test_active));
                    changed.insert(Changed::SETTINGS | Changed::METER);
                }
            }
            Action::PreviewCue(cue) => {
                commands.push(ClientCommand::PlayCue(cue));
            }
            Action::ToggleCallBarExpanded => {
                let mut settings = (*self.core.settings).clone();
                settings.interface.call_bar_expanded = !settings.interface.call_bar_expanded;
                settings.interface.clamp();
                let iface = settings.interface.clone();
                self.core.settings = Arc::new(settings);
                changed.insert(Changed::CALL_BAR | Changed::SETTINGS);
                commands.push(ClientCommand::SetInterface(iface));
            }
            Action::KeyPressed { action, source } => {
                let effect = self.key_tracker.press(
                    action,
                    source,
                    self.core.settings.audio.input_mode,
                    self.in_call(),
                    self.ui.ptt_active,
                    now,
                );
                self.apply_key_effect(effect, changed, commands);
            }
            Action::KeyReleased { action, source } => {
                let effect = self.key_tracker.release(
                    action,
                    source,
                    self.core.settings.audio.input_mode,
                    self.in_call(),
                    self.ui.ptt_active,
                );
                self.apply_key_effect(effect, changed, commands);
            }
            Action::StartKeyCapture(action) => {
                if self.ui.capturing_key == Some(action) {
                    self.ui.capturing_key = None;
                } else {
                    self.ui.capturing_key = Some(action);
                    self.ui.capturing_shortcut = None;
                }
                changed.insert(Changed::SETTINGS);
            }
            Action::CancelKeyCapture => {
                let shortcut = self.ui.capturing_shortcut.take().is_some();
                if self.ui.capturing_key.take().is_some() || shortcut {
                    changed.insert(Changed::SETTINGS);
                }
            }
            Action::StartShortcutCapture(shortcut) => {
                self.ui.capturing_key = None;
                self.ui.capturing_shortcut =
                    (self.ui.capturing_shortcut != Some(shortcut)).then_some(shortcut);
                changed.insert(Changed::SETTINGS);
            }
            Action::ClearShortcut(shortcut) => {
                self.ui.capturing_shortcut = None;
                self.set_shortcut(shortcut, None, commands);
                changed.insert(Changed::SETTINGS);
            }
            Action::KeyCaptured(combo) => {
                if let Some(shortcut) = self.ui.capturing_shortcut.take() {
                    self.set_shortcut(shortcut, Some(combo), commands);
                    changed.insert(Changed::SETTINGS);
                } else if let Some(action) = self.ui.capturing_key.take() {
                    let mut keys = self.core.settings.keys.clone();
                    match action {
                        KeyAction::Mute => keys.mute = Some(combo),
                        KeyAction::Deafen => keys.deafen = Some(combo),
                        KeyAction::Talk => {
                            keys.talk = Some(combo);
                            self.reset_ptt_if_active(changed, commands);
                        }
                    }
                    commands.push(ClientCommand::SetKeys(keys));
                    changed.insert(Changed::SETTINGS);
                }
            }
            Action::ClearKey(action) => {
                let mut keys = self.core.settings.keys.clone();
                let had_key = match action {
                    KeyAction::Mute => keys.mute.take().is_some(),
                    KeyAction::Deafen => keys.deafen.take().is_some(),
                    KeyAction::Talk => {
                        let had = keys.talk.take().is_some();
                        if had {
                            self.reset_ptt_if_active(changed, commands);
                        }
                        had
                    }
                };
                if self.ui.capturing_key == Some(action) {
                    self.ui.capturing_key = None;
                    changed.insert(Changed::SETTINGS);
                }
                if had_key {
                    commands.push(ClientCommand::SetKeys(keys));
                    changed.insert(Changed::SETTINGS);
                }
            }
            Action::RetryKey(_action) => {
                commands.push(ClientCommand::SetKeys(self.core.settings.keys.clone()));
                changed.insert(Changed::SETTINGS);
            }
            Action::OpenMenu(menu) => {
                if matches!(menu, OpenMenu::Attach(_)) {
                    self.ask_missing_catalogue();
                }
                if self.ui.open_menu.as_ref() != Some(&menu) {
                    self.ui.open_menu = Some(menu);
                    changed.insert(Changed::OVERLAY);
                }
            }
            Action::CloseMenu => {
                if self.ui.open_menu.take().is_some() {
                    if self.ui.stage_chrome_visible {
                        self.ui.stage_chrome_hide_at = Some(now + STAGE_CHROME_DURATION);
                    }
                    changed.insert(Changed::OVERLAY);
                }
            }
            Action::SetTooltip(tooltip) => {
                if self.ui.active_tooltip != tooltip {
                    self.ui.active_tooltip = tooltip;
                    changed.insert(Changed::OVERLAY);
                }
            }
            Action::ConfirmDialog => {
                if let Some(dialog) = self.ui.confirm.take() {
                    changed.insert(Changed::OVERLAY);
                    match dialog.action {
                        ConfirmAction::Join(ch) => {
                            self.request_join_channel(ch.clone(), true, changed, commands);
                            self.keep_direct_tab(&ch, commands);
                        }
                        ConfirmAction::CallUser(client) => {
                            if self.is_link_connected() {
                                self.call_new_direct(client, commands);
                            }
                        }
                        ConfirmAction::SignOut => {
                            if !matches!(self.core.account, AccountState::SignedOut(_)) {
                                commands.push(ClientCommand::SignOut);
                            }
                        }
                        ConfirmAction::JoinAndWatch(channel, client) => {
                            self.request_join_and_watch(
                                channel, client, true, now, changed, commands,
                            );
                        }
                        ConfirmAction::DeleteMessage { channel, message } => {
                            self.delete_message(channel, message);
                        }
                        ConfirmAction::DeleteFile { channel, file } => {
                            self.delete_file(channel, file);
                        }
                        ConfirmAction::ClosePoll { channel, message } => {
                            self.close_poll(channel, message);
                        }
                        ConfirmAction::RemovePollOption {
                            channel,
                            message,
                            answer,
                        } => self.remove_poll_option(channel, message, answer),
                        ConfirmAction::EndActivity(room) => self.end_room(room),
                        ConfirmAction::LeaveRound(close) => self.close_tabs_now(close),
                    }
                }
            }
            Action::CancelDialog => {
                if self.ui.confirm.take().is_some() {
                    changed.insert(Changed::OVERLAY);
                }
            }
            Action::DismissNotice(id) => {
                let before = self.ui.notices.len();
                self.ui.notices.retain(|n| n.id != id);
                if self.ui.notices.len() != before {
                    changed.insert(Changed::OVERLAY);
                }
            }
            Action::RetryVideo => {
                commands.push(ClientCommand::RestartVideo);
            }
            Action::Escape => {
                self.escape_layers(now);
            }

            Action::Tabs(action) => self.act_on_tabs(action, now),
            Action::Chat(action) => self.act_on_chat(action, now),
            Action::OpenDirect(client) => self.open_direct(client),
            Action::Files(action) => self.act_on_files(action, now),
            Action::Me(action) => self.act_on_me(action, now),
            Action::Servers(action) => self.act_on_servers(action, now),
            Action::Desk(action) => self.act_on_desk(action, now),
        }
    }

    /// The mark of a missed call goes from its row.
    fn answer_missed_call(&mut self, channel: &ChannelId, changed: &mut Changed) {
        if self.ui.missed_calls.remove(channel).is_some() {
            changed.insert(Changed::SIDEBAR);
        }
    }

    /// A DM's call that was just started or joined from its preview tab pins the tab.
    fn keep_direct_tab(&mut self, channel: &ChannelId, commands: &[ClientCommand]) {
        let joining = matches!(commands.last(), Some(ClientCommand::Join(to)) if to == channel);
        if joining
            && self.is_dm_channel(channel)
            && let Some(tab) = self.front_chat_tab(channel)
        {
            let pinned = self.chat.layout.pin(tab);
            self.chat.tabs(pinned);
        }
    }

    /// Watches a stream and focuses it, with the stage brought to the front.
    pub(crate) fn focus_stream(
        &mut self,
        tile: TileKey,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        self.leave_settings_if_open(changed, commands);
        self.show_streams();
        self.ensure_tile_watched(&tile, now, changed, commands);
        self.ui.selected_tile = Some(tile);
        changed.insert(Changed::STAGE | Changed::CALL_BAR);
    }

    /// Calls somebody with whom there is no DM yet; its chat comes to the front with the call.
    fn call_new_direct(&mut self, client: ClientId, commands: &mut Vec<ClientCommand>) {
        self.chat.land_on = Some(LandOn {
            tab: GroupTab::Chat,
            channel: None,
            from: self.active_channel().cloned(),
        });
        commands.push(ClientCommand::CallUser(client));
    }

    fn request_join_and_watch(
        &mut self,
        channel: ChannelId,
        client: ClientId,
        skip_confirm: bool,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.active_channel() == Some(&channel) {
            if let Some(tile) = stream_view::preferred_tile_of(&self.all_tiles(), &client) {
                self.focus_stream(tile, now, changed, commands);
            }
            return;
        }
        let before = commands.len();
        self.request_join_channel(channel.clone(), skip_confirm, changed, commands);
        if commands.len() > before {
            self.chat.watch = Some(PendingWatch {
                channel: channel.clone(),
                client,
                until: now + JOIN_WATCH_WAIT,
                joining: false,
            });
            self.chat.land_on = Some(LandOn {
                tab: GroupTab::Streams,
                channel: Some(channel),
                from: None,
            });
        } else if let Some(dialog) = &mut self.ui.confirm
            && dialog.action == ConfirmAction::Join(channel.clone())
        {
            dialog.action = ConfirmAction::JoinAndWatch(channel, client);
        }
    }

    pub(crate) fn set_interface(
        &mut self,
        mut iface: InterfaceSettings,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        iface.clamp();
        let mut settings = (*self.core.settings).clone();
        if settings.interface.sidebar_width != iface.sidebar_width {
            changed.insert(Changed::SIDEBAR);
        }
        if settings.interface.call_bar_expanded != iface.call_bar_expanded {
            changed.insert(Changed::CALL_BAR);
        }
        if settings.interface != iface {
            settings.interface = iface.clone();
            self.core.settings = Arc::new(settings);
            changed.insert(Changed::SETTINGS);
        }
        commands.push(ClientCommand::SetInterface(iface));
    }

    /// Keeps on disk whom we are signed in as, or that we are not: a session resumed after a crash
    /// comes with nothing but its token.
    pub(crate) fn keep_account(
        &mut self,
        server: &str,
        user: &str,
        commands: &mut Vec<ClientCommand>,
    ) {
        let held = &self.core.settings.interface;
        if held.server == server && held.user == user {
            return;
        }
        let iface = InterfaceSettings {
            server: server.to_owned(),
            user: user.to_owned(),
            // That was the other account's.
            away_for_idle: false,
            ..held.clone()
        };
        // Both callers have everything drawn anew.
        self.set_interface(iface, &mut Changed::default(), commands);
    }

    fn set_shortcut(
        &mut self,
        shortcut: AppShortcut,
        combo: Option<KeyCombo>,
        commands: &mut Vec<ClientCommand>,
    ) {
        let mut shortcuts = self.core.settings.shortcuts.clone();
        let slot = match shortcut {
            AppShortcut::NextTab => &mut shortcuts.next_tab,
            AppShortcut::PreviousTab => &mut shortcuts.previous_tab,
            AppShortcut::CloseTab => &mut shortcuts.close_tab,
            AppShortcut::ReopenTab => &mut shortcuts.reopen_tab,
            AppShortcut::Tab(index) => match shortcuts.tabs.get_mut(index) {
                Some(slot) => slot,
                None => return,
            },
            AppShortcut::LastTab => &mut shortcuts.last_tab,
        };
        if *slot != combo {
            *slot = combo;
            commands.push(ClientCommand::SetShortcuts(Box::new(shortcuts)));
        }
    }

    pub(crate) fn set_muted(
        &mut self,
        muted: bool,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.core.call.muted == muted {
            return;
        }
        // Optimistic update, corrected by the next Call slice.
        self.core.call.muted = muted;
        if muted {
            self.last_muted_warning_at = None;
        }
        commands.push(ClientCommand::SetMuted(muted));
        let cue = if muted {
            Cue::MicMuted
        } else {
            Cue::MicUnmuted
        };
        self.emit_cue(cue, commands);
        changed.insert(Changed::DOCK | Changed::SIDEBAR | Changed::CALL_BAR);
    }

    pub(crate) fn set_deafened(
        &mut self,
        deafened: bool,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.core.call.deafened == deafened {
            return;
        }
        // Optimistic update, corrected by the next Call slice.
        self.core.call.deafened = deafened;
        commands.push(ClientCommand::SetDeafened(deafened));
        let cue = if deafened {
            Cue::SoundMuted
        } else {
            Cue::SoundUnmuted
        };
        self.emit_cue(cue, commands);
        changed.insert(Changed::DOCK | Changed::SIDEBAR | Changed::CALL_BAR);
    }

    pub(crate) fn apply_key_effect(
        &mut self,
        effect: keys::KeyEffect,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        match effect {
            keys::KeyEffect::None => {}
            keys::KeyEffect::ToggleMute => {
                self.set_muted(!self.core.call.muted, changed, commands);
            }
            keys::KeyEffect::ToggleDeafen => {
                self.set_deafened(!self.core.call.deafened, changed, commands);
            }
            keys::KeyEffect::SetPtt(active) => {
                self.ui.ptt_active = active;
                if self.in_call() {
                    commands.push(ClientCommand::SetPttActive(active));
                }
                changed.insert(Changed::DOCK);
            }
        }
    }

    pub(crate) fn reset_ptt_if_active(
        &mut self,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        self.key_tracker.reset_ptt();
        if self.ui.ptt_active {
            self.ui.ptt_active = false;
            if self.in_call() {
                commands.push(ClientCommand::SetPttActive(false));
            }
            changed.insert(Changed::DOCK);
        }
    }

    pub(crate) fn request_join_channel(
        &mut self,
        target: ChannelId,
        skip_confirm: bool,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if !self.is_link_connected() {
            return;
        }
        // Joining the channel we are already in, joining, or switching to is a no-op.
        let already_target = match &self.core.call.phase {
            CallPhase::Joining { channel }
            | CallPhase::Connected { channel }
            | CallPhase::Reconnecting { channel } => channel == &target,
            CallPhase::Switching { to, .. } => to == &target,
            CallPhase::None | CallPhase::Leaving { .. } => false,
        };
        if already_target {
            return;
        }

        let target_is_dm = self.is_dm_channel(&target);
        if !skip_confirm && let Some(current_ch) = self.active_channel().cloned() {
            let current_is_dm = self.is_dm_channel(&current_ch);
            if call::needs_leave_confirm(&self.core.call.phase, current_is_dm, target_is_dm) {
                let leaving_name =
                    call::channel_display_name(&current_ch, self.self_id(), &self.core.directory);
                let target_name =
                    call::channel_display_name(&target, self.self_id(), &self.core.directory);
                let target_kind = if !target_is_dm {
                    MoveTargetKind::Channel
                } else if self
                    .core
                    .directory
                    .voice
                    .values()
                    .any(|v| v.channel == target)
                {
                    MoveTargetKind::RunningCall
                } else {
                    MoveTargetKind::NewCall
                };
                self.ui.confirm = Some(call::confirm_dialog_for_move(
                    &leaving_name,
                    current_is_dm,
                    &target_name,
                    target_kind,
                    ConfirmAction::Join(target),
                ));
                changed.insert(Changed::OVERLAY);
                return;
            }
        }

        commands.push(ClientCommand::Join(target));
        changed.insert(Changed::SIDEBAR | Changed::CALL_BAR);
    }

    pub(crate) fn request_call_user(
        &mut self,
        target_client: ClientId,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if !self.is_link_connected() || self.self_id() == Some(&target_client) {
            return;
        }

        // If a 1:1 DM channel with this user already exists, open it and join via channel path.
        let existing_dm_id = self
            .core
            .directory
            .channels
            .iter()
            .find(|c| {
                c.kind == ChannelKind::Direct && {
                    let others = call::dm_others(c, self.self_id());
                    others.len() == 1 && others[0] == &target_client
                }
            })
            .map(|c| c.id.clone());

        if let Some(dm_id) = existing_dm_id {
            self.leave_settings_if_open(changed, commands);
            self.show_chat(dm_id.clone(), true);
            self.answer_missed_call(&dm_id, changed);
            self.request_join_channel(dm_id, false, changed, commands);
            return;
        }

        if let Some(current_ch) = self.active_channel().cloned() {
            let current_is_dm = self.is_dm_channel(&current_ch);
            if call::needs_leave_confirm(&self.core.call.phase, current_is_dm, true) {
                let leaving_name =
                    call::channel_display_name(&current_ch, self.self_id(), &self.core.directory);
                let target_name = self
                    .core
                    .directory
                    .clients
                    .get(&target_client)
                    .map(|c| c.name.as_str())
                    .unwrap_or("Unknown");
                self.ui.confirm = Some(call::confirm_dialog_for_move(
                    &leaving_name,
                    current_is_dm,
                    target_name,
                    MoveTargetKind::NewCall,
                    ConfirmAction::CallUser(target_client),
                ));
                changed.insert(Changed::OVERLAY);
                return;
            }
        }

        self.call_new_direct(target_client, commands);
    }

    pub(crate) fn on_click_tile(
        &mut self,
        tile: TileKey,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        let tiles = self.all_tiles();
        if !tiles.contains(&tile) {
            return;
        }
        let watched = self.watched_tiles();
        if !watched.contains(&tile) {
            self.ensure_tile_watched(&tile, now, changed, commands);
            return;
        }

        let focus =
            stream_view::resolve_stream_focus(&tiles, self.ui.selected_tile.as_ref(), &watched);
        if focus.focused.as_ref() == Some(&tile) {
            if focus.can_unfocus {
                self.ui.selected_tile = None;
                changed.insert(Changed::STAGE);
            }
        } else {
            self.ui.selected_tile = Some(tile);
            changed.insert(Changed::STAGE);
        }
    }

    pub(crate) fn ensure_tile_watched(
        &mut self,
        tile: &TileKey,
        now: Instant,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if !self.in_call() {
            return;
        }
        if self.is_self_tile(tile) {
            let enabled = *self
                .ui
                .self_preview_enabled
                .get(&tile.source)
                .unwrap_or(&true);
            if !enabled {
                self.ui.self_preview_enabled.insert(tile.source, true);
                commands.push(ClientCommand::Watch {
                    tile: tile.clone(),
                    on: true,
                });
                changed.insert(Changed::STAGE);
            }
        } else if self
            .core
            .video
            .iter()
            .find(|v| &v.tile == tile)
            .is_some_and(|rv| !matches!(rv.watch, WatchState::Asked | WatchState::Yes))
        {
            self.ui.loading_since.entry(tile.clone()).or_insert(now);
            self.loading_notified.remove(tile);
            commands.push(ClientCommand::Watch {
                tile: tile.clone(),
                on: true,
            });
            changed.insert(Changed::STAGE);
        }
    }

    pub(crate) fn leave_settings_if_open(
        &mut self,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.ui.page != Page::Settings {
            return;
        }
        self.ui.capturing_key = None;
        self.ui.capturing_shortcut = None;
        if self.ui.mic_test_active {
            self.ui.mic_test_active = false;
            commands.push(ClientCommand::SetMicTest(false));
        }
        if self.ui.level_meter_active {
            self.ui.level_meter_active = false;
            commands.push(ClientCommand::SetLevelMeter(false));
        }
        self.ui.page = if matches!(self.core.account, AccountState::Online { .. }) {
            Page::Stage
        } else {
            Page::SignIn
        };
        changed.insert(Changed::SETTINGS | Changed::STAGE | Changed::DOCK | Changed::METER);
    }

    pub(crate) fn sync_settings_audio_probes(
        &mut self,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        let on_audio_tab =
            self.ui.page == Page::Settings && self.ui.settings_tab == SettingsTab::Audio;
        if on_audio_tab {
            if !self.ui.level_meter_active {
                self.ui.level_meter_active = true;
                commands.push(ClientCommand::SetLevelMeter(true));
                changed.insert(Changed::METER);
            }
        } else {
            if self.ui.mic_test_active {
                self.ui.mic_test_active = false;
                commands.push(ClientCommand::SetMicTest(false));
                changed.insert(Changed::SETTINGS | Changed::METER);
            }
            if self.ui.level_meter_active {
                self.ui.level_meter_active = false;
                commands.push(ClientCommand::SetLevelMeter(false));
                changed.insert(Changed::METER);
            }
        }
    }

    pub(crate) fn open_share_picker(
        &mut self,
        replacing: bool,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if self.ui.share_picker.is_some() {
            return;
        }
        self.ui.open_menu = None;
        self.ui.share_picker = Some(SharePickerState {
            replacing,
            tab: SharePickerTab::Screens,
            listed_sources: true,
            listed_sound_apps: true,
        });
        commands.push(ClientCommand::ListShareSources(true));
        commands.push(ClientCommand::ListSoundApps(true));
        changed.insert(Changed::OVERLAY);
    }

    pub(crate) fn close_share_picker_if_open(
        &mut self,
        changed: &mut Changed,
        commands: &mut Vec<ClientCommand>,
    ) {
        if let Some(picker) = self.ui.share_picker.take() {
            if picker.listed_sources {
                commands.push(ClientCommand::ListShareSources(false));
            }
            if picker.listed_sound_apps {
                commands.push(ClientCommand::ListSoundApps(false));
            }
            changed.insert(Changed::OVERLAY);
        }
    }
}
