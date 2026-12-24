//! A message's text as it is drawn: styles, links, mentions, code, tables, and a selection.
//!
//! [`PreparedMarkdown`] is a message parsed and split into styled lines, once for each version of it.
//! [`MarkdownView`] draws one, and [`MarkdownSelection`] is the one selection the views of a window
//! share. The view knows no channel and opens nothing: it tells its owner through [`MarkdownEvent`].

mod colors;
mod inline;
mod layout;
mod measure;
mod paint;
mod prepared;
mod selection;
mod view;

#[cfg(test)]
mod tests;

pub use layout::MarkdownLook;
pub use prepared::{MAX_TABLE_COLUMNS, MarkdownOptions, MarkdownSize, PreparedMarkdown};
pub use selection::{MarkdownSelection, Reach, SelectedEnd, SelectedSpan, WholeText};
pub use view::{MarkdownEvent, MarkdownView};
