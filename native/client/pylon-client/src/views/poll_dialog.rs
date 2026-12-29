// The dialog that makes a poll, or changes the one that waits in a composer. Over the whole window, but
// drawn by the composer of the chat it is for.
//
// Reads `m.polls.dialog` with its `shown_errors()`, `m.poll_closes_text()` and `m.polls.picking`.
//
// Sends `PollAction::{Edit, Save, Cancel, PickEmoji}`. What Enter does, which field gets the keyboard and
// which mistakes show is the model's.

use std::collections::BTreeMap;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable as _, FontWeight, Hsla, KeyDownEvent,
    MouseButton, ScrollHandle, SharedString, Subscription, Window, anchored, div, point,
    prelude::*, px,
};
use pylon_call_api::ChannelId;
use pylon_client_state::{
    Action, Changed, ClientModel,
    chat::layout::{Content, PaneId},
    polls::{
        EmojiFor, PollAction, PollDialog, PollEdit, PollField,
        text::{ANONYMOUS_LOCKED, CUSTOM_LOCKED},
    },
};
use pylon_ui::{
    Icon, theme,
    widgets::{
        Button, ButtonVariant, Modal, PylonTooltipExt, Scrollbar, TextInput, Toggle,
        multi_line_input::{MultiLineInput, MultiLineInputEvent},
    },
};

use crate::views::{connection::ViewApp, parts::BoundsSlot, poll_card::emoji_button};

const WIDTH: f32 = 480.0;
/// What of the window the dialog leaves free, and what its title and buttons take of it.
const WINDOW_MARGIN: f32 = 48.0;
const TITLE_AND_BUTTONS: f32 = 110.0;
/// The button that takes a row away, or the room it would have.
const REMOVE: f32 = 32.0;

/// A row of the options.
struct Row {
    input: Entity<TextInput>,
    emoji: FocusHandle,
    emoji_at: BoundsSlot,
    remove: FocusHandle,
    _left: Subscription,
}

struct Open {
    modal: Entity<Modal>,
    question: Entity<MultiLineInput>,
    rows: BTreeMap<u64, Row>,
    add: FocusHandle,
    duration: FocusHandle,
    switches: [FocusHandle; 3],
    cancel: FocusHandle,
    save: FocusHandle,
    scroll: ScrollHandle,
    /// The last wish for the keyboard that was followed.
    focused: u64,
    _question: [Subscription; 2],
}

pub(crate) struct PollDialogView {
    app: ViewApp,
    pane: PaneId,
    channel: ChannelId,
    /// Gets the keyboard back: the box the poll then waits in.
    back_to: FocusHandle,
    open: Option<Open>,
}

/// The dialog if it is to be drawn for `channel` in `pane`: with the chat in both panes, the first of
/// them has it.
fn wanted(m: &ClientModel, channel: &ChannelId, pane: PaneId) -> Option<PollDialog> {
    let dialog = m.polls.dialog.as_ref()?;
    let chat = Content::Chat(channel.clone());
    let layout = &m.chat.layout;
    let first = layout.panes().iter().find(|pane| {
        layout
            .front_tab(pane)
            .is_some_and(|tab| tab.content == chat)
    });
    let ours = &dialog.channel == channel && first.is_some_and(|first| first.id == pane);
    ours.then(|| dialog.clone())
}

impl PollDialogView {
    pub(crate) fn new(
        app: ViewApp,
        pane: PaneId,
        channel: ChannelId,
        back_to: FocusHandle,
        cx: &mut Context<Self>,
    ) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::OVERLAY) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            pane,
            channel,
            back_to,
            open: None,
        }
    }

    fn wanted(&self, cx: &App) -> Option<PollDialog> {
        self.app
            .read_model(cx, |m| wanted(m, &self.channel, self.pane))
    }

    // ── Opening and following ──────────────────────────────────────────────

    fn follow(&mut self, dialog: Option<&PollDialog>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = dialog else {
            if let Some(open) = self.open.take() {
                // Closed by its own Escape or a press outside, it gave the keyboard back already.
                open.modal
                    .update(cx, |modal, cx| modal.close(true, window, cx));
            }
            return;
        };
        let mut open = match self.open.take() {
            Some(open) => open,
            None => self.open_for(dialog, window, cx),
        };
        self.follow_rows(&mut open, dialog, window, cx);
        let (wish, field) = dialog.focus;
        if wish != open.focused {
            open.focused = wish;
            let focus = match field {
                PollField::Question => Some(open.question.focus_handle(cx)),
                PollField::Option(key) => open.rows.get(&key).map(|row| row.input.focus_handle(cx)),
            };
            if let Some(focus) = focus {
                window.focus(&focus, cx);
            }
        }
        self.open = Some(open);
    }

    fn open_for(&self, dialog: &PollDialog, window: &mut Window, cx: &mut Context<Self>) -> Open {
        let question = cx.new(|cx| {
            MultiLineInput::new(window, cx)
                .placeholder("Ask a question")
                .plain(&dialog.form.question, theme::TEXT_BASE)
        });
        let heard = cx.subscribe(&question, |this, question, event, cx| match event {
            MultiLineInputEvent::Changed => {
                let text = question.read(cx).wire();
                this.edit(PollEdit::Question(text), cx);
            }
            MultiLineInputEvent::Submit => this.edit(PollEdit::Enter(PollField::Question), cx),
            MultiLineInputEvent::Escape => this.act(PollAction::Cancel, cx),
            // The frame shows whether it has the keyboard.
            _ => cx.notify(),
        });
        let left = cx.on_blur(&question.focus_handle(cx), window, |this, _, cx| {
            this.edit(PollEdit::Left(PollField::Question), cx);
        });
        let title = if dialog.editing {
            "Edit poll"
        } else {
            "Create a poll"
        };
        let [body, footer, cancelled] = [(); 3].map(|()| cx.weak_entity());
        let first = question.focus_handle(cx);
        let modal = cx.new(|cx| {
            Modal::new(title, cx)
                .width(px(WIDTH))
                .focus_ring(vec![first])
                .body(move |window, cx| {
                    body.update(cx, |dialog, cx| dialog.render_body(window, cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .footer(move |_, cx| {
                    footer
                        .update(cx, |dialog, cx| dialog.render_buttons(cx))
                        .unwrap_or_else(|_| div().into_any_element())
                })
                .on_cancel(move |_, cx| {
                    let _ = cancelled.update(cx, |dialog, cx| dialog.act(PollAction::Cancel, cx));
                })
        });
        let back_to = self.back_to.clone();
        modal.update(cx, |modal, cx| {
            modal.open(0, Some(back_to), window, cx);
        });
        let stop = || cx.focus_handle().tab_stop(true);
        Open {
            modal,
            question,
            rows: BTreeMap::new(),
            add: stop(),
            duration: stop(),
            switches: [stop(), stop(), stop()],
            cancel: stop(),
            save: stop(),
            scroll: ScrollHandle::new(),
            focused: dialog.focus.0,
            _question: [heard, left],
        }
    }

    /// Makes a field for each row there is, and tells Tab the way through them.
    fn follow_rows(
        &self,
        open: &mut Open,
        dialog: &PollDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = &dialog.form.options;
        open.rows
            .retain(|key, _| options.iter().any(|option| option.key == *key));
        for (n, option) in (1..).zip(options) {
            let row = open
                .rows
                .entry(option.key)
                .or_insert_with(|| self.new_row(option.key, &option.text, window, cx));
            let placeholder = format!("Option {n}");
            row.input.update(cx, |input, _| {
                if input.model.placeholder != placeholder {
                    input.model.placeholder = placeholder;
                }
            });
        }
        let removable = dialog.form.can_remove_row(&dialog.limits);
        let mut ring = vec![open.question.focus_handle(cx)];
        for option in options {
            let row = &open.rows[&option.key];
            ring.extend([row.emoji.clone(), row.input.focus_handle(cx)]);
            ring.extend(removable.then(|| row.remove.clone()));
        }
        if dialog.form.can_add_row(&dialog.limits) {
            ring.push(open.add.clone());
        }
        ring.push(open.duration.clone());
        let [multi, custom, anonymous] = open.switches.clone();
        ring.push(multi);
        ring.extend((!dialog.form.anonymous).then_some(custom));
        ring.extend((!dialog.form.custom).then_some(anonymous));
        ring.extend([open.cancel.clone(), open.save.clone()]);
        open.modal.update(cx, |modal, _| modal.set_focus_ring(ring));
    }

    fn new_row(&self, key: u64, text: &str, window: &mut Window, cx: &mut Context<Self>) -> Row {
        let (typed, entered) = (self.app.clone(), self.app.clone());
        let input = cx.new(|cx| {
            let mut input = TextInput::new(cx)
                .embedded(true)
                .text_size(theme::TEXT_BASE)
                .on_change(move |text, _, cx| {
                    let text = text.to_owned();
                    let edit = PollAction::Edit(PollEdit::Option { key, text });
                    typed.act(Action::Poll(edit), cx);
                })
                .on_submit(move |_, _, cx| {
                    let edit = PollAction::Edit(PollEdit::Enter(PollField::Option(key)));
                    entered.act(Action::Poll(edit), cx);
                });
            input.set_text(text, cx);
            input
        });
        let left = cx.on_blur(&input.focus_handle(cx), window, move |this, _, cx| {
            this.edit(PollEdit::Left(PollField::Option(key)), cx);
        });
        Row {
            input,
            emoji: cx.focus_handle().tab_stop(true),
            emoji_at: BoundsSlot::default(),
            remove: cx.focus_handle().tab_stop(true),
            _left: left,
        }
    }

    fn act(&self, action: PollAction, cx: &mut App) {
        self.app.act(Action::Poll(action), cx);
    }

    fn edit(&self, edit: PollEdit, cx: &mut App) {
        self.act(PollAction::Edit(edit), cx);
    }

    // ── Drawing ────────────────────────────────────────────────────────────

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (Some(dialog), Some(open)) = (self.wanted(cx), &self.open) else {
            return div().into_any_element();
        };
        let errors = dialog.shown_errors();
        let (form, limits) = (&dialog.form, &dialog.limits);
        let picking = self.app.read_model(cx, |m| m.polls.picking);
        let closes = self.app.read_model(cx, ClientModel::poll_closes_text);

        let length = form.question.trim().chars().count();
        let question = field(
            "Question",
            Some(counter(length, limits.question_chars, true)),
            self.render_question(open, errors.question.is_some(), window, cx),
            errors.question.clone(),
        )
        .mt_0();

        let removable = form.can_remove_row(limits);
        let rows = (1..).zip(&form.options).map(|(n, option)| {
            let error = errors.options.get(&option.key).cloned();
            let row = &open.rows[&option.key];
            let is_picking = picking == Some(EmojiFor::Row(option.key));
            let emoji = emoji_button(
                format!("poll-dialog-emoji-{n}"),
                30.0,
                option.emoji.clone(),
                is_picking,
                &row.emoji,
                &row.emoji_at,
                EmojiFor::Row(option.key),
                &self.app,
            );
            self.render_row(
                n,
                option.key,
                row,
                emoji.into_any_element(),
                removable,
                error,
                window,
                cx,
            )
        });
        let add = form.can_add_row(limits).then(|| self.render_add(open, cx));
        let options = field(
            "Options",
            Some(counter(form.options.len(), limits.max_answers, false)),
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .children(rows)
                .children(add),
            errors.list.clone(),
        );

        let duration = field(
            "Duration",
            None,
            self.render_durations(open, &dialog, window, cx),
            None,
        )
        .children(closes.map(|closes| {
            div()
                .debug_selector(|| "poll-dialog-closes".to_string())
                .text_size(px(theme::TEXT_SM))
                .line_height(theme::line_height_for(theme::TEXT_SM, 1.4))
                .text_color(theme::text_3())
                .child(closes)
        }));

        let [multi, custom, anonymous] = &open.switches;
        let line = || div().mx(px(12.0)).h(px(1.0)).bg(theme::hairline());
        let settings = div()
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::hairline())
            .bg(Hsla::from(theme::well()).opacity(0.3))
            .child(self.render_switch(
                "poll-dialog-multi",
                "Allow multiple options",
                "People can pick more than one option.",
                None,
                form.multi,
                multi,
                PollEdit::Multi,
            ))
            .child(line())
            .child(self.render_switch(
                "poll-dialog-custom",
                "Let people add options",
                "Anyone can add an option while the poll is open. Shows who added it.",
                form.anonymous.then_some(CUSTOM_LOCKED),
                form.custom && !form.anonymous,
                custom,
                PollEdit::Custom,
            ))
            .child(line())
            .child(self.render_switch(
                "poll-dialog-anonymous",
                "Anonymous votes",
                "Nobody sees who voted for what. Totals stay visible.",
                form.custom.then_some(ANONYMOUS_LOCKED),
                form.anonymous && !form.custom,
                anonymous,
                PollEdit::Anonymous,
            ));
        let settings = field("Settings", None, settings, None);

        let room = f32::from(window.viewport_size().height) - WINDOW_MARGIN - TITLE_AND_BUTTONS;
        let content = div()
            .id("poll-dialog")
            .debug_selector(|| "poll-dialog".to_string())
            .max_h(px(room.max(120.0)))
            .overflow_y_scroll()
            .track_scroll(&open.scroll)
            .pt(px(4.0))
            .flex()
            .flex_col()
            .child(question)
            .child(options)
            .child(duration)
            .child(settings);
        keeps_keys(div())
            .relative()
            .child(content)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(-12.0))
                    .w(px(theme::SCROLLBAR_WIDTH))
                    .child(
                        Scrollbar::new("poll-dialog-bar", open.scroll.clone()).parent_hovered(true),
                    ),
            )
            .into_any_element()
    }

    fn render_question(
        &self,
        open: &Open,
        wrong: bool,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let focus = open.question.focus_handle(cx);
        let edge = edge_of(wrong, focus.is_focused(window));
        div()
            .id("poll-dialog-question")
            .debug_selector(|| "poll-dialog-question".to_string())
            .w_full()
            // Room for two lines.
            .min_h(px(58.0))
            .px(px(11.0))
            .py(px(9.0))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(edge)
            .bg(theme::well())
            .text_color(theme::text())
            .cursor(gpui::CursorStyle::IBeam)
            // The room around the text belongs to it.
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.prevent_default();
                window.focus(&focus, cx);
            })
            .child(open.question.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_row(
        &self,
        n: usize,
        key: u64,
        row: &Row,
        emoji: AnyElement,
        removable: bool,
        error: Option<String>,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let edge = edge_of(
            error.is_some(),
            row.input.focus_handle(cx).contains_focused(window, cx) || row.emoji.is_focused(window),
        );
        let place = div().flex_none().size(px(REMOVE));
        let remove = if removable {
            let app = self.app.clone();
            place
                .id(SharedString::from(format!("poll-dialog-remove-{key}")))
                .debug_selector(move || format!("poll-dialog-remove-{n}"))
                .group("poll-dialog-remove")
                .track_focus(&row.remove)
                .rounded(px(theme::RADIUS_MD))
                .border_1()
                .border_color(gpui::rgba(0))
                .focus_visible(|s| s.border_color(theme::focus_ring()))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(theme::surface()))
                .pylon_tooltip("Remove option")
                .on_click(move |_, _, cx| {
                    let edit = PollAction::Edit(PollEdit::RemoveRow(key));
                    app.act(Action::Poll(edit), cx);
                })
                .child(
                    Icon::X
                        .render(px(16.0), theme::text_3())
                        .group_hover("poll-dialog-remove", |s| s.text_color(theme::text())),
                )
                .into_any_element()
        } else {
            place.into_any_element()
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .debug_selector(move || format!("poll-dialog-option-{n}"))
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .p(px(3.0))
                            .rounded(px(theme::RADIUS_MD))
                            .border_1()
                            .border_color(edge)
                            .bg(theme::well())
                            .child(emoji)
                            .child(div().flex_1().min_w_0().child(row.input.clone())),
                    )
                    .child(remove),
            )
            .children(error.map(|error| wrong(format!("poll-dialog-wrong-{n}"), error)))
    }

    fn render_add(&self, open: &Open, _: &App) -> impl IntoElement + use<> {
        let app = self.app.clone();
        div()
            .w_full()
            .flex()
            .gap(px(6.0))
            .child(
                div()
                    .id("poll-dialog-add")
                    .debug_selector(|| "poll-dialog-add".to_string())
                    .group("poll-dialog-add")
                    .track_focus(&open.add)
                    .flex_1()
                    .h(px(38.0))
                    .px(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .rounded(px(theme::RADIUS_MD))
                    .border_1()
                    .border_dashed()
                    .border_color(theme::border_light())
                    .text_size(px(theme::TEXT_BASE))
                    .text_color(theme::text_2())
                    .cursor_pointer()
                    .hover(|s| {
                        s.border_color(Hsla::from(theme::primary()).opacity(0.55))
                            .bg(Hsla::from(theme::text()).opacity(0.04))
                            .text_color(theme::text())
                    })
                    .focus_visible(|s| s.border_color(theme::focus_ring()))
                    .on_click(move |_, _, cx| {
                        app.act(Action::Poll(PollAction::Edit(PollEdit::AddRow)), cx);
                    })
                    .child(
                        Icon::Plus
                            .render(px(16.0), theme::text_2())
                            .group_hover("poll-dialog-add", |s| s.text_color(theme::text())),
                    )
                    .child("Add an option"),
            )
            .child(div().flex_none().w(px(REMOVE)))
    }

    /// The durations share the width evenly. They are one choice: the arrows move it.
    fn render_durations(
        &self,
        open: &Open,
        dialog: &PollDialog,
        window: &Window,
        _: &App,
    ) -> impl IntoElement + use<> {
        let chosen = dialog.form.duration_ms;
        let ringed = open.duration.is_focused(window) && window.last_input_was_keyboard();
        let every: Vec<u64> = dialog.durations.iter().map(|choice| choice.ms).collect();
        let app = self.app.clone();
        let segments = dialog.durations.iter().map(|choice| {
            let (ms, active) = (choice.ms, choice.ms == chosen);
            let app = self.app.clone();
            let focus = open.duration.clone();
            let selector = format!(
                "poll-dialog-duration-{}{}",
                choice.label,
                if active { "-chosen" } else { "" }
            );
            div()
                .id(("poll-dialog-duration", ms))
                .debug_selector(move || selector)
                .aria_label(choice.full.clone())
                .flex_1()
                .min_w_0()
                .py(px(5.0))
                .rounded(px(7.0))
                .when(active, |el| {
                    el.bg(theme::surface()).shadow(theme::shadow_1())
                })
                .flex()
                .justify_center()
                .whitespace_nowrap()
                .text_size(px(theme::TEXT_SM))
                .line_height(px(theme::TEXT_SM + 2.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if active {
                    theme::text()
                } else {
                    theme::text_2()
                })
                .hover(|s| s.text_color(theme::text()))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.prevent_default();
                    window.focus(&focus, cx);
                    app.act(Action::Poll(PollAction::Edit(PollEdit::Duration(ms))), cx);
                })
                .child(choice.label.clone())
        });
        div()
            .id("poll-dialog-durations")
            .track_focus(&open.duration)
            .w_full()
            .p(px(3.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(Hsla::from(theme::well()).opacity(0.8))
            .border_1()
            .border_color(if ringed {
                theme::focus_ring()
            } else {
                theme::hairline()
            })
            .flex()
            .gap(px(2.0))
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                let back = match event.keystroke.key.as_str() {
                    "left" | "up" => true,
                    "right" | "down" => false,
                    _ => return,
                };
                cx.stop_propagation();
                let Some(at) = every.iter().position(|&ms| ms == chosen) else {
                    return;
                };
                let step = if back { every.len() - 1 } else { 1 };
                let to = every[(at + step) % every.len()];
                app.act(Action::Poll(PollAction::Edit(PollEdit::Duration(to))), cx);
            })
            .children(segments)
    }

    /// `locked` says why the switch is off and cannot be turned on, in the place of what it does.
    #[allow(clippy::too_many_arguments)]
    fn render_switch(
        &self,
        id: &'static str,
        label: &'static str,
        help: &'static str,
        locked: Option<&'static str>,
        on: bool,
        focus: &FocusHandle,
        edit: fn(bool) -> PollEdit,
    ) -> impl IntoElement + use<> {
        let app = self.app.clone();
        let on_label = self.app.clone();
        let is_locked = locked.is_some();
        let under = div()
            .text_size(px(theme::TEXT_SM))
            .line_height(theme::line_height_for(theme::TEXT_SM, 1.45));
        let under = match locked {
            None => under.text_color(theme::text_3()).child(help),
            Some(why) => under
                .debug_selector(move || format!("{id}-locked"))
                .text_color(theme::text_2())
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(Icon::InfoCircle.render(px(13.0), theme::text_2()))
                .child(div().min_w_0().child(why)),
        };
        div()
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(theme::SPACE_5))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div().flex().child(
                            div()
                                .id(SharedString::from(format!("{id}-label")))
                                .text_size(px(theme::TEXT_BASE))
                                .line_height(px(19.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_locked {
                                    theme::text_2()
                                } else {
                                    theme::text()
                                })
                                .when(!is_locked, |el| {
                                    el.on_click(move |_, _, cx| {
                                        let edit = PollAction::Edit(edit(!on));
                                        on_label.act(Action::Poll(edit), cx);
                                    })
                                })
                                .child(label),
                        ),
                    )
                    .child(under),
            )
            .child(
                div()
                    .debug_selector(move || format!("{id}{}", if on { "-on" } else { "" }))
                    .flex_none()
                    .when(is_locked, |el| el.opacity(0.5))
                    .child(
                        Toggle::new(id, on)
                            .disabled(is_locked)
                            .focus_handle(focus.clone())
                            .on_change(move |on, _, cx| {
                                app.act(Action::Poll(PollAction::Edit(edit(on))), cx);
                            }),
                    ),
            )
    }

    fn render_buttons(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let (Some(dialog), Some(open)) = (self.wanted(cx), &self.open) else {
            return div().into_any_element();
        };
        // It still can be pressed, and then points at the first mistake.
        let blocked = !dialog.shown_errors().is_empty();
        let (cancel, save) = (self.app.clone(), self.app.clone());
        keeps_keys(div())
            .flex()
            .gap(px(theme::SPACE_2))
            .child(
                div().debug_selector(|| "poll-dialog-cancel".into()).child(
                    Button::new("poll-dialog-cancel", "Cancel")
                        .variant(ButtonVariant::Secondary)
                        .focus_handle(open.cancel.clone())
                        .on_click(move |_, cx| cancel.act(Action::Poll(PollAction::Cancel), cx)),
                ),
            )
            .child(
                div()
                    .debug_selector(|| "poll-dialog-save".into())
                    .when(blocked, |el| el.opacity(0.5))
                    .child(
                        Button::new(
                            "poll-dialog-save",
                            if dialog.editing { "Save" } else { "Add poll" },
                        )
                        .variant(ButtonVariant::Primary)
                        .focus_handle(open.save.clone())
                        .on_click(move |_, cx| save.act(Action::Poll(PollAction::Save), cx)),
                    ),
            )
            .into_any_element()
    }
}

/// No key pressed on a button of the dialog is one of the window's own. What is typed into a field has
/// to go on: only then does it get there, and the window lets it.
fn keeps_keys(el: gpui::Div) -> gpui::Div {
    el.on_key_down(|_, window, cx| {
        let contexts = window.context_stack();
        let typing = contexts
            .iter()
            .any(|context| context.contains("TextInput") || context.contains("MultiLineInput"));
        if !typing {
            cx.stop_propagation();
        }
    })
}

fn edge_of(wrong: bool, has_keyboard: bool) -> gpui::Rgba {
    if wrong {
        theme::danger()
    } else if has_keyboard {
        theme::primary()
    } else {
        theme::hairline()
    }
}

fn wrong(selector: String, words: String) -> impl IntoElement {
    div()
        .debug_selector(move || selector)
        .text_size(px(theme::TEXT_SM))
        .line_height(theme::line_height_for(theme::TEXT_SM, 1.35))
        .text_color(theme::danger())
        .child(words)
}

fn counter(count: usize, most: usize, reddens: bool) -> gpui::Div {
    div()
        .text_size(px(theme::TEXT_XS))
        .font_features(theme::tabular_nums())
        .text_color(if reddens && count > most {
            theme::danger()
        } else {
            theme::text_muted()
        })
        .child(format!("{count}/{most}"))
}

/// A label, what is under it, and what is wrong with that.
fn field(
    label: &'static str,
    counter: Option<gpui::Div>,
    content: impl IntoElement,
    error: Option<String>,
) -> gpui::Div {
    div()
        .flex_none()
        .mt(px(16.0))
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(theme::TEXT_XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_3())
                        .child(label.to_uppercase()),
                )
                .children(counter),
        )
        .child(content)
        .children(error.map(|error| wrong(format!("poll-dialog-wrong-{label}"), error)))
}

impl Render for PollDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = self.wanted(cx);
        self.follow(dialog.as_ref(), window, cx);
        let Some(open) = &self.open else {
            return div().into_any_element();
        };
        // The dialog fills the element it is in, which is only a pane's: give it the window.
        let whole = window.viewport_size();
        anchored()
            .position(point(px(0.0), px(0.0)))
            .child(
                div()
                    .relative()
                    .w(whole.width)
                    .h(whole.height)
                    .child(open.modal.clone()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
