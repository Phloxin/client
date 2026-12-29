//! The chat's markdown: a restricted dialect with headings, bold, italic, underline, strikethrough, inline
//! and fenced code, quotes, links, tables, `<@id>` mentions and `@everyone`. No images, no HTML, no lists.
//!
//! - [`parse`] gives the tree a sent message is drawn from, [`parse_inline`] the same for a one-line slot.
//! - [`markdown_ranges`] says where the styled constructs sit in the source, for styling what is typed.
//! - [`plain_preview`] and the titles are the words of a desktop notification.
//!
//! No input panics, and the time taken grows with the length of the input, not with its square.

mod block;
mod fence;
mod graphemes;
mod inline;
mod js;
mod normalize;
mod parser;
mod position;
mod preview;
mod ranges;
mod titles;
mod tree;
mod url;

pub use normalize::normalize_blocks;
pub use preview::{PREVIEW_MAX, clip_text, message_preview, plain_preview};
pub use ranges::{
    Construct, Offsets, Positioned, RangeKind, StyledRange, markdown_ranges, parse_with_positions,
};
pub use titles::{
    CONNECTION_LOST_TITLE, TITLE_MAX, call_body, call_title, channel_join_title,
    connection_lost_body, dm_title, mention_title, poke_title, removed_title, role_title,
    stream_started_title,
};
pub use tree::{Align, Link, LinkKind, Node, Table};
pub use url::sanitize_url;

use parser::Parser;

/// The blocks of a message.
pub fn parse(source: &str) -> Vec<Node> {
    let input = js::preprocess(&format!("{}\n\n\n\n", normalize_blocks(source)));
    Parser::new(None).blocks(&input, None)
}

/// [`parse`] with every Mermaid tag dropped, so that a diagram reads as an ordinary code block: for places
/// where drawing one costs more than it is worth.
pub fn parse_without_diagrams(source: &str) -> Vec<Node> {
    fn drop_tags(nodes: &mut [Node]) {
        for node in nodes {
            match node {
                Node::CodeBlock { lang, .. } => {
                    if lang
                        .as_deref()
                        .is_some_and(|l| l.eq_ignore_ascii_case("mermaid"))
                    {
                        *lang = None;
                    }
                }
                Node::BlockQuote(content) => drop_tags(content),
                _ => {}
            }
        }
    }
    let mut tree = parse(source);
    drop_tags(&mut tree);
    tree
}

/// The same rules without headings, code blocks, quotes or tables, for the one-line places that show user
/// text outside the message list.
pub fn parse_inline(source: &str) -> Vec<Node> {
    Parser::new(None).inline(&js::preprocess(source), None)
}
