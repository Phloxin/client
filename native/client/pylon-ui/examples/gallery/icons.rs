use gpui::{Context, Window, div, prelude::*, px};
use pylon_ui::{Icon, theme};

/// Every icon with its name.
pub struct Icons;

impl Render for Icons {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .p(px(16.0))
            .flex()
            .flex_wrap()
            .children(Icon::all().iter().map(|icon| {
                div()
                    .w(px(124.0))
                    .h(px(58.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon.render(px(24.0), theme::text()))
                    .child(
                        div()
                            .text_size(px(9.0))
                            .text_color(theme::text_3())
                            .child(format!("{icon:?}")),
                    )
            }))
    }
}
