// The card at the top of a profile: the banner, the picture over its lower edge, the name, the
// status, the buttons and the status message.

use gpui::{
    AnyElement, App, Context, FontWeight, MouseButton, MouseDownEvent, ObjectFit, RenderImage,
    Rgba, SharedString, Window, div, img, linear_color_stop, linear_gradient, prelude::*, px,
};
use pylon_client_state::{
    Action, MeAction, OpenMenu,
    profile::{ProfileAction, ProfileView},
};
use pylon_ui::{
    Icon,
    avatar::avatar_initial,
    clip_text, emoji_text, theme,
    widgets::{
        Button, ButtonVariant, MenuAnchor, PylonTooltipExt, markdown_view::PreparedMarkdown,
    },
};

use super::{AvatarMenuOwner, ProfileTabView, named, prepare, status_disc};
use crate::views::{
    bookmarks::{drawing, waves},
    menus,
    parts::measure,
};

const BANNER_HEIGHT: f32 = 144.0;
/// Where the tower stands along the banner: right of the middle, clear of the picture.
const TOWER_AT: f32 = 0.74;
/// Its base clears the banner's edge.
const TOWER_LIFT: f32 = 2.0;
const PICTURE_SIZE: f32 = 112.0;
/// How far the picture reaches into the banner.
const OVERLAP: f32 = 48.0;
/// The ground of the card shows this wide around the picture and what sits on it.
const RING: f32 = 4.0;
const STATUS_SIZE: f32 = 24.0;
/// How many characters, as a person sees them, a button's label keeps when it is cut: a channel can
/// have any name. A label one longer stays whole, being no wider than its cut.
const LABEL_MAX: usize = 40;

/// The start page's tower and its rings, standing still. Over a picture's colours, any of which the
/// accent could clash with, it takes the text's.
fn banner_art(tinted: bool, cx: &App) -> impl IntoElement + use<> {
    let (color, glow) = if tinted {
        (gpui::Hsla::from(theme::text()).opacity(0.72), 0.10)
    } else {
        (gpui::Hsla::from(theme::primary()), 0.18)
    };
    // A box without a width at that place, which both are centred on.
    div()
        .debug_selector(|| "profile-banner-tower".to_owned())
        .absolute()
        .left(gpui::relative(TOWER_AT))
        .bottom(px(TOWER_LIFT))
        .w_0()
        .flex()
        .justify_center()
        .child(waves::banner_rings(glow).text_color(color))
        .child(
            drawing(
                &waves::banner_tower(),
                waves::BANNER_LINE,
                waves::BANNER_LINE,
                cx,
            )
            .flex_none()
            .text_color(color)
            .opacity(0.9),
        )
}

type Do = fn(&mut ProfileTabView, &mut Window, &mut Context<ProfileTabView>);

/// The average of a picture's opaque pixels, from a grid of them. `None` where there are none.
pub(super) fn average_color(image: &RenderImage) -> Option<Rgba> {
    const GRID: usize = 32;
    let size = image.size(0);
    let width = usize::try_from(size.width.0).ok()?;
    let height = usize::try_from(size.height.0).ok()?;
    let pixels = image.as_bytes(0)?;
    let (mut sum, mut count) = ([0u32; 3], 0u32);
    for y in 0..GRID.min(height) {
        for x in 0..GRID.min(width) {
            let column = x * width / GRID.min(width);
            let row = y * height / GRID.min(height);
            let at = (row * width + column) * 4;
            let Some(&[blue, green, red, alpha]) = pixels.get(at..at + 4) else {
                continue;
            };
            if alpha < 128 {
                continue;
            }
            for (total, part) in sum.iter_mut().zip([red, green, blue]) {
                *total += u32::from(part);
            }
            count += 1;
        }
    }
    let [r, g, b] = sum.map(|total| total as f32 / count.max(1) as f32 / 255.0);
    (count > 0).then_some(Rgba { r, g, b, a: 1.0 })
}

fn shortened(label: &str) -> SharedString {
    // Its `…` counts as one of the characters.
    clip_text(label, LABEL_MAX + 1).into()
}

impl ProfileTabView {
    /// A square button of a glyph alone.
    pub(super) fn small_button(
        &self,
        name: &'static str,
        tip: &'static str,
        size: f32,
        glyph: f32,
        run: Do,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        Self::glyph_button(name, tip, Icon::Pencil, size, glyph, false, run, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn glyph_button(
        name: &'static str,
        tip: &'static str,
        icon: Icon,
        size: f32,
        glyph: f32,
        danger: bool,
        run: Do,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (ground, lit) = if danger {
            (theme::danger_tint(), theme::danger())
        } else {
            (theme::surface(), theme::text())
        };
        div()
            .id(name)
            .debug_selector(move || name.to_owned())
            .group(name)
            .size(px(size))
            .flex_none()
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(ground))
            .pylon_tooltip(tip)
            .on_click(cx.listener(move |this, _, window, cx| {
                // What it stands on is a button itself.
                cx.stop_propagation();
                run(this, window, cx);
            }))
            .child(
                icon.render(px(glyph), theme::text_3())
                    .group_hover(name, move |s| s.text_color(lit)),
            )
            .into_any_element()
    }

    /// The way in to what is not set yet.
    pub(super) fn dashed_button(
        &self,
        name: &'static str,
        label: &'static str,
        run: Do,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(name)
            .debug_selector(move || name.to_owned())
            .self_start()
            .h(px(36.0))
            .px(px(14.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_dashed()
            .border_color(theme::text_3())
            .text_size(px(theme::TEXT_BASE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text_2())
            .cursor_pointer()
            .hover(|s| s.border_color(theme::text_2()).text_color(theme::text()))
            .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
            .child(Icon::Plus.render(px(14.0), theme::text_2()))
            .child(label)
            .into_any_element()
    }

    /// A button in the page's row of them.
    fn button(
        name: &'static str,
        label: SharedString,
        icon: Icon,
        primary: bool,
        run: Do,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let this = cx.weak_entity();
        let button = Button::new(name, label)
            .icon(icon)
            .variant(if primary {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            })
            .on_click(move |window, cx| {
                let _ = this.update(cx, |this, cx| run(this, window, cx));
            });
        named(name, button).into_any_element()
    }

    /// The picture's colour, worked out once for each picture.
    fn banner_color(&mut self, image: Option<&RenderImage>) -> Option<Rgba> {
        let image = image?;
        match self.tint {
            Some((of, color)) if of == image.id => color,
            _ => {
                let color = average_color(image);
                self.tint = Some((image.id, color));
                color
            }
        }
    }

    pub(super) fn render_hero(
        &mut self,
        view: Option<&ProfileView>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let image = self.app.avatar_for_client(&self.client, cx);
        let tint = self.banner_color(image.as_deref());
        let color = gpui::Hsla::from(tint.unwrap_or_else(theme::tile_tint));
        // Without a picture the tint is dark as it is.
        let (from, to) = if tint.is_some() {
            (0.45, 0.22)
        } else {
            (1.0, 0.5)
        };
        let banner = div()
            .debug_selector(|| "profile-banner".to_owned())
            .relative()
            .overflow_hidden()
            .w_full()
            .h(px(BANNER_HEIGHT))
            // The card's clip is square: its round corners are the banner's to keep.
            .rounded_t(px(theme::RADIUS_LG - 1.0))
            .bg(linear_gradient(
                120.0,
                linear_color_stop(color.opacity(from), 0.0),
                linear_color_stop(color.opacity(to), 1.0),
            ))
            .child(banner_art(tint.is_some(), cx));
        let own = view.is_some_and(|view| view.is_self);
        let name = view.map_or("Unknown user", |view| view.name.as_str());
        let heading = div()
            .flex_grow(1.0)
            .flex_shrink(1.0)
            .flex_basis(px(200.0))
            .min_w_0()
            .flex()
            .flex_col()
            .when(own, |el| el.gap(px(4.0)))
            .child(self.render_name(name, own, cx))
            .children(view.map(|view| self.render_status(view)));
        let identity = div()
            .w_full()
            .mt(px(-OVERLAP))
            .px(px(24.0))
            .flex()
            .flex_wrap()
            .items_end()
            .gap(px(16.0))
            .child(self.render_picture(view, name, image, cx))
            .child(heading)
            .children(view.and_then(|view| self.render_actions(view, cx)));
        div()
            .debug_selector(|| "profile-hero".to_owned())
            .w_full()
            .pb(px(20.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border_light())
            .overflow_hidden()
            .child(banner)
            .child(identity)
            .children(view.and_then(|view| self.render_message(view, cx)))
            .into_any_element()
    }

    fn render_name(&self, name: &str, own: bool, cx: &mut Context<Self>) -> AnyElement {
        if let Some(editor) = self.render_name_editor(cx).filter(|_| own) {
            return editor;
        }
        div()
            .min_w_0()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .debug_selector(|| "profile-name".to_owned())
                    .min_w_0()
                    .text_size(px(28.0))
                    .line_height(px(34.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::text())
                    .truncate()
                    .child(emoji_text(name.to_owned())),
            )
            .when(own, |el| {
                el.child(self.small_button(
                    "profile-name-edit",
                    "Edit display name",
                    28.0,
                    16.0,
                    Self::open_name_editor,
                    cx,
                ))
            })
            .into_any_element()
    }

    /// The presence line; on our own profile it is the button that changes it.
    fn render_status(&self, view: &ProfileView) -> AnyElement {
        if !view.is_self {
            let line = match &view.last_seen {
                Some(seen) => format!("{} · {seen}", view.status),
                None => view.status.to_owned(),
            };
            return div()
                .debug_selector(|| "profile-presence".to_owned())
                .text_size(px(theme::TEXT_BASE))
                .line_height(px(18.0))
                .text_color(theme::text_2())
                .child(line)
                .into_any_element();
        }
        let app = self.app.clone();
        let at = self.status_at.clone();
        div()
            .id("profile-status")
            .debug_selector(|| "profile-status".to_owned())
            .relative()
            .self_start()
            .h(px(22.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .rounded_full()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border_light())
            .hover(|s| s.border_color(theme::text_3()))
            .cursor_pointer()
            .text_size(px(theme::TEXT_SM))
            .line_height(px(14.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .on_click(move |_, _, cx| {
                menus::open_at(&app, OpenMenu::Status, MenuAnchor::Target(at.get()), cx);
            })
            .child(measure(&self.status_at))
            .child(status_disc(view.presence, 8.0, theme::surface()))
            .child(view.status)
            .child(Icon::ChevronDown.render(px(12.0), theme::text_2()))
            .into_any_element()
    }

    /// Opens the menu of our picture under it, or asks for a picture while there is none.
    fn open_picture_menu(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let has_picture = self
            .view(cx)
            .is_some_and(|view| view.is_self && view.avatar.is_some());
        if !has_picture {
            return self.app.pick_avatar(cx);
        }
        cx.set_global(AvatarMenuOwner(cx.weak_entity()));
        let under = self.picture_at.get().bottom_left() + gpui::point(px(0.0), px(6.0));
        menus::open(&self.app, OpenMenu::Avatar, under, cx);
    }

    fn render_picture(
        &self,
        view: Option<&ProfileView>,
        name: &str,
        image: Option<std::sync::Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let own = view.is_some_and(|view| view.is_self);
        let has_picture = view.is_some_and(|view| view.avatar.is_some());
        let shown = image.is_some();
        let face = match image {
            Some(image) => div().child(
                img(image)
                    .id(gpui::SharedString::from(format!(
                        "profile-avatar-{}",
                        self.client.as_str()
                    )))
                    .size(px(PICTURE_SIZE))
                    .rounded_full()
                    .object_fit(ObjectFit::Cover),
            ),
            None => div()
                .bg(theme::primary())
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(48.0))
                .line_height(px(56.0))
                .font_weight(FontWeight::BOLD)
                .text_color(theme::on_primary())
                .child(avatar_initial(name)),
        };
        // Dark on hover, with what a press does.
        let veil = |icon: Icon| {
            div()
                .absolute()
                .inset_0()
                .rounded_full()
                .bg(gpui::rgba(0x0000_008c))
                .flex()
                .items_center()
                .justify_center()
                .opacity(0.0)
                .group_hover("profile-picture", |s| s.opacity(1.0))
                .child(icon.render(px(28.0), gpui::rgba(0xffff_ffeb)))
        };
        let tip = match (own, has_picture) {
            (true, true) => "View or change avatar",
            (true, false) => "Set avatar",
            (false, _) => "View avatar",
        };
        // It would come up over the menu that the press under the pointer opened.
        let menu_open = self
            .app
            .read_model(cx, |m| m.ui.open_menu == Some(OpenMenu::Avatar));
        let picture = div()
            .id("profile-picture")
            .debug_selector(|| "profile-picture".to_owned())
            .group("profile-picture")
            .relative()
            .size(px(PICTURE_SIZE))
            .rounded_full()
            .overflow_hidden()
            .child(face.size_full().rounded_full().overflow_hidden())
            .when(own || shown, |el| {
                el.cursor_pointer()
                    .when(!menu_open, |el| el.pylon_tooltip(tip))
                    .child(veil(if has_picture {
                        Icon::ZoomIn
                    } else {
                        Icon::PhotoUp
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if own {
                            this.open_picture_menu(window, cx);
                        } else {
                            this.open_picture(window, cx);
                        }
                    }))
            })
            .when(own, |el| {
                el.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_picture_menu(window, cx);
                    }),
                )
            });
        // Says that the picture can be changed where nothing points at it.
        let change = div()
            .id("profile-picture-change")
            .debug_selector(|| "profile-picture-change".to_owned())
            .group("profile-picture-change")
            .absolute()
            .left(px(-3.0))
            .bottom(px(-3.0))
            .p(px(3.0))
            .rounded_full()
            .bg(theme::canvas())
            .cursor_pointer()
            .when(!menu_open, |el| {
                el.pylon_tooltip(if has_picture {
                    "Change avatar"
                } else {
                    "Set avatar"
                })
            })
            .on_click(cx.listener(|this, _, window, cx| this.open_picture_menu(window, cx)))
            .child(
                div()
                    .size(px(32.0))
                    .rounded_full()
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border_light())
                    .group_hover("profile-picture-change", |s| {
                        s.border_color(theme::text_3())
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::PhotoUp.render(px(16.0), theme::text())),
            );
        // Cut out of the banner by a ring of the card's ground, and the disc out of the picture.
        let ring = |size: f32| {
            div()
                .absolute()
                .size(px(size + 2.0 * RING))
                .rounded_full()
                .bg(theme::canvas())
                .flex()
                .items_center()
                .justify_center()
        };
        div()
            .relative()
            .flex_none()
            .size(px(PICTURE_SIZE))
            .child(measure(&self.picture_at))
            .child(ring(PICTURE_SIZE).top(px(-RING)).left(px(-RING)))
            .child(picture)
            .when(own, |el| el.child(change))
            .children(view.map(|view| {
                ring(STATUS_SIZE)
                    .id("profile-picture-status")
                    .debug_selector(|| "profile-picture-status".to_owned())
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .pylon_tooltip(view.status)
                    .child(status_disc(view.presence, STATUS_SIZE, theme::canvas()))
            }))
            .into_any_element()
    }

    fn render_actions(&self, view: &ProfileView, cx: &mut Context<Self>) -> Option<AnyElement> {
        let action = view.action.as_ref()?;
        let mut buttons = Vec::new();
        if let ProfileAction::Join { channel, label } = action {
            let direct = self.is_direct(channel, cx);
            buttons.push(Self::button(
                "profile-join",
                shortened(label),
                if direct { Icon::Phone } else { Icon::Broadcast },
                true,
                Self::join,
                cx,
            ));
        }
        buttons.push(Self::button(
            "profile-message",
            "Message".into(),
            Icon::Message2,
            *action == ProfileAction::Message,
            |this, _, cx| this.app.act(Action::OpenDirect(this.client.clone()), cx),
            cx,
        ));
        if view.can_call {
            buttons.push(Self::button(
                "profile-call",
                "Call".into(),
                Icon::Phone,
                false,
                |this, _, cx| this.app.act(Action::CallUser(this.client.clone()), cx),
                cx,
            ));
        }
        buttons.push(self.render_poke(cx).unwrap_or_else(|| {
            Self::button(
                "profile-poke",
                "Poke".into(),
                Icon::HandFinger,
                false,
                Self::open_poke,
                cx,
            )
        }));
        Some(
            div()
                .debug_selector(|| "profile-actions".to_owned())
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap(px(8.0))
                .children(buttons)
                .into_any_element(),
        )
    }

    fn join(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let action = self.view(cx).and_then(|view| view.action);
        if let Some(ProfileAction::Join { channel, .. }) = action {
            self.app.act(Action::JoinChannel(channel), cx);
        }
    }

    /// The status message: everybody's when set, and on our own profile where one is written.
    fn render_message(&mut self, view: &ProfileView, cx: &mut Context<Self>) -> Option<AnyElement> {
        let content = if self.edits_status(view) {
            self.render_status_editor(cx)?
        } else if let Some(message) = &view.status_message {
            self.render_message_box(message, view, cx)
        } else if view.is_self {
            div()
                .flex()
                .child(self.dashed_button(
                    "profile-message-set",
                    "Set a status",
                    Self::open_status_editor,
                    cx,
                ))
                .into_any_element()
        } else {
            return None;
        };
        Some(
            div()
                .w_full()
                .px(px(24.0))
                .pt(px(16.0))
                .child(content)
                .into_any_element(),
        )
    }

    fn render_message_box(
        &mut self,
        message: &str,
        view: &ProfileView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // A status is a line of words: what begins like a heading or a quote stays text.
        let text = prepare(&mut self.message, message, PreparedMarkdown::inline);
        let markdown = self.markdown("profile-message-text", text, cx);
        let own = view.is_self;
        let clears = view.clears_in.clone().map(|clears| {
            div()
                .debug_selector(|| "profile-clears-in".to_owned())
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_2())
                .child(Icon::Clock.render(px(14.0), theme::text_2()))
                .child(clears)
        });
        div()
            .id("profile-message-box")
            .debug_selector(|| "profile-message-box".to_owned())
            .w_full()
            .px(px(14.0))
            .py(px(10.0))
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::background())
            .border_1()
            .border_color(theme::hairline())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(16.0))
            .gap_y(px(4.0))
            .when(own, |el| {
                el.cursor_pointer()
                    .hover(|s| s.border_color(theme::border_light()))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.click_on_text(Self::open_status_editor, window, cx);
                    }))
            })
            .child(
                div()
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .flex_basis(px(260.0))
                    .min_w_0()
                    .child(markdown),
            )
            .children(clears)
            .when(own, |el| {
                el.child(
                    div()
                        .flex_none()
                        .flex()
                        .gap(px(2.0))
                        .child(self.small_button(
                            "profile-message-edit",
                            "Edit status message",
                            26.0,
                            15.0,
                            Self::open_status_editor,
                            cx,
                        ))
                        .child(Self::glyph_button(
                            "profile-message-clear",
                            "Clear status message",
                            Icon::X,
                            26.0,
                            15.0,
                            true,
                            |this, _, cx| {
                                this.app.act(Action::Me(MeAction::ClearStatusMessage), cx);
                            },
                            cx,
                        )),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{LABEL_MAX, shortened};

    #[test]
    fn a_long_label_is_cut_between_the_characters_a_person_sees() {
        let name = "a".repeat(LABEL_MAX - 1);
        for sign in ["🇩🇪", "👨‍👩‍👧‍👦", "3️⃣"] {
            let label = format!("{name}{sign}{sign}rest");
            assert_eq!(shortened(&label).as_ref(), format!("{name}{sign}…"));
        }
        assert_eq!(shortened("Join 3️⃣ Studio 🇩🇪").as_ref(), "Join 3️⃣ Studio 🇩🇪");
    }
}
