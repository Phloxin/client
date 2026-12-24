use gpui::{Context, Entity, Window, div, prelude::*, px};
use pylon_ui::widgets::text_input::{TextInput, TextInputModel};
use pylon_ui::{emoji_font, emoji_text, theme};

use super::argument;

/// Text the embedded font has no glyphs for, at the size of a message and at the two sizes of a
/// message that is only emoji. Above them the same emoji in a field.
pub struct Fonts {
    field: Entity<TextInput>,
}

const FIELD: &str = "3️⃣ rooms, ❤️ and 🇯🇵 👋🏽 👨‍👩‍👧‍👦 #️⃣ end";

impl Fonts {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let model = TextInputModel::new().with_text(FIELD);
        Self {
            field: cx.new(|cx| TextInput::new(cx).with_model(model)),
        }
    }
}

const ROWS: [(&str, &str); 17] = [
    ("Inter", "Hamburg 0123"),
    ("Inter italic", "Hamburg 0123"),
    ("One emoji", "😀"),
    ("Skin tone", "👋🏽"),
    ("Joined family", "👨‍👩‍👧‍👦"),
    ("Flags", "🇯🇵 🏴󠁧󠁢󠁳󠁣󠁴󠁿"),
    ("Keycap, heart", "3️⃣ ❤️ ✈️"),
    ("The same, alone", "3️⃣ ❤️ ✈️"),
    ("The same, a name", "3️⃣ ❤️ ✈️"),
    ("A longer name", "#️⃣ 3️⃣ 🇯🇵 👨‍👩‍👧‍👦 a"),
    ("Chinese", "你好世界"),
    ("Japanese", "こんにちは"),
    ("Korean", "안녕하세요"),
    ("Arabic", "مرحبا بالعالم"),
    ("Cyrillic", "Привет"),
    ("Combining", "e\u{301} n\u{303} Z\u{351}\u{36b}\u{343}"),
    ("No font has it", "a\u{e123}b\u{10ffff}c"),
];

impl Render for Fonts {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let only: Option<usize> = argument("--only").and_then(|row| row.parse().ok());
        div()
            .flex()
            .flex_col()
            .px(px(16.0))
            .child(div().w(px(420.0)).py(px(6.0)).child(self.field.clone()))
            .children(ROWS.iter().enumerate().filter_map(|(ix, (name, text))| {
                if only.is_some_and(|only| only != ix) {
                    return None;
                }
                let sample = |points: f32, line: f32| {
                    div()
                        .text_size(px(points))
                        .line_height(px(points * line))
                        .when(name.contains("italic"), |el| el.italic())
                        .when(name.contains("alone"), |el| el.font(emoji_font()))
                        .map(|el| match name.contains("name") {
                            true => el.child(emoji_text(*text)),
                            false => el.child(*text),
                        })
                };
                Some(
                    div()
                        .h(px(52.0))
                        .flex()
                        .items_center()
                        .border_b_1()
                        .border_color(theme::hairline())
                        .whitespace_nowrap()
                        .child(div().w(px(120.0)).text_color(theme::text_3()).child(*name))
                        .child(
                            div()
                                .w(px(260.0))
                                .flex()
                                .gap(px(6.0))
                                .text_size(px(theme::TEXT_MD))
                                .child("Aa")
                                .child(sample(theme::TEXT_MD, 1.5))
                                .child("zZ"),
                        )
                        .child(div().w(px(330.0)).child(sample(32.0, 1.3)))
                        .child(sample(48.0, 1.1)),
                )
            }))
    }
}
