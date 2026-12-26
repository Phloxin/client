//! What the user does with tabs, chats and what surrounds them.

use std::time::Instant;

use pylon_chat_api::{ChannelId, ChatCommand, ClientId, MessageId};

use crate::action::OpenMenu;
use crate::activities::{HostWindow, TabClose};
use crate::call::{ConfirmAction, ConfirmDialog};
use crate::chat::desk::{
    EditCheck, GateContext, NewFile, SendCheck, TEST_NOTE_MS, click_destination, dm_with,
};
use crate::chat::layout::{
    AppShortcut, Content, EscapeStep, OpenLayers, PaneId, Side, TabId, TabMenuItem, escape_step,
};
use crate::chat::messages::{Edge, JumpMode, newer_message_id};
use crate::desktop::DesktopRequest;
use crate::files::FileEdit;
use crate::servers::ServerAction;
use crate::unanswered::Sending;
use crate::{Action, Changed, ClientModel, Page, STAGE_CHROME_DURATION};

/// Tabs and panes. A tab or pane that is gone by now changes nothing.
#[derive(Debug, Clone, PartialEq)]
pub enum TabAction {
    /// A channel's row, a DM's, an alert: its chat in the active pane's preview tab.
    OpenChat(ChannelId),
    OpenFiles(ChannelId),
    /// Somebody's row, an author's name.
    OpenProfile(ClientId),
    /// The server's name, "Server logs".
    OpenTraffic,
    /// Any page by what it shows: a channel's details, the bans, the server's settings.
    Open(Content),
    Activate(TabId),
    /// A click anywhere in a pane.
    FocusPane(PaneId),
    Pin(TabId),
    Unpin(TabId),
    Close(TabId),
    CloseOthers(TabId),
    CloseToRight(TabId),
    ClosePane(PaneId),
    /// The tab closed last whose subject is still there.
    Reopen,
    Move {
        tab: TabId,
        pane: PaneId,
        index: usize,
    },
    Split {
        tab: TabId,
        side: Side,
    },
    /// The divider: the first pane's share of the canvas.
    SetSplit(f32),
    /// A tab is being dragged, or no longer.
    Drag(Option<TabId>),
    /// What `ClientModel::app_shortcut` named.
    Shortcut(AppShortcut),
    /// An item of a tab's menu.
    Menu {
        tab: TabId,
        item: TabMenuItem,
    },
}

/// A chat's feed and composer.
#[derive(Debug, Clone)]
pub enum ChatAction {
    // The list.
    /// Said on every layout of a chat's list: whether it is at its bottom.
    AtBottom {
        pane: PaneId,
        channel: ChannelId,
        at_bottom: bool,
    },
    /// The divider after this message has been in view.
    DividerSeen {
        channel: ChannelId,
        after: MessageId,
    },
    LoadOlder(ChannelId),
    LoadNewer(ChannelId),
    RetryLoad {
        channel: ChannelId,
        edge: Edge,
    },
    /// "Mark as read".
    MarkRead(ChannelId),
    /// "New messages above": to the divider.
    JumpToUnread(ChannelId),
    /// "Jump to latest".
    JumpToPresent(ChannelId),
    /// To a message, opening its chat if it is not on screen.
    JumpTo {
        channel: ChannelId,
        message: MessageId,
    },
    /// The list has scrolled to a landing.
    Landed {
        channel: ChannelId,
        nonce: u64,
    },

    // Search.
    /// Ctrl+F, in the active pane's chat.
    OpenSearch,
    Search {
        channel: ChannelId,
        query: String,
    },
    /// 1 to the next match, -1 to the one before.
    StepSearch {
        channel: ChannelId,
        delta: isize,
    },
    CloseSearch(ChannelId),

    // Messages.
    Reply {
        channel: ChannelId,
        message: MessageId,
    },
    CancelReply(ChannelId),
    React {
        channel: ChannelId,
        message: MessageId,
        emoji: String,
    },
    /// A reaction is hovered.
    LoadReactors {
        channel: ChannelId,
        message: MessageId,
        emoji: String,
    },
    StartEdit {
        channel: ChannelId,
        message: MessageId,
    },
    /// The up arrow in a composer: edits our last message when the box and its files are empty.
    EditLast {
        channel: ChannelId,
        text: String,
    },
    /// The text of the open editor changed.
    EditTyped {
        channel: ChannelId,
        text: String,
    },
    CancelEdit(ChannelId),
    SaveEdit {
        channel: ChannelId,
        text: String,
    },
    /// Ask whether to delete a message of ours.
    AskDelete {
        channel: ChannelId,
        message: MessageId,
    },

    // The composer.
    /// The user changed the box's text.
    Typed {
        channel: ChannelId,
        text: String,
    },
    Send {
        channel: ChannelId,
        text: String,
    },
    /// Stops a message on its way, by its number in `ChatState::sends`. What it was made of goes
    /// back into its chat's composer.
    CancelSend(u64),
    /// Files picked, dropped or pasted.
    Attach {
        channel: ChannelId,
        files: Vec<NewFile>,
    },
    RemoveFile {
        channel: ChannelId,
        file: u64,
    },
    /// Moves a waiting file to a place in the order.
    MoveFile {
        channel: ChannelId,
        file: u64,
        to: isize,
    },
    /// Opens a waiting file's dialog.
    EditFile {
        channel: ChannelId,
        file: u64,
    },
    /// Saves it; it stays open with the reason when the server would refuse.
    SaveFile {
        name: String,
        description: String,
        public: bool,
    },
    CancelFileEdit,

    /// Poke somebody, with or without a note.
    Poke {
        client: ClientId,
        note: String,
    },
}

/// The bell, the inbox and what comes from outside the window.
#[derive(Debug, Clone)]
pub enum DeskAction {
    ClearBell,
    ClearInbox,
    /// A notice of the bell was clicked.
    OpenNotice(u64),
    /// An alert of the inbox was clicked.
    OpenAlert(u64),
    /// A desktop notification was clicked.
    NotificationClicked {
        key: String,
    },
    /// The desktop took one away, or could not show it.
    NotificationGone {
        key: String,
    },
    /// Settings: "Send test".
    SendTest,
    /// Something the view did itself and wants said: "Link copied".
    Say(String),
    /// The tray's "Open Pylon". Its other entries are `ToggleMute`, `ToggleDeafen` and `Quit`.
    OpenWindow,
    /// The program was started again, with or without an invite link.
    StartedAgain {
        invite: Option<(Option<String>, String)>,
    },
}

impl ClientModel {
    pub(crate) fn act_on_tabs(&mut self, action: TabAction, now: Instant) {
        match action {
            TabAction::OpenChat(channel) => self.show_chat(channel, false),
            TabAction::OpenFiles(channel) => {
                self.uncover_panes();
                self.open_tab(Content::Files(channel), false);
            }
            TabAction::OpenProfile(client) => {
                self.uncover_panes();
                self.open_tab(Content::Profile(client), false);
            }
            // Unpinned it would be the home tab, which goes as soon as the pane holds more.
            TabAction::OpenTraffic => {
                self.uncover_panes();
                self.open_tab(Content::ServerTraffic, true);
            }
            TabAction::Open(Content::Chat(channel)) => self.show_chat(channel, false),
            TabAction::Open(Content::ServerTraffic) => {
                self.act_on_tabs(TabAction::OpenTraffic, now);
            }
            TabAction::Open(Content::Activity(room)) => {
                self.join_room(&room);
            }
            TabAction::Open(content) => {
                self.uncover_panes();
                self.open_tab(content, false);
            }
            TabAction::Menu { tab, item } => match item {
                TabMenuItem::Pin => self.act_on_tabs(TabAction::Pin(tab), now),
                TabMenuItem::Unpin => self.act_on_tabs(TabAction::Unpin(tab), now),
                TabMenuItem::Close => self.act_on_tabs(TabAction::Close(tab), now),
                TabMenuItem::CloseOthers => self.act_on_tabs(TabAction::CloseOthers(tab), now),
                TabMenuItem::CloseToRight => self.act_on_tabs(TabAction::CloseToRight(tab), now),
                TabMenuItem::Reopen => self.act_on_tabs(TabAction::Reopen, now),
                TabMenuItem::SplitRight => self.act_on_tabs(
                    TabAction::Split {
                        tab,
                        side: Side::Right,
                    },
                    now,
                ),
                TabMenuItem::SplitDown => self.act_on_tabs(
                    TabAction::Split {
                        tab,
                        side: Side::Bottom,
                    },
                    now,
                ),
                TabMenuItem::LeaveCall => self.act_here(Action::LeaveCall, now),
            },
            TabAction::Drag(tab) => {
                if self.ui.tab_drag != tab {
                    self.ui.tab_drag = tab;
                    self.chat.mark(Changed::TABS);
                }
            }
            TabAction::Reopen | TabAction::Shortcut(AppShortcut::ReopenTab) => {
                self.with_layout(|layout, exists| layout.reopen(exists));
            }
            TabAction::Shortcut(AppShortcut::CloseTab) => {
                if let Some(tab) = self.chat.layout.active_tab().map(|tab| tab.id) {
                    self.close_tabs(TabClose::Tab(tab));
                }
            }
            TabAction::Shortcut(shortcut) => {
                self.with_layout(|layout, exists| layout.run_shortcut(shortcut, exists));
            }
            TabAction::Activate(tab) => self.with_layout(|layout, _| layout.activate(tab)),
            TabAction::FocusPane(pane) => self.with_layout(|layout, _| layout.focus_pane(pane)),
            TabAction::Pin(tab) => self.with_layout(|layout, _| layout.pin(tab)),
            TabAction::Unpin(tab) => self.with_layout(|layout, _| layout.unpin(tab)),
            TabAction::Close(tab) => self.close_tabs(TabClose::Tab(tab)),
            TabAction::CloseOthers(tab) => self.close_tabs(TabClose::Others(tab)),
            TabAction::CloseToRight(tab) => self.close_tabs(TabClose::ToRight(tab)),
            TabAction::ClosePane(pane) => self.close_tabs(TabClose::Pane(pane)),
            TabAction::Move { tab, pane, index } => {
                self.ui.tab_drag = None;
                self.with_layout(|layout, _| layout.move_tab(tab, pane, index));
            }
            TabAction::Split { tab, side } => {
                self.ui.tab_drag = None;
                self.with_layout(|layout, _| layout.split_with(tab, side));
            }
            TabAction::SetSplit(ratio) => {
                self.with_layout(|layout, _| layout.set_split_ratio(ratio));
            }
        }
    }

    /// Runs an operation on the tabs, with the test for whether a closed tab can come back.
    fn with_layout(
        &mut self,
        change: impl FnOnce(&mut crate::chat::layout::Layout, &dyn Fn(&Content) -> bool) -> bool,
    ) {
        let (directory, hidden) = (&self.core.directory, &self.admin.hidden);
        let exists = |content: &Content| {
            content.subject_exists(
                |id| !hidden.contains(id) && directory.channels.iter().any(|c| &c.id == id),
                |client| directory.clients.contains_key(client),
            )
        };
        let changed = change(&mut self.chat.layout, &exists);
        self.chat.tabs(changed);
    }

    /// Runs one of the call's own actions as part of this one.
    fn act_here(&mut self, action: Action, now: Instant) {
        let (mut changed, mut commands) = (Changed::EMPTY, Vec::new());
        self.dispatch_action(action, now, &mut changed, &mut commands);
        self.chat.mark(changed);
        self.chat.gathered.commands.append(&mut commands);
    }

    pub(crate) fn act_on_chat(&mut self, action: ChatAction, now: Instant) {
        let at = self.unix_now(now);
        match action {
            ChatAction::AtBottom {
                pane,
                channel,
                at_bottom,
            } => {
                // A report of a list that has left the screen says nothing about the one there now.
                let shown = self
                    .chat
                    .layout
                    .pane(pane)
                    .and_then(|pane| self.chat.layout.front_tab(pane))
                    .is_some_and(|tab| tab.content == Content::Chat(channel.clone()));
                if !shown {
                    return;
                }
                if at_bottom {
                    self.chat.bottoms.insert(pane, channel.clone());
                } else {
                    self.chat.bottoms.remove(&pane);
                }
                self.with_messages(now, |m| m.set_at_bottom(pane.0, &channel, at_bottom));
            }
            ChatAction::DividerSeen { channel, after } => {
                self.with_messages(now, |m| m.marker_seen(&channel, &after));
            }
            ChatAction::LoadOlder(channel) => self.with_messages(now, |m| m.load_older(&channel)),
            ChatAction::LoadNewer(channel) => self.with_messages(now, |m| m.load_newer(&channel)),
            ChatAction::RetryLoad { channel, edge } => {
                self.with_messages(now, |m| m.retry(&channel, edge));
            }
            ChatAction::MarkRead(channel) => self.with_messages(now, |m| m.mark_read(&channel)),
            ChatAction::JumpToUnread(channel) => {
                if let Some(divider) = self.chat.messages.divider(&channel) {
                    self.with_messages(now, |m| {
                        m.jump_to(&channel, &divider.after, JumpMode::Unread)
                    });
                }
            }
            ChatAction::JumpToPresent(channel) => {
                self.with_messages(now, |m| m.jump_to_present(&channel));
            }
            ChatAction::JumpTo { channel, message } => {
                // Before the chat is on screen, so that it does not load its newest page first.
                self.with_messages(now, |m| m.jump_to(&channel, &message, JumpMode::Message));
                if self.channel_exists(&channel) {
                    if self.chat.on_screen.contains(&channel) {
                        self.uncover_panes();
                    } else {
                        self.show_chat(channel, false);
                    }
                }
            }
            ChatAction::Landed { channel, nonce } => self.with_messages(now, |m| {
                m.landed(&channel, nonce);
                Default::default()
            }),

            ChatAction::OpenSearch => {
                if let Some(channel) = self.active_chat().cloned()
                    && !self.panes_covered()
                {
                    self.with_messages(now, |m| {
                        m.open_search(&channel);
                        Default::default()
                    });
                }
            }
            ChatAction::Search { channel, query } => self.with_messages(now, |m| {
                m.set_search_query(&channel, query);
                Default::default()
            }),
            ChatAction::StepSearch { channel, delta } => self.with_messages(now, |m| {
                m.step_search(&channel, delta);
                Default::default()
            }),
            ChatAction::CloseSearch(channel) => self.close_search(&channel, now),

            ChatAction::Reply { channel, message } => {
                let chat = &mut self.chat;
                if let Some(row) = chat.messages.window(&channel).message(&message) {
                    chat.composer
                        .start_reply(&mut chat.drafts, &channel, row, at);
                    chat.reply_restored.insert(channel.clone());
                    chat.mark(Changed::COMPOSER);
                    self.reply_chosen(&channel);
                }
            }
            ChatAction::CancelReply(channel) => {
                self.cancel_reply(&channel, now);
            }
            ChatAction::React {
                channel,
                message,
                emoji,
            } => self.with_messages(now, |m| m.toggle_reaction(&channel, &message, &emoji)),
            ChatAction::LoadReactors {
                channel,
                message,
                emoji,
            } => self.with_messages(now, |m| m.load_reactors(&channel, &message, &emoji)),
            ChatAction::StartEdit { channel, message } => {
                let chat = &mut self.chat;
                let row = chat.messages.window(&channel).message(&message);
                if let (Some(row), Some(me)) = (row, chat.messages.me()) {
                    chat.messages_changed |= chat.composer.start_edit(row, me);
                }
            }
            ChatAction::EditLast { channel, text } => {
                let chat = &mut self.chat;
                let window = chat.messages.window(&channel);
                let last = window.rows().last().filter(|_| window.at_latest());
                let files = chat.pending.entry(channel.clone()).or_default();
                if let Some(me) = chat.messages.me() {
                    chat.messages_changed |= chat.composer.edit_last(last, me, &text, files);
                }
            }
            ChatAction::EditTyped { channel, text } => {
                self.chat.composer.type_edit(&channel, text);
            }
            ChatAction::CancelEdit(channel) => {
                self.chat.composer.cancel_edit(&channel);
                self.chat.messages_changed = true;
            }
            ChatAction::SaveEdit { channel, text } => self.save_edit(channel, &text, now),
            ChatAction::AskDelete { channel, message } => {
                let row = self.chat.messages.window(&channel).message(&message);
                let allowed = row.is_some_and(|row| self.can_delete_message(row));
                if allowed {
                    self.ui.open_menu = None;
                    self.ui.confirm = Some(ConfirmDialog {
                        title: "Delete message".to_owned(),
                        body:
                            "Are you sure you want to delete this message? This cannot be undone."
                                .to_owned(),
                        confirm_label: "Delete".to_owned(),
                        cancel_label: "Cancel".to_owned(),
                        action: ConfirmAction::DeleteMessage { channel, message },
                    });
                    self.chat.mark(Changed::OVERLAY);
                }
            }

            ChatAction::Typed { channel, text } => {
                self.chat.drafts.set_text(channel.as_str(), &text, at);
                self.box_changed(&channel, &text);
                if !text.trim().is_empty() {
                    self.with_messages(now, |m| m.typed(&channel, at));
                }
            }
            ChatAction::Send { channel, text } => self.send_message(channel, &text, now),
            ChatAction::CancelSend(req_id) => self.cancel_send(req_id, now),
            ChatAction::Attach { channel, files } => {
                if let Some(reason) = self.attach_blocked(&channel).filter(|_| !files.is_empty()) {
                    return self.say_error(reason, None, now);
                }
                let chat = &mut self.chat;
                let added = chat
                    .pending
                    .entry(channel)
                    .or_default()
                    .add(chat.limits.as_ref(), files);
                chat.mark(Changed::COMPOSER);
                if let Some(notice) = added.unwrap_or_else(Some) {
                    self.say_error(notice, None, now);
                }
            }
            ChatAction::RemoveFile { channel, file } => {
                if let Some(files) = self.chat.pending.get_mut(&channel) {
                    files.remove(file);
                    self.chat.mark(Changed::COMPOSER);
                }
            }
            ChatAction::MoveFile { channel, file, to } => {
                if self
                    .chat
                    .pending
                    .get_mut(&channel)
                    .is_some_and(|files| files.move_to(file, to))
                {
                    self.chat.mark(Changed::COMPOSER);
                }
            }
            ChatAction::EditFile { channel, file } => {
                let waiting = self.chat.pending.get(&channel);
                if waiting.is_some_and(|files| files.get(file).is_some()) {
                    self.chat.file_edit = Some(FileEdit {
                        channel,
                        file,
                        error: None,
                    });
                    self.chat.mark(Changed::COMPOSER);
                }
            }
            ChatAction::SaveFile {
                name,
                description,
                public,
            } => {
                let chat = &mut self.chat;
                let Some(edit) = &mut chat.file_edit else {
                    return;
                };
                let saved = chat.pending.entry(edit.channel.clone()).or_default().edit(
                    chat.limits.as_ref(),
                    edit.file,
                    &name,
                    &description,
                    public,
                );
                match saved {
                    Ok(()) => chat.file_edit = None,
                    Err(error) => edit.error = Some(error),
                }
                chat.mark(Changed::COMPOSER);
            }
            ChatAction::CancelFileEdit => {
                if self.chat.file_edit.take().is_some() {
                    self.chat.mark(Changed::COMPOSER);
                }
            }

            ChatAction::Poke { client, note } => {
                if self.self_id() != Some(&client) {
                    self.chat.send(ChatCommand::Poke {
                        client,
                        content: note.trim().to_owned(),
                    });
                }
            }
        }
    }

    fn close_search(&mut self, channel: &ChannelId, now: Instant) {
        self.with_messages(now, |m| {
            m.close_search(channel);
            Default::default()
        });
    }

    fn cancel_reply(&mut self, channel: &ChannelId, now: Instant) {
        let at = self.unix_now(now);
        let chat = &mut self.chat;
        if chat.composer.cancel_reply(&mut chat.drafts, channel, at) {
            chat.mark(Changed::COMPOSER);
        }
    }

    fn send_message(&mut self, channel: ChannelId, text: &str, now: Instant) {
        // The text stays in its box while there is nobody to send it to.
        if !self.can_write_in(&channel) || self.send_waiting_poll(&channel, text, now) {
            return;
        }
        let at = self.unix_now(now);
        let chat = &mut self.chat;
        let reply = chat.composer.reply(&channel).cloned();
        let waiting = chat.pending_files(&channel).to_vec();
        let checked = chat.composer.send(
            &mut chat.drafts,
            &channel,
            text,
            chat.pending.entry(channel.clone()).or_default(),
            chat.limits.as_ref().and_then(|l| l.message_content_chars),
            at,
        );
        let message = match checked {
            SendCheck::Nothing => return,
            SendCheck::TooLong(notice) => return self.say_error(notice, None, now),
            SendCheck::Send(message) => message,
        };
        *chat.composer_resets.entry(channel.clone()).or_default() += 1;
        chat.mark(Changed::COMPOSER);
        self.box_sent(&channel);
        if let Some(tab) = self.front_chat_tab(&channel) {
            let pinned = self.chat.layout.pin(tab);
            self.chat.tabs(pinned);
        }
        self.with_messages(now, |m| m.prepare_send(&channel));
        let messages = &self.chat.messages;
        let after = newer_message_id(
            messages.cursors().last_message(&channel),
            messages.window(&channel).rows().last().map(|row| &row.id),
        );
        let req_id = self.chat.request();
        self.chat.sends.insert(
            req_id,
            Sending {
                channel: channel.clone(),
                files: message.attachments.len(),
                progress: None,
                content: message.content.clone(),
                reply,
                waiting,
                after,
                arrived: None,
            },
        );
        self.chat.send(ChatCommand::SendMessage {
            req_id,
            channel,
            content: message.content,
            reply_to: message.reply_to,
            attachments: message.attachments,
        });
    }

    fn save_edit(&mut self, channel: ChannelId, text: &str, now: Instant) {
        let chat = &mut self.chat;
        let Some(message) = chat.composer.editing(&channel).cloned() else {
            return;
        };
        let original = chat
            .messages
            .window(&channel)
            .message(&message)
            .map(|row| row.content.clone())
            .unwrap_or_default();
        let limit = chat.limits.as_ref().and_then(|l| l.message_content_chars);
        let checked = chat.composer.save_edit(&channel, &original, text, limit);
        chat.messages_changed = true;
        match checked {
            EditCheck::Blank | EditCheck::Unchanged => {}
            EditCheck::TooLong(notice) => self.say_error(notice, None, now),
            EditCheck::Send(content) => {
                let req_id = chat.request();
                let (of, text) = (message.clone(), content.clone());
                chat.composer.edit_sent(req_id, channel.clone(), of, text);
                chat.send(ChatCommand::EditMessage {
                    req_id,
                    channel,
                    message,
                    content,
                });
            }
        }
    }

    pub(crate) fn delete_message(&mut self, channel: ChannelId, message: MessageId) {
        let req_id = self.chat.request();
        self.chat.send(ChatCommand::DeleteMessage {
            req_id,
            channel,
            message,
        });
    }

    /// Opens the DM with somebody, which is made when there is none.
    pub(crate) fn open_direct(&mut self, client: ClientId) {
        let Some(me) = self.self_id().filter(|me| **me != client) else {
            return;
        };
        match dm_with(&self.core.directory, me, &client) {
            Some(channel) => self.show_chat(channel, false),
            None => {
                self.chat.send(ChatCommand::OpenDm { recipient: client });
            }
        }
    }

    // ── The bell, the inbox and the desktop ────────────────────────────────

    pub(crate) fn act_on_desk(&mut self, action: DeskAction, now: Instant) {
        match action {
            DeskAction::ClearBell => {
                self.chat.bell.clear();
                self.chat.mark(Changed::INBOX);
            }
            DeskAction::ClearInbox => {
                self.chat.inbox.clear();
                self.chat.mark(Changed::INBOX);
            }
            DeskAction::OpenNotice(id) => {
                let notice = self.chat.bell.entries().iter().find(|n| n.id == id);
                if let Some(channel) = notice.and_then(|notice| notice.channel.clone())
                    && self.channel_exists(&channel)
                {
                    self.close_panel();
                    self.show_chat(channel, false);
                }
            }
            DeskAction::OpenAlert(id) => {
                if let Some(alert) = self.chat.inbox.open_alert(id) {
                    self.chat.mark(Changed::INBOX);
                    self.close_panel();
                    if self.channel_exists(&alert.channel) {
                        self.show_chat(alert.channel, false);
                    } else if let Some(author) = alert.author {
                        self.open_direct(author);
                    }
                }
            }
            DeskAction::NotificationClicked { key } => {
                let notifier = &mut self.chat.desktop.notifier;
                let target = notifier
                    .current(&key)
                    .and_then(|serial| notifier.clicked(serial));
                self.chat.request_desktop(DesktopRequest::ActivateWindow);
                if let Some(target) = click_destination(target.as_ref(), self.server_host())
                    && self.channel_exists(&target.channel)
                {
                    self.show_chat(target.channel, false);
                }
            }
            DeskAction::NotificationGone { key } => {
                let notifier = &mut self.chat.desktop.notifier;
                if let Some(serial) = notifier.current(&key) {
                    notifier.gone(serial);
                }
            }
            DeskAction::SendTest => {
                let settings = self.core.settings.clone();
                let server = self.server_host().unwrap_or_default().to_owned();
                let at = GateContext {
                    supported: self.host.notifications,
                    focused: self.host.window.focused,
                    dnd: self.do_not_disturb(),
                    deafened: self.effective_deafened(),
                    server: &server,
                    settings: &settings.notifications,
                };
                let (note, effects) = self.chat.desktop.send_test(&at);
                for effect in effects {
                    self.chat.request_desktop(effect.into());
                }
                let until = now + std::time::Duration::from_millis(TEST_NOTE_MS);
                self.chat.test_note = Some((note, until));
                self.chat.mark(Changed::SETTINGS);
            }
            DeskAction::Say(text) => self.say(text, now),
            DeskAction::OpenWindow => {
                self.chat.request_desktop(DesktopRequest::ActivateWindow);
            }
            DeskAction::StartedAgain { invite } => {
                self.chat.request_desktop(DesktopRequest::ActivateWindow);
                if let Some((host, code)) = invite {
                    self.act_on_servers(ServerAction::OpenInvite { host, code }, now);
                }
            }
        }
    }

    fn close_panel(&mut self) {
        if matches!(self.ui.open_menu, Some(OpenMenu::Bell | OpenMenu::Inbox)) {
            self.ui.open_menu = None;
            self.chat.mark(Changed::OVERLAY);
        }
    }

    // ── Escape ─────────────────────────────────────────────────────────────

    /// Whether a dialog, a question or a viewer lies over the panes.
    fn has_dialog(&self) -> bool {
        let chat = &self.chat;
        self.ui.confirm.is_some()
            || self.ui.share_picker.is_some()
            || chat.file_edit.is_some()
            || self.polls.dialog.is_some()
            || chat.ask_password.is_some()
            || chat.server_dialog.is_some()
            || chat.viewer.is_some()
            || self.host.updater.launch_prompt_visible
            || self.has_admin_dialog()
    }

    /// Whether anything that is to be answered or closed first lies over the panes: a dialog or a
    /// menu.
    pub fn covers_panes(&self) -> bool {
        self.ui.open_menu.is_some() || self.has_dialog()
    }

    /// Whether a bare press of Escape currently exits fullscreen of an activity or chat video
    /// (with no higher-priority layer such as key capture, a menu, a dialog, or an incoming call
    /// above it).
    pub fn escape_leaves_activity_fullscreen(&self) -> bool {
        escape_step(&self.open_layers()) == Some(EscapeStep::ActivityFullscreen)
    }

    /// What is open, for one press of Escape.
    fn open_layers(&self) -> OpenLayers {
        let chat = &self.chat;
        let active = self.active_chat();
        OpenLayers {
            activity_fullscreen: self.activity_covers_window(),
            key_capture: self.ui.capturing_key.is_some() || self.ui.capturing_shortcut.is_some(),
            tab_drag: self.ui.tab_drag.is_some(),
            popup: self.ui.open_menu.is_some()
                || self.ui.active_tooltip.is_some()
                || self.polls.voters.is_some(),
            dialog: self.has_dialog(),
            incoming_call: !self.core.rings.incoming.is_empty() && !self.ui.hide_incoming_overlay,
            stage_only: self.ui.stage_only,
            theatre: self.ui.theatre,
            settings: self.ui.page == Page::Settings,
            chat_search: active.is_some_and(|channel| chat.messages.search(channel).is_some()),
            reply: active.is_some_and(|channel| chat.composer.reply(channel).is_some()),
            preview_tab: self
                .server_host()
                .and_then(|_| chat.layout.closable_preview()),
            focused_stream: !self.ui.popped_out
                && chat.layout.active_shows_streams()
                && self.focus_resolution().can_unfocus,
        }
    }

    /// One press of Escape that no focused widget took: closes the topmost open layer and only that
    /// one.
    pub(crate) fn escape_layers(&mut self, now: Instant) {
        let Some(step) = escape_step(&self.open_layers()) else {
            return;
        };
        match step {
            EscapeStep::ActivityFullscreen => self.leave_activity_fullscreen(HostWindow::Main),
            EscapeStep::KeyCapture => {
                self.ui.capturing_key = None;
                self.ui.capturing_shortcut = None;
                self.chat.mark(Changed::SETTINGS);
            }
            EscapeStep::TabDrag => {
                self.ui.tab_drag = None;
                self.chat.mark(Changed::TABS);
            }
            EscapeStep::Popup => {
                if self.ui.open_menu.take().is_some() {
                    if self.ui.stage_chrome_visible {
                        self.ui.stage_chrome_hide_at = Some(now + STAGE_CHROME_DURATION);
                    }
                } else if !self.hide_voters() {
                    self.ui.active_tooltip = None;
                }
                self.chat.mark(Changed::OVERLAY);
            }
            EscapeStep::Dialog => self.close_top_dialog(),
            EscapeStep::IncomingCall => self.act_here(Action::HideIncomingOverlay, now),
            EscapeStep::StageOnly => {
                let mut changed = Changed::EMPTY;
                self.leave_stage_only(&mut changed);
                self.chat.mark(changed);
            }
            EscapeStep::Theatre => {
                let mut changed = Changed::EMPTY;
                self.leave_theatre(&mut changed);
                self.chat.mark(changed);
            }
            EscapeStep::Settings => self.act_here(Action::CloseSettings, now),
            EscapeStep::ChatSearch => {
                if let Some(channel) = self.active_chat().cloned() {
                    self.close_search(&channel, now);
                }
            }
            EscapeStep::Reply => {
                if let Some(channel) = self.active_chat().cloned() {
                    self.cancel_reply(&channel, now);
                }
            }
            EscapeStep::PreviewTab(tab) => self.act_on_tabs(TabAction::Close(tab), now),
            EscapeStep::FocusedStream => self.act_here(Action::UnfocusTile, now),
        }
    }

    /// The dialog on top: matches `Overlays::over_panes` stacking order from top to bottom.
    fn close_top_dialog(&mut self) {
        if self.host.updater.launch_prompt_visible {
            self.host.updater.launch_prompt_visible = false;
            self.chat.mark(Changed::OVERLAY | Changed::SETTINGS);
        } else if self.ui.confirm.take().is_some() {
            self.chat.mark(Changed::OVERLAY);
        } else if self.has_admin_dialog() {
            self.close_admin_dialog();
        } else if self.ui.share_picker.is_some() {
            let (mut changed, mut commands) = (Changed::EMPTY, Vec::new());
            self.close_share_picker_if_open(&mut changed, &mut commands);
            self.chat.mark(changed);
            self.chat.gathered.commands.append(&mut commands);
        } else if self.chat.file_edit.take().is_some() {
            self.chat.mark(Changed::COMPOSER);
        } else if self.polls.dialog.is_some() {
            self.close_poll_dialog();
        } else if self.chat.ask_password.take().is_some() {
            self.chat.mark(Changed::BOOKMARKS);
        } else if self.chat.server_dialog.is_some() {
            self.close_server_dialog();
        } else {
            self.close_viewer();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use crate::{Action, ClientModel, ConfirmAction, ConfirmDialog, HostChange, UpdaterHost};

    #[test]
    fn escape_closes_launch_update_prompt_before_underlying_confirm_dialog() {
        let now = Instant::now();
        let mut model = ClientModel::new();
        let _ = model.host(
            HostChange::Updater(UpdaterHost {
                launch_prompt_visible: true,
                ..UpdaterHost::default()
            }),
            now,
        );
        model.ui.confirm = Some(ConfirmDialog {
            title: "Sign out?".into(),
            body: "Leave the current session?".into(),
            confirm_label: "Sign out".into(),
            cancel_label: "Cancel".into(),
            action: ConfirmAction::SignOut,
        });

        let _ = model.act(Action::Escape, now);
        assert!(!model.host.updater.launch_prompt_visible);
        assert!(model.ui.confirm.is_some());

        let _ = model.act(Action::Escape, now);
        assert!(model.ui.confirm.is_none());
    }
}
