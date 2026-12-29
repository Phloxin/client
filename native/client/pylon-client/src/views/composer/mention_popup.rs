// The list of people that opens while an `@` is typed in a message editor, and the names its
// pills show. It belongs to one `MultiLineInput`: it hears the editor itself, so whoever has an
// editor only makes one of these beside it and draws it anywhere in the same tree.
//
// Reads `m.mention_matches(query)` and the names of the directory. Sends nothing.

use std::{collections::HashMap, rc::Rc};

use gpui::{
    Anchor, AnyElement, App, Bounds, Context, Entity, Focusable as _, MouseButton, SharedString,
    Subscription, Window, anchored, deferred, div, point, prelude::*, px, size,
};
use pylon_client_state::{Changed, MentionMatch};
use pylon_ui::{
    Avatar, AvatarSize, Icon, emoji_text,
    motion::{MENU, Moves, appears},
    theme,
    widgets::multi_line_input::{Mention, MultiLineInput, MultiLineInputEvent, PopupKey},
};

use crate::views::{connection::ViewApp, parts::BoundsSlot};

const EVERYONE_HINT: &str = "Notify everyone with visibility to this channel";

/// How far the list stands off the box it belongs to.
const GAP: f32 = 6.0;
const MIN_WIDTH: f32 = 220.0;
const MAX_WIDTH: f32 = 420.0;
const MAX_HEIGHT: f32 = 280.0;

/// Where the list opens. With no room there it takes the other side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PopupSide {
    Above,
    Below,
}

pub(crate) struct MentionPopup {
    app: ViewApp,
    editor: Entity<MultiLineInput>,
    side: PopupSide,
    /// The box the list stands off, frame and all.
    around: BoundsSlot,
    /// What is typed after the `@`, while something is.
    query: Option<String>,
    matches: Vec<MentionMatch>,
    highlighted: usize,
    names: Rc<HashMap<String, String>>,
    _editor: Subscription,
}

impl MentionPopup {
    /// The popup of `editor`, which stands in the box noted in `around` (see `parts::measure`).
    /// From here on the editor's pills show the names of the directory.
    pub(crate) fn new(
        app: ViewApp,
        editor: Entity<MultiLineInput>,
        side: PopupSide,
        around: BoundsSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let heard = cx.subscribe_in(&editor, window, |this, _, event, window, cx| {
            this.on_editor(event, window, cx);
        });
        app.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::SIDEBAR) {
                this.follow_names(cx);
            }
        })
        .detach();
        let mut this = Self {
            app,
            editor,
            side,
            around,
            query: None,
            matches: Vec::new(),
            highlighted: 0,
            names: Rc::default(),
            _editor: heard,
        };
        this.follow_names(cx);
        this
    }

    /// Relabels the pills, and lists anew when somebody was renamed, came or went.
    fn follow_names(&mut self, cx: &mut Context<Self>) {
        let same = self.app.read_model(cx, |m| {
            let clients = &m.core.directory.clients;
            clients.len() == self.names.len()
                && clients
                    .iter()
                    .all(|(id, info)| self.names.get(id.as_str()) == Some(&info.name))
        });
        if same {
            return;
        }
        let names: HashMap<String, String> = self.app.read_model(cx, |m| {
            let clients = m.core.directory.clients.iter();
            clients
                .map(|(id, info)| (id.as_str().to_owned(), info.name.clone()))
                .collect()
        });
        self.names = Rc::new(names);
        let names = Rc::clone(&self.names);
        self.editor.update(cx, |editor, cx| {
            let known = move |id: &str| names.get(id).filter(|name| !name.is_empty()).cloned();
            editor.set_names(known, cx);
        });
        self.list(cx);
    }

    fn on_editor(
        &mut self,
        event: &MultiLineInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            MultiLineInputEvent::MentionQueryStarted(typed)
            | MultiLineInputEvent::MentionQueryChanged(typed) => {
                self.query = Some(typed.query.clone());
                self.highlighted = 0;
                self.list(cx);
            }
            MultiLineInputEvent::MentionQueryEnded => {
                self.query = None;
                self.matches.clear();
                cx.notify();
            }
            MultiLineInputEvent::PopupKey(key) => {
                let count = self.matches.len();
                match key {
                    _ if count == 0 => {}
                    PopupKey::Up => self.highlighted = (self.highlighted + count - 1) % count,
                    PopupKey::Down => self.highlighted = (self.highlighted + 1) % count,
                    PopupKey::Pick => self.pick(self.highlighted, window, cx),
                }
                cx.notify();
            }
            _ => {}
        }
    }

    fn list(&mut self, cx: &mut Context<Self>) {
        let Some(query) = &self.query else {
            return;
        };
        self.matches = self.app.read_model(cx, |m| m.mention_matches(query));
        self.highlighted = self.highlighted.min(self.matches.len().saturating_sub(1));
        let open = !self.matches.is_empty();
        self.editor
            .update(cx, |editor, cx| editor.set_popup_open(open, cx));
        cx.notify();
    }

    fn pick(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mention = match self.matches.get(row) {
            Some(MentionMatch::Everyone) => Mention::Everyone,
            Some(MentionMatch::Person { client, .. }) => Mention::User(client.as_str().into()),
            None => return,
        };
        self.editor
            .update(cx, |editor, cx| editor.pick_mention(mention, window, cx));
    }

    fn render_row(
        &self,
        row: usize,
        of: &MentionMatch,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = row == self.highlighted;
        let (picture, name): (AnyElement, SharedString) = match of {
            MentionMatch::Everyone => (
                div()
                    .flex_none()
                    .size(px(AvatarSize::Xs.pixels()))
                    .rounded_full()
                    .bg(theme::avatar())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::Users.render(px(13.0), theme::avatar_text()))
                    .into_any_element(),
                "@everyone".into(),
            ),
            MentionMatch::Person { client, name } => (
                Avatar::new(name.clone())
                    .id(SharedString::from(format!(
                        "mention-avatar-{}",
                        client.as_str()
                    )))
                    .image(self.app.avatar_for_client(client, cx))
                    .size(AvatarSize::Xs)
                    .into_any_element(),
                name.clone().into(),
            ),
        };
        div()
            .id(("mention", row))
            .debug_selector(move || {
                format!("mention-{row}{}", if active { "-highlighted" } else { "" })
            })
            .w_full()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(theme::RADIUS_MD))
            .flex()
            .items_center()
            .gap(px(8.0))
            .cursor_pointer()
            .text_size(px(theme::TEXT_MD))
            .line_height(px(22.0))
            .text_color(if active {
                theme::text()
            } else {
                theme::text_2()
            })
            .when(active, |el| el.bg(theme::surface()))
            // A pointer that only happens to lie where the list opens highlights nothing.
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.highlighted != row {
                    this.highlighted = row;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    // The keyboard stays with the editor.
                    window.prevent_default();
                    cx.stop_propagation();
                    this.pick(row, window, cx);
                }),
            )
            .child(picture)
            .child(div().flex_1().min_w_0().truncate().child(emoji_text(name)))
            .children((*of == MentionMatch::Everyone).then(|| {
                div()
                    .flex_none()
                    .pl(px(10.0))
                    .text_size(px(theme::TEXT_XS))
                    .text_color(theme::text_muted())
                    .child(EVERYONE_HINT)
            }))
    }
}

impl Render for MentionPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor = self.editor.read(cx);
        let typed = editor
            .mention_query()
            .filter(|_| editor.focus_handle(cx).is_focused(window));
        let Some(typed) = typed.filter(|_| !self.matches.is_empty()) else {
            return div().into_any_element();
        };
        let rows: Vec<_> = (self.matches.iter().enumerate())
            .map(|(row, of)| self.render_row(row, of, cx))
            .collect();
        // As high as the box, and as far along as the `@`.
        let around = self.around.get();
        let target = Bounds::new(
            point(typed.anchor.left(), around.top()),
            size(px(0.0), around.size.height),
        );
        let (corner, anchor, gap) = match self.side {
            PopupSide::Above => (Anchor::TopLeft, Anchor::BottomLeft, -GAP),
            PopupSide::Below => (Anchor::BottomLeft, Anchor::TopLeft, GAP),
        };
        let panel = div()
            .id("mention-popup")
            .debug_selector(|| "mention-popup".to_string())
            .min_w(px(MIN_WIDTH))
            .max_w(px(MAX_WIDTH))
            .max_h(px(MAX_HEIGHT))
            .overflow_y_scroll()
            .p(px(4.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border_light())
            .shadow(theme::floating_shadows())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, window, cx: &mut App| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .children(rows);
        let panel = appears(panel, "mentions-appear", MENU, Moves::Overlays);
        deferred(
            anchored()
                .anchor(anchor)
                .attach(target, corner)
                .offset(point(px(0.0), px(gap)))
                .snap_to_window_with_margin(px(8.0))
                .child(panel),
        )
        .with_priority(20)
        .into_any_element()
    }
}
