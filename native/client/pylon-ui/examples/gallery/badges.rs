use gpui::{Context, Div, Window, div, prelude::*, px};
use pylon_ui::widgets::{Badge, BadgePlace};
use pylon_ui::{Icon, theme};

use super::section;

/// The marks beside what they mark: a channel's row, the header's buttons and a tab.
pub struct Badges;

fn row(name: &'static str, badge: Badge) -> Div {
    div()
        .w(px(theme::SIDEBAR_DEFAULT_WIDTH))
        .px(px(theme::CHANNEL_ROW_PAD_X))
        .py(px(theme::CHANNEL_ROW_PAD_Y))
        .rounded(px(theme::RADIUS_MD))
        .bg(theme::background())
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(Icon::DiamondsFilled.render(px(18.0), theme::text_3()))
        .child(div().flex_1().child(name))
        .child(badge)
}

fn header_button(icon: Icon, badge: Badge) -> Div {
    div()
        .relative()
        .w(px(40.0))
        .h(px(30.0))
        .rounded(px(theme::RADIUS_MD))
        .bg(theme::background())
        .flex()
        .items_center()
        .justify_center()
        .child(icon.render(px(16.0), theme::text_3()))
        .child(badge)
}

impl Render for Badges {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let sidebar = BadgePlace::Sidebar;
        let header = BadgePlace::Header;
        let rows = [
            row("An unread channel", Badge::dot(sidebar)),
            row("One mention", Badge::mention(1, sidebar)),
            row("Many mentions", Badge::mention(27, sidebar)),
            row("Two waiting", Badge::count(2, sidebar)),
            row("Many waiting", Badge::count(10, sidebar)),
            row("Nothing waiting", Badge::count(0, sidebar)),
        ];
        let buttons = [
            header_button(Icon::Bell, Badge::mention(2, header)),
            header_button(Icon::Inbox, Badge::mention(12, header)),
            header_button(Icon::Bell, Badge::count(1, header)),
            header_button(Icon::Inbox, Badge::count(0, header)),
        ];
        let tab = [
            Badge::dot(BadgePlace::Tab),
            Badge::count(3, BadgePlace::Tab),
            Badge::mention(3, BadgePlace::Tab),
        ];
        let inset = || div().px(px(16.0)).flex().gap(px(8.0));
        div()
            .flex()
            .flex_col()
            .gap(px(22.0))
            .py(px(16.0))
            .child(section("In a row of the sidebar").child(inset().flex_col().children(rows)))
            .child(section("On the header's buttons").child(inset().children(buttons)))
            .child(section("In a tab").child(inset().items_center().children(tab)))
    }
}
