//! The chat's commands on the control pipe: what a user would do in the window, for a harness that
//! has neither eyes nor hands. They end in the same actions as the views' own input.

use std::path::PathBuf;

use gpui::{Context, EventEmitter, Keystroke, Modifiers, Window};
use pylon_chat_api::{ChannelId, ClientId, MessageId};
use pylon_client_state::{
    Action, ChatAction, DeskAction, ServerAction, TabAction, WindowHost,
    chat::layout::{Content, PaneId, Side},
};
use serde::Deserialize;

use super::{ClientApp, resolve_channel_target};

/// A chat command. Where no channel is named, it is the one the active pane has in front.
/// `message` is an id, or "last" for the newest one loaded.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ChatControl {
    /// By id or name.
    OpenChannel {
        channel: String,
    },
    /// By the other person's id or name. Made when there is none.
    OpenDm {
        client: String,
    },
    OpenTab {
        kind: TabTarget,
        /// The channel or client it is about. The server's traffic has none.
        #[serde(default)]
        target: Option<String>,
    },
    /// The tab in front, without a number from the dump.
    CloseTab {
        #[serde(default)]
        tab: Option<u64>,
    },
    /// The tab in front goes into a pane of its own.
    Split {
        side: SplitSide,
    },
    /// Into the field that has the focus, else as the whole text of the chat's composer.
    TypeText {
        text: String,
        #[serde(default)]
        channel: Option<String>,
    },
    /// A named key with its modifiers ("enter", "ctrl-w"), pressed in the window.
    Press {
        key: String,
    },
    /// What the composer holds, or this text.
    Send {
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        channel: Option<String>,
    },
    Attach {
        paths: Vec<PathBuf>,
        #[serde(default)]
        channel: Option<String>,
    },
    React {
        message: String,
        emoji: String,
        #[serde(default)]
        channel: Option<String>,
    },
    /// Asks and confirms.
    DeleteMessage {
        message: String,
        #[serde(default)]
        channel: Option<String>,
    },
    Scroll {
        to: ScrollTo,
        #[serde(default)]
        channel: Option<String>,
    },
    /// Whether the window counts as focused, where no compositor ever focuses it.
    Focus {
        on: bool,
    },
    ClickNotification {
        key: String,
    },
    /// By its number in the list, from 0.
    Connect {
        bookmark: usize,
    },
    SignOut,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TabTarget {
    Chat,
    Files,
    Profile,
    Traffic,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SplitSide {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ScrollTo {
    Top,
    Bottom,
    /// To the line above the first unread message, which is then in view.
    Unread,
}

/// The harness scrolled a chat: the list that shows it in this pane is to go there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedScroll {
    pub pane: PaneId,
    pub channel: ChannelId,
    pub to: ScrollTo,
}

impl EventEmitter<FeedScroll> for ClientApp {}

impl ClientApp {
    pub(super) fn handle_chat_control(&mut self, command: ChatControl, cx: &mut Context<Self>) {
        if let Err(missing) = self.try_chat_control(command, cx) {
            tracing::warn!(missing, "a control command had nothing to work on");
        }
    }

    fn try_chat_control(
        &mut self,
        command: ChatControl,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let action = match command {
            ChatControl::OpenChannel { channel } => {
                Action::Tabs(TabAction::OpenChat(self.channel_named(Some(channel))?))
            }
            ChatControl::OpenDm { client } => Action::OpenDirect(self.client_named(&client)?),
            ChatControl::OpenTab { kind, target } => Action::Tabs(match kind {
                TabTarget::Chat => TabAction::OpenChat(self.channel_named(target)?),
                TabTarget::Files => TabAction::OpenFiles(self.channel_named(target)?),
                TabTarget::Profile => {
                    let client = self.client_named(&target.ok_or("a client")?)?;
                    TabAction::OpenProfile(client)
                }
                TabTarget::Traffic => TabAction::OpenTraffic,
            }),
            ChatControl::CloseTab { tab } => Action::Tabs(TabAction::Close(self.tab_named(tab)?)),
            ChatControl::Split { side } => Action::Tabs(TabAction::Split {
                tab: self.tab_named(None)?,
                side: match side {
                    SplitSide::Left => Side::Left,
                    SplitSide::Right => Side::Right,
                    SplitSide::Top => Side::Top,
                    SplitSide::Bottom => Side::Bottom,
                },
            }),
            ChatControl::TypeText { text, channel } => {
                let channel = self.channel_named(channel);
                let app = cx.entity();
                self.in_window(cx, move |window, cx| {
                    if types_into_a_field(window) {
                        for sign in text.chars() {
                            window.dispatch_keystroke(typed(sign), cx);
                        }
                    } else if let Ok(channel) = channel {
                        app.update(cx, |app, cx| {
                            app.act(Action::Chat(ChatAction::Typed { channel, text }), cx);
                        });
                    }
                });
                return Ok(());
            }
            ChatControl::Press { key } => {
                let key = Keystroke::parse_with_os(&key, cx.platform_info().os)
                    .map_err(|_| "a key of that name")?;
                self.in_window(cx, move |window, cx| {
                    window.dispatch_keystroke(key, cx);
                });
                return Ok(());
            }
            ChatControl::Send { text, channel } => {
                let channel = self.channel_named(channel)?;
                let text = text.unwrap_or_else(|| self.model.chat.draft_text(&channel).to_owned());
                Action::Chat(ChatAction::Send { channel, text })
            }
            ChatControl::Attach { paths, channel } => {
                let channel = self.channel_named(channel)?;
                self.attach_paths(channel, paths, cx);
                return Ok(());
            }
            ChatControl::React {
                message,
                emoji,
                channel,
            } => {
                let channel = self.channel_named(channel)?;
                Action::Chat(ChatAction::React {
                    message: self.message_named(&channel, &message)?,
                    channel,
                    emoji,
                })
            }
            ChatControl::DeleteMessage { message, channel } => {
                let channel = self.channel_named(channel)?;
                let message = self.message_named(&channel, &message)?;
                self.act(Action::Chat(ChatAction::AskDelete { channel, message }), cx);
                if self.model.ui.confirm.is_none() {
                    return Err("a message of ours");
                }
                Action::ConfirmDialog
            }
            ChatControl::Scroll { to, channel } => {
                let channel = self.channel_named(channel)?;
                self.scroll_to(to, channel, cx)?;
                return Ok(());
            }
            ChatControl::Focus { on } => {
                let window = WindowHost {
                    focused: on,
                    ..self.model.host.window
                };
                self.update_window_state(window, cx);
                return Ok(());
            }
            ChatControl::ClickNotification { key } => {
                Action::Desk(DeskAction::NotificationClicked { key })
            }
            ChatControl::Connect { bookmark } => {
                let bookmarks = self.model.chat.bookmarks.list();
                let id = bookmarks.get(bookmark).ok_or("a saved server")?.id.clone();
                Action::Servers(ServerAction::Connect(id))
            }
            ChatControl::SignOut => Action::RequestSignOut,
        };
        self.act(action, cx);
        Ok(())
    }

    /// Tells the model what the list would say of itself after such a scroll, and then the list.
    fn scroll_to(
        &mut self,
        to: ScrollTo,
        channel: ChannelId,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let pane = self.pane_with(&channel).ok_or("a pane with that chat")?;
        let at_bottom = to == ScrollTo::Bottom;
        let scroll = FeedScroll {
            pane,
            channel: channel.clone(),
            to,
        };
        let next = match to {
            ScrollTo::Unread => {
                let divider = self.model.chat.messages.divider(&channel);
                Some(ChatAction::DividerSeen {
                    after: divider.ok_or("an unread line")?.after,
                    channel: channel.clone(),
                })
            }
            ScrollTo::Top => Some(ChatAction::LoadOlder(channel.clone())),
            ScrollTo::Bottom => (!self.model.chat.messages.window(&channel).at_latest())
                .then(|| ChatAction::JumpToPresent(channel.clone())),
        };
        self.act(
            Action::Chat(ChatAction::AtBottom {
                pane,
                channel,
                at_bottom,
            }),
            cx,
        );
        if let Some(next) = next {
            self.act(Action::Chat(next), cx);
        }
        cx.emit(scroll);
        Ok(())
    }

    fn pane_with(&self, channel: &ChannelId) -> Option<PaneId> {
        let layout = &self.model.chat.layout;
        layout
            .panes()
            .iter()
            .find(|pane| {
                layout.front_tab(pane).is_some_and(
                    |tab| matches!(&tab.content, Content::Chat(shown) if shown == channel),
                )
            })
            .map(|pane| pane.id)
    }

    fn channel_named(&self, name: Option<String>) -> Result<ChannelId, &'static str> {
        match name {
            Some(name) => {
                resolve_channel_target(&self.model, &name).ok_or("a channel of that name")
            }
            None => match self.model.chat.layout.active_tab().map(|tab| &tab.content) {
                Some(Content::Chat(channel)) => Ok(channel.clone()),
                _ => Err("a chat in front"),
            },
        }
    }

    fn client_named(&self, name: &str) -> Result<ClientId, &'static str> {
        self.model
            .core
            .directory
            .clients
            .iter()
            .find(|(id, info)| id.as_str() == name || info.name.eq_ignore_ascii_case(name))
            .map(|(id, _)| id.clone())
            .ok_or("a client of that name")
    }

    fn tab_named(
        &self,
        number: Option<u64>,
    ) -> Result<pylon_client_state::chat::layout::TabId, &'static str> {
        let layout = &self.model.chat.layout;
        let tab = match number {
            Some(number) => layout.tab(pylon_client_state::chat::layout::TabId(number)),
            None => layout.active_tab(),
        };
        tab.map(|tab| tab.id).ok_or("a tab of that number")
    }

    fn message_named(&self, channel: &ChannelId, name: &str) -> Result<MessageId, &'static str> {
        let window = self.model.chat.messages.window(channel);
        let row = match name {
            "last" => window.rows().last(),
            _ => window.rows().iter().find(|row| row.id.as_str() == name),
        };
        row.map(|row| row.id.clone()).ok_or("a message of that id")
    }
}

/// Whether what has the focus takes text.
fn types_into_a_field(window: &Window) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains("TextInput") || context.contains("MultiLineInput"))
}

fn typed(sign: char) -> Keystroke {
    if sign == '\n' {
        // Enter alone would send.
        return Keystroke {
            modifiers: Modifiers::shift(),
            key: "enter".into(),
            key_char: None,
        };
    }
    Keystroke {
        modifiers: Modifiers::default(),
        key: sign.to_lowercase().to_string(),
        key_char: Some(sign.to_string()),
    }
}
