mod across;
mod long;
mod preparing;
mod random;
mod window;

use gpui::Hsla;

use super::layout::{Face, MarkdownLook};
use super::prepared::Style;
use super::{MarkdownOptions, PreparedMarkdown};

fn prepare(source: &str) -> PreparedMarkdown {
    PreparedMarkdown::new(source, MarkdownOptions::default())
}

fn face(look: MarkdownLook) -> Face {
    Face::new(look, Hsla::white())
}

fn name(id: &str) -> Option<String> {
    match id {
        "7" => Some("ann".into()),
        "8" => Some("Ben Pylon".into()),
        _ => None,
    }
}

/// The spans as text with the marks of their styles.
fn spans(text: &PreparedMarkdown) -> Vec<(String, String)> {
    let marks = |style: &Style| {
        let mut out: Vec<String> = [
            (style.bold, "bold"),
            (style.italic, "italic"),
            (style.underline, "underline"),
            (style.strike, "strike"),
            (style.code, "code"),
            (style.emoji, "emoji"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, mark)| mark.to_string())
        .collect();
        out.extend(style.link.map(|link| format!("link{link}")));
        out.extend(style.pill.map(|pill| format!("mention{pill}")));
        out.extend(style.class.map(|class| format!("{class:?}")));
        out.join("+")
    };
    text.spans
        .iter()
        .map(|span| {
            (
                text.text[span.range.clone()].to_string(),
                marks(&span.style),
            )
        })
        .collect()
}

/// What always holds for a prepared text.
fn check(text: &PreparedMarkdown) {
    let mut end = 0;
    for (i, line) in text.lines.iter().enumerate() {
        assert_eq!(line.range.start, if i == 0 { 0 } else { end + 1 });
        end = line.range.end;
        let mut at = line.range.start;
        for span in &text.spans[line.spans.clone()] {
            assert_eq!(span.range.start, at, "spans cover their line");
            assert!(!span.range.is_empty());
            assert!(text.text.is_char_boundary(span.range.end));
            at = span.range.end;
        }
        assert_eq!(at, line.range.end);
        assert!(!text.text[line.range.clone()].contains(['\n', '\t', '\r', '\u{2028}']));
    }
    assert_eq!(end, text.text.len());
    let spans: usize = text.lines.iter().map(|line| line.spans.len()).sum();
    assert_eq!(spans, text.spans.len());
}
