// The editors on our own profile, each in the place of the text it changes, and the note of a poke:
// Enter saves, Escape puts the text back, and the line under them offers both to the mouse.
//
// What they hold is told to the model with every change (`MeAction::Typed`): the page's view goes when
// another tab comes to the front, and a new one opens them again as they were.

use std::{collections::HashMap, rc::Rc, time::SystemTime};

use gpui::{
    AnyElement, App, Context, CursorStyle, Entity, FocusHandle, Focusable, KeyDownEvent,
    SharedString, Window, div, prelude::*, px,
};
use pylon_client_state::{
    Action, ChatAction, MeAction,
    chat::layout::PaneId,
    profile::{ClearAfter, ProfileDraft, ProfileView, clear_after_choices, text_counter},
};
use pylon_ui::{
    Icon, theme,
    widgets::{
        ButtonVariant, IconButton, PylonTooltipExt, Select, SelectModel, SelectOption, TextInput,
        multi_line_input::{MultiLineInput, MultiLineInputEvent},
    },
};

use super::{ProfileTabView, named};

type Do = fn(&mut ProfileTabView, &mut Window, &mut Context<ProfileTabView>);
/// What a line of text is to the model.
type DraftOf = fn(&ProfileTabView, String, &App) -> ProfileDraft;

pub(super) struct NameEditor {
    input: Entity<TextInput>,
}

pub(super) struct StatusEditor {
    input: Entity<TextInput>,
    /// When the message clears itself, by the place of the choice in the list.
    clear_after: Entity<Select>,
    choices: Vec<ClearAfter>,
}

pub(super) struct AboutEditor {
    input: Entity<MultiLineInput>,
}

impl StatusEditor {
    /// The choice that the list names `id`.
    fn choice(&self, id: Option<&str>) -> ClearAfter {
        id.and_then(|id| id.parse::<usize>().ok())
            .and_then(|at| self.choices.get(at).copied())
            .unwrap_or(self.choices[0])
    }
}

impl AboutEditor {
    pub(super) fn set_names(
        &self,
        names: Rc<HashMap<String, String>>,
        cx: &mut Context<ProfileTabView>,
    ) {
        self.input.update(cx, |input, cx| {
            input.set_names(move |id| names.get(id).cloned(), cx);
        });
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(u64::MAX))
}

impl ProfileTabView {
    fn keep(&self, draft: ProfileDraft, cx: &mut Context<Self>) {
        self.app.act(Action::Me(MeAction::Typed(draft)), cx);
    }

    /// Opens the editors again that were open when the page was last seen, with what they held. The
    /// last of them has the keyboard, if this is the pane that things open into.
    pub(super) fn reopen_editors(
        &mut self,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let own = self.view(cx).is_some_and(|view| view.is_self);
        let (mut drafts, note, leads) = self.app.read_model(cx, |m| {
            let drafts = m.chat.profile_drafts.clone();
            let note = drafts.pokes.get(&self.client).cloned();
            (drafts, note, m.chat.layout.active_pane_id() == pane)
        });
        if !own {
            drafts = Default::default();
        }
        let mut last = None;
        if let Some(name) = drafts.name {
            last = Some(self.make_name_editor(&name, cx));
        }
        if let Some((message, clear_after)) = drafts.status {
            last = Some(self.make_status_editor(&message, clear_after, cx));
        }
        if let Some(about) = drafts.about {
            let input = self.make_about_editor(&about, window, cx);
            last = Some(input.focus_handle(cx));
        }
        if let Some(note) = note.filter(|_| !own) {
            last = Some(self.make_poke(&note, cx));
        }
        if let Some(focus) = last.filter(|_| leads) {
            window.focus(&focus, cx);
        }
    }

    /// A line of text; Enter does `submit`.
    fn line_input(
        text: &str,
        placeholder: &'static str,
        letters: Option<f32>,
        submit: Do,
        draft: DraftOf,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let this = cx.weak_entity();
        let changed = cx.weak_entity();
        let input = cx.new(|cx| {
            let mut input = TextInput::new(cx)
                .placeholder(placeholder)
                .on_change(move |text, _, cx| {
                    let _ = changed.update(cx, |this, cx| {
                        this.keep(draft(this, text.to_owned(), cx), cx);
                        cx.notify();
                    });
                })
                // The input is still at work when it tells of Enter.
                .on_submit(move |_, window, cx| {
                    let this = this.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = this.update(cx, |this, cx| submit(this, window, cx));
                    });
                });
            if let Some(size) = letters {
                input = input.text_size(size);
            }
            input.set_text(text, cx);
            input
        });
        cx.notify();
        input
    }

    /// Hands the keyboard back to the page after an editor is gone.
    fn editor_closed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Escape takes an editor away and goes no further.
    fn closes_on_escape(
        name: &'static str,
        cancel: Do,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        div()
            .id(name)
            .debug_selector(move || name.to_owned())
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cancel(this, window, cx);
                }
            }))
    }

    /// "Enter to save · Esc to cancel", where the two verbs are buttons.
    fn hint(
        names: [&'static str; 2],
        between: &'static str,
        save: Option<Do>,
        cancel: Do,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let verb = |name: &'static str, label: &'static str, run: Do, cx: &mut Context<Self>| {
            div()
                .id(name)
                .debug_selector(move || name.to_owned())
                .text_color(theme::primary())
                .cursor_pointer()
                .hover(|s| s.underline())
                .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
                .child(label)
        };
        // A save that would be refused reads as plain text.
        let save = match save {
            Some(run) => verb(names[0], "save", run, cx).into_any_element(),
            None => div().child("save").into_any_element(),
        };
        div()
            .flex()
            .flex_wrap()
            .text_size(px(theme::TEXT_XS))
            .line_height(px(16.0))
            .text_color(theme::text_2())
            .child(SharedString::from("Enter to\u{a0}"))
            .child(save)
            .child(SharedString::from(format!(
                "\u{a0}·\u{a0}{between}Esc to\u{a0}"
            )))
            .child(verb(names[1], "cancel", cancel, cx))
    }

    fn counter(name: &'static str, counted: (String, bool)) -> gpui::Div {
        let (label, over) = counted;
        div()
            .debug_selector(move || name.to_owned())
            .text_size(px(theme::TEXT_XS))
            .line_height(px(16.0))
            .font_features(theme::tabular_nums())
            .text_color(if over {
                theme::danger()
            } else {
                theme::text_2()
            })
            .child(label)
    }

    fn foot() -> gpui::Div {
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x(px(12.0))
            .gap_y(px(4.0))
    }

    // ── The name ───────────────────────────────────────────────────────────

    pub(super) fn open_name_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self
            .app
            .read_model(cx, |m| m.name_of(&self.client).to_owned());
        let focus = self.make_name_editor(&name, cx);
        window.focus(&focus, cx);
        self.keep(ProfileDraft::Name(Some(name)), cx);
    }

    fn make_name_editor(&mut self, name: &str, cx: &mut Context<Self>) -> FocusHandle {
        // As large as the name it takes the place of.
        let input = Self::line_input(
            name,
            "Display name",
            Some(28.0),
            Self::save_name,
            |_, text, _| ProfileDraft::Name(Some(text)),
            cx,
        );
        let focus = input.focus_handle(cx);
        self.name_editor = Some(NameEditor { input });
        focus
    }

    fn save_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.name_editor else {
            return;
        };
        let name = editor.input.read(cx).text().trim().to_owned();
        // Nobody is without a name: the editor stays for another try.
        if name.is_empty() {
            return;
        }
        let same = self
            .app
            .read_model(cx, |m| m.name_of(&self.client) == name.as_str());
        if !same {
            self.app.act(Action::Me(MeAction::SetName(name)), cx);
        }
        self.close_name_editor(window, cx);
    }

    fn close_name_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_editor = None;
        self.keep(ProfileDraft::Name(None), cx);
        self.editor_closed(window, cx);
    }

    pub(super) fn render_name_editor(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let input = self.name_editor.as_ref()?.input.clone();
        let blank = input.read(cx).text().trim().is_empty();
        let hint = Self::hint(
            ["profile-name-save", "profile-name-cancel"],
            "",
            (!blank).then_some(Self::save_name as Do),
            Self::close_name_editor,
            cx,
        );
        Some(
            Self::closes_on_escape("profile-name-editor", Self::close_name_editor, cx)
                .w_full()
                .max_w(px(420.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(input)
                .child(hint)
                .into_any_element(),
        )
    }

    // ── The status message ─────────────────────────────────────────────────

    pub(super) fn open_status_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.app.read_model(cx, |m| {
            let extra = m.chat.extras.get(&self.client);
            extra
                .and_then(|extra| extra.status_message.clone())
                .unwrap_or_default()
        });
        // It begins on the first choice, whichever that is.
        let focus = self.make_status_editor(&message, ClearAfter::Keep, cx);
        window.focus(&focus, cx);
        self.keep(self.status_draft(message, None, cx), cx);
    }

    /// With this choice of when the message clears itself, or the first where that is not offered.
    fn make_status_editor(
        &mut self,
        message: &str,
        clear_after: ClearAfter,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        let expires = self.app.read_model(cx, |m| {
            let extra = m.chat.extras.get(&self.client);
            extra.and_then(|extra| extra.status_expires_at_ms)
        });
        let choices = clear_after_choices(expires, unix_now_ms());
        let chosen = choices
            .iter()
            .position(|(choice, _)| *choice == clear_after);
        let options = choices
            .iter()
            .enumerate()
            .map(|(at, (_, label))| SelectOption::new(at.to_string(), label.clone()))
            .collect();
        let model = SelectModel::new(options, Some(chosen.unwrap_or(0).to_string()));
        let changed = cx.weak_entity();
        let clear_after = cx.new(|cx| {
            Select::new(model, cx).on_change(move |id, _, cx| {
                let _ = changed.update(cx, |this, cx| {
                    let text = this.status_editor.as_ref();
                    let text = text.map(|editor| editor.input.read(cx).text().to_owned());
                    if let Some(text) = text {
                        this.keep(this.status_draft(text, Some(id), cx), cx);
                    }
                });
            })
        });
        let input = Self::line_input(
            message,
            "Status message",
            None,
            Self::save_status,
            |this, text, cx| this.status_draft(text, None, cx),
            cx,
        );
        let focus = input.focus_handle(cx);
        self.status_editor = Some(StatusEditor {
            input,
            clear_after,
            choices: choices.into_iter().map(|(choice, _)| choice).collect(),
        });
        focus
    }

    /// What the message's editor holds with this text. `chosen` is what its list was just set to,
    /// while that cannot be asked.
    fn status_draft(&self, text: String, chosen: Option<&str>, cx: &App) -> ProfileDraft {
        let clear_after = self.status_editor.as_ref().map(|editor| {
            let selected = || editor.clear_after.read(cx).selected_id();
            editor.choice(chosen.or_else(selected))
        });
        ProfileDraft::Status(clear_after.map(|clear_after| (text, clear_after)))
    }

    fn status_counter(&self, cx: &Context<Self>) -> (String, bool) {
        let limit = self.app.read_model(cx, |m| m.profile_limits().0);
        let text = self
            .status_editor
            .as_ref()
            .map_or("", |editor| editor.input.read(cx).text());
        text_counter(text, limit)
    }

    /// One that is too long stays open, to be shortened.
    fn save_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.status_editor else {
            return;
        };
        if self.status_counter(cx).1 {
            return;
        }
        let clear_after = editor.choice(editor.clear_after.read(cx).selected_id());
        let text = editor.input.read(cx).text().to_owned();
        self.app.act(
            Action::Me(MeAction::SaveStatusMessage { text, clear_after }),
            cx,
        );
        self.close_status_editor(window, cx);
    }

    fn close_status_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status_editor = None;
        self.keep(ProfileDraft::Status(None), cx);
        self.editor_closed(window, cx);
    }

    pub(super) fn render_status_editor(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let editor = self.status_editor.as_ref()?;
        let (input, clear_after) = (editor.input.clone(), editor.clear_after.clone());
        let counted = self.status_counter(cx);
        let hint = Self::hint(
            ["profile-message-save", "profile-message-cancel"],
            "",
            (!counted.1).then_some(Self::save_status as Do),
            Self::close_status_editor,
            cx,
        );
        let aside = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(12.0))
            .gap_y(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(theme::TEXT_XS))
                    .text_color(theme::text_2())
                    .child("Clear after")
                    .child(named("profile-clear-after", clear_after).w(px(140.0))),
            )
            .child(Self::counter("profile-message-count", counted));
        Some(
            Self::closes_on_escape("profile-message-editor", Self::close_status_editor, cx)
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(input)
                .child(Self::foot().child(hint).child(aside))
                .into_any_element(),
        )
    }

    // ── The About me ───────────────────────────────────────────────────────

    pub(super) fn open_about_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let about = self.app.read_model(cx, |m| {
            let extra = m.chat.extras.get(&self.client);
            extra
                .and_then(|extra| extra.about.clone())
                .unwrap_or_default()
        });
        let input = self.make_about_editor(&about, window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
        self.keep(ProfileDraft::About(Some(about)), cx);
    }

    fn make_about_editor(
        &mut self,
        about: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<MultiLineInput> {
        let names = self.names.clone();
        let input = cx.new(|cx| {
            MultiLineInput::new(window, cx)
                .placeholder("About")
                .names(move |id| names.get(id).cloned())
                .with_wire(about)
        });
        cx.subscribe_in(
            &input,
            window,
            |this, input, event, window, cx| match event {
                MultiLineInputEvent::Submit => this.save_about(window, cx),
                MultiLineInputEvent::Escape => this.close_about_editor(window, cx),
                MultiLineInputEvent::Changed => {
                    let about = input.read(cx).wire();
                    this.keep(ProfileDraft::About(Some(about)), cx);
                    cx.notify();
                }
                _ => {}
            },
        )
        .detach();
        self.about_editor = Some(AboutEditor {
            input: input.clone(),
        });
        cx.notify();
        input
    }

    /// The count under the editor. A server that names no limit has none to count against.
    pub(super) fn about_counter(&self, cx: &Context<Self>) -> Option<(String, bool)> {
        let limit = self.app.read_model(cx, |m| m.profile_limits().1)?;
        let editor = self.about_editor.as_ref()?;
        Some(text_counter(&editor.input.read(cx).wire(), limit))
    }

    /// One that is too long stays open, to be shortened.
    fn save_about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.about_editor else {
            return;
        };
        if self.about_counter(cx).is_some_and(|(_, over)| over) {
            return;
        }
        let about = editor.input.read(cx).message();
        let same = self.app.read_model(cx, |m| {
            let held = m.chat.extras.get(&self.client);
            held.and_then(|extra| extra.about.as_deref()).unwrap_or("") == about
        });
        if !same {
            self.app.act(Action::Me(MeAction::SetAbout(about)), cx);
        }
        self.close_about_editor(window, cx);
    }

    fn close_about_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.about_editor = None;
        self.keep(ProfileDraft::About(None), cx);
        self.editor_closed(window, cx);
    }

    pub(super) fn render_about_editor(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = &self.about_editor else {
            return div().into_any_element();
        };
        let counted = self.about_counter(cx);
        let over = counted.as_ref().is_some_and(|(_, over)| *over);
        let focus = editor.input.focus_handle(cx);
        let hint = Self::hint(
            ["profile-about-save", "profile-about-cancel"],
            "Shift+Enter for a new line\u{a0}·\u{a0}",
            (!over).then_some(Self::save_about as Do),
            Self::close_about_editor,
            cx,
        );
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .id("profile-about-editor")
                    .debug_selector(|| "profile-about-editor".to_owned())
                    .w_full()
                    // Five lines, and as many more as are written.
                    .min_h(px(122.0))
                    .px(px(12.0))
                    .py(px(10.0))
                    .rounded(px(theme::RADIUS_SM))
                    .bg(theme::well())
                    .border_1()
                    .border_color(if over {
                        theme::danger()
                    } else {
                        theme::primary()
                    })
                    .cursor(CursorStyle::IBeam)
                    // The frame round the text is a way into it too.
                    .on_click(move |_, window, cx| window.focus(&focus, cx))
                    .child(editor.input.clone()),
            )
            .child(
                Self::foot()
                    .child(hint)
                    .children(counted.map(|c| Self::counter("profile-about-count", c))),
            )
            .into_any_element()
    }

    // ── A poke's note ──────────────────────────────────────────────────────

    pub(super) fn open_poke(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.make_poke("", cx);
        window.focus(&focus, cx);
        let client = self.client.clone();
        self.keep(ProfileDraft::Poke(client, Some(String::new())), cx);
    }

    fn make_poke(&mut self, note: &str, cx: &mut Context<Self>) -> FocusHandle {
        let input = Self::line_input(
            note,
            "Add a message (optional)",
            None,
            Self::send_poke,
            |this, note, _| ProfileDraft::Poke(this.client.clone(), Some(note)),
            cx,
        );
        let focus = input.focus_handle(cx);
        self.poke = Some(input);
        focus
    }

    fn send_poke(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.poke else {
            return;
        };
        let (client, note) = (self.client.clone(), input.read(cx).text().to_owned());
        self.app
            .act(Action::Chat(ChatAction::Poke { client, note }), cx);
        self.close_poke(window, cx);
    }

    fn close_poke(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.poke = None;
        self.keep(ProfileDraft::Poke(self.client.clone(), None), cx);
        self.editor_closed(window, cx);
    }

    /// In the place of the Poke button.
    pub(super) fn render_poke(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let input = self.poke.clone()?;
        let this = cx.weak_entity();
        let send = IconButton::new("profile-poke-send-button", Icon::HandFinger)
            .variant(ButtonVariant::Primary)
            .size(px(34.0))
            .icon_size(px(16.0))
            .on_click(move |window, cx| {
                let _ = this.update(cx, |this, cx| this.send_poke(window, cx));
            });
        Some(
            Self::closes_on_escape("profile-poke-note", Self::close_poke, cx)
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(div().w(px(200.0)).child(input))
                .child(
                    named("profile-poke-send", send)
                        .id("profile-poke-send-tip")
                        .pylon_tooltip("Send poke"),
                )
                .into_any_element(),
        )
    }

    /// Whether the message's editor stands where the message was.
    pub(super) fn edits_status(&self, view: &ProfileView) -> bool {
        view.is_self && self.status_editor.is_some()
    }
}
