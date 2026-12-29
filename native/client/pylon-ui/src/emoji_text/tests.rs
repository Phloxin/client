use gpui::{FontStyle, FontWeight, rgba};

use super::*;
use crate::fonts::{code_font, ui_font};

/// Emoji of every make: a plain one, a keycap, a heart, a flag of a country and of a region, a skin
/// tone, a family.
const EMOJI: [&str; 7] = ["😀", "3️⃣", "❤️", "🇯🇵", "🏴󠁧󠁢󠁥󠁮󠁧󠁿", "👍🏽", "👨‍👩‍👧‍👦"];

fn found(text: &str) -> Vec<&str> {
    emoji_ranges(text).map(|range| &text[range]).collect()
}

#[test]
fn every_emoji_of_a_plain_text_is_found_whole() {
    for emoji in EMOJI {
        let text = format!("a {emoji}{emoji} é{emoji}");
        assert_eq!(found(&text), [emoji; 3], "{text}");
    }
    for category in pylon_emoji::categories(false) {
        for emoji in category.emojis {
            assert_eq!(found(emoji.emoji), [emoji.emoji], "{}", emoji.name);
        }
    }
}

#[test]
fn digits_signs_and_other_scripts_are_no_emoji() {
    for text in [
        "",
        "room 3 #1 *",
        "a © b ™ c",
        "♥ → ❤\u{fe0e}",
        "中文 é",
        "3\u{fe0f}",
    ] {
        assert!(found(text).is_empty(), "{text:?}");
    }
    assert_eq!(emoji_ranges_of("♥ a", true).count(), 1);
}

#[test]
fn the_runs_of_a_text_are_cut_around_its_emoji_and_keep_everything_but_the_font() {
    let text = "ab3️⃣c 👍🏽";
    let keycap = "3️⃣".len();
    let bold = gpui::Font {
        weight: FontWeight::BOLD,
        style: FontStyle::Italic,
        ..ui_font()
    };
    let run = |len: usize, font: &gpui::Font, color: u32| TextRun {
        len,
        font: font.clone(),
        color: rgba(color).into(),
        ..TextRun::default()
    };
    // The first run ends in the middle of the keycap.
    let rest = text.len() - 3;
    let runs = with_emoji_runs(
        text,
        vec![run(3, &bold, 0xff0000ff), run(rest, &ui_font(), 0x00ff00ff)],
    );
    let bold_emoji = gpui::Font {
        weight: FontWeight::BOLD,
        ..emoji_font()
    };
    assert_eq!(
        runs,
        [
            run(2, &bold, 0xff0000ff),
            run(1, &bold_emoji, 0xff0000ff),
            run(keycap - 1, &emoji_font(), 0x00ff00ff),
            run(2, &ui_font(), 0x00ff00ff),
            run("👍🏽".len(), &emoji_font(), 0x00ff00ff),
        ]
    );
}

#[gpui::test]
fn the_runs_of_a_text_without_emoji_are_left_as_they_are(cx: &mut gpui::TestAppContext) {
    let font = cx.update(|cx| code_font(cx));
    let runs = vec![TextRun {
        len: 6,
        font,
        ..TextRun::default()
    }];
    assert_eq!(with_emoji_runs("a 3 #1", runs.clone()), runs);
}

#[test]
fn styled_stretches_are_cut_at_emoji_and_may_overlap() {
    let red = HighlightStyle {
        color: Some(rgba(0xff0000ff).into()),
        ..HighlightStyle::default()
    };
    let marked = HighlightStyle {
        background_color: Some(rgba(0x0000ffff).into()),
        ..HighlightStyle::default()
    };
    let upright = |style: HighlightStyle| HighlightStyle {
        font_style: Some(FontStyle::Normal),
        ..style
    };
    // An emoji at 2 to 9, a stretch over 0 to 5, another over 4 to 12.
    let keycap = 2..9;
    let emoji = std::slice::from_ref(&keycap);
    assert_eq!(
        pieces(emoji, &[(0..5, red), (4..12, marked)]),
        [
            (0..2, red),
            (2..4, upright(red)),
            (4..5, upright(red.highlight(marked))),
            (5..9, upright(marked)),
            (9..12, marked),
        ]
    );
    // Alone, between two stretches that touch nothing.
    assert_eq!(
        pieces(emoji, &[(0..1, red), (10..12, red)]),
        [
            (0..1, red),
            (2..9, upright(HighlightStyle::default())),
            (10..12, red)
        ]
    );
}

/// How wide and how high a text is drawn as a child.
fn extent(
    cx: &mut gpui::TestAppContext,
    width: f32,
    child: impl Fn() -> AnyElement + 'static,
) -> gpui::Size<gpui::Pixels> {
    use gpui::{Context, InteractiveElement as _, ParentElement as _, Render, Styled as _, Window};
    struct Host<F>(F, f32);
    impl<F: Fn() -> AnyElement + 'static> Render for Host<F> {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            gpui::div().w(gpui::px(self.1)).flex().child(
                gpui::div()
                    .debug_selector(|| "text".into())
                    .min_w_0()
                    .truncate()
                    .child((self.0)()),
            )
        }
    }
    let (_, cx) = cx.add_window_view(|_, _| Host(child, width));
    cx.run_until_parked();
    cx.debug_bounds("text").expect("it is drawn").size
}

#[gpui::test]
fn a_name_with_emoji_takes_the_room_of_the_plain_text_and_is_cut_off_like_it(
    cx: &mut gpui::TestAppContext,
) {
    for name in ["plain", "room 3️⃣ of 👨‍👩‍👧‍👦 and 🇯🇵", "3️⃣"] {
        for width in [40.0, 90.0, 900.0] {
            let plain = extent(cx, width, move || name.into_any_element());
            let coloured = extent(cx, width, move || emoji_text(name));
            assert_eq!(coloured, plain, "{name} in {width}");
        }
    }
}
