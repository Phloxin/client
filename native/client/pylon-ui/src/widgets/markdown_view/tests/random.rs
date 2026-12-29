use std::sync::Arc;

use gpui::TestAppContext;

use super::super::MarkdownLook;
use super::super::inline::Fonts;
use super::super::layout::Layout;
use super::{check, face, name, prepare};

pub(super) struct Random(pub u64);

impl Random {
    pub fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }
}

#[rustfmt::skip]
pub(super) const PIECES: &[&str] = &[
    "**", "*", "_", "__", "~~", "`", "```", "```rust\n", "\n", "\n\n", "> ", ">> ", "\n>\n> > ", "# ", "### ",
    "|", "| a | b |\n|---|:-:|\n", "a|b\n-|-\n1|2|3|", "    ", "\\", "[", "](", ")", "[x](https://e.org)",
    "https://e.org/a-b", "<@7>", "<@8>", "<@99>", "@everyone", " ", "  \n", "word", "longlonglonglonglonglong",
    "fn main() { 1 }", "😀", "👨‍👩‍👧", "🇯🇵", "🇯", "1️⃣", "❤", "\u{fe0f}", "\u{200d}", "\u{20e3}", "中文", "ー",
    "مرحبا", "e\u{301}", "\u{301}", "\u{0}", "\u{2028}", "\u{85}", "\u{b}", "\t", "\r\n", "\u{ad}", "\u{fffc}", "-",
];

#[gpui::test]
fn random_texts_are_laid_out_without_a_letter_lost(cx: &mut TestAppContext) {
    let (_, cx) = cx.add_window_view(|_, _| gpui::Empty);
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    for _ in 0..2_000 {
        let source: String = (0..1 + random.below(30))
            .map(|_| PIECES[random.below(PIECES.len())])
            .collect();
        let text = Arc::new(prepare(&source));
        check(&text);
        let names = text.names(name);
        for (room, look) in [
            (1.0, MarkdownLook::Chat),
            (150.0, MarkdownLook::Profile),
            (600.0, MarkdownLook::Document),
        ] {
            let layout = cx.update(|window, cx| {
                let fonts = Fonts::new(cx);
                Layout::new(
                    text.clone(),
                    names.clone(),
                    face(look),
                    room,
                    &fonts,
                    window.text_system(),
                )
            });
            assert!(layout.height.is_finite());
            // The rows of a line follow each other and end where it ends.
            let mut rows = layout.rows.iter().peekable();
            for line in &text.lines {
                let mut end = line.range.start;
                loop {
                    let row = rows.next().unwrap_or_else(|| panic!("a row: {source:?}"));
                    assert!(row.text.start <= end && row.text.end >= end, "{source:?}");
                    end = row.text.end;
                    let next = rows.peek();
                    if next.is_none_or(|row| row.text.start > line.range.end) {
                        assert_eq!(end, line.range.end, "{source:?}");
                        break;
                    }
                }
            }
            let scroll = vec![0.0; layout.areas.len()];
            for _ in 0..20 {
                let x = random.below(700) as f32 - 50.0;
                let y = random.below(layout.height as usize + 60) as f32 - 30.0;
                let at = layout.offset_at(x, y, &scroll);
                assert!(text.text.is_char_boundary(at), "{source:?}");
                layout.target_at(x, y, &scroll);
                layout.reveal(at, &scroll);
                for around in [text.word_at(at), text.unit_at(at)] {
                    text.copy(around, &names);
                }
                for row in &layout.rows {
                    row.spans(&(at..text.text.len()));
                }
            }
        }
    }
}
