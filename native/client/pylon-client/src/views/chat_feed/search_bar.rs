// The search over the loaded messages: a field, how many there are and which one is meant, and the ways
// to the next and the one before.
//
// Open while the model holds a search for the chat (`m.chat.messages.search(channel)`). Ctrl+F opens
// it through the window's root; pressed again it selects what was typed. Enter and Shift+Enter step,
// Escape and the cross close it, and the keyboard goes back to the box a message is written in.
//
// The list goes to the match that is meant only when the user typed or stepped. The model counts its
// matches from the oldest loaded message, so a page arriving above makes another message the one meant,
// and following that would run through the history by itself.
//
// Sends `ChatAction::{Search, StepSearch, CloseSearch}`.

use gpui::{
    App, Context, CursorStyle, Entity, KeyDownEvent, MouseButton, SharedString, Subscription,
    Window, div, prelude::*, px,
};
use pylon_chat_api::MessageId;
use pylon_client_state::{
    ChatAction, Page,
    chat::{messages::SearchView, rows::RowId},
};
use pylon_ui::{
    Icon, icon, theme,
    widgets::{PylonTooltipExt, TextInput, TextInputModel},
};

use super::{ChatFeedView, ComposerWanted, place::Target};

/// How wide the field is.
const FIELD: f32 = 170.0;

/// What the user did in the bar that the list has not followed yet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    Typed,
    Stepped,
}

pub(super) struct SearchBar {
    input: Entity<TextInput>,
    /// As the model had it when this frame was begun.
    pub view: SearchView,
    asked: Option<Asked>,
    /// The match the list went to last.
    went_to: Option<MessageId>,
    _keys: Subscription,
}

/// How a message's text is marked for the search.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Marks {
    pub query: SharedString,
    /// It is the match that is meant.
    pub current: bool,
}

impl ChatFeedView {
    /// Brings the bar to the model, before the rows are laid out.
    pub(super) fn take_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (view, leads) = self.app.read_model(cx, |m| {
            (m.chat.messages.search(&self.channel), self.leads(m))
        });
        let Some(view) = view else {
            if let Some(bar) = self.search.take()
                && bar.input.read(cx).focus_handle.is_focused(window)
            {
                cx.emit(ComposerWanted);
            }
            return;
        };
        if self.search.is_none() {
            let bar = self.open_search(view.clone(), cx);
            if leads {
                bar.select(window, cx);
            }
            self.search = Some(bar);
        }
        let Some(bar) = &mut self.search else {
            return;
        };
        // The chat may be in the other pane too, and typed in there.
        let input = bar.input.clone();
        if input.read(cx).text() != view.query {
            input.update(cx, |input, cx| input.set_text(view.query.clone(), cx));
        }
        let asked = bar.asked.take();
        bar.view = view;
        let Some(asked) = asked else {
            return;
        };
        let current = bar.view.current.clone();
        let moves = asked == Asked::Stepped || current != bar.went_to;
        bar.went_to.clone_from(&current);
        if let Some(message) = current.filter(|_| moves) {
            self.place.land(Target {
                row: RowId::Message(message.clone()),
                at: 0.5,
                middle: true,
            });
            self.light_up(message, cx);
        }
    }

    fn open_search(&self, view: SearchView, cx: &mut Context<Self>) -> SearchBar {
        let (typing, entering) = (cx.weak_entity(), cx.weak_entity());
        let query = view.query.clone();
        let input = cx.new(|cx| {
            TextInput::new(cx)
                .with_model(TextInputModel::new().with_text(query))
                .placeholder("Search messages")
                .embedded(true)
                .on_change(move |text, _, cx| {
                    let query = text.to_owned();
                    let _ = typing.update(cx, |this, cx| {
                        let channel = this.channel.clone();
                        this.ask(Asked::Typed, ChatAction::Search { channel, query }, cx);
                    });
                })
                .on_submit(move |_, _, cx| {
                    let _ = entering.update(cx, |this, cx| this.step_search(1, cx));
                })
        });
        let finding = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            let key = &event.keystroke;
            let is_find =
                key.key == "f" && key.modifiers.control && key.modifiers.number_of_modifiers() == 1;
            if is_find && let Some(this) = finding.upgrade() {
                this.update(cx, |this, cx| this.find_again(window, cx));
            }
        });
        SearchBar {
            input,
            view,
            asked: None,
            went_to: None,
            _keys: keys,
        }
    }

    /// The key that opens the search, with the search open: the window would only open it once more.
    fn find_again(&self, window: &mut Window, cx: &mut Context<Self>) {
        let uncovered = self.app.read_model(cx, |m| {
            let chat = &m.chat;
            let asks = m.ui.confirm.is_some()
                || m.ui.share_picker.is_some()
                || chat.server_dialog.is_some()
                || chat.ask_password.is_some()
                || chat.file_edit.is_some();
            let covered = asks
                || m.ui.open_menu.is_some()
                || chat.viewer.is_some()
                || m.ui.page == Page::Settings
                || m.ui.stage_only;
            self.leads(m) && !covered
        });
        if uncovered && let Some(bar) = &self.search {
            bar.select(window, cx);
            cx.stop_propagation();
        }
    }

    fn ask(&mut self, asked: Asked, action: ChatAction, cx: &mut Context<Self>) {
        self.tell(action, cx);
        if let Some(bar) = &mut self.search {
            bar.asked = Some(asked);
        }
        cx.notify();
    }

    fn step_search(&mut self, delta: isize, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        self.ask(
            Asked::Stepped,
            ChatAction::StepSearch { channel, delta },
            cx,
        );
    }

    fn close_search(&mut self, cx: &mut Context<Self>) {
        self.tell(ChatAction::CloseSearch(self.channel.clone()), cx);
        self.search = None;
        cx.emit(ComposerWanted);
        cx.notify();
    }

    /// How the text of a message is marked. Only of those the model counts as matches: a name the
    /// text only stands for, or a mark of its style, is no match.
    pub(super) fn marks_of(&self, message: &MessageId) -> Option<Marks> {
        let view = &self.search.as_ref()?.view;
        view.matches.contains(message).then(|| Marks {
            query: view.query.trim().to_owned().into(),
            current: view.current.as_ref() == Some(message),
        })
    }

    pub(super) fn render_search(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let bar = self.search.as_ref()?;
        let none = bar.view.matches.is_empty();
        let counter = bar.view.counter.clone().unwrap_or_default();
        let focus = bar.input.read(cx).focus_handle.clone();
        let button = |id: &'static str, tooltip: &'static str, shows: Icon, disabled: bool| {
            div()
                .id(id)
                .debug_selector(move || id.to_string())
                .group(id)
                .flex_none()
                .p(px(2.0))
                .rounded(px(theme::RADIUS_MD))
                .pylon_tooltip(tooltip)
                // The keyboard stays in the field.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .map(|el| {
                    if disabled {
                        el.opacity(0.4)
                    } else {
                        el.cursor(CursorStyle::PointingHand)
                            .hover(|s| s.bg(gpui::Hsla::from(theme::text()).opacity(0.12)))
                    }
                })
                .child(
                    icon(shows, px(14.0), theme::text_muted()).when(!disabled, |el| {
                        el.group_hover(id, |s| s.text_color(theme::text()))
                    }),
                )
        };
        Some(
            div()
                .id("feed-search")
                .debug_selector(|| "feed-search".to_string())
                .absolute()
                .top(px(8.0))
                .right(px(20.0))
                .max_w(gpui::relative(0.9))
                .occlude()
                .flex()
                .items_center()
                .gap(px(4.0))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(theme::RADIUS_LG))
                .border_1()
                .border_color(theme::border_light())
                .bg(theme::surface())
                .shadow(theme::floating_shadows())
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.prevent_default();
                    window.focus(&focus, cx);
                })
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    let key = &event.keystroke;
                    let shift_only =
                        key.modifiers.shift && key.modifiers.number_of_modifiers() == 1;
                    if key.key == "escape" && !key.modifiers.modified() {
                        cx.stop_propagation();
                        this.close_search(cx);
                    } else if key.key == "enter" && shift_only {
                        cx.stop_propagation();
                        this.step_search(-1, cx);
                    }
                }))
                .child(icon(Icon::Search, px(14.0), theme::text_muted()).flex_none())
                .child(
                    div()
                        .w(px(FIELD))
                        .min_w_0()
                        .text_color(theme::text())
                        .child(bar.input.clone()),
                )
                .child(
                    div()
                        .debug_selector({
                            let counter = counter.clone();
                            move || format!("feed-search-count: {counter}")
                        })
                        .flex_none()
                        .text_size(px(theme::TEXT_XS))
                        .line_height(px(16.0))
                        .text_color(theme::text_muted())
                        .font_features(theme::tabular_nums())
                        .child(counter),
                )
                .child(
                    button(
                        "feed-search-previous",
                        "Previous match (Shift+Enter)",
                        Icon::ChevronUp,
                        none,
                    )
                    .when(!none, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.step_search(-1, cx)))
                    }),
                )
                .child(
                    button(
                        "feed-search-next",
                        "Next match (Enter)",
                        Icon::ChevronDown,
                        none,
                    )
                    .when(!none, |el| {
                        el.on_click(cx.listener(|this, _, _, cx| this.step_search(1, cx)))
                    }),
                )
                .child(
                    button("feed-search-close", "Close search (Esc)", Icon::X, false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_search(cx))),
                ),
        )
    }
}

impl SearchBar {
    /// Gives the field the keyboard with everything in it selected.
    fn select(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| {
            input.model.select_all();
            window.focus(&input.focus_handle, cx);
            cx.notify();
        });
    }
}
