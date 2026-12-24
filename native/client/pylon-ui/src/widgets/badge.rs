use gpui::{App, FontWeight, IntoElement, RenderOnce, SharedString, Window, div, prelude::*, px};

use crate::theme;

/// Height of the pills, and the width of one with a single digit.
const PILL_SIZE: f32 = 14.0;
const PILL_TEXT: f32 = 9.0;

/// Where a mark is drawn, which decides its size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgePlace {
    /// At the end of a channel's or person's row.
    Sidebar,
    /// Inside a tab.
    Tab,
    /// On the corner of a button of the window's header.
    Header,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BadgeKind {
    Dot,
    Count(u32),
    Mention(u32),
}

/// A mark for what is waiting: a dot, a count, or a red count of mentions.
#[derive(Debug, IntoElement)]
pub struct Badge {
    kind: BadgeKind,
    place: BadgePlace,
}

impl Badge {
    /// Something is unread.
    pub fn dot(place: BadgePlace) -> Self {
        Self {
            kind: BadgeKind::Dot,
            place,
        }
    }

    /// `count` things are waiting; draws nothing for none.
    pub fn count(count: u32, place: BadgePlace) -> Self {
        Self {
            kind: BadgeKind::Count(count),
            place,
        }
    }

    /// `count` things that name or ring for the user are waiting; draws nothing for none.
    pub fn mention(count: u32, place: BadgePlace) -> Self {
        Self {
            kind: BadgeKind::Mention(count),
            place,
        }
    }

    /// What a pill says: the number, or `9+` over nine.
    pub fn label(count: u32) -> SharedString {
        if count > 9 {
            SharedString::new_static("9+")
        } else {
            count.to_string().into()
        }
    }
}

impl RenderOnce for Badge {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (count, fill, text) = match self.kind {
            BadgeKind::Dot => {
                let (dot, slot) = match self.place {
                    // The row's dot sits in the slot of a small icon.
                    BadgePlace::Sidebar => (5.0, 12.0),
                    BadgePlace::Tab | BadgePlace::Header => (6.0, 6.0),
                };
                return div()
                    .flex_none()
                    .size(px(slot))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(dot)).rounded_full().bg(theme::primary()));
            }
            BadgeKind::Count(count) => (count, theme::primary(), theme::on_primary()),
            BadgeKind::Mention(count) => (count, theme::danger(), gpui::rgb(0xffffff)),
        };
        if count == 0 {
            return div();
        }
        let pill = div()
            .flex_none()
            .h(px(PILL_SIZE))
            .min_w(px(PILL_SIZE))
            .px(px(3.0))
            .rounded(px(PILL_SIZE / 2.0))
            .bg(fill)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(PILL_TEXT))
            .line_height(px(PILL_SIZE))
            .font_weight(FontWeight::BOLD)
            .text_color(text)
            .child(Self::label(count));
        match self.place {
            BadgePlace::Header => pill.absolute().top(px(4.0)).right(px(6.0)),
            BadgePlace::Sidebar | BadgePlace::Tab => pill,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pill_says_nine_plus_over_nine() {
        assert_eq!(Badge::label(1), "1");
        assert_eq!(Badge::label(9), "9");
        assert_eq!(Badge::label(10), "9+");
        assert_eq!(Badge::label(4000), "9+");
    }
}
