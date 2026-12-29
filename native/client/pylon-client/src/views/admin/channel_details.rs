// A channel's details: its picture and name, its description, how many are in it and may be, and what
// is set on it for roles and people (`permissions.rs`).
//
// Reads `m.channel_details(&channel)` and `m.channel_editor(&channel, field)`: what is typed is the
// model's, so an editor is open again as it was when the page comes back to the front. Sends
// `OpenEditor`, `TypeEditor`, `SaveEditor`, `CloseEditor` and `Ask(EditChannel)` for the picture.

use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, Context, CursorStyle, Div, Entity, FocusHandle, Focusable, FontWeight, ImageId,
    KeyDownEvent, MouseButton, MouseDownEvent, ObjectFit, RenderImage, Rgba, SharedString, Window,
    anchored, deferred, div, img, linear_color_stop, linear_gradient, point, prelude::*, px,
};
use pylon_chat_api::{AdminAsk, ChannelEdit, ChannelId, ClientId};
use pylon_client_state::{
    Action, Changed, TabAction,
    admin::{AdminAction, ChannelDetails, ChannelEditor, ChannelField, channel::limit_note},
    chat::layout::PaneId,
};
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{
        ContextMenu, MenuAnchor, PylonTooltipExt, TextInput,
        markdown_view::{
            MarkdownEvent, MarkdownLook, MarkdownOptions, MarkdownSelection, MarkdownView,
            PreparedMarkdown,
        },
        multi_line_input::{MultiLineInput, MultiLineInputEvent},
        viewers::{ImageItem, ImageViewer, ImageViewerEvent, PictureState},
    },
};

use super::{
    HEAD_SIGN, Scrolled, act, head_card, head_name, head_sign, heading, page,
    permissions::PermissionsView, placeholder, quiet_button, section, summary,
};
use crate::views::{
    attachment_inline::attachments::calls, connection::ViewApp, crop_dialog::pick_picture, menus,
};

/// The picture's most vivid colour, and all of them mixed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Colors {
    pub(super) vivid: Rgba,
    pub(super) average: Rgba,
}

/// From a grid of the pixels that are not mostly transparent. `None` where there are none.
pub(super) fn colors_of(image: &RenderImage) -> Option<Colors> {
    const GRID: usize = 16;
    let size = image.size(0);
    let (width, height) = (size.width.0 as usize, size.height.0 as usize);
    let pixels = image.as_bytes(0)?;
    let (mut sum, mut count) = ([0_u32; 3], 0_u32);
    let mut vivid = ([0; 3], None);
    for y in 0..GRID {
        for x in 0..GRID {
            let (column, row) = ((2 * x + 1) * width / 32, (2 * y + 1) * height / 32);
            let at = (row * width + column) * 4;
            let Some(&[b, g, r, a]) = pixels.get(at..at + 4) else {
                continue;
            };
            if a < 128 {
                continue;
            }
            let color = [r, g, b].map(u32::from);
            count += 1;
            for (sum, part) in sum.iter_mut().zip(color) {
                *sum += part;
            }
            let (most, least) = (r.max(g).max(b), r.min(g).min(b));
            let score = u32::from(most - least) * u32::from(most);
            if vivid.1.is_none_or(|best| score > best) {
                vivid = (color, Some(score));
            }
        }
    }
    let color = |parts: [u32; 3], of: u32| {
        let [r, g, b] = parts.map(|part| part as f32 / of as f32 / 255.0);
        Rgba { r, g, b, a: 1.0 }
    };
    (count > 0).then(|| Colors {
        vivid: color(vivid.0, 1),
        average: color(sum, count),
    })
}

/// An open line of text with what the model said of it when it was last drawn.
struct Line {
    input: Entity<TextInput>,
    saving: bool,
}

pub(crate) struct ChannelDetailsView {
    app: ViewApp,
    pane: PaneId,
    channel: ChannelId,
    focus: FocusHandle,
    scrolled: Scrolled,
    name: Option<Line>,
    limit: Option<Line>,
    description: Option<Entity<MultiLineInput>>,
    /// Everybody's name by id, for the mentions in the description.
    names: Rc<HashMap<String, String>>,
    selection: MarkdownSelection,
    prepared: Option<(String, Arc<PreparedMarkdown>)>,
    colors: Option<(ImageId, Option<Colors>)>,
    picture_menu: Entity<ContextMenu>,
    viewer: Option<Entity<ImageViewer>>,
    permissions: Entity<PermissionsView>,
    /// A frame has been drawn: an editor that opens from now on was asked for here.
    shown: bool,
}

impl ChannelDetailsView {
    pub(crate) fn new(
        app: ViewApp,
        pane: PaneId,
        channel: ChannelId,
        cx: &mut Context<Self>,
    ) -> Self {
        app.subscribe(cx, |this, changed, cx| {
            let shown = Changed::ADMIN | Changed::ROSTER | Changed::SIDEBAR;
            if changed.intersects(shown) {
                if changed.intersects(Changed::SIDEBAR) {
                    this.follow_names(cx);
                }
                cx.notify();
            }
        })
        .detach();
        let chosen = cx.weak_entity();
        let picture_menu = cx.new(|cx| {
            ContextMenu::new(cx).on_action(move |id, _, cx| {
                let _ = chosen.update(cx, |this, cx| match id {
                    "replace" => this.pick_icon(cx),
                    _ => this.set_icon(None, cx),
                });
            })
        });
        let permissions = {
            let (app, channel) = (app.clone(), channel.clone());
            cx.new(|cx| PermissionsView::new(app, channel, cx))
        };
        let mut this = Self {
            app,
            pane,
            channel,
            focus: cx.focus_handle(),
            scrolled: Scrolled::default(),
            name: None,
            limit: None,
            description: None,
            names: Rc::default(),
            selection: MarkdownSelection::new(cx),
            prepared: None,
            colors: None,
            picture_menu,
            viewer: None,
            permissions,
            shown: false,
        };
        this.follow_names(cx);
        this
    }

    fn follow_names(&mut self, cx: &mut Context<Self>) {
        let names = self.app.read_model(cx, |m| {
            let clients = &m.core.directory.clients;
            let same = clients.len() == self.names.len()
                && clients
                    .iter()
                    .all(|(id, info)| self.names.get(id.as_str()) == Some(&info.name));
            (!same).then(|| {
                clients
                    .iter()
                    .map(|(id, info)| (id.as_str().to_owned(), info.name.clone()))
                    .collect::<HashMap<_, _>>()
            })
        });
        if let Some(names) = names {
            self.names = Rc::new(names);
            if let Some(input) = &self.description {
                let names = Rc::clone(&self.names);
                input.update(cx, |input, cx| {
                    input.set_names(move |id| names.get(id).cloned(), cx);
                });
            }
        }
    }

    // ── The editors ────────────────────────────────────────────────────────

    fn open(&self, field: ChannelField, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        act(&self.app, AdminAction::OpenEditor { channel, field }, cx);
    }

    fn save(&self, field: ChannelField, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        act(&self.app, AdminAction::SaveEditor { channel, field }, cx);
    }

    fn cancel(&self, field: ChannelField, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        act(&self.app, AdminAction::CloseEditor { channel, field }, cx);
    }

    /// A line of text that tells the model what is typed, with all of it selected.
    fn line_input(
        &self,
        field: ChannelField,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TextInput> {
        let (typed, submitted) = (cx.weak_entity(), cx.weak_entity());
        cx.new(|cx| {
            let mut input = TextInput::new(cx)
                .text_size(match field {
                    ChannelField::Name => theme::TEXT_LG,
                    _ => theme::TEXT_SM,
                })
                .on_change(move |text, _, cx| {
                    let text = text.to_owned();
                    let _ = typed.update(cx, |this, cx| {
                        let action = AdminAction::TypeEditor {
                            channel: this.channel.clone(),
                            field,
                            text,
                        };
                        act(&this.app, action, cx);
                    });
                })
                .on_submit(move |_, window, cx| {
                    let submitted = submitted.clone();
                    // The field is in the middle of its own key.
                    window.defer(cx, move |_, cx| {
                        let _ = submitted.update(cx, |this, cx| this.save(field, cx));
                    });
                });
            input.set_text(text, cx);
            input.model.select_all();
            input
        })
    }

    /// Opens, holds and closes the fields as the model has them open. One that opens gets the
    /// keyboard, also after the server refused what it held; one that closes gives it to the page.
    fn follow_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let leads = self
            .app
            .read_model(cx, |m| m.chat.layout.active_pane_id() == self.pane);
        let takes = self.shown || leads;
        for field in [ChannelField::Name, ChannelField::UserLimit] {
            let editor = self.editor(field, cx);
            let slot = match field {
                ChannelField::Name => &mut self.name,
                _ => &mut self.limit,
            };
            let held = slot.take();
            let line = match (editor, held) {
                (Some(editor), Some(mut line)) => {
                    if line.saving != editor.saving {
                        line.saving = editor.saving;
                        line.input
                            .update(cx, |input, cx| input.set_disabled(editor.saving, cx));
                        // Where Escape finds the page while it waits.
                        let focus = if editor.saving {
                            self.focus.clone()
                        } else {
                            line.input.focus_handle(cx)
                        };
                        window.focus(&focus, cx);
                    }
                    let wrong = editor.error.is_some();
                    line.input
                        .update(cx, |input, cx| input.set_invalid(wrong, cx));
                    Some(line)
                }
                (Some(editor), None) => {
                    let input = self.line_input(field, &editor.text, cx);
                    if takes {
                        window.focus(&input.focus_handle(cx), cx);
                    }
                    Some(Line {
                        input,
                        saving: false,
                    })
                }
                (None, Some(line)) => {
                    if line.input.focus_handle(cx).is_focused(window) {
                        window.focus(&self.focus, cx);
                    }
                    None
                }
                (None, None) => None,
            };
            match field {
                ChannelField::Name => self.name = line,
                _ => self.limit = line,
            }
        }
        match (
            self.editor(ChannelField::Description, cx),
            self.description.take(),
        ) {
            (Some(editor), None) => {
                let input = self.description_input(&editor.text, window, cx);
                if takes {
                    input.update(cx, |input, cx| input.focus(window, cx));
                }
                self.description = Some(input);
            }
            (Some(editor), Some(input)) => {
                input.update(cx, |input, cx| {
                    if input.is_disabled() != editor.saving {
                        input.set_disabled(editor.saving, window, cx);
                        if !editor.saving {
                            input.focus(window, cx);
                        }
                    }
                });
                if editor.saving && input.focus_handle(cx).is_focused(window) {
                    window.focus(&self.focus, cx);
                }
                self.description = Some(input);
            }
            (None, Some(input)) if input.focus_handle(cx).is_focused(window) => {
                window.focus(&self.focus, cx);
            }
            (None, _) => {}
        }
        self.shown = true;
    }

    fn editor(&self, field: ChannelField, cx: &gpui::App) -> Option<ChannelEditor> {
        self.app
            .read_model(cx, |m| m.channel_editor(&self.channel, field).cloned())
    }

    fn description_input(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<MultiLineInput> {
        let names = Rc::clone(&self.names);
        let input = cx.new(|cx| {
            MultiLineInput::new(window, cx)
                .placeholder("Add a channel description…")
                .names(move |id| names.get(id).cloned())
                .with_wire(text)
        });
        let field = ChannelField::Description;
        cx.subscribe_in(
            &input,
            window,
            move |this, input, event, _, cx| match event {
                MultiLineInputEvent::Submit => this.save(field, cx),
                MultiLineInputEvent::Escape => this.cancel(field, cx),
                MultiLineInputEvent::Changed => {
                    let action = AdminAction::TypeEditor {
                        channel: this.channel.clone(),
                        field,
                        text: input.read(cx).wire(),
                    };
                    act(&this.app, action, cx);
                }
                _ => {}
            },
        )
        .detach();
        input
    }

    /// The lines under an editor: what is wrong with it, what is to be known, and how it closes.
    fn render_under(
        &self,
        field: ChannelField,
        names: [&'static str; 3],
        editor: &ChannelEditor,
        notes: Option<AnyElement>,
        counter: Option<(String, bool)>,
        cx: &mut Context<Self>,
    ) -> Div {
        let [error_name, save_name, cancel_name] = names;
        let verb = |name: &'static str, label: &'static str| {
            div()
                .id(name)
                .debug_selector(move || name.to_owned())
                .text_color(theme::primary())
                .cursor_pointer()
                .hover(|s| s.underline())
                // The keyboard stays in the field.
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .child(label)
        };
        let hint = if editor.saving {
            div().child("Saving…")
        } else {
            div()
                .flex()
                .flex_wrap()
                .child(SharedString::from("escape to\u{a0}"))
                .child(
                    verb(cancel_name, "cancel")
                        .on_click(cx.listener(move |this, _, _, cx| this.cancel(field, cx))),
                )
                .child(SharedString::from("\u{a0}•\u{a0}enter to\u{a0}"))
                .child(
                    verb(save_name, "save")
                        .on_click(cx.listener(move |this, _, _, cx| this.save(field, cx))),
                )
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .pt(px(4.0))
            .text_size(px(theme::TEXT_XS))
            .line_height(px(15.0))
            .text_color(theme::text_muted())
            .children(editor.error.clone().map(|error| {
                div()
                    .debug_selector(move || error_name.to_owned())
                    .text_color(theme::danger())
                    .child(error)
            }))
            .children(notes)
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_between()
                    .gap(px(12.0))
                    .child(hint)
                    .children(counter.map(|(count, over)| {
                        div()
                            .debug_selector(|| "channel-name-count".to_owned())
                            .flex_none()
                            .font_features(theme::tabular_nums())
                            .when(over, |el| el.text_color(theme::danger()))
                            .child(count)
                    })),
            )
    }

    /// Escape in the editor closes it and goes no further.
    fn closes_on_escape(field: ChannelField, cx: &mut Context<Self>) -> Div {
        div().flex_1().min_w_0().on_key_down(cx.listener(
            move |this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.cancel(field, cx);
                }
            },
        ))
    }

    fn pencil(
        &self,
        name: &'static str,
        tip: &'static str,
        size: f32,
        over: &'static str,
        field: ChannelField,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        quiet_button(
            name.to_owned(),
            Icon::Pencil,
            size,
            false,
            Some(over),
            move |_, cx| {
                let _ = this.update(cx, |this, cx| this.open(field, cx));
            },
        )
        .pylon_tooltip(tip)
        .into_any_element()
    }

    // ── The picture ────────────────────────────────────────────────────────

    fn pick_icon(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let picked = move |url: String, cx: &mut gpui::App| {
            let _ = this.update(cx, |this, cx| this.set_icon(Some(url), cx));
        };
        // Asked for while the page is being changed, which the program is not to see.
        let app = self.app.clone();
        cx.defer(move |cx| pick_picture(&app, picked, cx));
    }

    fn set_icon(&mut self, icon: Option<String>, cx: &mut Context<Self>) {
        let ask = AdminAsk::EditChannel {
            channel: self.channel.clone(),
            edit: ChannelEdit::Icon(icon),
        };
        act(&self.app, AdminAction::Ask(ask), cx);
    }

    fn open_picture_menu(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let entries = vec![
            menus::item("replace", "Replace Icon", Icon::PhotoUp),
            menus::danger("remove", "Remove Icon", Icon::Trash),
        ];
        let (at, back_to) = (MenuAnchor::Point(event.position), Some(self.focus.clone()));
        self.picture_menu.update(cx, |menu, cx| {
            menu.open_at(at, None, entries, back_to, window, cx);
        });
    }

    /// The picture alone over the window.
    fn view_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let details = self
            .app
            .read_model(cx, |m| m.channel_details(&self.channel));
        let image = self.app.channel_icon(&self.channel, cx);
        let Some((image, details)) = image.zip(details) else {
            return;
        };
        let Some(url) = details.icon else { return };
        let size = image.size(0);
        let name = format!("{} icon", details.name);
        let item = ImageItem {
            key: SharedString::from(url.clone()),
            name: name.clone().into(),
            size: Some((size.width.0.unsigned_abs(), size.height.0.unsigned_abs())),
            picture: PictureState::Ready(image),
            ..ImageItem::default()
        };
        let extension = url.rsplit_once('.').map_or("", |(_, end)| end);
        let filename = match extension {
            "png" | "jpg" | "jpeg" | "webp" | "gif" => format!("{name}.{extension}"),
            _ => name,
        };
        let this = cx.weak_entity();
        self.viewer = Some(cx.new(|cx| {
            ImageViewer::new(item, window, cx).on_event(move |event, _, cx| {
                let (url, filename) = (url.clone(), filename.clone());
                let _ = this.update(cx, |this, cx| match event {
                    ImageViewerEvent::Download => {
                        calls::save_file(&this.app, this.channel.clone(), url, filename, cx);
                    }
                    ImageViewerEvent::Close => this.close_viewer(cx),
                    ImageViewerEvent::Step(_) => {}
                });
            })
        }));
        cx.notify();
    }

    fn close_viewer(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        let id = viewer.entity_id();
        let this = cx.weak_entity();
        let fading = viewer.update(cx, |viewer, cx| {
            viewer.fade_out(
                move |cx| {
                    let _ = this.update(cx, |this, cx| {
                        if this.viewer.as_ref().is_some_and(|v| v.entity_id() == id) {
                            this.viewer = None;
                            cx.notify();
                        }
                    });
                },
                cx,
            )
        });
        if !fading {
            self.viewer = None;
            cx.notify();
        }
    }

    fn render_picture(
        &self,
        details: &ChannelDetails,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (has_icon, can_edit) = (details.icon.is_some(), details.can_edit);
        let takes_press = if has_icon { image.is_some() } else { can_edit };
        let face = match image {
            Some(image) => div()
                .child(
                    img(image)
                        .id(SharedString::from(format!(
                            "channel-details-icon-{}",
                            self.channel.as_str()
                        )))
                        .size(px(HEAD_SIGN))
                        .rounded_full()
                        .object_fit(ObjectFit::Cover),
                )
                .into_any_element(),
            None => head_sign(Icon::Volume).into_any_element(),
        };
        // Dark under the pointer, with what a press does.
        let veil = div()
            .absolute()
            .inset_0()
            .rounded_full()
            .bg(gpui::black().opacity(0.55))
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.0)
            .group_hover("channel-picture", |s| s.opacity(1.0))
            .child(
                if has_icon {
                    Icon::ZoomIn
                } else {
                    Icon::PhotoUp
                }
                .render(px(20.0), gpui::white()),
            );
        div()
            .id("channel-picture")
            .debug_selector(|| "channel-picture".to_owned())
            .group("channel-picture")
            .relative()
            .flex_none()
            .size(px(HEAD_SIGN))
            .rounded_full()
            .child(face)
            .when(takes_press, |el| {
                el.cursor_pointer()
                    .pylon_tooltip(match (has_icon, can_edit) {
                        (true, true) => "View channel icon (right-click for options)",
                        (true, false) => "View channel icon",
                        (false, _) => "Set channel icon",
                    })
                    .child(veil)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if has_icon {
                            this.view_picture(window, cx);
                        } else {
                            this.pick_icon(cx);
                        }
                    }))
            })
            .when(has_icon && can_edit, |el| {
                el.on_mouse_down(MouseButton::Right, cx.listener(Self::open_picture_menu))
            })
            .into_any_element()
    }

    // ── The parts of the page ──────────────────────────────────────────────

    fn render_head(&mut self, details: &ChannelDetails, cx: &mut Context<Self>) -> AnyElement {
        // Only the channel's own: a direct chat's is somebody's.
        let image = details
            .icon
            .as_ref()
            .and_then(|_| self.app.channel_icon(&self.channel, cx));
        let colors = image.as_ref().and_then(|image| match self.colors {
            Some((of, colors)) if of == image.id => colors,
            _ => {
                let colors = colors_of(image);
                self.colors = Some((image.id, colors));
                colors
            }
        });
        let picture = self.render_picture(details, image, cx);
        let editor = self.editor(ChannelField::Name, cx).zip(self.name.as_ref());
        let name = match editor {
            Some((editor, line)) => {
                let counter = self
                    .app
                    .read_model(cx, |m| m.channel_name_counter(&editor.text));
                let names = [
                    "channel-name-error",
                    "channel-name-save",
                    "channel-name-cancel",
                ];
                let input = line.input.clone();
                let under =
                    self.render_under(ChannelField::Name, names, &editor, None, counter, cx);
                Self::closes_on_escape(ChannelField::Name, cx)
                    .debug_selector(|| "channel-name-editor".to_owned())
                    .when(editor.saving, |el| el.opacity(0.6))
                    .child(input)
                    .child(under)
                    .into_any_element()
            }
            None => div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    head_name(emoji_text(details.name.clone()))
                        .debug_selector(|| "channel-name".to_owned()),
                )
                .when(details.can_edit, |el| {
                    el.child(self.pencil(
                        "edit-channel-name",
                        "Rename channel",
                        16.0,
                        "channel-head",
                        ChannelField::Name,
                        cx,
                    ))
                })
                .into_any_element(),
        };
        head_card(picture, name)
            .debug_selector(|| "channel-head".to_owned())
            .group("channel-head")
            .when_some(colors, |el, colors| {
                let stop = |color: Rgba, share, at| {
                    linear_color_stop(gpui::Hsla::from(color).opacity(share), at)
                };
                el.border_color(theme::hairline()).bg(linear_gradient(
                    120.0,
                    stop(colors.vivid, 0.45, 0.0),
                    stop(colors.average, 0.22, 1.0),
                ))
            })
            .into_any_element()
    }

    /// A heading with the pencil that opens the editor of what is under it.
    fn part_head(title: &str, pencil: Option<AnyElement>) -> Div {
        div()
            // As high with a pencil as without one.
            .h(px(18.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(heading(title))
            .children(pencil)
    }

    fn render_description(
        &mut self,
        details: &ChannelDetails,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let field = ChannelField::Description;
        let editor = self.editor(field, cx).zip(self.description.clone());
        let pencil = (details.can_edit && editor.is_none()).then(|| {
            self.pencil(
                "edit-description",
                "Edit description",
                14.0,
                "channel-description",
                field,
                cx,
            )
        });
        let body = match (editor, &details.description) {
            (Some((editor, input)), _) => {
                let names = [
                    "description-error",
                    "description-save",
                    "description-cancel",
                ];
                let under = self.render_under(field, names, &editor, None, None, cx);
                let focus = input.focus_handle(cx);
                div()
                    .debug_selector(|| "description-editor".to_owned())
                    .w_full()
                    .child(
                        div()
                            .id("description-frame")
                            .w_full()
                            .px(px(10.0))
                            .py(px(8.0))
                            .rounded(px(theme::RADIUS_MD))
                            .bg(theme::well())
                            .border_1()
                            .border_color(if editor.error.is_some() {
                                theme::danger()
                            } else {
                                theme::primary()
                            })
                            .cursor(CursorStyle::IBeam)
                            .when(editor.saving, |el| el.opacity(0.6))
                            // The frame round the text is a way into it too.
                            .on_click(move |_, window, cx| window.focus(&focus, cx))
                            .child(input),
                    )
                    .child(under)
                    .into_any_element()
            }
            (None, Some(text)) => self.render_text(text),
            (None, None) => placeholder("No description set.").into_any_element(),
        };
        section()
            .debug_selector(|| "channel-description".to_owned())
            .group("channel-description")
            .child(Self::part_head("Description", pencil))
            .child(body)
            .into_any_element()
    }

    fn render_text(&mut self, text: &str) -> AnyElement {
        let prepared = match &self.prepared {
            Some((of, prepared)) if of == text => Arc::clone(prepared),
            _ => {
                let prepared = PreparedMarkdown::inline(text, MarkdownOptions::default());
                let prepared = Arc::new(prepared);
                self.prepared = Some((text.to_owned(), Arc::clone(&prepared)));
                prepared
            }
        };
        let (names, app) = (Rc::clone(&self.names), self.app.clone());
        MarkdownView::new("channel-description-text", prepared, &self.selection)
            .look(MarkdownLook::Profile)
            .names(move |id| names.get(id).cloned())
            .on_event(move |event, _, cx| match event {
                MarkdownEvent::Link { address } => calls::open_link(&app, address, cx),
                MarkdownEvent::Mention { id, .. } => {
                    if let Some(client) = ClientId::parse(id) {
                        app.act(Action::Tabs(TabAction::OpenProfile(client)), cx);
                    }
                }
                MarkdownEvent::Cut(_) => {}
            })
            .into_any_element()
    }

    fn render_users(&self, details: &ChannelDetails, cx: &mut Context<Self>) -> AnyElement {
        let field = ChannelField::UserLimit;
        let editor = self.editor(field, cx).zip(self.limit.as_ref());
        let pencil = (details.can_edit && editor.is_none()).then(|| {
            let (name, tip) = ("edit-user-limit", "Edit user limit");
            self.pencil(name, tip, 14.0, "channel-users", field, cx)
        });
        let members = details.members;
        let body = match editor {
            Some((editor, line)) => {
                let note = limit_note(&editor.text, members).map(|note| {
                    div()
                        .debug_selector(|| "user-limit-note".to_owned())
                        .text_color(theme::warning())
                        .child(note)
                });
                let notes = div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .children(note)
                    .child("0 means unlimited.")
                    .into_any_element();
                let names = ["user-limit-error", "user-limit-save", "user-limit-cancel"];
                let input = line.input.clone();
                let under = self.render_under(field, names, &editor, Some(notes), None, cx);
                Self::closes_on_escape(field, cx)
                    .debug_selector(|| "user-limit-editor".to_owned())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .when(editor.saving, |el| el.opacity(0.6))
                            .child(format!("{members} /"))
                            .child(
                                div()
                                    .w(px(66.0))
                                    .font_features(theme::tabular_nums())
                                    .child(input),
                            ),
                    )
                    .child(under)
                    .into_any_element()
            }
            None => {
                let limit = match details.user_limit {
                    0 => "∞".to_owned(),
                    limit => limit.to_string(),
                };
                div()
                    .debug_selector(|| "user-limit".to_owned())
                    .font_weight(FontWeight::NORMAL)
                    .child(format!("{members} / {limit}"))
                    .into_any_element()
            }
        };
        section()
            .debug_selector(|| "channel-users".to_owned())
            .group("channel-users")
            .child(Self::part_head("Users", pencil))
            .child(body)
            .into_any_element()
    }
}

impl Render for ChannelDetailsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_editors(window, cx);
        let (details, direct) = self.app.read_model(cx, |m| {
            let details = m.channel_details(&self.channel);
            (details, m.is_dm_channel(&self.channel))
        });
        let content = match details {
            Some(details) => summary()
                .child(self.render_head(&details, cx))
                .child(self.render_description(&details, cx))
                .child(self.render_users(&details, cx))
                // Nothing is set on a direct chat.
                .when(!direct, |el| el.child(self.permissions.clone())),
            None => div(),
        };
        let viewer = self.viewer.clone().map(|viewer| {
            let whole = window.viewport_size();
            deferred(
                anchored()
                    .position(point(px(0.0), px(0.0)))
                    .child(div().w(whole.width).h(whole.height).child(viewer)),
            )
            .with_priority(35)
        });
        let scrolled: fn(&mut Self) -> &mut Scrolled = |view| &mut view.scrolled;
        page("channel-details", &self.scrolled, scrolled, content, cx)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                // While something is being saved Escape is meant for that, and too late for it.
                let mut lines = [&this.name, &this.limit].into_iter().flatten();
                if event.keystroke.key == "escape" && lines.any(|line| line.saving) {
                    cx.stop_propagation();
                }
            }))
            .child(self.picture_menu.clone())
            .children(viewer)
    }
}
