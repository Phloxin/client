// The dialog of a file that waits in the composer: what it is, its name, its description, and
// whether people outside of the channel can open it. Over the whole window, but drawn by the
// composer the file waits in.
//
// Reads `m.chat.file_edit`, the file in `m.chat.pending_files(channel)`, `m.chat.limits`.
//
// Sends `ChatAction::{SaveFile, CancelFileEdit}`.

use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, DevicePixels, Entity, EntityId, FocusHandle, Focusable as _,
    FontWeight, KeyDownEvent, ListAlignment, ListState, MouseButton, ObjectFit, ScrollHandle,
    SharedString, Size, Window, anchored, div, img, list, point, prelude::*, px,
};
use pylon_call_api::ChannelId;
use pylon_chat_api::AttachmentKind;
use pylon_client_state::{
    Action, Changed, ChatAction, ClientModel,
    chat::{
        desk::{
            PendingFile, check_attachment_description, check_attachment_name, composer_kind,
            extension_label, format_bytes, preview_kind, show_description_counter, split_file_name,
        },
        layout::{Content, PaneId},
    },
};
use pylon_ui::{
    Icon, code_font, theme,
    widgets::{Button, ButtonVariant, Modal, Scrollbar, TextInput, TextInputModel},
};

use super::{strip::WaitingStrip, waiting_picture};
use crate::{
    app::{PictureState, TextState},
    views::connection::ViewApp,
};

const WIDTH: f32 = 440.0;
/// The room the picture or text gets, inside its frame.
const PREVIEW_HEIGHT: f32 = 238.0;
const PREVIEW_MIN_HEIGHT: f32 = 96.0;
/// What of the window the dialog leaves free, and what its title and buttons take of it.
const WINDOW_MARGIN: f32 = 48.0;
const TITLE_AND_BUTTONS: f32 = 110.0;
/// A longer line is laid out in parts: any of it shown lays out all of it.
const LINE_MAX_CHARS: usize = 2000;

const HELP_PRIVATE: &str = "Only people in this channel can open it.";
const HELP_PUBLIC: &str = "Anyone with the link can open it, no account needed.";

/// The start of a text file.
#[derive(Clone)]
enum Text {
    Reading,
    Lines {
        lines: Arc<Vec<SharedString>>,
        state: ListState,
        /// The file goes on after them.
        cut: bool,
    },
    Unreadable,
}

/// The dialog while it is open.
struct Open {
    file: PendingFile,
    modal: Entity<Modal>,
    name: Entity<TextInput>,
    description: Entity<TextInput>,
    public: bool,
    visibility: FocusHandle,
    cancel: FocusHandle,
    save: FocusHandle,
    text: Option<Text>,
    scroll: ScrollHandle,
}

pub(super) struct FileDialog {
    app: ViewApp,
    pane: PaneId,
    channel: ChannelId,
    strip: Entity<WaitingStrip>,
    open: Option<Open>,
}

/// The file whose dialog is to be drawn for `channel` in `pane`: with the chat in both panes, the
/// first of them has it.
pub(super) fn edited(m: &ClientModel, channel: &ChannelId, pane: PaneId) -> Option<PendingFile> {
    let edit = m.chat.file_edit.as_ref()?;
    let chat = Content::Chat(channel.clone());
    let layout = &m.chat.layout;
    let first = layout.panes().iter().find(|pane| {
        layout
            .front_tab(pane)
            .is_some_and(|tab| tab.content == chat)
    });
    let ours = &edit.channel == channel && first.is_some_and(|first| first.id == pane);
    ours.then(|| {
        let files = m.chat.pending_files(channel);
        files.iter().find(|file| file.id == edit.file).cloned()
    })?
}

impl FileDialog {
    pub(super) fn new(
        app: ViewApp,
        pane: PaneId,
        channel: ChannelId,
        strip: Entity<WaitingStrip>,
        cx: &mut Context<Self>,
    ) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::COMPOSER) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            pane,
            channel,
            strip,
            open: None,
        }
    }

    // ── Opening and closing ────────────────────────────────────────────────

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self
            .app
            .read_model(cx, |m| edited(m, &self.channel, self.pane));
        let shown = self.open.as_ref().map(|open| open.file.id);
        if wanted.as_ref().map(|file| file.id) == shown {
            return;
        }
        if let Some(open) = self.open.take() {
            // Closed by its own Escape or a press outside, it gave the keyboard back already.
            open.modal
                .update(cx, |modal, cx| modal.close(true, window, cx));
        }
        if let Some(file) = wanted {
            self.open = Some(self.open_for(file, window, cx));
        }
    }

    fn open_for(&self, file: PendingFile, window: &mut Window, cx: &mut Context<Self>) -> Open {
        // Ready to rename: the name without its extension is selected.
        let mut model = TextInputModel::new().with_text(file.name.clone());
        model.move_to(0);
        model.select_to(split_file_name(&file.name).0.len());
        let field = |model: TextInputModel, cx: &mut Context<Self>| {
            let (changed, submitted) = (cx.weak_entity(), cx.weak_entity());
            cx.new(|cx| {
                TextInput::new(cx)
                    .with_model(model)
                    .on_change(move |_, _, cx| {
                        let _ = changed.update(cx, |_, cx| cx.notify());
                    })
                    .on_submit(move |_, window, cx| {
                        // The field is still being updated, and saving reads it.
                        let dialog = submitted.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = dialog.update(cx, |dialog, cx| dialog.save(cx));
                        });
                    })
            })
        };
        let name = field(model, cx);
        let description = field(
            TextInputModel::new()
                .with_text(file.description.clone())
                .with_placeholder("Describe this file (alt text)"),
            cx,
        );
        let [visibility, cancel, save] = [(); 3].map(|()| cx.focus_handle().tab_stop(true));
        let ring = vec![
            name.focus_handle(cx),
            description.focus_handle(cx),
            visibility.clone(),
            cancel.clone(),
            save.clone(),
        ];
        let [body, footer, cancelled] = [(); 3].map(|()| cx.weak_entity());
        let modal = cx.new(|cx| {
            Modal::new("Edit attachment", cx)
                .width(px(WIDTH))
                .focus_ring(ring)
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
                    let _ = cancelled.update(cx, |dialog, cx| {
                        dialog.act(ChatAction::CancelFileEdit, cx);
                    });
                })
        });
        let back_to = self
            .strip
            .update(cx, |strip, cx| strip.focus_of(file.id, cx));
        modal.update(cx, |modal, cx| {
            modal.open(0, Some(back_to), window, cx);
        });

        let shows_text = composer_kind(&file.content_type) == AttachmentKind::File
            && preview_kind(&file.name, &file.content_type).is_some();
        Open {
            public: file.public,
            modal,
            name,
            description,
            visibility,
            cancel,
            save,
            text: shows_text.then_some(Text::Reading),
            scroll: ScrollHandle::new(),
            file,
        }
    }

    /// Takes the text over once the program has read it. Until then it draws this dialog anew.
    fn take_text(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &mut self.open else { return };
        if !matches!(open.text, Some(Text::Reading)) {
            return;
        }
        match waiting_text(&self.app, cx.entity_id(), &self.channel, open.file.id, cx) {
            TextState::Loading => {}
            TextState::Failed(_) => open.text = Some(Text::Unreadable),
            TextState::Ready(text) => {
                let lines = lines_of(&text.text);
                open.text = Some(Text::Lines {
                    state: ListState::new(lines.len(), ListAlignment::Top, px(200.0)),
                    lines: Arc::new(lines),
                    cut: text.cut,
                });
            }
        }
    }

    fn act(&self, action: ChatAction, cx: &mut App) {
        self.app.act(Action::Chat(action), cx);
    }

    /// Why the name and the description would be refused as they stand.
    fn refusals(&self, open: &Open, cx: &App) -> [Option<String>; 2] {
        let (name, description) = (open.name.read(cx).text(), open.description.read(cx).text());
        self.app.read_model(cx, |m| {
            let limits = m.chat.limits.as_ref();
            [
                check_attachment_name(limits, name).err(),
                check_attachment_description(limits, description).err(),
            ]
        })
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(open) = &self.open else { return };
        if self.refusals(open, cx).iter().any(Option::is_some) {
            return;
        }
        let action = ChatAction::SaveFile {
            name: open.name.read(cx).text().to_owned(),
            description: open.description.read(cx).text().to_owned(),
            public: open.public,
        };
        self.act(action, cx);
    }

    fn choose(&mut self, public: bool, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.open {
            open.public = public;
            cx.notify();
        }
    }

    // ── Drawing ────────────────────────────────────────────────────────────

    fn render_preview(&self, open: &Open, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let file = &open.file;
        if composer_kind(&file.content_type) == AttachmentKind::Image {
            let (width, height) = (WIDTH - 38.0, PREVIEW_HEIGHT);
            let pixels = |side: f32| DevicePixels((side * window.scale_factor()).ceil() as i32);
            let shown_in = Size::new(pixels(width), pixels(height));
            let view = cx.entity_id();
            match waiting_picture(&self.app, view, &self.channel, file.id, shown_in, cx) {
                PictureState::Ready(picture) => {
                    let (w, h) = (picture.width.max(1) as f32, picture.height.max(1) as f32);
                    let scale = (width / w).min(height / h).min(1.0);
                    return img(picture.image)
                        .id("file-dialog-picture")
                        .debug_selector(|| "file-dialog-picture".to_string())
                        .w(px(w * scale))
                        .h(px(h * scale))
                        .rounded(px(theme::RADIUS_LG - 1.0))
                        .object_fit(ObjectFit::Contain)
                        .into_any_element();
                }
                PictureState::Loading => {
                    return div().h(px(PREVIEW_MIN_HEIGHT)).into_any_element();
                }
                PictureState::TooLarge | PictureState::Failed(_) => {}
            }
        }
        match &open.text {
            Some(Text::Reading) => div().h(px(PREVIEW_MIN_HEIGHT)).into_any_element(),
            Some(Text::Unreadable) => div()
                .px(px(16.0))
                .py(px(24.0))
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_muted())
                .child("This file could not be read.")
                .into_any_element(),
            Some(Text::Lines { lines, state, cut }) => render_text(lines, state, *cut, cx),
            None => div()
                .px(px(16.0))
                .pt(px(22.0))
                .pb(px(18.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(2.0))
                .child(
                    div()
                        .mb(px(6.0))
                        .child(glyph(file).render(px(44.0), theme::text_3())),
                )
                .child(
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_2())
                        .child(type_label(file)),
                )
                .child(
                    div()
                        .text_size(px(theme::TEXT_XS))
                        .text_color(theme::text_muted())
                        .child(format_bytes(file.size)),
                )
                .into_any_element(),
        }
    }

    fn render_visibility(
        &self,
        open: &Open,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let public = open.public;
        let ringed = open.visibility.is_focused(window) && window.last_input_was_keyboard();
        let half = |to: bool, icon: Icon, label: &'static str| {
            let chosen = to == public;
            let color = if chosen {
                theme::text()
            } else {
                theme::text_2()
            };
            let id = if to {
                "file-dialog-public"
            } else {
                "file-dialog-private"
            };
            div()
                .id(id)
                .debug_selector(move || format!("{id}{}", if chosen { "-chosen" } else { "" }))
                .flex_1()
                .h(px(28.0))
                .rounded(px(7.0))
                .when(chosen, |el| {
                    el.bg(theme::surface()).shadow(theme::shadow_1())
                })
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .text_size(px(theme::TEXT_SM))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .hover(|style| style.text_color(theme::text()))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |dialog, _, _, cx| dialog.choose(to, cx)),
                )
                .child(icon.render(px(14.0), color))
                .child(label)
        };
        let [private, shared] = [
            half(false, Icon::Lock, "Private"),
            half(true, Icon::World, "Public"),
        ];
        div()
            .id("file-dialog-visibility")
            .track_focus(&open.visibility)
            .w_full()
            .p(px(3.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(gpui::Hsla::from(theme::well()).opacity(0.8))
            .border_1()
            .border_color(if ringed {
                theme::focus_ring()
            } else {
                theme::hairline()
            })
            .flex()
            .gap(px(2.0))
            .on_key_down(cx.listener(move |dialog, event: &KeyDownEvent, _, cx| {
                if matches!(
                    event.keystroke.key.as_str(),
                    "left" | "right" | "up" | "down"
                ) {
                    cx.stop_propagation();
                    dialog.choose(!public, cx);
                }
            }))
            .child(private)
            .child(shared)
            .into_any_element()
    }

    fn render_body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.open else {
            return div().into_any_element();
        };
        let [bad_name, bad_description] = self.refusals(open, cx);
        // A field frames itself in red while what it holds would be refused.
        let fields = [
            (&open.name, &bad_name),
            (&open.description, &bad_description),
        ];
        for (field, bad) in fields {
            field.update(cx, |field, cx| field.set_invalid(bad.is_some(), cx));
        }
        let (max_description, refused) = self.app.read_model(cx, |m| {
            let limits = m.chat.limits.as_ref();
            (
                limits.and_then(|limits| limits.attachment_description_chars),
                m.chat
                    .file_edit
                    .as_ref()
                    .and_then(|edit| edit.error.clone()),
            )
        });
        let length = open.description.read(cx).text().chars().count();
        let counter = max_description
            .filter(|&max| show_description_counter(length, max))
            .map(|max| {
                div()
                    .text_size(px(theme::TEXT_XS))
                    .font_features(theme::tabular_nums())
                    .text_color(if bad_description.is_some() {
                        theme::danger()
                    } else {
                        theme::text_muted()
                    })
                    .child(format!("{length}/{max}"))
                    .into_any_element()
            });
        // What the fields themselves show wrong need not be said twice.
        let refused = refused.filter(|_| bad_name.is_none() && bad_description.is_none());

        let preview = div()
            .w_full()
            .min_h(px(PREVIEW_MIN_HEIGHT))
            .rounded(px(theme::RADIUS_LG))
            .overflow_hidden()
            .bg(theme::well())
            .border_1()
            .border_color(theme::hairline())
            .flex()
            .items_center()
            .justify_center()
            .child(self.render_preview(open, window, cx));
        let about = div()
            .mt(px(6.0))
            .text_size(px(theme::TEXT_XS))
            .text_color(theme::text_muted())
            .child(format!(
                "{} · {}",
                format_bytes(open.file.size),
                type_label(&open.file)
            ));
        let visibility = self.render_visibility(open, window, cx);
        let help = if open.public {
            HELP_PUBLIC
        } else {
            HELP_PRIVATE
        };
        let room = f32::from(window.viewport_size().height) - WINDOW_MARGIN - TITLE_AND_BUTTONS;
        let content = div()
            .id("file-dialog")
            .debug_selector(|| "file-dialog".to_string())
            .max_h(px(room.max(120.0)))
            .overflow_y_scroll()
            .track_scroll(&open.scroll)
            .flex()
            .flex_col()
            .child(preview.flex_none())
            .child(about.flex_none())
            .child(field("Name", None, open.name.clone(), bad_name.or(refused)))
            .child(field(
                "Description",
                counter,
                open.description.clone(),
                bad_description,
            ))
            .child(field("Visibility", None, visibility, None))
            .child(
                div()
                    .flex_none()
                    .mt(px(5.0))
                    .text_size(px(theme::TEXT_SM))
                    .line_height(theme::line_height_for(theme::TEXT_SM, 1.4))
                    .text_color(theme::text_3())
                    .child(help),
            );
        div()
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
                        Scrollbar::new("file-dialog-bar", open.scroll.clone()).parent_hovered(true),
                    ),
            )
            .into_any_element()
    }

    fn render_buttons(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = &self.open else {
            return div().into_any_element();
        };
        let refused = self.refusals(open, cx).iter().any(Option::is_some);
        let [cancel, save] = [(); 2].map(|()| cx.weak_entity());
        div()
            .flex()
            .gap(px(theme::SPACE_2))
            .child(
                div().debug_selector(|| "file-dialog-cancel".into()).child(
                    Button::new("file-dialog-cancel", "Cancel")
                        .variant(ButtonVariant::Secondary)
                        .focus_handle(open.cancel.clone())
                        .on_click(move |_, cx| {
                            let _ = cancel.update(cx, |dialog, cx| {
                                dialog.act(ChatAction::CancelFileEdit, cx);
                            });
                        }),
                ),
            )
            .child(
                div().debug_selector(|| "file-dialog-save".into()).child(
                    Button::new("file-dialog-save", "Save")
                        .variant(ButtonVariant::Primary)
                        .disabled(refused)
                        .focus_handle(open.save.clone())
                        .on_click(move |_, cx| {
                            let _ = save.update(cx, |dialog, cx| dialog.save(cx));
                        }),
                ),
            )
            .into_any_element()
    }
}

/// A label, what is under it, and why that would be refused.
fn field(
    label: &'static str,
    counter: Option<AnyElement>,
    content: impl IntoElement,
    refusal: Option<String>,
) -> impl IntoElement {
    div()
        .flex_none()
        .mt(px(14.0))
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
        .children(refusal.map(|refusal| {
            div()
                .debug_selector(|| "file-dialog-refusal".to_string())
                .text_size(px(theme::TEXT_SM))
                .line_height(theme::line_height_for(theme::TEXT_SM, 1.35))
                .text_color(theme::danger())
                .child(refusal)
        }))
}

fn render_text(
    lines: &Arc<Vec<SharedString>>,
    state: &ListState,
    truncated: bool,
    cx: &App,
) -> AnyElement {
    let lines = Arc::clone(lines);
    let line_height = theme::line_height_for(theme::TEXT_SM, 1.5);
    let count = lines.len();
    let text = list(state.clone(), move |at, _, _| {
        div()
            .w_full()
            .px(px(12.0))
            .when(at == 0, |el| el.pt(px(10.0)))
            .when(at + 1 == count, |el| el.pb(px(10.0)))
            .min_h(line_height)
            .child(lines[at].clone())
            .into_any_element()
    });
    // A short text takes only the room it needs; wrapped lines can make it scroll all the same.
    let height = (count as f32 * f32::from(line_height) + 20.0).clamp(
        PREVIEW_MIN_HEIGHT,
        PREVIEW_HEIGHT - if truncated { 24.0 } else { 0.0 },
    );
    div()
        .debug_selector(|| "file-dialog-text".to_string())
        .w_full()
        .child(
            div()
                .w_full()
                .h(px(height))
                .font(code_font(cx))
                .text_size(px(theme::TEXT_SM))
                .line_height(line_height)
                .text_color(theme::text_2())
                .child(text.size_full()),
        )
        .when(truncated, |el| {
            el.child(
                div()
                    .h(px(24.0))
                    .px(px(12.0))
                    .border_t_1()
                    .border_color(theme::hairline())
                    .flex()
                    .items_center()
                    .text_size(px(theme::TEXT_XS))
                    .text_color(theme::text_muted())
                    .child("Showing the first 64 KB"),
            )
        })
        .into_any_element()
}

fn glyph(file: &PendingFile) -> Icon {
    match composer_kind(&file.content_type) {
        AttachmentKind::Video => Icon::Movie,
        AttachmentKind::Image => Icon::PhotoOff,
        _ => Icon::FileText,
    }
}

/// What the file is. The type that stands for "unknown" says less than its extension does.
fn type_label(file: &PendingFile) -> String {
    if !matches!(file.content_type.as_str(), "" | "application/octet-stream") {
        return file.content_type.clone();
    }
    match extension_label(&file.name) {
        Some(ext) => format!("{ext} file"),
        None => "Unknown type".to_owned(),
    }
}

/// The start of a file that waits in a composer.
fn waiting_text(
    app: &ViewApp,
    view: EntityId,
    channel: &ChannelId,
    file: u64,
    cx: &mut App,
) -> TextState {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.waiting_text(view, channel, file, cx)),
        #[cfg(test)]
        ViewApp::Test(store) => {
            let waiting = store.read(cx).model.chat.pending_files(channel);
            let found = waiting.iter().find(|held| held.id == file);
            match found.map(|file| crate::app::start_of(&file.source)) {
                Some(Ok(text)) => TextState::Ready(text),
                _ => TextState::Failed("it cannot be read".into()),
            }
        }
    }
}

/// The lines of a text, a very long one in parts.
fn lines_of(text: &str) -> Vec<SharedString> {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let mut line = line.replace('\t', "    ").replace('\r', " ");
        while let Some((at, _)) = line.char_indices().nth(LINE_MAX_CHARS) {
            let rest = line.split_off(at);
            lines.push(line.into());
            line = rest;
        }
        lines.push(line.into());
    }
    if lines.len() > 1
        && lines
            .last()
            .is_some_and(|line: &SharedString| line.is_empty())
    {
        lines.pop();
    }
    lines
}

impl Render for FileDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow(window, cx);
        self.take_text(cx);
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
mod tests {
    use super::*;

    #[test]
    fn a_line_break_at_the_very_end_starts_no_line() {
        assert_eq!(lines_of("a line\r\nan"), ["a line", "an"]);
        assert_eq!(lines_of("one\n\n"), ["one", ""]);
        assert_eq!(lines_of(""), [""]);
    }

    #[test]
    fn a_very_long_line_comes_in_parts_that_make_the_whole() {
        let long = "é".repeat(LINE_MAX_CHARS * 2 + 5);
        let lines = lines_of(&long);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines.concat(), long);
    }
}
