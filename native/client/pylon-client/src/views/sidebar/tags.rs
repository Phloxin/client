//! Somebody's name on their row with the groups they are in: the groups' names in pills after it, and
//! their pictures at the row's end.
//!
//! What does not fit gives way in this order: the last pill is cut and goes, then the one before it,
//! then the pictures fold into "+3", and only then the name is cut. The widths come from the text
//! system, for the room the row has in the frame that is drawn.

use gpui::{
    AnyElement, App, EntityId, FontWeight, IntoElement, Pixels, Rgba, SharedString, TextStyle,
    Window, canvas, div, prelude::*, px,
};
use pylon_chat_api::Group;
use pylon_ui::{emoji_text, theme, widgets::PylonTooltipExt};

use crate::views::{connection::ViewApp, roles_popup::group_icon};

/// Between the name, the pills and the pictures.
const GAP: f32 = 8.0;
/// Between two pills, and between two pictures.
const SMALL_GAP: f32 = 4.0;
const PICTURE: f32 = 16.0;
/// The room and the border around a pill's words.
const PILL_AROUND: f32 = 2.0 * (7.0 + 1.0);
/// A cut pill that is narrower says nothing any more.
const PILL_MIN: f32 = 30.0;
/// The line's height is that of the picture of the person beside it.
const HEIGHT: f32 = 22.0;

/// What of it the settings show.
#[derive(Clone, Copy)]
pub(super) struct Shown {
    pub tags: bool,
    pub icons: bool,
}

/// The widths of what is drawn.
#[derive(Debug, PartialEq)]
struct Fit {
    name: f32,
    /// Of the first pills. The last one may be cut.
    pills: Vec<f32>,
    /// How many pictures there are before the "+3" of the others.
    pictures: usize,
}

/// `counter` is how wide the "+3" is for a number of hidden pictures.
fn fit(
    room: f32,
    name: f32,
    pills: &[f32],
    pictures: usize,
    counter: impl Fn(usize) -> f32,
) -> Fit {
    let row = |count: usize| count as f32 * (PICTURE + SMALL_GAP) - SMALL_GAP;
    let alone = |name| Fit {
        name,
        pills: Vec::new(),
        pictures: 0,
    };
    let mut left = room - name;
    if pictures > 0 {
        let whole = GAP + row(pictures);
        if left < whole {
            let folded = |shown: usize| {
                let before = if shown > 0 {
                    row(shown) + SMALL_GAP
                } else {
                    0.0
                };
                GAP + before + counter(pictures - shown)
            };
            let shown = (0..pictures).rev().find(|&shown| folded(shown) <= left);
            return match shown {
                Some(shown) => Fit {
                    pictures: shown,
                    ..alone(name)
                },
                None => alone((room - folded(0)).max(0.0)),
            };
        }
        left -= whole;
    }
    let mut drawn = Vec::new();
    for &pill in pills {
        let gap = if drawn.is_empty() { GAP } else { SMALL_GAP };
        let width = pill.min(left - gap);
        if width < pill.min(PILL_MIN) {
            break;
        }
        drawn.push(width);
        left -= gap + width;
        if width < pill {
            break;
        }
    }
    Fit {
        name: name.min(room),
        pills: drawn,
        pictures,
    }
}

/// How wide a text is in one line, a hair more than less.
fn width_of(text: &str, size: f32, style: &TextStyle, window: &Window) -> f32 {
    let text = SharedString::from(text.replace('\n', " "));
    let run = style.to_run(text.len());
    let line = window
        .text_system()
        .shape_line(text, px(size), &[run], None);
    f32::from(line.width).ceil() + 1.0
}

/// Fills the room it is given. `style` is the text's where it stands. `view` is drawn anew when a
/// picture has come.
#[allow(clippy::too_many_arguments)]
pub(super) fn name_and_groups(
    app: ViewApp,
    view: EntityId,
    who: String,
    name: String,
    color: Rgba,
    groups: Vec<Group>,
    shown: Shown,
    style: TextStyle,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let line = Line {
                who: &who,
                name: &name,
                color,
                groups: &groups,
                shown,
                style: &style,
            };
            let mut line = line.draw(&app, view, bounds.size.width, window, cx);
            line.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
            line
        },
        |_, mut line, window, cx| line.paint(window, cx),
    )
    .flex_1()
    .min_w_0()
    .h(px(HEIGHT))
}

struct Line<'a> {
    who: &'a str,
    name: &'a str,
    color: Rgba,
    groups: &'a [Group],
    shown: Shown,
    style: &'a TextStyle,
}

impl Line<'_> {
    fn draw(
        &self,
        app: &ViewApp,
        view: EntityId,
        room: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let Self {
            groups, style, who, ..
        } = *self;
        let widths: Vec<f32> = groups
            .iter()
            .filter(|_| self.shown.tags)
            .map(|group| width_of(&group.name, theme::TEXT_XS, style, window) + PILL_AROUND)
            .collect();
        let pictures = if self.shown.icons { groups.len() } else { 0 };
        let name = width_of(self.name, theme::TEXT_BASE, style, window);
        let fit = fit(f32::from(room), name, &widths, pictures, |hidden| {
            width_of(&format!("+{hidden}"), theme::TEXT_XS, style, window)
        });
        let pills = fit.pills.iter().zip(groups).map(|(&width, group)| {
            let selector = format!("tag-{who}-{}", group.id);
            div()
                .debug_selector(move || selector)
                .flex_none()
                .w(px(width))
                .px(px(7.0))
                .py(px(2.0))
                .rounded_full()
                .bg(theme::surface())
                .border_1()
                .border_color(theme::hairline())
                .text_size(px(theme::TEXT_XS))
                .line_height(px(theme::TEXT_XS + 1.0))
                .text_color(theme::text_2())
                .child(div().truncate().child(emoji_text(group.name.clone())))
        });
        let mut icons = Vec::with_capacity(fit.pictures);
        for group in &groups[..fit.pictures] {
            let icon = group_icon(app, view, group, PICTURE, self.color, window, cx);
            let selector = format!("badge-{who}-{}", group.id);
            icons.push(
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .flex_none()
                    .pylon_tooltip(group.name.clone())
                    .child(icon),
            );
        }
        let folded = (pictures > fit.pictures).then(|| {
            let hidden = &groups[fit.pictures..];
            let names: Vec<&str> = hidden.iter().map(|group| group.name.as_str()).collect();
            let selector = format!("badges-{who}-more");
            div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector)
                .flex_none()
                .text_size(px(theme::TEXT_XS))
                .text_color(theme::text_2())
                .pylon_tooltip(names.join(", "))
                .child(format!("+{}", hidden.len()))
        });
        let selector = format!("name-{who}");
        let any_pictures = pictures > 0;
        div()
            .size_full()
            .flex()
            .items_center()
            .gap(px(GAP))
            .overflow_hidden()
            .font(style.font())
            .font_weight(FontWeight::NORMAL)
            .line_height(style.line_height)
            .child(
                div()
                    .debug_selector(move || selector)
                    .flex_none()
                    .w(px(fit.name))
                    .truncate()
                    .text_size(px(theme::TEXT_BASE))
                    .text_color(self.color)
                    .child(emoji_text(self.name.to_owned())),
            )
            .when(!fit.pills.is_empty(), |el| {
                el.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(SMALL_GAP))
                        .children(pills),
                )
            })
            .when(any_pictures, |el| {
                el.child(
                    div()
                        .flex_none()
                        .ml_auto()
                        .flex()
                        .items_center()
                        .gap(px(SMALL_GAP))
                        .children(icons)
                        .children(folded),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
