//! The composer's editor: several lines, mention pills, live markdown styling.
//!
//! [`MultiLineInputModel`] is the editor without a window; [`MultiLineInput`] draws it, takes the keys,
//! the mouse and input methods, and tells its owner what happened through [`MultiLineInputEvent`]. It
//! sends nothing and knows no channel.

mod display;
mod element;
#[rustfmt::skip]
mod grapheme_table;
pub(super) mod graphemes;
mod history;
mod input;
mod layout;
mod model;
mod style;
mod text;
mod wrap;

#[cfg(test)]
mod tests;

pub use input::{
    MentionQuery, MultiLineInput, MultiLineInputEvent, PopupKey, copy_with_mentions,
    register_key_bindings,
};
pub use model::{
    Copied, EditorState, Format, Granularity, MultiLineInputModel, Selection, TypedMention,
};
pub use style::{PASS_BUDGET, TYPING_REST};
pub use text::{Mention, Names, normalize_line_endings};
pub use wrap::{Affinity, MAX_LINES, Wrap, visible_lines};
