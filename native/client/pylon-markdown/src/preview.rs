//! A message as one line of plain text, for a notification. The inline markdown the chat draws is taken
//! off by the chat's own rules, so a marker goes exactly when the chat would draw it and stays when the
//! chat would show it (`snake_case` stays). Headings, quotes and tables stay as written; fenced code is one
//! word.

use crate::fence::{FenceCache, match_fence};
use crate::graphemes;
use crate::js;
use crate::tree::Node;

/// The length a preview is cut to when the caller has no other.
pub const PREVIEW_MAX: usize = 120;

/// After the closing fence of a block in a preview comes only the end of its line.
fn preview_fence_tail(text: &str, at: usize) -> Option<usize> {
    js::char_at(text, at)
        .is_none_or(js::is_line_terminator)
        .then_some(at)
}

/// Each fenced block as `[code]`, or `[diagram]` for Mermaid.
fn name_code_blocks(source: &str) -> String {
    let mut fences = FenceCache::default();
    let mut out = String::with_capacity(source.len());
    // How much of the source is in `out`.
    let mut copied = 0;
    let mut line = 0;
    loop {
        if line >= copied
            && let Some(fence) = match_fence(source, line, &mut fences, preview_fence_tail)
        {
            let diagram = fence
                .lang
                .is_some_and(|(from, to)| source[from..to].eq_ignore_ascii_case("mermaid"));
            out.push_str(&source[copied..line]);
            out.push_str(if diagram { "[diagram]" } else { "[code]" });
            copied = fence.end;
        }
        match source[line..].find(js::is_line_terminator) {
            Some(i) => {
                let at = line + i;
                line = at + js::char_at(source, at).map_or(1, char::len_utf8);
            }
            None => break,
        }
    }
    out.push_str(&source[copied..]);
    out
}

fn plain_text(nodes: &[Node], names: &dyn Fn(&str) -> Option<String>, out: &mut String) {
    for node in nodes {
        match node {
            Node::Text(text) | Node::InlineCode(text) => out.push_str(text),
            Node::Mention { id } => {
                out.push('@');
                match names(id).filter(|name| !name.is_empty()) {
                    Some(name) => out.push_str(&name),
                    None => out.push_str("unknown"),
                }
            }
            Node::Everyone => out.push_str("@everyone"),
            Node::Br => out.push('\n'),
            Node::Strong(content)
            | Node::Em(content)
            | Node::Underline(content)
            | Node::Strike(content) => plain_text(content, names, out),
            Node::Link(link) => plain_text(&link.content, names, out),
            // Block nodes do not come out of the inline rules.
            Node::Paragraph(_)
            | Node::Heading { .. }
            | Node::BlockQuote(_)
            | Node::CodeBlock { .. }
            | Node::Table(_)
            | Node::Newline => {}
        }
    }
}

/// `text` cut to at most `max` characters as a person sees them (an emoji is never split), ending in `…`
/// when it was cut.
pub fn clip_text(text: &str, max: usize) -> String {
    let ends = graphemes::ends(text);
    if ends.len() <= max {
        return text.to_owned();
    }
    let kept = max
        .checked_sub(2)
        .and_then(|last| ends.get(last))
        .map_or("", |&end| &text[..end]);
    format!("{}…", js::trim_end(kept))
}

/// A message's text for a notification body: `<@id>` as `@name` (`names(id)`, unknown ids as `@unknown`),
/// fenced code as `[code]` and Mermaid as `[diagram]`, inline markdown removed, white space collapsed, cut
/// at `max_graphemes` with `…`. Empty when the message has no text.
pub fn plain_preview(
    source: &str,
    max_graphemes: usize,
    names: impl Fn(&str) -> Option<String>,
) -> String {
    let mut text = String::new();
    plain_text(
        &crate::parse_inline(&name_code_blocks(source)),
        &names,
        &mut text,
    );
    clip_text(&js::collapse_spaces(&text), max_graphemes)
}

/// [`plain_preview`], with `Sent a file` or `Sent N files` for a message that has only `attachments`.
pub fn message_preview(
    source: &str,
    attachments: usize,
    max_graphemes: usize,
    names: impl Fn(&str) -> Option<String>,
) -> String {
    let text = plain_preview(source, max_graphemes, names);
    if !text.is_empty() {
        return text;
    }
    match attachments {
        0 => String::new(),
        1 => "Sent a file".to_owned(),
        files => format!("Sent {files} files"),
    }
}
